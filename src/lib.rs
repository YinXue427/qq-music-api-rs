//! QQ 音乐后端（Rust 重写版）。
//!
//! 接口路径与返回结构对齐桌面端 `ncm-api-rs`，方便 Milayer 在设置里直接切换音源。
//! 独立部署时用 `qq-music-api-rs` 二进制启动，也可作为库挂到 serverless。

pub mod error;
pub mod modules;
pub mod qq;
pub mod server;
pub mod util;
