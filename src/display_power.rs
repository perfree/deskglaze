//! 交互会话的屏幕电源状态。主线程收到通知后更新，窗口动画线程也要能拒绝迟到的预热。
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::Owned;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM};
use windows::Win32::System::Power::{RegisterPowerSettingNotification, HPOWERNOTIFY, POWERBROADCAST_SETTING};
use windows::Win32::System::SystemServices::GUID_SESSION_DISPLAY_STATUS;
use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE;

static OFF: AtomicBool = AtomicBool::new(false);

pub fn off() -> bool { OFF.load(Ordering::Relaxed) }

pub fn set_off(off: bool) -> bool { OFF.swap(off, Ordering::Relaxed) != off }

pub fn watch(ctl: HWND) -> Option<Owned<HPOWERNOTIFY>> {
    unsafe {
        match RegisterPowerSettingNotification(HANDLE(ctl.0), &GUID_SESSION_DISPLAY_STATUS, DEVICE_NOTIFY_WINDOW_HANDLE) {
            Ok(h) => Some(Owned::new(h)),
            Err(e) => { crate::config::log(&format!("无法监听显示器电源状态: {e}")); None }
        }
    }
}

/// 只在 PBT_POWERSETTINGCHANGE 回调内读取系统提供的变长数据，排队时只传布尔值。
pub unsafe fn parse_off(lp: LPARAM) -> Option<bool> {
    let p = lp.0 as *const POWERBROADCAST_SETTING;
    if p.is_null() || (*p).PowerSetting != GUID_SESSION_DISPLAY_STATUS || (*p).DataLength != size_of::<u32>() as u32 {
        return None;
    }
    match (&raw const (*p).Data).cast::<u32>().read_unaligned() {
        0 => Some(true),
        1 | 2 => Some(false), // 调暗时屏幕仍然可见
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[repr(C)]
    struct Setting { guid: windows::core::GUID, len: u32, value: u32 }

    #[test]
    fn only_session_display_off_stops_rendering() {
        let parse = |guid, len, value| {
            let data = Setting { guid, len, value };
            unsafe { parse_off(LPARAM(&raw const data as isize)) }
        };
        let id = GUID_SESSION_DISPLAY_STATUS;
        assert_eq!(parse(id, 4, 0), Some(true));
        assert_eq!(parse(id, 4, 1), Some(false));
        assert_eq!(parse(id, 4, 2), Some(false));
        assert_eq!(parse(id, 4, 256), None);
        assert_eq!(parse(id, 1, 0), None);
        assert_eq!(parse(Default::default(), 4, 0), None);
        assert_eq!(unsafe { parse_off(LPARAM(0)) }, None);
    }
}
