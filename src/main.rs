#![windows_subsystem = "windows"]
//! DeskGlaze：Windows 10 / 11 桌面外壳，用 Dock + 顶栏替代系统任务栏。
//! 单 UI 线程 + 事件驱动；空闲时阻塞在 GetMessage，不占 CPU。
#[macro_use]
mod lang;
mod pace;
use pace::vsync;
mod layer;
mod admin;
mod app;
mod autostart;
mod backup;
mod bar;
mod beat;
mod canvas;
mod raster;
mod caldav;
mod catalog;
mod center;
mod config;
mod dav;
mod desk;
mod display_power;
mod dist;
mod dock;
mod drop;
mod fade;
mod feedback;
mod end;
mod input;
mod ime_menu;
mod fan;
mod flyout;
mod fx;
mod gear;
mod glance;
mod gfx;
mod hang;
mod glide;
mod motion;
mod helper;
mod iconset;
mod hot;
mod install;
mod island;
mod jshost;
mod jump;
mod launcher;
mod layout;
mod lunar;
mod media;
mod migrate;
mod monitor;
mod mixer;
mod ncm;
mod net;
mod news;
mod panel;
mod people;
mod donors;
mod notify;
mod osd;
mod pinyin;
mod live;
mod plog;
mod plugin;
mod seam;
mod shape;
mod seek;
mod popup;
mod placement;
mod preview;
mod haul;
mod capture_offer;
mod qrc;
mod settings;
#[cfg(feature = "shot")]
mod shot;
mod smart;
mod sys;
mod taskbar;
mod tile;
mod startpins;
mod store;
mod swap;
mod switcher;
mod wincard;
mod update;
mod user;
mod uwp;
mod view;
mod wall;
mod weather;
mod wifi;
mod bluetooth;
mod winkey;
mod quiet;
mod slots;
mod compat;
mod tasks;
mod tray;

use std::cell::RefCell;
use std::collections::VecDeque;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_APPBAR: u32 = WM_APP + 1;
pub const WM_NOTE: u32 = WM_APP + 2;
pub const WM_OPEN: u32 = WM_APP + 3;
/// 回收站里的东西变了，见 tasks::watch_bin
pub const WM_BIN: u32 = WM_APP + 4;
pub const WM_UPDATE_RESTART: u32 = WM_APP + 5;
pub const NOTE_TRAY: usize = 1;
pub const NOTE_TASKS: usize = 2;
pub const NOTE_EXPLORER: usize = 3;
pub const NOTE_STATUS: usize = 4;
pub const NOTE_VOLUME: usize = 5;
pub const NOTE_AUDIODEV: usize = 6;
pub const NOTE_NOTIF: usize = 7;
pub const NOTE_ICON: usize = 8;
pub const NOTE_INFO: usize = 9;
pub const NOTE_PLUGIN: usize = 10;
pub const NOTE_PICKED: usize = 11;
pub const NOTE_MEDIA: usize = 12;
pub const NOTE_WALL: usize = 13;
pub const NOTE_ADMIN: usize = 14;
pub const NOTE_NET: usize = 15;
pub const NOTE_APPS: usize = 16;
pub const NOTE_CLIP: usize = 18;
pub const NOTE_MON: usize = 19;
pub const NOTE_BORN: usize = 20;
/// 在系统代管的标题栏按钮上按下了鼠标（见 fx.rs）
pub const NOTE_PRESS: usize = 28;
/// 窗口不经过我们就最小化了，替身已顶上；动画开始往图标里收（见 fx.rs）
pub const NOTE_SHRUNK: usize = 29;
pub const NOTE_PEEK: usize = 30;
/// 动画播到头，真窗口露出来了：可以盖缝了（见 seam.rs）
pub const NOTE_SEAM: usize = 65;
pub const NOTE_STORE: usize = 21;
pub const NOTE_PICS: usize = 22;
pub const NOTE_WIFI: usize = 24;
pub const NOTE_BIN: usize = 25;
pub const NOTE_NICS: usize = 26;
/// 角标的动画换了一帧
pub const NOTE_BADGE: usize = 27;
pub const NOTE_SLOT: usize = 31;
pub const NOTE_UPDATE: usize = 40;
/// 后台枚举好了窗口 / 查好了输入法
pub const NOTE_WINS: usize = 62;
pub const NOTE_IME: usize = 63;
pub const NOTE_CALENDAR: usize = 43;
pub const NOTE_PRIVACY: usize = 66;
/// 管理员助手启动好了，可以给它派活
pub const NOTE_HELPER: usize = 42;
/// 不抢焦点的面板开着时，点到了别处或按了 Esc
pub const NOTE_AWAY: usize = 60;
/// 插件文件变了，见 hot.rs
pub const NOTE_HOT: usize = 41;
/// 图标插件的图片解好了，见 iconset.rs
pub const NOTE_ICONSET: usize = 61;
/// 中转站里哪些文件已经不在了，查好了
pub const NOTE_SHELF: usize = 64;
pub const NOTE_DESKTOP_CLICK: usize = 67;
/// 后台 FFT 频谱线程产出了新的一帧（见 beat.rs）
pub const NOTE_AUDIO: usize = 79;
pub const NOTE_CHAT_PREVIEW: usize = 68;
pub const NOTE_USAGE: usize = 69;
pub const NOTE_MIXER: usize = 70;
pub const NOTE_FILE_SEARCH: usize = 71;
pub const NOTE_BLUETOOTH: usize = 72;
pub const NOTE_LOCK: usize=73;
pub const NOTE_UNLOCK: usize=74;
pub const NOTE_RESUME: usize=75;
pub const NOTE_SUSPEND: usize=76;
pub const NOTE_ATTACH: usize=77;
pub const NOTE_DETACH: usize=78;
pub const NOTE_CLIP_IMG: usize = 85;
pub const NOTE_CLIP_COPIED: usize = 86;
pub const NOTE_CLIP_COPY_FAIL: usize = 87;
pub const NOTE_CLIP_PREVIEW: usize = 88;
pub const NOTE_BAR_EDGE: usize = 89;
pub const NOTE_OPEN_READY: usize = 90;
pub const NOTE_NOTIFY_ICON: usize = 91;
pub const NOTE_FOLDER: usize = 92;
/// Alt+Tab 钩子唤醒消息（真实事件与会话 ID 存于 winkey 进程内队列，不信任消息参数）
pub const WM_ALTTAB: u32 = WM_APP + 20;
pub const WM_IME_FALLBACK: u32 = WM_APP + 21;
pub const WM_WINV: u32 = WM_APP + 22;
pub const GLASS_CLASS: PCWSTR = w!("DeskGlazeGlass");
pub const SURF_CLASS: PCWSTR = w!("DeskGlazeSurface");
pub const CTL_CLASS: PCWSTR = w!("DeskGlazeCtl");

#[derive(Debug)]
pub enum Ev {
    PrefsWindow(isize, u32),
    ImeFallback(isize),
    Move(isize, i32, i32),
    Leave(isize),
    Down(isize, u8, i32, i32),
    Up(isize, u8, i32, i32),
    Dbl(isize, i32, i32),
    Wheel(isize, i32),
    Key(isize, u16),
    Char(isize, u16),
    AltTabStep(isize, u64, bool),
    AltTabUp(u64),
    AltTabCancel(u64),
    WinVOpen(usize),
    WinVKey(usize),
    Blur(isize),
    Focus(isize),
    Cancel(isize),
    Drop(isize, Vec<String>, i32, i32),
    ShellDrop(isize, Vec<&'static str>, i32, i32),
    /// 从别处拖着东西经过 / 离开（或已放下），见 drop.rs
    Over(isize, i32, i32, bool),
    Out(isize),
    /// 开始菜单、搜索这类系统面板出现了
    Start,
    Timer(usize),
    Hotkey(usize),
    Shell(u32, isize),
    Note(usize),
    Open(usize),
    Toast(isize),
    /// 在别的窗口的标题栏按钮上按下了鼠标 / 开始拖动别的窗口
    Press(isize),
    Shrunk(isize),
    Peek(isize),
    Drag(isize),
    /// 新窗口已被藏住，等着做打开动画
    Born(isize),
    Dirty,
    /// 前台窗口动了。true：最大化、最小化、进出全屏，或换了前台
    Shape(bool),
    Display,
    DisplayOff(bool),
    Theme,
    /// 系统的文本大小可能变了
    Text,
    Wall,
    Power,
    FullScreen,
    TaskbarState,
}

thread_local! {
    static APP: RefCell<Option<app::App>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<Ev>> = const { RefCell::new(VecDeque::new()) };
    static MSGS: RefCell<(u32, u32)> = const { RefCell::new((0, 0)) };
}

/// 事件分发。处理途中又来的事件（COM / 窗口调用引起的重入）排队，由最外层依次处理。
fn emit(e: Ev) {
    QUEUE.with(|q| q.borrow_mut().push_back(e));
    APP.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else { return };
        let Some(a) = a.as_mut() else { return };
        while let Some(e) = QUEUE.with(|q| q.borrow_mut().pop_front()) { a.handle(e); }
    });
}

unsafe extern "system" fn surf_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let id = h.0 as isize;
    let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match m {
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            emit(Ev::Move(id, x, y));
        }
        // 开发版测试钩子：锁屏时用消息模拟鼠标，系统会立刻判定「已离开」，需要忽略
        WM_MOUSELEAVE if cfg!(debug_assertions) && std::env::var_os("DESKGLAZE_HOLD").is_some() => {}
        WM_IME_FALLBACK => emit(Ev::ImeFallback(id)),
        WM_MOUSELEAVE => emit(Ev::Leave(id)),
        WM_LBUTTONDOWN => emit(Ev::Down(id, 0, x, y)),
        WM_RBUTTONDOWN => emit(Ev::Down(id, 1, x, y)),
        WM_MBUTTONDOWN => emit(Ev::Down(id, 2, x, y)),
        WM_LBUTTONUP => emit(Ev::Up(id, 0, x, y)),
        WM_RBUTTONUP => emit(Ev::Up(id, 1, x, y)),
        WM_MBUTTONUP => emit(Ev::Up(id, 2, x, y)),
        WM_LBUTTONDBLCLK => emit(Ev::Dbl(id, x, y)),
        WM_MOUSEWHEEL => emit(Ev::Wheel(id, (wp.0 >> 16) as i16 as i32)),
        WM_KEYDOWN => { emit(Ev::Key(id, wp.0 as u16)); }
        WM_SYSKEYDOWN if id == switcher::HWND_NOW.load(std::sync::atomic::Ordering::SeqCst) => {
            if switcher::filter_key(wp.0 as u16) || matches!(VIRTUAL_KEY(wp.0 as u16), VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_ESCAPE | VK_RETURN | VK_DELETE | VK_TAB) {
                emit(Ev::Key(id, wp.0 as u16));
            } else {
                return DefWindowProcW(h, m, wp, lp);
            }
        }
        WM_SYSCHAR if id == switcher::HWND_NOW.load(std::sync::atomic::Ordering::SeqCst)
            && (wp.0 <= 127 && switcher::filter_key((wp.0 as u8).to_ascii_uppercase() as u16)) => {}
        WM_KEYUP | WM_SYSKEYUP if id == switcher::HWND_NOW.load(std::sync::atomic::Ordering::SeqCst) => {
            if matches!(VIRTUAL_KEY(wp.0 as u16), VK_MENU | VK_LMENU | VK_RMENU) && !winkey::alt_still_down() {
                emit(Ev::AltTabUp(0));
            }
            return DefWindowProcW(h, m, wp, lp);
        }
        WM_CLOSE if id == switcher::HWND_NOW.load(std::sync::atomic::Ordering::SeqCst) => {
            emit(Ev::AltTabCancel(0));
            return LRESULT(0);
        }
        // 只有设置内容窗口带 APPWINDOW。保留原生系统菜单、Alt+F4 和任务栏操作。
        WM_CLOSE | WM_SYSCOMMAND | WM_SIZE if GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_APPWINDOW.0 != 0 => {
            let cmd = match m {
                WM_CLOSE => SC_CLOSE,
                WM_SYSCOMMAND => wp.0 as u32 & 0xfff0,
                _ => {
                    // ShowWindow / Win+D / Alt+Tab 可能绕过 WM_SYSCOMMAND。
                    let iconic = wp.0 as u32 == SIZE_MINIMIZED;
                    let was = SetWindowLongPtrW(h, GWLP_USERDATA, iconic as isize) != 0;
                    if iconic == was { return DefWindowProcW(h, m, wp, lp); }
                    if iconic { SC_MINIMIZE } else { SC_RESTORE }
                }
            };
            if !matches!(cmd, SC_CLOSE | SC_MINIMIZE | SC_RESTORE) { return DefWindowProcW(h, m, wp, lp); }
            emit(Ev::PrefsWindow(id, cmd));
        }
        WM_CHAR => emit(Ev::Char(id, wp.0 as u16)),
        WM_ACTIVATE if wp.0 & 0xFFFF == 0 => { fx::sync_focus(); emit(Ev::Blur(id)); }
        // 激活时必须自己取得键盘焦点，否则按键不会送到这个窗口
        WM_ACTIVATE => { fx::sync_focus(); let _ = SetFocus(Some(h)); emit(Ev::Focus(id)); }
        WM_CAPTURECHANGED => emit(Ev::Cancel(id)),
        WM_NCHITTEST if popup::see_through(id, x, y) => return LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => {
            let na = GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_NOACTIVATE.0 != 0;
            return LRESULT(if na { MA_NOACTIVATE } else { MA_ACTIVATE } as isize);
        }
        WM_SETCURSOR => { settings::apply_cursor(id); return LRESULT(1); }
        WM_DROPFILES => {
            let d = HDROP(wp.0 as _);
            let mut p = POINT::default();
            let _ = DragQueryPoint(d, &mut p);
            let mut v = vec![];
            for i in 0..DragQueryFileW(d, u32::MAX, None) {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                let n = DragQueryFileW(d, i, Some(&mut b));
                v.push(String::from_utf16_lossy(&b[..n as usize]));
            }
            DragFinish(d);
            emit(Ev::Drop(id, v, p.x, p.y));
        }
        WM_DESTROY => { let _ = windows::Win32::System::Ole::RevokeDragDrop(h); }
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

unsafe extern "system" fn ctl_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (hook, created) = MSGS.with(|m| *m.borrow());
    match m {
        WM_TIMER => { emit(Ev::Timer(wp.0)); winkey::ui_heartbeat(); }
        WM_HOTKEY => emit(Ev::Hotkey(wp.0)),
        WM_NOTE if wp.0 == NOTE_BORN => emit(Ev::Born(lp.0)),
        WM_NOTE if wp.0 == NOTE_PRESS => emit(Ev::Press(lp.0)),
        WM_NOTE if wp.0 == NOTE_SHRUNK => emit(Ev::Shrunk(lp.0)),
        WM_NOTE if wp.0 == NOTE_PEEK => emit(Ev::Peek(lp.0)),
        WM_NOTE if wp.0 == NOTE_SEAM => seam::check(),
        WM_NOTE => emit(Ev::Note(wp.0)),
        WM_ALTTAB if wp.0 == 1 => {
            match winkey::receive_helper_switch() {
                Some(winkey::AltTabEv::Step { delta, sid, is_new, .. }) => emit(Ev::AltTabStep(delta, sid, is_new)),
                Some(winkey::AltTabEv::Up(sid)) => emit(Ev::AltTabUp(sid)),
                Some(winkey::AltTabEv::Cancel(sid)) => emit(Ev::AltTabCancel(sid)),
                None => {}
            }
        }
        WM_ALTTAB => {
            while let Some(ev) = winkey::pop_alttab_event() {
                match ev {
                    winkey::AltTabEv::Step { delta, sid, is_new, .. } => emit(Ev::AltTabStep(delta, sid, is_new)),
                    winkey::AltTabEv::Up(sid) => emit(Ev::AltTabUp(sid)),
                    winkey::AltTabEv::Cancel(sid) => emit(Ev::AltTabCancel(sid)),
                }
                winkey::finish_alttab_event();
            }
        }
        WM_WINV => match wp.0 {
            winkey::WINV_MSG_OPEN => emit(Ev::WinVOpen(lp.0 as usize)),
            winkey::WINV_MSG_KEY => emit(Ev::WinVKey(lp.0 as usize)),
            _ => {}
        },
        // 一次删很多文件会连着来，停下来再查
        WM_BIN => { SetTimer(Some(h), app::T_BIN, 200, None); }
        WM_OPEN => emit(Ev::Open(wp.0)),
        WM_APPBAR => {
            if wp.0 as u32 == ABN_FULLSCREENAPP { emit(Ev::FullScreen) }
            // Explorer 重排 AppBar 时可能只通知位置变化。延迟核对工作区，不在回调里重新登记。
            if matches!(wp.0 as u32, ABN_STATECHANGE | ABN_POSCHANGED) { emit(Ev::TaskbarState) }
        }
        WM_DISPLAYCHANGE => emit(Ev::Display),
        WM_CLIPBOARDUPDATE => emit(Ev::Note(NOTE_CLIP)),
        WM_SETTINGCHANGE => {
            if lp.0 != 0 && PCWSTR(lp.0 as _).to_string().is_ok_and(|s| s == "ImmersiveColorSet") { emit(Ev::Theme) }
            if wp.0 as u32 == SPI_SETDESKWALLPAPER.0 { emit(Ev::Wall) }
            if wp.0 as u32 == SPI_SETWORKAREA.0 && APP_CTL.get() == Some(&(h.0 as isize)) { emit(Ev::TaskbarState); }
            if view::follows() { emit(Ev::Text) }
        }
        WM_WTSSESSION_CHANGE => match wp.0 {
            7=>emit(Ev::Note(NOTE_LOCK)),8=>emit(Ev::Note(NOTE_UNLOCK)),_=>{}
        },
        WM_DEVICECHANGE if APP_CTL.get()==Some(&(h.0 as isize))=>match wp.0 {
            0x8000=>emit(Ev::Note(NOTE_ATTACH)),0x8004=>emit(Ev::Note(NOTE_DETACH)),_=>{}
        },
        WM_POWERBROADCAST if wp.0 == PBT_POWERSETTINGCHANGE as usize => {
            if APP_CTL.get() == Some(&(h.0 as isize)) {
                if let Some(off) = display_power::parse_off(lp) { emit(Ev::DisplayOff(off)); }
            }
            return LRESULT(1);
        }
        WM_POWERBROADCAST => {
            if APP_CTL.get()==Some(&(h.0 as isize)){
                match wp.0 {4=>emit(Ev::Note(NOTE_SUSPEND)),18=>emit(Ev::Note(NOTE_RESUME)),_=>{}}
            }
            emit(Ev::Power); return LRESULT(1);
        }
        // 不阻止关机；先还原任务栏设置（系统关机/注销时不把截图写盘）
        WM_QUERYENDSESSION => return LRESULT(1),
        WM_ENDSESSION => { if wp.0 != 0 { sys::mic_restore(); shutdown_clean(false); } }
        WM_CLOSE | WM_UPDATE_RESTART => {
            sys::mic_restore();
            // 释放占位会让 Explorer 再排一次图标。先记住主人最后摆好的位置。
            desk::before_exit(m == WM_UPDATE_RESTART);
            shutdown_clean(true);
            // 等 Explorer 按恢复后的可用区域排完，再放回图标；关机时来不及，留到下次启动
            if !cfg!(feature = "shot") { std::thread::sleep(std::time::Duration::from_millis(500)); }
            desk::restore();
            PostQuitMessage(0);
        }
        _ if m == hook && hook != 0 => emit(Ev::Shell(wp.0 as u32, lp.0)),
        _ if m == created && created != 0 => {}
        _ => return DefWindowProcW(h, m, wp, lp),
    }
    LRESULT(0)
}

fn shutdown_clean(keep_shots: bool) {
    fx::desktop_clicks(false);
    let a = APP.with(|a| a.try_borrow_mut().ok().and_then(|mut a| a.take()));
    if let Some(a) = &a { a.capture_desktop_icons(); }
    desk::restore_visibility(None);
    if !cfg!(feature = "shot") {
        if keep_shots { tasks::save_shots(); } else { tasks::set_shots_enabled(false); }
    }
    // 先放下界面（释放占位），再停托盘，最后恢复任务栏
    fade::stop();
    let unsaved = a.as_ref().filter(|a| a.cfg_unsaved).map(|a| a.cfg.clone());
    // 灵动岛等插件的线程局部缓存持有 Direct2D 位图，先于 App 的图形设备释放。
    raster::reset();
    drop(a);
    beat::stop_all();
    winkey::stop();
    fx::stop();
    tray::stop();
    notify::quit();
    taskbar::restore(false);
    if let Some(cfg) = unsaved { let _ = cfg.save(); }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, ev: u32, h: HWND, obj: i32, child: i32, _: u32, _: u32) {
    if obj != 0 || child != 0 || h.0.is_null() { return; }
    if ev == EVENT_OBJECT_UNCLOAKED && tasks::class_of(h) == "Windows.UI.Core.CoreWindow" {
        if matches!(tasks::title_of(h).as_str(), "新通知" | "New notification") { emit(Ev::Toast(h.0 as isize)); } else { emit(Ev::Start); }
        return;
    }
    emit(Ev::Dirty);
}

unsafe extern "system" fn on_window(_: HWINEVENTHOOK, ev: u32, h: HWND, _: i32, _: i32, _: u32, _: u32) {
    if h.0.is_null() { return; }
    let h = GetAncestor(h, GA_ROOT);
    match ev {
        EVENT_SYSTEM_CAPTURESTART if !fx::menuish(h) => { fx::loosen(h); if fx::on_buttons(h) { emit(Ev::Press(h.0 as isize)); } }
        EVENT_SYSTEM_MOVESIZESTART => emit(Ev::Drag(h.0 as isize)),
        _ => {}
    }
}
/// 窗口动画需要的系统事件；关掉对应开关就不监听
pub fn watch_windows(cfg: &config::Opts, active: bool) {
    let (genie, wobble) = (active && cfg.genie_enabled(), active && cfg.wobble);
    fx::configure(cfg);
    if taskbar::safe_graphics() { return; }
    thread_local! { static HOOKS: std::cell::Cell<[isize; 2]> = const { std::cell::Cell::new([0; 2]) }; }
    let mut v = HOOKS.get();
    for (h, (on, ev)) in v.iter_mut().zip([(genie, EVENT_SYSTEM_CAPTURESTART), (wobble, EVENT_SYSTEM_MOVESIZESTART)]) {
        unsafe {
            if on && *h == 0 { *h = SetWinEventHook(ev, ev, None, Some(on_window), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS).0 as isize; }
            if !on && *h != 0 { let _ = UnhookWinEvent(HWINEVENTHOOK(*h as _)); *h = 0; }
        }
    }
    HOOKS.set(v);
    if genie { if let Some(c) = APP_CTL.get() { fx::eye(HWND(*c as _)); } } else { fx::blind(); }
    if !genie && !wobble { fx::rest(); }
}
static APP_CTL: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

/// 向主线程投递一次异步白边遮缝补刷通知（不依赖神奇效果是否开启），返回是否投递成功
pub fn notify_seam() -> bool {
    let Some(&ctl) = APP_CTL.get() else { return false };
    unsafe { PostMessageW(Some(HWND(ctl as _)), WM_NOTE, WPARAM(NOTE_SEAM), LPARAM(0)).is_ok() }
}

pub(crate) fn find_ctl() -> Option<HWND> {
    unsafe { FindWindowW(CTL_CLASS, w!("main")).ok().filter(|h| !h.0.is_null()) }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(c) = args.first().and_then(|a| admin::entry(a)) { std::process::exit(c); }
    std::panic::set_hook(Box::new(|i| config::log(&format!("崩溃: {i}"))));
    match args.first().map(|s| s.as_str()) {
        Some("--plugin-host") => { jshost::main(); return; }
        Some("--plugin-render") => { live::render::serve(); return; }
        Some("--watchdog") => { if let Some(p) = args.get(1).and_then(|p| p.parse().ok()) { taskbar::watchdog(p, args.get(2).map(String::as_str)); } return; }
        Some("--apps" | "--app-icons") => {
            unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
            helper::child(args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(96).clamp(96, 256), args.get(1).is_some_and(|a| a == "1"), args[0] == "--apps");
            return;
        }
        // 升级期间旧进程可能仍请求预览助手，直接退出，避免启动第二个主界面。
        Some("--shots") => return,
        Some("--start-pins") => { unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); } startpins::child(); return; }
        Some("--after-update") => { lang::set(config::Config::pick_lang()); update::finish(&args[1..]); return; }
        // 换回更新前的插件，见 docs/distribution.md
        Some("--restore-plugin") => { lang::set(config::Config::pick_lang()); catalog::restore(args.get(1).map(String::as_str)); return; }
        Some("--admin-remove") => { admin::remove(); return; }
        Some("--admin-update") => { admin::update(); return; }
        Some("--pick") => {
            lang::set(config::Config::pick_lang());
            match args.get(1).map(String::as_str) {
                Some(k) if k.starts_with("backup-") => helper::pick_backup(k == "backup-save"),
                Some("task-manager") => helper::pick_file(Some(t!("set.manager.choose"))),
                Some("idle-player") => helper::pick_file(Some(t!("set.player.choose"))),
                Some("font") => helper::pick_font(args.get(2).map(String::as_str).unwrap_or("")),
                Some(k) => helper::pick_many(k),
                None => helper::pick_file(None),
            }
            return;
        }
        #[cfg(feature = "shot")]
        Some("--shot") => { if let Err(e) = unsafe { run() } { config::log(&format!("自检失败: {e}")); } return; }
        Some("--restore") => { install::restore(); return; }
        Some("--uninstall") => std::process::exit(install::uninstall()),
        Some("--quit") => { if let Some(h) = find_ctl() { unsafe { let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)); } } return; }
        Some("--open") => {
            let k = match args.get(1).map(|s| s.as_str()) { Some("control") => 1, Some("clock") => 2, Some("apps") => 3, Some("settings") => 4, Some("tray") => 5, Some("menu") => 6, Some("monitor") => 10, Some("dockmenu") => 7, Some("preview") => 8, Some("dump") => 99, Some(n) if n.parse::<usize>().is_ok_and(|n| n > 1000) => n.parse().unwrap(), _ => 0 };
            if let Some(h) = find_ctl() { unsafe { let _ = PostMessageW(Some(h), WM_OPEN, WPARAM(k), LPARAM(0)); } }
            return;
        }
        _ => {}
    }
    unsafe {
        let _m = CreateMutexW(None, true, w!("Local\\DeskGlaze"));
        if GetLastError() == ERROR_ALREADY_EXISTS { return; }
        // An isolated development preview must not migrate login entries or an installed copy.
        let preview = cfg!(debug_assertions) && args.first().is_some_and(|a| a == "--island-preview");
        if !preview {
            if !migrate::run() { return; }
            install::sync_version();
        }
        if args.first().is_some_and(|a| a == autostart::ARG) {
            autostart::wait_shell();
            // 登录时在创建图形设备前就开始守护，覆盖初始化期间的驱动异常。
            taskbar::spawn_watchdog();
        }
        if taskbar::safe_graphics() { config::log("登录启动遇到访问冲突，本次使用软件绘制，暂停窗口动画"); }
        config::log(&format!("启动 {}", feedback::versions()));
        if let Err(e) = run() {
            config::log(&format!("启动失败: {e}"));
            shutdown_clean(false);
        }
    }
}

/// 从不显示的窗口：收系统消息，或者登记屏幕边缘占位
pub fn ctl_window(name: PCWSTR) -> windows::core::Result<HWND> {
    let h = unsafe { CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, CTL_CLASS, name, WS_POPUP, 0, 0, 0, 0, None, None, Some(GetModuleHandleW(None)?.into()), None)? };
    fx::park(h);
    Ok(h)
}

/// 活跃帧给消息处理留一部分时间，避免持续输入饿死动画。其余消息保持原有顺序。
unsafe fn pump_frame(m: &mut MSG) -> bool {
    let start = std::time::Instant::now();
    let budget = glide::first_dt() * 0.4;
    while PeekMessageW(m, None, 0, 0, PM_REMOVE).as_bool() {
        if m.message == WM_QUIT { return false; }
        let _ = TranslateMessage(m);
        DispatchMessageW(m);
        if start.elapsed().as_secs_f32() >= budget { break; }
    }
    true
}

/// 毛玻璃窗口：只用来垫底，不处理任何消息
pub(crate) unsafe extern "system" fn plain_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }

unsafe fn run() -> windows::core::Result<()> {
    // 接收拖放要用 OLE，单有 COM 不够
    windows::Win32::System::Ole::OleInitialize(None)?;
    // 上次若异常退出，先还原，再取得真实的任务栏状态
    taskbar::restore(false);
    desk::restore_visibility(None);
    fx::rescue();
    let hi: HINSTANCE = GetModuleHandleW(None)?.into();
    let icon = LoadIconW(Some(hi), PCWSTR(1 as _)).unwrap_or_default();
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(ctl_proc), hInstance: hi, lpszClassName: CTL_CLASS, ..Default::default() });
    RegisterClassW(&WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(surf_proc), hInstance: hi, hIcon: icon, lpszClassName: SURF_CLASS, ..Default::default() });
    RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain_proc), hInstance: hi, lpszClassName: GLASS_CLASS, ..Default::default() });
    let ctl = ctl_window(w!("main"))?;
    let (top, bot) = (ctl_window(w!("top"))?, ctl_window(w!("bottom"))?);
    MSGS.with(|m| *m.borrow_mut() = (RegisterWindowMessageW(w!("SHELLHOOK")), RegisterWindowMessageW(w!("TaskbarCreated"))));

    let _ = APP_CTL.set(ctl.0 as isize);
    let a = app::App::new(ctl, top, bot)?;
    APP.with(|c| *c.borrow_mut() = Some(a));
    let _ = RegisterShellHookWindow(ctl);
    SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
    shape::start();
    emit(Ev::Dirty);
    #[cfg(feature = "shot")]
    { shot::run(); shutdown_clean(false); return Ok(()); }

    #[allow(unreachable_code)]
    let mut m = MSG::default();
    let _display_watch = display_power::watch(ctl);
    loop {
        let busy = APP.with(|a| a.borrow().as_ref().is_some_and(|a| a.animating()));
        if busy {
            if !pump_frame(&mut m) { return Ok(()); }
            // 这一轮消息里可能刚收到关屏通知。
            if display_power::off() { continue; }
            APP.with(|a| if let Some(a) = a.borrow_mut().as_mut() { a.tick() });
            vsync();
            // 只剩音柱时跳过中间的显示帧；有消息来就立即去处理
            while APP.with(|a| a.borrow().as_ref().is_some_and(|a| a.beat_rests())) && GetQueueStatus(QS_ALLINPUT) == 0 { vsync(); }
        } else {
            if !GetMessageW(&mut m, None, 0, 0).as_bool() { return Ok(()); }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}
