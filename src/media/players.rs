//! Windows 的媒体标识、窗口进程和商店应用 ID 可能指向同一个播放器。
use std::path::Path;

pub fn player_id(app: &str) -> String {
    let mut name = app.rsplit(['\\', '/']).next().unwrap_or_default().trim().to_lowercase();
    if name.ends_with(".exe") { name.truncate(name.len() - 4); }
    let family = name.split_once('!').map(|(pkg, _)| pkg.split('_').next().unwrap_or(pkg));
    match (name.as_str(), family) {
        ("汽水音乐" | "soda music" | "sodamusiclauncher", _) => "sodamusic",
        ("腾讯qq音乐" | "qq音乐" | "tencent.qqmusic", _) => "qqmusic",
        ("网易云音乐" | "netease.cloudmusic", _) => "cloudmusic",
        ("酷狗音乐" | "kugoumusic", _) => "kugou",
        ("波点音乐" | "bodian" | "bodianmusic", _) => "bodian_pc",
        ("酷我音乐" | "kuwomusic", _) => "kwmusic",
        ("apple music" | "amplibraryagent" | "appleinc.applemusic", _)
        | (_, Some("appleinc.applemusic")) => "applemusic",
        ("spotifyab.spotifymusic", _) | (_, Some("spotifyab.spotifymusic")) => "spotify",
        ("cloudy music", _) => "cloudy",
        ("com.xhd2005.puretone" | "弥音" | "弥音 melune" | "melune", _) => "melune-desktop",
        _ => return name,
    }.into()
}

pub(super) fn artist<'a>(app: &str, value: &'a str, album: &str) -> &'a str {
    let value = value.trim();
    if album.trim().is_empty() && player_id(app) == "applemusic" {
        if let Some((name, _)) = value.split_once(" — ").filter(|(name, _)| !name.trim().is_empty()) {
            return name.trim();
        }
    }
    value
}

/// 整秒重复上报时保持连续，拖动进度或跨秒跳转仍立即校正。
pub(super) fn smooth_seconds(here: f64, reported: f64, ticks: i64) -> f64 {
    if ticks % 10_000_000 == 0 && (0.0..1.).contains(&(here - reported)) { here } else { reported }
}

pub(super) fn lrc_name(name: &str) -> String {
    let safe: String = name.chars().take(120).map(|c| {
        if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }
    }).collect();
    format!("{safe}.lrc")
}

pub(super) fn lyric_names(artist: &str, title: &str) -> [String; 3] {
    [format!("{artist} - {title}"), format!("{title} - {artist}"), title.to_owned()]
}

/// 只在用户的 lyrics 目录中查找，避免把缓存里其他版本的同名歌当成当前曲目。
pub(super) fn own_lrc(dir: &Path, artist: &str, title: &str) -> Option<Vec<(f64, String)>> {
    for name in lyric_names(artist, title) {
        let path = dir.join(lrc_name(&name));
        if !path.metadata().is_ok_and(|m| m.is_file() && m.len() <= 2 << 20) { continue; }
        if let Ok(text) = std::fs::read_to_string(path) {
            let lines = super::parse_lrc(&text);
            if !lines.is_empty() { return Some(lines); }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn player_windows() {
        for (id, exe) in [
            ("汽水音乐", "SodaMusic.exe"), ("Tencent.QQMusic", "QQMusic.exe"),
            ("网易云音乐", "cloudmusic.exe"), ("波点音乐", "bodian_pc.exe"),
            ("酷狗音乐", "KuGou.exe"), ("酷我音乐", "KwMusic.exe"),
            ("AppleInc.AppleMusic_x!App", "AppleMusic.exe"),
            ("com.xhd2005.puretone", "melune-desktop.exe"), ("弥音 MELUNE", "melune-desktop.exe"),
            ("SpotifyAB.SpotifyMusic_x!Spotify", "Spotify.exe"), ("Cloudy", "Cloudy.exe"),
        ] { assert_eq!(player_id(id), player_id(exe)); }
        assert_ne!(player_id("SpotifyAB.SpotifyMusicFake_x!App"), player_id("Spotify"));
        assert_ne!(player_id("Cloudy"), player_id("CloudMusic.exe"));
    }
    #[test]
    fn metadata_and_clock() {
        assert_eq!(artist("AppleMusic.exe", " A — B ", ""), "A");
        assert_eq!(artist("Cloudy", " A — B ", ""), "A — B");
        assert_eq!(artist("Apple Music", " A — B ", "C"), "A — B");
        assert_eq!(smooth_seconds(12.8, 12.0, 120000000), 12.8);
        assert_eq!(smooth_seconds(12.8, 6.0, 60000000), 6.);
        assert_eq!(smooth_seconds(12.8, 12.2, 122000000), 12.2);
        assert_eq!(lrc_name("../A:B"), ".._A_B.lrc");
    }
}
