//! 安装版支持：退出并还原桌面（--restore / --uninstall）、清理自启动与管理员助手，
//! 以及在线更新后同步 Windows「已安装的应用」里的版本号。
//!
//! 与 Inno Setup 脚本的约定：
//! - 仅当前用户安装（HKCU），64 位安装模式，AppId = DeskGlaze
//! - 卸载注册表键为 HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\DeskGlaze_is1
//! - UninstallDisplayName 固定为 DeskGlaze，版本由 DisplayVersion 承载
//! - `--uninstall` 的退出码是这几项相加，0 是全部清理干净：1 程序没有全部退出，2 自启动没删掉，4 管理员助手没删掉（含 UAC 被取消）
use crate::config::log;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const UNINSTALL_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\DeskGlaze_is1");
const OLD_CTL_CLASS: PCWSTR = w!("PerfreeDockCtl");
const MUTEX_CUR: PCWSTR = w!("Local\\DeskGlaze");
const MUTEX_OLD: PCWSTR = w!("Local\\PerfreeDock");

// ---------- 路径规范化 ----------

/// 统一比较用的路径：去 \\?\ 前缀、斜杠统一、去末尾斜杠（保留盘符根 C:\）、转小写
fn norm_path(s: &str) -> String {
    let s = s.trim();
    let mut s = if let Some(u) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{u}")
    } else {
        s.strip_prefix(r"\\?\").unwrap_or(s).to_string()
    };
    s = s.replace('/', "\\");
    while s.ends_with('\\') && !(s.len() == 3 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':') {
        s.pop();
    }
    s.to_lowercase()
}

pub(crate) fn same_path(a: &str, b: &str) -> bool {
    let (a, b) = (norm_path(a), norm_path(b));
    !a.is_empty() && a == b
}

// ---------- 已安装的应用版本号同步 ----------

fn reg_sz(hkey: HKEY, sub: PCWSTR, name: PCWSTR) -> Option<String> {
    let mut b = [0u16; 1024];
    let mut n = size_of_val(&b) as u32;
    unsafe { RegGetValueW(hkey, sub, name, RRF_RT_REG_SZ, None, Some(b.as_mut_ptr() as _), Some(&mut n)) }
        .is_ok()
        .then(|| String::from_utf16_lossy(&b[..n as usize / 2]).trim_end_matches('\0').to_string())
        .filter(|s| !s.is_empty())
}

fn set_sz(k: HKEY, name: PCWSTR, val: &str) -> bool {
    let bytes: Vec<u8> = val.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    unsafe { RegSetValueExW(k, name, None, REG_SZ, Some(&bytes)) }.is_ok()
}

fn set_u32(k: HKEY, name: PCWSTR, val: u32) -> bool {
    let bytes = val.to_le_bytes();
    unsafe { RegSetValueExW(k, name, None, REG_DWORD, Some(&bytes)) }.is_ok()
}

fn install_dir_of(hkey: HKEY, sub: PCWSTR) -> Option<String> {
    reg_sz(hkey, sub, w!("InstallLocation")).or_else(|| reg_sz(hkey, sub, w!("Inno Setup: App Path")))
}

/// 当前程序是不是通过安装版装进来的那一份
pub fn is_installed_exe(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    install_dir_of(HKEY_CURRENT_USER, UNINSTALL_KEY).is_some_and(|loc| same_path(&dir.to_string_lossy(), &loc))
}

fn needs_sync(install_dir: &str, exe: &Path, recorded: Option<&str>, ver: &str) -> bool {
    exe.parent().is_some_and(|d| same_path(&d.to_string_lossy(), install_dir)) && recorded != Some(ver)
}

fn sync_key(k: HKEY, exe: &Path, ver: &str) -> bool {
    let Some(loc) = install_dir_of(k, PCWSTR::null()) else { return false };
    let recorded = reg_sz(k, PCWSTR::null(), w!("DisplayVersion"));
    if !needs_sync(&loc, exe, recorded.as_deref(), ver) { return false; }
    // 先写数字版本字段，全部成功后再提交 DisplayVersion，避免中途失败后不再重试
    if let Some((maj, min, _)) = crate::update::ver(ver) {
        if !set_u32(k, w!("MajorVersion"), maj)
            || !set_u32(k, w!("MinorVersion"), min)
            || !set_u32(k, w!("VersionMajor"), maj)
            || !set_u32(k, w!("VersionMinor"), min)
        {
            return false;
        }
    }
    set_sz(k, w!("DisplayVersion"), ver)
}

/// 在线更新后启动时，把安装版登记的 DisplayVersion 同步成当前版本。
/// 便携版、开发版或安装键不存在时什么也不写。
pub fn sync_version() {
    if cfg!(feature = "shot") { return; }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut k = HKEY::default();
    // 只打开已存在的键，绝不新建
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, UNINSTALL_KEY, None, KEY_QUERY_VALUE | KEY_SET_VALUE, &mut k) }.is_err() {
        return;
    }
    let ver = env!("CARGO_PKG_VERSION");
    let updated = sync_key(k, &exe, ver);
    unsafe { let _ = RegCloseKey(k); }
    if updated { log(&format!("已同步安装版本号: {ver}")); }
}

// ---------- 退出并还原 ----------

fn ctl_windows(class: PCWSTR) -> Vec<(HWND, u32)> {
    let me = std::process::id();
    let (mut v, mut after) = (vec![], None);
    for _ in 0..64 {
        let Ok(h) = (unsafe { FindWindowExW(None, after, class, w!("main")) }) else { break };
        if h.0.is_null() { break; }
        let pid = crate::taskbar::pid_of(h);
        if pid != 0 && pid != me { v.push((h, pid)); }
        after = Some(h);
    }
    v
}

fn main_windows() -> Vec<(HWND, u32)> {
    let mut v = ctl_windows(crate::CTL_CLASS);
    v.extend(ctl_windows(OLD_CTL_CLASS));
    v
}

/// 只有与当前程序同路径，或文件名明确属于 DeskGlaze / Perfree Dock 的进程，才纳入目标扫描与强杀范围
fn is_known_exe(p: &Path, me: Option<&Path>) -> bool {
    if me.is_some_and(|m| same_path(&p.to_string_lossy(), &m.to_string_lossy())) {
        return true;
    }
    let Some(name) = p.file_name().and_then(|n| n.to_str()) else { return false };
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".exe")
        && (lower.starts_with("deskglaze") || lower.starts_with("perfreedock") || lower.starts_with("perfree-dock"))
}

fn session_of(pid: u32) -> Option<u32> {
    let mut sid = 0u32;
    unsafe { ProcessIdToSessionId(pid, &mut sid) }.ok().map(|_| sid)
}

fn image_of_handle(h: HANDLE) -> Option<PathBuf> {
    let (mut b, mut n) = ([0u16; 1024], 1024);
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(b.as_mut_ptr()), &mut n) }
        .ok()
        .map(|_| PathBuf::from(String::from_utf16_lossy(&b[..n as usize])))
}

fn push_target(targets: &mut Vec<String>, exe: &Path, include_update_old: bool) {
    let push = |targets: &mut Vec<String>, p: &Path| {
        let n = norm_path(&p.to_string_lossy());
        if !n.is_empty() && !targets.contains(&n) { targets.push(n); }
    };
    push(targets, exe);
    if include_update_old { push(targets, &crate::update::side(exe, "old")); }
}

fn pids_of_exes(targets: &[String], session: Option<u32>) -> Vec<u32> {
    if targets.is_empty() { return vec![]; }
    let me = std::process::id();
    let mut pids = vec![0u32; 1024];
    let mut needed = 0u32;
    loop {
        let cb = (pids.len() * size_of::<u32>()) as u32;
        if unsafe { EnumProcesses(pids.as_mut_ptr(), cb, &mut needed) }.is_err() { return vec![]; }
        let count = needed as usize / size_of::<u32>();
        if count < pids.len() || pids.len() >= 16384 {
            pids.truncate(count);
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }
    pids.into_iter()
        .filter(|&pid| pid != 0 && pid != me)
        .filter(|&pid| session.is_none_or(|s| session_of(pid) == Some(s)))
        .filter(|&pid| crate::update::image(pid).is_some_and(|p| targets.contains(&norm_path(&p.to_string_lossy()))))
        // 同样在做收尾的不用等，更不能结束它
        .filter(|&pid| mutex_free(PCWSTR(stopper(pid).as_ptr())))
        .collect()
}

/// 正在收尾（--restore / --uninstall）的进程各自占着的名字
fn stopper(pid: u32) -> windows::core::HSTRING { format!("Local\\DeskGlazeStop-{pid}").into() }
/// 一次只让一个进程收尾，另一个最多等 ms 毫秒；等不到返回 None。句柄留到进程结束
fn alone(ms: u32) -> Option<()> {
    unsafe {
        let _ = CreateMutexW(None, false, &stopper(std::process::id()));
        let Ok(h) = CreateMutexW(None, false, w!("Local\\DeskGlazeStop")) else { return Some(()) };
        (WaitForSingleObject(h, ms) != WAIT_TIMEOUT).then_some(())
    }
}

fn mutex_free(name: PCWSTR) -> bool {
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) } {
        Ok(h) => { unsafe { let _ = CloseHandle(h); } false }
        Err(e) => e.code() == ERROR_FILE_NOT_FOUND.to_hresult(),
    }
}

fn wait_pids(pids: &[u32], timeout: Duration, kill_targets: Option<&[String]>) {
    let me = std::process::id();
    let deadline = Instant::now() + timeout;
    for &pid in pids {
        if pid == 0 || pid == me { continue; }
        let ms = deadline.saturating_duration_since(Instant::now()).as_millis().min(u32::MAX as u128) as u32;
        unsafe {
            let mut can_kill = kill_targets.is_some();
            let h = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                .or_else(|_| {
                    can_kill = false;
                    OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
                })
                .or_else(|_| {
                    can_kill = false;
                    OpenProcess(PROCESS_SYNCHRONIZE, false, pid)
                });
            let Ok(h) = h else { continue };
            if WaitForSingleObject(h, ms) == WAIT_TIMEOUT && can_kill {
                // 强杀前用已打开的句柄再次核对映像路径，杜绝 PID 复用或误杀无关进程
                let matched = kill_targets.is_some_and(|t| {
                    image_of_handle(h).is_some_and(|p| t.contains(&norm_path(&p.to_string_lossy())))
                });
                if matched {
                    let _ = TerminateProcess(h, 1);
                    WaitForSingleObject(h, 3000);
                }
            }
            let _ = CloseHandle(h);
        }
    }
}

/// 请正在运行的 DeskGlaze（含旧版 Perfree Dock）退出，等到主进程、守护进程和子进程全部结束，
/// 再兜底还原任务栏、窗口特效、系统横幅和桌面图标。返回是不是全部退出了。
/// cross_session：卸载时覆盖所有会话以释放文件锁；手动恢复时仅限当前登录会话，主人正等着任务栏回来，卡死的主程序不多等。
/// 要等它结束了才能还原：它的托盘窗口还在时，系统的任务栏接口会一直等它回应
fn stop_and_restore(cross_session: bool, include_update_old: bool) -> bool {
    let me = std::env::current_exe().ok();
    let session = if cross_session { None } else { session_of(std::process::id()) };
    let mut targets = vec![];
    if let Some(me) = &me { push_target(&mut targets, me, include_update_old); }

    let valid_main = |pid: u32| -> Option<Option<PathBuf>> {
        if let Some(s) = session { if session_of(pid) != Some(s) { return None; } }
        match crate::update::image(pid) {
            Some(p) if is_known_exe(&p, me.as_deref()) => Some(Some(p)),
            Some(_) => None,
            None => Some(None),
        }
    };

    let mut closed = vec![];
    let mut main_pids = vec![];
    for (h, pid) in main_windows() {
        let Some(verified) = valid_main(pid) else { continue };
        if let Some(p) = verified {
            push_target(&mut targets, &p, include_update_old);
            if !main_pids.contains(&pid) { main_pids.push(pid); }
        }
        if !closed.contains(&(h.0 as isize)) {
            closed.push(h.0 as isize);
            unsafe { let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)); }
        }
    }
    if !cross_session && !main_pids.is_empty() {
        wait_pids(&main_pids, Duration::from_secs(3), None);
        let hung: Vec<u32> = main_pids.iter().copied().filter(|p| !crate::taskbar::alive(*p, crate::CTL_CLASS)).collect();
        wait_pids(&hung, Duration::ZERO, Some(&targets));
    }
    wait_pids(&main_pids, Duration::from_secs(15), Some(&targets));

    // 等守护进程、插件宿主等子进程自然收尾并释放 exe 文件锁；若中途又拉起主窗口，一并请它退出
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut extra = vec![];
        for (h, pid) in main_windows() {
            let Some(verified) = valid_main(pid) else { continue };
            if let Some(p) = verified { push_target(&mut targets, &p, include_update_old); }
            if !closed.contains(&(h.0 as isize)) {
                closed.push(h.0 as isize);
                unsafe { let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)); }
            }
            extra.push(pid);
        }
        let rest = pids_of_exes(&targets, session);
        if extra.is_empty() && rest.is_empty() && mutex_free(MUTEX_CUR) && mutex_free(MUTEX_OLD) {
            break;
        }
        if Instant::now() >= deadline {
            let mut kill = rest;
            for pid in extra { if !kill.contains(&pid) { kill.push(pid); } }
            wait_pids(&kill, Duration::ZERO, Some(&targets));
            // 强杀后复查最多两轮，清理更新看护等在结束瞬间拉起的新残留
            for _ in 0..2 {
                std::thread::sleep(Duration::from_millis(150));
                let again = pids_of_exes(&targets, session);
                if again.is_empty() { break; }
                for (h, pid) in main_windows() {
                    if valid_main(pid).is_some() && !closed.contains(&(h.0 as isize)) {
                        closed.push(h.0 as isize);
                        unsafe { let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)); }
                    }
                }
                wait_pids(&again, Duration::from_millis(500), Some(&targets));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    crate::taskbar::restore(true);
    crate::desk::restore_visibility(None);
    crate::fx::rescue();
    crate::notify::quit();
    // 只有上次没来得及还原桌面图标时才等 Explorer 排完再放回
    if crate::config::dir().join("desktop.state").exists() {
        std::thread::sleep(Duration::from_millis(500));
    }
    crate::desk::restore();
    main_windows().is_empty() && pids_of_exes(&targets, session).is_empty()
}

/// 供 --restore / 恢复脚本调用：关闭当前会话运行中的实例并还原桌面
pub fn restore() {
    // 连点了几次：前一个正在做
    if alone(0).is_none() { return; }
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    stop_and_restore(false, false);
    if com { unsafe { CoUninitialize(); } }
}

/// 供安装包卸载阶段调用：彻底退出并还原桌面、清理自启动、按需卸载管理员助手。返回退出码，见文件开头
pub fn uninstall() -> i32 {
    alone(40_000);
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let mut code = 0;
    if !stop_and_restore(true, true) { code |= 1; }
    crate::update::tidy();
    if !std::env::current_exe().is_ok_and(|e| crate::autostart::clear(&e.to_string_lossy())) { code |= 2; }
    if crate::admin::needs_uninstall() && !crate::admin::remove() { code |= 4; }
    if com { unsafe { CoUninitialize(); } }
    if code != 0 { log(&format!("卸载清理没有全部完成: {code}")); }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::HSTRING;

    #[test]
    fn path_normalize_and_compare() {
        assert!(same_path(r"C:\Users\Alice\AppData\Local\Programs\DeskGlaze\", r"c:/users/alice/AppData/Local/Programs/DeskGlaze"));
        assert!(same_path(r"\\?\C:\Users\Alice\DeskGlaze\", r"C:\Users\Alice\DeskGlaze"));
        assert!(same_path(r"\\?\UNC\srv\share\DeskGlaze\", r"\\SRV\share\DeskGlaze"));
        assert!(same_path(r"C:\", r"c:\\"));
        assert!(same_path(r"C:\Users\测试\DeskGlaze\", r"c:/users/测试/deskglaze"));
        assert!(!same_path(r"C:\", r"C:\DeskGlaze"));
        assert!(!same_path(r"D:\Portable\DeskGlaze", r"C:\Users\Alice\AppData\Local\Programs\DeskGlaze"));
        assert!(!same_path("", ""));
        assert!(!same_path("   ", "   "));
        assert!(!same_path(r"\\\", r"\\\"));
    }

    #[test]
    fn known_exe_rejects_unrelated_binaries() {
        let me = Path::new(r"D:\Tools\my-dock.exe");
        assert!(is_known_exe(Path::new(r"C:\Users\Alice\AppData\Local\Programs\DeskGlaze\deskglaze.exe"), Some(me)));
        assert!(is_known_exe(Path::new(r"D:\Portable\DeskGlaze\deskglaze.update-old.exe"), Some(me)));
        assert!(is_known_exe(Path::new(r"D:\Old\PerfreeDock.exe"), None));
        assert!(is_known_exe(Path::new(r"D:\Old\perfree-dock.exe"), None));
        assert!(is_known_exe(Path::new(r"d:/tools/my-dock.exe"), Some(me)));
        assert!(!is_known_exe(Path::new(r"C:\Windows\System32\notepad.exe"), Some(me)));
        assert!(!is_known_exe(Path::new(r"C:\Program Files\Office\EXCEL.EXE"), Some(me)));
        assert!(!is_known_exe(Path::new(r"D:\deskglaze.txt"), None));
    }

    #[test]
    fn stopping_process_is_marked() {
        let n = stopper(u32::MAX);
        assert!(mutex_free(PCWSTR(n.as_ptr())));
        let h = unsafe { CreateMutexW(None, false, &n) }.unwrap();
        assert!(!mutex_free(PCWSTR(n.as_ptr())));
        unsafe { let _ = CloseHandle(h); }
        assert!(mutex_free(PCWSTR(n.as_ptr())));
    }

    #[test]
    fn needs_sync_decisions() {
        let loc = r"C:\Users\Alice\AppData\Local\Programs\DeskGlaze\";
        let installed = Path::new(r"C:\Users\Alice\AppData\Local\Programs\DeskGlaze\deskglaze.exe");
        let portable = Path::new(r"D:\Portable\DeskGlaze\deskglaze.exe");
        assert!(needs_sync(loc, installed, Some("0.2.5"), "0.2.6"));
        assert!(needs_sync(loc, installed, None, "0.2.6"));
        // 更新回退到旧版本时也能同步回去
        assert!(needs_sync(loc, installed, Some("0.2.6"), "0.2.5"));
        assert!(!needs_sync(loc, installed, Some("0.2.6"), "0.2.6"));
        assert!(!needs_sync(loc, portable, Some("0.2.5"), "0.2.6"));
        assert!(!needs_sync(loc, Path::new("deskglaze.exe"), Some("0.2.5"), "0.2.6"));
    }

    #[test]
    fn sync_key_updates_only_matching_install() {
        struct TempKey { sub: HSTRING, h: HKEY }
        impl Drop for TempKey {
            fn drop(&mut self) {
                unsafe {
                    if !self.h.is_invalid() { let _ = RegCloseKey(self.h); }
                    let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &self.sub);
                }
            }
        }
        fn reg_u32(k: HKEY, name: PCWSTR) -> Option<u32> {
            let (mut x, mut n) = (0u32, 4u32);
            unsafe { RegGetValueW(k, PCWSTR::null(), name, RRF_RT_REG_DWORD, None, Some(&mut x as *mut _ as _), Some(&mut n)) }
                .is_ok()
                .then_some(x)
        }

        let sub = HSTRING::from(format!("Software\\DeskGlazeTestInstall_{}", std::process::id()));
        let mut h = HKEY::default();
        assert!(unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, &sub, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_ALL_ACCESS, None, &mut h, None)
        }.is_ok());
        let g = TempKey { sub, h };

        let dir = r"C:\Users\Test\AppData\Local\Programs\DeskGlaze\";
        let installed = Path::new(r"C:\Users\Test\AppData\Local\Programs\DeskGlaze\deskglaze.exe");
        let portable = Path::new(r"D:\Portable\DeskGlaze\deskglaze.exe");

        assert!(set_sz(g.h, w!("InstallLocation"), dir));
        assert!(set_sz(g.h, w!("DisplayVersion"), "0.2.4"));

        // 便携版路径不匹配，不能改写安装版记录
        assert!(!sync_key(g.h, portable, "0.2.5"));
        assert_eq!(reg_sz(g.h, PCWSTR::null(), w!("DisplayVersion")).as_deref(), Some("0.2.4"));

        // 安装版路径匹配，同步 DisplayVersion 与四个版本 DWORD
        assert!(sync_key(g.h, installed, "0.2.5"));
        assert_eq!(reg_sz(g.h, PCWSTR::null(), w!("DisplayVersion")).as_deref(), Some("0.2.5"));
        assert_eq!(reg_u32(g.h, w!("MajorVersion")), Some(0));
        assert_eq!(reg_u32(g.h, w!("MinorVersion")), Some(2));
        assert_eq!(reg_u32(g.h, w!("VersionMajor")), Some(0));
        assert_eq!(reg_u32(g.h, w!("VersionMinor")), Some(2));

        // 版本一致时不再重复写入
        assert!(!sync_key(g.h, installed, "0.2.5"));

        // InstallLocation 缺失时退回 Inno Setup: App Path
        unsafe { let _ = RegDeleteValueW(g.h, w!("InstallLocation")); }
        assert!(set_sz(g.h, w!("Inno Setup: App Path"), r"C:\Users\Test\AppData\Local\Programs\DeskGlaze"));
        assert!(sync_key(g.h, installed, "1.3.0"));
        assert_eq!(reg_sz(g.h, PCWSTR::null(), w!("DisplayVersion")).as_deref(), Some("1.3.0"));
        assert_eq!(reg_u32(g.h, w!("MajorVersion")), Some(1));
        assert_eq!(reg_u32(g.h, w!("MinorVersion")), Some(3));
        assert_eq!(reg_u32(g.h, w!("VersionMajor")), Some(1));
        assert_eq!(reg_u32(g.h, w!("VersionMinor")), Some(3));
    }
}
