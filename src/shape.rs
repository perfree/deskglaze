//! 前台窗口最大化、还原、最小化没有专门的通知，只靠定时看，顶栏变色、Dock 避让会慢上三分之一秒；
//! 进出全屏系统会通知，但不保证每个程序都有。这里听前台窗口的位置变化，一变就告诉界面。
use std::cell::Cell;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 前台窗口的样子：(窗口, 最大化, 最小化, 铺满整块屏)
type Look = (isize, bool, bool, bool);

thread_local! {
    /// 只听前台窗口那个线程的位置变化：(线程, 钩子)。听所有程序的话一秒能有上千次
    static NEAR: Cell<(u32, isize)> = const { Cell::new((0, 0)) };
    static LAST: Cell<Look> = const { Cell::new((0, false, false, false)) };
}

fn look(h: HWND) -> Look {
    let (mut r, mut i) = (RECT::default(), MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() });
    unsafe {
        let zoomed = IsZoomed(h).as_bool();
        let full = GetWindowRect(h, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut i).as_bool() && crate::view::covers(r, i.rcMonitor, zoomed);
        (h.0 as isize, zoomed, IsIconic(h).as_bool(), full)
    }
}

fn hook(a: u32, b: u32, pid: u32, tid: u32) -> isize { unsafe { SetWinEventHook(a, b, None, Some(on_event), pid, tid, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) }.0 as isize }

/// 开始听。要在界面线程上调用
pub fn start() {
    if cfg!(feature = "shot") { return; }
    hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0, 0);
    hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, 0, 0);
    follow();
}

/// 换了前台窗口：改听它那个线程
fn follow() {
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    if tid == 0 || pid == std::process::id() || tid == NEAR.get().0 { return; }
    let old = NEAR.replace((tid, hook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, pid, tid))).1;
    if old != 0 { unsafe { let _ = UnhookWinEvent(HWINEVENTHOOK(old as _)); } }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, at: u32) {
    if h.0.is_null() || obj != 0 || child != 0 { return; }
    match ev {
        EVENT_SYSTEM_MINIMIZESTART => crate::zorder::minimized(h, Some(at)),
        EVENT_SYSTEM_MINIMIZEEND | EVENT_SYSTEM_FOREGROUND => crate::zorder::restored(h, at, ev == EVENT_SYSTEM_FOREGROUND),
        _ => {}
    }
    if ev != EVENT_OBJECT_LOCATIONCHANGE { follow(); return crate::emit(crate::Ev::Shape(true)); }
    // 同一个线程的其他窗口、控件也会来，只管前台那个
    if h != GetForegroundWindow() { return; }
    let now = look(h);
    // 样子没变只是挪了地方：拖动时一秒上百次，界面自己会合并
    crate::emit(crate::Ev::Shape(LAST.replace(now) != now));
}
