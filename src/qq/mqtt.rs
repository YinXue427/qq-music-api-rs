//! QQ 音乐扫码登录的 MQTT 推送通道。
//!
//! QQ 音乐 App 扫码后不会只更新网页状态，而是通过 MQTT 把 `scanned` /
//! `cookies` 事件推到 `management.qrcode_login/<qrcodeID>`。这里用
//! tokio-tungstenite 直接实现 MQTT v5 的最小报文，不引入完整 MQTT 客户端。

use crate::modules::Ctx;
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};

use super::qr::{self, MqttEvent};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

const WS_URL: &str = "wss://mu.y.qq.com:443";
const HANDSHAKE_PATH: &str = "/ws/handshake";
const KEEPALIVE_SECS: u16 = 45;

pub(super) fn spawn(st: Ctx, key: String, qrcode_id: String) {
    tokio::spawn(async move {
        run(st, key, qrcode_id).await;
    });
}

async fn run(st: Ctx, key: String, qrcode_id: String) {
    loop {
        if qr::session_finished(&key) {
            return;
        }
        if let Err(err) = run_once(&st, &key, &qrcode_id).await {
            if !err.is_empty() {
                eprintln!("QQ 扫码 MQTT: {err}");
            }
        }
        if qr::session_finished(&key) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn run_once(st: &Ctx, key: &str, qrcode_id: &str) -> Result<(), String> {
    let mut path = HANDSHAKE_PATH.to_string();
    let mut ws = loop {
        let mut socket = open(&path).await?;
        send(&mut socket, connect_packet(qrcode_id)).await?;
        let packet = next_mqtt(&mut socket, Duration::from_secs(6))
            .await?
            .ok_or_else(|| "mqtt connack closed".to_string())?;
        let (kind, _flags, body) = decode_packet(&packet)?;
        if kind != 0x02 {
            return Err(format!("expected connack, got type {kind}"));
        }
        let (code, server) = parse_connack(&body)?;
        if code == 0 {
            break socket;
        }
        if code == 0x9c || code == 0x9d {
            if let Some(server) = server {
                // 服务端回调里的节点格式是 11.168.20.203_29001，WebSocket 路径要还原成 host:port。
                let server = server
                    .rsplit_once('_')
                    .map(|(host, port)| format!("{host}:{port}"))
                    .unwrap_or(server);
                path = format!("{HANDSHAKE_PATH}/{server}");
                continue;
            }
        }
        return Err(format!("mqtt connect rejected: {code}"));
    };

    send(&mut ws, subscribe_packet(qrcode_id)).await?;
    let mut subscribed = false;
    while !subscribed {
        let Some(packet) = next_mqtt(&mut ws, Duration::from_secs(8)).await? else {
            return Err("mqtt suback closed".to_string());
        };
        let (kind, flags, body) = decode_packet(&packet)?;
        match kind {
            0x09 => {
                check_suback(&body)?;
                subscribed = true;
            }
            0x03 => {
                handle_publish(st, key, qrcode_id, flags, &body).await?;
                if qr::session_finished(key) {
                    return Ok(());
                }
            }
            _ => {}
        }
    }

    let mut ticker = tokio::time::interval(Duration::from_secs(30));
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = ticker.tick() => {
                send(&mut ws, vec![0xc0, 0x00]).await?;
            }
            packet = next_mqtt(&mut ws, Duration::from_secs(65)) => {
                let Some(packet) = packet? else {
                    return Err("mqtt socket closed".to_string());
                };
                let (kind, flags, body) = decode_packet(&packet)?;
                if kind == 0x03 {
                    handle_publish(st, key, qrcode_id, flags, &body).await?;
                    if qr::session_finished(key) {
                        return Ok(());
                    }
                } else if kind == 0x0c {
                    send(&mut ws, vec![0xd0, 0x00]).await?;
                }
            }
        }
    }
}

async fn handle_publish(
    st: &Ctx,
    key: &str,
    qrcode_id: &str,
    flags: u8,
    body: &[u8],
) -> Result<(), String> {
    if let Some(event) = parse_publish(flags, body)? {
        qr::handle_mqtt_event(st, key, qrcode_id, event).await;
    }
    Ok(())
}

async fn open(path: &str) -> Result<Ws, String> {
    let url = format!("{WS_URL}{path}");
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|err| format!("build websocket request failed: {err}"))?;
    let headers = request.headers_mut();
    headers.insert("Sec-WebSocket-Protocol", HeaderValue::from_static("mqtt"));
    headers.insert("Origin", HeaderValue::from_static("https://y.qq.com"));
    headers.insert("Referer", HeaderValue::from_static("https://y.qq.com/"));
    headers.insert(
        "User-Agent",
        HeaderValue::from_static(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/123.0.0.0 Safari/537.36",
        ),
    );
    let (socket, _) = tokio::time::timeout(Duration::from_secs(6), connect_async(request))
        .await
        .map_err(|_| "websocket connect timed out".to_string())?
        .map_err(|err| format!("websocket connect failed: {err}"))?;
    Ok(socket)
}

async fn send(ws: &mut Ws, packet: Vec<u8>) -> Result<(), String> {
    ws.send(Message::Binary(packet.into()))
        .await
        .map_err(|err| format!("send mqtt packet failed: {err}"))
}

async fn next_mqtt(ws: &mut Ws, timeout: Duration) -> Result<Option<Vec<u8>>, String> {
    loop {
        let frame = tokio::time::timeout(timeout, ws.next())
            .await
            .map_err(|_| "mqtt read timed out".to_string())?;
        let Some(frame) = frame else {
            return Ok(None);
        };
        match frame.map_err(|err| format!("mqtt read frame failed: {err}"))? {
            Message::Binary(bytes) => return Ok(Some(bytes.to_vec())),
            Message::Ping(payload) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Message::Close(_) => return Ok(None),
            _ => {}
        }
    }
}

fn connect_packet(qrcode_id: &str) -> Vec<u8> {
    let mut body = Vec::new();
    put_utf(&mut body, "MQTT");
    body.push(5);
    body.push(0x02); // clean start
    body.extend_from_slice(&KEEPALIVE_SECS.to_be_bytes());
    body.extend(encode_props(
        Some("pass"),
        &[
            ("tmeAppID", "qqmusic"),
            ("business", "management"),
            ("hashTag", qrcode_id),
            ("clientTag", "management.user"),
            ("userID", qrcode_id),
        ],
    ));
    put_utf(&mut body, &client_id());
    frame(0x10, &body)
}

fn subscribe_packet(qrcode_id: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&1u16.to_be_bytes());
    body.extend(encode_props(
        None,
        &[("authorization", "tmelogin"), ("pubsub", "unicast")],
    ));
    put_utf(&mut body, &format!("management.qrcode_login/{qrcode_id}"));
    body.push(0); // QoS 0
    frame(0x82, &body)
}

fn frame(first: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![first];
    put_varint(&mut out, body.len());
    out.extend_from_slice(body);
    out
}

fn encode_props(auth: Option<&str>, user: &[(&str, &str)]) -> Vec<u8> {
    let mut props = Vec::new();
    if let Some(auth) = auth {
        props.push(0x15);
        put_utf(&mut props, auth);
    }
    for (k, v) in user {
        props.push(0x26);
        put_utf(&mut props, k);
        put_utf(&mut props, v);
    }
    let mut out = Vec::new();
    put_varint(&mut out, props.len());
    out.extend(props);
    out
}

fn put_utf(out: &mut Vec<u8>, value: &str) {
    let bytes = value.as_bytes();
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(bytes);
}

fn put_varint(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let mut byte = (value % 128) as u8;
        value /= 128;
        if value > 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<usize, String> {
    let mut value = 0usize;
    let mut multiplier = 1usize;
    for _ in 0..4 {
        if *pos >= data.len() {
            return Err("mqtt varint out of range".to_string());
        }
        let byte = data[*pos];
        *pos += 1;
        value += ((byte & 0x7f) as usize) * multiplier;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        multiplier *= 128;
    }
    Err("mqtt varint too long".to_string())
}

fn read_utf(data: &[u8], pos: &mut usize) -> Result<String, String> {
    if *pos + 2 > data.len() {
        return Err("mqtt utf8 length out of range".to_string());
    }
    let len = u16::from_be_bytes([data[*pos], data[*pos + 1]]) as usize;
    *pos += 2;
    if *pos + len > data.len() {
        return Err("mqtt utf8 body out of range".to_string());
    }
    let value = std::str::from_utf8(&data[*pos..*pos + len])
        .map_err(|_| "mqtt utf8 invalid".to_string())?
        .to_string();
    *pos += len;
    Ok(value)
}

fn decode_packet(data: &[u8]) -> Result<(u8, u8, Vec<u8>), String> {
    if data.len() < 2 {
        return Err("mqtt packet too short".to_string());
    }
    let first = data[0];
    let mut pos = 1;
    let len = read_varint(data, &mut pos)?;
    if pos + len > data.len() {
        return Err("mqtt packet body out of range".to_string());
    }
    Ok((first >> 4, first & 0x0f, data[pos..pos + len].to_vec()))
}

fn parse_connack(body: &[u8]) -> Result<(u8, Option<String>), String> {
    if body.len() < 2 {
        return Err("mqtt connack too short".to_string());
    }
    let code = body[1];
    let mut pos = 2;
    let len = read_varint(body, &mut pos)?;
    let end = pos.saturating_add(len).min(body.len());
    let mut server = None;
    while pos < end {
        let id = body[pos];
        pos += 1;
        if id == 0x1f {
            server = Some(read_utf(body, &mut pos)?);
        } else if id == 0x26 {
            // QQ 音乐把重定向节点放在 user property("server") 里。
            let key = read_utf(body, &mut pos)?;
            let value = read_utf(body, &mut pos)?;
            if key == "server" && !value.is_empty() {
                server = Some(value);
            }
        } else {
            skip_prop(id, body, &mut pos)?;
        }
    }
    Ok((code, server))
}

fn check_suback(body: &[u8]) -> Result<(), String> {
    if body.len() < 2 {
        return Err("mqtt suback too short".to_string());
    }
    let mut pos = 2; // packet id
    let len = read_varint(body, &mut pos)?;
    pos = pos.saturating_add(len).min(body.len());
    if pos >= body.len() {
        return Err("mqtt suback missing reason code".to_string());
    }
    if body[pos] >= 0x80 {
        return Err(format!("mqtt subscribe rejected: {}", body[pos]));
    }
    Ok(())
}

fn parse_publish(flags: u8, body: &[u8]) -> Result<Option<MqttEvent>, String> {
    let mut pos = 0;
    let _topic = read_utf(body, &mut pos)?;
    let qos = (flags >> 1) & 0x03;
    if qos > 0 {
        pos += 2;
    }
    let props_len = read_varint(body, &mut pos)?;
    let props_end = pos.saturating_add(props_len).min(body.len());
    let mut user_props: Vec<(String, String)> = Vec::new();
    while pos < props_end {
        let id = body[pos];
        pos += 1;
        if id == 0x26 {
            let key = read_utf(body, &mut pos)?;
            let value = read_utf(body, &mut pos)?;
            user_props.push((key, value));
        } else {
            skip_prop(id, body, &mut pos)?;
        }
    }
    pos = props_end;
    let payload = &body[pos.min(body.len())..];
    let event_type = user_props
        .iter()
        .find_map(|(k, v)| (k == "type").then_some(v.as_str()));
    let Some(event_type) = event_type else {
        return Ok(None);
    };
    let event = match event_type {
        "scanned" => {
            let info: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
            let scan_user = info.get("scanUser").unwrap_or(&info);
            let user_id = scan_user
                .get("userID")
                .and_then(Value::as_u64)
                .or_else(|| info.get("userID").and_then(Value::as_u64))
                .unwrap_or(0);
            let scaned_time = info
                .get("scanedTime")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let nickname = str_field(scan_user, "nick");
            // 服务端在订阅后会推一条空的 scanned（userID=0、nick 为空），
            // 这不是有人扫码，忽略它，避免界面一打开就显示“已扫码”。
            if user_id == 0 && scaned_time == 0 && nickname.is_none() {
                return Ok(None);
            }
            MqttEvent::Scanned {
                nickname,
                avatar: str_field(scan_user, "logo"),
            }
        }
        "timeout" => MqttEvent::Expired,
        "canceled" => MqttEvent::Canceled,
        "loginFailed" => MqttEvent::LoginFailed,
        "cookies" => {
            let info: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
            let Some(cookies) = info.get("cookies").and_then(Value::as_object) else {
                return Ok(Some(MqttEvent::LoginFailed));
            };
            let Some(music_id) = cookie_value(cookies, "qqmusic_uin") else {
                return Ok(Some(MqttEvent::LoginFailed));
            };
            let Some(music_key) = cookie_value(cookies, "qqmusic_key") else {
                return Ok(Some(MqttEvent::LoginFailed));
            };
            if music_key.is_empty() {
                return Ok(Some(MqttEvent::LoginFailed));
            }
            MqttEvent::Cookies {
                music_id,
                music_key,
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(event))
}

fn str_field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn cookie_value(cookies: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let value = cookies.get(key)?;
    if let Some(raw) = value.as_str() {
        return Some(raw.to_string());
    }
    if let Some(raw) = value.as_u64() {
        return Some(raw.to_string());
    }
    let nested = value.as_object()?.get("value")?;
    if let Some(raw) = nested.as_str() {
        return Some(raw.to_string());
    }
    nested.as_u64().map(|raw| raw.to_string())
}

fn skip_prop(id: u8, data: &[u8], pos: &mut usize) -> Result<(), String> {
    match id {
        0x01 | 0x24 | 0x25 | 0x28 | 0x29 | 0x2a => *pos += 1,
        0x13 | 0x21 | 0x23 => *pos += 2,
        0x02 | 0x11 | 0x18 | 0x27 => *pos += 4,
        0x0b => {
            read_varint(data, pos)?;
        }
        0x03 | 0x08 | 0x12 | 0x15 | 0x1a | 0x1c | 0x1d | 0x1f | 0x22 => {
            read_utf(data, pos)?;
        }
        0x09 => {
            if *pos + 2 > data.len() {
                return Err("mqtt binary property out of range".to_string());
            }
            let len = u16::from_be_bytes([data[*pos], data[*pos + 1]]) as usize;
            *pos += 2 + len;
        }
        0x26 => {
            read_utf(data, pos)?;
            read_utf(data, pos)?;
        }
        _ => return Err(format!("unsupported mqtt property 0x{id:02x}")),
    }
    if *pos > data.len() {
        return Err("mqtt property out of range".to_string());
    }
    Ok(())
}

fn client_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    format!("{millis}{}", rand::random::<u16>() % 10000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn publish_body(event_type: &str, payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        put_utf(&mut body, "management.qrcode_login/test");
        let mut props = Vec::new();
        props.push(0x26);
        put_utf(&mut props, "type");
        put_utf(&mut props, event_type);
        put_varint(&mut body, props.len());
        body.extend(props);
        body.extend_from_slice(payload);
        body
    }

    #[test]
    fn parse_scanned_publish() {
        let body = publish_body(
            "scanned",
            br#"{"scanUser":{"nick":"YinXue","logo":"https://example.com/a.png"}}"#,
        );
        match parse_publish(0, &body).unwrap() {
            Some(MqttEvent::Scanned { nickname, avatar }) => {
                assert_eq!(nickname.as_deref(), Some("YinXue"));
                assert_eq!(avatar.as_deref(), Some("https://example.com/a.png"));
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn ignore_empty_scanned_publish() {
        let body = publish_body(
            "scanned",
            br#"{"scanUser":{"userID":0,"nick":"","logo":""},"scanedTime":0}"#,
        );
        assert!(parse_publish(0, &body).unwrap().is_none());
    }

    #[test]
    fn parse_cookies_publish() {
        let body = publish_body(
            "cookies",
            br#"{"cookies":{"qqmusic_uin":{"value":"10001"},"qqmusic_key":{"value":"Q_H_L_test"}}}"#,
        );
        match parse_publish(0, &body).unwrap() {
            Some(MqttEvent::Cookies {
                music_id,
                music_key,
            }) => {
                assert_eq!(music_id, "10001");
                assert_eq!(music_key, "Q_H_L_test");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[test]
    fn parse_connack_server_redirect() {
        let mut body = vec![0x00, 0x9d];
        let mut props = Vec::new();
        props.push(0x26);
        put_utf(&mut props, "server");
        put_utf(&mut props, "11.168.20.203_29001");
        put_varint(&mut body, props.len());
        body.extend(props);
        let (code, server) = parse_connack(&body).unwrap();
        assert_eq!(code, 0x9d);
        assert_eq!(server.as_deref(), Some("11.168.20.203_29001"));
    }
}
