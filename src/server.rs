//! HTTP 层：路由分发、CORS、Cookie 回传与内置接口文档页。

use crate::error::ApiError;
use crate::modules::{Ctx, Route};
use crate::qq;
use crate::util::cookie::Cookie;
use crate::util::request::{ApiResponse, AppState};
use crate::util::Params;
use axum::body::Body;
use axum::extract::{OriginalUri, Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::any;
use axum::Router;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub fn new_state() -> Arc<AppState> {
    AppState::new()
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let table: Arc<HashMap<&'static str, Route>> = {
        let mut map = HashMap::new();
        for route in qq::routes() {
            map.insert(route.path, route);
        }
        Arc::new(map)
    };

    Router::new()
        .route("/", any(index_page))
        .route("/docs", any(index_page))
        .route("/__ping", any(ping))
        .route("/health", any(ping))
        .fallback(any(dispatch))
        .with_state((state, table))
}

type SharedState = (Arc<AppState>, Arc<HashMap<&'static str, Route>>);

async fn ping() -> Response {
    let body = format!(r#"{{"ok":true,"pid":{}}}"#, std::process::id());
    (
        [(header::CONTENT_TYPE, "application/json")],
        body,
    )
        .into_response()
}

async fn index_page(State((_state, table)): State<SharedState>) -> Response {
    let mut routes: Vec<&Route> = table.values().collect();
    routes.sort_by(|a, b| a.path.cmp(b.path));
    Html(render_index(&routes)).into_response()
}

async fn dispatch(
    State((state, table)): State<SharedState>,
    OriginalUri(uri): OriginalUri,
    req: Request,
) -> Response {
    if req.method() == Method::OPTIONS {
        return empty_with_cors(&state, &req, StatusCode::NO_CONTENT);
    }

    let path = uri.path().to_string();
    let Some(route) = table.get(path.as_str()).copied() else {
        let mut resp = json_response(
            StatusCode::NOT_FOUND,
            json!({ "code": 404, "data": null, "msg": "Not Found" }),
            vec![],
        );
        apply_cors(&state, &req, &mut resp);
        return resp;
    };

    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let raw_cookie = req
        .headers()
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let method = req.method().clone();
    let query_string = uri.query().unwrap_or_default().to_string();
    let body_bytes = axum::body::to_bytes(req.into_body(), usize::MAX)
        .await
        .unwrap_or_default();

    let mut params_map = parse_query(&query_string);
    if method == Method::POST || method == Method::PUT {
        for (k, v) in parse_body(&body_bytes) {
            params_map.insert(k, v);
        }
    }

    // cookie 优先级：body > query > 请求头
    let cookie = resolve_cookie(&params_map, &raw_cookie);
    params_map.remove("cookie");

    let state_for_handler: Ctx = state.clone();
    let params = Params::new(params_map.clone(), cookie);
    let result = (route.handler)(state_for_handler, params).await;

    let no_cookie = matches!(params_map.get("noCookie"), Some(Value::Bool(true)))
        || matches!(params_map.get("noCookie"), Some(Value::String(s)) if s == "true" || s == "1");

    let (status, mut body, cookies) = match result {
        Ok(ApiResponse {
            status,
            body,
            cookies,
        }) => (status, body, cookies),
        Err(ApiError {
            status,
            mut body,
            cookies,
        }) => {
            if body.get("code").and_then(|c| c.as_i64()) == Some(301) {
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("msg".into(), json!("需要登录"));
                }
            }
            (status, body, cookies)
        }
    };
    if body.is_null() {
        body = json!({ "code": status, "data": null });
    }

    let mut resp = json_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        body,
        if no_cookie { vec![] } else { cookies },
    );
    apply_cors_with_origin(&state, origin.as_deref(), &mut resp);
    resp
}

fn resolve_cookie(params: &Map<String, Value>, header_cookie: &str) -> Cookie {
    if let Some(value) = params.get("cookie") {
        match value {
            Value::String(s) if !s.trim().is_empty() => return Cookie::parse(s),
            Value::Object(map) => {
                let mut cookie = Cookie::new();
                for (k, v) in map {
                    if let Some(s) = v.as_str() {
                        cookie.set(k, s);
                    }
                }
                if !cookie.is_empty() {
                    return cookie;
                }
            }
            _ => {}
        }
    }
    if !header_cookie.trim().is_empty() {
        return Cookie::parse(header_cookie);
    }
    Cookie::new()
}

fn parse_query(query: &str) -> Map<String, Value> {
    let mut map = Map::new();
    if query.is_empty() {
        return map;
    }
    if let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(query) {
        for (k, v) in pairs {
            map.insert(k, Value::String(v));
        }
    }
    map
}

fn parse_body(bytes: &[u8]) -> Map<String, Value> {
    if bytes.is_empty() {
        return Map::new();
    }
    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(bytes) {
        return map;
    }
    let text = String::from_utf8_lossy(bytes);
    let mut map = Map::new();
    if let Ok(pairs) = serde_urlencoded::from_str::<Vec<(String, String)>>(&text) {
        for (k, v) in pairs {
            map.insert(k, Value::String(v));
        }
    }
    map
}

fn json_response(status: StatusCode, body: Value, cookies: Vec<String>) -> Response {
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8");
    for cookie in cookies {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            builder = builder.header(header::SET_COOKIE, value);
        }
    }
    builder
        .body(Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn empty_with_cors(state: &AppState, req: &Request, status: StatusCode) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let mut resp = status.into_response();
    apply_cors_with_origin(state, origin.as_deref(), &mut resp);
    resp
}

fn apply_cors(state: &AppState, req: &Request, resp: &mut Response) {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    apply_cors_with_origin(state, origin.as_deref(), resp);
}

fn apply_cors_with_origin(state: &AppState, origin: Option<&str>, resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static("X-Requested-With,Content-Type"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("PUT,POST,GET,DELETE,OPTIONS"),
    );

    let allow = match &state.cors_allow_origin {
        None => Some(origin.unwrap_or("*").to_string()),
        Some(list) => {
            if list.iter().any(|v| v == "*") {
                Some("*".to_string())
            } else {
                origin
                    .filter(|o| list.iter().any(|v| v == o))
                    .map(|o| o.to_string())
            }
        }
    };

    if let Some(value) = allow {
        if let Ok(hv) = HeaderValue::from_str(&value) {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            if value != "*" {
                headers.insert(header::VARY, HeaderValue::from_static("Origin"));
            }
        }
    }
}

fn render_index(routes: &[&Route]) -> String {
    let mut items = String::new();
    let mut last_group = "";
    for route in routes {
        let group = route
            .path
            .trim_start_matches('/')
            .split('/')
            .next()
            .unwrap_or("");
        if group != last_group {
            if !last_group.is_empty() {
                items.push_str("</tbody></table></section>");
            }
            items.push_str(&format!(
                "<section><h2>{}</h2><table><thead><tr><th>接口</th><th>说明</th></tr></thead><tbody>",
                html_escape(group)
            ));
            last_group = group;
        }
        items.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}</td></tr>",
            html_escape(route.path),
            html_escape(route.desc)
        ));
    }
    if !last_group.is_empty() {
        items.push_str("</tbody></table></section>");
    }

    format!(
        r#"<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>QQ 音乐 API (Rust)</title>
<style>
:root{{color-scheme:light dark}}
body{{font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,"PingFang SC",sans-serif;max-width:960px;margin:0 auto;padding:32px 20px 80px;line-height:1.6;color:#1f2328;background:#fff}}
h1{{font-size:24px;margin:0 0 8px}}
p.sub{{color:#666;margin:0 0 28px}}
section{{margin-bottom:28px}}
h2{{font-size:16px;margin:0 0 8px;padding-bottom:6px;border-bottom:1px solid #e5e7eb}}
table{{width:100%;border-collapse:collapse;font-size:14px}}
th{{text-align:left;color:#666;font-weight:500;padding:6px 8px;width:40%}}
td{{padding:6px 8px;border-top:1px solid #f1f2f4;vertical-align:top}}
code{{font-family:ui-monospace,SFMono-Regular,Menlo,monospace;background:#f6f8fa;padding:2px 6px;border-radius:4px}}
footer{{color:#888;font-size:13px;border-top:1px solid #eee;padding-top:16px}}
@media (prefers-color-scheme:dark){{body{{background:#0d1117;color:#e6edf3}}h2{{border-color:#30363d}}td{{border-color:#21262d}}code{{background:#161b22}}p.sub,th,footer{{color:#8b949e}}}}
</style></head>
<body>
<h1>QQ 音乐 API（Rust 重写版）</h1>
<p class="sub">共 {} 个接口 · 支持 GET / POST · 返回结构对齐网易云接口，例如 <code>/cloudsearch?keywords=小半</code>、<code>/lyric/ttml?id=001hs89m3C5p3g</code></p>
{}
<footer>qq-music-api-rs · Milayer QQ 音源后端 · MIT License</footer>
</body></html>"#,
        routes.len(),
        items
    )
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
