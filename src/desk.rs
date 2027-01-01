//! 桌面图标的显隐和位置。顶栏和 Dock 占位会改变屏幕的可用区域，Explorer 随之重排图标，退出后也不会还原，
//! 多块屏时还可能把副屏的图标挪走。所以占位之前记下位置，占位之后纠正同屏重排和跨屏移动，退出时放回原处。
//! 主人自己挪过的不动；桌面设成「自动排列图标」时完全不管。
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::{w, Interface};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod organize;
pub use organize::{can_undo, organize};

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

pub fn double_click(enabled: bool, changed: impl FnOnce(bool)) {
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
        change_visibility(&visibility_file(), hidden, crate::taskbar::guard_alive(), |to| d.set_hidden(to))?;
        changed(!hidden);
        Ok(())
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

// .state 给守护进程还原 Windows 原状，.last 只在 DeskGlaze 或 Explorer 重启后使用。
// 记住的是绝对状态。两次双击回到原状时，仍要更新 .last。
fn save_last(path: &Path, hidden: Option<bool>) -> std::io::Result<()> {
    let last = path.with_extension("last");
    if let Some(hidden) = hidden {
        return crate::dist::write(&last, if hidden { b"hidden" } else { b"visible" });
    }
    match std::fs::remove_file(last) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

pub fn remember_visibility(hidden: Option<bool>) {
    if cfg!(feature = "shot") { return; }
    note("保存桌面图标显隐", save_last(&visibility_file(), hidden).map_err(Into::into));
}

/// 启用时也可能已经双击隐藏。退出前再取一次，兼顾从 Explorer 菜单做的修改。
pub fn capture_visibility() {
    if cfg!(feature = "shot") { return; }
    note("记录桌面图标显隐", (|| {
        let hidden = Desk::open()?.hidden()?;
        save_last(&visibility_file(), Some(hidden))?;
        Ok(())
    })());
}

fn apply_last(path: &Path, guarded: bool, current: impl FnOnce() -> windows::core::Result<bool>,
    mut set: impl FnMut(bool) -> windows::core::Result<()>) -> windows::core::Result<()> {
    // 启动时可能还没能还原上次的记录，不能把临时状态当成这次的原状。
    recover_visibility(path, None, &mut set)?;
    let target = match std::fs::read(path.with_extension("last")) {
        Ok(v) if v == b"hidden" => true,
        Ok(v) if v == b"visible" => false,
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let hidden = current()?;
    if hidden != target { change_visibility(path, hidden, guarded, set)?; }
    Ok(())
}

/// 登录时桌面视图可能晚于任务栏就绪。失败时由界面定时器重试，不阻塞启动。
pub fn resume_visibility() -> bool {
    if cfg!(feature = "shot") { return true; }
    let result = Desk::open().and_then(|d| {
        apply_last(&visibility_file(), crate::taskbar::guard_alive(), || d.hidden(), |hidden| d.set_hidden(hidden))
    });
    let ok = result.is_ok();
    note("应用上次桌面图标显隐", result);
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
struct Memo {
    screens: String,
    before: Icons,
    /// 整理前是目标，整理后是实际位置。
    after: Icons,
    done: bool,
    retries: u8,
}
/// 问 Explorer 时会顺带处理别的消息，可能又绕回这里，所以每次都取出来用、用完放回，不占着锁
static MEMO: Mutex<Option<Memo>> = Mutex::new(None);

fn file() -> std::path::PathBuf { crate::config::dir().join("desktop.state") }
fn update_file() -> std::path::PathBuf { crate::config::dir().join("desktop.update") }
fn saved() -> Option<Memo> { Memo::parse(&std::fs::read_to_string(file()).ok()?) }

impl Memo {
    fn new(screens: String, now: Icons) -> Self {
        Self { screens, before: now.clone(), after: now, ..Default::default() }
    }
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
        now.iter().filter(|(k, p)| !self.done || self.after.get(*k) == Some(*p)).filter_map(|(k, p)| self.before.get(k).filter(|b| *b != p).map(|b| (k.clone(), *b))).collect()
    }
    /// 释放占位前已经认下手动移动，之后的变化才是 Explorer 重排。
    fn for_exit(live: Option<Self>, screens: String, now: Icons) -> Self {
        let Some(mut m) = live.filter(|m| m.screens == screens) else { return Self::new(screens, now) };
        if m.done {
            m.fold(&now);
            m.after = now;
            m.done = false;
        }
        m
    }
    fn arrange(&self, now: Icons, all: &[(RECT, RECT)], cell: Pos, snap: bool,
        apply: impl FnOnce(&Icons) -> windows::core::Result<Icons>) -> windows::core::Result<Icons> {
        let moves = lost(&self.after, &now, all, cell, snap);
        if moves.is_empty() { return Ok(now); }
        let placed = apply(&moves)?;
        if !lost(&self.after, &placed, all, cell, snap).is_empty() {
            return Err(windows::core::Error::new(E_FAIL, "Explorer 尚未应用桌面图标位置"));
        }
        Ok(placed)
    }
}

fn has(r: &RECT, p: Pos) -> bool { p.0 >= r.left && p.0 < r.right && p.1 >= r.top && p.1 < r.bottom }

/// 对齐网格时，工作区变高或变矮后行距也可能变化。用 Explorer 当前的网格原点，
/// 否则按旧行距放回的最后一行会和倒数第二行挤在一起。
fn grid_origin(now: &Icons, w: RECT, (dx, dy): Pos) -> Option<Pos> {
    let mut origins = now.values().filter(|&&p| has(&w, p)).map(|&(x, y)|
        (w.left + (x - w.left) % dx, w.top + (y - w.top) % dy));
    let origin = origins.next()?;
    origins.all(|p| p == origin).then_some(origin)
}

/// 屏是 (整块, 可用区域)。Explorer 有时把同一屏两侧的图标整批排到左边。
/// 同屏只处理至少两个图标偏离原位超过半格的情况，保留小幅避让和单个图标的拖动。
fn lost(before: &Icons, now: &Icons, all: &[(RECT, RECT)], cell: Pos, snap: bool) -> Icons {
    let at = |p: Pos| all.iter().position(|s| has(&s.0, p));
    let (dx, dy) = cell;
    let far = |a: Pos, b: Pos| a.0.abs_diff(b.0) > (dx / 2) as u32 || a.1.abs_diff(b.1) > (dy / 2) as u32;
    let mut count = vec![0; all.len()];
    let mut occupied = Vec::new();
    let mut pending = Vec::new();
    for (k, &p) in now {
        let Some(&b) = before.get(k) else { occupied.push(p); continue };
        let Some(i) = at(b) else { occupied.push(p); continue };
        let same = at(p) == Some(i);
        if same && !far(p, b) { occupied.push(p); continue; }
        if same { count[i] += 1; }
        pending.push((k, p, b, i, same));
    }
    pending.retain(|&(_, p, _, i, same)| {
        if same && count[i] < 2 { occupied.push(p); return false; }
        true
    });

    if pending.is_empty() { return Icons::new(); }
    let grids: Vec<_> = all.iter().map(|&(_, w)| if snap { grid_origin(now, w, cell) } else { None }).collect();
    // 先留出原位，再安排需要避开顶栏和 Dock 的图标，避免整行被压在同一个格子里。
    let fit = |b: Pos, w: RECT| (b.0.min(w.right - dx).max(w.left), b.1.min(w.bottom - dy).max(w.top));
    pending.sort_unstable_by_key(|&(k, _, b, i, _)| (b != fit(b, all[i].1), i, b.1, b.0, k));
    let mut moves = Icons::new();
    let mut crowded = Vec::new();
    let free = |p: Pos, taken: &[Pos]| !taken.iter().any(|q| p.0.abs_diff(q.0) < dx as u32 && p.1.abs_diff(q.1) < dy as u32);
    for (k, p, b, i, _) in pending {
        let w = all[i].1;
        let dest = if let Some((x, y)) = grids[i] {
            let align = |v: i32, start: i32, end: i32, step: i32|
                start + ((v - start + step / 2) / step).clamp(0, (end - start) / step - 1) * step;
            if w.right - x < dx || w.bottom - y < dy { return Icons::new(); }
            (align(b.0, x, w.right, dx), align(b.1, y, w.bottom, dy))
        } else {
            if w.right - w.left < dx || w.bottom - w.top < dy { return Icons::new(); }
            fit(b, w)
        };
        if !free(dest, &occupied) {
            crowded.push((k, p, dest, i));
            continue;
        }
        occupied.push(dest);
        if dest != p { moves.insert(k.clone(), dest); }
    }
    let mut vacancies = HashMap::new();
    for (k, p, dest, i) in crowded {
        let slots = vacancies.entry(i).or_insert_with(|| {
            let w = all[i].1;
            let (left, top) = grids[i].unwrap_or((w.left, w.top));
            (top..=w.bottom - dy).step_by(dy as usize).flat_map(|y|
                (left..=w.right - dx).step_by(dx as usize).map(move |x| (x, y)))
                .filter(|&q| free(q, &occupied)).collect::<Vec<_>>()
        });
        let nearest = slots.iter().enumerate().min_by_key(|&(_, &(x, y))|
            i64::from(x - dest.0).pow(2) + i64::from(y - dest.1).pow(2));
        // 这一批可能互换位置，排不下时不能只执行一半，覆盖仍留在原地的图标。
        let Some((index, _)) = nearest else { return Icons::new() };
        let q = slots.swap_remove(index);
        if q != p { moves.insert(k.clone(), q); }
    }
    moves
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
    fn manual() -> windows::core::Result<Option<Self>> {
        let d = Self::open()?;
        let flags = unsafe { d.view.GetCurrentFolderFlags()? };
        Ok((flags & FWF_AUTOARRANGE.0 as u32 == 0).then_some(d))
    }
    fn cell(&self) -> Pos { let mut p = POINT::default(); unsafe { let _ = self.view.GetSpacing(&mut p); } (p.x.clamp(32, 400), p.y.clamp(32, 400)) }
    fn each(&self, mut f: impl FnMut(String, Pidl, Pos, &IShellItem)) -> windows::core::Result<()> {
        unsafe {
            for i in 0..self.view.ItemCount(SVGIO_ALLVIEW)? {
                // 数的途中图标可能增减，单个取不到就跳过
                let (Ok(id), Ok(item)) = (self.view.Item(i).map(Pidl), self.view.GetItem::<IShellItem>(i)) else { continue };
                let (Ok(p), Ok(n)) = (self.view.GetItemPosition(id.0), item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)) else { continue };
                let name = n.to_string().unwrap_or_default();
                CoTaskMemFree(Some(n.0 as _));
                if !name.is_empty() { f(name, id, (p.x + self.org.0, p.y + self.org.1), &item); }
            }
        }
        Ok(())
    }
    fn icons(&self) -> windows::core::Result<Icons> {
        let mut m = Icons::new();
        self.each(|k, _, p, _| { m.insert(k, p); })?;
        // 登录时已有桌面视图也可能还没枚举出图标，空结果不能冲掉已有记录。
        if m.is_empty() { return Err(windows::core::Error::new(E_FAIL, "Explorer 尚未返回桌面图标")); }
        Ok(m)
    }
    fn put(&self, to: &Icons) -> windows::core::Result<()> {
        if to.is_empty() { return Ok(()); }
        let mut moves = Vec::new();
        self.each(|k, id, _, _| if let Some(&p) = to.get(&k) { moves.push((id, p)); })?;
        self.position(&moves)
    }
    fn position(&self, moves: &[(Pidl, Pos)]) -> windows::core::Result<()> {
        let v: Vec<*const ITEMIDLIST> = moves.iter().map(|(id, _)| id.0 as *const _).collect();
        if v.is_empty() { return Ok(()); }
        let at: Vec<_> = moves.iter().map(|(_, (x, y))| POINT { x: x - self.org.0, y: y - self.org.1 }).collect();
        unsafe { self.view.SelectAndPositionItems(v.len() as u32, v.as_ptr(), Some(at.as_ptr()), SVSI_POSITIONITEM.0 as u32) }
    }
}

fn save(path: &Path, m: &Memo) {
    if let Err(e) = crate::dist::write(path, m.text().as_bytes()) {
        crate::config::log(&format!("保存桌面图标失败: {e}"));
    }
}

fn note(what: &str, r: windows::core::Result<()>) {
    if let Err(e) = r {
        // windows-rs 在 COM 返回空接口时给出 Error::empty()，直接打印会显示「操作成功完成」。
        if e.code().0 == 0 { crate::config::log(&format!("{what}失败: Explorer 未返回桌面接口")); }
        else { crate::config::log(&format!("{what}失败: {e}")); }
    }
}

fn retry<T>(delays: &[u64], mut read: impl FnMut() -> windows::core::Result<T>) -> windows::core::Result<T> {
    let mut result = read();
    for &ms in delays {
        if result.is_ok() { break; }
        std::thread::sleep(Duration::from_millis(ms));
        result = read();
    }
    result
}

// 更新看护等待主进程和守护进程收尾后才启动新版。只交接一次，更新中断不能影响日后手动启动。
fn take_update(path: &Path, screens: &str) -> Option<Memo> {
    let age = path.metadata().ok()?.modified().ok()?.elapsed().ok()?;
    let saved = std::fs::read_to_string(path).ok()?;
    std::fs::remove_file(path).ok()?;
    if age > Duration::from_secs(90) { return None; }
    let mut m = Memo::parse(&saved)?;
    if m.screens != screens || m.after.is_empty() { return None; }
    m.done = false;
    Some(m)
}

/// 占位之前：记下图标现在的位置。上次没来得及还原的（崩溃、关机）先还原
pub fn remember() {
    if cfg!(feature = "shot") { return; }
    let screens = layout();
    if let Some(m) = take_update(&update_file(), &screens) {
        // 新版占位后的目标是旧版退出前的布局。退出新版仍应恢复最初的未占位布局。
        *MEMO.lock().unwrap() = Some(m);
        return;
    }
    note("记录桌面图标", (|| {
        let old = saved().filter(|m| m.screens == screens);
        // 任务栏能响应时桌面视图未必已经就绪。重新取视图，成功前不删除旧快照。
        let snapshot = retry(&[100, 200, 400, 800], || {
            let Some(d) = Desk::manual()? else { return Ok(None) };
            let mut now = d.icons()?;
            if let Some(m) = &old {
                let back = m.undo(&now);
                d.put(&back)?;
                now.extend(back);
            }
            Ok(Some(Memo::new(screens.clone(), now)))
        })?;
        if snapshot.is_none() { return Ok(forget()); }
        *MEMO.lock().unwrap() = snapshot;
        Ok(())
    })());
}
/// 占位即将改变：先认下主人这段时间自己挪动的
pub fn before_change() {
    if cfg!(feature = "shot") { return; }
    let Some(mut m) = MEMO.lock().unwrap().take() else { return };
    // 上次改变后 Explorer 还没排完，分不清是谁挪的
    if m.done {
        if let Ok(v) = Desk::open().and_then(|d| d.icons()) {
            m.fold(&v);
            m.after.clone_from(&m.before);
            m.done = false;
        }
    }
    *MEMO.lock().unwrap() = Some(m);
}
/// 占位生效后找回图标。Explorer 尚未排完时由定时器稍后重试，避免阻塞界面。
pub fn settle() -> bool {
    if cfg!(feature = "shot") { return false; }
    let Some(mut m) = MEMO.lock().unwrap().take() else { return false };
    if m.screens != layout() { forget(); return false; }
    let result = (|| {
        let d = Desk::open()?;
        let flags = unsafe { d.view.GetCurrentFolderFlags()? };
        if flags & FWF_AUTOARRANGE.0 as u32 != 0 { return Ok(None); }
        let snap = flags & FWF_SNAPTOGRID.0 as u32 != 0;
        m.arrange(d.icons()?, &screens(), d.cell(), snap, |moves| {
            d.put(moves)?;
            d.icons()
        }).map(Some)
    })();
    let again = result.is_err() && m.retries < 2;
    match result {
        Ok(None) => { forget(); return false; }
        Ok(Some(now)) => {
            m.after = now;
            save(&file(), &m);
        }
        Err(_) if again => m.retries += 1,
        Err(e) => note("整理桌面图标", Err(e)),
    }
    // 放弃重试后也要保护后续的手动拖动，不能一直当作刚启动。
    if !again { m.done = true; m.retries = 0; }
    *MEMO.lock().unwrap() = Some(m);
    again
}
/// 显示器增减或分辨率变了：图标本来就会重排，旧位置作废
pub fn check() { let old = MEMO.lock().unwrap().as_ref().is_some_and(|m| m.screens != layout()); if old { forget(); } }
fn forget() { *MEMO.lock().unwrap() = None; let _ = std::fs::remove_file(file()); }

/// 在工作区仍保持原样时取最后一次快照。即使登录时没拿到视图，也能在更新前补记。
pub fn before_exit(updating: bool) {
    if cfg!(feature = "shot") { return; }
    let mut live = MEMO.lock().unwrap().take();
    let screens = layout();
    let result = retry(&[100, 200], || Desk::manual()?.map(|d| d.icons()).transpose());
    match result {
        Ok(None) => return forget(),
        Ok(Some(now)) => {
            // 登录时重试耗尽的情况下，仍可用上次的记录辨认哪些图标一直没动。
            let m = Memo::for_exit(live.or_else(saved), screens, now);
            if updating { save(&update_file(), &m); }
            live = Some(m);
        }
        Err(e) => note("退出前记录桌面图标", Err(e)),
    }
    *MEMO.lock().unwrap() = live;
}

/// 占位释放、任务栏恢复之后：把被 Explorer 挪动的图标放回原处
pub fn restore() {
    if cfg!(feature = "shot") { return; }
    let live = MEMO.lock().unwrap().take();
    let Some(m) = live.or_else(saved) else { return };
    if m.screens != layout() {
        let _ = std::fs::remove_file(file());
        return;
    }
    let r = retry(&[100, 200], || {
        let Some(d) = Desk::manual()? else { return Ok(()) };
        d.put(&m.undo(&d.icons()?))
    });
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
    fn remembered_visibility_survives_exit_and_guard_recovery() {
        use std::cell::Cell;
        let dir = std::env::temp_dir().join(format!("deskglaze-remember-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("desktop-icons.state");
        let pid = std::process::id();
        for before in [false, true] {
            let desktop = Cell::new(before);
            let set = |hidden| { desktop.set(hidden); Ok(()) };
            let current = || Ok(desktop.get());
            // 先双击，随后才打开记忆选项。正常退出必须只消耗还原记录。
            change_visibility(&path, before, true, set).unwrap();
            save_last(&path, Some(desktop.get())).unwrap();
            recover_visibility(&path, None, set).unwrap();
            assert_eq!(desktop.get(), before);
            assert!(!path.exists());

            // 缺失守护进程或 Explorer 尚未就绪时，保留选择，等待重试。
            assert!(apply_last(&path, false, current, set).is_err());
            assert!(apply_last(&path, true, || Err(E_FAIL.into()), set).is_err());
            assert_eq!(desktop.get(), before);
            assert!(!path.exists());
            apply_last(&path, true, current, set).unwrap();
            assert_eq!(desktop.get(), !before);
            assert_eq!(original(&path).unwrap(), Some((pid, before)));

            // 上一次的还原还没成功（如 Explorer 重启），也要保留真正的原状。
            apply_last(&path, true, current, set).unwrap();
            assert_eq!(desktop.get(), !before);
            recover_visibility(&path, Some(pid), set).unwrap();
            assert_eq!(desktop.get(), before);
            apply_last(&path, true, current, set).unwrap();
            assert_eq!(desktop.get(), !before);

            // 再次双击回到原状。即使没有还原记录，也要记住新的选择。
            change_visibility(&path, desktop.get(), true, set).unwrap();
            save_last(&path, Some(desktop.get())).unwrap();
            assert!(!path.exists());
            apply_last(&path, true, current, |_| panic!("已经是目标状态")).unwrap();
            desktop.set(!before);
            apply_last(&path, true, current, set).unwrap();
            assert_eq!(desktop.get(), before);
            // 关闭记忆不会动桌面，也不能清掉本次退出所需的还原记录。
            save_last(&path, None).unwrap();
            assert_eq!(original(&path).unwrap(), Some((pid, !before)));
            recover_visibility(&path, None, set).unwrap();
            assert_eq!(desktop.get(), !before);
        }
        let untouched = || panic!("没有有效选择时不应读取桌面");
        let unexpected = |_| panic!("没有有效选择时不应修改桌面");
        apply_last(&path, true, untouched, unexpected).unwrap();
        std::fs::write(path.with_extension("last"), b"broken").unwrap();
        apply_last(&path, true, untouched, unexpected).unwrap();
        save_last(&path, None).unwrap();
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
    fn desktop_retry_stops_on_success_and_limits_failures() {
        let mut calls = 0;
        let result = retry(&[0; 4], || {
            calls += 1;
            if calls < 3 { Err(windows::core::Error::empty()) } else { Ok(42) }
        });
        assert_eq!(result.unwrap(), 42);
        assert_eq!(calls, 3);
        calls = 0;
        let result = retry(&[0; 2], || {
            calls += 1;
            Err::<(), _>(windows::core::Error::empty())
        });
        assert!(result.is_err());
        assert_eq!(calls, 3);
    }

    #[test]
    fn update_keeps_manual_positions_across_both_explorer_reflows() {
        let before = icons(&[("left", (0, 0)), ("right", (1800, 0)), ("deleted", (200, 0))]);
        let after = icons(&[("left", (0, 60)), ("right", (1800, 60)), ("deleted", (200, 60))]);
        let live = Memo { screens: "screen".into(), before, after, done: true, ..Default::default() };
        // 主人移动 right、删掉 deleted，新增 new。退出和重启时 Explorer 各重排一次。
        let active = icons(&[("left", (0, 60)), ("right", (1600, 360)), ("new", (1400, 460))]);
        let exit = Memo::for_exit(Some(live), "screen".into(), active.clone());
        let mut desktop = icons(&[("left", (100, 300)), ("right", (0, 100)), ("new", (0, 200))]);
        desktop.extend(exit.undo(&desktop));
        assert_eq!(desktop, icons(&[("left", (0, 0)), ("right", (1600, 360)), ("new", (1400, 460))]));

        let path = std::env::temp_dir().join(format!("deskglaze-update-{}.state", std::process::id()));
        save(&path, &exit);
        let mut resumed = take_update(&path, "screen").unwrap();
        assert!(take_update(&path, "screen").is_none());
        let all = [(r(0, 0, 1920, 1080), r(0, 30, 1920, 1000))];
        let mut current = icons(&[("left", (100, 360)), ("right", (0, 160)), ("new", (0, 260)), ("added", (500, 560))]);
        // Explorer 已接收请求但位置没变时，保留原目标留待下一次整理。
        assert!(resumed.arrange(current.clone(), &all, (100, 100), true, |_| Ok(current.clone())).is_err());
        current = resumed.arrange(current.clone(), &all, (100, 100), true, |moves| {
            current.extend(moves.clone());
            Ok(current)
        }).unwrap();
        assert_eq!(current.remove("added"), Some((500, 560)));
        assert_eq!(current, active);
        resumed.after = current.clone();
        resumed.done = true;
        let quit = Memo::for_exit(Some(resumed), "screen".into(), current.clone());
        current.extend(quit.undo(&current));
        assert_eq!(current, desktop);
    }

    #[test]
    fn update_can_snapshot_at_exit_when_login_failed_and_discards_stale_layouts() {
        let now = icons(&[("right", (1500, 20)), ("bottom", (1000, 800))]);
        let exit = Memo::for_exit(None, "same".into(), now.clone());
        assert_eq!(exit.before, now);
        assert_eq!(exit.after, now);
        let saved = Memo::parse("same\n1500|0|1500|20|right\n100|0|100|20|bottom\n");
        let recovered = Memo::for_exit(saved, "same".into(), now.clone());
        assert_eq!(recovered.before, icons(&[("right", (1500, 0)), ("bottom", (1000, 800))]));
        assert_eq!(recovered.after, now);
        let path = std::env::temp_dir().join(format!("deskglaze-stale-{}.state", std::process::id()));
        save(&path, &exit);
        assert!(take_update(&path, "different").is_none());
        assert!(!path.exists());
        save(&path, &exit);
        std::fs::File::options().write(true).open(&path).unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(120)).unwrap();
        assert!(take_update(&path, "same").is_none());
        assert!(!path.exists());
    }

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
        let mut m = Memo { screens: "x".into(), before: icons(&[("a", (0, 0)), ("b", (0, 100)), ("c", (0, 200))]), after: icons(&[("a", (0, 30)), ("b", (0, 130)), ("c", (0, 200))]), done: true, ..Default::default() };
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
    fn desktop_reflow_preserves_both_sides_and_bottom_row() {
        let all = [(r(0, 0, 1920, 1080), r(0, 0, 1920, 1000))];
        let before = icons(&[("left", (0, 0)), ("right", (1596, 202)), ("far", (1824, 0)), ("bottom", (760, 909))]);
        let now = icons(&[("left", (0, 294)), ("right", (76, 0)), ("far", (0, 98)), ("bottom", (304, 980))]);
        let moves = lost(&before, &now, &all, (76, 98), false);
        assert_eq!(moves, icons(&[("left", (0, 0)), ("right", (1596, 202)), ("far", (1824, 0)), ("bottom", (760, 902))]));
        let mut settled = now;
        settled.extend(moves);
        assert!(lost(&before, &settled, &all, (76, 98), false).is_empty());
        // 整理后手动拖走的图标，退出时不再放回去。
        let memo = Memo { before, after: settled.clone(), done: true, ..Default::default() };
        settled.insert("far".into(), (300, 400));
        assert_eq!(memo.undo(&settled), icons(&[("bottom", (760, 909))]));
    }

    #[test]
    fn snapped_reflow_keeps_ten_rows_on_both_sides_after_spacing_changes() {
        let all = [(r(0, 0, 1920, 1080), r(0, 0, 1920, 1000))];
        let (mut before, mut now) = (Icons::new(), Icons::new());
        for (index, col) in [0, 1, 2, 3, 21, 22, 23, 24].into_iter().enumerate() {
            for row in 0..10 {
                let k = format!("{col}-{row}");
                before.insert(k.clone(), (14 + col * 76, 7 + row * 101));
                now.insert(k, (14 + row * 76, 7 + index as i32 * 98));
            }
        }
        now.extend(lost(&before, &now, &all, (76, 98), true));
        for (k, (x, y)) in before {
            assert_eq!(now[&k], (x, 7 + (y - 7) / 101 * 98), "{k}");
        }
    }

    #[test]
    fn reflow_skips_the_batch_when_the_work_area_is_full() {
        let all = [(r(0, 0, 200, 200), r(0, 0, 200, 100))];
        let before = icons(&[("a", (0, 0)), ("b", (100, 0))]);
        let now = icons(&[("a", (100, 0)), ("b", (0, 100)), ("new", (0, 0))]);
        assert!(lost(&before, &now, &all, (100, 100), false).is_empty());
    }

    #[test]
    fn reflow_reserves_existing_icons_and_uses_nearest_free_cell() {
        let all = [(r(0, 0, 400, 400), r(0, 0, 400, 300))];
        let before = icons(&[("a", (200, 200)), ("b", (200, 300)), ("c", (300, 300))]);
        let now = icons(&[("a", (0, 0)), ("b", (0, 100)), ("c", (0, 200)), ("new", (100, 200))]);
        let moves = lost(&before, &now, &all, (100, 100), false);
        assert_eq!(moves["a"], (200, 200));
        assert_eq!(moves["c"], (300, 200));
        assert_eq!(moves["b"], (200, 100));
        assert!(!moves.contains_key("new"));
    }

    #[test]
    fn a_single_drag_on_another_monitor_is_not_a_reflow() {
        let all = [(r(0, 0, 800, 600), r(0, 0, 800, 600)), (r(-800, 0, 0, 600), r(-800, 30, 0, 600))];
        let before = icons(&[("a", (200, 0)), ("b", (300, 0)), ("c", (-400, 0)), ("d", (-100, 0))]);
        let now = icons(&[("a", (0, 0)), ("b", (0, 100)), ("c", (-400, 30)), ("d", (-700, 300))]);
        assert_eq!(lost(&before, &now, &all, (100, 100), false), icons(&[("a", (200, 0)), ("b", (300, 0))]));
    }

    #[test]
    fn finds_lost_icons() {
        // 副屏在左边，坐标为负
        let all = [(r(0, 0, 1920, 1080), r(0, 30, 1920, 1000)), (r(-1920, 0, 0, 1080), r(-1920, 30, 0, 1000))];
        let before = icons(&[("a", (10, 0)), ("b", (-1900, 0)), ("c", (-100, 1000)), ("d", (-500, 500))]);
        let now = icons(&[("a", (10, 30)), ("b", (200, 30)), ("c", (5000, 5000)), ("d", (-500, 530)), ("new", (9000, 0))]);
        // 同一块屏里的小挪动不管；跑到主屏的、看不见的送回副屏，并避开顶栏和 Dock
        assert_eq!(lost(&before, &now, &all, (100, 100), false), icons(&[("b", (-1900, 30)), ("c", (-100, 900))]));
    }
    #[test]
    fn memo_roundtrip() {
        let m = Memo { screens: "0,0,1920,1080,1".into(), before: icons(&[("C:\\桌面\\a.lnk", (-5, 0))]), after: icons(&[("C:\\桌面\\a.lnk", (-5, 30))]), done: true, ..Default::default() };
        assert_eq!(Memo::parse(&m.text()), Some(m));
        assert!(Memo::parse("").is_none() && Memo::parse("x\n1|2|坏的\n").unwrap().before.is_empty());
    }
}
