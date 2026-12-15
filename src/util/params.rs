//! 请求参数封装：合并 query / body，提供与上游 `query.xxx` 等价取值方式。

use super::cookie::Cookie;
use crate::error::{ApiError, ApiResult};
use serde_json::{Map, Value};

#[derive(Clone, Debug, Default)]
pub struct Params {
    map: Map<String, Value>,
    pub cookie: Cookie,
}

impl Params {
    pub fn new(map: Map<String, Value>, cookie: Cookie) -> Self {
        Self { map, cookie }
    }

    #[allow(dead_code)]
    pub fn raw(&self, key: &str) -> Option<&Value> {
        self.map.get(key)
    }

    pub fn has(&self, key: &str) -> bool {
        self.map
            .get(key)
            .map(|v| !v.is_null() && v.as_str() != Some(""))
            .unwrap_or(false)
    }

    /// 等价于 JS 中把参数塞进模板字符串：数字/布尔会转成字符串
    pub fn s(&self, key: &str) -> Option<String> {
        match self.map.get(key)? {
            Value::Null => None,
            Value::String(s) => {
                if s.is_empty() {
                    None
                } else {
                    Some(s.clone())
                }
            }
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            other => Some(other.to_string()),
        }
    }

    pub fn string(&self, key: &str) -> String {
        self.s(key).unwrap_or_default()
    }

    pub fn string_or(&self, key: &str, default: &str) -> String {
        self.s(key).unwrap_or_else(|| default.to_string())
    }

    /// 必填参数，缺失时返回上游风格的 400
    pub fn req(&self, key: &str) -> ApiResult<String> {
        self.s(key)
            .ok_or_else(|| ApiError::bad_request(format!("缺少必填参数: {}", key)))
    }

    pub fn i64(&self, key: &str) -> Option<i64> {
        match self.map.get(key)? {
            Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
            Value::String(s) => s.trim().parse::<i64>().ok(),
            Value::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn i64_or(&self, key: &str, default: i64) -> i64 {
        self.i64(key).unwrap_or(default)
    }

    /// 对应上游 `toBoolean`：`"true"` / `"1"` 为真
    pub fn bool_or(&self, key: &str, default: bool) -> bool {
        match self.map.get(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) if s.is_empty() => default,
            Some(Value::String(s)) => s == "true" || s == "1",
            Some(Value::Number(n)) => n.as_i64().map(|v| v == 1).unwrap_or(default),
            _ => default,
        }
    }

    pub fn opt_bool(&self, key: &str) -> Option<bool> {
        if self.map.get(key).is_some() {
            Some(self.bool_or(key, false))
        } else {
            None
        }
    }

    /// 逗号 / 空白分隔的 id 列表
    pub fn id_list(&self, key: &str) -> Vec<String> {
        self.string(key)
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }

    #[allow(dead_code)]
    pub fn merge_body(&mut self, body: Map<String, Value>) {
        for (k, v) in body {
            self.map.insert(k, v);
        }
    }
}