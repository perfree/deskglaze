//! 常用文本 / API Key 本机加密存档（使用 Windows DPAPI 绑定当前用户，绝不以明文落盘）：
//! - 存储位置：<data>/vault.dat
//! - 展示时自动对疑似密钥的值做掩码预览，单击直接复制真实完整值
//! - 原生 Win32 弹窗支持中文输入法添加/编辑，保存后通过 NOTE_VAULT 通知 UI 线程
use crate::config;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateFontW, DeleteObject, HFONT};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub value: String,
}

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Vec<Entry>> = Mutex::new(Vec::new());

fn vault_path() -> PathBuf {
    config::dir().join("vault.dat")
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unesc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('\\') => out.push('\\'),
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(x) => {
                    out.push('\\');
                    out.push(x);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn dpapi_protect(plain: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut inp = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: plain.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptProtectData(
            &mut inp,
            w!("DeskGlazeVault"),
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(data)
    }
}

fn dpapi_unprotect(enc: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut inp = CRYPT_INTEGER_BLOB {
            cbData: enc.len() as u32,
            pbData: enc.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        CryptUnprotectData(
            &mut inp,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
        .ok()?;
        let data = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(out.pbData as _)));
        Some(data)
    }
}

pub fn load() -> Vec<Entry> {
    let Ok(enc) = std::fs::read(vault_path()) else {
        return vec![];
    };
    if enc.is_empty() {
        return vec![];
    }
    let Some(plain) = dpapi_unprotect(&enc) else {
        return vec![];
    };
    let Ok(text) = String::from_utf8(plain) else {
        return vec![];
    };
    let mut out = Vec::new();
    for line in text.lines() {
        if let Some((n, v)) = line.split_once('\t') {
            let name = unesc(n);
            let value = unesc(v);
            if !value.is_empty() {
                out.push(Entry { name, value });
            }
        }
    }
    out
}

pub fn save(entries: &[Entry]) {
    let dir = config::dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut text = String::new();
    for e in entries {
        text.push_str(&esc(&e.name));
        text.push('\t');
        text.push_str(&esc(&e.value));
        text.push('\n');
    }
    let Some(enc) = dpapi_protect(text.as_bytes()) else {
        return;
    };
    let path = vault_path();
    let tmp = path.with_extension("dat.tmp");
    if std::fs::write(&tmp, &enc).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn take_pending() -> Vec<Entry> {
    std::mem::take(&mut *PENDING.lock().unwrap())
}

/// 掩码预览：对疑似 API Key / Token 的值隐藏中间字符，避免屏幕直出明文密钥
pub fn mask_preview(v: &str) -> String {
    let collapsed = v.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = v.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    let has_ws = trimmed.chars().any(char::is_whitespace);
    let key_prefix = [
        "sk-", "pk-", "ghp_", "gho_", "AIza", "Bearer ", "xox", "hf_", "AKIA", "eyJ",
    ]
    .iter()
    .any(|p| trimmed.starts_with(p));
    if (!has_ws && chars.len() >= 14) || (key_prefix && chars.len() >= 12) {
        let head: String = chars.iter().take(6).collect();
        let tail: String = chars.iter().skip(chars.len() - 4).collect();
        return format!("{head}••••{tail}");
    }
    let cchars: Vec<char> = collapsed.chars().collect();
    if cchars.len() > 34 {
        let head: String = cchars.iter().take(34).collect();
        format!("{head}…")
    } else {
        collapsed
    }
}

/// 弹出原生 Win32 模态对话框新增常用 / API 存档（支持中文 IME）
pub fn open_add_dialog(ctl: HWND, init_name: Option<String>, init_value: Option<String>) {
    if DIALOG_OPEN.swap(true, Relaxed) {
        return;
    }
    let ui = ctl.0 as isize;
    let init_name = init_name.unwrap_or_default();
    let init_value = init_value.unwrap_or_default();
    let _ = std::thread::Builder::new().name("vault-add".into()).spawn(move || unsafe {
        struct Ctx {
            ui: isize,
            name_edit: HWND,
            val_edit: HWND,
            font: HFONT,
            done: bool,
        }
        unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Ctx;
            match msg {
                WM_COMMAND => {
                    if !ptr.is_null() {
                        let ctx = &mut *ptr;
                        match wp.0 & 0xFFFF {
                            1 => {
                                let nlen = GetWindowTextLengthW(ctx.name_edit) as usize;
                                let mut nbuf = vec![0u16; nlen + 1];
                                let nn = GetWindowTextW(ctx.name_edit, &mut nbuf) as usize;
                                let raw_name = String::from_utf16_lossy(&nbuf[..nn]).trim().to_string();

                                let vlen = GetWindowTextLengthW(ctx.val_edit) as usize;
                                let mut vbuf = vec![0u16; vlen + 1];
                                let vn = GetWindowTextW(ctx.val_edit, &mut vbuf) as usize;
                                let raw_val = String::from_utf16_lossy(&vbuf[..vn]).trim().to_string();

                                if !raw_val.is_empty() {
                                    let name = if raw_name.is_empty() {
                                        let one: String = raw_val
                                            .split_whitespace()
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                            .chars()
                                            .take(12)
                                            .collect();
                                        one
                                    } else {
                                        raw_name
                                    };
                                    PENDING.lock().unwrap().push(Entry { name, value: raw_val });
                                    let _ = PostMessageW(
                                        Some(HWND(ctx.ui as _)),
                                        crate::WM_NOTE,
                                        WPARAM(crate::NOTE_VAULT),
                                        LPARAM(0),
                                    );
                                }
                                ctx.done = true;
                                let _ = DestroyWindow(hwnd);
                                return LRESULT(0);
                            }
                            2 => {
                                ctx.done = true;
                                let _ = DestroyWindow(hwnd);
                                return LRESULT(0);
                            }
                            _ => {}
                        }
                    }
                }
                WM_CLOSE => {
                    if !ptr.is_null() {
                        (*ptr).done = true;
                    }
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }

        let hi: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let cls = w!("DeskGlazeVaultAddDlg");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hi,
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as _,
            ),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (dw, dh) = (440, 260);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST,
            cls,
            w!("添加常用 / API 存档"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            (sw - dw) / 2,
            (sh - dh) / 2,
            dw,
            dh,
            None,
            None,
            Some(hi),
            None,
        ) else {
            DIALOG_OPEN.store(false, Relaxed);
            return;
        };

        let font = CreateFontW(
            -15,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Microsoft YaHei UI"),
        );

        let lbl1 = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("名称（如 OpenAI Key / 常用地址）"),
            WS_CHILD | WS_VISIBLE,
            16,
            14,
            dw - 48,
            20,
            Some(hwnd),
            None,
            Some(hi),
            None,
        )
        .unwrap_or_default();

        let name_edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            &HSTRING::from(init_name),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            16,
            36,
            dw - 48,
            28,
            Some(hwnd),
            Some(HMENU(101 as _)),
            Some(hi),
            None,
        )
        .unwrap_or_default();

        let lbl2 = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!("内容 / API Key（单击即复制，本机 Windows DPAPI 加密保存）"),
            WS_CHILD | WS_VISIBLE,
            16,
            74,
            dw - 48,
            20,
            Some(hwnd),
            None,
            Some(hi),
            None,
        )
        .unwrap_or_default();

        let val_edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            &HSTRING::from(init_value.clone()),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            16,
            96,
            dw - 48,
            78,
            Some(hwnd),
            Some(HMENU(102 as _)),
            Some(hi),
            None,
        )
        .unwrap_or_default();

        let ok_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("保存"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            dw - 198,
            184,
            80,
            30,
            Some(hwnd),
            Some(HMENU(1 as _)),
            Some(hi),
            None,
        )
        .unwrap_or_default();

        let cancel_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("取消"),
            WS_CHILD | WS_VISIBLE,
            dw - 110,
            184,
            80,
            30,
            Some(hwnd),
            Some(HMENU(2 as _)),
            Some(hi),
            None,
        )
        .unwrap_or_default();

        for ctl_h in [lbl1, name_edit, lbl2, val_edit, ok_btn, cancel_btn] {
            if !ctl_h.is_invalid() && !font.is_invalid() {
                let _ = SendMessageW(ctl_h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
        }

        let mut ctx = Ctx { ui, name_edit, val_edit, font, done: false };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut ctx as *mut Ctx as isize);
        let _ = SetForegroundWindow(hwnd);
        let focus_target = if init_value.is_empty() { val_edit } else { name_edit };
        let _ = SetFocus(Some(focus_target));

        let mut msg = MSG::default();
        while !ctx.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u16;
                if vk == 27 {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(2), LPARAM(0));
                    continue;
                }
                if vk == 13 && GetKeyState(VK_CONTROL.0 as i32) < 0 {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(1), LPARAM(0));
                    continue;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !ctx.font.is_invalid() {
            let _ = DeleteObject(ctx.font.into());
        }
        DIALOG_OPEN.store(false, Relaxed);
    });
}
