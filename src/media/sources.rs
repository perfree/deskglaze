//! 逐字歌词来源。只读播放器的文本数据，匹配不到时交给原有逐行歌词。
use super::{
    dir, enc, get, kept, parse_lrc, player_id, players,
    timed::{self, Sheet},
    KEPT, ONLINE,
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
    time::Duration,
};

fn read(path: &Path) -> Option<String> {
    use std::io::Read;
    const MAX: u64 = 2 << 20;
    let file = std::fs::File::open(path).ok()?;
    if !file
        .metadata()
        .ok()
        .is_some_and(|m| m.is_file() && m.len() <= MAX)
    {
        return None;
    }
    let mut text = String::new();
    file.take(MAX + 1).read_to_string(&mut text).ok()?;
    (text.len() <= MAX as usize).then_some(text)
}

pub(super) fn local(folder: &Path, player: &str, artist: &str, title: &str) -> Option<Sheet> {
    let ext = match player {
        "qqmusic" => "qrc",
        "cloudmusic" => "yrc",
        "kugou" => "krc",
        _ => return None,
    };
    for name in players::lyric_names(artist, title) {
        let file = folder.join(players::lrc_name(&name)).with_extension(ext);
        let Some(raw) = read(&file) else { continue };
        let sheet = match ext {
            "qrc" => Some(crate::qrc::parse(&raw)),
            "yrc" => timed::yrc(&raw),
            _ => timed::krc(&raw),
        };
        if let Some(s) = sheet.filter(|s| !s.1.is_empty()) {
            return Some(s);
        }
    }
    None
}

fn ncm_text(data: &serde_json::Value) -> Option<(&str, Sheet)> {
    if data["pureMusic"] == true {
        return Some(("", Default::default()));
    }
    let lyric = |key: &str| data[key]["lyric"].as_str().filter(|s| s.len() <= 2 << 20);
    for key in ["yrc", "klyric"] {
        if let Some(raw) = lyric(key) {
            if let Some(sheet) = timed::yrc(raw) {
                return Some((raw, sheet));
            }
        }
    }
    let raw = lyric("lrc")?;
    let lines = parse_lrc(raw);
    (!lines.is_empty()).then_some((raw, (lines, Default::default())))
}

fn valid_id(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

pub(super) fn fetch_ncm(id: &str) -> Option<Sheet> {
    if !valid_id(id) || !ONLINE.load(Relaxed) {
        return None;
    }
    let url = format!(
        "https://music.163.com/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1&yv=-1",
        enc(id)
    );
    let raw = crate::net::text(&url, 4 << 20, 6, &[("Referer", "https://music.163.com/")])?;
    let data = serde_json::from_str(&raw).ok()?;
    let (text, sheet) = ncm_text(&data)?;
    if !text.is_empty() && ONLINE.load(Relaxed) {
        let folder = kept();
        let ext = if sheet.1.is_empty() { "lrc" } else { "yrc" };
        let _ = crate::dist::write(&folder.join(format!("ncm-{id}.{ext}")), text.as_bytes());
        crate::store::thin(&folder, KEPT, |name| {
            name.starts_with("ncm-") && (name.ends_with(".yrc") || name.ends_with(".lrc"))
        });
    }
    Some(sheet)
}

fn netease(id: &str) -> Option<Sheet> {
    if !valid_id(id) {
        return None;
    }
    let name = format!("ncm-{id}");
    for folder in [dir(), kept()] {
        if let Some(s) = read(&folder.join(format!("{name}.yrc"))).and_then(|t| timed::yrc(&t)) {
            return Some(s);
        }
    }
    // 老版逐行缓存不应挡住首次逐字查询。没有逐字版本的曲目用新缓存避免每次联网。
    let lrc = |folder: PathBuf| {
        let lines = parse_lrc(&read(&folder.join(format!("{name}.lrc")))?);
        (!lines.is_empty()).then_some((lines, Default::default()))
    };
    lrc(kept()).or_else(|| fetch_ncm(id)).or_else(|| lrc(dir()))
}

fn kugou_dir() -> Option<PathBuf> {
    let ini = super::roaming()?.join(r"KuGou8\KuGou.ini");
    if std::fs::metadata(&ini).ok()?.len() > 2 << 20 {
        return None;
    }
    let bytes = std::fs::read(ini).ok()?;
    let ini = if let Some(b) = bytes.strip_prefix(&[255, 254]) {
        String::from_utf16_lossy(
            &b.chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect::<Vec<_>>(),
        )
    } else {
        crate::plugin::decode(&bytes)
    };
    let path = ini
        .lines()
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("LyricPath"))?
        .1;
    let folder = PathBuf::from(path.trim().trim_matches('"'));
    matches!(folder.components().next(), Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
        .then_some(folder).filter(|p| p.is_absolute())
}

fn kugou(folder: &Path, artist: &str, title: &str, duration: f64) -> Option<Sheet> {
    if artist.trim().is_empty() || title.trim().is_empty() {
        return None;
    }
    let expected = crate::qrc::norm(&format!("{artist} - {title}"));
    let mut files = Vec::new();
    for entry in std::fs::read_dir(folder).ok()?.flatten().take(20000) {
        let path = entry.path();
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("krc"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|f| f.to_str()) else {
            continue;
        };
        // 酷狗可能在文件名后附带版本标识、编号和校验字段。
        let mut parts = stem.rsplitn(4, '-');
        let name = match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(tail), Some(num), Some(hash), Some(prefix))
                if hash.len() == 32
                    && hash
                        .bytes()
                        .chain(tail.bytes())
                        .all(|b| b.is_ascii_hexdigit())
                    && !num.is_empty()
                    && num.bytes().all(|b| b.is_ascii_digit()) =>
            {
                prefix
            }
            _ => stem,
        };
        if crate::qrc::norm(name) == expected {
            if let Ok(m) = entry.metadata() {
                files.push((m.modified().ok(), path));
            }
        }
    }
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(8)
        .filter_map(|(_, path)| timed::krc(&read(&path)?))
        .find(|s| duration <= 0. || s.0.last().is_some_and(|l| l.0 <= duration + 3.))
}

pub(super) fn native(
    player: &str,
    artist: &str,
    title: &str,
    dur: f64,
    ncm_id: Option<&str>,
) -> Option<Sheet> {
    if let Some(id) = ncm_id {
        return netease(id);
    }
    let folder = match player {
        "qqmusic" => Some(crate::qrc::dir()?),
        "kugou" => Some(kugou_dir()?),
        "cloudmusic" => None,
        _ => return None,
    };
    // 切歌后播放器写入曲目记录和歌词有延迟。等待时检查是否仍是同一首。
    let mut scanned = None;
    for attempt in 0..8 {
        if attempt != 0 {
            std::thread::sleep(Duration::from_millis(450));
            if !get(|n| player_id(&n.app) == player && n.artist == artist && n.title == title)
                .unwrap_or(false)
            {
                return None;
            }
        }
        let duration = get(|n| (n.title == title && n.artist == artist).then_some(n.dur))
            .flatten()
            .filter(|d| *d > 0.)
            .unwrap_or(dur);
        match player {
            "cloudmusic" => {
                if let Some(song) = crate::ncm::now(title) {
                    if duration <= 0. || song.dur <= 0. || (song.dur - duration).abs() < 3. {
                        return netease(&song.id);
                    }
                }
            }
            "qqmusic" => {
                if let Some(sheet) = crate::qrc::local(folder.as_ref()?, artist, title, duration) {
                    return Some(sheet);
                }
            }
            "kugou" => {
                let folder = folder.as_ref()?;
                let modified = folder.metadata().ok()?.modified().ok();
                if attempt != 0 && attempt != 7 && modified == scanned {
                    continue;
                }
                scanned = modified;
                if let Some(sheet) = kugou(folder, artist, title, duration) {
                    return Some(sheet);
                }
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn netease_prefers_words_then_legacy_then_lines() {
        let mut response = json!({"lrc":{"lyric":"[00:01]line"},"yrc":{"lyric":"[1000,500](1000,500,0)A"},"klyric":{"lyric":"[1000,500](1000,500,0)B"}});
        assert_eq!(ncm_text(&response).unwrap().1 .0[0].1, "A");
        response["yrc"]["lyric"] = "invalid".into();
        assert_eq!(ncm_text(&response).unwrap().1 .0[0].1, "B");
        response["klyric"] = serde_json::Value::Null;
        let (_, (lines, words)) = ncm_text(&response).unwrap();
        assert!(words.is_empty());
        assert_eq!(lines[0].1, "line");
        assert!(!valid_id("../101") && valid_id("101"));
    }

    #[test]
    fn local_files_and_kugou_version_matching() {
        let folder = std::env::temp_dir().join(format!("deskglaze-timed-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let krc = "[1000,500]<0,500,0>A";
        for (id, ext, body) in [
            ("cloudmusic", "yrc", "[1000,500](1000,500,0)A"),
            ("qqmusic", "qrc", "[1000,500]A(1000,500)"),
            ("kugou", "krc", krc),
        ] {
            let path = folder.join(format!("Artist - Track.{ext}"));
            std::fs::write(&path, body).unwrap();
            let (lines, marks) = local(&folder, id, "Artist", "Track").unwrap();
            assert_eq!(lines[0].0, 1.);
            assert_eq!(timed::progress(&marks[0], 1.25), Some((0, 1, 0.5)));
            std::fs::remove_file(path).unwrap();
        }
        let path = folder.join("Artist - Track-0123456789abcdef0123456789abcdef-42-1a.krc");
        std::fs::write(&path, krc).unwrap();
        assert!(kugou(&folder, "Artist", "Track", 31.).is_some());
        assert!(kugou(&folder, "Another", "Track", 31.).is_none());
        std::fs::write(&path, [0xff, 0xfe, 0x01]).unwrap();
        assert!(kugou(&folder, "Artist", "Track", 31.).is_none());
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
