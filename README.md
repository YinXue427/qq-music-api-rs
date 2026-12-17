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
| `/personalized`、`/recommend/playlists` | 推荐歌单（歌单广场推荐，登录后更贴近账号口味） |
| `/recommend/songs`、`/user/daily-songs` | 每日 30 首（需要登录 cookie） |
| `/user/guess-you-like` | 猜你喜欢（需要登录 cookie，每次一批 5 首） |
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

### 扫码登录（三条通道）

所有通道共用 `<key>` 和 `/login/qr/check`，出码时用 `channel` 选通道：

| channel | 扫码 App | 有效期 | 实现 |
| --- | --- | --- | --- |
| `app`（默认） | QQ 音乐 App | 900s | `music.login.LoginServer.CreateQRCode` + MQTT over WebSocket 推送 / `GetQRCodeStatus` 轮询 → `Login`（`tmeLoginType=6`） |
| `qq` | 手机 QQ | 120s | QQ 互联 `ptqrshow` → `ptqrlogin` → `check_sig` → `login_jump` → `authorize` → `QQConnectLogin.QQLogin`（`loginType=2`） |
| `wx` | 微信 | 300s | 微信开放平台 `qrconnect` → 长轮询 `lp.open.weixin.qq.com/connect/l/qrconnect` → `LoginServer.Login`（`tmeLoginType=1`） |

| 接口 | 说明 |
| --- | --- |
| `/login/qr/key` | 兼容接口：创建 `app` 通道会话并返回 `unikey` |
| `/login/qr/create?channel=app\|qq\|wx` | 创建对应通道二维码，返回 `key`、`qrimg`（base64 data URL）、`expiresIn`、`tip` |
| `/login/qr/check?key=...` | 轮询状态 |

`/login/qr/check` 的 `code` 三个通道统一：

| code | 含义 |
| --- | --- |
| `801` | 等待扫码 |
| `802` | 已扫码，等待手机确认 |
| `803` | 登录成功，响应带 `cookie`、`nickname`、`avatar` |
| `800` | 二维码已过期（重新 create） |
| `804` | 已取消 |

会话只存在进程内存里，扫码后的轮询都在后端后台任务完成。

#### 三条通道的原理

**QQ 音乐 App（`app`）**：`CreateQRCode`（`tmeAppID=qqmusic`）生成 QQ 音乐授权页二维码，QQ 音乐 App 扫码确认。后端通过 `wss://mu.y.qq.com/ws/handshake` 的 MQTT 推送和 `GetQRCodeStatus` 轮询双通道拿状态，只有拿到 `token` 才调 `Login`（`loginType=6, needCookie=1`）换 Cookie。

**手机 QQ（`qq`）**：走 QQ 互联网页登录（官方「QQ 登录」同一套），不依赖 Node、也不需要浏览器：

1. `GET https://xui.ptlogin2.qq.com/ssl/ptqrshow`（`appid=716027609`, `pt_3rd_aid=100497308`, `daid=383`）拿 PNG 二维码和 `qrsig` Cookie。
2. 后台每 1.6s 调 `ptqrlogin`，带 `ptqrtoken = hash33(qrsig, 0)`：`66` 等待、`67` 已扫码、`65` 过期、`0` 确认（`ptuiCB` 第三个参数是 `check_sig` 地址）。
3. `GET check_sig` → 302 到 `graph.qq.com/oauth2.0/login_jump`，拿到 `p_uin` / `p_skey` / `pt_oauth_token`。
4. `GET login_jump` → `POST graph.qq.com/oauth2.0/authorize`（`g_tk=hash33(p_skey, 5381)`、随机 `state`、`client_id=100497308`）→ 302 到 `y.qq.com/portal/wx_redirect.html?code=...`。
5. `POST u.y.qq.com/cgi-bin/musicu.fcg`，模块 `QQConnectLogin.LoginServer`，方法 `QQLogin`，`param={code}`，拿到 `musicid` / `musickey`（`loginType=2`）。

**微信（`wx`）**：走 QQ 音乐网页端「微信登录」用的微信开放平台 OAuth，appid 和回调是网页公开值，不需要自己申请应用：

1. `GET https://open.weixin.qq.com/connect/qrconnect`（`appid=wx48db31d50e334801`、`scope=snsapi_login`、`redirect_uri=https://y.qq.com/portal/wx_redirect.html?login_type=2&surl=https://y.qq.com/`）从页面里取 `uuid`。
2. `GET https://open.weixin.qq.com/connect/qrcode/{uuid}` 取二维码图片。
3. 后台长轮询 `https://lp.open.weixin.qq.com/connect/l/qrconnect?uuid=...`，解析 `window.wx_errcode=...;window.wx_code='...'`：`408` 等待、`404` 已扫码（之后带 `last=404`）、`405` 确认、`402` 过期、`403` 取消。
4. `POST https://u.y.qq.com/cgi-bin/musicu.fcg`，模块 `music.login.LoginServer`，方法 `Login`，`param={code, strAppid}`，`comm` 带 `tmeLoginType=1`，换回 `musicid` / `musickey`。

**Cookie 里为什么要带 `tmeLoginType`**：QQ 音乐按账号来源校验这个字段，QQ 音乐 App 是 `6`，手机 QQ 是 `2`，微信是 `1`。后续业务请求会在 `comm` 里带同一个值，带错会被上游拒绝。三条通道统一生成：

```
uin=<id>; qqmusic_uin=<id>; qqmusic_key=<key>; qm_keyst=<key>; tmeLoginType=<1|2|6>
```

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
   ├─ qr.rs         三通道扫码登录（QQ 音乐 App / 手机 QQ / 微信）与会话
   └─ mqtt.rs       MQTT over WebSocket 推送监听
```

## 部署

- **本机 / 自建**：`qq-music-api-rs` 默认监听 `0.0.0.0:3000`，前面可挂 nginx 反代并加限流。
- **Serverless / 容器**：`build_router(new_state())` 返回标准 `axum::Router`，可挂到任意支持 axum 的运行时。
- **桌面端内嵌**：Milayer 桌面版把同一份 `qq/` 代码编译进内置后端，固定监听 `127.0.0.1:17890`，设置里切换音源为「QQ 音乐」即可，无需单独启动本服务。

## 已知限制

- VIP / 付费歌曲的播放地址受 QQ 音乐版权策略限制，可能返回空 URL；搜索、歌词、歌单等元数据不受影响。
- 扫码登录三条通道均需真实 App 扫码确认，仓库不内置测试账号，因此没有自动化端到端登录测试；本地已用真实 App 扫码验证可用。
- 上游偶发超时（503），客户端重试即可。

## License

MIT
