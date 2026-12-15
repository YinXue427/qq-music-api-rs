//! 路由注册表：每个业务模块通过 `routes()` 声明自己的路径。

use crate::error::ApiResult;
use crate::util::request::{ApiResponse, AppState};
use crate::util::Params;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

pub type Ctx = Arc<AppState>;
pub type Fut = Pin<Box<dyn Future<Output = ApiResult<ApiResponse>> + Send>>;

#[derive(Clone, Copy)]
pub struct Route {
    pub path: &'static str,
    pub desc: &'static str,
    pub handler: fn(Ctx, Params) -> Fut,
}

impl Route {
    pub const fn new(path: &'static str, desc: &'static str, handler: fn(Ctx, Params) -> Fut) -> Self {
        Self {
            path,
            desc,
            handler,
        }
    }
}
