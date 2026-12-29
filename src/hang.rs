//! 主程序卡住时，由守护进程记下它停在哪里：日志里一行调用栈，旁边留一份小的转储 hang.dmp（只留最近一次，不会上传）。
//! 卡住的那一方什么也做不了，所以全在守护进程里做。
use crate::config::{dir, log};
use std::ffi::c_void;
use std::time::Duration;
use windows::core::{s, w, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Threading::*;

/// 最多记几层
const DEEP: usize = 28;
#[cfg(target_arch = "x86_64")]
const FULL: CONTEXT_FLAGS = CONTEXT_FULL_AMD64;
#[cfg(target_arch = "aarch64")]
const FULL: CONTEXT_FLAGS = CONTEXT_FULL_ARM64;
#[cfg(target_arch = "x86_64")]
const MACHINE: u32 = 0x8664;
#[cfg(target_arch = "aarch64")]
const MACHINE: u32 = 0xAA64;
/// 用户态地址只用到低 47 位
#[cfg(target_arch = "aarch64")]
const ADDR: u64 = 0x7FFF_FFFF_FFFF;

/// 记下进程 pid 里拥有窗口 h 的那个线程停在哪。另开线程做，最多等 20 秒：守护进程自己不能被拖住
pub fn note(pid: u32, h: HWND, who: &str) {
    let tid = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(h, None) };
    if tid == 0 { return; }
    let (tx, rx) = std::sync::mpsc::channel();
    let who = who.to_string();
    let ok = std::thread::Builder::new().spawn(move || {
        let v = stack(pid, tid);
        log(&format!("{who}线程停在: {}", if v.is_empty() { "读不到".into() } else { v.join(" < ") }));
        dump(pid, &dir().join("hang.dmp"));
        let _ = tx.send(());
    }).is_ok();
    if ok { let _ = rx.recv_timeout(Duration::from_secs(20)); }
}

struct Own(HANDLE);
impl Drop for Own { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }
/// 暂停着的线程，离开作用域时必定继续
struct Held(HANDLE);
impl Drop for Held { fn drop(&mut self) { unsafe { ResumeThread(self.0); } } }
/// GetThreadContext 要求 16 字节对齐
#[repr(C, align(16))]
struct Regs(CONTEXT);

type Init = unsafe extern "system" fn(HANDLE, PCWSTR, i32) -> i32;
type Options = unsafe extern "system" fn(u32) -> u32;
type Clean = unsafe extern "system" fn(HANDLE) -> i32;
type Table = unsafe extern "system" fn(HANDLE, u64) -> *mut c_void;
type Base = unsafe extern "system" fn(HANDLE, u64) -> u64;
type Walk = unsafe extern "system" fn(u32, HANDLE, HANDLE, *mut STACKFRAME64, *mut c_void, *const c_void, Table, Base, *const c_void) -> i32;
type Name = unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFO) -> i32;
type Dump = unsafe extern "system" fn(HANDLE, u32, HANDLE, i32, *const c_void, *const c_void, *const c_void) -> i32;

/// 平时用不到，要用时才装载，而且只从系统文件夹里找
fn lib() -> Option<HMODULE> { unsafe { LoadLibraryExW(w!("dbghelp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }.ok() }
/// F 必须是上面对应的函数类型
unsafe fn get<F: Copy>(m: HMODULE, n: PCSTR) -> Option<F> {
    let f = GetProcAddress(m, n)?;
    Some(std::mem::transmute_copy::<_, F>(&f))
}

/// 从里到外：「模块!函数+偏移(在模块里的位置)」。没有符号文件，函数名来自系统库的导出表，只是个大概；括号里的位置才是准的
fn stack(pid: u32, tid: u32) -> Vec<String> {
    unsafe {
        let Some(m) = lib() else { return vec![] };
        let (Some(init), Some(opt), Some(clean), Some(table), Some(base), Some(walk), Some(name)) = (
            get::<Init>(m, s!("SymInitializeW")), get::<Options>(m, s!("SymSetOptions")), get::<Clean>(m, s!("SymCleanup")), get::<Table>(m, s!("SymFunctionTableAccess64")),
            get::<Base>(m, s!("SymGetModuleBase64")), get::<Walk>(m, s!("StackWalk64")), get::<Name>(m, s!("SymFromAddr"))) else { return vec![] };
        let Ok(p) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid).map(Own) else { return vec![] };
        let Ok(t) = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, false, tid).map(Own) else { return vec![] };
        // 去掉修饰、用到才装载、不弹窗、不看 _NT_SYMBOL_PATH（免得去网上下载符号）
        opt(0x2 | 0x4 | 0x200 | 0x1000 | 0x80000);
        let here = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| HSTRING::from(d.as_os_str()))).unwrap_or_default();
        if init(p.0, PCWSTR(here.as_ptr()), 1) == 0 { return vec![]; }
        let mut at = vec![];
        if SuspendThread(t.0) != u32::MAX {
            let _held = Held(t.0);
            let mut c = Regs(CONTEXT { ContextFlags: FULL, ..Default::default() });
            if GetThreadContext(t.0, &mut c.0).is_ok() {
                let mut f = STACKFRAME64::default();
                #[cfg(target_arch = "x86_64")]
                let (pc, fp, sp) = (c.0.Rip, c.0.Rbp, c.0.Rsp);
                #[cfg(target_arch = "aarch64")]
                let (pc, fp, sp) = (c.0.Pc, c.0.Anonymous.Anonymous.Fp, c.0.Sp);
                for (a, v) in [(&mut f.AddrPC, pc), (&mut f.AddrFrame, fp), (&mut f.AddrStack, sp)] { (a.Offset, a.Mode) = (v, AddrModeFlat); }
                while at.len() < DEEP && walk(MACHINE, p.0, t.0, &mut f, &mut c.0 as *mut _ as _, std::ptr::null(), table, base, std::ptr::null()) != 0 && f.AddrPC.Offset != 0 {
                    // 有的 ARM64 处理器会在返回地址的高位签名，不去掉就认不出是哪个模块，也走不到下一层
                    #[cfg(target_arch = "aarch64")]
                    {
                        f.AddrPC.Offset &= ADDR;
                        f.AddrReturn.Offset &= ADDR;
                        c.0.Pc &= ADDR;
                        c.0.Anonymous.Anonymous.Lr &= ADDR;
                    }
                    at.push(f.AddrPC.Offset);
                }
            }
        }
        let v = at.into_iter().map(|a| {
            let b = base(p.0, a);
            if b == 0 { return format!("{a:x}"); }
            let mut n = [0u16; 64];
            let k = windows::Win32::System::ProcessStatus::K32GetModuleBaseNameW(p.0, Some(HMODULE(b as _)), &mut n) as usize;
            let file = String::from_utf16_lossy(&n[..k]);
            // 名字接在结构后面
            const MOST: usize = 96;
            let mut room = [0u64; (size_of::<SYMBOL_INFO>() + MOST).div_ceil(8)];
            let q = room.as_mut_ptr() as *mut SYMBOL_INFO;
            ((*q).SizeOfStruct, (*q).MaxNameLen) = (size_of::<SYMBOL_INFO>() as u32, MOST as u32 - 1);
            let mut off = 0u64;
            let named = name(p.0, a, &mut off, q) != 0;
            let text = if named { std::ffi::CStr::from_ptr(std::ptr::addr_of!((*q).Name) as *const _).to_string_lossy().into_owned() } else { String::new() };
            if text.is_empty() { format!("{file}+{:x}", a - b) } else { format!("{file}!{text}+{off:x}({:x})", a - b) }
        }).collect();
        clean(p.0);
        v
    }
}

/// 所有线程的调用栈，不含堆里的内容。先写到旁边再换上，写到一半不会留下坏的
fn dump(pid: u32, to: &std::path::Path) -> bool {
    use std::os::windows::io::AsRawHandle;
    let tmp = to.with_extension("tmp");
    let ok = unsafe {
        let Some(f) = lib().and_then(|m| get::<Dump>(m, s!("MiniDumpWriteDump"))) else { return false };
        let Ok(p) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_DUP_HANDLE, false, pid).map(Own) else { return false };
        let Ok(o) = std::fs::File::create(&tmp) else { return false };
        f(p.0, pid, HANDLE(o.as_raw_handle()), MiniDumpWithThreadInfo.0, std::ptr::null(), std::ptr::null(), std::ptr::null()) != 0
    };
    let ok = ok && std::fs::rename(&tmp, to).is_ok();
    if !ok { let _ = std::fs::remove_file(&tmp); }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 被守护进程看着的那一方：停在一个系统调用里。只由下面的测试带着环境变量启动
    #[test]
    fn stuck_child() {
        if std::env::var_os("DESKGLAZE_TEST_STUCK").is_none() { return; }
        println!("tid={}", unsafe { GetCurrentThreadId() });
        unsafe { Sleep(30_000); }
    }
    #[test]
    fn tells_where_it_stopped() {
        use std::io::BufRead;
        let mut c = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "hang::tests::stuck_child", "--nocapture"])
            .env("DESKGLAZE_TEST_STUCK", "1").stdout(std::process::Stdio::piped()).spawn().unwrap();
        let tid = std::io::BufReader::new(c.stdout.take().unwrap()).lines().map_while(|l| l.ok()).find_map(|l| l.split("tid=").nth(1).and_then(|t| t.trim().parse().ok())).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let v = stack(c.id(), tid);
        let f = std::env::temp_dir().join(format!("deskglaze-hang-{}.dmp", std::process::id()));
        let ok = dump(c.id(), &f);
        let head = std::fs::read(&f).unwrap_or_default();
        // 看完要让它继续跑，不能一直停着
        let alive = c.try_wait().unwrap().is_none();
        let _ = c.kill();
        let _ = c.wait();
        let _ = std::fs::remove_file(&f);
        println!("{} 字节\n{}", head.len(), v.join("\n"));
        assert!(alive && ok && head.starts_with(b"MDMP"));
        assert!(v.len() > 3 && v[0].to_lowercase().starts_with("ntdll.dll!") && v.iter().any(|l| l.contains("Sleep")), "{v:?}");
    }
}
