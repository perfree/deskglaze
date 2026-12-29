//! 汽水音乐。只取本机队列内匹配的歌曲编号和公开的歌词文本，不读账号或音频。
//! 队列及时间格式参考 BrimDeck 的 SodaMusicLyrics.cs。
use super::{get, kept, player_id, ONLINE};
use serde_json::Value;
use std::{io::Read, path::PathBuf, sync::atomic::Ordering::Relaxed, time::Duration};

use super::timed::{krc as parse, Sheet};

const MAX_QUEUE: usize = 16 << 20;
const MAX_TEXT: usize = 512 << 10;

fn queue_path() -> Option<PathBuf> {
    Some(super::roaming()?.join(r"SodaMusic\LunaStorage\QueueCache"))
}

fn unpack(bytes: &[u8]) -> Option<Vec<u8>> {
    // LunaStorage 的固定 gzip 头，没有可选字段。
    let gz = bytes.strip_prefix(b"LUNA")?;
    if !gz.starts_with(&[31, 139, 8, 0]) || gz.len() < 18 { return None; }
    let (head, footer) = gz.split_at(gz.len() - 8);
    let size = u32::from_le_bytes(footer[4..].try_into().ok()?) as usize;
    if !(1..=MAX_QUEUE).contains(&size) { return None; }
    let raw = crate::update::inflate(&head[10..], size)?;
    (crate::update::crc32(&raw).to_le_bytes() == footer[..4]).then_some(raw)
}

fn normalized(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}
fn artists(s: &str) -> Vec<String> {
    s.split(['/', '／', ',', '，', '、', ';', '；', '&', '＆'])
        .map(normalized).filter(|a| !a.is_empty()).collect()
}

fn track_id(bytes: &[u8], artist: &str, title: &str, duration: f64) -> Option<String> {
    let queue = serde_json::Deserializer::from_slice(bytes).into_iter::<Value>().next()?.ok()?;
    let title = normalized(title);
    let artists = artists(artist);
    let mut choice = None;
    let mut best = f64::INFINITY;
    for item in queue.as_object()?.values().filter_map(|q| q["playables"].as_array()).flatten() {
        let song = &item["track"];
        let Some(name) = song["name"].as_str() else { continue };
        if title.is_empty() || normalized(name) != title { continue; }
        let id = match &song["id"] {
            Value::String(id) => id.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        if !(1..=20).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) { continue; }
        let names: Vec<_> = song["artists"].as_array().into_iter().flatten()
            .filter_map(|a| a["name"].as_str()).map(normalized).collect();
        if !artists.is_empty() && !artists.iter().any(|a| names.contains(a)) { continue; }
        let seconds = song["duration"].as_f64().unwrap_or(0.) / 1000.;
        let diff = if duration > 0. && seconds > 0. { (duration - seconds).abs() }
            else if artists.is_empty() { continue } else { 3. };
        if diff > 3. { continue; }
        if diff < best {
            choice = Some(id);
            best = diff;
        } else if diff == best && choice.as_ref() != Some(&id) {
            choice = None; // 不能确定版本，交给原有匹配逻辑。
        }
    }
    choice
}

fn id_for(artist: &str, title: &str, duration: f64) -> Option<String> {
    let path = queue_path()?;
    let mut stamp = None;
    for attempt in 0..=10 {
        if attempt != 0 {
            std::thread::sleep(Duration::from_millis(300));
            if !ONLINE.load(Relaxed) || !get(|n| player_id(&n.app) == "sodamusic" && n.title == title && n.artist == artist).unwrap_or(false) {
                return None;
            }
        }
        let Ok(file) = std::fs::File::open(&path) else { continue };
        let info = file.metadata().ok()?;
        if info.len() > MAX_QUEUE as u64 { return None; }
        let now = (info.len(), info.modified().ok());
        if stamp == Some(now) { continue; }
        let mut bytes = Vec::new();
        file.take(MAX_QUEUE as u64 + 1).read_to_end(&mut bytes).ok()?;
        let Some(raw) = unpack(&bytes) else { continue };
        if let Some(id) = track_id(&raw, artist, title, duration) { return Some(id); }
        stamp = Some(now);
    }
    None
}

pub(super) fn lookup(artist: &str, title: &str, duration: f64) -> Option<Sheet> {
    if !ONLINE.load(Relaxed) { return None; }
    let id = id_for(artist, title, duration)?;
    let folder = kept();
    let path = folder.join(format!("soda-{id}.krc"));
    if path.metadata().is_ok_and(|m| m.len() <= MAX_TEXT as u64) {
        if let Some(sheet) = std::fs::read_to_string(&path).ok().and_then(|s| parse(&s)) {
            crate::store::touch(&path);
            return Some(sheet);
        }
    }
    if !ONLINE.load(Relaxed) { return None; }
    let url = format!("https://api.qishui.com/luna/h5/seo_track?track_id={id}");
    let data = crate::net::text(&url, 2 << 20, 5, &[])?;
    let meta: Value = serde_json::from_str(&data).ok()?;
    let lyric = &meta["lyric"];
    let content = lyric["content"].as_str().filter(|s| s.len() <= MAX_TEXT)?;
    if lyric["type"] != "krc" {
        let lines = super::parse_lrc(content);
        return (!lines.is_empty()).then_some((lines, Default::default()));
    }
    let sheet = parse(content)?;
    if ONLINE.load(Relaxed) {
        let _ = crate::dist::write(&path, content.as_bytes());
        crate::store::thin(&folder, super::KEPT, |n| n.starts_with("soda-") && n.ends_with(".krc"));
    }
    Some(sheet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::timed::progress;

    #[test]
    fn queue_format_and_crc() {
        let mut b = b"LUNA\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x0a\x01\x02\x00\xfd\xff{}".to_vec();
        b.extend_from_slice(&crate::update::crc32(b"{}").to_le_bytes());
        b.extend_from_slice(&2_u32.to_le_bytes());
        assert_eq!(unpack(&b).unwrap(), b"{}");
        b[19] ^= 1;
        assert!(unpack(&b).is_none());
        b[25..].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(unpack(&b).is_none());
        assert!(unpack(b"LUNA").is_none());
    }

    #[test]
    fn queue_selects_an_unambiguous_version() {
        let queue = serde_json::json!({"x":{"playables":[
            {"track":{"id":"101","name":"Demo","artists":[{"name":"A"}],"duration":123000}},
            {"track":{"id":"102","name":"Demo","artists":[{"name":"B"}],"duration":120000}},
            {"track":{"id":"103","name":"Demo","artists":[{"name":"A"}],"duration":121000}},
            {"track":{"id":"./104","name":"Demo","artists":[{"name":"A"}],"duration":120000}}
        ]}}).to_string();
        let pick = |a, t, s| track_id(queue.as_bytes(), a, t, s);
        assert_eq!(pick("A / C", "demo ", 120.).as_deref(), Some("103"));
        assert_eq!(pick("B", "Demo", 120.).as_deref(), Some("102"));
        assert!(pick("C", "Demo", 120.).is_none());
        assert!(pick("A", "Demo", 122.).is_none());
        assert!(pick("A", "Other", 120.).is_none());
        assert!(pick("A", "Demo", 250.).is_none());
    }

    #[test]
    fn word_clock_handles_gaps_and_seeks() {
        let (text, marks) = parse("[ar:test]\n[4000,200]<10,0,0>X\n[2000,1200]<0,200,0>甲<400,600,-1>Beta").unwrap();
        assert_eq!(text[0], (2., "甲Beta".to_owned()));
        assert_eq!(progress(&marks[0], 2.1), Some((0,3,0.5)));
        assert_eq!(progress(&marks[0], 2.3), Some((0,3,1.)));
        assert_eq!(progress(&marks[0], 2.7), Some((3,7,0.5)));
        assert_eq!(progress(&marks[1], 4.), Some((0,1,0.)));
        assert_eq!(progress(&marks[1], 4.1), Some((0,1,1.)));
        assert!(parse("[0,100]<10,20,0>A<0,30,0>B").is_none());
        assert!(parse("[00:01]no markers").is_none());
    }
}
