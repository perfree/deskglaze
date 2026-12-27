//! 桌面文件夹传送框（与桌面分组卡片 `shelf.rs` 视觉 100% 统一的液态玻璃框）+ 快捷新建浮条：
//! - 可以把任意盘符/根目录链接到桌面，直接形成一个实时浏览的桌面文件夹框
//! - 支持框内点进子文件夹、左上角 ← 返回上一级（限定在根目录内）、双击文件直接打开
//! - 支持把文件/文件夹直接拖进框内（跨盘自动移动，按住 Ctrl 为复制），可撤销
//! - 支持滚轮滚动列表、标题栏滚轮/按钮实时调透明度、折叠/展开、22px 磁吸对齐（Alt 禁用）
//! - 桌面常驻快捷新建浮条：`+ 便利贴 | + 新建框 | API 存档`
//!   其中「+ 新建框」可一键选择：链接任意盘根目录为文件夹框 / 新建根目录文件夹框 / 新建图标分类框（分组卡片）
//! - 持久化在 `<data>/folders.state`（兼容旧 5 字段格式，自动升级为 6 字段含 `fold`）
use crate::app::App;
use crate::config;
use crate::gfx::*;
use crate::popup::{self, mi, sep, Act};
use crate::tasks;
use crate::SURF_CLASS;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{CreateFontW, DeleteObject, HFONT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_MENU,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, FileOpenDialog, IFileOpenDialog, SHFileOperationW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMMKDIR, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS, FO_COPY, FO_DELETE, FO_MOVE,
    SHFILEOPSTRUCTW, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::*;

// 视觉度量与 shelf.rs 严格一致
const COLS: usize = 4;
const PAD_IN: f32 = 12.0;
const HEAD_H: f32 = 34.0;
const RAD: f32 = 18.0;
const SHADOW_PAD: f32 = 24.0;
const HUD_SECS: f32 = 2.0;

// 桌面常驻快捷新建浮条（+ 便利贴 | + 新建框 | API 存档）
const QBW: f32 = 282.0;
const QBH: f32 = 38.0;
const QDEFAULT_X: f32 = 32.0;
const QDEFAULT_Y: f32 = 192.0;

#[derive(Clone, Copy)]
struct Metrics {
    icon: f32,
    cell_w: f32,
    cell_h: f32,
    card_w: f32,
    font_sz: f32,
    label_chars: usize,
    max_body_h: f32,
}

fn card_metrics(icon_sz: f32) -> Metrics {
    let icon = icon_sz.clamp(24.0, 72.0);
    let cell_w = (icon * 1.65 + 16.0).max(66.0).round();
    let cell_h = (icon + 34.0).max(62.0).round();
    let card_w = PAD_IN * 2.0 + COLS as f32 * cell_w;
    let font_sz = (10.5 + (icon - 38.0) * 0.06).clamp(10.0, 13.0);
    let label_chars = ((cell_w - 6.0) / (font_sz * 0.95)).floor().clamp(5.0, 11.0) as usize;
    let max_body_h = (cell_h * 5.0 + 16.0).clamp(340.0, 560.0);
    Metrics { icon, cell_w, cell_h, card_w, font_sz, label_chars, max_body_h }
}

fn card_height(count: usize, fold: bool, m: Metrics) -> (f32, f32) {
    if fold {
        return (HEAD_H, 0.0);
    }
    if count == 0 {
        return (HEAD_H + 64.0, 0.0);
    }
    let rows = count.div_ceil(COLS);
    let content_h = rows as f32 * m.cell_h + 12.0;
    let body_h = content_h.min(m.max_body_h);
    (HEAD_H + body_h, (content_h - body_h).max(0.0))
}

#[derive(Clone, Debug)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
}

#[derive(Clone, Debug)]
enum PortalHit {
    Back,
    OpenExplorer,
    MinusAlpha,
    PlusAlpha,
    ToggleFold,
    Item(usize),
    Header,
}

pub struct QuickBar {
    pub surf: Surface,
    pub at: (f32, f32),
    pub mouse: (f32, f32),
    pub hover: bool,
    pub down: bool,
    pub moved: bool,
    grab: (f32, f32),
    pub dirty: bool,
}

static DIALOG_OPEN: AtomicBool = AtomicBool::new(false);
static PENDING: Mutex<Vec<FolderPending>> = Mutex::new(Vec::new());

enum FolderPending {
    Created { root: String, path: String },
    Mounted { path: String },
    SetRoot { root: String },
    Renamed { id: u32, new_path: String },
    Relinked { id: u32, new_root: String },
    NewShelfGroup { name: String },
    RefreshHud { id: u32, msg: String },
}

pub struct FolderWin {
    pub id: u32,
    pub root_path: String,
    pub cur_path: String,
    pub at: (f32, f32),
    pub size: (f32, f32),
    /// 0 表示跟随主题强调色
    pub color: u32,
    pub fold: bool,
    pub scroll: f32,
    pub max_scroll: f32,
    pub entries: Vec<DirEntry>,
    pub surf: Surface,
    pub mouse: (f32, f32),
    pub drag_over: bool,
    pub down: bool,
    pub moved: bool,
    grab: (f32, f32),
    last_click: Option<Instant>,
    hud: Option<(String, Instant)>,
    hits: Vec<(R, PortalHit)>,
    pub dirty: bool,
}

fn state_path() -> PathBuf {
    config::dir().join("folders.state")
}

pub fn default_root() -> String {
    if Path::new(r"E:\").exists() {
        r"E:\Projects".to_string()
    } else {
        let base = std::env::var_os("USERPROFILE").unwrap_or_default();
        PathBuf::from(base).join("Documents").join("Projects").to_string_lossy().into_owned()
    }
}

fn load_state() -> (String, (f32, f32), Vec<(u32, f32, f32, u32, bool, String)>) {
    let Ok(raw) = std::fs::read_to_string(state_path()) else {
        return (default_root(), (QDEFAULT_X, QDEFAULT_Y), vec![]);
    };
    let mut root = default_root();
    let mut bar_at = (QDEFAULT_X, QDEFAULT_Y);
    let mut items = Vec::new();
    for line in raw.lines() {
        if let Some(r) = line.strip_prefix("ROOT\t") {
            let trimmed = r.trim();
            if !trimmed.is_empty() { root = trimmed.to_string(); }
            continue;
        }
        if let Some(b) = line.strip_prefix("BAR\t") {
            let ps: Vec<&str> = b.split('\t').collect();
            if ps.len() >= 2 {
                if let (Ok(x), Ok(y)) = (ps[0].parse::<f32>(), ps[1].parse::<f32>()) {
                    bar_at = (x, y);
                }
            }
            continue;
        }
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() >= 6 {
            let Ok(id) = parts[0].parse::<u32>() else { continue };
            let x = parts[1].parse::<f32>().unwrap_or(64.0);
            let y = parts[2].parse::<f32>().unwrap_or(250.0);
            let color = u32::from_str_radix(parts[3].trim_start_matches('#'), 16).unwrap_or(0);
            let fold = parts[4].trim() == "1";
            let path = parts[5..].join("\t").trim().to_string();
            if !path.is_empty() {
                items.push((id, x, y, color, fold, path));
            }
        } else if parts.len() == 5 {
            // 兼容旧版 5 字段格式
            let Ok(id) = parts[0].parse::<u32>() else { continue };
            let x = parts[1].parse::<f32>().unwrap_or(64.0);
            let y = parts[2].parse::<f32>().unwrap_or(250.0);
            let color = u32::from_str_radix(parts[3].trim_start_matches('#'), 16).unwrap_or(0);
            let path = parts[4].trim().to_string();
            if !path.is_empty() {
                items.push((id, x, y, color, false, path));
            }
        }
    }
    (root, bar_at, items)
}

fn save_state(root: &str, bar_at: (f32, f32), items: &[FolderWin]) {
    let mut buf = format!("ROOT\t{root}\nBAR\t{:.1}\t{:.1}\n", bar_at.0, bar_at.1);
    for f in items {
        buf.push_str(&format!(
            "{}\t{:.1}\t{:.1}\t{:06X}\t{}\t{}\n",
            f.id, f.at.0, f.at.1, f.color & 0xFFFFFF, if f.fold { 1 } else { 0 }, f.root_path
        ));
    }
    let _ = std::fs::write(state_path(), buf);
}

fn scan_dir(path: &str) -> Vec<DirEntry> {
    let Ok(rd) = std::fs::read_dir(path) else { return vec![] };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let name = match p.file_name() {
            Some(n) => n.to_string_lossy().into_owned(),
            None => continue,
        };
        let low = name.to_lowercase();
        if low == "desktop.ini" || low.starts_with('.') || low.ends_with(".tmp") {
            continue;
        }
        let is_dir = if let Ok(meta) = entry.metadata() {
            let attrs = meta.file_attributes();
            // FILE_ATTRIBUTE_HIDDEN (0x2) | FILE_ATTRIBUTE_SYSTEM (0x4)
            if (attrs & (0x2 | 0x4)) != 0 {
                continue;
            }
            meta.is_dir()
        } else {
            p.is_dir()
        };
        out.push(DirEntry {
            name,
            path: p.to_string_lossy().into_owned(),
            is_dir,
        });
    }
    out.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

fn folder_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.to_string())
}

fn drive_badge(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        Some(format!("{}:", (b[0] as char).to_ascii_uppercase()))
    } else {
        None
    }
}

fn norm_path(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).to_lowercase()
}

fn make_surf(g: &Gfx, scale: f32) -> windows::core::Result<Surface> {
    let surf = Surface::new(g, SURF_CLASS, false, scale)?;
    surf.sink();
    unsafe {
        DragAcceptFiles(surf.hwnd, true);
        for m in [WM_DROPFILES, 0x49] {
            let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None);
        }
    }
    crate::drop::watch(surf.hwnd, true);
    Ok(surf)
}

impl FolderWin {
    fn new(
        g: &Gfx,
        id: u32,
        root_path: String,
        at: (f32, f32),
        color: u32,
        fold: bool,
        scale: f32,
        card_w: f32,
    ) -> windows::core::Result<FolderWin> {
        let surf = make_surf(g, scale)?;
        let entries = scan_dir(&root_path);
        Ok(FolderWin {
            id,
            cur_path: root_path.clone(),
            root_path,
            at,
            size: (card_w, HEAD_H),
            color,
            fold,
            scroll: 0.0,
            max_scroll: 0.0,
            entries,
            surf,
            mouse: (-1.0, -1.0),
            drag_over: false,
            down: false,
            moved: false,
            grab: (0.0, 0.0),
            last_click: None,
            hud: None,
            hits: vec![],
            dirty: true,
        })
    }

    fn moving(&self) -> bool {
        self.hud.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs_f32() < HUD_SECS)
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<&PortalHit> {
        self.hits.iter().rev().find(|(r, _)| r.has(x, y)).map(|(_, k)| k)
    }
}

fn shorten(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = chars[..max_chars.saturating_sub(1)].iter().collect();
        out.push('…');
        out
    }
}

fn sanitize_name(raw: &str) -> String {
    raw.trim()
        .replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_")
}

fn pick_folder_com(title: &str) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<String> {
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            let o = d.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_PICKFOLDERS;
            d.SetOptions(o)?;
            d.SetTitle(&HSTRING::from(title))?;
            d.Show(None)?;
            let item = d.GetResult()?;
            let p = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as _));
            Ok(s)
        })();
        CoUninitialize();
        res.ok().filter(|s| !s.is_empty())
    }
}

fn spawn_pick_mount(ctl: HWND) {
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("folder-pick".into()).spawn(move || {
        if let Some(path) = pick_folder_com("选择要链接到桌面的根目录文件夹（支持任意盘符）") {
            PENDING.lock().unwrap().push(FolderPending::Mounted { path });
            unsafe {
                let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
            }
        }
    });
}

fn spawn_pick_relink(ctl: HWND, id: u32) {
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("folder-relink".into()).spawn(move || {
        if let Some(new_root) = pick_folder_com("选择新的根目录文件夹") {
            PENDING.lock().unwrap().push(FolderPending::Relinked { id, new_root });
            unsafe {
                let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
            }
        }
    });
}

fn spawn_pick_root(ctl: HWND) {
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("folder-root".into()).spawn(move || {
        if let Some(root) = pick_folder_com("选择新建文件夹框的默认根目录（推荐非系统盘）") {
            PENDING.lock().unwrap().push(FolderPending::SetRoot { root });
            unsafe {
                let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
            }
        }
    });
}

/// 通用单行文本输入对话框（用于重命名、新建子文件夹、新建图标分类框）
fn spawn_text_dialog<F>(
    cls: &'static str,
    title: &'static str,
    prompt: &'static str,
    initial: String,
    ok_label: &'static str,
    on_ok: F,
) where
    F: FnOnce(String) + Send + 'static,
{
    if DIALOG_OPEN.swap(true, Relaxed) {
        return;
    }
    let _ = std::thread::Builder::new().name("folder-dlg".into()).spawn(move || unsafe {
        struct Ctx {
            edit: HWND,
            font: HFONT,
            result: Option<String>,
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
                                let len = GetWindowTextLengthW(ctx.edit) as usize;
                                let mut buf = vec![0u16; len + 1];
                                let n = GetWindowTextW(ctx.edit, &mut buf) as usize;
                                let s = String::from_utf16_lossy(&buf[..n]).trim().to_string();
                                if !s.is_empty() {
                                    ctx.result = Some(s);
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
                    if !ptr.is_null() { (*ptr).done = true; }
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
        let cls_h = HSTRING::from(cls);
        let cls_w = PCWSTR(cls_h.as_ptr());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: hi,
            lpszClassName: cls_w,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: windows::Win32::Graphics::Gdi::HBRUSH(
                (windows::Win32::Graphics::Gdi::COLOR_WINDOW.0 + 1) as _,
            ),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let (dw, dh) = (380, 174);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST,
            cls_w,
            &HSTRING::from(title),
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
            -15, 0, 0, 0, 400, 0, 0, 0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Microsoft YaHei UI"),
        );

        let lbl = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            &HSTRING::from(prompt),
            WS_CHILD | WS_VISIBLE,
            16, 14, dw - 48, 22,
            Some(hwnd), None, Some(hi), None,
        ).unwrap_or_default();
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            &HSTRING::from(initial),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            16, 40, dw - 48, 30,
            Some(hwnd), Some(HMENU(100 as _)), Some(hi), None,
        ).unwrap_or_default();
        let ok_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            &HSTRING::from(ok_label),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            dw - 198, 86, 80, 30,
            Some(hwnd), Some(HMENU(1 as _)), Some(hi), None,
        ).unwrap_or_default();
        let cancel_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("取消"),
            WS_CHILD | WS_VISIBLE,
            dw - 110, 86, 80, 30,
            Some(hwnd), Some(HMENU(2 as _)), Some(hi), None,
        ).unwrap_or_default();

        for h in [lbl, edit, ok_btn, cancel_btn] {
            if !h.is_invalid() && !font.is_invalid() {
                let _ = SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
        }

        let mut ctx = Ctx { edit, font, result: None, done: false };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut ctx as *mut Ctx as isize);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
        let _ = SendMessageW(edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));

        let mut msg = MSG::default();
        while !ctx.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u16;
                if vk == 27 { let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(2), LPARAM(0)); continue; }
                if vk == 13 { let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(1), LPARAM(0)); continue; }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !ctx.font.is_invalid() { let _ = DeleteObject(ctx.font.into()); }
        DIALOG_OPEN.store(false, Relaxed);
        if let Some(res) = ctx.result {
            on_ok(res);
        }
    });
}

fn spawn_new_folder_dialog(ctl: HWND, init_root: String) {
    if DIALOG_OPEN.swap(true, Relaxed) { return; }
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("folder-new".into()).spawn(move || unsafe {
        struct Ctx {
            ui: isize,
            root: String,
            root_lbl: HWND,
            edit: HWND,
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
                                let len = GetWindowTextLengthW(ctx.edit) as usize;
                                let mut buf = vec![0u16; len + 1];
                                let n = GetWindowTextW(ctx.edit, &mut buf) as usize;
                                let name = sanitize_name(&String::from_utf16_lossy(&buf[..n]));
                                if !name.is_empty() {
                                    let _ = std::fs::create_dir_all(&ctx.root);
                                    let full = Path::new(&ctx.root).join(&name);
                                    if std::fs::create_dir_all(&full).is_ok() {
                                        PENDING.lock().unwrap().push(FolderPending::Created {
                                            root: ctx.root.clone(),
                                            path: full.to_string_lossy().into_owned(),
                                        });
                                        let _ = PostMessageW(Some(HWND(ctx.ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
                                    }
                                }
                                ctx.done = true;
                                let _ = DestroyWindow(hwnd);
                                return LRESULT(0);
                            }
                            2 => { ctx.done = true; let _ = DestroyWindow(hwnd); return LRESULT(0); }
                            3 => {
                                if let Some(p) = pick_folder_com("选择存放该文件夹的根目录（可任意盘符）") {
                                    ctx.root = p.clone();
                                    let _ = SetWindowTextW(ctx.root_lbl, &HSTRING::from(format!("位置：{p}")));
                                }
                                return LRESULT(0);
                            }
                            _ => {}
                        }
                    }
                }
                WM_CLOSE => { if !ptr.is_null() { (*ptr).done = true; } let _ = DestroyWindow(hwnd); return LRESULT(0); }
                WM_DESTROY => { PostQuitMessage(0); return LRESULT(0); }
                _ => {}
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }

        let hi: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let cls = w!("DeskGlazeNewFolderDlg");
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

        let (dw, dh) = (440, 204);
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let sh = GetSystemMetrics(SM_CYSCREEN);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOPMOST,
            cls,
            w!("新建桌面文件夹框"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            (sw - dw) / 2,
            (sh - dh) / 2,
            dw,
            dh,
            None, None, Some(hi), None,
        ) else {
            DIALOG_OPEN.store(false, Relaxed);
            return;
        };

        let font = CreateFontW(
            -15, 0, 0, 0, 400, 0, 0, 0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(1),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Microsoft YaHei UI"),
        );

        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            w!("EDIT"),
            w!("新项目"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            16, 16, dw - 48, 30,
            Some(hwnd), Some(HMENU(100 as _)), Some(hi), None,
        ).unwrap_or_default();
        let lbl = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            &HSTRING::from(format!("位置：{init_root}")),
            WS_CHILD | WS_VISIBLE,
            16, 56, dw - 140, 28,
            Some(hwnd), None, Some(hi), None,
        ).unwrap_or_default();
        let pick_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("换位置..."),
            WS_CHILD | WS_VISIBLE,
            dw - 114, 54, 82, 28,
            Some(hwnd), Some(HMENU(3 as _)), Some(hi), None,
        ).unwrap_or_default();
        let ok_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("创建"),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            dw - 198, 108, 80, 32,
            Some(hwnd), Some(HMENU(1 as _)), Some(hi), None,
        ).unwrap_or_default();
        let cancel_btn = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("BUTTON"),
            w!("取消"),
            WS_CHILD | WS_VISIBLE,
            dw - 110, 108, 80, 32,
            Some(hwnd), Some(HMENU(2 as _)), Some(hi), None,
        ).unwrap_or_default();

        for h in [edit, lbl, pick_btn, ok_btn, cancel_btn] {
            if !h.is_invalid() && !font.is_invalid() {
                let _ = SendMessageW(h, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            }
        }

        let mut ctx = Ctx { ui, root: init_root, root_lbl: lbl, edit, font, done: false };
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut ctx as *mut Ctx as isize);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit));
        let _ = SendMessageW(edit, 0x00B1 /* EM_SETSEL */, Some(WPARAM(0)), Some(LPARAM(-1)));

        let mut msg = MSG::default();
        while !ctx.done && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u16;
                if vk == 27 { let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(2), LPARAM(0)); continue; }
                if vk == 13 { let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(1), LPARAM(0)); continue; }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if !ctx.font.is_invalid() { let _ = DeleteObject(ctx.font.into()); }
        DIALOG_OPEN.store(false, Relaxed);
    });
}

fn spawn_rename_dialog(ctl: HWND, id: u32, old_path: String) {
    let ui = ctl.0 as isize;
    let cur_name = folder_name(&old_path);
    spawn_text_dialog(
        "DeskGlazeRenFolderDlg",
        "重命名文件夹",
        "输入新文件夹名称（同步修改硬盘目录名）：",
        cur_name,
        "确定",
        move |raw| {
            let name = sanitize_name(&raw);
            if name.is_empty() { return; }
            if let Some(parent) = Path::new(&old_path).parent() {
                let next = parent.join(&name);
                if std::fs::rename(&old_path, &next).is_ok() {
                    PENDING.lock().unwrap().push(FolderPending::Renamed {
                        id,
                        new_path: next.to_string_lossy().into_owned(),
                    });
                    unsafe {
                        let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
                    }
                }
            }
        },
    );
}

fn spawn_new_sub_dialog(ctl: HWND, id: u32, cur_path: String) {
    let ui = ctl.0 as isize;
    spawn_text_dialog(
        "DeskGlazeNewSubFolderDlg",
        "新建子文件夹",
        "在当前目录中新建子文件夹：",
        "新建文件夹".to_string(),
        "创建",
        move |raw| {
            let name = sanitize_name(&raw);
            if name.is_empty() { return; }
            let dst = Path::new(&cur_path).join(&name);
            let msg = if std::fs::create_dir_all(&dst).is_ok() {
                format!("已创建「{name}」")
            } else {
                "创建失败".to_string()
            };
            PENDING.lock().unwrap().push(FolderPending::RefreshHud { id, msg });
            unsafe {
                let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
            }
        },
    );
}

fn spawn_new_shelf_group_dialog(ctl: HWND) {
    let ui = ctl.0 as isize;
    spawn_text_dialog(
        "DeskGlazeNewShelfGroupDlg",
        "新建桌面图标分类框",
        "输入分类框名称（建好后可拖入桌面图标）：",
        "新分类".to_string(),
        "创建",
        move |raw| {
            let name = raw.trim().to_string();
            if name.is_empty() { return; }
            PENDING.lock().unwrap().push(FolderPending::NewShelfGroup { name });
            unsafe {
                let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
            }
        },
    );
}

impl App {
    pub fn folder_sync(&mut self) {
        if self.away() { return; }
        let (root, bar_at, items) = load_state();
        self.folder_root = root;
        let m = card_metrics(self.cfg.shelf_icon);
        if self.folders.is_empty() && !items.is_empty() {
            for (id, x, y, color, fold, path) in items {
                let (h, max_scroll) = card_height(scan_dir(&path).len(), fold, m);
                let at = crate::shelf::clamp_to_displays(self.screen, self.scale, x, y, m.card_w, h);
                if let Ok(mut fw) = FolderWin::new(&self.g, id, path, at, color, fold, self.scale, m.card_w) {
                    fw.size = (m.card_w, h);
                    fw.max_scroll = max_scroll;
                    self.folders.push(fw);
                }
            }
        }
        let bar_at = if self.quick_bar.is_none() {
            crate::shelf::clamp_to_displays(self.screen, self.scale, bar_at.0, bar_at.1, QBW, QBH)
        } else {
            self.quick_bar.as_ref().map(|q| q.at).unwrap_or((QDEFAULT_X, QDEFAULT_Y))
        };
        if self.quick_bar.as_ref().is_none_or(|q| q.surf.scale != self.scale) {
            if let Ok(surf) = make_surf(&self.g, self.scale) {
                self.quick_bar = Some(QuickBar {
                    surf,
                    at: bar_at,
                    mouse: (-1.0, -1.0),
                    hover: false,
                    down: false,
                    moved: false,
                    grab: (0.0, 0.0),
                    dirty: true,
                });
            }
        }
        self.folder_draw_all();
    }

    pub fn folder_rebuild(&mut self) {
        if self.away() { return; }
        let bat = self.quick_bar.as_ref().map(|q| q.at).unwrap_or((QDEFAULT_X, QDEFAULT_Y));
        save_state(&self.folder_root, bat, &self.folders);
        self.quick_bar = None;
        self.folders.clear();
        self.folder_sync();
    }

    pub(crate) fn save_folders_now(&self) {
        let bat = self.quick_bar.as_ref().map(|q| q.at).unwrap_or((QDEFAULT_X, QDEFAULT_Y));
        save_state(&self.folder_root, bat, &self.folders);
    }

    fn toggle_folder_fold(&mut self, idx: usize) {
        if idx >= self.folders.len() { return; }
        let m = card_metrics(self.cfg.shelf_icon);
        let (ax, ay) = self.folders[idx].at;
        let aw = self.folders[idx].size.0;
        let old_h = self.folders[idx].size.1;
        self.folders[idx].fold = !self.folders[idx].fold;
        let new_h = card_height(self.folders[idx].entries.len(), self.folders[idx].fold, m).0;
        self.folders[idx].size.1 = new_h;
        self.folders[idx].dirty = true;
        self.save_folders_now();
        self.folder_draw_one(idx);
        self.desktop_reflow_column(ax, ay, aw, old_h, new_h, None, Some(idx));
    }

    pub fn quick_bar_draw(&mut self) {
        if self.away() { return; }
        let want = self.cfg.shelf || self.cfg.desk_note || !self.folders.is_empty();
        if !want {
            if let Some(qb) = self.quick_bar.as_mut() {
                if qb.surf.shown.get() { qb.surf.show(false); }
            }
            return;
        }
        let s = self.scale;
        let q = self.screen;
        let Some((at, shown, live_l, mouse, hover)) = self.quick_bar.as_ref().map(|qb| {
            (qb.at, qb.surf.shown.get(), qb.surf.live_lum(), qb.mouse, qb.hover)
        }) else { return };
        let cx_px = q.left + ((at.0 + QBW * 0.5) * s).round() as i32;
        let cy_px = q.top + ((at.1 + QBH * 0.5) * s).round() as i32;
        if self.point_screen_full(cx_px, cy_px) {
            if shown { if let Some(qb) = self.quick_bar.as_mut() { qb.surf.show(false); } }
            return;
        }
        let sp = (SHADOW_PAD * s).round() as i32;
        let (pw, ph) = ((QBW * s).round() as i32, (QBH * s).round() as i32);
        let px = q.left + (at.0 * s).round() as i32;
        let py = q.top + (at.1 * s).round() as i32;
        let style = self.cfg.style;
        let blur = self.cfg.blur;
        let desk_ink = self.desktop_ink(0.32, live_l);
        let (mx, my) = mouse;

        let qb = self.quick_bar.as_mut().unwrap();
        qb.surf.place(px - sp, py - sp, pw + sp * 2, ph + sp * 2);
        qb.surf.liquid.set(style == config::LIQUID);
        qb.surf.glass((style < config::CLEAR).then_some(R::new(SHADOW_PAD, SHADOW_PAD, QBW, QBH)), QBH * 0.5, blur);

        qb.surf.draw(&self.g, |g| {
            g.desktop_ink.set(Some(desk_ink));
            let plate = R::new(SHADOW_PAD, SHADOW_PAD, QBW, QBH);
            g.plate(plate, QBH * 0.5, (style, 0.36));
            g.shifted(SHADOW_PAD, SHADOW_PAD, || {
                let seg = QBW / 3.0;
                let r0 = R::new(4.0, 4.0, seg - 6.0, QBH - 8.0);
                let r1 = R::new(seg + 2.0, 4.0, seg - 4.0, QBH - 8.0);
                let r2 = R::new(seg * 2.0 + 2.0, 4.0, seg - 6.0, QBH - 8.0);
                for q in [r0, r1, r2] {
                    if hover && q.has(mx, my) {
                        g.fill(q, (QBH - 8.0) * 0.5, g.hover());
                    }
                }
                g.fill(R::new(seg - 0.5, 10.0, 1.0, QBH - 20.0), 0.5, g.line());
                g.fill(R::new(seg * 2.0 - 0.5, 10.0, 1.0, QBH - 20.0), 0.5, g.line());

                // + 便利贴
                g.glyph(0xE70F, R::new(r0.x + 8.0, r0.y, 18.0, r0.h), 12.0, g.accent);
                g.text("+ 便利贴", R::new(r0.x + 26.0, r0.y, r0.w - 30.0, r0.h), 11.5, true, Al::L, g.fg());

                // + 新建框（弹出选择：链接根目录文件夹框 / 新建根目录文件夹框 / 新建图标分类框）
                g.glyph(0xE8F4, R::new(r1.x + 8.0, r1.y, 18.0, r1.h), 12.0, g.accent);
                g.text("+ 新建框", R::new(r1.x + 26.0, r1.y, r1.w - 30.0, r1.h), 11.5, true, Al::L, g.fg());

                // API 存档
                g.glyph(0xE8D7, R::new(r2.x + 8.0, r2.y, 18.0, r2.h), 12.0, g.accent);
                g.text("API 存档", R::new(r2.x + 26.0, r2.y, r2.w - 30.0, r2.h), 11.5, true, Al::L, g.fg());
            });
            g.desktop_ink.set(None);
        });
        qb.dirty = false;
        if !qb.surf.shown.get() {
            qb.surf.show(true);
        }
    }

    pub fn folder_follow(&mut self) {
        if self.away() { return; }
        let s = self.scale;
        let q = self.screen;
        if let Some((cx, cy, shown)) = self.quick_bar.as_ref().map(|qb| {
            (
                q.left + ((qb.at.0 + QBW * 0.5) * s).round() as i32,
                q.top + ((qb.at.1 + QBH * 0.5) * s).round() as i32,
                qb.surf.shown.get(),
            )
        }) {
            let want = self.cfg.shelf || self.cfg.desk_note || !self.folders.is_empty();
            if !want || self.point_screen_full(cx, cy) {
                if shown { if let Some(qb) = self.quick_bar.as_mut() { qb.surf.show(false); } }
            } else if !shown {
                self.quick_bar_draw();
            } else if let Some(qb) = self.quick_bar.as_mut() {
                qb.surf.follow();
            }
        }
        for i in 0..self.folders.len() {
            let (cx, cy, shown) = {
                let f = &self.folders[i];
                (
                    q.left + ((f.at.0 + f.size.0 * 0.5) * s).round() as i32,
                    q.top + ((f.at.1 + f.size.1 * 0.5) * s).round() as i32,
                    f.surf.shown.get(),
                )
            };
            if self.point_screen_full(cx, cy) {
                if shown { self.folders[i].surf.show(false); }
            } else if !shown {
                self.folders[i].dirty = true;
                self.folder_draw_one(i);
            } else {
                self.folders[i].surf.follow();
            }
        }
    }

    pub fn folder_moving(&self) -> bool {
        self.folders.iter().any(|f| f.moving())
    }

    pub fn folder_tick(&mut self) {
        if self.away() { return; }
        let mut redraw = Vec::new();
        for (i, f) in self.folders.iter_mut().enumerate() {
            if f.hud.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs_f32() >= HUD_SECS) {
                f.hud = None;
                f.dirty = true;
                redraw.push(i);
            }
        }
        for i in redraw {
            self.folder_draw_one(i);
        }
    }

    pub fn folder_draw_all(&mut self) {
        if self.away() { return; }
        self.quick_bar_draw();
        for i in 0..self.folders.len() {
            self.folders[i].dirty = true;
            self.folder_draw_one(i);
        }
    }

    pub fn folder_draw_one(&mut self, idx: usize) {
        if self.away() || idx >= self.folders.len() { return; }
        let s = self.scale;
        let q = self.screen;
        let m = card_metrics(self.cfg.shelf_icon);
        let look = (self.cfg.style, self.cfg.shelf_alpha);
        let blur = self.cfg.blur;
        let pct = format!("{}%", (self.cfg.shelf_alpha * 100.0).round() as u32);

        let (h, max_scroll) = card_height(self.folders[idx].entries.len(), self.folders[idx].fold, m);
        self.folders[idx].size = (m.card_w, h);
        self.folders[idx].max_scroll = max_scroll;
        self.folders[idx].scroll = self.folders[idx].scroll.clamp(0.0, max_scroll);

        let cx_px = q.left + ((self.folders[idx].at.0 + m.card_w * 0.5) * s).round() as i32;
        let cy_px = q.top + ((self.folders[idx].at.1 + h * 0.5) * s).round() as i32;
        if self.point_screen_full(cx_px, cy_px) {
            if self.folders[idx].surf.shown.get() { self.folders[idx].surf.show(false); }
            self.folders[idx].dirty = false;
            return;
        }

        let sp = (SHADOW_PAD * s).round() as i32;
        let (pw, ph) = ((m.card_w * s).round() as i32, (h * s).round() as i32);
        let px = q.left + (self.folders[idx].at.0 * s).round() as i32;
        let py = q.top + (self.folders[idx].at.1 * s).round() as i32;
        let desk_ink = self.desktop_ink(self.cfg.shelf_alpha, self.folders[idx].surf.live_lum());

        let fold = self.folders[idx].fold;
        let color = self.folders[idx].color;
        let scroll = self.folders[idx].scroll;
        let (mx, my) = self.folders[idx].mouse;
        let drag_over = self.folders[idx].drag_over;
        let hud = self.folders[idx].hud.as_ref().map(|(msg, _)| msg.clone());
        let at_sub = norm_path(&self.folders[idx].cur_path) != norm_path(&self.folders[idx].root_path);
        let title_raw = folder_name(&self.folders[idx].cur_path);
        let drive = drive_badge(&self.folders[idx].cur_path);
        let total = self.folders[idx].entries.len();

        // 预取可见图标位图（96px 高清）
        let entries = self.folders[idx].entries.clone();
        let icons: Vec<_> = if fold {
            vec![]
        } else {
            entries.iter().map(|e| {
                let key = format!("fportal:{}", e.path);
                self.icons.get(&key, &e.path, 0, 96)
            }).collect()
        };

        let f = &mut self.folders[idx];
        f.surf.place(px - sp, py - sp, pw + sp * 2, ph + sp * 2);
        let plate = R::new(SHADOW_PAD, SHADOW_PAD, m.card_w, h);
        f.surf.liquid.set(look.0 == config::LIQUID);
        f.surf.glass((look.0 < config::CLEAR).then_some(plate), RAD.min(h / 2.0), blur);

        let mut hits: Vec<(R, PortalHit)> = vec![];
        f.surf.draw(&self.g, |g| {
            let rad = RAD.min(h / 2.0);
            g.desktop_ink.set(Some(desk_ink));
            g.plate(plate, rad, look);
            let (fg, fg2) = (g.fg(), g.fg2());
            let base_c = if color != 0 { rgba(color, 1.0) } else { g.accent };

            if drag_over {
                let tint = C { a: 0.08, ..base_c };
                g.fill(plate.inset(0.5), (rad - 0.5).max(2.0), tint);
                g.stroke(plate.inset(1.0), (rad - 1.0).max(2.0), C { a: 0.92, ..base_c }, 2.2);
            }

            g.shifted(SHADOW_PAD, SHADOW_PAD, || {
                // 右侧：折叠 / + / % / − / 在资源管理器中打开
                let fold_r = R::new(m.card_w - 28.0, (HEAD_H - 22.0) / 2.0, 22.0, 22.0);
                if fold_r.has(mx, my) { g.fill(fold_r, 6.0, g.hover()); }
                g.glyph(if fold { 0xE76C } else { 0xE70D }, fold_r, 10.0, fg2);

                let plus_r = R::new(fold_r.x - 22.0, (HEAD_H - 20.0) / 2.0, 20.0, 20.0);
                if plus_r.has(mx, my) { g.fill(plus_r, 6.0, g.hover()); }
                g.text("+", plus_r, 13.0, false, Al::C, if plus_r.has(mx, my) { fg } else { fg2 });

                let pct_r = R::new(plus_r.x - 32.0, 0.0, 32.0, HEAD_H);
                g.text(&pct, pct_r, 10.5, false, Al::C, fg2);

                let minus_r = R::new(pct_r.x - 20.0, (HEAD_H - 20.0) / 2.0, 20.0, 20.0);
                if minus_r.has(mx, my) { g.fill(minus_r, 6.0, g.hover()); }
                g.text("−", minus_r, 13.0, false, Al::C, if minus_r.has(mx, my) { fg } else { fg2 });

                let open_r = R::new(minus_r.x - 22.0, (HEAD_H - 20.0) / 2.0, 20.0, 20.0);
                if open_r.has(mx, my) { g.fill(open_r, 6.0, g.hover()); }
                g.glyph(0xE8A7, open_r, 11.0, if open_r.has(mx, my) { fg } else { fg2 });

                // 左侧：[←] 文件夹图标 + 标题 + 盘符 + 数量角标
                let mut lx = 10.0;
                let back_r = if at_sub {
                    let br = R::new(lx, (HEAD_H - 22.0) / 2.0, 22.0, 22.0);
                    if br.has(mx, my) { g.fill(br, 6.0, g.hover()); }
                    g.glyph(0xE72B, br, 11.0, if br.has(mx, my) { fg } else { fg2 });
                    lx += 24.0;
                    Some(br)
                } else {
                    None
                };

                g.glyph(0xE8B7, R::new(lx, (HEAD_H - 16.0) / 2.0, 16.0, 16.0), 13.0, base_c);
                lx += 20.0;

                let cnt = total.to_string();
                let cw_badge = (g.width(&cnt, 10.5, false) + 10.0).max(20.0);
                let drv_w = if let Some(d) = &drive { g.width(d, 9.5, true) + 8.0 } else { 0.0 };
                let right_meta_w = cw_badge + if drv_w > 0.0 { drv_w + 4.0 } else { 0.0 };
                let title_max_w = (open_r.x - lx - right_meta_w - 10.0).max(32.0);
                let title = shorten(&title_raw, 14);
                g.clip(Some(R::new(lx, 0.0, title_max_w, HEAD_H)));
                g.text(&title, R::new(lx, 0.0, title_max_w, HEAD_H), 13.0, true, Al::L, fg);
                g.clip(None);
                let tw = g.width(&title, 13.0, true).min(title_max_w);
                let mut bx = lx + tw + 6.0;
                if let Some(d) = &drive {
                    if bx + drv_w <= open_r.x - 4.0 {
                        let dr = R::new(bx, (HEAD_H - 15.0) / 2.0, drv_w, 15.0);
                        g.fill(dr, 5.0, C { a: 0.20, ..base_c });
                        g.text(d, dr, 9.5, true, Al::C, fg);
                        bx += drv_w + 4.0;
                    }
                }
                if bx + cw_badge <= open_r.x - 2.0 {
                    let badge = R::new(bx, (HEAD_H - 16.0) / 2.0, cw_badge, 16.0);
                    g.fill(badge, 8.0, g.track());
                    g.text(&cnt, badge, 10.5, false, Al::C, fg2);
                }

                if !fold {
                    g.fill(R::new(PAD_IN, HEAD_H - 0.8, m.card_w - PAD_IN * 2.0, 0.8), 0.0, g.line());

                    let body_r = R::new(0.0, HEAD_H, m.card_w, h - HEAD_H);
                    g.clip(Some(body_r));
                    if entries.is_empty() {
                        g.text("空文件夹 — 拖入文件/文件夹，或双击打开", body_r, 12.0, false, Al::C, fg2);
                    } else {
                        for (idx_e, e) in entries.iter().enumerate() {
                            let col = idx_e % COLS;
                            let row = idx_e / COLS;
                            let cx = PAD_IN + col as f32 * m.cell_w;
                            let cy = HEAD_H + 4.0 + row as f32 * m.cell_h - scroll;
                            let r = R::new(cx, cy, m.cell_w, m.cell_h);
                            if cy + m.cell_h < HEAD_H || cy > h { continue; }
                            let hovered = r.has(mx, my) && body_r.has(mx, my);
                            if hovered {
                                g.fill(r.inset(2.0), 10.0, g.hover());
                            }
                            let ic_r = R::new(r.x + (m.cell_w - m.icon) / 2.0, r.y + 7.0, m.icon, m.icon);
                            if let Some(Some(b)) = icons.get(idx_e) {
                                g.image(b, ic_r, 1.0);
                            } else if e.is_dir {
                                g.fill(ic_r.inset(2.0), 9.0, C { a: 0.22, ..base_c });
                                g.glyph(0xE8B7, ic_r, (m.icon * 0.56).clamp(16.0, 34.0), base_c);
                            } else {
                                g.fill(ic_r.inset(2.0), 9.0, rgba(0x8E8E93, 0.30));
                                g.glyph(0xE8A5, ic_r, (m.icon * 0.50).clamp(14.0, 30.0), fg);
                            }
                            let label = shorten(&e.name, m.label_chars);
                            g.text(&label, R::new(r.x + 2.0, r.y + m.icon + 10.0, m.cell_w - 4.0, 20.0), m.font_sz, false, Al::C, fg);
                            let hit_top = r.y.max(HEAD_H);
                            let hit_bot = (r.y + r.h).min(h);
                            if hit_bot > hit_top {
                                hits.push((R::new(r.x, hit_top, r.w, hit_bot - hit_top), PortalHit::Item(idx_e)));
                            }
                        }
                    }
                    g.clip(None);

                    // 右侧滚动条（有溢出时）
                    if max_scroll > 0.5 {
                        let track_h = (h - HEAD_H - 16.0).max(20.0);
                        let thumb_h = (track_h * (h - HEAD_H) / (h - HEAD_H + max_scroll)).max(24.0);
                        let thumb_y = HEAD_H + 8.0 + (track_h - thumb_h) * (scroll / max_scroll);
                        g.fill(R::new(m.card_w - 6.0, thumb_y, 3.0, thumb_h), 1.5, fg2);
                    }
                }

                // HUD 提示胶囊
                if let Some(msg) = &hud {
                    let mw = (g.width(msg, 11.0, true) + 20.0).min(m.card_w - 20.0);
                    let hr = R::new((m.card_w - mw) * 0.5, h - 30.0, mw, 22.0);
                    g.fill(hr, 11.0, rgba(0x111116, 0.84));
                    g.text(msg, hr, 11.0, true, Al::C, rgba(0xFFFFFF, 1.0));
                }

                // 标题栏热区后压入，保证优先命中
                hits.push((R::new(0.0, 0.0, m.card_w, HEAD_H), PortalHit::Header));
                if let Some(br) = back_r { hits.push((br, PortalHit::Back)); }
                hits.push((open_r, PortalHit::OpenExplorer));
                hits.push((minus_r, PortalHit::MinusAlpha));
                hits.push((plus_r, PortalHit::PlusAlpha));
                hits.push((fold_r, PortalHit::ToggleFold));
            });
            g.desktop_ink.set(None);
        });
        f.hits = hits;
        f.dirty = false;
        if !f.surf.shown.get() {
            f.surf.show(true);
        }
    }

    pub fn folder_apply_pending(&mut self) {
        let items = std::mem::take(&mut *PENDING.lock().unwrap());
        if items.is_empty() { return; }
        let mut changed_save = false;
        let m = card_metrics(self.cfg.shelf_icon);
        for item in items {
            match item {
                FolderPending::Created { root, path } => {
                    self.folder_root = root;
                    changed_save = true;
                    self.add_folder_win(path, m);
                }
                FolderPending::Mounted { path } => {
                    changed_save = true;
                    self.add_folder_win(path, m);
                }
                FolderPending::SetRoot { root } => {
                    self.folder_root = root;
                    changed_save = true;
                }
                FolderPending::Renamed { id, new_path } => {
                    if let Some(idx) = self.folders.iter().position(|f| f.id == id) {
                        let was_root = norm_path(&self.folders[idx].cur_path) == norm_path(&self.folders[idx].root_path);
                        self.folders[idx].root_path = new_path.clone();
                        if was_root { self.folders[idx].cur_path = new_path; }
                        self.folders[idx].entries = scan_dir(&self.folders[idx].cur_path);
                        self.folders[idx].dirty = true;
                        self.folder_draw_one(idx);
                        changed_save = true;
                    }
                }
                FolderPending::Relinked { id, new_root } => {
                    if let Some(idx) = self.folders.iter().position(|f| f.id == id) {
                        self.folders[idx].root_path = new_root.clone();
                        self.folders[idx].cur_path = new_root.clone();
                        self.folders[idx].scroll = 0.0;
                        self.folders[idx].entries = scan_dir(&new_root);
                        self.folders[idx].hud = Some(("已换绑根目录".into(), Instant::now()));
                        self.folders[idx].dirty = true;
                        self.folder_draw_one(idx);
                        changed_save = true;
                    }
                }
                FolderPending::NewShelfGroup { name } => {
                    self.cfg.shelf = true;
                    self.cfg.group_new(&name);
                    self.save_cfg();
                    self.shelf_sync();
                }
                FolderPending::RefreshHud { id, msg } => {
                    if let Some(idx) = self.folders.iter().position(|f| f.id == id) {
                        self.folders[idx].entries = scan_dir(&self.folders[idx].cur_path);
                        self.folders[idx].hud = Some((msg, Instant::now()));
                        self.folders[idx].dirty = true;
                        self.folder_draw_one(idx);
                    }
                }
            }
        }
        if changed_save {
            self.save_folders_now();
        }
    }

    fn add_folder_win(&mut self, path: String, m: Metrics) {
        if self.folders.iter().any(|f| norm_path(&f.root_path) == norm_path(&path)) {
            return;
        }
        let id = self.folders.iter().map(|f| f.id).max().unwrap_or(0) + 1;
        let offset = (self.folders.len() as f32) * 28.0;
        let (h, max_scroll) = card_height(scan_dir(&path).len(), false, m);
        let at = crate::shelf::clamp_to_displays(self.screen, self.scale, 48.0 + offset, 248.0 + offset, m.card_w, h);
        if let Ok(mut fw) = FolderWin::new(&self.g, id, path, at, 0, false, self.scale, m.card_w) {
            fw.size = (m.card_w, h);
            fw.max_scroll = max_scroll;
            self.folders.push(fw);
            let idx = self.folders.len() - 1;
            self.folder_draw_one(idx);
        }
    }

    fn adjust_alpha(&mut self, delta: f32) {
        let next = (self.cfg.shelf_alpha + delta).clamp(0.0, 1.0);
        if (next - self.cfg.shelf_alpha).abs() > 0.001 {
            self.cfg.shelf_alpha = next;
            self.save_cfg();
            self.shelf_redraw();
            self.folder_draw_all();
            self.note_draw_all();
        }
    }

    pub fn folder_action(&mut self, a: &Act) -> bool {
        match a {
            Act::FolderNew => {
                spawn_new_folder_dialog(self.ctl, self.folder_root.clone());
                true
            }
            Act::FolderMount => {
                spawn_pick_mount(self.ctl);
                true
            }
            Act::FolderSetRoot => {
                spawn_pick_root(self.ctl);
                true
            }
            Act::ShelfGroupNew => {
                spawn_new_shelf_group_dialog(self.ctl);
                true
            }
            Act::FolderRename(id) => {
                if let Some(f) = self.folders.iter().find(|f| f.id == *id) {
                    spawn_rename_dialog(self.ctl, *id, f.root_path.clone());
                }
                true
            }
            Act::FolderRelink(id) => {
                spawn_pick_relink(self.ctl, *id);
                true
            }
            Act::FolderNewSub(id) => {
                if let Some(f) = self.folders.iter().find(|f| f.id == *id) {
                    spawn_new_sub_dialog(self.ctl, *id, f.cur_path.clone());
                }
                true
            }
            Act::FolderRefresh(id) => {
                if let Some(idx) = self.folders.iter().position(|f| f.id == *id) {
                    self.folders[idx].entries = scan_dir(&self.folders[idx].cur_path);
                    self.folders[idx].hud = Some(("已刷新".into(), Instant::now()));
                    self.folders[idx].dirty = true;
                    self.folder_draw_one(idx);
                }
                true
            }
            Act::FolderFold(id) => {
                if let Some(idx) = self.folders.iter().position(|f| f.id == *id) {
                    self.toggle_folder_fold(idx);
                }
                true
            }
            Act::FolderTrash(id, target) => {
                let id = *id;
                let target = target.clone();
                let ui = self.ctl.0 as isize;
                let _ = std::thread::Builder::new().name("folder-trash".into()).spawn(move || unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    let from: Vec<u16> = target.encode_utf16().chain([0, 0]).collect();
                    let mut op = SHFILEOPSTRUCTW {
                        wFunc: FO_DELETE,
                        pFrom: PCWSTR(from.as_ptr()),
                        fFlags: FOF_ALLOWUNDO.0 as u16,
                        ..Default::default()
                    };
                    let rc = SHFileOperationW(&mut op);
                    CoUninitialize();
                    let msg = if rc == 0 { "已移入回收站".to_string() } else { "操作已取消".to_string() };
                    PENDING.lock().unwrap().push(FolderPending::RefreshHud { id, msg });
                    let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
                });
                true
            }
            Act::FolderColor(id, rgb) => {
                if let Some(idx) = self.folders.iter().position(|f| f.id == *id) {
                    self.folders[idx].color = *rgb;
                    self.folders[idx].dirty = true;
                    self.save_folders_now();
                    self.folder_draw_one(idx);
                }
                true
            }
            Act::FolderRemove(id) => {
                if let Some(idx) = self.folders.iter().position(|f| f.id == *id) {
                    self.folders.remove(idx);
                    self.save_folders_now();
                }
                true
            }
            _ => false,
        }
    }

    pub fn folder_drag_over(&mut self, h: isize) -> bool {
        let Some(idx) = self.folders.iter().position(|f| f.surf.hwnd.0 as isize == h) else {
            return false;
        };
        if !self.folders[idx].drag_over {
            self.folders[idx].drag_over = true;
            self.folder_draw_one(idx);
        }
        true
    }

    pub fn folder_drag_out(&mut self, h: isize) -> bool {
        let Some(idx) = self.folders.iter().position(|f| f.surf.hwnd.0 as isize == h) else {
            return false;
        };
        if self.folders[idx].drag_over {
            self.folders[idx].drag_over = false;
            self.folder_draw_one(idx);
        }
        true
    }

    pub fn folder_drop(&mut self, h: isize, files: Vec<String>) -> bool {
        let Some(idx) = self.folders.iter().position(|f| f.surf.hwnd.0 as isize == h) else {
            return false;
        };
        self.folders[idx].drag_over = false;
        let dst = self.folders[idx].cur_path.clone();
        let id = self.folders[idx].id;
        let filtered: Vec<String> = files
            .into_iter()
            .filter(|f| !f.eq_ignore_ascii_case(&dst))
            .collect();
        if filtered.is_empty() {
            self.folder_draw_one(idx);
            return true;
        }
        let copy = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        let n = filtered.len();
        let ui = self.ctl.0 as isize;
        let _ = std::thread::Builder::new().name("folder-drop".into()).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let _ = std::fs::create_dir_all(&dst);
            let mut from: Vec<u16> = filtered
                .iter()
                .flat_map(|f| f.encode_utf16().chain([0]))
                .collect();
            from.push(0);
            let mut to: Vec<u16> = dst.encode_utf16().chain([0, 0]).collect();
            let mut op = SHFILEOPSTRUCTW {
                wFunc: if copy { FO_COPY } else { FO_MOVE },
                pFrom: PCWSTR(from.as_ptr()),
                pTo: PCWSTR(to.as_mut_ptr()),
                fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMMKDIR.0) as u16,
                ..Default::default()
            };
            let rc = SHFileOperationW(&mut op);
            CoUninitialize();
            let msg = if rc == 0 {
                if copy { format!("已复制 {n} 项") } else { format!("已移入 {n} 项") }
            } else {
                "操作已取消".to_string()
            };
            PENDING.lock().unwrap().push(FolderPending::RefreshHud { id, msg });
            let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_FOLDER), LPARAM(0));
        });
        self.folder_draw_one(idx);
        true
    }

    pub fn folder_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(idx) = self.folders.iter().position(|f| f.surf.hwnd.0 as isize == h) else {
            return false;
        };
        let ly = self.folders[idx].mouse.1;
        let step = if d > 0 { 1.0 } else { -1.0 };
        if ly >= 0.0 && ly < HEAD_H {
            self.adjust_alpha(step * 0.05);
            return true;
        }
        if !self.folders[idx].fold && self.folders[idx].max_scroll > 0.0 {
            let next = (self.folders[idx].scroll - d as f32 / 120.0 * 48.0)
                .clamp(0.0, self.folders[idx].max_scroll);
            if (next - self.folders[idx].scroll).abs() > 0.5 {
                self.folders[idx].scroll = next;
                self.folders[idx].dirty = true;
                self.folder_draw_one(idx);
            }
        }
        true
    }

    pub fn folder_mouse(&mut self, h: isize, what: &str, b: u8, x: i32, y: i32) -> bool {
        // 先处理桌面常驻快捷新建浮条（+ 便利贴 | + 新建框 | API 存档）
        if self.quick_bar.as_ref().is_some_and(|qb| qb.surf.hwnd.0 as isize == h) {
            let s = self.scale;
            let lx = x as f32 / s - SHADOW_PAD;
            let ly = y as f32 / s - SHADOW_PAD;
            let (sx, sy) = self.cursor_logical();
            match what {
                "move" => {
                    if self.quick_bar.as_ref().is_some_and(|qb| qb.down) {
                        let grab = self.quick_bar.as_ref().unwrap().grab;
                        let (nx, ny) = (sx - grab.0, sy - grab.1);
                        let (cx, cy) = crate::shelf::clamp_to_displays(self.screen, s, nx, ny, QBW, QBH);
                        if let Some(qb) = self.quick_bar.as_mut() {
                            qb.moved = true;
                            qb.at = (cx, cy);
                            let sp = (SHADOW_PAD * s).round() as i32;
                            qb.surf.shift(self.screen.left + (cx * s).round() as i32 - sp, self.screen.top + (cy * s).round() as i32 - sp);
                        }
                        return true;
                    }
                    if let Some(qb) = self.quick_bar.as_mut() {
                        let prev = (qb.hover, qb.mouse);
                        qb.hover = true;
                        qb.mouse = (lx, ly);
                        if !prev.0 || (prev.1.0 - lx).abs() > 2.0 {
                            self.quick_bar_draw();
                        }
                    }
                    return true;
                }
                "leave" => {
                    if let Some(qb) = self.quick_bar.as_mut() {
                        if qb.down { return true; }
                        if qb.hover {
                            qb.hover = false;
                            qb.mouse = (-1.0, -1.0);
                            self.quick_bar_draw();
                        }
                    }
                    return true;
                }
                "down" => {
                    if b == 0 {
                        if let Some(qb) = self.quick_bar.as_mut() {
                            qb.down = true;
                            qb.moved = false;
                            qb.grab = (sx - qb.at.0, sy - qb.at.1);
                            unsafe { SetCapture(qb.surf.hwnd); }
                        }
                    }
                    return true;
                }
                "cancel" => {
                    if let Some(qb) = self.quick_bar.as_mut() {
                        if qb.down {
                            qb.down = false;
                            qb.moved = false;
                            unsafe { let _ = ReleaseCapture(); }
                        }
                    }
                    return true;
                }
                "up" => {
                    let (was_down, was_moved) = self.quick_bar.as_mut().map(|qb| {
                        let st = (qb.down, qb.moved);
                        qb.down = false;
                        qb.moved = false;
                        st
                    }).unwrap_or((false, false));
                    if was_down {
                        unsafe { let _ = ReleaseCapture(); }
                        if was_moved {
                            self.save_folders_now();
                            return true;
                        }
                    }
                    if b == 0 {
                        if lx < QBW / 3.0 {
                            self.note_new();
                        } else if lx < QBW * 2.0 / 3.0 {
                            let m = vec![
                                mi("链接任意盘根目录为文件夹框...", Act::FolderMount),
                                mi("新建根目录文件夹框...", Act::FolderNew),
                                mi("新建图标分类框（分组卡片）...", Act::ShelfGroupNew),
                            ];
                            self.toggle(popup::Kind::Menu(m), popup::At::Point(sx, sy));
                        } else {
                            self.island_open_vault();
                        }
                    } else if b == 1 {
                        let m = vec![
                            mi("新建便利贴", Act::NoteNew),
                            sep(),
                            mi("链接任意盘根目录为文件夹框...", Act::FolderMount),
                            mi("新建根目录文件夹框...", Act::FolderNew),
                            mi("新建图标分类框（分组卡片）...", Act::ShelfGroupNew),
                            mi("设置默认新建根目录...", Act::FolderSetRoot),
                            sep(),
                            mi("打开常用 / API 存档", Act::VaultOpen),
                            mi("新增常用 / API 存档...", Act::VaultAdd),
                        ];
                        self.toggle(popup::Kind::Menu(m), popup::At::Point(sx, sy));
                    }
                    return true;
                }
                _ => return true,
            }
        }

        let Some(idx) = self.folders.iter().position(|f| f.surf.hwnd.0 as isize == h) else {
            return false;
        };
        let s = self.scale;
        let lx = x as f32 / s - SHADOW_PAD;
        let ly = y as f32 / s - SHADOW_PAD;
        let (sx, sy) = self.cursor_logical();
        match what {
            "move" => {
                if self.folders[idx].down {
                    let (mut nx, mut ny) = (sx - self.folders[idx].grab.0, sy - self.folders[idx].grab.1);
                    let (fw, fh) = self.folders[idx].size;
                    let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
                    if !alt {
                        const SNAP: f32 = 22.0;
                        let mut peers: Vec<(f32, f32, f32, f32)> = self.folders.iter().enumerate()
                            .filter(|(i, _)| *i != idx)
                            .map(|(_, f)| (f.at.0, f.at.1, f.size.0, f.size.1))
                            .collect();
                        for c in &self.shelves {
                            peers.push((c.at.0, c.at.1, c.size.0, c.size.1));
                        }
                        for l in &self.layers {
                            if l.deep && l.surf.shown.get() && l.size.0 > 10.0 && l.size.1 > 10.0 {
                                peers.push((l.at.0, l.at.1, l.size.0, l.size.1));
                            }
                        }
                        let (mut best_dx, mut best_dy) = (SNAP + 1.0, SNAP + 1.0);
                        let (mut snap_x, mut snap_y) = (nx, ny);
                        for (ox, oy, ow, oh) in peers {
                            for cand in [ox, ox + ow - fw, ox + ow + 16.0, ox - fw - 16.0] {
                                let d = (nx - cand).abs();
                                if d < best_dx { best_dx = d; snap_x = cand; }
                            }
                            for cand in [oy, oy + oh - fh, oy + oh + 12.0, oy - fh - 12.0] {
                                let d = (ny - cand).abs();
                                if d < best_dy { best_dy = d; snap_y = cand; }
                            }
                        }
                        if best_dx <= SNAP { nx = snap_x; }
                        if best_dy <= SNAP { ny = snap_y; }
                    }
                    let (cx, cy) = crate::shelf::clamp_to_displays(self.screen, s, nx, ny, fw, fh);
                    self.folders[idx].moved = true;
                    self.folders[idx].at = (cx, cy);
                    let sp = (SHADOW_PAD * s).round() as i32;
                    let px = self.screen.left + (cx * s).round() as i32;
                    let py = self.screen.top + (cy * s).round() as i32;
                    self.folders[idx].surf.shift(px - sp, py - sp);
                    return true;
                }
                self.folders[idx].mouse = (lx, ly);
                self.folders[idx].dirty = true;
                self.folder_draw_one(idx);
                true
            }
            "leave" => {
                if self.folders[idx].down { return true; }
                if self.folders[idx].mouse.0 >= 0.0 {
                    self.folders[idx].mouse = (-1.0, -1.0);
                    self.folders[idx].dirty = true;
                    self.folder_draw_one(idx);
                }
                true
            }
            "down" => {
                if b == 0 {
                    if matches!(self.folders[idx].hit_at(lx, ly), Some(PortalHit::Header)) {
                        let at = self.folders[idx].at;
                        self.folders[idx].down = true;
                        self.folders[idx].moved = false;
                        self.folders[idx].grab = (sx - at.0, sy - at.1);
                        unsafe { SetCapture(self.folders[idx].surf.hwnd); }
                    }
                }
                true
            }
            "cancel" => {
                if self.folders[idx].down {
                    self.folders[idx].down = false;
                    self.folders[idx].moved = false;
                    unsafe { let _ = ReleaseCapture(); }
                }
                true
            }
            "up" => {
                let was_down = self.folders[idx].down;
                let was_moved = self.folders[idx].moved;
                self.folders[idx].down = false;
                self.folders[idx].moved = false;
                if was_down {
                    unsafe { let _ = ReleaseCapture(); }
                    if was_moved {
                        self.save_folders_now();
                        return true;
                    }
                }
                let hit = self.folders[idx].hit_at(lx, ly).cloned();
                let id = self.folders[idx].id;
                let cur_path = self.folders[idx].cur_path.clone();
                let root_path = self.folders[idx].root_path.clone();
                let color = self.folders[idx].color;
                let fold = self.folders[idx].fold;

                if b == 0 {
                    match hit {
                        Some(PortalHit::Back) => {
                            if norm_path(&cur_path) != norm_path(&root_path) {
                                if let Some(parent) = Path::new(&cur_path).parent() {
                                    let next = parent.to_string_lossy().into_owned();
                                    self.folders[idx].cur_path = next.clone();
                                    self.folders[idx].scroll = 0.0;
                                    self.folders[idx].entries = scan_dir(&next);
                                    self.folders[idx].dirty = true;
                                    self.folder_draw_one(idx);
                                }
                            }
                        }
                        Some(PortalHit::OpenExplorer) => tasks::launch(&cur_path, ""),
                        Some(PortalHit::MinusAlpha) => self.adjust_alpha(-0.05),
                        Some(PortalHit::PlusAlpha) => self.adjust_alpha(0.05),
                        Some(PortalHit::ToggleFold) => {
                            self.toggle_folder_fold(idx);
                        }
                        Some(PortalHit::Item(i)) => {
                            if let Some(e) = self.folders[idx].entries.get(i).cloned() {
                                if e.is_dir {
                                    self.folders[idx].cur_path = e.path.clone();
                                    self.folders[idx].scroll = 0.0;
                                    self.folders[idx].entries = scan_dir(&e.path);
                                    self.folders[idx].dirty = true;
                                    self.folder_draw_one(idx);
                                } else {
                                    tasks::launch(&e.path, "");
                                }
                            }
                        }
                        Some(PortalHit::Header) | None => {
                            let dbl = self.folders[idx].last_click.is_some_and(|t| t.elapsed().as_millis() < 420);
                            if dbl {
                                self.folders[idx].last_click = None;
                                tasks::launch(&cur_path, "");
                            } else {
                                self.folders[idx].last_click = Some(Instant::now());
                            }
                        }
                    }
                } else if b == 1 {
                    let m = if let Some(PortalHit::Item(i)) = hit {
                        if let Some(e) = self.folders[idx].entries.get(i).cloned() {
                            vec![
                                mi("打开", Act::Launch(e.path.clone(), String::new())),
                                mi("在资源管理器中显示", Act::Launch("explorer.exe".into(), format!("/select,\"{}\"", e.path))),
                                mi("删除到回收站", Act::FolderTrash(id, e.path)),
                                sep(),
                                mi("新建子文件夹...", Act::FolderNewSub(id)),
                                mi("刷新列表", Act::FolderRefresh(id)),
                            ]
                        } else {
                            vec![]
                        }
                    } else {
                        vec![
                            mi("在资源管理器中打开", Act::Launch(cur_path, String::new())),
                            mi("新建子文件夹...", Act::FolderNewSub(id)),
                            mi("刷新列表", Act::FolderRefresh(id)),
                            mi("换绑根目录...", Act::FolderRelink(id)),
                            sep(),
                            mi(if fold { "展开此框" } else { "折叠此框" }, Act::FolderFold(id)),
                            mi("颜色：跟随强调色", Act::FolderColor(id, 0)).check(color == 0),
                            mi("颜色：蔚蓝", Act::FolderColor(id, 0x0A84FF)).check(color == 0x0A84FF),
                            mi("颜色：琥珀金", Act::FolderColor(id, 0xFF9500)).check(color == 0xFF9500),
                            mi("颜色：樱粉", Act::FolderColor(id, 0xFF375F)).check(color == 0xFF375F),
                            mi("颜色：翡翠绿", Act::FolderColor(id, 0x28CD41)).check(color == 0x28CD41),
                            mi("颜色：薰衣草", Act::FolderColor(id, 0xAF52DE)).check(color == 0xAF52DE),
                            sep(),
                            mi("链接任意盘根目录为文件夹框...", Act::FolderMount),
                            mi("新建根目录文件夹框...", Act::FolderNew),
                            mi("新建图标分类框（分组卡片）...", Act::ShelfGroupNew),
                            sep(),
                            mi("移除此桌面框（保留硬盘文件）", Act::FolderRemove(id)),
                        ]
                    };
                    if !m.is_empty() {
                        self.toggle(popup::Kind::Menu(m), popup::At::Point(sx, sy));
                    }
                }
                true
            }
            _ => true,
        }
    }
}
