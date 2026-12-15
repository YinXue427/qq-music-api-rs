#![allow(dead_code)]

//! Cookie 解析、默认值补全与序列化，对应 `util/index.js` + `util/request.js` 的 cookie 部分。

use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use rand::Rng;
use std::sync::OnceLock;

/// 与 JS `encodeURIComponent` 的保留字符集保持一致
const URI_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cookie {
    entries: Vec<(String, String)>,
}

impl Cookie {
    pub fn new() -> Self {
        Self::default()
    }

    /// 解析 `a=1; b=2` 形式的 cookie 字符串；只按第一个等号切分。
    pub fn parse(raw: &str) -> Self {
        let mut cookie = Self::new();
        for item in raw.split(';') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            if let Some(idx) = item.find('=') {
                if idx == 0 {
                    continue;
                }
                let key = item[..idx].trim();
                let value = item[idx + 1..].trim();
                if key.is_empty() {
                    continue;
                }
                cookie.set(key, value);
            }
        }
        cookie
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        if let Some(slot) = self
            .entries
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
        {
            slot.1 = value;
        } else {
            self.entries.push((key.to_string(), value));
        }
    }

    /// 仅当键不存在时写入
    pub fn set_default(&mut self, key: &str, value: impl Into<String>) {
        if self.get(key).is_none() {
            self.set(key, value);
        }
    }

    pub fn remove(&mut self, key: &str) {
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
    }

    #[allow(dead_code)]
    pub fn extend(&mut self, other: &Cookie) {
        for (k, v) in &other.entries {
            self.set(k, v.clone());
        }
    }

    /// URL 编码后拼接，对应上游 `cookieObjToString` / `createHeaderCookie`
    pub fn to_header(&self) -> String {
        self.entries
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}={}",
                    utf8_percent_encode(k, URI_COMPONENT),
                    utf8_percent_encode(v, URI_COMPONENT)
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    }

    /// 转成 JSON 对象，用于 eapi 的 `header` 字段
    pub fn to_json(&self) -> serde_json::Value {
        let mut map = serde_json::Map::new();
        for (k, v) in &self.entries {
            map.insert(k.clone(), serde_json::Value::String(v.clone()));
        }
        serde_json::Value::Object(map)
    }

    #[allow(dead_code)]
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }


}

struct OsProfile {
    os: &'static str,
    appver: &'static str,
    osver: &'static str,
    channel: &'static str,
}

fn os_profile(os: &str) -> OsProfile {
    match os {
        "linux" => OsProfile {
            os: "linux",
            appver: "1.2.1.0428",
            osver: "Deepin 20.9",
            channel: "netease",
        },
        "android" => OsProfile {
            os: "android",
            appver: "8.20.20.231215173437",
            osver: "14",
            channel: "xiaomi",
        },
        "iphone" => OsProfile {
            os: "iPhone OS",
            appver: "9.0.90",
            osver: "16.2",
            channel: "distribution",
        },
        "osx" => OsProfile {
            os: "osx",
            appver: "3.1.10.5100",
            osver: "15.5",
            channel: "netease",
        },
        _ => OsProfile {
            os: "pc",
            appver: "3.1.17.204416",
            osver: "Microsoft-Windows-10-Professional-build-19045-64bit",
            channel: "netease",
        },
    }
}

pub fn current_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn random_hex(len: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| std::char::from_digit(rng.gen_range(0..16), 16).unwrap())
        .collect()
}

fn wnmcid(now_ms: u128) -> String {
    let mut rng = rand::thread_rng();
    let head: String = (0..6)
        .map(|_| (b'a' + rng.gen_range(0..26)) as char)
        .collect();
    format!("{}.{}.01.0", head, now_ms)
}

pub fn device_id() -> &'static str {
    static DEVICE_ID: OnceLock<String> = OnceLock::new();
    DEVICE_ID.get_or_init(|| random_hex(52).to_uppercase())
}

/// 游客 `MUSIC_A`，可由 `register/anonimous` 接口在运行期写入
static ANONYMOUS_TOKEN: OnceLock<std::sync::RwLock<Option<String>>> = OnceLock::new();

fn anonymous_store() -> &'static std::sync::RwLock<Option<String>> {
    ANONYMOUS_TOKEN.get_or_init(|| {
        let initial = std::env::var("NCM_ANONYMOUS_TOKEN")
            .ok()
            .filter(|s| !s.is_empty());
        std::sync::RwLock::new(initial)
    })
}

pub fn anonymous_token() -> Option<String> {
    anonymous_store().read().ok().and_then(|g| g.clone())
}

pub fn set_anonymous_token(token: impl Into<String>) {
    if let Ok(mut guard) = anonymous_store().write() {
        *guard = Some(token.into());
    }
}

/// 从 Set-Cookie 响应头里去掉 `Domain=` 属性，返回可直接回传给客户端的 cookie
pub fn clean_set_cookie(raw: &str) -> String {
    raw.split(';')
        .map(|part| part.trim())
        .filter(|part| !part.is_empty())
        .filter(|part| !part.to_ascii_lowercase().starts_with("domain="))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_render() {
        let c = Cookie::parse("MUSIC_U=abc==; __csrf=xyz; os=pc");
        assert_eq!(c.get("MUSIC_U"), Some("abc=="));
        assert_eq!(c.get("__csrf"), Some("xyz"));
        assert_eq!(c.to_header(), "MUSIC_U=abc%3D%3D; __csrf=xyz; os=pc");
    }

    #[test]
    fn strip_domain_attribute() {
        assert_eq!(
            clean_set_cookie("MUSIC_U=abc; Path=/; Domain=.music.163.com; HttpOnly"),
            "MUSIC_U=abc; Path=/; HttpOnly"
        );
    }
}