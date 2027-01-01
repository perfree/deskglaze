//! 单独按一下 Win 键、双击修饰键（Ctrl/Alt/Shift/Win）当全局快捷键用，
//! 以及接管 Alt+Tab / Alt+Shift+Tab 窗口切换（配置里写 alt_tab=1），Alt+Ctrl+Tab 仍交给系统切换器。
//! 单按 Win 只在「按下 Win、没碰别的键就松开」时介入，Win+D、Win+E 这些组合键原样放行。
//! 双击修饰键（double+ctrl / double+alt / double+shift / double+win）绝不拦截或吞掉按键本身，
//! 仅在两次干净短按间隔不超过 DOUBLE_MS 时向主窗口投递 WM_HOTKEY。
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
use windows::Win32::UI::WindowsAndMessaging::*;

/// 补发的键：0xE8 在 Windows 里未分配（单按 Win）；0xE9..=0xEC 用作双击修饰键；0xED 用作 Alt+Tab 替代热键，避免冲突
pub const TAP: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);
pub const ALT_TAP: VIRTUAL_KEY = VIRTUAL_KEY(0xED);
pub fn double_vk(m: u8) -> VIRTUAL_KEY { VIRTUAL_KEY(0xE9 + m as u16) }
/// 注册时要带的修饰键：双击 Win 的键是在 Win 还按着时补发的，不写上就对不上；其他的都在松开之后才补发
pub fn double_mod(m: u8) -> HOT_KEY_MODIFIERS { if m == 3 { MOD_WIN } else { HOT_KEY_MODIFIERS(0) } }
/// 自己补发的按键带上这个记号，钩子见到就放行
pub(crate) const MARK: usize = 0x4447_574B;
/// 双击修饰键的单次按下上限和两次松开最大间隔（毫秒）
const TAP_MS: u64 = 350;
const DOUBLE_MS: u64 = 400;

/// 钩子线程的编号，0 表示没开
static THREAD: AtomicU32 = AtomicU32::new(0);
#[cfg(all(test, not(feature = "shot")))]
pub(crate) fn test_hook_ready() -> bool { THREAD.load(SeqCst) != 0 }
static WIN_SOLO: AtomicBool = AtomicBool::new(false);
static NUMBERS: AtomicU32 = AtomicU32::new(0);
static WIN_V: AtomicBool = AtomicBool::new(false);
static WINV_OPEN: AtomicBool = AtomicBool::new(false);
static WINV_OPENING_UNTIL: AtomicU64 = AtomicU64::new(0);
static WINV_SNAP_SEQ: AtomicU64 = AtomicU64::new(0);
static WINV_SNAP_VALID: AtomicBool = AtomicBool::new(false);
static WINV_SNAP_COUNT: AtomicUsize = AtomicUsize::new(0);
static WINV_SNAP_IDS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// WM_WINV 消息子类型（搭配进程内 ID 精确匹配队列条目与代际，防止已取消消息消费新请求）
pub const WINV_MSG_OPEN: usize = 1;
pub const WINV_MSG_KEY: usize = 2;

fn next_nonzero_id(c: &AtomicUsize) -> usize {
    loop {
        let id = c.fetch_add(1, SeqCst);
        if id != 0 { return id; }
    }
}

// Win+V 打开请求 FIFO 队列与代际：关联每次 WM_WINV(OPEN) 与按下瞬间的前台目标，取消后旧消息不得重开或出队新请求
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinVOpenReq {
    id: usize,
    pub gen: u64,
    pub toggle_close: bool,
    pub fg_hwnd: isize,
    pub fg_pid: u32,
}
static WINV_OPEN_GEN: AtomicU64 = AtomicU64::new(1);
static NEXT_WINV_OPEN_REQ: AtomicUsize = AtomicUsize::new(1);
static WINV_OPEN_QUEUE: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<WinVOpenReq>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(4)));
const WINV_OPEN_QUEUE_CAP: usize = 8;

pub fn current_winv_open_gen() -> u64 {
    WINV_OPEN_GEN.load(SeqCst)
}

fn push_winv_open_req(expected_gen: u64, toggle_close: bool, fg_hwnd: isize, fg_pid: u32) -> Option<(usize, u64)> {
    let mut q = WINV_OPEN_QUEUE.try_lock().ok()?;
    if WINV_OPEN_GEN.load(SeqCst) != expected_gen || q.len() >= WINV_OPEN_QUEUE_CAP { return None; }
    let id = next_nonzero_id(&NEXT_WINV_OPEN_REQ);
    let prev_until = WINV_OPENING_UNTIL.load(SeqCst);
    q.push_back(WinVOpenReq { id, gen: expected_gen, toggle_close, fg_hwnd, fg_pid });
    WINV_OPENING_UNTIL.store(if !toggle_close { now_ms().saturating_add(300) } else { 0 }, SeqCst);
    Some((id, prev_until))
}

fn rollback_winv_open_req(id: usize, expected_gen: u64, prev_until: u64) {
    if let Ok(mut q) = WINV_OPEN_QUEUE.lock() {
        if let Some(pos) = q.iter().rposition(|r| r.id == id) {
            q.remove(pos);
            if WINV_OPEN_GEN.load(SeqCst) == expected_gen {
                WINV_OPENING_UNTIL.store(prev_until, SeqCst);
            }
        }
    }
}

pub fn clear_winv_open_reqs() {
    match WINV_OPEN_QUEUE.lock() {
        Ok(mut q) => {
            WINV_OPEN_GEN.fetch_add(1, SeqCst);
            WINV_OPENING_UNTIL.store(0, SeqCst);
            q.clear();
        }
        Err(_) => {
            WINV_OPEN_GEN.fetch_add(1, SeqCst);
            WINV_OPENING_UNTIL.store(0, SeqCst);
        }
    }
}

pub fn take_winv_open_req(id: usize) -> Option<WinVOpenReq> {
    if id == 0 { return None; }
    let mut q = WINV_OPEN_QUEUE.lock().ok()?;
    let pos = q.iter().position(|r| r.id == id)?;
    let req = q.remove(pos)?;
    let cur_gen = WINV_OPEN_GEN.load(SeqCst);
    (req.gen == cur_gen).then_some(req)
}

// 按键捕获队列：统一用非零 ID + 代际精确匹配每次 WM_WINV(KEY) 数字直选与翻页消息
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinVKeyCapture {
    NotRendered,
    ClipId(u64),
    OutOfRange,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinVKeyEvent {
    Pick { slot: usize, capture: WinVKeyCapture },
    Page { next: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClipKeyAction {
    Pick(usize),
    Page(bool),
}

struct WinVCaptureEntry {
    id: usize,
    gen: u64,
    ev: WinVKeyEvent,
}

static WINV_CAPTURE_GEN: AtomicU64 = AtomicU64::new(1);
static NEXT_WINV_CAPTURE: AtomicUsize = AtomicUsize::new(1);
static WINV_KEY_CAPTURES: std::sync::LazyLock<std::sync::Mutex<std::collections::VecDeque<WinVCaptureEntry>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::VecDeque::with_capacity(8)));
const WINV_CAPTURE_CAP: usize = 32;

pub fn set_winv_snapshot(ids: [u64; 6], count: usize) {
    WINV_SNAP_SEQ.fetch_add(1, SeqCst);
    let n = count.min(6);
    for (i, slot) in WINV_SNAP_IDS.iter().enumerate() {
        slot.store(if i < n { ids[i] } else { 0 }, SeqCst);
    }
    WINV_SNAP_COUNT.store(n, SeqCst);
    WINV_SNAP_VALID.store(true, SeqCst);
    WINV_SNAP_SEQ.fetch_add(1, SeqCst);
}

/// 仅清空已绘制快照（保留待 UI 消费的按键捕获队列，避免快速 Win+V -> 1 丢失）
pub fn clear_winv_snapshot() {
    WINV_SNAP_SEQ.fetch_add(1, SeqCst);
    WINV_SNAP_VALID.store(false, SeqCst);
    WINV_SNAP_COUNT.store(0, SeqCst);
    for slot in &WINV_SNAP_IDS { slot.store(0, SeqCst); }
    WINV_SNAP_SEQ.fetch_add(1, SeqCst);
}

/// 递增代际并清空尚未消费的按键捕获队列（会话退出、关闭钩子或切换提供者时调用）
pub fn clear_winv_captures() {
    match WINV_KEY_CAPTURES.lock() {
        Ok(mut q) => {
            WINV_CAPTURE_GEN.fetch_add(1, SeqCst);
            q.clear();
        }
        Err(_) => {
            WINV_CAPTURE_GEN.fetch_add(1, SeqCst);
        }
    }
}

fn push_winv_key_event(expected_gen: u64, ev: WinVKeyEvent) -> Option<usize> {
    let mut q = WINV_KEY_CAPTURES.try_lock().ok()?;
    // 队列满或代际已变时直接拒绝新按键而非淘汰旧捕获，防止 WM_WINV(KEY) 与捕获错位
    if WINV_CAPTURE_GEN.load(SeqCst) != expected_gen || q.len() >= WINV_CAPTURE_CAP {
        return None;
    }
    let cid = next_nonzero_id(&NEXT_WINV_CAPTURE);
    q.push_back(WinVCaptureEntry { id: cid, gen: expected_gen, ev });
    Some(cid)
}

fn rollback_winv_capture(cid: usize) {
    if let Ok(mut q) = WINV_KEY_CAPTURES.lock() {
        if let Some(pos) = q.iter().rposition(|e| e.id == cid) {
            q.remove(pos);
        }
    }
}

fn capture_winv_slot_at_keydown(slot: usize) -> WinVKeyCapture {
    if slot >= 6 { return WinVKeyCapture::OutOfRange; }
    for _ in 0..2 {
        let s1 = WINV_SNAP_SEQ.load(SeqCst);
        if s1 & 1 != 0 { continue; }
        let valid = WINV_SNAP_VALID.load(SeqCst);
        let count = WINV_SNAP_COUNT.load(SeqCst);
        let id = if valid && slot < count { WINV_SNAP_IDS[slot].load(SeqCst) } else { 0 };
        let s2 = WINV_SNAP_SEQ.load(SeqCst);
        if s1 == s2 {
            return if !valid {
                WinVKeyCapture::NotRendered
            } else if slot < count && id != 0 {
                WinVKeyCapture::ClipId(id)
            } else {
                WinVKeyCapture::OutOfRange
            };
        }
    }
    WinVKeyCapture::OutOfRange
}

pub fn take_winv_key_event(cid: usize) -> Option<WinVKeyEvent> {
    if cid == 0 { return None; }
    let mut q = WINV_KEY_CAPTURES.lock().ok()?;
    let pos = q.iter().position(|e| e.id == cid)?;
    let entry = q.remove(pos)?;
    let cur_gen = WINV_CAPTURE_GEN.load(SeqCst);
    (entry.gen == cur_gen).then_some(entry.ev)
}
static DOCK_SLOTS: std::sync::Mutex<Vec<(RECT, usize)>> = std::sync::Mutex::new(Vec::new());
thread_local! {
    static OWNED_DIGITS: Cell<u32> = const { Cell::new(0) };
    static OWNED_V: Cell<bool> = const { Cell::new(false) };
    static OWNED_CLIP_KEYS: Cell<u32> = const { Cell::new(0) };
}

pub fn dock_slots(slots: Vec<(RECT, usize)>) { *DOCK_SLOTS.lock().unwrap() = slots; }

pub fn number_slot(vk: u32) -> Option<usize> {
    match vk { 0x31..=0x39 => Some((vk - 0x31) as usize), 0x30 => Some(9), _ => None }
}

fn has_slot(slot: usize, pt: POINT, slots: &[(RECT, usize)]) -> bool {
    slots.iter().any(|(r, n)| slot < *n && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom)
}

// 钩子只读取屏幕和条目数量的快照，窗口切换留在 UI 线程。
fn dock_key(slot: usize, down: bool, held: bool, on: impl Fn(VIRTUAL_KEY) -> bool) -> bool {
    let bit = 1 << slot;
    let owned = OWNED_DIGITS.get();
    if owned & bit != 0 {
        if !down { OWNED_DIGITS.set(owned & !bit); }
        return true;
    }
    if !down || held || NUMBERS.load(SeqCst) & bit == 0 || !(on(VK_LWIN) ^ on(VK_RWIN))
        || [VK_CONTROL, VK_MENU, VK_SHIFT].into_iter().any(on) || is_ui_hung_now() { return false; }
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_err()
        || !DOCK_SLOTS.try_lock().is_ok_and(|slots| has_slot(slot, pt, &slots)) { return false; }
    let ui = HWND(TARGET.load(SeqCst) as _);
    if unsafe { PostMessageW(Some(ui), WM_HOTKEY, WPARAM(crate::app::HOT_DOCK_FIRST + slot), LPARAM(0)) }.is_err() { return false; }
    OWNED_DIGITS.set(owned | bit);
    // 数字已拦截，系统只看到了 Win。打断单按，松手时不弹开始菜单。
    let mask = [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|flags| INPUT { r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: MASK, dwFlags: flags, dwExtraInfo: MARK, ..Default::default() } } });
    unsafe { SendInput(&mask, size_of::<INPUT>() as i32); }
    true
}

/// 剪贴板 Win+V 展开期间直选与翻页键映射：(位掩码, 动作)
fn clip_key_bit(vk: VIRTUAL_KEY) -> Option<(u32, ClipKeyAction)> {
    match vk {
        VIRTUAL_KEY(c @ 0x31..=0x36) => {
            let slot = (c - 0x31) as usize;
            Some((1u32 << slot, ClipKeyAction::Pick(slot)))
        }
        VK_LEFT => Some((1u32 << 6, ClipKeyAction::Page(false))),
        VK_PRIOR => Some((1u32 << 7, ClipKeyAction::Page(false))),
        VK_RIGHT => Some((1u32 << 8, ClipKeyAction::Page(true))),
        VK_NEXT => Some((1u32 << 9, ClipKeyAction::Page(true))),
        _ => None,
    }
}

fn send_mask_tap() {
    let mask = [KEYBD_EVENT_FLAGS(0), KEYEVENTF_KEYUP].map(|flags| INPUT { r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: MASK, dwFlags: flags, dwExtraInfo: MARK, ..Default::default() } } });
    unsafe { SendInput(&mask, size_of::<INPUT>() as i32); }
}

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

fn winv_accepts_key(open: bool, is_digit: bool, opening_until: u64, now: u64) -> bool {
    open || (is_digit && now < opening_until)
}

fn win_v_key(vk: VIRTUAL_KEY, down: bool, held: bool, on: impl Fn(VIRTUAL_KEY) -> bool) -> bool {
    if vk != VK_V { return false; }
    if OWNED_V.get() {
        if !down { OWNED_V.set(false); }
        return true;
    }
    if !down || held || !WIN_V.load(SeqCst) || !(on(VK_LWIN) ^ on(VK_RWIN))
        || [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT].into_iter().any(on)
        || is_ui_hung_now() { return false; }
    let gen_before = WINV_OPEN_GEN.load(SeqCst);
    let fg_snap = FgSnap::capture();
    // 副屏全屏刚切回前台尚未完成延迟刷新时（无论当前是否已展开），直接放行给系统 Win+V
    if is_fg_fullscreen_for(fg_snap.as_ref()) { return false; }
    let ui = HWND(TARGET.load(SeqCst) as _);
    let was_open = WINV_OPEN.load(SeqCst);
    let (fg_hwnd, fg_pid) = if !was_open {
        match fg_snap.as_ref() {
            Some(s) => {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(s.hwnd, Some(&mut pid)); }
                (s.hwnd.0 as isize, pid)
            }
            None => (0, 0),
        }
    } else {
        (0, 0)
    };
    let Some((req_id, prev_until)) = push_winv_open_req(gen_before, was_open, fg_hwnd, fg_pid) else { return false };
    if unsafe { PostMessageW(Some(ui), crate::WM_WINV, WPARAM(WINV_MSG_OPEN), LPARAM(req_id as isize)) }.is_err() {
        rollback_winv_open_req(req_id, gen_before, prev_until);
        return false;
    }
    OWNED_V.set(true);
    SOLO.set(false);
    send_mask_tap();
    true
}

fn reset_owned_v_on_win_edge(vk: VIRTUAL_KEY, down: bool, held: bool) {
    // 仅在新一轮物理 Win 按下时兜底清理可能遗留的 OWNED_V；松开 Win 时保留归属直到对应 V 松开
    if (vk == VK_LWIN || vk == VK_RWIN) && down && !held {
        OWNED_V.set(false);
    }
}

fn clip_open_key(vk: VIRTUAL_KEY, down: bool, held: bool, on: impl Fn(VIRTUAL_KEY) -> bool) -> bool {
    let Some((bit, action)) = clip_key_bit(vk) else { return false };
    let is_digit = matches!(action, ClipKeyAction::Pick(_));
    let owned = OWNED_CLIP_KEYS.get();
    if owned & bit != 0 {
        if !down { OWNED_CLIP_KEYS.set(owned & !bit); }
        return true;
    }
    if !down || held || !winv_accepts_key(WINV_OPEN.load(SeqCst), is_digit, WINV_OPENING_UNTIL.load(SeqCst), now_ms()) { return false; }
    if [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT].into_iter().any(&on) || is_ui_hung_now() { return false; }
    let win_held = on(VK_LWIN) || on(VK_RWIN);
    // 方向键/翻页键在按住 Win 时放行给系统窗口贴靠；数字 1–6 允许按完 Win+V 尚未松开 Win 时连续直选
    if !is_digit && win_held { return false; }
    let gen_before = WINV_CAPTURE_GEN.load(SeqCst);
    let ev = match action {
        ClipKeyAction::Pick(slot) => WinVKeyEvent::Pick { slot, capture: capture_winv_slot_at_keydown(slot) },
        ClipKeyAction::Page(next) => WinVKeyEvent::Page { next },
    };
    let Some(cid) = push_winv_key_event(gen_before, ev) else { return false };
    let ui = HWND(TARGET.load(SeqCst) as _);
    if unsafe { PostMessageW(Some(ui), crate::WM_WINV, WPARAM(WINV_MSG_KEY), LPARAM(cid as isize)) }.is_err() {
        rollback_winv_capture(cid);
        return false;
    }
    OWNED_CLIP_KEYS.set(owned | bit);
    if win_held {
        SOLO.set(false);
        send_mask_tap();
    }
    true
}
static DOUBLE_UI: AtomicIsize = AtomicIsize::new(0);
static DOUBLE_IDS: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static DOUBLE_SIG: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static DOUBLE_VIA_HK: [AtomicBool; 4] = [const { AtomicBool::new(false) }; 4];
static DOUBLE_GEN: [AtomicU32; 4] = [const { AtomicU32::new(0) }; 4];
static ALTTAB_ON: AtomicBool = AtomicBool::new(false);
static HELPER: AtomicBool = AtomicBool::new(false);
static SKIP_FULL: AtomicBool = AtomicBool::new(false);
static TARGET: AtomicIsize = AtomicIsize::new(0);
static ALT_GEN: AtomicUsize = AtomicUsize::new(0);
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);
static RECENT_CANCELS: std::sync::Mutex<[u64; 16]> = std::sync::Mutex::new([0; 16]);
static CANCEL_POS: AtomicUsize = AtomicUsize::new(0);
static RECENT_ENDED: std::sync::Mutex<[u64; 16]> = std::sync::Mutex::new([0; 16]);
static ENDED_POS: AtomicUsize = AtomicUsize::new(0);
/// 进程内 Alt+Tab 事件队列（避免外部窗口消息伪造与步进确认原子竞态）
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AltTabEv {
    Step { delta: isize, sid: u64, is_new: bool, at: u64 },
    Up(u64),
    Cancel(u64),
}

impl AltTabEv {
    fn sid(self) -> u64 {
        match self {
            AltTabEv::Step { sid, .. } | AltTabEv::Up(sid) | AltTabEv::Cancel(sid) => sid,
        }
    }
}

struct AltQueue {
    events: std::collections::VecDeque<AltTabEv>,
    /// UI 线程当前正在处理的 Step 的入队时间戳（0 表示无正在处理的 Step）
    active_step_at: u64,
    /// UI 线程当前正在处理的事件所属会话 ID（0 表示无正在处理的事件）
    active_sid: u64,
}

impl AltQueue {
    const fn new() -> Self {
        Self { events: std::collections::VecDeque::new(), active_step_at: 0, active_sid: 0 }
    }
    fn pending_step_at(&self) -> u64 {
        if self.active_step_at != 0 {
            return self.active_step_at;
        }
        self.events.iter().find_map(|ev| match *ev {
            AltTabEv::Step { at, .. } => Some(at),
            _ => None,
        }).unwrap_or(0)
    }
    fn push(&mut self, ev: AltTabEv) -> bool {
        if self.events.len() >= 64 { return false; }
        self.events.push_back(ev);
        true
    }
    fn rollback_back(&mut self, ev: AltTabEv) {
        if self.events.back() == Some(&ev) {
            self.events.pop_back();
        }
    }
    fn pop(&mut self) -> Option<AltTabEv> {
        let ev = self.events.pop_front()?;
        self.active_sid = ev.sid();
        self.active_step_at = match ev {
            AltTabEv::Step { at, .. } => at,
            _ => 0,
        };
        Some(ev)
    }
    fn finish(&mut self) {
        self.active_step_at = 0;
        self.active_sid = 0;
    }
    fn clear(&mut self) {
        self.events.clear();
        self.active_step_at = 0;
        self.active_sid = 0;
    }
    fn drain_pending_sids(&mut self) -> Vec<u64> {
        let mut sids = Vec::new();
        if self.active_sid != 0 {
            sids.push(self.active_sid);
        }
        for ev in &self.events {
            let sid = ev.sid();
            if sid != 0 && !sids.contains(&sid) {
                sids.push(sid);
            }
        }
        self.events.clear();
        self.active_step_at = 0;
        self.active_sid = 0;
        sids
    }
    fn has_up(&self, sid: u64) -> bool {
        self.events.iter().any(|ev| matches!(*ev, AltTabEv::Up(s) if s == 0 || s == sid))
    }
}

static ALT_QUEUE: std::sync::Mutex<AltQueue> = std::sync::Mutex::new(AltQueue::new());
/// 主线程心跳与队头/处理中 Alt+Tab 步进时间（仅在持有 ALT_QUEUE 锁时更新 PENDING_STEP_AT）
static UI_ALIVE_MS: AtomicU64 = AtomicU64::new(0);
static PENDING_STEP_AT: AtomicU64 = AtomicU64::new(0);
const HEARTBEAT_TIMEOUT_MS: u64 = 3500;
const STEP_ACK_TIMEOUT_MS: u64 = 400;

/// 主线程定期上报存活心跳（如 T_IME 定时器、处理 Alt+Tab 消息时）
pub fn ui_heartbeat() {
    UI_ALIVE_MS.store(unsafe { GetTickCount64() }.max(1), SeqCst);
}

/// 弹出队头一条待处理 Alt+Tab 事件，并保持未确认时间戳同步直到 finish_alttab_event
pub fn pop_alttab_event() -> Option<AltTabEv> {
    let mut q = ALT_QUEUE.lock().unwrap();
    let ev = q.pop();
    PENDING_STEP_AT.store(q.pending_step_at(), SeqCst);
    ev
}

/// 标记当前 Alt+Tab 事件已处理完成，顺延队内下一条 Step 的待确认时间并刷新心跳
pub fn finish_alttab_event() {
    {
        let mut q = ALT_QUEUE.lock().unwrap();
        q.finish();
        PENDING_STEP_AT.store(q.pending_step_at(), SeqCst);
    }
    ui_heartbeat();
}

/// 检查进程内队列中是否已排入对应会话（或全局 0）的释放事件
pub fn has_queued_up(sid: u64) -> bool {
    ALT_QUEUE.lock().unwrap().has_up(sid)
}

fn clear_alttab_queue() {
    let mut q = ALT_QUEUE.lock().unwrap();
    q.clear();
    PENDING_STEP_AT.store(0, SeqCst);
}

fn cancel_pending_queue() {
    let sids = {
        let mut q = ALT_QUEUE.lock().unwrap();
        let sids = q.drain_pending_sids();
        PENDING_STEP_AT.store(0, SeqCst);
        sids
    };
    for sid in sids {
        record_cancel(sid);
    }
}

fn is_ui_unresponsive(now: u64, alive_ms: u64, pending_step_at: u64, hung_api: bool) -> bool {
    if hung_api { return true; }
    if pending_step_at != 0 && now.saturating_sub(pending_step_at) >= STEP_ACK_TIMEOUT_MS {
        return true;
    }
    alive_ms != 0 && now.saturating_sub(alive_ms) >= HEARTBEAT_TIMEOUT_MS
}

fn is_ui_hung_now() -> bool {
    let t = TARGET.load(SeqCst);
    if t == 0 { return true; }
    let target = HWND(t as _);
    if !unsafe { IsWindow(Some(target)) }.as_bool() { return true; }
    let hung_api = unsafe { IsHungAppWindow(target) }.as_bool();
    is_ui_unresponsive(
        unsafe { GetTickCount64() },
        // 助手和 UI 不在一个进程，UI 的周期心跳不可见。只看目标窗口和队列应答超时。
        if HELPER.load(SeqCst) { 0 } else { UI_ALIVE_MS.load(SeqCst) },
        PENDING_STEP_AT.load(SeqCst),
        hung_api,
    )
}

thread_local! {
    static SOLO: Cell<bool> = const { Cell::new(false) };
    static TAPS: std::cell::RefCell<[TapState; 4]> = const { std::cell::RefCell::new([TapState { down_at: None, up_at: None, dirty: false }; 4]) };
    static SEEN_GEN: Cell<[u32; 4]> = const { Cell::new([0; 4]) };
    static ALT_SEEN_GEN: Cell<usize> = const { Cell::new(0) };
    static ALT_SEEN_DOWN: Cell<bool> = const { Cell::new(false) };
    static ALT_MODE: Cell<AltMode> = const { Cell::new(AltMode::Idle) };
    static TAB_KEY: Cell<TabKey> = const { Cell::new(TabKey::Idle) };
    static CUR_SESSION: Cell<u64> = const { Cell::new(0) };
    static ENDED_SESSION: Cell<u64> = const { Cell::new(0) };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AltMode { Idle, Custom, System }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabKey { Idle, Owned, Passthrough }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AltDo { Pass, Tap, Swallow, Commit, Cancel }

/// 解析双击修饰键：0=ctrl 1=alt 2=shift 3=win
pub fn parse_double(s: &str) -> Option<u8> {
    match s.trim().to_ascii_lowercase().as_str() {
        "double+ctrl" => Some(0),
        "double+alt" => Some(1),
        "double+shift" => Some(2),
        "double+win" => Some(3),
        _ => None,
    }
}
fn mod_of(vk: VIRTUAL_KEY) -> Option<usize> {
    match vk {
        VK_LCONTROL | VK_RCONTROL | VK_CONTROL => Some(0),
        VK_LMENU | VK_RMENU | VK_MENU => Some(1),
        VK_LSHIFT | VK_RSHIFT | VK_SHIFT => Some(2),
        VK_LWIN | VK_RWIN => Some(3),
        _ => None,
    }
}

#[derive(Clone, Copy, Default)]
struct TapState { down_at: Option<u64>, up_at: Option<u64>, dirty: bool }

fn sync_gen(states: &mut [TapState; 4], seen: &mut [u32; 4], gens: [u32; 4]) {
    for i in 0..4 {
        if seen[i] != gens[i] {
            states[i] = TapState::default();
            seen[i] = gens[i];
        }
    }
}

/// 双击修饰键纯状态机：返回触发的修饰键序号（0..4）
fn step_double(states: &mut [TapState; 4], m: Option<usize>, down: bool, held: bool, other_mods: bool, now: u64, mask: u8) -> Option<u8> {
    let Some(m) = m else {
        if down { for s in states.iter_mut() { s.dirty = true; s.up_at = None; } }
        return None;
    };
    if down {
        if held { states[m].dirty = true; states[m].up_at = None; return None; }
        for (i, s) in states.iter_mut().enumerate() {
            if i != m { s.dirty = true; s.up_at = None; }
        }
        states[m].down_at = Some(now);
        states[m].dirty = other_mods;
        if other_mods { states[m].up_at = None; }
        return None;
    }
    let t0 = states[m].down_at.take()?;
    if (mask & (1 << m)) == 0 || states[m].dirty || now.saturating_sub(t0) > TAP_MS {
        states[m].up_at = None;
        return None;
    }
    if states[m].up_at.is_some_and(|prev| now.saturating_sub(prev) <= DOUBLE_MS) {
        states[m] = TapState::default();
        Some(m as u8)
    } else {
        states[m].up_at = Some(now);
        None
    }
}

/// 收到一个按键后：(是否仍算单独按着 Win, 这一下是不是单按 Win 后松开)。
/// held：这个键之前就按着（长按时的重复）；mods：另有 Ctrl、Alt、Shift 或另一个 Win 按着
fn step(solo: bool, win: bool, down: bool, held: bool, mods: bool) -> (bool, bool) {
    match (win, down) {
        (true, true) => (if held { solo } else { !mods }, false),
        (true, false) => (false, solo),
        (false, true) => (false, false),
        (false, false) => (solo, false),
    }
}

fn pair_of(vk: VIRTUAL_KEY) -> Option<VIRTUAL_KEY> {
    match vk {
        VK_LCONTROL => Some(VK_RCONTROL), VK_RCONTROL => Some(VK_LCONTROL),
        VK_LMENU => Some(VK_RMENU), VK_RMENU => Some(VK_LMENU),
        VK_LSHIFT => Some(VK_RSHIFT), VK_RSHIFT => Some(VK_LSHIFT),
        VK_LWIN => Some(VK_RWIN), VK_RWIN => Some(VK_LWIN),
        _ => None,
    }
}

/// 追踪钩子是否亲眼看到本轮物理 Alt 从全松变为按下：
/// - 仅在两侧 Alt 原本全松时收到 Alt Down 才置 true（严格排除长按重复事件误判）；
/// - 最后一个 Alt 松开、或非 Alt 按键发现 Alt 已松开时清为 false。
fn step_alt_seen(seen_down: bool, vk: VIRTUAL_KEY, down: bool, alt_down: bool, other_alt_down: bool) -> bool {
    if vk == VK_LMENU || vk == VK_RMENU {
        if down {
            if !alt_down { true } else { seen_down }
        } else if other_alt_down {
            seen_down
        } else {
            false
        }
    } else if !alt_down {
        false
    } else {
        seen_down
    }
}

fn session_finished(sid: u64, ended_local: u64, cancelled: bool, ended_ui: bool) -> bool {
    sid == 0 || sid == ended_local || cancelled || ended_ui
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TapDecision {
    /// 复用当前活跃会话继续步进（is_new = false）
    Continue(u64),
    /// 新物理 Tab 按下或 Idle 状态，分配新会话（is_new = true）
    StartNew,
    /// 自动重复期间检测到旧会话已由 UI 结束：复位模式但保持 Owned 吞键等待 Tab Up
    SwallowEnded,
}

/// 在进入 alt_step 前，若 Custom 模式对应的会话已结束，复位为 Idle 并清理会话号
fn reset_finished_custom(
    mode: AltMode,
    cur_sid: u64,
    ended_local: u64,
    cancelled: bool,
    ended_ui: bool,
) -> (AltMode, u64, u64) {
    if mode == AltMode::Custom && session_finished(cur_sid, ended_local, cancelled, ended_ui) {
        let next_ended = if cur_sid != 0 { cur_sid } else { ended_local };
        (AltMode::Idle, 0, next_ended)
    } else {
        (mode, cur_sid, ended_local)
    }
}

/// AltDo::Tap 分支决策：两次跨线程终结检查间旧会话结束时，Owned 自动重复不得新建会话
fn resolve_tap_decision(
    prev_mode: AltMode,
    prev_tab: TabKey,
    cur_sid: u64,
    ended_local: u64,
    cancelled: bool,
    ended_ui: bool,
) -> TapDecision {
    if prev_mode == AltMode::Custom {
        if !session_finished(cur_sid, ended_local, cancelled, ended_ui) {
            TapDecision::Continue(cur_sid)
        } else if prev_tab == TabKey::Owned {
            TapDecision::SwallowEnded
        } else {
            TapDecision::StartNew
        }
    } else {
        TapDecision::StartNew
    }
}

fn eq_u16(buf: &[u16], s: &str) -> bool {
    buf.iter().copied().eq(s.encode_utf16())
}

/// 判断前台窗口 UTF-16 类名是否属于 Windows 原生 Alt+Tab / 任务切换界面（零堆分配）
fn is_system_switcher_class_u16(cls: &[u16]) -> bool {
    eq_u16(cls, "XamlExplorerHostIslandWindow")
        || eq_u16(cls, "MultitaskingViewFrame")
        || eq_u16(cls, "TaskSwitcherWnd")
}

struct FgSnap {
    hwnd: HWND,
    buf: [u16; 128],
    len: usize,
}

impl FgSnap {
    fn capture() -> Option<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() { return None; }
        let mut buf = [0u16; 128];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
        Some(Self { hwnd, buf, len })
    }
    fn class_u16(&self) -> &[u16] { &self.buf[..self.len] }
    fn is_system_switcher(&self) -> bool {
        self.len > 0 && is_system_switcher_class_u16(self.class_u16())
    }
}

/// 当前前台窗口是否为 Windows 原生切换器界面
pub fn is_system_switcher_fg() -> bool {
    FgSnap::capture().is_some_and(|s| s.is_system_switcher())
}

/// Alt+Tab 状态机：以单个物理 Tab 周期锁定 Owned/Passthrough 保证 Down/Up 对称，并以 AltMode 锁定整轮全屏退让或自研接管。
fn alt_step(
    mode: AltMode,
    tab: TabKey,
    alt_on: bool,
    switch_open: bool,
    skip_full: bool,
    vk: VIRTUAL_KEY,
    down: bool,
    alt_down: bool,
    other_alt_down: bool,
    ctrl_or_win: bool,
    tab_down_now: bool,
) -> (AltMode, TabKey, AltDo) {
    if vk == VK_TAB {
        if down {
            return match tab {
                TabKey::Owned => {
                    if alt_on && alt_down && !ctrl_or_win && mode == AltMode::Custom {
                        (AltMode::Custom, TabKey::Owned, AltDo::Tap)
                    } else {
                        (mode, TabKey::Owned, AltDo::Swallow)
                    }
                }
                TabKey::Passthrough => (mode, TabKey::Passthrough, AltDo::Pass),
                TabKey::Idle => {
                    if tab_down_now || !alt_on || !alt_down || mode == AltMode::System {
                        (mode, TabKey::Passthrough, AltDo::Pass)
                    } else if ctrl_or_win {
                        // Alt+Ctrl+Tab / Alt+Win+Tab 整轮交由系统切换器，同时取消已开启的 Custom 会话
                        (AltMode::System, TabKey::Passthrough, AltDo::Pass)
                    } else if !switch_open && skip_full {
                        (AltMode::System, TabKey::Passthrough, AltDo::Pass)
                    } else {
                        (AltMode::Custom, TabKey::Owned, AltDo::Tap)
                    }
                }
            };
        }
        let next_mode = if !alt_down {
            AltMode::Idle
        } else if alt_on && tab == TabKey::Idle && matches!(mode, AltMode::Idle | AltMode::Custom) {
            // 按住 Alt 期间收到未在本钩子见过 Down 的孤立 Tab Up，说明首次 Tab 被高权限/系统拦截，整轮交还系统
            AltMode::System
        } else {
            mode
        };
        return if tab == TabKey::Owned {
            (next_mode, TabKey::Idle, AltDo::Swallow)
        } else {
            (next_mode, TabKey::Idle, AltDo::Pass)
        };
    }
    if vk == VK_LMENU || vk == VK_RMENU {
        if !down {
            if other_alt_down {
                return (mode, tab, AltDo::Pass);
            }
            if mode == AltMode::Custom || (mode == AltMode::Idle && alt_on && switch_open) {
                return (AltMode::Idle, tab, AltDo::Commit);
            }
            return (AltMode::Idle, tab, AltDo::Pass);
        }
        // 新物理 Alt 从全松变为按下时同步复位遗留模式（System/Custom），同时保留 Tab 归属确保 Down/Up 对称
        let next_mode = if !alt_down { AltMode::Idle } else { mode };
        return (next_mode, tab, AltDo::Pass);
    }
    if vk == VK_ESCAPE && down && alt_on && alt_down && (mode == AltMode::Custom || (mode == AltMode::Idle && switch_open)) {
        return (AltMode::Idle, tab, AltDo::Cancel);
    }
    if !alt_down {
        let next_tab = if tab_down_now { tab } else { TabKey::Idle };
        return (AltMode::Idle, next_tab, AltDo::Pass);
    }
    (mode, tab, AltDo::Pass)
}

fn looks_fullscreen(
    d3d_fs: bool,
    is_shell: bool,
    visible: bool,
    iconic: bool,
    zoomed: bool,
    has_caption: bool,
    r: RECT,
    mon: RECT,
) -> bool {
    if d3d_fs { return true; }
    if is_shell || !visible || iconic { return false; }
    let covers = r.left <= mon.left && r.top <= mon.top && r.right >= mon.right && r.bottom >= mon.bottom;
    covers && (!zoomed || !has_caption)
}

fn is_fg_fullscreen_for(snap: Option<&FgSnap>) -> bool {
    if matches!(unsafe { SHQueryUserNotificationState() }, Ok(QUNS_RUNNING_D3D_FULL_SCREEN)) {
        return true;
    }
    let Some(s) = snap else { return false };
    let fg = s.hwnd;
    let mut fg_pid = 0u32;
    unsafe { GetWindowThreadProcessId(fg, Some(&mut fg_pid)); }
    let target = TARGET.load(SeqCst);
    let own_pid = if target != 0 {
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(HWND(target as _), Some(&mut p)); }
        p
    } else {
        std::process::id()
    };
    if own_pid != 0 && fg_pid == own_pid { return false; }
    let cls = String::from_utf16_lossy(s.class_u16());
    let is_shell = crate::view::is_shell(&cls);
    let (visible, iconic, zoomed, has_caption) = unsafe {
        (
            IsWindowVisible(fg).as_bool(),
            IsIconic(fg).as_bool(),
            IsZoomed(fg).as_bool(),
            (GetWindowLongW(fg, GWL_STYLE) as u32 & WS_CAPTION.0) != 0,
        )
    };
    let mut r = RECT::default();
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetWindowRect(fg, &mut r).is_err() } { return false; }
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        return false;
    }
    looks_fullscreen(false, is_shell, visible, iconic, zoomed, has_caption, r, mi.rcMonitor)
}

/// 代际切换时复位模式，同时根据系统当前 Tab 按下状态保留 Owned 或建立 Passthrough，防止吞掉释放事件
fn alt_sync_gen(tab: TabKey, tab_down_now: bool) -> (AltMode, TabKey) {
    let next_tab = if !tab_down_now {
        TabKey::Idle
    } else if tab == TabKey::Owned {
        TabKey::Owned
    } else {
        TabKey::Passthrough
    };
    (AltMode::Idle, next_tab)
}

fn next_session_id() -> u64 {
    NEXT_SESSION.fetch_add(1, SeqCst)
}

fn record_cancel(sid: u64) {
    if sid == 0 { return; }
    let mut buf = RECENT_CANCELS.lock().unwrap();
    let idx = CANCEL_POS.fetch_add(1, SeqCst) % buf.len();
    buf[idx] = sid;
}

fn push_alttab_ev(ev: AltTabEv) -> bool {
    let t = TARGET.load(SeqCst);
    if t == 0 { return false; }
    let mut q = ALT_QUEUE.lock().unwrap();
    if !q.push(ev) { return false; }
    PENDING_STEP_AT.store(q.pending_step_at(), SeqCst);
    let ok = unsafe { PostMessageW(Some(HWND(t as _)), crate::WM_ALTTAB, WPARAM(HELPER.load(SeqCst) as usize), LPARAM(0)).is_ok() };
    if !ok {
        q.rollback_back(ev);
        PENDING_STEP_AT.store(q.pending_step_at(), SeqCst);
    }
    ok
}

/// 当前是否仍有任一侧 Alt 键处于按下状态
pub fn alt_still_down() -> bool {
    unsafe { GetAsyncKeyState(VK_LMENU.0 as i32) < 0 || GetAsyncKeyState(VK_RMENU.0 as i32) < 0 }
}

/// 指定会话 ID 是否曾被记录为 Alt+Esc 取消
pub fn is_session_cancelled(sid: u64) -> bool {
    if sid == 0 { return false; }
    RECENT_CANCELS.lock().unwrap().contains(&sid)
}

/// 通知钩子线程指定切换会话已在 UI 侧结束（鼠标点选、回车提交、失焦/Esc 取消等），
/// 使钩子在不松开 Alt 继续按 Tab 时可立即开启新会话，且松开 Alt 时不再多发陈旧 Up。
pub fn mark_session_ended(sid: u64) {
    if sid == 0 { return; }
    let mut buf = RECENT_ENDED.lock().unwrap();
    let idx = ENDED_POS.fetch_add(1, SeqCst) % buf.len();
    buf[idx] = sid;
}

/// 指定会话 ID 是否已由 UI 侧标记为结束
pub fn is_session_ended(sid: u64) -> bool {
    if sid == 0 { return false; }
    RECENT_ENDED.lock().unwrap().contains(&sid)
}
unsafe extern "system" fn hook(n: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if n == HC_ACTION as i32 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if k.dwExtraInfo != MARK {
            let vk = VIRTUAL_KEY(k.vkCode as u16);
            // 钩子先于系统更新按键状态，所以这里读到的是按下之前的
            let on = |v: VIRTUAL_KEY| GetAsyncKeyState(v.0 as i32) < 0;
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let held = down && on(vk);
            // 普通按键在没有 Alt 会话时不必查询其他按键状态。遗留的 Tab 仍成对处理。
            let alt_on = ALTTAB_ON.load(SeqCst) && (
                matches!(vk, VK_TAB | VK_ESCAPE | VK_LMENU | VK_RMENU)
                    || ALT_SEEN_DOWN.get() || ALT_MODE.get() != AltMode::Idle || TAB_KEY.get() != TabKey::Idle
            );
            let gen = ALT_GEN.load(SeqCst);
            let mut tab_down_now = false;
            let mut alt_down = false;
            let mut other_alt_down = false;
            let mut alt_seen_down = false;
            if alt_on || TAB_KEY.get() != TabKey::Idle || ALT_SEEN_GEN.get() != gen {
                tab_down_now = on(VK_TAB);
                if ALT_SEEN_GEN.get() != gen {
                    ALT_SEEN_GEN.set(gen);
                    let (nm, nt) = alt_sync_gen(TAB_KEY.get(), tab_down_now);
                    ALT_MODE.set(nm);
                    TAB_KEY.set(nt);
                    CUR_SESSION.set(0);
                    ALT_SEEN_DOWN.set(false);
                }
                if alt_on || TAB_KEY.get() != TabKey::Idle {
                    alt_down = on(VK_LMENU) || on(VK_RMENU);
                    other_alt_down = if vk == VK_LMENU { on(VK_RMENU) } else if vk == VK_RMENU { on(VK_LMENU) } else { false };
                    alt_seen_down = step_alt_seen(ALT_SEEN_DOWN.get(), vk, down, alt_down, other_alt_down);
                    ALT_SEEN_DOWN.set(alt_seen_down);
                }
            }
            let ui = DOUBLE_UI.load(SeqCst);
            let mask = (0..4).fold(0u8, |m, i| if DOUBLE_IDS[i].load(SeqCst) != 0 { m | (1 << i) } else { m });
            if mask != 0 && ui != 0 {
                let m = mod_of(vk);
                let other_down = pair_of(vk).is_some_and(on);
                let other_mods = down && !held && m.is_some_and(|cur| {
                    other_down || [(0, VK_CONTROL), (1, VK_MENU), (2, VK_SHIFT), (3, VK_LWIN), (3, VK_RWIN)]
                        .into_iter()
                        .any(|(idx, kv)| idx != cur && on(kv))
                });
                let gens = [DOUBLE_GEN[0].load(SeqCst), DOUBLE_GEN[1].load(SeqCst), DOUBLE_GEN[2].load(SeqCst), DOUBLE_GEN[3].load(SeqCst)];
                let hit = TAPS.with(|s| {
                    let mut st = s.borrow_mut();
                    let mut seen = SEEN_GEN.get();
                    sync_gen(&mut st, &mut seen, gens);
                    SEEN_GEN.set(seen);
                    step_double(&mut st, m, down, held, other_mods, GetTickCount64(), mask)
                });
                if let Some(idx) = hit {
                    let i = idx as usize;
                    let (id, via_hk) = (DOUBLE_IDS[i].load(SeqCst), DOUBLE_VIA_HK[i].load(SeqCst));
                    if via_hk && !other_down {
                        let ext = (k.flags.0 & LLKHF_EXTENDED.0) != 0;
                        // Win 键必须先发未分配键再松开 Win，避免系统弹出开始菜单并重置 SOLO
                        let ok = if idx == 3 {
                            let ok = tap_before_up(vk, ext, double_vk(idx));
                            if ok { SOLO.set(false); }
                            ok
                        } else {
                            tap_after_up(vk, ext, double_vk(idx))
                        };
                        if ok { return LRESULT(1); }
                    }
                    if id != 0 { let _ = PostMessageW(Some(HWND(ui as _)), WM_HOTKEY, WPARAM(id), LPARAM(0)); }
                }
            }
            if WIN_SOLO.load(SeqCst) {
                let win = vk == VK_LWIN || vk == VK_RWIN;
                let press = win && down;
                let other = if vk == VK_LWIN { VK_RWIN } else { VK_LWIN };
                let (solo, tap) = step(SOLO.get(), win, down, held, press && [VK_CONTROL, VK_MENU, VK_SHIFT, other].into_iter().any(on));
                SOLO.set(solo);
                // 没能补发时放行原来的松开，绝不让 Win 键卡在按下状态
                if tap && release(vk) { return LRESULT(1); }
            }
            if k.flags.0 & LLKHF_INJECTED.0 == 0 {
                reset_owned_v_on_win_edge(vk, down, held);
            }
            if k.flags.0 & LLKHF_INJECTED.0 == 0 && win_v_key(vk, down, held, on) {
                return LRESULT(1);
            }
            if k.flags.0 & LLKHF_INJECTED.0 == 0 && clip_open_key(vk, down, held, on) {
                return LRESULT(1);
            }
            if k.flags.0 & LLKHF_INJECTED.0 == 0 && number_slot(k.vkCode).is_some_and(|slot| dock_key(slot, down, held, on)) {
                return LRESULT(1);
            }
            if alt_on || TAB_KEY.get() != TabKey::Idle {
                // 新一轮物理 Alt 从松开变为按下时同步复位遗留模式并清理残留周期，避免丢 Alt Up 后跨轮串号或误退让
                if (vk == VK_LMENU || vk == VK_RMENU) && down && !alt_down {
                    ALT_MODE.set(AltMode::Idle);
                    let old = CUR_SESSION.replace(0);
                    if old != 0 {
                        ENDED_SESSION.set(old);
                    }
                }
                let ctrl_or_win = vk == VK_TAB && down && [VK_LCONTROL, VK_RCONTROL, VK_LWIN, VK_RWIN].into_iter().any(on);
                let cur_local = CUR_SESSION.get();
                let (rm, rc, re) = reset_finished_custom(
                    ALT_MODE.get(),
                    cur_local,
                    ENDED_SESSION.get(),
                    is_session_cancelled(cur_local),
                    is_session_ended(cur_local),
                );
                ALT_MODE.set(rm);
                CUR_SESSION.set(rc);
                ENDED_SESSION.set(re);
                let prev_tab = TAB_KEY.get();
                // 主界面卡死时仅在物理 Tab 尚未被 Owned 的边界交还给系统，维持 Down/Up 对称
                let fresh_alt_tab = alt_on && vk == VK_TAB && down && alt_down && !ctrl_or_win && prev_tab == TabKey::Idle;
                let ui_hung = fresh_alt_tab && is_ui_hung_now();
                if ui_hung {
                    cancel_pending_queue();
                    let old = CUR_SESSION.replace(0);
                    if old != 0 {
                        ENDED_SESSION.set(old);
                        record_cancel(old);
                    }
                    ALT_MODE.set(AltMode::Idle);
                }
                let prev_mode = ALT_MODE.get();
                let fg_snap = if fresh_alt_tab && alt_seen_down && !ui_hung { FgSnap::capture() } else { None };
                let sys_switcher_fg = fg_snap.as_ref().is_some_and(FgSnap::is_system_switcher);
                // 助手不参与普通窗口的切换。面板取得前台后，原来的助手会话继续到 Alt 松开。
                let helper_pass = fresh_alt_tab && prev_mode == AltMode::Idle && HELPER.load(SeqCst)
                    && (k.flags.0 & LLKHF_INJECTED.0 != 0 || !fg_snap.as_ref().is_some_and(|s| crate::admin::elevated_window(s.hwnd)));
                let yield_system = fresh_alt_tab
                    && (!alt_seen_down
                        || helper_pass
                        || ui_hung
                        || sys_switcher_fg
                        || (SKIP_FULL.load(SeqCst) && prev_mode == AltMode::Idle && is_fg_fullscreen_for(fg_snap.as_ref())));
                let (nm, nt, act) = alt_step(
                    prev_mode,
                    prev_tab,
                    alt_on,
                    false,
                    yield_system,
                    vk,
                    down,
                    alt_down,
                    other_alt_down,
                    ctrl_or_win,
                    tab_down_now,
                );
                ALT_MODE.set(nm);
                TAB_KEY.set(nt);
                if nm == AltMode::System {
                    ALT_SEEN_DOWN.set(false);
                }
                match act {
                    AltDo::Pass => {
                        if prev_mode == AltMode::Custom && nm != AltMode::Custom {
                            let sid = CUR_SESSION.replace(0);
                            if sid != 0 {
                                ENDED_SESSION.set(sid);
                                if nm == AltMode::System {
                                    record_cancel(sid);
                                    if !is_ui_hung_now() {
                                        let _ = push_alttab_ev(AltTabEv::Cancel(sid));
                                    }
                                }
                            }
                        }
                    }
                    AltDo::Tap => {
                        let cl = CUR_SESSION.get();
                        let (sid, is_new) = match resolve_tap_decision(
                            prev_mode,
                            prev_tab,
                            cl,
                            ENDED_SESSION.get(),
                            is_session_cancelled(cl),
                            is_session_ended(cl),
                        ) {
                            TapDecision::Continue(s) => (s, false),
                            TapDecision::StartNew => {
                                if prev_mode == AltMode::Custom && cl != 0 {
                                    ENDED_SESSION.set(cl);
                                }
                                (next_session_id(), true)
                            }
                            TapDecision::SwallowEnded => {
                                ALT_MODE.set(AltMode::Idle);
                                CUR_SESSION.set(0);
                                if cl != 0 { ENDED_SESSION.set(cl); }
                                TAB_KEY.set(TabKey::Owned);
                                return LRESULT(1);
                            }
                        };
                        let shift = on(VK_LSHIFT) || on(VK_RSHIFT);
                        let delta = if shift { -1 } else { 1 };
                        let now = GetTickCount64().max(1);
                        if alt_tap() && push_alttab_ev(AltTabEv::Step { delta, sid, is_new, at: now }) {
                            CUR_SESSION.set(sid);
                            return LRESULT(1);
                        }
                        // 投递失败：首次按下回退 Passthrough 放行物理 Tab；已接管重复按键保持 Owned 维持 Down/Up 对称
                        if prev_tab == TabKey::Idle {
                            ALT_MODE.set(prev_mode);
                            TAB_KEY.set(TabKey::Passthrough);
                        } else {
                            ALT_MODE.set(prev_mode);
                            TAB_KEY.set(TabKey::Owned);
                            return LRESULT(1);
                        }
                    }
                    AltDo::Swallow => return LRESULT(1),
                    AltDo::Cancel => {
                        let sid = CUR_SESSION.replace(0);
                        if sid == 0 {
                            return CallNextHookEx(None, n, wp, lp);
                        }
                        ENDED_SESSION.set(sid);
                        record_cancel(sid);
                        if is_ui_hung_now() {
                            return CallNextHookEx(None, n, wp, lp);
                        }
                        let _ = push_alttab_ev(AltTabEv::Cancel(sid));
                        return LRESULT(1);
                    }
                    // 绝不吞掉 Alt 松开，以免修饰键卡住
                    AltDo::Commit => {
                        let sid = CUR_SESSION.replace(0);
                        if !session_finished(sid, ENDED_SESSION.get(), is_session_cancelled(sid), is_session_ended(sid)) {
                            ENDED_SESSION.set(sid);
                            if is_ui_hung_now() {
                                record_cancel(sid);
                            } else {
                                let _ = push_alttab_ev(AltTabEv::Up(sid));
                            }
                        }
                    }
                }
            }
        }
    }
    CallNextHookEx(None, n, wp, lp)
}

/// 先补发修饰键松开，再发送带记号的未分配虚拟键以触发真实 WM_HOTKEY
fn tap_after_up(mod_vk: VIRTUAL_KEY, ext: bool, vk: VIRTUAL_KEY) -> bool {
    let mk = |k, f| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, dwFlags: f, dwExtraInfo: MARK, ..Default::default() } } };
    let up = KEYEVENTF_KEYUP | if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
    let v = [mk(mod_vk, up), mk(vk, KEYBD_EVENT_FLAGS(0)), mk(vk, KEYEVENTF_KEYUP)];
    unsafe { SendInput(&v, size_of::<INPUT>() as i32) == v.len() as u32 }
}

/// Win 双击专用：在 Win 松开之前先发送虚拟键，避免触发开始菜单
fn tap_before_up(mod_vk: VIRTUAL_KEY, ext: bool, vk: VIRTUAL_KEY) -> bool {
    let mk = |k, f| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, dwFlags: f, dwExtraInfo: MARK, ..Default::default() } } };
    let up = KEYEVENTF_KEYUP | if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
    let v = [mk(vk, KEYBD_EVENT_FLAGS(0)), mk(vk, KEYEVENTF_KEYUP), mk(mod_vk, up)];
    unsafe { SendInput(&v, size_of::<INPUT>() as i32) == v.len() as u32 }
}

// 注册的热键可能被系统直接消费，开始菜单看不到它。先用未注册的
// 掩码键打断单按，再松开 Win，最后才触发面板热键，避免焦点切换时漏出 Win。
const MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xFF);
fn solo_keys(win: VIRTUAL_KEY) -> [(VIRTUAL_KEY, KEYBD_EVENT_FLAGS); 5] {
    let down = KEYBD_EVENT_FLAGS(0);
    let up = KEYEVENTF_KEYUP;
    [(MASK, down), (MASK, up), (win, up | KEYEVENTF_EXTENDEDKEY), (TAP, down), (TAP, up)]
}
fn release(win: VIRTUAL_KEY) -> bool {
    let v = solo_keys(win).map(|(k, f)| INPUT { r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, dwFlags: f, dwExtraInfo: MARK, ..Default::default() } } });
    unsafe { SendInput(&v, size_of::<INPUT>() as i32) == v.len() as u32 }
}

/// 注入带记号的 ALT_TAP 按下与松开，保留当前的 Alt/Shift 状态触发全局热键
fn alt_tap() -> bool {
    let mk = |f| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: ALT_TAP, dwFlags: f, dwExtraInfo: MARK, ..Default::default() } } };
    let v = [mk(KEYBD_EVENT_FLAGS(0)), mk(KEYEVENTF_KEYUP)];
    unsafe { SendInput(&v, size_of::<INPUT>() as i32) == v.len() as u32 }
}

fn sync_hook(quiet: bool) {
    let want = WIN_SOLO.load(SeqCst) || NUMBERS.load(SeqCst) != 0 || WIN_V.load(SeqCst) || DOUBLE_IDS.iter().any(|id| id.load(SeqCst) != 0) || ALTTAB_ON.load(SeqCst);
    let id = THREAD.load(SeqCst);
    if want == (id != 0) { return; }
    if !want {
        THREAD.store(0, SeqCst);
        unsafe { let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)); }
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        SOLO.set(false);
        ALT_SEEN_GEN.set(ALT_GEN.load(SeqCst));
        ALT_MODE.set(AltMode::Idle);
        TAB_KEY.set(if GetAsyncKeyState(VK_TAB.0 as i32) < 0 { TabKey::Passthrough } else { TabKey::Idle });
        CUR_SESSION.set(0);
        ENDED_SESSION.set(0);
        let h = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) {
            Ok(h) => h,
            Err(e) => { if !quiet { crate::config::log(&format!("无法接管键盘快捷键: {e}")); } let _ = tx.send(0); return; }
        };
        let mut m = MSG::default();
        // 先建好消息队列，再告诉外面可以发 WM_QUIT 了
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        let _ = tx.send(GetCurrentThreadId());
        while GetMessageW(&mut m, None, 0, 0).0 > 0 {}
        SOLO.set(false);
        ALT_SEEN_GEN.set(ALT_GEN.load(SeqCst));
        ALT_MODE.set(AltMode::Idle);
        TAB_KEY.set(TabKey::Idle);
        CUR_SESSION.set(0);
        ENDED_SESSION.set(0);
        let _ = UnhookWindowsHookEx(h);
        OWNED_V.set(false);
        OWNED_CLIP_KEYS.set(0);
    });
    THREAD.store(rx.recv().unwrap_or(0), SeqCst);
}
/// 开关单按 Win 监听（管理员助手复用）。
pub fn set(on: bool, quiet: bool) {
    WIN_SOLO.store(on, SeqCst);
    sync_hook(quiet);
}
/// 配置单按 Win 与双击修饰键监听（主程序使用）；sig 用于识别原位改绑 target/args
pub fn configure(win: bool, ui: isize, doubles: &[(u8, usize, bool, u64)], numbers: u32, quiet: bool) {
    WIN_SOLO.store(win, SeqCst);
    NUMBERS.store(numbers, SeqCst);
    DOUBLE_UI.store(ui, SeqCst);
    let mut ids = [0usize; 4];
    let mut sigs = [0u64; 4];
    let mut via = [false; 4];
    for &(m, id, via_hk, sig) in doubles { if (m as usize) < 4 { ids[m as usize] = id; via[m as usize] = via_hk; sigs[m as usize] = sig; } }
    for i in 0..4 {
        let old_id = DOUBLE_IDS[i].swap(ids[i], SeqCst);
        let old_via = DOUBLE_VIA_HK[i].swap(via[i], SeqCst);
        let old_sig = DOUBLE_SIG[i].swap(sigs[i], SeqCst);
        if old_id != ids[i] || old_via != via[i] || old_sig != sigs[i] { DOUBLE_GEN[i].fetch_add(1, SeqCst); }
    }
    sync_hook(quiet);
}

/// 当前 Win+V 全局钩子是否真的安装并运行中
pub fn is_win_v_active() -> bool {
    WIN_V.load(SeqCst) && THREAD.load(SeqCst) != 0
}

/// 开关 Win+V 打开灵动岛剪贴板监听；返回钩子线程是否成功处于目标激活状态
pub fn set_win_v(on: bool, quiet: bool) -> bool {
    let prev = WIN_V.swap(on, SeqCst);
    if !on {
        WINV_OPEN.store(false, SeqCst);
        cancel_winv_opening();
        clear_winv_snapshot();
        clear_winv_captures();
    }
    if prev != on || (on && THREAD.load(SeqCst) == 0) {
        sync_hook(quiet);
    }
    if on && THREAD.load(SeqCst) == 0 {
        WIN_V.store(false, SeqCst);
        return false;
    }
    true
}

/// 显式取消正在排队等待 UI 处理的 Win+V 展开窗口并作废已排队的 WM_WINV(OPEN) 请求
pub fn cancel_winv_opening() {
    clear_winv_open_reqs();
}

/// 标记灵动岛剪贴板是否正由 Win+V 展开；仅在建立会话时清除 opening 窗口，避免无关刷新误清排队按键
pub fn set_winv_open(on: bool) {
    if on {
        WINV_OPENING_UNTIL.store(0, SeqCst);
        WINV_OPEN.store(true, SeqCst);
    } else {
        WINV_OPEN.store(false, SeqCst);
    }
}

/// 开关 Alt+Tab 窗口切换监听
pub fn set_alt_tab(on: bool, quiet: bool) {
    clear_alttab_queue();
    if on && !HELPER.load(SeqCst) { ui_heartbeat(); }
    let prev = ALTTAB_ON.swap(on, SeqCst);
    if prev != on {
        ALT_GEN.fetch_add(1, SeqCst);
    }
    sync_hook(quiet);
}

pub fn set_alt_tab_skip_full(on: bool) { SKIP_FULL.store(on, SeqCst); }
pub fn set_target(ctl: HWND) { TARGET.store(ctl.0 as isize, SeqCst); }

pub fn helper_target(main: HWND) {
    HELPER.store(true, SeqCst);
    set_target(main);
}

pub fn helper_switch(on: bool, skip_full: bool) {
    set_alt_tab_skip_full(skip_full);
    if ALTTAB_ON.load(SeqCst) != on { set_alt_tab(on, true); }
}

// 进程间只约定六种操作。主程序自己分配会话编号，和普通快切共用去重及取消逻辑。
fn switch_code(ev: AltTabEv) -> usize {
    match ev {
        AltTabEv::Step { delta, is_new, .. } => 1 + usize::from(delta < 0) + 2 * usize::from(!is_new),
        AltTabEv::Up(_) => 5,
        AltTabEv::Cancel(_) => 6,
    }
}

pub fn take_helper_switch() -> usize {
    let Some(ev) = pop_alttab_event() else { return 0 };
    finish_alttab_event();
    switch_code(ev)
}

fn helper_event(active: &mut u64, code: usize) -> Option<AltTabEv> {
    match code {
        1..=4 => {
            if code > 2 && *active == 0 { return None; }
            let is_new = code <= 2 || is_session_ended(*active);
            if is_new { *active = next_session_id(); }
            Some(AltTabEv::Step { sid: *active, is_new, delta: if code % 2 == 1 { 1 } else { -1 }, at: now_ms() })
        }
        5 | 6 if *active != 0 => {
            let sid = std::mem::take(active);
            Some(if code == 5 { AltTabEv::Up(sid) } else { AltTabEv::Cancel(sid) })
        }
        _ => None,
    }
}

pub fn receive_helper_switch() -> Option<AltTabEv> {
    thread_local! { static ACTIVE: Cell<u64> = const { Cell::new(0) }; }
    if !ALTTAB_ON.load(SeqCst) { ACTIVE.set(0); return None; }
    let mut active = ACTIVE.get();
    let ev = helper_event(&mut active, crate::admin::take_switch());
    ACTIVE.set(active);
    ev
}

/// 退出前关闭所有监听并结束钩子线程
pub fn stop() {
    clear_alttab_queue();
    NUMBERS.store(0, SeqCst);
    WIN_V.store(false, SeqCst);
    WINV_OPEN.store(false, SeqCst);
    cancel_winv_opening();
    clear_winv_snapshot();
    clear_winv_captures();
    WIN_SOLO.store(false, SeqCst);
    for i in 0..4 {
        DOUBLE_IDS[i].store(0, SeqCst);
        DOUBLE_VIA_HK[i].store(false, SeqCst);
        DOUBLE_SIG[i].store(0, SeqCst);
        DOUBLE_GEN[i].fetch_add(1, SeqCst);
    }
    ALTTAB_ON.store(false, SeqCst);
    ALT_GEN.fetch_add(1, SeqCst);
    sync_hook(true);
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 依次送入 (是不是 Win, 按下, 已按着, 有修饰键)，数出触发了几次
    fn taps(v: &[(bool, bool, bool, bool)]) -> usize {
        let mut s = false;
        v.iter().filter(|e| { let (n, t) = step(s, e.0, e.1, e.2, e.3); s = n; t }).count()
    }
    const DOWN: (bool, bool, bool, bool) = (true, true, false, false);
    const UP: (bool, bool, bool, bool) = (true, false, false, false);
    const KEY: (bool, bool, bool, bool) = (false, true, false, false);
    const KEY_UP: (bool, bool, bool, bool) = (false, false, false, false);

    #[test]
    fn dock_shortcuts_use_number_row_and_only_existing_slots() {
        assert_eq!((number_slot(0x31), number_slot(0x39), number_slot(0x30)), (Some(0), Some(8), Some(9)));
        assert_eq!(number_slot(VK_NUMPAD1.0 as u32), None);
        let slots = [(RECT { left: -100, top: 0, right: 0, bottom: 99 }, 3)];
        assert!(has_slot(2, POINT { x: -5, y: 9 }, &slots));
        assert!(!has_slot(3, POINT { x: -5, y: 9 }, &slots));
        assert!(!has_slot(0, POINT { x: 0, y: 9 }, &slots));
        OWNED_DIGITS.set(2);
        assert!(dock_key(1, true, false, |_| false));
        assert!(dock_key(1, false, false, |_| false));
        assert!(!dock_key(1, false, false, |_| false));
    }

    #[test]
    fn win_v_and_clip_keys_keep_down_up_symmetry() {
        assert_eq!(clip_key_bit(VIRTUAL_KEY(0x31)), Some((1 << 0, ClipKeyAction::Pick(0))));
        assert_eq!(clip_key_bit(VIRTUAL_KEY(0x36)), Some((1 << 5, ClipKeyAction::Pick(5))));
        assert_eq!(clip_key_bit(VIRTUAL_KEY(0x37)), None);
        assert_eq!(clip_key_bit(VK_LEFT), Some((1 << 6, ClipKeyAction::Page(false))));
        assert_eq!(clip_key_bit(VK_RIGHT), Some((1 << 8, ClipKeyAction::Page(true))));
        // Owned V 维持按下/松开对称
        OWNED_V.set(true);
        assert!(win_v_key(VK_V, true, true, |_| false));
        assert!(win_v_key(VK_V, false, false, |_| false));
        assert!(!win_v_key(VK_V, false, false, |_| false));
        // 先松 Win、后松 V：Win Up 不提前清除 OWNED_V，后续 V 自动重复与 V Up 仍被对称吞掉
        reset_owned_v_on_win_edge(VK_LWIN, true, false);
        assert!(!OWNED_V.get());
        OWNED_V.set(true);
        reset_owned_v_on_win_edge(VK_LWIN, false, false);
        assert!(OWNED_V.get());
        assert!(win_v_key(VK_V, true, true, |_| false));
        assert!(win_v_key(VK_V, false, false, |_| false));
        assert!(!OWNED_V.get());
        // 若锁屏等导致 V Up 丢失，下一轮物理 Win Down 兜底清理 OWNED_V（长按重复的 Win Down 不清）
        OWNED_V.set(true);
        reset_owned_v_on_win_edge(VK_LWIN, true, true);
        assert!(OWNED_V.get());
        reset_owned_v_on_win_edge(VK_LWIN, true, false);
        assert!(!OWNED_V.get());
        // 多键交叠（Right + Left 同时按下、交错松开）各自按位维持 Down/Up 对称，即使 WINV_OPEN 已关
        WINV_OPEN.store(false, SeqCst);
        OWNED_CLIP_KEYS.set((1 << 6) | (1 << 8));
        assert!(clip_open_key(VK_RIGHT, true, true, |_| false));
        assert!(clip_open_key(VK_LEFT, false, false, |_| false));
        assert!(!clip_open_key(VK_LEFT, false, false, |_| false));
        assert!(clip_open_key(VK_RIGHT, false, false, |_| false));
        assert!(!clip_open_key(VK_RIGHT, false, false, |_| false));
        assert_eq!(OWNED_CLIP_KEYS.get(), 0);
        // 有 Ctrl/Shift/Alt 修饰键时不拦截 1..6；按住 Win 时方向键放行给系统窗口贴靠
        WINV_OPEN.store(true, SeqCst);
        assert!(!clip_open_key(VIRTUAL_KEY(0x31), true, false, |k| k == VK_LCONTROL));
        assert!(!clip_open_key(VIRTUAL_KEY(0x31), true, false, |k| k == VK_LSHIFT));
        assert!(!clip_open_key(VK_LEFT, true, false, |k| k == VK_LWIN));
        assert!(!clip_open_key(VK_RIGHT, true, false, |k| k == VK_RWIN));
        WINV_OPEN.store(false, SeqCst);
    }

    #[test]
    fn only_a_lone_win_counts() {
        assert_eq!(taps(&[DOWN, UP, DOWN, UP]), 2);
        // 长按时系统会重复发送按下
        assert_eq!(taps(&[DOWN, (true, true, true, false), UP]), 1);
        assert_eq!(taps(&[DOWN, KEY, KEY_UP, UP]), 0);
        assert_eq!(taps(&[DOWN, KEY, KEY_UP, (true, true, true, false), UP]), 0);
        assert_eq!(taps(&[(true, true, false, true), UP]), 0);
        // 别的键先按着，之后才松开
        assert_eq!(taps(&[KEY, DOWN, KEY_UP, UP]), 1);
        // Win+L 锁屏后收不到松开，回来再按仍然有效
        assert_eq!(taps(&[DOWN, KEY, DOWN, UP]), 1);
    }
    #[test]
    fn double_tap_rules() {
        assert_eq!((parse_double("double+ctrl"), parse_double("DOUBLE+SHIFT"), parse_double("ctrl+a")), (Some(0), Some(2), None));
        let run = |seq: &[(Option<usize>, bool, bool, u64)], mask: u8| -> Vec<u8> {
            let mut st = [TapState::default(); 4];
            seq.iter().filter_map(|&(m, d, h, t)| step_double(&mut st, m, d, h, false, t, mask)).collect()
        };
        // 组合键中的 Ctrl 短按（如 Shift↓ → Ctrl↓ → Ctrl↑ → Shift↑ → Ctrl↓ → Ctrl↑）不触发双击
        {
            let mut st = [TapState::default(); 4];
            assert!(step_double(&mut st, Some(2), true, false, false, 0, 1).is_none());
            assert!(step_double(&mut st, Some(0), true, false, true, 10, 1).is_none());
            assert!(step_double(&mut st, Some(0), false, false, false, 40, 1).is_none());
            assert!(step_double(&mut st, Some(2), false, false, false, 50, 1).is_none());
            assert!(step_double(&mut st, Some(0), true, false, false, 100, 1).is_none());
            assert!(step_double(&mut st, Some(0), false, false, false, 140, 1).is_none());
        }
        // 槽位重配代次变化只清除对应槽位的双击候选，不影响其他槽位
        {
            let mut st = [TapState::default(); 4];
            let mut seen = [0u32; 4];
            assert!(step_double(&mut st, Some(0), true, false, false, 0, 3).is_none());
            assert!(step_double(&mut st, Some(0), false, false, false, 50, 3).is_none());
            assert!(step_double(&mut st, Some(1), true, false, false, 60, 3).is_none());
            assert!(step_double(&mut st, Some(1), false, false, false, 90, 3).is_none());
            sync_gen(&mut st, &mut seen, [1, 0, 0, 0]);
            assert!(st[0].up_at.is_none() && st[1].up_at == Some(90) && seen == [1, 0, 0, 0]);
        }
        assert_eq!([0, 1, 2, 3].map(double_mod), [HOT_KEY_MODIFIERS(0), HOT_KEY_MODIFIERS(0), HOT_KEY_MODIFIERS(0), MOD_WIN]);
        // 正常双击 Ctrl
        assert_eq!(run(&[(Some(0), true, false, 100), (Some(0), false, false, 150), (Some(0), true, false, 260), (Some(0), false, false, 310)], 1), [0]);
        // 间隔过久 / 长按 / 中间按了别的键 / 自动重复 / 未启用
        assert!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 50), (Some(0), true, false, 500), (Some(0), false, false, 550)], 1).is_empty());
        assert!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 400), (Some(0), true, false, 450), (Some(0), false, false, 500)], 1).is_empty());
        assert!(run(&[(Some(0), true, false, 0), (None, true, false, 20), (Some(0), false, false, 40), (Some(0), true, false, 100), (Some(0), false, false, 150)], 1).is_empty());
        assert!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 50), (None, true, false, 100), (Some(0), true, false, 150), (Some(0), false, false, 200)], 1).is_empty());
        assert!(run(&[(Some(0), true, false, 0), (Some(0), true, true, 30), (Some(0), false, false, 50), (Some(0), true, false, 120), (Some(0), false, false, 170)], 1).is_empty());
        assert!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 50), (Some(0), true, false, 120), (Some(0), false, false, 170)], 0).is_empty());
        // 连按四次触发两次
        assert_eq!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 40), (Some(0), true, false, 100), (Some(0), false, false, 140), (Some(0), true, false, 200), (Some(0), false, false, 240), (Some(0), true, false, 300), (Some(0), false, false, 340)], 1), [0, 0]);
        // Ctrl 后接 Alt 不触发
        assert!(run(&[(Some(0), true, false, 0), (Some(0), false, false, 40), (Some(1), true, false, 100), (Some(1), false, false, 140)], 0b11).is_empty());
    }

    #[test]
    fn helper_switch_actions_are_scoped_to_a_local_session() {
        let mut active = 0;
        for code in [0, 3, 4, 5, 6, 7, usize::MAX] { assert!(helper_event(&mut active, code).is_none()); }
        for code in [1, 4, 3, 5, 2, 6] {
            let old = active;
            let ev = helper_event(&mut active, code).unwrap();
            assert_eq!(switch_code(ev), code);
            assert_ne!(ev.sid(), 0);
            if code > 2 { assert_eq!(ev.sid(), old); }
            assert_eq!(active == 0, code >= 5);
        }
    }

    #[test]
    fn alt_tab_state_machine() {
        let run = |seq: &[(VIRTUAL_KEY, bool, bool, bool, bool)], switch_open: bool| {
            let (mut m, mut t) = (AltMode::Idle, TabKey::Idle);
            seq.iter()
                .map(|&(vk, down, alt_down, other_alt, ctrl_win)| {
                    let (nm, nt, act) = alt_step(m, t, true, switch_open, false, vk, down, alt_down, other_alt, ctrl_win, false);
                    (m, t) = (nm, nt);
                    act
                })
                .collect::<Vec<_>>()
        };
        // 普通 Alt+Tab 与按住连续 Tab
        assert_eq!(
            run(&[
                (VK_LMENU, true, false, false, false),
                (VK_TAB, true, true, false, false),
                (VK_TAB, false, true, false, false),
                (VK_TAB, true, true, false, false),
                (VK_TAB, false, true, false, false),
                (VK_LMENU, false, true, false, false),
            ], false),
            vec![AltDo::Pass, AltDo::Tap, AltDo::Swallow, AltDo::Tap, AltDo::Swallow, AltDo::Commit]
        );
        // Alt+Shift+Tab（Shift 不在 ctrl_win 里）
        assert_eq!(
            run(&[
                (VK_LMENU, true, false, false, false),
                (VK_LSHIFT, true, true, false, false),
                (VK_TAB, true, true, false, false),
                (VK_TAB, false, true, false, false),
                (VK_LMENU, false, true, false, false),
            ], false),
            vec![AltDo::Pass, AltDo::Pass, AltDo::Tap, AltDo::Swallow, AltDo::Commit]
        );
        // Ctrl+Alt+Tab / Win+Tab / Alt+F 原样放行
        assert_eq!(
            run(&[
                (VK_TAB, true, true, false, true),
                (VK_TAB, false, true, false, true),
                (VK_F, true, true, false, false),
                (VK_F, false, true, false, false),
            ], false),
            vec![AltDo::Pass, AltDo::Pass, AltDo::Pass, AltDo::Pass]
        );
        // Alt+Esc 取消
        assert_eq!(
            run(&[
                (VK_TAB, true, true, false, false),
                (VK_ESCAPE, true, true, false, false),
                (VK_TAB, false, true, false, false),
            ], false),
            vec![AltDo::Tap, AltDo::Cancel, AltDo::Swallow]
        );
        // 切换器已开着时按 Alt+Esc 仍可取消
        assert_eq!(alt_step(AltMode::Idle, TabKey::Idle, true, true, false, VK_ESCAPE, true, true, false, false, false).2, AltDo::Cancel);
        // 左右 Alt 同时按下再依次松开：仅最后一个松开时 Commit
        assert_eq!(
            run(&[
                (VK_TAB, true, true, false, false),
                (VK_TAB, false, true, false, false),
                (VK_LMENU, false, true, true, false),
                (VK_RMENU, false, true, false, false),
            ], false),
            vec![AltDo::Tap, AltDo::Swallow, AltDo::Pass, AltDo::Commit]
        );
        // 丢失 Alt 松开后，下一次非 Alt 事件自动复位
        let (m, t, act1) = alt_step(AltMode::Custom, TabKey::Owned, true, false, false, VK_F, true, false, false, false, false);
        assert_eq!((m, t, act1), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
        // Tab 仍按着且归属 Owned 时遇到 Tab Up，必须对称吞掉并复位
        let (m, t, act2) = alt_step(AltMode::Custom, TabKey::Owned, true, false, false, VK_TAB, false, false, false, false, true);
        assert_eq!((m, t, act2), (AltMode::Idle, TabKey::Idle, AltDo::Swallow));
    }

    #[test]
    fn tab_down_up_symmetry_under_repeat_and_modifier_changes() {
        // Alt+Tab 后按住 Ctrl 继续触发 Tab 自动重复：绝不能把首帧已吞的周期中途放给系统
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a1), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, true, true);
        assert_eq!((m, t, a2), (AltMode::Custom, TabKey::Owned, AltDo::Swallow));
        let (m, t, a3) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, true, true);
        assert_eq!((m, t, a3), (AltMode::Custom, TabKey::Idle, AltDo::Swallow));

        // 普通 Tab 先按下再按下 Alt 触发重复：已放行的周期必须全程放行
        let (m, t, b1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, true, false, false, false, false);
        assert_eq!((m, t, b1), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));
        let (m, t, b2) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, true);
        assert_eq!((m, t, b2), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));
        let (m, t, b3) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, b3), (AltMode::Idle, TabKey::Idle, AltDo::Pass));

        // 先松 Alt 再松 Tab：Commit 仍保留 TabKey::Owned，随后 Tab Up 对称吞掉
        let (m, t, c1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, c1), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
        let (m, t, c2) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, true);
        assert_eq!((m, t, c2), (AltMode::Idle, TabKey::Owned, AltDo::Commit));
        let (m, t, c3) = alt_step(m, t, true, false, false, VK_TAB, false, false, false, false, true);
        assert_eq!((m, t, c3), (AltMode::Idle, TabKey::Idle, AltDo::Swallow));
    }

    #[test]
    fn fullscreen_yield_locks_entire_alt_cycle() {
        // 首次全屏退让后，即使前台变化使 skip_full 变 false，连按 Tab / Esc 仍全放行直到最后一个 Alt 松开
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, true, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a1), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, a2), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, a3) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a3), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a4) = alt_step(m, t, true, false, false, VK_ESCAPE, true, true, false, false, true);
        assert_eq!((m, t, a4), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        // 同轮未松 Alt 时再按 Tab 应重新进入正常周期前，先测试另一条连续系统退让后再松 Alt
        let (m, t, b1) = alt_step(AltMode::System, TabKey::Idle, true, false, false, VK_LMENU, false, true, true, false, false);
        assert_eq!((m, t, b1), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, b2) = alt_step(m, t, true, false, false, VK_RMENU, false, true, false, false, false);
        assert_eq!((m, t, b2), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
        let (m, t, b3) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, b3), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
    }

    #[test]
    fn toggle_generation_resets_mode_without_sticking_tab() {
        // 已停用 Alt+Tab（alt_on=false），但之前的 Tab 仍处于 Owned 按下态时，Tab Up 仍应被对称吞掉
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Owned, false, false, false, VK_TAB, false, false, false, false, true);
        assert_eq!((m, t, a1), (AltMode::Idle, TabKey::Idle, AltDo::Swallow));
        // 停用期间新的 Tab Down 不被拦截
        let (m, t, a2) = alt_step(m, t, false, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a2), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));
    }

    #[test]
    fn sync_gen_and_preheld_tab_never_steal_passthrough() {
        assert_ne!(ALT_TAP, TAP);
        assert!((0..4).all(|m| double_vk(m) != ALT_TAP));
        assert_eq!(alt_sync_gen(TabKey::Idle, false), (AltMode::Idle, TabKey::Idle));
        assert_eq!(alt_sync_gen(TabKey::Idle, true), (AltMode::Idle, TabKey::Passthrough));
        assert_eq!(alt_sync_gen(TabKey::Passthrough, true), (AltMode::Idle, TabKey::Passthrough));
        assert_eq!(alt_sync_gen(TabKey::Passthrough, false), (AltMode::Idle, TabKey::Idle));
        assert_eq!(alt_sync_gen(TabKey::Owned, true), (AltMode::Idle, TabKey::Owned));
        assert_eq!(alt_sync_gen(TabKey::Owned, false), (AltMode::Idle, TabKey::Idle));

        // 启用钩子或代际切换前已按住 Tab：即使在 Idle 收到 Alt+Tab repeat，也必须全程 Passthrough 不吞 Up
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, true, true, false, false, true);
        assert_eq!((m, t, a1), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, a2), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
        // 代际重置后已处于 Passthrough 的周期仍全程放行
        let (m, t) = alt_sync_gen(TabKey::Passthrough, true);
        let (m, t, b1) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, true);
        assert_eq!((m, t, b1), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));
        let (m, t, b2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, b2), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
    }

    #[test]
    fn ui_unresponsive_triggers_system_fallback() {
        // 正常活跃与未达阈值不误判
        assert!(!is_ui_unresponsive(1000, 900, 0, false));
        assert!(!is_ui_unresponsive(1000, 0, 0, false));
        assert!(!is_ui_unresponsive(1399, 1000, 1000, false));
        assert!(!is_ui_unresponsive(4499, 1000, 0, false));
        // 系统判定无响应、未 ack 步进超时（>=400ms）、心跳超时（>=3500ms）均退让
        assert!(is_ui_unresponsive(1000, 1000, 0, true));
        assert!(is_ui_unresponsive(1400, 1000, 1000, false));
        assert!(is_ui_unresponsive(4500, 1000, 0, false));
        // 退让进入 System 后，整轮锁死放行并保持 TabKey::Passthrough 对称
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, true, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a1), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, a2), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, a3) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, false);
        assert_eq!((m, t, a3), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
    }

    #[test]
    fn alttab_queue_tracks_pending_step_without_ack_race() {
        let mut q = AltQueue::new();
        assert_eq!(q.pending_step_at(), 0);
        let s1 = AltTabEv::Step { delta: 1, sid: 11, is_new: true, at: 100 };
        let s2 = AltTabEv::Step { delta: -1, sid: 11, is_new: false, at: 250 };
        let up = AltTabEv::Up(11);
        assert!(q.push(s1));
        assert_eq!(q.pending_step_at(), 100);
        assert!(q.push(s2));
        assert!(q.push(up));
        assert!(q.has_up(11));
        assert!(!q.has_up(12));
        // 弹出 s1 后，处理期间 s1 仍占住 pending_step_at，且队内 up 仍可见
        assert_eq!(q.pop(), Some(s1));
        assert_eq!(q.pending_step_at(), 100);
        assert!(q.has_up(11));
        // 完成 s1 后，自动顺延到队头未处理的 s2 时间戳
        q.finish();
        assert_eq!(q.pending_step_at(), 250);
        // 弹出并完成 s2 后，仅剩 up，pending_step_at 归零
        assert_eq!(q.pop(), Some(s2));
        assert_eq!(q.pending_step_at(), 250);
        q.finish();
        assert_eq!(q.pending_step_at(), 0);
        // 投递失败回滚队尾仅移除匹配元素
        q.rollback_back(s1);
        assert!(q.has_up(11));
        q.rollback_back(up);
        assert!(!q.has_up(11));
        assert_eq!(q.pop(), None);
        // 清空归零
        assert!(q.push(s1));
        q.clear();
        assert_eq!(q.pending_step_at(), 0);
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn record_cancel_marks_hung_session_cancelled() {
        let sid = 0xDEAD_BEEF_0001u64;
        assert!(!is_session_cancelled(sid));
        record_cancel(sid);
        assert!(is_session_cancelled(sid));
    }

    #[test]
    fn drain_pending_sids_collects_active_and_queued_sessions_and_clears() {
        let mut q = AltQueue::new();
        let sid1 = 101u64;
        let sid2 = 202u64;
        assert!(q.push(AltTabEv::Step { delta: 1, sid: sid1, is_new: true, at: 10 }));
        assert!(q.push(AltTabEv::Up(sid1)));
        assert!(q.push(AltTabEv::Step { delta: 1, sid: sid2, is_new: true, at: 20 }));
        assert_eq!(q.pop(), Some(AltTabEv::Step { delta: 1, sid: sid1, is_new: true, at: 10 }));
        let sids = q.drain_pending_sids();
        assert_eq!(sids, vec![sid1, sid2]);
        assert_eq!(q.pending_step_at(), 0);
        assert_eq!(q.pop(), None);
    }

    #[test]
    fn unseen_alt_down_yields_entire_cycle_to_system() {
        // 管理员窗口在前台时钩子漏掉了 Alt Down，长按重复（alt_down=true）不能误置 seen=true
        let seen = step_alt_seen(false, VK_LMENU, true, true, false);
        assert!(!seen);
        // 弹出原生切换器后恢复收键，再按 Tab 必须整轮交给系统
        let seen = step_alt_seen(seen, VK_TAB, true, true, false);
        assert!(!seen);
        let (m, t, a1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, !seen, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a1), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        // 同轮松开并继续按 Tab 仍放行给系统
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, a2), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, a3) = alt_step(m, t, true, false, !seen, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a3), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a4) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, a4), (AltMode::System, TabKey::Idle, AltDo::Pass));
        // 双侧 Alt 全松后复位
        let seen = step_alt_seen(seen, VK_LMENU, false, true, false);
        assert!(!seen);
        let (m, t, a5) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, false);
        assert_eq!((m, t, a5), (AltMode::Idle, TabKey::Idle, AltDo::Pass));

        // 下一轮正常收到 Alt Down（!alt_down）后置 seen=true，正常接管
        let seen = step_alt_seen(seen, VK_LMENU, true, false, false);
        assert!(seen);
        let (m, t, b1) = alt_step(m, t, true, false, !seen, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, b1), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
        // 双 Alt 同时按下后仅松开左侧，seen 仍应保持 true；松开右侧才清为 false
        let seen = step_alt_seen(seen, VK_RMENU, true, true, true);
        assert!(seen);
        let seen = step_alt_seen(seen, VK_LMENU, false, true, true);
        assert!(seen);
        let seen = step_alt_seen(seen, VK_RMENU, false, true, false);
        assert!(!seen);
        // 丢失 Alt Up 后，非 Alt 键发现 !alt_down 自动清为 false
        let seen = step_alt_seen(true, VK_F, true, false, false);
        assert!(!seen);

        // 跨权限窗口漏收上一轮 Alt Up 导致残留 seen_down == true，此时恢复收键遇到孤立 Tab Up 必须锁定 System 整轮退让
        let (m, t, u1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, u1), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, u2) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, u2), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, u3) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, u3), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, u4) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, false);
        assert_eq!((m, t, u4), (AltMode::Idle, TabKey::Idle, AltDo::Pass));

        // 原生切换器前台类名识别与普通窗口排除（UTF-16 零堆分配）
        let u16_of = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        assert!(is_system_switcher_class_u16(&u16_of("XamlExplorerHostIslandWindow")));
        assert!(is_system_switcher_class_u16(&u16_of("MultitaskingViewFrame")));
        assert!(is_system_switcher_class_u16(&u16_of("TaskSwitcherWnd")));
        assert!(!is_system_switcher_class_u16(&u16_of("CabinetWClass")));
        assert!(!is_system_switcher_class_u16(&u16_of("Chrome_WidgetWin_1")));
    }

    #[test]
    fn custom_session_yields_to_system_on_ctrl_alt_tab_and_native_switcher() {
        // 1. Custom + Idle 下按 Ctrl+Alt+Tab：转 System 放行系统并锁定整轮直到双 Alt 全松
        let (m, t, a1) = alt_step(AltMode::Custom, TabKey::Idle, true, false, false, VK_TAB, true, true, false, true, false);
        assert_eq!((m, t, a1), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, true, true);
        assert_eq!((m, t, a2), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, a3) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, a3), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, a4) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, false);
        assert_eq!((m, t, a4), (AltMode::Idle, TabKey::Passthrough, AltDo::Pass));

        // 2. Custom + Idle 下收到孤立 Tab Up（alt_down=true）：转 System 退让
        assert_eq!(
            alt_step(AltMode::Custom, TabKey::Idle, true, false, false, VK_TAB, false, true, false, false, true),
            (AltMode::System, TabKey::Idle, AltDo::Pass)
        );

        // 3. Custom + Idle 下前台已检测到原生切换器（skip_full=true）：转 System 退让
        assert_eq!(
            alt_step(AltMode::Custom, TabKey::Idle, true, false, true, VK_TAB, true, true, false, false, false),
            (AltMode::System, TabKey::Passthrough, AltDo::Pass)
        );

        // 4. Idle + Idle 下按 Ctrl+Alt+Tab：同样锁定整轮 System，松开 Ctrl 保持 Alt 再按 Tab 仍放行
        let (m, t, c1) = alt_step(AltMode::Idle, TabKey::Idle, true, false, false, VK_TAB, true, true, false, true, false);
        assert_eq!((m, t, c1), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, c2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, true, true);
        assert_eq!((m, t, c2), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, c3) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, c3), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        let (m, t, c4) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, c4), (AltMode::System, TabKey::Idle, AltDo::Pass));
        let (m, t, c5) = alt_step(m, t, true, false, false, VK_LMENU, false, true, false, false, false);
        assert_eq!((m, t, c5), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
        let (m, t, c6) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, c6), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
    }

    #[test]
    fn mark_session_ended_allows_restarting_while_alt_held() {
        let sid = 0xCAFE_BABE_0001u64;
        mark_session_ended(0);
        assert!(!is_session_ended(0));
        assert!(!is_session_ended(sid));
        assert!(!session_finished(sid, 0, false, is_session_ended(sid)));

        mark_session_ended(sid);
        assert!(is_session_ended(sid));
        assert!(session_finished(sid, 0, false, is_session_ended(sid)));

        // 1. Custom + Idle + ended(S)：复位为 Idle 并清零会话号，新物理 Tab Down 分配新会话（StartNew）
        let (rm, rc, re) = reset_finished_custom(AltMode::Custom, sid, 0, false, is_session_ended(sid));
        assert_eq!((rm, rc, re), (AltMode::Idle, 0, sid));
        let (m, t, act) = alt_step(rm, TabKey::Idle, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, act), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
        assert_eq!(resolve_tap_decision(rm, TabKey::Idle, rc, re, false, false), TapDecision::StartNew);

        // 2. Custom + Owned + ended(S)：重复 Down 吞掉、对应 Up 吞掉、下次新物理 Down 开启新会话
        let (rm, rc, re) = reset_finished_custom(AltMode::Custom, sid, 0, false, is_session_ended(sid));
        assert_eq!((rm, rc, re), (AltMode::Idle, 0, sid));
        let (m, t, r1) = alt_step(rm, TabKey::Owned, true, false, false, VK_TAB, true, true, false, false, true);
        assert_eq!((m, t, r1), (AltMode::Idle, TabKey::Owned, AltDo::Swallow));
        let (m, t, r2) = alt_step(m, t, true, false, false, VK_TAB, false, true, false, false, true);
        assert_eq!((m, t, r2), (AltMode::Idle, TabKey::Idle, AltDo::Swallow));
        let (m, t, r3) = alt_step(m, t, true, false, false, VK_TAB, true, true, false, false, false);
        assert_eq!((m, t, r3), (AltMode::Custom, TabKey::Owned, AltDo::Tap));
        assert_eq!(resolve_tap_decision(AltMode::Idle, TabKey::Idle, rc, re, false, false), TapDecision::StartNew);

        // 3. 跨线程交错：第一次检查未结束（仍 Custom + Owned），AltDo::Tap 第二次检查发现 ended_ui=true 时绝不新建会话
        assert_eq!(resolve_tap_decision(AltMode::Custom, TabKey::Owned, sid, 0, false, true), TapDecision::SwallowEnded);
        assert_eq!(resolve_tap_decision(AltMode::Custom, TabKey::Idle, sid, 0, false, true), TapDecision::StartNew);
        assert_eq!(resolve_tap_decision(AltMode::Custom, TabKey::Owned, sid, 0, false, false), TapDecision::Continue(sid));

        // 4. UI 已结束后直接松开 Alt：复位为 Idle 后不再发出陈旧 Up(S)
        let (rm, rc, re) = reset_finished_custom(AltMode::Custom, sid, 0, false, is_session_ended(sid));
        assert_eq!((rm, rc, re), (AltMode::Idle, 0, sid));
        assert_eq!(alt_step(rm, TabKey::Idle, true, false, false, VK_LMENU, false, true, false, false, false), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
    }

    #[test]
    fn new_alt_down_resets_stale_mode_and_preserves_tab() {
        // 遗留 System / Custom 在新物理 Alt 按下（!alt_down）时复位为 Idle，但保留 Tab 归属
        assert_eq!(alt_step(AltMode::System, TabKey::Idle, true, false, false, VK_LMENU, true, false, false, false, false), (AltMode::Idle, TabKey::Idle, AltDo::Pass));
        assert_eq!(alt_step(AltMode::Custom, TabKey::Owned, true, false, false, VK_RMENU, true, false, false, false, true), (AltMode::Idle, TabKey::Owned, AltDo::Pass));
        // 另一个 Alt 仍按着时不复位模式
        assert_eq!(alt_step(AltMode::System, TabKey::Passthrough, true, false, false, VK_RMENU, true, true, true, false, true), (AltMode::System, TabKey::Passthrough, AltDo::Pass));
        // AltMode::System 即使 switch_open 为真也不误发 Cancel/Commit
        assert_eq!(alt_step(AltMode::System, TabKey::Idle, true, true, false, VK_ESCAPE, true, true, false, false, false).2, AltDo::Pass);
        assert_eq!(alt_step(AltMode::System, TabKey::Idle, true, true, false, VK_LMENU, false, true, false, false, false).2, AltDo::Pass);
    }

    #[test]
    fn fullscreen_detection_distinguishes_games_and_maximized() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let exact = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let max_over = RECT { left: -8, top: -8, right: 1928, bottom: 1088 };
        let part = RECT { left: 100, top: 100, right: 1600, bottom: 900 };
        // 独占 D3D/Vulkan 全屏
        assert!(looks_fullscreen(true, false, false, true, false, true, part, mon));
        // 无边框全屏游戏/视频
        assert!(looks_fullscreen(false, false, true, false, false, false, exact, mon));
        // 浏览器/播放器 F11 全屏（可能带 zoomed，但无标题栏）
        assert!(looks_fullscreen(false, false, true, false, true, false, exact, mon));
        // 普通最大化窗口（即使因自动隐藏无占位外扩覆盖整屏，只要有标题栏就不是全屏）
        assert!(!looks_fullscreen(false, false, true, false, true, true, max_over, mon));
        // 桌面/开始菜单外壳窗口不算全屏
        assert!(!looks_fullscreen(false, true, true, false, false, false, exact, mon));
        // 隐藏、最小化、未铺满屏幕
        assert!(!looks_fullscreen(false, false, false, false, false, false, exact, mon));
        assert!(!looks_fullscreen(false, false, true, true, false, false, exact, mon));
        assert!(!looks_fullscreen(false, false, true, false, false, false, part, mon));
        assert!(winv_accepts_key(true, false, 0, 100));
        assert!(winv_accepts_key(false, true, 400, 150));
        assert!(!winv_accepts_key(false, false, 400, 150));
        assert!(!winv_accepts_key(false, true, 400, 400));
        assert!(!winv_accepts_key(false, true, 0, 150));
        // set_winv_open(false) 不应误清尚未处理的 WINV_OPENING_UNTIL，仅 cancel_winv_opening 清理
        WINV_OPENING_UNTIL.store(999_999, SeqCst);
        set_winv_open(false);
        assert_eq!(WINV_OPENING_UNTIL.load(SeqCst), 999_999);
        cancel_winv_opening();
        assert_eq!(WINV_OPENING_UNTIL.load(SeqCst), 0);
        // 按键捕获队列按 ID + 代际精确匹配：清空快照不丢待处理按键；已取消旧 cid 不得出队新会话同槽位捕获；翻页也受代际作废
        clear_winv_snapshot();
        clear_winv_captures();
        let cg1 = WINV_CAPTURE_GEN.load(SeqCst);
        assert!(take_winv_key_event(0).is_none());
        let c_pre = push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 0, capture: capture_winv_slot_at_keydown(0) }).unwrap();
        clear_winv_snapshot();
        assert_eq!(take_winv_key_event(c_pre), Some(WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::NotRendered }));
        set_winv_snapshot([42, 43, 0, 0, 0, 0], 2);
        let c1 = push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 0, capture: capture_winv_slot_at_keydown(0) }).unwrap();
        let c_page = push_winv_key_event(cg1, WinVKeyEvent::Page { next: true }).unwrap();
        let c2 = push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 2, capture: capture_winv_slot_at_keydown(2) }).unwrap();
        set_winv_snapshot([99, 42, 43, 0, 0, 0], 3);
        let c3 = push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 0, capture: capture_winv_slot_at_keydown(0) }).unwrap();
        assert_eq!(take_winv_key_event(c1), Some(WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(42) }));
        assert_eq!(take_winv_key_event(c3), Some(WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(99) }));
        assert_eq!(take_winv_key_event(c2), Some(WinVKeyEvent::Pick { slot: 2, capture: WinVKeyCapture::OutOfRange }));
        assert_eq!(take_winv_key_event(c_page), Some(WinVKeyEvent::Page { next: true }));
        // 跨代际：旧数字与翻页消息不得消费新会话同槽位捕获
        let old_pick = push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(42) }).unwrap();
        let old_page = push_winv_key_event(cg1, WinVKeyEvent::Page { next: false }).unwrap();
        clear_winv_captures();
        let cg2 = WINV_CAPTURE_GEN.load(SeqCst);
        assert!(push_winv_key_event(cg1, WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(77) }).is_none());
        let new_pick = push_winv_key_event(cg2, WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(99) }).unwrap();
        assert!(take_winv_key_event(old_pick).is_none());
        assert!(take_winv_key_event(old_page).is_none());
        assert_eq!(take_winv_key_event(new_pick), Some(WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(99) }));
        clear_winv_snapshot();
        clear_winv_captures();
        // 队列满时拒绝新捕获而不淘汰已排队条目，且回滚精确移除失败 cid
        let cg3 = WINV_CAPTURE_GEN.load(SeqCst);
        let mut ids = Vec::with_capacity(WINV_CAPTURE_CAP);
        for i in 0..WINV_CAPTURE_CAP {
            ids.push(push_winv_key_event(cg3, WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(100 + i as u64) }).expect("slot fits"));
        }
        assert!(push_winv_key_event(cg3, WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(999) }).is_none());
        rollback_winv_capture(ids[0]);
        assert!(take_winv_key_event(ids[0]).is_none());
        assert_eq!(take_winv_key_event(ids[1]), Some(WinVKeyEvent::Pick { slot: 0, capture: WinVKeyCapture::ClipId(101) }));
        clear_winv_captures();
        // 打开请求队列按 ID + 代际精确匹配：cancel_winv_opening 阻止并发旧 gen 入队，旧 req_id 不得消费新请求
        clear_winv_open_reqs();
        let og1 = current_winv_open_gen();
        let (r1, p1) = push_winv_open_req(og1, false, 0x1234, 5678).expect("req1");
        let (r2, _) = push_winv_open_req(og1, false, 0x2222, 9999).expect("req2");
        rollback_winv_open_req(r1, og1, p1);
        assert!(take_winv_open_req(r1).is_none());
        assert_eq!(take_winv_open_req(r2).map(|r| (r.fg_hwnd, r.fg_pid)), Some((0x2222, 9999)));
        let (old_r, _) = push_winv_open_req(og1, false, 0x3333, 1111).expect("old_req");
        cancel_winv_opening();
        assert!(push_winv_open_req(og1, false, 0x4444, 2222).is_none());
        let og2 = current_winv_open_gen();
        let (new_r, _) = push_winv_open_req(og2, false, 0x5555, 3333).expect("new_req");
        assert!(take_winv_open_req(old_r).is_none());
        assert_eq!(take_winv_open_req(new_r).map(|r| (r.fg_hwnd, r.fg_pid)), Some((0x5555, 3333)));
        clear_winv_open_reqs();
        // 已呈现退化为空帧时发布 0 条有效快照，须捕获 OutOfRange 而非首次未渲染的 NotRendered
        set_winv_snapshot([0; 6], 0);
        assert_eq!(capture_winv_slot_at_keydown(0), WinVKeyCapture::OutOfRange);
        clear_winv_snapshot();
        assert_eq!(capture_winv_slot_at_keydown(0), WinVKeyCapture::NotRendered);
        // 打开请求队列满 8 条后拒收第 9 条且不覆盖既有请求
        let og3 = current_winv_open_gen();
        let mut open_ids = Vec::with_capacity(WINV_OPEN_QUEUE_CAP);
        for i in 0..WINV_OPEN_QUEUE_CAP {
            open_ids.push(push_winv_open_req(og3, false, 0x6000 + i as isize, 4000 + i as u32).expect("open slot fits").0);
        }
        assert!(push_winv_open_req(og3, false, 0x7000, 5000).is_none());
        assert_eq!(take_winv_open_req(open_ids[0]).map(|r| (r.fg_hwnd, r.fg_pid)), Some((0x6000, 4000)));
        clear_winv_open_reqs();
    }

    #[test]
    fn mask_is_unbound_and_win_is_up_before_each_toggle() {
        for win in [VK_LWIN, VK_RWIN] {
            assert_ne!(MASK, TAP);
            assert_ne!(MASK, ALT_TAP);
            assert!((0..4).all(|i| MASK != double_vk(i)));
            let keys = solo_keys(win);
            assert_eq!(keys.map(|k| k.0), [MASK, MASK, win, TAP, TAP]);
            assert_eq!(keys.map(|k| k.1.contains(KEYEVENTF_KEYUP)), [false, true, true, false, true]);
        }
    }

    /// 真的按一下 Win 键，会影响当前桌面，只手动运行：cargo test live_tap -- --ignored
    #[test]
    #[ignore]
    fn live_tap() {
        unsafe {
            RegisterHotKey(None, 1, MOD_NOREPEAT, TAP.0 as u32).unwrap();
            set(true, false);
            assert_ne!(THREAD.load(SeqCst), 0);
            let hits = || {
                let (mut n, mut m) = (0, MSG::default());
                for _ in 0..60 {
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { if m.message == WM_HOTKEY { n += 1; } }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                n
            };
            let before = GetForegroundWindow();
            crate::tasks::keys(&[VK_LWIN]);
            let one = hits();
            let front = GetForegroundWindow();
            crate::tasks::keys(&[VK_RWIN]);
            let two = hits();
            assert_eq!(GetForegroundWindow(), before);
            // F24 没有对应的系统组合键
            crate::tasks::keys(&[VK_LWIN, VK_F24]);
            let combo = hits();
            let stuck = GetAsyncKeyState(VK_LWIN.0 as i32) < 0;
            set(false, false);
            let _ = UnregisterHotKey(None, 1);
            println!("前台 {before:?} -> {front:?} {}", crate::tasks::class_of(front));
            assert_eq!((one, two, combo, stuck), (1, 1, 0, false));
            assert_eq!(before, front, "开始菜单仍然弹出了");
        }
    }
}
