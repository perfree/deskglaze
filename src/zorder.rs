//! 显示桌面时只避开还原中的窗口。应用的层级由界面线程在同一次最小化、还原之间核对。
use crate::{gfx::on_top, tasks::{self, hw}};
use std::cell::Cell;
use std::sync::{Mutex, atomic::{AtomicBool, Ordering}};
use windows::core::{w, Result};
use windows::Win32::Foundation::*;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::WindowsAndMessaging::*;

const KEEP: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0);

/// 隐藏窗口也参与 Z 序。普通层宿主建好立即停底，失败就销毁。
pub fn park_new(h: HWND) -> Result<HWND> {
    unsafe {
        SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, KEEP | SWP_NOOWNERZORDER)
            .and_then(|_| if ordinary(h) { Ok(()) } else { Err(windows::core::Error::empty()) })
            .inspect_err(|_| { let _ = DestroyWindow(h); })?;
    }
    Ok(h)
}

pub fn desktop() -> Option<HWND> {
    crate::layer::desktop_shell_front().map(|d| d.0).or_else(|| crate::layer::desktop_shell().map(|d| d.0))
}

pub fn desktop_topmost() -> bool { desktop().is_some_and(on_top) }

/// 桌面前面可能只有隐藏的输入法，也可能一个窗口都没有。只看它实际压住了谁。
fn raised(desk: HWND, relevant: impl Fn(HWND) -> bool) -> bool {
    unsafe {
        if on_top(desk) { return true; }
        if !IsWindowVisible(desk).as_bool() { return false; }
        let mut cur = desk;
        for _ in 0..2048 {
            let Ok(w) = GetWindow(cur, GW_HWNDNEXT) else { break };
            if w == cur || w == desk { break; }
            cur = w;
            if IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() && !on_top(w)
                && relevant(w) && application(w) && tasks::cloaked(w) == 0 { return true; }
        }
        false
    }
}

fn busy_except(candidate: HWND) -> bool {
    desktop().is_some_and(|d| raised(d, |w| w != candidate && crate::taskbar::pid_of(w) != std::process::id()))
}
pub fn desktop_busy() -> bool { busy_except(HWND::default()) }

fn application(h: HWND) -> bool {
    unsafe {
        if GetWindowLongW(h, GWL_STYLE) as u32 & WS_CHILD.0 != 0
            || !tasks::task_style(GetWindowLongW(h, GWL_EXSTYLE) as u32, GetWindow(h, GW_OWNER).is_ok())
            || !GetPropW(h, w!("ITaskList_Deleted")).0.is_null() { return false; }
        tasks::task_class(&tasks::class_of(h))
    }
}

fn ordinary(h: HWND) -> bool {
    unsafe {
        SetLastError(WIN32_ERROR(0));
        let ex = GetWindowLongW(h, GWL_EXSTYLE);
        (ex != 0 || GetLastError() == WIN32_ERROR(0)) && ex as u32 & WS_EX_TOPMOST.0 == 0
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Window { id: isize, pid: u32, tid: u32 }
fn identity(h: HWND) -> Window {
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    Window { id: h.0 as isize, pid, tid }
}

const SETTLE: u32 = 200;
const FIRST_FRAME: u32 = 150;
const DESKTOP_SETTLE: u32 = 250;
const EXPIRE: u32 = 2000;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase { Pinned, Skipped, Starting, Minimized, Restoring(u32), Flipped(u32) }
impl Phase {
    fn pending(self) -> bool { matches!(self, Self::Restoring(_) | Self::Flipped(_)) }
    fn exempt(self) -> bool { matches!(self, Self::Pinned | Self::Skipped) }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Restore { win: Window, start: u32, phase: Phase, carried: bool }
static RESTORES: Mutex<Vec<Restore>> = Mutex::new(Vec::new());
static ACTIVE: AtomicBool = AtomicBool::new(false);
static RECENT: Mutex<Vec<(Window, u32)>> = Mutex::new(Vec::new());
static RECENT_ACTIVE: AtomicBool = AtomicBool::new(false);

fn update<T>(f: impl FnOnce(&mut Vec<Restore>) -> T) -> T {
    let mut v = RESTORES.lock().unwrap();
    let result = f(&mut v);
    ACTIVE.store(!v.is_empty(), Ordering::Release);
    result
}

fn record(h: HWND) -> Option<Restore> {
    if !ACTIVE.load(Ordering::Acquire) { return None; }
    let win = identity(h);
    RESTORES.lock().unwrap().iter().copied().find(|r| r.win == win)
}

pub fn restoring(h: HWND) -> bool { record(h).is_some_and(|r| !r.phase.exempt()) }

/// 眼线程可能比界面线程早几帧，只记前驱避让时间，不消费还原记录。
pub fn settling(h: HWND, at: u32) {
    let now = unsafe { GetTickCount() };
    if now.wrapping_sub(at) >= SETTLE { return; }
    let win = identity(h);
    if win.tid == 0 { return; }
    let mut v = RECENT.lock().unwrap();
    if let Some((_, t)) = v.iter_mut().find(|(w, _)| *w == win) {
        if now.wrapping_sub(at) < now.wrapping_sub(*t) { *t = at; }
    } else { v.push((win, at)); }
    RECENT_ACTIVE.store(true, Ordering::Release);
}

fn unstable(h: HWND) -> bool {
    if restoring(h) || crate::fx::is_faded(h) { return true; }
    if !RECENT_ACTIVE.load(Ordering::Acquire) { return false; }
    let (win, now) = (identity(h), unsafe { GetTickCount() });
    RECENT.lock().unwrap().iter().any(|&(w, t)| w == win && now.wrapping_sub(t) < SETTLE)
}

pub fn safe_anchor(h: HWND, top: bool) -> bool {
    unsafe {
        if !IsWindow(Some(h)).as_bool() || IsIconic(h).as_bool() || on_top(h) != top || unstable(h) { return false; }
        let owner = GetAncestor(h, GA_ROOTOWNER);
        if owner.0.is_null() || crate::app::is_desktop_window(owner) { return false; }
        if owner == h { return true; }
        // 主窗最小化时，独立显示的置顶小窗仍然是必须避让的前驱。
        if IsIconic(owner).as_bool() { return top && IsWindowVisible(h).as_bool(); }
        !unstable(owner)
    }
}

pub fn forget(h: HWND) {
    if ACTIVE.load(Ordering::Acquire) { update(|v| v.retain(|r| r.win.id != h.0 as isize)); }
    if RECENT_ACTIVE.load(Ordering::Acquire) {
        let mut v = RECENT.lock().unwrap();
        v.retain(|(w, _)| w.id != h.0 as isize);
        RECENT_ACTIVE.store(!v.is_empty(), Ordering::Release);
    }
}

pub fn sweep() {
    let now = unsafe { GetTickCount() };
    if RECENT_ACTIVE.load(Ordering::Acquire) {
        let mut v = RECENT.lock().unwrap();
        v.retain(|&(_, t)| now.wrapping_sub(t) < SETTLE);
        RECENT_ACTIVE.store(!v.is_empty(), Ordering::Release);
    }
    if !ACTIVE.load(Ordering::Acquire) { return; }
    update(|v| v.retain_mut(|r| {
        let h = hw(r.win.id);
        if identity(h) != r.win { return false; }
        if let Phase::Restoring(at) | Phase::Flipped(at) = r.phase { return now.wrapping_sub(at) <= EXPIRE; }
        if !unsafe { IsIconic(h) }.as_bool() { return now.wrapping_sub(r.start) <= EXPIRE; }
        if r.phase == Phase::Starting {
            r.phase = if r.carried || ordinary(h) { Phase::Minimized } else { Phase::Pinned };
        }
        true
    }));
}

/// 主窗一旦置顶，普通的附属窗口也会一起置顶。因此只能在收起前检查独立置顶的浮窗。
fn pinned_popup(h: HWND, limit: usize) -> Option<bool> {
    unsafe {
        let mut cur = GetTopWindow(None).ok();
        for _ in 0..limit {
            let Some(p) = cur else { return Some(false) };
            if p == h { return Some(false); }
            if on_top(p) && IsWindowVisible(p).as_bool() && GetWindow(p, GW_OWNER).is_ok_and(|o| o == h || GetAncestor(o, GA_ROOTOWNER) == h) {
                return Some(true);
            }
            cur = GetWindow(p, GW_HWNDNEXT).ok();
        }
        // 预算耗尽时只知道已扫描的部分。下一项已是主窗或链尾则无需再查。
        (cur.is_none() || cur == Some(h)).then_some(false)
    }
}

pub fn minimized(h: HWND, event: Option<u32>) {
    if cfg!(feature = "shot") { return; }
    let win = identity(h);
    if win.pid == 0 || win.pid == std::process::id() { return; }
    track_minimize(win, event, 2048);
}

fn track_minimize(win: Window, event: Option<u32>, limit: usize) {
    let h = hw(win.id);
    let iconic = unsafe { IsIconic(h) }.as_bool();
    if event.is_none() && (!iconic || record(h).is_some_and(|r| r.phase == Phase::Minimized || r.phase.exempt())) { return; }
    if !unsafe { IsWindowVisible(h) }.as_bool() || !application(h) { return; }
    let start = event.unwrap_or_else(|| unsafe { GetTickCount() });
    let pinned = if ordinary(h) { pinned_popup(h, limit) } else { Some(true) };
    update(|v| remember(v, win, start, event.is_some(), iconic, pinned));
}

fn remember(v: &mut Vec<Restore>, win: Window, start: u32, event: bool, iconic: bool, pinned: Option<bool>) {
    // 未扫完时守住这轮记录，防止巡检重新登记。下次最小化独立判断。
    let phase = |carried: bool| match pinned {
        None => Phase::Skipped,
        Some(true) if !carried => Phase::Pinned,
        _ if iconic => Phase::Minimized,
        _ => Phase::Starting,
    };
    let mut carried = false;
    if let Some(i) = v.iter().position(|r| r.win.id == win.id) {
        let old = v[i];
        if old.win == win {
            if (start.wrapping_sub(old.start) as i32) < 0 { return; }
            // 巡检有可能恰好落在还原通知和最小化标志清除之间，不能覆盖这轮观察。
            if !event {
                if old.phase == Phase::Starting { v[i].phase = phase(old.carried); }
                return;
            }
            // 连按显示桌面时，上轮还没来得及撤掉的置顶不能当作用户原有的置顶。
            carried = pinned == Some(true) && (old.phase.pending() || old.carried);
        }
        v.swap_remove(i);
    }
    v.push(Restore { win, start, phase: phase(carried), carried });
}

#[derive(PartialEq, Debug)]
enum Action { Wait(Phase), Demote, Finish }

/// 窗口真正露出普通层的第一帧就结案。桌面只是排在普通窗前面时，稍等一会便可从它上面还原。
fn decide(phase: Phase, now: u32, iconic: bool, top: bool, faded: bool, busy: bool, desk_top: bool) -> Action {
    let at = match phase {
        Phase::Restoring(t) | Phase::Flipped(t) => t,
        _ => return Action::Finish,
    };
    let age = now.wrapping_sub(at);
    if iconic {
        if top { return Action::Wait(Phase::Flipped(at)); }
        if age <= FIRST_FRAME { return Action::Wait(phase); }
        return Action::Finish;
    }
    if !top || matches!(phase, Phase::Restoring(_)) && age > FIRST_FRAME { return Action::Finish; }
    if faded || desk_top {
        return if age > EXPIRE { Action::Finish } else { Action::Wait(Phase::Flipped(at)) };
    }
    if busy && age < DESKTOP_SETTLE { Action::Wait(Phase::Flipped(at)) } else { Action::Demote }
}

thread_local! { static TIMER: Cell<usize> = const { Cell::new(0) }; }

fn check(r: Restore) {
    let h = hw(r.win.id);
    let valid = || identity(h) == r.win && application(h) && unsafe { IsWindowVisible(h).as_bool() };
    let mut action = Action::Finish;
    if valid() {
        let (iconic, top) = (unsafe { IsIconic(h) }.as_bool(), on_top(h));
        if iconic || tasks::cloaked(h) == 0 {
            let now = unsafe { GetTickCount() };
            let busy = !iconic && top && busy_except(h);
            action = decide(r.phase, now, iconic, top, crate::fx::is_faded(h), busy, busy && desktop_topmost());
            if action == Action::Demote {
                // 不排异步降层请求，免得它拖到下一次手动置顶才执行。
                if !crate::fx::awake(h, 5) || desktop_topmost() || crate::fx::is_faded(h) {
                    action = decide(r.phase, unsafe { GetTickCount() }, false, true, true, false, false);
                }
            }
        }
    }
    if let Action::Wait(next) = action {
        if TIMER.get() == 0 { TIMER.set(unsafe { SetTimer(None, 0, 10, Some(recheck)) }); }
        if TIMER.get() != 0 {
            update(|v| { if let Some(x) = v.iter_mut().find(|x| **x == r) { x.phase = next; } });
            return;
        }
    }
    let current = update(|v| v.iter().position(|x| *x == r).map(|i| v.swap_remove(i)).is_some());
    if current && action == Action::Demote && valid() && !unsafe { IsIconic(h) }.as_bool() && on_top(h) {
        // 不指定其他应用为前驱，也让本轮被一并带上去的附属窗口自然跟随。
        unsafe {
            if SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, KEEP).is_err() || on_top(h) {
                crate::config::log("还原窗口未能退回普通层");
            }
        }
    }
}

unsafe extern "system" fn recheck(_: HWND, _: u32, id: usize, _: u32) {
    if TIMER.get() != id { return; }
    let waiting: Vec<_> = RESTORES.lock().unwrap().iter().copied().filter(|r| r.phase.pending()).collect();
    for r in waiting { check(r); }
    if RESTORES.lock().unwrap().iter().all(|r| !r.phase.pending()) {
        let _ = KillTimer(None, id);
        TIMER.set(0);
    }
}

pub fn restored(h: HWND, at: u32, foreground: bool) {
    let now = unsafe { GetTickCount() };
    if now.wrapping_sub(at) > EXPIRE { return; }
    if !foreground { settling(h, now); }
    let Some(candidate) = record(h) else { return };
    if (at.wrapping_sub(candidate.start) as i32) < 0 { return; }
    let iconic = unsafe { IsIconic(h).as_bool() };
    if candidate.phase.exempt() {
        if !iconic { update(|v| v.retain(|x| *x != candidate)); }
        return;
    }
    if foreground {
        if iconic || candidate.phase == Phase::Starting { return; }
        settling(h, now);
    }
    // 通知在队列里等了多久不计入首次观察时间。重复通知不能重置计时。
    let next = update(|v| {
        let r = v.iter_mut().find(|r| **r == candidate)?;
        if !r.phase.pending() { r.phase = Phase::Restoring(now); }
        Some(*r)
    });
    if let Some(r) = next { check(r); }
}

/// 只给已经显示的测试窗调层级。有附属窗时可能只有它被提起，再单独调主窗。
#[cfg(test)]
#[track_caller]
pub(crate) fn pin_for_test(h: HWND) {
    unsafe {
        assert!(IsWindowVisible(h).as_bool(), "测试窗还没显示 {h:?}");
        SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, KEEP).unwrap();
        if !on_top(h) {
            SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, KEEP | SWP_NOOWNERZORDER).unwrap();
        }
        assert!(on_top(h), "测试窗未置顶 {h:?} ex={:#x}", GetWindowLongW(h, GWL_EXSTYLE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flipped_waits_for_fade_but_not_for_a_stuck_normal_desktop() {
        let start = Phase::Restoring(100);
        let flipped = Phase::Flipped(100);
        assert_eq!(decide(start, 245, true, false, false, false, false), Action::Wait(start));
        assert_eq!(decide(start, 251, true, false, false, false, false), Action::Finish);
        assert_eq!(decide(start, 251, false, true, false, false, false), Action::Finish);
        assert_eq!(decide(start, 251, true, true, false, false, false), Action::Wait(flipped));
        assert_eq!(decide(start, 101, true, true, false, false, false), Action::Wait(flipped));
        assert_eq!(decide(start, 115, false, true, false, true, false), Action::Wait(flipped));
        for now in [350, 1101, 2001, 2500] {
            assert_eq!(decide(flipped, now, false, true, false, true, false), Action::Demote);
        }
        for (faded, top) in [(true, false), (false, true)] {
            assert_eq!(decide(flipped, 1400, false, true, faded, true, top), Action::Wait(flipped));
            assert_eq!(decide(flipped, 2101, false, true, faded, true, top), Action::Finish);
        }
        assert_eq!(decide(flipped, 119, false, false, true, true, false), Action::Finish);
        assert_eq!(decide(Phase::Pinned, 110, false, true, false, false, false), Action::Finish);
        assert_eq!(decide(Phase::Restoring(u32::MAX - 4), 8, false, true, false, false, false), Action::Demote);
    }

    #[test]
    fn rapid_minimizes_preserve_the_original_band() {
        let win = Window { id: 1, pid: 2, tid: 3 };
        let mut v = vec![];
        remember(&mut v, win, 5, true, true, Some(true));
        remember(&mut v, win, 12, false, true, Some(false));
        assert_eq!(v[0].phase, Phase::Pinned);
        remember(&mut v, win, 30, true, false, Some(false));
        remember(&mut v, win, 31, false, true, Some(false));
        assert_eq!(v[0].phase, Phase::Minimized);
        for at in [50, 80, 110, 140] {
            v[0].phase = if at == 80 { Phase::Restoring(at) } else { Phase::Flipped(at) };
            remember(&mut v, win, at, false, true, Some(true));
            assert!(v[0].phase.pending());
            remember(&mut v, win, at + 1, true, false, Some(true));
            assert_eq!(v[0].phase, Phase::Starting);
            remember(&mut v, win, at + 3, false, true, Some(true));
            remember(&mut v, win, at - 5, true, true, Some(true));
            assert_eq!(v[0].phase, Phase::Minimized);
            assert_eq!(v[0].start, at + 1);
        }
        remember(&mut v, Window { tid: 7, ..win }, 200, true, true, Some(true));
        assert_eq!(v[0].phase, Phase::Pinned);
    }

    unsafe fn make(ex: WINDOW_EX_STYLE, owner: Option<HWND>) -> HWND {
        CreateWindowExW(ex, w!("Static"), None, WS_POPUP, -28000, -28000, 12, 12, owner, None, None, None).unwrap()
    }

    // 断言失败也要撤掉本线程的定时器和全局记录，免得下一个测试接手。
    struct Fixture(HWND);
    impl Drop for Fixture {
        fn drop(&mut self) {
            forget(self.0);
            unsafe {
                let id = TIMER.replace(0);
                if id != 0 { let _ = KillTimer(None, id); }
                let _ = DestroyWindow(self.0);
            }
        }
    }

    unsafe fn show_normal(h: HWND, after: HWND) {
        SetWindowPos(h, Some(after), 0, 0, 0, 0, KEEP | SWP_SHOWWINDOW).unwrap();
        assert!(IsWindowVisible(h).as_bool() && ordinary(h), "测试窗未在普通层显示 {h:?}");
    }

    // 真实桌面可能还在批量还原，只驱动已挂上的生产定时器，不替它降层。
    #[track_caller]
    unsafe fn assert_demoted(h: HWND) {
        let start = GetTickCount();
        while TIMER.get() != 0 {
            recheck(HWND::default(), WM_TIMER, TIMER.get(), 0);
            if TIMER.get() == 0 { break; }
            assert!(GetTickCount().wrapping_sub(start) <= EXPIRE, "还原未结束 {:?}", record(h));
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ordinary(h), "还原后仍置顶 {h:?} ex={:#x}", GetWindowLongW(h, GWL_EXSTYLE));
        assert!(record(h).is_none());
    }

    #[test]
    fn empty_desktop_and_hidden_predecessors_do_not_block_restore() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let desk = make(WS_EX_NOACTIVATE, None);
            let app = make(WINDOW_EX_STYLE(0), None);
            let _fixture = Fixture(app);
            let finder = park_new(make(WS_EX_TOOLWINDOW, None)).unwrap();
            let relevant = |w| w == app || w == finder;
            show_normal(desk, HWND_TOP);
            assert!(!raised(desk, relevant));
            show_normal(app, desk);
            SetWindowPos(finder, Some(desk), 0, 0, 0, 0, KEEP).unwrap();
            assert!(application(app) && !application(finder));
            assert!(raised(desk, relevant));
            let now = GetTickCount();
            track_minimize(identity(app), Some(now.wrapping_sub(2200)), 2048);
            assert_eq!(record(app).unwrap().phase, Phase::Starting);
            let _ = ShowWindow(app, SW_SHOWMINNOACTIVE);
            sweep();
            assert_eq!(record(app).unwrap().phase, Phase::Minimized);
            let _ = ShowWindow(app, SW_SHOWNOACTIVATE);
            pin_for_test(app);
            assert!(!raised(desk, relevant));
            restored(app, now.wrapping_sub(2100), false);
            assert!(on_top(app) && restoring(app));
            // 还原通知排队期间即使有新的键鼠输入也不影响这轮核对。
            restored(app, now.wrapping_sub(400), false);
            assert!(!safe_anchor(app, false));
            assert_demoted(app);
            pin_for_test(desk);
            assert!(raised(desk, relevant));
            for h in [desk, finder] { let _ = DestroyWindow(h); }
        }
    }

    #[test]
    fn incomplete_popup_scan_skips_only_this_restore() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let h = make(WINDOW_EX_STYLE(0), None);
            let _fixture = Fixture(h);
            show_normal(h, HWND_TOP);
            // 至少两个前驱，不依赖测试机上是否有其他窗口。
            for _ in 0..2 { show_normal(make(WS_EX_NOACTIVATE, Some(h)), HWND_TOP); }
            assert_eq!(pinned_popup(h, 1), None);
            assert_eq!(pinned_popup(h, 2048), Some(false));
            let win = identity(h);
            track_minimize(win, Some(GetTickCount()), 1);
            assert_eq!(record(h).unwrap().phase, Phase::Skipped);
            assert!(!restoring(h));
            update(|v| remember(v, win, GetTickCount(), false, true, Some(false)));
            pin_for_test(h);
            restored(h, GetTickCount(), false);
            assert!(on_top(h) && record(h).is_none());
            SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, KEEP).unwrap();
            track_minimize(win, Some(GetTickCount()), 2048);
            assert_eq!(record(h).unwrap().phase, Phase::Starting);
        }
    }

    #[test]
    fn only_a_preexisting_pinned_popup_vetoes_demotion() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let h = make(WINDOW_EX_STYLE(0), None);
            let _fixture = Fixture(h);
            let popup = make(WINDOW_EX_STYLE(0), Some(h));
            let app = make(WS_EX_APPWINDOW, Some(h));
            assert!(application(h) && !application(popup) && application(app));
            let _ = DestroyWindow(app);
            show_normal(h, HWND_TOP);
            show_normal(popup, HWND_TOP);
            assert_eq!(GetWindow(popup, GW_OWNER).unwrap(), h);
            assert_eq!(pinned_popup(h, 2048), Some(false));
            let track = || track_minimize(identity(h), Some(GetTickCount()), 2048);
            track();
            assert!(restoring(h));
            settling(h, GetTickCount());
            assert!(restoring(h), "眼线程不能抢先结案");
            pin_for_test(h);
            assert!(on_top(popup), "附属窗未随主窗置顶 ex={:#x}", GetWindowLongW(popup, GWL_EXSTYLE));
            restored(h, GetTickCount(), false);
            assert_demoted(h);
            assert!(ordinary(popup), "附属窗未随主窗退回普通层");
            pin_for_test(popup);
            assert!(ordinary(h));
            assert_eq!(pinned_popup(h, 2048), Some(true));
            track();
            assert_eq!(record(h).unwrap().phase, Phase::Pinned);
            assert!(!restoring(h));
            pin_for_test(h);
            restored(h, GetTickCount(), false);
            assert!(on_top(h));
            assert!(on_top(popup));
            assert!(record(h).is_none());
            SetWindowPos(h, Some(HWND_NOTOPMOST), 0, 0, 0, 0, KEEP).unwrap();
            assert!(ordinary(h) && ordinary(popup));
            track();
            assert!(restoring(h));
            restored(h, GetTickCount(), false);
            assert!(record(h).is_none());
            pin_for_test(h);
            restored(h, GetTickCount(), true);
            assert!(on_top(h), "正常还原后的手动置顶不能撤掉");
        }
    }

    #[test]
    fn marked_restore_waits_for_unveil_and_checks_identity() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let h = make(WS_EX_LAYERED, None);
            let _fixture = Fixture(h);
            let win = identity(h);
            SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
            let mark = w!("DeskGlaze.Fade");
            SetPropW(h, mark, Some(HANDLE(1 as _))).unwrap();
            show_normal(h, HWND_TOP);
            pin_for_test(h);
            update(|v| remember(v, Window { tid: win.tid + 1, ..win }, GetTickCount(), true, true, Some(false)));
            restored(h, GetTickCount(), false);
            assert!(on_top(h), "线程身份不一致时不应降层");
            assert!(!restoring(h));
            update(|v| remember(v, win, GetTickCount(), true, true, Some(false)));
            restored(h, GetTickCount(), true);
            assert!(on_top(h));
            assert!(matches!(record(h).unwrap().phase, Phase::Flipped(_)));
            assert_ne!(TIMER.get(), 0);
            RemovePropW(h, mark).unwrap();
            assert_demoted(h);
            assert_ne!(GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_LAYERED.0, 0);
        }
    }
}
