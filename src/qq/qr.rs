//! QQ 音乐扫码登录（三条通道）。
//!
//! - `app`：QQ 音乐 App 扫，`music.login.LoginServer.CreateQRCode` + MQTT 推送。
//! - `qq`：手机 QQ 扫，QQ 互联网页登录 `ptlogin2.qq.com`，扫码确认后走
//!   `check_sig → login_jump → authorize → QQConnectLogin.QQLogin` 换凭证。
//! - `wx`：微信扫，微信开放平台 `open.weixin.qq.com/connect/qrconnect`，
//!   OAuth code 回来后用 `LoginServer.Login`（`tmeLoginType=1`）换凭证。
//!
//! 三个通道共用同一套内存会话与 `/login/qr/check` 状态码，扫码后的轮询都在
//! 后端后台任务里完成，不依赖 Node，也不把登录态写到磁盘。

use crate::error::{ApiError, ApiResult};
use crate::modules::Ctx;
use crate::util::cookie::Cookie;
use crate::util::request::ApiResponse;
use crate::util::Params;
use base64::Engine;
use rand::Rng;
use reqwest::header::{COOKIE, REFERER, SET_COOKIE, USER_AGENT};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const UA_DESKTOP: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/123.0.0.0 Safari/537.36";
const UA_ANDROID: &str = "QQMusic 14090008(android 10)";

// QQ 互联（网页「QQ 登录」同一套）
const PTLOGIN_HOST: &str = "https://xui.ptlogin2.qq.com";
const PTLOGIN_APP_ID: &str = "716027609";
const CONNECT_CLIENT_ID: &str = "100497308";
const LOGIN_JUMP: &str = "https://graph.qq.com/oauth2.0/login_jump";
const AUTHORIZE_URL: &str = "https://graph.qq.com/oauth2.0/authorize";
const MUSICU_URL: &str = "https://u.y.qq.com/cgi-bin/musicu.fcg";
const QQ_REDIRECT: &str = "https://y.qq.com/portal/wx_redirect.html";

// 微信开放平台（QQ 音乐网页「微信登录」用的 appid 与回调）
const WECHAT_APP_ID: &str = "wx48db31d50e334801";
const WECHAT_CONNECT_URL: &str = "https://open.weixin.qq.com/connect/qrconnect";
const WECHAT_IMAGE_PREFIX: &str = "https://open.weixin.qq.com/connect/qrcode/";
const WECHAT_POLL_URL: &str = "https://lp.open.weixin.qq.com/connect/l/qrconnect";
const WECHAT_REDIRECT_URI: &str = "https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https://y.qq.com/";
const WECHAT_STYLE_HREF: &str = "https://y.qq.com/mediastyle/music_v17/src/css/popup_wechat.css#wechat_redirect";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QrChannel {
    App,
    Qq,
    Wechat,
}

impl QrChannel {
    fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "qq" => QrChannel::Qq,
            "wx" | "wechat" | "weixin" => QrChannel::Wechat,
            _ => QrChannel::App,
        }
    }

    fn tip(self) -> &'static str {
        match self {
            QrChannel::App => "打开 QQ 音乐 App 扫一扫",
            QrChannel::Qq => "打开手机 QQ 扫一扫",
            QrChannel::Wechat => "打开微信扫一扫",
        }
    }
}

#[derive(Clone, Debug)]
struct QrSession {
    channel: QrChannel,
    qrcode_id: String,
    qrimg: String,
    created: Instant,
    expires_in: u64,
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

async fn create_app_qr(st: &Ctx) -> ApiResult<QrSession> {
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
        channel: QrChannel::App,
        qrcode_id,
        qrimg,
        created: Instant::now(),
        expires_in: 900,
        status: QrState::Waiting,
        cookie: None,
        nickname: None,
        avatar: None,
        music_id: None,
    })
}

fn session_expired(s: &QrSession) -> bool {
    s.status == QrState::Expired
        || s.status == QrState::Canceled
        || s.created.elapsed().as_secs() > s.expires_in
}

/// 供 MQTT 任务判断是否还需要继续监听。
pub(super) fn session_finished(key: &str) -> bool {
    let guard = sessions().lock().unwrap();
    match guard.get(key) {
        Some(s) => {
            s.status == QrState::Success
                || s.status == QrState::Expired
                || s.status == QrState::Canceled
                || s.created.elapsed().as_secs() > s.expires_in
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
        "expiresIn": s.expires_in,
        "tip": s.channel.tip(),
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
    let session = create_app_qr(&st).await?;
    let key = session.qrcode_id.clone();
    sessions().lock().unwrap().insert(key.clone(), session);
    super::mqtt::spawn(st.clone(), key.clone(), key.clone());
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": { "unikey": key }
    })))
}

/// `GET /login/qr/create`：创建二维码；带 key 时返回已有二维码。
/// `channel=app`（QQ 音乐 App）/ `qq`（手机 QQ）/ `wx`（微信）。
pub async fn qr_create(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let key = p.string("key");
    let channel = QrChannel::parse(&p.string_or("channel", "app"));
    if !key.is_empty() {
        let guard = sessions().lock().unwrap();
        if let Some(session) = guard.get(&key) {
            if !session_expired(session) {
                return Ok(ApiResponse::ok(json!({
                    "code": 200,
                    "data": {
                        "key": key,
                        "qrimg": session.qrimg,
                        "expiresIn": session.expires_in,
                        "tip": session.channel.tip()
                    }
                })));
            }
        }
    }

    let session = match channel {
        QrChannel::App => create_app_qr(&st).await?,
        QrChannel::Qq => create_ptlogin_qr(&st).await?,
        QrChannel::Wechat => create_wechat_qr(&st).await?,
    };
    let key = session.qrcode_id.clone();
    let qrimg = session.qrimg.clone();
    let expires_in = session.expires_in;
    let tip = session.channel.tip();
    {
        // 顺手清掉已经过期的会话，避免反复点刷新时一直堆在内存里。
        let mut guard = sessions().lock().unwrap();
        guard.retain(|_, item| !session_expired(item));
        guard.insert(key.clone(), session);
    }
    match channel {
        QrChannel::App => super::mqtt::spawn(st.clone(), key.clone(), key.clone()),
        QrChannel::Qq => spawn_ptlogin_poll(st.clone(), key.clone(), key.clone()),
        QrChannel::Wechat => spawn_wechat_poll(st.clone(), key.clone(), key.clone()),
    }
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": {
            "key": key,
            "qrimg": qrimg,
            "expiresIn": expires_in,
            "tip": tip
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
                if session.status == QrState::Expired || session.created.elapsed().as_secs() > session.expires_in =>
            {
                return Ok(ApiResponse::ok(json!({
                    "code": 800,
                    "message": "二维码已过期，请刷新",
                    "data": public_payload(session, &key)
                })));
            }
            Some(session) if session.channel != QrChannel::App => {
                let payload = public_payload(session, &key);
                return Ok(ApiResponse::ok(match session.status {
                    QrState::Waiting => json!({
                        "code": 801,
                        "message": "等待扫码",
                        "data": payload
                    }),
                    QrState::Scanned => json!({
                        "code": 802,
                        "message": "已扫码，请在手机上确认",
                        "data": payload
                    }),
                    _ => json!({
                        "code": 800,
                        "message": "二维码已过期，请刷新",
                        "data": payload
                    }),
                }));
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

// ============================================================================
// 三条通道共用的会话工具
// ============================================================================

#[derive(Clone, Debug)]
struct Cred {
    cookie: String,
    nickname: String,
    avatar: String,
    music_id: String,
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn random_hex(bytes: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..bytes)
        .map(|_| format!("{:02x}", rng.gen::<u8>()))
        .collect()
}

fn random_digits(n: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..n)
        .map(|_| char::from(b'0' + rng.gen_range(0..10)))
        .collect()
}

fn random_uuid() -> String {
    let h = random_hex(16);
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

/// QQ 登录页用的 hash33：ptqrtoken 初值 0，g_tk 初值 5381。
fn hash33_str(value: &str, initial: u64) -> u64 {
    let mut h = initial;
    for c in value.chars() {
        h = h.wrapping_shl(5).wrapping_add(h).wrapping_add(c as u64);
    }
    h & 0x7fff_ffff
}

fn base64_data_url(bytes: &[u8], mime: &str) -> String {
    format!(
        "data:{};base64,{}",
        mime,
        base64::engine::general_purpose::STANDARD.encode(bytes)
    )
}

fn set_cookie_value(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    let prefix = format!("{}=", name);
    let mut found: Option<String> = None;
    for hv in headers.get_all(SET_COOKIE).iter() {
        let Ok(text) = hv.to_str() else { continue };
        for piece in text.split(',') {
            let first = piece.split(';').next().unwrap_or("").trim();
            if let Some(v) = first.strip_prefix(&prefix) {
                if v.is_empty() {
                    found = None;
                } else {
                    found = Some(v.to_string());
                }
            }
        }
    }
    found
}

fn session_set_state(key: &str, state: QrState) {
    if let Some(s) = sessions().lock().unwrap().get_mut(key) {
        if s.status == QrState::Success {
            return;
        }
        s.status = state;
    }
}

fn session_set_scanned(key: &str) {
    if let Some(s) = sessions().lock().unwrap().get_mut(key) {
        if s.status == QrState::Waiting {
            s.status = QrState::Scanned;
        }
    }
}

fn session_finish(key: &str, cred: Cred) {
    if let Some(s) = sessions().lock().unwrap().get_mut(key) {
        s.status = QrState::Success;
        s.cookie = Some(cred.cookie);
        s.nickname = Some(cred.nickname);
        s.avatar = Some(cred.avatar);
        s.music_id = Some(cred.music_id);
    }
}

fn cred_from(data: &Value, default_login_type: i64) -> Result<Cred, String> {
    let raw_id = data
        .get("str_musicid")
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty() && *v != "0")
        .map(|v| v.to_string())
        .or_else(|| {
            data.get("musicid").and_then(|v| {
                if let Some(s) = v.as_str() {
                    Some(s.to_string())
                } else if let Some(n) = v.as_u64() {
                    Some(n.to_string())
                } else if let Some(n) = v.as_i64() {
                    Some(n.to_string())
                } else {
                    None
                }
            })
        })
        .unwrap_or_default();
    let music_key = data
        .get("musickey")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if raw_id.is_empty() || raw_id == "0" || music_key.is_empty() {
        return Err("登录响应缺少 musicid / musickey".to_string());
    }
    let login_type = data
        .get("loginType")
        .and_then(Value::as_i64)
        .unwrap_or(default_login_type);
    let nickname = data
        .get("nick")
        .or_else(|| data.get("nickname"))
        .or_else(|| data.get("name"))
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or("QQ 音乐用户")
        .to_string();
    let avatar = data
        .get("logo")
        .or_else(|| data.get("head"))
        .or_else(|| data.get("avatar"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let cookie = format!(
        "uin={raw_id}; qqmusic_uin={raw_id}; qqmusic_key={music_key}; qm_keyst={music_key}; tmeLoginType={login_type}"
    );
    Ok(Cred {
        cookie,
        nickname,
        avatar,
        music_id: raw_id,
    })
}

// ============================================================================
// QQ 互联：手机 QQ 扫码（ptlogin2 + QQConnectLogin）
// ============================================================================

async fn create_ptlogin_qr(st: &Ctx) -> ApiResult<QrSession> {
    let t = format!("{:.16}", rand::thread_rng().gen::<f64>());
    let url = format!("{}/ssl/ptqrshow", PTLOGIN_HOST);
    let resp = st
        .http
        .get(&url)
        .query(&[
            ("appid", PTLOGIN_APP_ID),
            ("e", "2"),
            ("l", "M"),
            ("s", "3"),
            ("d", "72"),
            ("v", "4"),
            ("t", t.as_str()),
            ("daid", "383"),
            ("pt_3rd_aid", CONNECT_CLIENT_ID),
            ("u1", LOGIN_JUMP),
        ])
        .header(USER_AGENT, UA_DESKTOP)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(ApiError::upstream(format!(
            "QQ 登录二维码 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let qrsig = set_cookie_value(resp.headers(), "qrsig")
        .ok_or_else(|| ApiError::upstream("QQ 登录二维码没有返回 qrsig"))?;
    let bytes = resp.bytes().await?;
    if bytes.len() < 8 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return Err(ApiError::upstream("QQ 登录二维码不是 PNG"));
    }
    Ok(QrSession {
        channel: QrChannel::Qq,
        qrcode_id: qrsig,
        qrimg: base64_data_url(&bytes, "image/png"),
        created: Instant::now(),
        expires_in: 120,
        status: QrState::Waiting,
        cookie: None,
        nickname: None,
        avatar: None,
        music_id: None,
    })
}

enum PtPoll {
    Waiting,
    Scanned,
    Expired,
    Confirmed(String),
}

/// 解析 `ptuiCB('0','0','url','0','msg','')`，只接受字符串参数形状。
fn ptui_args(body: &str) -> Result<Vec<String>, String> {
    let s = body.trim();
    let start = s
        .find("ptuiCB(")
        .map(|i| i + 7)
        .ok_or_else(|| "ptuiCB 响应格式不对".to_string())?;
    let end = s
        .rfind(')')
        .filter(|e| *e > start)
        .ok_or_else(|| "ptuiCB 响应缺少右括号".to_string())?;
    let inner = &s[start..end];
    let chars: Vec<char> = inner.chars().collect();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < chars.len() {
        while i < chars.len() && (chars[i].is_whitespace() || chars[i] == ',') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        if chars[i] != '\'' {
            return Err("ptuiCB 参数不是字符串".to_string());
        }
        i += 1;
        let mut value = String::new();
        while i < chars.len() && chars[i] != '\'' {
            if chars[i] == '\\' && i + 1 < chars.len() {
                i += 1;
                match chars[i] {
                    'n' => value.push('\n'),
                    'r' => value.push('\r'),
                    't' => value.push('\t'),
                    'x' if i + 2 < chars.len() => {
                        let hex: String = chars[i + 1..i + 3].iter().collect();
                        if let Ok(n) = u8::from_str_radix(&hex, 16) {
                            value.push(n as char);
                            i += 2;
                        }
                    }
                    'u' if i + 4 < chars.len() => {
                        let hex: String = chars[i + 1..i + 5].iter().collect();
                        if let Ok(n) = u32::from_str_radix(&hex, 16) {
                            if let Some(ch) = char::from_u32(n) {
                                value.push(ch);
                            }
                            i += 4;
                        }
                    }
                    other => value.push(other),
                }
            } else {
                value.push(chars[i]);
            }
            i += 1;
        }
        if i >= chars.len() {
            return Err("ptuiCB 字符串没有闭合".to_string());
        }
        i += 1; // closing quote
        out.push(value);
    }
    if out.len() < 6 || out.len() > 7 {
        return Err(format!("ptuiCB 参数个数不对: {}", out.len()));
    }
    Ok(out)
}

async fn poll_ptlogin_once(st: &Ctx, qrsig: &str) -> Result<PtPoll, String> {
    let token = hash33_str(qrsig, 0).to_string();
    let url = format!("{}/ssl/ptqrlogin", PTLOGIN_HOST);
    let resp = st
        .http
        .get(&url)
        .query(&[
            ("u1", LOGIN_JUMP),
            ("from_ui", "1"),
            ("aid", PTLOGIN_APP_ID),
            ("daid", "383"),
            ("pt_3rd_aid", CONNECT_CLIENT_ID),
            ("ptqrtoken", token.as_str()),
        ])
        .header(USER_AGENT, UA_DESKTOP)
        .header(COOKIE, format!("qrsig={}", qrsig))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("ptqrlogin HTTP {}", resp.status().as_u16()));
    }
    let body = resp.text().await.map_err(|e| e.to_string())?;
    let args = ptui_args(&body)?;
    let code: i64 = args[0].parse().map_err(|_| "ptuiCB code 不是数字".to_string())?;
    match code {
        66 => Ok(PtPoll::Waiting),
        67 => Ok(PtPoll::Scanned),
        65 => Ok(PtPoll::Expired),
        0 => {
            let sig_url = args.get(2).cloned().unwrap_or_default();
            if sig_url.is_empty() {
                return Err("ptuiCB 没有 check_sig 地址".to_string());
            }
            Ok(PtPoll::Confirmed(sig_url))
        }
        other => Err(format!("ptqrlogin 未知状态 {other}")),
    }
}

fn spawn_ptlogin_poll(st: Ctx, key: String, qrsig: String) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(1600));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let debug = std::env::var_os("MILAYER_QQ_DEBUG").is_some();
        loop {
            interval.tick().await;
            if session_finished(&key) {
                return;
            }
            match poll_ptlogin_once(&st, &qrsig).await {
                Ok(PtPoll::Waiting) => {}
                Ok(PtPoll::Scanned) => session_set_scanned(&key),
                Ok(PtPoll::Expired) => {
                    session_set_state(&key, QrState::Expired);
                    return;
                }
                Ok(PtPoll::Confirmed(url)) => {
                    session_set_scanned(&key);
                    let mut done = false;
                    for _ in 0..3 {
                        if session_finished(&key) {
                            return;
                        }
                        match exchange_ptlogin(&url).await {
                            Ok(cred) => {
                                session_finish(&key, cred);
                                done = true;
                                break;
                            }
                            Err(e) => {
                                eprintln!("QQ 互联登录失败: {e}");
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                        }
                    }
                    if done || session_finished(&key) {
                        return;
                    }
                    session_set_state(&key, QrState::Expired);
                    return;
                }
                Err(e) => {
                    if debug {
                        eprintln!("QQ 互联轮询: {e}");
                    }
                }
            }
        }
    });
}

fn redirect_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .user_agent(UA_DESKTOP)
        .build()
        .map_err(|e| e.to_string())
}

async fn exchange_ptlogin(check_sig_url: &str) -> Result<Cred, String> {
    let check_url = reqwest::Url::parse(check_sig_url).map_err(|e| format!("check_sig 地址无效: {e}"))?;
    if check_url.scheme() != "https"
        || check_url.host_str() != Some("ssl.ptlogin2.graph.qq.com")
        || check_url.path() != "/check_sig"
    {
        return Err("check_sig 地址不在白名单".to_string());
    }
    let client = redirect_client()?;

    // 1. check_sig → 302 graph.qq.com/oauth2.0/login_jump，同时带三个 QQ 全局 Cookie
    let checked = client
        .get(check_url)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !checked.status().is_redirection() {
        return Err(format!("check_sig 没有跳转: HTTP {}", checked.status().as_u16()));
    }
    let location = checked
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let jump_url = reqwest::Url::parse(&location).map_err(|e| format!("login_jump 地址无效: {e}"))?;
    if jump_url.scheme() != "https"
        || jump_url.host_str() != Some("graph.qq.com")
        || jump_url.path() != "/oauth2.0/login_jump"
    {
        return Err("login_jump 地址不在白名单".to_string());
    }
    let p_uin = set_cookie_value(checked.headers(), "p_uin").ok_or("缺少 p_uin")?;
    let p_skey = set_cookie_value(checked.headers(), "p_skey").ok_or("缺少 p_skey")?;
    let pt_oauth_token = set_cookie_value(checked.headers(), "pt_oauth_token").ok_or("缺少 pt_oauth_token")?;
    let graph_cookie = format!(
        "p_uin={p_uin}; p_skey={p_skey}; pt_oauth_token={pt_oauth_token}"
    );

    // 2. login_jump
    let jumped = client.get(jump_url).send().await.map_err(|e| e.to_string())?;
    if jumped.status().as_u16() >= 400 {
        return Err(format!("login_jump HTTP {}", jumped.status().as_u16()));
    }

    // 3. authorize → 302 y.qq.com/portal/wx_redirect.html?code=...&state=...
    let state = random_hex(16);
    let redirect_uri = format!("{QQ_REDIRECT}?login_type=1&surl=https://y.qq.com/");
    let auth_time = now_ms().to_string();
    let ui = random_uuid();
    let g_tk = hash33_str(&p_skey, 5381).to_string();
    let form = vec![
        ("response_type", "code".to_string()),
        ("client_id", CONNECT_CLIENT_ID.to_string()),
        ("redirect_uri", redirect_uri),
        ("scope", "get_user_info,get_app_friends".to_string()),
        ("state", state.clone()),
        ("switch", String::new()),
        ("from_ptlogin", "1".to_string()),
        ("src", "1".to_string()),
        ("update_auth", "1".to_string()),
        ("openapi", "1010_1030".to_string()),
        ("g_tk", g_tk),
        ("auth_time", auth_time),
        ("ui", ui),
    ];
    let authorized = client
        .post(AUTHORIZE_URL)
        .header(COOKIE, graph_cookie)
        .header(USER_AGENT, UA_DESKTOP)
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !authorized.status().is_redirection() {
        return Err(format!("authorize 没有跳转: HTTP {}", authorized.status().as_u16()));
    }
    let back_raw = authorized
        .headers()
        .get(reqwest::header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let back = reqwest::Url::parse(&back_raw).map_err(|e| format!("授权回调地址无效: {e}"))?;
    if back.scheme() != "https"
        || back.host_str() != Some("y.qq.com")
        || back.path() != "/portal/wx_redirect.html"
    {
        return Err("授权回调地址不在白名单".to_string());
    }
    let mut code = String::new();
    let mut got_state = String::new();
    for (k, v) in back.query_pairs() {
        if k == "code" {
            code = v.to_string();
        } else if k == "state" {
            got_state = v.to_string();
        }
    }
    if code.len() != 32 || !code.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()) {
        return Err("授权 code 缺失或格式不对".to_string());
    }
    if got_state != state {
        return Err("授权 state 不匹配".to_string());
    }

    // 4. QQConnectLogin.QQLogin → QQ 音乐凭证
    let body = json!({
        "comm": { "g_tk": 5381, "platform": "yqq", "ct": 24, "cv": 0 },
        "req": {
            "module": "QQConnectLogin.LoginServer",
            "method": "QQLogin",
            "param": { "code": code }
        }
    });
    let resp = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(UA_DESKTOP)
        .build()
        .map_err(|e| e.to_string())?
        .post(MUSICU_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let text = resp.text().await.map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("QQLogin 返回不是 JSON: {e}"))?;
    if v.get("code").and_then(Value::as_i64).unwrap_or(0) != 0
        || v.pointer("/req/code").and_then(Value::as_i64).unwrap_or(0) != 0
    {
        return Err(format!("QQLogin 被拒绝: {}", super::client::truncate(&text, 160)));
    }
    let data = v.pointer("/req/data").cloned().unwrap_or(Value::Null);
    cred_from(&data, 2)
}

// ============================================================================
// 微信开放平台：微信扫码
// ============================================================================

async fn create_wechat_qr(st: &Ctx) -> ApiResult<QrSession> {
    let resp = st
        .http
        .get(WECHAT_CONNECT_URL)
        .query(&[
            ("appid", WECHAT_APP_ID),
            ("redirect_uri", WECHAT_REDIRECT_URI),
            ("response_type", "code"),
            ("scope", "snsapi_login"),
            ("state", "STATE"),
            ("href", WECHAT_STYLE_HREF),
        ])
        .header(USER_AGENT, UA_DESKTOP)
        .header(REFERER, "https://y.qq.com/")
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(ApiError::upstream(format!(
            "微信二维码 HTTP {}",
            resp.status().as_u16()
        )));
    }
    let page = resp.text().await?;
    let uuid = {
        let idx = page.find("uuid=").ok_or_else(|| ApiError::upstream("微信二维码响应缺少 uuid"))?;
        let rest = &page[idx + 5..];
        rest.split(|c: char| c == '"' || c == '&' || c == '\'' || c == '<' || c.is_whitespace())
            .next()
            .unwrap_or("")
            .to_string()
    };
    if uuid.is_empty() {
        return Err(ApiError::upstream("微信二维码 uuid 为空"));
    }
    let img_resp = st
        .http
        .get(format!("{WECHAT_IMAGE_PREFIX}{uuid}"))
        .header(USER_AGENT, UA_DESKTOP)
        .header(REFERER, WECHAT_CONNECT_URL)
        .send()
        .await?;
    if !img_resp.status().is_success() {
        return Err(ApiError::upstream(format!(
            "微信二维码图片 HTTP {}",
            img_resp.status().as_u16()
        )));
    }
    let bytes = img_resp.bytes().await?;
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else {
        return Err(ApiError::upstream("微信二维码图片不是 PNG/JPEG"));
    };
    Ok(QrSession {
        channel: QrChannel::Wechat,
        qrcode_id: uuid,
        qrimg: base64_data_url(&bytes, mime),
        created: Instant::now(),
        expires_in: 300,
        status: QrState::Waiting,
        cookie: None,
        nickname: None,
        avatar: None,
        music_id: None,
    })
}

fn parse_wechat_status(text: &str) -> Option<(u32, String)> {
    let idx = text.find("wx_errcode=")? + "wx_errcode=".len();
    let digits: String = text[idx..].chars().take_while(|c| c.is_ascii_digit()).collect();
    let errcode = digits.parse::<u32>().ok()?;
    let code = text
        .find("wx_code='")
        .map(|i| {
            let rest = &text[i + "wx_code='".len()..];
            rest.split('\'').next().unwrap_or("").to_string()
        })
        .unwrap_or_default();
    Some((errcode, code))
}

fn spawn_wechat_poll(st: Ctx, key: String, uuid: String) {
    tokio::spawn(async move {
        let debug = std::env::var_os("MILAYER_QQ_DEBUG").is_some();
        let mut last: Option<u32> = None;
        loop {
            if session_finished(&key) {
                return;
            }
            let mut query: Vec<(&str, String)> = vec![
                ("uuid", uuid.clone()),
                ("_", now_ms().to_string()),
            ];
            if let Some(l) = last {
                query.push(("last", l.to_string()));
            }
            let result = st
                .http
                .get(WECHAT_POLL_URL)
                .query(&query)
                .header(USER_AGENT, UA_DESKTOP)
                .header(REFERER, "https://open.weixin.qq.com/")
                .send()
                .await;
            let text = match result {
                Ok(resp) => resp.text().await.unwrap_or_default(),
                Err(e) => {
                    if debug {
                        eprintln!("微信扫码轮询: {e}");
                    }
                    tokio::time::sleep(Duration::from_millis(800)).await;
                    continue;
                }
            };
            let Some((errcode, code)) = parse_wechat_status(&text) else {
                if debug {
                    eprintln!("微信扫码轮询响应无法解析: {}", super::client::truncate(&text, 160));
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            };
            match errcode {
                408 => {}
                404 => {
                    session_set_scanned(&key);
                    last = Some(404);
                }
                405 => {
                    session_set_scanned(&key);
                    if code.is_empty() {
                        eprintln!("微信扫码：回调没有 code");
                        session_set_state(&key, QrState::Expired);
                        return;
                    }
                    let mut done = false;
                    for _ in 0..3 {
                        if session_finished(&key) {
                            return;
                        }
                        match exchange_wechat(&st, &code).await {
                            Ok(cred) => {
                                session_finish(&key, cred);
                                done = true;
                                break;
                            }
                            Err(e) => {
                                eprintln!("微信登录换凭证失败: {e}");
                                tokio::time::sleep(Duration::from_secs(2)).await;
                            }
                        }
                    }
                    if done || session_finished(&key) {
                        return;
                    }
                    session_set_state(&key, QrState::Expired);
                    return;
                }
                402 => {
                    session_set_state(&key, QrState::Expired);
                    return;
                }
                403 => {
                    session_set_state(&key, QrState::Canceled);
                    return;
                }
                other => {
                    if debug {
                        eprintln!("微信扫码未知状态 {other}");
                    }
                }
            }
        }
    });
}

fn android_login_comm(login_type: i64) -> Value {
    let open_udid = random_hex(32);
    let android_id = random_hex(16);
    let fingerprint = format!(
        "xiaomi/iarim/sagit:10/eomam.200122.001/{}:user/release-keys",
        random_digits(7)
    );
    json!({
        "ct": 11,
        "cv": 14090008,
        "v": 14090008,
        "chid": "10003505",
        "tmeAppID": "qqmusic",
        "QIMEI": "",
        "QIMEI36": "",
        "OpenUDID": open_udid,
        "udid": open_udid,
        "OpenUDID2": open_udid,
        "aid": android_id,
        "os_ver": "10",
        "phonetype": "MI 6",
        "devicelevel": "29",
        "newdevicelevel": "29",
        "rom": fingerprint,
        "tmeLoginType": login_type
    })
}

async fn exchange_wechat(st: &Ctx, code: &str) -> Result<Cred, String> {
    // 首选：Android 身份的 musicu.fcg（QQ 音乐 App 同一套登录 RPC）
    let body = json!({
        "comm": android_login_comm(1),
        "req_0": {
            "module": "music.login.LoginServer",
            "method": "Login",
            "param": { "code": code, "strAppid": WECHAT_APP_ID }
        }
    });
    let android_err = match st
        .http
        .post(MUSICU_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(USER_AGENT, UA_ANDROID)
        .json(&body)
        .send()
        .await
    {
        Ok(resp) => match resp.text().await {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) => {
                    let ok = v.get("code").and_then(Value::as_i64).unwrap_or(0) == 0
                        && v.pointer("/req_0/code").and_then(Value::as_i64).unwrap_or(0) == 0;
                    if ok {
                        let data = v.pointer("/req_0/data").cloned().unwrap_or(Value::Null);
                        match cred_from(&data, 1) {
                            Ok(cred) => return Ok(cred),
                            Err(e) => e,
                        }
                    } else {
                        format!("musicu 拒绝: {}", super::client::truncate(&text, 160))
                    }
                }
                Err(e) => format!("musicu 返回不是 JSON: {e}"),
            },
            Err(e) => e.to_string(),
        },
        Err(e) => e.to_string(),
    };

    // 备选：网页 musics.fcg（带网页 comm 与签名）
    let web_body = json!({
        "result": {
            "module": "music.login.LoginServer",
            "method": "Login",
            "param": { "code": code, "strAppid": WECHAT_APP_ID }
        },
        "comm": { "tmeLoginType": 1 }
    });
    match super::client::post(st.as_ref(), web_body, &Cookie::new()).await {
        Ok(v) => {
            check_result(&v)?;
            let data = body_result(&v).cloned().unwrap_or(Value::Null);
            cred_from(&data, 1).map_err(|e| format!("Android 通道失败（{android_err}）；网页通道失败（{e}）"))
        }
        Err(e) => Err(format!("Android 通道失败（{android_err}）；网页通道失败（{e}）")),
    }
}
