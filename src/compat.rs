//! 对有自己渲染循环或会隐藏捕获内容的窗口，保留系统原生显示和过渡。
use crate::{taskbar, tasks};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL, THREAD_PRIORITY_NORMAL};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongW, GWL_STYLE, WS_CHILD, WS_MINIMIZEBOX, WS_THICKFRAME}};

pub static GAME_MODE: AtomicBool = AtomicBool::new(true);

fn file(path: &str) -> &str { path.rsplit(['\\', '/']).next().unwrap_or("") }

// 远程工具通常已经在接收端合成光标。不能隐藏本机光标或改系统的鼠标设置。
fn remote_tool(path: &str) -> bool {
    let exe = file(path);
    ["ToDesk.exe", "SunloginClient.exe", "AnyDesk.exe", "RustDesk.exe", "TeamViewer.exe",
     "TeamViewerQS.exe", "mstsc.exe", "msrdc.exe", "QuickAssist.exe", "ParsecD.exe"]
        .iter().any(|name| exe.eq_ignore_ascii_case(name))
}

static REMOTE: AtomicBool = AtomicBool::new(false);

pub fn sync_remote(mode: u8, wins: &[tasks::Win]) -> bool {
    let active = remote_capture_paused(mode, wins);
    REMOTE.store(active, Ordering::Relaxed);
    active
}

pub fn preserve_hidden_cursor() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{CURSORINFO, CURSOR_SHOWING, GetCursorInfo};
    if !REMOTE.load(Ordering::Relaxed) { return false; }
    let mut info = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    unsafe { GetCursorInfo(&mut info).is_ok() && info.flags.0 & CURSOR_SHOWING.0 == 0 }
}

fn remote_capture_paused(mode: u8, wins: &[tasks::Win]) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTECONTROL, SM_REMOTESESSION};
    match mode {
        1 => true,
        2 => false,
        _ => {
            let remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 || GetSystemMetrics(SM_REMOTECONTROL) != 0 };
            remote || wins.iter().any(|w| !w.away && remote_tool(&w.exe))
        }
    }
}

fn game(exe: &str, class: &str, title: &str) -> bool {
    let name = file(exe);
    // 窗口化游戏没有全屏几何特征。只认运行时窗口，排除编辑器和通用的 SDL 工具。
    match class {
        "UnityWndClass" => return !name.eq_ignore_ascii_case("Unity.exe"),
        "UnrealWindow" => return !name.to_ascii_lowercase().contains("editor"),
        "Valve001" => return true,
        "SDL_app" | "SDL3_app" => return exe.to_ascii_lowercase().contains(r"\steamapps\common\"),
        _ => {}
    }
    if name.eq_ignore_ascii_case("Minecraft.Windows.exe") { return true; }
    let java = name.eq_ignore_ascii_case("javaw.exe") || name.eq_ignore_ascii_case("java.exe");
    let renderer = class.starts_with("GLFW") || class.eq_ignore_ascii_case("LWJGL");
    renderer && (java || title.starts_with("Minecraft"))
}

pub fn wechat(exe: &str) -> bool {
    let name = file(exe);
    name.eq_ignore_ascii_case("WeChat.exe") || name.eq_ignore_ascii_case("Weixin.exe")
}

/// 微信主窗口允许神奇效果，保留对小程序浮层、菜单等辅助窗口的兼容处理。
fn wechat_auxiliary(exe: &str, style: impl FnOnce() -> u32) -> bool {
    if !wechat(exe) { return false; }
    let main = WS_MINIMIZEBOX.0 | WS_THICKFRAME.0;
    style() & (main | WS_CHILD.0) != main
}

fn game_window(h: HWND, exe: &str) -> bool {
    let class = tasks::class_of(h);
    game(exe, &class, "") || ((class.starts_with("GLFW") || class.eq_ignore_ascii_case("LWJGL"))
        && game(exe, &class, &tasks::title_of(h)))
}

// 系统的“打开方式”选择器在失焦时会自行关闭，不对它做开窗遮罩或过渡。
fn app_picker(exe: &str) -> bool {
    file(exe).eq_ignore_ascii_case("OpenWith.exe")
}

/// 也检查还没进任务列表的窗口，例如正在创建、刚从托盘恢复的微信。
pub fn native(h: HWND) -> bool {
    let mut affinity = 0;
    if unsafe { GetWindowDisplayAffinity(h, &mut affinity) }.is_ok() && affinity != 0 { return true; }
    let exe = tasks::exe_of(taskbar::pid_of(h)).unwrap_or_default();
    app_picker(&exe) || wechat_auxiliary(&exe, || unsafe { GetWindowLongW(h, GWL_STYLE) } as u32)
        || GAME_MODE.load(Ordering::Relaxed) && game_window(h, &exe)
}

#[derive(Default)]
pub struct Foreground {
    last: (isize, u32, bool),
    pub active: bool,
    full: bool,
    pub game_first: bool,
    desktop: bool,
    boosted: bool,
}

impl Foreground {
    // 仅改变处理 Dock、顶栏、灵动岛的消息线程。后台动画和插件消息不能触发提级。
    fn wants_boost(&self, input: bool) -> bool {
        !self.game_first && (self.desktop || input)
    }

    /// 返回 true 时需要安排一次计时器，结束这次短暂的交互提级。
    pub fn ui_priority(&mut self, input: bool) -> bool {
        let boost = self.wants_boost(input);
        if self.boosted == boost { return false; }
        let priority = if boost { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL };
        if unsafe { SetThreadPriority(GetCurrentThread(), priority) }.is_err() { return false; }
        self.boosted = boost;
        boost && !self.desktop
    }

    fn sync_priority(&mut self, changed: bool, any_full: bool) {
        self.game_first = self.active || any_full;
        if changed || self.game_first || self.desktop { self.ui_priority(false); }
    }

    pub fn update(&mut self, enabled: bool, any_full: bool, fullscreen: impl FnOnce(isize) -> bool) -> bool {
        GAME_MODE.store(enabled, Ordering::Relaxed);
        let h = unsafe { GetForegroundWindow() };
        let id = h.0 as isize;
        let pid = taskbar::pid_of(h);
        let next = (id, pid, enabled);
        let was = self.active;
        let changed = self.last != next;
        if changed {
            self.last = next;
            self.desktop = id != 0 && (pid == std::process::id() || crate::view::desktop_class(&tasks::class_of(h)));
            self.active = enabled && id != 0 && !self.desktop
                && game_window(h, &tasks::exe_of(pid).unwrap_or_default());
        }
        self.sync_priority(changed, any_full);
        let full = self.active && fullscreen(id);
        if self.active && (changed || self.full != full) {
            crate::config::log(if full { "游戏兼容：前台全屏，暂停窗口动画和预览采集" }
                else { "游戏兼容：前台窗口模式，暂停窗口动画和预览采集" });
        } else if was && !self.active {
            crate::config::log("游戏兼容：退出前台游戏模式，恢复常规策略");
        }
        self.full = full;
        was != self.active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_tools_match_executable_names_and_allow_manual_override() {
        assert!(remote_tool(r"C:\Apps\TODESK.EXE"));
        assert!(remote_tool("SunloginClient.exe"));
        assert!(!remote_tool("NotAnyDesk.exe"));
        assert!(!remote_tool(r"C:\RustDesk.exe\editor.exe"));
        assert!(remote_capture_paused(1, &[]));
        assert!(!remote_capture_paused(2, &[]));
    }

    #[test]
    fn ui_yields_to_windowed_games_and_fullscreen_on_another_display() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetPriorityClass, GetThreadPriority};
        std::thread::spawn(|| {
            let class = || unsafe { GetPriorityClass(GetCurrentProcess()) };
            let priority = || unsafe { GetThreadPriority(GetCurrentThread()) };
            let original = class();
            let mut fg = Foreground { desktop: true, ..Default::default() };
            fg.sync_priority(true, false);
            assert_eq!(priority(), THREAD_PRIORITY_ABOVE_NORMAL.0);
            assert!(!fg.ui_priority(true));
            // 副屏进入全屏，主屏仍是桌面。禁止提级，退出后自动恢复。
            fg.sync_priority(false, true);
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL.0);
            assert!(!fg.ui_priority(true));
            fg.sync_priority(false, false);
            assert_eq!(priority(), THREAD_PRIORITY_ABOVE_NORMAL.0);
            fg.desktop = false;
            fg.sync_priority(true, false);
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL.0);
            assert!(fg.ui_priority(true));
            assert!(!fg.ui_priority(true));
            assert_eq!(priority(), THREAD_PRIORITY_ABOVE_NORMAL.0);
            fg.ui_priority(false);
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL.0);
            assert!(fg.ui_priority(true));
            fg.active = true;
            fg.sync_priority(true, false);
            assert!(!fg.ui_priority(true));
            assert_eq!(priority(), THREAD_PRIORITY_NORMAL.0);
            assert_eq!(class(), original);
        }).join().unwrap();
    }

    #[test]
    fn windowed_game_classes_exclude_editors_and_generic_sdl() {
        assert!(game("game.exe", "UnityWndClass", ""));
        assert!(game("game.exe", "UnrealWindow", ""));
        assert!(game("game.exe", "Valve001", ""));
        assert!(game(r"D:\Steam\SteamApps\common\Arcade\game.exe", "SDL_app", ""));
        assert!(!game("Unity.exe", "UnityWndClass", ""));
        assert!(!game("UnrealEditor.exe", "UnrealWindow", ""));
        assert!(!game("player.exe", "SDL_app", ""));
    }

    #[test]
    fn game_windows_do_not_include_java_tools_or_launchers() {
        assert!(game(r"C:\bin\JAVAW.exe", "GLFW30", "modpack"));
        assert!(game("java.exe", "LWJGL", ""));
        assert!(game("", "GLFW30", "Minecraft 1.21"));
        assert!(game("Minecraft.Windows.exe", "Windows.UI.Core.CoreWindow", ""));
        assert!(!game("javaw.exe", "SunAwtFrame", "Minecraft Launcher"));
        assert!(!game("editor.exe", "GLFW30", "Editor"));
        assert!(!game("chrome.exe", "Chrome_WidgetWin_1", "Minecraft"));
    }

    #[test]
    fn windows_app_picker_keeps_native_transitions() {
        assert!(app_picker(r"C:\Windows\System32\OpenWith.exe"));
        assert!(app_picker("OPENWITH.EXE"));
        assert!(!app_picker("MyOpenWith.exe"));
        assert!(!app_picker("SystemSettings.exe"));
    }

    #[test]
    fn wechat_main_window_can_animate_even_while_minimized() {
        for exe in [r"C:\Tencent\Weixin.exe", "WECHAT.EXE"] {
            assert!(!wechat_auxiliary(exe, || 0xB6C70000)); // 已最小化的 Qt 主窗口
            assert!(!wechat_auxiliary(exe, || WS_MINIMIZEBOX.0 | WS_THICKFRAME.0));
            assert!(wechat_auxiliary(exe, || WS_THICKFRAME.0));
            assert!(wechat_auxiliary(exe, || WS_MINIMIZEBOX.0 | WS_THICKFRAME.0 | WS_CHILD.0));
        }
        assert!(!wechat_auxiliary("MyWeChat.exe", || 0));
        assert!(!wechat_auxiliary(r"C:\WeChat.exe\Other.exe", || 0));
    }
}
