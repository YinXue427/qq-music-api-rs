//! QQ 音乐扫码登录。
//!
//! 桌面端走 QQ 音乐自己的 `CreateQRCode`：二维码内容是 QQ 音乐的授权页，
//! QQ 音乐 App / QQ / 微信扫码后都会回到同一个授权页确认。
//! 状态通过 MQTT 推送和 `GetQRCodeStatus` 轮询双通道获取，
//! 成功后用 `Login` 换回 Cookie，不依赖 Node、也不把登录态写到磁盘。

use crate::error::ApiResult;
use crate::modules::Ctx;
use crate::util::cookie::Cookie;
use crate::util::request::ApiResponse;
use crate::util::Params;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const QR_TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug)]
struct QrSession {
    qrcode_id: String,
    qrimg: String,
    created: Instant,
    status: QrState,
    cookie: Option<String>,
    nickname: Option<String>,
    avatar: Option<String>,
    music_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QrState {
    Waiting,
    Scanned,
    Success,
    Expired,
    Canceled,
}

impl Default for QrState {
    fn default() -> Self {
        Self::Waiting
    }
}

/// MQTT 推送过来的扫码事件。
#[derive(Debug)]
pub(super) enum MqttEvent {
    Scanned {
        nickname: Option<String>,
        avatar: Option<String>,
    },
    Expired,
    Canceled,
    LoginFailed,
    Cookies {
        music_id: String,
        music_key: String,
    },
}

static SESSIONS: OnceLock<Mutex<HashMap<String, QrSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, QrSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn body_result(v: &Value) -> Option<&Value> {
    v.pointer("/result/data")
}

fn check_result(v: &Value) -> Result<(), String> {
    if let Some(code) = v.get("code").and_then(Value::as_i64) {
        if code != 0 {
            return Err(format!("QQ Music 返回错误码 {code}"));
        }
    }
    if let Some(code) = v.pointer("/result/code").and_then(Value::as_i64) {
        if code != 0 {
            let msg = v
                .pointer("/result/data/errMsg")
                .and_then(Value::as_str)
                .unwrap_or("");
            return Err(format!("QQ Music 返回错误码 {code} {msg}"));
        }
    }
    Ok(())
}

async fn create_qr(st: &Ctx) -> ApiResult<QrSession> {
    let v = super::client::post(
        st.as_ref(),
        json!({
            "result": {
                "module": "music.login.LoginServer",
                "method": "CreateQRCode",
                "param": {
                    "tmeAppID": "qqmusic",
                    "ct": 19,
                    "cv": 2201
                }
            }
        }),
        &Cookie::new(),
    )
    .await?;
    check_result(&v).map_err(crate::error::ApiError::upstream)?;
    let data = body_result(&v)
        .ok_or_else(|| crate::error::ApiError::upstream("QQ 扫码登录：没有拿到二维码数据"))?;
    let qrcode_id = data
        .get("qrcodeID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let qrimg = data
        .get("qrcode")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if qrcode_id.is_empty() || qrimg.is_empty() {
        return Err(crate::error::ApiError::upstream(
            "QQ 扫码登录：二维码内容为空",
        ));
    }
    Ok(QrSession {
        qrcode_id,
        qrimg,
        created: Instant::now(),
        status: QrState::Waiting,
        cookie: None,
        nickname: None,
        avatar: None,
        music_id: None,
    })
}

fn session_expired(s: &QrSession) -> bool {
    s.status == QrState::Expired || s.status == QrState::Canceled || s.created.elapsed() > QR_TTL
}

/// 供 MQTT 任务判断是否还需要继续监听。
pub(super) fn session_finished(key: &str) -> bool {
    let guard = sessions().lock().unwrap();
    match guard.get(key) {
        Some(s) => {
            s.status == QrState::Success
                || s.status == QrState::Expired
                || s.status == QrState::Canceled
                || s.created.elapsed() > QR_TTL
        }
        None => true,
    }
}

/// MQTT 事件落到二维码会话；扫码成功时再用 Login 换正式 Cookie。
pub(super) async fn handle_mqtt_event(st: &Ctx, key: &str, qrcode_id: &str, event: MqttEvent) {
    if std::env::var_os("MILAYER_QQ_DEBUG").is_some() {
        eprintln!("QQ MQTT event: {event:?}");
    }
    match event {
        MqttEvent::Scanned { nickname, avatar } => {
            if let Some(s) = sessions().lock().unwrap().get_mut(key) {
                if s.status == QrState::Success
                    || s.status == QrState::Expired
                    || s.status == QrState::Canceled
                {
                    return;
                }
                s.status = QrState::Scanned;
                if nickname.is_some() {
                    s.nickname = nickname;
                }
                if avatar.is_some() {
                    s.avatar = avatar;
                }
            }
        }
        MqttEvent::Expired => {
            if let Some(s) = sessions().lock().unwrap().get_mut(key) {
                if s.status != QrState::Success {
                    s.status = QrState::Expired;
                }
            }
        }
        MqttEvent::Canceled => {
            if let Some(s) = sessions().lock().unwrap().get_mut(key) {
                if s.status != QrState::Success {
                    s.status = QrState::Canceled;
                }
            }
        }
        MqttEvent::LoginFailed => {}
        MqttEvent::Cookies {
            music_id,
            music_key,
        } => {
            if session_finished(key) {
                return;
            }
            if let Ok((cookie, nickname, avatar, music_id)) =
                exchange_cookie(st, qrcode_id, &music_key, Some(&music_id)).await
            {
                if let Some(s) = sessions().lock().unwrap().get_mut(key) {
                    s.status = QrState::Success;
                    s.cookie = Some(cookie);
                    s.nickname = Some(nickname);
                    s.avatar = Some(avatar);
                    s.music_id = Some(music_id);
                }
            }
        }
    }
}

fn public_payload(s: &QrSession, key: &str) -> Value {
    let mut data = json!({
        "key": key,
        "status": match s.status {
            QrState::Waiting => "waiting",
            QrState::Scanned => "scanned",
            QrState::Success => "success",
            QrState::Expired => "expired",
            QrState::Canceled => "canceled",
        },
        "expiresIn": 900,
        "tip": "打开 QQ 音乐、QQ 或微信扫一扫",
    });
    if let Some(cookie) = &s.cookie {
        data["cookie"] = json!(cookie);
    }
    if let Some(nickname) = &s.nickname {
        data["nickname"] = json!(nickname);
    }
    if let Some(avatar) = &s.avatar {
        data["avatar"] = json!(avatar);
    }
    if let Some(music_id) = &s.music_id {
        data["musicId"] = json!(music_id);
    }
    data
}

/// `GET /login/qr/key`：只拿 key 的兼容接口，实际二维码在 create 时生成。
pub async fn qr_key(st: Ctx, _p: Params) -> ApiResult<ApiResponse> {
    let session = create_qr(&st).await?;
    let key = session.qrcode_id.clone();
    sessions().lock().unwrap().insert(key.clone(), session);
    super::mqtt::spawn(st.clone(), key.clone(), key.clone());
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": { "unikey": key }
    })))
}

/// `GET /login/qr/create`：创建二维码；带 key 时返回已有二维码。
pub async fn qr_create(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let key = p.string("key");
    if !key.is_empty() {
        let guard = sessions().lock().unwrap();
        if let Some(session) = guard.get(&key) {
            if !session_expired(session) {
                return Ok(ApiResponse::ok(json!({
                    "code": 200,
                    "data": {
                        "key": key,
                        "qrimg": session.qrimg,
                        "expiresIn": 900,
                        "tip": "打开 QQ 音乐、QQ 或微信扫一扫"
                    }
                })));
            }
        }
    }

    let session = create_qr(&st).await?;
    let key = session.qrcode_id.clone();
    let qrimg = session.qrimg.clone();
    {
        // 顺手清掉已经过期的会话，避免反复点刷新时一直堆在内存里。
        let mut guard = sessions().lock().unwrap();
        guard.retain(|_, item| !session_expired(item));
        guard.insert(key.clone(), session);
    }
    super::mqtt::spawn(st.clone(), key.clone(), key.clone());
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": {
            "key": key,
            "qrimg": qrimg,
            "expiresIn": 900,
            "tip": "打开 QQ 音乐、QQ 或微信扫一扫"
        }
    })))
}

async fn exchange_cookie(
    st: &Ctx,
    qrcode_id: &str,
    token: &str,
    music_id: Option<&str>,
) -> ApiResult<(String, String, String, String)> {
    let mut param = serde_json::Map::new();
    param.insert("loginType".into(), json!(6));
    param.insert("needCookie".into(), json!(1));
    param.insert("qrcodeID".into(), json!(qrcode_id));
    // Login 接口的字段名与 CreateQRCode 响应大小写不同，两个都带上做兼容。
    param.insert("qrCodeID".into(), json!(qrcode_id));
    param.insert("tmeAppID".into(), json!("qqmusic"));
    param.insert("token".into(), json!(token));
    if let Some(id) = music_id {
        if let Ok(n) = id.parse::<u64>() {
            if n > 0 {
                param.insert("musicid".into(), json!(n));
            }
        }
    }
    let v = super::client::post(
        st.as_ref(),
        json!({
            "result": {
                "module": "music.login.LoginServer",
                "method": "Login",
                "param": Value::Object(param)
            },
            "comm": {
                "tmeLoginType": 6
            }
        }),
        &Cookie::new(),
    )
    .await?;
    check_result(&v).map_err(crate::error::ApiError::upstream)?;
    let data = body_result(&v)
        .ok_or_else(|| crate::error::ApiError::upstream("QQ 扫码登录：登录响应为空"))?;
    let music_id = data
        .get("musicid")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .to_string();
    let music_key = data
        .get("musickey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if music_id == "0" || music_key.is_empty() {
        return Err(crate::error::ApiError::upstream(
            "QQ 扫码登录：没有拿到登录票据，请重新扫码",
        ));
    }
    let login_type = data.get("loginType").and_then(Value::as_i64).unwrap_or(6);
    let nickname = data
        .get("nick")
        .and_then(Value::as_str)
        .unwrap_or("QQ 音乐用户")
        .to_string();
    let avatar = data
        .get("logo")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    // uin 兼容网易云同款解析；qqmusic_uin / qm_keyst 给 QQ 接口用。
    let cookie = format!(
        "uin={music_id}; qqmusic_uin={music_id}; qqmusic_key={music_key}; qm_keyst={music_key}; tmeLoginType={login_type}"
    );
    Ok((cookie, nickname, avatar, music_id))
}

/// `GET /login/qr/check`：801 等待 / 802 已扫码 / 803 成功 / 800 过期 / 804 取消。
pub async fn qr_check(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let key = p.string("key");
    if key.is_empty() {
        return Ok(ApiResponse::ok(json!({
            "code": 800,
            "message": "二维码已失效",
            "data": { "status": "expired" }
        })));
    }

    let qrcode_id = {
        let guard = sessions().lock().unwrap();
        match guard.get(&key) {
            Some(session) if session.status == QrState::Success => {
                return Ok(ApiResponse::ok(json!({
                    "code": 803,
                    "message": "登录成功",
                    "cookie": session.cookie.clone(),
                    "data": public_payload(session, &key)
                })));
            }
            Some(session) if session.status == QrState::Canceled => {
                return Ok(ApiResponse::ok(json!({
                    "code": 804,
                    "message": "已取消登录",
                    "data": public_payload(session, &key)
                })));
            }
            Some(session)
                if session.status == QrState::Expired || session.created.elapsed() > QR_TTL =>
            {
                return Ok(ApiResponse::ok(json!({
                    "code": 800,
                    "message": "二维码已过期，请刷新",
                    "data": public_payload(session, &key)
                })));
            }
            Some(session) => session.qrcode_id.clone(),
            None => {
                return Ok(ApiResponse::ok(json!({
                    "code": 800,
                    "message": "二维码已过期，请刷新",
                    "data": { "status": "expired" }
                })));
            }
        }
    };

    let status_body = super::client::post(
        st.as_ref(),
        json!({
            "result": {
                "module": "music.login.LoginServer",
                "method": "GetQRCodeStatus",
                "param": {
                    "qrcodeID": qrcode_id,
                    "tmeAppID": "qqmusic"
                }
            }
        }),
        &Cookie::new(),
    )
    .await;

    let status_body = match status_body {
        Ok(v) => v,
        Err(_) => {
            return Ok(ApiResponse::ok(json!({
                "code": 801,
                "message": "等待扫码",
                "data": { "status": "waiting" }
            })));
        }
    };
    let info = status_body
        .pointer("/result/data/info")
        .cloned()
        .unwrap_or(Value::Null);
    let status = info
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    let token = info
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let scan_user = info
        .pointer("/scanUser/userID")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let scaned_time = info.get("scanedTime").and_then(Value::as_u64).unwrap_or(0);
    if std::env::var_os("MILAYER_QQ_DEBUG").is_some() {
        eprintln!("QQ QR status: {info}");
    }
    // MQTT 已经明确推送过 scanned 时，不要被状态接口的默认 scaned 覆盖回等待。
    let session_scanned = sessions()
        .lock()
        .unwrap()
        .get(&key)
        .map(|s| s.status == QrState::Scanned)
        .unwrap_or(false);
    let scanned = session_scanned || scan_user > 0 || scaned_time > 0 || status == "scanned";

    if status == "timeout" || status == "expired" {
        if let Some(s) = sessions().lock().unwrap().get_mut(&key) {
            s.status = QrState::Expired;
        }
        return Ok(ApiResponse::ok(json!({
            "code": 800,
            "message": "二维码已过期，请刷新",
            "data": { "status": "expired" }
        })));
    }
    if status == "canceled" || status == "cancel" {
        if let Some(s) = sessions().lock().unwrap().get_mut(&key) {
            s.status = QrState::Canceled;
        }
        return Ok(ApiResponse::ok(json!({
            "code": 804,
            "message": "已取消登录",
            "data": { "status": "canceled" }
        })));
    }

    // 只有 token 到手才换 Cookie；部分账号会先显示 scanned 但 token 为空。
    if token.is_empty() {
        if let Some(s) = sessions().lock().unwrap().get_mut(&key) {
            if scanned {
                s.status = QrState::Scanned;
                if let Some(nick) = info
                    .pointer("/scanUser/nick")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    s.nickname = Some(nick.to_string());
                }
                if let Some(logo) = info
                    .pointer("/scanUser/logo")
                    .and_then(Value::as_str)
                    .filter(|v| !v.is_empty())
                {
                    s.avatar = Some(logo.to_string());
                }
            }
        }
        let payload = {
            let guard = sessions().lock().unwrap();
            guard
                .get(&key)
                .map(|s| public_payload(s, &key))
                .unwrap_or_else(|| json!({ "status": if scanned { "scanned" } else { "waiting" } }))
        };
        return Ok(ApiResponse::ok(json!({
            "code": if scanned { 802 } else { 801 },
            "message": if scanned { "已扫码，请在手机上确认" } else { "等待扫码" },
            "data": payload
        })));
    }

    match exchange_cookie(&st, &qrcode_id, &token, None).await {
        Ok((cookie, nickname, avatar, music_id)) => {
            if let Some(s) = sessions().lock().unwrap().get_mut(&key) {
                s.status = QrState::Success;
                s.cookie = Some(cookie.clone());
                s.nickname = Some(nickname.clone());
                s.avatar = Some(avatar.clone());
                s.music_id = Some(music_id);
            }
            Ok(ApiResponse::ok(json!({
                "code": 803,
                "message": "登录成功",
                "cookie": cookie,
                "data": {
                    "key": key,
                    "status": "success",
                    "cookie": cookie,
                    "nickname": nickname,
                    "avatar": avatar,
                }
            })))
        }
        Err(err) => Ok(ApiResponse::ok(json!({
            "code": 802,
            "message": err.to_string(),
            "data": { "status": "scanned" }
        }))),
    }
}
