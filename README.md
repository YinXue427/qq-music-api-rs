# qq-music-api-rs

Milayer 的 **QQ 音乐后端**，用 Rust 重写。接口路径和返回结构对齐网易云版 `ncm-api-rs`，前端只要改一个 `source=qq`，搜索、播放、歌词、歌单、登录都能复用同一套调用。

- 无 Node / Python 运行时，单个二进制即可启动
- 签名、Cookie、扫码登录、MQTT 推送、QRC→TTML 全部在 Rust 内完成
- 同时是桌面端 `backend/src/qq/` 的源码来源，桌面内嵌版和本仓库接口保持一致

## 快速开始

```bash
cargo build --release
PORT=3000 ./target/release/qq-music-api-rs
```

打开 `http://127.0.0.1:3000/` 可以看到带说明的接口列表。

```bash
# 搜索
curl "http://127.0.0.1:3000/cloudsearch?keywords=小半"

# 播放地址（免费歌返回直链，VIP 歌受版权限制可能为空）
curl "http://127.0.0.1:3000/song/url?id=001hs89m3C5p3g&level=exhigh"

# 逐字歌词（QRC 解密后转 TTML）
curl "http://127.0.0.1:3000/lyric/ttml?id=001hs89m3C5p3g"
```

### 环境变量

| 变量 | 默认 | 说明 |
| --- | --- | --- |
| `PORT` | `3000` | 监听端口 |
| `HOST` | `0.0.0.0` | 监听地址，本机用可设 `127.0.0.1` |
| `CORS_ALLOW_ORIGIN` | 回显 Origin | 逗号分隔白名单，`*` 表示全放 |
| `QQ_TIMEOUT` | `30` | 上游请求总超时（秒） |

### Docker

```bash
docker build -t qq-music-api-rs .
docker run --rm -p 3000:3000 qq-music-api-rs
```

## 接口

所有接口支持 `GET` / `POST`。登录态通过 `cookie` 参数（query 或 body）或 `Cookie` 请求头传入，登录成功时响应里也会带 `cookie` 字段。

### 搜索与歌曲

| 接口 | 说明 |
| --- | --- |
| `/cloudsearch`、`/search` | 搜索歌曲（`keywords`、`limit`、`offset`） |
| `/search/suggest` | 搜索建议 |
| `/song/detail` | 歌曲详情（`ids` 逗号分隔） |
| `/song/url`、`/song/url/v1` | 播放地址（`id`、`level=standard/higher/exhigh/lossless/hires`） |
| `/lyric`、`/lyric/new` | LRC 歌词 |
| `/lyric/ttml` | 逐字 TTML 歌词（QRC 解密转换，见下） |

### 歌单、推荐、榜单

| 接口 | 说明 |
| --- | --- |
| `/toplist` | 榜单 |
| `/personalized` | 推荐歌单 |
| `/recommend/songs` | 每日推荐（需要登录 cookie） |
| `/playlist/detail` | 歌单详情（`id`） |
| `/playlist/track/all` | 歌单歌曲（`id`、`limit`、`offset`） |
| `/album` | 专辑详情 |
| `/artist/detail`、`/artists`、`/artist/album`、`/artist/mv` | 歌手资料、热歌、专辑、MV |
| `/mv/url` | MV 地址 |
| `/simi/song` | 相似歌曲 |

### 账号

| 接口 | 说明 |
| --- | --- |
| `/login/status`、`/user/account` | 登录状态 / 账号信息 |
| `/user/playlist` | 用户歌单 |
| `/likelist`、`/like` | 喜欢列表 / 喜欢歌曲 |
| `/playlist/subscribe` | 收藏歌单 |
| `/artist/sub`、`/artist/sublist` | 关注歌手 / 关注列表 |

### 扫码登录

| 接口 | 说明 |
| --- | --- |
| `/login/qr/key` | 只创建会话并返回 `unikey`（兼容旧版） |
| `/login/qr/create` | 创建二维码，返回 `key`、`qrimg`（base64 data URL）、`expiresIn` |
| `/login/qr/check?key=...` | 轮询状态 |

`/login/qr/check` 的 `code` 与上游约定一致：

| code | 含义 |
| --- | --- |
| `801` | 等待扫码 |
| `802` | 已扫码，等待手机确认 |
| `803` | 登录成功，响应带 `cookie`、`nickname`、`avatar` |
| `800` | 二维码已过期 |
| `804` | 已取消 |

二维码内容是 QQ 音乐的授权页，**QQ 音乐 App、QQ、微信** 扫同一个码都能确认。会话默认 15 分钟过期，存在进程内存里，不落盘。

## QQ 音乐接口是怎么调通的

QQ 音乐网页端没有公开 REST API，本仓库复刻的是网页端对 `https://u.y.qq.com/cgi-bin/musics.fcg` 的调用：

1. **请求体**：`{ comm, result }`，`result` 里带 `module` + `method` + `param`，一次可批量多个 `req_N`。
2. **签名**：对请求体 JSON 做 SHA-1，按固定下标取字符、与 20 字节盐异或、Base64 去符号后拼成 `zzc...`，放在 URL 的 `sign=` 上；`comm` 里还会带 `g_tk`（`hash33`）和随机 `guid`。
3. **响应**：`result/data` 是业务数据；`result/code != 0` 或顶层 `code != 0` 视为上游错误。
4. **字段映射**（`src/qq/map.rs`）：把 QQ 的 `mid` / `al` / `ar` / `dt` / `fee` 等映射成网易云形状，`id` = songmid，额外保留 `qqid`（歌曲数字 ID）和 `publishTime`；封面拼 `https://y.gtimg.cn/music/photo_new/T002R300x300M000{album_mid}.jpg`。
5. **播放地址**（`song/url`）：调 `music.vkey.GetVkey` 的 `UrlGetVkey`，按 `level` 选择文件名前缀（`lossless/hires` 取 `F000`/`M800`，`exhigh` 取 `M800`/`M500`，其余取 `M500`，并追加 `RS02{id}.mp3` 试听），取第一个非空 `purl` 拼成 `https://isure.stream.qqmusic.qq.com/...`。VIP 歌曲受版权限制可能拿不到地址。

## 扫码登录流程（`src/qq/qr.rs` + `src/qq/mqtt.rs`）

```
前端                  后端                        QQ 音乐
 │  GET /login/qr/create │                          │
 │ ─────────────────────►│ music.login.LoginServer  │
 │                       │ CreateQRCode ───────────►│
 │  ◄── key + qrimg ─────│ ◄── qrcodeID + base64 ───│
 │                       │ 内存建会话 + 拉起 MQTT 推送
 │  GET /login/qr/check  │ GetQRCodeStatus 轮询 ────►│
 │ ─────────────────────►│                          │
 │  ◄── 801/802/803 ─────│ token 到手后调 Login ────►│
 │                       │ ◄── Cookie + 昵称/头像 ──│
```

- **双通道状态**：MQTT over WebSocket 推送扫码事件（`Scanned` / `Expired` / `Canceled` / `Cookies`），同时 `/login/qr/check` 会兜底轮询 `GetQRCodeStatus`；MQTT 已推送 `scanned` 时不会被轮询结果覆盖回等待。
- **换 Cookie**：只有拿到 `token` 才调用 `Login`（`loginType=6, needCookie=1`），避免部分账号“已扫码但 token 为空”提前失败。
- **无状态**：Cookie 只存在响应与内存会话里，进程重启后需要重新扫码。

## QRC → TTML 逐字歌词（`/lyric/ttml`）

QQ 没有公开返回 TTML 的接口，但 `GetPlayLyricInfo` 支持返回加密的 QRC（逐字时间轴）：

1. 用 `crypt: 1, qrc: 1, songMID: <songmid>, type: 0` 调 `music.musichallSong.PlayLyricInfo.GetPlayLyricInfo`，拿到 DES 加密的 QRC 密文。
2. `lyrics-helper` 解密 QRC 并解析 XML，得到每行、每个字的起止时间。
3. 仓库自己实现 `qrc_to_ttml`，输出 Apple Music 风格的 TTML：`<tt ... itunes:timing="Word">`，每个字一个 `<span begin end>`，时间保留 3 位小数，并做 XML 转义。
4. 过滤制作名单行（作词/作曲/编曲/制作人/混音/母带等）和开头 1 秒内的“歌名 - 歌手”行。

```bash
curl "http://127.0.0.1:3000/lyric/ttml?id=001hs89m3C5p3g"
# { "code": 200, "format": "ttml", "ttml": "<tt ...>" }
```

有 QRC 但解析失败或为空时返回 `404`。桌面端在前端 `lyrics-engine.js` 里还有 `amll-ttml-db` 第三方词库作为兜底。

## 项目结构

```
src/
├─ main.rs          二进制入口：读 PORT/HOST，启动 axum
├─ lib.rs           库导出，可挂 serverless
├─ server.rs        路由分发、CORS、Cookie 回传、内置接口页
├─ error.rs         ApiError / ApiResult
├─ modules/mod.rs   Ctx、Route 定义
├─ util/
│  ├─ request.rs    AppState（reqwest 客户端 + CORS 白名单）、ApiResponse
│  ├─ cookie.rs     Cookie 解析与拼接
│  └─ params.rs     参数读取与类型转换
└─ qq/
   ├─ mod.rs        路由表 + 搜索/歌曲/歌单/推荐等处理器 + QRC→TTML
   ├─ client.rs     musics.fcg 签名与请求、Cookie 头
   ├─ map.rs        QQ 原始字段 → 网易云形状
   ├─ qr.rs         扫码登录会话
   └─ mqtt.rs       MQTT over WebSocket 推送监听
```

## 部署

- **本机 / 自建**：`qq-music-api-rs` 默认监听 `0.0.0.0:3000`，前面可挂 nginx 反代并加限流。
- **Serverless / 容器**：`build_router(new_state())` 返回标准 `axum::Router`，可挂到任意支持 axum 的运行时。
- **桌面端内嵌**：Milayer 桌面版把同一份 `qq/` 代码编译进内置后端，固定监听 `127.0.0.1:17890`，设置里切换音源为「QQ 音乐」即可，无需单独启动本服务。

## 已知限制

- VIP / 付费歌曲的播放地址受 QQ 音乐版权策略限制，可能返回空 URL；搜索、歌词、歌单等元数据不受影响。
- 扫码登录的完整成功流程需要真实 QQ / 微信 / QQ 音乐 App 扫码确认；二维码、轮询与状态码已实现，仓库内没有可用的测试账号，因此未提供自动化端到端登录测试。
- 上游偶发超时（503），客户端重试即可。

## License

MIT
