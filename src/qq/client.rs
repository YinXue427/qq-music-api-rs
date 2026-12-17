//! QQ 音乐 Web API 客户端：签名、Cookie 与通用请求。
//!
//! 签名算法来自 QQ 音乐网页端的 `musics.fcg` 请求格式；这里用 Rust 重写，
//! 没有复用任何 Node/JavaScript 运行时代码。

use crate::error::{ApiError, ApiResult};
use crate::util::cookie::Cookie;
use crate::util::request::AppState;
use base64::Engine;
use rand::Rng;
use reqwest::header::{CONTENT_TYPE, COOKIE, ORIGIN, REFERER, USER_AGENT};
use serde_json::{json, Map, Value};
use sha1::{Digest, Sha1};

const API_URL: &str = "https://u.y.qq.com/cgi-bin/musics.fcg";
const MOBILE_API_URL: &str = "https://u.y.qq.com/cgi-bin/musicu.fcg";
const UA_MOBILE: &str = "QQMusic 14090008(android 10)";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/123.0.0.0 Safari/537.36";

pub fn guid() -> String {
    const CHARS: &[u8] = b"ABCDEF1234567890";
    let mut rng = rand::thread_rng();
    (0..32)
        .map(|_| CHARS[rng.gen_range(0..CHARS.len())] as char)
        .collect()
}

fn hash33(s: &str) -> u64 {
    let mut h: u64 = 5381;
    for c in s.chars() {
        h = h.wrapping_mul(33).wrapping_add(c as u64);
    }
    h & 0x7fff_ffff
}

fn decode_hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

/// 生成 `sign` 参数。
fn sign(request: &Value) -> String {
    let payload = serde_json::to_vec(request).expect("serialize qq request body");
    let hash = hex_upper(&Sha1::digest(payload));
    let bytes = hash.as_bytes();
    let part1: String = [23usize, 14, 6, 36, 16, 40, 7, 19]
        .into_iter()
        .filter(|&i| i < bytes.len())
        .map(|i| bytes[i] as char)
        .collect();
    let part2: String = [16usize, 1, 32, 12, 19, 27, 8, 5]
        .into_iter()
        .map(|i| bytes[i] as char)
        .collect();
    let scramble = [
        89u8, 39, 179, 150, 218, 82, 58, 252, 177, 52, 186, 123, 120, 64, 242, 133, 143, 161,
        121, 179,
    ];
    let mut out = [0u8; 20];
    for (i, v) in scramble.iter().enumerate() {
        let hi = decode_hex_nibble(bytes[i * 2]);
        let lo = decode_hex_nibble(bytes[i * 2 + 1]);
        out[i] = v ^ ((hi << 4) | lo);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(out);
    let b64: String = b64
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '+' | '='))
        .collect();
    format!("zzc{part1}{b64}{part2}").to_ascii_lowercase()
}

fn hex_upper(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn qq_uin(cookie: &Cookie) -> String {
    let raw = cookie
        .get("uin")
        .or_else(|| cookie.get("wxuin"))
        .or_else(|| cookie.get("musicid"))
        .unwrap_or("");
    raw.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn gtk(cookie: &Cookie) -> u64 {
    let key = qq_key(cookie);
    if key.is_empty() { 5381 } else { hash33(&key) }
}

pub fn qq_key(cookie: &Cookie) -> String {
    cookie
        .get("qm_keyst")
        .or_else(|| cookie.get("qqmusic_key"))
        .or_else(|| cookie.get("musickey"))
        .unwrap_or("")
        .to_string()
}

fn cookie_header(cookie: &Cookie) -> String {
    cookie
        .iter()
        .filter(|(k, v)| !v.is_empty() && !k.eq_ignore_ascii_case("cookie"))
        .map(|(k, v)| format!("{}={}", k, v))
        .collect::<Vec<_>>()
        .join("; ")
}

/// 发送一个 QQ 音乐 `musics.fcg` 请求。
pub async fn post(st: &AppState, body: Value, cookie: &Cookie) -> ApiResult<Value> {
    let mut body = body;
    let uin = qq_uin(cookie);
    let key = qq_key(cookie);
    let mut comm = Map::new();
    comm.insert("ct".into(), json!(19));
    comm.insert("cv".into(), json!(2201));
    comm.insert("chid".into(), json!("0"));
    comm.insert("guid".into(), json!(guid()));
    if !uin.is_empty() {
        comm.insert("uin".into(), json!(uin));
        if !key.is_empty() {
            comm.insert("g_tk".into(), json!(hash33(&key)));
        }
    }
    if let Some(login_type) = cookie
        .get("tmeLoginType")
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        comm.insert("tmeLoginType".into(), json!(login_type));
    }
    if let Some(custom) = body.get("comm").and_then(Value::as_object) {
        for (k, v) in custom {
            comm.insert(k.clone(), v.clone());
        }
    }
    body["comm"] = Value::Object(comm);
    let sign = sign(&body);
    let mut req = st
        .http
        .post(format!("{}?sign={}", API_URL, sign))
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, UA)
        .header(REFERER, "https://y.qq.com/")
        .header(ORIGIN, "https://y.qq.com");
    if !cookie.is_empty() {
        req = req.header(COOKIE, cookie_header(cookie));
    }
    let resp = req.json(&body).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(ApiError::upstream(format!(
            "QQ Music HTTP {}: {}",
            status.as_u16(),
            truncate(&text, 180)
        )));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| {
        ApiError::upstream(format!("QQ Music 返回的不是 JSON: {} ({})", e, truncate(&text, 120)))
    })?;
    Ok(value)
}

/// 发送 QQ 音乐客户端（Android 协议）`musicu.fcg` 请求。
/// 每日 30 首、猜你喜欢、推荐歌单广场这几个模块只在移动端协议下返回数据。
/// 登录态放在 comm 的 `qq` / `authst` / `tmeLoginType` 里，同时沿用 Cookie 头。
pub async fn post_mobile(st: &AppState, body: Value, cookie: &Cookie) -> ApiResult<Value> {
    let mut body = body;
    let uin = qq_uin(cookie);
    let key = qq_key(cookie);
    let device = guid();
    let mut comm = Map::new();
    comm.insert("ct".into(), json!(11));
    comm.insert("cv".into(), json!(14090008));
    comm.insert("v".into(), json!(14090008));
    comm.insert("chid".into(), json!("10003505"));
    comm.insert("tmeAppID".into(), json!("qqmusic"));
    comm.insert("QIMEI".into(), json!(""));
    comm.insert("QIMEI36".into(), json!(""));
    comm.insert("OpenUDID".into(), json!(device));
    comm.insert("udid".into(), json!(device));
    comm.insert("OpenUDID2".into(), json!(device));
    comm.insert("aid".into(), json!(guid()));
    comm.insert("os_ver".into(), json!("10"));
    comm.insert("phonetype".into(), json!("MI 6"));
    comm.insert("devicelevel".into(), json!("29"));
    comm.insert("newdevicelevel".into(), json!("29"));
    comm.insert("rom".into(), json!("xiaomi/sagit/sagit:10/QKQ1.200122.001:user/release-keys"));
    if !uin.is_empty() && !key.is_empty() {
        comm.insert("qq".into(), json!(uin));
        comm.insert("authst".into(), json!(key));
    }
    let login_type = cookie
        .get("tmeLoginType")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(6);
    comm.insert("tmeLoginType".into(), json!(login_type));
    if let Some(custom) = body.get("comm").and_then(Value::as_object) {
        for (k, v) in custom {
            comm.insert(k.clone(), v.clone());
        }
    }
    body["comm"] = Value::Object(comm);
    let mut req = st
        .http
        .post(MOBILE_API_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(USER_AGENT, UA_MOBILE)
        .header(REFERER, "https://y.qq.com/")
        .header(ORIGIN, "https://y.qq.com");
    if !cookie.is_empty() {
        req = req.header(COOKIE, cookie_header(cookie));
    }
    let resp = req.json(&body).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(ApiError::upstream(format!(
            "QQ Music HTTP {}: {}",
            status.as_u16(),
            truncate(&text, 180)
        )));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| {
        ApiError::upstream(format!("QQ Music 返回的不是 JSON: {} ({})", e, truncate(&text, 120)))
    })?;
    Ok(value)
}

pub fn truncate(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars().take(max) {
        out.push(c);
    }
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

/// GET 一个普通网页接口（用于老版 `c.y.qq.com` 的账号/歌单接口）。
pub async fn get(
    st: &AppState,
    url: &str,
    query: &[(&str, String)],
    cookie: &Cookie,
) -> ApiResult<Value> {
    let mut req = st
        .http
        .get(url)
        .query(query)
        .header(USER_AGENT, UA)
        .header(REFERER, "https://y.qq.com/");
    if !cookie.is_empty() {
        req = req.header(COOKIE, cookie_header(cookie));
    }
    let resp = req.send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        return Err(ApiError::upstream(format!(
            "QQ Music HTTP {}: {}",
            status.as_u16(),
            truncate(&text, 160)
        )));
    }
    // 老接口有时返回 JSONP。
    let text = text.trim();
    let text = if text.starts_with('{') || text.starts_with('[') {
        text.to_string()
    } else if let (Some(a), Some(b)) = (text.find('('), text.rfind(')')) {
        text[a + 1..b].trim().to_string()
    } else {
        text.to_string()
    };
    serde_json::from_str(&text).map_err(|e| {
        ApiError::upstream(format!("QQ Music 返回的不是 JSON: {} ({})", e, truncate(&text, 120)))
    })
}
