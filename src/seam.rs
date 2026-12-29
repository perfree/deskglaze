//! 有些自绘标题栏的程序（如 125% 缩放下的 PyCharm）最大化后内容往下错了一像素，
//! 顶上露出一行系统标题栏的浅色底，紧贴着顶栏像一条白线。
//! VS Code、Chrome 最大化后则是底下空一像素，紧贴着 Dock 上方像一条细线。
//! 在这一行上盖一条自己的小窗口，里面用系统缩略图实时映出紧挨着的那行内容：不截屏，也不动别人的窗口。
use crate::tasks::hw;
use std::cell::{Cell, RefCell};
use windows::core::{Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 露出来的最多几像素。真正的系统标题栏至少有二十多像素，不会误伤
const MOST: i32 = 2;

/// 要盖住的那一行，屏幕坐标。frame 是窗口看得见的范围，inner 是内容区；low：底边的，否则顶边的
fn strip(frame: RECT, inner: RECT, low: bool) -> Option<RECT> {
    let (top, bottom) = if low { (inner.bottom, frame.bottom) } else { (frame.top, inner.top) };
    let r = RECT { left: inner.left.max(frame.left), top, right: inner.right.min(frame.right), bottom };
    ((1..=MOST).contains(&(r.bottom - r.top)) && r.right > r.left && inner.bottom > inner.top).then_some(r)
}
/// (盖在屏幕哪里, 映出内容区的哪几行)
fn gap_of(h: HWND, low: bool) -> Option<(RECT, RECT)> {
    let (mut f, mut c, mut p) = (RECT::default(), RECT::default(), POINT::default());
    unsafe {
        if !IsZoomed(h).as_bool() || IsIconic(h).as_bool() || !IsWindowVisible(h).as_bool() { return None; }
        DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut f as *mut _ as _, size_of::<RECT>() as u32).ok()?;
        GetClientRect(h, &mut c).ok()?;
        if !ClientToScreen(h, &mut p).as_bool() { return None; }
    }
    let r = strip(f, RECT { left: p.x, top: p.y, right: p.x + c.right, bottom: p.y + c.bottom }, low)?;
    let n = r.bottom - r.top;
    let top = if low { c.bottom - n } else { 0 };
    Some((r, RECT { left: r.left - p.x, top, right: r.right - p.x, bottom: top + n }))
}
/// 顶边、底边各空着几像素；不用管的是 0。动画的画面里也有这几行，见 fx.rs
pub fn blanks(h: HWND) -> (i32, i32) {
    let n = |low| gap_of(h, low).map_or(0, |(r, _)| r.bottom - r.top);
    (n(false), n(true))
}
/// win 上面有没有普通窗口挡着 r 这一条；mine 是我们自己盖的，不算
fn hidden(win: HWND, r: RECT, mine: &[HWND]) -> bool {
    let mut h = unsafe { GetWindow(win, GW_HWNDPREV) }.ok();
    // 遍历途中层级可能变化，限制次数以免兜圈
    for _ in 0..1000 {
        let Some(w) = h.filter(|w| !topmost(*w)) else { return false };
        if !mine.contains(&w) && !crate::fx::is_faded(w) && meets(w, r) && unsafe { IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() } && crate::tasks::cloaked(w) == 0 { return true; }
        h = unsafe { GetWindow(w, GW_HWNDPREV) }.ok();
    }
    true
}
/// 窗口 w 碰到 r。一两像素高的不算：那也是用来盖缝的
fn meets(w: HWND, r: RECT) -> bool {
    let mut q = RECT::default();
    unsafe { GetWindowRect(w, &mut q) }.is_ok() && q.bottom - q.top > MOST && q.left < r.right && q.right > r.left && q.top < r.bottom && q.bottom > r.top
}
/// h 排在 win 下面
fn below(h: HWND, win: HWND) -> bool {
    let mut w = unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
    for _ in 0..1000 {
        let Some(p) = w else { return false };
        if p == win { return true; }
        w = unsafe { GetWindow(p, GW_HWNDPREV) }.ok();
    }
    false
}
fn topmost(h: HWND) -> bool { unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 } }

/// 这块屏上最靠前的最大化窗口；再后面的都被它挡着。
/// 展开动画还没播到头的不算：真窗口透明着，缩略图却照样不透明，这时就盖的话，窗口还没到，先冒出一条线。
/// 等它露出来时 fx 会来通知（NOTE_SEAM）；在那之前接着给它后面的那个盖
fn front(mon: isize) -> Option<HWND> {
    let mut h = unsafe { GetTopWindow(None) }.ok();
    while let Some(w) = h {
        let big = unsafe { IsZoomed(w).as_bool() && IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() } && !crate::fx::is_faded(w);
        if big && crate::view::mon_of(w.0 as isize) == mon && crate::tasks::cloaked(w) == 0 { return Some(w); }
        h = unsafe { GetWindow(w, GW_HWNDNEXT) }.ok();
    }
    None
}

struct Seam { mon: isize, low: bool, win: isize, hwnd: HWND, thumb: isize, at: RECT, from: RECT, fallback: bool }
impl Drop for Seam {
    fn drop(&mut self) { unsafe { if self.thumb != 0 { let _ = DwmUnregisterThumbnail(self.thumb); } let _ = DestroyWindow(self.hwnd); } }
}
/// 尝试把置顶遮缝条放到首选置顶前驱 `first` 之后；若 `first` 因 UIPI 拒绝访问则沿置顶链向上找可用前驱，
/// 仅全部不可达时回退到 `HWND_TOPMOST`。返回 `Ok(exact)`：`true` 表示落到首选位置，`false` 表示次优/兜底位置需后续重试。
/// 若任意定位调用导致 `own` 掉出置顶层，立即报错而不原地升回置顶。
fn place_topmost_with(
    first: HWND,
    own: HWND,
    mut prev: impl FnMut(HWND) -> Option<HWND>,
    mut is_top: impl FnMut(HWND) -> bool,
    mut put: impl FnMut(HWND) -> Result<()>,
) -> Result<bool> {
    if first == HWND_TOPMOST {
        put(HWND_TOPMOST)?;
        if !is_top(own) { return Err(windows::core::Error::empty()); }
        return Ok(true);
    }
    let mut cur = first;
    for _ in 0..32 {
        if cur == HWND_TOPMOST { break; }
        if cur != own && put(cur).is_ok() {
            if !is_top(own) { return Err(windows::core::Error::empty()); }
            return Ok(cur == first);
        }
        let Some(p) = prev(cur).filter(|p| is_top(*p)) else { break };
        cur = p;
    }
    put(HWND_TOPMOST)?;
    if !is_top(own) { return Err(windows::core::Error::empty()); }
    Ok(false)
}

impl Seam {
    fn new(mon: isize, low: bool, win: HWND, top: bool) -> Result<Seam> {
        unsafe {
            let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
            if top { ex |= WS_EX_TOPMOST; }
            let hwnd = CreateWindowExW(ex, crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 1, 1, None, None, None, None)?;
            if !top { crate::zorder::park_new(hwnd)?; }
            let mut s = Seam { mon, low, win: win.0 as isize, hwnd, thumb: 0, at: RECT::default(), from: RECT::default(), fallback: false };
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
            let on: i32 = 1;
            for k in [DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_EXCLUDED_FROM_PEEK] { let _ = DwmSetWindowAttribute(hwnd, k, &on as *const _ as _, 4); }
            s.thumb = DwmRegisterThumbnail(hwnd, win)?;
            Ok(s)
        }
    }
    /// 盖到 r 上，映出内容区的 from。
    /// 没有别的窗口挡着时放进置顶窗口的最底下（仍在 Dock、顶栏下面）：点一下目标窗口，它会再提到最前，
    /// 只贴在它上方的话就被压住，等我们收到通知再盖回去，中间已经闪了一下。
    /// 有窗口挡着时才紧贴在目标上方，让那个窗口照样挡住这一条。
    /// 切层时重建目标层新句柄再销毁旧句柄，避免曾贴在应用窗口前的普通层句柄被升格成置顶
    fn place(&mut self, r: RECT, from: RECT, mine: &[HWND], want_top: bool) -> Result<()> {
        let win = hw(self.win);
        if want_top != topmost(self.hwnd) {
            let mut fresh = Seam::new(self.mon, self.low, win, want_top)?;
            fresh.place_in_band(r, from, mine, want_top)?;
            *self = fresh;
            return Ok(());
        }
        self.place_in_band(r, from, mine, want_top)
    }
    fn place_in_band(&mut self, r: RECT, from: RECT, mine: &[HWND], want_top: bool) -> Result<()> {
        let (w, h, win) = (r.right - r.left, r.bottom - r.top, hw(self.win));
        unsafe {
            let same = self.at == r && self.from == from;
            if !same {
                let row = RECT { left: 0, top: 0, right: w, bottom: h };
                DwmUpdateThumbnailProperties(self.thumb, &DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_SOURCECLIENTAREAONLY | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                    rcDestination: row, rcSource: from, opacity: 255, fVisible: true.into(), fSourceClientAreaOnly: true.into(),
                })?;
            }
            let put = |z| {
                if z != HWND_TOPMOST && z != HWND_TOP && !crate::zorder::safe_anchor(z, want_top) {
                    return Err(windows::core::Error::empty());
                }
                SetWindowPos(self.hwnd, Some(z), r.left, r.top, w, h, SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW)
            };
            if want_top {
                // 系统的次序偶尔会乱，带着置顶标记却排到了目标下面，或上次只落到了次优/兜底位置，都要重放
                if !same || !topmost(self.hwnd) || self.fallback || below(self.hwnd, win) {
                    if !topmost(self.hwnd) { return Err(windows::core::Error::empty()); }
                    // 优先放到置顶组最底；若最底部置顶窗口是高权限/UIPI 窗口返回拒绝访问，
                    // 沿置顶链表向上找最近的同权限置顶前驱（如 Dock/顶栏），仅全不可达时回退到 HWND_TOPMOST；
                    // 只要未落到首选前驱，均保留 fallback 标记以便后续事件机会恢复到最底置顶位置
                    let first = crate::fx::shield_after(self.hwnd, self.win);
                    let exact = place_topmost_with(
                        first,
                        self.hwnd,
                        |w| GetWindow(w, GW_HWNDPREV).ok(),
                        topmost,
                        put,
                    )?;
                    self.fallback = !exact;
                }
            } else {
                self.fallback = false;
                // 上下两条都贴着同一个窗口，隔着另一条也算紧挨着
                let mut prev = GetWindow(win, GW_HWNDPREV).ok();
                while let Some(p) = prev.filter(|p| *p != self.hwnd && mine.contains(p) && !topmost(*p)) { prev = GetWindow(p, GW_HWNDPREV).ok(); }
                if prev == Some(self.hwnd) && !topmost(self.hwnd) {
                    // 已经排在正确位置、仅几何变化：只改位置大小，不动 Z 序，避免越过上方遮挡窗口
                    if !same {
                        SetWindowPos(self.hwnd, None, r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW)?;
                    }
                } else {
                    // 需要重排：跳过自身与同类非置顶条，插在 win 上方真正的普通层前驱后面
                    let mut anchor = GetWindow(win, GW_HWNDPREV).ok();
                    while let Some(p) = anchor.filter(|p| *p == self.hwnd || (mine.contains(p) && !topmost(*p))) {
                        anchor = GetWindow(p, GW_HWNDPREV).ok();
                    }
                    if crate::zorder::desktop_busy() { return Err(windows::core::Error::empty()); }
                    put(anchor.filter(|p| !topmost(*p)).unwrap_or(HWND_TOP))?;
                    if topmost(self.hwnd) {
                        // 极窄竞态：anchor 刚好升为置顶把本条带了上去，直接报错移除，不保留受污染句柄
                        return Err(windows::core::Error::empty());
                    }
                }
            }
        }
        (self.at, self.from) = (r, from);
        Ok(())
    }
}

thread_local! {
    /// (哪块屏, 顶边要不要管)；底边都管
    static MONS: RefCell<Vec<(isize, bool)>> = const { RefCell::new(vec![]) };
    static SEAMS: RefCell<Vec<Seam>> = const { RefCell::new(vec![]) };
    /// 一直听着的：切换前台、最小化和还原
    static HOOKS: Cell<[isize; 2]> = const { Cell::new([0; 2]) };
    /// 只听前台窗口那个线程的位置、前后次序变化：(线程, 两个钩子)
    static NEAR: Cell<(u32, [isize; 2])> = const { Cell::new((0, [0; 2])) };
    /// refresh 重入时记下待补刷，免得丢掉紧接而来的最小化通知
    static AGAIN: Cell<bool> = const { Cell::new(false) };
    /// 同步补刷达上限后是否已向主线程投递过一次合并的异步 NOTE_SEAM
    static POSTED: Cell<bool> = const { Cell::new(false) };
    static RETRY: Cell<usize> = const { Cell::new(0) };
}

/// 刚还原时前驱要避让 200ms。只合并补一次，不让补刷自己继续挂定时器。
fn retry_later() {
    if RETRY.get() == 0 { RETRY.set(unsafe { SetTimer(None, 0, 220, Some(retry)) }); }
}
unsafe extern "system" fn retry(_: HWND, _: u32, id: usize, _: u32) {
    if id != RETRY.get() { return; }
    let _ = KillTimer(None, id);
    check();
    RETRY.set(0);
}

fn unhook(k: isize) { if k != 0 { unsafe { let _ = UnhookWinEvent(HWINEVENTHOOK(k as _)); } } }
fn hook(a: u32, b: u32, pid: u32, tid: u32) -> isize {
    // 测试里的窗口是自己的，也要听
    let skip = if cfg!(test) { 0 } else { WINEVENT_SKIPOWNPROCESS };
    unsafe { SetWinEventHook(a, b, None, Some(on_event), pid, tid, WINEVENT_OUTOFCONTEXT | skip) }.0 as isize
}
fn near(pid: u32, tid: u32) {
    let one = |ev| if tid == 0 { 0 } else { hook(ev, ev, pid, tid) };
    for k in NEAR.replace((tid, [one(EVENT_OBJECT_LOCATIONCHANGE), one(EVENT_OBJECT_REORDER)])).1 { unhook(k); }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    // 点一下已经在前台的窗口，它会再提到最前，压住我们这一条。没有别的通知，只有桌面说「次序变了」
    if ev == EVENT_OBJECT_REORDER { if h == unsafe { GetDesktopWindow() } { refresh(); } return; }
    if h.0.is_null() || obj != 0 || child != 0 { return; }
    // 拖动窗口、移动控件时一秒来上百次，只管最大化着的、正盖着的，和刚拖到置顶的那一条上的
    if ev == EVENT_OBJECT_LOCATIONCHANGE && !unsafe { IsZoomed(h) }.as_bool() {
        let care = SEAMS.with(|s| match s.try_borrow() {
            Ok(s) => s.iter().any(|s| {
                s.win == h.0 as isize || s.hwnd != h && topmost(s.hwnd) && !topmost(h) && meets(h, s.at) && unsafe { GetAncestor(h, GA_ROOT) } == h
            }),
            // 正在刷新时重入：无法判断是不是相关窗口，记下待补刷以免漏掉位置/遮挡变化
            Err(_) => { AGAIN.set(true); false }
        });
        if !care { return; }
    }
    refresh();
}

/// 哪些屏需要：顶栏或 Dock 开着、没有全屏程序；第二项是顶栏在上面。都不需要时什么也不监听
pub fn sync(mons: Vec<(isize, bool)>) {
    if cfg!(feature = "shot") { return; }
    let (on, k) = (!mons.is_empty(), HOOKS.get());
    MONS.set(mons);
    if on && k == [0; 2] {
        HOOKS.set([hook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, 0, 0), hook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, 0, 0)]);
    } else if !on && k != [0; 2] {
        for h in k { unhook(h); }
        let id = RETRY.replace(0);
        if id != 0 { unsafe { let _ = KillTimer(None, id); } }
        HOOKS.set([0; 2]);
        near(0, 0);
    }
    refresh();
}
/// 每秒核对一次：别的程序（包括我们自己）替它调整次序时，上面的通知听不到
pub fn check() {
    POSTED.set(false);
    if HOOKS.get() != [0; 2] { refresh(); }
}

/// 最大化没有专门的通知，靠前台窗口的位置变化发现
fn follow() {
    if HOOKS.get() == [0; 2] { return; }
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    if tid == 0 || pid == std::process::id() || tid == NEAR.get().0 { return; }
    near(pid, tid);
}

/// 同步补刷达上限后的异步补刷合并调度：仅在投递成功后置位 posted，投递失败允许后续重试
fn schedule_async_retry(posted: &Cell<bool>, notify: impl FnOnce() -> bool) -> bool {
    if posted.get() { return false; }
    if notify() { posted.set(true); true } else { false }
}

fn refresh() {
    for i in 0..4 {
        follow();
        let mons = MONS.with(|m| m.borrow().clone());
        // 建、挪窗口时系统可能又送来事件：先记下待补刷，退出借用后再跑一轮，避免丢掉 Win+D 最小化通知
        let busy = SEAMS.with(|s| {
            let Ok(mut v) = s.try_borrow_mut() else { AGAIN.set(true); return true; };
            AGAIN.set(false);
            v.retain(|s| mons.iter().any(|m| m.0 == s.mon && (m.1 || s.low)));
            let desktop = crate::zorder::desktop_busy();
            for (m, top) in mons {
                let win = front(m).filter(|h| !topmost(*h));
                for low in [false, true] {
                    let want = win.filter(|_| low || top).and_then(|h| gap_of(h, low).map(|g| (h, g)));
                    v.retain(|s| s.mon != m || s.low != low || want.is_some_and(|w| w.0 == hw(s.win)));
                    let Some((h, (r, from))) = want else { continue };
                    let mut mine: Vec<HWND> = v.iter().map(|s| s.hwnd).collect();
                    let want_top = !hidden(h, r, &mine);
                    if desktop || !want_top && !crate::zorder::safe_anchor(h, false) {
                        v.retain(|s| s.mon != m || s.low != low);
                        retry_later();
                        continue;
                    }
                    let idx = match v.iter().position(|s| s.mon == m && s.low == low) {
                        Some(idx) => idx,
                        None => {
                            let Ok(s) = Seam::new(m, low, h, want_top) else { continue };
                            mine.push(s.hwnd);
                            v.push(s);
                            v.len() - 1
                        }
                    };
                    // 切层失败时旧条已处于错误层级，直接移除比留着误盖其他窗口更安全
                    if v[idx].place(r, from, &mine, want_top).is_err() {
                        v.remove(idx);
                        if !want_top { retry_later(); }
                    }
                }
            }
            false
        });
        if busy || !AGAIN.get() { return; }
        if i == 3 {
            // 同步补刷达上限仍收到新事件：经主线程 APP_CTL 合并投递一次异步 NOTE_SEAM（不依赖神奇效果开关）
            POSTED.with(|p| { schedule_async_retry(p, crate::notify_seam); });
            return;
        }
        AGAIN.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    const fn rc(left: i32, top: i32, right: i32, bottom: i32) -> RECT { RECT { left, top, right, bottom } }
    #[test]
    fn only_thin_strips() {
        let f = rc(0, 38, 2560, 1529);
        // Chrome、VS Code 底下空一像素；PyCharm 底下没有
        let low = |f, i| super::strip(f, i, true);
        assert_eq!(low(f, rc(0, 38, 2560, 1528)), Some(rc(0, 1528, 2560, 1529)));
        assert_eq!(low(f, rc(0, 39, 2560, 1529)), None);
        assert_eq!(low(f, rc(0, 38, 2560, 1500)), None);
        let strip = |f, i| super::strip(f, i, false);
        // PyCharm 125% 缩放的实测值
        assert_eq!(strip(f, rc(0, 39, 2560, 1529)), Some(rc(0, 38, 2560, 39)));
        // 内容顶到头的、有正常标题栏的都不用管
        assert_eq!(strip(f, rc(0, 38, 2560, 1529)), None);
        assert_eq!(strip(f, rc(0, 29, 2560, 1529)), None);
        assert_eq!(strip(f, rc(0, 69, 2560, 1529)), None);
        assert_eq!(strip(f, rc(0, 39, 0, 39)), None);
        // 副屏在左边，坐标是负的
        assert_eq!(strip(rc(-1920, 30, 0, 1023), rc(-1920, 31, 0, 1023)), Some(rc(-1920, 30, 0, 31)));
    }

    /// 遮缝条句柄生命周期与普通层位置保持测试：
    /// 1. 已被遮挡且仅几何更新时，绝不能越过上方遮挡窗口跳到 HWND_TOP；
    /// 2. 遮挡消失切回置顶时必须重建新句柄并销毁旧普通层句柄，不原地升格旧句柄
    #[test]
    fn seam_band_switch_replaces_hwnd() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            // 与 fx 测试错开离屏坐标，避免并行执行时 hidden() 互相命中
            let mk = |y, h| CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, crate::GLASS_CLASS, w!(""), WS_POPUP | WS_VISIBLE, -26000, y, 200, h, None, None, None, None).unwrap();
            let win = mk(-26000, 200);
            let over = mk(-26000, 60);
            let swp = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            SetWindowPos(over, Some(HWND_TOP), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(win, Some(over), 0, 0, 0, 0, swp).unwrap();
            let r = rc(-26000, -26000, -25800, -25999);
            let r2 = rc(-26000, -25998, -25800, -25997);
            let from = rc(0, 0, 200, 1);

            let order = |x: HWND| { let (mut n, mut h) = (0, GetTopWindow(None).ok()); while let Some(w) = h { if w == x { return n; } n += 1; h = GetWindow(w, GW_HWNDNEXT).ok(); } -1 };
            let mut s = Seam::new(0, false, win, false).unwrap();
            let mid_hwnd = s.hwnd;
            assert!(hidden(win, r, &[mid_hwnd]));
            s.place(r, from, &[mid_hwnd], false).unwrap();
            assert_eq!(s.hwnd, mid_hwnd);
            assert!(!topmost(mid_hwnd));
            assert!(order(over) < order(mid_hwnd) && order(mid_hwnd) < order(win));

            // 仍被 over 遮挡且仅几何变化时：必须继续留在 over 下方、win 上方，不能跳到 over 前面
            s.place(r2, from, &[mid_hwnd], false).unwrap();
            assert_eq!(s.hwnd, mid_hwnd);
            assert!(!topmost(mid_hwnd));
            assert!(order(over) < order(mid_hwnd) && order(mid_hwnd) < order(win));

            // 遮挡窗口消失后切回置顶：必须换新句柄且旧普通层句柄已彻底销毁
            let _ = DestroyWindow(over);
            assert!(!hidden(win, r, &[mid_hwnd]));
            s.place(r, from, &[mid_hwnd], true).unwrap();
            let top_hwnd = s.hwnd;
            assert_ne!(top_hwnd, mid_hwnd);
            assert!(topmost(top_hwnd));
            assert!(!IsWindow(Some(mid_hwnd)).as_bool());

            // 再次出现遮挡切回普通层：同样换新句柄、不降级原置顶句柄
            let over2 = mk(-26000, 60);
            SetWindowPos(over2, Some(HWND_TOP), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(win, Some(over2), 0, 0, 0, 0, swp).unwrap();
            s.place(r, from, &[top_hwnd], false).unwrap();
            let mid_hwnd2 = s.hwnd;
            assert_ne!(mid_hwnd2, top_hwnd);
            assert!(!topmost(mid_hwnd2));
            assert!(!IsWindow(Some(top_hwnd)).as_bool());
            assert!(order(over2) < order(mid_hwnd2) && order(mid_hwnd2) < order(win));

            drop(s);
            let _ = DestroyWindow(over2);
            let _ = DestroyWindow(win);
        }
    }

    #[test]
    fn restore_retry_is_coalesced_and_one_shot() {
        retry_later();
        let id = RETRY.get();
        assert_ne!(id, 0);
        retry_later();
        assert_eq!(RETRY.get(), id);
        unsafe { retry(HWND::default(), WM_TIMER, id, 0); }
        assert_eq!(RETRY.get(), 0);
    }

    #[test]
    fn reentrant_refresh_sets_again_flag() {
        AGAIN.set(false);
        POSTED.set(false);
        SEAMS.with(|s| {
            let _guard = s.borrow_mut();
            refresh();
            assert!(AGAIN.get(), "重入 refresh 遇到借用冲突时应标记 AGAIN");
        });
        // 异步补刷调度：投递失败不锁定 posted 允许重试；成功后合并重复请求，check 清位后可再投递
        let posted = Cell::new(false);
        let mut calls = 0;
        assert!(!schedule_async_retry(&posted, || { calls += 1; false }));
        assert!(!posted.get() && calls == 1);
        assert!(schedule_async_retry(&posted, || { calls += 1; true }));
        assert!(posted.get() && calls == 2);
        assert!(!schedule_async_retry(&posted, || { calls += 1; true }));
        assert_eq!(calls, 2);
        posted.set(false);
        assert!(schedule_async_retry(&posted, || { calls += 1; true }));
        assert_eq!(calls, 3);

        AGAIN.set(false);
        POSTED.set(false);
    }

    #[test]
    fn topmost_placement_handles_uipi_and_fallback() {
        let (own, uipi1, uipi2, dock, normal) = (HWND(10 as _), HWND(20 as _), HWND(30 as _), HWND(40 as _), HWND(50 as _));
        let denied = || Err(windows::core::Error::from(E_ACCESSDENIED));
        let top_set = |w: HWND| w == own || w == uipi1 || w == uipi2 || w == dock;

        // 1. 无其他置顶前驱（HWND_TOPMOST）：视为精确就位，不置 fallback
        let mut placed = None;
        assert!(place_topmost_with(HWND_TOPMOST, own, |_| None, top_set, |z| { placed = Some(z); Ok(()) }).unwrap());
        assert_eq!(placed, Some(HWND_TOPMOST));

        // 2. 首选置顶前驱可访问：精确就位（exact = true）
        placed = None;
        assert!(place_topmost_with(dock, own, |_| None, top_set, |z| { placed = Some(z); Ok(()) }).unwrap());
        assert_eq!(placed, Some(dock));

        // 3. 首选及次级置顶前驱均因 UIPI 返回 E_ACCESSDENIED，向上找到 dock：返回 exact = false 保留后续恢复机会
        let chain = |w: HWND| if w == uipi1 { Some(uipi2) } else if w == uipi2 { Some(dock) } else { None };
        let mut tried = Vec::new();
        let exact = place_topmost_with(uipi1, own, chain, top_set, |z| {
            tried.push(z);
            if z == uipi1 || z == uipi2 { denied() } else { Ok(()) }
        }).unwrap();
        assert!(!exact);
        assert_eq!(tried, [uipi1, uipi2, dock]);

        // 4. 向上遍历遇到非置顶窗口或前驱消失：回退到 HWND_TOPMOST 且返回 exact = false
        let broken = |w: HWND| if w == uipi1 { Some(normal) } else { None };
        let mut tried = Vec::new();
        let exact = place_topmost_with(uipi1, own, broken, top_set, |z| {
            tried.push(z);
            if z == uipi1 { denied() } else { Ok(()) }
        }).unwrap();
        assert!(!exact);
        assert_eq!(tried, [uipi1, HWND_TOPMOST]);

        // 5. 极窄竞态下 put(cur) 反而把 own 带出了置顶层：立即返回 Err，绝不原地升回置顶
        let own_top = Cell::new(true);
        let res = place_topmost_with(dock, own, |_| None, |w| if w == own { own_top.get() } else { top_set(w) }, |_| {
            own_top.set(false);
            Ok(())
        });
        assert!(res.is_err());
    }

    /// 真的建一个最大化的窗口（会在屏幕上闪一下），只动自己的窗口：cargo test live_seam -- --ignored --nocapture
    #[test] #[ignore]
    fn live_seam() {
        use windows::Win32::Graphics::Gdi::*;
        use windows::Win32::UI::HiDpi::*;
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            // 照着 PyCharm：去掉系统标题栏，最大化时多留一像素；左半红右半绿
            unsafe extern "system" fn odd(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
                unsafe {
                    if m == WM_NCCALCSIZE && w.0 != 0 {
                        let p = &mut *(l.0 as *mut NCCALCSIZE_PARAMS);
                        let (top, dpi) = (p.rgrc[0].top, GetDpiForWindow(h));
                        let r = DefWindowProcW(h, m, w, l);
                        let pad = GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
                        p.rgrc[0].top = top + if IsZoomed(h).as_bool() { pad + 1 } else { 0 };
                        // 再照着 VS Code：底下也空一像素
                        if IsZoomed(h).as_bool() { p.rgrc[0].bottom -= 1; }
                        return r;
                    }
                    if m == WM_PAINT {
                        let (mut ps, mut c) = (PAINTSTRUCT::default(), RECT::default());
                        let dc = BeginPaint(h, &mut ps);
                        let _ = GetClientRect(h, &mut c);
                        for (l, r, k) in [(0, c.right / 2, 0x2020C0), (c.right / 2, c.right, 0x20A020)] {
                            let b = CreateSolidBrush(COLORREF(k));
                            FillRect(dc, &RECT { left: l, right: r, ..c }, b);
                            let _ = DeleteObject(b.into());
                        }
                        let _ = EndPaint(h, &ps);
                        return LRESULT(0);
                    }
                    DefWindowProcW(h, m, w, l)
                }
            }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(odd), lpszClassName: w!("DGSeamSrc"), ..Default::default() });
            let pump = |ms| { let e = std::time::Instant::now(); let mut m = MSG::default(); while e.elapsed().as_millis() < ms { while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); } std::thread::sleep(std::time::Duration::from_millis(5)); } };
            let src = CreateWindowExW(Default::default(), w!("DGSeamSrc"), w!("seam"), WS_OVERLAPPEDWINDOW, 300, 200, 600, 400, None, None, None, None).unwrap();
            let _ = ShowWindow(src, SW_SHOWMAXIMIZED);
            // 后台进程的窗口提不到正在用的窗口前面：先置顶再放下来
            for z in [HWND_TOPMOST, HWND_NOTOPMOST] { let _ = SetWindowPos(src, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_FRAMECHANGED); }
            pump(700);
            let r = gap_of(src, false).expect("顶上没有露出一行").0;
            let d = gap_of(src, true).expect("底下没有露出一行").0;
            let mon = crate::view::mon_of(src.0 as isize);
            let px = |x, y| { let dc = GetDC(None); let c = GetPixel(dc, x, y).0; ReleaseDC(None, dc); c };
            let (a, b) = (r.left + (r.right - r.left) / 4, r.left + (r.right - r.left) * 3 / 4);
            println!("露出 {r:?}，盖之前 {:06X} {:06X}，内容 {:06X} {:06X}", px(a, r.top), px(b, r.top), px(a, r.bottom), px(b, r.bottom));
            let bare = (px(a, d.top), px(b, d.top));
            sync(vec![(mon, true)]);
            pump(300);
            println!("底边 {d:?} 盖之前 {:06X} {:06X}，之后 {:06X} {:06X}", bare.0, bare.1, px(a, d.top), px(b, d.top));
            assert_eq!((px(a, d.top), px(b, d.top)), (0x2020C0, 0x20A020));
            println!("盖之后 {:06X} {:06X}", px(a, r.top), px(b, r.top));
            assert_eq!((px(a, r.top), px(b, r.top)), (0x2020C0, 0x20A020));
            let own = SEAMS.with(|s| s.borrow()[0].hwnd);
            let low = SEAMS.with(|s| s.borrow()[1].hwnd);
            let order = |x: HWND| { let (mut n, mut h) = (0, GetTopWindow(None).ok()); while let Some(w) = h { if w == x { return n; } n += 1; h = GetWindow(w, GW_HWNDNEXT).ok(); } -1 };
            // 点已经在前台的窗口，它会再提到最前。不处理任何消息就看：一刻也不能被压住，否则会闪一下
            for _ in 0..5 {
                let _ = SetWindowPos(src, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                let v = (order(own), order(low), order(src));
                assert!(v.0 < v.2 && v.1 < v.2, "{v:?}");
            }
            println!("提到最前五次，一直盖着");
            // 别的窗口挡到这两条上：退回它下面，不在它身上画线；它走了再回去（切层须换新句柄，绝不原地升回置顶）
            let mk = |y| CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("DGSeamSrc"), w!("over"), WS_POPUP | WS_VISIBLE, r.left + 100, y, 200, 60, None, None, None, None).unwrap();
            let over = [mk(r.top), mk(d.bottom - 60)];
            refresh();
            let (mid_own, mid_low) = SEAMS.with(|s| (s.borrow()[0].hwnd, s.borrow()[1].hwnd));
            let v = (over.map(order), order(mid_own), order(mid_low), order(src));
            println!("（挡着的两个, 顶, 底, 窗口）{v:?}");
            assert!(!topmost(mid_own) && !topmost(mid_low) && v.0.iter().all(|o| *o < v.1 && *o < v.2) && v.1 < v.3 && v.2 < v.3);
            for o in over { let _ = DestroyWindow(o); }
            refresh();
            let (own, low) = SEAMS.with(|s| (s.borrow()[0].hwnd, s.borrow()[1].hwnd));
            assert!(topmost(own) && topmost(low) && own != mid_own && low != mid_low);
            // 鼠标穿过去，还是点到原来的窗口
            assert_eq!(WindowFromPoint(POINT { x: a, y: r.top }), src);
            // 展开动画途中真窗口透明着：不能先冒出一条线；露出来后再盖上
            let count = || SEAMS.with(|s| s.borrow().iter().filter(|s| s.win == src.0 as isize).count());
            crate::fx::live_fade(src, true);
            refresh();
            assert_eq!(count(), 0);
            crate::fx::live_fade(src, false);
            refresh();
            assert_eq!(count(), 2);
            let (own, low) = SEAMS.with(|s| (s.borrow()[0].hwnd, s.borrow()[1].hwnd));
            pump(300);
            // 动画的画面：不去掉空着的那行时是白边，去掉后和旁边的内容一样
            assert_eq!(blanks(src), (1, 1));
            let at = [(a, r.top), (b, r.top), (a, d.top), (b, d.top)];
            let (raw, cut) = crate::fx::live_canvas(src, &|| at.map(|p| px(p.0, p.1)));
            println!("动画画面的顶、底两行：原样 {raw:06X?}，去掉空边 {cut:06X?}");
            assert_ne!(raw, cut);
            assert_eq!(cut, [0x2020C0, 0x20A020, 0x2020C0, 0x20A020]);
            // 还原后撤掉，不留在原处
            let _ = ShowWindow(src, SW_RESTORE);
            refresh();
            assert!(!IsWindow(Some(own)).as_bool() && !IsWindow(Some(low)).as_bool());
            sync(vec![]);
            let _ = DestroyWindow(src);
        }
    }
}
