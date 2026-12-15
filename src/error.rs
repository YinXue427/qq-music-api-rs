//! 与上游模块的 reject 结构一致：`{ status, body, cookie }`。

use serde_json::{json, Value};
use std::fmt;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub body: Value,
    pub cookies: Vec<String>,
}

pub type ApiResult<T> = Result<T, ApiError>;

impl ApiError {
    pub fn new(status: u16, body: Value) -> Self {
        Self {
            status,
            body,
            cookies: Vec::new(),
        }
    }

    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(400, json!({ "code": 400, "msg": msg.into() }))
    }

    pub fn upstream(msg: impl Into<String>) -> Self {
        Self::new(502, json!({ "code": 502, "msg": msg.into() }))
    }

    #[allow(dead_code)]
    pub fn missing_field(field: &str) -> Self {
        Self::new(
            200,
            json!({ "code": 200, "data": null, "msg": format!("缺少 {} 参数", field) }),
        )
    }

    #[allow(dead_code)]
    pub fn with_cookies(mut self, cookies: Vec<String>) -> Self {
        self.cookies = cookies;
        self
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "status {}: {}", self.status, self.body)
    }
}

impl std::error::Error for ApiError {}

impl From<reqwest::Error> for ApiError {
    fn from(err: reqwest::Error) -> Self {
        let mut message = format!("{:?}", err);
        let mut source = std::error::Error::source(&err);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        ApiError::upstream(message)
    }
}

impl From<serde_json::Error> for ApiError {
    fn from(err: serde_json::Error) -> Self {
        ApiError::new(500, json!({ "code": 500, "msg": err.to_string() }))
    }
}