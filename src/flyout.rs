//! 有些程序（如 OneDrive）只会按「任务栏在底部」给托盘弹窗定位，顶栏在上面时弹窗贴着屏幕顶边，标题被顶栏盖住。
//! 只在主人点了托盘图标后的几秒里，看那个程序刚弹出来的窗口。右键菜单靠近点击处，其他弹窗避开顶栏。
//! 不激活、不改大小、不改前后顺序，也不碰别的程序。
use std::cell::Cell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
use windows::Win32::UI::WindowsAndMessaging::*;

/// 点了之后看多久：冷启动的弹窗出来得慢
const WATCH: Duration = Duration::from_secs(5);
/// 一次点击最多移几回：弹出动画会反复改位置，但不和执意要待在那里的程序较劲
const TRIES: u8 = 6;
/// 和顶栏之间留的空隙（逻辑像素）
const GAP: f32 = 6.0;
/// 右键菜单的一角离鼠标多近（逻辑像素），自绘的菜单四周带一圈阴影
const NEAR: f32 = 20.0;

#[derive(Clone, Copy)]
struct Watch {
    hook: isize, pid: u32, start: Instant, left: u8,
    menu: Option<(i32, i32)>,
    /// 一次右键只定位第一个菜单，后续的子菜单由应用摆放。
    placed: bool,
}
thread_local! { static NOW: Cell<Option<Watch>> = const { Cell::new(None) }; }

/// 微信输入法的菜单在独立进程里，忽略传给 TSF 的纵坐标。只认它的配置菜单。
pub fn wetype_menu() -> Option<HWND> {
    let mut after = None;
    unsafe {
        loop {
            let h = FindWindowExW(None, after, windows::core::w!("ConfigMenuWindow"), None).ok()?;
            if h.0.is_null() { return None; }
            after = Some(h);
            if IsWindowVisible(h).as_bool() && crate::tasks::exe_of(crate::taskbar::pid_of(h))
                .is_some_and(|exe| exe.rsplit('\\').next().is_some_and(|name| name.eq_ignore_ascii_case("wetype_update.exe"))) {
                return Some(h);
            }
        }
    }
}

fn ime_position(icon: RECT, work: RECT, w: i32, h: i32, gap: i32) -> Option<(i32, i32)> {
    if w <= 0 || h <= 0 || w > work.right - work.left || h > work.bottom - work.top { return None; }
    let x = ((icon.left + icon.right - w) / 2).clamp(work.left, work.right - w);
    let below = icon.bottom.max(work.top);
    let above = icon.top.min(work.bottom);
    let y = if work.bottom - below >= h { (below + gap).min(work.bottom - h) }
        else if above - work.top >= h { (above - gap - h).max(work.top) }
        else { return None };
    Some((x, y))
}

/// TSF 回调返回时菜单可能还没有显示。只在右键的后台线程里短暂等它一次。
pub fn place_wetype_menu(icon: RECT, dpi: u32) {
    let Some(work) = crate::view::work_of(crate::view::mon_at((icon.left + icon.right) / 2, (icon.top + icon.bottom) / 2)) else { return };
    let gap = (GAP * dpi.max(96) as f32 / 96.0).round() as i32;
    let until = Instant::now() + Duration::from_millis(450);
    while Instant::now() < until {
        if let Some(h) = wetype_menu() {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_ok() {
                if let Some((x, y)) = ime_position(icon, work, r.right - r.left, r.bottom - r.top, gap) {
                    unsafe { let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS); }
                    return;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 要往下移多少。win 是窗口看得见的范围，work 是屏幕上没被占用的区域
fn down(win: RECT, bar: RECT, work: RECT, gap: i32) -> Option<i32> {
    let (w, h) = (win.right - win.left, win.bottom - win.top);
    // 太小的是提示、阴影；没有露在顶栏下面的不是弹窗
    if w < 120 || h < 100 || win.bottom <= bar.bottom || win.top >= bar.bottom || win.right <= bar.left || win.left >= bar.right { return None; }
    let room = work.bottom - bar.bottom - h;
    // 下面放不下就不动，免得换成底部被切掉
    (room >= 0).then(|| bar.bottom + gap.min(room) - win.top)
}

/// 从鼠标那里弹出来的，是普通的右键菜单：位置本来就对，不动
fn at_mouse(win: RECT, (x, y): (i32, i32), near: i32) -> bool {
    ((win.top - y).abs() <= near || (win.bottom - y).abs() <= near)
        && ((win.left - x).abs() <= near || (win.right - x).abs() <= near)
}

/// 尽量让点击处落在菜单的一角。某一边放不下时翻到另一边，两边都不够才贴工作区边缘。
fn menu_position(win: RECT, work: RECT, pt: (i32, i32), near: i32) -> Option<(i32, i32)> {
    if at_mouse(win, pt, near) { return None; }
    let fit = |p: i32, start: i32, end: i32, lo: i32, hi: i32| {
        let size = end - start;
        if size <= 0 || size > hi - lo { return None; }
        let p = p.clamp(lo, hi);
        let before = (p - size).max(lo);
        let after = p.min(hi - size);
        let prefer_before = (end - p).abs() < (start - p).abs();
        Some(if p - lo >= size && (prefer_before || hi - p < size) { before } else { after })
    };
    let x = fit(pt.0, win.left, win.right, work.left, work.right)?;
    let y = fit(pt.1, win.top, win.bottom, work.top, work.bottom)?;
    ((x, y) != (win.left, win.top)).then_some((x, y))
}

fn tray_menu(h: HWND) -> bool {
    let class = crate::tasks::class_of(h);
    if class == "#32768" { return true; }
    // 影子锁屏使用 WPF 的无标题、不激活的分层弹窗。主窗口和隐藏的回调窗口都排除。
    if !class.starts_with("HwndWrapper[ShadowLock;;") { return false; }
    let flags = WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_LAYERED.0;
    (unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 & flags == flags
        && GetWindowLongW(h, GWL_STYLE) as u32 & (WS_POPUP.0 | WS_CAPTION.0) == WS_POPUP.0 })
        && crate::tasks::title_of(h).is_empty()
}

/// 是不是弹窗：普通主窗口、菜单、穿透的阴影层都不算
fn flies(h: HWND) -> bool {
    unsafe {
        let (st, ex) = (GetWindowLongW(h, GWL_STYLE) as u32, GetWindowLongW(h, GWL_EXSTYLE) as u32);
        GetAncestor(h, GA_ROOT) == h && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && !IsZoomed(h).as_bool()
            && ex & WS_EX_TRANSPARENT.0 == 0 && (st & WS_MAXIMIZEBOX.0 == 0 || ex & (WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0) != 0)
            && crate::tasks::cloaked(h) == 0 && crate::tasks::class_of(h) != "#32768"
    }
}

fn stop() { if let Some(w) = NOW.take() { unsafe { let _ = UnhookWinEvent(HWINEVENTHOOK(w.hook as _)); } } }

/// 点了 pid 的托盘图标，在转告它之前调用。menu 是右键点的位置，左键为空
pub fn watch(pid: u32, menu: Option<(i32, i32)>, released: bool) {
    // 快速点按时，按下触发的 SHOW 可能还在队列里。松手只更新位置，不换钩子，
    // 也不把已经弹出的菜单的子菜单当成首个弹窗。
    if released && menu.is_some() {
        if let Some(w) = NOW.get().filter(|w| w.pid == pid && w.menu.is_some()) {
            if !w.placed { NOW.set(Some(Watch { menu, start: Instant::now(), ..w })); }
            return;
        }
    }
    stop();
    // 顶栏在底部、没有顶栏时不用管
    if pid == 0 || !crate::tray::BAR.lock().unwrap().is_some_and(|b| b.1 == windows::Win32::UI::Shell::ABE_TOP) { return; }
    let k = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), pid, 0, WINEVENT_OUTOFCONTEXT) };
    if !k.is_invalid() { NOW.set(Some(Watch { hook: k.0 as isize, pid, start: Instant::now(), left: TRIES, menu, placed: false })); }
}

unsafe extern "system" fn on_event(hook: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    let Some(w) = NOW.get() else { return };
    if w.hook != hook.0 as isize { return; }
    if w.left == 0 || w.start.elapsed() > WATCH { return stop(); }
    if obj != 0 || child != 0 || h.0.is_null() || !matches!(ev, EVENT_OBJECT_SHOW | EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_UNCLOAKED) { return; }
    if w.placed { return; }
    if let Some(pt) = w.menu.filter(|_| ev == EVENT_OBJECT_SHOW && w.start.elapsed() < Duration::from_millis(800)) {
        if tray_menu(h) && IsWindowVisible(h).as_bool() {
            NOW.set(Some(Watch { placed: true, ..w }));
            let Some(work) = crate::view::work_of(crate::view::mon_at(pt.0, pt.1)) else { return };
            let mut r = RECT::default();
            let near = (windows::Win32::UI::HiDpi::GetDpiForWindow(h).max(96) as f32 * NEAR / 96.).round() as i32;
            if GetWindowRect(h, &mut r).is_ok() {
                if let Some((x, y)) = menu_position(r, work, pt, near) {
                    let _ = SetWindowPos(h, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
                }
            }
            return;
        }
    }
    // 按着鼠标时位置在变：可能是主人自己在拖。刚出现的不算，有的程序按下就弹
    if ev == EVENT_OBJECT_LOCATIONCHANGE && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0 || !flies(h) { return; }
    if unsafe { nudge(h, w.menu) } == Some(true) { NOW.set(Some(Watch { left: w.left - 1, ..w })); }
}

unsafe fn nudge(h: HWND, menu: Option<(i32, i32)>) -> Option<bool> {
    let (bar, _) = (*crate::tray::BAR.lock().unwrap())?;
    let (mut f, mut r) = (RECT::default(), RECT::default());
    GetWindowRect(h, &mut r).ok()?;
    if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut _ as _, size_of::<RECT>() as u32).is_err() { f = r; }
    let work = crate::view::work_of(crate::view::mon_of(h.0 as isize))?;
    let px = |v: f32| (v * windows::Win32::UI::HiDpi::GetDpiForWindow(h).max(96) as f32 / 96.0).round() as i32;
    if menu.is_some_and(|p| at_mouse(f, p, px(NEAR))) { return None; }
    let d = down(f, bar, work, px(GAP))?;
    Some(SetWindowPos(h, None, r.left, r.top + d, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    const fn rc(left: i32, top: i32, right: i32, bottom: i32) -> RECT { RECT { left, top, right, bottom } }
    #[test]
    fn ime_menu_follows_icon_on_its_monitor() {
        let icon = rc(2180, 0, 2216, 38);
        let work = rc(0, 38, 2560, 1600);
        assert_eq!(ime_position(icon, work, 318, 230, 8), Some((2039, 46)));
        assert_eq!(ime_position(rc(2520, 0, 2556, 38), work, 318, 230, 8), Some((2242, 46)));
        let left = rc(-1920, -240, 0, 800);
        assert_eq!(ime_position(rc(-1920, 800, -1890, 830), left, 300, 200, 6), Some((-1920, 594)));
        assert_eq!(ime_position(rc(-600, -270, -570, -240), left, 300, 200, 6), Some((-735, -234)));
        assert_eq!(ime_position(icon, work, 0, 230, 8), None);
        assert_eq!(ime_position(icon, work, 318, 2000, 8), None);
    }
    #[test]
    fn only_covered_ones_move() {
        let (bar, work) = (rc(0, 0, 1350, 30), rc(0, 30, 1350, 700));
        // OneDrive：360×640，贴着屏幕顶边
        assert_eq!(down(rc(800, 0, 1160, 640), bar, work, 6), Some(36));
        // 剩的地方不够留空隙，能留多少留多少；放不下就不动
        assert_eq!(down(rc(800, 0, 1160, 667), bar, work, 6), Some(33));
        assert_eq!(down(rc(800, 0, 1160, 671), bar, work, 6), None);
        // 已经在顶栏下面的、别的屏上的、提示那么小的都不动
        assert_eq!(down(rc(800, 30, 1160, 670), bar, work, 6), None);
        assert_eq!(down(rc(-800, 0, -440, 640), bar, work, 6), None);
        assert_eq!(down(rc(800, 10, 900, 40), bar, work, 6), None);
    }

    #[test]
    fn menus_at_the_mouse_stay() {
        // OneDrive 右键也是弹出主面板（125% 缩放实测）：不是从鼠标那里出来的
        assert!(!at_mouse(rc(1714, 0, 2164, 800), (1948, 18), 25));
        // 菜单左上角或右上角在鼠标处，带不带阴影都算
        assert!(at_mouse(rc(1948, 18, 2150, 400), (1948, 18), 25) && at_mouse(rc(1700, 18, 1948, 400), (1948, 18), 25) && at_mouse(rc(1936, 6, 2162, 412), (1948, 18), 25));
    }

    #[test]
    fn only_displaced_tray_menus_move_to_a_fitting_corner() {
        let work = rc(0, 38, 1920, 1080);
        let menu = rc(0, 0, 200, 170);
        assert_eq!(menu_position(menu, work, (1840, 16), 20), Some((1640, 38)));
        assert_eq!(menu_position(menu, work, (50, 1040), 20), Some((50, 870)));
        assert_eq!(menu_position(rc(350, 110, 550, 280), work, (450, 110), 20), Some((450, 110)));
        assert_eq!(menu_position(menu, rc(-1920, -200, 0, 860), (-42, -190), 20), Some((-242, -190)));
        for pt in [(400, 100), (600, 100), (400, 270), (600, 270)] {
            assert_eq!(menu_position(rc(400, 100, 600, 270), work, pt, 20), None);
        }
        assert_eq!(menu_position(menu, rc(0, 0, 190, 180), (100, 100), 20), None);
    }

    /// 真的弹一个窗口（会在屏幕上闪一下），只动自己的窗口：cargo test live_flyout -- --ignored --nocapture
    #[test] #[ignore]
    fn live_flyout() {
        unsafe {
            let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: w!("DGFlyoutSrc"), ..Default::default() });
            let pump = |ms| { let e = Instant::now(); let mut m = MSG::default(); while e.elapsed().as_millis() < ms { while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); } std::thread::sleep(Duration::from_millis(5)); } };
            let mk = |ex, st, x| CreateWindowExW(ex | WS_EX_NOACTIVATE, w!("DGFlyoutSrc"), w!("fly"), st, x, 0, 360, 500, None, None, None, None).unwrap();
            let top = |h| { let mut r = RECT::default(); GetWindowRect(h, &mut r).unwrap(); r.top };
            *crate::tray::BAR.lock().unwrap() = Some((rc(0, 0, 2560, 38), windows::Win32::UI::Shell::ABE_TOP));
            let (fly, main) = (mk(WS_EX_TOPMOST, WS_POPUP, 900), mk(Default::default(), WS_OVERLAPPEDWINDOW, 1400));
            let front = GetForegroundWindow();
            // 没点过托盘图标：不动
            let _ = ShowWindow(fly, SW_SHOWNOACTIVATE);
            pump(150);
            assert_eq!(top(fly), 0);
            let _ = ShowWindow(fly, SW_HIDE);
            // 点过之后：弹窗移下来，同时出现的普通窗口不动
            watch(std::process::id(), None, false);
            let _ = ShowWindow(fly, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(main, SW_SHOWNOACTIVATE);
            pump(200);
            println!("弹窗顶边 {}，普通窗口 {}，前台没变 {}", top(fly), top(main), GetForegroundWindow() == front);
            assert!(top(fly) > 38 && top(main) == 0);
            // 执意回到原处的，移几回就算了
            for _ in 0..10 { let _ = SetWindowPos(fly, None, 900, 0, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); pump(40); }
            assert_eq!(top(fly), 0);
            assert!(NOW.get().is_none());
            // 右键：贴着屏幕顶边的面板照样移，从鼠标那里弹出的菜单不动
            let menu = mk(WS_EX_TOPMOST, WS_POPUP, 1400);
            let _ = ShowWindow(fly, SW_HIDE);
            let _ = SetWindowPos(menu, None, 1100, 18, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            watch(std::process::id(), Some((1100, 18)), false);
            let _ = ShowWindow(fly, SW_SHOWNOACTIVATE);
            let _ = ShowWindow(menu, SW_SHOWNOACTIVATE);
            pump(200);
            println!("右键：面板顶边 {}，菜单 {}", top(fly), top(menu));
            assert!(top(fly) > 38 && top(menu) == 18);
            // 模拟快速点按：松手时按下触发的 SHOW 仍在队列里。只定位首个菜单。
            let class = w!("HwndWrapper[ShadowLock;;test]");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: class, ..Default::default() });
            let popup = |x| CreateWindowExW(WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, None,
                WS_POPUP, x, 0, 200, 170, None, None, None, None).unwrap();
            let (first, sub) = (popup(0), popup(100));
            watch(std::process::id(), Some((600, 200)), false);
            let _ = ShowWindow(first, SW_SHOWNOACTIVATE);
            watch(std::process::id(), Some((601, 200)), true);
            pump(150);
            let _ = ShowWindow(sub, SW_SHOWNOACTIVATE);
            pump(150);
            let mut r = RECT::default();
            GetWindowRect(first, &mut r).unwrap();
            assert_eq!(r.right, 601);
            assert!(r.top == 200 || r.bottom == 200);
            assert_eq!(top(sub), 0);
            stop();
            for h in [fly, main, menu, first, sub] { let _ = DestroyWindow(h); }
        }
    }
}
