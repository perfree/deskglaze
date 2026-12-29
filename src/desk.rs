//! 桌面图标的显隐和位置。顶栏和 Dock 占位会改变屏幕的可用区域，Explorer 随之重排图标，退出后也不会还原，
//! 多块屏时还可能把副屏的图标挪走。所以占位之前记下位置，占位之后把跑到别的屏的送回去，退出时放回原处。
//! 主人自己挪过的不动；桌面设成「自动排列图标」时完全不管。
use std::collections::HashMap;
use std::sync::Mutex;
use windows::core::{w, Interface};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Pos = (i32, i32);
type Icons = HashMap<String, Pos>;

#[derive(Clone, Copy)]
struct Click { target: isize, pt: POINT, time: u32 }

impl Click {
    fn near(self, p: POINT, size: Pos) -> bool {
        self.pt.x.abs_diff(p.x) <= (size.0.max(0) / 2) as u32 &&
        self.pt.y.abs_diff(p.y) <= (size.1.max(0) / 2) as u32
    }
    fn pairs(self, next: Self, delay: u32, size: Pos) -> bool {
        self.target != 0 && self.target == next.target && next.time.wrapping_sub(self.time) <= delay && self.near(next.pt, size)
    }
}

static PENDING: Mutex<Option<(Click, Click)>> = Mutex::new(None);

/// 鼠标线程只配对，不能在全局钩子里等待 Explorer。
pub unsafe fn mouse(msg: u32, m: &MSLLHOOKSTRUCT) {
    thread_local! { static FIRST: std::cell::Cell<Option<Click>> = const { std::cell::Cell::new(None) }; }
    let first = FIRST.take();
    if m.flags & LLMHF_INJECTED != 0 { return; }
    if msg == WM_LBUTTONUP {
        FIRST.set(first.filter(|c| c.near(m.pt, (GetSystemMetrics(SM_CXDRAG) * 2, GetSystemMetrics(SM_CYDRAG) * 2))));
        return;
    }
    if msg != WM_LBUTTONDOWN { return; }
    let hit = WindowFromPoint(m.pt);
    let next = Click { target: hit.0 as isize, pt: m.pt, time: m.time };
    let Some(first) = first.filter(|c| c.pairs(next, GetDoubleClickTime(), (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)))) else {
        FIRST.set(Some(next));
        return;
    };
    let Some(&ui) = crate::APP_CTL.get() else { return };
    if crate::taskbar::pid_of(hit) != crate::taskbar::pid_of(GetShellWindow()) { return; }
    if let Ok(mut pending) = PENDING.try_lock() {
        *pending = Some((first, next));
        let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_DESKTOP_CLICK), LPARAM(0));
    }
}

/// 只有列表自身代表空白。子项、子对象以及无法识别的位置都不处理。
fn background(hit: &VARIANT) -> bool {
    unsafe {
        let v = &hit.Anonymous.Anonymous;
        v.vt == VT_I4 && v.Anonymous.lVal == CHILDID_SELF as i32
    }
}

fn accessible_list(hit: HWND) -> windows::core::Result<IAccessible> {
    unsafe {
        let mut obj = std::ptr::null_mut();
        AccessibleObjectFromWindow(hit, OBJID_CLIENT.0 as u32, &IAccessible::IID, &mut obj)?;
        if obj.is_null() { return Err(E_POINTER.into()); }
        Ok(IAccessible::from_raw(obj))
    }
}

// 跨进程拿到的 IFolderView2 可能不提供 IOleWindow，沿桌面窗口层级找图标列表。
fn desktop_view(root: HWND) -> Option<HWND> {
    unsafe {
        if !matches!(crate::tasks::class_of(root).as_str(), "Progman" | "WorkerW")
            || crate::taskbar::pid_of(root) != crate::taskbar::pid_of(GetShellWindow()) { return None; }
        FindWindowExW(Some(root), None, w!("SHELLDLL_DefView"), None).ok().filter(|h| !h.0.is_null())
    }
}

pub fn double_click(enabled: bool) {
    let Some((first, last)) = PENDING.lock().unwrap().take() else { return };
    if !enabled { return; }
    let hit = HWND(last.target as _);
    note("切换桌面图标", (|| unsafe {
        let root = GetAncestor(hit, GA_ROOT);
        let view = desktop_view(root);
        if view.is_none() && hit != GetShellWindow() { return Ok(()); }
        // 每次向 Shell 取当前视图，兼容 Explorer 重启及用户通过桌面菜单改变显示状态。
        let d = Desk::open()?;
        let hidden = d.hidden()?;
        let on_list = view.and_then(|v| FindWindowExW(Some(v), None, w!("SysListView32"), None).ok()) == Some(hit);
        if hidden {
            // 列表隐藏后鼠标可能直接落在桌面宿主上。
            if !on_list && Some(hit) != view && hit != root { return Ok(()); }
        } else {
            if !on_list { return Ok(()); }
            let list = accessible_list(hit)?;
            for p in [first.pt, last.pt] {
                if !background(&list.accHitTest(p.x, p.y)?) { return Ok(()); }
            }
        }
        if WindowFromPoint(last.pt) != hit { return Ok(()); }
        change_visibility(&visibility_file(), hidden, crate::taskbar::guard_alive(), |to| d.set_hidden(to))
    })());
}

// 显隐与桌面布局无关。自动排列、屏幕变化和位置快照清理都不能丢掉恢复记录。
fn visibility_file() -> std::path::PathBuf { crate::config::dir().join("desktop-icons.state") }

fn original(path: &std::path::Path) -> std::io::Result<Option<(u32, bool)>> {
    let text = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let bad = || std::io::Error::from(std::io::ErrorKind::InvalidData);
    let (owner, hidden) = text.split_once('|').ok_or_else(bad)?;
    Ok(Some((owner.parse().map_err(|_| bad())?, hidden.parse().map_err(|_| bad())?)))
}

/// 先持久化第一次双击前的状态，确认恢复后才删除。没有守护进程时只允许还原。
fn change_visibility(path: &std::path::Path, hidden: bool, guarded: bool, set: impl FnOnce(bool) -> windows::core::Result<()>) -> windows::core::Result<()> {
    use std::io::Write;
    let saved = original(path)?;
    let before = saved.map_or(hidden, |s| s.1);
    if before == hidden {
        if !guarded { return Err(windows::core::Error::new(E_FAIL, "守护进程不可用，保留桌面图标原状")); }
        let tmp = path.with_extension("tmp");
        let mut f = std::fs::File::create(&tmp)?;
        write!(f, "{}|{before}", std::process::id())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(tmp, path)?;
    }
    set(!hidden)?;
    if before != hidden { std::fs::remove_file(path)?; }
    Ok(())
}

fn recover_visibility(path: &std::path::Path, owner: Option<u32>, set: impl FnOnce(bool) -> windows::core::Result<()>) -> windows::core::Result<()> {
    let Some((pid, hidden)) = original(path)? else { return Ok(()) };
    // 旧守护进程不能干扰刚启动的新实例。
    if owner.is_some_and(|p| p != pid) { return Ok(()); }
    set(hidden)?;
    if original(path)? == Some((pid, hidden)) { std::fs::remove_file(path)?; }
    Ok(())
}

pub fn restore_visibility(owner: Option<u32>) -> bool {
    if cfg!(feature = "shot") { return true; }
    let result = recover_visibility(&visibility_file(), owner, |hidden| Desk::open()?.set_hidden(hidden));
    let ok = result.is_ok();
    note("还原桌面图标显隐", result);
    ok
}

/// 自动隐藏只是临时改变工作区。重启三秒整理会把期间的手动移动误当作 Explorer 重排。
pub enum Change { Layout, AutoHide }

impl Change {
    pub fn needs_snapshot(self, previous: &[[i32; 4]], next: &[[i32; 4]]) -> bool {
        matches!(self, Self::Layout) && !previous.is_empty() && previous != next
    }
}

/// 占位前、占位后的位置，以及记录时的屏幕布局：布局变了，旧位置就没有意义
#[derive(Clone, Debug, Default, PartialEq)]
struct Memo { screens: String, before: Icons, after: Icons, /** Explorer 已经排完，after 有效 */ done: bool }
/// 问 Explorer 时会顺带处理别的消息，可能又绕回这里，所以每次都取出来用、用完放回，不占着锁
static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

fn file() -> std::path::PathBuf { crate::config::dir().join("desktop.state") }

impl Memo {
    /// 每行：占位前 x|y|占位后 x|y|图标；第一行是屏幕布局
    fn text(&self) -> String {
        let mut s = format!("{}\n", self.screens);
        for (k, b) in &self.before { if let Some(a) = self.after.get(k) { s += &format!("{}|{}|{}|{}|{k}\n", b.0, b.1, a.0, a.1); } }
        s
    }
    fn parse(s: &str) -> Option<Memo> {
        let mut l = s.lines();
        let mut m = Memo { screens: l.next()?.into(), done: true, ..Default::default() };
        for l in l {
            let mut p = l.splitn(5, '|');
            let mut n = || p.next()?.parse::<i32>().ok();
            let (Some(a), Some(b), Some(c), Some(d)) = (n(), n(), n(), n()) else { continue };
            let Some(k) = p.next() else { continue };
            m.before.insert(k.into(), (a, b));
            m.after.insert(k.into(), (c, d));
        }
        Some(m)
    }
    /// 占位期间主人自己挪过、新放上来的，以现在的位置为准
    fn fold(&mut self, now: &Icons) {
        for (k, p) in now { if self.after.get(k) != Some(p) { self.before.insert(k.clone(), *p); } }
        self.before.retain(|k, _| now.contains_key(k));
    }
    /// 退出时要放回去的：只有 Explorer 挪动的那些
    fn undo(&self, now: &Icons) -> Icons {
        now.iter().filter(|(k, p)| self.after.get(*k) == Some(*p)).filter_map(|(k, p)| self.before.get(k).filter(|b| *b != p).map(|b| (k.clone(), *b))).collect()
    }
}

fn has(r: &RECT, p: Pos) -> bool { p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom }
/// 占位后跑到别的屏、或者哪块屏上都看不到的图标：送回原来那块屏的可用区域。屏是 (整块, 可用区域)
fn lost(before: &Icons, now: &Icons, all: &[(RECT, RECT)], cell: Pos) -> Icons {
    let at = |p: Pos| all.iter().position(|s| has(&s.0, p));
    now.iter().filter_map(|(k, p)| {
        let b = *before.get(k)?;
        let i = at(b)?;
        if at(*p) == Some(i) { return None; }
        let w = all[i].1;
        let fit = |v: i32, a: i32, z: i32, c: i32| v.min(z - c).max(a);
        Some((k.clone(), (fit(b.0, w.left, w.right, cell.0), fit(b.1, w.top, w.bottom, cell.1))))
    }).collect()
}

fn screens() -> Vec<(RECT, RECT)> { crate::view::displays().iter().map(|i| (i.rect, crate::view::work_of(i.mon).unwrap_or(i.rect))).collect() }
fn layout() -> String {
    let mut v: Vec<String> = crate::view::displays().iter().map(|i| format!("{},{},{},{},{}", i.rect.left, i.rect.top, i.rect.right, i.rect.bottom, i.dpi)).collect();
    v.sort();
    v.join(";")
}

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl { fn drop(&mut self) { unsafe { CoTaskMemFree(Some(self.0 as _)); } } }

/// 取正在运行的 Explorer 的桌面视图，调用线程须已初始化 COM。
pub(crate) fn shell_view() -> windows::core::Result<IShellView> {
    unsafe {
        let w: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_ALL)?;
        let (none, mut h) = (VARIANT::default(), 0);
        let d = w.FindWindowSW(&none, &none, SWC_DESKTOP, &mut h, SWFO_NEEDDISPATCH)?;
        let b: IShellBrowser = d.cast::<IServiceProvider>()?.QueryService(&SID_STopLevelBrowser)?;
        b.QueryActiveShellView()
    }
}

/// 桌面的图标视图；坐标原点是所有屏拼起来的左上角
struct Desk { view: IFolderView2, org: Pos }
impl Desk {
    fn hidden(&self) -> windows::core::Result<bool> {
        Ok(unsafe { self.view.GetCurrentFolderFlags()? } & FWF_NOICONS.0 as u32 != 0)
    }
    fn set_hidden(&self, hidden: bool) -> windows::core::Result<()> {
        if self.hidden()? == hidden { return Ok(()); }
        let mask = FWF_NOICONS.0 as u32;
        unsafe { self.view.SetCurrentFolderFlags(mask, if hidden { mask } else { 0 })?; }
        if self.hidden()? != hidden { return Err(windows::core::Error::new(E_FAIL, "Explorer 未应用桌面图标显隐状态")); }
        Ok(())
    }
    fn open() -> windows::core::Result<Desk> {
        unsafe {
            Ok(Desk { view: shell_view()?.cast()?, org: (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN)) })
        }
    }
    fn auto(&self) -> bool { unsafe { self.view.GetCurrentFolderFlags() }.map_or(true, |f| f & FWF_AUTOARRANGE.0 as u32 != 0) }
    fn cell(&self) -> Pos { let mut p = POINT::default(); unsafe { let _ = self.view.GetSpacing(&mut p); } (p.x.clamp(32, 400), p.y.clamp(32, 400)) }
    fn each(&self, mut f: impl FnMut(String, Pidl, Pos)) -> windows::core::Result<()> {
        unsafe {
            for i in 0..self.view.ItemCount(SVGIO_ALLVIEW)? {
                // 数的途中图标可能增减，单个取不到就跳过
                let (Ok(id), Ok(item)) = (self.view.Item(i).map(Pidl), self.view.GetItem::<IShellItem>(i)) else { continue };
                let (Ok(p), Ok(n)) = (self.view.GetItemPosition(id.0), item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)) else { continue };
                let name = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as _));
                if !name.is_empty() { f(name, id, (p.x + self.org.0, p.y + self.org.1)); }
            }
        }
        Ok(())
    }
    fn icons(&self) -> windows::core::Result<Icons> { let mut m = Icons::new(); self.each(|k, _, p| { m.insert(k, p); })?; Ok(m) }
    fn put(&self, to: &Icons) -> windows::core::Result<()> {
        if to.is_empty() { return Ok(()); }
        let (mut ids, mut at) = (vec![], vec![]);
        self.each(|k, id, _| if let Some(p) = to.get(&k) { ids.push(id); at.push(POINT { x: p.0 - self.org.0, y: p.1 - self.org.1 }); })?;
        let v: Vec<*const ITEMIDLIST> = ids.iter().map(|i| i.0 as *const _).collect();
        if v.is_empty() { return Ok(()); }
        unsafe { self.view.SelectAndPositionItems(v.len() as u32, v.as_ptr(), Some(at.as_ptr()), SVSI_POSITIONITEM.0 as u32) }
    }
}

fn save(m: &Memo) { let _ = std::fs::write(file(), m.text()); }
fn note(what: &str, r: windows::core::Result<()>) { if let Err(e) = r { crate::config::log(&format!("{what}: {e}")); } }

/// 占位之前：记下图标现在的位置。上次没来得及还原的（崩溃、关机）先还原
pub fn remember() {
    if cfg!(feature = "shot") { return; }
    note("记录桌面图标", (|| {
        if file().exists() { restore(); }
        let d = Desk::open()?;
        if d.auto() { return Ok(()); }
        let v = d.icons()?;
        *MEMO.lock().unwrap() = Some(Memo { screens: layout(), before: v.clone(), after: v, done: false });
        Ok(())
    })());
}
/// 占位即将改变：先认下主人这段时间自己挪动的
pub fn before_change() {
    if cfg!(feature = "shot") { return; }
    let Some(mut m) = MEMO.lock().unwrap().take() else { return };
    // 上次改变后 Explorer 还没排完，分不清是谁挪的
    if m.done { if let Ok(v) = Desk::open().and_then(|d| d.icons()) { m.fold(&v); m.done = false; } }
    *MEMO.lock().unwrap() = Some(m);
}
/// 占位生效、Explorer 排完之后：找回跑丢的图标，记下现在的位置
pub fn settle() {
    if cfg!(feature = "shot") { return; }
    let Some(mut m) = MEMO.lock().unwrap().take() else { return };
    if m.screens != layout() { return forget(); }
    note("整理桌面图标", (|| {
        let d = Desk::open()?;
        if d.auto() { return Ok(()); }
        d.put(&lost(&m.before, &d.icons()?, &screens(), d.cell()))?;
        m.after = d.icons()?;
        m.done = true;
        save(&m);
        Ok(())
    })());
    *MEMO.lock().unwrap() = Some(m);
}
/// 显示器增减或分辨率变了：图标本来就会重排，旧位置作废
pub fn check() { let old = MEMO.lock().unwrap().as_ref().is_some_and(|m| m.screens != layout()); if old { forget(); } }
fn forget() { *MEMO.lock().unwrap() = None; let _ = std::fs::remove_file(file()); }

/// 占位释放、任务栏恢复之后：把被 Explorer 挪动的图标放回原处
pub fn restore() {
    if cfg!(feature = "shot") { return; }
    let live = MEMO.lock().unwrap().take();
    let Some(mut m) = live.or_else(|| Memo::parse(&std::fs::read_to_string(file()).ok()?)) else { return };
    if m.screens != layout() {
        let _ = std::fs::remove_file(file());
        return;
    }
    let r = (|| {
        let d = Desk::open()?;
        if d.auto() { return Ok(()); }
        let now = d.icons()?;
        // 刚占位就退出：还没来得及记占位后的位置，全部放回
        if !m.done { m.after = now.clone(); }
        d.put(&m.undo(&now))
    })();
    if r.is_ok() {
        let _ = std::fs::remove_file(file());
    } else {
        note("还原桌面图标", r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "需要真实 Explorer 桌面，只读取视图和空白区域，不切换显隐"]
    fn live_desktop_hit_test() {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            {
                let d = Desk::open().unwrap();
                let mut after = None;
                let view = desktop_view(GetShellWindow()).or_else(|| (0..64).find_map(|_| {
                    let h = FindWindowExW(None, after, w!("WorkerW"), None).ok()?;
                    after = Some(h);
                    desktop_view(h)
                })).expect("桌面视图");
                if !d.hidden().unwrap() {
                    let h = FindWindowExW(Some(view), None, w!("SysListView32"), None).unwrap();
                    let list = accessible_list(h).unwrap();
                    let mut r = RECT::default();
                    GetWindowRect(h, &mut r).unwrap();
                    assert!((1..10).any(|k| {
                        let x = r.left + (r.right - r.left) * k / 10;
                        let y = r.top + (r.bottom - r.top) / 2;
                        list.accHitTest(x, y).is_ok_and(|v| background(&v))
                    }));
                }
            }
            CoUninitialize();
        }
    }

    #[test]
    fn visibility_recovery_survives_crashes_and_explorer_restarts() {
        let dir = std::env::temp_dir().join(format!("deskglaze-icons-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("desktop-icons.state");
        let pid = std::process::id();
        let fail = |_| Err(windows::core::Error::from(E_FAIL));
        let unexpected = |_| panic!("不应触碰桌面");
        recover_visibility(&path, None, unexpected).unwrap();
        assert!(change_visibility(&path, false, false, unexpected).is_err());
        assert!(change_visibility(&dir.join("missing").join("icons"), false, true, unexpected).is_err());
        for before in [false, true] {
            change_visibility(&path, before, true, |to| {
                assert_eq!(original(&path).unwrap(), Some((pid, before)));
                assert_ne!(to, before);
                Ok(())
            }).unwrap();
            recover_visibility(&path, Some(pid + 1), unexpected).unwrap();
            assert!(recover_visibility(&path, Some(pid), fail).is_err());
            assert!(path.exists());
            recover_visibility(&path, Some(pid), |to| { assert_eq!(to, before); Ok(()) }).unwrap();
            assert!(!path.exists());
            // 连续双击两次已回到原状，之后退出不再改动。
            change_visibility(&path, before, true, |_| Ok(())).unwrap();
            change_visibility(&path, !before, false, |to| { assert_eq!(to, before); Ok(()) }).unwrap();
            recover_visibility(&path, None, unexpected).unwrap();
        }
        // Explorer 在调用中途出错，无法断定是否生效，下次启动仍有原状态。
        assert!(change_visibility(&path, false, true, fail).is_err());
        recover_visibility(&path, None, |to| { assert!(!to); Ok(()) }).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn desktop_clicks_require_same_window_time_and_position() {
        let a = Click { target: 1, pt: POINT { x: -1234, y: 45 }, time: u32::MAX - 99 };
        let b = Click { pt: POINT { x: -1232, y: 44 }, time: 100, ..a };
        assert!(a.pairs(b, 200, (4, 4)));
        assert!(!a.pairs(b, 199, (4, 4)));
        assert!(!a.pairs(b, 200, (2, 4)));
        assert!(!a.pairs(Click { target: 2, ..b }, 200, (4, 4)));
        assert!(background(&VARIANT::from(0i32)));
        assert!(!background(&VARIANT::from(1i32)));
        assert!(!background(&VARIANT::default()));
    }
    fn icons(v: &[(&str, Pos)]) -> Icons { v.iter().map(|(k, p)| (k.to_string(), *p)).collect() }
    fn r(l: i32, t: i32, r: i32, b: i32) -> RECT { RECT { left: l, top: t, right: r, bottom: b } }

    #[test]
    fn auto_hide_does_not_restart_desktop_snapshot() {
        let shown = [[0, 45, 108, 0], [0; 4]];
        let hidden = [[0, 0, 108, 0], [0; 4]];
        assert!(!Change::AutoHide.needs_snapshot(&shown, &hidden));
        assert!(!Change::AutoHide.needs_snapshot(&hidden, &shown));
        assert!(Change::Layout.needs_snapshot(&shown, &hidden));
        assert!(!Change::Layout.needs_snapshot(&shown, &shown));
        assert!(!Change::Layout.needs_snapshot(&[], &shown));
    }

    #[test]
    fn manual_icon_moves_survive_auto_hide() {
        let before = icons(&[("a", (10, 5)), ("b", (-600, 20)), ("c", (140, 5))]);
        let after = icons(&[("a", (10, 50)), ("b", (-600, 20)), ("c", (140, 50))]);
        let mut m = Memo { before, after, done: true, ..Default::default() };
        // 单屏顶栏收起后，主人挪动主屏和副屏的图标，c 仍在 Explorer 挪到的位置。
        let now = icons(&[("a", (330, 400)), ("b", (-300, 150)), ("c", (140, 50))]);
        if Change::AutoHide.needs_snapshot(&[[0, 45, 0, 0], [0; 4]], &[[0; 4]; 2]) {
            m.after = now.clone();
        }
        assert_eq!(m.undo(&now), icons(&[("c", (140, 5))]));
    }

    #[test]
    fn puts_back_only_what_explorer_moved() {
        let mut m = Memo { screens: "x".into(), before: icons(&[("a", (0, 0)), ("b", (0, 100)), ("c", (0, 200))]), after: icons(&[("a", (0, 30)), ("b", (0, 130)), ("c", (0, 200))]), done: true };
        // b 被主人挪走了，d 是新放的，c 本来就没动
        let now = icons(&[("a", (0, 30)), ("b", (500, 500)), ("c", (0, 200)), ("d", (90, 90))]);
        assert_eq!(m.undo(&now), icons(&[("a", (0, 0))]));
        // 占位再次改变前先认下来：之后退出时 b、d 留在主人放的地方
        m.fold(&now);
        assert_eq!(m.before, icons(&[("a", (0, 0)), ("b", (500, 500)), ("c", (0, 200)), ("d", (90, 90))]));
        // 删掉的不再记
        m.fold(&icons(&[("a", (0, 30))]));
        assert_eq!(m.before.len(), 1);
    }
    #[test]
    fn finds_lost_icons() {
        // 副屏在左边，坐标为负
        let all = [(r(0, 0, 1920, 1080), r(0, 30, 1920, 1000)), (r(-1920, 0, 0, 1080), r(-1920, 30, 0, 1000))];
        let before = icons(&[("a", (10, 0)), ("b", (-1900, 0)), ("c", (-100, 1000)), ("d", (-500, 500))]);
        let now = icons(&[("a", (10, 30)), ("b", (200, 30)), ("c", (5000, 5000)), ("d", (-500, 530)), ("new", (9000, 0))]);
        // 同一块屏里的小挪动不管；跑到主屏的、看不见的送回副屏，并避开顶栏和 Dock
        assert_eq!(lost(&before, &now, &all, (100, 100)), icons(&[("b", (-1900, 30)), ("c", (-100, 900))]));
    }
    #[test]
    fn memo_roundtrip() {
        let m = Memo { screens: "0,0,1920,1080,1".into(), before: icons(&[("C:\\桌面\\a.lnk", (-5, 0))]), after: icons(&[("C:\\桌面\\a.lnk", (-5, 30))]), done: true };
        assert_eq!(Memo::parse(&m.text()), Some(m));
        assert!(Memo::parse("").is_none() && Memo::parse("x\n1|2|坏的\n").unwrap().before.is_empty());
    }
}
