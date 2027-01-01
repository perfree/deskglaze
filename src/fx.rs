//! 窗口动画：神奇效果（打开、关闭、最小化、还原）与拖动晃动。
//! 不注入别的进程：用系统的窗口捕获取得画面，在鼠标穿透的覆盖层上做网格变形。
//! 动画期间真窗口临时变透明并打上标记，任何异常退出后都由 rescue() 恢复。
//! 独立线程；显卡资源只在需要时创建，闲置后缩小画布，保留取窗口画面用的那一个捕获（见 Studio）。
use crate::config::log;
use crate::tasks::{self, hw};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::atomic::*;
use windows::Win32::System::SystemInformation::{GetTickCount, GetTickCount64};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{s, w, Interface, Result, BOOL, PCWSTR};
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VIRTUAL_KEY, VK_F4, VK_LBUTTON, VK_MENU};
use windows::Win32::UI::Input::{GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT};
use windows::Win32::UI::WindowsAndMessaging::*;

mod prefs;
pub use prefs::PrefsFlight;

/// 窗口收进去的位置（屏幕物理像素）
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub x: f32, pub y: f32, pub w: f32,
    /// Dock 在哪边：0 底边 1 左 2 右 3 顶部。画面朝那边流过去
    pub side: u8,
    /// Dock 收起着：离屏幕边缘还有多远。最小化时 Dock 会探出来接，用不上；关闭、还原时落在屏幕边缘
    pub off: f32,
}
impl Spot {
    /// 落到屏幕边缘
    pub fn sunk(self) -> Spot { match self.side { 3 => Spot { y: self.y - self.off, off: 0.0, ..self }, 1 => Spot { x: self.x - self.off, off: 0.0, ..self }, 2 => Spot { x: self.x + self.off, off: 0.0, ..self }, _ => Spot { y: self.y + self.off, off: 0.0, ..self } } }
}

pub enum Cmd {
    /// 动画结束后窗口已最小化 / 关闭；由 Dock 或菜单发起
    Min(isize, Spot),
    Close(isize, Spot),
    /// 在标题栏按钮上按下了鼠标：提前备好画面，看接下来是最小化还是关闭
    Press(isize, Spot),
    /// 点击托盘图标收起主窗口：等待窗口隐藏后播放收起动画（bool = 点击前该窗口是否为前台）
    TrayHide(isize, Spot, bool),
    Restore(isize, Spot),
    Open(isize, Spot),
    Drag(isize),
    /// 窗口已经最小化（Win+D、Win+↓、应用自己收起），替身正顶在原处
    Shrink(isize, Spot),
    /// 多半马上要用到：提前建好显卡资源；给了窗口的（鼠标正停在它的标题栏按钮上）顺便开始取它的画面
    // 只有 Alt+F4 的预取带代数，确认进入 Alt+Tab 后即可安全取消。
    Warm(isize, Option<u32>),
    /// 窗口动画全关了：手上的播完就放掉所有显卡资源，再打开时重新建
    Rest,
    Quit,
}
impl Cmd {
    fn win(&self) -> isize { match self { Cmd::Min(h, _) | Cmd::Close(h, _) | Cmd::Press(h, _) | Cmd::TrayHide(h, _, _) | Cmd::Restore(h, _) | Cmd::Open(h, _) | Cmd::Drag(h) | Cmd::Shrink(h, _) | Cmd::Warm(h, _) => *h, Cmd::Rest | Cmd::Quit => 0 } }
    /// 种类编号：最小化、关闭排在 PRESS 之前
    fn kind(&self) -> u8 { match self { Cmd::Min(..) => 0, Cmd::Close(..) => 1, Cmd::Press(..) => PRESS, Cmd::Restore(..) => 3, Cmd::Open(..) => 4, Cmd::Drag(..) => 5, Cmd::Quit => 6, Cmd::Shrink(..) => 7, Cmd::TrayHide(..) => TRAY_HIDE, Cmd::Warm(..) => 9, Cmd::Rest => 10 } }
}
const PRESS: u8 = 2;
const TRAY_HIDE: u8 = 8;
/// 正在做的动画该不该给新命令让位
#[derive(Clone, Copy, PartialEq)]
enum Hurry { No, /** 有命令在等，尽快交出线程 */ Soon, /** 等不起（按在标题栏按钮上、退出），立即交出 */ Now }

static TX: Mutex<Option<Sender<Cmd>>> = Mutex::new(None);
/// 透明期间打在窗口上的标记
const MARK: PCWSTR = w!("DeskGlaze.Fade");
/// 仅由临时预备路径关闭系统过渡时打的标记，方便退出或看门狗兜底恢复
const QUIET: PCWSTR = w!("DeskGlaze.Quiet");

/// 交给动画线程；线程不可用时返回原命令，由调用者直接执行
pub fn send(c: Cmd) -> std::result::Result<(), Cmd> {
    // 不拦截已经藏好或接管的窗口的收尾命令。
    if matches!(c, Cmd::Min(..) | Cmd::Close(..) | Cmd::Press(..) | Cmd::TrayHide(..) | Cmd::Restore(..) | Cmd::Drag(..) | Cmd::Warm(..))
        && c.win() != 0 && !prepped(hw(c.win())) && crate::compat::native(hw(c.win())) { return Err(c); }
    let mut t = TX.lock().unwrap();
    if t.is_none() {
        let (tx, rx) = channel();
        if std::thread::Builder::new().name("fx".into()).spawn(move || run(rx)).is_err() { return Err(c); }
        *t = Some(tx);
    }
    let r = t.as_ref().unwrap().send(c).map_err(|e| e.0);
    if r.is_err() { *t = None; } else { wake(); }
    r
}
/// 动画线程的编号
static FX_TID: AtomicU32 = AtomicU32::new(0);
/// 动画线程闲着时只等窗口消息，来了命令要叫它一声
fn wake() {
    let t = FX_TID.load(Ordering::SeqCst);
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, WM_NULL, WPARAM(0), LPARAM(0)); } }
}
/// 窗口动画全关了：让动画线程放掉常驻的显卡资源。线程没开就不用管；只发命令，不等它
pub fn rest() {
    if let Some(t) = &*TX.lock().unwrap() { if t.send(Cmd::Rest).is_ok() { wake(); } }
}
pub fn stop() {
    desktop_clicks(false);
    arm(false);
    shield_down(0, false);
    if let Some(t) = TX.lock().unwrap().take() { let _ = t.send(Cmd::Quit); wake(); }
    rescue();
}
/// 开始往图标里收了：收起着的 Dock 探出来接
fn peek(h: isize) { unsafe { let _ = PostMessageW(Some(HWND(EYE.load(Ordering::Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_PEEK), LPARAM(h)); } }
/// 恢复所有仍处于透明状态、或预先关掉了系统过渡的窗口（上次异常退出留下的也包括在内）
pub fn rescue() {
    unsafe extern "system" fn cb(h: HWND, _: LPARAM) -> BOOL {
        rescue_window(h);
        true.into()
    }
    unsafe { let _ = EnumWindows(Some(cb), LPARAM(0)); }
}
fn rescue_window(h: HWND) {
    if is_faded(h) {
        // 去掉 WS_EX_LAYERED 会同步等窗口线程。启动、退出和恢复任务栏都经过这里，
        // 无响应时保留标记，下次恢复再试。普通窗口无需探测。
        if !awake(h, 100) {
            log(&format!("跳过无响应窗口的动画恢复，保留标记以便重试 (hwnd={:X}, pid={})", h.0 as usize, crate::taskbar::pid_of(h)));
            return;
        }
        fade(h, false);
    }
    if calmed(h) { calm(h, false); }
    else if unsafe { !GetPropW(h, QUIET).0.is_null() } { quiet(h, false); }
}

// ---------- 变形 ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Box4 { pub l: f32, pub t: f32, pub r: f32, pub b: f32 }
impl Box4 {
    fn w(&self) -> f32 { self.r - self.l }
    fn h(&self) -> f32 { self.b - self.t }
}

fn smooth(x: f32) -> f32 { let x = x.clamp(0.0, 1.0); x * x * (3.0 - 2.0 * x) }

/// 神奇效果：t = 0 是原样，1 是完全收进图标。返回纹理坐标 (u, v) 处的屏幕位置。
/// Dock 在两侧时把坐标转 90°，仍按「往下流」算，再转回来
pub fn genie(w: Box4, s: Spot, t: f32, u: f32, v: f32) -> (f32, f32) {
    match s.side {
        1 => { let (x, y) = flow(Box4 { l: w.t, r: w.b, t: -w.r, b: -w.l }, Spot { x: s.y, y: -s.x, ..s }, t, v, 1.0 - u); (-y, x) }
        2 => { let (x, y) = flow(Box4 { l: w.t, r: w.b, t: w.l, b: w.r }, Spot { x: s.y, y: s.x, ..s }, t, v, u); (y, x) }
        3 => { let (x, y) = flow(Box4 { t: -w.b, b: -w.t, ..w }, Spot { y: -s.y, ..s }, t, u, 1.0 - v); (x, -y) }
        _ => flow(w, s, t, u, v),
    }
}
/// 沿流动的方向切得密
fn mesh(s: Spot) -> (usize, usize) { if matches!(s.side, 0 | 3) { (3, 100) } else { (100, 3) } }
/// 弯曲起步后很快带动整张画面，避免远端长时间停在窗口原处。
fn flow(w: Box4, s: Spot, t: f32, u: f32, v: f32) -> (f32, f32) {
    let bend = smooth(t / 0.5);
    const LEAD: f32 = 0.075;
    let k = ((t - LEAD) / (1.0 - LEAD)).clamp(0.0, 1.0);
    let slide = k * k * (2.0 - k);
    // 图标不在窗口下方时，仍留一段通道
    let end = s.y.max(w.t + 40.0);
    let rest = w.t + w.h() * v;
    let reach = rest + (end - w.b) * bend * v.clamp(0.0, 1.0);
    // 窗口有一截在图标下方的：弯曲的同时收回来
    let y = (reach + (end - w.t) * slide).min(end.max(rest + (end - rest) * bend));
    let p = smooth((y - w.t) / (end - w.t)) * bend;
    let l = w.l + (s.x - s.w / 2.0 - w.l) * p;
    let r = w.r + (s.x + s.w / 2.0 - w.r) * p;
    (l + (r - l) * u, y)
}

const COLS: usize = 12;
const ROWS: usize = 9;
/// 晃动：每个网格点由弹簧拉向自己的目标，抓住的位置最硬，越远越软
pub struct Jelly { p: Vec<[f32; 4]>, k: Vec<f32> }
impl Jelly {
    fn at(b: Box4, i: usize) -> (f32, f32) { (b.l + b.w() * (i % COLS) as f32 / (COLS - 1) as f32, b.t + b.h() * (i / COLS) as f32 / (ROWS - 1) as f32) }
    pub fn new(b: Box4, (gx, gy): (f32, f32)) -> Jelly {
        let n = COLS * ROWS;
        let k = (0..n).map(|i| {
            let (dx, dy) = ((i % COLS) as f32 / (COLS - 1) as f32 - gx, (i / COLS) as f32 / (ROWS - 1) as f32 - gy);
            let d = ((dx * dx + dy * dy).sqrt() / 1.2).min(1.0);
            2200.0 * (1.0 - d).powi(2) + 190.0
        }).collect();
        Jelly { p: (0..n).map(|i| { let (x, y) = Self::at(b, i); [x, y, 0.0, 0.0] }).collect(), k }
    }
    /// 推进 dt 秒；返回是否已经静止
    pub fn step(&mut self, b: Box4, dt: f32) -> bool {
        let n = (dt.min(0.05) / 0.004).ceil().max(1.0);
        let h = dt.min(0.05) / n;
        let (mx, my) = (b.w() * 0.3, b.h() * 0.3);
        let mut calm = true;
        for (i, (p, k)) in self.p.iter_mut().zip(&self.k).enumerate() {
            let (tx, ty) = Self::at(b, i);
            let c = 2.0 * 0.32 * k.sqrt();
            for _ in 0..n as usize {
                p[2] += ((tx - p[0]) * k - p[2] * c) * h;
                p[3] += ((ty - p[1]) * k - p[3] * c) * h;
                p[0] += p[2] * h;
                p[1] += p[3] * h;
            }
            // 甩得再快也不至于拉得太长
            p[0] = p[0].clamp(tx - mx, tx + mx);
            p[1] = p[1].clamp(ty - my, ty + my);
            calm &= (p[0] - tx).abs() + (p[1] - ty).abs() < 0.6 && p[2].abs() + p[3].abs() < 12.0;
        }
        calm
    }
    /// 网格内双线性插值，网格外按边缘延伸
    pub fn pos(&self, u: f32, v: f32) -> (f32, f32) {
        let (x, y) = (u * (COLS - 1) as f32, v * (ROWS - 1) as f32);
        let (i, j) = ((x.floor().max(0.0) as usize).min(COLS - 2), (y.floor().max(0.0) as usize).min(ROWS - 2));
        let (fx, fy) = (x - i as f32, y - j as f32);
        let g = |a: usize, b: usize, c: usize| self.p[b * COLS + a][c];
        let f = |c| (g(i, j, c) * (1.0 - fx) + g(i + 1, j, c) * fx) * (1.0 - fy) + (g(i, j + 1, c) * (1.0 - fx) + g(i + 1, j + 1, c) * fx) * fy;
        (f(0), f(1))
    }
}

// ---------- 窗口状态 ----------

fn style(h: HWND) -> i32 { unsafe { GetWindowLongW(h, GWL_EXSTYLE) } }
fn layered(h: HWND) -> bool { style(h) as u32 & WS_EX_LAYERED.0 != 0 }
fn topmost(h: HWND) -> bool { style(h) as u32 & WS_EX_TOPMOST.0 != 0 }

/// 动画期间真窗口是否正被我们临时设为 1/255 透明（避免此时后台抓帧拍到透明空图）
pub fn is_faded(h: HWND) -> bool { unsafe { !GetPropW(h, MARK).0.is_null() } }

/// 临时变透明 / 恢复。只处理本来没有分层样式的窗口，恢复时原样去掉
fn fade(h: HWND, on: bool) -> bool {
    unsafe {
        if on {
            if layered(h) || SetPropW(h, MARK, Some(HANDLE(1 as _))).is_err() { return false; }
            SetWindowLongW(h, GWL_EXSTYLE, style(h) | WS_EX_LAYERED.0 as i32);
            // 留 1/255 的不透明度：窗口仍然接收鼠标
            if layered(h) && SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).is_ok() { return true; }
        }
        if !on && GetPropW(h, MARK).0.is_null() { return false; }
        let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
        SetWindowLongW(h, GWL_EXSTYLE, style(h) & !(WS_EX_LAYERED.0 as i32));
        let _ = RemovePropW(h, MARK);
        let _ = RedrawWindow(Some(h), None, None, RDW_ERASE | RDW_INVALIDATE | RDW_FRAME | RDW_ALLCHILDREN);
        // 趁动画的画面还盖着，让界面把缝盖上
        let _ = PostMessageW(Some(HWND(EYE.load(Ordering::Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_SEAM), LPARAM(h.0 as isize));
    }
    false
}
/// 是否仍按我们设的那样透明着
fn veiled(h: HWND) -> bool {
    let (mut a, mut f) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    layered(h) && unsafe { GetLayeredWindowAttributes(h, None, Some(&mut a), Some(&mut f)) }.is_ok() && f.contains(LWA_ALPHA) && a <= 1
}
/// 曾在显示时自行清掉 WS_EX_LAYERED 的窗口：后续展开不再改动其分层样式，直接用背景遮罩挡住过渡期
static STRIP: Mutex<Vec<isize>> = Mutex::new(Vec::new());
fn stripper(h: HWND) -> bool { STRIP.lock().unwrap().contains(&(h.0 as isize)) }
fn mark_strip(h: HWND) {
    let id = h.0 as isize;
    let mut v = STRIP.lock().unwrap();
    v.retain(|x| *x != id && unsafe { IsWindow(Some(hw(*x))) }.as_bool());
    v.push(id);
}
/// 非 WS_EX_NOREDIRECTIONBITMAP 窗口（或已知会清掉 WS_EX_LAYERED 的窗口）在显示前铺设背景遮罩，
/// 避免在 SetWindowRgn(empty) + 去分层时触发 Win11 DWM 整窗白闪，也不干扰 WGC 单窗捕获。
fn needs_shield(h: HWND) -> bool {
    stripper(h) || (style(h) as u32 & WS_EX_NOREDIRECTIONBITMAP.0 == 0)
}
/// 透明度现在的样子，记日志用
fn veil_note(h: HWND) -> String {
    let (mut a, mut f) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
    let ok = unsafe { GetLayeredWindowAttributes(h, None, Some(&mut a), Some(&mut f)) }.is_ok();
    format!("样式 {:08X} 标记 {} 属性 {} 透明度 {a} 标志 {}", style(h) as u32, is_faded(h), ok, f.0)
}
/// 关掉 / 恢复系统给这个窗口的过渡动画，免得两种动画重叠
fn quiet(h: HWND, on: bool) -> bool {
    // 预先关掉的一直关着，由 calm() 统一恢复
    if !on {
        unsafe { let _ = RemovePropW(h, QUIET); }
        if calmed(h) { return true; }
    }
    let v = BOOL::from(on);
    let r = unsafe { DwmSetWindowAttribute(h, DWMWA_TRANSITIONS_FORCEDISABLED, &v as *const _ as _, 4) };
    let ok = r.is_ok();
    // 以管理员身份运行的窗口（任务管理器）不让我们改，请管理员助手代劳
    if r.is_err_and(|e| walled(e.code(), unsafe { IsWindow(Some(h)) }.as_bool())) {
        let id = h.0 as isize;
        let mut v = HIGH.lock().unwrap();
        if on == v.contains(&id) { return true; }
        v.retain(|x| *x != id);
        if !crate::admin::calm(id, on) { return false; }
        if on { v.push(id); }
        return true;
    }
    if on && ok && !calmed(h) {
        unsafe { let _ = SetPropW(h, QUIET, Some(HANDLE(1 as _))); }
    }
    ok
}
/// 是不是因为窗口权限更高才被拒绝：有的系统说「拒绝访问」，有的说「句柄无效」，而窗口明明还在
fn walled(e: windows::core::HRESULT, alive: bool) -> bool { alive && (e == E_ACCESSDENIED || e == E_HANDLE) }
/// 由管理员助手代为关掉系统过渡的窗口；其中一直照看着的（窗口不让我们打标记，只能记在这里）
static HIGH: Mutex<Vec<isize>> = Mutex::new(Vec::new());
static HIGH_CALM: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// 助手刚启动（或刚更新）：以前请它关的它已经恢复了，重新来过
pub fn helper_back() {
    HIGH.lock().unwrap().clear();
    let v = std::mem::take(&mut *HIGH_CALM.lock().unwrap());
    CALMED.lock().unwrap().0.retain(|x| !v.contains(&x.0));
    DULL.lock().unwrap().clear();
}
/// 离开作用域时必定恢复
struct Quiet(HWND);
impl Drop for Quiet { fn drop(&mut self) { if !prepped(self.0) { quiet(self.0, false); } } }
struct Fade(HWND);
impl Drop for Fade { fn drop(&mut self) { fade(self.0, false); } }

/// 藏起画布，放到所有窗口的最底下。不能只取消置顶：那样它会停在普通窗口的最前面，紧挨着主人刚用的窗口。
/// Win+D 收起时系统记下「这个窗口排在画布后面」，恢复时照着放回去，而画布正置顶播动画，窗口就跟着变成置顶，别的窗口再也盖不住它
pub(crate) fn park(h: HWND) { unsafe { let _ = SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_HIDEWINDOW); } }

/// 看得见的边框（不含阴影），与捕获的画面一致
pub fn frame(h: HWND) -> Option<Box4> {
    let mut r = RECT::default();
    unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32) }.ok()?;
    (r.right - r.left > 40 && r.bottom - r.top > 40).then_some(Box4 { l: r.left as f32, t: r.top as f32, r: r.right as f32, b: r.bottom as f32 })
}
fn there(h: HWND) -> bool { unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() } }
/// 已经从屏幕上消失。系统设置这类应用关闭时先被系统遮住、播它自己的缩小淡出，几十毫秒后才真正隐藏：
/// 一遮住就算消失，立刻把我们的画面盖上去，否则两种动画会叠在一起闪一下
fn gone(h: HWND) -> bool { !there(h) || tasks::cloaked(h) != 0 }
fn moving(h: HWND) -> bool {
    #[cfg(feature = "shot")]
    if !unsafe { GetPropW(h, w!("DeskGlaze.Test")) }.0.is_null() { return true; }
    let mut g = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    unsafe { GetGUIThreadInfo(GetWindowThreadProcessId(h, None), &mut g).is_ok() && g.flags.contains(GUI_INMOVESIZE) }
}
fn held() -> bool { unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 } }
fn pump() { unsafe { let mut m = MSG::default(); while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); } } }

/// 鼠标是否按在标题栏右侧的最小化 / 关闭按钮上。最大化按钮除外：它的系统动画要保留
pub fn on_buttons(h: HWND) -> bool {
    let mut p = POINT::default();
    unsafe { let _ = GetCursorPos(&mut p); }
    on_buttons_at(h, p)
}
pub fn on_buttons_at(h: HWND, p: POINT) -> bool {
    if !enabled(MINIMIZE | CLOSE) { return false; }
    let Some(f) = frame(h) else { return false };
    let s = unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
    let (x, y) = (p.x as f32, p.y as f32);
    x <= f.r && x >= f.r - 150.0 * s && y >= f.t && y <= f.t + 48.0 * s
}
/// 合并短时间内同一窗口的重复按压事件（WH_MOUSE_LL 与其他按压监听可能同时触发）
fn press_allowed(prev: (isize, u64), h: isize, now: u64) -> bool {
    !(prev.0 == h && now.wrapping_sub(prev.1) < 250)
}
pub fn allow_press(h: isize, now: u64) -> bool {
    thread_local! { static LAST: Cell<(isize, u64)> = const { Cell::new((0, 0)) }; }
    LAST.with(|c| {
        let ok = press_allowed(c.get(), h, now);
        if ok { c.set((h, now)); }
        ok
    })
}
pub fn allow_tray_press(h: isize, now: u64) -> bool {
    thread_local! { static LAST: Cell<(isize, u64)> = const { Cell::new((0, 0)) }; }
    LAST.with(|c| {
        let ok = press_allowed(c.get(), h, now);
        if ok { c.set((h, now)); }
        ok
    })
}
/// 按下的地方还可能是最小化 / 关闭按钮：问窗口自己。自绘标题栏多半答「客户区」，也算；
/// 明确答了标题栏、最大化按钮、菜单、边框的不算，免得白白打断正在播的动画
fn pressed(h: HWND) -> bool {
    let (mut p, mut r) = (POINT::default(), 0usize);
    unsafe {
        let _ = GetCursorPos(&mut p);
        SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), LPARAM(((p.y as i16 as i32) << 16 | (p.x as u16 as i32)) as isize), SMTO_ABORTIFHUNG, 30, Some(&mut r));
    }
    let mask = ACTIONS.load(Ordering::Relaxed);
    if mask & (MINIMIZE | CLOSE) != (MINIMIZE | CLOSE) {
        let Some(f) = frame(h) else { return false };
        let scale = unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
        if !button_enabled(r as u32, (f.r - p.x as f32) / scale, mask) { return false; }
    }
    !matches!(r as u32, HTCAPTION | HTSYSMENU | HTMENU | HTMAXBUTTON | HTHELP | HTLEFT..=HTBORDER)
}
/// 在标题栏按钮上按下了鼠标：备好画面，等着看是最小化还是关闭。
/// 问窗口「按在哪」可能要等对方几十毫秒，放到单独的线程去问：动画线程正在画别的窗口时一帧也不耽误
pub fn press_cmd(h: isize, s: Spot) {
    // 用键盘关的，鼠标在哪都一样
    if KEYED.swap(0, Ordering::Relaxed) == h { let _ = send(Cmd::Press(h, s)); return; }
    let ask = move || if pressed(hw(h)) { let _ = send(Cmd::Press(h, s)); };
    if std::thread::Builder::new().name("hit".into()).stack_size(64 * 1024).spawn(ask).is_err() { ask(); }
}
/// 多半马上要做动画（鼠标到了 Dock 上、切换窗口的界面打开了）：让动画线程先把显卡资源建好
pub fn warm() {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = unsafe { GetTickCount64() };
    if !ARMED.load(Ordering::Relaxed) || now.wrapping_sub(LAST.swap(now, Ordering::Relaxed)) < 1000 { return; }
    let _ = send(Cmd::Warm(0, None));
}
/// 没做成动画的原因记进日志，反馈问题时一看便知
fn skip(c: &Cmd, why: &str) -> Result<()> {
    miss(match c { Cmd::Min(..) => "最小化", Cmd::Close(..) => "关闭", Cmd::Press(..) => "标题栏按钮", Cmd::TrayHide(..) => "托盘收起", Cmd::Restore(..) => "还原", Cmd::Open(..) => "打开", _ => "拖动" }, hw(c.win()), why);
    Ok(())
}
fn miss(kind: &str, h: HWND, why: &str) { log(&format!("动画跳过（{kind}）: {why} [{}]", tasks::class_of(h))); }
/// 动画速度（百分比）
pub static SPEED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(100);
/// 自绘的菜单、提示一类：置顶、工具窗口、不能激活，或者没有最小化按钮
pub fn menuish(h: HWND) -> bool {
    let (ex, st) = (style(h) as u32, unsafe { GetWindowLongW(h, GWL_STYLE) } as u32);
    ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 || st & WS_MINIMIZEBOX.0 == 0
}
/// 普通的应用主窗口才做打开动画：有标题栏、可调大小、没有所有者
fn main_like_at(h: HWND, allow_topmost: bool) -> bool {
    unsafe {
        let st = GetWindowLongW(h, GWL_STYLE) as u32;
        st & WS_CAPTION.0 == WS_CAPTION.0 && st & WS_THICKFRAME.0 != 0 && !menuish(h) && (allow_topmost || style(h) as u32 & WS_EX_TOPMOST.0 == 0) && there(h) && tasks::cloaked(h) == 0 && GetWindow(h, GW_OWNER).unwrap_or_default().0.is_null()
    }
}
fn main_like(h: HWND) -> bool { main_like_at(h, false) }
/// 查找托盘图标所属进程当前可见且未最小化的最上层主窗口（用于点击托盘收起时的神奇效果）
pub fn visible_main(owner: isize) -> Option<isize> {
    if !ARMED.load(Ordering::Relaxed) { return None; }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hw(owner), Some(&mut pid)); }
    if pid == 0 { return None; }
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let (pid, out) = &mut *(lp.0 as *mut (u32, Option<isize>));
        let mut wpid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut wpid));
        if wpid == *pid && main_like(h) {
            *out = Some(h.0 as isize);
            return false.into();
        }
        true.into()
    }
    let mut ctx = (pid, None);
    unsafe { let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize)); }
    ctx.1
}

// ---------- 新窗口 ----------
// 等系统通知「有新窗口」时它早已显示，再藏起来重播就会看到两次。
// 系统自带的打开动画一旦开始，藏窗口也打断不了它，画面上仍会先弹一次。
// 所以分两步：窗口刚创建（或刚隐藏）、还没显示时，先关掉它的系统动画，并趁应用处理消息的空当提前藏好；
// 没能提前藏的，露面的瞬间立刻藏。都没赶上就不做我们的动画，保证只出现一次。

// 预藏窗口时就区分打开和还原，禁用的动作必须保持系统原状。
const MINIMIZE: u32 = 1;
const OPEN: u32 = 2;
const CLOSE: u32 = 4;
static ACTIONS: AtomicU32 = AtomicU32::new(MINIMIZE | OPEN | CLOSE);
fn enabled(action: u32) -> bool { ACTIONS.load(Ordering::Relaxed) & action != 0 }
fn action_mask(o: &crate::config::Opts) -> u32 {
    (o.genie_min as u32 * MINIMIZE) | (o.genie_open as u32 * OPEN) | (o.genie_close as u32 * CLOSE)
}
pub fn configure(o: &crate::config::Opts) {
    ACTIONS.store(action_mask(o), Ordering::Relaxed);
}

static ARMED: AtomicBool = AtomicBool::new(false);
static HUSH: AtomicU64 = AtomicU64::new(0);
static EYE: AtomicIsize = AtomicIsize::new(0);
/// 已藏住、还没开始动画的窗口：(窗口, 时间, 是否实际施加过 fade)
static HELD: Mutex<Vec<(isize, Instant, bool)>> = Mutex::new(Vec::new());
/// 还没显示、已关掉系统动画的窗口：(窗口, 何时创建或隐藏, 是否已提前藏好或遮罩, 是否实际施加过 fade, 对应 OPEN 或 MINIMIZE)
static PREP: Mutex<Vec<(isize, Instant, bool, bool, u32)>> = Mutex::new(Vec::new());
/// 这么久还没显示就不再等，恢复原样
const WAIT: Duration = Duration::from_secs(4);
const HOLD: Duration = Duration::from_millis(800);
/// 露面后超过这么久才轮到我们，就不再藏了
const LATE: u32 = 10;

const SHIELD_WAIT: Duration = Duration::from_millis(1200);
const SHIELD_PLAY: Duration = Duration::from_millis(2000);
const SHIELD_CLASS: PCWSTR = w!("DeskGlaze.Shield");

struct ShieldState {
    hwnd: isize,
    target: isize,
    rect: RECT,
    pending: Option<(u64, isize, RECT)>,
    until: Option<Instant>,
    gen: u64,
    shown_gen: u64,
    visible: bool,
}
static SHIELD: Mutex<ShieldState> = Mutex::new(ShieldState {
    hwnd: 0,
    target: 0,
    rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
    pending: None,
    until: None,
    gen: 0,
    shown_gen: 0,
    visible: false,
});

fn rect_covers(outer: RECT, inner: Box4) -> bool {
    inner.l >= outer.left as f32 - 2.0
        && inner.t >= outer.top as f32 - 2.0
        && inner.r <= outer.right as f32 + 2.0
        && inner.b <= outer.bottom as f32 + 2.0
}
fn shield_active(id: isize) -> bool {
    let st = SHIELD.lock().unwrap();
    st.target == id && st.visible && st.until.is_some_and(|u| Instant::now() < u)
}
fn shield_covers(id: isize, b: Box4) -> bool {
    let st = SHIELD.lock().unwrap();
    st.target == id && st.visible && st.until.is_some() && rect_covers(st.rect, b)
}
fn shield_take(id: isize) -> bool {
    let mut st = SHIELD.lock().unwrap();
    if st.target == id && st.visible && st.until.is_some() {
        st.until = Some(Instant::now() + SHIELD_PLAY);
        true
    } else {
        false
    }
}
fn send_shield(sh: isize, msg: u32, sync: bool, ms: u32, wp: usize, lp: isize) -> bool {
    if sh == 0 { return false; }
    unsafe {
        if sync {
            SendMessageTimeoutW(hw(sh), msg, WPARAM(wp), LPARAM(lp), SMTO_ABORTIFHUNG | SMTO_BLOCK, ms, None).0 != 0
        } else {
            PostMessageW(Some(hw(sh)), msg, WPARAM(wp), LPARAM(lp)).is_ok()
        }
    }
}
/// 让现在的遮罩失效；返回 (遮罩窗口, 是否要收起, 显示的是第几代)
fn shield_drop(st: &mut ShieldState) -> (isize, bool, u64) {
    st.gen = st.gen.wrapping_add(1);
    if let Some((_, hbmp, _)) = st.pending.take() {
        unsafe { let _ = DeleteObject(HGDIOBJ(hbmp as _)); }
    }
    st.target = 0;
    st.until = None;
    (st.hwnd, st.visible, st.shown_gen)
}
fn shield_down(id: isize, sync: bool) {
    let (sh, need_hide, shown_gen) = {
        let mut st = SHIELD.lock().unwrap();
        if id != 0 && st.target != id { return; }
        shield_drop(&mut st)
    };
    if need_hide {
        let (wp, lp) = if sync { (0, 0) } else { (shown_gen as usize, 1) };
        send_shield(sh, WM_SHIELD_HIDE, sync, 100, wp, lp);
    }
}
fn shield_tick() -> bool {
    // 判断到期和失效在同一把锁里，免得撤掉别的线程刚续期的遮罩
    let (sh, need_hide, shown_gen) = {
        let mut st = SHIELD.lock().unwrap();
        match st.until {
            Some(u) if Instant::now() >= u => shield_drop(&mut st),
            Some(_) => return true,
            None => return false,
        }
    };
    if need_hide { send_shield(sh, WM_SHIELD_HIDE, false, 100, shown_gen as usize, 1); }
    false
}
struct ShieldGuard(isize, bool);
impl Drop for ShieldGuard {
    fn drop(&mut self) { if self.1 { shield_down(self.0, true); } }
}
/// 窗口外面多留一圈（左右、上、下）给阴影，但不伸出工作区：外面是顶栏和 Dock，拍进去会叠出两层
fn pad(r: RECT, (x, t, b): (i32, i32, i32), work: RECT) -> RECT {
    RECT {
        left: r.left.min((r.left - x).max(work.left)),
        top: r.top.min((r.top - t).max(work.top)),
        right: r.right.max((r.right + x).min(work.right)),
        bottom: r.bottom.max((r.bottom + b).min(work.bottom)),
    }
}
/// 遮罩放在谁后面：所有置顶窗口的最下面。压得住普通窗口，又不盖住 Dock、顶栏。盖住的话，
/// 动画期间它们是一张不动的截图，撤掉时会闪一下。目标自己就是置顶窗口时只能放到最上面
pub fn shield_after(sh: HWND, target: isize) -> HWND {
    let top = |h: HWND| style(h) as u32 & WS_EX_TOPMOST.0 != 0;
    if target == 0 || top(hw(target)) { return HWND_TOPMOST; }
    let (mut at, mut h) = (HWND_TOPMOST, unsafe { GetTopWindow(None) }.ok());
    // 遍历途中层级可能变化，限制次数以免兜圈
    for _ in 0..1000 {
        let Some(w) = h.filter(|w| top(*w)) else { break };
        if w != sh { at = w; }
        h = unsafe { GetWindow(w, GW_HWNDNEXT) }.ok();
    }
    at
}
fn expected_rect(h: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        let m = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let has_mi = GetMonitorInfoW(m, &mut mi).as_bool();
        if IsIconic(h).as_bool() {
            let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut wp).is_err() { return None; }
            if wp.flags.contains(WPF_RESTORETOMAXIMIZED) {
                if !has_mi { return None; }
                r = mi.rcWork;
            } else {
                r = wp.rcNormalPosition;
                if has_mi {
                    let (dx, dy) = (mi.rcWork.left - mi.rcMonitor.left, mi.rcWork.top - mi.rcMonitor.top);
                    r.left += dx; r.right += dx; r.top += dy; r.bottom += dy;
                }
            }
        } else if GetWindowRect(h, &mut r).is_err() {
            return None;
        }
        if r.right - r.left <= 40 || r.bottom - r.top <= 40 { return None; }
        let (mut dx, mut dy) = (0u32, 0u32);
        let dpi = if windows::Win32::UI::HiDpi::GetDpiForMonitor(m, windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            dx
        } else {
            GetDpiForWindow(h)
        };
        let s = dpi.max(96) as f32 / 96.0;
        let (px, pt, pb) = ((28.0 * s) as i32, (18.0 * s) as i32, (36.0 * s) as i32);
        let sc = screen();
        let p = pad(r, (px, pt, pb), if has_mi { mi.rcWork } else { sc });
        let out = RECT { left: p.left.max(sc.left), top: p.top.max(sc.top), right: p.right.min(sc.right), bottom: p.bottom.min(sc.bottom) };
        (out.right > out.left && out.bottom > out.top).then_some(out)
    }
}
fn shield_up(id: isize) -> bool {
    let Some(r) = expected_rect(hw(id)) else { return false };
    let (sh, need_hide) = {
        let mut st = SHIELD.lock().unwrap();
        if st.hwnd == 0 { return false; }
        if st.target == id && st.visible && st.until.is_some() && st.rect == r {
            st.until = Some(Instant::now() + SHIELD_WAIT);
            return true;
        }
        (st.hwnd, st.visible)
    };
    if need_hide {
        if !send_shield(sh, WM_SHIELD_HIDE, true, 100, 0, 0) { return false; }
        if !crate::pace::flush() { return false; }
    }
    let Some(hbmp) = snap(r) else { return false };
    shield_put(id, r, hbmp)
}
/// 拍下屏幕上的一块
fn snap(r: RECT) -> Option<isize> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    unsafe {
        let sdc = GetDC(None);
        if sdc.0.is_null() { return None; }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(sdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let Ok(bmp) = bmp else { ReleaseDC(None, sdc); return None; };
        let mdc = CreateCompatibleDC(Some(sdc));
        if mdc.0.is_null() {
            let _ = DeleteObject(bmp.into());
            ReleaseDC(None, sdc);
            return None;
        }
        let old = SelectObject(mdc, bmp.into());
        let ok = BitBlt(mdc, 0, 0, w, h, Some(sdc), r.left, r.top, SRCCOPY).is_ok();
        let _ = GdiFlush();
        SelectObject(mdc, old);
        let _ = DeleteDC(mdc);
        ReleaseDC(None, sdc);
        if !ok { let _ = DeleteObject(bmp.into()); return None; }
        Some(bmp.0 as isize)
    }
}
/// 把拍好的画面盖上去，画面归这里管
fn shield_put(id: isize, r: RECT, hbmp: isize) -> bool {
    let sh = SHIELD.lock().unwrap().hwnd;
    let my_gen = {
        let mut st = SHIELD.lock().unwrap();
        st.gen = st.gen.wrapping_add(1);
        let g = st.gen;
        if let Some((_, old, _)) = st.pending.replace((g, hbmp, r)) {
            unsafe { let _ = DeleteObject(HGDIOBJ(old as _)); }
        }
        st.target = id;
        st.rect = r;
        st.until = Some(Instant::now() + SHIELD_WAIT);
        g
    };
    let sent = send_shield(sh, WM_SHIELD_SHOW, true, 150, 0, 0);
    let mut need_hide = false;
    let ok = {
        let mut st = SHIELD.lock().unwrap();
        if sent && st.gen == my_gen && st.shown_gen == my_gen && st.target == id && st.visible {
            true
        } else {
            if st.pending.as_ref().is_some_and(|p| p.0 == my_gen) {
                if let Some((_, old, _)) = st.pending.take() {
                    unsafe { let _ = DeleteObject(HGDIOBJ(old as _)); }
                }
            }
            if st.gen == my_gen {
                st.gen = st.gen.wrapping_add(1);
                st.target = 0;
                st.until = None;
            }
            need_hide = st.visible && st.shown_gen == my_gen;
            false
        }
    };
    if !ok {
        if need_hide { send_shield(sh, WM_SHIELD_HIDE, false, 100, my_gen as usize, 1); }
        return false;
    }
    if !crate::pace::flush() {
        shield_down(id, false);
        return false;
    }
    let tid = EYE_TID.load(Ordering::Relaxed);
    if tid != 0 { unsafe { let _ = PostThreadMessageW(tid, EYE_TICK, WPARAM(0), LPARAM(0)); } }
    true
}
/// 新窗口刚创建、还没露面时拍下的背后画面：(窗口, 图, 范围, 何时)。
/// 应用露面时常常正忙，藏不了它，而系统会先画出一块底色：这段空当用它盖住
static PLATE: Mutex<Option<(isize, isize, RECT, Instant)>> = Mutex::new(None);
fn plate_swap(n: Option<(isize, isize, RECT, Instant)>) {
    if let Some(o) = std::mem::replace(&mut *PLATE.lock().unwrap(), n) { unsafe { let _ = DeleteObject(HGDIOBJ(o.1 as _)); } }
}
fn plate_drop(id: isize) {
    let mine = PLATE.lock().unwrap().is_some_and(|p| p.0 == id);
    if mine { plate_swap(None); }
}
/// 窗口刚创建：有画面在飞时不拍，会把它们拍进去
fn plate_make(id: isize) {
    if FLYING.load(Ordering::Relaxed) != 0 || SHIELD.lock().unwrap().until.is_some() { return; }
    let Some(r) = expected_rect(hw(id)) else { return };
    if let Some(b) = snap(r) { plate_swap(Some((id, b, r, Instant::now()))); }
}
/// 窗口露面了却藏不了：先盖住。露面的位置和拍的时候对不上就算了
fn plate_use(id: isize) -> bool {
    let p = { let mut p = PLATE.lock().unwrap(); if p.is_some_and(|p| p.0 == id) { p.take() } else { None } };
    let Some((_, b, r, _)) = p else { return false };
    let free = { let s = SHIELD.lock().unwrap(); s.hwnd != 0 && s.until.is_none() };
    if !free || FLYING.load(Ordering::Relaxed) != 0 || expected_rect(hw(id)) != Some(r) {
        unsafe { let _ = DeleteObject(HGDIOBJ(b as _)); }
        return false;
    }
    shield_put(id, r, b)
}
/// 一直没露面的不留着；返回还有没有
fn plate_tick() -> bool {
    let old = PLATE.lock().unwrap().map(|p| p.3.elapsed() > WAIT);
    if old == Some(true) { plate_swap(None); }
    old == Some(false)
}
unsafe extern "system" fn shield_proc(sh: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_SHIELD_SHOW => {
            let item = {
                let mut st = SHIELD.lock().unwrap();
                match st.pending.take() {
                    Some((pg, hbmp, r)) if pg == st.gen => Some((pg, hbmp, r)),
                    Some((_, hbmp, _)) => {
                        let _ = DeleteObject(HGDIOBJ(hbmp as _));
                        None
                    }
                    None => None,
                }
            };
            if let Some((pg, hbmp, r)) = item {
                let sdc = GetDC(None);
                let mdc = CreateCompatibleDC(Some(sdc));
                let mut ok = false;
                if !sdc.0.is_null() && !mdc.0.is_null() {
                    let old = SelectObject(mdc, HGDIOBJ(hbmp as _));
                    let (pt_dst, sz, pt_src) = (POINT { x: r.left, y: r.top }, SIZE { cx: r.right - r.left, cy: r.bottom - r.top }, POINT { x: 0, y: 0 });
                    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: 0 };
                    let ulw = UpdateLayeredWindow(sh, Some(sdc), Some(&pt_dst), Some(&sz), Some(mdc), Some(&pt_src), COLORREF(0), Some(&blend), ULW_ALPHA).is_ok();
                    SelectObject(mdc, old);
                    if ulw {
                        let target = SHIELD.lock().unwrap().target;
                        let put = |z| SetWindowPos(sh, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW).is_ok();
                        // 找到的那个窗口可能刚好关了，或者刚取消置顶
                        ok = put(shield_after(sh, target)) && style(sh) as u32 & WS_EX_TOPMOST.0 != 0 || put(HWND_TOPMOST);
                    }
                }
                if !mdc.0.is_null() { let _ = DeleteDC(mdc); }
                if !sdc.0.is_null() { ReleaseDC(None, sdc); }
                let _ = DeleteObject(HGDIOBJ(hbmp as _));
                if ok {
                    let mut st = SHIELD.lock().unwrap();
                    if st.gen == pg {
                        st.shown_gen = pg;
                        st.visible = true;
                    } else {
                        drop(st);
                        let _ = ShowWindow(sh, SW_HIDE);
                    }
                }
            }
            LRESULT(0)
        }
        WM_SHIELD_HIDE => {
            let hide = {
                let mut st = SHIELD.lock().unwrap();
                if lp.0 != 0 && st.shown_gen != wp.0 as u64 {
                    false
                } else {
                    st.visible = false;
                    true
                }
            };
            if hide { let _ = ShowWindow(sh, SW_HIDE); }
            LRESULT(0)
        }
        _ => DefWindowProcW(sh, msg, wp, lp),
    }
}

pub fn arm(on: bool) {
    let t = EYE_TID.load(Ordering::Relaxed);
    // 界面每秒来一次：有提前藏好的窗口时顺便叫眼线程核对一遍
    if t != 0 && PREP.lock().unwrap().iter().any(|x| x.2) { unsafe { let _ = PostThreadMessageW(t, EYE_SWEEP, WPARAM(0), LPARAM(0)); } }
    if ARMED.swap(on, Ordering::SeqCst) == on { return; }
    mouse_look();
    // 能不能做动画变了：要不要听鼠标也跟着变
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_LOOK, WPARAM(0), LPARAM(0)); } }
}
/// 刚点过托盘右键：随后出现的窗口多半是菜单
pub fn hush() { HUSH.store(unsafe { GetTickCount64() } + 1500, Ordering::Relaxed); }
/// 本进程窗口激活/失焦时刷新原始输入订阅，避免同进程键盘 Raw Input 屏蔽 WH_KEYBOARD_LL
pub fn sync_focus() {
    let t = EYE_TID.load(Ordering::Relaxed);
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_LOOK, WPARAM(0), LPARAM(0)); } }
}
/// 眼线程的编号，以及叫它挂上、摘下系统事件钩子的消息（钩子只能由挂它的线程摘）
static EYE_TID: AtomicU32 = AtomicU32::new(0);
const EYE_ON: u32 = WM_APP + 1;
const EYE_OFF: u32 = WM_APP + 2;
const EYE_LOOK: u32 = WM_APP + 3;
const EYE_SWEEP: u32 = WM_APP + 4;
const EYE_TICK: u32 = WM_APP + 5;
const WM_SHIELD_SHOW: u32 = WM_APP + 6;
const WM_SHIELD_HIDE: u32 = WM_APP + 7;
const EYE_HOVER: u32 = WM_APP + 8;
const EYE_PRESS: u32 = WM_APP + 9;
/// 上次把鼠标位置告诉眼线程的时间
static MOVED: AtomicU32 = AtomicU32::new(0);
/// 兜底监听标题栏右上角左键按下：部分自绘标题栏框架（如 GPUI）会吞掉 WM_NCLBUTTONDOWN 而不调 SetCapture，
/// 收不到 EVENT_SYSTEM_CAPTURESTART。回调不等待锁或其他线程，不做同步窗口查询。
unsafe extern "system" fn mouse_ll(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && lp.0 != 0 && BAR_EDGES.load(Ordering::Relaxed) {
        match wp.0 as u32 {
            WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                crate::bar::edge::pointer((*(lp.0 as *const MSLLHOOKSTRUCT)).pt, wp.0 != WM_MOUSEMOVE as usize);
            }
            _ => {}
        }
    }
    if code == HC_ACTION as i32 && lp.0 != 0 && DESKTOP_CLICKS.load(Ordering::Relaxed)
        && matches!(wp.0 as u32, WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN) {
        crate::desk::mouse(wp.0 as u32, &*(lp.0 as *const MSLLHOOKSTRUCT));
    }
    // 鼠标在动：每隔几十毫秒把位置告诉眼线程，停到标题栏按钮上就提前取画面，手再快也赶得上。
    // 这里只读两个数、发一条消息，不能拖慢鼠标
    if code >= 0 && wp.0 == WM_MOUSEMOVE as usize && lp.0 != 0 && HOVER.load(Ordering::Relaxed) && ARMED.load(Ordering::Relaxed) {
        let m = &*(lp.0 as *const MSLLHOOKSTRUCT);
        if m.time.wrapping_sub(MOVED.load(Ordering::Relaxed)) >= 40 {
            MOVED.store(m.time, Ordering::Relaxed);
            let t = EYE_TID.load(Ordering::Relaxed);
            if t != 0 { let _ = PostThreadMessageW(t, EYE_HOVER, WPARAM(m.pt.x as u32 as usize), LPARAM(m.pt.y as isize)); }
        }
    }
    if code >= 0 && wp.0 == WM_LBUTTONDOWN as usize && ARMED.load(Ordering::Relaxed) && lp.0 != 0 && enabled(MINIMIZE | CLOSE) {
        let pt = (*(lp.0 as *const MSLLHOOKSTRUCT)).pt;
        let t = EYE_TID.load(Ordering::Relaxed);
        if t != 0 { let _ = PostThreadMessageW(t, EYE_PRESS, WPARAM(pt.x as u32 as usize), LPARAM(pt.y as isize)); }
    }
    CallNextHookEx(None, code, wp, lp)
}
/// 低级鼠标钩子单独用一个线程：全系统的鼠标移动都要等它返回，不能和会等别的窗口回话的眼线程放在一起
static MOUSE_TID: AtomicU32 = AtomicU32::new(0);
static DESKTOP_CLICKS: AtomicBool = AtomicBool::new(false);
static BAR_EDGES: AtomicBool = AtomicBool::new(false);

/// 仅在有收起的顶栏等待悬停时复用现有鼠标监听。
pub(crate) fn bar_edges(on: bool) {
    if BAR_EDGES.swap(on, Ordering::SeqCst) == on { return; }
    if on { mouse_watch(); }
    mouse_look();
}

/// 桌面和窗口动画共用一个鼠标钩子，任一功能单独开启时也能工作。
pub fn desktop_clicks(on: bool) {
    if cfg!(feature = "shot") || DESKTOP_CLICKS.swap(on, Ordering::SeqCst) == on { return; }
    if on { mouse_watch(); }
    mouse_look();
}
/// 鼠标停到标题栏按钮上时提前取画面。Windows 10 上取画面要让窗口自己重画一遍，只是路过就不打扰它
static HOVER: AtomicBool = AtomicBool::new(false);
/// 鼠标现在停在哪：停在别人窗口的最小化 / 关闭按钮一带就叫动画线程预热
unsafe fn title_pointer(p: POINT, down: bool) {
    thread_local! { static LAST: Cell<(isize, u32)> = const { Cell::new((0, 0)) }; }
    if !ARMED.load(Ordering::Relaxed) { return; }
    let hit = WindowFromPoint(p);
    if hit.0.is_null() { return; }
    let root = GetAncestor(hit, GA_ROOT);
    if root.0.is_null() || crate::taskbar::pid_of(root) == std::process::id() || menuish(root) || !on_buttons_at(root, p) { return; }
    if down { press(root); return; }
    // 还停在同一个窗口上：隔一会儿续一次，画面不至于过期
    let (id, now) = (root.0 as isize, GetTickCount());
    if LAST.get().0 == id && now.wrapping_sub(LAST.get().1) < 400 { return; }
    LAST.set((id, now));
    let _ = send(Cmd::Warm(id, None));
}
fn mouse_look() {
    let t = MOUSE_TID.load(Ordering::SeqCst);
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_LOOK, WPARAM(0), LPARAM(0)); } }
}
fn mouse_watch() {
    #[cfg(feature = "shot")]
    if crate::shot::real().is_none() { return; }
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(start_mouse_watch);
}
fn start_mouse_watch() {
    let _ = std::thread::Builder::new().name("mouse".into()).stack_size(128 * 1024).spawn(|| unsafe {
        // 全系统的鼠标移动都等着它：处理器忙的时候也要先轮到它，不然鼠标会一顿一顿的
        let _ = windows::Win32::System::Threading::SetThreadPriority(windows::Win32::System::Threading::GetCurrentThread(), windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST);
        let mut m = MSG::default();
        // 先有消息队列，别人才能发消息过来
        let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
        MOUSE_TID.store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::SeqCst);
        HOVER.store(!crate::sys::win10(), Ordering::Relaxed);
        let mut hook: Option<HHOOK> = None;
        loop {
            let on = ARMED.load(Ordering::SeqCst) || DESKTOP_CLICKS.load(Ordering::SeqCst) || BAR_EDGES.load(Ordering::SeqCst);
            if on && hook.is_none() {
                hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll), None, 0).ok();
            } else if !on {
                if let Some(k) = hook.take() { let _ = UnhookWindowsHookEx(k); }
            }
            if !GetMessageW(&mut m, None, 0, 0).as_bool() { break; }
        }
        if let Some(k) = hook { let _ = UnhookWindowsHookEx(k); }
    });
}
/// 关掉了打开动画：摘下钩子。否则全系统每个窗口、控件的创建销毁显示隐藏都会白白叫醒眼线程
pub fn blind() {
    arm(false);
    let t = EYE_TID.load(Ordering::Relaxed);
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_OFF, WPARAM(0), LPARAM(0)); } }
}
pub fn eye(ui: HWND) {
    if EYE.swap(ui.0 as isize, Ordering::Relaxed) != 0 {
        let t = EYE_TID.load(Ordering::Relaxed);
        if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_ON, WPARAM(0), LPARAM(0)); } }
        return;
    }
    mouse_watch();
    let _ = std::thread::Builder::new().name("eye".into()).stack_size(256 * 1024).spawn(|| unsafe {
        let _ = windows::Win32::System::Threading::SetThreadPriority(windows::Win32::System::Threading::GetCurrentThread(), windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST);
        let _ = RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(shield_proc), lpszClassName: SHIELD_CLASS, ..Default::default() });
        if let Ok(sh) = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST, SHIELD_CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, None, None) {
            let on = BOOL::from(true);
            let _ = DwmSetWindowAttribute(sh, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as _, 4);
            SHIELD.lock().unwrap().hwnd = sh.0 as isize;
        }
        // 「揭开遮罩」单独挂一个：两段之间隔着位置变化等极频繁的事件，不能连成一段
        type Hook = unsafe extern "system" fn(HWINEVENTHOOK, u32, HWND, i32, i32, u32, u32);
        let watch = || {
            let v: [(u32, u32, Hook); 6] = [
                (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, born),
                (EVENT_OBJECT_UNCLOAKED, EVENT_OBJECT_UNCLOAKED, born),
                (EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZEEND, born),
                (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, front),
                (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZESTART, shrunk),
                (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND, moved),
            ];
            v.map(|(a, b, f)| SetWinEventHook(a, b, None, Some(f), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS))
        };
        let mut hook = watch();
        // 只用来收原始鼠标输入、从不显示的窗口
        SINK.store(CreateWindowExW(Default::default(), crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).unwrap_or_default().0 as isize, Ordering::Relaxed);
        let mut m = MSG::default();
        // 先让消息队列建好，再公布线程号
        let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
        EYE_TID.store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::Relaxed);
        tune(GetForegroundWindow());
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.hwnd.0.is_null() && m.message == EYE_ON {
                if hook[0].0.is_null() { hook = watch(); }
                let disabled: Vec<_> = PREP.lock().unwrap().extract_if(.., |x| !enabled(x.4)).collect();
                for (id, _, _, faded, _) in disabled {
                    shield_down(id, false);
                    plate_drop(id);
                    release_or_defer(id, faded);
                }
                tune(GetForegroundWindow());
            } else if m.hwnd.0.is_null() && m.message == EYE_LOOK {
                tune(GetForegroundWindow());
            } else if m.hwnd.0.is_null() && m.message == EYE_TICK {
                tick();
            } else if m.hwnd.0.is_null() && m.message == EYE_SWEEP {
                sweep();
            } else if m.hwnd.0.is_null() && matches!(m.message, EYE_HOVER | EYE_PRESS) {
                if GetTickCount().wrapping_sub(m.time) < 100 {
                    title_pointer(POINT { x: m.wParam.0 as u32 as i32, y: m.lParam.0 as i32 }, m.message == EYE_PRESS);
                }
            } else if m.message == WM_INPUT {
                click(HRAWINPUT(m.lParam.0 as _));
                DispatchMessageW(&m);
            } else if m.hwnd.0.is_null() && m.message == EYE_OFF {
                listen(false);
                keys(false);
                for k in hook.iter_mut().filter(|k| !k.0.is_null()) { let _ = windows::Win32::UI::Accessibility::UnhookWinEvent(*k); *k = HWINEVENTHOOK::default(); }
                shield_down(0, false);
                plate_swap(None);
                // 不再收得到「显示了」「销毁了」：正照看着的窗口全部恢复原样
                let v = std::mem::take(&mut *PREP.lock().unwrap());
                for (id, _, _, faded, _) in v { release_or_defer(id, faded); }
            } else if m.message == WM_TIMER {
                let mut v = HELD.lock().unwrap();
                // 只看一次时间：分两次看，刚好在中间到期的会既不保留也不恢复
                let now = Instant::now();
                let due = |x: &(isize, Instant, bool)| now.saturating_duration_since(x.1) > HOLD;
                let old: Vec<(isize, Instant, bool)> = v.iter().filter(|x| due(x)).copied().collect();
                v.retain(|x| !due(x));
                let mut keep = Vec::new();
                drop(v);
                for (h, t, faded) in old {
                    shield_down(h, false);
                    if !faded || !IsWindow(Some(hw(h))).as_bool() || awake(hw(h), 5) {
                        if faded { fade(hw(h), false); }
                        quiet(hw(h), false);
                    } else {
                        keep.push((h, t, faded));
                    }
                }
                let idle = {
                    let mut v = HELD.lock().unwrap();
                    v.extend(keep);
                    v.is_empty()
                };
                let sh_left = shield_tick();
                let (waiting, slow, stood, plate) = (early(), patient(), usher(), plate_tick());
                if !plate && !waiting && !slow && !stood && !sh_left && idle { let _ = KillTimer(None, m.wParam.0); TICK.store(0, Ordering::Relaxed); }
            } else { DispatchMessageW(&m); }
        }
    });
}
static TICK: AtomicUsize = AtomicUsize::new(0);
/// 眼线程的定时器：只在有窗口要照看时开着
fn tick() { if TICK.load(Ordering::Relaxed) == 0 { TICK.store(unsafe { SetTimer(None, 0, 10, None) }, Ordering::Relaxed); } }
/// 在眼线程上立即恢复窗口原样；若它暂未响应且被淡出过，交给 HELD 定时器稍后重试
fn release_or_defer(id: isize, faded: bool) {
    let h = hw(id);
    if !faded || !unsafe { IsWindow(Some(h)) }.as_bool() || awake(h, 5) {
        if faded { fade(h, false); }
        quiet(h, false);
        return;
    }
    {
        let mut v = HELD.lock().unwrap();
        match v.iter_mut().find(|x| x.0 == id) {
            Some(x) => x.2 = true,
            None => v.push((id, Instant::now(), true)),
        }
    }
    tick();
}
/// 窗口处于「未显示」或「已最小化」状态时，点击托盘图标还原前都可以提前隐藏并接管展开动效
fn can_prep(visible: bool, iconic: bool) -> bool { !visible || iconic }
/// 用户即将左键点击托盘图标：在把点击交给对方程序之前，先把它仍在 PREP 里的（或 DeskGlaze 启动前就已藏在托盘 / 最小化的）
/// 主窗口提前藏好，避免重新 ShowWindow / SW_RESTORE 时先闪一帧或漏掉打开动画。返回是否预藏了窗口。
pub fn prep_hwnd(owner: isize) -> bool {
    if !ARMED.load(Ordering::Relaxed) || visible_main(owner).is_some() { return false; }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hw(owner), Some(&mut pid)); }
    if pid == 0 { return false; }
    prep_pid(pid)
}
fn exe_matches(proc_path: &str, want: &str) -> bool {
    if proc_path.eq_ignore_ascii_case(want) || tasks::steady(proc_path).eq_ignore_ascii_case(&tasks::steady(want)) { return true; }
    !want.contains(['\\', '/']) && std::path::Path::new(proc_path).file_name().and_then(|s| s.to_str()).is_some_and(|n| n.eq_ignore_ascii_case(want))
}
/// 可能是应用主窗口的预备候选：排除不可调大小、置顶、工具窗口及无标题的内部隐藏辅助窗口（如 Chromium 的 Chrome_WidgetWin_0），
/// 避免给不会显示出来的辅助窗口误挂 DeskGlaze.Shield 遮住真实主窗口。
unsafe fn prep_candidate(h: HWND) -> bool {
    enabled(if IsIconic(h).as_bool() { MINIMIZE } else { OPEN }) && can_prep(IsWindowVisible(h).as_bool(), IsIconic(h).as_bool())
        && maybe_main(h)
        && (GetWindowLongW(h, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0)
        && !menuish(h)
        && style(h) as u32 & WS_EX_TOPMOST.0 == 0
        && GetWindowTextLengthW(h) > 0 && !crate::compat::native(h)
}
/// 用户点击 Dock / 菜单启动某个程序：若该程序已有进程在运行且主窗口藏在托盘或最小化，
/// 提前遮罩/隐藏它，避免单实例唤醒时走 LateVeil 而偶发闪一帧完整界面。
pub fn prep_exe(exe: &str) -> bool {
    if !ARMED.load(Ordering::Relaxed) || exe.is_empty() { return false; }
    let mut seen: Vec<u32> = Vec::new();
    let mut pids: Vec<u32> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let (want, seen, pids) = &mut *(lp.0 as *mut (&str, Vec<u32>, Vec<u32>));
        if prep_candidate(h) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && !seen.contains(&pid) {
                seen.push(pid);
                if tasks::exe_of(pid).is_some_and(|p| exe_matches(&p, want)) {
                    pids.push(pid);
                }
            }
        }
        true.into()
    }
    let mut ctx = (exe, std::mem::take(&mut seen), std::mem::take(&mut pids));
    unsafe { let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize)); }
    let pids = ctx.2;
    let mut touched = false;
    for pid in pids { touched |= prep_pid(pid); }
    touched
}
/// 几个候选窗口里最像主窗口的：最大的那个，一样大时取排在最前的。
/// 遮罩全局只有一块，谁都铺的话后面的会抢走前面的：微信另有一个 190×212、从不显示的辅助窗口，
/// 遮罩落在它那里，主窗口露面后中央就盖着一小块背景，自己的动画也没了
fn lead_of(v: &[(isize, i64)]) -> Option<isize> { v.iter().rev().max_by_key(|x| x.1).map(|x| x.0) }
/// 窗口 id 露面了，遮罩却是替同一程序另一个还没露面的窗口预备的：猜错了，马上撤，不能盖在它上面
fn shield_yield(id: isize) {
    let t = { let s = SHIELD.lock().unwrap(); if s.until.is_some() { s.target } else { 0 } };
    if t == 0 || t == id { return; }
    // 正在播动画的窗口已经不在 PREP 里，它的遮罩不能动
    if !PREP.lock().unwrap().iter().any(|x| x.0 == t) || shown(hw(t)) && !unsafe { IsIconic(hw(t)) }.as_bool() { return; }
    if crate::taskbar::pid_of(hw(t)) == crate::taskbar::pid_of(hw(id)) && maybe_main(hw(id)) { shield_down(t, false); }
}
fn prep_pid(pid: u32) -> bool {
    let mut targets: Vec<isize> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
        let (pid, out) = &mut *(lp.0 as *mut (u32, Vec<isize>));
        let mut wpid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut wpid));
        if wpid == *pid && prep_candidate(h) {
            out.push(h.0 as isize);
        }
        true.into()
    }
    let mut ctx = (pid, std::mem::take(&mut targets));
    unsafe { let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize)); }
    let targets = ctx.1;
    let lead = lead_of(&targets.iter().map(|id| (*id, expected_rect(hw(*id)).map_or(0, |r| (r.right - r.left) as i64 * (r.bottom - r.top) as i64))).collect::<Vec<_>>());
    let mut touched = false;
    for id in targets {
        let h = hw(id);
        let action = if unsafe { IsIconic(h) }.as_bool() { MINIMIZE } else { OPEN };
        if !enabled(action) { continue; }
        let already_faded = PREP.lock().unwrap().iter().find(|x| x.0 == id).is_some_and(|x| x.3);
        // 有画面在飞时拍背景遮罩会把它们拍进去：藏得住的窗口就只藏、不铺遮罩
        let shielded = if lead == Some(id) && needs_shield(h) && (FLYING.load(Ordering::Relaxed) == 0 || stripper(h) || layered(h)) { shield_up(id) } else { false };
        let is_strip = stripper(h);
        let mut faded = already_faded && veiled(h);
        if shielded || faded {
            let _ = quiet(h, true);
        }
        if !faded && !is_strip && !layered(h) && awake(h, 60) {
            let _ = quiet(h, true);
            faded = fade(h, true);
        }
        let ok = shielded || faded;
        if ok {
            let mut v = PREP.lock().unwrap();
            match v.iter_mut().find(|x| x.0 == id) {
                Some(x) => { x.1 = Instant::now(); x.2 = true; x.3 = faded; x.4 = action; }
                None => v.push((id, Instant::now(), true, faded, action)),
            }
            touched = true;
        }
    }
    if touched {
        let tid = EYE_TID.load(Ordering::Relaxed);
        if tid != 0 { unsafe { let _ = PostThreadMessageW(tid, EYE_TICK, WPARAM(0), LPARAM(0)); } }
    }
    touched
}
/// 对方线程此刻能马上处理消息
fn awake(h: HWND, ms: u32) -> bool { unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_BLOCK, ms, None).0 != 0 } }
/// 趁窗口还没显示、应用又恰好在处理消息，提前藏好；返回还有没有要等的
fn early() -> bool {
    // 没等到「销毁了」的通知就消失的窗口不再留着
    let v = { let mut v = PREP.lock().unwrap(); v.retain(|x| unsafe { IsWindow(Some(hw(x.0))) }.as_bool()); v.clone() };
    let mut left = false;
    for (id, t, done, _faded, _) in v {
        let h = hw(id);
        let iconic = unsafe { IsIconic(h) }.as_bool();
        // 已经藏好的一直留到它露面：收在托盘里的应用（ChatGPT、飞书）隔多久再打开都接得住。
        // 万一漏掉了「显示了」的通知，由 sweep() 兜底放出来
        if !can_prep(shown(h), iconic) || done { continue; }
        // 系统的收起动画还在播，等它播完再藏
        if Instant::now() < t { left = true; continue; }
        if t.elapsed() > WAIT {
            // 最小化的窗口一直没能藏住（自带透明效果、应用没响应）：放手，还原时照旧由系统来播
            if iconic {
                PREP.lock().unwrap().retain(|x| x.0 != id);
                quiet(h, false);
                let mut d = DULL.lock().unwrap();
                if !d.contains(&id) { d.push(id); }
            }
            continue;
        }
        left = true;
        if done || stripper(h) || !maybe_main(h) || menuish(h) || layered(h) || !awake(h, 4) || unsafe { !can_prep(shown(h), IsIconic(h).as_bool()) } { continue; }
        if fade(h, true) {
            let mut v = PREP.lock().unwrap();
            match v.iter_mut().find(|x| x.0 == id) { Some(x) => { x.2 = true; x.3 = true; }, None => { drop(v); fade(h, false); } }
        }
    }
    left
}
/// 兜底：提前藏好的窗口已经露面，却连续两次（约两秒）都没人接手，说明漏掉了通知，立即恢复原样
fn sweep() {
    static SEEN: Mutex<Vec<isize>> = Mutex::new(Vec::new());
    let now: Vec<(isize, bool)> = PREP.lock().unwrap().iter().filter(|x| x.2 && shown(hw(x.0)) && !unsafe { IsIconic(hw(x.0)) }.as_bool()).map(|x| (x.0, x.3)).collect();
    let mut seen = SEEN.lock().unwrap();
    for (id, faded) in &now {
        if seen.contains(id) {
            PREP.lock().unwrap().retain(|x| x.0 != *id);
            shield_down(*id, false);
            release_or_defer(*id, *faded);
            miss("打开", hw(*id), "没收到窗口显示的通知，已恢复原样");
        }
    }
    *seen = now.into_iter().map(|x| x.0).collect();
}
/// 可能是应用主窗口：顶层、有标题栏、没有所有者
fn maybe_main(h: HWND) -> bool {
    let st = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
    st & WS_CHILD.0 == 0 && st & WS_CAPTION.0 == WS_CAPTION.0 && style(h) as u32 & WS_EX_TOOLWINDOW.0 == 0 && unsafe { GetWindow(h, GW_OWNER) }.unwrap_or_default().0.is_null()
}
/// 刚创建、样式还没补齐的主窗口：ChatGPT 创建时没有标题栏样式，快显示时才加上。
/// 只认画面由显卡直接合成的；露面时判断不是主窗口就原样放开
fn soon_main(h: HWND) -> bool {
    let (st, ex) = (unsafe { GetWindowLongW(h, GWL_STYLE) } as u32, style(h) as u32);
    st & (WS_CHILD.0 | WS_POPUP.0) == 0 && st & WS_SYSMENU.0 != 0 && ex & WS_EX_NOREDIRECTIONBITMAP.0 != 0 && ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) == 0 && unsafe { GetWindow(h, GW_OWNER) }.unwrap_or_default().0.is_null()
}
/// 真的出现在屏幕上了。系统设置这类应用的窗口先「显示」却被系统遮着，过几十毫秒才揭开，遮着时不算
fn shown(h: HWND) -> bool { unsafe { IsWindowVisible(h) }.as_bool() && tasks::cloaked(h) == 0 }
unsafe extern "system" fn born(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, at: u32) {
    if obj != 0 || child != 0 || h.0.is_null() { return; }
    let id = h.0 as isize;
    if ev != EVENT_OBJECT_SHOW && ev != EVENT_OBJECT_UNCLOAKED && ev != EVENT_SYSTEM_MINIMIZEEND {
        if ev == EVENT_OBJECT_DESTROY {
            STRIP.lock().unwrap().retain(|x| *x != id);
            PREP.lock().unwrap().retain(|x| x.0 != id);
            FRESH.lock().unwrap().retain(|x| *x != id);
            plate_drop(id);
            DULL.lock().unwrap().retain(|x| *x != id);
            shield_down(id, false);
            return;
        }
        // 藏起来过的不再算新窗口：再露面时画面是现成的
        if ev == EVENT_OBJECT_HIDE {
            FRESH.lock().unwrap().retain(|x| *x != id);
            // 收进托盘：不再预先关着，再露面时按新窗口处理
            if calmed(h) { CALMED.lock().unwrap().0.retain(|x| x.0 != id); calm(h, false); }
        }
        // 刚创建或刚隐藏。已经在显示的来不及了
        let action = if IsIconic(h).as_bool() { MINIMIZE } else { OPEN };
        if enabled(action) && ARMED.load(Ordering::Relaxed) && !shown(h) && (maybe_main(h) || ev == EVENT_OBJECT_CREATE && soon_main(h)) && style(h) as u32 & WS_EX_TOPMOST.0 == 0 && !crate::compat::native(h) && quiet(h, true) {
            if ev == EVENT_OBJECT_CREATE { let mut f = FRESH.lock().unwrap(); f.retain(|x| *x != id && IsWindow(Some(hw(*x))).as_bool()); f.push(id); }
            if ev == EVENT_OBJECT_CREATE && style(h) as u32 & WS_EX_NOREDIRECTIONBITMAP.0 != 0 { plate_make(id); }
            let faded = veiled(h);
            let done = faded || shield_active(id);
            let mut v = PREP.lock().unwrap();
            v.retain(|x| x.0 != id);
            v.push((id, Instant::now(), done, faded, action));
            tick();
            // 处理的空当里它已经显示了：系统动画可能已开始
            if shown(h) && ev == EVENT_OBJECT_CREATE { v.retain(|x| x.0 != id); drop(v); quiet(h, false); }
        }
        return;
    }
    // 显示了却还遮着：留着，等揭开时再接手。没显示就揭开的不管
    if ev == EVENT_OBJECT_SHOW && tasks::cloaked(h) != 0 || ev == EVENT_OBJECT_UNCLOAKED && !IsWindowVisible(h).as_bool() { return; }
    shield_yield(id);
    // 「即将还原」的通知可能比窗口真正还原早到一点：我们藏着的窗口等它一下，否则会被当成没露面而放掉
    if ev == EVENT_SYSTEM_MINIMIZEEND && prepped(h) {
        let t = Instant::now();
        while IsIconic(h).as_bool() && t.elapsed() < Duration::from_millis(60) { std::thread::sleep(Duration::from_millis(1)); }
    }
    let Some((since, done, faded, action)) = ({ let mut v = PREP.lock().unwrap(); v.iter().position(|x| x.0 == id).map(|i| { let x = v.remove(i); (x.1, x.2, x.3, x.4) }) }) else { return };
    // 遮了很久才揭开：多半是从别的虚拟桌面切回来，不是刚打开
    if ev == EVENT_OBJECT_UNCLOAKED && since.elapsed() > WAIT {
        shield_down(id, false);
        release_or_defer(id, faded);
        return;
    }
    let fresh = { let mut f = FRESH.lock().unwrap(); let n = f.len(); f.retain(|x| *x != id); f.len() < n };
    let held = enabled(action) && hold(h, at, done, faded, fresh);
    plate_drop(id);
    if held { return; }
    shield_down(id, false);
    release_or_defer(id, faded);
}

// ---------- 系统代管标题栏的应用 ----------
// 系统设置、计算器这类应用（UWP）的标题栏按钮由系统代画：按下去时没有「开始捕获鼠标」的通知，
// 松手十几毫秒后窗口就被遮住，那时再取画面已经来不及。所以只在这类窗口位于前台时直接听鼠标按键。
// 听的是原始输入而不是钩子：系统不等我们处理，不会拖慢任何人的鼠标

static SINK: AtomicIsize = AtomicIsize::new(0);
static EARS: AtomicBool = AtomicBool::new(false);
fn framed(h: HWND) -> bool { tasks::class_of(h) == "ApplicationFrameWindow" }
/// 开始 / 停止听鼠标；只在眼线程上调用
fn listen(on: bool) {
    let sink = HWND(SINK.load(Ordering::Relaxed) as _);
    if sink.0.is_null() || EARS.load(Ordering::Relaxed) == on { return; }
    // 1, 2 = 通用桌面设备里的鼠标
    let d = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE }, hwndTarget: if on { sink } else { HWND::default() } };
    if unsafe { RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok() { EARS.store(on, Ordering::Relaxed); }
}
/// 前台换了窗口，或者能不能做动画变了：只在做得了动画、前台又是外部窗口时听
fn tune(h: HWND) {
    let armed = ARMED.load(Ordering::Relaxed);
    let foreign = !h.0.is_null() && crate::taskbar::pid_of(h) != std::process::id();
    keys(armed && enabled(CLOSE) && foreign && main_like(h));
    listen(armed && enabled(MINIMIZE | CLOSE) && foreign && framed(h));
}
/// 刚用 Alt+F4 关的窗口
static KEYED: AtomicIsize = AtomicIsize::new(0);
/// 开始 / 停止听键盘，只为认出 Alt+F4；只在眼线程上调用。同样是原始输入，不会拖慢打字，别的键看都不看
fn keys(on: bool) {
    static ON: AtomicBool = AtomicBool::new(false);
    let sink = HWND(SINK.load(Ordering::Relaxed) as _);
    // 自检时不听主人的键盘
    if cfg!(feature = "shot") || sink.0.is_null() || ON.load(Ordering::Relaxed) == on { return; }
    // 1, 6 = 通用桌面设备里的键盘
    let d = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 6, dwFlags: if on { RIDEV_INPUTSINK } else { RIDEV_REMOVE }, hwndTarget: if on { sink } else { HWND::default() } };
    if unsafe { RegisterRawInputDevices(&[d], size_of::<RAWINPUTDEVICE>() as u32) }.is_ok() { ON.store(on, Ordering::Relaxed); }
}
static ALT_PREVIEW: AtomicU32 = AtomicU32::new(0);
pub fn cancel_alt_preview() { ALT_PREVIEW.fetch_add(1, Ordering::Relaxed); }
fn obsolete_alt_preview(epoch: Option<u32>) -> bool {
    epoch.is_some_and(|id| id != ALT_PREVIEW.load(Ordering::Relaxed))
}

/// 按下 Alt：前台窗口可能马上被 Alt+F4 关掉，也可能要切换窗口，先预热。接着按下 F4：等它消失
unsafe fn typed(key: u16) {
    if !enabled(CLOSE) || !ARMED.load(Ordering::Relaxed) || !matches!(VIRTUAL_KEY(key), VK_MENU | VK_F4) { return; }
    if key == VK_F4.0 && GetAsyncKeyState(VK_MENU.0 as i32) >= 0 { return; }
    let h = GetForegroundWindow();
    if h.0.is_null() || crate::taskbar::pid_of(h) == std::process::id() || !main_like(h) { return; }
    let id = h.0 as isize;
    if key == VK_F4.0 { KEYED.store(id, Ordering::Relaxed); press(h); return; }
    // 按住时系统会不停重复
    thread_local! { static LAST: Cell<(isize, u32)> = const { Cell::new((0, 0)) }; }
    let now = GetTickCount();
    if LAST.get().0 == id && now.wrapping_sub(LAST.get().1) < 400 { return; }
    LAST.set((id, now));
    let _ = send(Cmd::Warm(id, Some(ALT_PREVIEW.load(Ordering::Relaxed))));
}
// ---------- 不经过我们的最小化 ----------
// Win+D、Win+↓、应用自己收起：收到通知时窗口已经没了，系统动画也已开始。
// 所以平时就关掉看得见的窗口的系统过渡（打上标记，退出、关掉神奇效果、异常退出后都会还原），
// 收到通知的瞬间在原处顶上一个替身：自己的空窗口，里面是系统保留的那个窗口最后的画面（DWM 缩略图）。
// 动画线程从替身取得画面后接着播。

/// 预先关掉了系统过渡的标记
const CALM: PCWSTR = w!("DeskGlaze.Calm");
fn calmed(h: HWND) -> bool { (unsafe { !GetPropW(h, CALM).0.is_null() }) || HIGH_CALM.lock().unwrap().contains(&(h.0 as isize)) }
fn calm(h: HWND, on: bool) -> bool {
    unsafe {
        if on {
            // 先打标记再关，中途退出也找得回来
            if SetPropW(h, CALM, Some(HANDLE(1 as _))).is_err() {
                if !quiet(h, true) { return false; }
                let mut v = HIGH_CALM.lock().unwrap();
                v.retain(|x| *x != h.0 as isize && IsWindow(Some(hw(*x))).as_bool());
                v.push(h.0 as isize);
                return true;
            }
            if quiet(h, true) { return true; }
        }
        let _ = RemovePropW(h, CALM);
        HIGH_CALM.lock().unwrap().retain(|x| *x != h.0 as isize);
        if !on || !is_faded(h) { quiet(h, false); }
    }
    false
}
/// 正照看着的窗口和它们最后的位置；第二项：上一次见到、下一次就接手的
static CALMED: Mutex<(Vec<(isize, Box4)>, Vec<isize>)> = Mutex::new((Vec::new(), Vec::new()));
/// 界面每秒来一次：这些窗口可以接手。已最小化的放开，这样 Alt+Tab 还原时系统动画照旧
pub fn tend(wins: &[isize]) {
    // 自检时不碰主人正在用的窗口
    #[cfg(feature = "shot")]
    let wins = &wins.iter().copied().filter(|h| tasks::title_of(hw(*h)) == "DeskGlazeProbe" || Some(*h) == crate::shot::real()).collect::<Vec<_>>()[..];
    let mut c = CALMED.lock().unwrap();
    let (old, seen) = std::mem::take(&mut *c);
    let was_empty = old.is_empty();
    let flying = |h: isize| STAND.lock().unwrap().iter().any(|s| s.win == h);
    // 刚最小化的多留一轮：一下收起很多窗口时，通知还排着队，这时放开就漏掉动画了
    static LEFT: Mutex<Vec<isize>> = Mutex::new(Vec::new());
    let mut left = LEFT.lock().unwrap();
    let before = std::mem::take(&mut *left);
    for (h, b) in old {
        let w = hw(h);
        if wins.contains(&h) && unsafe { IsIconic(w) }.as_bool() && !before.contains(&h) { left.push(h); c.0.push((h, b)); continue; }
        if wins.contains(&h) && there(w) { c.0.push((h, frame(w).unwrap_or(b))); } else if flying(h) { c.0.push((h, b)); } else {
            calm(w, false);
            // 最小化后由我们藏着、等着还原的：系统过渡接着关着
            if prepped(w) { quiet(w, true); }
        }
    }
    for h in wins {
        let w = hw(*h);
        if c.0.iter().any(|x| x.0 == *h) || !there(w) || loose(*h) { continue; }
        // 刚露面或刚还原的，等系统动画播完再接手
        if !seen.contains(h) { c.1.push(*h); continue; }
        if crate::compat::native(w) { continue; }
        if let Some(b) = frame(w) { if calm(w, true) { c.0.push((*h, b)); } }
    }
    // 第一扇可做最小化动画的窗口已就绪。让动画线程提前创建设备和小画布，
    // 不绑定应用窗口、不抓帧。不能每秒发 Warm，否则会阻止 doze 回收。
    let first = was_empty && !c.0.is_empty();
    drop(c);
    drop(left);
    if first { warm(); }
    // 已经最小化、还没藏好的（我们启动前就收着的、收起时没赶上的）：补上
    if ARMED.load(Ordering::Relaxed) {
        for h in wins { if unsafe { IsIconic(hw(*h)) }.as_bool() { stow(hw(*h), false); } }
    }
    DULL.lock().unwrap().retain(|x| unsafe { IsIconic(hw(*x)) }.as_bool());
}
/// 我们自己展开完的窗口：系统的动画没有在播，马上就能照看，不必等界面巡检两轮。
/// 这样刚打开、刚还原就按 Win+D 或 Win+↓，收起时也是神奇效果
fn adopt(h: HWND) {
    let id = h.0 as isize;
    if !enabled(MINIMIZE) || !ARMED.load(Ordering::Relaxed) || !there(h) || loose(id) { return; }
    let mut c = CALMED.lock().unwrap();
    if c.0.iter().any(|x| x.0 == id) { return; }
    if let Some(b) = frame(h) { if calm(h, true) { c.0.push((id, b)); } }
}

// ---------- 不经过我们的还原 ----------
// Alt+Tab、再按一次 Win+D、任务视图、应用自己弹回来：收到通知时窗口已经露面，再藏就会闪。
// 所以窗口一最小化就趁它看不见先藏好（变透明、关掉系统过渡），之后不管从哪里还原，露面的都是我们的画面。
// 藏不住的（自带透明效果、权限更高、应用没响应）不碰，还原时照旧是系统的动画。

/// 试过、藏不住的最小化窗口：还原之前不再试
static DULL: Mutex<Vec<isize>> = Mutex::new(Vec::new());
fn prepped(h: HWND) -> bool { PREP.lock().unwrap().iter().any(|x| x.0 == h.0 as isize) }
/// 动画线程自己来还原这个窗口：不再等「显示了」的通知。返回它是不是已经藏好
fn unprep(h: HWND) -> Option<bool> {
    let mut v = PREP.lock().unwrap();
    v.iter().position(|x| x.0 == h.0 as isize).map(|i| v.remove(i).3)
}
/// 还原时做得了展开动画的窗口：和露面时 hold() 的要求一致，免得藏了又不做
fn restorable(h: HWND) -> bool {
    let st = unsafe { GetWindowLongW(h, GWL_STYLE) } as u32;
    st & WS_VISIBLE.0 != 0 && st & WS_THICKFRAME.0 != 0 && maybe_main(h) && !menuish(h) && style(h) as u32 & WS_EX_TOPMOST.0 == 0 && tasks::cloaked(h) == 0
}
/// 记下刚最小化的窗口，由眼线程趁应用有空时藏好。wait：系统的收起动画正在播，等它播完
fn stow(h: HWND, wait: bool) {
    if !enabled(MINIMIZE) { return; }
    let id = h.0 as isize;
    if !restorable(h) || layered(h) || stripper(h) || DULL.lock().unwrap().contains(&id) || crate::compat::native(h) { return; }
    {
        let mut v = PREP.lock().unwrap();
        if v.iter().any(|x| x.0 == id) { return; }
        if !quiet(h, true) { return; }
        v.push((id, Instant::now() + Duration::from_millis(if wait { 350 } else { 0 }), false, false, MINIMIZE));
    }
    let t = EYE_TID.load(Ordering::Relaxed);
    if t != 0 { unsafe { let _ = PostThreadMessageW(t, EYE_TICK, WPARAM(0), LPARAM(0)); } }
}
/// 刚在标题栏上按过鼠标的窗口：可能要最大化、还原，先把系统动画还给它，过一会儿再接手
static LOOSE: Mutex<Vec<(isize, Instant)>> = Mutex::new(Vec::new());
const REST: Duration = Duration::from_millis(1500);
/// 在标题栏上按下了鼠标，而且不是最小化 / 关闭按钮
pub fn loosen(h: HWND) {
    if !calmed(h) { return; }
    let (mut p, mut r) = (POINT::default(), 0usize);
    let Some(f) = frame(h) else { return };
    unsafe {
        let _ = GetCursorPos(&mut p);
        let s = GetDpiForWindow(h).max(96) as f32 / 96.0;
        let (x, y) = (p.x as f32, p.y as f32);
        if x < f.l || x > f.r || y < f.t - 8.0 * s || y > f.t + 48.0 * s { return; }
        SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), LPARAM(((p.y as i16 as i32) << 16 | (p.x as u16 as i32)) as isize), SMTO_ABORTIFHUNG, 20, Some(&mut r));
        if button_enabled(r as u32, (f.r - x) / s, ACTIONS.load(Ordering::Relaxed)) { return; }
    }
    release(h);
}
/// 按的是最小化、关闭按钮。自绘标题栏多半答「客户区」，看离右边多远：右边第二个是最大化
fn button_enabled(hit: u32, right: f32, mask: u32) -> bool {
    let action = match hit {
        HTMINBUTTON => MINIMIZE,
        HTCLOSE => CLOSE,
        HTMAXBUTTON | HTCAPTION => 0,
        _ if right < 46.0 => CLOSE,
        _ if right > 92.0 && right < 150.0 => MINIMIZE,
        _ => 0,
    };
    mask & action != 0
}
fn release(h: HWND) {
    let id = h.0 as isize;
    { let mut v = LOOSE.lock().unwrap(); v.retain(|x| x.0 != id && x.1.elapsed() < REST); v.push((id, Instant::now())); }
    let mut c = CALMED.lock().unwrap();
    c.0.retain(|x| x.0 != id);
    c.1.retain(|x| *x != id);
    calm(h, false);
}
/// 还在最大化、还原，或者鼠标还按着
fn loose(h: isize) -> bool {
    let mut v = LOOSE.lock().unwrap();
    let Some(x) = v.iter_mut().find(|x| x.0 == h) else { return false };
    if held() { x.1 = Instant::now(); }
    x.1.elapsed() < REST
}
/// 记下移动、贴边之后的位置
fn note_box(h: HWND) { if there(h) { if let (Some(x), Some(b)) = (CALMED.lock().unwrap().0.iter_mut().find(|x| x.0 == h.0 as isize), frame(h)) { x.1 = b; } } }

/// 替身。动画线程用完打上 done，由眼线程（它的主人）销毁
struct Stand { win: isize, host: isize, thumb: isize, b: Box4, flat: bool, at: Instant, done: bool }
static STAND: Mutex<Vec<Stand>> = Mutex::new(Vec::new());
/// 动画线程没来得及接手时，替身最多留这么久
const STAY: Duration = Duration::from_millis(1500);
/// 一次最多几个替身，再多的直接消失
const CROWD: usize = 16;
/// 只撤掉指定替身实例（按 host 句柄匹配，避免误伤同一应用随后新建的下一轮替身）
fn leave_host(host: isize) {
    for s in STAND.lock().unwrap().iter_mut().filter(|s| s.host == host && !s.done) {
        s.done = true;
        // 先藏起来，不等眼线程下一次巡检：晚一两帧就会和我们的画面叠出重影
        unsafe { let _ = ShowWindowAsync(hw(s.host), SW_HIDE); }
    }
}
/// 不做动画了，撤掉替身
pub fn leave(h: isize) {
    for s in STAND.lock().unwrap().iter_mut().filter(|s| s.win == h && !s.done) {
        s.done = true;
        // 先藏起来，不等眼线程下一次巡检：晚一两帧就会和我们的画面叠出重影
        unsafe { let _ = ShowWindowAsync(hw(s.host), SW_HIDE); }
    }
}
/// 撤掉用完、过时的；返回还有没有
fn usher() -> bool {
    let mut v = STAND.lock().unwrap();
    v.retain(|s| {
        if !s.done && s.at.elapsed() < STAY { return true; }
        unsafe { let _ = DwmUnregisterThumbnail(s.thumb); let _ = DestroyWindow(hw(s.host)); }
        false
    });
    !v.is_empty()
}
/// 动画线程已备好画面、正等着它消失的窗口，不需要替身
static CLAIM: Mutex<Option<(isize, Instant)>> = Mutex::new(None);
fn claim(h: Option<HWND>) { *CLAIM.lock().unwrap() = h.map(|h| (h.0 as isize, Instant::now())); }
/// 这次最小化是不是动画线程等着的那一次。是的话用掉这条记录：之后它再被收起（还原后马上 Win+↓）照常用替身
fn claimed(h: HWND) -> bool {
    let mut c = CLAIM.lock().unwrap();
    let mine = c.is_some_and(|c| c.0 == h.0 as isize && c.1.elapsed() < Duration::from_secs(6));
    if mine { *c = None; }
    mine
}
/// 系统留下的画面有多大，就用哪个大小对得上的位置：Win+方向键贴边后马上收起时，记着的位置可能还是旧的
fn pick_box(all: &[Box4], (w, h): (i32, i32)) -> Option<Box4> {
    let off = |b: &Box4| (b.w() - w as f32).abs().max((b.h() - h as f32).abs());
    all.iter().copied().filter(|b| off(b) < 40.0).min_by(|a, b| off(a).total_cmp(&off(b)))
}
/// 最小化的窗口原来可能在哪：记着的位置、最大化、普通大小。第二项：最小化前是不是最大化
fn places(h: HWND, last: Option<Box4>) -> (Vec<Box4>, bool) {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetWindowPlacement(h, &mut p);
        let n = p.rcNormalPosition;
        let (x, y) = last.map_or(((n.left + n.right) / 2, (n.top + n.bottom) / 2), |b| (((b.l + b.r) / 2.0) as i32, ((b.t + b.b) / 2.0) as i32));
        let _ = GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut m);
    }
    let (k, n) = (m.rcWork, p.rcNormalPosition);
    // 普通位置是按工作区算的；外圈有几像素看不见的边框，左右和下面各缩掉一点
    let (dx, dy, e) = ((k.left - m.rcMonitor.left) as f32, (k.top - m.rcMonitor.top) as f32, 7.0 * unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0);
    let full = Box4 { l: k.left as f32, t: k.top as f32, r: k.right as f32, b: k.bottom as f32 };
    let free = Box4 { l: n.left as f32 + dx + e, t: n.top as f32 + dy, r: n.right as f32 + dx - e, b: n.bottom as f32 + dy - e };
    (last.into_iter().chain([full, free]).collect(), p.flags.contains(WPF_RESTORETOMAXIMIZED))
}
/// 最小化的窗口还原后会在哪；size 是系统留下的画面的大小
pub fn rest_box(h: HWND, last: Option<Box4>, size: (i32, i32)) -> Option<Box4> { pick_box(&places(h, last).0, size).map(|b| exact(b, size)) }
/// 看不见的边框只能估个大概，有的窗口还没有：宽高以画面为准，差一两个像素画面就会被缩放，字发糊。
/// 左右边框一样宽，中线不变；上面没有边框，顶边不变
fn exact(b: Box4, (w, h): (i32, i32)) -> Box4 {
    let l = ((b.l + b.r - w as f32) / 2.0).round();
    let t = b.t.round();
    Box4 { l, t, r: l + w as f32, b: t + h as f32 }
}
/// 窗口开始最小化
unsafe extern "system" fn shrunk(_: HWINEVENTHOOK, _: u32, h: HWND, obj: i32, _: i32, _: u32, _: u32) {
    if obj != 0 || h.0.is_null() || !enabled(MINIMIZE) || !ARMED.load(Ordering::Relaxed) { return; }
    // 没预先关掉系统过渡的，系统的收起动画正在播
    let (mine, calm) = (claimed(h), calmed(h));
    stow(h, !calm);
    if !calm || mine { return; }
    let id = h.0 as isize;
    if { let v = STAND.lock().unwrap(); v.len() >= CROWD || v.iter().any(|s| s.win == id && !s.done) } { return; }
    let Some(last) = CALMED.lock().unwrap().0.iter().find(|x| x.0 == id).map(|x| x.1) else { return };
    let (near, flat) = places(h, Some(last));
    let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOPMOST;
    let Ok(host) = CreateWindowExW(ex, crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, last.l as i32, last.t as i32, last.w() as i32, last.h() as i32, None, None, None, None) else { return };
    let show = || -> Result<(isize, Box4)> {
        quiet(host, true);
        SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA)?;
        let t = DwmRegisterThumbnail(host, h)?;
        let r = (|| {
            let z = DwmQueryThumbnailSourceSize(t)?;
            let b = pick_box(&near, (z.cx, z.cy)).ok_or_else(windows::core::Error::empty)?;
            let _ = SetWindowPos(host, Some(HWND_TOPMOST), b.l as i32, b.t as i32, b.w() as i32, b.h() as i32, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            DwmUpdateThumbnailProperties(t, &DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: RECT { left: 0, top: 0, right: b.w() as i32, bottom: b.h() as i32 }, opacity: 255, fVisible: true.into(), ..Default::default() })?;
            Ok((t, b))
        })();
        if r.is_err() { let _ = DwmUnregisterThumbnail(t); }
        r
    };
    match show() {
        Ok((thumb, b)) => {
            STAND.lock().unwrap().push(Stand { win: id, host: host.0 as isize, thumb, b, flat, at: Instant::now(), done: false });
            tick();
            let _ = PostMessageW(Some(HWND(EYE.load(Ordering::Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_SHRUNK), LPARAM(id));
        }
        Err(_) => { let _ = DestroyWindow(host); miss("最小化", h, "系统没留下能用的画面"); }
    }
}
/// 拖动、改大小结束
unsafe extern "system" fn moved(_: HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) { note_box(h); }

/// 告诉界面：在这个窗口的标题栏按钮上按下了鼠标
fn press(h: HWND) { unsafe { let _ = PostMessageW(Some(HWND(EYE.load(Ordering::Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_PRESS), LPARAM(h.0 as isize)); } }
unsafe extern "system" fn front(_: HWINEVENTHOOK, _: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    tune(h);
    note_box(h);
    // Alt+Tab、任务视图、系统任务栏：接下来多半要还原某个窗口
    if ARMED.load(Ordering::Relaxed) && matches!(tasks::class_of(h).as_str(), "XamlExplorerHostIslandWindow" | "MultitaskingViewFrame" | "TaskSwitcherWnd" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") { warm(); }
    // 点的是后台窗口：正是按下的那一下把它带到了前台，那时还没开始听
    if EARS.load(Ordering::Relaxed) && held() && on_buttons(h) { press(h); }
}
/// 一条原始输入。键盘：只认 Alt 和 F4 的按下。鼠标：左键按在这类窗口的标题栏按钮上就通知界面
unsafe fn click(raw: HRAWINPUT) {
    let (mut b, mut n, hd) = ([0u64; 8], 64u32, size_of::<RAWINPUTHEADER>());
    if GetRawInputData(raw, RID_INPUT, Some(b.as_mut_ptr() as _), &mut n, hd as u32) == u32::MAX { return; }
    let p = b.as_ptr() as *const u8;
    // 开头是类型，0 = 鼠标；按键标志在鼠标数据的第 4 字节：1 = 左键按下，4 = 右键按下（左右键互换时用它）
    let down = if GetSystemMetrics(SM_SWAPBUTTON) != 0 { 4 } else { 1 };
    // 1 = 键盘；标志在键盘数据的第 2 字节（最低位 = 松开），虚拟键码在第 6 字节
    if *(p as *const u32) == 1 { if *(p.add(hd + 2) as *const u16) & 1 == 0 { typed(*(p.add(hd + 6) as *const u16)); } return; }
    if *(p as *const u32) != 0 || *(p.add(hd + 4) as *const u16) & down == 0 { return; }
    let mut c = POINT::default();
    let _ = GetCursorPos(&mut c);
    let h = GetAncestor(WindowFromPoint(c), GA_ROOT);
    if !h.0.is_null() && framed(h) { loosen(h); if on_buttons(h) { press(h); } }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum HoldAct { Use, ShieldedUse, LateVeil, Shy, Skip }
fn hold_action(done: bool, veiled: bool, shielded: bool, layered: bool, late: u32) -> HoldAct {
    if veiled {
        HoldAct::Use
    } else if shielded {
        HoldAct::ShieldedUse
    } else if !layered && late <= LATE {
        HoldAct::LateVeil
    } else if done {
        HoldAct::Shy
    } else {
        HoldAct::Skip
    }
}
/// 藏住刚露面的窗口并通知界面；返回是否藏住了
unsafe fn hold(h: HWND, at: u32, done: bool, mut faded: bool, fresh: bool) -> bool {
    if !ARMED.load(Ordering::Relaxed) || crate::compat::native(h) { return false; }
    let late = || GetTickCount().wrapping_sub(at);
    // 托盘菜单、对话框、工具窗口一类本来就不做，不记日志
    let shielded = shield_active(h.0 as isize);
    let hush = GetTickCount64() < HUSH.load(Ordering::Relaxed);
    let ml = main_like_at(h, done || shielded);
    if hush || !ml { return false; }
    if frame(h).is_none() { miss("打开", h, "取不到窗口边框"); return false; }
    // 画面由显卡直接合成的新窗口（飞书等 Chromium 内核的应用）：画出第一帧之前屏幕上什么都没有，晚一点藏也看不出来
    let blank = fresh && style(h) as u32 & WS_EX_NOREDIRECTIONBITMAP.0 != 0;
    let eff_late = if blank { 0 } else { late() };
    let act = hold_action(done, veiled(h), shielded, layered(h), eff_late);
    match act {
        HoldAct::Use => {}
        HoldAct::ShieldedUse => { if faded { mark_strip(h); } }
        HoldAct::Shy => {
            if faded { mark_strip(h); }
            miss("打开", h, "提前藏好的窗口透明度被改了");
            return false;
        }
        HoldAct::LateVeil => {
            if !awake(h, LATE.saturating_sub(late()).max(1)) {
                // 冷启动时应用常常从创建窗口一路忙到显示之后：放进慢队列接着等
                if blank { plate_use(h.0 as isize); SLOW.lock().unwrap().push((h.0 as isize, Instant::now())); tick(); return true; }
                miss("打开", h, "应用正忙，来不及藏");
                return false;
            }
            if !fade(h, true) { miss("打开", h, "藏不住"); return false; }
            faded = true;
        }
        HoldAct::Skip => {
            miss("打开", h, if layered(h) { "窗口自带透明效果" } else { "轮到时窗口已经露面太久" });
            return false;
        }
    }
    #[cfg(feature = "shot")]
    log(&format!("藏住新窗口用时 {} ms 提前={done}", late()));
    keep(h, faded);
    true
}
/// 已经藏住：记下并通知界面开始动画
fn keep(h: HWND, faded: bool) {
    HELD.lock().unwrap().push((h.0 as isize, Instant::now(), faded));
    tick();
    unsafe { let _ = PostMessageW(Some(HWND(EYE.load(Ordering::Relaxed) as _)), crate::WM_NOTE, WPARAM(crate::NOTE_BORN), LPARAM(h.0 as isize)); }
}
/// 刚创建、还没露过面的窗口
static FRESH: Mutex<Vec<isize>> = Mutex::new(Vec::new());
/// 露面时应用正忙、暂时藏不了的新窗口：(窗口, 何时露面)
static SLOW: Mutex<Vec<(isize, Instant)>> = Mutex::new(Vec::new());
/// 最多等这么久；再久第一帧多半已经画出来，藏了反而会闪一下
const PATIENT: Duration = Duration::from_millis(300);
/// 应用一有空就把慢队列里的窗口藏住；返回还有没有在等的
fn patient() -> bool {
    let v = SLOW.lock().unwrap().clone();
    for (id, t) in v {
        let h = hw(id);
        let gone = !shown(h);
        if !gone && t.elapsed() <= PATIENT && !awake(h, 2) { continue; }
        SLOW.lock().unwrap().retain(|x| x.0 != id);
        if !gone && t.elapsed() <= PATIENT && !layered(h) && fade(h, true) {
            let covered = shield_active(id);
            log(&format!("打开动画: 应用忙了 {} 毫秒才藏住{} [{}]", t.elapsed().as_millis(), if covered { "，已盖住" } else { "" }, tasks::class_of(h)));
            // 藏住的样子上了屏再撤遮罩，动画期间背后仍是活的画面
            if covered { let _ = crate::pace::flush(); shield_down(id, true); }
            keep(h, true);
            continue;
        }
        shield_down(id, false);
        quiet(h, false);
        if !gone { miss("打开", h, if t.elapsed() > PATIENT { "应用忙了太久，没能藏住" } else { "藏不住" }); }
    }
    !SLOW.lock().unwrap().is_empty()
}
/// 动画线程接手；已经到点放出来的不再处理
fn take(h: isize) -> Option<bool> {
    let mut v = HELD.lock().unwrap();
    v.iter().position(|x| x.0 == h).map(|i| v.remove(i).2)
}

// ---------- 显卡 ----------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Consts { size: [f32; 2], scale: [f32; 2], radius: f32, shade: f32, alpha: f32, soft: f32, trim: [f32; 2], _pad: [f32; 2] }

/// 容得下最密的网格：神奇效果 5×102 格，晃动 26×20 格
const MAX_V: usize = 102 * 6 * 6;

struct OwnedHwnd(HWND);
impl Drop for OwnedHwnd { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.0); } } }

/// 单个 DirectComposition 覆盖窗口。Drop 按字段顺序先释放目标和视觉节点，再销毁窗口
struct Stage {
    _target: IDCompositionTarget,
    vis: IDCompositionVisual,
    hwnd: OwnedHwnd,
}
impl Stage {
    fn new(comp: &IDCompositionDevice, area: RECT, top: bool) -> Result<Stage> {
        unsafe {
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            let mut ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
            if top { ex |= WS_EX_TOPMOST; }
            let hwnd = OwnedHwnd(CreateWindowExW(ex, crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, area.left, area.top, w, h, None, None, None, None).stage("Stage.window")?);
            let on = BOOL::from(true);
            let _ = DwmSetWindowAttribute(hwnd.0, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as _, 4);
            // 普通层画布建出来就沉到底部，不能悬在应用窗口前面
            if !top { park(hwnd.0); }
            let _target = comp.CreateTargetForHwnd(hwnd.0, true).stage("CreateTargetForHwnd")?;
            let vis = comp.CreateVisual().stage("CreateVisual")?;
            _target.SetRoot(&vis).stage("SetRoot")?;
            Ok(Stage { _target, vis, hwnd })
        }
    }
}

/// 覆盖画布的显式目标层级，避免调用方意图在置顶层与普通层之间隐式漂移
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layer {
    /// 置顶画布：始终留在 WS_EX_TOPMOST 层（None = HWND_TOPMOST；Some(h) = 垫在置顶窗口 h 之后）
    Top(Option<HWND>),
    /// 普通层画布：严格留在非置顶层（HWND_TOP 或非置顶前驱之后），绝不降级成置顶覆盖
    Mid(HWND),
}

/// 动画等待期间垫在窗口 h 下面时的目标层级（普通窗口走普通层，本身置顶的窗口才走置顶层）
fn below_layer(h: HWND) -> Layer {
    if topmost(h) { Layer::Top(Some(h)) } else { Layer::Mid(h) }
}

fn drag_above_with(h: HWND, own_mid: Option<HWND>, prev: impl Fn(HWND) -> Option<HWND>, is_top: impl Fn(HWND) -> bool) -> HWND {
    let mut p = prev(h);
    while let Some(w) = p {
        if own_mid == Some(w) { p = prev(w); continue; }
        if is_top(w) { return HWND_TOP; }
        return w;
    }
    HWND_TOP
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitAction {
    Proceed,
    HideTopFirst,
    Skip,
}

/// 决定等待阶段首次写入共享交换链前的动作：
/// - 仍有置顶飞行动画在跑：跳过普通层或垫在置顶目标后的等待，避免覆写共享交换链或拉低并行飞行动画的 Z 序
/// - 飞行动画已结束但置顶画布仍可见（例如刚在取帧等待期间被 reap）：普通层或垫在置顶目标后的等待写入前都须先隐藏并清屏
/// - 绝对置顶（Top(None)）或其余情况直接绘制
fn wait_canvas_action(layer: Layer, has_flights: bool, showing_top: bool) -> WaitAction {
    match layer {
        Layer::Mid(_) | Layer::Top(Some(_)) if has_flights => WaitAction::Skip,
        Layer::Mid(_) | Layer::Top(Some(_)) if showing_top => WaitAction::HideTopFirst,
        _ => WaitAction::Proceed,
    }
}

/// 拖动目标 h 的非置顶直接前驱（跳过自身普通层画布；前驱已置顶或不存在时返回 HWND_TOP）
fn drag_above(h: HWND, own_mid: Option<HWND>) -> HWND {
    drag_above_with(h, own_mid, |w| unsafe { GetWindow(w, GW_HWNDPREV) }.ok(), topmost)
}

/// 判断 SetWindowPos 错误是否属于 UIPI 权限拒绝
fn is_uipi_denied(e: &windows::core::Error) -> bool {
    e.code() == E_ACCESSDENIED
}

/// 判断 SetWindowPos 错误是否属于目标/前驱句柄已失效
fn is_target_invalid(e: &windows::core::Error) -> bool {
    e.code() == ERROR_INVALID_WINDOW_HANDLE.to_hresult()
}

/// 覆盖画布定位失败类型：严格区分 SetWindowPos 的 UIPI 权限拒绝、目标窗口失效/跨层与图形设备/合成器故障，
/// 避免可恢复的窗口定位失败销毁常驻 Studio，同时绝不因目标窗口关闭而吞掉真正的 DComp/图形故障
#[derive(Debug)]
enum PlaceErr {
    UipiDenied,
    TargetGone,
    Fatal(windows::core::Error),
}
impl PlaceErr {
    fn into_error(self) -> windows::core::Error {
        match self {
            Self::UipiDenied => windows::core::Error::from(E_ACCESSDENIED),
            Self::TargetGone => windows::core::Error::from(ERROR_INVALID_WINDOW_HANDLE),
            Self::Fatal(e) => e,
        }
    }
}

struct Gpu {
    dev: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vb: ID3D11Buffer,
    vertices: std::cell::RefCell<Vec<[f32; 4]>>,
    cb: ID3D11Buffer,
    // 覆盖层：窗口铺满整个桌面（本身不占显存），画布只覆盖动画路径，拖动时覆盖碰到的屏幕；
    // 置顶画布与普通层画布分成两个独立窗口、共享同一 Face 交换链，曾进入普通层的句柄永不升格为置顶，
    // 从根本上避免 vanish / drag 撞上 Win+D 时把应用窗口带成置顶
    top: Stage,
    mid: std::cell::RefCell<Option<Stage>>,
    face: std::cell::RefCell<Face>,
    comp: IDCompositionDevice,
    /// 建的时候整个桌面的范围
    desk: RECT,
    /// 上次要画的范围，没变就不用再查是哪几块屏
    need: Cell<RECT>,
    /// 画布刚换过，还没挂上去：等新的画好了再换，不闪
    loose: Cell<bool>,
    /// 取窗口画面用；Windows 10 上没有
    studio: Option<Rc<Studio>>,
    up: Cell<bool>,
    /// 当前绑着交换链的是不是置顶画布（top）；false 表示普通层画布（mid）
    on_top: Cell<bool>,
    /// 覆盖层现在垫在谁下面（HWND_TOPMOST = 置顶）
    z: Cell<isize>,
    /// 这一帧、上一帧画到的范围：只让系统重新合成这一块，高分屏、多屏时省下大半
    drawn: Cell<Option<RECT>>,
    last: Cell<Option<RECT>>,
    /// 下一帧要整张提交（刚建好、刚清空过）
    whole: Cell<bool>,
    /// 共享交换链里当前是否残留非透明画面（与窗口可见态 up 分开追踪，确保未上屏或 UIPI 中止后也能清屏）
    dirty: Cell<bool>,
}
/// 画布，area 是它在桌面上的位置
struct Slot(HANDLE, Cell<bool>);
impl Drop for Slot { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }
struct Face { slot: Option<Slot>, chain: IDXGISwapChain1, rtv: ID3D11RenderTargetView, area: RECT }
impl Face {
    fn wait_slot(&self) {
        let Some(slot) = &self.slot else { return };
        if !slot.1.replace(true) {
            // 第一帧和换链后也必须等待；遮挡或驱动重置时不能永久阻塞动画线程。
            unsafe { let _ = windows::Win32::System::Threading::WaitForSingleObject(slot.0, 16); }
        }
    }
    fn new(dev: &ID3D11Device, area: RECT) -> Result<Face> {
        let d = DXGI_SWAP_CHAIN_DESC1 { Width: (area.right - area.left) as u32, Height: (area.bottom - area.top) as u32, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2, SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, ..Default::default() };
        unsafe {
            let f: IDXGIFactory2 = dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent().stage("DXGI.factory")?;
            // 在计算动画时间和顶点之前等呈现队列腾出位置，避免用上一刷新周期的进度绘制。
            let desc = DXGI_SWAP_CHAIN_DESC1 { Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32, ..d };
            let (chain, slot) = match f.CreateSwapChainForComposition(dev, &desc, None) {
                Ok(chain) => {
                    let slot = chain.cast::<IDXGISwapChain2>().ok().and_then(|sc| {
                        sc.SetMaximumFrameLatency(1).ok()?;
                        let h = sc.GetFrameLatencyWaitableObject();
                        (!h.is_invalid()).then(|| Slot(h, Cell::new(false)))
                    });
                    (chain, slot)
                }
                Err(_) => (f.CreateSwapChainForComposition(dev, &d, None).stage("CreateSwapChainForComposition")?, None),
            };
            let mut rtv = None;
            dev.CreateRenderTargetView(&chain.GetBuffer::<ID3D11Texture2D>(0)?, None, Some(&mut rtv)).stage("CreateRenderTargetView")?;
            Ok(Face { slot, chain, rtv: rtv.ok_or_else(windows::core::Error::empty)?, area })
        }
    }
}

fn screen() -> RECT {
    let g = |i| unsafe { GetSystemMetrics(i) };
    let (x, y) = (g(SM_XVIRTUALSCREEN), g(SM_YVIRTUALSCREEN));
    RECT { left: x, top: y, right: x + g(SM_CXVIRTUALSCREEN), bottom: y + g(SM_CYVIRTUALSCREEN) }
}

/// 窗口所在的屏（最小化的按原来的位置算）；没有窗口就看鼠标在哪
fn home(h: HWND) -> RECT {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let m = if IsWindow(Some(h)).as_bool() { MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) } else { let mut p = POINT::default(); let _ = GetCursorPos(&mut p); MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) };
        if GetMonitorInfoW(m, &mut i).as_bool() { i.rcMonitor } else { screen() }
    }
}
fn monitors() -> Vec<RECT> {
    unsafe extern "system" fn cb(_: HMONITOR, _: HDC, r: *mut RECT, v: LPARAM) -> BOOL { (*(v.0 as *mut Vec<RECT>)).push(*r); true.into() }
    let mut v: Vec<RECT> = vec![];
    unsafe { let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut v as *mut _ as isize)); }
    v
}
/// 碰到的那几块屏合起来的范围；只沾到一两个像素的不算（最大化的窗口会压着边）
fn touched(mons: &[RECT], n: RECT) -> Option<RECT> {
    mons.iter().filter(|m| m.left < n.right - 2 && m.right > n.left + 2 && m.top < n.bottom - 2 && m.bottom > n.top + 2).copied().reduce(both)
}
fn inside(a: RECT, b: RECT) -> bool { a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom }
/// 窗口和图标之间会画到的范围
fn path(b: Box4, s: Spot) -> RECT {
    let k = s.w / 2.0;
    let (x, y) = if matches!(s.side, 0 | 3) { (k, 4.0) } else { (4.0, k) };
    RECT { left: b.l.min(s.x - x).floor() as i32, top: b.t.min(s.y - y).floor() as i32, right: b.r.max(s.x + x).ceil() as i32, bottom: b.b.max(s.y + y).ceil() as i32 }
}

/// 窗口到图标之间的通道包含所有形变顶点。留出采样外圈和最短的 40 像素通道。
fn flight_area(b: Box4, s: Spot) -> RECT {
    let mut r = path(b, s);
    match s.side {
        3 => r.top = r.top.min(b.b.floor() as i32 - 40),
        1 => r.left = r.left.min(b.r.floor() as i32 - 40),
        2 => r.right = r.right.max(b.l.ceil() as i32 + 40),
        _ => r.bottom = r.bottom.max(b.t.ceil() as i32 + 40),
    }
    RECT { left: r.left - 4, top: r.top - 4, right: r.right + 4, bottom: r.bottom + 4 }
}
fn clip_area(a: RECT, b: RECT) -> Option<RECT> {
    let r = RECT { left: a.left.max(b.left), top: a.top.max(b.top), right: a.right.min(b.right), bottom: a.bottom.min(b.bottom) };
    (r.left < r.right && r.top < r.bottom).then_some(r)
}

#[cfg(genie_bytecode)]
fn shaders() -> Result<(&'static [u8], &'static [u8])> {
    Ok((include_bytes!(concat!(env!("OUT_DIR"), "/genie.vs")), include_bytes!(concat!(env!("OUT_DIR"), "/genie.ps"))))
}

// 非 Windows 主机构建时没有本机编译器，保留首次使用时编译的路径。
#[cfg(not(genie_bytecode))]
fn shaders() -> Result<(&'static [u8], &'static [u8])> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    const SHADER: &str = include_str!("genie.hlsl");
    fn compile(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>> {
        let mut b = None;
        unsafe {
            D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut b, None)?;
            let b = b.ok_or_else(windows::core::Error::empty)?;
            Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
        }
    }
    static CODE: std::sync::OnceLock<(Vec<u8>, Vec<u8>)> = std::sync::OnceLock::new();
    let (v, p) = match CODE.get() {
        Some(c) => c,
        None => {
            let c = (compile(s!("vs"), s!("vs_4_0")).stage("compile.vs")?, compile(s!("ps"), s!("ps_4_0")).stage("compile.ps")?);
            CODE.get_or_init(|| c)
        }
    };
    Ok((v, p))
}

fn both(a: RECT, b: RECT) -> RECT { RECT { left: a.left.min(b.left), top: a.top.min(b.top), right: a.right.max(b.right), bottom: a.bottom.max(b.bottom) } }
/// 这些顶点在画布上占的范围（像素，四周多留 2）；完全在画布外时没有
fn extent(v: &[[f32; 4]], (w, h): (f32, f32)) -> Option<RECT> {
    let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in v {
        let (x, y) = ((p[0] + 1.0) / 2.0 * w, (1.0 - p[1]) / 2.0 * h);
        (l, t, r, b) = (l.min(x), t.min(y), r.max(x), b.max(y));
    }
    let o = RECT { left: (l - 2.0).floor().clamp(0.0, w) as i32, top: (t - 2.0).floor().clamp(0.0, h) as i32, right: (r + 2.0).ceil().clamp(0.0, w) as i32, bottom: (b + 2.0).ceil().clamp(0.0, h) as i32 };
    (o.right > o.left && o.bottom > o.top).then_some(o)
}

/// 把画布挂到覆盖层上对应的位置
unsafe fn hang(v: &IDCompositionVisual, f: &Face, desk: RECT) -> Result<()> {
    v.SetContent(&f.chain)?;
    v.SetOffsetX2((f.area.left - desk.left) as f32)?;
    v.SetOffsetY2((f.area.top - desk.top) as f32)
}
unsafe fn aim(ctx: &ID3D11DeviceContext, a: RECT) { ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: (a.right - a.left) as f32, Height: (a.bottom - a.top) as f32, MaxDepth: 1.0, ..Default::default() }])); }

// 只在失败时记录阶段。保留原 HRESULT，预热与正式播放共用此路径。
trait InitStage<T> {
    fn stage(self, name: &'static str) -> Self;
}
impl<T> InitStage<T> for Result<T> {
    fn stage(self, name: &'static str) -> Self {
        self.inspect_err(|_| INIT_STAGE.set(name))
    }
}
thread_local! {
    #[cfg(test)]
    static REJECT_HOST: Cell<bool> = const { Cell::new(false) };
    static INIT_STAGE: Cell<&'static str> = const { Cell::new("GPU") };
    static LAST_ERROR: Cell<Option<(&'static str, i32, Instant)>> = const { Cell::new(None) };
}
fn init_failure(e: &windows::core::Error, fallback: bool) {
    let name = INIT_STAGE.get();
    let code = e.code().0;
    if LAST_ERROR.get().is_some_and(|(n, c, t)| n == name && c == code && t.elapsed() < Duration::from_secs(30)) { return; }
    LAST_ERROR.set(Some((name, code, Instant::now())));
    let r = screen();
    let what = if fallback { "动画捕获失败，改用静态帧" } else { "动画不可用" };
    log(&format!("{what} [{name}] 0x{code:08X} {e} · {}×{} · {} · {}", r.right-r.left, r.bottom-r.top, crate::feedback::versions(), crate::feedback::cards()));
}

#[cfg(feature = "shot")]
pub fn probe_init() -> String {
    unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
    let mut lines = Vec::new();
    for enabled in [false, true] {
        let result = Gpu::new_with_studio(HWND::default(), enabled).and_then(|g| {
            g.clear();
            g.present()?;
            Ok(g.studio.is_some())
        });
        lines.push(format!("GPU 请求捕获={enabled} 实时捕获={result:?} 阶段={}", INIT_STAGE.get()));
    }
    lines.join(" / ")
}

impl Gpu {
    /// 预热时只准备设备和一张小画布，拿到动画路径再分配实际像素。
    fn new(h: HWND) -> Result<Gpu> { Self::new_with_studio(h, !crate::sys::win10()) }
    fn new_with_studio(h: HWND, with_studio: bool) -> Result<Gpu> {
        INIT_STAGE.set("GPU");
        let none = windows::core::Error::empty;
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).stage("D3D11CreateDevice")?;
            let (dev, ctx) = (dev.ok_or_else(none)?, ctx.ok_or_else(none)?);
            // 捕获在系统的线程上送来画面，会和动画线程同时用到它
            if let Ok(m) = ctx.cast::<ID3D11Multithread>() { let _ = m.SetMultithreadProtected(true); }
            let dxgi: IDXGIDevice = dev.cast().stage("DXGI.cast")?;
            // 最多排一帧：跟手，也让「画过几帧」和「上了屏」对得上
            if let Ok(d) = dxgi.cast::<IDXGIDevice1>() { let _ = d.SetMaximumFrameLatency(1); }
            let home = home(h);
            let area = RECT { right: home.left + 16, bottom: home.top + 16, ..home };
            Self::canvas(dev, ctx, dxgi, screen(), area, with_studio)
        }
    }

    fn canvas(dev: ID3D11Device, ctx: ID3D11DeviceContext, dxgi: IDXGIDevice, desk: RECT, area: RECT, with_studio: bool) -> Result<Gpu> {
        let none = windows::core::Error::empty;
        unsafe {
            let (v, p) = shaders()?;
            let (mut vs, mut ps, mut il, mut sm, mut bl) = (None, None, None, None, None);
            dev.CreateVertexShader(v, None, Some(&mut vs)).stage("CreateVertexShader")?;
            dev.CreatePixelShader(p, None, Some(&mut ps)).stage("CreatePixelShader")?;
            let e = |n, off| D3D11_INPUT_ELEMENT_DESC { SemanticName: n, Format: DXGI_FORMAT_R32G32_FLOAT, AlignedByteOffset: off, InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA, ..Default::default() };
            dev.CreateInputLayout(&[e(s!("POSITION"), 0), e(s!("TEXCOORD"), 8)], v, Some(&mut il)).stage("CreateInputLayout")?;
            dev.CreateSamplerState(&D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_ANISOTROPIC, MaxAnisotropy: 16, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default() }, Some(&mut sm)).stage("CreateSamplerState")?;
            // 预乘透明度混合
            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC { BlendEnable: true.into(), SrcBlend: D3D11_BLEND_ONE, DestBlend: D3D11_BLEND_INV_SRC_ALPHA, BlendOp: D3D11_BLEND_OP_ADD, SrcBlendAlpha: D3D11_BLEND_ONE, DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA, BlendOpAlpha: D3D11_BLEND_OP_ADD, RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8 };
            dev.CreateBlendState(&bd, Some(&mut bl)).stage("CreateBlendState")?;
            // 网格会翻折，双面都画
            let mut rs = None;
            dev.CreateRasterizerState(&D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() }, Some(&mut rs)).stage("CreateRasterizerState")?;
            let buf = |n: usize, bind: D3D11_BIND_FLAG| -> Result<ID3D11Buffer> {
                let mut b = None;
                dev.CreateBuffer(&D3D11_BUFFER_DESC { ByteWidth: n as u32, Usage: D3D11_USAGE_DYNAMIC, BindFlags: bind.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default() }, None, Some(&mut b)).stage("CreateBuffer")?;
                b.ok_or_else(none)
            };
            let (vb, cb) = (buf(MAX_V * 16, D3D11_BIND_VERTEX_BUFFER)?, buf(size_of::<Consts>(), D3D11_BIND_CONSTANT_BUFFER)?);

            let face = Face::new(&dev, area)?;
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dxgi).stage("DCompositionCreateDevice")?;
            // 置顶画布一建出来就带 WS_EX_TOPMOST，避免首次显示系统偶发未置顶
            let top = Stage::new(&comp, desk, true)?;
            hang(&top.vis, &face, desk).stage("DComp.bind")?;
            comp.Commit().stage("comp.Commit")?;
            ctx.IASetInputLayout(il.as_ref());
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&16), Some(&0));
            ctx.VSSetShader(vs.as_ref(), None);
            ctx.PSSetShader(ps.as_ref(), None);
            ctx.PSSetSamplers(0, Some(&[sm]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            ctx.OMSetBlendState(bl.as_ref(), None, u32::MAX);
            ctx.RSSetState(rs.as_ref());
            aim(&ctx, area);
            // #132：捕获会话取不到时保留 D3D 和合成画布，沿用静态帧路径。
            let rejected = LAST_ERROR.get().is_some_and(|(name, code, t)| {
                name == "CreateForWindow" && code == E_INVALIDARG.0 && t.elapsed() < Duration::from_secs(30)
            });
            let studio = if with_studio && !rejected {
                let capture = || -> Result<Studio> {
                    let winrt = CreateDirect3D11DeviceFromDXGIDevice(&dxgi).stage("WinRT.device")?.cast().stage("WinRT.cast")?;
                    Studio::new(&dev, &winrt, desk)
                };
                capture().inspect_err(|e| init_failure(e, true)).ok().map(Rc::new)
            } else { None };
            Ok(Gpu { dev, ctx, vb, vertices: Vec::with_capacity(MAX_V).into(), cb, top, mid: std::cell::RefCell::new(None), face: face.into(), comp, desk, need: Cell::default(), loose: Cell::new(false), studio, up: Cell::new(false), on_top: Cell::new(true), z: Cell::new(0), drawn: Cell::new(None), last: Cell::new(None), whole: Cell::new(true), dirty: Cell::new(false) })
        }
    }

    fn fill<T: Copy>(&self, b: &ID3D11Buffer, v: &[T]) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(b, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            std::ptr::copy_nonoverlapping(v.as_ptr(), m.pData as *mut T, v.len());
            self.ctx.Unmap(b, 0);
        }
        Ok(())
    }

    /// 接下来要画到 n 这一片：画布不够大就换一张，盖住碰到的每块屏。上一帧还有画面时只加大，不丢掉已经在画的屏
    fn cover(&self, n: RECT) -> Result<()> {
        if self.need.get() == n { return Ok(()); }
        if let Some(t) = touched(&monitors(), n) { self.ensure_area(t)?; }
        self.need.set(n);
        Ok(())
    }
    fn ensure_area(&self, t: RECT) -> Result<()> {
        let old = self.face.borrow().area;
        let pixels = |r: RECT| i64::from(r.right - r.left) * i64::from(r.bottom - r.top);
        // 同屏交替飞行尽量复用，上一轮的整屏拖动画布不必常驻。
        if inside(t, old) && (self.last.get().is_some() || pixels(old) <= pixels(t) * 2) { return Ok(()); }
        let area = if self.last.get().is_some() { both(old, t) } else { t };
        let new = Face::new(&self.dev, area)?;
        self.need.set(RECT::default());
        unsafe { self.ctx.OMSetRenderTargets(None, None); aim(&self.ctx, area); }
        *self.face.borrow_mut() = new;
        self.loose.set(true);
        self.drawn.set(None);
        self.last.set(None);
        self.whole.set(true);
        Ok(())
    }
    fn clear(&self) {
        let f = self.face.borrow();
        f.wait_slot();
        if let Some(slot) = &f.slot { slot.1.set(false); }
        unsafe {
            self.ctx.OMSetRenderTargets(Some(&[Some(f.rtv.clone())]), None);
            self.ctx.ClearRenderTargetView(&f.rtv, &[0.0; 4]);
        }
    }
    fn present(&self) -> Result<()> {
        #[cfg(feature = "shot")]
        probe::frame(self);
        let (now, last) = (self.drawn.take(), self.last.get());
        self.last.set(now);
        let mut d = match (now, last) { (Some(a), Some(b)) => Some(both(a, b)), (a, b) => a.or(b) };
        if self.whole.replace(false) { d = None; }
        let mut p = DXGI_PRESENT_PARAMETERS::default();
        if let Some(r) = &mut d { (p.DirtyRectsCount, p.pDirtyRects) = (1, r); }
        let f = self.face.borrow();
        let res = if self.loose.replace(false) {
            // 新画布先画好，再和位置一起换上去
            unsafe { self.chain_first(&f).and_then(|()| DwmFlush()) }
        } else {
            unsafe { f.chain.Present1(1, DXGI_PRESENT(0), &p).ok() }
        };
        self.dirty.set(res.is_err() || now.is_some());
        res
    }
    /// 把指定 Face 挂到当前持有交换链的阶段视觉节点上并提交
    unsafe fn hang_active(&self, f: &Face) -> Result<()> {
        if self.on_top.get() {
            hang(&self.top.vis, f, self.desk)?;
        } else if let Some(m) = self.mid.borrow().as_ref() {
            hang(&m.vis, f, self.desk)?;
        } else {
            return Ok(());
        }
        self.comp.Commit()
    }
    unsafe fn chain_first(&self, f: &Face) -> Result<()> {
        f.chain.Present(0, DXGI_PRESENT(0)).ok()?;
        self.hang_active(f)
    }
    /// 叠一个变形的画面上去。pad 是网格向外多画的像素，用于抗锯齿边缘和阴影
    fn lay(&self, c: &Cap, (cols, rows): (usize, usize), pad: f32, radius: f32, shade: f32, alpha: f32, pos: impl Fn(f32, f32) -> (f32, f32)) -> Result<()> {
        let Some((_, srv, tw, th)) = &c.tex else { return Ok(()) };
        #[cfg(feature = "shot")]
        { *probe::SOURCE.lock().unwrap() = c.size; }
        let (w, h) = (c.size.0 as f32, c.size.1 as f32);
        let area = self.face.borrow().area;
        let (aw, ah) = ((area.right - area.left) as f32, (area.bottom - area.top) as f32);
        let (pu, pv) = (pad / w, pad / h);
        // 外圈单独占一格，内部均匀
        let grid = |i: usize, n: usize, p: f32| {
            if i == 0 { -p } else if i == n + 2 { 1.0 + p } else { (i - 1) as f32 / n as f32 }
        };
        let pt = |u: f32, v: f32| { let (x, y) = pos(u, v); [(x - area.left as f32) / aw * 2.0 - 1.0, 1.0 - (y - area.top as f32) / ah * 2.0, u, v] };
        // 按原顺序发出两个三角形，保留上一行，避免高刷屏每帧分配上百个行缓冲。
        let mut out = self.vertices.borrow_mut();
        out.clear();
        let mut row = [[0.0; 4]; 103];
        debug_assert!(cols + 3 <= row.len());
        for y in 0..=rows + 2 {
            let v = grid(y, rows, pv);
            let mut left = row[0];
            for x in 0..=cols + 2 {
                let next = pt(grid(x, cols, pu), v);
                if y != 0 && x != 0 {
                    out.extend([left, row[x], row[x - 1], row[x - 1], row[x], next]);
                }
                left = row[x];
                row[x] = next;
            }
        }
        debug_assert!(out.len() <= MAX_V);
        out.truncate(MAX_V);
        if let Some(r) = extent(&out, (aw, ah)) { self.drawn.set(Some(self.drawn.get().map_or(r, |d| both(d, r)))); }
        self.fill(&self.vb, &out)?;
        self.fill(&self.cb, &[Consts { size: [w, h], scale: [w / *tw as f32, h / *th as f32], radius, shade, alpha, soft: pad, trim: [c.trim.0 as f32, c.trim.1 as f32], _pad: [0.0; 2] }])?;
        unsafe {
            self.ctx.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
            self.ctx.Draw(out.len() as u32, 0);
        }
        Ok(())
    }
    fn mid_hwnd(&self) -> Option<HWND> { self.mid.borrow().as_ref().map(|m| m.hwnd.0) }
    fn normalize_layer(layer: Layer, own_mid: Option<HWND>) -> Layer {
        match layer {
            Layer::Top(after) => Layer::Top(after),
            Layer::Mid(z) => Layer::Mid(if own_mid == Some(z) { HWND_TOP } else { z }),
        }
    }
    fn layer_target_valid(layer: Layer) -> bool {
        match layer {
            Layer::Top(None) | Layer::Mid(HWND_TOP) => true,
            Layer::Top(Some(h)) => topmost(h),
            Layer::Mid(z) => unsafe { IsWindow(Some(z)) }.as_bool() && !topmost(z),
        }
    }
    fn cache_key(layer: Layer) -> (bool, isize) {
        match layer {
            Layer::Top(after) => (true, after.unwrap_or(HWND_TOPMOST).0 as isize),
            Layer::Mid(z) => (false, z.0 as isize),
        }
    }
    /// 拖动缓存命中条件：普通层已显示、缓存前驱一致，且普通层画布实际仍紧挨在目标窗口正前方
    fn drag_cache_valid(up: bool, on_top: bool, cached_z: isize, above: HWND, target_prev: Option<HWND>, own_mid: Option<HWND>) -> bool {
        up && !on_top && cached_z == above.0 as isize && own_mid.is_some() && target_prev == own_mid
    }
    fn show_top(&self, after: Option<HWND>) -> std::result::Result<(), PlaceErr> {
        // 置顶画布绝不插到普通窗口后面，避免掉进普通层；
        // 相对置顶（Some(h)）在目标取消置顶/失效/UIPI 拒绝时返回可恢复定位错误，绝不静默升级为绝对 HWND_TOPMOST 盖住其他置顶窗口；
        // 仅在调用方显式请求绝对置顶（None）时，针对隐藏 IME 窗口导致的偶发置顶失效做 HWND_TOP -> HWND_TOPMOST 重试
        let swp = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        let switched = !self.on_top.get();
        if let Some(h) = after {
            if h == self.top.hwnd.0 || !topmost(h) {
                if !switched && self.up.replace(false) {
                    unsafe { let _ = ShowWindow(self.top.hwnd.0, SW_HIDE); }
                }
                return Err(PlaceErr::TargetGone);
            }
        }
        if switched {
            let bound = {
                let face = self.face.borrow();
                unsafe { hang(&self.top.vis, &face, self.desk).and_then(|()| self.comp.Commit()) }
            };
            if let Err(e) = bound {
                unsafe {
                    let _ = self.top.vis.SetContent(None);
                    let _ = self.comp.Commit();
                }
                return Err(PlaceErr::Fatal(e));
            }
        }
        let placed: std::result::Result<HWND, PlaceErr> = unsafe {
            match after {
                None => {
                    let ok = SetWindowPos(self.top.hwnd.0, Some(HWND_TOPMOST), 0, 0, 0, 0, swp | SWP_SHOWWINDOW).is_ok()
                        && topmost(self.top.hwnd.0)
                        && IsWindowVisible(self.top.hwnd.0).as_bool();
                    if ok {
                        Ok(HWND_TOPMOST)
                    } else {
                        // 隐藏 IME 窗口导致系统偶发未置顶/未显示：先提到前再置顶重试一次
                        let _ = SetWindowPos(self.top.hwnd.0, Some(HWND_TOP), 0, 0, 0, 0, swp | SWP_SHOWWINDOW);
                        match SetWindowPos(self.top.hwnd.0, Some(HWND_TOPMOST), 0, 0, 0, 0, swp | SWP_SHOWWINDOW) {
                            Ok(()) if topmost(self.top.hwnd.0) && IsWindowVisible(self.top.hwnd.0).as_bool() => Ok(HWND_TOPMOST),
                            Ok(()) => Err(PlaceErr::Fatal(windows::core::Error::empty())),
                            Err(e) => Err(PlaceErr::Fatal(e)),
                        }
                    }
                }
                Some(h) => {
                    let res = SetWindowPos(self.top.hwnd.0, Some(h), 0, 0, 0, 0, swp | SWP_SHOWWINDOW);
                    let still_top = topmost(self.top.hwnd.0);
                    let visible = IsWindowVisible(self.top.hwnd.0).as_bool();
                    if res.is_ok() && still_top && visible {
                        Ok(h)
                    } else {
                        // 若目标在定位瞬间取消置顶并把 top 拖出置顶层（!still_top），返回 Fatal 由上层重建干净的 top Stage
                        Err(match res {
                            Err(e) if still_top && is_uipi_denied(&e) => PlaceErr::UipiDenied,
                            Err(e) if still_top && (is_target_invalid(&e) || !IsWindow(Some(h)).as_bool() || !topmost(h)) => PlaceErr::TargetGone,
                            Err(e) => PlaceErr::Fatal(e),
                            Ok(()) => PlaceErr::Fatal(windows::core::Error::empty()),
                        })
                    }
                }
            }
        };
        let final_z = match placed {
            Ok(z) => z,
            Err(e) => {
                unsafe { let _ = ShowWindow(self.top.hwnd.0, SW_HIDE); }
                if switched {
                    unsafe {
                        let _ = self.top.vis.SetContent(None);
                        let _ = self.comp.Commit();
                    }
                } else {
                    self.up.set(false);
                }
                return Err(e);
            }
        };
        // 确认新画布已显示且置顶后，再切状态并收起普通层画布
        if switched {
            self.on_top.set(true);
            if let Some(m) = self.mid.borrow().as_ref() {
                park(m.hwnd.0);
                unsafe {
                    let _ = m.vis.SetContent(None);
                    let _ = self.comp.Commit();
                    if IsWindowVisible(m.hwnd.0).as_bool() {
                        return Err(PlaceErr::Fatal(windows::core::Error::empty()));
                    }
                }
            }
        }
        self.up.set(true);
        self.z.set(final_z.0 as isize);
        Ok(())
    }
    fn showing_top(&self) -> bool { self.up.get() && self.on_top.get() }
    /// 按显式目标层级显示覆盖画布；严格区分 SetWindowPos 的 UIPI 权限拒绝与 DComp/图形故障，
    /// 不静默升级为置顶，也不越过不可访问的普通窗口
    fn show(&self, layer: Layer) -> std::result::Result<(), PlaceErr> {
        match layer {
            Layer::Top(after) => self.show_top(after),
            Layer::Mid(raw_z) => {
                if raw_z != HWND_TOP && (topmost(raw_z) || !unsafe { IsWindow(Some(raw_z)) }.as_bool()) {
                    if !self.on_top.get() && self.up.replace(false) {
                        if let Some(m) = self.mid.borrow().as_ref() { park(m.hwnd.0); }
                    }
                    return Err(PlaceErr::TargetGone);
                }
                let mut slot = self.mid.borrow_mut();
                let created = slot.is_none();
                if created {
                    *slot = Some(Stage::new(&self.comp, self.desk, false).map_err(PlaceErr::Fatal)?);
                }
                let m = slot.as_ref().unwrap();
                let z = if raw_z == m.hwnd.0 { HWND_TOP } else { raw_z };
                let switched = self.on_top.get();
                let needs_bind = switched || created;
                if needs_bind {
                    let bound = {
                        let face = self.face.borrow();
                        unsafe { hang(&m.vis, &face, self.desk).and_then(|()| self.comp.Commit()) }
                    };
                    if let Err(e) = bound {
                        unsafe {
                            let _ = m.vis.SetContent(None);
                            let _ = self.comp.Commit();
                        }
                        if !switched { self.up.set(false); }
                        park(m.hwnd.0);
                        return Err(PlaceErr::Fatal(e));
                    }
                }
                let placed = unsafe {
                    SetWindowPos(m.hwnd.0, Some(z), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW)
                };
                // 定位失败（含 UIPI 拒绝访问、目标句柄已失效）或极窄竞态下被带进置顶层：回滚绑定/销毁受污染句柄并返回对应错误
                let tainted = topmost(m.hwnd.0);
                let visible = unsafe { IsWindowVisible(m.hwnd.0).as_bool() };
                if placed.is_err() || tainted || !visible {
                    if needs_bind && !tainted {
                        unsafe {
                            let _ = m.vis.SetContent(None);
                            let _ = self.comp.Commit();
                        }
                    }
                    if !switched {
                        self.up.set(false);
                    }
                    if tainted { *slot = None; } else { park(m.hwnd.0); }
                    return Err(match placed {
                        Err(e) if !tainted && is_uipi_denied(&e) => PlaceErr::UipiDenied,
                        Err(e) if !tainted && (is_target_invalid(&e) || (z != HWND_TOP && !unsafe { IsWindow(Some(z)) }.as_bool())) => PlaceErr::TargetGone,
                        Err(e) => PlaceErr::Fatal(e),
                        Ok(()) => PlaceErr::Fatal(windows::core::Error::empty()),
                    });
                }
                drop(slot);
                if switched {
                    self.on_top.set(false);
                    unsafe {
                        let _ = ShowWindow(self.top.hwnd.0, SW_HIDE);
                        let _ = self.top.vis.SetContent(None);
                        let _ = self.comp.Commit();
                        if IsWindowVisible(self.top.hwnd.0).as_bool() {
                            return Err(PlaceErr::Fatal(windows::core::Error::empty()));
                        }
                    }
                }
                self.up.set(true);
                self.z.set(z.0 as isize);
                Ok(())
            }
        }
    }
    /// 同 show，已经在那个位置且目标层级仍有效就不动
    fn place(&self, layer: Layer) -> std::result::Result<(), PlaceErr> {
        let norm = Self::normalize_layer(layer, self.mid_hwnd());
        let (want_top, z) = Self::cache_key(norm);
        if self.up.get() && self.on_top.get() == want_top && self.z.get() == z && Self::layer_target_valid(norm) {
            return Ok(());
        }
        self.show(norm)
    }
    /// 拖动专用定位：先确认目标窗口仍有效，再除缓存键外核验普通层画布当前实际紧贴在 target 正前方，避免重排后误命中缓存
    fn place_drag(&self, target: HWND, above: HWND) -> std::result::Result<(), PlaceErr> {
        if !unsafe { IsWindow(Some(target)) }.as_bool() {
            return Err(PlaceErr::TargetGone);
        }
        let own_mid = self.mid_hwnd();
        let norm = if own_mid == Some(above) { HWND_TOP } else { above };
        let target_prev = unsafe { GetWindow(target, GW_HWNDPREV) }.ok();
        if Self::drag_cache_valid(self.up.get(), self.on_top.get(), self.z.get(), norm, target_prev, own_mid) {
            return Ok(());
        }
        self.show(Layer::Mid(norm))
    }
    fn hide(&self) -> Result<()> {
        // 最后一张窗口纹理还绑在像素着色器上。解绑后，只有待保存的预览需要继续持有它。
        unsafe { self.ctx.PSSetShaderResources(0, Some(&[None])); }
        let was_up = self.up.replace(false);
        let needs_clear = was_up || self.dirty.get();
        if !needs_clear { return Ok(()); }
        if was_up {
            unsafe {
                // 置顶画布只隐藏、永不进入普通层；普通层画布沉到底部隐藏、永不升格为置顶
                let _ = ShowWindow(self.top.hwnd.0, SW_HIDE);
                if let Some(m) = self.mid.borrow().as_ref() { park(m.hwnd.0); }
            }
        }
        // 即使未成功上屏（例如拖动因 UIPI 提前退出或托盘窗口提前消失），只要交换链已提交过画面，
        // 仍须清空并重置脏矩形状态，避免下次复用同一 GPU 启动置顶动画时闪出残留帧
        self.clear();
        let presented = {
            let f = self.face.borrow();
            unsafe {
                if self.loose.replace(false) {
                    self.chain_first(&f)
                } else {
                    f.chain.Present(0, DXGI_PRESENT(0)).ok()
                }
            }
        };
        if presented.is_ok() { self.dirty.set(false); }
        self.drawn.set(None);
        self.last.set(None);
        self.whole.set(true);
        presented
    }
    /// 闲着：放掉画布，只留设备和取景的捕获（见 Studio），下次要画时 cover 会重新建
    fn slim(&self) {
        let (l, t) = (self.desk.left, self.desk.top);
        let small = RECT { left: l, top: t, right: l + 16, bottom: t + 16 };
        if self.face.borrow().area == small { return; }
        let Ok(new) = Face::new(&self.dev, small) else { return };
        unsafe {
            // 先确认 DComp 视觉节点已成功切到小画布，再更新本地状态；绑定失败时保留原状态以待下次恢复
            if self.hang_active(&new).is_err() { return; }
            self.ctx.OMSetRenderTargets(None, None);
            self.ctx.PSSetShaderResources(0, Some(&[None]));
            aim(&self.ctx, small);
            *self.face.borrow_mut() = new;
            self.ctx.Flush();
        }
        crate::gfx::relax(&self.dev);
        self.need.set(RECT::default());
        self.loose.set(false);
        self.whole.set(true);
        self.dirty.set(false);
    }
    /// 将刚通过 WGC 捕获到的窗口 GPU 纹理直接缩存为最小化预览帧（避免最小化瞬间抓不到或与动画抢时机）
    fn save_shot(&self, h: HWND, cap: &Cap) {
        if !tasks::can_capture() { return; }
        let Some((src, _, tw, th)) = &cap.tex else { return };
        let (w, ht) = (cap.size.0.clamp(0, *tw as i32) as u32, cap.size.1.clamp(0, *th as i32) as u32);
        if w < 16 || ht < 16 { return; }
        unsafe {
            let mut d = D3D11_TEXTURE2D_DESC::default();
            src.GetDesc(&mut d);
            // 大窗口先在显卡上缩小再读回来；缩不了就照旧读整张
            let k = shrink_by(w, ht);
            let mini = if k > 0 && (w >> k).min(ht >> k) >= 16 {
                halved(&self.dev, &self.ctx, src, w, ht, k)
            } else { None };
            let (st, w, ht) = if let Some(st) = mini {
                (st, w >> k, ht >> k)
            } else {
                let Some(st) = staging(&self.dev, d, w, ht) else { return };
                self.ctx.CopySubresourceRegion(&st, 0, 0, 0, 0, src, 0, Some(&D3D11_BOX {
                    left: 0, top: 0, front: 0, right: w, bottom: ht, back: 1
                }));
                (st, w, ht)
            };
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_ok() {
                let pitch = m.RowPitch as usize;
                let total = pitch.saturating_mul(ht as usize);
                if !m.pData.is_null() && pitch >= (w * 4) as usize && total >= (ht as usize - 1) * pitch + (w * 4) as usize {
                    let raw = std::slice::from_raw_parts(m.pData as *const u8, total);
                    tasks::store_bgra_pitch(h.0 as isize, raw, pitch, w, ht);
                }
                self.ctx.Unmap(&st, 0);
            }
        }
    }
}

/// 预览帧先在显卡上缩小几次（每次减半）：缩完仍不小于成品的两倍，最后一步再由处理器取均值，清晰度不变
fn shrink_by(w: u32, h: u32) -> u32 { (w / (448 * 2)).max(h / (260 * 2)).checked_ilog2().unwrap_or(0) }
unsafe fn staging(dev: &ID3D11Device, mut d: D3D11_TEXTURE2D_DESC, w: u32, h: u32) -> Option<ID3D11Texture2D> {
    (d.Width, d.Height, d.MipLevels) = (w, h, 1);
    (d.BindFlags, d.MiscFlags, d.Usage, d.CPUAccessFlags) = (0, 0, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32);
    let mut out = None;
    dev.CreateTexture2D(&d, None, Some(&mut out)).ok()?;
    out
}
/// 只保留一条原图的 mip 链，逐段写到最终读回纹理，仅 Map 一次。
/// 段边界必须对齐所有缩小层，否则仍用整高，避免奇数高度改变滤波中心。
unsafe fn halved(dev: &ID3D11Device, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D, w: u32, h: u32, k: u32) -> Option<ID3D11Texture2D> {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    src.GetDesc(&mut d);
    let st = staging(dev, d, w >> k, h >> k)?;
    let unit = 1 << k;
    let band = if h % unit == 0 { h.min(128.max(unit)) } else { h };
    let d = D3D11_TEXTURE2D_DESC { Width: w, Height: band, MipLevels: k + 1, ArraySize: 1, Usage: D3D11_USAGE_DEFAULT, BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32, CPUAccessFlags: 0, MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32, ..d };
    let (mut t, mut v) = (None, None);
    dev.CreateTexture2D(&d, None, Some(&mut t)).ok()?;
    let t: ID3D11Texture2D = t?;
    dev.CreateShaderResourceView(&t, None, Some(&mut v)).ok()?;
    let view = v?;
    for top in (0..h).step_by(band as usize) {
        let bottom = h.min(top + band);
        ctx.CopySubresourceRegion(&t, 0, 0, 0, 0, src, 0, Some(&D3D11_BOX {
            left: 0, top, front: 0, right: w, bottom, back: 1
        }));
        ctx.GenerateMips(&view);
        ctx.CopySubresourceRegion(&st, 0, 0, top >> k, 0, &t, k, Some(&D3D11_BOX {
            left: 0, top: 0, front: 0, right: w >> k, bottom: (bottom - top) >> k, back: 1
        }));
    }
    Some(st)
}

/// 窗口现在的画面（BGRA，不透明）。还没画出内容、整张一个颜色时返回 None，稍后再拍。最后一项：有大片没画过的地方
fn still(h: HWND) -> Option<(i32, i32, Vec<u8>, bool)> {
    use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
    let (f, mut r) = (frame(h)?, RECT::default());
    unsafe {
        GetWindowRect(h, &mut r).ok()?;
        let (w, t) = (r.right - r.left, r.bottom - r.top);
        if w < 16 || t < 16 || w > 8192 || t > 8192 { return None; }
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -t, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let Ok(bm) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) else { let _ = DeleteDC(dc); return None };
        let old = SelectObject(dc, bm.into());
        // 2 = PW_RENDERFULLCONTENT
        let ok = PrintWindow(h, dc, PRINT_WINDOW_FLAGS(2)).as_bool() && !bits.is_null();
        let _ = GdiFlush();
        let px = ok.then(|| crop(std::slice::from_raw_parts(bits as *const u8, (w * t * 4) as usize), (w, t), [f.l as i32 - r.left, f.t as i32 - r.top, f.r as i32 - r.left, f.b as i32 - r.top]));
        SelectObject(dc, old);
        let _ = DeleteObject(bm.into());
        let _ = DeleteDC(dc);
        px.flatten()
    }
}
/// 从 w×h 的画面里裁出 [左, 上, 右, 下]，并设为不透明；全是一个颜色时返回 None
fn crop(px: &[u8], (w, h): (i32, i32), b: [i32; 4]) -> Option<(i32, i32, Vec<u8>, bool)> {
    let (l, t, r, b) = (b[0].clamp(0, w), b[1].clamp(0, h), b[2].clamp(0, w), b[3].clamp(0, h));
    if r <= l || b <= t { return None; }
    let mut o = Vec::with_capacity(((r - l) * (b - t) * 4) as usize);
    for y in t..b { o.extend_from_slice(&px[((y * w + l) * 4) as usize..((y * w + r) * 4) as usize]); }
    // 没画过的地方连透明度都是 0
    let hollow = o.chunks_exact(4).filter(|p| **p == [0; 4]).count() * 4 > o.len() / 4;
    for p in o.chunks_exact_mut(4) { p[3] = 255; }
    let one = o[..4].to_vec();
    o.chunks_exact(4).any(|p| p != one).then_some((r - l, b - t, o, hollow))
}

/// 屏幕上这一块现在的样子
fn blit(b: Box4) -> Option<(i32, i32, Vec<u8>)> {
    let (w, h) = (b.w() as i32, b.h() as i32);
    unsafe {
        let sdc = GetDC(None);
        let dc = CreateCompatibleDC(Some(sdc));
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let mut out = None;
        if let Ok(bm) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, bm.into());
            let ok = BitBlt(dc, 0, 0, w, h, Some(sdc), b.l as i32, b.t as i32, SRCCOPY | CAPTUREBLT).is_ok() && !bits.is_null();
            let _ = GdiFlush();
            if ok {
                let mut v = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize).to_vec();
                for p in v.chunks_exact_mut(4) { p[3] = 255; }
                out = Some((w, h, v));
            }
            SelectObject(dc, old);
            let _ = DeleteObject(bm.into());
        }
        let _ = DeleteDC(dc);
        ReleaseDC(None, sdc);
        out
    }
}

/// 取景窗口：一个谁也看不见的窗口，要谁的画面就用系统缩略图把谁映进来，再捕获它自己。
/// 共用一个捕获会话，先用小帧池，按需求扩到常用尺寸或最大屏。
/// 部分驱动在帧池换尺寸时会累积显存计数，因此至多扩两次，不随窗口反复伸缩。
/// 缩略图不用窗口配合，藏起来的、最小化的也映得出来，换一个窗口只要一两帧
struct Studio {
    host: HWND,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    limit: (i32, i32),
    size: Cell<(i32, i32)>,
    thumb: Cell<isize>,
    /// 轮到谁在用（0 = 没人），上一个发出去的号
    who: Cell<u64>, last: Cell<u64>,
    /// 现在这位什么时候开始用的，拿到画面没有
    at: Cell<Instant>, fed: Cell<bool>,
    /// 映出来多大
    fit: Cell<(i32, i32)>,
    /// 记号：底边外多留的一条里的小黑块，也是一个缩略图。每次换窗口、改大小之后挪一次位置，
    /// 系统按先后处理，画面里记号到位了，前面的也就到位了。画面上记的时间靠不住：那是预计上屏的时间，正在合成的旧画面也会算成新的
    dot: HWND, dot_thumb: isize,
    /// 记号该在右边那格；看到它到位了没有
    right: Cell<bool>, sure: Cell<bool>,
    /// 读记号用
    peek: ID3D11Texture2D,
}
/// 底边外多留几像素；记号占 DOT×DOT，左格从 0 开始，右格从 2×DOT 开始
const DOT: i32 = 8;
/// 装进取景窗口要多大：放得下就原样，放不下按比例缩小
fn shrink_to((w, h): (i32, i32), (mw, mh): (i32, i32)) -> (i32, i32) {
    let k = (mw as f32 / w as f32).min(mh as f32 / h as f32).min(1.0);
    (((w as f32 * k).round() as i32).clamp(1, mw), ((h as f32 * k).round() as i32).clamp(1, mh))
}
impl Studio {
    fn new(d3d: &ID3D11Device, dev: &IDirect3DDevice, desk: RECT) -> Result<Studio> {
        let size = monitors().iter().fold((0, 0), |a: (i32, i32), m| (a.0.max(m.right - m.left), a.1.max(m.bottom - m.top)));
        let limit = if size.0 > 0 && size.1 > 0 { size } else { (desk.right - desk.left, desk.bottom - desk.top) };
        let size = (limit.0.min(64), limit.1.min(64));
        let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        unsafe {
            let d = D3D11_TEXTURE2D_DESC { Width: DOT as u32 * 3, Height: 1, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default() };
            let mut peek = None;
            d3d.CreateTexture2D(&d, None, Some(&mut peek)).stage("CreateTexture2D")?;
            let peek = peek.ok_or_else(windows::core::Error::empty)?;
            let host = CreateWindowExW(ex, crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, desk.left, desk.top, size.0, size.1 + DOT, None, None, None, None).stage("Studio.host")?;
            let dot = match CreateWindowExW(ex & !WS_EX_NOREDIRECTIONBITMAP, crate::GLASS_CLASS, PCWSTR::null(), WS_POPUP, desk.left, desk.top, DOT, DOT, None, None, None, None).stage("Studio.dot") { Ok(h) => h, Err(e) => { let _ = DestroyWindow(host); return Err(e); } };
            let mark = Cell::new(0);
            let make = || -> Result<(Direct3D11CaptureFramePool, GraphicsCaptureSession)> {
                // 先藏好再显示：合成器照样画它们，只是不上屏幕
                let on = BOOL::from(true);
                for h in [host, dot] {
                    SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA).stage("SetLayeredWindowAttributes")?;
                    DwmSetWindowAttribute(h, DWMWA_CLOAK, &on as *const _ as _, 4).stage("DwmSetWindowAttribute")?;
                    SetWindowPos(h, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW).stage("Studio.show")?;
                }
                // 涂黑，不然是透明的
                let dc = GetDC(Some(dot));
                let _ = PatBlt(dc, 0, 0, DOT, DOT, BLACKNESS);
                ReleaseDC(Some(dot), dc);
                mark.set(DwmRegisterThumbnail(host, dot).stage("DwmRegisterThumbnail")?);
                #[cfg(test)]
                if REJECT_HOST.get() { return Err(windows::core::Error::from_hresult(E_INVALIDARG)).stage("CreateForWindow"); }
                let item: GraphicsCaptureItem = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().stage("GraphicsCaptureItem.factory")?.CreateForWindow(host).stage("CreateForWindow")?;
                // 只要一张缓冲：拿到就复制走，不攒着
                let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(dev, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, SizeInt32 { Width: size.0, Height: size.1 + DOT }).stage("CreateFreeThreaded")?;
                let session = pool.CreateCaptureSession(&item).stage("CreateCaptureSession").inspect_err(|_| { let _ = pool.Close(); })?;
                let _ = session.SetIsCursorCaptureEnabled(false);
                let _ = session.SetIsBorderRequired(false);
                session.StartCapture().stage("StartCapture").inspect_err(|_| { let _ = session.Close(); let _ = pool.Close(); })?;
                Ok((pool, session))
            };
            let (pool, session) = match make() {
                Ok(x) => x,
                Err(e) => {
                    if mark.get() != 0 { let _ = DwmUnregisterThumbnail(mark.get()); }
                    let _ = DestroyWindow(host);
                    let _ = DestroyWindow(dot);
                    return Err(e);
                }
            };
            let dot_thumb = mark.get();
            Ok(Studio { host, pool, session, device: dev.clone(), limit, size: Cell::new(size), thumb: Cell::new(0), who: Cell::new(0), last: Cell::new(0), at: Cell::new(Instant::now()), fed: Cell::new(false), fit: Cell::new((0, 0)), dot, dot_thumb, right: Cell::new(false), sure: Cell::new(false), peek })
        }
    }
    /// 换窗口 h 来用，返回号码；前一位刚来还没拿到画面，就让它先拿（None = 等会儿再来）
    fn take(&self, h: HWND) -> Result<Option<u64>> {
        if self.who.get() != 0 && !self.fed.get() && self.at.get().elapsed() < Duration::from_millis(150) { return Ok(None); }
        self.free();
        self.thumb.set(unsafe { DwmRegisterThumbnail(self.host, h)? });
        self.last.set(self.last.get() + 1);
        self.who.set(self.last.get());
        self.at.set(Instant::now());
        self.fed.set(false);
        if let Err(e) = self.fit() { self.free(); return Err(e); }
        Ok(Some(self.who.get()))
    }
    fn free(&self) {
        let t = self.thumb.replace(0);
        if t != 0 { unsafe { let _ = DwmUnregisterThumbnail(t); } }
        self.who.set(0);
        self.fit.set((0, 0));
    }
    /// 窗口多大就映多大，改了大小跟着变
    fn fit(&self) -> Result<()> {
        unsafe {
            let z = DwmQueryThumbnailSourceSize(self.thumb.get())?;
            if z.cx < 1 || z.cy < 1 { return Err(windows::core::Error::empty()); }
            let d = shrink_to((z.cx, z.cy), self.limit);
            let size = self.size.get();
            if d.0 > size.0 || d.1 > size.1 {
                // 预热不分配大图。第一次就要大窗口时跳过中间尺寸，避免驱动长期记住旧帧。
                let medium = (self.limit.0.min(1280), self.limit.1.min(832));
                let (w, h) = if d.0 <= medium.0 && d.1 <= medium.1 { medium } else { self.limit };
                self.pool.Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 1, SizeInt32 { Width: w, Height: h + DOT })?;
                SetWindowPos(self.host, None, 0, 0, w, h + DOT, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)?;
                self.size.set((w, h));
                self.sure.set(false);
            }
            if d == self.fit.get() { return Ok(()); }
            DwmUpdateThumbnailProperties(self.thumb.get(), &DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: RECT { left: 0, top: 0, right: d.0, bottom: d.1 }, opacity: 255, fVisible: true.into(), ..Default::default() })?;
            // 紧跟着挪记号，次序不能反
            let right = !self.right.get();
            let x = if right { DOT * 2 } else { 0 };
            DwmUpdateThumbnailProperties(self.dot_thumb, &DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY, rcDestination: RECT { left: x, top: self.size.get().1, right: x + DOT, bottom: self.size.get().1 + DOT }, opacity: 255, fVisible: true.into(), ..Default::default() })?;
            self.right.set(right);
            self.sure.set(false);
            self.fit.set(d);
        }
        Ok(())
    }
    /// 最新的一帧。换窗口、改大小之前合成的不算
    fn frame(&self, ctx: &ID3D11DeviceContext) -> Result<Option<(Direct3D11CaptureFrame, ID3D11Texture2D)>> {
        let mut new: Option<Direct3D11CaptureFrame> = None;
        while let Ok(f) = self.pool.TryGetNextFrame() { if let Some(o) = new.replace(f) { let _ = o.Close(); } }
        let Some(f) = new else { return Ok(None) };
        let a: IDirect3DDxgiInterfaceAccess = f.Surface()?.cast()?;
        let t: ID3D11Texture2D = unsafe { a.GetInterface()? };
        if !self.sure.get() {
            let size = f.ContentSize()?;
            if (size.Width, size.Height) != (self.size.get().0, self.size.get().1 + DOT) { let _ = f.Close(); return Ok(None); }
            if !self.marked(ctx, &t)? { let _ = f.Close(); return Ok(None); }
            self.sure.set(true);
        }
        self.fed.set(true);
        Ok(Some((f, t)))
    }
    /// 画面里的记号在不在该在的那格
    fn marked(&self, ctx: &ID3D11DeviceContext, t: &ID3D11Texture2D) -> Result<bool> {
        unsafe {
            let y = (self.size.get().1 + DOT / 2) as u32;
            ctx.CopySubresourceRegion(&self.peek, 0, 0, 0, 0, t, 0, Some(&D3D11_BOX { left: 0, top: y, front: 0, right: DOT as u32 * 3, bottom: y + 1, back: 1 }));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.peek, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let on = |x: i32| *(m.pData as *const [u8; 4]).add(x as usize);
            let (l, r) = (on(DOT / 2)[3] > 127, on(DOT * 5 / 2)[3] > 127);
            ctx.Unmap(&self.peek, 0);
            Ok(l != r && r == self.right.get())
        }
    }
}
impl Drop for Studio {
    fn drop(&mut self) {
        self.free();
        let _ = self.session.Close();
        let _ = self.pool.Close();
        unsafe { let _ = DwmUnregisterThumbnail(self.dot_thumb); let _ = DestroyWindow(self.host); let _ = DestroyWindow(self.dot); }
    }
}
/// 占着取景窗口的凭据；id 是 0 = 还没轮到
struct Live { st: Rc<Studio>, id: u64 }
impl Drop for Live { fn drop(&mut self) { if self.id != 0 && self.st.who.get() == self.id { self.st.free(); } } }

/// 一个窗口的画面。live：还想要新的；取景窗口被别的窗口换走后就停在最后一张。
/// Windows 10 去不掉实时捕获的黄色边框，那里没有 live，只拍一张
/// fresh：窗口刚露面，可能还没画好，还能再等几次
/// trim：顶上、底下各有几行是空着的（见 seam.rs），画的时候换成紧挨着的那行内容，免得动画带出一条白线
struct Cap { hwnd: HWND, pinned: Option<Direct3D11CaptureFrame>, fresh: u32, live: Option<Live>, tex: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>, size: (i32, i32), trim: (i32, i32) }
impl Cap {
    fn new(g: &Gpu, h: HWND) -> Cap {
        let mut cap = Cap::blank(h);
        cap.live = g.studio.clone().map(|st| Live { st, id: 0 });
        cap
    }
    /// 在排队等取景窗口
    fn queued(&self) -> bool { self.live.as_ref().is_some_and(|l| l.id == 0) }
    /// 还没开始取
    fn blank(h: HWND) -> Cap { Cap { hwnd: h, pinned: None, fresh: 0, live: None, tex: None, size: (0, 0), trim: (0, 0) } }
    /// 拍一张静态画面，裁到看得见的边框
    fn still(&mut self, g: &Gpu) -> Result<()> {
        // 没响应的窗口会让拍照一直等下去
        if !awake(self.hwnd, 100) { return Ok(()); }
        if self.fresh > 0 { unsafe { let _ = RedrawWindow(Some(self.hwnd), None, None, RDW_INVALIDATE | RDW_UPDATENOW | RDW_FRAME | RDW_ALLCHILDREN); } }
        let Some((w, h, px, hollow)) = still(self.hwnd) else { return Ok(()) };
        if hollow && self.fresh > 0 { self.fresh -= 1; return Ok(()); }
        self.put(g, (w, h), &px)
    }
    /// 把一张现成的图当画面
    fn put(&mut self, g: &Gpu, (w, h): (i32, i32), px: &[u8]) -> Result<()> {
        let d = D3D11_TEXTURE2D_DESC { Width: w as u32, Height: h as u32, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_IMMUTABLE, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
        let (mut c, mut v) = (None, None);
        unsafe {
            g.dev.CreateTexture2D(&d, Some(&D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: w as u32 * 4, SysMemSlicePitch: 0 }), Some(&mut c))?;
            let c = c.ok_or_else(windows::core::Error::empty)?;
            g.dev.CreateShaderResourceView(&c, None, Some(&mut v))?;
            self.tex = Some((c, v.ok_or_else(windows::core::Error::empty)?, w as u32, h as u32));
        }
        self.size = (w, h);
        Ok(())
    }
    /// 单窗口收起时可以把已定格的原始帧直接交给着色器。下个窗口需要取景时才复制。
    fn unpin(&mut self, g: &Gpu) -> Result<()> {
        if self.pinned.is_some() {
            let (w, h) = self.size;
            let original = self.tex.take().ok_or_else(windows::core::Error::empty)?;
            if let Err(e) = self.copy(g, &original.0, w, h) {
                self.tex = Some(original);
                return Err(e);
            }
            unsafe { g.ctx.PSSetShaderResources(0, Some(&[None])); }
            drop(original);
            if let Some(f) = self.pinned.take() { let _ = f.Close(); }
        }
        Ok(())
    }
    fn poll(&mut self, g: &Gpu) -> Result<bool> { self.poll_frame(g, false) }
    fn poll_frame(&mut self, g: &Gpu, freeze: bool) -> Result<bool> {
        if self.pinned.is_some() {
            if freeze { return Ok(true); }
            self.unpin(g)?;
        }
        // 已经收起的量不出来，沿用之前的
        if there(self.hwnd) { self.trim = crate::seam::blanks(self.hwnd); }
        if self.live.is_none() && self.tex.is_none() { self.still(g)?; }
        let Some(l) = &mut self.live else { return Ok(self.tex.is_some()) };
        if l.id == 0 || l.st.who.get() != l.id {
            if self.tex.is_some() { self.live = None; return Ok(true); }
            l.id = 0;
            let Some(id) = l.st.take(self.hwnd)? else { return Ok(false) };
            l.id = id;
        }
        let _ = l.st.fit();
        let Some((f, t)) = l.st.frame(&g.ctx)? else { return Ok(self.tex.is_some()) };
        let (w, h) = l.st.fit.get();
        if freeze && w * h >= 1024 * 1024 {
            // 捕获帧尾部含取景标记，size 只记录有效像素，tw/th 用于计算纹理坐标。
            let mut d = D3D11_TEXTURE2D_DESC::default();
            unsafe { t.GetDesc(&mut d); }
            let mut srv = None;
            if d.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 && d.Width >= w as u32 && d.Height >= h as u32
                && unsafe { g.dev.CreateShaderResourceView(&t, None, Some(&mut srv)) }.is_ok()
            {
                if let Some(srv) = srv {
                    self.tex = Some((t, srv, d.Width, d.Height));
                    self.size = (w, h);
                    self.pinned = Some(f);
                    return Ok(true);
                }
            }
        }
        let copied = self.copy(g, &t, w, h);
        drop(t);
        let _ = f.Close();
        copied?;
        self.size = (w, h);
        Ok(true)
    }
    fn copy(&mut self, g: &Gpu, t: &ID3D11Texture2D, w: i32, h: i32) -> Result<()> {
        unsafe {
            if self.tex.as_ref().is_none_or(|x| (x.2, x.3) != (w as u32, h as u32)) {
                let d = D3D11_TEXTURE2D_DESC { Width: w as u32, Height: h as u32, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
                let (mut c, mut v) = (None, None);
                g.dev.CreateTexture2D(&d, None, Some(&mut c))?;
                let c = c.ok_or_else(windows::core::Error::empty)?;
                g.dev.CreateShaderResourceView(&c, None, Some(&mut v))?;
                self.tex = Some((c, v.ok_or_else(windows::core::Error::empty)?, w as u32, h as u32));
            }
            if let Some(x) = &self.tex { g.ctx.CopySubresourceRegion(&x.0, 0, 0, 0, 0, t, 0, Some(&D3D11_BOX { left: 0, top: 0, front: 0, right: w as u32, bottom: h as u32, back: 1 })); }
        }
        Ok(())
    }
}
impl Drop for Cap {
    fn drop(&mut self) {
        if let Some(frame) = self.pinned.take() {
            self.tex = None;
            let _ = frame.Close();
        }
    }
}

/// 自检：统计每帧间隔，并把画布（只含测试窗口的画面）隔几帧存成图片
#[cfg(feature = "shot")]
pub mod probe {
    use super::*;
    pub static SOURCE: Mutex<(i32, i32)> = Mutex::new((0, 0));
    pub static TIMES: Mutex<Vec<Instant>> = Mutex::new(Vec::new());
    /// 每隔几帧存一张；0 = 不存
    pub static EVERY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    pub static NAME: Mutex<String> = Mutex::new(String::new());
    pub(super) fn frame(g: &Gpu) {
        let n = { let mut t = TIMES.lock().unwrap(); t.push(Instant::now()); t.len() };
        let e = EVERY.load(std::sync::atomic::Ordering::Relaxed);
        if e == 0 || n % e != 0 { return; }
        let _ = unsafe { save(g, n) };
    }
    unsafe fn save(g: &Gpu, n: usize) -> Result<()> {
        let src: ID3D11Texture2D = g.face.borrow().rtv.GetResource()?.cast()?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut d);
        (d.BindFlags, d.MiscFlags, d.Usage, d.CPUAccessFlags) = (0, 0, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32);
        let mut t = None;
        g.dev.CreateTexture2D(&d, None, Some(&mut t))?;
        let t = t.ok_or_else(windows::core::Error::empty)?;
        g.ctx.CopyResource(&t, &src);
        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
        g.ctx.Map(&t, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
        // 缩小一半保存
        let (w, h) = (d.Width as usize / 2, d.Height as usize / 2);
        let mut o = vec![0u8; 54 + w * h * 4];
        o[0..2].copy_from_slice(b"BM");
        for (at, v) in [(2, (54 + w * h * 4) as i32), (10, 54), (14, 40), (18, w as i32), (22, -(h as i32)), (26, 1 | 32 << 16)] { o[at..at + 4].copy_from_slice(&v.to_le_bytes()); }
        for y in 0..h {
            let row = std::slice::from_raw_parts((m.pData as *const u8).add(y * 2 * m.RowPitch as usize), d.Width as usize * 4);
            for x in 0..w { o[54 + (y * w + x) * 4..][..4].copy_from_slice(&row[x * 8..x * 8 + 4]); }
        }
        g.ctx.Unmap(&t, 0);
        let _ = std::fs::write(crate::config::dir().join(format!("fx-{}-{n:03}.bmp", NAME.lock().unwrap())), o);
        Ok(())
    }
}

// ---------- 线程 ----------

/// 正在飞的画面数。有画面在飞时别的线程不拍背景遮罩：会把飞到一半的画面拍进去
static FLYING: AtomicUsize = AtomicUsize::new(0);
/// 有常驻捕获时只缩小画布，保留设备、捕获池和预热能力。
/// 没有常驻捕获时需重建设备，沿用原有的等待时间。
fn idle_limit(has_studio: bool) -> Duration {
    if has_studio { Duration::from_millis(240) } else { Duration::from_secs(12) }
}

/// 有些显示器按电源键时 Windows 仍认为屏幕亮着。输入和动画都闲置五分钟后
/// 释放常驻捕获，正常操作期间保留预热，避免每次最小化都重建设备。
fn capture_wait_ms(idle: Duration, input_ms: u32) -> u32 {
    let quiet = idle.min(Duration::from_millis(input_ms as u64));
    300_000u32.saturating_sub(quiet.as_millis() as u32)
}
/// 鼠标离开标题栏按钮后，预先取着的画面再留这么久
const WARM: Duration = Duration::from_secs(2);
/// 展开播完、真窗口恢复之后，画面至少再盖这么久，等它自己重画好。
/// 按时间算而不是按帧数：高刷新率的屏幕上两帧只有几毫秒，应用根本来不及重画，撤早了会闪
const LINGER: Duration = Duration::from_millis(50);
/// 应用一直没空也不再等
const LINGER_MAX: Duration = Duration::from_millis(180);

/// 一次动画要多少毫秒
fn span(back: bool) -> f32 { (if back { 315.0 } else { 350.0 }) / crate::glide::speed() }

// 收起、展开共用同一形变坐标。换向时反解进度，并在一小段时间内消掉速度差。
fn exponent(back: bool) -> f32 { if back { 1.45 } else { 1.08 } }
fn progress(back: bool, k: f32) -> (f32, f32) {
    let x = (if back { 1.0 - k } else { k }).clamp(0.0, 1.0);
    let n = exponent(back);
    (x.powf(n), n * x.powf(n - 1.0) * if back { -1.0 } else { 1.0 })
}
struct Turn { at: f32, len: f32, slope: f32 }

/// 展开途中真窗口一直藏着：这些守卫跟着画面走，画面怎么结束（播完、出错、退出）真窗口都会恢复
struct Hold { fade: Option<Fade>, shield: ShieldGuard, _quiet: Quiet }

/// 一段正在播的神奇效果。发起它的命令不必等它播完：之后每画一帧都带上它，
/// 所以连着操作几个窗口时各播各的，谁也不用加速让路
struct Flight {
    h: HWND, cap: Cap, b: Box4, s: Spot, rad: f32,
    /// true = 展开
    back: bool,
    /// 时间进度，0 到 1
    k: f32,
    ms: f32,
    turn: Option<Turn>,
    last: Option<Instant>,
    hold: Option<Hold>,
    shielded: bool, faded: bool, marked: bool,
    /// 展开到头、真窗口已恢复：(何时, 之后画了几帧)。画面接着盖一会儿
    tail: Option<(Instant, u32)>,
    /// 收进去的是最小化的窗口：它又露面了就让开；播完把这张画面留作预览
    iconic: bool,
    /// 停在现在的形状上，等着看窗口往哪边走
    pause: bool,
    dead: bool,
    /// 还在等画面。等的时候别的画面照飞，几个窗口一起还原、一起收起时也各等各的
    wait: Option<Wait>,
    /// 替身还顶在原处：(替身 host 句柄, 我们的画面已经画了几帧)。上了屏再撤替身、开始收
    stand: Option<(isize, u32)>,
}
impl Drop for Flight {
    /// 飞行动画无论正常收尾、启动失败还是 GPU 重置丢弃，仅撤掉它自己实际接管的替身实例
    fn drop(&mut self) {
        if let Some((host, _)) = self.stand.take() { leave_host(host); }
    }
}
/// since：何时开始等；seen：窗口露面、开始取画面的时间；tried：上次去取的时间
struct Wait { since: Instant, seen: Option<Instant>, tried: Option<Instant>, kind: &'static str, /** 我们还原它之前谁在前台 */ was: Option<HWND>, /** 什么时候请求的 */ asked: u32 }
impl Flight {
    fn new(h: HWND, cap: Cap, b: Box4, s: Spot, rad: f32, back: bool) -> Flight {
        Flight { h, cap, b, s, rad, back, k: 0.0, ms: span(back), turn: None, last: None, hold: None, shielded: false, faded: false, marked: false, tail: None, iconic: false, pause: false, dead: false, wait: None, stand: None }
    }
    /// 变形进度（0 是原样，1 是完全收进图标）和每毫秒的变化量。
    fn pose(&self) -> (f32, f32) {
        let (mut t, mut slope) = progress(self.back, self.k);
        if let Some(r) = &self.turn {
            let dt = self.k - r.at;
            let u = (1.0 - dt / r.len).max(0.0);
            t += r.slope * dt * u * u;
            slope += r.slope * u * (3.0 * u - 2.0);
        }
        (t.clamp(0.0, 1.0), slope / self.ms)
    }
    fn reverse(&mut self, back: bool, (t, speed): (f32, f32)) {
        let x = t.powf(1.0 / exponent(back));
        self.k = if back { 1.0 - x } else { x };
        self.back = back;
        self.ms = span(back);
        self.last = None;
        let slope = speed * self.ms - progress(back, self.k).1;
        // 修正项最大为 4/27 × slope × len。靠近端点时缩短过渡，防止冲出画布。
        let room = (if slope > 0.0 { 1.0 - t } else { t }).min(0.025);
        let len = (1.0 - self.k).min(0.12).min(6.75 * room / slope.abs().max(0.001));
        self.turn = (len > 0.0).then_some(Turn { at: self.k, len, slope });
    }
    fn advance(&mut self, now: Instant, haste: f32) {
        // 收起已有静止帧，展开从全透明开始，首帧直接走一小步。限制交换链首次
        // 提交和偶发调度停顿带来的时间跳跃，不把等待取景的时间算进运动。
        let period = crate::glide::first_dt();
        let dt = self.last.replace(now).map_or(period.min(0.008), |l|
            now.saturating_duration_since(l).as_secs_f32().min(period.max(0.012) * 1.5));
        self.k = (self.k + dt * 1000.0 / self.ms * haste).min(1.0);
    }
    /// 推进到现在
    /// alone：只有它一个在飞。应用正忙时问一声要等上十几毫秒，会让别的画面掉帧，所以有伴时不问、按最长的时间盖
    fn step(&mut self, g: &Gpu, now: Instant, haste: f32, alone: bool) {
        if self.dead || self.wait.is_some() { return; }
        if let Some((_, n)) = &mut self.stand {
            *n += 1;
            // 提交的画面要排队，过两三帧才真正上屏；撤早了会空一帧
            if *n <= 4 { return; }
            if let Some((host, _)) = self.stand.take() { leave_host(host); }
        }
        if self.pause { self.last = None; return; }
        if let Some((at, n)) = &mut self.tail {
            *n += 1;
            let el = at.elapsed();
            if el >= LINGER_MAX || el >= LINGER && *n >= 3 && alone && awake(self.h, 1) { self.dead = true; }
            return;
        }
        self.advance(now, haste);
        if !self.back {
            // 收到一半它又露面了，而且不是我们藏着等还原的：真窗口已经在屏幕上，马上让开
            if self.iconic && !unsafe { IsIconic(self.h) }.as_bool() && !is_faded(self.h) { self.dead = true; }
            return;
        }
        if !unsafe { IsWindow(Some(self.h)) }.as_bool() { self.dead = true; return; }
        let _ = self.cap.poll(g);
        let v = veiled(self.h);
        if !v {
            if self.faded && !self.marked {
                miss("展开", self.h, &format!("动画途中透明度被改了（{}）", veil_note(self.h)));
                mark_strip(self.h);
                self.marked = true;
            }
            // 真窗口已经露出来了：立刻让开，不叠两份
            if !self.shielded { self.dead = true; return; }
        }
        if let Some(n) = frame(self.h).filter(|_| there(self.h)) {
            self.b = n;
            if !v && self.shielded && !shield_covers(self.h.0 as isize, n) { self.dead = true; }
        }
    }
    fn lay(&self, g: &Gpu) -> Result<()> {
        let t = self.pose().0;
        g.lay(&self.cap, mesh(self.s), 2.0, self.rad, 0.0, ((1.0 - t) / 0.08).min(1.0), |u, v| genie(self.b, self.s, t, u, v))
    }
}

/// 鼠标停在标题栏按钮上时提前取着的画面
struct Warm { h: HWND, cap: Cap, at: Instant, alt: Option<u32> }

/// queue：还没轮到的命令；cur：正在做的那条的（窗口, 种类）
struct Fx {
    rx: Receiver<Cmd>,
    queue: std::collections::VecDeque<Cmd>,
    cur: (isize, u8),
    /** 这条命令何时轮到 */ began: Instant,
    flights: Vec<Flight>,
    /// 在飞的画面的倍速，平时是 1
    haste: f32,
    warm: Option<Warm>,
    /// 要预热的窗口（0 = 只要显卡资源），等手上没有命令时办
    want: Option<(isize, Option<u32>)>,
    /// 动画全关了，等手上没事时把显卡资源全放掉
    rest: bool,
    /// 闲了一阵，画布已经放掉
    slim: bool,
    /// 当前命令自己要画到的范围（在飞的画面另算）
    room: Option<RECT>,
    /// 收起播完后要留作预览的画面：等没有画面在飞时再从显卡取回，免得卡别的动画一帧
    shots: Vec<(HWND, Cap)>,
    /// 上次用到显卡资源的时间
    idle: Instant,
    gpu: Option<Gpu>,
    retry: Option<Instant>,
}

fn plain(c: &Cmd) {
    // 自检时还原窗口不抢主人的焦点
    #[cfg(feature = "shot")]
    if let (Cmd::Restore(h, _), None) = (c, crate::shot::real()) { unsafe { let _ = ShowWindowAsync(hw(*h), SW_SHOWNOACTIVATE); } return; }
    match c { Cmd::Min(h, _) => tasks::minimize(*h), Cmd::Close(h, _) => tasks::close(*h), Cmd::Restore(h, _) => tasks::activate(*h), Cmd::Shrink(h, _) => leave(*h), _ => {} }
}

fn run(rx: Receiver<Cmd>) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        // 打开程序时处理器往往正忙：高刷新率的屏幕一帧只有几毫秒，排不上队就掉帧。平时都在等刷新，不占处理器
        let _ = windows::Win32::System::Threading::SetThreadPriority(windows::Win32::System::Threading::GetCurrentThread(), windows::Win32::System::Threading::THREAD_PRIORITY_HIGHEST);
    }
    FX_TID.store(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }, Ordering::SeqCst);
    let mut f = Fx::new(rx);
    loop {
        f.cur = (0, 0);
        let c = match f.queue.pop_front() {
            // 排队期间情况可能变了（同一个窗口的动画已经由别的命令播起来），再筛一遍
            Some(c) => match f.sift(c) { Some(c) => c, None => continue },
            None => {
                let got = if !f.flights.is_empty() {
                    // 没有命令要办：接着画还在飞的画面
                    if let Err(e) = f.paint(|_| Ok(())) { log(&format!("动画中途出错: {e}")); f.reset(); }
                    if f.flights.is_empty() {
                        if let Some(g) = &f.gpu { if g.hide().is_err() { f.reset(); } }
                        f.idle = Instant::now();
                    }
                    match f.rx.try_recv() { Ok(c) => Some(c), Err(std::sync::mpsc::TryRecvError::Empty) => None, Err(_) => return }
                } else {
                    f.serve(crate::display_power::off());
                    if f.slim && f.gpu.is_some() {
                        // 等下条命令、窗口消息或长时间无输入，到期后回到通道阻塞等待。
                        match f.rx.try_recv() {
                            Ok(c) => Some(c),
                            Err(std::sync::mpsc::TryRecvError::Empty) => {
                                let ms = capture_wait_ms(f.idle.elapsed(), crate::sys::last_input().1);
                                if ms == 0 { f.reset(); }
                                else {
                                    unsafe { MsgWaitForMultipleObjectsEx(None, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE); }
                                    pump();
                                }
                                None
                            }
                            Err(_) => return,
                        }
                    } else if let Some(g) = &f.gpu {
                        // 覆盖层还在时要继续处理窗口消息，否则会拖慢系统广播
                        match f.rx.recv_timeout(Duration::from_millis(if f.warm.is_some() { 15 } else { 40 })) {
                            Ok(c) => Some(c),
                            Err(RecvTimeoutError::Timeout) => {
                                pump();
                                if f.warm.is_none() && f.idle.elapsed() > idle_limit(g.studio.is_some()) { f.doze(); }
                                None
                            }
                            Err(_) => return,
                        }
                    } else { match f.rx.recv() { Ok(c) => Some(c), Err(_) => return } }
                };
                match got.and_then(|c| f.take_in(c)) { Some(c) => c, None => continue }
            }
        };
        if matches!(c, Cmd::Quit) { return; }
        f.cur = (c.win(), c.kind());
        (f.began, f.slim) = (Instant::now(), false);
        // 屏幕布局变了：重建覆盖层
        if f.gpu.as_ref().is_some_and(|g| g.desk != screen()) { f.reset(); }
        if !f.ensure_gpu(hw(c.win())) {
            // 未进入 appear，不能让预先藏好的窗口一直等到超时。
            match &c {
                Cmd::Open(id, _) => {
                    let held = take(*id);
                    shield_down(*id, false);
                    if let Some(faded) = held {
                        if faded { fade(hw(*id), false); }
                        quiet(hw(*id), false);
                    }
                }
                Cmd::Restore(id, _) => if let Some(faded) = unprep(hw(*id)) {
                    if faded { fade(hw(*id), false); }
                    quiet(hw(*id), false);
                },
                _ => {}
            }
            plain(&c);
            continue;
        }
        let mut done = false;
        let r = f.play(&c, &mut done);
        // 出错：在飞的画面全部放下，藏着的真窗口随之恢复
        if let Err(e) = r { let _ = skip(&c, &format!("中途出错 {e}")); f.reset(); }
        else if f.flights.is_empty() { if let Some(g) = &f.gpu { if g.hide().is_err() { f.reset(); } } }
        // 无论动画成败，主人要的操作必须执行，且只执行一次
        if !done { plain(&c); }
        f.idle = Instant::now();
    }
}

impl Fx {
    fn new(rx: Receiver<Cmd>) -> Fx {
        Fx { rx, queue: Default::default(), cur: (0, 0), began: Instant::now(), flights: vec![], haste: 1.0, warm: None, want: None, rest: false, slim: false, room: None, shots: vec![], idle: Instant::now(), gpu: None, retry: None }
    }
    fn ensure_gpu(&mut self, h: HWND) -> bool {
        // 关屏前已排队的命令仍走原有的窗口恢复路径，不能重新启动捕获。
        if crate::display_power::off() { return false; }
        if self.gpu.is_some() { return true; }
        if self.retry.is_some_and(|t| t > Instant::now()) { return false; }
        match Gpu::new(h) {
            Ok(g) => {
                self.gpu = Some(g);
                self.retry = None;
                true
            }
            Err(e) => {
                self.retry = Some(Instant::now() + Duration::from_secs(3));
                init_failure(&e, false);
                false
            }
        }
    }
    /// 放下所有显卡资源。在飞的画面带着的守卫随之恢复各自的真窗口，Flight::drop 仅撤掉各自实际接管的替身实例
    fn reset(&mut self) {
        self.flights.clear();
        FLYING.store(0, Ordering::Relaxed);
        self.warm = None;
        self.slim = false;
        self.shots.clear();
        self.gpu = None;
    }
    /// 闲够久了：能放的都放掉。Windows 10 上没有常驻的捕获，全部放下
    fn doze(&mut self) {
        match &self.gpu { Some(g) if g.studio.is_some() => { g.slim(); self.slim = true; } _ => self.reset() }
    }
    /// 新来的命令要不要。不要的：同一个窗口的重复操作
    /// （连点 Dock 时前台窗口还没更新，会再发一次最小化；最小化、关闭途中又按到它的标题栏）
    fn sift(&self, c: Cmd) -> Option<Cmd> {
        let (h, k) = (c.win(), c.kind());
        if h != 0 && h == self.cur.0 && (k == self.cur.1 || k == PRESS && (self.cur.1 < PRESS || self.cur.1 == TRAY_HIDE)) { return None; }
        // 它的画面正往图标里收、或正往外展开：同方向的重复操作不要
        let same = |f: &Flight| if f.back { f.tail.is_none() && matches!(k, 3 | 4 | PRESS) } else { matches!(k, 0 | PRESS | TRAY_HIDE) || k == 1 && !f.iconic };
        if h != 0 && self.flights.iter().any(|f| !f.dead && f.h.0 as isize == h && same(f)) { return None; }
        Some(c)
    }
    /// 收下一条命令。预热不排队：记下来等手上没事时办，免得打断正在等窗口消失的动画
    fn take_in(&mut self, c: Cmd) -> Option<Cmd> {
        // 之后又来了别的命令，说明动画重新打开了
        self.rest = matches!(c, Cmd::Rest);
        if self.rest { self.want = None; self.retry = None; return None; }
        if let Cmd::Warm(h, alt) = c {
            if !obsolete_alt_preview(alt) && (h != 0 || self.want.is_none()) {
                self.want = Some((h, alt));
            }
            return None;
        }
        self.sift(c)
    }
    /// 收下新来的命令排队，并告诉正在办的命令要不要交出线程。
    /// 在飞的画面不受影响：它们照自己的节奏播完，不加速也不跳到终点
    fn hurry(&mut self) -> Hurry {
        while let Ok(c) = self.rx.try_recv() { if let Some(c) = self.take_in(c) { self.queue.push_back(c); } }
        if crate::display_power::off() || self.queue.iter().any(|c| matches!(c, Cmd::Press(..) | Cmd::Quit)) { Hurry::Now } else if self.queue.is_empty() { Hurry::No } else { Hurry::Soon }
    }
    /// 手上没有命令、也没有画面在飞时：办预热，照看预先取着的画面，留预览
    fn serve(&mut self, display_off: bool) {
        // 迟到的预热会撤销 Cmd::Rest。屏幕关闭期间始终释放 Studio 和它的捕获会话。
        if display_off {
            self.want = None;
            self.rest = false;
            self.reset();
            return;
        }
        if let Some((h,alt)) = self.want.take().filter(|(_, alt)| !obsolete_alt_preview(*alt)) {
            if self.gpu.as_ref().is_some_and(|g| g.desk != screen()) { self.reset(); }
            self.ensure_gpu(hw(h));
            (self.idle, self.slim) = (Instant::now(), false);
            if h != 0 && self.gpu.as_ref().is_some_and(|g| g.studio.is_some()) {
                if self.warm.as_ref().is_some_and(|w| w.h.0 as isize == h) {
                    if let Some(w) = &mut self.warm { w.at = Instant::now(); if w.alt.is_some() { w.alt = alt; } }
                } else if let Some(g) = &self.gpu {
                    self.warm = there(hw(h)).then(|| Warm { h: hw(h), cap: Cap::new(g, hw(h)), at: Instant::now(), alt });
                }
            }
        }
        if self.warm.as_ref().is_some_and(|w| obsolete_alt_preview(w.alt) || w.at.elapsed() > WARM || !there(w.h)) { self.warm = None; }
        if !self.shots.is_empty() {
            let v = std::mem::take(&mut self.shots);
            if let Some(g) = &self.gpu {
                // 画布已隐藏，先让出大交换链再分配读回缓冲。设备、捕获会话和预取帧仍可复用。
                if g.studio.is_some() { g.slim(); }
                for (h, cap) in v { g.save_shot(h, &cap); }
                unsafe { g.ctx.Flush(); }
                crate::gfx::relax(&g.dev);
            }
        }
        // 读回和缩略图纹理释放后再预取下一扇窗口。预取只使用取景池，无需全尺寸交换链。
        // 预热只要首帧。实际点击后 wait 会先取最新帧，无需悬停时持续复制整个窗口。
        if let (Some(w), Some(g)) = (&mut self.warm, &self.gpu) {
            if w.cap.tex.is_none() { let _ = w.cap.poll(g); }
        }
        if std::mem::take(&mut self.rest) { self.reset(); }
    }

    /// 看看等着的画面备好了没有，备好的从这一帧开始飞
    fn ready(&mut self) {
        let alone = self.flights.len() == 1;
        for i in 0..self.flights.len() {
            let Some(g) = self.gpu.as_ref() else { return };
            let f = &mut self.flights[i];
            if f.dead || f.pause { continue; }
            let Some(w) = &mut f.wait else { continue };
            let (h, now, kind) = (f.h, Instant::now(), w.kind);
            let fail = |why: &str| { miss(kind, h, why); };
            if !unsafe { IsWindow(Some(h)) }.as_bool() { f.dead = true; continue; }
            if w.seen.is_none() {
                if f.back && (!there(h) || frame(h).is_none()) {
                    if w.since.elapsed() > Duration::from_millis(500) { fail("500 毫秒内窗口没有露面"); f.dead = true; }
                    continue;
                }
                // 还原是异步的，做完再确认一次前台，免得停在别的窗口后面。等的时候主人切到了别处，就不拉回来
                if let Some(was) = w.was.take() {
                    #[cfg(feature = "shot")]
                    let was = if crate::shot::real().is_some() { was } else { h };
                    if was != h && tasks::left_behind(h.0 as isize, was.0 as isize, w.asked) { tasks::front(h.0 as isize); } }
                f.cap = Cap::new(g, h);
                if f.back { f.cap.fresh = 6; }
                w.seen = Some(now);
            }
            // Windows 10 上每次取都要让窗口重画一遍，隔一会儿再试
            if f.cap.live.is_none() && w.tried.is_some_and(|t| t.elapsed() < Duration::from_millis(20)) { continue; }
            let got = f.cap.poll_frame(g, alone && !f.back);
            w.tried = Some(Instant::now());
            if !matches!(got, Ok(true)) {
                // 好几个窗口一起来，一个个取：排队的时间不算
                if f.cap.queued() && w.since.elapsed() < Duration::from_millis(1400) { w.seen = Some(Instant::now()); }
                if w.seen.is_some_and(|t| t.elapsed() > Duration::from_millis(300)) { fail("300 毫秒内没拿到窗口画面"); f.dead = true; }
                continue;
            }
            if f.back {
                let id = h.0 as isize;
                let Some(b) = frame(h) else { fail("取不到窗口边框"); f.dead = true; continue };
                f.b = b;
                if f.shielded && !shield_covers(id, b) {
                    shield_down(id, true);
                    f.shielded = false;
                    if let Some(h) = &mut f.hold { h.shield.1 = false; }
                }
                f.rad = Self::radius(h);
                if !veiled(h) {
                    if f.faded { mark_strip(h); f.marked = true; }
                    if !f.shielded { fail(&format!("开始前透明度被改了（{}）", veil_note(h))); f.dead = true; continue; }
                }
            } else { peek(h.0 as isize); }
            f.wait = None;
            // 收起的已经定格，把取景窗口让给下一个
            if !f.back { f.cap.live = None; }
            // 它的画面还在往图标里收（刚最小化就又还原）：从现在的形状原路展开，不必等它收完再从图标重来
            if !f.back { continue; }
            if let Some(j) = self.flights.iter().position(|x| !x.back && x.h == h && !x.dead && x.wait.is_none()) {
                self.flights[j].dead = true;
                self.flights[j].iconic = false;
                let pose = self.flights[j].pose();
                if let Some((host, _)) = self.flights[j].stand.take() { leave_host(host); }
                // Dock 可能刚探出来，旧图标坐标与新命令不同。还原的终点与图标
                // 无关，直接沿用收起时的通道，避免反向第一帧横跳。
                self.flights[i].s = self.flights[j].s;
                self.flights[i].reverse(true, pose);
            }
        }
    }
    /// 画一帧并等显示器刷新：先是所有在飞的画面，再是当前命令自己的（own）
    fn paint(&mut self, own: impl FnOnce(&Gpu) -> Result<()>) -> Result<()> {
        pump();
        self.ready();
        let Some(g) = self.gpu.as_ref() else { return Ok(()) };
        // 等首帧时没有内容可画，不能向隐藏的交换链反复提交透明帧。
        // 只在无并行绘制、也不用清掉上一帧的情况下等待。
        if self.room.is_none() && g.last.get().is_none() && !g.dirty.get()
            && !self.flights.is_empty() && self.flights.iter().all(|f| f.wait.is_some() && !f.dead)
        {
            std::thread::sleep(Duration::from_millis(1));
            return Ok(());
        }
        if g.last.get().is_some() { g.face.borrow().wait_slot(); }
        let (now, haste) = (Instant::now(), self.haste);
        let alone = self.flights.len() == 1;
        for f in &mut self.flights { f.step(g, now, haste, alone); }
        let flights = self.flights.iter().filter(|f| !f.dead && f.wait.is_none()).map(|f| flight_area(f.b, f.s));
        if let Some(n) = flights.chain(self.room).reduce(both) {
            // 果冻拖动的下一帧没有固定路径，避免在拖动中逐帧重建交换链。
            if self.room.is_some() && self.cur.1 == Cmd::Drag(0).kind() { g.cover(n)?; }
            else if let Some(area) = clip_area(n, g.desk) { g.ensure_area(area)?; }
        }
        g.clear();
        for f in self.flights.iter().filter(|f| !f.dead && f.wait.is_none()) { f.lay(g)?; }
        own(g)?;
        g.present()?;
        // 有画面在飞时覆盖层必须在最上面
        if !self.flights.is_empty() { g.place(Layer::Top(None)).map_err(PlaceErr::into_error)?; }
        self.reap();
        Ok(())
    }
    /// 刚画完一帧：播完的收尾
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.flights.len() {
            let f = &mut self.flights[i];
            if !f.dead && !f.pause && f.wait.is_none() && f.k >= 1.0 {
                if !f.back { f.dead = true; } else if f.tail.is_none() {
                    // 最后一帧和真窗口一模一样、已经送上屏幕：这时恢复真窗口，画面接着盖着等它重画
                    if let Some(h) = &mut f.hold { h.fade = None; }
                    f.tail = Some((Instant::now(), 0));
                }
            }
            if !f.dead { i += 1; continue; }
            let mut done_flight = self.flights.remove(i);
            if let Some((host, _)) = done_flight.stand.take() { leave_host(host); }
            FLYING.store(self.flights.len(), Ordering::Relaxed);
            let (h, back, tail, hold, iconic) = (done_flight.h, done_flight.back, done_flight.tail, done_flight.hold.take(), done_flight.iconic);
            if back {
                // 我们展开完的窗口马上接着照看；先照看再放开系统过渡的守卫，过渡就一直关着
                if tail.is_some() { adopt(h); }
                drop(hold);
                // 只复用动画已有的纹理作为最小化预览的备用帧，不为预览另行抓图。
                if tail.is_some() && tasks::shots_enabled() && done_flight.cap.live.is_some()
                    && done_flight.cap.tex.is_some() && !tasks::has_shot(h.0 as isize) {
                    let mut cap = std::mem::replace(&mut done_flight.cap, Cap::blank(h));
                    cap.live = None;
                    self.queue_shot(h, cap);
                }
            } else if iconic && tasks::can_capture() && unsafe { IsIconic(h) }.as_bool() {
                let cap = std::mem::replace(&mut done_flight.cap, Cap::blank(h));
                self.queue_shot(h, cap);
            }
        }
    }
    /// 多扇窗口连着操作时，同一窗口只保留最新的一张待缩图纹理。
    fn queue_shot(&mut self, h: HWND, cap: Cap) {
        self.shots.retain(|(old, _)| *old != h);
        self.shots.push((h, cap));
    }
    fn launch(&mut self, mut f: Flight) -> Result<()> {
        // 往图标里收的画面已经定格，停掉实时捕获，把显卡让给动画
        if !f.back && f.wait.is_none() { f.cap.live = None; }
        // 每次都重新置顶：这期间别的线程可能刚铺了背景遮罩，要盖在它上面
        if let Some(g) = &self.gpu {
            g.show(Layer::Top(None)).map_err(PlaceErr::into_error)?;
        }
        self.flights.push(f);
        FLYING.store(self.flights.len(), Ordering::Relaxed);
        Ok(())
    }
    /// 按显式层级放置覆盖画布；有飞行动画共用置顶画布时不把画布移到别的置顶窗口后方，普通层绝不隐式升级为置顶
    fn place(&self, layer: Layer) -> std::result::Result<(), PlaceErr> {
        let effective = match layer {
            Layer::Top(Some(_)) if !self.flights.is_empty() => Layer::Top(None),
            other => other,
        };
        if let Some(g) = &self.gpu { g.place(effective)?; }
        Ok(())
    }
    /// 等一小会儿；有画面在飞就接着画，不让它们停顿
    fn rest(&mut self, ms: u64) -> Result<()> {
        if self.flights.is_empty() { std::thread::sleep(Duration::from_millis(ms)); Ok(()) } else { self.paint(|_| Ok(())) }
    }
    /// 等合成器刷新一次；有画面在飞就画一帧（同样是等一次刷新）
    fn beat(&mut self, own: impl FnOnce(&Gpu) -> Result<()>) -> Result<()> {
        if self.flights.is_empty() { unsafe { let _ = DwmFlush(); } Ok(()) } else { self.paint(own) }
    }
    /// 等窗口的第一帧画面
    fn wait(&mut self, cap: &mut Cap, ms: u64, freeze: bool) -> Result<bool> {
        let t = Instant::now();
        loop {
            if cap.poll_frame(self.gpu.as_ref().unwrap(), freeze)? { return Ok(true); }
            // 兼容分支对已经显示的窗口只取一次，失败立即把操作交还系统。
            // 还原和打开仍由 ready 等待应用绘制首帧。
            if cap.live.is_none() && !crate::sys::win10() { return Ok(false); }
            if t.elapsed() > Duration::from_millis(ms) { return Ok(false); }
            self.rest(if cap.live.is_some() { 2 } else { 20 })?;
        }
    }
    /// 让在飞的画面尽快落地（四倍速）。只在非拍屏幕不可之前用：拍的时候画面上不能有它们
    fn rush(&mut self) -> Result<()> {
        let t = Instant::now();
        self.haste = 4.0;
        let mut r = Ok(());
        while r.is_ok() && !self.flights.is_empty() && t.elapsed() < Duration::from_millis(500) { r = self.paint(|_| Ok(())); }
        self.haste = 1.0;
        r
    }

    fn play(&mut self, c: &Cmd, done: &mut bool) -> Result<()> {
        // 只有同一窗口的收起操作能复用预取帧。其他操作先把取景窗口让出来，
        // 避免在悬停预取的首帧后面排队（Studio::take 最多会让出 150 毫秒）。
        if !matches!(c, Cmd::Min(..) | Cmd::Close(..) | Cmd::Press(..) | Cmd::TrayHide(..))
            || self.warm.as_ref().is_some_and(|w| w.h.0 as isize != c.win()) { self.warm = None; }
        // 单缓冲帧池在前一张帧归还前不会出新帧。并行动画及快速反向先保留原图。
        if let Some(g) = &self.gpu {
            for f in &mut self.flights { f.cap.unpin(g)?; }
            for (_, cap) in &mut self.shots { cap.unpin(g)?; }
        }
        self.room = None;
        let r = self.act(c, done);
        self.room = None;
        r
    }
    fn act(&mut self, c: &Cmd, done: &mut bool) -> Result<()> {
        match c {
            Cmd::Min(h, s) | Cmd::Close(h, s) | Cmd::Press(h, s) | Cmd::TrayHide(h, s, _) => self.vanish(c, hw(*h), *s, done),
            Cmd::Restore(h, s) | Cmd::Open(h, s) => self.appear(c, hw(*h), *s, done),
            Cmd::Drag(h) => self.drag(hw(*h)),
            Cmd::Shrink(..) => { *done = true; self.shrink(c) }
            Cmd::Warm(..) | Cmd::Rest | Cmd::Quit => Ok(()),
        }
    }

    /// 已经最小化的窗口：从替身取画面，一起收进各自的图标。Win+D 时一下来好几个
    fn shrink(&mut self, c: &Cmd) -> Result<()> {
        let Cmd::Shrink(h, s) = c else { return Ok(()) };
        /// 批量启动中途若因显卡/定位错误提前退出，仅按实际接管的替身 host 句柄撤掉未交接给 Flight 的替身
        struct BatchGuard(Vec<isize>);
        impl Drop for BatchGuard {
            fn drop(&mut self) { for host in self.0.drain(..) { leave_host(host); } }
        }
        let find_host = |win: isize| STAND.lock().unwrap().iter().find(|x| x.win == win && !x.done).map(|x| x.host);
        let snapshot = self.gpu.as_ref().is_none_or(|g| g.studio.is_none());
        let mut pending = BatchGuard(find_host(*h).into_iter().collect());
        let (mut all, mut fly) = (vec![(*h, *s)], Vec::<Flight>::new());
        let t = Instant::now();
        // 每个替身都会有一条命令跟着来，等齐了一起飞
        loop {
            self.hurry();
            let (more, rest): (Vec<_>, Vec<_>) = self.queue.drain(..).partition(|c| matches!(c, Cmd::Shrink(..)));
            self.queue = rest.into();
            for c in more {
                if let Cmd::Shrink(h, s) = c {
                    if !all.iter().any(|x| x.0 == h) {
                        all.push((h, s));
                        if let Some(host) = find_host(h) { pending.0.push(host); }
                    }
                }
            }
            let due = STAND.lock().unwrap().iter().filter(|s| !s.done && !all.iter().any(|x| x.0 == s.win)).count();
            if !snapshot || due == 0 || !self.queue.is_empty() || t.elapsed() > Duration::from_millis(80) { break; }
            self.rest(3)?;
        }
        // 没有常驻捕获时直接拍屏幕：先让还在飞的画面落地，免得一起拍进去
        if snapshot { self.beat(|_| Ok(()))?; self.rush()?; }
        for (h, s) in all {
            let Some((host, b, flat)) = STAND.lock().unwrap().iter().find(|x| x.win == h && !x.done).map(|x| (hw(x.host), x.b, x.flat)) else {
                continue;
            };
            // 刚展开到一半又被收起：展开的那份让开，替身接手
            if let Some(f) = self.flights.iter_mut().find(|f| f.back && f.h.0 as isize == h) { f.dead = true; }
            let mut f = Flight::new(hw(h), Cap::blank(host), b, s, if flat || crate::sys::win10() { 0.0 } else { Self::radius(hw(h)) }, false);
            (f.iconic, f.stand) = (true, Some((host.0 as isize, 0)));
            pending.0.retain(|x| *x != host.0 as isize);
            if snapshot {
                // 先把它的替身提到最前，免得拍到别的替身
                unsafe { let _ = SetWindowPos(host, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS); let _ = DwmFlush(); let _ = DwmFlush(); }
                let shot = blit(b);
                let Some((w, t, px)) = shot else {
                    // f 离开作用域自动按 host 撤掉对应替身
                    continue;
                };
                f.cap.put(self.gpu.as_ref().unwrap(), (w, t), &px)?;
                peek(h);
                fly.push(f);
                continue;
            }
            f.wait = Some(Wait { since: Instant::now(), seen: None, tried: None, kind: "最小化", was: None, asked: 0 });
            self.launch(f)?;
        }
        // Windows 10：全部拍完再一起飞，免得把先飞的拍进去
        for f in fly {
            self.launch(f)?;
        }
        Ok(())
    }
    fn radius(h: HWND) -> f32 { if crate::sys::win10() || unsafe { IsZoomed(h) }.as_bool() { 0.0 } else { 8.0 * unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0 } }

    fn vanish(&mut self, c: &Cmd, h: HWND, s: Spot, done: &mut bool) -> Result<()> {
        let press = matches!(c, Cmd::Press(..));
        let tray_hide = matches!(c, Cmd::TrayHide(..));
        let tray_fg = matches!(c, Cmd::TrayHide(_, _, true));
        let is_min = matches!(c, Cmd::Min(..));
        if !there(h) { return skip(c, if press { "还没备好画面，窗口已经收起" } else { "窗口已经不在" }); }
        // 它还在展开途中，真窗口藏着：按在看不见的标题栏上不理；要收起、关闭的从现在的形状原路收回去
        if let Some(i) = self.flights.iter().position(|f| f.back && f.h == h && f.tail.is_none() && !f.dead) {
            return if press { Ok(()) } else { self.fold(c, i, s, done) };
        }
        let Some(b) = frame(h) else { return skip(c, "取不到窗口边框") };
        let rad = Self::radius(h);
        // 尽早关掉系统自带过渡动画，避免等待首帧捕获期间先闪一次原生动画
        if !quiet(h, true) { return skip(c, "关不掉系统动画"); }
        let _q = Quiet(h);
        // 鼠标停在按钮上时已经在取它的画面了：直接用，不必从头等第一帧
        let mut cap = match self.warm.take().filter(|w| w.h == h) { Some(w) => w.cap, None => Cap::new(self.gpu.as_ref().unwrap(), h) };
        if !self.wait(&mut cap, 250, is_min && self.flights.is_empty())? { return skip(c, if cap.live.is_none() { "静态帧不可用" } else { "250 毫秒内没拿到窗口画面" }); }
        // 点标题栏按钮时窗口何时收起由应用决定。备好之前它就收起了：系统动画已经播了一段，
        // 这时再盖上完整的画面播我们的，看起来就是先缩了一下又闪回来，所以不播
        claim(Some(h));
        /// 没等到它最小化就离开：以后再收起时照常用替身
        struct Free(bool);
        impl Drop for Free { fn drop(&mut self) { if self.0 { claim(None); } } }
        let mut unclaim = Free(true);
        if gone(h) { return skip(c, &format!("备好画面用了 {} 毫秒，窗口已先一步收起", self.began.elapsed().as_millis())); }
        let fg_now = unsafe { GetForegroundWindow() };
        let put_top = is_min || (tray_hide && (fg_now == h || (tray_fg && crate::taskbar::pid_of(fg_now) == std::process::id())));
        // 画面垫在谁下面；None = 置顶。
        // 按在标题栏按钮上的从一开始就盖在最上面：松手到收起往往只有两三毫秒，来不及再换位置；而窗口一收起，
        // 系统就把下一个窗口提到最前，垫着的画面会被它挡住几帧，看着就是闪一下。画面是实时的、鼠标点得穿，盖着看不出来
        let mut under = if put_top || press { Layer::Top(None) } else { below_layer(h) };
        // 必须在首次 paint() 写入共享交换链之前处理与置顶画布的冲突，避免后台窗口画面闪到前台或干扰并行飞行动画
        match wait_canvas_action(under, !self.flights.is_empty(), self.gpu.as_ref().is_some_and(Gpu::showing_top)) {
            WaitAction::Skip => return skip(c, "有动画在飞，保留原生操作"),
            WaitAction::HideTopFirst => { if let Some(g) = &self.gpu { g.hide()?; } }
            WaitAction::Proceed => {}
        }
        // 最小化（以及前台窗口点托盘收起）不会弹出「是否保存」对话框：直接把静止画面置顶盖住真窗口并等合成器刷新，
        // 窗口消失与动画开始之间完全无缝、不切换 Z 序
        let still = |g: &Gpu, cap: &Cap| g.lay(cap, mesh(s), 2.0, rad, 0.0, 1.0, |u, v| genie(b, s, 0.0, u, v));
        self.room = Some(flight_area(b, s));
        self.paint(|g| still(g, &cap))?;
        let vis_now = !gone(h);
        if !vis_now && tray_hide { return Ok(()); }
        if vis_now {
            match self.place(under) {
                Ok(()) => if put_top || tray_hide { self.beat(|g| still(g, &cap))?; }
                // 真正的图形/合成故障无论目标窗口是否同时消失都必须向上传播并触发 reset()
                Err(PlaceErr::Fatal(e)) => return Err(e),
                Err(PlaceErr::UipiDenied) if !gone(h) => return skip(c, "目标权限更高，保留原生操作"),
                Err(PlaceErr::TargetGone) if !gone(h) => return skip(c, "目标层级已变化，保留原生操作"),
                Err(PlaceErr::UipiDenied | PlaceErr::TargetGone) => {}
            }
        }
        *done = true;
        plain(c);
        let t = Instant::now();
        // 从松开鼠标（或发出命令）起最多等 1.2 秒（托盘收起 450 毫秒）
        let mut free = t;
        let mut rival: Option<Instant> = None;
        // 点标题栏按钮松手后，有的应用（Chrome）先把窗口清成一片空白，过一两帧才真正收起。
        // 所以松手的那一刻把画面定格；150 毫秒后它还在（点的不是最小化 / 关闭），就退到它下面接着等。
        // 0 = 还按着，画面实时更新；1 = 刚松手，画面定格；2 = 退到下面
        let (mut stage, mut lid) = (0u8, t);
        loop {
            if gone(h) { break; }
            if press && stage == 0 && !held() {
                (stage, lid) = (1, Instant::now());
            } else if stage == 1 && lid.elapsed() > Duration::from_millis(150) {
                let next = below_layer(h);
                if !self.flights.is_empty() && !matches!(next, Layer::Top(None)) { return Ok(()); }
                (stage, under) = (2, next);
            }
            match self.place(under) {
                Ok(()) => {}
                Err(PlaceErr::Fatal(e)) => return Err(e),
                Err(PlaceErr::UipiDenied | PlaceErr::TargetGone) if gone(h) => break,
                Err(PlaceErr::UipiDenied) => return if press { Ok(()) } else { skip(c, "目标权限更高，保留原生操作") },
                Err(PlaceErr::TargetGone) => return if press { Ok(()) } else { skip(c, "目标层级已变化，保留原生操作") },
            }
            // 弹出「是否保存」、取消点击、移动了窗口：都不做动画。按标题栏却没点按钮是常事，不记日志
            if (press || tray_hide) && held() { free = Instant::now(); }
            if free.elapsed() > Duration::from_millis(if tray_hide { 450 } else { 1200 }) || t.elapsed() > Duration::from_secs(5) { return if press { Ok(()) } else { skip(c, "窗口迟迟没有消失") }; }
            if frame(h).is_some_and(|n| n != b) {
                // 刚好在上一次检查之后收起的，边框也会变：那正是我们在等的
                if gone(h) { break; }
                return if press { Ok(()) } else { skip(c, "窗口移动或改了大小") };
            }
            // 别的命令在等：窗口多半马上就消失，再等一小会儿，不要白白丢掉这次动画
            match self.hurry() {
                Hurry::No => {}
                Hurry::Soon if rival.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(150) => {}
                _ => return if press { Ok(()) } else { skip(c, "窗口还没消失，先让给新的操作") },
            }
            if press || (tray_hide && held()) || !self.flights.is_empty() {
                if stage != 1 { let _ = cap.poll(self.gpu.as_ref().unwrap()); }
                self.paint(|g| still(g, &cap))?;
            } else {
                pump();
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let minimized = unsafe { IsIconic(h) }.as_bool();
        // 最小化的：认领留给「开始最小化」的通知来用掉；关闭、隐藏的没有那条通知，现在就放开
        unclaim.0 = !minimized;
        // 自绘标题栏可能只报告客户区，以窗口最终状态为准。
        if press && !enabled(if minimized { MINIMIZE } else { CLOSE }) { return Ok(()); }
        // 最小化时收起着的 Dock 会探出来接，关闭时落到屏幕边缘
        let s = if minimized { peek(h.0 as isize); s } else { s.sunk() };
        let mut f = Flight::new(h, cap, b, s, rad, false);
        f.iconic = minimized;
        self.launch(f)?;
        Ok(())
    }

    /// 还在展开途中的窗口又要收起 / 关闭：真窗口一直藏着，等它消失后画面从现在的形状原路收回去
    fn fold(&mut self, c: &Cmd, i: usize, s: Spot, done: &mut bool) -> Result<()> {
        let h = self.flights[i].h;
        self.flights[i].pause = true;
        claim(Some(h));
        *done = true;
        plain(c);
        let (t, mut rival) = (Instant::now(), None::<Instant>);
        while !gone(h) {
            let hurry = self.hurry();
            let yield_now = hurry == Hurry::Now || hurry == Hurry::Soon && rival.get_or_insert_with(Instant::now).elapsed() > Duration::from_millis(150);
            // 没走成（弹出了「是否保存」、应用没理）：接着展开
            if yield_now || t.elapsed() > Duration::from_millis(1200) {
                claim(None);
                if let Some(f) = self.flights.iter_mut().find(|f| f.h == h && f.pause) { f.pause = false; }
                return skip(c, "窗口迟迟没有消失");
            }
            self.paint(|_| Ok(()))?;
        }
        let minimized = unsafe { IsIconic(h) }.as_bool();
        if !minimized { claim(None); }
        let Some(f) = self.flights.iter_mut().find(|f| f.h == h && f.pause) else { return Ok(()) };
        let pose = f.pose();
        // 真窗口已经看不见了，这时恢复它的透明度不会露出来
        f.hold = None;
        // 画面还没到手就又收起了：屏幕上什么都没有，不必再等
        if f.wait.is_some() { f.dead = true; return Ok(()); }
        f.reverse(false, pose);
        (f.pause, f.iconic) = (false, minimized);
        f.s = if minimized { peek(h.0 as isize); s } else { s.sunk() };
        Ok(())
    }

    fn appear(&mut self, c: &Cmd, h: HWND, s: Spot, done: &mut bool) -> Result<()> {
        let (open, s, id) = (matches!(c, Cmd::Open(..)), s.sunk(), h.0 as isize);
        let taken = if open { take(id) } else { Some(false) };
        let Some(mut faded) = taken else {
            shield_down(id, false);
            return skip(c, "轮到时已超时放出");
        };
        // 从这里起不管怎么离开（关不掉系统动画、等不到画面、中途出错），真窗口的透明度都会恢复
        let fd = Fade(h);
        // 最小化时就由我们藏好了的：这次还原是我们自己发起的，不再等它露面的通知
        if !open { if let Some(f) = unprep(h) { faded = f && veiled(h); } }
        if !quiet(h, true) {
            if open { shield_down(id, false); }
            return skip(c, "关不掉系统动画");
        }
        let q = Quiet(h);
        let mut shielded = if open { shield_take(id) } else { false };
        if !open {
            if !faded && !stripper(h) { faded = fade(h, true); }
            // 背景遮罩是给藏不住、或者会自己改回透明度的窗口兜底的。有画面在飞时拍遮罩会把它们拍进去：
            // 藏得住的就不铺；非铺不可的，先让在飞的落地
            if (needs_shield(h) || !faded) && (!faded || self.flights.is_empty()) {
                self.rush()?;
                shielded = shield_up(id);
            }
            if !faded && !shielded { return skip(c, "藏不住：窗口自带透明效果或权限更高"); }
        }
        let shield = ShieldGuard(id, shielded);
        *done = true;
        let (was, asked) = unsafe { (GetForegroundWindow(), GetTickCount()) };
        plain(c);
        // 露面、取画面都由画面自己等（见 ready），这里马上去办下一条命令：一次还原十来个窗口也能一起展开
        let mut f = Flight::new(h, Cap::blank(h), Box4 { l: 0.0, t: 0.0, r: 1.0, b: 1.0 }, s, 0.0, true);
        (f.shielded, f.faded) = (shielded, faded);
        f.wait = Some(Wait { since: Instant::now(), seen: None, tried: None, kind: if open { "打开" } else { "还原" }, was: (!open).then_some(was), asked });
        // 真窗口的恢复交给画面：播完时先恢复它，画面再盖一会儿才撤，最后撤遮罩
        f.hold = Some(Hold { fade: Some(fd), shield, _quiet: q });
        self.launch(f)?;
        Ok(())
    }

    fn drag(&mut self, h: HWND) -> Result<()> {
        // 有飞行动画占据置顶交换链时跳过果冻拖动，保留原生拖动，避免把拖动画布强行提到置顶层压住顶栏/Dock
        if !self.flights.is_empty() || !there(h) || layered(h) || topmost(h) { return Ok(()); }
        let Some(b0) = frame(h) else { return Ok(()) };
        let zoomed = unsafe { IsZoomed(h) }.as_bool();
        let mut cap = Cap::new(self.gpu.as_ref().unwrap(), h);
        // 等到确实在移动；只改大小的不处理
        let mut b = loop {
            if !moving(h) || self.hurry() != Hurry::No { return Ok(()); }
            let _ = cap.poll(self.gpu.as_ref().unwrap());
            if cap.live.is_none() && cap.tex.is_none() { return Ok(()); }
            if let Some(n) = frame(h).filter(|n| *n != b0) {
                if !zoomed && ((n.w() - b0.w()).abs() > 1.0 || (n.h() - b0.h()).abs() > 1.0) { return Ok(()); }
                if cap.tex.is_some() { break n; }
            }
            self.rest(8)?;
        };
        let mut p = POINT::default();
        unsafe { let _ = GetCursorPos(&mut p); }
        let grab = (((p.x as f32 - b.l) / b.w()).clamp(0.0, 1.0), ((p.y as f32 - b.t) / b.h()).clamp(0.0, 1.0));
        let mut j = Jelly::new(b, grab);
        let soft = 22.0 * unsafe { GetDpiForWindow(h) }.max(96) as f32 / 96.0;
        let quieted = quiet(h, true).then(|| Quiet(h));
        let paint = |g: &Gpu, cap: &Cap, j: &Jelly| g.lay(cap, (COLS * 2, ROWS * 2), soft, Self::radius(h), 0.28, 1.0, |u, v| j.pos(u, v));
        // 阴影也要画得下
        let room = |b: Box4| Some(RECT { left: (b.l - soft) as i32, top: (b.t - soft) as i32, right: (b.r + soft) as i32, bottom: (b.b + soft) as i32 });
        // 若置顶画布仍处于显示状态，先隐藏并清屏再写入普通层拖动画面
        if let Some(g) = &self.gpu { if g.showing_top() { g.hide()?; } }
        self.room = room(b);
        self.paint(|g| paint(g, &cap, &j))?;
        // 严格留在普通层，紧贴在被拖动窗口上方；若上方紧邻高权限 UIPI 窗口无法精确定位，则退出本次特效保留原生拖动，不越过其他窗口
        let above = drag_above(h, self.gpu.as_ref().and_then(Gpu::mid_hwnd));
        if let Some(g) = &self.gpu {
            match g.place_drag(h, above) {
                Ok(()) => {}
                Err(PlaceErr::UipiDenied | PlaceErr::TargetGone) => return Ok(()),
                Err(PlaceErr::Fatal(e)) => return Err(e),
            }
        }
        if !fade(h, true) { return Ok(()); }
        let fd = Fade(h);
        let (mut last, mut free) = (Instant::now(), None);
        let mut z_aborted = false;
        loop {
            if !there(h) || self.hurry() != Hurry::No { break; }
            if let Some(n) = frame(h) { b = n; self.room = room(b); }
            let now = Instant::now();
            let calm = j.step(b, (now - last).as_secs_f32());
            last = now;
            if moving(h) { free = None; } else {
                let t = *free.get_or_insert(now);
                if calm || t.elapsed() > Duration::from_millis(900) { break; }
            }
            let _ = cap.poll(self.gpu.as_ref().unwrap());
            // 每帧核实普通层前驱与相邻关系，避免旧前驱置顶/销毁或窗口重排后误命中缓存；
            // 若上方出现高权限/UIPI 窗口或前驱失效，立即恢复真窗口并退出果冻，不越过遮挡窗口且保留常驻 Studio
            let above = drag_above(h, self.gpu.as_ref().and_then(Gpu::mid_hwnd));
            if let Some(g) = &self.gpu {
                match g.place_drag(h, above) {
                    Ok(()) => {}
                    Err(PlaceErr::UipiDenied | PlaceErr::TargetGone) => { z_aborted = true; break; }
                    Err(PlaceErr::Fatal(e)) => return Err(e),
                }
            }
            self.paint(|g| paint(g, &cap, &j))?;
        }
        drop(fd);
        drop(quieted);
        if z_aborted || crate::display_power::off() { return Ok(()); }
        // 真窗口恢复后画面再盖一会儿，等它重画好；按时间算，高刷新率的屏幕上也够
        let (t, mut n) = (Instant::now(), 0);
        while n < 2 || t.elapsed() < LINGER { self.beat(|g| paint(g, &cap, &j))?; n += 1; }
        Ok(())
    }
}

/// 实机测试用（见 seam.rs）：和动画途中一样藏起、放出窗口
#[cfg(test)]
pub fn live_fade(h: HWND, on: bool) { assert!(fade(h, on) == on); }
/// 串行化涉及全局 Z-order 的回归测试，避免并行创建测试窗口互相插入前驱
#[cfg(test)]
pub(crate) fn z_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
/// 把窗口的画面原样盖在它自己上面，各看一次屏幕：(不去空边, 去掉空边)
#[cfg(test)]
pub fn live_canvas<T>(h: HWND, look: &dyn Fn() -> T) -> (T, T) {
    let g = Gpu::new(h).unwrap();
    let mut c = Cap::new(&g, h);
    let t = Instant::now();
    while !c.poll(&g).unwrap() { assert!(t.elapsed() < Duration::from_secs(2), "没拿到画面"); pump(); std::thread::sleep(Duration::from_millis(5)); }
    let (b, trim) = (frame(h).unwrap(), c.trim);
    g.cover(home(h)).unwrap();
    let mut one = |v| {
        c.trim = v;
        for _ in 0..4 {
            pump();
            g.clear();
            g.lay(&c, mesh(Spot { x: 0.0, y: 0.0, w: 0.0, side: 0, off: 0.0 }), 2.0, 0.0, 0.0, 1.0, |u, v| (b.l + b.w() * u, b.t + b.h() * v)).unwrap();
            g.present().unwrap();
            g.place(Layer::Top(None)).unwrap();
        }
        std::thread::sleep(Duration::from_millis(100));
        look()
    };
    (one((0, 0)), one(trim))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescue_skips_unresponsive_faded_window_and_retries() {
        let (ready, window) = channel();
        let (resume, paused) = channel();
        let (done, stop) = channel();
        let owner = std::thread::spawn(move || unsafe {
            let h = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 40, 40, None, None, None, None).unwrap();
            assert!(fade(h, true));
            SetPropW(h, CALM, Some(HANDLE(1 as _))).unwrap();
            ready.send(h.0 as isize).unwrap();
            // 暂停处理消息。旧的同步恢复会一直等到这里超时，避免回归时挂住测试。
            let _ = paused.recv_timeout(Duration::from_secs(2));
            while stop.recv_timeout(Duration::from_millis(2)) == Err(RecvTimeoutError::Timeout) { pump(); }
            let _ = DestroyWindow(h);
        });
        let h = hw(window.recv().unwrap());
        let start = Instant::now();
        rescue_window(h);
        let elapsed = start.elapsed();
        let preserved = is_faded(h) && layered(h) && calmed(h);
        let _ = resume.send(());
        assert!(awake(h, 1000));
        rescue_window(h);
        assert!(!is_faded(h) && !layered(h) && !calmed(h));
        done.send(()).unwrap();
        owner.join().unwrap();
        assert!(elapsed < Duration::from_secs(1), "恢复被阻塞了 {elapsed:?}");
        assert!(preserved);
    }

    /// 用处理器模拟的显卡：缩小后左右两半的颜色还在，尺寸对得上
    #[test]
    fn shrinks_on_the_card() {
        assert_eq!([shrink_by(448, 260), shrink_by(1280, 720), shrink_by(1920, 1080), shrink_by(3840, 2160), shrink_by(300, 2100)], [0, 0, 1, 2, 2]);
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx)).unwrap();
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            // 奇数高度、尾段不足一条、4K 多级缩小。每条颜色不同，逐行检查边界和偏移。
            for (w, h, k) in [(2002u32, 1203u32, 2u32), (1920, 1080, 1), (3840, 2160, 2)] {
                // 右边多出来的 14 列不属于窗口，不能混进来
                let px: Vec<u8> = (0..h).flat_map(|y| (0..w + 14).flat_map(move |x| if x < w / 2 { [200u8, (y / 128) as u8, 0, 255] } else if x < w { [0, 40, 200, 255] } else { [0; 4] })).collect();
                let d = D3D11_TEXTURE2D_DESC { Width: w + 14, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() };
                let mut src = None;
                dev.CreateTexture2D(&d, Some(&D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: (w + 14) * 4, SysMemSlicePitch: 0 }), Some(&mut src)).unwrap();
                let st = halved(&dev, &ctx, &src.unwrap(), w, h, k).unwrap();
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let at = |x: u32, y: u32| std::slice::from_raw_parts((m.pData as *const u8).add((y * m.RowPitch + x * 4) as usize), 4).to_vec();
                assert_eq!((at(0, 0), at((w >> k) - 1, (h >> k) - 1)), (vec![200, 0, 0, 255], vec![0, 40, 200, 255]));
                if h % (1 << k) == 0 {
                    for y in 0..(h >> k) { assert_eq!(at(0, y)[1], ((y << k) / 128) as u8); }
                }
                ctx.Unmap(&st, 0);
            }
        }
    }
    const W: Box4 = Box4 { l: 200.0, t: 100.0, r: 1000.0, b: 700.0 };
    #[test]
    fn genie_first_frame_moves_and_a_slow_handoff_is_bounded() {
        let now = Instant::now();
        for back in [false, true] {
            let mut f = Flight::new(HWND::default(), Cap::blank(HWND::default()), W, S, 0., back);
            f.advance(now, 1.);
            assert!(f.k > 0. && f.k <= 8.01 / f.ms);
            assert!(f.pose().0 > 0. && f.pose().0 < 1.);
            let prev = f.k;
            f.advance(now + Duration::from_millis(170), 1.);
            assert!(f.k > prev && f.k - prev <= 25.01 / f.ms);
        }
        // 顶边在前 15% 时间内就应开始下移。
        let (t, _) = progress(false, 0.15);
        assert!(genie(W, S, t, 0.5, 0.).1 > W.t + 1.);
    }
    #[test]
    fn genie_reverses_at_the_present_shape_and_velocity() {
        for back in [false, true] {
            for k in [0.01, 0.2, 0.5, 0.92, 0.99] {
                let mut f = Flight::new(HWND::default(), Cap::blank(HWND::default()), W, S, 0., back);
                f.k = k;
                for _ in 0..3 {
                    let before = f.pose();
                    f.reverse(!f.back, before);
                    let after = f.pose();
                    assert!((after.0 - before.0).abs() < 0.00001);
                    assert!((after.1 - before.1).abs() < 0.00001);
                    f.k += (1. - f.k).min(0.01) * 0.5;
                }
                f.k = 1.;
                assert_eq!(f.pose().0, if f.back { 0. } else { 1. });
            }
        }
    }
    #[test]
    fn genie_top_edge() {
        let s = Spot { side: 3, y: 50.0, off: 50.0, ..S };
        let b = Box4 { l: 50.0, r: 900.0, t: 100.0, b: 640.0 };
        assert_eq!(genie(b, s, 0.0, 0.0, 0.0), (b.l, b.t));
        assert_eq!(genie(b, s, 1.0, 0.5, 1.0), (s.x, s.y));
        assert_eq!(s.sunk().y, 0.0);
    }
    const S: Spot = Spot { x: 1300.0, y: 1400.0, w: 60.0, side: 0, off: 0.0 };

    #[test]
    fn canvas_covers_touched_screens() {
        let r = |l, t, r, b| RECT { left: l, top: t, right: r, bottom: b };
        // 主屏 4K，右边一块 1080p
        let (a, b) = (r(0, 0, 3840, 2400), r(3840, 0, 5760, 1080));
        let m = [a, b];
        // 只在一块屏上动：画布就那块屏那么大，另一块屏不占显存
        assert_eq!((touched(&m, r(100, 100, 900, 2390)), touched(&m, r(4000, 50, 5000, 1070))), (Some(a), Some(b)));
        // 最大化的窗口压着边、伸出屏幕外的都不算碰到隔壁
        assert_eq!(touched(&m, r(-8, -8, 3842, 2408)), Some(a));
        // 跨屏的两块都盖住；完全在外面的没有
        assert_eq!(touched(&m, r(3000, 100, 4200, 900)), Some(r(0, 0, 5760, 2400)));
        assert_eq!(touched(&m, r(9000, 0, 9900, 500)), None);
        // 从窗口到图标一路都算；落到屏幕底边的图标还算在这块屏上
        let (w, s) = (Box4 { l: 4000.0, t: 100.0, r: 5000.0, b: 700.0 }, Spot { x: 4800.0, y: 1080.0, w: 60.0, side: 0, off: 0.0 });
        assert_eq!(touched(&m, path(w, s)), Some(b));
        assert_eq!(touched(&m, path(w, Spot { x: 1900.0, y: 2350.0, ..s })), Some(r(0, 0, 5760, 2400)));
        assert!(inside(b, r(0, 0, 5760, 2400)) && !inside(a, b));
    }
    #[test]
    fn flight_area_covers_padding_and_side_docks() {
        let b = Box4 { l: -330.5, t: 40.0, r: 720.25, b: 590.0 };
        for (side, x, y) in [(0, 1100.0, 1500.0), (1, -1920.0, 1060.0), (2, 2560.0, 30.0), (0, 100.0, 20.0)] {
            let s = Spot { side, x, y, w: 55.0, off: 0.0 };
            let a = flight_area(b, s);
            for k in 0..=100 {
                for u in [-2.0 / b.w(), 0.5, 1.0 + 2.0 / b.w()] {
                    for v in [-2.0 / b.h(), 0.5, 1.0 + 2.0 / b.h()] {
                        let (x, y) = genie(b, s, k as f32 / 100.0, u, v);
                        assert!(x >= a.left as f32 && x <= a.right as f32 && y >= a.top as f32 && y <= a.bottom as f32);
                    }
                }
            }
        }
    }
    #[test]
    fn studio_keeps_size_when_it_fits() {
        assert_eq!(shrink_to((1200, 700), (3840, 2400)), (1200, 700));
        assert_eq!(shrink_to((3840, 2400), (3840, 2400)), (3840, 2400));
        // 横跨两块屏的窗口按比例缩小
        assert_eq!(shrink_to((5760, 1200), (3840, 2400)), (3840, 800));
        assert_eq!(shrink_to((1, 9000), (3840, 2400)), (1, 2400));
    }
    /// 两个颜色不同的窗口轮流取，第一帧就必须是对的那个；中途缩小画布再用也一样：cargo test live_studio -- --ignored --nocapture
    #[test] #[ignore]
    fn live_studio() { check_studio(false); }

    /// #132：拒绝辅助窗口之后仍能抓取、上传、重复使用画布。
    #[test] #[ignore]
    fn live_studio_rejected_host() { check_studio(true); }

    fn check_studio(reject: bool) {
        let _guard = z_test_lock();
        unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe {
                if m == WM_ERASEBKGND {
                    let mut r = RECT::default();
                    let _ = GetClientRect(h, &mut r);
                    let b = CreateSolidBrush(COLORREF(GetWindowLongPtrW(h, GWLP_USERDATA) as u32));
                    FillRect(HDC(w.0 as _), &r, b);
                    let _ = DeleteObject(b.into());
                    return LRESULT(1);
                }
                DefWindowProcW(h, m, w, l)
            }
        }
        unsafe {
            windows::Win32::UI::HiDpi::SetThreadDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            for c in [crate::GLASS_CLASS, w!("DeskGlazeStudio")] { RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: c, ..Default::default() }); }
            let mk = |x, w, h, c: isize| {
                let n = CreateWindowExW(WS_EX_NOACTIVATE, w!("DeskGlazeStudio"), w!("DeskGlazeStudio"), WS_OVERLAPPEDWINDOW, x, 160, w, h, None, None, None, None).unwrap();
                SetWindowLongPtrW(n, GWLP_USERDATA, c);
                let _ = ShowWindow(n, SW_SHOWNOACTIVATE);
                let _ = InvalidateRect(Some(n), None, true);
                n
            };
            // BGR：红、蓝，大小不一样；再来一个和红的一样大的绿
            let all = [(mk(100, 900, 600, 0x0000E0), 0xE00000u32), (mk(500, 700, 500, 0xE00000), 0x0000E0), (mk(300, 900, 600, 0x00E000), 0x00E000)];
            let t = Instant::now();
            while t.elapsed() < Duration::from_millis(600) { pump(); std::thread::sleep(Duration::from_millis(5)); }
            REJECT_HOST.set(reject);
            let g = Gpu::new_with_studio(all[0].0, true).unwrap();
            REJECT_HOST.set(false);
            if reject {
                assert!(g.studio.is_none());
                assert_eq!(INIT_STAGE.get(), "CreateForWindow");
                assert_eq!(LAST_ERROR.get().unwrap().1, E_INVALIDARG.0);
            }
            println!("拒绝宿主={reject} 实时捕获={}", g.studio.is_some());
            let mid = |c: &Cap| -> u32 {
                let (src, ..) = c.tex.as_ref().unwrap();
                let (w, h) = (c.size.0 as u32, c.size.1 as u32);
                let d = D3D11_TEXTURE2D_DESC { Width: 1, Height: 1, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_STAGING, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Default::default() };
                let mut st = None;
                g.dev.CreateTexture2D(&d, None, Some(&mut st)).unwrap();
                let st = st.unwrap();
                g.ctx.CopySubresourceRegion(&st, 0, 0, 0, 0, src, 0, Some(&D3D11_BOX { left: w / 2, top: h / 2, front: 0, right: w / 2 + 1, bottom: h / 2 + 1, back: 1 }));
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                g.ctx.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
                let v = *(m.pData as *const u32) & 0xffffff;
                g.ctx.Unmap(&st, 0);
                v
            };
            let (mut sum, mut max, mut wrong) = (0.0, 0.0f64, 0);
            const N: usize = 300;
            for i in 0..N {
                let (h, want) = all[i % 3];
                // 跨过初始帧池边界后继续交替取小窗口，验证扩容时标记、尺寸和取景内容。
                if i == 150 && !reject && g.studio.as_ref().is_some_and(|st| st.limit.0 >= 1460) {
                    SetWindowPos(h, None, 0, 0, 1460, 640, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                    let _ = InvalidateRect(Some(h), None, true);
                    pump();
                }
                // 一半是藏起来取的
                let hide = i % 2 == 0;
                if hide { assert!(fade(h, true)); }
                let (mut c, t) = (Cap::new(&g, h), Instant::now());
                while !c.poll(&g).unwrap() { assert!(t.elapsed() < Duration::from_millis(500), "第 {i} 次没拿到画面"); pump(); std::thread::sleep(Duration::from_millis(1)); }
                let k = t.elapsed().as_secs_f64() * 1000.0;
                (sum, max) = (sum + k, max.max(k));
                let b = frame(h).unwrap();
                assert_eq!(c.size, (b.w() as i32, b.h() as i32));
                if mid(&c) != want { wrong += 1; }
                if hide { fade(h, false); }
                if i % 50 == 49 { drop(c); g.slim(); g.cover(home(h)).unwrap(); }
                pump();
            }
            println!("平均 {:.1}ms 最长 {max:.1}ms 拿错 {wrong}/{N}", sum / N as f64);
            assert_eq!(wrong, 0);
            if let Some(st) = &g.studio {
                let (h, want) = all[0];
                if st.limit.0 >= 1600 && st.limit.1 >= 900 {
                    SetWindowPos(h, None, 0, 0, 1600, 900, SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                    let _ = InvalidateRect(Some(h), None, true);
                    pump();
                    let (mut c, t) = (Cap::new(&g, h), Instant::now());
                    while !c.poll_frame(&g, true).unwrap() {
                        assert!(t.elapsed() < Duration::from_millis(500));
                        pump();
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    println!("大窗口直读={} 原生像素={:?}", c.pinned.is_some(), c.size);
                    assert_eq!(mid(&c), want);
                    c.live = None;
                    c.unpin(&g).unwrap();
                    assert!(c.pinned.is_none());
                    assert_eq!(mid(&c), want);
                }
            }
            // 一起要：先来的拿到了才轮到下一个，最后都有
            let (mut v, t): (Vec<Cap>, _) = (all.iter().map(|a| Cap::new(&g, a.0)).collect(), Instant::now());
            while !v.iter_mut().map(|c| c.poll(&g).unwrap()).fold(true, |a, b| a & b) { assert!(t.elapsed() < Duration::from_millis(1000)); pump(); std::thread::sleep(Duration::from_millis(1)); }
            println!("三个一起 {:.1}ms", t.elapsed().as_secs_f64() * 1000.0);
            assert!(v.iter().zip(&all).all(|(c, a)| mid(c) == a.1));
            for a in all { let _ = DestroyWindow(a.0); }
        }
    }
    #[test]
    fn walled_means_higher_rights() {
        assert!(walled(E_ACCESSDENIED, true) && walled(E_HANDLE, true));
        // 窗口已经没了、别的错误：和权限无关
        assert!(!walled(E_HANDLE, false) && !walled(E_ACCESSDENIED, false) && !walled(E_FAIL, true));
    }
    /// 收起来再显示，每次都要真的置顶：cargo test live_top -- --ignored --nocapture
    #[test] #[ignore]
    fn live_top() {
        unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
        unsafe { RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: crate::GLASS_CLASS, ..Default::default() }); }
        let g = Gpu::new(HWND::default()).unwrap();
        // 主程序里系统会给它挂一个输入法窗口，这里照样挂一个
        unsafe { let _ = CreateWindowExW(Default::default(), w!("IME"), PCWSTR::null(), WS_POPUP | WS_DISABLED, 0, 0, 0, 0, Some(g.top.hwnd.0), None, None, None).unwrap(); }
        let mut v = vec![];
        for i in 0..8 {
            if i % 3 == 2 { g.slim(); }
            g.show(Layer::Top(None)).unwrap();
            v.push(style(g.top.hwnd.0) as u32 & WS_EX_TOPMOST.0 != 0);
            pump();
            g.hide().unwrap();
        }
        assert!(v.iter().all(|x| *x), "{v:?}");
    }
    /// 真的跨屏换画布：cargo test live_cover -- --ignored
    #[test] #[ignore]
    fn live_cover() {
        unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
        unsafe { RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: crate::GLASS_CLASS, ..Default::default() }); }
        let g = Gpu::new(HWND::default()).unwrap();
        let one = home(HWND::default());
        g.cover(one).unwrap();
        g.clear();
        g.present().unwrap();
        let n = |a: RECT| RECT { left: a.left + 50, top: a.top + 50, right: a.right - 50, bottom: a.bottom - 50 };
        g.cover(n(one)).unwrap();
        assert!(!g.loose.get() && g.face.borrow().area == one);
        // 假装画布原来在别处：换过去、挂上、接着提交都不出错
        for _ in 0..30 {
            g.face.borrow_mut().area = RECT { left: one.left - 640, top: one.top, right: one.left, bottom: one.top + 480 };
            g.need.set(RECT::default());
            g.cover(n(one)).unwrap();
            assert!(g.loose.get() && g.face.borrow().area == one);
            for _ in 0..3 { g.clear(); g.present().unwrap(); assert!(!g.loose.get()); }
        }
    }
    #[test]
    fn canvas_keeps_a_short_reversal_window() {
        // 预取帧由 warm 单独保护，画布只需留给连续反向动画。
        assert!(idle_limit(true) > LINGER);
        assert!(idle_limit(true) < idle_limit(false));
        assert_eq!(idle_limit(false), Duration::from_secs(12));
    }

    #[test]
    fn capture_timeout_requires_both_input_and_animation_idle() {
        assert_eq!(capture_wait_ms(Duration::from_secs(600), 1_000), 299_000);
        assert_eq!(capture_wait_ms(Duration::from_secs(1), 600_000), 299_000);
        assert_eq!(capture_wait_ms(Duration::from_secs(300), 300_000), 0);
        assert_eq!(capture_wait_ms(Duration::MAX, u32::MAX), 0);
    }

    #[test]
    fn display_off_discards_late_warm_without_creating_a_device() {
        let mut f = Fx::new(channel().1);
        f.take_in(Cmd::Rest);
        f.take_in(Cmd::Warm(0, None));
        assert!(f.want.is_some() && !f.rest);
        f.serve(true);
        assert!(f.want.is_none() && f.gpu.is_none() && f.retry.is_none());
        f.serve(false);
        assert!(f.gpu.is_none() && f.retry.is_none());
        f.take_in(Cmd::Warm(0, None));
        assert!(f.want.is_some());
    }

    /// 单进程只测一次。用合成图隔离设备初始化和首次大画布提交，既不抓取应用，也不显示覆盖层。
    #[test]
    #[ignore = "requires a Windows desktop and hardware GPU, run each case in a fresh process"]
    fn minimize_first_frame_profile() {
        unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            assert_ne!(RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(plain), lpszClassName: crate::GLASS_CLASS, ..Default::default()
            }), 0);
        }
        let mut fx = Fx::new(channel().1);
        let warm = std::env::var_os("DG_FX_COLD").is_none();
        let pixels = vec![255; 2560 * 1600 * 4];
        let prepare = Instant::now();
        if warm {
            assert!(fx.take_in(Cmd::Warm(0, None)).is_none());
            fx.serve(false);
            let g = fx.gpu.as_ref().unwrap();
            let area = g.face.borrow().area;
            assert_eq!((area.right - area.left, area.bottom - area.top), (16, 16));
            assert!(fx.warm.is_none() && !g.up.get());
            if let Some(studio) = &g.studio {
                assert_eq!(studio.who.get(), 0);
                assert!(studio.size.get().0 <= 64 && studio.size.get().1 <= 64);
                fx.doze();
                assert!(fx.slim && fx.gpu.is_some());
            }
        }
        let prepared = prepare.elapsed();
        let start = Instant::now();
        let h = HWND::default();
        assert!(fx.ensure_gpu(h));
        let ready = start.elapsed();
        let g = fx.gpu.as_ref().unwrap();
        let mut cap = Cap::blank(h);
        cap.put(g, (2560, 1600), &pixels).unwrap();
        let b = Box4 { l: 0., t: 0., r: 2560., b: 1600. };
        g.ensure_area(RECT { left: 0, top: 0, right: 2560, bottom: 1600 }).unwrap();
        g.clear();
        g.lay(&cap, mesh(S), 2., 0., 0., 1., |u, v| genie(b, S, 0., u, v)).unwrap();
        g.present().unwrap();
        println!("FX warm={warm} studio={} prepare_us={} init_us={} first_submit_us={}",
            g.studio.is_some(), prepared.as_micros(), ready.as_micros(), start.elapsed().as_micros());
        assert!(!g.up.get() && g.last.get().is_some());
        let studio = g.studio.as_ref().map(Rc::downgrade);
        drop(cap);
        assert!(fx.take_in(Cmd::Rest).is_none());
        // 预热组模拟熄屏与下一条预热交错，冷启动组保留普通 Rest 路径。
        if warm { assert!(fx.take_in(Cmd::Warm(0, None)).is_none()); }
        fx.serve(warm);
        assert!(fx.gpu.is_none());
        if let Some(studio) = studio { assert!(studio.upgrade().is_none()); }
        unsafe { CoUninitialize(); }
    }
    #[test]
    fn pending_previews_keep_only_latest_capture_per_window() {
        let mut fx = Fx::new(channel().1);
        for (win, revision) in [(1, 1), (2, 1), (1, 2)] {
            let mut cap = Cap::blank(hw(win));
            cap.fresh = revision;
            fx.queue_shot(hw(win), cap);
        }
        assert_eq!(fx.shots.len(), 2);
        assert_eq!(fx.shots[0].0, hw(2));
        assert_eq!((fx.shots[1].0, fx.shots[1].1.fresh), (hw(1), 2));
    }
    #[test]
    fn sifts_repeats() {
        let f = Fx { cur: (7, Cmd::Min(7, S).kind()), ..Fx::new(channel().1) };
        // 同一个窗口：重复的最小化、途中又按到标题栏，都不要；还原、关闭要
        assert!(f.sift(Cmd::Min(7, S)).is_none() && f.sift(Cmd::Press(7, S)).is_none());
        assert!(f.sift(Cmd::Restore(7, S)).is_some() && f.sift(Cmd::Close(7, S)).is_some());
        // 别的窗口照收
        assert!(f.sift(Cmd::Min(8, S)).is_some() && f.sift(Cmd::Quit).is_some());
        // 晃动途中按标题栏按钮不算重复
        let f = Fx { cur: (0, 5), ..f };
        assert!(f.sift(Cmd::Drag(0)).is_some() && f.sift(Cmd::Press(0, S)).is_some());
        // 预热不排队，记下来等空了再办；不带窗口的不顶掉带窗口的
        let mut f = f;
        assert!(f.take_in(Cmd::Warm(9, None)).is_none() && f.take_in(Cmd::Warm(0, None)).is_none() && f.want == Some((9, None)));
        let stale = ALT_PREVIEW.load(Ordering::Relaxed).wrapping_sub(1);
        assert!(f.take_in(Cmd::Warm(10, Some(stale))).is_none());
        assert_eq!(f.want, Some((9, None)));
        assert!(f.take_in(Cmd::Min(8, S)).is_some());
        // 动画全关了：不排队，预热作废；马上又打开的话不放
        assert!(f.take_in(Cmd::Rest).is_none() && f.rest && f.want.is_none());
        assert!(f.take_in(Cmd::Warm(0, None)).is_none() && !f.rest && f.want == Some((0, None)));
        f.want = None;
        assert!(f.take_in(Cmd::Rest).is_none());
        f.serve(false);
        assert!(!f.rest && f.gpu.is_none());
    }
    #[test]
    fn crops() {
        // 4×3，每个像素的蓝色是序号
        let px: Vec<u8> = (0..12u8).flat_map(|i| [i, 0, 0, 0]).collect();
        assert_eq!(crop(&px, (4, 3), [1, 0, 3, 2]), Some((2, 2, vec![1, 0, 0, 255, 2, 0, 0, 255, 5, 0, 0, 255, 6, 0, 0, 255], false)));
        assert_eq!(crop(&[[0; 8], [9; 8]].concat(), (4, 1), [0, 0, 4, 1]).map(|x| x.3), Some(true));
        // 超出的部分截掉；空的、纯色的不要
        assert_eq!(crop(&px, (4, 3), [-5, 2, 9, 9]).map(|x| (x.0, x.1)), Some((4, 1)));
        assert_eq!(crop(&px, (4, 3), [3, 0, 3, 2]), None);
        assert_eq!(crop(&[7; 48], (4, 3), [0, 0, 4, 3]), None);
    }
    #[test]
    fn genie_ends_match() {
        for i in 0..=10 {
            let v = i as f32 / 10.0;
            let (l, r) = (genie(W, S, 0.0, 0.0, v), genie(W, S, 0.0, 1.0, v));
            assert!((l.0 - W.l).abs() < 0.01 && (r.0 - W.r).abs() < 0.01 && (l.1 - (W.t + W.h() * v)).abs() < 0.01, "{l:?} {r:?}");
            let (l, r) = (genie(W, S, 1.0, 0.0, v), genie(W, S, 1.0, 1.0, v));
            assert!((l.1 - S.y).abs() < 0.5 && (l.0 - 1270.0).abs() < 0.5 && (r.0 - 1330.0).abs() < 0.5, "{l:?} {r:?}");
        }
    }
    #[test]
    fn genie_is_smooth() {
        // 每一行都在上一行下方；相邻帧之间不跳变；不越过图标
        for k in 0..=60 {
            let t = k as f32 / 60.0;
            let ys: Vec<f32> = (0..=50).map(|i| genie(W, S, t, 0.5, i as f32 / 50.0).1).collect();
            assert!(ys.windows(2).all(|y| y[1] >= y[0] - 0.01) && ys[50] <= S.y + 0.01, "t={t}");
            for v in [0.0, 0.5, 1.0] {
                let (a, b) = (genie(W, S, t, 0.0, v), genie(W, S, (t + 1.0 / 60.0).min(1.0), 0.0, v));
                assert!((a.1 - b.1).abs() < 90.0 && (a.0 - b.0).abs() < 90.0, "t={t} {a:?} {b:?}");
            }
        }
    }
    #[test]
    fn genie_flows_sideways() {
        // 左右两边的 Dock：开头是原样，结尾整个收在图标上；横向次序不乱，并且不越过图标
        for (side, x) in [(1, 30.0), (2, 1900.0)] {
            let s = Spot { x, y: 600.0, side, ..S };
            for i in 0..=10 {
                let q = i as f32 / 10.0;
                for (u, v) in [(0.0, q), (1.0, q), (q, 0.0), (q, 1.0)] {
                    let a = genie(W, s, 0.0, u, v);
                    assert!((a.0 - (W.l + W.w() * u)).abs() < 0.01 && (a.1 - (W.t + W.h() * v)).abs() < 0.01, "{side} {a:?}");
                    let z = genie(W, s, 1.0, u, v);
                    assert!((z.0 - x).abs() < 0.5 && (z.1 - (570.0 + 60.0 * v)).abs() < 0.5, "{side} {z:?}");
                }
            }
            for k in 0..=40 {
                let xs: Vec<f32> = (0..=40).map(|i| genie(W, s, k as f32 / 40.0, i as f32 / 40.0, 0.5).0).collect();
                assert!(xs.windows(2).all(|x| x[1] >= x[0] - 0.01) && xs.iter().all(|p| if side == 1 { *p >= x - 0.01 } else { *p <= x + 0.01 }), "{side} {k}");
            }
        }
    }
    #[test]
    fn dirty_area() {
        // 画布 200×100：左上角 (50, 20) 到 (100, 60)，四周多留 2；超出的截掉；全在外面时没有
        let v = |x: f32, y: f32| [x / 200.0 * 2.0 - 1.0, 1.0 - y / 100.0 * 2.0, 0.0, 0.0];
        let near = |r: Option<RECT>, w: [i32; 4]| r.is_some_and(|r| [r.left, r.top, r.right, r.bottom].iter().zip(w).all(|(a, b)| (a - b).abs() <= 1));
        assert!(near(extent(&[v(50.0, 20.0), v(100.0, 60.0)], (200.0, 100.0)), [48, 18, 102, 62]));
        assert!(near(extent(&[v(-50.0, 20.0), v(300.0, 160.0)], (200.0, 100.0)), [0, 18, 200, 100]));
        assert!(extent(&[v(-50.0, 20.0), v(-10.0, 60.0)], (200.0, 100.0)).is_none());
    }
    #[test]
    fn sinks_to_edge() {
        let s = Spot { off: 25.0, ..S };
        assert_eq!([0, 1, 2].map(|side| { let p = Spot { side, ..s }.sunk(); (p.x, p.y, p.off) }), [(1300.0, 1425.0, 0.0), (1275.0, 1400.0, 0.0), (1325.0, 1400.0, 0.0)]);
    }
    #[test]
    fn keeps_only_min_and_close() {
        // 系统标题栏照窗口的回答；自绘的答客户区，看位置
        let keeps = |hit, right| button_enabled(hit, right, MINIMIZE | CLOSE);
        let opts = crate::config::Opts { genie_close: false, genie_open: false, genie_tray: false, ..Default::default() };
        let mask = action_mask(&opts);
        assert_eq!(mask, MINIMIZE);
        assert!(button_enabled(HTMINBUTTON, 20.0, mask) && !button_enabled(HTCLOSE, 120.0, mask));
        assert!(button_enabled(HTCLIENT, 120.0, mask) && !button_enabled(HTCLIENT, 20.0, mask));
        assert!(button_enabled(HTCLIENT, 20.0, CLOSE) && !button_enabled(HTCLIENT, 120.0, CLOSE));
        assert!(keeps(HTMINBUTTON, 60.0) && keeps(HTCLOSE, 60.0) && !keeps(HTMAXBUTTON, 20.0) && !keeps(HTCAPTION, 120.0));
        assert_eq!([20.0, 70.0, 120.0, 400.0].map(|x| keeps(HTCLIENT, x)), [true, false, true, false]);
    }
    /// 真的建一个窗口：cargo test live_release -- --ignored
    #[test] #[ignore]
    fn live_release() {
        unsafe {
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: w!("DGRelease"), ..Default::default() });
            let h = CreateWindowExW(WS_EX_NOACTIVATE, w!("DGRelease"), w!("r"), WS_OVERLAPPEDWINDOW, 300, 200, 420, 320, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let v = [h.0 as isize];
            tend(&v); tend(&v);
            assert!(calmed(h));
            // 按在标题栏上：马上还回去，这期间不接手，过后再接手
            release(h);
            assert!(!calmed(h));
            tend(&v); tend(&v); tend(&v);
            assert!(!calmed(h));
            std::thread::sleep(REST + Duration::from_millis(100));
            tend(&v); tend(&v);
            assert!(calmed(h));
            tend(&[]);
            assert!(!calmed(h));
            let _ = DestroyWindow(h);
        }
    }
    #[test]
    fn picks_fitting_box() {
        let snapped = Box4 { l: 0.0, t: 0.0, r: 960.0, b: 1040.0 };
        assert_eq!(pick_box(&[W, snapped], (960, 1040)), Some(snapped));
        assert_eq!(pick_box(&[W, snapped], (802, 599)), Some(W));
        assert_eq!(pick_box(&[W, snapped], (300, 200)), None);
    }
    #[test]
    fn rest_box_keeps_picture_size() {
        // 125% 缩放，普通位置 (100, 50)-(1563, 892)：边框估成 8.75，实际是 8
        let b = Box4 { l: 108.75, t: 50.0, r: 1554.25, b: 883.25 };
        assert_eq!(exact(b, (1447, 834)), Box4 { l: 108.0, t: 50.0, r: 1555.0, b: 884.0 });
        // 没有隐形边框的窗口：就是普通位置
        assert_eq!(exact(b, (1463, 842)), Box4 { l: 100.0, t: 50.0, r: 1563.0, b: 892.0 });
    }
    #[test]
    fn genie_survives_overlap() {
        // 窗口盖住或低于图标时也不出现非法坐标
        for y in [-50.0, 90.0, 400.0, 700.0] {
            for k in 0..=20 { for v in [-0.01, 0.0, 0.5, 1.0, 1.01] { let p = genie(W, Spot { y, ..S }, k as f32 / 20.0, 0.3, v); assert!(p.0.is_finite() && p.1.is_finite()); } }
        }
    }
    #[test]
    fn jelly_settles() {
        let mut j = Jelly::new(W, (0.5, 0.02));
        let to = Box4 { l: W.l + 300.0, r: W.r + 300.0, ..W };
        j.step(to, 1.0 / 60.0);
        // 刚拖动时远端落后于抓住的地方，形状发生弯曲
        let (near, far) = (j.pos(0.5, 0.0).0, j.pos(0.5, 1.0).0);
        assert!(near > far + 5.0, "{near} {far}");
        let mut n = 0;
        while !j.step(to, 1.0 / 60.0) { n += 1; assert!(n < 120, "没有静止下来"); }
        let p = j.pos(1.0, 1.0);
        assert!((p.0 - to.r).abs() < 1.0 && (p.1 - to.b).abs() < 1.0);
        // 掉帧也不发散
        let mut j = Jelly::new(W, (0.0, 0.0));
        for _ in 0..200 { j.step(to, 0.2); }
        assert!((j.pos(0.0, 1.0).0 - to.l).abs() < 1.0);
    }
    #[test]
    fn press_dedup() {
        assert!(press_allowed((0, 0), 10, 1000));
        assert!(!press_allowed((10, 1000), 10, 1005));
        assert!(!press_allowed((10, 1000), 10, 1249));
        assert!(press_allowed((10, 1000), 10, 1250));
        assert!(press_allowed((10, 1000), 20, 1005));
        assert!(allow_press(99, 5000) && !allow_press(99, 5050) && allow_press(99, 5300));
    }
    #[test]
    fn one_shield_per_app() {
        // 辅助窗口排在前面还是后面，都归主窗口
        assert_eq!((lead_of(&[(1, 700_000), (2, 40_000)]), lead_of(&[(2, 40_000), (1, 700_000)])), (Some(1), Some(1)));
        assert_eq!((lead_of(&[(3, 5), (4, 5)]), lead_of(&[])), (Some(3), None));
    }
    #[test]
    fn shield_stays_off_the_dock() {
        let r = |l, t, r, b| RECT { left: l, top: t, right: r, bottom: b };
        let (work, m) = (r(0, 38, 2560, 1529), (35, 22, 45));
        // 最大化（PyCharm 125% 缩放的实测值）：正好是工作区，不碰顶栏和 Dock
        assert_eq!(pad(work, m, work), work);
        // 中间的窗口四边照样留
        assert_eq!(pad(r(300, 200, 900, 800), m, work), r(265, 178, 935, 845));
        // 窗口自己伸出工作区时，至少盖得住它
        assert_eq!(pad(r(-9, 29, 2569, 1538), m, work), r(-9, 29, 2569, 1538));
        // 副屏在左边
        assert_eq!(pad(r(-1900, 40, -100, 1000), (28, 18, 36), r(-1920, 30, 0, 1023)), r(-1920, 30, -72, 1023));
    }
    /// 只动自己建的小窗口：cargo test live_under_dock -- --ignored --nocapture
    #[test] #[ignore]
    fn live_under_dock() {
        unsafe {
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: w!("DGUnder"), ..Default::default() });
            eye(HWND(1 as _));
            std::thread::sleep(Duration::from_millis(500));
            let mk = |ex, y, h| CreateWindowExW(ex | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, w!("DGUnder"), w!("t"), WS_POPUP | WS_VISIBLE, 500, y, 400, h, None, None, None, None).unwrap();
            let (win, dock) = (mk(Default::default(), 300, 300), mk(WS_EX_TOPMOST, 560, 60));
            let order = |x: HWND| { let (mut n, mut h) = (0, GetTopWindow(None).ok()); while let Some(w) = h { if w == x { return n; } n += 1; h = GetWindow(w, GW_HWNDNEXT).ok(); } -1 };
            // 连着两次：第二次遮罩自己已经在置顶窗口里了
            for _ in 0..2 {
                assert!(shield_up(win.0 as isize));
                let sh = hw(SHIELD.lock().unwrap().hwnd);
                let v = (order(dock), order(sh), order(win));
                println!("层级 Dock {} 遮罩 {} 窗口 {}", v.0, v.1, v.2);
                assert!(IsWindowVisible(sh).as_bool() && v.0 < v.1 && v.1 < v.2);
                shield_down(win.0 as isize, true);
                assert!(!IsWindowVisible(sh).as_bool());
            }
            // 置顶的窗口：遮罩要在它上面
            let _ = SetWindowPos(win, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            assert!(shield_up(win.0 as isize));
            assert!(order(hw(SHIELD.lock().unwrap().hwnd)) < order(win));
            shield_down(win.0 as isize, true);
            let _ = DestroyWindow(win);
            let _ = DestroyWindow(dock);
        }
    }
    /// 真的建两个窗口，结构和微信一样：cargo test live_shield -- --ignored
    #[test] #[ignore]
    fn live_shield() {
        unsafe {
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: w!("DGShield"), ..Default::default() });
            eye(HWND(1 as _));
            std::thread::sleep(Duration::from_millis(500));
            for main_top in [true, false] {
                let mk = |main: bool| {
                    let (t, x, y, w, h) = if main { (w!("main"), 500, 250, 1000, 700) } else { (w!("helper"), 937, 502, 190, 212) };
                    let h = CreateWindowExW(WS_EX_LAYERED, w!("DGShield"), t, WS_OVERLAPPEDWINDOW, x, y, w, h, None, None, None, None).unwrap();
                    let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
                    h
                };
                // 后建的排在前面，先被枚举到
                let (m, a) = if main_top { let a = mk(false); (mk(true), a) } else { let m = mk(true); (m, mk(false)) };
                let (main, helper) = (m.0 as isize, a.0 as isize);
                assert!(prep_candidate(m) && prep_candidate(a) && prep_pid(std::process::id()));
                assert!(shield_active(main) && !shield_active(helper));
                assert_eq!(hold_action(true, veiled(m), shield_active(main), layered(m), 0), HoldAct::ShieldedUse);
                // 自己露面不撤；另一个先露面就撤
                shield_yield(main);
                assert!(shield_active(main));
                shield_yield(helper);
                std::thread::sleep(Duration::from_millis(200));
                let s = SHIELD.lock().unwrap();
                assert!(s.target == 0 && !s.visible && !IsWindowVisible(hw(s.hwnd)).as_bool());
                drop(s);
                PREP.lock().unwrap().clear();
                let _ = DestroyWindow(m);
                let _ = DestroyWindow(a);
            }
        }
    }
    #[test]
    fn prep_states() {
        assert!(can_prep(false, false));
        assert!(can_prep(true, true));
        assert!(!can_prep(true, false));
    }
    /// 藏起来的画布不能留在应用窗口前面，否则 Win+D 恢复时会把应用窗口带成置顶。全用自己的隐藏窗口，不碰桌面
    #[test]
    fn hidden_canvas_leaves_app_windows() {
        let make = |ex| unsafe { CreateWindowExW(ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, None, None) }.unwrap();
        let (app, canvas) = (make(WINDOW_EX_STYLE(0)), make(WS_EX_TOPMOST));
        assert!(topmost(canvas));
        park(canvas);
        let (mut h, mut below) = (app, false);
        while let Ok(n) = unsafe { GetWindow(h, GW_HWNDNEXT) } { if n == canvas { below = true; break; } h = n; }
        let flags = (topmost(canvas), topmost(app), unsafe { IsWindowVisible(canvas) }.as_bool());
        unsafe { let _ = DestroyWindow(canvas); let _ = DestroyWindow(app); }
        assert!(below, "画布还排在应用窗口前面");
        assert_eq!(flags, (false, false, false));
    }
    /// 完全不依赖硬件 GPU 或真实窗口句柄的纯层级决策、冲突拦截与拖动缓存校验测试
    #[test]
    fn layer_decisions_and_drag_above_rules() {
        let (app, mid, top_w, above, intr) = (HWND(11 as _), HWND(22 as _), HWND(33 as _), HWND(44 as _), HWND(55 as _));

        // 1. 冲突拦截：完整覆盖普通层、垫在置顶窗口后与绝对置顶的全部布尔组合
        assert_eq!(wait_canvas_action(Layer::Mid(app), true, true), WaitAction::Skip);
        assert_eq!(wait_canvas_action(Layer::Mid(app), true, false), WaitAction::Skip);
        assert_eq!(wait_canvas_action(Layer::Mid(app), false, true), WaitAction::HideTopFirst);
        assert_eq!(wait_canvas_action(Layer::Mid(app), false, false), WaitAction::Proceed);
        assert_eq!(wait_canvas_action(Layer::Top(Some(top_w)), true, true), WaitAction::Skip);
        assert_eq!(wait_canvas_action(Layer::Top(Some(top_w)), true, false), WaitAction::Skip);
        assert_eq!(wait_canvas_action(Layer::Top(Some(top_w)), false, true), WaitAction::HideTopFirst);
        assert_eq!(wait_canvas_action(Layer::Top(Some(top_w)), false, false), WaitAction::Proceed);
        for (has_flights, showing_top) in [(true, true), (true, false), (false, true), (false, false)] {
            assert_eq!(wait_canvas_action(Layer::Top(None), has_flights, showing_top), WaitAction::Proceed);
        }
        // SetWindowPos 错误分流：严格区分 UIPI 权限拒绝、目标句柄失效与图形致命错误
        assert!(is_uipi_denied(&windows::core::Error::from(E_ACCESSDENIED)));
        assert!(!is_uipi_denied(&windows::core::Error::from(E_FAIL)));
        assert!(is_target_invalid(&windows::core::Error::from(ERROR_INVALID_WINDOW_HANDLE)));
        assert!(!is_target_invalid(&windows::core::Error::from(E_ACCESSDENIED)));
        assert!(!is_target_invalid(&windows::core::Error::empty()));

        // 1b. Flight::drop / leave_host 仅撤掉自己接管的真实离屏替身实例，不误伤同一应用的下一轮新替身
        {
            let _lock = z_test_lock();
            let mk = || unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), PCWSTR::null(), WS_POPUP, -30000, -30000, 4, 4, None, None, None, None) }.unwrap();
            let (win_h, old_h, new_h) = (mk(), mk(), mk());
            let (win_id, old_host, new_host) = (win_h.0 as isize, old_h.0 as isize, new_h.0 as isize);
            {
                let mut v = STAND.lock().unwrap();
                v.push(Stand { win: win_id, host: old_host, thumb: 0, b: W, flat: false, at: Instant::now(), done: false });
                v.push(Stand { win: win_id, host: new_host, thumb: 0, b: W, flat: false, at: Instant::now(), done: false });
            }
            {
                let mut f = Flight::new(win_h, Cap::blank(old_h), W, S, 0.0, false);
                f.stand = Some((old_host, 0));
            }
            {
                let mut v = STAND.lock().unwrap();
                assert!(v.iter().find(|s| s.host == old_host).unwrap().done);
                assert!(!v.iter().find(|s| s.host == new_host).unwrap().done);
                v.retain(|s| s.win != win_id);
            }
            unsafe { for h in [win_h, old_h, new_h] { let _ = DestroyWindow(h); } }
        }

        // 2. 缓存键与自身句柄归一化
        assert_eq!(Gpu::normalize_layer(Layer::Mid(mid), Some(mid)), Layer::Mid(HWND_TOP));
        assert_eq!(Gpu::normalize_layer(Layer::Mid(app), Some(mid)), Layer::Mid(app));
        assert_eq!(Gpu::cache_key(Layer::Mid(HWND_TOP)), (false, 0));
        assert_eq!(Gpu::cache_key(Layer::Top(None)), (true, HWND_TOPMOST.0 as isize));

        // 3. drag_above_with 前驱解析
        let top_only = |w: HWND| w == top_w;
        // top_w -> mid -> app：跳过 mid 后遇到置顶窗口，退回 HWND_TOP
        let chain1 = |w: HWND| if w == app { Some(mid) } else if w == mid { Some(top_w) } else { None };
        assert_eq!(drag_above_with(app, Some(mid), chain1, top_only), HWND_TOP);
        // above -> mid -> app：跳过 mid 命中普通窗口 above
        let chain2 = |w: HWND| if w == app { Some(mid) } else if w == mid { Some(above) } else { None };
        assert_eq!(drag_above_with(app, Some(mid), chain2, top_only), above);
        // above 中途升为置顶：立即退回 HWND_TOP
        assert_eq!(drag_above_with(app, Some(mid), chain2, |w| w == top_w || w == above), HWND_TOP);
        // intr 插入 mid 与 app 之间：返回 intr
        let chain3 = |w: HWND| if w == app { Some(intr) } else if w == intr { Some(mid) } else { None };
        assert_eq!(drag_above_with(app, Some(mid), chain3, top_only), intr);
        // 前驱链表为空：返回 HWND_TOP
        assert_eq!(drag_above_with(app, Some(mid), |_| None, top_only), HWND_TOP);

        // 4. 拖动缓存校验：相同 above 缓存键下，[above -> mid -> app] 命中，但重排成 [above -> app -> mid] 必须失效
        assert!(Gpu::drag_cache_valid(true, false, above.0 as isize, above, Some(mid), Some(mid)));
        assert!(!Gpu::drag_cache_valid(true, false, above.0 as isize, above, Some(above), Some(mid)));
        assert!(!Gpu::drag_cache_valid(true, false, 0, HWND_TOP, Some(top_w), Some(mid)));
        assert!(!Gpu::drag_cache_valid(false, false, above.0 as isize, above, Some(mid), Some(mid)));
        assert!(!Gpu::drag_cache_valid(true, true, above.0 as isize, above, Some(mid), Some(mid)));
    }
    /// 模拟 vanish / drag 把画布放进普通层后又切回置顶播动画，再按 Win+D 恢复：
    /// 两个阶段的窗口句柄必须隔离，应用窗口照旧排在普通层，绝不会被带成置顶；
    /// 刚建好的置顶画布切到 HWND_TOP（果冻拖动最前窗口）时也必须落在普通层；
    /// 普通层遇到失效或已置顶的目标句柄必须返回 Err，不能静默升为置顶
    #[test]
    fn gpu_top_and_mid_stages_stay_isolated() {
        let _lock = z_test_lock();
        unsafe {
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { unsafe { DefWindowProcW(h, m, w, l) } }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            // 该测试仅验证双阶段画布的 Z 序隔离与交换链清理，不依赖 WGC 捕获会话（无头 CI 环境不可创建 WGC）
            let g = Gpu::new_with_studio(HWND::default(), false).expect("Gpu::new_with_studio 应能在当前桌面环境初始化");
            let make = |ex| CreateWindowExW(ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), PCWSTR::null(), WS_POPUP, -30000, -30000, 10, 10, None, None, None, None).unwrap();
            let (app1, app2, pinned) = (make(WINDOW_EX_STYLE(0)), make(WINDOW_EX_STYLE(0)), make(WS_EX_TOPMOST));
            let swp = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
            SetWindowPos(app1, Some(HWND_TOP), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(app2, Some(app1), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(pinned, Some(HWND_TOPMOST), 0, 0, 0, 0, swp).unwrap();

            // 1. 刚建好就 drag 最前窗口（HWND_TOP）：必须切到普通层画布，不能带着 WS_EX_TOPMOST 压住顶栏和 Dock
            assert_eq!(below_layer(app1), Layer::Mid(app1));
            assert_eq!(below_layer(pinned), Layer::Top(Some(pinned)));
            assert_eq!(Gpu::normalize_layer(Layer::Top(Some(app1)), None), Layer::Top(Some(app1)));
            assert_eq!(Gpu::normalize_layer(Layer::Top(Some(pinned)), None), Layer::Top(Some(pinned)));
            // 1a. 相对置顶（Layer::Top(Some(h))）在目标取消置顶或为普通窗口时必须拒绝并隐藏画布，绝不升级为绝对 HWND_TOPMOST
            assert!(matches!(g.place(Layer::Top(Some(app1))), Err(PlaceErr::TargetGone)));
            assert!(!g.up.get() && !IsWindowVisible(g.top.hwnd.0).as_bool());
            g.place(Layer::Top(Some(pinned))).unwrap();
            assert!(g.up.get() && g.on_top.get() && topmost(g.top.hwnd.0) && IsWindowVisible(g.top.hwnd.0).as_bool());
            SetWindowPos(pinned, Some(HWND_NOTOPMOST), 0, 0, 0, 0, swp).unwrap();
            assert!(!topmost(pinned));
            assert!(matches!(g.place(Layer::Top(Some(pinned))), Err(PlaceErr::TargetGone)));
            assert!(!g.up.get() && topmost(g.top.hwnd.0) && !IsWindowVisible(g.top.hwnd.0).as_bool());
            SetWindowPos(pinned, Some(HWND_TOPMOST), 0, 0, 0, 0, swp).unwrap();
            assert!(topmost(pinned));
            g.clear();
            g.present().unwrap();
            g.place_drag(app1, HWND_TOP).unwrap();
            let mid_hwnd = g.mid_hwnd().expect("普通层画布未建立");
            assert_ne!(mid_hwnd, g.top.hwnd.0);
            assert!(topmost(g.top.hwnd.0) && !IsWindowVisible(g.top.hwnd.0).as_bool());
            assert!(!topmost(mid_hwnd) && IsWindowVisible(mid_hwnd).as_bool());

            // 1b. 若系统把 app2 重排到 mid_hwnd 前面（[app1 -> app2 -> mid_hwnd]，above 缓存键仍为 app1），
            // place_drag 必须因实际相邻关系失效而重排回 [app1 -> mid_hwnd -> app2]
            g.place_drag(app2, app1).unwrap();
            assert_eq!(GetWindow(app2, GW_HWNDPREV).unwrap(), mid_hwnd);
            SetWindowPos(app2, Some(app1), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(mid_hwnd, Some(app2), 0, 0, 0, 0, swp).unwrap();
            assert_eq!(drag_above(app2, Some(mid_hwnd)), app1);
            g.place_drag(app2, app1).unwrap();
            assert_eq!(GetWindow(app2, GW_HWNDPREV).unwrap(), mid_hwnd);

            // 1c. 若上方恰好存在 UIPI/高权限普通窗口，place_drag 必须如实返回 PlaceErr::UipiDenied 并藏起普通层画布，
            // 绝不能越过该窗口或升格为置顶；若上方是同权限窗口/到顶则正常定位且保持非置顶
            let above_top = drag_above(app1, Some(mid_hwnd));
            match g.place_drag(app1, above_top) {
                Ok(()) => assert!(!topmost(mid_hwnd) && IsWindowVisible(mid_hwnd).as_bool()),
                Err(PlaceErr::UipiDenied) => {
                    assert!(!topmost(mid_hwnd) && !IsWindowVisible(mid_hwnd).as_bool());
                }
                Err(e) => panic!("place_drag 返回非预期错误: {e:?}"),
            }

            // 2. 模拟 vanish(Layer::Mid(app1))：普通层画布紧贴在 app1 后面、app2 前面
            SetWindowPos(app1, Some(HWND_TOP), 0, 0, 0, 0, swp).unwrap();
            SetWindowPos(app2, Some(app1), 0, 0, 0, 0, swp).unwrap();
            g.place(Layer::Mid(app1)).unwrap();
            let recorded_prev = GetWindow(app2, GW_HWNDPREV).unwrap();
            assert_eq!(recorded_prev, mid_hwnd);
            assert!(!topmost(recorded_prev));

            // 3. 切回置顶播 Win+D 收起/恢复动画：置顶画布上屏，普通层画布沉底且保持非置顶
            g.show(Layer::Top(None)).unwrap();
            assert!(topmost(g.top.hwnd.0) && IsWindowVisible(g.top.hwnd.0).as_bool());
            assert!(!topmost(mid_hwnd) && !IsWindowVisible(mid_hwnd).as_bool());

            // 4. 模拟 Win+D 恢复：系统按当时记下的前驱句柄（recorded_prev）放回 app2，SetWindowPos 必须成功且 app2 不变置顶
            SetWindowPos(app2, Some(recorded_prev), 0, 0, 0, 0, swp).unwrap();
            assert!(!topmost(app2), "app2 被普通层画布切置顶带偏了");

            // 5. 普通层收到已置顶目标或已销毁目标必须返回 PlaceErr::TargetGone，不静默切置顶、也不污染缓存状态
            assert!(matches!(g.place(Layer::Mid(pinned)), Err(PlaceErr::TargetGone)));
            assert!(g.on_top.get());
            let dead = make(WINDOW_EX_STYLE(0));
            let _ = DestroyWindow(dead);
            assert!(matches!(g.place(Layer::Mid(dead)), Err(PlaceErr::TargetGone)));
            assert!(matches!(g.place_drag(dead, HWND_TOP), Err(PlaceErr::TargetGone)));
            assert!(g.on_top.get() && g.up.get());

            // 6. hide() 后两块画布都隐藏，且各自保持层级不变；已隐藏状态下相对置顶收到失效句柄不得把画布升为置顶显示
            g.hide().unwrap();
            assert!(topmost(g.top.hwnd.0) && !IsWindowVisible(g.top.hwnd.0).as_bool());
            assert!(!topmost(mid_hwnd) && !IsWindowVisible(mid_hwnd).as_bool());
            assert!(!g.dirty.get() && g.whole.get() && g.last.get().is_none());
            assert!(matches!(g.place(Layer::Top(Some(dead))), Err(PlaceErr::TargetGone)));
            assert!(g.on_top.get() && !g.up.get() && topmost(g.top.hwnd.0) && !IsWindowVisible(g.top.hwnd.0).as_bool());

            // 7. 模拟已向共享交换链提交画面后定位失败（如拖动首帧或中途遇 UIPI 拒绝，up == false 但 dirty == true）：
            // hide() 仍必须透明清屏并重置脏矩形状态，随后复用同一 Gpu 启动置顶动画不残留旧画面状态
            let sample = RECT { left: 0, top: 0, right: 24, bottom: 24 };
            // 7a. 首帧未上屏（up 原本就是 false）即失败
            g.clear();
            g.drawn.set(Some(sample));
            g.present().unwrap();
            assert!(g.dirty.get() && !g.up.get() && !g.whole.get() && g.last.get() == Some(sample));
            assert!(g.place_drag(app1, dead).is_err());
            assert!(!g.up.get() && g.dirty.get());
            g.hide().unwrap();
            assert!(!g.dirty.get() && g.whole.get() && g.last.get().is_none() && g.drawn.get().is_none());
            // 7b. 中途定位失败（show 将 up 置 false 但交换链仍有脏帧）后 hide 再复用同一 Gpu 切置顶
            g.place_drag(app2, app1).unwrap();
            g.clear();
            g.drawn.set(Some(sample));
            g.present().unwrap();
            assert!(g.up.get() && !g.on_top.get() && g.dirty.get());
            assert!(g.place_drag(app2, dead).is_err());
            assert!(!g.up.get() && g.dirty.get() && !IsWindowVisible(mid_hwnd).as_bool());
            g.hide().unwrap();
            assert!(!g.dirty.get() && g.whole.get() && g.last.get().is_none() && g.drawn.get().is_none());
            g.show(Layer::Top(None)).unwrap();
            assert!(g.up.get() && g.on_top.get() && !g.dirty.get() && topmost(g.top.hwnd.0) && IsWindowVisible(g.top.hwnd.0).as_bool());
            g.hide().unwrap();

            // 8. 空闲缩容 slim()、扩容 cover() 与 dirty && loose 下直接 hide() 均须正确重绑并保持句柄隔离
            g.place_drag(app2, app1).unwrap();
            g.hide().unwrap();
            g.slim();
            let slim_area = g.face.borrow().area;
            assert_eq!((slim_area.right - slim_area.left, slim_area.bottom - slim_area.top), (16, 16));
            assert!(!g.dirty.get() && !g.loose.get() && g.whole.get());
            assert!(topmost(g.top.hwnd.0) && !topmost(mid_hwnd));
            let mon = home(app1);
            g.cover(mon).unwrap();
            assert!(g.loose.get() && g.face.borrow().area == mon);
            g.clear();
            g.present().unwrap();
            assert!(!g.loose.get());
            g.show(Layer::Top(None)).unwrap();
            assert!(topmost(g.top.hwnd.0) && IsWindowVisible(g.top.hwnd.0).as_bool() && !topmost(mid_hwnd) && !IsWindowVisible(mid_hwnd).as_bool());
            g.hide().unwrap();
            // 8b. dirty == true && loose == true 时直接 hide()：必须把清屏后的新 Face 挂上并清零 loose/dirty
            g.slim();
            g.clear();
            g.drawn.set(Some(sample));
            g.present().unwrap();
            assert!(g.dirty.get() && !g.up.get());
            g.cover(mon).unwrap();
            assert!(g.dirty.get() && g.loose.get());
            g.hide().unwrap();
            assert!(!g.dirty.get() && !g.loose.get() && g.whole.get() && g.last.get().is_none());

            for w in [app1, app2, pinned] { let _ = DestroyWindow(w); }
        }
    }
    #[test]
    fn hold_decisions() {
        assert_eq!(hold_action(true, true, false, true, 0), HoldAct::Use);
        assert_eq!(hold_action(true, true, true, true, 0), HoldAct::Use);
        assert_eq!(hold_action(false, true, true, true, 0), HoldAct::Use);
        assert_eq!(hold_action(false, true, false, true, 0), HoldAct::Use);
        assert_eq!(hold_action(true, false, true, false, 0), HoldAct::ShieldedUse);
        assert_eq!(hold_action(true, false, true, true, 0), HoldAct::ShieldedUse);
        assert_eq!(hold_action(false, false, true, false, 0), HoldAct::ShieldedUse);
        assert_eq!(hold_action(true, false, false, false, 0), HoldAct::LateVeil);
        assert_eq!(hold_action(true, false, false, true, 0), HoldAct::Shy);
        assert_eq!(hold_action(true, false, false, false, LATE + 1), HoldAct::Shy);
        assert_eq!(hold_action(false, false, false, false, LATE), HoldAct::LateVeil);
        assert_eq!(hold_action(false, false, false, false, LATE + 1), HoldAct::Skip);
        assert_eq!(hold_action(false, false, false, true, 0), HoldAct::Skip);
    }
    #[test]
    fn shield_rect_cover() {
        let outer = RECT { left: 100, top: 80, right: 500, bottom: 400 };
        assert!(rect_covers(outer, Box4 { l: 110.0, t: 90.0, r: 490.0, b: 390.0 }));
        assert!(rect_covers(outer, Box4 { l: 98.0, t: 78.0, r: 502.0, b: 402.0 }));
        assert!(!rect_covers(outer, Box4 { l: 90.0, t: 90.0, r: 490.0, b: 390.0 }));
        assert!(!rect_covers(outer, Box4 { l: 110.0, t: 90.0, r: 510.0, b: 390.0 }));
    }
    #[test]
    fn exe_match_rules() {
        assert!(exe_matches(r"C:\Apps\Foo.exe", r"c:\apps\foo.exe"));
        assert!(!exe_matches(r"C:\Other\Foo.exe", r"C:\Apps\Foo.exe"));
        assert!(exe_matches(r"C:\Apps\Foo.exe", "foo.exe"));
        assert!(!exe_matches(r"C:\Apps\Bar.exe", "foo.exe"));
    }
}
