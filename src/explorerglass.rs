//! Windows 资源管理器（CabinetWClass）原生毛玻璃样式集成：零注入、可实时调节不透明度、关闭或退出时自动无损还原。
use std::collections::HashSet;
use std::sync::Mutex;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMSBT_AUTO, DWMSBT_TRANSIENTWINDOW, DWMWA_BORDER_COLOR,
    DWMWA_COLOR_DEFAULT, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowLongPtrW, IsWindow, IsWindowVisible,
    SetLayeredWindowAttributes, SetWindowLongPtrW, GWL_EXSTYLE, LWA_ALPHA, WS_EX_LAYERED,
};
use windows::core::BOOL;

/// (已处理的 HWND 集合, 上次是否开启, 上次 alpha 字节, 上次是否深色, 上次边框 COLORREF)
static STATE: Mutex<(Option<HashSet<isize>>, bool, u8, bool, u32)> =
    Mutex::new((None, false, 255, false, 0));

const CABINET_W: [u16; 13] = [
    b'C' as u16, b'a' as u16, b'b' as u16, b'i' as u16, b'n' as u16, b'e' as u16,
    b't' as u16, b'W' as u16, b'C' as u16, b'l' as u16, b'a' as u16, b's' as u16, b's' as u16,
];

unsafe extern "system" fn collect_explorer(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let mut buf = [0u16; 32];
    let len = GetClassNameW(hwnd, &mut buf);
    if len == 13 && buf[..13] == CABINET_W {
        let out = &mut *(lparam.0 as *mut Vec<HWND>);
        out.push(hwnd);
    }
    true.into()
}

fn rgb_to_colorref(rgb: u32) -> u32 {
    ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF)
}

unsafe fn apply_one(hwnd: HWND, alpha_byte: u8, border_cref: u32) {
    let backdrop = DWMSBT_TRANSIENTWINDOW.0 as i32;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const _ as _,
        size_of::<i32>() as u32,
    );
    let corner = DWMWCP_ROUND.0 as i32;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_WINDOW_CORNER_PREFERENCE,
        &corner as *const _ as _,
        size_of::<i32>() as u32,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &border_cref as *const _ as _,
        size_of::<u32>() as u32,
    );
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let layered = WS_EX_LAYERED.0 as isize;
    if alpha_byte < 254 {
        if (ex & layered) == 0 {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | layered);
        }
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha_byte, LWA_ALPHA);
    } else if (ex & layered) != 0 {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !layered);
    }
}

unsafe fn restore_one(hwnd: HWND) {
    if !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    let backdrop = DWMSBT_AUTO.0 as i32;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_SYSTEMBACKDROP_TYPE,
        &backdrop as *const _ as _,
        size_of::<i32>() as u32,
    );
    let def_border = DWMWA_COLOR_DEFAULT;
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_BORDER_COLOR,
        &def_border as *const _ as _,
        size_of::<u32>() as u32,
    );
    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let layered = WS_EX_LAYERED.0 as isize;
    if (ex & layered) != 0 {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !layered);
    }
}

pub fn sync(on: bool, alpha: f32, dark: bool, border_rgb: u32) {
    if !on {
        restore_all();
        return;
    }
    let alpha_byte = (alpha.clamp(0.55, 1.0) * 255.0).round() as u8;
    let border_cref = rgb_to_colorref(border_rgb);
    let mut list: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumWindows(
            Some(collect_explorer),
            LPARAM(&mut list as *mut Vec<HWND> as isize),
        );
    }
    let mut st = STATE.lock().unwrap();
    let changed = !st.1 || st.2 != alpha_byte || st.3 != dark || st.4 != border_cref;
    (st.1, st.2, st.3, st.4) = (true, alpha_byte, dark, border_cref);
    let set = st.0.get_or_insert_with(HashSet::new);
    for hwnd in list {
        let is_new = set.insert(hwnd.0 as isize);
        if is_new || changed {
            unsafe {
                apply_one(hwnd, alpha_byte, border_cref);
            }
        }
    }
    set.retain(|&h| unsafe { IsWindow(Some(HWND(h as _))).as_bool() });
}

pub fn restore_all() {
    let touched: Vec<isize> = {
        let mut st = STATE.lock().unwrap();
        st.1 = false;
        st.0.as_mut().map(|s| s.drain().collect()).unwrap_or_default()
    };
    for h in touched {
        unsafe {
            restore_one(HWND(h as _));
        }
    }
}
