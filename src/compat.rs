//! 对有自己渲染循环或会隐藏捕获内容的窗口，保留系统原生显示和过渡。
use crate::{taskbar, tasks};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongW, GWL_STYLE, WS_CHILD, WS_MINIMIZEBOX, WS_THICKFRAME}};

pub static GAME_MODE: AtomicBool = AtomicBool::new(true);

fn file(path: &str) -> &str { path.rsplit(['\\', '/']).next().unwrap_or("") }

fn game(exe: &str, class: &str, title: &str) -> bool {
    let name = file(exe);
    if name.eq_ignore_ascii_case("Minecraft.Windows.exe") { return true; }
    let java = name.eq_ignore_ascii_case("javaw.exe") || name.eq_ignore_ascii_case("java.exe");
    let renderer = class.starts_with("GLFW") || class.eq_ignore_ascii_case("LWJGL");
    renderer && (java || title.starts_with("Minecraft"))
}

/// 微信主窗口允许神奇效果，保留对小程序浮层、菜单等辅助窗口的兼容处理。
fn wechat_auxiliary(exe: &str, style: impl FnOnce() -> u32) -> bool {
    let name = file(exe);
    if !name.eq_ignore_ascii_case("WeChat.exe") && !name.eq_ignore_ascii_case("Weixin.exe") { return false; }
    let main = WS_MINIMIZEBOX.0 | WS_THICKFRAME.0;
    style() & (main | WS_CHILD.0) != main
}

fn game_window(h: HWND, exe: &str) -> bool {
    let class = tasks::class_of(h);
    game(exe, &class, "") || ((class.starts_with("GLFW") || class.eq_ignore_ascii_case("LWJGL"))
        && game(exe, &class, &tasks::title_of(h)))
}

/// 也检查还没进任务列表的窗口，例如正在创建、刚从托盘恢复的微信。
pub fn native(h: HWND) -> bool {
    let mut affinity = 0;
    if unsafe { GetWindowDisplayAffinity(h, &mut affinity) }.is_ok() && affinity != 0 { return true; }
    let exe = tasks::exe_of(taskbar::pid_of(h)).unwrap_or_default();
    wechat_auxiliary(&exe, || unsafe { GetWindowLongW(h, GWL_STYLE) } as u32)
        || GAME_MODE.load(Ordering::Relaxed) && game_window(h, &exe)
}

#[derive(Default)]
pub struct Foreground {
    last: (isize, u32),
    pub active: bool,
    full: bool,
}

impl Foreground {
    pub fn update(&mut self, enabled: bool, fullscreen: impl FnOnce(isize) -> bool) -> bool {
        GAME_MODE.store(enabled, Ordering::Relaxed);
        let h = unsafe { GetForegroundWindow() };
        let id = h.0 as isize;
        let pid = taskbar::pid_of(h);
        let next = if enabled { (id, pid) } else { (0, 0) };
        let was = self.active;
        let changed = self.last != next;
        if changed {
            self.last = next;
            self.active = enabled && id != 0 && pid != std::process::id()
                && game_window(h, &tasks::exe_of(pid).unwrap_or_default());
        }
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
