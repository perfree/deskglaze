//! 窗口枚举、应用识别、图标获取、激活与启动。
use crate::admin::{self, Op};
use std::collections::HashMap;
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::DeleteObject;
use windows::Win32::Storage::EnhancedStorage::*;
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub type Pixels = (u32, Vec<u8>);

#[derive(Clone, Debug, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    /// 归组键：打包应用用 AUMID，桌面应用用小写 exe 路径，网页应用两者相加
    pub key: String,
    pub exe: String,
    pub aumid: String,
    pub title: String,
    /// 所在的显示器
    pub mon: isize,
}

pub fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 1024];
        let mut n = b.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&b[..n as usize]))
    }
}

/// 进程的启动时间，查不到返回 0。pid 会被系统重复使用，两者都相同才是同一个进程
pub fn start_of(pid: u32) -> u64 {
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return 0 };
        let mut t = [FILETIME::default(); 4];
        let [a, b, c, d] = &mut t;
        let r = GetProcessTimes(h, a, b, c, d);
        let _ = CloseHandle(h);
        if r.is_ok() { (t[0].dwHighDateTime as u64) << 32 | t[0].dwLowDateTime as u64 } else { 0 }
    }
}

fn process_aumid(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut b = [0u16; 256];
        let mut n = b.len() as u32;
        let r = GetApplicationUserModelId(h, &mut n, Some(PWSTR(b.as_mut_ptr())));
        let _ = CloseHandle(h);
        (r == ERROR_SUCCESS && n > 1).then(|| String::from_utf16_lossy(&b[..n as usize - 1]))
    }
}

fn prop_string(ps: &IPropertyStore, k: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let v = ps.GetValue(k).ok()?;
        let p = PropVariantToStringAlloc(&v).ok()?;
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as _));
        (!s.is_empty()).then_some(s)
    }
}

fn window_aumid(h: HWND) -> Option<String> {
    let ps: IPropertyStore = unsafe { SHGetPropertyStoreForWindow(h) }.ok()?;
    prop_string(&ps, &PKEY_AppUserModel_ID)
}

pub fn title_of(h: HWND) -> String {
    let mut b = [0u16; 256];
    // GetWindowText 对其他进程不发送消息，不会因对方卡死而阻塞
    let n = unsafe { GetWindowTextW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

pub fn class_of(h: HWND) -> String {
    let mut b = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}

pub fn cloaked(h: HWND) -> u32 {
    let mut c = 0u32;
    unsafe { let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut _ as _, 4); }
    c
}

pub fn key_for(exe: &str, aumid: &str) -> String {
    if aumid.contains('!') { return aumid.to_lowercase(); }
    let e = exe.to_lowercase();
    // 浏览器安装的网页应用各自独立成组
    if aumid.contains("_crx_") || aumid.contains("-pwa") { return format!("{e}|{}", aumid.to_lowercase()); }
    e
}

pub struct Tasks {
    cache: HashMap<isize, (u32, String, String)>,
    vdm: Option<IVirtualDesktopManager>,
}

impl Tasks {
    pub fn new() -> Tasks {
        Tasks { cache: HashMap::new(), vdm: unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() } }
    }

    fn eligible(&self, h: HWND) -> bool {
        unsafe {
            if !IsWindowVisible(h).as_bool() { return false; }
            let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
            let app = ex.contains(WS_EX_APPWINDOW);
            if ex.contains(WS_EX_TOOLWINDOW) && !app { return false; }
            if ex.contains(WS_EX_NOACTIVATE) && !app { return false; }
            let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
            if !owner.0.is_null() && !app { return false; }
            if !GetPropW(h, w!("ITaskList_Deleted")).0.is_null() { return false; }
            match cloaked(h) {
                0 => {}
                // 被 Shell 隐藏：其他虚拟桌面上的真实窗口要保留，挂起的 UWP 幽灵窗口要丢弃
                2 => if self.vdm.as_ref().and_then(|v| v.IsWindowOnCurrentVirtualDesktop(h).ok()).is_none_or(|b| b.as_bool()) { return false },
                _ => return false,
            }
            !matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow")
        }
    }

    pub fn list(&mut self) -> Vec<Win> {
        unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
            (*(l.0 as *mut Vec<HWND>)).push(h);
            true.into()
        }
        let mut all: Vec<HWND> = Vec::with_capacity(256);
        unsafe { let _ = EnumWindows(Some(cb), LPARAM(&mut all as *mut _ as isize)); }
        let me = std::process::id();
        let mut out = vec![];
        for h in all {
            if !self.eligible(h) { continue; }
            let pid = crate::taskbar::pid_of(h);
            if pid == me { continue; }
            let id = h.0 as isize;
            let fresh = self.cache.get(&id).is_none_or(|c| c.0 != pid);
            if fresh {
                let exe = exe_of(pid).unwrap_or_default();
                let aumid = window_aumid(h).or_else(|| process_aumid(pid)).unwrap_or_default();
                // UWP 宿主窗口可能尚未写入 AUMID，下次再认
                if exe.to_lowercase().ends_with("applicationframehost.exe") && aumid.is_empty() { continue; }
                self.cache.insert(id, (pid, exe, aumid));
            }
            let (_, exe, aumid) = self.cache[&id].clone();
            let title = title_of(h);
            if title.is_empty() && exe.is_empty() { continue; }
            out.push(Win { hwnd: id, key: key_for(&exe, &aumid), exe, aumid, title, mon: crate::view::note_mon(id) });
        }
        self.cache.retain(|k, _| out.iter().any(|w| w.hwnd == *k));
        crate::view::keep_mons(|k| out.iter().any(|w| w.hwnd == k));
        // Z 序会变，按句柄排序保证稳定
        out.sort_by_key(|w| w.hwnd);
        out
    }
}

pub fn hw(h: isize) -> HWND { HWND(h as _) }

pub fn activate(h: isize) {
    let w = hw(h);
    unsafe {
        // 管理员窗口不接受普通权限的还原请求，交给助手
        if IsIconic(w).as_bool() && !ShowWindowAsync(w, SW_RESTORE).as_bool() { return admin::send(Op::Restore, h); }
        if !SetForegroundWindow(w).as_bool() { SwitchToThisWindow(w, true); }
    }
}
/// 用 WM_SYSCOMMAND 让应用自己处理；管理员窗口会被系统拒绝，转交助手
fn command(h: isize, c: u32, op: Op) {
    let r = unsafe { PostMessageW(Some(hw(h)), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0)) };
    if r.is_err_and(|e| e.code() == E_ACCESSDENIED) { admin::send(op, h); }
}
pub fn minimize(h: isize) { command(h, SC_MINIMIZE, Op::Min); }
pub fn close(h: isize) { command(h, SC_CLOSE, Op::Close); }
pub fn zoom(h: isize) {
    if unsafe { IsZoomed(hw(h)) }.as_bool() { command(h, SC_RESTORE, Op::Restore) } else { command(h, SC_MAXIMIZE, Op::Max) }
}

// ---------- 图标与名称 ----------

pub fn shell_icon(target: &str, size: i32) -> Option<Pixels> {
    unsafe {
        let it: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        let hb = it.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let p = crate::gfx::hbitmap_pixels(hb);
        let _ = DeleteObject(hb.into());
        p.filter(|p| p.1.chunks_exact(4).any(|c| c[3] != 0))
    }
}

/// 应用自己没有图标，系统给的是「空白文档」或通用窗口图标
pub fn generic(target: &str) -> bool {
    unsafe {
        let stock = |id| { let mut i = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() }; SHGetStockIconInfo(id, SHGSI_SYSICONINDEX, &mut i).ok().map(|_| i.iSysImageIndex) };
        let Ok(it) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(target), None) else { return false };
        let Ok(id) = SHGetIDListFromObject(&it) else { return false };
        let mut f = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(PCWSTR(id as _), Default::default(), Some(&mut f), size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_SYSICONINDEX) != 0;
        CoTaskMemFree(Some(id as _));
        ok && [SIID_DOCNOASSOC, SIID_APPLICATION].into_iter().filter_map(stock).any(|i| i == f.iIcon)
    }
}

pub fn is_image(p: &str) -> bool {
    let l = p.to_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".webp"].iter().any(|e| l.ends_with(e))
}

/// 图片文件 → 正方形图标，保持比例、居中，边长不超过 size
pub fn image_icon(path: &str, size: i32) -> Option<Pixels> {
    if std::fs::metadata(path).ok()?.len() > 16 << 20 { return None; }
    image_bytes(&std::fs::read(path).ok()?, size)
}
pub fn image_bytes(b: &[u8], size: i32) -> Option<Pixels> {
    use windows::Win32::Graphics::Imaging::*;
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let d = f.CreateDecoderFromStream(&SHCreateMemStream(Some(b))?, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let s = d.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        s.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 { return None; }
        let n = size as u32;
        let k = (n as f32 / w.max(h) as f32).min(1.0);
        let (tw, th) = (((w as f32 * k) as u32).clamp(1, n), ((h as f32 * k) as u32).clamp(1, n));
        let z = f.CreateBitmapScaler().ok()?;
        z.Initialize(&s, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let c = f.CreateFormatConverter().ok()?;
        c.Initialize(&z, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut v = vec![0u8; (tw * th * 4) as usize];
        c.CopyPixels(std::ptr::null(), tw * 4, &mut v).ok()?;
        Some(crate::gfx::square(tw as i32, th as i32, v))
    }
}

pub fn window_icon(h: isize) -> Option<Pixels> {
    unsafe {
        let ask = |k: u32| {
            let mut r = 0usize;
            SendMessageTimeoutW(hw(h), WM_GETICON, WPARAM(k as usize), LPARAM(0), SMTO_ABORTIFHUNG, 80, Some(&mut r));
            r as isize
        };
        let mut i = ask(ICON_BIG);
        if i == 0 { i = GetClassLongPtrW(hw(h), GCLP_HICON) as isize; }
        if i == 0 { i = ask(ICON_SMALL2); }
        if i == 0 { return None; }
        crate::gfx::hicon_pixels(HICON(i as _))
    }
}

pub fn stock_icon(id: SHSTOCKICONID) -> Option<Pixels> {
    unsafe {
        let mut i = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        SHGetStockIconInfo(id, SHGSI_ICONLOCATION, &mut i).ok()?;
        let mut ic = HICON::default();
        SHDefExtractIconW(PCWSTR(i.szPath.as_ptr()), i.iIcon, 0, Some(&mut ic), None, 96).ok().ok()?;
        let p = crate::gfx::hicon_pixels(ic);
        let _ = DestroyIcon(ic);
        p
    }
}

static BIN_FULL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn bin_cached() -> bool {
    BIN_FULL.load(std::sync::atomic::Ordering::SeqCst)
}

fn user_sid() -> Option<&'static str> {
    static SID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    SID.get_or_init(|| unsafe {
        use windows::Win32::Security::{Authorization::ConvertSidToStringSidW, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut need = 0u32;
        let _ = GetTokenInformation(tok, TokenUser, None, 0, &mut need);
        if (need as usize) < size_of::<TOKEN_USER>() { let _ = CloseHandle(tok); return None; }
        let mut buf = vec![0u64; (need as usize).div_ceil(size_of::<u64>())];
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as _), (buf.len() * size_of::<u64>()) as u32, &mut need).is_ok();
        let _ = CloseHandle(tok);
        if !ok { return None; }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut p = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut p).ok()?;
        let s = p.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(p.0 as _)));
        s
    }).as_deref()
}

fn has_bin_entry(pat: &str) -> bool {
    use windows::Win32::Storage::FileSystem::*;
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = FindFirstFileExW(&HSTRING::from(pat), FindExInfoBasic, &mut fd as *mut _ as _, FindExSearchNameMatch, None, FIND_FIRST_EX_FLAGS(0)) else {
            return false;
        };
        let mut found = false;
        loop {
            if fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 {
                found = true;
                break;
            }
            if FindNextFileW(h, &mut fd).is_err() { break; }
        }
        let _ = FindClose(h);
        found
    }
}

/// 快速判断回收站是否非空：只探测本地卷 `$Recycle.Bin` 是否存在任意 `$I*` 条目，找到第 1 个即停。
/// 避免 `SHQueryRecycleBinW` 全量遍历所有条目（文件多或被安全软件 Hook `CreateFileW` 时会耗时数分钟）。
pub fn bin_full() -> bool {
    use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    use windows::Win32::System::Diagnostics::Debug::{SetThreadErrorMode, SEM_FAILCRITICALERRORS, THREAD_ERROR_MODE};
    let sid = user_sid();
    unsafe {
        let mut prev = THREAD_ERROR_MODE(0);
        let changed = SetThreadErrorMode(SEM_FAILCRITICALERRORS, Some(&mut prev)).is_ok();
        let mask = GetLogicalDrives();
        let mut full = false;
        for i in 0..26u32 {
            if mask & (1 << i) == 0 { continue; }
            let drive = (b'A' + i as u8) as char;
            let root = HSTRING::from(format!("{drive}:\\"));
            // 3 = DRIVE_FIXED, 2 = DRIVE_REMOVABLE（不触碰光驱和网络驱动器）
            let dt = GetDriveTypeW(&root);
            if dt != 3 && dt != 2 { continue; }
            if let Some(sid) = sid {
                if has_bin_entry(&format!("{drive}:\\$Recycle.Bin\\{sid}\\$I*")) { full = true; break; }
            }
            // FAT32 / exFAT 等无 SID 子目录的卷直接将 `$I*` 放在 `$Recycle.Bin` 下
            if has_bin_entry(&format!("{drive}:\\$Recycle.Bin\\$I*")) { full = true; break; }
        }
        if changed { let _ = SetThreadErrorMode(prev, None); }
        full
    }
}

/// 后台核对回收站状态，避免阻塞界面线程；查询期间又有请求则结束后再查一次
pub fn bin_async(ui: HWND) {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    static WANT: AtomicUsize = AtomicUsize::new(0);
    if WANT.fetch_add(1, SeqCst) > 0 { return; }
    let ui = ui.0 as isize;
    let r = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || loop {
        let n = WANT.load(SeqCst);
        let v = bin_full();
        if BIN_FULL.swap(v, SeqCst) != v {
            unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_BIN), LPARAM(0)); }
        }
        if WANT.compare_exchange(n, 0, SeqCst, SeqCst).is_ok() { return; }
    });
    if r.is_err() { WANT.store(0, SeqCst); }
}

pub fn display_name(target: &str) -> Option<String> {
    unsafe {
        if target.to_lowercase().ends_with(".exe") {
            let ps: Option<IPropertyStore> = SHGetPropertyStoreFromParsingName(&HSTRING::from(target), None, GPS_DEFAULT).ok();
            if let Some(d) = ps.and_then(|p| prop_string(&p, &PKEY_FileDescription)) { return Some(d); }
        }
        let it: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        let p = it.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(|s| s.trim_end_matches(".lnk").trim_end_matches(".exe").to_string())
    }
}

/// 快捷方式 → (目标 exe, AUMID)
pub fn resolve_link(path: &str) -> Option<(String, String)> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        let _ = l.GetPath(&mut b, std::ptr::null_mut(), 0);
        let n = b.iter().position(|&c| c == 0).unwrap_or(0);
        let id = l.cast::<IPropertyStore>().ok().and_then(|p| prop_string(&p, &PKEY_AppUserModel_ID)).unwrap_or_default();
        Some((String::from_utf16_lossy(&b[..n]), id))
    }
}

/// 固定项目标 → 归组键
pub fn target_key(t: &str) -> String {
    if let Some(a) = t.strip_prefix("shell:AppsFolder\\") {
        // AppsFolder 里的桌面应用会以 {已知文件夹GUID}\路径 或自定义 AUMID 表示
        if a.contains('!') { return a.to_lowercase(); }
        if let Some(p) = appsfolder_exe(t) { return p.to_lowercase(); }
        return a.to_lowercase();
    }
    if t.to_lowercase().ends_with(".lnk") {
        if let Some((exe, id)) = resolve_link(t) {
            if exe.is_empty() && t.to_lowercase().ends_with("file explorer.lnk") {
                return format!("{}\\explorer.exe", std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())).to_lowercase();
            }
            return key_for(&exe, &id);
        }
    }
    t.to_lowercase()
}

fn appsfolder_exe(t: &str) -> Option<String> {
    unsafe {
        let it: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(t), None).ok()?;
        let p = it.GetString(&PKEY_Link_TargetParsingPath).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.filter(|s| s.to_lowercase().ends_with(".exe"))
    }
}

// ---------- 启动 ----------

/// 把文件放进剪贴板，可在资源管理器里粘贴
pub fn copy_files(v: &[String]) {
    let mut w: Vec<u16> = v.iter().flat_map(|f| f.encode_utf16().chain([0])).collect();
    w.push(0);
    let d = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    // 15 = CF_HDROP
    unsafe { put_clip(15, &[std::slice::from_raw_parts(&d as *const _ as *const u8, size_of::<DROPFILES>()), std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2)].concat()); }
}
/// 把文件拖出去（系统标准拖放，松手才返回）；返回是否放下了
pub fn drag_files(v: &[String]) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::*;
    if v.is_empty() { return false; }
    unsafe {
        let ids: Vec<_> = v.iter().map(|f| ILCreateFromPathW(&HSTRING::from(f)).cast_const()).filter(|p| !p.is_null()).collect();
        let r = (|| -> windows::core::Result<bool> {
            let d: IDataObject = SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, &BHID_DataObject)?;
            OleInitialize(None)?;
            let r = SHDoDragDrop(None, &d, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
            OleUninitialize();
            Ok(r?.0 != 0)
        })();
        for p in ids { ILFree(Some(p)); }
        r.unwrap_or(false)
    }
}
pub fn copy_text(s: &str) {
    let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe { put_clip(13, std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2)); }
}
unsafe fn put_clip(kind: u32, data: &[u8]) {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return };
    let p = GlobalLock(m) as *mut u8;
    if p.is_null() { return; }
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    let _ = GlobalUnlock(m);
    if OpenClipboard(None).is_err() { return; }
    let _ = EmptyClipboard();
    // 成功后内存归系统
    let _ = SetClipboardData(kind, Some(HANDLE(m.0)));
    let _ = CloseClipboard();
}
/// 剪贴板历史用的全文。密码管理器等声明「不要记录」的内容返回 None
pub fn clip_note() -> Option<String> {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    unsafe {
        // 复制的程序可能还占着剪贴板
        let mut n = 0;
        while OpenClipboard(None).is_err() { n += 1; if n > 5 { return None; } std::thread::sleep(std::time::Duration::from_millis(8)); }
        let id = |s: PCWSTR| RegisterClipboardFormatW(s);
        let barred = [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("Clipboard Viewer Ignore")].into_iter().any(|s| IsClipboardFormatAvailable(id(s)).is_ok())
            || GetClipboardData(id(w!("CanIncludeInClipboardHistory"))).ok().is_some_and(|h| { let g = HGLOBAL(h.0); let p = GlobalLock(g) as *const u32; let no = !p.is_null() && GlobalSize(g) >= 4 && *p == 0; let _ = GlobalUnlock(g); no });
        let t = if barred { None } else { GetClipboardData(13).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() { return None; }
            // 太长的不留，免得占内存
            let v = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
            let n = v.iter().position(|c| *c == 0).unwrap_or(v.len());
            let s = (n <= 65536).then(|| String::from_utf16_lossy(&v[..n]));
            let _ = GlobalUnlock(g);
            s
        }) };
        let _ = CloseClipboard();
        t.filter(|s| !s.trim().is_empty())
    }
}

/// 剪贴板里的文字（第一行）
pub fn clip_text() -> String {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    unsafe {
        if OpenClipboard(None).is_err() { return String::new(); }
        let t = GetClipboardData(13).ok().and_then(|h| {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if p.is_null() { return None; }
            let v = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
            let s = String::from_utf16_lossy(&v[..v.iter().position(|c| *c == 0).unwrap_or(v.len())]);
            let _ = GlobalUnlock(g);
            Some(s)
        }).unwrap_or_default();
        let _ = CloseClipboard();
        t.lines().next().unwrap_or("").trim().to_string()
    }
}

/// 展开 %APPDATA% 这类环境变量
fn env_path(s: &str) -> String {
    if !s.contains('%') || s.contains("://") { return s.into(); }
    let mut b = [0u16; 2048];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(&HSTRING::from(s), Some(&mut b)) } as usize;
    if n == 0 || n > b.len() { s.into() } else { String::from_utf16_lossy(&b[..n - 1]) }
}

pub fn launch(target: &str, args: &str) {
    // runas: 前缀表示以管理员身份运行，由系统弹出确认
    let (target, admin) = match target.strip_prefix("runas:") { Some(t) => (t, true), None => (target, false) };
    let (t, a) = (env_path(target), args.to_string());
    // 独立线程：某些 Shell 扩展会卡很久
    let _ = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (f, p) = (HSTRING::from(&t), HSTRING::from(&a));
        let dir = std::path::Path::new(&t).parent().filter(|_| t.contains(":\\")).map(|d| HSTRING::from(d.as_os_str())).unwrap_or_default();
        let mut i = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOASYNC, lpFile: PCWSTR(f.as_ptr()), lpVerb: if admin { w!("runas") } else { PCWSTR::null() },
            lpParameters: if a.is_empty() { PCWSTR::null() } else { PCWSTR(p.as_ptr()) },
            lpDirectory: if dir.is_empty() { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) },
            nShow: SW_SHOWNORMAL.0, ..Default::default()
        };
        if let Err(e) = ShellExecuteExW(&mut i) { crate::config::log(&format!("启动失败 {t}: {e}")); }
        CoUninitialize();
    });
}

pub fn recycle(files: &[String], ui: HWND) {
    let mut from: Vec<u16> = files.iter().flat_map(|f| f.encode_utf16().chain([0])).collect();
    from.push(0);
    let ui = ui.0 as isize;
    let _ = std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // FOF_ALLOWUNDO：只进回收站，绝不直接删除；放不进回收站时系统会弹窗询问
        let mut o = SHFILEOPSTRUCTW { wFunc: FO_DELETE, pFrom: PCWSTR(from.as_ptr()), fFlags: (FOF_ALLOWUNDO.0 | FOF_WANTNUKEWARNING.0) as u16, ..Default::default() };
        let _ = SHFileOperationW(&mut o);
        CoUninitialize();
        bin_async(HWND(ui as _));
    });
}

/// 发送组合键，如 [VK_LWIN, VK_N]
pub fn keys(ks: &[VIRTUAL_KEY]) {
    let mk = |k: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, ..Default::default() } },
    };
    let v: Vec<INPUT> = ks.iter().map(|&k| mk(k, false)).chain(ks.iter().rev().map(|&k| mk(k, true))).collect();
    unsafe { SendInput(&v, size_of::<INPUT>() as i32); }
}

/// 开始菜单全部应用，已标好分类
/// 带盘符的路径且文件已不在。「::{…}」是资源管理器、控制面板这类系统入口，不是路径
pub fn gone(p: &str) -> bool {
    let b = p.as_bytes();
    b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && !std::path::Path::new(p).exists()
}
pub fn all_apps() -> Vec<crate::launcher::Item> {
    let mut v = vec![];
    unsafe {
        let Ok(f): windows::core::Result<IShellItem> = SHCreateItemFromParsingName(w!("shell:AppsFolder"), None) else { return vec![] };
        let Ok(e): windows::core::Result<IEnumShellItems> = f.BindToHandler(None, &BHID_EnumItems) else { return vec![] };
        let own = |p: PWSTR| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); s };
        loop {
            let mut it = [None];
            if e.Next(&mut it, None).is_err() { break; }
            let Some(it) = it[0].take() else { break };
            let get = |k| it.GetDisplayName(k).ok().map(own);
            let (Some(n), Some(id)) = (get(SIGDN_NORMALDISPLAY), get(SIGDN_PARENTRELATIVEPARSING)) else { continue };
            let i2 = it.cast::<IShellItem2>().ok();
            let prop = |k: &PROPERTYKEY| i2.as_ref().and_then(|i| i.GetString(k).ok()).map(own).unwrap_or_default();
            let (path, args) = (prop(&PKEY_Link_TargetParsingPath), prop(&PKEY_Link_Arguments));
            let mut i = crate::launcher::Item::new(&n, &id, &path, &args);
            // 程序已经删掉、只剩快捷方式的失效入口
            if gone(&path) { i.tier = 2; }
            v.push((i, path, args));
        }
    }
    crate::launcher::demote(&mut v);
    let mut v: Vec<_> = v.into_iter().map(|x| x.0).collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v.dedup_by(|a, b| a.target == b.target);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bin_entry_matches_only_index_files() {
        let dir = std::env::temp_dir().join(format!("deskglaze_bin_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pat = format!("{}\\$I*", dir.display());
        assert!(!has_bin_entry(&pat));
        std::fs::write(dir.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        std::fs::write(dir.join("$R123456.txt"), b"data").unwrap();
        std::fs::create_dir(dir.join("$Isubdir")).unwrap();
        assert!(!has_bin_entry(&pat));
        std::fs::write(dir.join("$I123456.txt"), b"meta").unwrap();
        assert!(has_bin_entry(&pat));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bin_full_is_fast() {
        let t = std::time::Instant::now();
        let _ = bin_full();
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "bin_full took {:?}", t.elapsed());
    }
}
