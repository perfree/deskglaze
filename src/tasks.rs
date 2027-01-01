//! 窗口枚举、应用识别、图标获取、激活与启动。
use crate::admin::{self, Op};
use std::collections::HashMap;
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Win {
    pub hwnd: isize,
    /// 归组键：打包应用用 AUMID，桌面应用用小写 exe 路径，网页应用两者相加，Java / Python 程序见 Prog
    pub key: String,
    pub exe: String,
    pub aumid: String,
    pub title: String,
    /// 所在的显示器
    pub mon: isize,
    /// 在别的虚拟桌面上，这里不列出（见 App::scan）
    pub away: bool,
    /// Java / Python 程序怎样再次打开：(程序, 参数)；空的是没有把握，不能固定
    pub open: (String, String),
}

/// 由 Java、Python 代为启动的程序。它们的 exe 都一样，要看命令行才知道是谁
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Prog {
    pub key: String,
    /// 再次打开用的参数。命令行里可能有登录令牌（Minecraft 就是），而固定项要写进配置文件，
    /// 所以只有「几个无害的选项 + 完整路径的 jar 或脚本」才给，其余一律留空
    pub args: String,
}

/// 是不是代为启动别的程序的 exe
pub fn host(exe: &str) -> Option<&'static str> {
    let e = exe.rsplit(['\\', '/']).next()?.to_ascii_lowercase();
    let n = e.strip_suffix(".exe")?;
    if n == "java" || n == "javaw" { return Some("java"); }
    // python、pythonw、python3.13 等
    let v = n.strip_prefix("python")?;
    v.strip_prefix('w').unwrap_or(v).chars().all(|c| c.is_ascii_digit() || c == '.').then_some("python")
}

/// 从参数（不含 exe 本身）认出是哪个程序；直接打开解释器的返回 None
pub fn prog(exe: &str, args: &[String]) -> Option<Prog> {
    let h = host(exe)?;
    let Entry { id, absolute_file, safe } = program_entry(h, args)?;
    let ok = safe && absolute_file && !args.iter().any(|a| a.contains(['|', '"', '\n', '\r']) || a.ends_with('\\'));
    Some(Prog {
        key: format!("{h}|{}", id.replace('/', "\\").to_lowercase()),
        args: if ok { args.iter().map(|a| if a.contains(' ') { format!("\"{a}\"") } else { a.clone() }).collect::<Vec<_>>().join(" ") } else { String::new() },
    })
}

struct Entry<'a> { id: &'a str, absolute_file: bool, safe: bool }

// 归组和默认工作目录共用入口判断。入口后面可以有手填参数，但不能自动保存进程的这些参数。
fn program_entry<'a>(h: &str, args: &'a [String]) -> Option<Entry<'a>> {
    let (mut i, mut safe) = (0, true);
    while let Some(a) = args.get(i) {
        let next = args.get(i + 1);
        let (id, file) = match (h, a.as_str()) {
            ("java", "-jar") => (next?, true),
            ("java", "-m" | "--module") | ("python", "-m") => (next?, false),
            ("java", "-cp" | "-classpath" | "--class-path" | "-p" | "--module-path" | "--upgrade-module-path" | "--add-modules" | "--limit-modules" | "--add-opens" | "--add-exports" | "--add-reads")
            | ("python", "-W" | "-X") => { safe = false; i += 2; continue; }
            ("python", "-c" | "-") => return None,
            (_, s) if s.starts_with(['-', '@']) => {
                safe &= if h == "java" { ["-X", "-ea", "-Dfile.encoding=", "-Dsun.", "-Dswing.", "-Dawt."].iter().any(|p| s.starts_with(p)) } else { !s.starts_with("--") && s.len() <= 4 };
                i += 1;
                continue;
            }
            // Java 的主类没有类路径打不开；Python 的就是脚本
            _ => (a, h == "python"),
        };
        let end = if a == id { i + 1 } else { i + 2 };
        let absolute_file = file && matches!(id.as_bytes().get(1..3), Some(b":\\" | b":/"));
        return Some(Entry { id, absolute_file, safe: safe && end == args.len() });
    }
    None
}

fn split_cmd(s: &str) -> Vec<String> {
    if s.trim().is_empty() { return vec![]; }
    unsafe {
        let mut n = 0;
        let p = CommandLineToArgvW(&HSTRING::from(s), &mut n);
        if p.is_null() { return vec![]; }
        let v = (0..n as usize).map(|i| (*p.add(i)).to_string().unwrap_or_default()).collect();
        let _ = LocalFree(Some(HLOCAL(p as _)));
        v
    }
}
/// 只有参数、没有 exe 的一段（快捷方式、固定项里的）
fn split_args(s: &str) -> Vec<String> { split_cmd(&format!("x {s}")).into_iter().skip(1).collect() }

#[link(name = "ntdll")]
unsafe extern "system" { fn NtQueryInformationProcess(h: HANDLE, class: i32, buf: *mut std::ffi::c_void, len: u32, need: *mut u32) -> i32; }

/// 进程的命令行。可能含有令牌、密码，不要写进日志和配置
fn cmd_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        // 60 是 ProcessCommandLineInformation：开头一个 UNICODE_STRING，文字紧跟在后面
        let mut need = 0u32;
        NtQueryInformationProcess(h, 60, std::ptr::null_mut(), 0, &mut need);
        let mut b = vec![0u64; (need as usize).clamp(16, 1 << 17).div_ceil(8)];
        let r = NtQueryInformationProcess(h, 60, b.as_mut_ptr() as _, (b.len() * 8) as u32, &mut need);
        let _ = CloseHandle(h);
        if r < 0 { return None; }
        let u = &*(b.as_ptr() as *const UNICODE_STRING);
        if u.Buffer.is_null() { return None; }
        Some(String::from_utf16_lossy(std::slice::from_raw_parts(u.Buffer.0, u.Length as usize / 2)))
    }
}

/// 自带 Java 的软件常用相对路径启动（FinalShell 是 .\jre\bin\java.exe -jar finalshell.jar）。
/// 拿命令行里的 exe 和它的完整路径对照，去掉相同的结尾，剩下的就是启动时的文件夹。
/// 只写了 java 的是从 PATH 里找到的，看不出来
fn start_dir<'a>(exe: &'a str, a: &str) -> Option<&'a str> {
    let a = a.replace('/', "\\").to_ascii_lowercase();
    if !a.contains('\\') || a.contains(':') || a.starts_with('\\') || a.split('\\').any(|p| p == "..") { return None; }
    let a = a.trim_start_matches(".\\");
    let tail = if a.ends_with(".exe") { format!("\\{a}") } else { format!("\\{a}.exe") };
    // 只改 ASCII 的大小写，长度不变，截出来的位置才对得上
    exe.to_ascii_lowercase().ends_with(&tail).then(|| &exe[..exe.len() - tail.len()])
}
/// 把最后那个相对路径的 jar 或脚本补成完整的。v 是整条命令行；补完仍不能放心再次打开的返回 None
fn whole(exe: &str, v: &[String]) -> Option<(Prog, String)> {
    let (a, args) = v.split_first()?;
    let (last, rest) = args.split_last()?;
    let rel = last.replace('/', "\\");
    let rel = rel.trim_start_matches(".\\");
    if rel.is_empty() || rel.contains(':') || rel.starts_with('\\') || rel.split('\\').any(|p| p == "..") { return None; }
    let file = format!("{}\\{rel}", start_dir(exe, a)?);
    let args: Vec<String> = rest.iter().cloned().chain([file.clone()]).collect();
    Some((prog(exe, &args).filter(|p| !p.args.is_empty())?, file))
}

/// 这个进程在运行哪个 Java / Python 程序，以及用什么再次打开
fn prog_of(pid: u32, exe: &str) -> Option<(Prog, String)> {
    host(exe)?;
    let v = split_cmd(&cmd_of(pid)?);
    let p = prog(exe, v.get(1..)?)?;
    if p.args.is_empty() {
        // 启动它的程序可能另外指定了文件夹，所以要看文件在不在
        if let Some((p, _)) = whole(exe, &v).filter(|w| std::path::Path::new(&w.1).is_file()) {
            // 直接打开 java.exe 会多出一个控制台窗口，旁边有 javaw.exe 就用它
            let quiet = std::path::Path::new(exe).with_file_name("javaw.exe");
            let java = exe.to_ascii_lowercase().ends_with("\\java.exe") && quiet.is_file();
            return Some((p, if java { quiet.to_string_lossy().into_owned() } else { exe.into() }));
        }
    }
    // 虚拟环境里的 python 会转去运行原版，命令行里留着的才是虚拟环境的那个
    let a = &v[0];
    let via = a.contains(":\\") && host(a) == host(exe) && std::path::Path::new(a).is_file();
    Some((p, if via { a.clone() } else { exe.into() }))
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

pub fn process_aumid(pid: u32) -> Option<String> {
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

fn chrome(exe: &str) -> bool {
    exe.rsplit(['\\', '/']).next().is_some_and(|s| s.eq_ignore_ascii_case("chrome.exe"))
}

// Chrome 多个用户可共用一个进程。只从窗口的重启属性、快捷方式或窗口 AUMID 认目录，
// 不保存重启命令中的网址或其它参数。普通 Default 沿用原键，PWA 仍按各自的 ID。
fn chrome_profile(exe: &str, id: &str, argv: &[String]) -> Option<Prog> {
    if !chrome(exe) || id.contains('!') || id.contains("_crx_") || id.contains("-pwa") { return None; }
    let arg = argv.iter().rev().find_map(|s| s.strip_prefix("--profile-directory="));
    let name = if let Some(p) = arg {
        if p.eq_ignore_ascii_case("Default") || p.is_empty() || p == "." || p == ".."
            || p.contains(['/', '\\', ':', '"', '|']) || p.chars().any(char::is_control) { return None; }
        p.to_owned()
    } else {
        let lower = id.to_ascii_lowercase();
        let (_, n) = lower.rsplit_once(".userdata.profile")?;
        if n.is_empty() || !n.bytes().all(|d| d.is_ascii_digit()) { return None; }
        format!("Profile {n}")
    };
    Some(Prog {
        key: format!("{}|profile:{}", steady(exe).to_lowercase(), name.to_lowercase()),
        args: format!("--profile-directory=\"{name}\""),
    })
}

fn window_identity(h: HWND, pid: u32, exe: &str) -> (String, Option<(Prog, String)>) {
    let ps: Option<IPropertyStore> = unsafe { SHGetPropertyStoreForWindow(h) }.ok();
    let id = ps.as_ref().and_then(|ps| prop_string(ps, &PKEY_AppUserModel_ID))
        .or_else(|| process_aumid(pid)).unwrap_or_default();
    let prog = if chrome(exe) {
        let cmd = ps.as_ref().and_then(|ps| prop_string(ps, &PKEY_AppUserModel_RelaunchCommand));
        let args = cmd.as_deref().map(split_cmd).unwrap_or_default();
        chrome_profile(exe, &id, &args).map(|p| (p, exe.to_owned()))
    } else { prog_of(pid, exe) };
    (id, prog)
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
    #[cfg(feature = "shot")]
    if crate::shot::away(h) { return 2; }
    let mut c = 0u32;
    unsafe { let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut _ as _, 4); }
    c
}

/// 开始菜单或系统搜索开着时它的位置。通知中心、输入法等也是这个窗口类，要看是哪个程序
pub fn start_rect() -> Option<RECT> {
    unsafe {
        let h = GetForegroundWindow();
        if class_of(h) != "Windows.UI.Core.CoreWindow" || !IsWindowVisible(h).as_bool() || cloaked(h) != 0 { return None; }
        let exe = exe_of(crate::taskbar::pid_of(h))?.to_lowercase();
        // 新版 Windows 11 打开开始菜单时，前台是 SearchHost；Windows 10 的搜索是 SearchApp 或 SearchUI
        if !["startmenuexperiencehost.exe", "searchhost.exe", "searchapp.exe", "searchui.exe"].contains(&exe.rsplit('\\').next()?) { return None; }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok().map(|_| r)
    }
}

/// 几何与样式判定：是不是应用自己画的贴边置顶消息弹窗（如 QQ、微信、飞书、Telegram 等的右下角/角落通知卡片）
pub fn is_floating_popup_window(r: RECT, mon: RECT, scale: f32, ex: u32, non_taskbar: bool, is_menu: bool) -> bool {
    if is_menu || ex & WS_EX_TOPMOST.0 == 0 || !non_taskbar { return false; }
    let s = scale.max(0.5);
    let (w, h) = ((r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s);
    if !(120.0..=640.0).contains(&w) || !(40.0..=320.0).contains(&h) { return false; }
    let dl = (r.left - mon.left) as f32 / s;
    let dr = (mon.right - r.right) as f32 / s;
    let dt = (r.top - mon.top) as f32 / s;
    let db = (mon.bottom - r.bottom) as f32 / s;
    let near_corner = (dl <= 120.0 || dr <= 120.0) && (dt <= 420.0 || db <= 420.0);
    let top_center = dt <= 160.0 && (((r.left + r.right) - (mon.left + mon.right)).abs() as f32 / (2.0 * s)) <= 140.0;
    near_corner || top_center
}

fn popup_owner_matches(who: &crate::tray::Who, exe: &str, pid: u32) -> bool {
    who.exe.eq_ignore_ascii_case(exe) && who.instance_pid().is_none_or(|owner| owner == pid)
}

/// 该桌面程序此刻是否已在屏幕上显示着自己的浮动消息弹窗（用于避免闪烁代记与原生自绘弹窗同时出现）
pub fn has_floating_popup(who: &crate::tray::Who, exclude_wins: &[isize]) -> bool {
    if cfg!(feature = "shot") || who.exe.is_empty() { return false; }
    struct Probe<'a> { who: &'a crate::tray::Who, exclude: &'a [isize], me: u32, found: bool }
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let p = &mut *(l.0 as *mut Probe<'_>);
        if p.found { return false.into(); }
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() { return true.into(); }
        let id = h.0 as isize;
        if p.exclude.contains(&id) { return true.into(); }
        let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if ex & WS_EX_TOPMOST.0 == 0 { return true.into(); }
        let mut r = RECT::default();
        if GetWindowRect(h, &mut r).is_err() || r.right <= r.left || r.bottom <= r.top { return true.into(); }
        let pid = crate::taskbar::pid_of(h);
        if pid == 0 || pid == p.me { return true.into(); }
        if !exe_of(pid).is_some_and(|e| popup_owner_matches(p.who, &e, pid)) { return true.into(); }
        if cloaked(h) != 0 { return true.into(); }
        let st = GetWindowLongW(h, GWL_STYLE) as u32;
        let non_taskbar = !GetPropW(h, w!("ITaskList_Deleted")).0.is_null()
            || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
            || !GetWindow(h, GW_OWNER).unwrap_or_default().0.is_null()
            || st & WS_THICKFRAME.0 == 0;
        let is_menu = class_of(h) == "#32768";
        let mon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() { return true.into(); }
        let scale = windows::Win32::UI::HiDpi::GetDpiForWindow(h).max(96) as f32 / 96.0;
        if is_floating_popup_window(r, info.rcMonitor, scale, ex, non_taskbar, is_menu) {
            p.found = true;
            return false.into();
        }
        true.into()
    }
    let mut probe = Probe { who, exclude: exclude_wins, me: std::process::id(), found: false };
    unsafe { let _ = EnumWindows(Some(each), LPARAM(&mut probe as *mut _ as isize)); }
    probe.found
}

/// Scoop 每个版本放一个文件夹，另有 current 链接指向在用的那个：apps\\arke\\0.15.1\\arke.exe → apps\\arke\\current\\arke.exe。
/// 系统报告的总是版本文件夹，更新一次就变，不能拿来认应用，存成固定项还会一直打开旧版。
/// 只有 current 确实是链接、里面也有这个文件时才换，其余的原样返回
pub fn steady(p: &str) -> std::borrow::Cow<'_, str> {
    use std::os::windows::fs::MetadataExt;
    // 列窗口时每个窗口都会问，换成功的记下来，不用每次都查磁盘
    static SEEN: std::sync::LazyLock<std::sync::Mutex<HashMap<String, String>>> = std::sync::LazyLock::new(Default::default);
    let low = p.to_ascii_lowercase();
    for (i, _) in low.match_indices("\\apps\\") {
        let root = i + 6;
        let mut v = p[root..].splitn(3, '\\');
        let (Some(app), Some(ver), Some(rest)) = (v.next(), v.next(), v.next()) else { continue };
        if app.is_empty() || ver.is_empty() || rest.is_empty() || ver.eq_ignore_ascii_case("current") { continue; }
        if let Some(s) = SEEN.lock().unwrap().get(&low) { return s.clone().into(); }
        let now = format!("{}{app}\\current", &p[..root]);
        // 0x400 = FILE_ATTRIBUTE_REPARSE_POINT
        if !std::fs::symlink_metadata(&now).is_ok_and(|m| m.file_attributes() & 0x400 != 0) { continue; }
        let to = format!("{now}\\{rest}");
        if !std::path::Path::new(&to).is_file() { continue; }
        SEEN.lock().unwrap().insert(low, to.clone());
        return to.into();
    }
    p.into()
}

pub fn key_for(exe: &str, aumid: &str) -> String {
    if aumid.contains('!') { return aumid.to_lowercase(); }
    let e = steady(exe).to_lowercase();
    // 浏览器安装的网页应用各自独立成组
    if aumid.contains("_crx_") || aumid.contains("-pwa") {
        // Chrome 的网页快捷方式用同目录的代理启动。只对齐归组键，保留快捷方式和启动参数。
        let id = aumid.to_lowercase();
        if let Some(dir) = e.strip_suffix("chrome_proxy.exe").filter(|s| s.is_empty() || s.ends_with(['\\', '/'])) {
            return format!("{dir}chrome.exe|{id}");
        }
        return format!("{e}|{id}");
    }
    e
}

pub struct Tasks {
    cache: HashMap<isize, (u32, String, String, Option<(Prog, String)>)>,
    vdm: Option<IVirtualDesktopManager>,
    /// 最近一次枚举到的真实 Z 序（前到后），排序前保存给 Alt+Tab 使用
    pub z_order: Vec<isize>,
}

impl Tasks {
    pub fn new() -> Tasks {
        Tasks { cache: HashMap::new(), vdm: unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() }, z_order: vec![] }
    }

    /// 会不会出现在任务栏上；会的话，是不是在别的虚拟桌面上
    fn eligible(&self, h: HWND) -> Option<bool> {
        unsafe {
            if !IsWindowVisible(h).as_bool() { return None; }
            let ex = WINDOW_EX_STYLE(GetWindowLongW(h, GWL_EXSTYLE) as u32);
            let app = ex.contains(WS_EX_APPWINDOW);
            if ex.contains(WS_EX_TOOLWINDOW) && !app { return None; }
            if ex.contains(WS_EX_NOACTIVATE) && !app { return None; }
            let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
            if !owner.0.is_null() && !app { return None; }
            if !GetPropW(h, w!("ITaskList_Deleted")).0.is_null() { return None; }
            let away = match cloaked(h) {
                0 => false,
                #[cfg(feature = "shot")]
                2 if crate::shot::away(h) => true,
                // 被 Shell 隐藏：其他虚拟桌面上的真实窗口要保留，挂起的 UWP 幽灵窗口要丢弃
                2 if self.vdm.as_ref().and_then(|v| v.IsWindowOnCurrentVirtualDesktop(h).ok()).is_some_and(|b| !b.as_bool()) => true,
                _ => return None,
            };
            (!matches!(class_of(h).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Windows.UI.Core.CoreWindow")).then_some(away)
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
            let Some(away) = self.eligible(h) else { continue };
            let pid = crate::taskbar::pid_of(h);
            if pid == me { continue; }
            let id = h.0 as isize;
            let fresh = self.cache.get(&id).is_none_or(|c| c.0 != pid);
            if fresh {
                let exe = exe_of(pid).unwrap_or_default();
                let (aumid, prog) = window_identity(h, pid, &exe);
                // UWP 宿主窗口可能尚未写入 AUMID，下次再认
                if exe.to_lowercase().ends_with("applicationframehost.exe") && aumid.is_empty() { continue; }
                self.cache.insert(id, (pid, exe, aumid, prog));
            }
            let (_, exe, aumid, prog) = self.cache[&id].clone();
            let title = title_of(h);
            if title.is_empty() && exe.is_empty() { continue; }
            // 商店版 Python 不能直接从安装目录打开
            let open = prog.as_ref().filter(|p| !p.0.args.is_empty() && !exe.to_lowercase().contains("\\windowsapps\\")).map(|p| (p.1.clone(), p.0.args.clone())).unwrap_or_default();
            let key = prog.map(|p| p.0.key).unwrap_or_else(|| key_for(&exe, &aumid));
            out.push(Win { hwnd: id, key, exe, aumid, title, mon: crate::view::note_mon(id), away, open });
        }
        self.cache.retain(|k, _| out.iter().any(|w| w.hwnd == *k));
        crate::view::keep_mons(|k| out.iter().any(|w| w.hwnd == k));
        // Z 序会变，先留一份给 Alt+Tab，再按句柄排序保证 Dock 稳定
        self.z_order = out.iter().map(|w| w.hwnd).collect();
        out.sort_by_key(|w| w.hwnd);
        out
    }
}

impl Win {
    /// 从哪里启动它：窗口自己说的命令、应用商店的应用、程序文件
    pub fn home(&self) -> String {
        if !self.open.0.is_empty() { self.open.0.clone() } else if self.key.contains('|') { self.exe.clone() } else if self.aumid.contains('!') { format!("shell:AppsFolder\\{}", self.aumid) } else { self.exe.clone() }
    }
}

/// 后台枚举窗口：别的程序忙的时候，一次可能要等上百毫秒，不能占着界面线程。
/// 结果放在 FOUND 里，再通知界面来取；取走前又枚举了一次，只留最新的
pub struct Scout(std::sync::mpsc::Sender<u64>, u64);
pub struct Found { pub wins: Vec<Win>, pub z_order: Vec<isize>, /** 开始枚举时已经收到的最后一次请求 */ pub seq: u64 }
static FOUND: std::sync::Mutex<Option<Found>> = std::sync::Mutex::new(None);
impl Scout {
    pub fn new(ui: isize) -> Scout {
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        let _ = std::thread::Builder::new().name("windows".into()).spawn(move || {
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            let mut t = Tasks::new();
            while let Ok(mut seq) = rx.recv() {
                // 排着的几次请求并成一次
                while let Ok(n) = rx.try_recv() { seq = n; }
                let wins = t.list();
                for w in &wins { if !w.key.contains('|') { let _ = display_name(&steady(&w.home())); } }
                *FOUND.lock().unwrap() = Some(Found { wins, z_order: t.z_order.clone(), seq });
                unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_WINS), LPARAM(0)); }
            }
        });
        Scout(tx, 0)
    }
    /// 请它看一眼现在有哪些窗口。返回这次请求的编号；线程没了返回空
    pub fn ask(&mut self) -> Option<u64> { self.1 += 1; self.0.send(self.1).ok().map(|_| self.1) }
}
pub fn found() -> Option<Found> { FOUND.lock().unwrap().take() }

pub fn hw(h: isize) -> HWND { HWND(h as _) }

pub fn activate(h: isize) {
    let w = hw(h);
    unsafe {
        // Chrome 等窗口有时会停在所有显示器之外，点 Dock 只能把焦点给一个看不见的窗口。
        // 先搬回来再排队还原：还原不能改成同步的，窗口没响应时会把整个界面一起卡住
        bring_back(w);
        let was = GetForegroundWindow();
        if IsIconic(w).as_bool() && !ShowWindowAsync(w, SW_RESTORE).as_bool() {
            // 任务管理器等窗口可能拒绝异步还原。助手未接单时按系统切窗方式唤起，
            // 只在还原没有入队时使用，避免把刚恢复的最大化窗口再次还原。
            if IsIconic(w).as_bool() && !admin::send(Op::Restore, h) {
                SwitchToThisWindow(w, true);
            }
            return;
        }
        if SetForegroundWindow(w).as_bool() { return; }
        if !IsIconic(w).as_bool() { SwitchToThisWindow(w, true); return; }
        // 还原是异步的，窗口这时可能还最小化着。SwitchToThisWindow 会再还原它一次：第一次回到最大化，
        // 第二次就把最大化取消了，窗口莫名变小。所以等它露面再切；等的时候主人切到了别处就算了
        let (was, asked) = (was.0 as isize, windows::Win32::System::SystemInformation::GetTickCount());
        std::thread::spawn(move || {
            for _ in 0..100 {
                std::thread::sleep(std::time::Duration::from_millis(5));
                if !IsIconic(hw(h)).as_bool() { break; }
            }
            if !IsIconic(hw(h)).as_bool() && left_behind(h, was, asked) { front(h); }
        });
    }
}
/// 请求还原之后窗口没到前台，该再切一次。was、asked：请求那一刻的前台窗口和时间。
/// 前台换成了别的窗口时，看主人动没动过键盘鼠标：动过，多半是自己切走的，不拉回来；
/// 没动过，是收起、还原途中系统自己挑的下一个窗口，不能让要还原的窗口留在它后面
pub fn left_behind(h: isize, was: isize, asked: u32) -> bool {
    let now = unsafe { GetForegroundWindow() };
    // 它自己弹出的对话框在前面，不算
    let own = !now.0.is_null() && unsafe { GetAncestor(now, GA_ROOTOWNER) } == hw(h);
    let (at, _) = crate::sys::last_input();
    stuck(now.0 as isize, was, h, own, at.wrapping_sub(asked) as i32 > 0)
}
fn stuck(now: isize, was: isize, h: isize, own: bool, touched: bool) -> bool { now != h && !own && (now == 0 || now == was || !touched) }
/// 把已经露面的窗口切到前台，不动它的位置和大小
pub fn front(h: isize) {
    let w = hw(h);
    unsafe { if !IsIconic(w).as_bool() && !SetForegroundWindow(w).as_bool() { SwitchToThisWindow(w, true); } }
}

/// 窗口用来判断所在位置的矩形：最小化时用还原后的普通位置
fn place_of(h: HWND) -> Option<RECT> {
    unsafe {
        if IsIconic(h).as_bool() {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            GetWindowPlacement(h, &mut p).ok()?;
            Some(p.rcNormalPosition)
        } else {
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).ok()?;
            Some(r)
        }
    }
}
#[cfg(test)]
fn hits(r: RECT, s: RECT) -> bool { r.right > s.left && r.left < s.right && r.bottom > s.top && r.top < s.bottom }
/// 矩形是否完全离开这些屏幕
#[cfg(test)]
fn lost_on(r: RECT, screens: &[RECT]) -> bool { r.right > r.left && r.bottom > r.top && !screens.iter().any(|s| hits(r, *s)) }
fn lost(h: HWND) -> bool {
    let Some(r) = place_of(h) else { return false };
    unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONULL).is_invalid() }
}
// A maximized window can legitimately extend past rcWork by its invisible resize
// borders. Correct only the visible title bar, keeping those borders and the
// original restore rectangle intact. All coordinates are desktop pixels.
fn restored_bounds(screen: RECT, work: RECT, outer: RECT, visible: RECT, reserved: i32) -> Option<RECT> {
    if reserved <= 0 || work.top - screen.top < reserved || visible.top >= work.top - 1
        || visible.top < screen.top - 2 || visible.left > work.left + 2 || visible.right < work.right - 2
        || visible.bottom < work.bottom - 2 || visible.bottom > screen.bottom + 2
        || visible.left < screen.left - 2 || visible.right > screen.right + 2 { return None; }
    let top = outer.top + (work.top - visible.top);
    let bottom = outer.bottom + (work.bottom - visible.bottom);
    (bottom > top).then_some(RECT { top, bottom, ..outer })
}

/// A delayed Electron restore can overwrite the initial maximized position.
/// Watch only a Dock-initiated restore, never run DWM calls on the UI thread.
pub fn watch_restore(id: isize, monitor: isize, reserved: i32) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static LAST: AtomicU64 = AtomicU64::new(0);
    if cfg!(feature = "shot") || reserved <= 0 { return; }
    let pid = crate::taskbar::pid_of(hw(id));
    if pid == 0 { return; }
    let token = LAST.fetch_add(1, Relaxed).wrapping_add(1);
    let _ = std::thread::Builder::new().name("restore-bounds".into()).spawn(move || unsafe {
        let h = hw(id);
        let active = || LAST.load(Relaxed) == token && crate::taskbar::pid_of(h) == pid;
        let ready = || active() && !IsIconic(h).as_bool() && IsZoomed(h).as_bool()
            && IsWindowVisible(h).as_bool() && GetForegroundWindow() == h
            && MonitorFromWindow(h, MONITOR_DEFAULTTONULL).0 as isize == monitor
            && WINDOW_STYLE(GetWindowLongW(h, GWL_STYLE) as u32).contains(WS_CAPTION | WS_THICKFRAME);
        let mut checked = None;
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(75));
            if !active() { return; }
            if !ready() {
                if checked.is_some() || (!IsIconic(h).as_bool() && !IsZoomed(h).as_bool()) { return; }
                continue;
            }
            let mut outer = RECT::default();
            let Some((screen, work)) = crate::view::area_of(monitor) else { return };
            if GetWindowRect(h, &mut outer).is_err() { return; }
            // Common case: the frame is already correct. Never query DWM
            // again unless the application or Explorer changes the geometry.
            if checked == Some((outer, work)) { continue; }
            checked = Some((outer, work));
            if outer.top >= work.top || work.top - screen.top < reserved { continue; }
            let mut visible = RECT::default();
            if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut visible as *mut _ as _, size_of::<RECT>() as u32).is_err() { return; }
            let Some(r) = restored_bounds(screen, work, outer, visible, reserved) else { continue };
            let mut current = RECT::default();
            if !ready() || GetWindowRect(h, &mut current).is_err() || current != outer
                || crate::view::work_of(monitor) != Some(work) { return; }
            let _ = SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top,
                SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_ASYNCWINDOWPOS);
            return;
        }
    });
}

/// 把窗口放回工作区：尺寸还能用就保持原大小并居中，过小或超出屏幕时改成大约 1100×760
fn fit_back(normal: RECT, work: RECT) -> RECT {
    let ww = (work.right - work.left).max(1);
    let wh = (work.bottom - work.top).max(1);
    let (mut w, mut h) = (normal.right - normal.left, normal.bottom - normal.top);
    if w < 48 || h < 48 || w > ww || h > wh {
        w = ww.min(1100).max(320.min(ww));
        h = wh.min(760).max(240.min(wh));
    }
    w = w.clamp(1, ww);
    h = h.clamp(1, wh);
    let left = work.left + (ww - w) / 2;
    let top = work.top + (wh - h) / 2;
    RECT { left, top, right: left + w, bottom: top + h }
}
fn bring_back(h: HWND) {
    if !lost(h) { return; }
    unsafe {
        // 下面几步都要等窗口自己处理，没响应的不碰
        if IsHungAppWindow(h).as_bool() { return; }
        // 正在还原的窗口有一瞬间已经不算最小化、坐标却还停在屏幕外，大小也还是最小化时的一小条。
        // 这时照着搬，窗口就被改成那么小。还原后的位置在屏幕里的，过一会儿再看一眼是不是真丢了
        if !IsIconic(h).as_bool() {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut p).is_ok() && !MonitorFromRect(&p.rcNormalPosition, MONITOR_DEFAULTTONULL).is_invalid() {
                std::thread::sleep(std::time::Duration::from_millis(120));
                if !lost(h) { return; }
            }
        }
        let Some(normal) = place_of(h) else { return };
        let mut mon = MonitorFromRect(&normal, MONITOR_DEFAULTTONEAREST);
        if mon.is_invalid() { mon = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY); }
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut info).as_bool() { return; }
        let d = fit_back(normal, info.rcWork);
        if IsIconic(h).as_bool() {
            // 还最小化着：只改「还原后的位置」，接下来的还原会落到这里。这个位置是相对工作区算的
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(h, &mut p).is_err() { return; }
            let (ox, oy) = (info.rcWork.left - info.rcMonitor.left, info.rcWork.top - info.rcMonitor.top);
            p.rcNormalPosition = RECT { left: d.left - ox, top: d.top - oy, right: d.right - ox, bottom: d.bottom - oy };
            p.showCmd = SW_SHOWMINIMIZED.0 as u32;
            let _ = SetWindowPlacement(h, &p);
            return;
        }
        if IsZoomed(h).as_bool() { let _ = ShowWindow(h, SW_RESTORE); }
        let _ = SetWindowPos(h, None, d.left, d.top, d.right - d.left, d.bottom - d.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}
/// 用 WM_SYSCOMMAND 让应用自己处理；管理员窗口会被系统拒绝，转交助手
fn command(h: isize, c: u32, op: Op) {
    let r = unsafe { PostMessageW(Some(hw(h)), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0)) };
    if r.is_err_and(|e| e.code() == E_ACCESSDENIED) { admin::send(op, h); }
}
pub fn is_window(h: isize) -> bool { h != 0 && unsafe { IsWindow(Some(hw(h))).as_bool() } }
/// 预检本进程是否具备向目标窗口直接投递消息的权限（WM_NULL 零副作用；UIPI 拒绝时返回 false）
pub fn can_direct_close(h: isize) -> bool {
    is_window(h) && unsafe { PostMessageW(Some(hw(h)), WM_NULL, WPARAM(0), LPARAM(0)) }.is_ok()
}
/// 当前前台窗口是否为 h 本身或其拥有的顶层窗口
pub fn is_fg_for(h: isize) -> bool {
    if !is_window(h) { return false; }
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() { return false; }
    let target = hw(h);
    fg == target || unsafe { GetAncestor(fg, GA_ROOT) } == target || unsafe { GetAncestor(fg, GA_ROOTOWNER) } == target
}
pub fn minimize(h: isize) { command(h, SC_MINIMIZE, Op::Min); }
pub fn close(h: isize) { command(h, SC_CLOSE, Op::Close); }
pub fn zoom(h: isize) {
    if unsafe { IsZoomed(hw(h)) }.as_bool() { command(h, SC_RESTORE, Op::Restore) } else { command(h, SC_MAXIMIZE, Op::Max) }
}

// ---------- 图标与名称 ----------

pub fn shell_icon(target: &str, size: i32) -> Option<Pixels> {
    if let Some(p) = crate::uwp::icon(target, size) { return Some(p); }
    unsafe {
        let it: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()?;
        let get = |n: i32| {
            let hb = it.GetImage(SIZE { cx: n, cy: n }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
            let p = crate::gfx::hbitmap_pixels(hb);
            let _ = DeleteObject(hb.into());
            p.filter(|p| p.1.chunks_exact(4).any(|c| c[3] != 0))
        };
        let p = get(size)?;
        // 只有小图标的程序：按小尺寸取就没有边框，也不会缩在中间
        if framed(&p) { get(48).or(Some(p)) } else { Some(p) }
    }
}
/// 应用只有小图标、要的又大时，系统会把它原样放在中间，外面再加一圈半透明细框
fn framed((n, px): &Pixels) -> bool {
    let n = *n as usize;
    if n < 72 { return false; }
    // 离边 d 的一圈，去掉四个圆角
    let ring = |d: usize| (8..n - 8).flat_map(move |i| [(i, d), (i, n - 1 - d), (d, i), (n - 1 - d, i)]).map(|(x, y)| px[(y * n + x) * 4 + 3]);
    ring(0).all(|a| (1..160).contains(&a)) && ring(5).all(|a| a == 0)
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
    let (w,h,v)=resize_image(b,size as u32,size as u32)?;
    Some(crate::gfx::square(w as i32,h as i32,v))
}

pub(crate) fn resize_image(b:&[u8],max_w:u32,max_h:u32)->Option<(u32,u32,Vec<u8>)>{
    use windows::Win32::Graphics::Imaging::*;
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let d = f.CreateDecoderFromStream(&SHCreateMemStream(Some(b))?, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let s = d.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        s.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 8192 || h > 8192 { return None; }
        let k=(max_w.max(1) as f32/w as f32).min(max_h.max(1) as f32/h as f32).min(1.0);
        let (tw,th)=(((w as f32*k) as u32).max(1),((h as f32*k) as u32).max(1));
        let z = f.CreateBitmapScaler().ok()?;
        z.Initialize(&s, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let c = f.CreateFormatConverter().ok()?;
        c.Initialize(&z, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut v = vec![0u8; (tw * th * 4) as usize];
        c.CopyPixels(std::ptr::null(), tw * 4, &mut v).ok()?;
        Some((tw,th,v))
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

/// 正在看的窗口图标：有些软件用它表示状态（录制中、已连接……），这时 Dock 要跟着换。
/// 平时仍用 exe 里的，因为窗口上的往往只有 32 像素
#[derive(Default)]
pub struct Looks { wins: HashMap<isize, Look>, shown: HashMap<String, u64> }
struct Look { key: String, at: std::time::Instant, base: u64 }
/// 窗口出现后这么久以内换的图标，算启动时的正常设置
const SETTLE: std::time::Duration = std::time::Duration::from_secs(5);
impl Looks {
    /// 窗口现在的图标是 now，Dock 该用它（返回真）还是用应用本来的图标。same 判断它和本来的是不是同一幅，只在需要时才算
    fn differs(&mut self, win: isize, key: &str, now: u64, same: impl FnOnce() -> bool) -> bool {
        if self.wins.len() > 128 { self.wins.retain(|h, _| unsafe { IsWindow(Some(hw(*h))) }.as_bool()); }
        let l = self.wins.entry(win).or_insert_with(|| Look { key: key.into(), at: std::time::Instant::now(), base: now });
        // 句柄会被系统重复使用
        if l.key != key { *l = Look { key: key.into(), at: std::time::Instant::now(), base: now }; }
        if l.at.elapsed() < SETTLE { l.base = now; }
        if l.base == now { return false; }
        // 启动慢的软件过了很久才设好自己的图标，不算换
        if same() { l.base = now; return false; }
        true
    }
    /// 取这个应用现在的图标。check 为真表示只是看看有没有变，没变返回 None
    pub fn load(&mut self, key: &str, win: isize, check: bool, plain: impl Fn() -> Option<Pixels>) -> Option<Option<Pixels>> {
        use std::hash::{Hash, Hasher};
        let mut now = window_icon(win);
        let id = now.as_ref().map_or(0, |p| { let mut s = std::collections::hash_map::DefaultHasher::new(); p.hash(&mut s); s.finish() | 1 });
        let own = id != 0 && self.differs(win, key, id, || plain().is_some_and(|p| now.as_ref().is_some_and(|n| alike(n, &p))));
        let show = if own { id } else { 0 };
        let old = self.shown.insert(key.into(), show).unwrap_or(0);
        if check && old == show { return None; }
        Some(if own { now.take() } else { plain().or(now) })
    }
}
/// 大小不同的两张图是不是同一幅：缩成 8×8 格，哪一格都不能差太多（角上多个小圆点也算不同）
fn alike(a: &Pixels, b: &Pixels) -> bool {
    let grid = |(n, px): &Pixels| -> Vec<f32> {
        let n = *n as usize;
        let mut o = vec![0f32; 8 * 8 * 4];
        let mut c = vec![0f32; 8 * 8];
        for y in 0..n { for x in 0..n {
            let k = y * 8 / n * 8 + x * 8 / n;
            c[k] += 1.0;
            for i in 0..4 { o[k * 4 + i] += px[(y * n + x) * 4 + i] as f32; }
        } }
        for (i, v) in o.iter_mut().enumerate() { *v /= c[i / 4].max(1.0); }
        o
    };
    grid(a).chunks_exact(4).zip(grid(b).chunks_exact(4)).all(|(p, q)| p.iter().zip(q).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max) < 64.0)
}

/// 把窗口现在的图标存成 ico。固定了的 Java / Python 程序没在运行时也要显示自己的图标
pub fn keep_icon(h: isize, key: &str) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let (n, px) = window_icon(h)?;
    let mut s = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut s);
    let d = crate::config::dir().join("icons");
    std::fs::create_dir_all(&d).ok()?;
    let f = d.join(format!("{:016x}.ico", s.finish()));
    std::fs::write(&f, ico(n, &px)?).ok()?;
    Some(f.to_string_lossy().into_owned())
}

/// 是不是 keep_icon 存的。交给系统取的话会当成缩略图，缩小还加一圈边框
pub fn kept_icon(f: &str) -> bool { f.ends_with(".ico") && std::path::Path::new(f).parent().is_some_and(|p| p == crate::config::dir().join("icons")) }

/// 预乘的 BGRA → 只有一张图的 ico
fn ico(n: u32, px: &[u8]) -> Option<Vec<u8>> {
    if !(1..=256).contains(&n) || px.len() != (n * n * 4) as usize { return None; }
    let mask = n.div_ceil(32) * 4 * n;
    let mut o = vec![0, 0, 1, 0, 1, 0, n as u8, n as u8, 0, 0, 1, 0, 32, 0];
    o.extend((40 + n * n * 4 + mask).to_le_bytes());
    o.extend(22u32.to_le_bytes());
    // BITMAPINFOHEADER：高度是颜色和遮罩两张加起来的
    for v in [40, n, n * 2, 1 | 32 << 16, 0, n * n * 4 + mask, 0, 0, 0, 0] { o.extend(v.to_le_bytes()); }
    for row in px.chunks_exact(n as usize * 4).rev() {
        for p in row.chunks_exact(4) {
            let a = p[3] as u32;
            let c = |v: u8| if a == 0 { 0 } else { ((v as u32 * 255 + a / 2) / a).min(255) as u8 };
            o.extend([c(p[0]), c(p[1]), c(p[2]), p[3]]);
        }
    }
    o.resize(o.len() + mask as usize, 0);
    Some(o)
}

pub fn stock_icon(id: SHSTOCKICONID) -> Option<Pixels> {
    unsafe {
        let mut i = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        SHGetStockIconInfo(id, SHGSI_ICONLOCATION, &mut i).ok()?;
        res_icon(PCWSTR(i.szPath.as_ptr()), i.iIcon, 96)
    }
}
/// 「文件|序号」指明的图标
pub fn file_icon(s: &str, size: i32) -> Option<Pixels> {
    let (f, i) = s.rsplit_once('|')?;
    res_icon(&HSTRING::from(f), i.parse().ok()?, size)
}
fn res_icon(file: impl windows::core::Param<PCWSTR>, i: i32, size: i32) -> Option<Pixels> {
    unsafe {
        let mut ic = HICON::default();
        // 文件里没有这个图标时返回 S_FALSE，不给图标
        SHDefExtractIconW(file, i, 0, Some(&mut ic), None, size as u32).ok().ok()?;
        if ic.is_invalid() { return None; }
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

/// 这个回收站目录里有没有删掉的东西。每一项是一对文件：$I 记着原来的位置，$R 是内容本身；
/// 只剩 $I 的是残留，资源管理器不算它，这里也不算
fn has_bin_entry(dir: &str) -> bool {
    use windows::Win32::Storage::FileSystem::*;
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = FindFirstFileExW(&HSTRING::from(format!("{dir}\\$I*")), FindExInfoBasic, &mut fd as *mut _ as _, FindExSearchNameMatch, None, FIND_FIRST_EX_FLAGS(0)) else {
            return false;
        };
        let mut found = false;
        loop {
            let n = fd.cFileName.iter().position(|c| *c == 0).unwrap_or(fd.cFileName.len());
            let name = String::from_utf16_lossy(&fd.cFileName[..n]);
            let body = || GetFileAttributesW(&HSTRING::from(format!("{dir}\\$R{}", name.get(2..).unwrap_or("")))) != INVALID_FILE_ATTRIBUTES || GetLastError() != ERROR_FILE_NOT_FOUND;
            if fd.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0 == 0 && body() {
                found = true;
                break;
            }
            if FindNextFileW(h, &mut fd).is_err() { break; }
        }
        let _ = FindClose(h);
        found
    }
}

/// 快速判断回收站是否非空：只探测本地卷 `$Recycle.Bin` 是否存在任意一对 `$I*` / `$R*`，找到第 1 对即停。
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
                if has_bin_entry(&format!("{drive}:\\$Recycle.Bin\\{sid}")) { full = true; break; }
            }
            // FAT32 / exFAT 等无 SID 子目录的卷直接将 `$I*` 放在 `$Recycle.Bin` 下
            if has_bin_entry(&format!("{drive}:\\$Recycle.Bin")) { full = true; break; }
        }
        if changed { let _ = SetThreadErrorMode(prev, None); }
        full
    }
}

/// 能不能一直盯着这个盘：盯着的时候盘弹不出来，所以 USB、存储卡、虚拟磁盘都不盯，问不出来的也不盯
fn stays(drive: char) -> bool {
    use windows::Win32::Storage::FileSystem::*;
    const QUERY: u32 = 0x002D_1400; // IOCTL_STORAGE_QUERY_PROPERTY
    unsafe {
        let Ok(h) = CreateFileW(&HSTRING::from(format!("\\\\.\\{drive}:")), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, Default::default(), None) else { return false };
        // STORAGE_PROPERTY_QUERY 全 0 就是查询设备描述；STORAGE_DEVICE_DESCRIPTOR 的 BusType 在第 28 字节
        let (q, mut o, mut n) = ([0u32; 3], [0u32; 256], 0u32);
        let ok = windows::Win32::System::IO::DeviceIoControl(h, QUERY, Some(q.as_ptr() as _), 12, Some(o.as_mut_ptr() as _), 1024, Some(&mut n), None).is_ok();
        let _ = CloseHandle(h);
        // 4 火线 7 USB 12 SD 13 MMC 14、15 虚拟磁盘
        ok && n >= 32 && ![4, 7, 12, 13, 14, 15].contains(&o[7])
    }
}

/// 回收站里一有东西进出就发 WM_BIN。线程平时睡着，不占 CPU；没盯着的盘由每分钟的检查兜底。
/// 不用 SHChangeNotifyRegister：实测有的电脑上一条通知都收不到
pub fn watch_bin(ui: HWND) {
    use windows::Win32::Storage::FileSystem::*;
    let ui = ui.0 as isize;
    let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || unsafe {
        let Some(sid) = user_sid() else { return };
        let mask = GetLogicalDrives();
        let mut v: Vec<HANDLE> = (0..26u8).filter(|i| mask & (1 << i) != 0).map(|i| (b'A' + i) as char)
            // 3 = DRIVE_FIXED
            .filter(|d| GetDriveTypeW(&HSTRING::from(format!("{d}:\\"))) == 3 && stays(*d))
            .filter_map(|d| FindFirstChangeNotificationW(&HSTRING::from(format!("{d}:\\$Recycle.Bin\\{sid}")), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME).ok()).collect();
        while !v.is_empty() {
            let i = WaitForMultipleObjects(&v, false, INFINITE).0 as usize;
            if i >= v.len() { return crate::config::log("回收站监听中断，改为每分钟检查"); }
            if PostMessageW(Some(HWND(ui as _)), crate::WM_BIN, WPARAM(0), LPARAM(0)).is_err() { return; }
            // 一次删很多时别跟着忙
            std::thread::sleep(std::time::Duration::from_millis(100));
            // 目录没了之类：不再盯这个盘
            if FindNextChangeNotification(v[i]).is_err() { let _ = FindCloseChangeNotification(v.remove(i)); }
        }
    });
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

/// 应用的名称。问系统要几毫秒，几十个应用加起来就是一下明显的停顿：问过的记住，后台枚举窗口时先问好
pub fn display_name(target: &str) -> Option<String> {
    static KNOWN: std::sync::Mutex<Option<HashMap<String, Option<String>>>> = std::sync::Mutex::new(None);
    if let Some(n) = KNOWN.lock().unwrap().get_or_insert_default().get(target) { return n.clone(); }
    let n = ask_name(target);
    // 问不到的不记，可能只是文件一时读不了
    if n.is_some() { KNOWN.lock().unwrap().get_or_insert_default().insert(target.into(), n.clone()); }
    n
}
fn ask_name(target: &str) -> Option<String> {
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
pub fn resolve_link(path: &str) -> Option<(String, String)> { read_link(path).map(|l| (l.exe, l.id)) }

struct Link { shell: IShellLinkW, exe: String, id: String, args: String }

fn read_link(path: &str) -> Option<Link> {
    unsafe {
        let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        l.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut b = [0u16; 1024];
        let _ = l.GetPath(&mut b, std::ptr::null_mut(), 0);
        let n = b.iter().position(|&c| c == 0).unwrap_or(0);
        let id = l.cast::<IPropertyStore>().ok().and_then(|p| prop_string(&p, &PKEY_AppUserModel_ID)).unwrap_or_default();
        let mut a = vec![0u16; 32768];
        let args = l.GetArguments(&mut a).ok().map(|_| String::from_utf16_lossy(&a[..a.iter().position(|&c| c == 0).unwrap_or(0)])).unwrap_or_default();
        Some(Link { shell: l, exe: String::from_utf16_lossy(&b[..n]), id, args })
    }
}

#[cfg(test)]
pub fn pin_key(t: &str, args: &str) -> String {
    pin_identity(t, args).0
}

/// 归组键及开始菜单或快捷方式声明的应用 ID。Java / Python 还要根据参数识别程序。
pub fn pin_identity(t: &str, args: &str) -> (String, String) {
    let argv = split_args(args);
    prog(t, &argv).or_else(|| chrome_profile(t, "", &argv))
        .map(|p| (p.key, String::new())).unwrap_or_else(|| target_identity_with_args(t, &argv))
}

/// 固定项目标 → 归组键
pub fn target_key(t: &str) -> String { target_identity_with_args(t, &[]).0 }

fn target_identity_with_args(t: &str, extra: &[String]) -> (String, String) {
    if let Some(a) = t.strip_prefix("shell:AppsFolder\\") {
        // AppsFolder 里的桌面应用会以 {已知文件夹GUID}\路径 或自定义 AUMID 表示
        if a.contains('!') { return (a.to_lowercase(), a.into()); }
        if let Some(p) = appsfolder_exe(t) {
            let key = chrome_profile(&p, a, extra).map_or_else(|| steady(&p).to_lowercase(), |p| p.key);
            return (key, a.into());
        }
        return (a.to_lowercase(), a.into());
    }
    if t.to_lowercase().ends_with(".lnk") {
        if let Some(Link { exe, id, args, .. }) = read_link(t) {
            if exe.is_empty() && t.to_lowercase().ends_with("file explorer.lnk") {
                return (format!("{}\\explorer.exe", std::env::var("SystemRoot").unwrap_or("C:\\Windows".into())).to_lowercase(), id);
            }
            let mut argv = split_args(&args);
            if chrome(&exe) { argv.extend_from_slice(extra); }
            let key = prog(&exe, &argv).or_else(|| chrome_profile(&exe, &id, &argv))
                .map(|p| p.key).unwrap_or_else(|| key_for(&exe, &id));
            return (key, id);
        }
    }
    (steady(t).to_lowercase(), String::new())
}

fn shell_string(it: &IShellItem2, key: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let p = it.GetString(key).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn appsfolder_exe(t: &str) -> Option<String> {
    let it: IShellItem2 = unsafe { SHCreateItemFromParsingName(&HSTRING::from(t), None).ok()? };
    shell_string(&it, &PKEY_Link_TargetParsingPath).filter(|s| s.to_lowercase().ends_with(".exe"))
}

/// 解析应用目标对应的本地文件路径，用于右键「打开文件位置」；UWP 商店应用等无本地路径时返回 None
pub fn reveal_path(t: &str) -> Option<String> {
    if let Some(a) = t.strip_prefix("shell:AppsFolder\\") {
        if a.contains('!') { return None; }
        let p = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem2>(&HSTRING::from(t), None) }
            .ok().and_then(|it| shell_string(&it, &PKEY_Link_TargetParsingPath));
        if let Some(path) = p.map(|s| env_path(&s)).filter(|s| !s.is_empty() && std::path::Path::new(s).exists()) {
            return Some(path);
        }
        let fallback = env_path(a);
        if std::path::Path::new(&fallback).exists() {
            return Some(fallback);
        }
        return None;
    }
    let path = env_path(t);
    if !path.is_empty() && std::path::Path::new(&path).exists() {
        return Some(path);
    }
    None
}

const NOTIFY_ICON_AUMID_PREFIX: &str = "NotifyIconGeneratedAumid_";
const NOTIFY_ICON_HIT_TTL: std::time::Duration = std::time::Duration::from_secs(5);
const NOTIFY_ICON_MISS_TTL: std::time::Duration = std::time::Duration::from_secs(1);
const NOTIFY_ICON_CACHE_CAP: usize = 64;
const NOTIFY_ICON_MAX_CHARS: usize = 32_768;
const NOTIFY_ICON_MAX_ID_LEN: usize = 32;

/// 是否为 Windows 为无正式应用标识的托盘程序合成的通知 AUMID。
pub(crate) fn is_notify_icon_aumid(aumid: &str) -> bool {
    aumid.get(..NOTIFY_ICON_AUMID_PREFIX.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(NOTIFY_ICON_AUMID_PREFIX))
}

/// 提取 `NotifyIconGeneratedAumid_<数字>` 中的纯数字编号（拒绝非数字与异常超长后缀，避免拼出意外注册表路径）。
fn notify_icon_aumid_id(aumid: &str) -> Option<&str> {
    if !is_notify_icon_aumid(aumid) { return None; }
    let id = aumid.get(NOTIFY_ICON_AUMID_PREFIX.len()..)?;
    (!id.is_empty() && id.len() <= NOTIFY_ICON_MAX_ID_LEN && id.bytes().all(|b| b.is_ascii_digit())).then_some(id)
}

fn known_folder_path(guid: &str) -> Option<String> {
    let g: Vec<u16> = guid.encode_utf16().chain([0]).collect();
    unsafe {
        let id = CLSIDFromString(PCWSTR(g.as_ptr())).ok()?;
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s
    }
}

fn expand_known_folder(raw: &str, lookup: impl Fn(&str) -> Option<String>) -> String {
    let s = env_path(raw.trim()).replace('/', "\\");
    if let Some(end) = s.starts_with('{').then(|| s.find('}')).flatten() {
        let rest = &s[end + 1..];
        if rest.is_empty() || rest.starts_with('\\') {
            if let Some(base) = lookup(&s[..=end]) {
                return format!("{}{}", base.trim_end_matches('\\'), rest);
            }
        }
    }
    s
}

fn decode_reg_utf16(buf: &[u16], bytes: u32) -> String {
    let n = (bytes as usize / 2).min(buf.len());
    let end = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
    String::from_utf16_lossy(&buf[..end])
}

/// 读取注册表 UTF-16 字符串：常规走 520 字符栈缓冲，遇 `ERROR_MORE_DATA` 时按需动态重读并设上限。
fn read_reg_utf16_with(
    mut read: impl FnMut(&mut [u16], &mut u32) -> WIN32_ERROR,
) -> Option<String> {
    let mut buf = [0u16; 520];
    let mut len = size_of_val(&buf) as u32;
    let err = read(&mut buf, &mut len);
    if err.is_ok() { return Some(decode_reg_utf16(&buf, len)); }
    if err != ERROR_MORE_DATA { return None; }
    let cap = (len as usize).div_ceil(2);
    if cap == 0 || cap > NOTIFY_ICON_MAX_CHARS { return None; }
    let mut big = vec![0u16; cap];
    let mut big_len = (big.len() * 2) as u32;
    if read(&mut big, &mut big_len).is_err() { return None; }
    Some(decode_reg_utf16(&big, big_len))
}

/// 从 `HKCU\Control Panel\NotifyIconSettings\<id>\ExecutablePath` 读取托盘程序真实路径。
fn notify_icon_exe(id: &str) -> Option<String> {
    use windows::Win32::System::Registry::*;
    let sub = HSTRING::from(format!("Control Panel\\NotifyIconSettings\\{id}"));
    let raw = read_reg_utf16_with(|buf, len| unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &sub,
            w!("ExecutablePath"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as _),
            Some(len),
        )
    })?;
    let path = expand_known_folder(&raw, known_folder_path);
    crate::config::local_exe_path(&path).then_some(path)
}

struct NotifyIconCache {
    seq: u64,
    floor: u64,
    entries: HashMap<String, (Option<String>, std::time::Instant, u64)>,
    pending: std::collections::HashSet<String>,
}

impl NotifyIconCache {
    fn new() -> Self { Self { seq: 0, floor: 0, entries: HashMap::new(), pending: Default::default() } }
    fn expired(val: &Option<String>, at: std::time::Instant, now: std::time::Instant) -> bool {
        let ttl = if val.is_some() { NOTIFY_ICON_HIT_TTL } else { NOTIFY_ICON_MISS_TTL };
        now.saturating_duration_since(at) >= ttl
    }
    // 绘制只读缓存。刷新期间沿用上一次的图标，同一编号最多排队一次。
    fn cached(&mut self, id: &str, now: std::time::Instant, request: impl FnOnce() -> bool) -> Option<String> {
        let entry = self.entries.get(id);
        if entry.is_none_or(|(v, at, _)| Self::expired(v, *at, now))
            && self.pending.len() < NOTIFY_ICON_CACHE_CAP && !self.pending.contains(id) && request() {
            self.pending.insert(id.to_owned());
        }
        entry.and_then(|(v, _, _)| v.clone())
    }
    /// 开始一次查询：未过期且非强制刷新时返回命中值；否则分配递增查询序号，释放锁后再查注册表。
    fn begin(&mut self, id: &str, fresh: bool, now: std::time::Instant) -> Result<Option<String>, u64> {
        if !fresh {
            if let Some((val, _, _)) = self.entries.get(id).filter(|(v, at, _)| !Self::expired(v, *at, now)) {
                return Ok(val.clone());
            }
        }
        self.seq += 1;
        Err(self.seq)
    }
    /// 写入查询结果：已存在槽位按单键序号就地更新；缺省槽位拒绝被淘汰水位或更晚全表世代超越的慢查询。
    fn finish(&mut self, id: &str, val: Option<String>, now: std::time::Instant, seq: u64) {
        if let Some(slot) = self.entries.get_mut(id) {
            if slot.2 >= seq { return; }
            *slot = (val, now, seq);
            return;
        }
        if seq < self.floor { return; }
        if self.entries.len() >= NOTIFY_ICON_CACHE_CAP {
            let mut evicted_max = 0u64;
            self.entries.retain(|_, (v, at, s)| {
                if Self::expired(v, *at, now) {
                    evicted_max = evicted_max.max(*s);
                    false
                } else {
                    true
                }
            });
            self.floor = self.floor.max(evicted_max);
            if seq < self.floor { return; }
            if self.entries.len() >= NOTIFY_ICON_CACHE_CAP {
                let max_live = self.entries.values().map(|(_, _, s)| *s).max().unwrap_or(0);
                if seq < max_live {
                    self.floor = self.floor.max(seq);
                    return;
                }
                self.entries.clear();
                self.floor = self.floor.max(seq);
            }
        }
        self.entries.insert(id.to_string(), (val, now, seq));
    }
}

fn notify_icon_cache() -> &'static std::sync::Mutex<NotifyIconCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<NotifyIconCache>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(NotifyIconCache::new()))
}

fn resolve_notify_icon_with(
    cache: &std::sync::Mutex<NotifyIconCache>,
    id: &str,
    fresh: bool,
    now: impl Fn() -> std::time::Instant,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let seq = match cache.lock().unwrap().begin(id, fresh, now()) {
        Ok(hit) => return hit,
        Err(seq) => seq,
    };
    let found = lookup(id);
    cache.lock().unwrap().finish(id, found.clone(), now(), seq);
    found
}

fn refresh_notify_icon_with(
    cache: &std::sync::Mutex<NotifyIconCache>, id: &str,
    now: impl Fn() -> std::time::Instant, lookup: impl FnOnce(&str) -> Option<String>,
) -> bool {
    let old = cache.lock().unwrap().entries.get(id).and_then(|(v, _, _)| v.clone());
    let found = resolve_notify_icon_with(cache, id, false, now, lookup);
    cache.lock().unwrap().pending.remove(id);
    old != found
}

/// 仅在通知线程执行。新通知先预热，界面请求的刷新完成后只在图标来源变化时重绘。
pub(crate) fn refresh_notify_icon(aumid: &str) -> bool {
    let Some(id) = notify_icon_aumid_id(aumid) else { return false };
    refresh_notify_icon_with(notify_icon_cache(), id, std::time::Instant::now, notify_icon_exe)
}

/// 仅供后台线程点击通知时绕过短缓存重读注册表。
pub(crate) fn notify_icon_aumid_exe_fresh(aumid: &str) -> Option<String> {
    let id = notify_icon_aumid_id(aumid)?;
    resolve_notify_icon_with(notify_icon_cache(), id, true, std::time::Instant::now, notify_icon_exe)
}

/// 从通知或开始菜单的应用标识反查桌面程序路径（UWP/商店应用含 `!`，不按路径匹配）。
pub fn aumid_exe(aumid: &str) -> Option<String> { resolve_aumid(aumid, true) }
pub(crate) fn cached_aumid_exe(aumid: &str) -> Option<String> { resolve_aumid(aumid, false) }

fn resolve_aumid(aumid: &str, allow_shell: bool) -> Option<String> {
    if aumid.is_empty() { return None; }
    if is_notify_icon_aumid(aumid) {
        let id = notify_icon_aumid_id(aumid)?;
        return notify_icon_cache().lock().unwrap().cached(id, std::time::Instant::now(), || crate::notify::request_icon(aumid));
    }
    if aumid.contains('!') { return None; }
    let norm = aumid.replace('/', "\\");
    if norm.contains(":\\") { return Some(norm); }
    let key = norm.to_ascii_lowercase();
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Option<String>>>> = std::sync::OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&key) { return hit.clone(); }
    if !allow_shell { return None; }
    let found = appsfolder_exe(&format!("shell:AppsFolder\\{norm}"));
    let mut g = cache.lock().unwrap();
    if g.len() >= 128 { g.clear(); }
    g.insert(key, found.clone());
    found
}

// ---------- 启动 ----------

/// 把文件放进剪贴板，可在资源管理器里粘贴；返回是否真的放进去了
pub fn copy_files(v: &[String]) -> bool {
    let mut w: Vec<u16> = v.iter().flat_map(|f| f.encode_utf16().chain([0])).collect();
    w.push(0);
    let d = DROPFILES { pFiles: size_of::<DROPFILES>() as u32, fWide: true.into(), ..Default::default() };
    // 15 = CF_HDROP
    unsafe { put_clip(15, &[std::slice::from_raw_parts(&d as *const _ as *const u8, size_of::<DROPFILES>()), std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2)].concat()) }
}
/// 剪贴板里复制的文件
pub fn clip_files() -> Vec<String> {
    use windows::Win32::System::DataExchange::*;
    unsafe {
        if OpenClipboard(None).is_err() { return vec![]; }
        let v = GetClipboardData(15).map(|h| {
            let d = HDROP(h.0);
            (0..DragQueryFileW(d, u32::MAX, None)).map(|i| {
                let mut b = vec![0u16; DragQueryFileW(d, i, None) as usize + 1];
                let n = DragQueryFileW(d, i, Some(&mut b)) as usize;
                String::from_utf16_lossy(&b[..n])
            }).collect()
        }).unwrap_or_default();
        let _ = CloseClipboard();
        v
    }
}
/// 把文件拖出去（系统标准拖放，松手才返回）；返回是否放下了
pub fn drag_files(v: &[String]) -> bool { drag_paths(v,false) }
pub fn drag_paths(v: &[String], copy_only:bool) -> bool {
    use windows::Win32::System::Com::IDataObject;
    use windows::Win32::System::Ole::*;
    if v.is_empty() { return false; }
    unsafe {
        let ids: Vec<_> = v.iter().map(|f| ILCreateFromPathW(&HSTRING::from(f)).cast_const()).filter(|p| !p.is_null()).collect();
        let r = (|| -> windows::core::Result<bool> {
            let d: IDataObject = SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, &BHID_DataObject)?;
            OleInitialize(None)?;
            let r = SHDoDragDrop(None, &d, None, if copy_only {DROPEFFECT_COPY} else {DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK});
            OleUninitialize();
            Ok(r?.0 != 0)
        })();
        for p in ids { ILFree(Some(p)); }
        r.unwrap_or(false)
    }
}
/// 返回是否真的放进去了
static LAST_SELF_CLIP_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static NEXT_CLIP_ORDER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static CLIP_HIST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static CLIP_IMG_HIST_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static COPY_IMG_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// 清空历史、换提供者、关闭图片记录以及新的写入均会递增 COPY_IMG_GEN。
struct FailedClipImg {
    copy_gen: u64,
    post_seq: u32,
    png: std::sync::Arc<Vec<u8>>,
}
static FAILED_CLIP_IMG: std::sync::Mutex<Option<FailedClipImg>> = std::sync::Mutex::new(None);
static PREVIEW_REQ_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static READY_PREVIEW: std::sync::Mutex<Option<ReadyPreview>> = std::sync::Mutex::new(None);

pub fn clip_seq() -> u32 {
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

pub fn next_clip_order() -> u64 {
    NEXT_CLIP_ORDER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub fn current_clip_hist_gen() -> u64 {
    CLIP_HIST_GEN.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn current_clip_img_gen() -> u64 {
    CLIP_IMG_HIST_GEN.load(std::sync::atomic::Ordering::SeqCst)
}

/// 仅取消排队与在途的图片历史采集/解码及待重试图片回写（关闭图片记录开关时调用，保留文字历史）
pub fn clear_clip_img_tasks() {
    CLIP_IMG_HIST_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    COPY_IMG_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Ok(mut slot) = FAILED_CLIP_IMG.lock() {
        *slot = None;
    }
    if let Some(pair) = IMG_DECODE_QUEUE.get() {
        if let Ok(mut q) = pair.0.lock() {
            q.clear();
        }
    }
    if let Ok(mut q) = READY_CLIPS.lock() {
        q.retain(|item| !matches!(item.payload, ReadyClipPayload::Image(_)));
    }
}

pub fn bump_clip_hist_gen() -> u64 {
    let g = CLIP_HIST_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    cancel_pending_paste();
    clear_clip_img_tasks();
    clear_shared_clip_image_cache();
    if let Ok(mut q) = READY_CLIPS.lock() {
        q.retain(|item| item.want_link && matches!(item.payload, ReadyClipPayload::Text(_)));
    }
    g
}

static PASTE_REQ_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn is_self_clip_seq(seq: u32) -> bool {
    seq != 0 && LAST_SELF_CLIP_SEQ.load(std::sync::atomic::Ordering::SeqCst) == seq
}

pub fn cancel_pending_paste() {
    PASTE_REQ_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn record_self_clip_seq(seq: u32, record_self: bool) {
    if record_self {
        LAST_SELF_CLIP_SEQ.store(seq, std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn copy_text(s: &str) -> bool { copy_text_impl(s, false).is_some() }

/// 仅 Win+V 选条回写需要记录 LAST_SELF_CLIP_SEQ 避免自动粘贴重复入历史；普通复制继续正常入历史
pub fn copy_text_seq(s: &str) -> Option<u32> { copy_text_impl(s, true) }

fn copy_text_impl(s: &str, record_self: bool) -> Option<u32> {
    let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
    unsafe { put_clip_seq(13, std::slice::from_raw_parts(w.as_ptr() as *const u8, w.len() * 2), record_self) }
}

unsafe fn put_clip(kind: u32, data: &[u8]) -> bool {
    put_clip_seq(kind, data, false).is_some()
}

unsafe fn put_clip_seq(kind: u32, data: &[u8], record_self: bool) -> Option<u32> {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    cancel_pending_paste();
    // 任意普通剪贴板写入（含文字与文件）都作废在途的历史图片异步回写，避免旧图覆盖新内容
    COPY_IMG_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, data.len()) else { return None };
    let p = GlobalLock(m) as *mut u8;
    if p.is_null() { let _ = GlobalFree(Some(m)); return None; }
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    let _ = GlobalUnlock(m);
    let owner = crate::find_ctl();
    // 别的程序可能正占着剪贴板，稍等几次
    let mut n = 0;
    while OpenClipboard(owner).is_err() {
        n += 1;
        if n > 5 { let _ = GlobalFree(Some(m)); return None; }
        std::thread::sleep(std::time::Duration::from_millis(8));
    }
    if EmptyClipboard().is_err() {
        let _ = GlobalFree(Some(m));
        let _ = CloseClipboard();
        return None;
    }
    // 成功后内存归系统；没交出去的自己释放
    let ok = SetClipboardData(kind, Some(HANDLE(m.0))).is_ok();
    let seq = if ok {
        let s = GetClipboardSequenceNumber();
        record_self_clip_seq(s, record_self);
        Some(s)
    } else {
        let _ = GlobalFree(Some(m));
        None
    };
    let _ = CloseClipboard();
    seq
}

/// 剪贴板图片历史条目（仅存内存原图 PNG 与小尺寸预乘缩略图，Arc<Vec<u8>> 避免整图二次拷贝）
#[derive(Clone)]
pub struct ClipImg {
    pub hash: u64,
    pub w: u32,
    pub h: u32,
    pub png: std::sync::Arc<Vec<u8>>,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub thumb_px: std::sync::Arc<Vec<u8>>,
}

/// 剪贴板后台读取并解码完成的条目载荷
pub enum ReadyClipPayload {
    Text(String),
    Image(ClipImg),
}

/// 剪贴板后台捕获结果（携带捕获顺序与历史/图片代次，供界面线程保序安全入库）
pub struct ReadyClip {
    pub order: u64,
    pub hist_gen: u64,
    pub img_gen: u64,
    pub want_hist: bool,
    pub want_img: bool,
    pub want_link: bool,
    pub payload: ReadyClipPayload,
}

static READY_CLIPS: std::sync::Mutex<std::collections::VecDeque<ReadyClip>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

/// 后台解码完成的悬停大图预览像素
pub struct ReadyPreview {
    pub clip_id: u64,
    pub img_id: u64,
    pub ow: u32,
    pub oh: u32,
    pub byte_len: usize,
    pub pw: u32,
    pub ph: u32,
    pub px: Vec<u8>,
}

/// 单边像素安全上限（与 capture_offer 对齐）
pub const CLIP_IMG_MAX_DIM: u32 = 16384;
/// 像素总数安全上限：32 MiP = 33,554,432 像素（约 33.55 MP / 128 MiB 32bpp BGRA，覆盖 4K 4096×2160、5K 与 8K 原图回写）
pub const CLIP_IMG_MAX_PIXELS: u64 = 32 << 20;
/// 历史记录只收 24 MiB 以内的原图。截图预览仍接受原有 64 MiB 位图，另留编码开销。
pub const HISTORY_PNG_LIMIT: usize = 24 << 20;
const OFFER_PNG_LIMIT: usize = 65 << 20;

impl ClipImg {
    fn fits_history(&self) -> bool { self.png.len() <= HISTORY_PNG_LIMIT }
}
const CLIP_IMG_RAW_DIB_CAP: usize = (CLIP_IMG_MAX_PIXELS as usize) * 4 + 1024;
/// 缩略图长边上限（灵动岛剪贴板卡片与 5 秒截图预览共享同一份预乘缩略图，仅缩放预览图）
const CLIP_THUMB_EDGE: u32 = 256;

fn fnv1a64(w: u32, h: u32, px: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in w.to_le_bytes().iter().chain(&h.to_le_bytes()).chain(px) {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn fit_dims(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 { return (1, 1); }
    let k = (max_w as f32 / w as f32).min(max_h as f32 / h as f32).min(1.0);
    (((w as f32 * k).round() as u32).clamp(1, max_w), ((h as f32 * k).round() as u32).clamp(1, max_h))
}

/// 校验 PNG 签名与 chunk 边界并返回精确到 IEND 末尾的字节长度（截断 GlobalSize 尾部填充）
fn png_length(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return None; }
    let mut offset = 8usize;
    loop {
        let chunk = bytes.get(offset..)?;
        let size = u32::from_be_bytes(chunk.get(..4)?.try_into().ok()?) as usize;
        offset = offset.checked_add(12)?.checked_add(size)?;
        if offset > bytes.len() { return None; }
        if chunk.get(4..8)? == b"IEND" {
            return (size == 0).then_some(offset);
        }
    }
}

/// 零分配快速结构预检：必须包含合法尺寸的 IHDR、至少一个非空 IDAT 与末尾 IEND，避免把空壳 PNG 当作有效候选而跳过 DIB
fn png_looks_decodable(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return false; }
    let mut offset = 8usize;
    let mut has_ihdr = false;
    let mut has_idat = false;
    loop {
        let Some(chunk) = bytes.get(offset..) else { return false };
        let Some(len_bytes) = chunk.get(..4).and_then(|b| b.try_into().ok()) else { return false };
        let size = u32::from_be_bytes(len_bytes) as usize;
        let Some(kind) = chunk.get(4..8) else { return false };
        let Some(next) = offset.checked_add(12).and_then(|o| o.checked_add(size)) else { return false };
        if next > bytes.len() { return false; }
        if offset == 8 {
            if kind != b"IHDR" || size != 13 { return false; }
            let Some(ihdr) = chunk.get(8..21) else { return false };
            let w = u32::from_be_bytes(ihdr[0..4].try_into().unwrap());
            let h = u32::from_be_bytes(ihdr[4..8].try_into().unwrap());
            if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return false; }
            if (w as u64).checked_mul(h as u64).is_none_or(|p| p > CLIP_IMG_MAX_PIXELS) { return false; }
            has_ihdr = true;
        } else if kind == b"IDAT" && size > 0 {
            has_idat = true;
        } else if kind == b"IEND" {
            return size == 0 && has_ihdr && has_idat;
        }
        offset = next;
    }
}

fn parse_dib_header(dib: &[u8]) -> Option<(u32, u32, bool)> {
    if dib.len() < 40 { return None; }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    if (bi_size as usize) < 40 || (bi_size as usize) > dib.len() { return None; }
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let planes = u16::from_le_bytes(dib[12..14].try_into().ok()?);
    if planes != 1 || width <= 0 || width as u32 > CLIP_IMG_MAX_DIM || height == 0 || height.unsigned_abs() > CLIP_IMG_MAX_DIM {
        return None;
    }
    let pixels = (width as u64).checked_mul(height.unsigned_abs() as u64)?;
    if pixels > CLIP_IMG_MAX_PIXELS { return None; }
    let bit_count = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let compression = u32::from_le_bytes(dib[16..20].try_into().ok()?);
    let clr_used = u32::from_le_bytes(dib[32..36].try_into().ok()?);
    // BITMAPINFOHEADER + BI_BITFIELDS/BI_ALPHABITFIELDS 掩码与调色板可同时存在，独立累加
    let mask_bytes = match (bi_size, compression) {
        (40, 3) => 12u32,
        (40, 6) => 16u32,
        _ => 0u32,
    };
    let palette_bytes = if bit_count <= 8 {
        (if clr_used == 0 { 1u32.checked_shl(bit_count as u32)? } else { clr_used }).checked_mul(4)?
    } else {
        clr_used.checked_mul(4)?
    };
    let off_bits = 14u32
        .checked_add(bi_size)?
        .checked_add(mask_bytes)?
        .checked_add(palette_bytes)?;
    let file_size = 14u32.checked_add(u32::try_from(dib.len()).ok()?)?;
    if off_bits > file_size { return None; }
    // BI_RGB (0)、BI_BITFIELDS (3)、BI_ALPHABITFIELDS (6) 为未压缩位图，校验像素载荷长度防截断 DIBV5 误通过
    if matches!(compression, 0 | 3 | 6) {
        let row_bits = (width as u64).checked_mul(bit_count as u64)?;
        let stride = row_bits.checked_add(31)?.checked_div(32)?.checked_mul(4)?;
        let min_pixels = stride.checked_mul(height.unsigned_abs() as u64)?;
        let header_bytes = (off_bits - 14) as u64;
        if header_bytes.checked_add(min_pixels)? > dib.len() as u64 {
            return None;
        }
    }
    Some((off_bits, file_size, bit_count == 32 && compression == 0))
}

/// 给剪贴板 CF_DIB / CF_DIBV5 字节补上 14 字节 BITMAPFILEHEADER，并标记是否为 32 位 BI_RGB
fn dib_to_bmp(dib: &[u8]) -> Option<(Vec<u8>, bool)> {
    let (off_bits, file_size, fix_alpha) = parse_dib_header(dib)?;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&off_bits.to_le_bytes());
    bmp.extend_from_slice(dib);
    Some((bmp, fix_alpha))
}

/// 将 32bppBGRA 顶向下像素打包为标准自底向上 32 位 CF_DIB
fn bgra_to_dib(w: u32, h: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    if w == 0 || h == 0 { return None; }
    let stride = (w as usize).checked_mul(4)?;
    let img_size = stride.checked_mul(h as usize)?;
    if bgra.len() < img_size { return None; }
    let mut out = Vec::with_capacity(40 + img_size);
    out.extend_from_slice(&40u32.to_le_bytes()); // biSize
    out.extend_from_slice(&(w as i32).to_le_bytes()); // biWidth
    out.extend_from_slice(&(h as i32).to_le_bytes()); // biHeight (positive = bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    out.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    out.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    out.extend_from_slice(&(u32::try_from(img_size).ok()?).to_le_bytes()); // biSizeImage
    out.extend_from_slice(&[0u8; 16]); // XPels, YPels, ClrUsed, ClrImportant
    for y in (0..h as usize).rev() {
        let row = &bgra[y * stride..(y + 1) * stride];
        out.extend_from_slice(row);
    }
    Some(out)
}

/// 将 32bppBGRA 编码为内存 PNG 字节（保持 1:1 原始分辨率，使用 HGlobal 流匹配主线峰值特征）
#[cfg(any(test, feature = "shot"))]
pub fn encode_png_from_bgra(w: u32, h: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    encode_png_limited(w, h, bgra, HISTORY_PNG_LIMIT)
}

fn encode_png_limited(w: u32, h: u32, bgra: &[u8], png_limit: usize) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::*;
    if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return None; }
    if (w as u64).checked_mul(h as u64)? > CLIP_IMG_MAX_PIXELS { return None; }
    if bgra.len() < (w as usize).checked_mul(h as usize)?.checked_mul(4)? { return None; }
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal(HGLOBAL::default(), true).ok()?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache).ok()?;
        let mut frame: Option<IWICBitmapFrameEncode> = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut()).ok()?;
        let frame = frame?;
        frame.Initialize(None).ok()?;
        frame.SetSize(w, h).ok()?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).ok()?;
        if fmt != GUID_WICPixelFormat32bppBGRA { return None; }
        frame.WritePixels(h, w * 4, bgra).ok()?;
        frame.Commit().ok()?;
        enc.Commit().ok()?;
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME).ok()?;
        let len = usize::try_from(stat.cbSize).ok()?;
        if len == 0 || len > png_limit { return None; }
        stream.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut out = Vec::new();
        out.try_reserve_exact(len).ok()?;
        out.resize(len, 0);
        let mut read = 0u32;
        if stream.Read(out.as_mut_ptr() as _, len as u32, Some(&mut read)).is_err() { return None; }
        out.truncate(read as usize);
        (!out.is_empty()).then_some(out)
    }
}

/// 常见未压缩 24/32 位 CF_DIB / CF_DIBV5 原地转换为顶向下 32bppBGRA（复用原 Vec，零整图副本）：
/// 返回 Ok((w, h, bgra, opaque))；冷门格式（调色板/16bpp/RLE/非标掩码）原样退回 Err(bytes) 交 WIC BMP 回退。
pub(crate) fn decode_dib_inplace(mut bytes: Vec<u8>) -> Result<(u32, u32, Vec<u8>, bool), Vec<u8>> {
    let get_i32 = |b: &[u8], i: usize| b.get(i..i + 4).and_then(|s| s.try_into().ok()).map(i32::from_le_bytes);
    let get_u32 = |b: &[u8], i: usize| b.get(i..i + 4).and_then(|s| s.try_into().ok()).map(u32::from_le_bytes);
    let Some(hdr) = get_i32(&bytes, 0) else { return Err(bytes) };
    let (Some(w), Some(h), Some(clr_used)) = (get_i32(&bytes, 4), get_i32(&bytes, 8), get_u32(&bytes, 32)) else {
        return Err(bytes);
    };
    if ![40, 52, 56, 108, 124].contains(&hdr)
        || w <= 0
        || (w as u32) > CLIP_IMG_MAX_DIM
        || h == 0
        || h.unsigned_abs() > CLIP_IMG_MAX_DIM
        || clr_used != 0
        || bytes.get(12..14) != Some(&[1, 0])
    {
        return Err(bytes);
    }
    let bpp = match bytes.get(14..16) {
        Some([24, 0]) => 3usize,
        Some([32, 0]) => 4usize,
        _ => return Err(bytes),
    };
    let Some(comp) = get_u32(&bytes, 16) else { return Err(bytes) };
    let (offset, has_explicit_alpha) = match comp {
        0 => (hdr as usize, false),
        3 if bpp == 4 => {
            let masks = (get_u32(&bytes, 40), get_u32(&bytes, 44), get_u32(&bytes, 48));
            if masks != (Some(0x00ff_0000), Some(0x0000_ff00), Some(0x0000_00ff)) {
                return Err(bytes);
            }
            let alpha_mask = if hdr >= 56 { get_u32(&bytes, 52) } else { None };
            if matches!(alpha_mask, Some(a) if a != 0 && a != 0xff00_0000) {
                return Err(bytes);
            }
            ((hdr as usize).max(52), alpha_mask == Some(0xff00_0000))
        }
        6 if bpp == 4 => {
            let masks = (get_u32(&bytes, 40), get_u32(&bytes, 44), get_u32(&bytes, 48), get_u32(&bytes, 52));
            if masks != (Some(0x00ff_0000), Some(0x0000_ff00), Some(0x0000_00ff), Some(0xff00_0000)) {
                return Err(bytes);
            }
            ((hdr as usize).max(56), true)
        }
        _ => return Err(bytes),
    };
    let (width, height) = (w as usize, h.unsigned_abs() as usize);
    let Some(pixels) = (width as u64).checked_mul(height as u64) else { return Err(bytes) };
    if pixels > CLIP_IMG_MAX_PIXELS { return Err(bytes); }
    let Some(stride) = width.checked_mul(bpp).and_then(|v| v.checked_add(3)).map(|v| v & !3) else { return Err(bytes) };
    let Some(n) = width.checked_mul(height).and_then(|v| v.checked_mul(4)) else { return Err(bytes) };
    let Some(end) = stride.checked_mul(height).and_then(|v| offset.checked_add(v)) else { return Err(bytes) };
    if end > bytes.len() { return Err(bytes); }
    if n > bytes.len() && bytes.try_reserve_exact(n - bytes.len()).is_err() {
        return Err(bytes);
    }
    bytes.copy_within(offset..end, 0);
    bytes.resize(n, 0);
    let opaque = if bpp == 4 {
        if has_explicit_alpha {
            // 显式声明 Alpha 掩码时原样保留透明通道（含全透明像素）
            bytes.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
        } else {
            // BI_RGB / 3 掩码 BI_BITFIELDS 的高字节为保留填充位，统一规整为不透明
            for p in bytes.as_chunks_mut::<4>().0 { p[3] = 255; }
            true
        }
    } else {
        // 24 位 BGR 每行字节数 <= BGRA 行宽，倒序原地展开不会覆盖未读源像素
        for y in (0..height).rev() {
            for x in (0..width).rev() {
                let src = y * stride + x * 3;
                let dst = (y * width + x) * 4;
                let pixel = [bytes[src], bytes[src + 1], bytes[src + 2], 255];
                bytes[dst..dst + 4].copy_from_slice(&pixel);
            }
        }
        true
    };
    if h > 0 {
        let row = width * 4;
        for y in 0..height / 2 {
            let (top, bottom) = bytes.split_at_mut((height - 1 - y) * row);
            top[y * row..][..row].swap_with_slice(&mut bottom[..row]);
        }
    }
    Ok((w as u32, h.unsigned_abs(), bytes, opaque))
}

/// 直接从 32bppBGRA 顶向下缓冲采样生成缩略图（预乘 32bppPBGRA），避免 PNG 编码后再次解码
fn thumb_from_bgra(w: u32, h: u32, bgra: &[u8], opaque: bool) -> Option<(u32, u32, Vec<u8>)> {
    let (tw, th) = fit_dims(w, h, CLIP_THUMB_EDGE, CLIP_THUMB_EDGE);
    let len = (tw as usize).checked_mul(th as usize)?.checked_mul(4)?;
    let mut px = Vec::new();
    px.try_reserve_exact(len).ok()?;
    let (sw, sh) = (w as usize, h as usize);
    for ty in 0..th as usize {
        let sy = (ty * sh / th as usize).min(sh - 1);
        for tx in 0..tw as usize {
            let sx = (tx * sw / tw as usize).min(sw - 1);
            let i = (sy * sw + sx) * 4;
            let [b, g, r, a] = [bgra[i], bgra[i + 1], bgra[i + 2], bgra[i + 3]];
            if opaque || a == 255 {
                px.extend_from_slice(&[b, g, r, a]);
            } else {
                let pm = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
                px.extend_from_slice(&[pm(b), pm(g), pm(r), a]);
            }
        }
    }
    Some((tw, th, px))
}

unsafe fn wic_scale_frame_pbgra(
    f: &windows::Win32::Graphics::Imaging::IWICImagingFactory,
    frame: &windows::Win32::Graphics::Imaging::IWICBitmapFrameDecode,
    w: u32,
    h: u32,
    max_w: u32,
    max_h: u32,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::*;
    let (tw, th) = fit_dims(w, h, max_w, max_h);
    let conv = f.CreateFormatConverter().ok()?;
    if (tw, th) != (w, h) {
        let scaler = f.CreateBitmapScaler().ok()?;
        scaler.Initialize(frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    } else {
        conv.Initialize(frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
    }
    let target_bytes = (tw as usize).checked_mul(th as usize)?.checked_mul(4)?;
    let mut px = Vec::new();
    px.try_reserve_exact(target_bytes).ok()?;
    px.resize(target_bytes, 0);
    conv.CopyPixels(std::ptr::null(), tw * 4, &mut px).ok()?;
    Some((tw, th, px))
}

/// 零拷贝 PNG 捕获：使用 IWICStream::InitializeFromMemory 直接借用原始 Vec 流式生成缩略图，最后零拷贝移入 Arc<Vec<u8>>
fn decode_png_owned(mut bytes: Vec<u8>) -> Option<ClipImg> {
    use windows::Win32::Graphics::Imaging::*;
    let len = png_length(&bytes)?;
    if len > OFFER_PNG_LIMIT { return None; }
    bytes.truncate(len);
    let (w, h, tw, th, thumb_px) = unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(&bytes).ok()?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        if dec.GetContainerFormat().ok() != Some(GUID_ContainerFormatPng) {
            return None;
        }
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return None; }
        let pixels = (w as u64).checked_mul(h as u64)?;
        if pixels > CLIP_IMG_MAX_PIXELS { return None; }
        let (tw, th, thumb_px) = wic_scale_frame_pbgra(&f, &frame, w, h, CLIP_THUMB_EDGE, CLIP_THUMB_EDGE)?;
        (w, h, tw, th, thumb_px)
    };
    let hash = fnv1a64(w, h, &thumb_px);
    Some(ClipImg {
        hash,
        w,
        h,
        png: std::sync::Arc::new(bytes),
        thumb_w: tw,
        thumb_h: th,
        thumb_px: std::sync::Arc::new(thumb_px),
    })
}

/// 零拷贝 DIB 捕获：常见 24/32bpp 走原地转换、直接采样缩略图并单次编码 PNG；冷门格式走 WIC BMP 回退
fn decode_dib_owned(bytes: Vec<u8>, png_limit: usize) -> Option<ClipImg> {
    let (w, h, bgra, opaque) = match decode_dib_inplace(bytes) {
        Ok(decoded) => decoded,
        Err(orig) => {
            use windows::Win32::Graphics::Imaging::*;
            let (bmp, fix_alpha) = dib_to_bmp(&orig)?;
            drop(orig);
            unsafe {
                let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
                let stream = f.CreateStream().ok()?;
                stream.InitializeFromMemory(&bmp).ok()?;
                let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
                let frame = dec.GetFrame(0).ok()?;
                let (mut w, mut h) = (0u32, 0u32);
                frame.GetSize(&mut w, &mut h).ok()?;
                if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return None; }
                let pixels = (w as u64).checked_mul(h as u64)?;
                if pixels > CLIP_IMG_MAX_PIXELS { return None; }
                let target_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
                let conv = f.CreateFormatConverter().ok()?;
                conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
                let mut bgra = Vec::new();
                bgra.try_reserve_exact(target_bytes).ok()?;
                bgra.resize(target_bytes, 0);
                conv.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ok()?;
                let opaque = if fix_alpha && bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
                    for p in bgra.as_chunks_mut::<4>().0 { p[3] = 255; }
                    true
                } else {
                    bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
                };
                (w, h, bgra, opaque)
            }
        }
    };
    let (tw, th, thumb_px) = thumb_from_bgra(w, h, &bgra, opaque)?;
    let png_bytes = encode_png_limited(w, h, &bgra, png_limit)?;
    drop(bgra);
    let hash = fnv1a64(w, h, &thumb_px);
    Some(ClipImg {
        hash,
        w,
        h,
        png: std::sync::Arc::new(png_bytes),
        thumb_w: tw,
        thumb_h: th,
        thumb_px: std::sync::Arc::new(thumb_px),
    })
}

/// 将内存 PNG 等比缩放解码为预乘 32bppPBGRA，供悬停大图预览与测试使用
pub fn decode_png_fit(png: &[u8], max_w: u32, max_h: u32) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::*;
    if png.is_empty() || max_w == 0 || max_h == 0 { return None; }
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return None; }
        if (w as u64).checked_mul(h as u64)? > CLIP_IMG_MAX_PIXELS { return None; }
        wic_scale_frame_pbgra(&f, &frame, w, h, max_w, max_h)
    }
}

/// 将内存 PNG 按 1:1 原始分辨率解码并打包为 32 位 CF_DIB（用于剪贴板回写）
pub(crate) fn decode_png_to_dib(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::*;
    let clean_len = png_length(png)?;
    let png = &png[..clean_len];
    unsafe {
        let f: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > CLIP_IMG_MAX_DIM || h > CLIP_IMG_MAX_DIM { return None; }
        let pixels = (w as u64).checked_mul(h as u64)?;
        if pixels > CLIP_IMG_MAX_PIXELS { return None; }
        let raw_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let conv = f.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(raw_bytes).ok()?;
        bgra.resize(raw_bytes, 0);
        conv.CopyPixels(std::ptr::null(), w * 4, &mut bgra).ok()?;
        let dib = bgra_to_dib(w, h, &bgra)?;
        Some((w, h, dib))
    }
}

#[cfg(test)]
pub(crate) fn decode_raw_dib_for_profile(dib: Vec<u8>) -> Option<ClipImg> {
    decode_dib_owned(dib, OFFER_PNG_LIMIT)
}

#[cfg(test)]
pub(crate) fn decode_raw_png_for_profile(png: Vec<u8>) -> Option<ClipImg> {
    decode_png_owned(png)
}

enum WriteImgResult {
    Written(u32),
    Superseded,
    Failed { post_seq: u32 },
}

/// 在后台线程中将内存 PNG 1:1 解码为 32 位 CF_DIB 并双格式写回剪贴板；
/// 写前及 OpenClipboard 加锁后紧接 EmptyClipboard 之前双重核对代次与 expected_seq，避免覆盖外部应用新复制的内容；
/// 若 EmptyClipboard 之后双格式写失败，在持锁状态下记录 post_seq，避免被自身的序号递增误吞失败提示。
fn write_image_clip_sync(png: &[u8], my_gen: u64, my_hist_gen: u64, my_img_gen: u64, expected_seq: u32) -> WriteImgResult {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    let valid = || {
        COPY_IMG_GEN.load(std::sync::atomic::Ordering::SeqCst) == my_gen
            && current_clip_hist_gen() == my_hist_gen
            && current_clip_img_gen() == my_img_gen
    };
    if !valid() || clip_seq() != expected_seq { return WriteImgResult::Superseded; }
    let Some(clean_len) = png_length(png) else { return WriteImgResult::Failed { post_seq: expected_seq } };
    let png = &png[..clean_len];
    let dib = decode_png_to_dib(png).map(|(_, _, b)| b);
    if !valid() || clip_seq() != expected_seq { return WriteImgResult::Superseded; }
    unsafe {
        let Some(owner) = crate::find_ctl() else {
            return WriteImgResult::Failed { post_seq: expected_seq };
        };
        let alloc = |data: &[u8]| -> Option<HGLOBAL> {
            let m = GlobalAlloc(GMEM_MOVEABLE, data.len()).ok()?;
            let p = GlobalLock(m) as *mut u8;
            if p.is_null() { let _ = GlobalFree(Some(m)); return None; }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(m);
            Some(m)
        };
        let Some(m_png) = alloc(png) else { return WriteImgResult::Failed { post_seq: expected_seq } };
        let m_dib = dib.as_deref().and_then(alloc);
        let mut n = 0;
        while OpenClipboard(Some(owner)).is_err() {
            n += 1;
            if !valid() || clip_seq() != expected_seq {
                let _ = GlobalFree(Some(m_png));
                if let Some(m) = m_dib { let _ = GlobalFree(Some(m)); }
                return WriteImgResult::Superseded;
            }
            if n > 5 {
                let _ = GlobalFree(Some(m_png));
                if let Some(m) = m_dib { let _ = GlobalFree(Some(m)); }
                return WriteImgResult::Failed { post_seq: expected_seq };
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        }
        // 已持有剪贴板锁：此刻其他应用无法改写剪贴板，校验序号确保不覆盖外部新内容
        if !valid() || GetClipboardSequenceNumber() != expected_seq {
            let _ = GlobalFree(Some(m_png));
            if let Some(m) = m_dib { let _ = GlobalFree(Some(m)); }
            let _ = CloseClipboard();
            return WriteImgResult::Superseded;
        }
        if EmptyClipboard().is_err() {
            let _ = GlobalFree(Some(m_png));
            if let Some(m) = m_dib { let _ = GlobalFree(Some(m)); }
            let _ = CloseClipboard();
            return WriteImgResult::Failed { post_seq: expected_seq };
        }
        let png_fmt = RegisterClipboardFormatW(w!("PNG"));
        let ok_png = png_fmt != 0 && SetClipboardData(png_fmt, Some(HANDLE(m_png.0))).is_ok();
        if !ok_png { let _ = GlobalFree(Some(m_png)); }
        let ok_dib = if let Some(m) = m_dib {
            let ok = SetClipboardData(8, Some(HANDLE(m.0))).is_ok();
            if !ok { let _ = GlobalFree(Some(m)); }
            ok
        } else { false };
        let res = if ok_png || ok_dib {
            let s = GetClipboardSequenceNumber();
            LAST_SELF_CLIP_SEQ.store(s, std::sync::atomic::Ordering::SeqCst);
            WriteImgResult::Written(s)
        } else {
            WriteImgResult::Failed { post_seq: GetClipboardSequenceNumber() }
        };
        let _ = CloseClipboard();
        res
    }
}

pub fn take_failed_clip_img() -> Option<std::sync::Arc<Vec<u8>>> {
    let failed = FAILED_CLIP_IMG.lock().unwrap().take()?;
    (failed.copy_gen == COPY_IMG_GEN.load(std::sync::atomic::Ordering::SeqCst)
        && failed.post_seq == clip_seq()).then_some(failed.png)
}

/// 异步在后台线程 1:1 解码图片、构造 DIB 并写回剪贴板，结果通过 NOTE_CLIP_COPIED / NOTE_CLIP_COPY_FAIL 回报界面线程
pub fn copy_image_async(png: std::sync::Arc<Vec<u8>>, ctl: HWND, paste: Option<PasteTarget>) {
    // 在解码前锁定粘贴代次。后续 Win+V 会话即使尚未写剪贴板，也能取消本次粘贴。
    let paste_gen = PASTE_REQ_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let expected_seq = clip_seq();
    let my_hist_gen = current_clip_hist_gen();
    let my_img_gen = current_clip_img_gen();
    let my_gen = COPY_IMG_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("clip-copy".into()).stack_size(256 * 1024).spawn(move || unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let written = write_image_clip_sync(&png, my_gen, my_hist_gen, my_img_gen, expected_seq);
        if com.is_ok() { CoUninitialize(); }
        let still_valid = || {
            COPY_IMG_GEN.load(std::sync::atomic::Ordering::SeqCst) == my_gen
                && current_clip_hist_gen() == my_hist_gen
                && current_clip_img_gen() == my_img_gen
        };
        if !still_valid() { return; }
        match written {
            WriteImgResult::Written(seq) => {
                if let Some(target) = paste {
                    wait_and_paste(target, seq, paste_gen, ui, still_valid);
                } else if ui != 0 && clip_seq() == seq {
                    let _ = PostMessageW(Some(hw(ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_COPIED), LPARAM(0));
                }
            }
            WriteImgResult::Superseded => {}
            WriteImgResult::Failed { post_seq } => {
                if clip_seq() != post_seq { return; }
                let stored = {
                    let mut slot = FAILED_CLIP_IMG.lock().unwrap();
                    if still_valid() && clip_seq() == post_seq {
                        *slot = Some(FailedClipImg { copy_gen: my_gen, post_seq, png });
                        true
                    } else {
                        false
                    }
                };
                if stored && ui != 0 {
                    let _ = PostMessageW(Some(hw(ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_COPY_FAIL), LPARAM(0));
                }
            }
        }
    });
}

pub fn cancel_preview_decode() {
    let mut slot = READY_PREVIEW.lock().unwrap();
    PREVIEW_REQ_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    *slot = None;
}

pub fn take_ready_preview() -> Option<ReadyPreview> {
    READY_PREVIEW.lock().unwrap().take()
}

/// 在后台线程执行悬停大图预览 PNG 解码与等比缩放，完成后通知界面线程上传位图
#[allow(clippy::too_many_arguments)]
pub fn request_preview_decode(
    clip_id: u64,
    img_id: u64,
    ow: u32,
    oh: u32,
    png: std::sync::Arc<Vec<u8>>,
    max_w: u32,
    max_h: u32,
    ctl: HWND,
) {
    let my_gen = PREVIEW_REQ_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().name("clip-prev".into()).stack_size(256 * 1024).spawn(move || unsafe {
        if PREVIEW_REQ_GEN.load(std::sync::atomic::Ordering::SeqCst) != my_gen { return; }
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let decoded = decode_png_fit(&png, max_w, max_h);
        if com.is_ok() { CoUninitialize(); }
        if let Some((pw, ph, px)) = decoded {
            let published = {
                let mut slot = READY_PREVIEW.lock().unwrap();
                if PREVIEW_REQ_GEN.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                    *slot = Some(ReadyPreview {
                        clip_id,
                        img_id,
                        ow,
                        oh,
                        byte_len: png.len(),
                        pw,
                        ph,
                        px,
                    });
                    true
                } else {
                    false
                }
            };
            if published && ui != 0 {
                let _ = PostMessageW(Some(hw(ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_PREVIEW), LPARAM(0));
            }
        }
    });
}

/// Clipboard must already be open on the calling thread.
pub(crate) unsafe fn clip_barred() -> bool {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    let id = |s: PCWSTR| RegisterClipboardFormatW(s);
    [w!("ExcludeClipboardContentFromMonitorProcessing"), w!("Clipboard Viewer Ignore")]
        .into_iter()
        .any(|s| {
            let f = id(s);
            f != 0 && IsClipboardFormatAvailable(f).is_ok()
        })
        || {
            let f = id(w!("CanIncludeInClipboardHistory"));
            f != 0 && GetClipboardData(f).ok().is_some_and(|h| {
                let g = HGLOBAL(h.0);
                if GlobalSize(g) < 4 { return true; }
                let p = GlobalLock(g) as *const u32;
                if p.is_null() { return true; }
                let no = *p == 0;
                let _ = GlobalUnlock(g);
                no
            })
        }
}

enum ReadClipBytes {
    Data(Vec<u8>),
    TooLarge,
    TransientErr,
}

unsafe fn read_clip_bytes_ex(fmt: u32, cap: usize) -> ReadClipBytes {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    if fmt == 0 { return ReadClipBytes::TransientErr; }
    let Ok(h) = GetClipboardData(fmt) else { return ReadClipBytes::TransientErr };
    let g = HGLOBAL(h.0);
    let sz = GlobalSize(g);
    if sz == 0 { return ReadClipBytes::TransientErr; }
    if sz > cap { return ReadClipBytes::TooLarge; }
    let p = GlobalLock(g) as *const u8;
    if p.is_null() { return ReadClipBytes::TransientErr; }
    let mut out = Vec::new();
    if out.try_reserve_exact(sz).is_err() {
        let _ = GlobalUnlock(g);
        return ReadClipBytes::TransientErr;
    }
    out.extend_from_slice(std::slice::from_raw_parts(p, sz));
    let _ = GlobalUnlock(g);
    ReadClipBytes::Data(out)
}

/// 剪贴板历史用的全文。密码管理器等声明「不要记录」的内容返回 None
#[cfg_attr(not(feature = "shot"), allow(dead_code))]
pub fn clip_note() -> Option<String> {
    use windows::Win32::System::{DataExchange::*, Memory::*};
    unsafe {
        if is_self_clip_seq(GetClipboardSequenceNumber()) { return None; }
        // 复制的程序可能还占着剪贴板
        let mut n = 0;
        while OpenClipboard(None).is_err() { n += 1; if n > 5 { return None; } std::thread::sleep(std::time::Duration::from_millis(8)); }
        let barred = is_self_clip_seq(GetClipboardSequenceNumber()) || clip_barred();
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

const CLIP_IMG_QUEUE_BYTES_CAP: usize = 48 << 20;
const CLIP_IMG_DIB_WITH_PNG_CAP: usize = 24 << 20;
const CLIP_IMG_DUAL_DIB_CAP: usize = 16 << 20;
const CLIP_IMG_SINGLE_JOB_CAP: usize = CLIP_IMG_RAW_DIB_CAP + HISTORY_PNG_LIMIT;

const DIB_FMT_V5: u8 = 1 << 0;
const DIB_FMT_STD: u8 = 1 << 1;

enum RawImgCand {
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

impl RawImgCand {
    fn capacity(&self) -> usize {
        match self { RawImgCand::Png(b) | RawImgCand::Dib(b) => b.capacity() }
    }
}

struct RawPayload {
    cands: Vec<RawImgCand>,
    attempted_dib_fmts: u8,
    has_omitted_dib: bool,
    transient_read_err: bool,
}

enum RawSlot {
    Raw(RawPayload),
    InProgress,
    Decoded(Option<ClipImg>),
}

struct RawClipImgData {
    png_limit: usize,
    byte_len: usize,
    slot: std::sync::Mutex<RawSlot>,
    cv: std::sync::Condvar,
}

impl RawClipImgData {
    fn new(cands: Vec<RawImgCand>, attempted_dib_fmts: u8, has_omitted_dib: bool, transient_read_err: bool, byte_len: usize) -> Self {
        Self {
            byte_len,
            png_limit: HISTORY_PNG_LIMIT,
            slot: std::sync::Mutex::new(RawSlot::Raw(RawPayload {
                cands,
                attempted_dib_fmts,
                has_omitted_dib,
                transient_read_err,
            })),
            cv: std::sync::Condvar::new(),
        }
    }
}

enum SeqImgState {
    Reading(u64, usize),
    // (epoch, raw, remaining waiters, keep_raw)
    Handoff(u64, std::sync::Arc<RawClipImgData>, usize, bool),
    Raw(std::sync::Arc<RawClipImgData>, std::time::Instant),
    Decoding(u64, std::sync::Arc<RawClipImgData>),
    Ready(Option<ClipImg>, std::time::Instant),
}

enum ReadRawOutcome {
    Data(std::sync::Arc<RawClipImgData>),
    Barred,
    TransientMiss,
}

enum DecodeOutcome {
    Decoded(ClipImg),
    DefinitiveFail,
    TransientFail,
}

enum AcquireRaw {
    AlreadyDecoded(ClipImg),
    Raw(std::sync::Arc<RawClipImgData>),
    DefinitiveMiss,
    CancelledOrTransient,
}

fn is_active_seq_state(st: &SeqImgState) -> bool {
    matches!(st, SeqImgState::Reading(..) | SeqImgState::Handoff(..) | SeqImgState::Decoding(..))
}

type SeqImgCache = (std::sync::Mutex<Vec<(u32, SeqImgState)>>, std::sync::Condvar);
static NEXT_SEQ_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static SEQ_IMG_CACHE: std::sync::LazyLock<SeqImgCache> =
    std::sync::LazyLock::new(|| (std::sync::Mutex::new(Vec::with_capacity(2)), std::sync::Condvar::new()));

fn insert_seq_entry(entries: &mut Vec<(u32, SeqImgState)>, seq: u32, state: SeqImgState) {
    if let Some(pos) = entries.iter().position(|(s, _)| *s == seq) {
        entries[pos].1 = state;
        return;
    }
    while entries.len() >= 2 {
        if let Some(evict) = entries.iter().position(|(_, st)| !is_active_state(st)) {
            entries.remove(evict);
        } else {
            break;
        }
    }
    entries.push((seq, state));
}

#[inline]
fn is_active_state(st: &SeqImgState) -> bool {
    is_active_seq_state(st)
}

fn trim_seq_entries(entries: &mut Vec<(u32, SeqImgState)>) {
    while entries.len() > 2 {
        if let Some(evict) = entries.iter().position(|(_, st)| !is_active_seq_state(st)) {
            entries.remove(evict);
        } else {
            break;
        }
    }
}

/// 清空按序号图片共享缓存（清空历史、关闭功能或空闲回收时释放引用）
pub fn clear_shared_clip_image_cache() {
    let (lock, cv) = &*SEQ_IMG_CACHE;
    let mut guard = lock.lock().unwrap();
    guard.clear();
    cv.notify_all();
}

/// 淘汰超过指定存活期的图片共享缓存项，保留仍在读取、交接或解码中的条目
pub fn evict_expired_shared_clip_image(max_age: std::time::Duration) {
    let (lock, _) = &*SEQ_IMG_CACHE;
    let mut guard = lock.lock().unwrap();
    guard.retain(|(_, st)| match st {
        SeqImgState::Reading(..) | SeqImgState::Handoff(..) | SeqImgState::Decoding(..) => true,
        SeqImgState::Raw(_, at) | SeqImgState::Ready(_, at) => at.elapsed() < max_age,
    });
}

fn mark_clip_seq_barred(seq: u32) {
    if seq == 0 { return; }
    let (lock, cv) = &*SEQ_IMG_CACHE;
    let mut guard = lock.lock().unwrap();
    if !guard.iter().any(|(s, st)| *s == seq && is_active_seq_state(st)) {
        insert_seq_entry(&mut guard, seq, SeqImgState::Ready(None, std::time::Instant::now()));
        cv.notify_all();
    }
}

/// 原子占位并共享读取同一剪贴板序号的原始图片候选：
/// 避免并发重复 OpenClipboard；瞬时读取失败仅释放占位不写入负缓存；失效调用方不残留缓存。
fn acquire_raw_for_seq_with(
    seq: u32,
    still_valid: &impl Fn() -> bool,
    reader: impl FnOnce() -> ReadRawOutcome,
) -> AcquireRaw {
    if seq == 0 || !still_valid() { return AcquireRaw::CancelledOrTransient; }
    let (lock, cv) = &*SEQ_IMG_CACHE;
    let my_epoch = NEXT_SEQ_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    {
        let mut guard = lock.lock().unwrap();
        loop {
            if !still_valid() { return AcquireRaw::CancelledOrTransient; }
            match guard.iter().position(|(s, _)| *s == seq) {
                Some(pos) => match &mut guard[pos].1 {
                    SeqImgState::Reading(ep, waiters) => {
                        let waited_epoch = *ep;
                        *waiters += 1;
                        guard = cv.wait(guard).unwrap();
                        if let Some(p) = guard.iter().position(|(s, _)| *s == seq) {
                            match &mut guard[p].1 {
                                SeqImgState::Reading(e, w) if *e == waited_epoch => {
                                    *w = w.saturating_sub(1);
                                }
                                SeqImgState::Handoff(e, r, rem, keep_raw) if *e == waited_epoch => {
                                    let cloned = std::sync::Arc::clone(r);
                                    let waiter_valid = still_valid();
                                    if waiter_valid { *keep_raw = true; }
                                    *rem = rem.saturating_sub(1);
                                    let is_last = *rem == 0;
                                    if is_last {
                                        if *keep_raw {
                                            guard[p].1 = SeqImgState::Raw(std::sync::Arc::clone(&cloned), std::time::Instant::now());
                                        } else {
                                            guard.remove(p);
                                        }
                                        trim_seq_entries(&mut guard);
                                        cv.notify_all();
                                    }
                                    if waiter_valid {
                                        return AcquireRaw::Raw(cloned);
                                    } else {
                                        return AcquireRaw::CancelledOrTransient;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    SeqImgState::Handoff(_, r, _, keep_raw) => {
                        *keep_raw = true;
                        return AcquireRaw::Raw(std::sync::Arc::clone(r));
                    }
                    SeqImgState::Raw(r, _) | SeqImgState::Decoding(_, r) => {
                        return AcquireRaw::Raw(std::sync::Arc::clone(r));
                    }
                    SeqImgState::Ready(Some(img), _) => {
                        return AcquireRaw::AlreadyDecoded(img.clone());
                    }
                    SeqImgState::Ready(None, _) => {
                        return AcquireRaw::DefinitiveMiss;
                    }
                },
                None => {
                    insert_seq_entry(&mut guard, seq, SeqImgState::Reading(my_epoch, 0));
                    break;
                }
            }
        }
    }
    struct ReadingGuard {
        seq: u32,
        epoch: u64,
        done: bool,
    }
    impl Drop for ReadingGuard {
        fn drop(&mut self) {
            if !self.done {
                let (lock, cv) = &*SEQ_IMG_CACHE;
                let mut guard = lock.lock().unwrap();
                guard.retain(|(s, st)| !(*s == self.seq && matches!(st, SeqImgState::Reading(e, _) if *e == self.epoch)));
                cv.notify_all();
            }
        }
    }
    let mut guard_drop = ReadingGuard { seq, epoch: my_epoch, done: false };
    if !still_valid() {
        return AcquireRaw::CancelledOrTransient;
    }
    let outcome = reader();
    let (lock, cv) = &*SEQ_IMG_CACHE;
    let mut guard = lock.lock().unwrap();
    let valid_now = still_valid();
    let pos = guard.iter().position(|(s, st)| *s == seq && matches!(st, SeqImgState::Reading(e, _) if *e == my_epoch));
    let ret = match outcome {
        ReadRawOutcome::Data(raw) => {
            if let Some(p) = pos {
                let waiters = match guard[p].1 {
                    SeqImgState::Reading(_, w) => w,
                    _ => 0,
                };
                if waiters > 0 {
                    // 只要有已注册等待方就经由 Handoff 移交，避免有效 leader 抢先进入 Decoding 并提前移除条目
                    guard[p].1 = SeqImgState::Handoff(my_epoch, std::sync::Arc::clone(&raw), waiters, valid_now);
                } else if valid_now {
                    guard[p].1 = SeqImgState::Raw(std::sync::Arc::clone(&raw), std::time::Instant::now());
                } else {
                    guard.remove(p);
                }
            }
            if valid_now { AcquireRaw::Raw(raw) } else { AcquireRaw::CancelledOrTransient }
        }
        ReadRawOutcome::Barred => {
            if let Some(p) = pos {
                if valid_now {
                    guard[p].1 = SeqImgState::Ready(None, std::time::Instant::now());
                } else {
                    guard.remove(p);
                }
            }
            AcquireRaw::DefinitiveMiss
        }
        ReadRawOutcome::TransientMiss => {
            if let Some(p) = pos {
                guard.remove(p);
            }
            AcquireRaw::CancelledOrTransient
        }
    };
    trim_seq_entries(&mut guard);
    guard_drop.done = true;
    cv.notify_all();
    ret
}

/// 按剪贴板序号共享读取与解码：
/// 每个调用方拿到独立的 Arc<RawClipImgData>；发起解码的调用方失效时仅撤销自己的缓存占位，
/// 其余仍有效的等待方（如剪贴板历史）可凭自己的 Arc 独立完成解码，不因序号变化或截图提示失效而丢图。
fn shared_decode_for_seq_with(
    seq: u32,
    preloaded: Option<std::sync::Arc<RawClipImgData>>,
    still_valid: impl Fn() -> bool,
    reader: impl FnOnce() -> ReadRawOutcome,
    mut decoder: impl FnMut(&RawClipImgData) -> DecodeOutcome,
) -> Option<ClipImg> {
    if seq == 0 || !still_valid() { return None; }
    let raw = match preloaded {
        Some(r) => r,
        None => match acquire_raw_for_seq_with(seq, &still_valid, reader) {
            AcquireRaw::AlreadyDecoded(img) => return Some(img),
            AcquireRaw::Raw(r) => r,
            AcquireRaw::DefinitiveMiss | AcquireRaw::CancelledOrTransient => return None,
        },
    };
    let (lock, cv) = &*SEQ_IMG_CACHE;
    loop {
        if !still_valid() { return None; }
        let my_epoch = NEXT_SEQ_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let became_leader = {
            let mut guard = lock.lock().unwrap();
            loop {
                if !still_valid() { return None; }
                match guard.iter().position(|(s, _)| *s == seq) {
                    Some(pos) => match &guard[pos].1 {
                        SeqImgState::Reading(..) | SeqImgState::Handoff(..) | SeqImgState::Decoding(..) => {
                            guard = cv.wait(guard).unwrap();
                        }
                        SeqImgState::Ready(img, _) => {
                            return img.clone();
                        }
                        SeqImgState::Raw(_, _) => {
                            guard[pos].1 = SeqImgState::Decoding(my_epoch, std::sync::Arc::clone(&raw));
                            break true;
                        }
                    },
                    None => {
                        insert_seq_entry(&mut guard, seq, SeqImgState::Decoding(my_epoch, std::sync::Arc::clone(&raw)));
                        break true;
                    }
                }
            }
        };
        if !became_leader { continue; }
        struct DecodingGuard {
            seq: u32,
            epoch: u64,
            done: bool,
        }
        impl Drop for DecodingGuard {
            fn drop(&mut self) {
                if !self.done {
                    let (lock, cv) = &*SEQ_IMG_CACHE;
                    let mut guard = lock.lock().unwrap();
                    guard.retain(|(s, st)| !(*s == self.seq && matches!(st, SeqImgState::Decoding(e, _) if *e == self.epoch)));
                    cv.notify_all();
                }
            }
        }
        let mut guard_drop = DecodingGuard { seq, epoch: my_epoch, done: false };
        if !still_valid() {
            return None;
        }
        let outcome = decoder(&raw);
        let (valid_now, out) = {
            let mut guard = lock.lock().unwrap();
            let valid = still_valid();
            let pos = guard.iter().position(|(s, st)| *s == seq && matches!(st, SeqImgState::Decoding(e, _) if *e == my_epoch));
            let res = match outcome {
                DecodeOutcome::Decoded(img) if valid => {
                    if let Some(p) = pos {
                        guard[p].1 = SeqImgState::Ready(Some(img.clone()), std::time::Instant::now());
                    }
                    Some(img)
                }
                DecodeOutcome::DefinitiveFail if valid => {
                    if let Some(p) = pos {
                        guard[p].1 = SeqImgState::Ready(None, std::time::Instant::now());
                    }
                    None
                }
                DecodeOutcome::Decoded(_) | DecodeOutcome::DefinitiveFail | DecodeOutcome::TransientFail => {
                    if let Some(p) = pos {
                        guard.remove(p);
                    }
                    None
                }
            };
            trim_seq_entries(&mut guard);
            guard_drop.done = true;
            cv.notify_all();
            (valid, res)
        };
        if valid_now { return out; }
        return None;
    }
}

struct DibReadResult {
    cands: Vec<RawImgCand>,
    attempted_fmts: u8,
    omitted_fmts: u8,
    transient_err: bool,
}

unsafe fn read_dib_candidates_unlocked(dibv5_fmt: u32, dib_fmt: u32, max_bytes: usize, skip_fmts: u8) -> DibReadResult {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    let has_v5 = (skip_fmts & DIB_FMT_V5) == 0 && IsClipboardFormatAvailable(dibv5_fmt).is_ok();
    let has_dib = (skip_fmts & DIB_FMT_STD) == 0
        && (IsClipboardFormatAvailable(dib_fmt).is_ok() || IsClipboardFormatAvailable(2).is_ok());
    let mut out = DibReadResult {
        cands: Vec::with_capacity(2),
        attempted_fmts: skip_fmts,
        omitted_fmts: 0,
        transient_err: false,
    };
    if max_bytes < 40 {
        if has_v5 { out.omitted_fmts |= DIB_FMT_V5; }
        if has_dib { out.omitted_fmts |= DIB_FMT_STD; }
        return out;
    }
    let mut used = 0usize;
    if has_v5 {
        match read_clip_bytes_ex(dibv5_fmt, max_bytes) {
            ReadClipBytes::Data(mut b) => {
                out.attempted_fmts |= DIB_FMT_V5;
                if parse_dib_header(&b).is_some() {
                    b.shrink_to_fit();
                    used = b.capacity();
                    out.cands.push(RawImgCand::Dib(b));
                }
            }
            ReadClipBytes::TooLarge => {
                if max_bytes >= CLIP_IMG_RAW_DIB_CAP {
                    out.attempted_fmts |= DIB_FMT_V5;
                } else {
                    out.omitted_fmts |= DIB_FMT_V5;
                }
            }
            ReadClipBytes::TransientErr => {
                out.omitted_fmts |= DIB_FMT_V5;
                out.transient_err = true;
            }
        }
    }
    if has_dib {
        let cap = if out.cands.is_empty() {
            max_bytes
        } else {
            CLIP_IMG_DUAL_DIB_CAP.min(max_bytes).saturating_sub(used)
        };
        if cap < 40 {
            out.omitted_fmts |= DIB_FMT_STD;
        } else {
            match read_clip_bytes_ex(dib_fmt, cap) {
                ReadClipBytes::Data(mut b) => {
                    out.attempted_fmts |= DIB_FMT_STD;
                    if parse_dib_header(&b).is_some() {
                        b.shrink_to_fit();
                        out.cands.push(RawImgCand::Dib(b));
                    }
                }
                ReadClipBytes::TooLarge => {
                    if cap >= CLIP_IMG_RAW_DIB_CAP {
                        out.attempted_fmts |= DIB_FMT_STD;
                    } else {
                        out.omitted_fmts |= DIB_FMT_STD;
                    }
                }
                ReadClipBytes::TransientErr => {
                    out.omitted_fmts |= DIB_FMT_STD;
                    out.transient_err = true;
                }
            }
        }
    }
    out
}

fn open_clipboard_for_seq(seq: u32, still_valid: &(impl Fn() -> bool + ?Sized)) -> bool {
    use windows::Win32::System::DataExchange::OpenClipboard;
    let mut n = 0;
    while n < 12 {
        if !still_valid() || clip_seq() != seq { return false; }
        if unsafe { OpenClipboard(None) }.is_ok() { return true; }
        n += 1;
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    false
}

fn read_raw_clip_image_seq(seq: u32, png_limit: usize, still_valid: &(impl Fn() -> bool + ?Sized)) -> ReadRawOutcome {
    use windows::Win32::System::DataExchange::*;
    if seq == 0 || !still_valid() || is_self_clip_seq(seq) || clip_seq() != seq {
        return ReadRawOutcome::TransientMiss;
    }
    if !open_clipboard_for_seq(seq, still_valid) {
        return ReadRawOutcome::TransientMiss;
    }
    unsafe {
        let cur_seq = GetClipboardSequenceNumber();
        let res = if !still_valid() || cur_seq != seq || is_self_clip_seq(cur_seq) {
            ReadRawOutcome::TransientMiss
        } else if clip_barred() {
            ReadRawOutcome::Barred
        } else {
            let [png_fmt, mime_fmt, dibv5_fmt, dib_fmt] = clip_image_formats();
            let mut cands = Vec::with_capacity(4);
            let mut transient_png_err = false;
            let png_fmts = [png_fmt, if mime_fmt == png_fmt { 0 } else { mime_fmt }];
            for fmt in png_fmts {
                if fmt == 0 { continue; }
                if IsClipboardFormatAvailable(fmt).is_ok() {
                    // PNG 与 image/png 常为同一份原图，限制候选总量，避免双份大图驻留。
                    let used: usize = cands.iter().map(RawImgCand::capacity).sum();
                    match read_clip_bytes_ex(fmt, png_limit.saturating_sub(used)) {
                        ReadClipBytes::Data(mut b) => {
                            if let Some(len) = png_length(&b) {
                                b.truncate(len);
                                b.shrink_to_fit();
                                if !cands.iter().any(|c| matches!(c, RawImgCand::Png(prev) if prev == &b)) {
                                    cands.push(RawImgCand::Png(b));
                                }
                            }
                        }
                        ReadClipBytes::TransientErr => transient_png_err = true,
                        ReadClipBytes::TooLarge => {}
                    }
                }
            }
            let png_cap: usize = cands.iter().map(RawImgCand::capacity).sum();
            let has_dib = IsClipboardFormatAvailable(dibv5_fmt).is_ok()
                || IsClipboardFormatAvailable(dib_fmt).is_ok()
                || IsClipboardFormatAvailable(2).is_ok();
            let has_plausible_png = cands.iter().any(|c| matches!(c, RawImgCand::Png(b) if png_looks_decodable(b)));
            let dib_res = if !has_dib {
                DibReadResult { cands: Vec::new(), attempted_fmts: 0, omitted_fmts: 0, transient_err: false }
            } else if !has_plausible_png {
                read_dib_candidates_unlocked(dibv5_fmt, dib_fmt, CLIP_IMG_RAW_DIB_CAP, 0)
            } else {
                let rem = CLIP_IMG_DIB_WITH_PNG_CAP.saturating_sub(png_cap);
                read_dib_candidates_unlocked(dibv5_fmt, dib_fmt, rem, 0)
            };
            cands.extend(dib_res.cands);
            if cands.is_empty() {
                ReadRawOutcome::TransientMiss
            } else {
                let byte_len = cands.iter().map(RawImgCand::capacity).sum();
                let mut raw = RawClipImgData::new(
                    cands,
                    dib_res.attempted_fmts,
                    dib_res.omitted_fmts != 0,
                    dib_res.transient_err || transient_png_err,
                    byte_len,
                );
                raw.png_limit = png_limit;
                ReadRawOutcome::Data(std::sync::Arc::new(raw))
            }
        };
        let _ = CloseClipboard();
        res
    }
}

fn read_dib_fallback_seq(seq: u32, skip_fmts: u8, still_valid: &impl Fn() -> bool) -> (ReadRawOutcome, u8) {
    use windows::Win32::System::DataExchange::*;
    if seq == 0 || !still_valid() || is_self_clip_seq(seq) || clip_seq() != seq {
        return (ReadRawOutcome::TransientMiss, skip_fmts);
    }
    if !open_clipboard_for_seq(seq, still_valid) {
        return (ReadRawOutcome::TransientMiss, skip_fmts);
    }
    unsafe {
        let cur_seq = GetClipboardSequenceNumber();
        let out = if !still_valid() || cur_seq != seq || is_self_clip_seq(cur_seq) {
            (ReadRawOutcome::TransientMiss, skip_fmts)
        } else if clip_barred() {
            (ReadRawOutcome::Barred, skip_fmts)
        } else {
            let [_, _, dibv5_fmt, dib_fmt] = clip_image_formats();
            let res = read_dib_candidates_unlocked(dibv5_fmt, dib_fmt, CLIP_IMG_RAW_DIB_CAP, skip_fmts);
            if res.cands.is_empty() {
                if res.transient_err || res.omitted_fmts != 0 {
                    (ReadRawOutcome::TransientMiss, res.attempted_fmts)
                } else {
                    (ReadRawOutcome::Barred, res.attempted_fmts)
                }
            } else {
                let byte_len = res.cands.iter().map(RawImgCand::capacity).sum();
                (
                    ReadRawOutcome::Data(std::sync::Arc::new(RawClipImgData::new(
                        res.cands,
                        res.attempted_fmts,
                        res.omitted_fmts != 0,
                        res.transient_err,
                        byte_len,
                    ))),
                    res.attempted_fmts,
                )
            }
        };
        let _ = CloseClipboard();
        out
    }
}

fn decode_candidates_in_order_owned(png_limit: usize, cands: Vec<RawImgCand>) -> Option<ClipImg> {
    cands.into_iter().find_map(|c| match c {
        RawImgCand::Png(b) => decode_png_owned(b),
        RawImgCand::Dib(b) => decode_dib_owned(b, png_limit),
    })
}

fn decode_raw_clip_img_with_fallback(seq: u32, raw: &RawClipImgData, still_valid: &impl Fn() -> bool) -> DecodeOutcome {
    decode_raw_clip_img_with_reader(seq, raw, still_valid, |s, v| read_raw_clip_image_seq(s, raw.png_limit, v))
}

fn decode_raw_clip_img_with_reader(
    seq: u32,
    raw: &RawClipImgData,
    still_valid: &impl Fn() -> bool,
    mut reread: impl FnMut(u32, &dyn Fn() -> bool) -> ReadRawOutcome,
) -> DecodeOutcome {
    if !still_valid() { return DecodeOutcome::TransientFail; }
    let payload = {
        let mut slot = raw.slot.lock().unwrap();
        loop {
            match std::mem::replace(&mut *slot, RawSlot::InProgress) {
                RawSlot::Raw(p) => break p,
                RawSlot::InProgress => {
                    *slot = RawSlot::InProgress;
                    if !still_valid() { return DecodeOutcome::TransientFail; }
                    slot = raw.cv.wait(slot).unwrap();
                }
                RawSlot::Decoded(Some(img)) => {
                    *slot = RawSlot::Decoded(Some(img.clone()));
                    return DecodeOutcome::Decoded(img);
                }
                RawSlot::Decoded(None) => {
                    *slot = RawSlot::Decoded(None);
                    return DecodeOutcome::DefinitiveFail;
                }
            }
        }
    };
    struct RawSlotGuard<'a> {
        raw: &'a RawClipImgData,
        done: bool,
    }
    impl Drop for RawSlotGuard<'_> {
        fn drop(&mut self) {
            if !self.done {
                let mut slot = self.raw.slot.lock().unwrap();
                if matches!(*slot, RawSlot::InProgress) {
                    *slot = RawSlot::Raw(RawPayload {
                        cands: Vec::new(),
                        attempted_dib_fmts: DIB_FMT_V5 | DIB_FMT_STD,
                        has_omitted_dib: false,
                        transient_read_err: true,
                    });
                }
                self.raw.cv.notify_all();
            }
        }
    }
    let mut guard = RawSlotGuard { raw, done: false };
    let out = unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED);
        let exhausted_transient = payload.cands.is_empty() && !payload.has_omitted_dib && payload.transient_read_err;
        let res = if exhausted_transient {
            // 并发消费方拿到已被前任因瞬时错误耗尽的共享 Arc：若剪贴板序号仍未变，执行一次有界全新读取恢复
            if !still_valid() || clip_seq() != seq {
                DecodeOutcome::TransientFail
            } else {
                match reread(seq, still_valid) {
                    ReadRawOutcome::TransientMiss => DecodeOutcome::TransientFail,
                    ReadRawOutcome::Barred => DecodeOutcome::DefinitiveFail,
                    ReadRawOutcome::Data(fresh) => {
                        let fp = match std::mem::replace(&mut *fresh.slot.lock().unwrap(), RawSlot::Decoded(None)) {
                            RawSlot::Raw(p) => p,
                            _ => RawPayload { cands: Vec::new(), attempted_dib_fmts: 0, has_omitted_dib: false, transient_read_err: true },
                        };
                        if let Some(img) = decode_candidates_in_order_owned(raw.png_limit, fp.cands) {
                            DecodeOutcome::Decoded(img)
                        } else if fp.transient_read_err || fp.has_omitted_dib {
                            DecodeOutcome::TransientFail
                        } else {
                            DecodeOutcome::DefinitiveFail
                        }
                    }
                }
            }
        } else if let Some(img) = decode_candidates_in_order_owned(raw.png_limit, payload.cands) {
            DecodeOutcome::Decoded(img)
        } else if payload.has_omitted_dib {
            let mut tried = payload.attempted_dib_fmts;
            let mut final_out = DecodeOutcome::DefinitiveFail;
            for _ in 0..2 {
                if !still_valid() {
                    final_out = DecodeOutcome::TransientFail;
                    break;
                }
                if clip_seq() != seq {
                    final_out = if payload.transient_read_err { DecodeOutcome::TransientFail } else { DecodeOutcome::DefinitiveFail };
                    break;
                }
                let (fb, next_tried) = read_dib_fallback_seq(seq, tried, still_valid);
                tried = next_tried;
                match fb {
                    ReadRawOutcome::TransientMiss => {
                        final_out = DecodeOutcome::TransientFail;
                        break;
                    }
                    ReadRawOutcome::Barred => {
                        final_out = if payload.transient_read_err { DecodeOutcome::TransientFail } else { DecodeOutcome::DefinitiveFail };
                        break;
                    }
                    ReadRawOutcome::Data(dib_raw) => {
                        let cands = match std::mem::replace(&mut *dib_raw.slot.lock().unwrap(), RawSlot::Decoded(None)) {
                            RawSlot::Raw(p) => p,
                            _ => continue,
                        };
                        if let Some(img) = decode_candidates_in_order_owned(raw.png_limit, cands.cands) {
                            final_out = DecodeOutcome::Decoded(img);
                            break;
                        }
                        if !cands.has_omitted_dib {
                            final_out = if cands.transient_read_err || payload.transient_read_err {
                                DecodeOutcome::TransientFail
                            } else {
                                DecodeOutcome::DefinitiveFail
                            };
                            break;
                        }
                    }
                }
            }
            final_out
        } else if payload.transient_read_err {
            DecodeOutcome::TransientFail
        } else {
            DecodeOutcome::DefinitiveFail
        };
        if com.is_ok() { CoUninitialize(); }
        res
    };
    {
        let mut slot = raw.slot.lock().unwrap();
        *slot = match &out {
            DecodeOutcome::Decoded(img) => RawSlot::Decoded(Some(img.clone())),
            DecodeOutcome::DefinitiveFail => RawSlot::Decoded(None),
            DecodeOutcome::TransientFail => RawSlot::Raw(RawPayload {
                cands: Vec::new(),
                attempted_dib_fmts: payload.attempted_dib_fmts,
                has_omitted_dib: payload.has_omitted_dib,
                transient_read_err: true,
            }),
        };
        guard.done = true;
        raw.cv.notify_all();
    }
    out
}

/// 按剪贴板序号共享读取并解码剪贴板图片（供 5 秒截图预览使用），每次唤醒与写入前后均校验调用方有效性
pub fn shared_clip_image_for_seq_if(seq: u32, still_valid: impl Fn() -> bool) -> Option<ClipImg> {
    if seq == 0 || is_self_clip_seq(seq) || !still_valid() { return None; }
    shared_decode_for_seq_with(
        seq,
        None,
        &still_valid,
        || read_raw_clip_image_seq(seq, OFFER_PNG_LIMIT, &still_valid),
        |raw| decode_raw_clip_img_with_fallback(seq, raw, &still_valid),
    )
}

/// 历史后台解码任务专用入口：优先解码入队时已抓取的原始字节，同时校验历史代次与图片开关代次
fn shared_clip_image_for_hist_job(
    seq: u32,
    preloaded: Option<std::sync::Arc<RawClipImgData>>,
    hist_gen: u64,
    img_gen: u64,
) -> Option<ClipImg> {
    if seq == 0 || is_self_clip_seq(seq) { return None; }
    let valid = || current_clip_hist_gen() == hist_gen && current_clip_img_gen() == img_gen;
    shared_decode_for_seq_with(
        seq,
        preloaded,
        valid,
        || read_raw_clip_image_seq(seq, HISTORY_PNG_LIMIT, &valid),
        |raw| decode_raw_clip_img_with_fallback(seq, raw, &valid),
    ).filter(ClipImg::fits_history)
}

struct ClipReadReq {
    seq: u32,
    order: u64,
    hist_gen: u64,
    img_gen: u64,
    want_hist: bool,
    want_img: bool,
    want_link: bool,
    png_limit: usize,
    ui: isize,
}

struct ImgDecodeJob {
    seq: u32,
    order: u64,
    hist_gen: u64,
    img_gen: u64,
    ui: isize,
    raw: Option<std::sync::Arc<RawClipImgData>>,
}

impl ImgDecodeJob {
    fn byte_len(&self) -> usize {
        self.raw.as_ref().map_or(0, |r| r.byte_len)
    }
}

type ImgDecodeQueuePair = std::sync::Arc<(std::sync::Mutex<std::collections::VecDeque<ImgDecodeJob>>, std::sync::Condvar)>;
static IMG_DECODE_QUEUE: std::sync::OnceLock<ImgDecodeQueuePair> = std::sync::OnceLock::new();

fn push_img_decode_job_to(q: &mut std::collections::VecDeque<ImgDecodeJob>, job: ImgDecodeJob) -> bool {
    let incoming = job.byte_len();
    // 单任务超过硬上限时直接丢弃，避免空队列绕过字节预算接纳异常超大候选
    if incoming > CLIP_IMG_SINGLE_JOB_CAP { return false; }
    let mut total: usize = q.iter().map(ImgDecodeJob::byte_len).sum();
    // 有界队列最多保留 2 个待解码任务且总原始字节不超过 48 MiB；空队列允许单张合法 4K DIB 入队
    while !q.is_empty() && (q.len() >= 2 || total.saturating_add(incoming) > CLIP_IMG_QUEUE_BYTES_CAP) {
        if let Some(old) = q.pop_front() {
            total = total.saturating_sub(old.byte_len());
        }
    }
    q.push_back(job);
    true
}

fn push_img_decode_job(job: ImgDecodeJob) {
    let (lock, cv) = &**img_decode_queue();
    let mut q = lock.lock().unwrap();
    if push_img_decode_job_to(&mut q, job) {
        cv.notify_one();
    }
}

fn clip_image_formats() -> [u32; 4] {
    static FMTS: std::sync::OnceLock<[u32; 4]> = std::sync::OnceLock::new();
    *FMTS.get_or_init(|| unsafe {
        use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
        [
            RegisterClipboardFormatW(w!("PNG")),
            RegisterClipboardFormatW(w!("image/png")),
            17, // CF_DIBV5
            8,  // CF_DIB
        ]
    })
}

fn has_clip_image_format() -> bool {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    let avail = |f: u32| f != 0 && unsafe { IsClipboardFormatAvailable(f) }.is_ok();
    clip_image_formats().into_iter().any(avail) || avail(2)
}

/// 非阻塞检查剪贴板是否包含文本或图片格式（不打开剪贴板、不触发源应用延迟呈现）
pub fn has_any_clip_format(want_image: bool) -> bool {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    if unsafe { IsClipboardFormatAvailable(13) }.is_ok() { return true; }
    want_image && has_clip_image_format()
}

/// 取出后台读取/解码完成的全部剪贴板条目
pub fn drain_ready_clips() -> Vec<ReadyClip> {
    READY_CLIPS.lock().unwrap().drain(..).collect()
}

fn img_decode_queue() -> &'static ImgDecodeQueuePair {
    IMG_DECODE_QUEUE.get_or_init(|| {
        let pair = std::sync::Arc::new((
            std::sync::Mutex::new(std::collections::VecDeque::<ImgDecodeJob>::new()),
            std::sync::Condvar::new(),
        ));
        let bg = std::sync::Arc::clone(&pair);
        let _ = std::thread::Builder::new().name("clip-decode".into()).stack_size(256 * 1024).spawn(move || {
            loop {
                let job = {
                    let (lock, cv) = &*bg;
                    let mut q = lock.lock().unwrap();
                    while q.is_empty() {
                        q = cv.wait(q).unwrap();
                    }
                    q.pop_front().unwrap()
                };
                if job.hist_gen != current_clip_hist_gen() || job.img_gen != current_clip_img_gen() { continue; }
                let Some(img) = shared_clip_image_for_hist_job(job.seq, job.raw, job.hist_gen, job.img_gen) else { continue };
                if job.hist_gen == current_clip_hist_gen() && job.img_gen == current_clip_img_gen() {
                    READY_CLIPS.lock().unwrap().push_back(ReadyClip {
                        order: job.order,
                        hist_gen: job.hist_gen,
                        img_gen: job.img_gen,
                        want_hist: true,
                        want_img: true,
                        want_link: false,
                        payload: ReadyClipPayload::Image(img),
                    });
                    if job.ui != 0 {
                        unsafe { let _ = PostMessageW(Some(hw(job.ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_IMG), LPARAM(0)); }
                    }
                }
            }
        });
        pair
    })
}

fn clip_reader_tx() -> &'static std::sync::mpsc::Sender<ClipReadReq> {
    static TX: std::sync::OnceLock<std::sync::mpsc::Sender<ClipReadReq>> = std::sync::OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<ClipReadReq>();
        let _ = std::thread::Builder::new().name("clip-read".into()).stack_size(256 * 1024).spawn(move || {
            use windows::Win32::System::{DataExchange::*, Memory::*};
            while let Ok(req) = rx.recv() {
                if is_self_clip_seq(req.seq) || clip_seq() != req.seq { continue; }
                let text_valid = || req.want_link || req.hist_gen == current_clip_hist_gen();
                if !text_valid() { continue; }
                let mut barred = false;
                let text = if unsafe { IsClipboardFormatAvailable(13) }.is_ok() {
                    unsafe {
                        let mut n = 0;
                        let mut opened = false;
                        while n < 8 && text_valid() {
                            if OpenClipboard(None).is_ok() { opened = true; break; }
                            if clip_seq() != req.seq { break; }
                            n += 1;
                            std::thread::sleep(std::time::Duration::from_millis(10));
                        }
                        if !opened { continue; }
                        let cur_seq = GetClipboardSequenceNumber();
                        let res = if !text_valid() || cur_seq != req.seq || is_self_clip_seq(cur_seq) {
                            None
                        } else if clip_barred() {
                            barred = true;
                            None
                        } else {
                            GetClipboardData(13).ok().and_then(|h| {
                                let g = HGLOBAL(h.0);
                                let p = GlobalLock(g) as *const u16;
                                if p.is_null() { return None; }
                                let v = std::slice::from_raw_parts(p, GlobalSize(g) / 2);
                                let len = v.iter().position(|c| *c == 0).unwrap_or(v.len());
                                let s = (len <= 65536).then(|| String::from_utf16_lossy(&v[..len]));
                                let _ = GlobalUnlock(g);
                                s
                            }).filter(|s| !s.trim().is_empty())
                        };
                        let _ = CloseClipboard();
                        res
                    }
                } else {
                    None
                };
                if barred {
                    mark_clip_seq_barred(req.seq);
                    continue;
                }
                if let Some(s) = text {
                    if !text_valid() { continue; }
                    READY_CLIPS.lock().unwrap().push_back(ReadyClip {
                        order: req.order,
                        hist_gen: req.hist_gen,
                        img_gen: req.img_gen,
                        want_hist: req.want_hist,
                        want_img: false,
                        want_link: req.want_link,
                        payload: ReadyClipPayload::Text(s),
                    });
                    if req.ui != 0 {
                        unsafe { let _ = PostMessageW(Some(hw(req.ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_IMG), LPARAM(0)); }
                    }
                } else if req.want_img
                    && req.hist_gen == current_clip_hist_gen()
                    && req.img_gen == current_clip_img_gen()
                    && has_clip_image_format()
                {
                    let valid = || req.hist_gen == current_clip_hist_gen() && req.img_gen == current_clip_img_gen();
                    match acquire_raw_for_seq_with(req.seq, &valid, || read_raw_clip_image_seq(req.seq, req.png_limit, &valid)) {
                        AcquireRaw::AlreadyDecoded(img) => {
                            if valid() && img.fits_history() {
                                READY_CLIPS.lock().unwrap().push_back(ReadyClip {
                                    order: req.order,
                                    hist_gen: req.hist_gen,
                                    img_gen: req.img_gen,
                                    want_hist: true,
                                    want_img: true,
                                    want_link: false,
                                    payload: ReadyClipPayload::Image(img),
                                });
                                if req.ui != 0 {
                                    unsafe { let _ = PostMessageW(Some(hw(req.ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_IMG), LPARAM(0)); }
                                }
                            }
                        }
                        AcquireRaw::Raw(raw) => {
                            if valid() {
                                push_img_decode_job(ImgDecodeJob {
                                    seq: req.seq,
                                    order: req.order,
                                    hist_gen: req.hist_gen,
                                    img_gen: req.img_gen,
                                    ui: req.ui,
                                    raw: Some(raw),
                                });
                            }
                        }
                        AcquireRaw::DefinitiveMiss | AcquireRaw::CancelledOrTransient => {}
                    }
                }
            }
        });
        tx
    })
}

/// 将剪贴板文本/图片读取提交给后台线程，UI 线程绝不调用 OpenClipboard/GetClipboardData
#[allow(clippy::too_many_arguments)]
pub fn enqueue_clip_capture(
    seq: u32,
    order: u64,
    hist_gen: u64,
    img_gen: u64,
    want_hist: bool,
    want_img: bool,
    want_link: bool,
    offer: bool,
    ctl: HWND,
) {
    let _ = clip_reader_tx().send(ClipReadReq {
        seq,
        order,
        hist_gen,
        img_gen,
        want_hist,
        want_img,
        want_link,
        png_limit: if offer { OFFER_PNG_LIMIT } else { HISTORY_PNG_LIMIT },
        ui: ctl.0 as isize,
    });
}

#[derive(Clone, Copy)]
pub struct PasteTarget {
    hwnd: isize,
    pid: u32,
}

impl PasteTarget {
    pub fn new(hwnd: isize, pid: u32) -> Option<Self> {
        (hwnd != 0 && pid != 0 && pid != std::process::id()).then_some(Self { hwnd, pid })
    }
    fn matches(self, hwnd: isize, pid: u32) -> bool {
        self.hwnd == hwnd && self.pid == pid
    }
}

fn paste_is_current(expected_seq: u32, seq: u32, generation: u64, current: u64) -> bool {
    expected_seq != 0 && expected_seq == seq && generation == current
}

unsafe fn wait_and_paste(target: PasteTarget, expected_seq: u32, my_gen: u64, ui: isize, valid: impl Fn() -> bool) {
    let current = || valid() && paste_is_current(expected_seq, clip_seq(), my_gen,
        PASTE_REQ_GEN.load(std::sync::atomic::Ordering::SeqCst));
    let notify_copied = || {
        if ui != 0 { let _ = PostMessageW(Some(hw(ui)), crate::WM_NOTE, WPARAM(crate::NOTE_CLIP_COPIED), LPARAM(0)); }
    };
    std::thread::sleep(std::time::Duration::from_millis(30));
    let conflict_mods = [
        VK_LWIN, VK_RWIN, VK_LCONTROL, VK_RCONTROL,
        VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT,
    ];
    // 等待 Win / Ctrl / Alt / Shift 全部松开，避免拼出 Win+Ctrl+V 或 Ctrl+Shift+V
    let mut waited = 0u32;
    while conflict_mods.into_iter().any(|k| GetAsyncKeyState(k.0 as i32) < 0) {
        if !current() { return; }
        if waited >= 450 {
            notify_copied();
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
        waited += 15;
    }
    if !current() { return; }
    let fg = GetForegroundWindow();
    if fg.0.is_null()
        || !IsWindow(Some(fg)).as_bool()
        || !IsWindowVisible(fg).as_bool()
        || IsIconic(fg).as_bool()
    {
        notify_copied();
        return;
    }
    let fg_pid = crate::taskbar::pid_of(fg);
    if !target.matches(fg.0 as isize, fg_pid) {
        notify_copied();
        return;
    }
    if matches!(class_of(fg).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
        notify_copied();
        return;
    }
    let mark = crate::winkey::MARK;
    let mk = |k: VIRTUAL_KEY, up: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: k, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, dwExtraInfo: mark, ..Default::default() } },
    };
    let v = [mk(VK_LCONTROL, false), mk(VK_V, false), mk(VK_V, true), mk(VK_LCONTROL, true)];
    if !current() || GetForegroundWindow() != fg { return; }
    let sent = SendInput(&v, size_of::<INPUT>() as i32);
    if sent != v.len() as u32 {
        // 例如目标窗口为管理员权限被 UIPI 拒绝时，提示「已复制」方便用户手动粘贴
        notify_copied();
    }
}

/// 等全部冲突修饰键松开、剪贴板版本未变化且前台仍是原目标窗口时，发送带记号的 Ctrl+V 自动粘贴
pub fn send_paste_to(target: PasteTarget, expected_seq: u32, ctl: HWND) {
    let my_gen = PASTE_REQ_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let ui = ctl.0 as isize;
    let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || unsafe {
        wait_and_paste(target, expected_seq, my_gen, ui, || true);
    });
}

/// 剪贴板里的文字（第一行）
pub fn clip_text() -> String { clip_all().lines().next().unwrap_or("").trim().to_string() }
pub fn clip_all() -> String {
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
        t
    }
}

/// 展开 %APPDATA% 这类环境变量
pub(crate) fn env_path(s: &str) -> String {
    if !s.contains('%') || s.contains("://") { return s.into(); }
    let mut b = [0u16; 2048];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(&HSTRING::from(s), Some(&mut b)) } as usize;
    if n == 0 || n > b.len() { s.into() } else { String::from_utf16_lossy(&b[..n - 1]) }
}

/// 不一定装了 Windows Terminal，启动别名也可能被关掉，没有就用 PowerShell
pub fn terminal() -> &'static str {
    // 应用别名是一种特殊链接，exists() 会说它不存在
    let has = || std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("wt.exe").symlink_metadata().is_ok()));
    if has() { "wt.exe" } else { "powershell.exe" }
}

// 必须从桌面取 Application。直接创建 Shell.Application 可能仍在本进程里执行，
// 任务管理器就会把新应用及其子进程的内存一起计入 DeskGlaze。
fn explorer_dispatch() -> windows::core::Result<IShellDispatch2> {
    unsafe {
        let background: IDispatch = crate::desk::shell_view()?.GetItemObject(SVGIO_BACKGROUND)?;
        background.cast::<IShellFolderViewDual>()?.Application()?.cast()
    }
}

/// 在已初始化 COM 的工作线程调用。通知链接只传 open，不解析启动项前缀或环境变量。
pub(crate) fn shell_execute(file: &str, args: &str, dir: &str, verb: &str) -> windows::core::Result<()> {
    use windows::core::BSTR;
    use windows::Win32::System::Variant::VARIANT;
    if verb != "runas" {
        if let Ok(shell) = explorer_dispatch() {
            let opt = |s: &str| if s.is_empty() { VARIANT::default() } else { VARIANT::from(s) };
            // 一旦交给 Explorer 就不再重试，避免重复打开或在用户取消后再次弹框。
            return unsafe { shell.ShellExecute(&BSTR::from(file), &opt(args), &opt(dir), &opt(verb), &VARIANT::from(SW_SHOWNORMAL.0)) };
        }
    }
    // 提权或 Explorer 尚未就绪（如登录时）沿用原来的 ShellExecuteExW。
    let (f, p, d, v) = (HSTRING::from(file), HSTRING::from(args), HSTRING::from(dir), HSTRING::from(verb));
    let opt = |s: &HSTRING| if s.is_empty() { PCWSTR::null() } else { PCWSTR(s.as_ptr()) };
    let mut i = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOASYNC, lpFile: PCWSTR(f.as_ptr()),
        lpVerb: opt(&v), lpParameters: opt(&p), lpDirectory: opt(&d), nShow: SW_SHOWNORMAL.0, ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut i) }
}

fn launch_dir(target: &str, args: &str) -> String {
    // Java / Python 程序常按当前文件夹找资源，用 jar 或脚本所在的，和双击打开时一样
    if !target.contains(":\\") { return String::new(); }
    let script = host(target).and_then(|h| {
        let mut parts = split_args(args);
        match program_entry(h, &parts) {
            Some(e) if e.absolute_file => Some(e.id.to_owned()),
            _ => parts.pop().filter(|f| f.contains(":\\")),
        }
    });
    std::path::Path::new(script.as_deref().unwrap_or(target)).parent().and_then(|d| d.to_str()).unwrap_or_default().into()
}

/// 只有显式设置过的桌面应用才解析快捷方式。保留原有参数，避免写回或修改用户的 .lnk。
fn pin_command(target: &str, extra: &str, cwd: &str) -> Option<(String, String, String, bool)> {
    let mut dir = env_path(cwd);
    let mut admin = false;
    let (exe, mut args) = if target.to_ascii_lowercase().ends_with(".lnk") {
        let link = read_link(target)?;
        unsafe {
            if dir.is_empty() {
                let mut buf = vec![0u16; 32768];
                if link.shell.GetWorkingDirectory(&mut buf).is_ok() {
                    dir = env_path(&String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0)?]));
                }
            }
            let flags = link.shell.cast::<IShellLinkDataList>().ok()?.GetFlags().ok()?;
            admin = flags & SLDF_RUNAS_USER.0 as u32 != 0;
        }
        (link.exe, link.args)
    } else if let Some(id) = target.strip_prefix("shell:AppsFolder\\") {
        if id.contains('!') { return None; }
        let it: IShellItem2 = unsafe { SHCreateItemFromParsingName(&HSTRING::from(target), None).ok()? };
        (shell_string(&it, &PKEY_Link_TargetParsingPath)?, shell_string(&it, &PKEY_Link_Arguments).unwrap_or_default())
    } else {
        (target.into(), String::new())
    };
    if !exe.to_ascii_lowercase().ends_with(".exe") { return None; }
    if !args.is_empty() && !extra.is_empty() { args.push(' '); }
    args.push_str(extra);
    Some((env_path(&exe), args, dir, admin))
}

pub fn launch(target: &str, args: &str) { launch_with(target, args, None, None); }

pub fn launch_pin(target: &str, args: &str, cwd: &str) {
    launch_with(target, args, (!args.is_empty() || !cwd.is_empty()).then_some(cwd), None);
}

pub(crate) fn is_local_exe_file(path: &str) -> bool {
    crate::config::local_exe_path(path) && std::path::Path::new(path).is_file()
}

/// 只在不能切窗或唤醒托盘时检查文件，断开的映射盘也不能阻塞界面或通知监听。
pub(crate) fn launch_tray_exe(path: &str, id: u32) { launch_with(path, "", None, Some(id)); }

fn launch_with(target: &str, args: &str, cwd: Option<&str>, tray_note: Option<u32>) {
    // Dock/面板多为 WS_EX_NOACTIVATE，趁刚收到点击输入先放行前台权限，避免冷启动的应用被压在后面
    unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }
    // 通知路径已经展开，只当文件名用，不解释为 runas: 等启动指令。
    let (t, admin) = if tray_note.is_some() { (target.to_owned(), false) }
        else if let Some(t) = target.strip_prefix("runas:") { (env_path(t), true) }
        else { (env_path(target), false) };
    let (a, cwd) = (args.to_string(), cwd.map(str::to_owned));
    // 独立线程：某些 Shell 扩展会卡很久
    let _ = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || unsafe {
        if tray_note.is_some() && !is_local_exe_file(&t) { return; }
        let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (t, a, dir, elevated) = cwd.as_deref().and_then(|d| pin_command(&t, &a, d))
            .unwrap_or((t, a, String::new(), false));
        let verb = if admin || elevated { "runas" } else { "" };
        let dir = if dir.is_empty() { launch_dir(&t, &a) } else { dir };
        match shell_execute(&t, &a, &dir, verb) {
            Ok(()) => if let Some(id) = tray_note { crate::notify::send(crate::notify::Cmd::Remove(id)); },
            Err(e) => crate::config::log(&format!("启动失败 {t}: {e}")),
        }
        if com.is_ok() { CoUninitialize(); }
    });
}

/// 托盘图标属于 exe，要打开它的界面时该启动哪个。apps 是开始菜单里各应用的程序路径：
/// 有它自己就是它；没有时，同一个文件夹里正好只有一个应用，那就是它的主程序；拿不准的仍用它自己
fn tray_main<'a>(exe: &'a str, apps: &'a [String]) -> &'a str {
    if apps.iter().any(|a| a.eq_ignore_ascii_case(exe)) { return exe; }
    let dir = |p: &str| p.rsplit_once('\\').map(|x| x.0.to_lowercase()).unwrap_or_default();
    let d = dir(exe);
    let win = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into()).to_lowercase();
    // 系统文件夹里的程序彼此无关
    if d.is_empty() || d == win || d.starts_with(&format!("{win}\\")) { return exe; }
    let mut same = apps.iter().filter(|a| a.to_lowercase().ends_with(".exe") && dir(a) == d);
    match same.next() { Some(a) if same.all(|b| b.eq_ignore_ascii_case(a)) => a, _ => exe }
}
/// 打开托盘图标对应的应用。应用列表平时不在内存里，现查；要问 Shell，放在工作线程
pub fn open_tray_app(exe: String) {
    // 和 launch 一样，趁刚收到点击先放行前台权限
    unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }
    let _ = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        // 带参数的入口（如「火绒日志」）没有 exe，不算主程序
        let apps: Vec<String> = all_apps().iter().filter(|a| a.tier == 0 && !a.exe.is_empty()).filter_map(|a| reveal_path(&a.target)).collect();
        launch(tray_main(&exe, &apps), "");
        unsafe { CoUninitialize(); }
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

/// 系统功能对应的入口和快捷键。入口留空表示没有
fn entry(cmd: &str) -> Option<(&'static str, &'static [VIRTUAL_KEY])> {
    Some(match cmd {
        ":desktop" => ("", &[VK_LWIN, VK_D]),
        ":shot" => ("ms-screenclip:", &[VK_LWIN, VK_SHIFT, VK_S]),
        // Windows 10 的截图工具不能录屏，用游戏栏
        ":record" if crate::sys::win10() => ("", &[VK_LWIN, VK_G]),
        // 新写法 ms-screenclip://capture/video 只认打包应用，我们用只会打开主窗口
        ":record" => ("ms-screenclip:?type=recording", &[VK_LWIN, VK_SHIFT, VK_R]),
        ":cast" => ("ms-settings-connectabledevices:devicediscovery", &[VK_LWIN, VK_K]),
        _ => return None,
    })
}
/// 系统里登记过这种链接。没登记的直接打开会弹出「选择应用」
fn has_scheme(uri: &str) -> bool {
    use windows::Win32::System::Registry::*;
    let Some((s, _)) = uri.split_once(':') else { return false };
    let mut k = HKEY::default();
    unsafe {
        let ok = RegOpenKeyExW(HKEY_CLASSES_ROOT, &HSTRING::from(s), None, KEY_READ, &mut k).is_ok();
        if ok { let _ = RegCloseKey(k); }
        ok
    }
}
/// 显示桌面、截图、录屏、投屏：直接找系统打开，不行才模拟快捷键。
/// 快捷键可能被系统策略关掉、被别的软件占用，前台是管理员窗口时也发不过去
pub fn system(cmd: &str) {
    let Some((uri, ks)) = entry(cmd) else { return };
    let desktop = cmd == ":desktop";
    unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }
    std::thread::spawn(move || unsafe {
        // 等面板收起、焦点回到原应用
        std::thread::sleep(std::time::Duration::from_millis(90));
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = if desktop {
            CoCreateInstance::<_, IShellDispatch4>(&Shell, None, CLSCTX_ALL).and_then(|s| s.ToggleDesktop())
        } else if has_scheme(uri) {
            let f = HSTRING::from(uri);
            let mut i = SHELLEXECUTEINFOW { cbSize: size_of::<SHELLEXECUTEINFOW>() as u32, fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI, lpFile: PCWSTR(f.as_ptr()), nShow: SW_SHOWNORMAL.0, ..Default::default() };
            ShellExecuteExW(&mut i)
        } else { Err(E_NOTIMPL.into()) };
        CoUninitialize();
        if let Err(e) = r {
            if desktop || !uri.is_empty() { crate::config::log(&format!("系统入口打不开，改用快捷键 {uri}: {e}")); }
            keys(ks);
        }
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
    let mut v: Vec<_> = app_list().into_iter().map(|x| x.0).collect();
    v.sort_by_key(|a| a.name.to_lowercase());
    v.dedup_by(|a, b| a.target == b.target);
    v
}
/// (应用, 指向的程序, 参数)
pub fn app_list() -> Vec<(crate::launcher::Item, String, String)> {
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
    v
}
/// 快捷方式的信息；文件不在时为 None
pub fn link_info(f: &str) -> Option<crate::startpins::Link> {
    if !std::path::Path::new(f).is_file() { return None; }
    unsafe {
        let it: IShellItem2 = SHCreateItemFromParsingName(&HSTRING::from(f), None).ok()?;
        let own = |p: PWSTR| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); s };
        let prop = |k: &PROPERTYKEY| it.GetString(k).map(own).unwrap_or_default();
        Some((it.GetDisplayName(SIGDN_NORMALDISPLAY).map(own).ok()?, prop(&PKEY_AppUserModel_ID), prop(&PKEY_Link_TargetParsingPath), prop(&PKEY_Link_Arguments)))
    }
}

const SHOT_W: u32 = 448;
const SHOT_H: u32 = 260;
const SHOT_MAGIC: &[u8; 4] = b"DGS1";

fn fit_shot(w: u32, h: u32) -> (u32, u32) {
    let k = (SHOT_W as f32 / w as f32).min(SHOT_H as f32 / h as f32).min(1.0);
    (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1))
}
fn near_black(px: &[u8]) -> bool {
    let n = px.len() / 4;
    n == 0 || px.chunks_exact(4).filter(|p| p[0] < 8 && p[1] < 8 && p[2] < 8).count() * 100 / n > 95
}
/// 按纹理行步长读取动画画面，用区域均值缩小。
fn scale_shot_pitch(src: &[u8], row_pitch: usize, (cx, cy, cw, ch): (u32, u32, u32, u32), dw: u32, dh: u32, force_opaque: bool) -> Vec<u8> {
    let mut o = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh {
        let y0 = cy + (dy as u64 * ch as u64 / dh as u64) as u32;
        let y1 = (cy + ((dy + 1) as u64 * ch as u64 / dh as u64) as u32).max(y0 + 1).min(cy + ch);
        for dx in 0..dw {
            let x0 = cx + (dx as u64 * cw as u64 / dw as u64) as u32;
            let x1 = (cx + ((dx + 1) as u64 * cw as u64 / dw as u64) as u32).max(x0 + 1).min(cx + cw);
            let (mut b, mut g, mut r, mut a, mut n) = (0u32, 0u32, 0u32, 0u32, 0u32);
            for sy in y0..y1 {
                let row = sy as usize * row_pitch;
                for sx in x0..x1 {
                    let s = row + sx as usize * 4;
                    let pa = if force_opaque { 255 } else { src[s + 3] };
                    let (mut pb, mut pg, mut pr) = (src[s], src[s + 1], src[s + 2]);
                    if !force_opaque && pa < 255 && (pb > pa || pg > pa || pr > pa) {
                        let a16 = pa as u16;
                        pb = ((pb as u16 * a16 + 127) / 255) as u8;
                        pg = ((pg as u16 * a16 + 127) / 255) as u8;
                        pr = ((pr as u16 * a16 + 127) / 255) as u8;
                    }
                    b += pb as u32;
                    g += pg as u32;
                    r += pr as u32;
                    a += pa as u32;
                    n += 1;
                }
            }
            let half = n / 2;
            let d = ((dy * dw + dx) * 4) as usize;
            o[d] = ((b + half) / n) as u8;
            o[d + 1] = ((g + half) / n) as u8;
            o[d + 2] = ((r + half) / n) as u8;
            o[d + 3] = ((a + half) / n) as u8;
        }
    }
    o
}

/// 关闭窗口预览时，动画帧不入库、不落盘。
static SHOTS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 全屏或录屏只暂停采集，现有预览仍可查看和保存。
static SHOTS_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// 仅限制常驻的备用帧像素，临时读回纹理和面板的 Direct2D 位图单独管理。
const SHOT_BYTES: usize = 8 << 20;
pub(crate) type Shot = (u32, u32, std::sync::Arc<Vec<u8>>);
#[derive(Default)]
struct ShotCache {
    frames: HashMap<isize, (Shot, u64)>,
    bytes: usize,
    clock: u64,
}

impl ShotCache {
    fn read(&mut self, h: isize) -> Option<Shot> {
        let (shot, last) = self.frames.get_mut(&h)?;
        self.clock += 1;
        *last = self.clock;
        Some(shot.clone())
    }

    fn insert(&mut self, h: isize, shot: Shot, limit: usize, iconic: impl Fn(isize) -> bool) -> bool {
        self.clock += 1;
        self.bytes += shot.2.capacity();
        if let Some((old, _)) = self.frames.insert(h, (shot, self.clock)) {
            self.bytes -= old.2.capacity();
        }
        if self.bytes <= limit { return true; }
        // 只在超出预算时检查窗口现状。可见窗口可以直接使用 DWM，同一类按最近使用时间淘汰。
        let mut order: Vec<_> = self.frames.iter().map(|(&id, (_, last))| (iconic(id), *last, id)).collect();
        order.sort_unstable();
        for (_, _, id) in order {
            if self.bytes <= limit { break; }
            if let Some((old, _)) = self.frames.remove(&id) { self.bytes -= old.2.capacity(); }
        }
        self.frames.contains_key(&h)
    }

    fn store(&mut self, h: isize, shot: Shot) -> bool {
        self.insert(h, shot, SHOT_BYTES, |id| unsafe { IsIconic(hw(id)) }.as_bool())
    }

    fn retain(&mut self, live: impl Fn(isize) -> bool) {
        self.frames.retain(|h, (shot, _)| {
            if live(*h) { return true; }
            self.bytes -= shot.2.capacity();
            false
        });
    }
}

static SHOTS: std::sync::LazyLock<std::sync::Mutex<ShotCache>> = std::sync::LazyLock::new(Default::default);

/// 「窗口预览」开关变过几次。抓一帧期间开关动过，抓到的就不要了
static SHOTS_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn shots_gen() -> u32 { SHOTS_GEN.load(std::sync::atomic::Ordering::SeqCst) }
/// 存一帧；开关关着、或从开始抓到现在动过，就不存
fn put_shot(h: isize, gen: u32, s: (u32, u32, Vec<u8>)) -> bool {
    let mut g = SHOTS.lock().unwrap();
    if !can_capture() || gen != shots_gen() { return false; }
    g.store(h, (s.0, s.1, s.2.into()))
}

pub fn shots_enabled() -> bool { SHOTS_ON.load(std::sync::atomic::Ordering::SeqCst) }
pub fn can_capture() -> bool { shots_enabled() && !SHOTS_PAUSED.load(std::sync::atomic::Ordering::SeqCst) }

/// 暂停时撤掉排队的任务，已经在等目标窗口重画的旧请求即使在恢复后返回也不能覆盖缓存。
pub fn pause_shots(paused: bool) {
    use std::sync::atomic::Ordering::SeqCst;
    if SHOTS_PAUSED.swap(paused, SeqCst) == paused || !paused { return; }
    SHOTS_GEN.fetch_add(1, SeqCst);
}

fn remove_shots_file(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("tmp"));
}

/// 同步「窗口预览」开关；关闭时在持锁状态清空内存缓存并删除已有磁盘缓存文件，杜绝在途后台线程回写
pub fn set_shots_enabled(on: bool) {
    {
        let mut g = SHOTS.lock().unwrap();
        if SHOTS_ON.swap(on, std::sync::atomic::Ordering::SeqCst) != on { SHOTS_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }
        if !on { *g = ShotCache::default(); }
    }
    if !on && !cfg!(feature = "shot") { remove_shots_file(&shot_cache_path()); }
}

#[cfg(test)]
pub fn clear_shots() { *SHOTS.lock().unwrap() = ShotCache::default(); }

/// 哪个窗口：窗口句柄会被系统重复使用，进程号和启动时间也相同才是同一个
type Who = (u32, u64);
fn who_of(h: isize) -> Who {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hw(h), Some(&mut pid)); }
    (pid, if pid != 0 { start_of(pid) } else { 0 })
}

/// 直接接收 WGC 捕获到的 GPU 纹理字节（按 row_pitch 裁掉透明外边并均值缩小后入库）
pub fn store_bgra_pitch(h: isize, src: &[u8], row_pitch: usize, sw: u32, sh: u32) -> bool {
    let gen = shots_gen();
    if !can_capture() { return false; }
    if h == 0 || sw < 16 || sh < 16 || row_pitch < (sw * 4) as usize || src.len() < (sh as usize - 1) * row_pitch + (sw * 4) as usize { return false; }
    let (mut opaque, mut min_x, mut max_x, mut min_y, mut max_y) = (0usize, sw, 0u32, sh, 0u32);
    for y in 0..sh {
        let row = y as usize * row_pitch;
        for x in 0..sw {
            let a = src[row + x as usize * 4 + 3];
            if a >= 240 { opaque += 1; }
            if a >= 96 {
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    let force_opaque = opaque == 0;
    let crop = if !force_opaque && min_x <= max_x && min_y <= max_y {
        let (mx, my) = (sw * 15 / 100, sh * 15 / 100);
        let nx0 = min_x.min(mx);
        let ny0 = min_y.min(my);
        let nx1 = sw - (sw - 1 - max_x).min(mx);
        let ny1 = sh - (sh - 1 - max_y).min(my);
        if nx1 > nx0 && ny1 > ny0 && nx1 - nx0 >= 16 && ny1 - ny0 >= 16 { (nx0, ny0, nx1 - nx0, ny1 - ny0) } else { (0, 0, sw, sh) }
    } else {
        (0, 0, sw, sh)
    };
    let (dw, dh) = fit_shot(crop.2, crop.3);
    let px = scale_shot_pitch(src, row_pitch, crop, dw, dh, force_opaque);
    !near_black(&px) && put_shot(h, gen, (dw, dh, px))
}
#[cfg(test)]
pub(crate) fn seed_preview(h: isize, w: u32, height: u32, pixels: Vec<u8>) {
    // 绘制基准预置固定数量的截图（100 窗口中 50 个最小化），保持前后版本上传负载一致。
    SHOTS.lock().unwrap().insert(h, (w, height, pixels.into()), usize::MAX, |_| false);
}
pub fn has_shot(h: isize) -> bool { SHOTS.lock().unwrap().frames.contains_key(&h) }
pub fn shot_size(h: isize) -> Option<(u32, u32)> { SHOTS.lock().unwrap().frames.get(&h).map(|(s, _)| (s.0, s.1)) }
/// 返回共享像素，Direct2D 上传前释放缓存锁。只查询尺寸或是否存在不算使用。
pub(crate) fn shot(h: isize) -> Option<Shot> { SHOTS.lock().unwrap().read(h) }
pub fn keep_shots(live: impl Fn(isize) -> bool) {
    SHOTS.lock().unwrap().retain(live);
}

fn shot_cache_path() -> std::path::PathBuf { std::env::temp_dir().join("deskglaze-shots.bin") }

/// 暂存文件最多存几帧
const SHOT_KEEP: usize = 32;
/// 暂存文件最大能有多大，超过的一定不是自己写的
const SHOT_FILE: u64 = 8 + SHOT_KEEP as u64 * (28 + SHOT_W as u64 * SHOT_H as u64 * 4);

fn encode_shots(entries: &[(isize, u32, u64, u32, u32, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(SHOT_MAGIC);
    out.extend_from_slice(&(entries.len().min(SHOT_KEEP) as u32).to_le_bytes());
    for &(h, pid, st, w, ht, px) in entries.iter().take(SHOT_KEEP) {
        if w < 16 || ht < 16 || w > SHOT_W || ht > SHOT_H || px.len() != (w * ht * 4) as usize { continue; }
        out.extend_from_slice(&(h as i64).to_le_bytes());
        out.extend_from_slice(&pid.to_le_bytes());
        out.extend_from_slice(&st.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&ht.to_le_bytes());
        out.extend_from_slice(px);
    }
    out
}

fn decode_shots(buf: &[u8]) -> Vec<(isize, u32, u64, u32, u32, Vec<u8>)> {
    if buf.len() < 8 || &buf[..4] != SHOT_MAGIC { return vec![]; }
    let count = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
    let mut off = 8;
    let mut out = Vec::with_capacity(count.min(SHOT_KEEP));
    for _ in 0..count.min(SHOT_KEEP) {
        if off + 28 > buf.len() { break; }
        let h = i64::from_le_bytes(buf[off..off + 8].try_into().unwrap()) as isize;
        let pid = u32::from_le_bytes(buf[off + 8..off + 12].try_into().unwrap());
        let st = u64::from_le_bytes(buf[off + 12..off + 20].try_into().unwrap());
        let w = u32::from_le_bytes(buf[off + 20..off + 24].try_into().unwrap());
        let ht = u32::from_le_bytes(buf[off + 24..off + 28].try_into().unwrap());
        off += 28;
        if w < 16 || ht < 16 || w > SHOT_W || ht > SHOT_H { break; }
        let n = (w as usize) * (ht as usize) * 4;
        if off + n > buf.len() { break; }
        out.push((h, pid, st, w, ht, buf[off..off + n].to_vec()));
        off += n;
    }
    out
}

fn save_shots_to(path: &std::path::Path) {
    if !shots_enabled() {
        remove_shots_file(path);
        return;
    }
    let all: Vec<isize> = SHOTS.lock().unwrap().frames.keys().copied().collect();
    let mut live: Vec<(bool, isize, Who)> = all.into_iter().filter(|&h| unsafe { IsWindow(Some(hw(h))) }.as_bool()).map(|h| (!unsafe { IsIconic(hw(h)) }.as_bool(), h, who_of(h))).filter(|x| x.2.0 != 0 && x.2.1 != 0).collect();
    // 优先保留最小化窗口的备用帧，可见窗口直接使用 DWM。
    live.sort_unstable();
    // 只复制要写的这几张
    let data = {
        let g = SHOTS.lock().unwrap();
        let v: Vec<_> = live.iter().filter_map(|&(_, h, (pid, st))| g.frames.get(&h).map(|((w, ht, px), _)| (h, pid, st, *w, *ht, px.as_slice()))).take(SHOT_KEEP).collect();
        if v.is_empty() { None } else { Some(encode_shots(&v)) }
    };
    let Some(data) = data.filter(|_| shots_enabled()) else { return remove_shots_file(path) };
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, data).is_ok() { let _ = std::fs::rename(&tmp, path); }
}

/// 退出前把动画留下的备用帧暂存到系统临时目录，供重启或升级时使用（运行期不写盘）。
/// 预览关闭或无有效帧时主动清理旧文件
pub fn save_shots() { save_shots_to(&shot_cache_path()); }

fn load_shots_from(path: &std::path::Path) {
    if !shots_enabled() {
        remove_shots_file(path);
        return;
    }
    // 最多读到上限多一个字节：太大的不是自己写的，不要
    let buf = std::fs::File::open(path).and_then(|f| { use std::io::Read; let mut b = vec![]; f.take(SHOT_FILE + 1).read_to_end(&mut b).map(|_| b) });
    // 无论文件是否有效，读取后立即删除，避免未加密窗口截图长期留在磁盘上
    remove_shots_file(path);
    let Some(buf) = buf.ok().filter(|b| b.len() as u64 <= SHOT_FILE) else { return };
    let entries = decode_shots(&buf);
    if entries.is_empty() { return; }
    let mut restored = HashMap::new();
    for (h, pid, st, w, ht, px) in entries {
        let wh = hw(h);
        if !unsafe { IsWindow(Some(wh)) }.as_bool() { continue; }
        let mut cur_pid = 0u32;
        unsafe { GetWindowThreadProcessId(wh, Some(&mut cur_pid)); }
        if cur_pid == pid && start_of(cur_pid) == st {
            restored.insert(h, (w, ht, px.into()));
        }
    }
    if !restored.is_empty() {
        let mut g = SHOTS.lock().unwrap();
        if shots_enabled() {
            for (h, v) in restored {
                if !g.frames.contains_key(&h) { g.store(h, v); }
            }
        }
    }
}

/// 启动时按 (hwnd, pid, 进程启动时间) 精准恢复上次暂存的预览帧，并在读取后立刻删除临时文件
pub fn load_shots() { load_shots_from(&shot_cache_path()); }

/// 窗口实际可见内容区的宽高比（供预览卡自适应宽度使用）
pub fn window_aspect(h: isize, iconic: bool) -> Option<f32> {
    unsafe {
        let w = hw(h);
        if !iconic {
            // 这里只估算卡片宽度。界面线程不等待 DWM，实际画面由后台按源尺寸等比放入。
            let mut wr = RECT::default();
            if GetWindowRect(w, &mut wr).is_ok() {
                let (rw, rh) = (wr.right - wr.left, wr.bottom - wr.top);
                if rw >= 16 && rh >= 16 { return Some(rw as f32 / rh as f32); }
            }
        } else {
            let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
            if GetWindowPlacement(w, &mut p).is_ok() {
                let (nw, nh) = (p.rcNormalPosition.right - p.rcNormalPosition.left, p.rcNormalPosition.bottom - p.rcNormalPosition.top);
                if nw >= 16 && nh >= 16 { return Some(nw as f32 / nh as f32); }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 工具窗口最小化时系统会把标题条排到桌面左下角。让预览用例的窗口始终留在屏幕外。
    unsafe extern "system" fn preview_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_WINDOWPOSCHANGING {
            let pos = &mut *(l.0 as *mut WINDOWPOS);
            if !pos.flags.contains(SWP_NOMOVE) { pos.x = crate::sys::test_window_x(); }
        }
        DefWindowProcW(h, m, w, l)
    }

    #[test]
    fn pin_command_preserves_arguments_and_expands_only_paths() {
        let args = r#"--plugin "C:\My Tools\tool.js" --format="%TEMP%|%s""#;
        assert_eq!(pin_command(r"C:\Program Files\Editor.exe", args, "%TEMP%").unwrap(),
            (r"C:\Program Files\Editor.exe".into(), args.into(), env_path("%TEMP%"), false));
        assert!(pin_command(r"shell:AppsFolder\Vendor.App!Main", args, "").is_none());
        assert!(pin_command("site.url", args, "").is_none());
    }

    #[test]
    fn chrome_links_keep_their_own_profile_directory() {
        let dir = std::env::temp_dir();
        let target = dir.join("chrome.exe");
        let exe = target.to_str().unwrap();
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut keys = vec![];
            for number in [1, 2] {
                let f = dir.join(format!("deskglaze-profile-{}-{number}.lnk", std::process::id()));
                let path = f.to_str().unwrap();
                let args = format!("--profile-directory=\"Profile {number}\"");
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                link.SetPath(&HSTRING::from(exe)).unwrap();
                link.SetArguments(&HSTRING::from(&args)).unwrap();
                link.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(path), true).unwrap();
                drop(link);
                let key = target_key(path);
                let resolved = read_link(path).unwrap();
                let _ = std::fs::remove_file(&f);
                assert_eq!(resolved.args, args);
                assert_eq!(key, pin_key(exe, &args));
                keys.push(key);
            }
            if com.is_ok() { CoUninitialize(); }
            assert_ne!(keys[0], keys[1]);
        }
    }

    #[test]
    fn pin_command_adds_to_shortcut_without_changing_it() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("DeskGlaze 参数 {}.lnk", std::process::id()));
        let path = file.to_str().unwrap();
        let exe = std::env::current_exe().unwrap();
        let exe = exe.to_str().unwrap();
        let base = r#"--profile "My Profile""#;
        unsafe {
            let com = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let l: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            l.SetPath(&HSTRING::from(exe)).unwrap();
            l.SetArguments(&HSTRING::from(base)).unwrap();
            l.SetWorkingDirectory(w!("C:\\Windows")).unwrap();
            l.cast::<IPersistFile>().unwrap().Save(&HSTRING::from(path), true).unwrap();
            drop(l);
            let first = pin_command(path, "--plugin test", "");
            let second = pin_command(path, "", r"D:\项目");
            let _ = std::fs::remove_file(file);
            if com.is_ok() { CoUninitialize(); }
            assert_eq!(first.unwrap(), (exe.into(), format!("{base} --plugin test"), r"C:\Windows".into(), false));
            assert_eq!(second.unwrap(), (exe.into(), base.into(), r"D:\项目".into(), false));
        }
    }

    #[test]
    fn launch_directory_follows_the_script_before_extra_arguments() {
        for (exe, args, dir) in [
            (r"C:\Java\javaw.exe", r#"-Xmx2G -jar "D:\My App\app.jar" --profile dev"#, r"D:\My App"),
            (r"C:\Python\pythonw.exe", r#"-X utf8 "D:\中文 目录\run.py" --input "E:\data\a.csv""#, r"D:\中文 目录"),
        ] {
            assert_eq!(launch_dir(exe, args), dir);
            assert!(prog(exe, &split_args(args)).unwrap().args.is_empty());
        }
    }

    #[test]
    fn launch_directories() {
        assert_eq!(launch_dir(r"C:\Program Files\Music\play.exe", r#""D:\Songs\a.mp3""#), r"C:\Program Files\Music");
        assert_eq!(launch_dir(r"C:\Java\javaw.exe", r#"-jar "D:\My App\app.jar""#), r"D:\My App");
        assert_eq!(launch_dir(r"C:\Python\pythonw.exe", r#""D:\中文 目录\run.py""#), r"D:\中文 目录");
        for t in [r"shell:AppsFolder\Vendor.App!Main", "https://example.com", "wt.exe"] {
            assert_eq!(launch_dir(t, ""), "");
        }
    }

    #[test]
    #[ignore = "需要交互式 Explorer 桌面和 PATH 中的 pythonw.exe"]
    fn explorer_launch_parent() {
        let python = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|d| d.join("pythonw.exe")).find(|p| p.is_file()).unwrap();
        let dir = std::env::temp_dir().join(format!("DeskGlaze 启动测试 {}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let out = dir.join("result.txt");
        let shell = crate::taskbar::pid_of(unsafe { GetShellWindow() });
        assert_ne!(shell, 0);
        let code = "import os,sys,pathlib; pathlib.Path(sys.argv[2]).write_text('|'.join([str(os.getppid()),os.getcwd(),sys.argv[1]]), encoding='utf-8')";
        launch(python.to_str().unwrap(), &format!(r#"-I -S -c "{code}" "中文 & 空格" "{}""#, out.display()));
        let result = (0..100).find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            std::fs::read_to_string(&out).ok().filter(|s| !s.is_empty())
        });
        let _ = std::fs::remove_file(&out);
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(result.unwrap(), format!("{shell}|{}|中文 & 空格", dir.display()));
    }

    #[test]
    fn restore_keeps_the_window_you_moved_to() {
        // 前台没变过，或者空着：再切一次
        assert!(stuck(1, 1, 7, false, true) && stuck(0, 1, 7, false, true));
        // 没人动过键鼠，前台却成了别的窗口：是系统挑的，也要切
        assert!(stuck(2, 1, 7, false, false));
        // 已经在前台，主人切到了别处，或者前面的是它自己的对话框
        assert!(!stuck(7, 1, 7, false, false) && !stuck(2, 1, 7, false, true) && !stuck(3, 1, 7, true, false));
    }
    #[test]
    fn system_entries() {
        for c in [":desktop", ":shot", ":record", ":cast"] { assert_eq!(entry(c).unwrap().1[0], VK_LWIN, "{c}"); }
        assert!(entry(":tasks").is_none());
        assert!(has_scheme("ms-settings:"));
        assert!(!has_scheme("deskglaze-no-such-scheme:") && !has_scheme(""));
    }

    /// 真的切换桌面、打开截图录屏和投屏，会影响当前桌面，只手动运行：cargo test live_system -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_system() {
        let front = || class_of(unsafe { GetForegroundWindow() });
        let desk = |c: &str| matches!(c, "Progman" | "WorkerW");
        let until = |ok: &dyn Fn(&str) -> bool| {
            let t = std::time::Instant::now();
            while !ok(&front()) && t.elapsed().as_secs() < 8 { std::thread::sleep(std::time::Duration::from_millis(20)); }
            let (c, ms) = (front(), t.elapsed().as_millis());
            assert!(ok(&c), "{ms} 毫秒后还是 {c}");
            std::thread::sleep(std::time::Duration::from_millis(1000));
            format!("{c} {ms} 毫秒")
        };
        if desk(&front()) { system(":desktop"); until(&|c| !desk(c)); }
        system(":desktop");
        println!("显示桌面: {}", until(&desk));
        system(":desktop");
        println!("切回窗口: {}", until(&|c| !desk(c)));
        for c in [":shot", ":record", ":cast"] {
            let a = front();
            system(c);
            println!("{c}: {}", until(&|b| b != a && !b.is_empty()));
            keys(&[VK_ESCAPE]);
            std::thread::sleep(std::time::Duration::from_millis(1000));
        }
    }

    #[test]
    fn bin_entry_matches_only_index_files() {
        let dir = std::env::temp_dir().join(format!("deskglaze_bin_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let at = &dir.display().to_string();
        assert!(!has_bin_entry(at));
        std::fs::write(dir.join("desktop.ini"), b"[.ShellClassInfo]").unwrap();
        std::fs::write(dir.join("$R123456.txt"), b"data").unwrap();
        std::fs::create_dir(dir.join("$Isubdir")).unwrap();
        assert!(!has_bin_entry(at));
        // 只剩信息、没有内容的是残留，不算
        std::fs::write(dir.join("$I999999.txt"), b"meta").unwrap();
        assert!(!has_bin_entry(at));
        std::fs::write(dir.join("$I777777"), b"meta").unwrap();
        std::fs::create_dir(dir.join("$R777777")).unwrap();
        assert!(has_bin_entry(at));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 真的往回收站放一个小文件，看通知多久到；之后只删掉自己放的这一个。只手动运行
    #[test]
    #[ignore]
    fn bin_watch_live() {
        use std::time::{Duration, Instant};
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let h = CreateWindowExW(Default::default(), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            let wait = |ms: u64| {
                let t = Instant::now();
                let mut m = MSG::default();
                while t.elapsed() < Duration::from_millis(ms) {
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { if m.message == crate::WM_BIN { return Some(t.elapsed()); } let _ = DispatchMessageW(&m); }
                    std::thread::sleep(Duration::from_millis(5));
                }
                None
            };
            watch_bin(h);
            while wait(1000).is_some() {}
            let ext = format!("dgtest{}", std::process::id());
            let f = std::env::temp_dir().join(format!("a.{ext}"));
            std::fs::write(&f, b"x").unwrap();
            recycle(&[f.to_string_lossy().to_string()], HWND::default());
            let put = wait(8000);
            while wait(500).is_some() {}
            let full = bin_full();
            let dir = format!("{}\\$Recycle.Bin\\{}", &f.to_string_lossy()[..2], user_sid().unwrap());
            let mine: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| *x == *ext)).collect();
            for p in &mine { std::fs::remove_file(p).unwrap(); }
            let out = wait(8000);
            println!("放进去 {put:?} 移走 {out:?}，清掉自己的 {} 个文件", mine.len());
            assert!(put.is_some() && out.is_some() && full && mine.len() == 2);
        }
    }

    /// 与系统自己的统计对一遍；回收站东西多时很慢，只手动运行
    #[test]
    #[ignore]
    fn bin_full_matches_system() {
        let mut i = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
        unsafe { SHQueryRecycleBinW(None, &mut i).unwrap(); }
        assert_eq!(bin_full(), { i.i64NumItems } > 0);
    }

    #[test]
    fn bin_full_is_fast() {
        let t = std::time::Instant::now();
        let _ = bin_full();
        assert!(t.elapsed() < std::time::Duration::from_secs(2), "bin_full took {:?}", t.elapsed());
    }

    fn r(l: i32, t: i32, r: i32, b: i32) -> RECT { RECT { left: l, top: t, right: r, bottom: b } }

    #[test]
    fn finds_windows_parked_off_every_screen() {
        let screens = [r(0, 0, 1920, 1080), r(-1920, 0, 0, 1080)];
        assert!(!lost_on(r(100, 100, 900, 700), &screens));
        assert!(!lost_on(r(-1800, 40, -200, 800), &screens));
        // 只露出一条边仍算在屏上
        assert!(!lost_on(r(1900, 100, 2500, 700), &screens));
        assert!(lost_on(r(-21333, -21333, -20333, -20733), &screens));
        assert!(lost_on(r(4000, 4000, 5100, 4760), &screens));
    }

    #[test]
    fn restore_only_repairs_visible_overlap_on_the_target_monitor() {
        let s = RECT { left: -3840, top: -200, right: 0, bottom: 1960 };
        let work = RECT { top: -155, bottom: 1846, ..s };
        let raw = RECT { left: -3852, top: -212, right: 12, bottom: 1972 };
        let expected = RECT { top: -167, bottom: 1858, ..raw };
        assert_eq!(restored_bounds(s, work, raw, s, 45), Some(expected));
        assert_eq!(restored_bounds(s, work, expected, work, 45), None);
        assert_eq!(restored_bounds(s, work, raw, RECT { right: -500, ..s }, 45), None);
        assert_eq!(restored_bounds(s, s, raw, s, 45), None);
        assert_eq!(restored_bounds(s, work, raw, s, 0), None);
    }
    #[test]
    fn puts_lost_windows_back_inside_the_work_area() {
        let work = r(0, 40, 1920, 1040);
        let kept = fit_back(r(-21333, -21333, -20333, -20733), work);
        assert_eq!((kept.right - kept.left, kept.bottom - kept.top), (1000, 600));
        assert!(kept.left >= work.left && kept.top >= work.top && kept.right <= work.right && kept.bottom <= work.bottom);
        // 过小或比屏幕还大：改成舒适尺寸
        let tiny = fit_back(r(-100, -100, -80, -80), work);
        assert_eq!((tiny.right - tiny.left, tiny.bottom - tiny.top), (1100, 760));
        let huge = fit_back(r(-8000, -8000, 8000, 8000), work);
        assert_eq!((huge.right - huge.left, huge.bottom - huge.top), (1100, 760));
        assert!(tiny.left >= work.left && huge.bottom <= work.bottom);
    }

    /// 真的打开一下开始菜单，会影响当前桌面，只手动运行：cargo test live_start -- --ignored
    #[test]
    #[ignore]
    fn live_start() {
        let wait = |want: bool| (0..30).any(|_| { std::thread::sleep(std::time::Duration::from_millis(50)); start_rect().is_some() == want });
        assert!(start_rect().is_none());
        keys(&[VK_CONTROL, VK_ESCAPE]);
        let open = wait(true);
        println!("开始菜单 {:?}", start_rect());
        if open { keys(&[VK_ESCAPE]); }
        assert!(open && wait(false));
    }
    #[test]
    fn activate_moves_an_offscreen_window_back() {
        unsafe {
            unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let class = w!("DeskGlazeOffscreenFixture");
            let wc = WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, ..Default::default() };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("deskglaze offscreen fixture"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, 80, 80, 640, 480, None, None, None, None).unwrap();
            let _ = SetWindowPos(hwnd, None, -21333, -21333, 640, 480, SWP_NOZORDER | SWP_NOACTIVATE);
            assert!(lost(hwnd));
            // 最小化着的：只改还原后的位置，窗口本身不动
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert!(lost(hwnd));
            bring_back(hwnd);
            assert!(IsIconic(hwnd).as_bool() && !lost(hwnd));
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(hwnd, None, -21333, -21333, 640, 480, SWP_NOZORDER | SWP_NOACTIVATE);
            assert!(lost(hwnd));
            activate(hwnd.0 as isize);
            assert!(!lost(hwnd));
            let mut got = RECT::default();
            GetWindowRect(hwnd, &mut got).unwrap();
            assert!(got.right - got.left >= 48 && got.bottom - got.top >= 48);
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn preview_frames_stay_small_and_reject_black() {
        assert_eq!(fit_shot(1920, 1080), (448, 252));
        assert_eq!(fit_shot(200, 100), (200, 100));
        assert!(near_black(&[0, 0, 0, 255].repeat(20)));
        assert!(!near_black(&[40, 80, 120, 255].repeat(20)));
        // 区域均值缩放：(1,4,7,10)=22→6, (2,5,8,11)=26→7, (3,6,9,12)=30→8
        let src = [1u8, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 255];
        assert_eq!(scale_shot_pitch(&src, 8, (0, 0, 2, 2), 1, 1, false), vec![6, 7, 8, 255]);
    }

    #[test]
    fn preview_crop_shadow_trim_and_session_cache_roundtrip() {
        // WGC 带行对齐填充（row_pitch > sw*4）的纹理直接缩存入库
        let pitch = 48usize * 4;
        let mut pitched = vec![0u8; pitch * 32];
        for y in 0..32u32 {
            for x in 0..40u32 {
                let i = y as usize * pitch + x as usize * 4;
                if x >= 4 && x < 36 && y >= 4 && y < 28 {
                    pitched[i..i + 4].copy_from_slice(&[120, 180, 240, 255]);
                }
            }
        }
        let _guard = SHOT_TEST_LOCK.lock().unwrap();
        let prev = shots_enabled();
        SHOTS_ON.store(true, std::sync::atomic::Ordering::SeqCst);
        let fake_h = 0x7FFF_0001isize;
        assert!(store_bgra_pitch(fake_h, &pitched, pitch, 40, 32));
        assert_eq!(shot_size(fake_h), Some((32, 24)));
        keep_shots(|h| h != fake_h);
        SHOTS_ON.store(prev, std::sync::atomic::Ordering::SeqCst);

        // 重启会话缓存编解码往返与损坏数据防护
        let sample = vec![80u8; (20 * 16 * 4) as usize];
        let enc = encode_shots(&[(12345, 999, 777777, 20, 16, &sample)]);
        let dec = decode_shots(&enc);
        assert_eq!(dec.len(), 1);
        assert_eq!((dec[0].0, dec[0].1, dec[0].2, dec[0].3, dec[0].4), (12345, 999, 777777, 20, 16));
        assert_eq!(dec[0].5, sample);
        assert!(decode_shots(b"BAD!").is_empty());
        assert!(decode_shots(&enc[..20]).is_empty());
    }

    static SHOT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn shot_cache_fifty_full_frames_stay_within_runtime_budget() {
        let mut cache = ShotCache::default();
        let bytes = (SHOT_W * SHOT_H * 4) as usize;
        for h in 1..=50 {
            let pixels = vec![123; bytes];
            assert!(cache.insert(h, (SHOT_W, SHOT_H, pixels.into()), SHOT_BYTES, |_| true));
            assert!(cache.bytes <= SHOT_BYTES);
        }
        assert_eq!(cache.frames.len(), SHOT_BYTES / bytes);
        assert_eq!(cache.bytes, cache.frames.len() * bytes);
        assert!(!cache.frames.contains_key(&1) && cache.frames.contains_key(&50));
    }

    #[test]
    fn shot_cache_bounds_bytes_and_tracks_reads_replacements_and_removals() {
        let mut cache = ShotCache::default();
        let frame = |w: u32| (w, 1, std::sync::Arc::new(vec![0u8; w as usize * 4]));
        for h in 1..=3 { assert!(cache.insert(h, frame(2), 24, |_| true)); }
        assert_eq!(cache.bytes, 24);
        cache.read(1).unwrap();
        assert!(cache.insert(4, frame(2), 24, |_| true));
        assert!(cache.frames.contains_key(&1) && !cache.frames.contains_key(&2));
        assert!(cache.insert(1, frame(1), 24, |_| true));
        assert_eq!(cache.bytes, 20);
        assert!(cache.insert(5, frame(5), 24, |_| true));
        assert_eq!(cache.bytes, 24);
        assert_eq!(cache.frames.len(), 2);
        cache.retain(|h| h != 5);
        assert_eq!(cache.bytes, 4);
        assert_eq!(cache.read(1).unwrap().0, 1);
    }

    #[test]
    fn shot_cache_prefers_currently_minimized_windows_over_newer_visible_frames() {
        let mut cache = ShotCache::default();
        let frame = || (1, 1, std::sync::Arc::new(vec![0u8; 4]));
        for h in 1..=2 { assert!(cache.insert(h, frame(), 8, |_| false)); }
        assert!(cache.insert(3, frame(), 8, |h| h != 2));
        assert!(cache.frames.contains_key(&1) && !cache.frames.contains_key(&2));
        assert!(!cache.insert(4, frame(), 8, |h| h != 4));
        assert!(cache.frames.contains_key(&1) && cache.frames.contains_key(&3));
        assert_eq!(cache.bytes, 8);
    }

    #[test]
    fn pause_keeps_cache_and_rejects_late_shots() {
        use std::sync::atomic::Ordering::SeqCst;
        let _guard = SHOT_TEST_LOCK.lock().unwrap();
        let prev = SHOTS_ON.swap(true, SeqCst);
        let id = -837;
        let old = shots_gen();
        seed_preview(id, 1, 1, vec![7; 4]);
        pause_shots(true);
        assert!(shots_enabled() && !can_capture());
        assert!(!put_shot(id, shots_gen(), (1, 1, vec![8; 4])));
        pause_shots(false);
        assert!(!put_shot(id, old, (1, 1, vec![9; 4])));
        assert_eq!(shot(id).map(|(_, _, p)| p[0]), Some(7));
        assert!(put_shot(id, shots_gen(), (1, 1, vec![10; 4])));
        keep_shots(|h| h != id);
        SHOTS_ON.store(prev, SeqCst);
    }

    #[test]
    fn shot_snapshot_releases_cache_lock_and_keeps_pixels_alive() {
        let _guard = SHOT_TEST_LOCK.lock().unwrap();
        seed_preview(-100, 1, 1, vec![42; 4]);
        let (w, h, px) = shot(-100).unwrap();
        SHOTS.try_lock().unwrap().retain(|h| h != -100);
        assert_eq!((w, h, px.as_slice()), (1, 1, &[42u8; 4][..]));
        assert!(!has_shot(-100));
    }

    #[test]
    fn shots_disabled_leaves_no_frames_and_cleans_disk_cache() {
        let _guard = SHOT_TEST_LOCK.lock().unwrap();
        let prev = shots_enabled();
        let dir = std::env::temp_dir().join(format!("deskglaze_shot_privacy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        struct Fixture<'a>(&'a std::path::Path, bool);
        impl Drop for Fixture<'_> {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(self.0);
                SHOTS_ON.store(self.1, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let _fixture = Fixture(&dir, prev);
        let cache = dir.join("deskglaze-shots.bin");
        let tmp = cache.with_extension("tmp");

        let hwnd = unsafe {
            let class = w!("DeskGlazeShotPrivacyFixture");
            let wc = WNDCLASSW { lpfnWndProc: Some(preview_proc), lpszClassName: class, hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _), ..Default::default() };
            let _ = RegisterClassW(&wc);
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("deskglaze shot privacy fixture"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, crate::sys::test_window_x(), 80, 320, 240, None, None, None, None).unwrap()
        };
        let id = hwnd.0 as isize;
        let bgra = vec![200u8; 32 * 24 * 4];

        // 1. 预览关闭时，不接收动画帧、不写盘，并删除已有旧文件
        SHOTS_ON.store(false, std::sync::atomic::Ordering::SeqCst);
        clear_shots();
        std::fs::write(&cache, b"stale").unwrap();
        std::fs::write(&tmp, b"stale-tmp").unwrap();
        assert!(!store_bgra_pitch(id, &bgra, 32 * 4, 32, 24));
        assert!(!has_shot(id));
        save_shots_to(&cache);
        assert!(!cache.exists() && !tmp.exists());

        // 关闭状态下调用 load_shots_from：不恢复帧，并清理残留缓存文件
        std::fs::write(&cache, b"stale").unwrap();
        load_shots_from(&cache);
        assert!(!has_shot(id) && !cache.exists());

        // 2. 预览开启时：退出保存后重启恢复，并在 load_shots_from 读取后立即删除磁盘文件
        SHOTS_ON.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(store_bgra_pitch(id, &bgra, 32 * 4, 32, 24));
        assert!(has_shot(id));
        save_shots_to(&cache);
        assert!(cache.exists());

        clear_shots();
        assert!(!has_shot(id));
        load_shots_from(&cache);
        assert!(has_shot(id));
        assert!(!cache.exists() && !tmp.exists(), "load_shots 读取有效缓存后必须立即删盘");

        // 句柄已由其他进程使用时，不显示旧窗口的备用画面。
        let (pid, start) = who_of(id);
        clear_shots();
        std::fs::write(&cache, encode_shots(&[(id, pid, start.wrapping_add(1), 32, 24, &bgra)])).unwrap();
        load_shots_from(&cache);
        assert!(!has_shot(id) && !cache.exists());

        // 3. 损坏缓存文件在读取后同样立即删除
        std::fs::write(&cache, b"CORRUPT").unwrap();
        load_shots_from(&cache);
        assert!(!cache.exists(), "load_shots 读取无效缓存后也必须立即删盘");

        // 内容有效但大得不对的文件不读，照样删掉
        assert!(store_bgra_pitch(id, &bgra, 32 * 4, 32, 24));
        save_shots_to(&cache);
        let mut big = std::fs::read(&cache).unwrap();
        big.resize(SHOT_FILE as usize + 1, 0);
        std::fs::write(&cache, big).unwrap();
        clear_shots();
        load_shots_from(&cache);
        assert!(!cache.exists() && !has_shot(id));

        // 4. 内存缓存为空时，save_shots_to 同样主动删除旧文件
        clear_shots();
        std::fs::write(&cache, b"stale-when-none").unwrap();
        save_shots_to(&cache);
        assert!(!cache.exists(), "SHOTS 为 None 时 save_shots 也应删掉残留旧文件");

        // 应用没响应时，连续发送最小化命令也不等待窗口绘制。
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let t = std::thread::spawn(move || unsafe {
                let h = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("DeskGlazeShotPrivacyFixture"), w!("deskglaze shot stuck fixture"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, crate::sys::test_window_x(), 80, 320, 240, None, None, None, None).unwrap();
                tx.send(h.0 as isize).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(900));
                let mut m = MSG::default();
                let end = std::time::Instant::now() + std::time::Duration::from_millis(1500);
                while std::time::Instant::now() < end && !IsIconic(h).as_bool() {
                    while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                let ok = IsIconic(h).as_bool();
                let _ = DestroyWindow(h);
                ok
            });
            let stuck = rx.recv().unwrap();
            let at = std::time::Instant::now();
            minimize(stuck);
            minimize(stuck);
            assert!(at.elapsed().as_millis() < 100, "{:?}", at.elapsed());
            assert!(t.join().unwrap(), "恢复响应后要收起来");
        }

        // 5. 运行中由开转关：清空内存缓存且退出不再写盘
        assert!(!put_shot(id, shots_gen().wrapping_sub(1), (32, 24, bgra.clone())), "开关动过，旧的不要");
        assert!(!has_shot(id));
        assert!(store_bgra_pitch(id, &bgra, 32 * 4, 32, 24));
        assert!(has_shot(id));
        SHOTS_ON.store(false, std::sync::atomic::Ordering::SeqCst);
        clear_shots();
        assert!(!has_shot(id));
        save_shots_to(&cache);
        assert!(!cache.exists());

        unsafe { let _ = DestroyWindow(hwnd); }
    }

    #[test]
    fn minimized_window_still_has_a_dwm_thumbnail() {
        unsafe {
            let class = w!("DeskGlazeMinimizedThumbFixture");
            let wc = WNDCLASSW { lpfnWndProc: Some(preview_proc), lpszClassName: class, hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _), ..Default::default() };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class, w!("deskglaze minimized thumb fixture"), WS_OVERLAPPEDWINDOW | WS_VISIBLE, crate::sys::test_window_x(), 80, 640, 480, None, None, None, None).unwrap();
            let dest = CreateWindowExW(WS_EX_TOOLWINDOW, class, w!("deskglaze thumb dest"), WS_POPUP, 0, 0, 32, 32, None, None, None, None).unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert!(IsIconic(hwnd).as_bool());
            let thumb = DwmRegisterThumbnail(dest, hwnd);
            let size = thumb.as_ref().ok().and_then(|t| DwmQueryThumbnailSourceSize(*t).ok());
            if let Ok(t) = thumb { let _ = DwmUnregisterThumbnail(t); }
            let _ = DestroyWindow(dest);
            let _ = DestroyWindow(hwnd);
            let sz = size.expect("minimized window should still provide a DWM thumbnail");
            assert!(sz.cx > 16 && sz.cy > 16, "thumbnail size {}x{}", sz.cx, sz.cy);
        }
    }

    #[test]
    fn floating_popup_only_suppresses_its_own_instance() {
        use crate::tray::{tests::ONE, Icon, Seat, Who, ICONS};
        let _one = ONE.lock().unwrap();
        let exe = r"C:\DeskGlazeTest\Popup\Weixin.exe";
        let sender = Who { exe: exe.into(), pid: 10 };
        *ICONS.lock().unwrap() = [10, 20].map(|pid| Icon {
            exe: exe.into(), seat: Seat { pid, ..Default::default() }, ..Default::default()
        }).into();
        assert!(popup_owner_matches(&sender, &exe.to_lowercase(), 10));
        assert!(!popup_owner_matches(&sender, exe, 20));
        assert!(!popup_owner_matches(&sender, "Other.exe", 10));
        // 单实例应用可能让另一个子进程来显示弹窗。
        ICONS.lock().unwrap().pop();
        assert!(popup_owner_matches(&sender, exe, 20));
        ICONS.lock().unwrap().clear();
    }

    #[test]
    fn floating_popup_window_classifier() {
        let mon = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let top = WS_EX_TOPMOST.0;
        // 典型右下角消息弹窗（如 QQ 364×100 @ 1.25x = 455×125 物理像素）
        assert!(is_floating_popup_window(RECT { left: 2085, top: 1258, right: 2540, bottom: 1383 }, mon, 1.25, top, true, false));
        // 堆叠在右下角上方的第 2-3 条弹窗 & 顶部居中弹窗
        assert!(is_floating_popup_window(RECT { left: 2085, top: 1000, right: 2540, bottom: 1125 }, mon, 1.25, top, true, false));
        assert!(is_floating_popup_window(RECT { left: 1050, top: 40, right: 1510, bottom: 140 }, mon, 1.25, top, true, false));
        // 较大的悬停资料卡（322×456 逻辑像素）、主窗口、屏幕中央对话框、右键菜单、非置顶窗都不误判
        assert!(!is_floating_popup_window(RECT { left: 2121, top: 858, right: 2524, bottom: 1428 }, mon, 1.25, top, true, false));
        assert!(!is_floating_popup_window(RECT { left: 600, top: 200, right: 1900, bottom: 1100 }, mon, 1.25, top, true, false));
        assert!(!is_floating_popup_window(RECT { left: 1050, top: 620, right: 1510, bottom: 740 }, mon, 1.25, top, true, false));
        assert!(!is_floating_popup_window(RECT { left: 2085, top: 1258, right: 2540, bottom: 1383 }, mon, 1.25, top, true, true));
        assert!(!is_floating_popup_window(RECT { left: 2085, top: 1258, right: 2540, bottom: 1383 }, mon, 1.25, 0, true, false));
        assert!(!is_floating_popup_window(RECT { left: 2085, top: 1258, right: 2540, bottom: 1383 }, mon, 1.25, top, false, false));
    }
}

#[cfg(test)]
mod prog_tests {
    use super::*;
    const JW: &str = "C:\\Program Files\\Java\\bin\\javaw.exe";
    fn p(exe: &str, a: &str) -> Option<Prog> { prog(exe, &split_args(a)) }

    fn solid(n: u32, c: [u8; 4]) -> Pixels { (n, c.repeat((n * n) as usize)) }

    #[test]
    fn same_picture_at_other_sizes() {
        let a = solid(32, [200, 80, 10, 255]);
        assert!(alike(&a, &solid(96, [200, 80, 10, 255])) && alike(&a, &solid(48, [190, 90, 20, 255])));
        assert!(!alike(&a, &solid(96, [10, 80, 200, 255])) && !alike(&a, &solid(32, [0; 4])));
        // 右下角多一个红点
        let mut b = a.clone();
        for y in 22..32 { for x in 22..32 { let i = (y * 32 + x) * 4; b.1[i..i + 4].copy_from_slice(&[0, 0, 255, 255]); } }
        assert!(!alike(&a, &b));
    }

    #[test]
    fn icon_follows_the_window_only_after_it_settles() {
        let mut l = Looks::default();
        let old = |l: &mut Looks| l.wins.get_mut(&1).unwrap().at -= SETTLE;
        // 启动时换来换去不算
        assert!(!l.differs(1, "a", 10, || false) && !l.differs(1, "a", 11, || false));
        old(&mut l);
        assert!(!l.differs(1, "a", 11, || panic!("没变不用比较")));
        assert!(l.differs(1, "a", 12, || false), "换了状态图标");
        assert!(!l.differs(1, "a", 11, || false), "换回来");
        // 很晚才设好的本来图标
        assert!(!l.differs(1, "a", 13, || true) && !l.differs(1, "a", 13, || false));
        // 句柄给了别的应用
        assert!(!l.differs(1, "b", 14, || false));
    }

    #[test]
    fn spots_the_frame_around_small_icons() {
        let make = |n: usize, f: &dyn Fn(usize, usize) -> u8| -> Pixels { (n as u32, (0..n * n).flat_map(|i| [0, 0, 0, f(i % n, i / n)]).collect()) };
        let edge = |n: usize, x: usize, y: usize| x.min(y).min(n - 1 - x).min(n - 1 - y);
        for n in [96, 128, 256] {
            let mid = |x: usize, y: usize| (n / 2 - 24..n / 2 + 24).contains(&x) && (n / 2 - 24..n / 2 + 24).contains(&y);
            assert!(framed(&make(n, &|x, y| if mid(x, y) { 255 } else { [48, 36, 0][edge(n, x, y).min(2)] })), "{n}");
            // 铺满的、四周留白的、边缘柔化的、自己画了实线框的都不算
            assert!(!framed(&make(n, &|_, _| 255)) && !framed(&make(n, &|x, y| if mid(x, y) { 255 } else { 0 })));
            assert!(!framed(&make(n, &|x, y| [60, 200, 255][edge(n, x, y).min(2)])));
            assert!(!framed(&make(n, &|x, y| if edge(n, x, y) < 2 { 255 } else { 0 })));
        }
        assert!(!framed(&make(48, &|_, _| 48)));
    }

    /// 真的让系统取一次：拿只有 32 像素图标的文件
    #[test]
    fn small_icon_fills_the_picture() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let f = std::env::temp_dir().join(format!("deskglaze-small-{}.ico", std::process::id()));
        std::fs::write(&f, ico(32, &[10u8, 20, 200, 255].repeat(32 * 32)).unwrap()).unwrap();
        let p = shell_icon(f.to_str().unwrap(), 128);
        let _ = std::fs::remove_file(&f);
        let (n, px) = p.unwrap();
        let n = n as usize;
        let solid = (0..n).filter(|x| px[(n / 2 * n + x) * 4 + 3] > 200).count();
        assert!(solid * 10 >= n * 9, "{solid} / {n}");
    }

    #[test]
    fn hosts() {
        for e in [JW, "java.exe", "D:\\py\\python.exe", "pythonw.exe", "python3.13.exe", "pythonw3.exe"] { assert!(host(e).is_some(), "{e}"); }
        for e in ["", "java", "javac.exe", "pythonista.exe", "C:\\java\\idea64.exe", "C:\\x\\java.lnk"] { assert!(host(e).is_none(), "{e}"); }
    }

    #[test]
    fn minecraft_is_named_but_its_token_is_not_kept() {
        let m = p(JW, "-Xmx2G -Djava.library.path=C:\\n -cp C:\\a.jar;C:\\b.jar net.minecraft.client.main.Main --username me --accessToken SECRET").unwrap();
        assert_eq!(m, Prog { key: "java|net.minecraft.client.main.main".into(), args: String::new() });
        // 参数在 jar 后面的也一样
        assert_eq!(p(JW, "-jar D:\\x.jar --token SECRET").unwrap().args, "");
        assert_eq!(p(JW, "-Dpassword=SECRET -jar D:\\x.jar").unwrap().args, "");
    }

    #[test]
    fn simple_programs_can_reopen() {
        let a = p(JW, "-Xmx1G -jar \"D:\\my app\\A.jar\"").unwrap();
        assert_eq!(a, Prog { key: "java|d:\\my app\\a.jar".into(), args: "-Xmx1G -jar \"D:\\my app\\A.jar\"".into() });
        // 存下来的参数再读一次，还是同一个程序
        assert_eq!(pin_key("E:\\other\\java.exe", &a.args), a.key);
        assert_eq!(p("python.exe", "-u D:/t/a.py").unwrap(), Prog { key: "python|d:\\t\\a.py".into(), args: "-u D:/t/a.py".into() });
        // 不知道当前文件夹，相对路径不能固定
        assert_eq!(p("pythonw.exe", "a.py").unwrap().args, "");
        assert_eq!(p("python.exe", "-m idlelib").unwrap(), Prog { key: "python|idlelib".into(), args: String::new() });
        for a in ["", "-c print(1)", "-jar"] { assert!(p(JW, a).is_none() || a.starts_with("-c"), "{a}"); }
        assert!(p("python.exe", "-c print(1)").is_none() && p("notepad.exe", "D:\\a.py").is_none());
    }

    #[test]
    fn relative_programs_are_completed() {
        const FS: &str = "D:\\soft\\finalshell\\jre\\bin\\java.exe";
        for a in [".\\jre\\bin\\java.exe", "jre/bin/java", ".\\JRE\\bin\\java"] { assert_eq!(start_dir(FS, a), Some("D:\\soft\\finalshell"), "{a}"); }
        assert_eq!(start_dir(FS, ".\\java.exe"), Some("D:\\soft\\finalshell\\jre\\bin"));
        // 从 PATH 找到的、完整路径、往上走的、对不上的
        for a in ["java", "java.exe", "", FS, "..\\bin\\java.exe", "\\jre\\bin\\java.exe", "e\\bin\\java.exe"] { assert_eq!(start_dir(FS, a), None, "{a}"); }
        let w = |s: &str| whole(FS, &split_cmd(s));
        let (p, f) = w(".\\jre\\bin\\java.exe -Dsun.java2d.opengl=false -XX:MinHeapFreeRatio=20 -jar finalshell.jar").unwrap();
        assert_eq!(f, "D:\\soft\\finalshell\\finalshell.jar");
        assert_eq!(p, Prog { key: "java|d:\\soft\\finalshell\\finalshell.jar".into(), args: "-Dsun.java2d.opengl=false -XX:MinHeapFreeRatio=20 -jar D:\\soft\\finalshell\\finalshell.jar".into() });
        // 固定以后还是同一个程序
        assert_eq!(pin_key("D:\\soft\\finalshell\\jre\\bin\\javaw.exe", &p.args), p.key);
        // 可能带令牌的、没有 jar 的，照旧不给
        for a in ["-jar a.jar --token SECRET", "-Dpassword=SECRET -jar a.jar", "-cp a.jar Main", "-jar ..\\a.jar", ""] { assert!(w(&format!(".\\jre\\bin\\java.exe {a}")).is_none(), "{a}"); }
    }
    /// 实机：列出开着的 Java / Python 程序和再次打开的办法
    #[test]
    #[ignore]
    fn live_hosted_windows() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        for w in Tasks::new().list().iter().filter(|w| host(&w.exe).is_some()) { println!("{} | {} | {:?}", w.title, w.key, w.open); }
    }

    #[test]
    fn chrome_profiles_match_shortcuts_and_shared_process_windows() {
        let exe = r"C:\Google\Chrome\Application\chrome.exe";
        let pin = pin_key(exe, r#"--profile-directory="Profile 1" --source-shortcut-location=taskbar"#);
        let two = pin_key(exe, r#"--profile-directory="Profile 2""#);
        assert_ne!(pin, two);
        assert_eq!(chrome_profile(exe, "Chrome.UserData.Profile1", &[]).unwrap().key, pin);
        let window = chrome_profile(exe, "Chrome", &split_cmd(r#"chrome.exe --profile-directory="Profile 2" https://example.org"#)).unwrap();
        assert_eq!(window.key, two);
        assert_eq!(window.args, r#"--profile-directory="Profile 2""#);
        assert_eq!(pin_key(exe, "--profile-directory=Default"), target_key(exe));
        assert_eq!(pin_key(exe, "--profile-directory=../escape"), target_key(exe));
        assert!(chrome_profile(exe, "Chrome._crx_chat", &split_args(&window.args)).is_none());
        assert!(chrome_profile("editor.exe", "Chrome", &split_args(&window.args)).is_none());
    }

    #[test]
    fn chrome_pwa_proxy_matches_only_its_own_window() {
        let proxy = r"C:\Chrome\Application\Chrome_Proxy.exe";
        let chrome = r"C:\Chrome\Application\chrome.exe";
        let id = "Chrome._crx_mail";
        let key = key_for(proxy, id);
        assert_eq!(key, key_for(chrome, id));
        assert_ne!(key, key_for(chrome, "Chrome._crx_chat"));
        assert_ne!(key, key_for(chrome, "Chrome"));
        assert_ne!(key, key_for(r"D:\Chrome\Application\chrome.exe", id));
        assert_eq!(key_for(proxy, ""), proxy.to_lowercase());
        assert_eq!(key_for("other_chrome_proxy.exe", id), "other_chrome_proxy.exe|chrome._crx_mail");
    }

    #[test]
    fn other_apps_keep_their_key() {
        assert_eq!(pin_key("C:\\App\\A.exe", "--x"), "c:\\app\\a.exe");
        assert_eq!(pin_key(JW, ""), JW.to_lowercase());
    }

    #[test]
    fn own_command_line() {
        let v = split_cmd(&cmd_of(std::process::id()).unwrap());
        assert_eq!(v, std::env::args().collect::<Vec<_>>());
    }

    #[test]
    fn ico_reads_back() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let mut px = vec![0u8; 32 * 32 * 4];
        px[..4].copy_from_slice(&[10, 20, 200, 255]);
        px[4..8].copy_from_slice(&[0, 64, 128, 128]);
        let f = std::env::temp_dir().join(format!("deskglaze-ico-{}.ico", std::process::id()));
        std::fs::write(&f, ico(32, &px).unwrap()).unwrap();
        let r = image_icon(f.to_str().unwrap(), 32);
        let _ = std::fs::remove_file(&f);
        let (n, o) = r.unwrap();
        assert_eq!((n, o.len()), (32, px.len()));
        assert!(o.iter().zip(&px).all(|(a, b)| a.abs_diff(*b) <= 2));
    }

    #[test]
    fn tray_program_opens_its_main_program() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let (tray, main) = ("C:\\Program Files\\Huorong\\Sysdiag\\bin\\HipsTray.exe", "C:\\Program Files\\Huorong\\Sysdiag\\bin\\HipsMain.exe");
        // 同一个程序有两个入口也算一个
        assert_eq!(tray_main(tray, &v(&["C:\\a\\b.exe", main, &main.to_uppercase()])), main);
        // 开始菜单里就是它自己；旁边有好几个应用；一个也没有：都用它自己
        assert_eq!(tray_main(tray, &v(&[main, tray])), tray);
        assert_eq!(tray_main(tray, &v(&[main, "C:\\Program Files\\Huorong\\Sysdiag\\bin\\Other.exe"])), tray);
        assert_eq!(tray_main(tray, &v(&["C:\\a\\b.exe"])), tray);
        let sys = format!("{}\\System32\\", std::env::var("SystemRoot").unwrap());
        let (a, b) = (format!("{sys}x.exe"), format!("{sys}notepad.exe"));
        assert_eq!(tray_main(&a, &[b]), a);
    }

    /// 照 Scoop 的样子搭一个：更新前后、固定的是哪种路径，都认成同一个应用
    #[test]
    fn scoop_updates_keep_the_same_app() {
        let root = std::env::temp_dir().join(format!("deskglaze-scoop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("Apps\\Arke");
        for v in ["0.15.1", "0.15.2"] { std::fs::create_dir_all(app.join(v)).unwrap(); std::fs::write(app.join(v).join("Arke.exe"), "").unwrap(); }
        let at = |v: &str| app.join(v).join("Arke.exe").to_string_lossy().into_owned();
        // 还没有链接：各是各的
        assert_eq!(steady(&at("0.15.1")), at("0.15.1"));
        let link = |v: &str| {
            let _ = std::fs::remove_dir(app.join("current"));
            assert!(crate::sys::test_command("cmd").args(["/c", "mklink", "/J"]).arg(app.join("current")).arg(app.join(v)).output().unwrap().status.success());
        };
        let key = at("current").to_lowercase();
        for v in ["0.15.1", "0.15.2"] {
            link(v);
            assert_eq!((key_for(&at(v), ""), pin_key(&at("0.15.1"), ""), pin_key(&at("current"), "")), (key.clone(), key.clone(), key.clone()));
            assert!(crate::tray::matches_key(&key, &at(v), ""));
        }
        assert_eq!(steady(&at("0.15.1")), at("current"));
        // current 里没有的程序不换，免得打不开
        std::fs::write(app.join("0.15.1\\old.exe"), "").unwrap();
        let old = app.join("0.15.1\\old.exe").to_string_lossy().into_owned();
        assert_eq!(steady(&old), old);
        // 同名的普通文件夹不算
        std::fs::create_dir_all(root.join("apps\\x\\current")).unwrap();
        std::fs::create_dir_all(root.join("apps\\x\\1")).unwrap();
        for d in ["current", "1"] { std::fs::write(root.join("apps\\x").join(d).join("x.exe"), "").unwrap(); }
        let x = root.join("apps\\x\\1\\x.exe").to_string_lossy().into_owned();
        assert_eq!(steady(&x), x);
        for s in ["", "\\apps\\", "C:\\apps\\a", "C:\\apps\\a\\1\\", "shell:AppsFolder\\a!b", "D:\\应用\\apps\\微信\\1\\微信.exe"] { assert_eq!(steady(s), s); }
        // 以前固定的旧路径读进来就换掉；更新后又固定过一次的，不留两份
        let mut c = crate::config::Config::default();
        c.pins = [at("0.15.1"), at("0.15.2"), old.clone()].map(|t| crate::config::Pin { name: "a".into(), target: t, ..Default::default() }).to_vec();
        c.icons = vec![(at("0.15.1").to_lowercase(), "C:\\a.png".into()), ("#bell".into(), "b".into())];
        c.settle();
        assert_eq!(c.pins.iter().map(|p| p.target.clone()).collect::<Vec<_>>(), [at("current"), old]);
        assert_eq!((c.image(&key), c.image("#bell")), (Some("C:\\a.png"), Some("b")));
        // 先拆链接，免得删到链接指着的地方
        std::fs::remove_dir(app.join("current")).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn reveal_path_resolves_local_and_skips_uwp() {
        assert_eq!(reveal_path("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"), None);
        assert_eq!(reveal_path("shell:AppsFolder\\nonexistent-app-id-12345"), None);
        let exe = std::env::current_exe().unwrap();
        let exe_s = exe.to_string_lossy().into_owned();
        assert_eq!(reveal_path(&exe_s), Some(exe_s.clone()));
        assert_eq!(reveal_path(&format!("shell:AppsFolder\\{exe_s}")), Some(exe_s));
    }

    #[test]
    fn notify_icon_aumid_and_known_folder_helpers() {
        assert!(is_notify_icon_aumid("NotifyIconGeneratedAumid_12345"));
        assert!(is_notify_icon_aumid("notifyicongeneratedaumid_987"));
        assert!(!is_notify_icon_aumid("Vendor.App!Main"));
        // 多字节字符恰好跨越第 25 字节时不得切片 panic
        let zh_boundary = format!("{}中", "A".repeat(24));
        assert!(!is_notify_icon_aumid(&zh_boundary));
        assert_eq!(notify_icon_aumid_id(&zh_boundary), None);
        assert!(!is_notify_icon_aumid("中文通知"));
        assert!(!is_notify_icon_aumid(""));
        assert_eq!(notify_icon_aumid_id("NotifyIconGeneratedAumid_中文"), None);
        assert_eq!(notify_icon_aumid_id("NotifyIconGeneratedAumid_123456"), Some("123456"));
        assert_eq!(notify_icon_aumid_id("notifyicongeneratedaumid_42"), Some("42"));
        assert_eq!(notify_icon_aumid_id("NotifyIconGeneratedAumid_"), None);
        assert_eq!(notify_icon_aumid_id("NotifyIconGeneratedAumid_123\\..\\foo"), None);
        assert_eq!(notify_icon_aumid_id("NotifyIconGeneratedAumid_abc"), None);
        let max_id = "9".repeat(NOTIFY_ICON_MAX_ID_LEN);
        let max_aumid = format!("NotifyIconGeneratedAumid_{max_id}");
        let over_aumid = format!("NotifyIconGeneratedAumid_{}9", max_id);
        assert_eq!(notify_icon_aumid_id(&max_aumid), Some(max_id.as_str()));
        assert_eq!(notify_icon_aumid_id(&over_aumid), None);
        assert_eq!(aumid_exe(&over_aumid), None);

        // 中文普通路径原样保留；畸形合成标识必须在宽松路径判断前被拦截
        assert_eq!(aumid_exe("C:\\工具\\示例.exe"), Some("C:\\工具\\示例.exe".into()));
        assert_eq!(aumid_exe("NotifyIconGeneratedAumid_C:\\foo.exe"), None);
        assert_eq!(aumid_exe("NotifyIconGeneratedAumid_123!App"), None);
        assert_eq!(aumid_exe("NotifyIconGeneratedAumid_123\\..\\foo"), None);

        // 校验本地 exe 路径规则
        assert!(crate::config::local_exe_path("D:\\Tools\\demo.exe"));
        assert!(crate::config::local_exe_path("C:\\工具\\示例.exe"));
        assert!(!crate::config::local_exe_path("runas:C:\\a.exe"));
        assert!(!crate::config::local_exe_path("foo:\\bar.exe"));
        assert!(!crate::config::local_exe_path("C:rel.exe"));
        assert!(!crate::config::local_exe_path("\\\\srv\\share\\a.exe"));
        assert!(!crate::config::local_exe_path("D:\\a.bat"));
        assert!(!crate::config::local_exe_path("D:\\a.exe\" --x"));

        let lookup = |g: &str| g.eq_ignore_ascii_case("{6D809377-6AF0-444B-8957-A3773F02200E}").then(|| "C:\\Program Files\\".to_string());
        assert_eq!(expand_known_folder("D:\\Tools\\demo.exe", lookup), "D:\\Tools\\demo.exe");
        assert_eq!(
            expand_known_folder("{6D809377-6AF0-444B-8957-A3773F02200E}\\App\\demo.exe", lookup),
            "C:\\Program Files\\App\\demo.exe"
        );
        assert_eq!(
            expand_known_folder("{6D809377-6AF0-444B-8957-A3773F02200E}/App/demo.exe", lookup),
            "C:\\Program Files\\App\\demo.exe"
        );
        assert_eq!(
            expand_known_folder("{00000000-0000-0000-0000-000000000000}\\App\\demo.exe", lookup),
            "{00000000-0000-0000-0000-000000000000}\\App\\demo.exe"
        );
    }

    #[test]
    fn notify_icon_ui_does_not_wait_for_a_slow_lookup() {
        let cache = std::sync::Mutex::new(NotifyIconCache::new());
        let t = std::time::Instant::now();
        let old = r"C:\Tools\old.exe";
        let new = r"C:\Tools\new.exe";
        assert!(refresh_notify_icon_with(&cache, "7", || t, |_| Some(old.into())));
        let later = t + NOTIFY_ICON_HIT_TTL;
        assert_eq!(cache.lock().unwrap().cached("7", later, || true).as_deref(), Some(old));
        std::thread::scope(|scope| {
            let (started, wait) = std::sync::mpsc::channel();
            let (resume, paused) = std::sync::mpsc::channel();
            let shared = &cache;
            let worker = scope.spawn(move || refresh_notify_icon_with(shared, "7", || later, |_| {
                started.send(()).unwrap();
                paused.recv().unwrap();
                Some(new.into())
            }));
            wait.recv().unwrap();
            // 后台还在等系统返回，重画仍能立刻读到旧值，也不会反复入队。
            let shown = cache.try_lock().unwrap().cached("7", later, || panic!("duplicate refresh"));
            assert_eq!(shown.as_deref(), Some(old));
            resume.send(()).unwrap();
            assert!(worker.join().unwrap());
        });
        let mut c = cache.lock().unwrap();
        assert!(c.pending.is_empty());
        assert_eq!(c.cached("7", later, || panic!("fresh")).as_deref(), Some(new));
    }

    #[test]
    fn notify_icon_refresh_retries_after_queue_failure_and_negative_ttl() {
        let cache = std::sync::Mutex::new(NotifyIconCache::new());
        let t = std::time::Instant::now();
        assert_eq!(cache.lock().unwrap().cached("9", t, || false), None);
        assert!(cache.lock().unwrap().pending.is_empty());
        assert_eq!(cache.lock().unwrap().cached("9", t, || true), None);
        assert!(cache.lock().unwrap().pending.contains("9"));
        assert!(!refresh_notify_icon_with(&cache, "9", || t, |_| None));
        let mut c = cache.lock().unwrap();
        assert_eq!(c.cached("9", t, || panic!("negative cache")), None);
        assert_eq!(c.cached("9", t + NOTIFY_ICON_MISS_TTL, || true), None);
        assert!(c.pending.contains("9"));
    }

    #[test]
    fn notify_icon_cache_expires_and_refreshes() {
        let cache = std::sync::Mutex::new(NotifyIconCache::new());
        let t0 = std::time::Instant::now();
        let clock = std::cell::Cell::new(t0);
        let mut calls = 0usize;

        // 首次解析失败：短 TTL 内命中缓存，过期后重新查询并恢复成功
        assert_eq!(resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; None }), None);
        assert_eq!(calls, 1);
        clock.set(t0 + std::time::Duration::from_millis(500));
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v1.exe".into()) }),
            None
        );
        assert_eq!(calls, 1);
        let t1 = t0 + NOTIFY_ICON_MISS_TTL;
        clock.set(t1);
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v1.exe".into()) }),
            Some("D:\\Tools\\v1.exe".into())
        );
        assert_eq!(calls, 2);

        // 命中成功：短 TTL 内复用，过期后自动刷新为新路径
        clock.set(t1 + std::time::Duration::from_secs(2));
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v2.exe".into()) }),
            Some("D:\\Tools\\v1.exe".into())
        );
        assert_eq!(calls, 2);
        let t2 = t1 + NOTIFY_ICON_HIT_TTL;
        clock.set(t2);
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v2.exe".into()) }),
            Some("D:\\Tools\\v2.exe".into())
        );
        assert_eq!(calls, 3);

        // 强制刷新绕过未过期旧缓存并写回新结果
        clock.set(t2 + std::time::Duration::from_millis(100));
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", true, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v3.exe".into()) }),
            Some("D:\\Tools\\v3.exe".into())
        );
        assert_eq!(calls, 4);
        clock.set(t2 + std::time::Duration::from_millis(200));
        assert_eq!(
            resolve_notify_icon_with(&cache, "100", false, || clock.get(), |_| { calls += 1; Some("D:\\Tools\\v4.exe".into()) }),
            Some("D:\\Tools\\v3.exe".into())
        );
        assert_eq!(calls, 4);

        // 并发乱序写回：较早发起的慢查询不得覆盖较晚发起的新结果
        let t3 = t2 + std::time::Duration::from_secs(1);
        let slow_seq = cache.lock().unwrap().begin("200", false, t3).unwrap_err();
        let fast_seq = cache.lock().unwrap().begin("200", true, t3).unwrap_err();
        cache.lock().unwrap().finish("200", Some("D:\\Tools\\new.exe".into()), t3, fast_seq);
        cache.lock().unwrap().finish("200", Some("D:\\Tools\\stale.exe".into()), t3, slow_seq);
        assert_eq!(
            resolve_notify_icon_with(&cache, "200", false, || t3, |_| panic!("should hit cache")),
            Some("D:\\Tools\\new.exe".into())
        );

        // Case 1：满容量且 seq < max_live 时不清空未过期条目，同时不落表旧值并抬升 floor
        let cap_cache = std::sync::Mutex::new(NotifyIconCache::new());
        for i in 0..(NOTIFY_ICON_CACHE_CAP - 1) {
            let k = format!("k{i}");
            let s = cap_cache.lock().unwrap().begin(&k, false, t3).unwrap_err();
            cap_cache.lock().unwrap().finish(&k, Some(format!("D:\\Tools\\{i}.exe")), t3, s);
        }
        let seq_y_old = cap_cache.lock().unwrap().begin("Y", false, t3).unwrap_err();
        let seq_y_new = cap_cache.lock().unwrap().begin("Y", true, t3).unwrap_err();
        let seq_x = cap_cache.lock().unwrap().begin("X", false, t3).unwrap_err();
        cap_cache.lock().unwrap().finish("X", Some("D:\\Tools\\x.exe".into()), t3, seq_x);
        cap_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\old.exe".into()), t3, seq_y_old);
        cap_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\new.exe".into()), t3, seq_y_new);
        assert_eq!(
            resolve_notify_icon_with(&cap_cache, "X", false, || t3, |_| panic!("X should stay cached")),
            Some("D:\\Tools\\x.exe".into())
        );
        assert_eq!(
            resolve_notify_icon_with(&cap_cache, "Y", false, || t3, |_| Some("D:\\Tools\\fresh.exe".into())),
            Some("D:\\Tools\\fresh.exe".into())
        );

        // Case 2：满容量且 seq_z > max_live 触发 clear() 后，更早的旧查询被 floor 拦截
        let clr_cache = std::sync::Mutex::new(NotifyIconCache::new());
        for i in 0..(NOTIFY_ICON_CACHE_CAP - 1) {
            let k = format!("c{i}");
            let s = clr_cache.lock().unwrap().begin(&k, false, t3).unwrap_err();
            clr_cache.lock().unwrap().finish(&k, Some(format!("D:\\Tools\\{i}.exe")), t3, s);
        }
        let c_x_old = clr_cache.lock().unwrap().begin("X", false, t3).unwrap_err();
        let c_x_new = clr_cache.lock().unwrap().begin("X", true, t3).unwrap_err();
        let c_z = clr_cache.lock().unwrap().begin("Z", false, t3).unwrap_err();
        clr_cache.lock().unwrap().finish("X", Some("D:\\Tools\\x_new.exe".into()), t3, c_x_new);
        clr_cache.lock().unwrap().finish("Z", Some("D:\\Tools\\z.exe".into()), t3, c_z);
        clr_cache.lock().unwrap().finish("X", Some("D:\\Tools\\x_stale.exe".into()), t3, c_x_old);
        assert_eq!(
            resolve_notify_icon_with(&clr_cache, "Z", false, || t3, |_| panic!("Z should hit cache")),
            Some("D:\\Tools\\z.exe".into())
        );
        assert_eq!(
            resolve_notify_icon_with(&clr_cache, "X", false, || t3, |_| Some("D:\\Tools\\x_fresh.exe".into())),
            Some("D:\\Tools\\x_fresh.exe".into())
        );

        // Case 3：retain() 回收更高序号的过期条目抬升 floor 后，重检 seq < floor 拒绝 Y_old 落表
        let ret_cache = std::sync::Mutex::new(NotifyIconCache::new());
        for i in 0..(NOTIFY_ICON_CACHE_CAP - 1) {
            let k = format!("r{i}");
            let s = ret_cache.lock().unwrap().begin(&k, false, t3).unwrap_err();
            ret_cache.lock().unwrap().finish(&k, Some(format!("D:\\Tools\\{i}.exe")), t3, s);
        }
        let r_y_old = ret_cache.lock().unwrap().begin("Y", false, t3).unwrap_err();
        let r_y_new = ret_cache.lock().unwrap().begin("Y", true, t3).unwrap_err();
        let r_x = ret_cache.lock().unwrap().begin("X", false, t3).unwrap_err();
        ret_cache.lock().unwrap().finish("X", None, t3, r_x);
        let t4 = t3 + NOTIFY_ICON_MISS_TTL;
        ret_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\old.exe".into()), t4, r_y_old);
        ret_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\new.exe".into()), t4, r_y_new);
        assert_eq!(
            resolve_notify_icon_with(&ret_cache, "Y", false, || t4, |_| Some("D:\\Tools\\fresh.exe".into())),
            Some("D:\\Tools\\fresh.exe".into())
        );

        // Case 4：已存在槽位不受无关条目抬升的 floor 影响，仍按自身 prev 就地更新
        let slot_cache = std::sync::Mutex::new(NotifyIconCache::new());
        for i in 0..(NOTIFY_ICON_CACHE_CAP - 2) {
            let k = format!("s{i}");
            let s = slot_cache.lock().unwrap().begin(&k, false, t3).unwrap_err();
            slot_cache.lock().unwrap().finish(&k, Some(format!("D:\\Tools\\{i}.exe")), t3, s);
        }
        let s_y_old = slot_cache.lock().unwrap().begin("Y", false, t3).unwrap_err();
        let s_y_new = slot_cache.lock().unwrap().begin("Y", true, t3).unwrap_err();
        let s_x = slot_cache.lock().unwrap().begin("X", false, t3).unwrap_err();
        let s_w = slot_cache.lock().unwrap().begin("W", false, t3).unwrap_err();
        slot_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\old.exe".into()), t3, s_y_old);
        slot_cache.lock().unwrap().finish("X", None, t3, s_x);
        slot_cache.lock().unwrap().finish("W", Some("D:\\Tools\\w.exe".into()), t4, s_w);
        slot_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\new.exe".into()), t4, s_y_new);
        assert_eq!(
            resolve_notify_icon_with(&slot_cache, "Y", false, || t4, |_| panic!("Y should hit updated slot")),
            Some("D:\\Tools\\new.exe".into())
        );

        // Case 5：被 max_live 挡下的 Y_new 仍抬升 floor，后续即便有无关条目过期也能拦住更旧的 Y_old
        let drop_cache = std::sync::Mutex::new(NotifyIconCache::new());
        let d_miss = drop_cache.lock().unwrap().begin("m0", false, t3).unwrap_err();
        drop_cache.lock().unwrap().finish("m0", None, t3, d_miss);
        for i in 0..(NOTIFY_ICON_CACHE_CAP - 2) {
            let k = format!("d{i}");
            let s = drop_cache.lock().unwrap().begin(&k, false, t3).unwrap_err();
            drop_cache.lock().unwrap().finish(&k, Some(format!("D:\\Tools\\{i}.exe")), t3, s);
        }
        let d_y_old = drop_cache.lock().unwrap().begin("Y", false, t3).unwrap_err();
        let d_y_new = drop_cache.lock().unwrap().begin("Y", true, t3).unwrap_err();
        let d_x = drop_cache.lock().unwrap().begin("X", false, t3).unwrap_err();
        drop_cache.lock().unwrap().finish("X", Some("D:\\Tools\\x.exe".into()), t3, d_x);
        drop_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\new.exe".into()), t3, d_y_new);
        drop_cache.lock().unwrap().finish("Y", Some("D:\\Tools\\old.exe".into()), t4, d_y_old);
        assert_eq!(
            resolve_notify_icon_with(&drop_cache, "Y", false, || t4, |_| Some("D:\\Tools\\fresh.exe".into())),
            Some("D:\\Tools\\fresh.exe".into())
        );
    }

    #[test]
    fn notify_icon_reg_utf16_retry_and_bounds() {
        // 栈缓冲快速路径（含中文）只需一次读取
        let mut calls = 0usize;
        let short = "C:\\工具\\示例.exe";
        let got = read_reg_utf16_with(|buf, len| {
            calls += 1;
            let w: Vec<u16> = short.encode_utf16().chain([0]).collect();
            buf[..w.len()].copy_from_slice(&w);
            *len = (w.len() * 2) as u32;
            ERROR_SUCCESS
        });
        assert_eq!(got.as_deref(), Some(short));
        assert_eq!(calls, 1);

        // 超过 520 字符返回 ERROR_MORE_DATA，按需求长度重读并以第二次返回的实际字节数解码
        let long = format!("C:\\{}\\{}.exe", "dir_".repeat(140), "app");
        let long_w: Vec<u16> = long.encode_utf16().chain([0]).collect();
        assert!(long_w.len() > 520);
        calls = 0;
        let got_long = read_reg_utf16_with(|buf, len| {
            calls += 1;
            if calls == 1 {
                *len = ((long_w.len() + 8) * 2) as u32;
                return ERROR_MORE_DATA;
            }
            buf.fill('X' as u16);
            buf[..long_w.len()].copy_from_slice(&long_w);
            *len = (long_w.len() * 2) as u32;
            ERROR_SUCCESS
        });
        assert_eq!(got_long.as_deref(), Some(long.as_str()));
        assert_eq!(calls, 2);

        // 超过上限直接有界失败，不再重试分配
        calls = 0;
        let got_huge = read_reg_utf16_with(|_, len| {
            calls += 1;
            *len = ((NOTIFY_ICON_MAX_CHARS + 16) * 2) as u32;
            ERROR_MORE_DATA
        });
        assert_eq!(got_huge, None);
        assert_eq!(calls, 1);

        // 其他错误码不触发重试
        calls = 0;
        let got_err = read_reg_utf16_with(|_, _| {
            calls += 1;
            ERROR_FILE_NOT_FOUND
        });
        assert_eq!(got_err, None);
        assert_eq!(calls, 1);
    }

    #[test]
    fn clip_image_png_and_zero_alpha_dib_roundtrip() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let mut bgra = vec![0u8; 32 * 16 * 4];
        for px in bgra.as_chunks_mut::<4>().0 { px.copy_from_slice(&[0xFF, 0x84, 0x0A, 0xFF]); }
        let png = encode_png_from_bgra(32, 16, &bgra).expect("png encode");
        let img1 = decode_png_owned(png.clone()).expect("png decode");
        assert_eq!((img1.w, img1.h), (32, 16));
        assert_eq!((img1.thumb_w, img1.thumb_h), (32, 16));
        // 模拟 GDI BitBlt 32 位 BI_RGB 全零 Alpha 剪贴板 DIB，修复后应恢复为不透明并与原图一致
        let mut zero_alpha = bgra.clone();
        for px in zero_alpha.as_chunks_mut::<4>().0 { px[3] = 0; }
        let dib = bgra_to_dib(32, 16, &zero_alpha).expect("dib build");
        let img2 = decode_dib_owned(dib, HISTORY_PNG_LIMIT).expect("dib decode");
        assert_eq!((img2.w, img2.h), (32, 16));
        assert_eq!(img2.hash, img1.hash);
        assert!(img2.thumb_px.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        // 等比缩放拟合预览尺寸
        let (fw, fh, fpx) = decode_png_fit(&img1.png, 16, 16).expect("fit decode");
        assert_eq!((fw, fh), (16, 8));
        assert_eq!(fpx.len(), (fw * fh * 4) as usize);
        // GlobalSize 尾部零填充在 PNG IEND 后应被精确截断
        let mut padded = png.clone();
        padded.extend_from_slice(&[0u8; 64]);
        assert_eq!(png_length(&padded), Some(png.len()));
        let img3 = decode_png_owned(padded).expect("padded png decode");
        assert_eq!(img3.png.len(), png.len());
        // BITMAPINFOHEADER + BI_BITFIELDS (12B 掩码) + 16 色调色板 (64B) 偏移应独立累加到 14+40+12+64=130
        let mut bf = vec![0u8; 40 + 12 + 64 + 16];
        bf[0..4].copy_from_slice(&40u32.to_le_bytes());
        bf[4..8].copy_from_slice(&2i32.to_le_bytes());
        bf[8..12].copy_from_slice(&2i32.to_le_bytes());
        bf[12..14].copy_from_slice(&1u16.to_le_bytes());
        bf[14..16].copy_from_slice(&32u16.to_le_bytes());
        bf[16..20].copy_from_slice(&3u32.to_le_bytes());
        bf[32..36].copy_from_slice(&16u32.to_le_bytes());
        let (bmp_bf, fix_bf) = dib_to_bmp(&bf).expect("bitfields+palette dib");
        assert!(!fix_bf);
        assert_eq!(u32::from_le_bytes(bmp_bf[10..14].try_into().unwrap()), 130);
    }

    #[cfg(test)]
    static SEQ_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn shared_seq_decoder_deduplicates_concurrent_and_repeat_reads() {
        use std::sync::{atomic::{AtomicUsize, Ordering}, Arc, Barrier};
        let _serial = SEQ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_shared_clip_image_cache();
        let read_calls = Arc::new(AtomicUsize::new(0));
        let decode_calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Barrier::new(2));
        let seq = 0x51A0_0001u32;
        let mk_raw = |tag: u8| Arc::new(RawClipImgData::new(
            vec![RawImgCand::Png(vec![tag; 16])],
            0,
            false,
            false,
            16,
        ));
        let mk = |tag: u8| ClipImg {
            hash: tag as u64,
            w: 64,
            h: 32,
            png: Arc::new(vec![tag; 16]),
            thumb_w: 64,
            thumb_h: 32,
            thumb_px: Arc::new(vec![tag; 64 * 32 * 4]),
        };
        let (rc1, dc1, b1) = (Arc::clone(&read_calls), Arc::clone(&decode_calls), Arc::clone(&started));
        let t1 = std::thread::spawn(move || {
            shared_decode_for_seq_with(
                seq,
                None,
                || true,
                || {
                    rc1.fetch_add(1, Ordering::SeqCst);
                    ReadRawOutcome::Data(mk_raw(7))
                },
                |_| {
                    dc1.fetch_add(1, Ordering::SeqCst);
                    b1.wait();
                    std::thread::sleep(std::time::Duration::from_millis(25));
                    DecodeOutcome::Decoded(mk(7))
                },
            )
        });
        started.wait();
        let r2 = shared_decode_for_seq_with(
            seq,
            None,
            || true,
            || { read_calls.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::Data(mk_raw(9)) },
            |_| { decode_calls.fetch_add(1, Ordering::SeqCst); DecodeOutcome::Decoded(mk(9)) },
        ).expect("concurrent hit");
        let r1 = t1.join().unwrap().expect("leader result");
        let r3 = shared_decode_for_seq_with(
            seq,
            None,
            || true,
            || { read_calls.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::Data(mk_raw(11)) },
            |_| { decode_calls.fetch_add(1, Ordering::SeqCst); DecodeOutcome::Decoded(mk(11)) },
        ).expect("repeat cache hit");
        assert_eq!(read_calls.load(Ordering::SeqCst), 1);
        assert_eq!(decode_calls.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&r1.png, &r2.png) && Arc::ptr_eq(&r1.png, &r3.png));
        assert!(Arc::ptr_eq(&r1.thumb_px, &r2.thumb_px));
        // 新序号保留在两槽缓存中并读取解码一次
        let r4 = shared_decode_for_seq_with(
            seq + 1,
            None,
            || true,
            || { read_calls.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::Data(mk_raw(22)) },
            |_| { decode_calls.fetch_add(1, Ordering::SeqCst); DecodeOutcome::Decoded(mk(22)) },
        ).expect("next seq");
        assert_eq!(read_calls.load(Ordering::SeqCst), 2);
        assert_eq!(decode_calls.load(Ordering::SeqCst), 2);
        assert_eq!(r4.hash, 22);
        clear_shared_clip_image_cache();
        // 清空缓存后同一序号会重新读取解码
        let _ = shared_decode_for_seq_with(
            seq + 1,
            None,
            || true,
            || { read_calls.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::Data(mk_raw(33)) },
            |_| { decode_calls.fetch_add(1, Ordering::SeqCst); DecodeOutcome::Decoded(mk(33)) },
        ).expect("after clear");
        assert_eq!(read_calls.load(Ordering::SeqCst), 3);
        assert_eq!(decode_calls.load(Ordering::SeqCst), 3);
        clear_shared_clip_image_cache();
    }

    #[test]
    fn shared_seq_invalidated_waiter_does_not_reload_or_cache() {
        use std::sync::{atomic::{AtomicBool, AtomicUsize, Ordering}, Arc, Barrier};
        let _serial = SEQ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_shared_clip_image_cache();
        let seq = 0x51A0_0020u32;
        let mk_raw = |tag: u8| Arc::new(RawClipImgData::new(
            vec![RawImgCand::Png(vec![tag; 8])],
            0,
            false,
            false,
            8,
        ));
        let mk = |tag: u8| ClipImg {
            hash: tag as u64,
            w: 4,
            h: 4,
            png: Arc::new(vec![tag; 8]),
            thumb_w: 4,
            thumb_h: 4,
            thumb_px: Arc::new(vec![tag; 4 * 4 * 4]),
        };
        // 情况 A：leader 与 waiter 同时失效且缓存被清空，waiter 唤醒后不能重读，缓存必须为空
        let calls = Arc::new(AtomicUsize::new(0));
        let valid1 = Arc::new(AtomicBool::new(true));
        let valid2 = Arc::new(AtomicBool::new(true));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (c1, v1, e1, rel1) = (Arc::clone(&calls), Arc::clone(&valid1), Arc::clone(&entered), Arc::clone(&release));
        let t1 = std::thread::spawn(move || {
            shared_decode_for_seq_with(
                seq,
                None,
                || v1.load(Ordering::SeqCst),
                || ReadRawOutcome::Data(mk_raw(1)),
                |_| {
                    c1.fetch_add(1, Ordering::SeqCst);
                    e1.wait();
                    rel1.wait();
                    DecodeOutcome::Decoded(mk(1))
                },
            )
        });
        entered.wait();
        let (c2, v2) = (Arc::clone(&calls), Arc::clone(&valid2));
        let t2 = std::thread::spawn(move || {
            shared_decode_for_seq_with(
                seq,
                None,
                || v2.load(Ordering::SeqCst),
                || { c2.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::Data(mk_raw(2)) },
                |_| { c2.fetch_add(1, Ordering::SeqCst); DecodeOutcome::Decoded(mk(2)) },
            )
        });
        std::thread::sleep(std::time::Duration::from_millis(15));
        valid1.store(false, Ordering::SeqCst);
        valid2.store(false, Ordering::SeqCst);
        clear_shared_clip_image_cache();
        release.wait();
        assert!(t1.join().unwrap().is_none());
        assert!(t2.join().unwrap().is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(SEQ_IMG_CACHE.0.lock().unwrap().is_empty());

        // 情况 B：screenshot offer 发起解码后因 seq 变化失效，history 已借得独立 Arc<RawClipImgData> 仍可无重读完成解码
        let offer_valid = Arc::new(AtomicBool::new(true));
        let hist_reads = Arc::new(AtomicUsize::new(0));
        let offer_entered = Arc::new(Barrier::new(2));
        let offer_release = Arc::new(Barrier::new(2));
        let (ov, oe, orl) = (Arc::clone(&offer_valid), Arc::clone(&offer_entered), Arc::clone(&offer_release));
        let tb1 = std::thread::spawn(move || {
            shared_decode_for_seq_with(
                seq + 1,
                None,
                || ov.load(Ordering::SeqCst),
                || ReadRawOutcome::Data(mk_raw(10)),
                |_| { oe.wait(); orl.wait(); DecodeOutcome::Decoded(mk(10)) },
            )
        });
        offer_entered.wait();
        let hr = Arc::clone(&hist_reads);
        let acquired = acquire_raw_for_seq_with(seq + 1, &|| true, || {
            hr.fetch_add(1, Ordering::SeqCst);
            ReadRawOutcome::TransientMiss
        });
        let hist_raw = match acquired {
            AcquireRaw::Raw(r) => r,
            _ => panic!("expected shared raw arc while offer is decoding"),
        };
        assert_eq!(hist_reads.load(Ordering::SeqCst), 0);
        offer_valid.store(false, Ordering::SeqCst);
        offer_release.wait();
        assert!(tb1.join().unwrap().is_none());
        let got_hist = shared_decode_for_seq_with(
            seq + 1,
            Some(hist_raw),
            || true,
            || { hist_reads.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::TransientMiss },
            |_| DecodeOutcome::Decoded(mk(20)),
        ).expect("history completes with cloned raw arc");
        assert_eq!(got_hist.hash, 20);
        assert_eq!(hist_reads.load(Ordering::SeqCst), 0);

        // 情况 C：瞬时读取失败与瞬时解码回退失败均不写入负缓存，后续仍可重试成功
        let miss = acquire_raw_for_seq_with(seq + 2, &|| true, || ReadRawOutcome::TransientMiss);
        assert!(matches!(miss, AcquireRaw::CancelledOrTransient));
        let retry = acquire_raw_for_seq_with(seq + 2, &|| true, || ReadRawOutcome::Data(mk_raw(30)));
        assert!(matches!(retry, AcquireRaw::Raw(_)));
        let tfail = shared_decode_for_seq_with(
            seq + 2,
            None,
            || true,
            || ReadRawOutcome::TransientMiss,
            |_| DecodeOutcome::TransientFail,
        );
        assert!(tfail.is_none());
        let retry_dec = shared_decode_for_seq_with(
            seq + 2,
            None,
            || true,
            || ReadRawOutcome::Data(mk_raw(30)),
            |_| DecodeOutcome::Decoded(mk(31)),
        ).expect("retry after transient decode fail");
        assert_eq!(retry_dec.hash, 31);
        clear_shared_clip_image_cache();

        // 必须等第二个线程确实登记为等待者后再释放读取线程。固定休眠在高负载下会错过交接。
        let wait_for_reader = |seq: u32| {
            let start = std::time::Instant::now();
            while !SEQ_IMG_CACHE.0.lock().unwrap().iter().any(|(s, state)|
                *s == seq && matches!(state, SeqImgState::Reading(_, n) if *n > 0))
            {
                assert!(start.elapsed().as_secs() < 5, "no waiter for clipboard sequence {seq}");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        // 情况 D：Reading 阶段 leader 失效时，已注册的 valid waiter 通过 Handoff 接管原始字节且不重读；双失效不残留缓存
        let h_valid = Arc::new(AtomicBool::new(true));
        let h_entered = Arc::new(Barrier::new(2));
        let h_release = Arc::new(Barrier::new(2));
        let h_reads = Arc::new(AtomicUsize::new(0));
        let (hv, he, hr2, hcnt) = (Arc::clone(&h_valid), Arc::clone(&h_entered), Arc::clone(&h_release), Arc::clone(&h_reads));
        let th1 = std::thread::spawn(move || {
            acquire_raw_for_seq_with(seq + 3, &|| hv.load(Ordering::SeqCst), || {
                hcnt.fetch_add(1, Ordering::SeqCst);
                he.wait();
                hr2.wait();
                ReadRawOutcome::Data(mk_raw(44))
            })
        });
        h_entered.wait();
        let hcnt2 = Arc::clone(&h_reads);
        let th2 = std::thread::spawn(move || {
            acquire_raw_for_seq_with(seq + 3, &|| true, || {
                hcnt2.fetch_add(1, Ordering::SeqCst);
                ReadRawOutcome::TransientMiss
            })
        });
        wait_for_reader(seq + 3);
        h_valid.store(false, Ordering::SeqCst);
        h_release.wait();
        assert!(matches!(th1.join().unwrap(), AcquireRaw::CancelledOrTransient));
        assert!(matches!(th2.join().unwrap(), AcquireRaw::Raw(_)));
        assert_eq!(h_reads.load(Ordering::SeqCst), 1);
        clear_shared_clip_image_cache();

        // 情况 D2 (Astra 4a)：leader 在 Reading 阶段 valid_now=true，但仍有已注册 waiter 时须经由 Handoff，
        // 即使 leader 随后在解码阶段失效，waiter 仍凭自己的 Arc 无重读完成解码
        let d2_leader_valid = Arc::new(AtomicBool::new(true));
        let d2_entered = Arc::new(Barrier::new(2));
        let d2_release = Arc::new(Barrier::new(2));
        let d2_reads = Arc::new(AtomicUsize::new(0));
        let (lv, le, lr, lrc) = (Arc::clone(&d2_leader_valid), Arc::clone(&d2_entered), Arc::clone(&d2_release), Arc::clone(&d2_reads));
        let td1 = std::thread::spawn(move || {
            acquire_raw_for_seq_with(seq + 4, &|| lv.load(Ordering::SeqCst), || {
                lrc.fetch_add(1, Ordering::SeqCst);
                le.wait();
                lr.wait();
                ReadRawOutcome::Data(mk_raw(55))
            })
        });
        d2_entered.wait();
        let lrc2 = Arc::clone(&d2_reads);
        let td2 = std::thread::spawn(move || {
            acquire_raw_for_seq_with(seq + 4, &|| true, || {
                lrc2.fetch_add(1, Ordering::SeqCst);
                ReadRawOutcome::TransientMiss
            })
        });
        wait_for_reader(seq + 4);
        d2_release.wait();
        let leader_raw = match td1.join().unwrap() {
            AcquireRaw::Raw(r) => r,
            _ => panic!("expected leader raw"),
        };
        let waiter_raw = match td2.join().unwrap() {
            AcquireRaw::Raw(r) => r,
            _ => panic!("expected waiter raw via handoff"),
        };
        assert_eq!(d2_reads.load(Ordering::SeqCst), 1);
        assert!(Arc::ptr_eq(&leader_raw, &waiter_raw));
        d2_leader_valid.store(false, Ordering::SeqCst);
        let got_waiter = shared_decode_for_seq_with(
            seq + 4,
            Some(waiter_raw),
            || true,
            || { d2_reads.fetch_add(1, Ordering::SeqCst); ReadRawOutcome::TransientMiss },
            |_| DecodeOutcome::Decoded(mk(55)),
        ).expect("waiter completes despite invalidated leader");
        assert_eq!(got_waiter.hash, 55);
        assert_eq!(d2_reads.load(Ordering::SeqCst), 1);
        clear_shared_clip_image_cache();

        // 情况 E：parse_dib_header 应拒绝仅含文件头的截断未压缩 DIBV5
        let mut trunc_v5 = vec![0u8; 124];
        trunc_v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        trunc_v5[4..8].copy_from_slice(&4i32.to_le_bytes());
        trunc_v5[8..12].copy_from_slice(&4i32.to_le_bytes());
        trunc_v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        trunc_v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        assert!(parse_dib_header(&trunc_v5).is_none());
        let good_dib = bgra_to_dib(2, 2, &[0xFFu8; 2 * 2 * 4]).expect("good dib");
        assert!(parse_dib_header(&good_dib).is_some());

        // 情况 F：bump_clip_hist_gen 与 clear_clip_img_tasks 均作废 COPY_IMG_GEN、CLIP_IMG_HIST_GEN 并清空 FAILED_CLIP_IMG
        let gen0 = COPY_IMG_GEN.load(Ordering::SeqCst);
        let old_img = current_clip_img_gen();
        let failure = || FailedClipImg { copy_gen: gen0, post_seq: clip_seq(), png: Arc::new(vec![1, 2, 3]) };
        *FAILED_CLIP_IMG.lock().unwrap() = Some(failure());
        let _ = bump_clip_hist_gen();
        assert_ne!(COPY_IMG_GEN.load(Ordering::SeqCst), gen0);
        assert_ne!(current_clip_img_gen(), old_img);
        assert!(take_failed_clip_img().is_none());
        // 清空后迟到的失败通知
        *FAILED_CLIP_IMG.lock().unwrap() = Some(failure());
        assert!(take_failed_clip_img().is_none());
        // 仅关闭图片记录开关（clear_clip_img_tasks）不改文字历史代次，但作废在途图片采集代次
        let hist_before = current_clip_hist_gen();
        let img_before = current_clip_img_gen();
        clear_clip_img_tasks();
        assert_eq!(current_clip_hist_gen(), hist_before);
        assert_ne!(current_clip_img_gen(), img_before);

        // 情况 G (Astra #5)：存在瞬时读取失败时，剩余损坏候选不写入负缓存，
        // 且持有同一共享 Arc 的第二并发消费方在剪贴板序号未变时能通过一次有界重读恢复成功
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        clear_shared_clip_image_cache();
        let cur_seq = clip_seq();
        let good_png = encode_png_from_bgra(2, 2, &[0xAAu8; 2 * 2 * 4]).expect("recovery png");
        let trans_raw = Arc::new(RawClipImgData::new(
            vec![RawImgCand::Png(vec![0u8; 8])],
            0,
            false,
            true,
            8,
        ));
        let got_none = shared_decode_for_seq_with(
            cur_seq,
            Some(Arc::clone(&trans_raw)),
            || true,
            || ReadRawOutcome::TransientMiss,
            |raw| decode_raw_clip_img_with_fallback(cur_seq, raw, &|| true),
        );
        assert!(got_none.is_none());
        assert!(SEQ_IMG_CACHE.0.lock().unwrap().is_empty(), "transient PNG read error must not poison negative cache");
        if cur_seq != 0 {
            let mut reread_calls = 0usize;
            let recovered = decode_raw_clip_img_with_reader(cur_seq, &trans_raw, &|| true, |_, _| {
                reread_calls += 1;
                ReadRawOutcome::Data(Arc::new(RawClipImgData::new(
                    vec![RawImgCand::Png(good_png.clone())],
                    0,
                    false,
                    false,
                    good_png.len(),
                )))
            });
            assert_eq!(reread_calls, 1);
            assert!(matches!(recovered, DecodeOutcome::Decoded(ref img) if img.w == 2 && img.h == 2));
        }
    }

    #[test]
    fn decode_clip_candidates_falls_back_from_corrupt_png_to_valid_png_and_dib() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        // 仅含签名与空 IEND 的 20 字节伪 PNG
        let stub_png: Vec<u8> = [
            &b"\x89PNG\r\n\x1a\n"[..],
            &[0, 0, 0, 0],
            b"IEND",
            &[0xAE, 0x42, 0x60, 0x82],
        ].concat();
        assert_eq!(png_length(&stub_png), Some(20));
        assert!(!png_looks_decodable(&stub_png));

        let px = vec![0xFFu8; 4 * 4 * 4];
        let valid_png = encode_png_from_bgra(4, 4, &px).expect("valid png");
        assert!(png_looks_decodable(&valid_png));
        let valid_dib = bgra_to_dib(4, 4, &px).expect("valid dib");

        // 1) 伪 PNG 回退到有效 image/png
        let got_png = decode_candidates_in_order_owned(HISTORY_PNG_LIMIT, vec![
            RawImgCand::Png(stub_png.clone()),
            RawImgCand::Png(valid_png.clone()),
        ]).expect("fallback to valid png");
        assert_eq!((got_png.w, got_png.h), (4, 4));

        // 2) 含合法 IHDR/IDAT/IEND 头但 IDAT 数据损坏的 PNG 回退到有效 CF_DIB
        let mut corrupt_idat = valid_png;
        if let Some(pos) = corrupt_idat.windows(4).position(|w| w == b"IDAT") {
            let idx = pos + 4;
            if idx < corrupt_idat.len() { corrupt_idat[idx] ^= 0xFF; }
        }
        assert!(png_looks_decodable(&corrupt_idat));
        let got_dib = decode_candidates_in_order_owned(HISTORY_PNG_LIMIT, vec![
            RawImgCand::Png(stub_png),
            RawImgCand::Png(corrupt_idat),
            RawImgCand::Dib(valid_dib),
        ]).expect("fallback to valid dib");
        assert_eq!((got_dib.w, got_dib.h), (4, 4));
    }

    #[test]
    fn queued_clip_image_with_preloaded_bytes_survives_clipboard_seq_change() {
        use std::sync::Arc;
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let _serial = SEQ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_shared_clip_image_cache();
        let px = vec![0x80u8; 2 * 2 * 4];
        let png = encode_png_from_bgra(2, 2, &px).expect("png");
        let raw = Arc::new(RawClipImgData::new(
            vec![RawImgCand::Png(png)],
            0,
            false,
            false,
            0,
        ));
        let stale_seq = clip_seq().wrapping_add(0x12345).max(1);
        let img = shared_clip_image_for_hist_job(stale_seq, Some(raw), current_clip_hist_gen(), current_clip_img_gen())
            .expect("preloaded raw survives seq change");
        assert_eq!((img.w, img.h), (2, 2));
        clear_shared_clip_image_cache();

        // 有界队列应同时受条数 (2) 与字节上限 (48 MiB) 约束
        let mk_job = |seq: u32, byte_len: usize| ImgDecodeJob {
            seq,
            order: seq as u64,
            hist_gen: 1,
            img_gen: 1,
            ui: 0,
            raw: Some(Arc::new(RawClipImgData::new(vec![], 0, false, false, byte_len))),
        };
        let mut q = std::collections::VecDeque::new();
        assert!(!push_img_decode_job_to(&mut q, mk_job(99, CLIP_IMG_SINGLE_JOB_CAP + 1)));
        assert!(q.is_empty());
        assert!(push_img_decode_job_to(&mut q, mk_job(1, 30 << 20)));
        assert!(push_img_decode_job_to(&mut q, mk_job(2, 30 << 20)));
        assert_eq!(q.iter().map(|j| j.seq).collect::<Vec<_>>(), vec![2]);
        assert!(push_img_decode_job_to(&mut q, mk_job(3, 10 << 20)));
        assert!(push_img_decode_job_to(&mut q, mk_job(4, 10 << 20)));
        assert_eq!(q.iter().map(|j| j.seq).collect::<Vec<_>>(), vec![3, 4]);
    }

    #[test]
    fn large_4k_image_capture_and_copy_back_preserve_exact_dimensions() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let (w, h) = (4096u32, 2160u32);
        // 1) 4096x2160 32bpp DIB（原始像素 33.75 MiB > 旧 32 MiB 误判阈值）：捕获与回写均保持 1:1 原图尺寸
        let mut grad = vec![0u8; (w as usize) * (h as usize) * 4];
        for y in 0..h as usize {
            let row = &mut grad[y * (w as usize) * 4..(y + 1) * (w as usize) * 4];
            let v = (y & 0xFF) as u8;
            for p in row.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&[v, 0x40, 0xA0, 0xFF]);
            }
        }
        let dib = bgra_to_dib(w, h, &grad).expect("4k dib");
        let from_dib = decode_dib_owned(dib, HISTORY_PNG_LIMIT).expect("4k dib decode");
        assert_eq!((from_dib.w, from_dib.h), (w, h));
        assert_eq!((from_dib.thumb_w, from_dib.thumb_h), (256, 135));
        let (dw, dh, out_dib) = decode_png_to_dib(from_dib.png.as_slice()).expect("4k dib copy-back");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(i32::from_le_bytes(out_dib[4..8].try_into().unwrap()), w as i32);
        assert_eq!(i32::from_le_bytes(out_dib[8..12].try_into().unwrap()), h as i32);
        assert_eq!(out_dib.len(), 40 + (w as usize) * (h as usize) * 4);
        drop(grad);
        drop(out_dib);

        // 2) 4096x2160 且体积 > 8 MiB（旧 8 MiB 软降采样阈值）的 PNG：完整保留原 PNG 字节与 4096x2160 回写尺寸
        let mut noisy = vec![0xFFu8; (w as usize) * (h as usize) * 4];
        let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
        // 填充约 12 MiB 不可压缩像素行，使 PNG 体积落在 10~15 MiB（> 8 MiB 且 <= 24 MiB）
        for chunk in noisy[..((w as usize) * 800 * 4)].as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let mut b = state.to_le_bytes();
            b[3] = 0xFF;
            b[7] = 0xFF;
            chunk.copy_from_slice(&b);
        }
        let big_png = encode_png_from_bgra(w, h, &noisy).expect("4k >8MiB png encode");
        drop(noisy);
        assert!(big_png.len() > (8 << 20), "expected > 8 MiB png, got {}", big_png.len());
        let expected_len = big_png.len();
        let expected_ptr = big_png.as_ptr();
        let from_png = decode_png_owned(big_png).expect("4k >8MiB png decode");
        assert_eq!((from_png.w, from_png.h), (w, h));
        assert_eq!((from_png.thumb_w, from_png.thumb_h), (256, 135));
        assert_eq!(from_png.png.len(), expected_len);
        assert_eq!(from_png.png.as_ptr(), expected_ptr, "PNG buffer should move into Arc<Vec<u8>> without copying");
        let (pw, ph, out_dib2) = decode_png_to_dib(from_png.png.as_slice()).expect("4k >8MiB copy-back");
        assert_eq!((pw, ph), (w, h));
        assert_eq!(i32::from_le_bytes(out_dib2[4..8].try_into().unwrap()), w as i32);
        assert_eq!(i32::from_le_bytes(out_dib2[8..12].try_into().unwrap()), h as i32);
    }

    #[test]
    fn pending_paste_requires_original_target_and_written_sequence() {
        assert!(PasteTarget::new(0, 1).is_none());
        assert!(PasteTarget::new(7, std::process::id()).is_none());
        let target = PasteTarget::new(7, 123).unwrap();
        assert!(target.matches(7, 123));
        assert!(!target.matches(8, 123));
        assert!(!target.matches(7, 124));
        assert!(paste_is_current(81, 81, 3, 3));
        assert!(!paste_is_current(81, 82, 3, 3));
        assert!(!paste_is_current(81, 81, 3, 4));
        assert!(!paste_is_current(0, 0, 3, 3));
    }

    #[test]
    fn old_image_failure_cannot_replace_a_new_copy() {
        use std::sync::atomic::Ordering::SeqCst;
        let _serial = SEQ_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let failure = || FailedClipImg {
            copy_gen: COPY_IMG_GEN.load(SeqCst),
            post_seq: clip_seq(),
            png: std::sync::Arc::new(vec![42]),
        };
        *FAILED_CLIP_IMG.lock().unwrap() = Some(failure());
        COPY_IMG_GEN.fetch_add(1, SeqCst);
        assert!(take_failed_clip_img().is_none());
        let mut external = failure();
        external.post_seq = external.post_seq.wrapping_add(42);
        *FAILED_CLIP_IMG.lock().unwrap() = Some(external);
        assert!(take_failed_clip_img().is_none());
    }

    #[test]
    fn large_screenshot_is_offered_but_not_saved_to_history() {
        unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
        let (w, h) = (4096u32, 2160u32);
        let mut dib = vec![0u8; 40 + (w * h * 4) as usize];
        dib[0] = 40;
        dib[4..8].copy_from_slice(&w.to_le_bytes());
        dib[8..12].copy_from_slice(&h.to_le_bytes());
        dib[12] = 1;
        dib[14] = 32;
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        for px in dib[40..].chunks_exact_mut(4) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            px.copy_from_slice(&(state as u32).to_le_bytes());
            px[3] = 255;
        }
        let mut raw = RawClipImgData::new(vec![RawImgCand::Dib(dib)], 0, false, false, 0);
        raw.png_limit = OFFER_PNG_LIMIT;
        let DecodeOutcome::Decoded(img) = decode_raw_clip_img_with_fallback(1, &raw, &|| true) else {
            panic!("large DIB must still be available for the screenshot offer");
        };
        assert_eq!((img.w, img.h), (w, h));
        assert!(img.png.len() > HISTORY_PNG_LIMIT);
        assert!(!img.fits_history());
        let png = decode_png_owned(img.png.as_ref().clone()).expect("large PNG offer");
        assert!(!png.fits_history());
    }

    #[test]
    fn self_clip_seq_recorded_only_for_winv_writeback() {
        let prev = LAST_SELF_CLIP_SEQ.swap(0, std::sync::atomic::Ordering::SeqCst);
        record_self_clip_seq(0x1234_5678, false);
        assert!(!is_self_clip_seq(0x1234_5678));
        record_self_clip_seq(0x1234_5679, true);
        assert!(is_self_clip_seq(0x1234_5679));
        LAST_SELF_CLIP_SEQ.store(prev, std::sync::atomic::Ordering::SeqCst);
    }
}
