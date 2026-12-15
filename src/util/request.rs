//! 最小化的共享状态与响应结构。
//!
//! 桌面端的 `backend` 里还带着网易云那套加密代理，所以 `AppState` 很重；
//! QQ 服务自身只需要一个复用的 `reqwest::Client` 和 CORS 白名单。

use serde_json::Value;

#[derive(Clone)]
pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
    pub cookies: Vec<String>,
}

impl ApiResponse {
    pub fn ok(body: Value) -> Self {
        Self {
            status: 200,
            body,
            cookies: Vec::new(),
        }
    }

    pub fn with_cookies(mut self, cookies: Vec<String>) -> Self {
        self.cookies = cookies;
        self
    }
}

/// 优先解析 IPv4：国内域名常只挂 AAAA 或 IPv6 不可达，走系统顺序会偶发 connect error。
struct PreferIpv4;

impl reqwest::dns::Resolve for PreferIpv4 {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let host = name.as_str().to_string();
            let addrs = tokio::net::lookup_host((host.as_str(), 0)).await?;
            let (mut v4, mut v6) = (Vec::new(), Vec::new());
            for addr in addrs {
                if addr.is_ipv4() {
                    v4.push(addr);
                } else {
                    v6.push(addr);
                }
            }
            v4.extend(v6);
            Ok(Box::new(v4.into_iter()) as Box<dyn Iterator<Item = std::net::SocketAddr> + Send>)
        })
    }
}

pub struct AppState {
    pub http: reqwest::Client,
    pub cors_allow_origin: Option<Vec<String>>,
}

impl AppState {
    pub fn new() -> std::sync::Arc<Self> {
        let timeout = std::env::var("QQ_TIMEOUT")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(30);
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .timeout(std::time::Duration::from_secs(timeout))
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64)")
            .dns_resolver(std::sync::Arc::new(PreferIpv4))
            .build()
            .expect("build reqwest client");
        let cors = std::env::var("CORS_ALLOW_ORIGIN").ok().map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        });
        std::sync::Arc::new(Self {
            http,
            cors_allow_origin: cors,
        })
    }
}
