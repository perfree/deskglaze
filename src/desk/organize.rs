//! 用户主动整理：仅在同一屏的现有坐标间交换文件图标，不改变文件或系统排列选项。
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::HSTRING;
use windows::Win32::System::SystemServices::{SFGAO_FILESYSTEM, SFGAO_FLAGS, SFGAO_FOLDER, SFGAO_LINK, SFGAO_STREAM};

type Screen = (String, RECT, f32);
fn monitors() -> Vec<Screen> {
    crate::view::displays().into_iter().map(|s| (s.id, s.rect, s.dpi)).collect()
}

// 与占位恢复的 MEMO 分开。主动整理等同于手动拖动，原有的 Memo::fold 会认下新位置。
struct Undo { screens: Vec<Screen>, before: Icons, after: Icons }
static LAST: Mutex<Option<Undo>> = Mutex::new(None);

pub fn can_undo() -> bool { LAST.lock().unwrap().is_some() }

fn previous(last: &mut Option<Undo>, screens: &[Screen], now: &Icons) -> Result<Icons, &'static str> {
    // 连新增、删除或不参与排列的图标也要核对，防止把旧位置上的新图标盖掉。
    match last {
        Some(u) if u.screens == screens && u.after == *now => Ok(u.before.clone()),
        _ => { *last = None; Err("desk.changed") }
    }
}

fn kind(path: &str, attrs: SFGAO_FLAGS) -> Option<u8> {
    if !attrs.contains(SFGAO_FILESYSTEM) { return None; }
    if attrs.contains(SFGAO_LINK) { return Some(1); }
    // Explorer 将可浏览的压缩包也标为目录，它们同时有 STREAM 属性。
    if attrs.contains(SFGAO_FOLDER) && !attrs.contains(SFGAO_STREAM) { return Some(0); }
    let ext = Path::new(path).extension().and_then(|s| s.to_str()).unwrap_or_default();
    Some(match ext.to_ascii_lowercase().as_str() {
        "lnk" | "url" | "exe" | "msi" | "appref-ms" | "bat" | "cmd" => 1,
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "md" |
        "rtf" | "odt" | "ods" | "odp" | "wps" | "et" | "dps" => 2,
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "heic" | "avif" | "tif" | "tiff" => 3,
        "mp3" | "wav" | "flac" | "aac" | "m4a" | "ogg" | "mp4" | "mkv" | "avi" | "mov" | "webm" | "wmv" => 4,
        "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "iso" => 5,
        _ => 6,
    })
}

fn sorted(now: &Icons, kinds: &HashMap<String, u8>, screens: &[Screen]) -> Icons {
    let mut to = now.clone();
    for (_, rect, _) in screens {
        let mut files: Vec<_> = kinds.iter().filter(|(k, _)| has(rect, now[*k])).map(|(k, &n)| {
            (k, n, HSTRING::from(Path::new(k).file_name().unwrap_or_default()))
        }).collect();
        let mut slots: Vec<Pos> = files.iter().map(|(k, ..)| now[*k]).collect();
        slots.sort_unstable(); // 先 x 再 y，列内从上到下。
        files.sort_unstable_by(|a, b| a.1.cmp(&b.1)
            .then_with(|| unsafe { StrCmpLogicalW(&a.2, &b.2) }.cmp(&0))
            .then_with(|| a.0.cmp(b.0)));
        for ((k, ..), p) in files.into_iter().zip(slots) { to.insert(k.clone(), p); }
    }
    to
}

/// Explorer 的跨进程调用可能重入。只在读写撤销记录时短暂加锁。
pub fn organize(undo: bool) -> Result<(), &'static str> {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if cfg!(feature = "shot") || BUSY.swap(true, Ordering::AcqRel) { return Err("desk.busy"); }
    let result = apply(undo);
    BUSY.store(false, Ordering::Release);
    result
}

fn apply(undo: bool) -> Result<(), &'static str> {
    let pending = || MEMO.lock().unwrap().as_ref().is_some_and(|m| !m.done);
    if pending() { return Err("desk.busy"); }
    let screens = monitors();
    let d = Desk::manual().map_err(|_| "desk.failed")?.ok_or("desk.auto")?;
    let mut now = Icons::new();
    let mut kinds = HashMap::new();
    let mut ids = Vec::new();
    // 只问 Explorer 当前的桌面视图，不打开文件或解析快捷方式的目标。
    d.each(|k, id, p, item| {
        if !undo {
            let attrs = unsafe { item.GetAttributes(SFGAO_FILESYSTEM | SFGAO_FOLDER | SFGAO_STREAM | SFGAO_LINK) };
            if let Some(n) = attrs.ok().and_then(|a| kind(&k, a)) { kinds.insert(k.clone(), n); }
        }
        now.insert(k.clone(), p);
        ids.push((k, id));
    }).map_err(|_| "desk.failed")?;
    let count = unsafe { d.view.ItemCount(SVGIO_ALLVIEW) }.map_err(|_| "desk.failed")?;
    if count as usize != now.len() || ids.len() != now.len() || screens != monitors() { return Err("desk.busy"); }
    let to = if undo {
        previous(&mut LAST.lock().unwrap(), &screens, &now)?
    } else {
        sorted(&now, &kinds, &screens)
    };
    let moves: Vec<_> = ids.into_iter().filter(|(k, _)| to[k] != now[k]).map(|(k, id)| (id, to[&k])).collect();
    if moves.is_empty() { return Err("desk.sorted"); }
    let flags = unsafe { d.view.GetCurrentFolderFlags() }.map_err(|_| "desk.failed")?;
    if flags & FWF_AUTOARRANGE.0 as u32 != 0 { return Err("desk.auto"); }
    if pending() { return Err("desk.busy"); }
    d.position(&moves).map_err(|_| "desk.failed")?;
    *LAST.lock().unwrap() = (!undo).then_some(Undo { screens, before: now, after: to });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn screen(left: i32) -> Screen {
        (left.to_string(), RECT { left, right: left + 800, top: 0, bottom: 600 }, 1.0)
    }
    #[test]
    fn file_types_follow_shell_attributes() {
        let f = SFGAO_FILESYSTEM;
        assert_eq!(kind("::{bin}", SFGAO_FOLDER), None);
        assert_eq!(kind("folder.jpg", f | SFGAO_FOLDER), Some(0));
        assert_eq!(kind("link", f | SFGAO_LINK | SFGAO_FOLDER), Some(1));
        assert_eq!(kind("archive.Zip", f | SFGAO_FOLDER | SFGAO_STREAM), Some(5));
        for (i, ext) in ["LNK", "docx", "PNG", "mp4", "7z", "other"].iter().enumerate() {
            assert_eq!(kind(&format!("a.{ext}"), f), Some(i as u8 + 1));
        }
    }
    #[test]
    fn sort_reuses_each_screens_file_slots_and_can_be_undone() {
        let screens = [screen(0), screen(-800)];
        let now: Icons = [("a.jpg", (20, 10)), ("::{bin}", (20, 135)), ("b10.lnk", (20, 220)),
            ("b2.lnk", (200, 2)), ("z", (200, 130)), ("d.txt", (-730, 120)), ("c.exe", (-400, 10)),
            ("offscreen", (999, 5))].into_iter().map(|(k, p)| (k.into(), p)).collect();
        let kinds = now.keys().filter(|k| !k.starts_with("::")).map(|k| {
            (k.clone(), if k == "z" { 0 } else { kind(k, SFGAO_FILESYSTEM).unwrap() })
        }).collect();
        let after = sorted(&now, &kinds, &screens);
        for (new, old) in [("z", "a.jpg"), ("b2.lnk", "b10.lnk"), ("b10.lnk", "b2.lnk"), ("a.jpg", "z"),
            ("c.exe", "d.txt"), ("d.txt", "c.exe"), ("::{bin}", "::{bin}"), ("offscreen", "offscreen")] {
            assert_eq!(after[new], now[old]);
        }
        assert_eq!(sorted(&after, &kinds, &screens), after);
        let last = || Some(Undo { screens: screens.to_vec(), before: now.clone(), after: after.clone() });
        assert_eq!(previous(&mut last(), &screens, &after), Ok(now.clone()));
        assert_eq!(previous(&mut last(), &screens[..1], &after), Err("desk.changed"));
        let mut moved = after.clone();
        moved.insert("z".into(), (300, 200));
        let mut record = last();
        assert_eq!(previous(&mut record, &screens, &moved), Err("desk.changed"));
        assert!(record.is_none());
        let mut removed = after.clone();
        removed.remove("::{bin}");
        assert_eq!(previous(&mut last(), &screens, &removed), Err("desk.changed"));
    }
    #[test]
    fn dock_exit_keeps_user_sort_and_respects_undo() {
        let before = Icons::from([("b".into(), (20, 10)), ("a".into(), (20, 110))]);
        let live = Icons::from([("b".into(), (20, 40)), ("a".into(), (20, 140))]);
        let memo = Memo { before: before.clone(), after: live.clone(), done: true, ..Default::default() };
        let sorted = sorted(&live, &HashMap::from([("b".into(), 0), ("a".into(), 0)]), &[screen(0)]);
        assert_eq!(Memo::for_exit(Some(memo.clone()), String::new(), sorted.clone()).before, sorted);
        assert_eq!(Memo::for_exit(Some(memo), String::new(), live).before, before);
    }
}
