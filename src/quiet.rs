//! 不抢焦点的面板（控制中心、日历、通知中心、系统监视）：打开时正在用的应用仍是活动窗口，
//! 系统就不会去改它的标题栏和阴影——抢焦点的话，那圈阴影会在面板一开一关时跟着变淡、变深。
//! 代价是收不到「失去焦点」和键盘，所以面板开着的这一会儿自己看着：点到别处、按了 Esc 就通知界面线程关面板。
//! 钩子放在单独的线程：界面忙的时候也不会拖慢整个系统的鼠标键盘；面板一关就撤掉。
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Arc, mpsc, atomic::{AtomicIsize, AtomicU64, Ordering::SeqCst}};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 低 32 位是当前钩子线程，另一个位表示它已请求关闭。换面板时一次清掉旧的关闭请求，
/// 已排入 UI 队列的 NOTE_AWAY 仅作唤醒，不能把刚打开的面板关掉。
struct Listener(AtomicU64);
const AWAY: u64 = 1 << 32;
static LISTENER: Listener = Listener(AtomicU64::new(0));
impl Listener {
    fn id(&self) -> u32 { self.0.load(SeqCst) as u32 }
    fn start(&self, id: u32) { self.0.store(id as u64, SeqCst); }
    fn stop(&self, id: u32) {
        let _ = self.0.try_update(SeqCst, SeqCst, |v| (v as u32 == id).then_some(0));
    }
    fn request(&self, id: u32, post: impl FnOnce() -> bool) -> bool {
        let id = id as u64;
        // 预备中或已退场的线程放行，已经通知过的无需重复发送。
        if let Err(v) = self.0.compare_exchange(id, id | AWAY, SeqCst, SeqCst) { return v == (id | AWAY); }
        if post() { return true; }
        let _ = self.0.compare_exchange(id | AWAY, id, SeqCst, SeqCst);
        false
    }
    fn take(&self) -> bool { self.0.fetch_and(!AWAY, SeqCst) & AWAY != 0 }
}
pub(crate) fn take_away() -> bool { LISTENER.take() }
thread_local! {
    static ACTIVE: std::cell::Cell<Option<Session>> = const { std::cell::Cell::new(None) };
}
static UI: AtomicIsize = AtomicIsize::new(0);
/// 正常取得焦点的全屏上方面板。只在焦点临时回到游戏时替它收 Esc。
static PANEL: AtomicIsize = AtomicIsize::new(0);

/// 统一同步外部点击与 Esc 监听：任意来源（不抢焦点面板、全屏面板、Win+V 灵动岛）仍存活时不误停钩子
pub fn sync(want: bool, panel: isize, ui: HWND) {
    PANEL.store(if want { panel } else { 0 }, SeqCst);
    watch(want, ui);
}
/// 从什么时候开始看着的（GetTickCount64）
static SINCE: AtomicU64 = AtomicU64::new(0);
/// 面板刚开的这一小会儿。换应用的消息来得晚，打开之前切的窗口不能算到它头上
pub fn fresh() -> bool { unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }.saturating_sub(SINCE.load(SeqCst)) < 350 }

fn away() -> bool {
    LISTENER.request(unsafe { GetCurrentThreadId() }, || unsafe {
        PostMessageW(Some(HWND(UI.load(SeqCst) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_AWAY), LPARAM(0)).is_ok()
    })
}

/// 点在这个窗口上算不算「点到别处」。我们自己不抢焦点的窗口（面板本身、顶栏、Dock）不算，它们照旧自己处理
fn outside(pid: u32, ex: u32, panel: isize, hit: isize) -> bool {
    (panel == 0 || hit != panel) && (pid != std::process::id() || ex & WS_EX_NOACTIVATE.0 == 0)
}

unsafe extern "system" fn mouse(n: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if n == HC_ACTION as i32 && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) && LISTENER.id() == GetCurrentThreadId() {
        let h = GetAncestor(WindowFromPoint((*(lp.0 as *const MSLLHOOKSTRUCT)).pt), GA_ROOT);
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        let panel = PANEL.load(SeqCst);
        if outside(pid, GetWindowLongW(h, GWL_EXSTYLE) as u32, panel, h.0 as isize) { away(); }
    }
    CallNextHookEx(None, n, wp, lp)
}

unsafe extern "system" fn key(n: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Esc 归面板，不再交给下面的应用
    if n == HC_ACTION as i32 && wp.0 as u32 == WM_KEYDOWN && (*(lp.0 as *const KBDLLHOOKSTRUCT)).vkCode == VK_ESCAPE.0 as u32 {
        let panel = PANEL.load(SeqCst);
        if (panel == 0 || GetForegroundWindow().0 as isize != panel) && away() { return LRESULT(1); }
    }
    CallNextHookEx(None, n, wp, lp)
}

/// 每次打开独占一个取消事件。即使窗口创建失败时线程还没建好消息队列，也能通知它退出。
struct Session {
    stop: Arc<OwnedHandle>,
    id: u32,
}
impl Session {
    fn new() -> windows::core::Result<Self> {
        let stop = unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, true, false, None)?.0) };
        Ok(Self { stop: Arc::new(stop), id: 0 })
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        if self.id != 0 { LISTENER.stop(self.id); }
        unsafe { let _ = SetEvent(HANDLE(self.stop.as_raw_handle())); }
    }
}

pub(crate) struct Prepared {
    session: Session,
    ready: mpsc::Receiver<u32>,
}
impl Prepared {
    /// 首次显示前确认就绪，避免刚打开就点到别处或按 Esc 时漏掉输入。
    pub fn activate(mut self, ui: HWND) {
        let Ok(id) = self.ready.recv() else { return };
        self.session.id = id;
        UI.store(ui.0 as isize, SeqCst);
        SINCE.store(unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }, SeqCst);
        ACTIVE.with(|a| a.set(Some(self.session)));
        LISTENER.start(id);
    }
}

/// 钩子安装和面板建窗并行。预备期间也处理消息，避免界面忙时阻塞系统输入。
pub(crate) fn prepare() -> Option<Prepared> {
    // 自检时不装钩子：人在旁边点一下鼠标就会把正在测的面板关掉
    if cfg!(feature = "shot") && std::env::var_os("DESKGLAZE_QUIET").is_none() { return None; }
    let session = Session::new().map_err(|e| crate::config::log(&format!("面板无法建立取消事件: {e}"))).ok()?;
    let stop = session.stop.clone();
    let (tx, ready) = mpsc::channel();
    std::thread::Builder::new().name("panel-input".into()).spawn(move || unsafe {
        let event = HANDLE(stop.as_raw_handle());
        if WaitForSingleObject(event, 0) != WAIT_TIMEOUT { return; }
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let hooks = [SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0), SetWindowsHookExW(WH_KEYBOARD_LL, Some(key), None, 0)];
        if let Some(e) = hooks.iter().find_map(|h| h.as_ref().err()) { crate::config::log(&format!("面板无法留意别处的点击: {e}")); }
        if hooks.iter().all(|h| h.is_err()) { return; }
        let mut m = MSG::default();
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        let id = GetCurrentThreadId();
        if tx.send(id).is_ok() {
            while MsgWaitForMultipleObjectsEx(Some(&[event]), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE).0 == WAIT_OBJECT_0.0 + 1 {
                if PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() && m.message == WM_QUIT { break; }
            }
        }
        LISTENER.stop(id);
        for h in hooks.into_iter().flatten() { let _ = UnhookWindowsHookEx(h); }
    }).map_err(|e| crate::config::log(&format!("面板无法启动输入线程: {e}"))).ok()?;
    Some(Prepared { session, ready })
}

pub fn watch(on: bool, ui: HWND) {
    if !on {
        ACTIVE.with(|a| a.set(None));
    } else if LISTENER.id() == 0 {
        if let Some(hooks) = prepare() { hooks.activate(ui); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_close_cannot_dismiss_a_reopened_panel() {
        let w = Listener(AtomicU64::new(0));
        assert!(!w.request(3, || panic!()));
        w.start(3);
        assert!(w.request(3, || true));
        w.start(4);
        w.stop(3);
        assert!(!w.take());
        assert!(!w.request(3, || panic!()));
        assert!(w.request(4, || true));
        assert!(w.request(4, || panic!()));
        assert!(w.take());
        assert!(!w.take());
    }
    #[test]
    fn failed_post_allows_another_click() {
        let w = Listener(AtomicU64::new(0));
        w.start(5);
        assert!(!w.request(5, || false));
        assert!(!w.take());
        assert!(w.request(5, || true));
        w.stop(5);
        assert!(!w.take());
    }
    #[test]
    fn abandoned_window_cancels_only_its_own_worker() {
        let session = Session::new().unwrap();
        let old = session.stop.clone();
        let next = Session::new().unwrap();
        let (_tx, ready) = mpsc::channel();
        drop(Prepared { session, ready });
        unsafe {
            assert_eq!(WaitForSingleObject(HANDLE(old.as_raw_handle()), 0), WAIT_OBJECT_0);
            assert_eq!(WaitForSingleObject(HANDLE(next.stop.as_raw_handle()), 0), WAIT_TIMEOUT);
        }
    }
    #[test]
    fn failed_hook_setup_releases_the_session() {
        let session = Session::new().unwrap();
        let stop = session.stop.clone();
        let (tx, ready) = mpsc::channel();
        drop(tx);
        Prepared { session, ready }.activate(HWND::default());
        assert_eq!(unsafe { WaitForSingleObject(HANDLE(stop.as_raw_handle()), 0) }, WAIT_OBJECT_0);
    }
    #[test]
    fn fullscreen_panel_keeps_inside_clicks_but_dismisses_on_game_click() {
        let me = std::process::id();
        assert!(!outside(me, WS_EX_LAYERED.0, 10, 10));
        assert!(!outside(me, WS_EX_NOACTIVATE.0, 10, 11));
        assert!(outside(me + 1, 0, 10, 12));
        assert!(outside(me, WS_EX_LAYERED.0, 10, 13));
    }
    #[test]
    fn own_passive_windows_are_not_outside() {
        let me = std::process::id();
        assert!(outside(me + 1, WS_EX_NOACTIVATE.0, 0, 10));
        // 设置窗口是我们的，但它会拿焦点：点它也要收起面板
        assert!(outside(me, WS_EX_LAYERED.0, 0, 10));
        assert!(!outside(me, WS_EX_LAYERED.0 | WS_EX_NOACTIVATE.0, 0, 10));
    }
}
