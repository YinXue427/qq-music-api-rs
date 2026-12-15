//! 把 QQ 音乐的原始字段映射成客户端已经在用的网易云响应形状。

use serde_json::{json, Value};

pub fn album_cover(album_mid: &str) -> String {
    if album_mid.is_empty() {
        String::new()
    } else {
        format!(
            "https://y.gtimg.cn/music/photo_new/T002R300x300M000{}.jpg",
            album_mid
        )
    }
}

pub fn singer_cover(singer_mid: &str) -> String {
    if singer_mid.is_empty() {
        String::new()
    } else {
        format!(
            "https://y.gtimg.cn/music/photo_new/T001R300x300M000{}.jpg",
            singer_mid
        )
    }
}

pub fn https(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("http://") {
        format!("https://{}", rest)
    } else {
        url.to_string()
    }
}

pub fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key)
        .and_then(|x| x.as_u64().or_else(|| x.as_str().and_then(|s| s.parse().ok())))
        .unwrap_or(0)
}

pub fn date_ms(raw: &str) -> i64 {
    let raw = raw.trim();
    if raw.is_empty() {
        return 0;
    }
    // 有些字段直接给秒/毫秒时间戳。
    if let Ok(n) = raw.parse::<i64>() {
        if n > 10_000_000_000 {
            return n;
        }
        if n > 0 {
            return n * 1000;
        }
    }
    let head = raw.split(' ').next().unwrap_or(raw);
    let mut it = head.split('-');
    let y = it.next().and_then(|x| x.parse::<i64>().ok());
    let m = it.next().and_then(|x| x.parse::<i64>().ok());
    let d = it.next().and_then(|x| x.parse::<i64>().ok());
    match (y, m, d) {
        (Some(y), Some(m), Some(d)) if (1..=12).contains(&m) && (1..=31).contains(&d) => {
            days_from_civil(y, m, d) * 86_400_000
        }
        _ => 0,
    }
}

/// Howard Hinnant 的 civil date 算法，返回 1970-01-01 起的天数。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn singer_list(raw: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    if let Some(list) = raw.get("singer").and_then(Value::as_array) {
        for s in list {
            let mid = str_at(s, "mid");
            let name = if !str_at(s, "name").is_empty() {
                str_at(s, "name")
            } else {
                str_at(s, "title")
            };
            if !mid.is_empty() || !name.is_empty() {
                out.push(json!({
                    "id": if mid.is_empty() { name } else { mid },
                    "name": if name.is_empty() { "未知歌手" } else { name },
                    "picUrl": singer_cover(mid),
                    "img1v1Url": singer_cover(mid),
                }));
            }
        }
    }
    if out.is_empty() {
        let name = str_at(raw, "singerName");
        let mid = str_at(raw, "singerMid");
        if !name.is_empty() {
            out.push(json!({
                "id": if mid.is_empty() { name } else { mid },
                "name": name,
                "picUrl": singer_cover(mid),
                "img1v1Url": singer_cover(mid),
            }));
        }
    }
    out
}

pub fn song(raw: &Value) -> Value {
    // 专辑歌曲/歌手歌曲会包一层 songInfo。
    let s = raw
        .get("songInfo")
        .or_else(|| raw.get("song_info"))
        .unwrap_or(raw);
    let mid = {
        let m = str_at(s, "mid");
        if !m.is_empty() {
            m
        } else {
            str_at(s, "songMid")
        }
    };
    let id = if mid.is_empty() {
        let n = u64_at(s, "id");
        if n > 0 {
            n.to_string()
        } else {
            str_at(s, "songId").to_string()
        }
    } else {
        mid.to_string()
    };
    let name = {
        let n = str_at(s, "name");
        if !n.is_empty() {
            n
        } else {
            str_at(s, "title")
        }
    };
    let album = s.get("album").cloned().unwrap_or(Value::Null);
    let album_mid = {
        let m = album.get("mid").and_then(Value::as_str).unwrap_or("");
        if !m.is_empty() {
            m
        } else {
            str_at(s, "albumMid")
        }
    };
    let album_name = {
        let n = album.get("name").and_then(Value::as_str).unwrap_or("");
        if !n.is_empty() {
            n
        } else {
            str_at(s, "albumName")
        }
    };
    let interval = u64_at(s, "interval");
    let pay_play = s
        .get("pay")
        .and_then(|p| p.get("pay_play"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let mv_id = s
        .get("mv")
        .and_then(|m| m.get("id"))
        .and_then(Value::as_u64)
        .unwrap_or_else(|| u64_at(s, "mvid"));
    let subtitle = str_at(s, "subtitle");
    let mut alia = Vec::new();
    if !subtitle.is_empty() {
        alia.push(Value::String(subtitle.to_string()));
    }
    let qqid = u64_at(s, "id");
    json!({
        "id": id,
        "qqid": qqid,
        "name": if name.is_empty() { "未知歌曲" } else { name },
        "ar": singer_list(s),
        "al": {
            "id": if album_mid.is_empty() { album_name } else { album_mid },
            "name": if album_name.is_empty() { "未知专辑" } else { album_name },
            "picUrl": album_cover(album_mid),
        },
        "dt": interval.saturating_mul(1000),
        "duration": interval.saturating_mul(1000),
        "fee": if pay_play == 1 { 1 } else { 0 },
        "mv": mv_id,
        "alia": alia,
        "tns": [],
        "publishTime": date_ms(str_at(s, "time_public")),
        "pop": 100,
    })
}

pub fn artist(raw: &Value) -> Value {
    let mid = {
        let m = str_at(raw, "singerMID");
        if !m.is_empty() {
            m
        } else {
            str_at(raw, "singer_mid")
        }
    };
    let name = {
        let n = str_at(raw, "singer_name");
        if !n.is_empty() {
            n
        } else {
            let n = str_at(raw, "singerName");
            if !n.is_empty() { n } else { str_at(raw, "name") }
        }
    };
    let pic = {
        let p = str_at(raw, "singer_pic");
        let p = if !p.is_empty() { p } else { str_at(raw, "singerPic") };
        if !p.is_empty() {
            https(p)
        } else {
            singer_cover(mid)
        }
    };
    json!({
        "id": if mid.is_empty() { name } else { mid },
        "name": if name.is_empty() { "未知歌手" } else { name },
        "picUrl": pic,
        "img1v1Url": pic,
        "alias": [],
        "briefDesc": "",
        "musicSize": 0,
        "albumSize": 0,
    })
}

pub fn album(raw: &Value) -> Value {
    let mid = {
        let m = str_at(raw, "albumMID");
        if !m.is_empty() {
            m
        } else {
            str_at(raw, "album_mid")
        }
    };
    let name = {
        let n = str_at(raw, "album_name");
        if !n.is_empty() {
            n
        } else {
            str_at(raw, "albumName")
        }
    };
    let pic = {
        let p = str_at(raw, "album_pic");
        let p = if !p.is_empty() { p } else { str_at(raw, "albumPic") };
        if !p.is_empty() {
            https(p)
        } else {
            album_cover(mid)
        }
    };
    let singer_mid = {
        let m = str_at(raw, "singerMID");
        if !m.is_empty() {
            m
        } else {
            str_at(raw, "singer_mid")
        }
    };
    let singer_name = str_at(raw, "singer_name");
    json!({
        "id": if mid.is_empty() { name } else { mid },
        "name": if name.is_empty() { "未知专辑" } else { name },
        "picUrl": pic,
        "publishTime": date_ms(str_at(raw, "publishDate")),
        "description": str_at(raw, "desc"),
        "artist": { "id": singer_mid, "name": singer_name },
        "size": 0,
    })
}

pub fn playlist(raw: &Value, name_key: &str, cover_key: &str) -> Value {
    let id = {
        let n = u64_at(raw, "dissid");
        if n > 0 {
            n.to_string()
        } else {
            str_at(raw, "id").to_string()
        }
    };
    let name = str_at(raw, name_key);
    let cover = https(str_at(raw, cover_key));
    json!({
        "id": id,
        "name": if name.is_empty() { "未命名歌单" } else { name },
        "coverImgUrl": cover,
        "picUrl": cover,
        "description": str_at(raw, "desc"),
        "trackCount": u64_at(raw, "song_cnt"),
        "playCount": u64_at(raw, "listen_num"),
        "creator": { "nickname": "QQ 音乐" },
    })
}

pub fn mv(raw: &Value) -> Value {
    let vid = {
        let v = str_at(raw, "v_id");
        if !v.is_empty() {
            v
        } else {
            let m = str_at(raw, "vid");
            if !m.is_empty() { m } else { str_at(raw, "id") }
        }
    };
    let name = {
        let n = str_at(raw, "mv_name");
        if !n.is_empty() {
            n
        } else {
            let n = str_at(raw, "name");
            if !n.is_empty() { n } else { str_at(raw, "title") }
        }
    };
    let cover = {
        let c = str_at(raw, "mv_pic_url");
        if !c.is_empty() {
            c
        } else {
            let c = str_at(raw, "cover");
            if !c.is_empty() { c } else { str_at(raw, "imgurl16v9") }
        }
    };
    let artist_name = {
        if let Some(list) = raw.get("singer_list").and_then(Value::as_array) {
            list.iter()
                .filter_map(|s| s.get("name").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" / ")
        } else {
            str_at(raw, "singer_name").to_string()
        }
    };
    json!({
        "id": vid,
        "name": if name.is_empty() { "未知 MV" } else { name },
        "cover": https(cover),
        "imgurl16v9": https(cover),
        "artistName": if artist_name.is_empty() { "QQ 音乐" } else { &artist_name },
        "duration": u64_at(raw, "duration").saturating_mul(1000),
    })
}
