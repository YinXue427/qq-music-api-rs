//! QQ 音乐音源：保持与网易云后端一致的路径，客户端只切音源，不改调用方式。
//!
//! 数据接口参考了公开的 QQ 音乐 Web 协议，并用 Rust 重新实现；
//! 没有引入 Node 运行时，也没有把上游返回结构直接透传给客户端。

mod client;
mod map;
mod mqtt;
mod qr;

use crate::error::{ApiError, ApiResult};
use crate::modules::{Ctx, Route};
use crate::util::request::ApiResponse;
use crate::util::Params;
use base64::Engine;
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

macro_rules! r {
    ($path:literal, $desc:literal, $handler:path) => {
        Route::new($path, $desc, |c, p| Box::pin($handler(c, p)))
    };
}

pub fn routes() -> Vec<Route> {
    vec![
        r!("/cloudsearch", "QQ 搜索", cloudsearch),
        r!("/search", "QQ 搜索（兼容）", cloudsearch),
        r!("/search/suggest", "QQ 搜索建议", suggest),
        r!("/song/detail", "QQ 歌曲详情", song_detail),
        r!("/song/url", "QQ 播放地址", song_url),
        r!("/song/url/v1", "QQ 播放地址（音质）", song_url),
        r!("/lyric", "QQ 歌词", lyric),
        r!("/lyric/new", "QQ 歌词（新）", lyric),
        r!("/lyric/ttml", "QQ TTML 歌词", lyric_ttml),
        r!("/toplist", "QQ 榜单", toplist),
        r!("/personalized", "QQ 推荐歌单", personalized),
        r!("/recommend/playlists", "QQ 推荐歌单广场", recommend_playlists),
        r!("/recommend/songs", "QQ 每日推荐", recommend_songs),
        r!("/user/daily-songs", "QQ 每日30首", daily_songs),
        r!("/user/guess-you-like", "QQ 猜你喜欢", guess_you_like),
        r!("/playlist/detail", "QQ 歌单详情", playlist_detail),
        r!("/playlist/track/all", "QQ 歌单歌曲", playlist_tracks),
        r!("/album", "QQ 专辑", album_detail),
        r!("/artist/detail", "QQ 歌手资料", artist_detail),
        r!("/artists", "QQ 歌手热歌", artists),
        r!("/artist/album", "QQ 歌手专辑", artist_albums),
        r!("/artist/mv", "QQ 歌手 MV", artist_mvs),
        r!("/mv/url", "QQ MV 地址", mv_url),
        r!("/simi/song", "QQ 相似歌曲", similar_songs),
        r!("/login/status", "QQ 登录状态", login_status),
        r!("/user/account", "QQ 账号", login_status),
        r!("/user/playlist", "QQ 用户歌单", user_playlists),
        r!("/likelist", "QQ 喜欢列表", like_list),
        r!("/like", "QQ 喜欢", like),
        r!("/playlist/subscribe", "QQ 收藏歌单", subscribe),
        r!("/artist/sub", "QQ 关注歌手", artist_sub),
        r!("/artist/sublist", "QQ 关注歌手列表", artist_sublist),
        r!("/login/qr/key", "QQ 扫码登录", qr::qr_key),
        r!("/login/qr/create", "QQ 扫码登录", qr::qr_create),
        r!("/login/qr/check", "QQ 扫码登录", qr::qr_check),
    ]
}


fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn search_id() -> String {
    // 只用于 QQ 搜索的去重 id，和网易云无关。
    format!("{}{:04}", now_ms(), rand::random::<u16>() % 10000)
}

async fn post(st: &Ctx, p: &Params, body: Value) -> ApiResult<Value> {
    client::post(st.as_ref(), body, &p.cookie).await
}

fn check_qq(v: &Value) -> ApiResult<()> {
    if let Some(code) = v.get("code").and_then(Value::as_i64) {
        if code != 0 {
            return Err(ApiError::upstream(format!(
                "QQ Music 返回错误码 {}：{}",
                code,
                v.get("msg").and_then(Value::as_str).unwrap_or("")
            )));
        }
    }
    if let Some(result) = v.get("result") {
        if let Some(code) = result.get("code").and_then(Value::as_i64) {
            if code != 0 {
                return Err(ApiError::upstream(format!(
                    "QQ Music 返回错误码 {}",
                    code
                )));
            }
        }
    }
    Ok(())
}

fn body_data(v: &Value) -> &Value {
    v.pointer("/result/data/body")
        .or_else(|| v.pointer("/result/data"))
        .unwrap_or(&Value::Null)
}

fn arr_at<'a>(v: &'a Value, path: &str) -> &'a [Value] {
    v.pointer(path)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

fn ncm_song_with_artists(song: Value) -> Value {
    // 搜索建议的渲染器读的是 artists / album，而正式列表读 ar / al。
    // 保留两套字段，避免前端为了 QQ 再分叉一套结构。
    let mut out = song;
    if let Some(obj) = out.as_object_mut() {
        let ar = obj.get("ar").cloned().unwrap_or_else(|| json!([]));
        let al = obj.get("al").cloned().unwrap_or_else(|| json!({}));
        obj.insert("artists".into(), ar);
        obj.insert("album".into(), al);
    }
    out
}

async fn search_raw(
    st: &Ctx,
    p: &Params,
    keywords: &str,
    qq_type: i64,
    limit: i64,
    page: i64,
) -> ApiResult<Value> {
    let body = json!({
        "result": {
            "method": "DoSearchForQQMusicDesktop",
            "module": "music.search.SearchCgiService",
            "param": {
                "grp": 0,
                "num_per_page": limit.max(1).min(50),
                "page_num": page.max(1),
                "query": keywords,
                "search_type": qq_type,
                "searchid": search_id(),
            }
        }
    });
    let v = post(st, p, body).await?;
    check_qq(&v)?;
    Ok(v)
}

async fn cloudsearch(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let keywords = p.req("keywords")?;
    let kind = p.i64_or("type", 1);
    let limit = p.i64_or("limit", 30);
    let offset = p.i64_or("offset", 0);
    let qq_type = match kind {
        100 => 1,
        10 => 2,
        1000 => 3,
        1004 => 4,
        _ => 0,
    };
    let page = offset / limit.max(1) + 1;
    let v = search_raw(&st, &p, &keywords, qq_type, limit, page).await?;
    if p.bool_or("raw", false) {
        return Ok(ApiResponse::ok(v));
    }
    let data = body_data(&v);
    let result = match kind {
        100 => {
            let artists: Vec<Value> = arr_at(data, "/singer/list")
                .iter()
                .map(map::artist)
                .collect();
            json!({ "artists": artists, "artistCount": artists.len() })
        }
        10 => {
            let albums: Vec<Value> = arr_at(data, "/album/list")
                .iter()
                .map(map::album)
                .collect();
            json!({ "albums": albums, "albumCount": albums.len() })
        }
        1000 => {
            let playlists: Vec<Value> = arr_at(data, "/songlist/list")
                .iter()
                .map(|x| map::playlist(x, "dissname", "imgurl"))
                .collect();
            json!({ "playlists": playlists, "playlistCount": playlists.len() })
        }
        1004 => {
            let mvs: Vec<Value> = arr_at(data, "/mv/list").iter().map(map::mv).collect();
            json!({ "mvs": mvs, "mvCount": mvs.len() })
        }
        _ => {
            let songs: Vec<Value> = arr_at(data, "/song/list").iter().map(map::song).collect();
            json!({ "songs": songs, "songCount": songs.len() })
        }
    };
    Ok(ApiResponse::ok(json!({ "code": 200, "result": result })))
}

async fn suggest(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let keywords = p.req("keywords")?;
    let (songs, artists, albums) = tokio::join!(
        search_raw(&st, &p, &keywords, 0, 4, 1),
        search_raw(&st, &p, &keywords, 1, 3, 1),
        search_raw(&st, &p, &keywords, 2, 3, 1),
    );
    let mut out = Map::new();
    if let Ok(v) = songs {
        let list: Vec<Value> = arr_at(body_data(&v), "/song/list")
            .iter()
            .map(map::song)
            .map(ncm_song_with_artists)
            .collect();
        out.insert("songs".into(), Value::Array(list));
    }
    if let Ok(v) = artists {
        let list: Vec<Value> = arr_at(body_data(&v), "/singer/list")
            .iter()
            .map(map::artist)
            .collect();
        out.insert("artists".into(), Value::Array(list));
    }
    if let Ok(v) = albums {
        let list: Vec<Value> = arr_at(body_data(&v), "/album/list")
            .iter()
            .map(map::album)
            .collect();
        out.insert("albums".into(), Value::Array(list));
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "result": out })))
}

async fn song_detail(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let ids = p.id_list("ids");
    if ids.is_empty() {
        return Ok(ApiResponse::ok(json!({ "code": 200, "songs": [] })));
    }
    let body = json!({
        "result": {
            "module": "music.trackInfo.UniformRuleCtrl",
            "method": "CgiGetTrackInfo",
            "param": {
                "types": [0],
                "modify_stamp": [0],
                "ctx": 0,
                "client": 1,
                "mids": ids,
            }
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let songs: Vec<Value> = arr_at(body_data(&v), "/tracks")
        .iter()
        .map(map::song)
        .collect();
    Ok(ApiResponse::ok(json!({ "code": 200, "songs": songs })))
}

fn quality_level(raw: &str) -> &'static str {
    match raw {
        "standard" => "standard",
        "higher" => "higher",
        "lossless" => "lossless",
        "hires" => "hires",
        _ => "exhigh",
    }
}

async fn song_url(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let level = quality_level(&p.string_or("level", "exhigh"));
    let prefixes: &[&str] = match level {
        "lossless" | "hires" => &["F000", "M800", "M500"],
        "exhigh" => &["M800", "M500"],
        "higher" => &["M500"],
        _ => &["M500"],
    };
    let mut filenames = Vec::new();
    let mut mids = Vec::new();
    for prefix in prefixes {
        filenames.push(format!("{}{}{}.{}", prefix, id, id, if *prefix == "F000" { "flac" } else { "mp3" }));
        mids.push(id.clone());
    }
    filenames.push(format!("RS02{}.mp3", id));
    mids.push(id.clone());
    let mut songtype = vec![0; filenames.len()];
    if let Some(last) = songtype.last_mut() {
        *last = 1;
    }
    let body = json!({
        "result": {
            "method": "UrlGetVkey",
            "module": "music.vkey.GetVkey",
            "param": {
                "uin": client::qq_uin(&p.cookie),
                "filename": filenames,
                "guid": client::guid(),
                "songmid": mids,
                "songtype": songtype,
                "ctx": 0,
            }
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let infos = v
        .pointer("/result/data/midurlinfo")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let picked = infos
        .iter()
        .find(|x| x.get("purl").and_then(Value::as_str).map(|s| !s.is_empty()).unwrap_or(false))
        .or_else(|| infos.first());
    let (url, br, size) = match picked {
        Some(x) => {
            let purl = x.get("purl").and_then(Value::as_str).unwrap_or("");
            let url = if purl.is_empty() {
                String::new()
            } else if purl.starts_with("http") {
                purl.to_string()
            } else {
                format!("https://isure.stream.qqmusic.qq.com/{}", purl.trim_start_matches('/'))
            };
            let filename = x.get("filename").and_then(Value::as_str).unwrap_or("");
            let br = if filename.starts_with("F000") {
                999000
            } else if filename.starts_with("M800") {
                320000
            } else {
                128000
            };
            (url, br, 0)
        }
        None => (String::new(), 0, 0),
    };
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": [{
            "id": id,
            "url": url,
            "br": br,
            "size": size,
            "level": level,
            "encode": if level == "lossless" || level == "hires" { "flac" } else { "mp3" },
        }]
    })))
}

fn decode_b64(s: &str) -> String {
    let s = s.trim();
    if s.is_empty() {
        return String::new();
    }
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .unwrap_or_else(|| s.to_string())
}

async fn lyric(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let body = json!({
        "result": {
            "method": "GetPlayLyricInfo",
            "module": "music.musichallSong.PlayLyricInfo",
            "param": {
                "crypt": 0,
                "roma": 0,
                "songMID": id,
                "trans": 1,
                "type": 0,
            }
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let data = body_data(&v);
    let lyric = decode_b64(data.get("lyric").and_then(Value::as_str).unwrap_or(""));
    let trans = decode_b64(data.get("trans").and_then(Value::as_str).unwrap_or(""));
    let lyric = if lyric.trim().is_empty() {
        "[00:00.00] 暂无歌词".to_string()
    } else {
        lyric
    };
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "lrc": { "version": 1, "lyric": lyric },
        "tlyric": { "version": 1, "lyric": trans },
        "romalrc": { "version": 1, "lyric": "" },
        "yrc": { "version": 1, "lyric": "" },
    })))
}


fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn ttml_sec(ms: i32) -> String {
    format!("{:.3}", (ms.max(0) as f64) / 1000.0)
}

/// QRC 会把「词：xxx / 曲：xxx / 编曲：xxx」和标题行也当作歌词行，
/// 这些不适合出现在播放页，转换 TTML 时剔除。
fn is_credit_line(text: &str, start_ms: i32) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    const PREFIXES: [&str; 15] = [
        "词：", "曲：", "作词：", "作曲：", "编曲：", "制作人：", "吉他：", "贝斯：",
        "和声：", "录音：", "混音：", "母带：", "监制：", "出品：", "OP：",
    ];
    if PREFIXES.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    // 第一行「歌名 - 歌手」；只对开头 1 秒内的行生效，避免误伤正常歌词。
    start_ms < 1000 && t.contains(" - ") && t.chars().count() <= 60
}

/// 把 QQ QRC 解析结果转成 Apple Music / AMLL 使用的 TTML。
///
/// QRC 的每一行带行级起止时间，行内每个字带字级起止时间；
/// TTML 的 `<p>` 承接行，`<span>` 承接字，正好一一对应。
fn qrc_to_ttml(data: &lyrics_helper::LyricsData) -> Option<String> {
    use lyrics_helper::LineInfo;

    let lines = data.lines.as_ref()?;
    let mut out = String::from(
        r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xmlns:tts="http://www.w3.org/ns/ttml#styling" xmlns:amll="http://www.example.com/ns/amll" itunes:timing="Word"><head><metadata><ttm:agent type="person" xml:id="v1"/></metadata></head>"#,
    );
    let mut body = String::new();
    let mut body_end = 0i32;
    let mut line_no = 0usize;

    for line in lines {
        let (syllables, start_time, end_time) = match line {
            LineInfo::Syllable {
                syllables,
                start_time,
                end_time,
                ..
            }
            | LineInfo::FullSyllable {
                syllables,
                start_time,
                end_time,
                ..
            } => (syllables, *start_time, *end_time),
            _ => continue,
        };
        let start = start_time.unwrap_or_else(|| {
            syllables
                .first()
                .map(lyrics_helper::SyllableItem::start_time)
                .unwrap_or(0)
        });
        let end = end_time.unwrap_or_else(|| {
            syllables
                .last()
                .map(lyrics_helper::SyllableItem::end_time)
                .unwrap_or(start)
        });
        if end <= start {
            continue;
        }
        let line_text: String = syllables
            .iter()
            .flat_map(|item| item.parts())
            .map(|part| part.text.as_str())
            .collect();
        if is_credit_line(&line_text, start) {
            continue;
        }
        line_no += 1;
        body_end = body_end.max(end);
        body.push_str(&format!(
            r#"<p itunes:key="L{}" begin="{}" end="{}" ttm:agent="v1">"#,
            line_no,
            ttml_sec(start),
            ttml_sec(end)
        ));
        for item in syllables {
            for part in item.parts() {
                if part.text.is_empty() {
                    continue;
                }
                let ps = part.start_time.max(0);
                let pe = part.end_time.max(ps + 1);
                body.push_str(&format!(
                    r#"<span begin="{}" end="{}">{}</span>"#,
                    ttml_sec(ps),
                    ttml_sec(pe),
                    xml_escape(&part.text)
                ));
            }
        }
        body.push_str("</p>");
    }

    if body.is_empty() {
        return None;
    }
    out.push_str(&format!(
        r#"<body dur="{}"><div begin="0.000" end="{}">{}</div></body></tt>"#,
        ttml_sec(body_end),
        ttml_sec(body_end),
        body
    ));
    Some(out)
}

async fn lyric_ttml(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let body = json!({
        "result": {
            "method": "GetPlayLyricInfo",
            "module": "music.musichallSong.PlayLyricInfo",
            "param": {
                "crypt": 1,
                "qrc": 1,
                "roma": 0,
                "songMID": id,
                "trans": 0,
                "type": 0,
            }
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let data = body_data(&v);
    let cipher = data.get("lyric").and_then(Value::as_str).unwrap_or("").trim();
    if cipher.is_empty() {
        return Err(ApiError::new(404, json!({ "code": 404, "msg": "QQ 暂无 QRC 歌词" })));
    }

    let decrypted = lyrics_helper::decrypt_qrc(cipher)
        .ok_or_else(|| ApiError::upstream("QQ QRC 解密失败"))?;
    let doc = lyrics_helper::parsers::xml_utils::create(&decrypted)
        .ok_or_else(|| ApiError::upstream("QQ QRC XML 解析失败"))?;
    let mut found = std::collections::HashMap::new();
    lyrics_helper::parsers::xml_utils::recursion_find_element(
        &doc,
        &[("Lyric_1", "lyric")],
        &mut found,
    );
    let raw = found
        .get("lyric")
        .and_then(|node| node.attribute("LyricContent"))
        .ok_or_else(|| ApiError::upstream("QQ QRC 缺少歌词正文"))?;
    let parsed = lyrics_helper::parse_auto(raw)
        .ok_or_else(|| ApiError::upstream("QQ QRC 歌词解析失败"))?;
    let ttml = qrc_to_ttml(&parsed)
        .ok_or_else(|| ApiError::new(404, json!({ "code": 404, "msg": "QQ 暂无逐字歌词" })))?;

    Ok(ApiResponse::ok(json!({
        "code": 200,
        "format": "ttml",
        "ttml": ttml,
    })))
}

async fn toplist(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let body = json!({
        "result": {
            "module": "music.musicToplist.Toplist",
            "method": "GetAll",
            "param": {}
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let mut list = Vec::new();
    if let Some(groups) = v.pointer("/result/data/group").and_then(Value::as_array) {
        for group in groups {
            if let Some(items) = group.get("toplist").and_then(Value::as_array) {
                for item in items {
                    let id = item.get("topId").and_then(Value::as_u64).unwrap_or(0);
                    if id == 0 {
                        continue;
                    }
                    let cover = item
                        .get("headPicUrl")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .or_else(|| item.get("frontPicUrl").and_then(Value::as_str))
                        .unwrap_or("");
                    list.push(json!({
                        "id": format!("top:{}", id),
                        "name": item.get("title").and_then(Value::as_str).unwrap_or("QQ 榜单"),
                        "coverImgUrl": cover,
                        "updateFrequency": item.get("updateTips").and_then(Value::as_str).unwrap_or("每日更新"),
                        "trackCount": item.get("totalNum").and_then(Value::as_u64).unwrap_or(0),
                        "playCount": item.get("listenNum").and_then(Value::as_u64).unwrap_or(0),
                    }));
                }
            }
        }
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "list": list })))
}

async fn post_mobile(st: &Ctx, p: &Params, req: Value) -> ApiResult<Value> {
    let body = json!({ "req_0": req });
    client::post_mobile(st.as_ref(), body, &p.cookie).await
}

fn mobile_data(v: &Value) -> ApiResult<&Value> {
    if let Some(code) = v.get("code").and_then(Value::as_i64) {
        if code != 0 {
            return Err(ApiError::upstream(format!(
                "QQ Music 返回错误码 {}：{}",
                code,
                v.get("msg").and_then(Value::as_str).unwrap_or("")
            )));
        }
    }
    let req = v
        .get("req_0")
        .ok_or_else(|| ApiError::upstream("QQ Music 响应缺少 req_0"))?;
    let code = req.get("code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        if code == 80120 || code == 1000 {
            return Err(ApiError::new(
                401,
                json!({ "code": 401, "msg": "需要登录 QQ 音乐" }),
            ));
        }
        return Err(ApiError::upstream(format!(
            "QQ Music 返回错误码 {}：{}",
            code,
            req.get("msg").and_then(Value::as_str).unwrap_or("")
        )));
    }
    req.get("data")
        .filter(|d| !d.is_null())
        .ok_or_else(|| ApiError::upstream("QQ Music 响应缺少 data"))
}

async fn recommend_songs(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    // 登录后优先读账号自己的「每日 30 首」；未登录或上游异常时退回热歌榜。
    if !p.cookie.is_empty() {
        if let Ok(res) = daily_songs_inner(&st, &p).await {
            return Ok(res);
        }
    }
    let v = top_detail(&st, &p, 26).await?;
    let mut songs: Vec<Value> = arr_at(body_data(&v), "/songInfoList")
        .iter()
        .map(map::song)
        .take(30)
        .collect();
    songs.truncate(30);
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": { "dailySongs": songs }
    })))
}

async fn daily_songs_inner(st: &Ctx, p: &Params) -> ApiResult<ApiResponse> {
    let v = post_mobile(
        st,
        p,
        json!({
            "module": "music.srfDissInfo.aiDissInfo",
            "method": "uniform_get_Dissinfo",
            "param": { "dirid": 202, "optype": 3, "tag": 1, "userinfo": 0, "pic_dpi": 300 }
        }),
    )
    .await?;
    let data = mobile_data(&v)?;
    let songs: Vec<Value> = arr_at(data, "/songlist").iter().map(map::song).collect();
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": { "dailySongs": songs.clone() },
        "songs": songs
    })))
}

async fn daily_songs(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    daily_songs_inner(&st, &p).await
}

async fn guess_you_like(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let v = post_mobile(
        &st,
        &p,
        json!({
            "module": "music.radioProxy.MbTrackRadioSvr",
            "method": "get_radio_track",
            "param": { "id": 99, "firstplay": 1, "num": 15 }
        }),
    )
    .await?;
    let data = mobile_data(&v)?;
    let songs: Vec<Value> = arr_at(data, "/tracks").iter().map(map::song).collect();
    if songs.is_empty() {
        return Err(ApiError::upstream("QQ 猜你喜欢暂时没有返回歌曲"));
    }
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "songs": songs.clone(),
        "data": { "songs": songs }
    })))
}

fn cover_from_basic(basic: &Value) -> String {
    let cover = basic.get("cover").cloned().unwrap_or(Value::Null);
    for key in ["default_url", "big_url", "medium_url", "small_url"] {
        let u = map::str_at(&cover, key);
        if !u.is_empty() {
            return map::https(u);
        }
    }
    String::new()
}

async fn recommend_playlists(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let limit = p.i64_or("limit", 30).max(1).min(60) as usize;
    let v = post_mobile(
        &st,
        &p,
        json!({
            "module": "music.playlist.PlaylistSquare",
            "method": "GetRecommendFeed",
            "param": { "From": 0, "Size": limit }
        }),
    )
    .await?;
    let data = mobile_data(&v)?;
    let mut result = Vec::new();
    if let Some(entries) = data.get("List").and_then(Value::as_array) {
        for entry in entries {
            let basic = entry
                .pointer("/Playlist/basic")
                .cloned()
                .unwrap_or(Value::Null);
            let tid = basic
                .get("tid")
                .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
                .unwrap_or(0);
            if tid == 0 {
                continue;
            }
            let cover = cover_from_basic(&basic);
            let creator = basic.get("creator").cloned().unwrap_or(Value::Null);
            let nick = map::str_at(&creator, "nick");
            result.push(json!({
                "id": tid.to_string(),
                "name": map::str_at(&basic, "title"),
                "picUrl": cover,
                "coverImgUrl": cover,
                "playCount": map::u64_at(&basic, "play_cnt"),
                "trackCount": map::u64_at(&basic, "song_cnt"),
                "description": map::str_at(&basic, "desc"),
                "creator": {
                    "nickname": if nick.is_empty() { "QQ 音乐" } else { nick },
                    "userId": map::u64_at(&creator, "uin"),
                },
            }));
            if result.len() >= limit {
                break;
            }
        }
    }
    if result.is_empty() {
        return Err(ApiError::upstream("QQ 推荐歌单暂时没有返回歌单"));
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "result": result })))
}

async fn personalized(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    recommend_playlists(st, p).await
}

async fn top_detail(st: &Ctx, p: &Params, id: u64) -> ApiResult<Value> {
    let body = json!({
        "result": {
            "module": "music.musicToplist.Toplist",
            "method": "GetDetail",
            "param": { "topid": id, "num": 300 }
        }
    });
    let v = post(st, p, body).await?;
    check_qq(&v)?;
    Ok(v)
}

async fn playlist_raw(st: &Ctx, p: &Params, id: u64) -> ApiResult<Value> {
    let body = json!({
        "result": {
            "module": "music.srfDissInfo.aiDissInfo",
            "method": "uniform_get_Dissinfo",
            "param": {
                "disstid": id,
                "userinfo": 0,
                "tag": 0,
                "is_pc": 1,
                "guid": client::guid(),
            }
        }
    });
    let v = post(st, p, body).await?;
    check_qq(&v)?;
    Ok(v)
}

async fn playlist_tracks(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let raw_id = p.req("id")?;
    let limit = p.i64_or("limit", 1000).max(1) as usize;
    if let Some(top) = raw_id.strip_prefix("top:") {
        let id: u64 = top.parse().map_err(|_| ApiError::bad_request("榜单 id 不合法"))?;
        let v = top_detail(&st, &p, id).await?;
        let mut songs: Vec<Value> = arr_at(body_data(&v), "/songInfoList")
            .iter()
            .map(map::song)
            .collect();
        songs.truncate(limit);
        return Ok(ApiResponse::ok(json!({ "code": 200, "songs": songs })));
    }
    let id: u64 = raw_id.parse().map_err(|_| ApiError::bad_request("歌单 id 不合法"))?;
    let v = playlist_raw(&st, &p, id).await?;
    let mut songs: Vec<Value> = arr_at(body_data(&v), "/songlist")
        .iter()
        .map(map::song)
        .collect();
    songs.truncate(limit);
    Ok(ApiResponse::ok(json!({ "code": 200, "songs": songs })))
}

async fn playlist_detail(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let raw_id = p.req("id")?;
    if let Some(top) = raw_id.strip_prefix("top:") {
        let id: u64 = top.parse().map_err(|_| ApiError::bad_request("榜单 id 不合法"))?;
        let v = top_detail(&st, &p, id).await?;
        let data = body_data(&v);
        let info = data.get("data").cloned().unwrap_or(Value::Null);
        let songs: Vec<Value> = arr_at(data, "/songInfoList")
            .iter()
            .map(map::song)
            .take(1000)
            .collect();
        return Ok(ApiResponse::ok(json!({
            "code": 200,
            "playlist": {
                "id": raw_id,
                "name": info.get("title").and_then(Value::as_str).unwrap_or("QQ 榜单"),
                "coverImgUrl": info.get("headPicUrl").and_then(Value::as_str).unwrap_or(""),
                "description": info.get("intro").and_then(Value::as_str).unwrap_or(""),
                "trackCount": songs.len(),
                "tracks": songs,
            }
        })));
    }
    let id: u64 = raw_id.parse().map_err(|_| ApiError::bad_request("歌单 id 不合法"))?;
    let v = playlist_raw(&st, &p, id).await?;
    let data = body_data(&v);
    let info = data.get("dirinfo").cloned().unwrap_or(Value::Null);
    let songs: Vec<Value> = arr_at(data, "/songlist")
        .iter()
        .map(map::song)
        .take(1000)
        .collect();
    let name = info.get("title").and_then(Value::as_str).unwrap_or("QQ 歌单");
    let cover = info
        .get("picurl")
        .and_then(Value::as_str)
        .or_else(|| info.get("picUrl").and_then(Value::as_str))
        .unwrap_or("");
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "playlist": {
            "id": id.to_string(),
            "name": name,
            "coverImgUrl": cover,
            "description": info.get("desc").and_then(Value::as_str).unwrap_or(""),
            "trackCount": songs.len(),
            "tracks": songs,
        }
    })))
}

async fn album_detail(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let album_mid = p.req("id")?;
    let body = json!({
        "album_info": {
            "module": "music.musichallAlbum.AlbumInfoServer",
            "method": "GetAlbumDetail",
            "param": { "albumMid": album_mid }
        },
        "album_songs": {
            "module": "music.musichallAlbum.AlbumSongList",
            "method": "GetAlbumSongList",
            "param": { "albumMid": album_mid, "begin": 0, "num": 1000, "order": 2 }
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let info = v
        .pointer("/album_info/data/basicInfo")
        .cloned()
        .unwrap_or(Value::Null);
    let name = info.get("albumName").and_then(Value::as_str).unwrap_or("未知专辑");
    let cover_mid = info.get("albumMid").and_then(Value::as_str).unwrap_or("");
    let singers = info
        .pointer("/singer/singerList")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .map(|s| {
                    let mid = s.get("mid").and_then(Value::as_str).unwrap_or("");
                    json!({ "id": mid, "name": s.get("name").and_then(Value::as_str).unwrap_or("未知歌手") })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let songs: Vec<Value> = arr_at(&v, "/album_songs/data/songList")
        .iter()
        .map(map::song)
        .collect();
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "album": {
            "id": album_mid,
            "name": name,
            "picUrl": map::album_cover(cover_mid),
            "description": info.get("desc").and_then(Value::as_str).unwrap_or(""),
            "publishTime": map::date_ms(info.get("publishDate").and_then(Value::as_str).unwrap_or("")),
            "artist": singers.first().cloned().unwrap_or(Value::Null),
            "artists": singers,
        },
        "songs": songs,
    })))
}

async fn artist_bundle(st: &Ctx, p: &Params, id: &str, num: i64) -> ApiResult<(Value, Vec<Value>)> {
    let body = json!({
        "singer_info": {
            "module": "music.musichallSinger.SingerInfoInter",
            "method": "GetSingerDetail",
            "param": {
                "singer_mids": [id],
                "ex_singer": 1,
                "wiki_singer": 1,
                "group_singer": 0,
                "pic": 1,
                "photos": 1,
            }
        },
        "singer_songs": {
            "module": "music.musichallSong.SongListInter",
            "method": "GetSingerSongList",
            "param": {
                "singer_mid": id,
                "begin": 0,
                "num": num.max(1).min(100),
                "order": 1,
            }
        }
    });
    let v = post(st, p, body).await?;
    check_qq(&v)?;
    let info = v
        .pointer("/singer_info/data/singer_list/0")
        .cloned()
        .unwrap_or(Value::Null);
    let basic = info.get("basic_info").cloned().unwrap_or(Value::Null);
    let mid = basic.get("singer_mid").and_then(Value::as_str).unwrap_or(id);
    let name = basic.get("name").and_then(Value::as_str).unwrap_or("未知歌手");
    let pic = info
        .pointer("/pic/pic")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| map::singer_cover(mid));
    let desc = info
        .pointer("/ex_info/desc")
        .and_then(Value::as_str)
        .unwrap_or("");
    let artist = json!({
        "id": mid,
        "name": name,
        "picUrl": pic,
        "img1v1Url": pic,
        "cover": pic,
        "briefDesc": desc,
        "alias": [],
        "musicSize": v.pointer("/singer_songs/data/total_num").and_then(Value::as_u64).unwrap_or(0),
        "albumSize": 0,
    });
    let songs: Vec<Value> = arr_at(&v, "/singer_songs/data/song_list")
        .iter()
        .map(map::song)
        .collect();
    Ok((artist, songs))
}

async fn artist_detail(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let (artist, _) = artist_bundle(&st, &p, &id, 10).await?;
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": { "artist": artist }
    })))
}

async fn artists(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let (artist, songs) = artist_bundle(&st, &p, &id, 50).await?;
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "artist": artist,
        "hotSongs": songs,
    })))
}

async fn artist_albums(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let limit = p.i64_or("limit", 50).max(1).min(100);
    let body = json!({
        "singerAlbum": {
            "method": "get_singer_album",
            "param": { "singermid": id, "order": "time", "begin": 0, "num": limit, "exstatus": 1 },
            "module": "music.web_singer_info_svr"
        }
    });
    let v = post(&st, &p, body).await?;
    check_qq(&v)?;
    let mut list = Vec::new();
    if let Some(items) = v.pointer("/singerAlbum/data/list").and_then(Value::as_array) {
        for a in items {
            let mid = a.get("album_mid").and_then(Value::as_str).unwrap_or("");
            let singers = a
                .get("singers")
                .and_then(Value::as_array)
                .and_then(|x| x.first())
                .cloned()
                .unwrap_or(Value::Null);
            list.push(json!({
                "id": mid,
                "name": a.get("album_name").and_then(Value::as_str).unwrap_or("未知专辑"),
                "picUrl": map::album_cover(mid),
                "publishTime": map::date_ms(a.get("pub_time").and_then(Value::as_str).unwrap_or("")),
                "description": a.get("desc").and_then(Value::as_str).unwrap_or(""),
                "artist": {
                    "id": singers.get("singer_mid").and_then(Value::as_str).unwrap_or(""),
                    "name": singers.get("singer_name").and_then(Value::as_str).unwrap_or(""),
                },
            }));
        }
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "hotAlbums": list })))
}

async fn artist_mvs(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let limit = p.i64_or("limit", 24).max(1).min(100);
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/mv/fcgi-bin/fcg_singer_mv.fcg",
        &[
            ("singermid", id.clone()),
            ("order", "time".into()),
            ("begin", "0".into()),
            ("num", limit.to_string()),
            ("cid", "205360581".into()),
            ("format", "json".into()),
        ],
        &p.cookie,
    )
    .await?;
    let mut mvs = Vec::new();
    if let Some(list) = v.pointer("/data/list").and_then(Value::as_array) {
        for x in list {
            let vid = map::str_at(x, "vid");
            let cover = map::https(map::str_at(x, "pic"));
            mvs.push(json!({
                "id": vid,
                "name": map::str_at(x, "title"),
                "cover": cover,
                "imgurl16v9": cover,
                "artistName": map::str_at(x, "singer_name"),
                "duration": 0,
                "playCount": map::u64_at(x, "listenCount"),
                "publishTime": map::date_ms(map::str_at(x, "date")),
            }));
        }
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "mvs": mvs })))
}

async fn mv_url(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let body = json!({
        "getMvUrl": {
            "module": "gosrf.Stream.MvUrlProxy",
            "method": "GetMvUrls",
            "param": { "vids": [id], "request_typet": 10001 }
        }
    });
    let v = post(&st, &p, body).await?;
    if p.bool_or("raw", false) {
        return Ok(ApiResponse::ok(v));
    }
    check_qq(&v)?;
    let mut url = String::new();
    if let Some(obj) = v.pointer("/getMvUrl/data").and_then(Value::as_object) {
        for (_, mv) in obj {
            if let Some(mp4) = mv.get("mp4").and_then(Value::as_array) {
                // 清晰度从低到高排列，取最后一个带地址的；同时把 http 换成 https。
                for quality in mp4 {
                    if let Some(list) = quality.get("freeflow_url").and_then(Value::as_array) {
                        for u in list {
                            if let Some(u) = u.as_str() {
                                if !u.is_empty() {
                                    url = u.replacen("http://", "https://", 1);
                                }
                            }
                        }
                    }
                }
            }
            if !url.is_empty() {
                break;
            }
        }
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "data": { "url": url } })))
}

async fn similar_songs(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    // 客户端手里只有 mid；相似歌曲接口只认 QQ 的数字 songid，先用详情换一次。
    let mut qqid: u64 = if id.chars().all(|c| c.is_ascii_digit()) {
        id.parse().unwrap_or(0)
    } else {
        0
    };
    if qqid == 0 {
        let body = json!({
            "result": {
                "module": "music.trackInfo.UniformRuleCtrl",
                "method": "CgiGetTrackInfo",
                "param": { "types": [0], "modify_stamp": [0], "ctx": 0, "client": 1, "mids": [id] }
            }
        });
        if let Ok(v) = post(&st, &p, body).await {
            qqid = arr_at(body_data(&v), "/tracks")
                .first()
                .map(|x| map::u64_at(x, "id"))
                .unwrap_or(0);
        }
    }
    if qqid == 0 {
        return Ok(ApiResponse::ok(json!({ "code": 200, "songs": [] })));
    }
    let body = json!({
        "comm": { "g_tk": 5381, "format": "json", "inCharset": "utf-8", "outCharset": "utf-8", "notice": 0, "platform": "h5", "needNewCode": 1 },
        "simsongs": {
            "module": "rcmusic.similarSongRadioServer",
            "method": "get_simsongs",
            "param": { "songid": qqid }
        }
    });
    let v = post(&st, &p, body).await?;
    if p.bool_or("raw", false) {
        return Ok(ApiResponse::ok(v));
    }
    check_qq(&v)?;
    let songs: Vec<Value> = arr_at(&v, "/simsongs/data/songInfoList")
        .iter()
        .map(map::song)
        .collect();
    Ok(ApiResponse::ok(json!({ "code": 200, "songs": songs })))
}

fn anonymous_profile() -> Value {
    json!(null)
}

async fn qq_profile(st: &Ctx, p: &Params) -> ApiResult<Value> {
    let uin = client::qq_uin(&p.cookie);
    if uin.is_empty() {
        return Ok(anonymous_profile());
    }
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_get_profile_homepage.fcg",
        &[("cid", "205360838".into()), ("userid", uin.clone()), ("reqfrom", "1".into())],
        &p.cookie,
    )
    .await?;
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    let nickname = data
        .get("nickname")
        .or_else(|| data.get("hostname"))
        .and_then(Value::as_str)
        .unwrap_or("QQ 音乐用户");
    let avatar = data
        .get("headpic")
        .or_else(|| data.get("avatarUrl"))
        .and_then(Value::as_str)
        .unwrap_or("");
    Ok(json!({
        "userId": uin,
        "nickname": nickname,
        "avatarUrl": avatar,
        "vipType": 0,
        "backgroundUrl": "",
    }))
}

async fn login_status(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let profile = qq_profile(&st, &p).await?;
    if profile.is_null() {
        return Ok(ApiResponse::ok(json!({
            "code": 200,
            "data": { "code": 200, "account": null, "profile": null }
        })));
    }
    let uid = profile.get("userId").and_then(Value::as_str).unwrap_or("");
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "data": {
            "code": 200,
            "account": { "id": uid, "status": 0 },
            "profile": profile,
        }
    })))
}

async fn user_playlists(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let uid = if p.has("uid") {
        p.string("uid")
    } else {
        client::qq_uin(&p.cookie)
    };
    if uid.is_empty() {
        return Ok(ApiResponse::ok(json!({ "code": 200, "playlist": [] })));
    }
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_user_created_diss",
        &[
            ("hostUin", "0".into()),
            ("hostuin", uid.clone()),
            ("sin", "0".into()),
            ("size", "200".into()),
            ("g_tk", "5381".into()),
            ("loginUin", "0".into()),
            ("format", "json".into()),
            ("inCharset", "utf8".into()),
            ("outCharset", "utf-8".into()),
            ("notice", "0".into()),
            ("platform", "yqq.json".into()),
            ("needNewCode", "0".into()),
        ],
        &p.cookie,
    )
    .await?;
    let mut playlist = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(list) = v.pointer("/data/disslist").and_then(Value::as_array) {
        for d in list {
            let id = d
                .get("dirid")
                .and_then(|x| x.as_u64().map(|n| n.to_string()).or_else(|| x.as_str().map(str::to_string)))
                .unwrap_or_default();
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            playlist.push(json!({
                "id": id,
                "name": d.get("diss_name").and_then(Value::as_str).unwrap_or("QQ 歌单"),
                "coverImgUrl": map::https(d.get("diss_cover").and_then(Value::as_str).unwrap_or("")),
                "trackCount": d.get("song_cnt").and_then(Value::as_u64).unwrap_or(0),
                "creator": { "nickname": "我" },
                "subscribed": false,
            }));
        }
    }
    // 收藏的歌单也并进来：客户端用 subscribed=true 区分「我创建的」和「收藏的」。
    if let Ok(c) = client::get(
        st.as_ref(),
        "https://c.y.qq.com/fav/fcgi-bin/fcg_get_profile_order_asset.fcg",
        &[
            ("ct", "20".into()),
            ("cid", "205360956".into()),
            ("userid", uid.clone()),
            ("reqtype", "3".into()),
            ("sin", "0".into()),
            ("ein", "200".into()),
        ],
        &p.cookie,
    )
    .await
    {
        if let Some(list) = c.pointer("/data/cdlist").and_then(Value::as_array) {
            for d in list {
                let id = d
                    .get("dissid")
                    .and_then(|x| x.as_u64().map(|n| n.to_string()).or_else(|| x.as_str().map(str::to_string)))
                    .unwrap_or_default();
                if id.is_empty() || !seen.insert(id.clone()) {
                    continue;
                }
                playlist.push(json!({
                    "id": id,
                    "name": d.get("dissname").and_then(Value::as_str).unwrap_or("QQ 歌单"),
                    "coverImgUrl": map::https(d.get("logo").and_then(Value::as_str).unwrap_or("")),
                    "trackCount": d.get("songnum").and_then(Value::as_u64).unwrap_or(0),
                    "creator": { "nickname": d.get("nickname").and_then(Value::as_str).unwrap_or("QQ 音乐") },
                    "subscribed": true,
                }));
            }
        }
    }
    Ok(ApiResponse::ok(json!({
        "code": 200,
        "playlist": playlist,
        "more": false,
    })))
}

async fn like_list(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let uin = if p.has("uid") { p.string("uid") } else { client::qq_uin(&p.cookie) };
    if uin.is_empty() {
        return Ok(ApiResponse::ok(json!({ "code": 200, "ids": [] })));
    }
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/splcloud/fcgi-bin/fcg_musiclist_getmyfav.fcg",
        &[
            ("dirid", "201".into()),
            ("dirinfo", "1".into()),
            ("g_tk", "5381".into()),
            ("format", "json".into()),
        ],
        &p.cookie,
    )
    .await?;
    let ids = v
        .get("mapmid")
        .and_then(Value::as_array)
        .cloned()
        .or_else(|| v.get("map").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    Ok(ApiResponse::ok(json!({ "code": 200, "ids": ids })))
}

async fn like(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let add = p.bool_or("like", true);
    let result = if add {
        client::get(
            st.as_ref(),
            "https://c.y.qq.com/splcloud/fcgi-bin/fcg_music_add2songdir.fcg",
            &[
                ("g_tk", client::gtk(&p.cookie).to_string()),
                ("midlist", id),
                ("typelist", "13".into()),
                ("dirid", "201".into()),
                ("addtype", "".into()),
                ("formsender", "4".into()),
                ("r2", "0".into()),
                ("r3", "1".into()),
                ("utf8", "1".into()),
            ],
            &p.cookie,
        )
        .await?
    } else {
        client::get(
            st.as_ref(),
            "https://c.y.qq.com/splcloud/fcgi-bin/fcg_music_del_song_fromdir.fcg",
            &[
                ("g_tk", client::gtk(&p.cookie).to_string()),
                ("midlist", id),
                ("dirid", "201".into()),
                ("formsender", "4".into()),
                ("utf8", "1".into()),
            ],
            &p.cookie,
        )
        .await?
    };
    if result.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return Err(ApiError::upstream(format!(
            "QQ 音乐喜欢操作失败：{}",
            result.get("msg").and_then(Value::as_str).unwrap_or("未登录或风控")
        )));
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "data": null })))
}

async fn subscribe(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let op = if p.i64_or("t", 1) == 1 { "1" } else { "2" };
    let uin = client::qq_uin(&p.cookie);
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/folder/fcgi-bin/fcg_qm_order_diss.fcg",
        &[
            ("loginUin", uin.clone()),
            ("hostUin", "0".into()),
            ("inCharset", "GB2312".into()),
            ("outCharset", "utf8".into()),
            ("platform", "yqq".into()),
            ("format", "json".into()),
            ("g_tk", client::gtk(&p.cookie).to_string()),
            ("uin", uin),
            ("dissid", id),
            ("notice", "0".into()),
            ("needNewCode", "0".into()),
            ("from", "1".into()),
            ("optype", op.into()),
            ("utf8", "1".into()),
        ],
        &p.cookie,
    )
    .await?;
    if v.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return Err(ApiError::upstream(format!(
            "QQ 音乐收藏失败：{}",
            v.get("msg").and_then(Value::as_str).unwrap_or("未登录或风控")
        )));
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "data": null })))
}

async fn artist_sub(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let id = p.req("id")?;
    let add = p.i64_or("t", 1) == 1;
    let url = if add {
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_order_singer_add.fcg"
    } else {
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_order_singer_del.fcg"
    };
    let v = client::get(
        st.as_ref(),
        url,
        &[
            ("g_tk", client::gtk(&p.cookie).to_string()),
            ("format", "json".into()),
            ("singermid", id),
        ],
        &p.cookie,
    )
    .await?;
    if v.get("code").and_then(Value::as_i64).unwrap_or(0) != 0 {
        return Err(ApiError::upstream(format!(
            "QQ 音乐关注失败：{}",
            v.get("msg").and_then(Value::as_str).unwrap_or("未登录或风控")
        )));
    }
    Ok(ApiResponse::ok(json!({ "code": 200, "data": null })))
}

async fn artist_sublist(st: Ctx, p: Params) -> ApiResult<ApiResponse> {
    let uid = if p.has("uid") { p.string("uid") } else { client::qq_uin(&p.cookie) };
    if uid.is_empty() {
        return Ok(ApiResponse::ok(json!({ "code": 200, "data": { "artists": [] } })));
    }
    let v = client::get(
        st.as_ref(),
        "https://c.y.qq.com/rsc/fcgi-bin/fcg_order_singer_getlist.fcg",
        &[
            ("utf8", "1".into()),
            ("page", "1".into()),
            ("perpage", "200".into()),
            ("uin", uid),
            ("g_tk", client::gtk(&p.cookie).to_string()),
            ("format", "json".into()),
        ],
        &p.cookie,
    )
    .await?;
    let list = v
        .get("list")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let artists: Vec<Value> = list
        .iter()
        .map(|x| {
            let mid = map::str_at(x, "singerMid");
            json!({
                "id": if mid.is_empty() { map::str_at(x, "singerName") } else { mid },
                "name": map::str_at(x, "singerName"),
                "picUrl": map::singer_cover(mid),
                "img1v1Url": map::singer_cover(mid),
                "alias": [],
            })
        })
        .collect();
    Ok(ApiResponse::ok(json!({ "code": 200, "data": { "artists": artists, "count": artists.len() } })))
}
