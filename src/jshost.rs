//! JS 插件的宿主进程（deskglaze.exe --plugin-host）：每个启用的脚本实例独占子进程，脚本出问题不影响主程序。
//! 每个插件一个独立的 QuickJS 运行时，内存、栈、每次回调的时间都有上限；脚本只能碰到这里给它的接口。
//! 与主程序一行一个 JSON：标准输入收 load / unload / event，标准输出发 ready / out / notify / open / log / error。
//! 联网和运行命令在临时线程里做，结果送回同一个循环，脚本始终是单线程的。
use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::context::EvalOptions;
use rquickjs::{Array, CatchResultExt, Coerced, Context, Ctx, Exception, Function, Object, Persistent, Runtime, Value};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};
use crate::live::{Fed, Feed};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND,
    ERROR_IO_PENDING, ERROR_MORE_DATA, ERROR_PIPE_BUSY, ERROR_PIPE_NOT_CONNECTED, GENERIC_READ,
    GENERIC_WRITE, HANDLE, HWND, LPARAM, LRESULT, WAIT_FAILED, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindFirstFileW, FindNextFileW, ReadFile, WriteFile,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED, FILE_SHARE_MODE, OPEN_EXISTING,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, WIN32_FIND_DATAW,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Pipes::{SetNamedPipeHandleState, WaitNamedPipeW, PIPE_READMODE_MESSAGE};
use windows::Win32::System::Threading::{
    CreateEventW, CreateWaitableTimerExW, GetCurrentProcessId, ResetEvent, SetEvent,
    SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetWindowThreadProcessId, MsgWaitForMultipleObjects, PeekMessageW, RegisterClassW,
    SendMessageTimeoutW, TranslateMessage, HWND_MESSAGE, MSG, PM_REMOVE, QS_ALLINPUT,
    SMTO_ABORTIFHUNG, WM_COPYDATA, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
};

const MEMORY: usize = 32 << 20;
const STACK: usize = 256 << 10;
/// 一次回调连同它引出的 Promise 最多跑这么久
const TURN: Duration = Duration::from_secs(2);
/// 时间到了，但插件进程优先级低，电脑忙时可能一直没轮到它。按线程真正用掉的 CPU 时间
/// （100 纳秒一格）还剩多久；None 是真的跑满了
fn turn_left(used: u64) -> Option<Duration> {
    TURN.checked_sub(Duration::from_nanos(used.saturating_mul(100))).filter(|d| !d.is_zero()).map(|d| d.max(Duration::from_millis(20)))
}
/// 连着超时几次就停掉，避免持续占用 CPU
const STRIKES: u8 = 3;
/// 一次发给主程序的单项内容、存的数据、联网发送和收到的内容各自的上限
const PUT: usize = 256 << 10;
const FILE: usize = 1 << 20;
const BODY: usize = 256 << 10;
const NET: u64 = 1 << 20;
/// 通用 WM_COPYDATA 请求/回复字节与超时上限
const IPC_REQ: usize = 256 << 10;
const IPC_REPLY: usize = 512 << 10;
const IPC_MIN_MS: u32 = 50;
const IPC_MAX_MS: u32 = 3000;
/// 每个插件同时进行的联网和命令、排队的、定时器、一轮里的日志和提醒
const JOBS: usize = 4;
const WAIT: usize = 64;
const TIMERS: usize = 200;
const SAYS: usize = 100;
const SETS: usize = 64;
const HINTS: usize = 32;
const PEER_PUT: usize = 16 << 10;
const PEERS: usize = 16;
/// 插件互相跟着动时，多久通知一次位置
const PEER_GAP: Duration = Duration::from_millis(16);
/// 主程序发来还没处理的消息最多攒多少；满了先不读，由主程序那头攒着、合并
const LINES: usize = 256;
const BYTES: usize = 4 << 20;
/// 存的数据变了以后多久写盘：连着改的合成一次
const SAVE: Duration = Duration::from_millis(500);
const KEYS: [&str; 7] = ["bar", "sub", "menu", "ui", "island", "control", "extra"];
const UI: usize = 3;

fn tr(zh: &str, en: &str) -> String { if crate::lang::zh() { zh } else { en }.into() }
fn cut(s: &str, n: usize) -> String { s.chars().take(n).collect() }
/// JSON 字符串，带引号
fn quote(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c { '"' => o += "\\\"", '\\' => o += "\\\\", '\n' => o += "\\n", c if (c as u32) < 32 => o += &format!("\\u{:04x}", c as u32), c => o.push(c) }
    }
    o.push('"');
    o
}
/// 只能是插件文件夹里的文件名：不含路径，也不是 NUL、COM1 这类设备名
pub(crate) fn plain(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4;
    !s.is_empty() && !s.starts_with('.') && !s.ends_with(['.', ' ']) && !device && !s.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']) && !s.chars().any(char::is_control)
}
fn read(dir: &Path, name: &str) -> Result<String, String> {
    if !plain(name) { return Err(tr("只能读插件文件夹里的文件：", "Only files in the plugin folder can be read: ") + &cut(name, 80)); }
    let f = dir.join(name);
    let bad = |e: String| format!("{name}: {e}");
    let m = std::fs::metadata(&f).map_err(|e| bad(e.to_string()))?;
    if !m.is_file() || m.len() > MEMORY as u64 { return Err(bad(tr("不是文件，或者超过插件的内存上限 32 MB", "not a file, or larger than the 32 MB plugin memory limit"))); }
    let b = std::fs::read(&f).map_err(|e| bad(e.to_string()))?;
    Ok(String::from_utf8_lossy(b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&b)).into_owned())
}

// ---------- 联网和命令 ----------

mod platform;
mod playback;
mod streams;
struct FetchReq { binary: Option<Vec<u8>>, url: String, method: String, headers: Vec<(String, String)>, body: Option<String> }
enum Work {
    Resource(platform::Resource),
    Directory { grant:crate::plugin::folder::Grant, op:String, name:String },
    Native { method:String, arg:String },
    File { name:String, value:Option<String> },
    Run { cmd: String, secs: u32 },
    Fetch { req: FetchReq },
    CopyData { class: String, title: Option<String>, dw_data: u64, data: Vec<u8>, reply_at: Option<usize>, reply_dw: Option<u64>, timeout_ms: u32, want_bytes: bool, expect_reply: bool },
    Pipe { name: String, data: Vec<u8>, message_mode: bool, write_only: bool, timeout_ms: u32, want_bytes: bool },
    ListPipes { prefix: String },
}
struct Job { call: u32, work: Work }
type Answer = Result<(u16, String), String>;

// ---------- base64 与通用 WM_COPYDATA ----------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(crate) fn b64_encode(b: &[u8]) -> String {
    let mut o = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = ((c[0] as u32) << 16) | ((*c.get(1).unwrap_or(&0) as u32) << 8) | (*c.get(2).unwrap_or(&0) as u32);
        o.push(B64[((n >> 18) & 63) as usize] as char);
        o.push(B64[((n >> 12) & 63) as usize] as char);
        o.push(if c.len() > 1 { B64[((n >> 6) & 63) as usize] as char } else { '=' });
        o.push(if c.len() > 2 { B64[(n & 63) as usize] as char } else { '=' });
    }
    o
}
fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}
pub(crate) fn b64_decode(s: &str, max: usize) -> Result<Vec<u8>, String> {
    if s.len() > max.saturating_mul(4) / 3 + 1024 {
        return Err(tr("IPC 请求超过 256 KB", "IPC request exceeds 256 KB"));
    }
    let raw: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if raw.is_empty() { return Ok(vec![]); }
    if raw.len() % 4 != 0 { return Err(tr("base64 长度不合法", "Invalid base64 length")); }
    let est = raw.len() / 4 * 3;
    if est > max + 2 { return Err(tr("IPC 请求超过 256 KB", "IPC request exceeds 256 KB")); }
    let mut out = Vec::with_capacity(est);
    for (i, c) in raw.chunks_exact(4).enumerate() {
        let a = b64_val(c[0]).ok_or_else(|| tr("base64 字符不合法", "Invalid base64 character"))?;
        let b = b64_val(c[1]).ok_or_else(|| tr("base64 字符不合法", "Invalid base64 character"))?;
        let last = (i + 1) * 4 == raw.len();
        out.push((a << 2) | (b >> 4));
        if c[2] == b'=' {
            if !last || c[3] != b'=' { return Err(tr("base64 填充不合法", "Invalid base64 padding")); }
            break;
        }
        let d = b64_val(c[2]).ok_or_else(|| tr("base64 字符不合法", "Invalid base64 character"))?;
        out.push(((b & 15) << 4) | (d >> 2));
        if c[3] == b'=' {
            if !last { return Err(tr("base64 填充不合法", "Invalid base64 padding")); }
            break;
        }
        let e = b64_val(c[3]).ok_or_else(|| tr("base64 字符不合法", "Invalid base64 character"))?;
        out.push(((d & 3) << 6) | e);
    }
    if out.len() > max { return Err(tr("IPC 请求超过 256 KB", "IPC request exceeds 256 KB")); }
    Ok(out)
}

#[derive(Default)]
struct IpcReply { want_dw: Option<u64>, got: Option<(u64, Vec<u8>, bool)> }
thread_local! { static IPC_WAIT: RefCell<Option<IpcReply>> = const { RefCell::new(None) }; }

unsafe extern "system" fn ipc_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_COPYDATA && lp.0 != 0 {
        let cds = &*(lp.0 as *const COPYDATASTRUCT);
        let dw = cds.dwData as u64;
        let accept = IPC_WAIT.with(|cell| {
            let mut slot = cell.borrow_mut();
            let Some(st) = slot.as_mut() else { return false };
            if st.got.is_some() || st.want_dw.is_some_and(|w| w != dw) { return false; }
            let len = cds.cbData as usize;
            let (take, truncated) = if len > IPC_REPLY { (IPC_REPLY, true) } else { (len, false) };
            let data = if take == 0 || cds.lpData.is_null() { vec![] } else { std::slice::from_raw_parts(cds.lpData as *const u8, take).to_vec() };
            st.got = Some((dw, data, truncated));
            true
        });
        return LRESULT(accept as isize);
    }
    DefWindowProcW(h, m, wp, lp)
}

fn wide_z(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
fn ipc_class_name() -> Vec<u16> { wide_z("DeskGlazeJsIpc") }
fn ipc_register() -> Result<(), String> {
    static ONCE: std::sync::OnceLock<Result<(), String>> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| unsafe {
        let name = ipc_class_name();
        let hi = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let wc = WNDCLASSW { lpfnWndProc: Some(ipc_proc), hInstance: hi.into(), lpszClassName: PCWSTR(name.as_ptr()), ..Default::default() };
        if RegisterClassW(&wc) == 0 {
            let err = GetLastError().0;
            // ERROR_CLASS_ALREADY_EXISTS = 1410
            if err != 1410 { return Err(format!("RegisterClassW: {err}")); }
        }
        Ok(())
    }).clone()
}
fn ipc_clean(s: &str, name: &str, allow_empty: bool) -> Result<(), String> {
    if !allow_empty && s.trim().is_empty() { return Err(tr(&format!("{name} 不能为空"), &format!("{name} cannot be empty"))); }
    if s.chars().count() > 256 || s.chars().any(char::is_control) { return Err(tr(&format!("{name} 不合法"), &format!("Invalid {name}"))); }
    Ok(())
}
static HOST_PID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
fn host_pid() -> Option<u32> {
    *HOST_PID.get_or_init(|| std::env::var("DESKGLAZE_HOST_PID").ok().and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0))
}
fn is_self_pid_with(tpid: u32, self_pid: u32, parent_pid: Option<u32>) -> bool {
    tpid != 0 && (tpid == self_pid || parent_pid == Some(tpid))
}
type CopyReply = (bool, usize, u32, Option<(u64, Vec<u8>, bool)>);

fn copy_data_raw(class: &str, title: Option<&str>, dw_data: u64, mut data: Vec<u8>, reply_at: Option<usize>, reply_dw: Option<u64>, timeout_ms: u32, expect_reply: bool) -> Result<Option<CopyReply>, String> {
    let cw = wide_z(class);
    let tw = title.map(wide_z);
    let target = unsafe { FindWindowW(PCWSTR(cw.as_ptr()), tw.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()))) }.ok().filter(|h| !h.0.is_null());
    let Some(target) = target else {
        return Ok(None);
    };
    let mut tpid = 0u32;
    unsafe { GetWindowThreadProcessId(target, Some(&mut tpid)); }
    #[cfg(not(test))]
    let self_hit = is_self_pid_with(tpid, unsafe { GetCurrentProcessId() }, host_pid());
    #[cfg(test)]
    let self_hit = is_self_pid_with(tpid, unsafe { GetCurrentProcessId() }, host_pid()) && !class.starts_with("DeskGlazeIpcTest_");
    if self_hit {
        return Err(tr("禁止向宿主自身窗口发送 IPC 消息", "Cannot send IPC messages to the host process"));
    }
    ipc_register()?;
    let cls = ipc_class_name();
    let hwnd = unsafe {
        let hi = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(cls.as_ptr()), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, Some(HWND_MESSAGE), None, Some(hi.into()), None)
    }.map_err(|e| format!("CreateWindowExW: {e}"))?;
    if let Some(off) = reply_at { data[off..off + 4].copy_from_slice(&(hwnd.0 as usize as u32).to_le_bytes()); }
    IPC_WAIT.with(|cell| *cell.borrow_mut() = Some(IpcReply { want_dw: reply_dw, got: None }));
    let start = Instant::now();
    let budget = Duration::from_millis(timeout_ms as u64);
    let cds = COPYDATASTRUCT {
        dwData: dw_data as usize,
        cbData: data.len() as u32,
        lpData: if data.is_empty() { std::ptr::null_mut() } else { data.as_mut_ptr() as _ },
    };
    let mut res = 0usize;
    let sent = unsafe { SendMessageTimeoutW(target, WM_COPYDATA, WPARAM(hwnd.0 as usize), LPARAM(&cds as *const _ as isize), SMTO_ABORTIFHUNG, timeout_ms, Some(&mut res)) }.0 != 0;
    let err = if sent { 0 } else { unsafe { GetLastError().0 } };
    if sent && expect_reply && res != 0 {
        // 兼容先返回再异步回发 WM_COPYDATA 的服务端
        while IPC_WAIT.with(|c| c.borrow().as_ref().is_some_and(|s| s.got.is_none())) {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { let _ = TranslateMessage(&msg); DispatchMessageW(&msg); }
            }
            if IPC_WAIT.with(|c| c.borrow().as_ref().is_some_and(|s| s.got.is_some())) { break; }
            let left = budget.saturating_sub(start.elapsed());
            if left.is_zero() { break; }
            unsafe { let _ = MsgWaitForMultipleObjects(None, false, left.as_millis().min(200) as u32, QS_ALLINPUT); }
        }
    }
    let reply = IPC_WAIT.with(|cell| cell.borrow_mut().take()).and_then(|s| s.got);
    unsafe { let _ = DestroyWindow(hwnd); }
    Ok(Some((sent, res, err, reply)))
}

/// 与插件共用带超时的本机 IPC，原生调用者不必把二进制结果转成 JSON。
pub(crate) fn query_bytes(class: &str, request: u64, data: Vec<u8>, reply_dw: u64) -> Option<Vec<u8>> {
    if data.len() < 4 { return None; }
    let (true, _, _, Some((_, bytes, false))) = copy_data_raw(class, None, request, data, Some(0), Some(reply_dw), 700, true).ok()?? else { return None };
    Some(bytes)
}

fn copy_data(class: &str, title: Option<&str>, dw_data: u64, data: Vec<u8>, reply_at: Option<usize>, reply_dw: Option<u64>, timeout_ms: u32, want_bytes: bool, expect_reply: bool) -> Answer {
    let Some((sent, res, err, reply)) = copy_data_raw(class, title, dw_data, data, reply_at, reply_dw, timeout_ms, expect_reply)? else {
        return Ok((0, r#"{"found":false,"sent":false,"replied":false,"result":0,"error":0,"dwData":0,"text":"","b64":"","truncated":false}"#.into()));
    };
    let (replied, rdw, text, b64, truncated) = match reply {
        Some((dw, bytes, trc)) if want_bytes => (true, dw, String::new(), b64_encode(&bytes), trc),
        Some((dw, bytes, trc)) => (true, dw, String::from_utf8_lossy(&bytes).into_owned(), String::new(), trc),
        None => (false, 0, String::new(), String::new(), false),
    };
    Ok((0, format!(
        "{{\"found\":true,\"sent\":{sent},\"replied\":{replied},\"result\":{res},\"error\":{err},\"dwData\":{rdw},\"text\":{},\"b64\":{},\"truncated\":{truncated}}}",
        quote(&text), quote(&b64),
    )))
}

/// 校验并规范化本地命名管道路径，只允许 \\.\pipe\<name>，禁止远程主机与路径分隔符
fn pipe_path(name: &str) -> Result<String, String> {
    let raw = name.trim();
    let short = match raw.get(..9) {
        Some(p) if p.eq_ignore_ascii_case(r"\\.\pipe\") => &raw[9..],
        _ => raw,
    };
    if short.is_empty() || short.chars().count() > 200 || short.contains(['\\', '/']) || short.chars().any(char::is_control) {
        return Err(tr("管道名称不合法", "Invalid pipe name"));
    }
    Ok(format!(r"\\.\pipe\{short}"))
}
fn ipc_list_pipes(prefix: &str) -> Answer {
    let pref_low = prefix.to_ascii_lowercase();
    let pat = wide_z(r"\\.\pipe\*");
    let mut names = vec![];
    unsafe {
        let mut fd = WIN32_FIND_DATAW::default();
        let Ok(h) = FindFirstFileW(PCWSTR(pat.as_ptr()), &mut fd) else {
            return Ok((0, "[]".into()));
        };
        loop {
            let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
            let name = String::from_utf16_lossy(&fd.cFileName[..len]);
            if name.to_ascii_lowercase().starts_with(&pref_low) {
                names.push(quote(&name));
                if names.len() >= 64 { break; }
            }
            if FindNextFileW(h, &mut fd).is_err() { break; }
        }
        let _ = FindClose(h);
    }
    Ok((0, format!("[{}]", names.join(","))))
}
struct OwnHandle(HANDLE);
impl Drop for OwnHandle {
    fn drop(&mut self) { if !self.0.is_invalid() && !self.0.0.is_null() { unsafe { let _ = CloseHandle(self.0); } } }
}
fn wait_ov(h: HANDLE, ev: HANDLE, ov: &mut OVERLAPPED, deadline: Instant) -> Result<u32, u32> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        unsafe { let _ = CancelIoEx(h, Some(ov)); let mut n = 0u32; let _ = GetOverlappedResult(h, ov, &mut n, true); }
        return Err(1460);
    }
    if unsafe { WaitForSingleObject(ev, left.as_millis().clamp(1, IPC_MAX_MS as u128) as u32) } != WAIT_OBJECT_0 {
        unsafe { let _ = CancelIoEx(h, Some(ov)); let mut n = 0u32; let _ = GetOverlappedResult(h, ov, &mut n, true); }
        return Err(1460);
    }
    let mut n = 0u32;
    match unsafe { GetOverlappedResult(h, ov, &mut n, false) } {
        Ok(()) => Ok(n),
        Err(e) => Err((e.code().0 as u32) & 0xFFFF),
    }
}
fn ipc_pipe_exchange(path: &str, data: &[u8], message_mode: bool, write_only: bool, timeout_ms: u32) -> (bool, bool, u32, Vec<u8>, bool) {
    let wide = wide_z(path);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let access = if write_only { GENERIC_WRITE.0 } else { GENERIC_READ.0 | GENERIC_WRITE.0 };
    let flags = FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0 | SECURITY_SQOS_PRESENT.0 | SECURITY_IDENTIFICATION.0);
    let h = loop {
        match unsafe { CreateFileW(PCWSTR(wide.as_ptr()), access, FILE_SHARE_MODE(0), None, OPEN_EXISTING, flags, None) } {
            Ok(h) => break OwnHandle(h),
            Err(e) => {
                let code = (e.code().0 as u32) & 0xFFFF;
                if code == ERROR_PIPE_BUSY.0 {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() { return (true, false, code, vec![], false); }
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), left.as_millis().clamp(1, 500) as u32) };
                    continue;
                }
                return (code != ERROR_FILE_NOT_FOUND.0, false, code, vec![], false);
            }
        }
    };
    let Ok(ev) = (unsafe { CreateEventW(None, true, false, None) }) else {
        return (true, false, unsafe { GetLastError().0 }, vec![], false);
    };
    let ev = OwnHandle(ev);
    if message_mode && !write_only {
        let mode = PIPE_READMODE_MESSAGE;
        if let Err(e) = unsafe { SetNamedPipeHandleState(h.0, Some(&mode), None, None) } {
            return (true, false, (e.code().0 as u32) & 0xFFFF, vec![], false);
        }
    }
    let mut sent = 0usize;
    while sent < data.len() {
        let _ = unsafe { ResetEvent(ev.0) };
        let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
        let mut written = 0u32;
        let r = unsafe { WriteFile(h.0, Some(&data[sent..]), Some(&mut written), Some(&mut ov)) };
        let n = match r {
            Ok(()) => written,
            Err(e) => {
                let code = (e.code().0 as u32) & 0xFFFF;
                if code != ERROR_IO_PENDING.0 { return (true, false, code, vec![], false); }
                match wait_ov(h.0, ev.0, &mut ov, deadline) { Ok(n) => n, Err(c) => return (true, false, c, vec![], false) }
            }
        };
        if n == 0 { return (true, false, ERROR_BROKEN_PIPE.0, vec![], false); }
        sent += n as usize;
    }
    if write_only { return (true, true, 0, vec![], false); }
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut truncated = false;
    loop {
        let _ = unsafe { ResetEvent(ev.0) };
        let mut ov = OVERLAPPED { hEvent: ev.0, ..Default::default() };
        let mut read = 0u32;
        let res = unsafe { ReadFile(h.0, Some(&mut chunk), Some(&mut read), Some(&mut ov)) };
        let (got, code) = match res {
            Ok(()) => (read as usize, 0u32),
            Err(e) => {
                let c = (e.code().0 as u32) & 0xFFFF;
                if c == ERROR_IO_PENDING.0 {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() || unsafe { WaitForSingleObject(ev.0, left.as_millis().clamp(1, IPC_MAX_MS as u128) as u32) } != WAIT_OBJECT_0 {
                        unsafe { let _ = CancelIoEx(h.0, Some(&ov)); let mut n = 0u32; let _ = GetOverlappedResult(h.0, &ov, &mut n, true); }
                        return (true, false, 1460, buf, truncated);
                    }
                    let mut n = 0u32;
                    match unsafe { GetOverlappedResult(h.0, &ov, &mut n, false) } {
                        Ok(()) => (n as usize, 0u32),
                        Err(e2) => (n as usize, (e2.code().0 as u32) & 0xFFFF),
                    }
                } else { (read as usize, c) }
            }
        };
        if buf.len() + got > IPC_REPLY {
            buf.extend_from_slice(&chunk[..IPC_REPLY.saturating_sub(buf.len())]);
            truncated = true;
            break;
        }
        buf.extend_from_slice(&chunk[..got]);
        if code == 0 {
            if message_mode || got == 0 { break; }
        } else if message_mode && code == ERROR_MORE_DATA.0 {
            continue;
        } else if !message_mode && !buf.is_empty() && matches!(code, x if x == ERROR_BROKEN_PIPE.0 || x == ERROR_PIPE_NOT_CONNECTED.0) {
            break;
        } else {
            return (true, false, code, buf, truncated);
        }
    }
    (true, true, 0, buf, truncated)
}
fn ipc_pipe(path: &str, data: Vec<u8>, message_mode: bool, write_only: bool, timeout_ms: u32, want_bytes: bool) -> Answer {
    let (found, ok, err, bytes, truncated) = ipc_pipe_exchange(path, &data, message_mode, write_only, timeout_ms);
    let (text, b64) = if want_bytes { (String::new(), b64_encode(&bytes)) } else { (String::from_utf8_lossy(&bytes).into_owned(), String::new()) };
    Ok((0, format!(
        "{{\"found\":{found},\"ok\":{ok},\"error\":{err},\"text\":{},\"b64\":{},\"truncated\":{truncated}}}",
        quote(&text), quote(&b64),
    )))
}
fn parse_ipc_payload(req_text: Option<String>, req_b64: Option<String>) -> Result<Vec<u8>, String> {
    if let Some(b) = req_b64 { return b64_decode(&b, IPC_REQ); }
    let t = req_text.unwrap_or_default();
    if t.len() > IPC_REQ { return Err(tr("IPC 请求超过 256 KB", "IPC request exceeds 256 KB")); }
    Ok(t.into_bytes())
}
fn parse_ipc_timeout(timeout_ms: f64) -> u32 {
    if timeout_ms.is_finite() && timeout_ms > 0.0 { timeout_ms.clamp(IPC_MIN_MS as f64, IPC_MAX_MS as f64) as u32 } else { 1500 }
}

/// 只允许 https，以及本机的 http。带 @ 的 http 地址真正的主机在 @ 后面，一律不要
fn url_ok(u: &str) -> bool {
    if u.contains(['\\', '"']) || u.chars().any(|c| c.is_control() || c.is_whitespace()) { return false; }
    let Some((s, r)) = u.split_once("://") else { return false };
    let host = r.split(['/', '?', '#']).next().unwrap_or("");
    let (name, port) = host.split_once(':').unwrap_or((host, ""));
    match s.to_ascii_lowercase().as_str() {
        "https" => !host.is_empty(),
        "http" => (name.eq_ignore_ascii_case("localhost") || name == "127.0.0.1") && port.chars().all(|c| c.is_ascii_digit()),
        _ => false,
    }
}
/// 校验并整理 JS 请求参数，交给进程内 WinHTTP 直接发，不经过 curl 配置文件和子进程
fn request(url: &str, method: &str, headers: &[String], body: Option<&str>) -> Result<FetchReq, String> {
    if !url_ok(url) { return Err(tr("只能访问 https 地址和本机的 http 地址", "Only https URLs and http://localhost are allowed")); }
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD") { return Err(tr("不支持的请求方法", "Unsupported request method")); }
    if body.is_some_and(|b| b.len() > BODY) { return Err(tr("请求内容超过 256 KB", "Request body is larger than 256 KB")); }
    let mut out: Vec<(String, String)> = Vec::new();
    let mut typed = false;
    for pair in headers.chunks_exact(2) {
        let (k, v) = (&pair[0], &pair[1]);
        if k.is_empty() || !k.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') || v.chars().any(char::is_control) || v.len() > 8192 { return Err(tr("请求头不合法：", "Invalid header: ") + &cut(k, 40)); }
        typed |= k.eq_ignore_ascii_case("content-type");
        out.push((k.clone(), v.clone()));
    }
    if body.is_some() && !typed { out.push(("Content-Type".into(), "text/plain;charset=UTF-8".into())); }
    Ok(FetchReq { binary: None, url: url.into(), method: method.into(), headers: out, body: body.map(str::to_string) })
}
fn fetch(r: &FetchReq,traffic:&platform::Traffic) -> Answer {
    let pairs: Vec<(&str, &str)> = r.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let body = if r.method == "HEAD" { None } else { r.binary.as_deref().or_else(||r.body.as_deref().map(str::as_bytes)) };
    // 跳转后只能是 https：否则本机的服务可以把请求转到内网的 http 地址
    let rep = crate::net::send(&crate::net::Req { method: &r.method, url: &r.url, headers: &pairs, body: body.map(crate::net::Body::Bytes), max: NET as usize, connect_ms: 5000, secs: 15, redirects: 5 }, &|u| crate::net::is_https(u) && url_ok(u))
        .map_err(|e| if e == "返回内容过大" { tr("返回的内容超过 1 MB", "Response is larger than 1 MB") } else { e })?;
    traffic.add(rep.body.len());
    // Valid UTF-8 needs no second copy. Mark binary replies in the internal status bit.
    if r.method == "HEAD" {return Ok((rep.status,String::new()));}
    Ok(match String::from_utf8(rep.body) {
        Ok(s)=>(rep.status,s),
        Err(e)=>(rep.status|0x8000,b64_encode(e.as_bytes())),
    })
}

// ---------- 内存 ----------

/// 限量的分配器。引擎自己的上限用满时，错误可能在引擎内部被丢掉（比如正好断在接 Promise 的地方），脚本无声无息地停住；
/// 在这里记下来就一定说得出原因
struct Capped { used: usize, full: Rc<Cell<bool>> }
impl Capped {
    fn room(&self, more: usize) -> bool { let ok = self.used.checked_add(more).is_some_and(|n| n <= MEMORY); if !ok { self.full.set(true); } ok }
    /// 指针非空，且是这个分配器给的
    unsafe fn size(p: *mut u8) -> usize { if p.is_null() { 0 } else { RustAllocator::usable_size(p) } }
}
// SAFETY: 全部交给 RustAllocator，这里只计数；放不下时返回空指针，是约定允许的
unsafe impl Allocator for Capped {
    fn alloc(&mut self, n: usize) -> *mut u8 { if !self.room(n) { return std::ptr::null_mut(); } let p = RustAllocator.alloc(n); self.used += unsafe { Self::size(p) }; p }
    fn calloc(&mut self, k: usize, n: usize) -> *mut u8 {
        if !self.room(k.checked_mul(n).unwrap_or(usize::MAX)) { return std::ptr::null_mut(); }
        let p = RustAllocator.calloc(k, n);
        self.used += unsafe { Self::size(p) };
        p
    }
    unsafe fn dealloc(&mut self, p: *mut u8) { self.used -= Self::size(p); RustAllocator.dealloc(p) }
    unsafe fn realloc(&mut self, p: *mut u8, n: usize) -> *mut u8 {
        let old = Self::size(p);
        if n > old && !self.room(n - old) { return std::ptr::null_mut(); }
        let q = RustAllocator.realloc(p, n);
        // 失败时原来的还在；n 为 0 是释放
        if !q.is_null() || n == 0 { self.used = self.used - old + Self::size(q); }
        q
    }
    unsafe fn usable_size(p: *mut u8) -> usize { RustAllocator::usable_size(p) }
}

// ---------- 一个插件 ----------

struct Timer { id: u32, at: Instant, every: Option<Duration> }
use crate::live::PeerLayer;
type PeerMap = Rc<RefCell<HashMap<String, Vec<PeerLayer>>>>;
type DirtyPeers = Rc<RefCell<Vec<String>>>;

fn peers_json(map: &HashMap<String, Vec<PeerLayer>>, self_id: &str, filter_id: &str) -> String {
    let mut keys: Vec<&String> = map.keys().filter(|k| k.as_str() != self_id && (filter_id.is_empty() || k.as_str() == filter_id)).collect();
    keys.sort();
    let mut items = Vec::new();
    for pid in keys {
        if let Some(list) = map.get(pid) {
            for l in list.iter().filter(|l| l.w >= 1.0 && l.h >= 1.0) {
                items.push(format!("{{\"id\":{},\"name\":{},\"x\":{:.1},\"y\":{:.1},\"w\":{:.1},\"h\":{:.1},\"hit\":{},\"screen\":{}}}", quote(pid), quote(&l.name), l.x, l.y, l.w, l.h, l.hit, quote(&l.screen)));
            }
        }
    }
    format!("[{}]", items.join(","))
}

/// 脚本和宿主共用的部分；只在各接口里短暂借用
#[derive(Default)]
struct Shared {
    platform: Option<Box<platform::State>>,
    metrics: platform::Metrics,
    grant:Option<crate::plugin::folder::Grant>, last_pick:Option<Instant>,
    web: Option<std::process::Child>,
    slow: u8, elapsed: u64,
    id: String, dir: PathBuf, data: PathBuf, perms: Vec<String>, rev: u32,
    /// 这一轮写的、上次发出去的
    now: Vec<(usize, String)>, last: [Option<String>; KEYS.len()],
    says: Vec<String>, sets: Vec<(String, String)>, hints: Vec<(String, String)>, peers: Vec<(String, String)>,
    peer_layers: PeerMap, peers_dirty: DirtyPeers, want_peers: bool,
    bridge: bool, peer_depth: u8, sent: usize,
    motion: Option<(f32, f32)>,
    renderer: Option<crate::layer::Renderer>,
    /// 等着写盘的数据和最晚什么时候写；磁盘上现在那份的摘要
    store: Option<String>, save_at: Option<Instant>, saved: Option<u64>, timers: Vec<Timer>, jobs: VecDeque<Job>, busy: usize,
    /// 没人处理的 Promise 错误
    lost: Vec<String>,
}
impl Shared {
    fn close_web(&mut self) {
        if let Some(mut c)=self.web.take(){ let _=c.kill(); let _=c.wait(); }
    }
    fn web(&mut self,name:&str,w:u32,h:u32)->Result<(),String>{
        use std::os::windows::process::CommandExt;
        if !self.may("run"){return Err("permissions=run".into());}
        if name.is_empty() {self.close_web();return Ok(());}
        if !plain(name) || !name.ends_with(".html") || !self.dir.join(name).is_file() {return Err("expected a local HTML file".into());}
        let exe=std::env::current_exe().map_err(|e|e.to_string())?.with_file_name("webview").join("DeskGlaze.Web.exe");
        if !exe.is_file(){return Err("optional DeskGlaze.Web component is not installed".into());}
        self.close_web();
        self.web=Some(std::process::Command::new(exe).arg(std::process::id().to_string()).arg(self.dir.join(name))
            .arg(self.data.join("web")).arg(w.clamp(240,2000).to_string()).arg(h.clamp(160,1600).to_string())
            .creation_flags(0x0800_0000).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()).spawn().map_err(|e|e.to_string())?);
        Ok(())
    }

    fn may(&self, p: &str) -> bool { self.perms.iter().any(|x| x == p) }
    /// 这一轮说得太多时不收，返回收没收下
    fn say(&mut self, t: &str, rest: &str) -> bool { let ok = self.says.len() < SAYS; if ok { self.says.push(format!("{{\"t\":\"{t}\",\"id\":{}{rest}}}", quote(&self.id))); } ok }
    /// 把存的数据写下去。和磁盘上的一样就不写；last 是插件正在退出，这时数据文件已被删掉（卸载了）就不再写回来
    fn save(&mut self, last: bool) {
        self.save_at = None;
        let Some(t) = self.store.take() else { return };
        let (tmp, dst, sum) = (self.data.join("storage.tmp"), self.data.join("storage.json"), digest(&t));
        let there = std::fs::metadata(&dst).ok().map(|m| m.len());
        if self.saved == Some(sum) && there == Some(t.len() as u64) || last && self.saved.is_some() && there.is_none() { return; }
        match std::fs::create_dir_all(&self.data).and_then(|_| std::fs::write(&tmp, t)).and_then(|_| std::fs::rename(&tmp, &dst)) {
            Ok(()) => self.saved = Some(sum),
            Err(e) => self.fail(&format!("storage: {e}")),
        }
    }
    fn fail(&mut self, s: &str) { self.say("error", &format!(",\"text\":{}", quote(&cut(s, 500)))); }
}
type Share = Rc<RefCell<Shared>>;
fn digest(s: &str) -> u64 { use std::hash::{Hash, Hasher}; let mut h = std::hash::DefaultHasher::new(); s.hash(&mut h); h.finish() }

/// 先放函数再放运行时：字段按顺序释放，运行时必须最后走
struct Plug { event: Persistent<Function<'static>>, fire: Persistent<Function<'static>>, done: Persistent<Function<'static>>, ctx: Context, rt: Runtime, s: Share, end: Rc<Cell<Instant>>, /** 这一轮开始时线程用掉的 CPU 时间 */ cpu: Rc<Cell<u64>>, hit: Rc<Cell<bool>>, /** 内存用满过 */ full: Rc<Cell<bool>>, strikes: u8, /** 上一轮没跑完的 Promise */ again: bool, gen: u32 }

/// 停用、重新载入、超时停掉、子进程退出都会走到这里：没写完的数据写下去
impl Drop for Plug { fn drop(&mut self) { if let Ok(mut s) = self.s.try_borrow_mut() { s.close_web(); s.save(true); } } }

fn no_room() -> String { tr("内存超过 32 MB，已中断", "Stopped: out of memory (32 MB limit)") }
/// 出错的内容和位置：「TypeError: … at f (main.js:3:5)」
fn explain(v: &Value) -> String {
    match v.as_exception() {
        Some(e) => {
            let name = e.as_object().get::<_, Coerced<String>>("name").map(|n| n.0).unwrap_or_else(|_| "Error".into());
            format!("{name}: {}\n{}", e.message().unwrap_or_default(), e.stack().unwrap_or_default()).trim().into()
        }
        // 内存用满时引擎连错误对象都建不出来，只给一个 null
        None if v.is_null() => no_room(),
        None => v.get::<Coerced<String>>().map(|s| s.0).unwrap_or_else(|_| "?".into()),
    }
}

/// file 出现在错误位置里；wait：顶层能不能写 await
fn named(file: &str, wait: bool) -> EvalOptions { let mut o = EvalOptions::default(); (o.filename, o.promise) = (Some(file.into()), wait); o }

impl Plug {
    fn new(info: &str, file: &str, s: Shared, gen: u32) -> Result<Plug, String> {
        let src = read(&s.dir, file)?;
        let bad = |e: rquickjs::Error| e.to_string();
        let full = Rc::new(Cell::new(false));
        let rt = Runtime::new_with_alloc(Capped { used: 0, full: full.clone() }).map_err(bad)?;
        rt.set_max_stack_size(STACK);
        let (end, hit) = (Rc::new(Cell::new(Instant::now() + TURN)), Rc::new(Cell::new(false)));
        let cpu = Rc::new(Cell::new(platform::cpu_time()));
        let (e, h, from) = (end.clone(), hit.clone(), cpu.clone());
        rt.set_interrupt_handler(Some(Box::new(move || {
            let now = Instant::now();
            if now <= e.get() { return false; }
            if let Some(more) = turn_left(platform::cpu_time().saturating_sub(from.get())) { e.set(now + more); return false; }
            h.set(true);
            true
        })));
        let s: Share = Rc::new(RefCell::new(s));
        let q = s.clone();
        // 先报没人处理、随后又接上了的，去掉
        rt.set_host_promise_rejection_tracker(Some(Box::new(move |_, _, why, handled| {
            let t = explain(&why);
            let mut q = q.borrow_mut();
            if !handled { if q.lost.len() < SAYS { q.lost.push(t); } } else if let Some(i) = q.lost.iter().rposition(|x| *x == t) { q.lost.remove(i); }
        })));
        let ctx = Context::full(&rt).map_err(bad)?;
        let (event, fire, done) = ctx.with(|c| -> Result<_, String> {
            let make = || -> rquickjs::Result<_> {
                let extension = if s.borrow().platform.is_some() {
                    Some(c.eval_with_options::<Function,_>(include_str!("plugin/platform.js"),named("deskglaze-api11", false))?)
                } else {None};
                let o: Object = c.eval_with_options::<Function, _>(PRELUDE, named("deskglaze", false))?.call((native(&c, &s)?, info,extension))?;
                let f = |k: &str| -> rquickjs::Result<_> { Ok(Persistent::save(&c, o.get::<_, Function>(k)?)) };
                Ok((f("event")?, f("fire")?, f("done")?))
            };
            make().catch(&c).map_err(|e| e.to_string())
        })?;
        let mut p = Plug { event, fire, done, ctx, rt, s, end, cpu, hit, full, strikes: 0, again: false, gen };
        let name = file.to_string();
        // 顶层可以直接写 await；出错时变成没人处理的 Promise，和别的错误一样报出来
        p.turn(move |c, _| c.eval_with_options::<Value, _>(src, named(&name, true)).map(|_| ()));
        Ok(p)
    }
    /// 进一次脚本，再把引出的 Promise 跑完；都算在同一个时限里
    fn turn(&mut self, f: impl for<'js> FnOnce(&Ctx<'js>, &Plug) -> rquickjs::Result<()>) {
        let start=Instant::now();
        let cpu=self.s.borrow().metrics.sampling().then(platform::cpu_time);
        self.end.set(start + TURN);
        self.cpu.set(platform::cpu_time());
        self.hit.set(false);
        self.full.set(false);
        let mut errs: Vec<String> = vec![];
        self.ctx.with(|c| {
            let mut late = false;
            if f(&c, self).is_err() { let v = c.catch(); late = self.hit.get(); if !late { errs.push(explain(&v)); } }
            // 超时后剩下的留到下一轮，先让别的插件走
            while !late {
                let Err(e) = c.drain_jobs() else { break };
                late = self.hit.get();
                if !late { errs.push(e.into_value(&c).map(|v| explain(&v)).unwrap_or_else(|e| e.to_string())); }
            }
        });
        let late = self.hit.get();
        self.again = late && self.rt.is_job_pending();
        self.strikes = if late { self.strikes + 1 } else { 0 };
        let mut s = self.s.borrow_mut();
        errs.extend(std::mem::take(&mut s.lost));
        if let Some(cpu)=cpu {s.metrics.cpu+=platform::cpu_time().saturating_sub(cpu);}
        s.elapsed=start.elapsed().as_micros() as u64;
        s.slow=if s.elapsed>32000 {s.slow.saturating_add(1)} else {s.slow.saturating_sub(1)};
        if late { errs.push(tr("脚本运行超过 2 秒，已中断", "The script ran for more than 2 seconds and was stopped")); }
        if self.full.get() && !errs.contains(&no_room()) { errs.push(no_room()); }
        for e in &errs { s.fail(e); }
        drop(s);
        // 内存用满时，断开的循环引用尽快收回来
        if !errs.is_empty() { self.rt.run_gc(); }
    }
    fn event(&mut self, name: &str, data: &str) {
        if name=="metrics" {
            let mut s=self.s.borrow_mut();
            let msg=platform::stats(&mut s,self.rt.memory_usage().memory_used_size as u64);
            s.say("stats",&format!(",\"text\":{}",quote(&msg)));
            return;
        }
        if name=="soundPolicy" {
            if let Some(p)=self.s.borrow_mut().platform.as_mut(){p.sound.quiet(data=="true");}
            return;
        }
        if name=="drop" {
            let Some(data)=platform::dropped(&mut self.s.borrow_mut(),data) else {return};
            self.turn(|c,p|p.event.clone().restore(c)?.call((name,data)));
            return;
        }
        if name == "window" && !self.s.borrow().may("window") { return; }
        // 换了搜索词，结果碰巧一样也要再发一次：主程序靠它知道列表已经是新的
        if name == "input" { self.s.borrow_mut().last[UI] = None; }
        self.turn(|c, p| p.event.clone().restore(c)?.call((name, data)));
    }
    fn answer(&mut self, call: u32, r: Answer) {
        self.s.borrow_mut().busy -= 1;
        let (ok, code, text) = match r { Ok((n, t)) => (true, n, t), Err(e) => (false, 0, e) };
        self.turn(|c, p| p.done.clone().restore(c)?.call((call, ok, code, text)));
    }
    fn due(&self) -> Option<Instant> { if self.again { return Some(Instant::now()); } let s = self.s.borrow(); s.timers.iter().map(|t| t.at).chain(s.save_at).min() }
    fn tick(&mut self) {
        if std::mem::take(&mut self.again) { self.turn(|_, _| Ok(())); }
        let now = Instant::now();
        let ids: Vec<u32> = {
            let mut s = self.s.borrow_mut();
            let mut v: Vec<(Instant, u32)> = s.timers.iter().filter(|t| t.at <= now).map(|t| (t.at, t.id)).collect();
            v.sort();
            let min=if s.slow>=3 {Duration::from_millis(250)} else {Duration::ZERO};
            for t in &mut s.timers { if let Some(e) = t.every.filter(|_| t.at <= now) { t.at = now + e.max(min); } }
            s.timers.retain(|t| t.at > now);
            v.into_iter().map(|t| t.1).collect()
        };
        for id in ids { if self.strikes >= STRIKES { break; } self.turn(|c, p| p.fire.clone().restore(c)?.call((id,))); }
    }
    /// 开始排队的联网和命令
    fn pump(&self, tx: &Door) {
        let mut s = self.s.borrow_mut();
        while s.busy < JOBS {
            let Some(j) = s.jobs.pop_front() else { break };
            s.busy += 1;
            let (id, gen, dir, t) = (s.id.clone(), self.gen, s.dir.clone(), tx.clone());
            let call = j.call;
            let data = s.data.clone();
            let traffic=s.metrics.net.clone();
            let ok = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &j.work {
                    Work::Resource(r)=>r.run(&dir,&data),
                    Work::Run { cmd, secs } => crate::plugin::exec(cmd, &dir, *secs, 256).map(|o| (0, o)),
                    Work::Directory {grant,op,name}=>grant.run(&id,op,name).map(|body|(0,body)),
                    Work::Native {method,arg} => native_job(&dir,method,arg).map(|v|(0,v.to_string())),
                    Work::File {name,value} => plugin_file(&data,name,value.as_deref()).map(|body|(0,body)),
                    Work::Fetch { req } => fetch(req,&traffic),
                    Work::CopyData { class, title, dw_data, data, reply_at, reply_dw, timeout_ms, want_bytes, expect_reply } => {
                        copy_data(class, title.as_deref(), *dw_data, data.clone(), *reply_at, *reply_dw, *timeout_ms, *want_bytes, *expect_reply)
                    }
                    Work::Pipe { name, data, message_mode, write_only, timeout_ms, want_bytes } => {
                        ipc_pipe(name, data.clone(), *message_mode, *write_only, *timeout_ms, *want_bytes)
                    }
                    Work::ListPipes { prefix } => ipc_list_pipes(prefix),
                })).unwrap_or_else(|_| Err("worker panic".into()));
                let _ = t.send(Msg::Done(id, gen, call, r));
            }).is_ok();
            if !ok { let _ = tx.send(Msg::Done(s.id.clone(), self.gen, call, Err("thread".into()))); }
        }
    }
    /// 一轮结束：存数据，变了的内容合成一条发出去
    fn flush(&self, out: &mut Vec<String>) {
        let mut s = self.s.borrow_mut();
        s.sent = 0;
        if s.save_at.is_some_and(|t| t <= Instant::now()) { s.save(false); }
        let mut o = String::new();
        for (k, v) in std::mem::take(&mut s.now) {
            if s.last[k].as_ref() == Some(&v) { continue; }
            if let Some(patch)=(k==UI && v.len()>1024 && s.rev!=0).then(||s.last[k].as_deref().and_then(|old|ui_patch(old,&v))).flatten() {
                o+=&format!(",\"patch\":{patch}");
            } else {
                o += &format!(",\"{}\":{v}", KEYS[k]);
            }
            s.last[k] = Some(v);
        }
        if !o.is_empty() {
            if s.rev!=0 {o+=&format!(",\"rev\":{}",s.rev);}
            out.push(format!("{{\"t\":\"out\",\"id\":{}{o}}}", quote(&s.id)));
        }
        out.extend(s.sets.drain(..).map(|(_, line)| line));
        out.extend(s.hints.drain(..).map(|(_, line)| line));
        out.append(&mut s.says);
    }
}

/// Reduce IPC and main-process validation for large flat lists. Layout changes,
/// unknown tags and column trees always send a full snapshot.
fn ui_patch(old:&str,new:&str)->Option<String>{
    use serde_json::Value;
    let before:Vec<Value>=serde_json::from_str(old).ok()?;
    let after:Vec<Value>=serde_json::from_str(new).ok()?;
    if before.len()!=after.len() || after.len()>crate::panel::MAX {return None;}
    let mut patch=vec![];
    for (index,(a,b)) in before.iter().zip(&after).enumerate(){
        let tag=b.get("tag")?.as_str()?;
        if a["tag"]!=b["tag"] || crate::panel::tag(tag).is_none() || matches!(tag,"columns"|"col"|"end") {return None;}
        if a!=b {patch.push(serde_json::json!({"index":index,"row":b}));}
    }
    let data=serde_json::to_string(&patch).ok()?;
    (data.len()<new.len()/2).then_some(data)
}

/// 给 PRELUDE 的底层接口；插件自己的代码拿不到这个对象
fn native<'js>(c: &Ctx<'js>, s: &Share) -> rquickjs::Result<Object<'js>> {
    let o = Object::new(c.clone())?;
    o.set("decode",Function::new(c.clone(),|s:String|String::from_utf8_lossy(&b64_decode(&s,FILE).unwrap_or_default()).into_owned())?)?;
    if s.borrow().platform.is_some() { platform::bind(c,s,&o)?; }
    fn oops(c: &Ctx, t: &str) -> rquickjs::Error { Exception::throw_message(c, t) }
    let q = s.clone();
    o.set("put", Function::new(c.clone(), move |c: Ctx<'js>, k: usize, v: String| -> rquickjs::Result<()> {
        if k >= KEYS.len() { return Ok(()); }
        if v.len() > PUT { return Err(oops(&c, &tr("内容超过 256 KB", "Content is larger than 256 KB"))); }
        let mut q = q.borrow_mut();
        q.now.retain(|x| x.0 != k);
        q.now.push((k, v));
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("request", Function::new(c.clone(),move |v:String| -> bool {
        let mut q=q.borrow_mut();
        let rev=q.rev;
        v.len()<=PEER_PUT && q.say("rpc",&format!(",\"rev\":{rev},\"body\":{}",quote(&v)))
    })?)?;
    let q=s.clone();
    o.set("notify", Function::new(c.clone(), move |t: String, sub: String, icon: String| q.borrow_mut().say("notify", &format!(",\"title\":{},\"sub\":{},\"icon\":{}", quote(&cut(&t, 80)), quote(&cut(&sub, 200)), quote(&cut(&icon, 16)))))?)?;
    let q = s.clone();
    o.set("open", Function::new(c.clone(), move |t: String, a: String| q.borrow_mut().say("open", &format!(",\"target\":{},\"args\":{}", quote(&cut(&t, 2000)), quote(&cut(&a, 2000)))))?)?;
    let q = s.clone();
    o.set("set", Function::new(c.clone(), move |k: String, v: String| {
        if !crate::plugin::write_key(&k) { return; }
        let mut s = q.borrow_mut();
        // 使用独立队列避免被大量日志挤丢；保留最多 2048 字符，供主进程先剥离控制字符再按字段限长。
        let rev = s.rev;
        let line = format!("{{\"t\":\"set\",\"id\":{},\"rev\":{rev},\"k\":{},\"v\":{}}}", quote(&s.id), quote(&k), quote(&cut(&v, 2048)));
        if let Some(entry) = s.sets.iter_mut().find(|entry| entry.0 == k) { entry.1 = line; }
        else {
            if s.sets.len() >= SETS { return; }
            s.sets.push((k, line));
        }
    })?)?;
    let q = s.clone();
    o.set("log", Function::new(c.clone(), move |l: String, t: String| q.borrow_mut().say("log", &format!(",\"level\":{},\"text\":{}", quote(&l), quote(&cut(&t, 500)))))?)?;
    let q = s.clone();
    o.set("found", Function::new(c.clone(), move |c: Ctx<'js>, n: u32, v: String| -> rquickjs::Result<()> {
        if v.len() > PUT { return Err(oops(&c, &tr("内容超过 256 KB", "Content is larger than 256 KB"))); }
        q.borrow_mut().say("results", &format!(",\"n\":{n},\"list\":{v}"));
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("layer", Function::new(c.clone(), move |c: Ctx<'js>, name: String, v: String, meta: String| -> rquickjs::Result<()> {
        let mut q = q.borrow_mut();
        if !q.may("layer") { return Err(oops(&c, &(tr("没有权限，请在 plugin.ini 里写上 permissions=", "Permission denied. Add to plugin.ini: permissions=") + "layer"))); }
        if v.len() > PUT { return Err(oops(&c, &tr("内容超过 256 KB", "Content is larger than 256 KB"))); }
        let short = cut(&name, 40);
        // 主程序收不到的，也不告诉别的插件
        let motion = q.motion;
        if let Some(renderer) = &mut q.renderer {
            // 和旧协议用同样的长度、路径、坐标与指令校验。draw 永远不进主进程的管道。
            let msg = format!("{{\"t\":\"layer\",\"name\":{},\"v\":{v}}}", quote(&short));
            if let Some(crate::live::Msg { what: crate::live::What::Layer(mut patch), .. }) = crate::live::parse(&msg) {
                patch.motion = motion;
                renderer.submit(patch);
            }
            return Ok(());
        }
        let source = q.motion.map(|(x, y)| format!(",\"mx\":{x},\"my\":{y}")).unwrap_or_default();
        if !q.say("layer", &format!(",\"name\":{},\"v\":{v}{source}", quote(&short))) || q.bridge { return Ok(()); }
        let mut moved = false;
        {
            let mut map = q.peer_layers.borrow_mut();
            if meta.is_empty() {
                if let Some(list) = map.get_mut(&q.id) {
                    let before = list.len();
                    list.retain(|l| l.name != short);
                    moved = list.len() != before;
                }
            } else {
                let mut it = meta.split(',');
                let num = |s: Option<&str>, lo: f32, hi: f32| s.and_then(|t| t.parse::<f32>().ok()).filter(|n| n.is_finite()).map(|n| n.clamp(lo, hi));
                let (nx, ny, nw, nh) = (num(it.next(), -20000.0, 20000.0), num(it.next(), -20000.0, 20000.0), num(it.next(), 0.0, 20000.0), num(it.next(), 0.0, 20000.0));
                let nhit = it.next().and_then(|t| match t { "1" => Some(true), "0" => Some(false), _ => None });
                // 前面带个 @ 才是写了
                let on = it.next().and_then(|t| t.strip_prefix('@')).map(|t| cut(t, 40));
                let list = map.entry(q.id.clone()).or_default();
                if let Some(item) = list.iter_mut().find(|l| l.name == short) {
                    let prev = item.clone();
                    if let Some(x) = nx { item.x = x; }
                    if let Some(y) = ny { item.y = y; }
                    if let Some(w) = nw { item.w = w; }
                    if let Some(h) = nh { item.h = h; }
                    if let Some(hit) = nhit { item.hit = hit; }
                    if let Some(on) = on { item.screen = on; }
                    moved = *item != prev;
                } else if list.len() < 16 {
                    list.push(PeerLayer { name: short, x: nx.unwrap_or(0.0), y: ny.unwrap_or(0.0), w: nw.unwrap_or(0.0), h: nh.unwrap_or(0.0), hit: nhit.unwrap_or(true), deep: false, screen: on.unwrap_or_default() });
                    moved = true;
                }
            }
        }
        if moved {
            let id = q.id.clone();
            let mut dirty = q.peers_dirty.borrow_mut();
            if !dirty.iter().any(|x| x == &id) { dirty.push(id); }
        }
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("poke", Function::new(c.clone(), move |c: Ctx<'js>, id: f64, x: f64, y: f64, on: String| -> rquickjs::Result<()> {
        let mut q = q.borrow_mut();
        if !q.may("layer") { return Err(oops(&c, &(tr("没有权限，请在 plugin.ini 里写上 permissions=", "Permission denied. Add to plugin.ini: permissions=") + "layer"))); }
        if !(id >= 1.0 && id <= u32::MAX as f64) { return Ok(()); }
        let n = |v: f64| if v.is_finite() { format!("{:.1}", v.clamp(-1000.0, 1000.0)) } else { "null".into() };
        let on = if on.is_empty() { on } else { format!(",\"screen\":{}", quote(&cut(&on, 40))) };
        q.say("poke", &format!(",\"n\":{},\"x\":{},\"y\":{}{on}", id as u32, n(x), n(y)));
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("peers", Function::new(c.clone(), move |c: Ctx<'js>, filter: String| -> rquickjs::Result<String> {
        let q = q.borrow();
        if !q.may("layer") { return Err(oops(&c, &(tr("没有权限，请在 plugin.ini 里写上 permissions=", "Permission denied. Add to plugin.ini: permissions=") + "layer"))); }
        let out = peers_json(&q.peer_layers.borrow(), &q.id, filter.trim());
        Ok(out)
    })?)?;
    let q = s.clone();
    o.set("wantPeers", Function::new(c.clone(), move |on: bool| { q.borrow_mut().want_peers = on; })?)?;
    let q = s.clone();
    o.set("send", Function::new(c.clone(), move |c: Ctx<'js>, to: String, v: String| -> rquickjs::Result<()> {
        let mut q = q.borrow_mut();
        if !q.may("layer") { return Err(oops(&c, &(tr("没有权限，请在 plugin.ini 里写上 permissions=", "Permission denied. Add to plugin.ini: permissions=") + "layer"))); }
        if v.len() > PEER_PUT { return Err(oops(&c, &tr("消息内容超过 16 KB", "Message is larger than 16 KB"))); }
        let target = cut(to.trim(), 40);
        if target.is_empty() { return Ok(()); }
        if q.bridge {
            // 和同进程的分发一样，允许一次回复，避免两个监听器无限互发。
            if q.sent < PEERS && q.peer_depth < 2 {
                let reply = q.peer_depth;
                q.sent += 1;
                q.say("peer", &format!(",\"to\":{},\"body\":{},\"reply\":{reply}", quote(&target), quote(&v)));
            }
        } else if q.peers.len() < PEERS { q.peers.push((target, v)); }
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("hints", Function::new(c.clone(), move |c: Ctx<'js>, k: String, v: String| -> rquickjs::Result<()> {
        if !crate::plugin::write_key(&k) { return Ok(()); }
        if v.len() > 32 * 1024 { return Err(oops(&c, &tr("下拉建议太大", "Too many hint bytes"))); }
        let mut s = q.borrow_mut();
        let line = format!("{{\"t\":\"hints\",\"id\":{},\"rev\":{},\"k\":{},\"list\":{v}}}", quote(&s.id), s.rev, quote(&k));
        if let Some(entry) = s.hints.iter_mut().find(|entry| entry.0 == k) { entry.1 = line; }
        else {
            if s.hints.len() >= HINTS { return Ok(()); }
            s.hints.push((k, line));
        }
        Ok(())
    })?)?;
    // 先取文字再借用：取的时候可能运行脚本里的 getter
    let q = s.clone();
    o.set("fail", Function::new(c.clone(), move |v: Value<'js>| { let t = explain(&v); q.borrow_mut().fail(&t); })?)?;
    let q = s.clone();
    o.set("timer", Function::new(c.clone(), move |c: Ctx<'js>, id: u32, ms: f64, again: bool| -> rquickjs::Result<()> {
        let mut q = q.borrow_mut();
        if q.timers.len() >= TIMERS { return Err(oops(&c, &tr("定时器太多", "Too many timers"))); }
        let d = Duration::from_millis(ms.max(if again { 100.0 } else { 4.0 }).min(86_400_000.0 * 24.0) as u64);
        q.timers.push(Timer { id, at: Instant::now() + d, every: again.then_some(d) });
        Ok(())
    })?)?;
    let q = s.clone();
    o.set("untimer", Function::new(c.clone(), move |id: u32| q.borrow_mut().timers.retain(|t| t.id != id))?)?;
    let q = s.clone();
    o.set("store", Function::new(c.clone(), move |c: Ctx<'js>, t: String| -> rquickjs::Result<()> {
        if t.len() > FILE { return Err(oops(&c, &tr("保存的数据超过 1 MB", "Stored data is larger than 1 MB"))); }
        let mut q = q.borrow_mut();
        // 从第一次改动算起，一直在改也会按时写
        q.save_at.get_or_insert_with(|| Instant::now() + SAVE);
        q.store = Some(t);
        Ok(())
    })?)?;
    // 上次存的；没有或者太大就当作空的
    let old = s.borrow().data.join("storage.json");
    let old = std::fs::metadata(&old).ok().filter(|m| m.len() <= FILE as u64).and_then(|_| std::fs::read_to_string(&old).ok());
    s.borrow_mut().saved = old.as_deref().map(digest);
    o.set("saved", old.unwrap_or_default())?;
    let q = s.clone();
    o.set("read", Function::new(c.clone(), move |c: Ctx<'js>, n: String| { let d = q.borrow().dir.clone(); read(&d, &n).map_err(|e| oops(&c, &e)) })?)?;
    let q = s.clone();
    o.set("directory",Function::new(c.clone(),move |c:Ctx<'js>,call:u32,op:String,name:String|->rquickjs::Result<()> {
        let grant={
            let mut state=q.borrow_mut();
            if !state.may("files") {return Err(oops(&c,"permissions=files"));}
            if op=="choose" {
                if state.last_pick.is_some_and(|t|t.elapsed().as_secs()<5){return Err(oops(&c,"picker throttled"));}
                state.last_pick=Some(Instant::now());
            }
            if name.len()>1024 {return Err(oops(&c,"file name too long"));}
            state.grant.get_or_insert_default().clone()
        };
        add(&q,"files",call,||Ok(Work::Directory{grant,op,name})).map_err(|e|oops(&c,&e))
    })?)?;
    let q=s.clone();
    o.set("web",Function::new(c.clone(),move |c:Ctx<'js>,name:String,w:u32,h:u32|->rquickjs::Result<()> {
        q.borrow_mut().web(&name,w,h).map_err(|e|oops(&c,&e))
    })?)?;
    let q=s.clone();
    o.set("native",Function::new(c.clone(),move |c:Ctx<'js>,call:u32,method:String,arg:String|->rquickjs::Result<()> {
        let permission=match method.as_str() {
            "clipRead"|"clipWrite"=>"clipboard","screens"=>"layout","wallSet"=>"wallpaper","radio"|"mic"=>"devices",
            "power"|"disk"=>"",_=>return Err(oops(&c,"unknown system request"))
        };
        add(&q,permission,call,||{
            if arg.len()>FILE {return Err("size".into());}
            Ok(Work::Native{method,arg})
        }).map_err(|e|oops(&c,&e))
    })?)?;
    let q=s.clone();
    o.set("file",Function::new(c.clone(),move |c:Ctx<'js>, call:u32, name:String, value:Option<String>| -> rquickjs::Result<()> {
        add(&q,"files",call, || {
            if !plain(&name) || name.len()>120 || value.as_ref().is_some_and(|v|v.len()>FILE) {return Err("invalid file or size".into());}
            Ok(Work::File{name,value})
        }).map_err(|e|oops(&c,&e))
    })?)?;
    let q=s.clone();
    o.set("run", Function::new(c.clone(), move |c: Ctx<'js>, call: u32, cmd: String, secs: f64| -> rquickjs::Result<()> { add(&q, "run", call, || Ok(Work::Run { cmd, secs: secs.clamp(1.0, 60.0) as u32 })).map_err(|e| oops(&c, &e)) })?)?;
    let q = s.clone();
    o.set("fetch", Function::new(c.clone(), move |c: Ctx<'js>, call: u32, url: String, method: String, h: Array<'js>, body: Option<String>, bytes: rquickjs::function::Opt<rquickjs::ArrayBuffer<'js>>| -> rquickjs::Result<()> {
        let h: Vec<String> = h.iter::<String>().collect::<rquickjs::Result<_>>()?;
        let counter=q.borrow().metrics.net.clone();
        add(&q, "net", call, || {
            let mut req=request(&url,&method,&h,body.as_deref())?;
            if let Some(data)=bytes.0 {
                // SAFETY: copied before returning control to JS or queuing the worker.
                let b=unsafe{data.as_bytes()}.ok_or("detached buffer")?;
                if b.len()>BODY {return Err("body exceeds 256 KiB".into())}
                req.binary=Some(b.to_vec());
            }
            counter.add(req.binary.as_ref().map_or_else(||body.as_ref().map_or(0,String::len),Vec::len));
            Ok(Work::Fetch{req})
        }).map_err(|e| oops(&c, &e))
    })?)?;
    let q = s.clone();
    o.set("copyData", Function::new(c.clone(), move |c: Ctx<'js>, call: u32, cfg: Object<'js>| -> rquickjs::Result<()> {
        let class: String = cfg.get::<_, Option<String>>("class")?.unwrap_or_default();
        let title: Option<String> = cfg.get("title")?;
        let dw_data: f64 = cfg.get::<_, Option<f64>>("dwData")?.unwrap_or(0.0);
        let req_text: Option<String> = cfg.get("text")?;
        let req_b64: Option<String> = cfg.get("b64")?;
        let reply_at: f64 = cfg.get::<_, Option<f64>>("replyAt")?.unwrap_or(-1.0);
        let reply_dw: f64 = cfg.get::<_, Option<f64>>("replyDwData")?.unwrap_or(-1.0);
        let timeout_ms: f64 = cfg.get::<_, Option<f64>>("timeout")?.unwrap_or(1500.0);
        let want_bytes: bool = cfg.get::<_, Option<bool>>("wantBytes")?.unwrap_or(false);
        let expect_reply: bool = cfg.get::<_, Option<bool>>("expectReply")?.unwrap_or(true);
        add(&q, "ipc", call, || {
            ipc_clean(&class, "class", false)?;
            let title = match title.filter(|t| !t.is_empty()) { Some(t) => { ipc_clean(&t, "title", true)?; Some(t) } None => None };
            if !dw_data.is_finite() || dw_data.fract() != 0.0 || dw_data < 0.0 || dw_data > u32::MAX as f64 { return Err(tr("dwData 不合法", "Invalid dwData")); }
            let data = parse_ipc_payload(req_text, req_b64)?;
            let reply_at = if reply_at == -1.0 { None } else if reply_at.is_finite() && reply_at.fract() == 0.0 && reply_at >= 0.0 {
                let off = reply_at as usize;
                if off.checked_add(4).is_none_or(|e| e > data.len()) { return Err(tr("replyAt 超出请求体范围", "replyAt is out of bounds")); }
                Some(off)
            } else { return Err(tr("replyAt 不合法", "Invalid replyAt")); };
            let reply_dw = if reply_dw == -1.0 { None } else if reply_dw.is_finite() && reply_dw.fract() == 0.0 && reply_dw >= 0.0 && reply_dw <= u32::MAX as f64 {
                Some(reply_dw as u64)
            } else { return Err(tr("replyDwData 不合法", "Invalid replyDwData")); };
            Ok(Work::CopyData { class: class.trim().into(), title, dw_data: dw_data as u64, data, reply_at, reply_dw, timeout_ms: parse_ipc_timeout(timeout_ms), want_bytes, expect_reply })
        }).map_err(|e| oops(&c, &e))
    })?)?;
    let q = s.clone();
    o.set("pipe", Function::new(c.clone(), move |c: Ctx<'js>, call: u32, cfg: Object<'js>| -> rquickjs::Result<()> {
        let name: String = cfg.get::<_, Option<String>>("name")?.unwrap_or_default();
        let req_text: Option<String> = cfg.get("text")?;
        let req_b64: Option<String> = cfg.get("b64")?;
        let message_mode: bool = cfg.get::<_, Option<bool>>("messageMode")?.unwrap_or(true);
        let write_only: bool = cfg.get::<_, Option<bool>>("writeOnly")?.unwrap_or(false);
        let timeout_ms: f64 = cfg.get::<_, Option<f64>>("timeout")?.unwrap_or(1500.0);
        let want_bytes: bool = cfg.get::<_, Option<bool>>("wantBytes")?.unwrap_or(false);
        add(&q, "ipc", call, || {
            let name = pipe_path(&name)?;
            let data = parse_ipc_payload(req_text, req_b64)?;
            Ok(Work::Pipe { name, data, message_mode, write_only, timeout_ms: parse_ipc_timeout(timeout_ms), want_bytes })
        }).map_err(|e| oops(&c, &e))
    })?)?;
    let q = s.clone();
    o.set("listPipes", Function::new(c.clone(), move |c: Ctx<'js>, call: u32, prefix: String| -> rquickjs::Result<()> {
        add(&q, "ipc", call, || {
            if prefix.trim().is_empty() || prefix.chars().count() > 128 || prefix.contains(['\\', '/']) || prefix.chars().any(char::is_control) {
                return Err(tr("管道前缀不合法", "Invalid pipe prefix"));
            }
            Ok(Work::ListPipes { prefix: prefix.trim().into() })
        }).map_err(|e| oops(&c, &e))
    })?)?;
    Ok(o)
}
// Blocking Windows APIs run on the existing bounded asynchronous worker queue.
fn native_job(dir:&Path,method:&str,arg:&str) -> Result<serde_json::Value,String> {
    use serde_json::json;
    use crate::{tasks,sys};
    match method {
        "clipRead"=>Ok(json!(tasks::clip_all().chars().take(32000).collect::<String>())),
        "clipWrite"=>Ok(json!(tasks::copy_text(arg))),
        "screens"=>Ok(json!(crate::view::displays().into_iter().map(|s|json!({
            "id":crate::view::tag(&s.id),"primary":s.primary,"hz":s.hz,"dpi":s.dpi,
            "x":s.rect.left,"y":s.rect.top,"w":s.rect.right-s.rect.left,"h":s.rect.bottom-s.rect.top
        })).collect::<Vec<_>>())),
        "power"=>Ok(json!({"saver":sys::saver(),"battery":sys::battery_info().map(|b|json!({"percent":b.pct,"ac":b.ac,"charging":b.charging,"seconds":b.left,"watts":b.watt}))})),
        "disk" if arg.len()==1 && arg.as_bytes()[0].is_ascii_alphabetic()=>{
            let path=windows::core::HSTRING::from(format!("{arg}:\\"));
            let(mut free,mut total)=(0,0);
            unsafe {windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(&path,Some(&mut free),Some(&mut total),None).map_err(|e|e.to_string())?;}
            Ok(json!({"free":free,"total":total}))
        }
        "wallSet" if plain(arg) && ["jpg","bmp","png","jpeg"].contains(&arg.rsplit('.').next().unwrap_or("").to_lowercase().as_str()) => {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let f=dir.join(arg);
            if !f.is_file() {return Err("image unavailable".into());}
            let path=windows::core::HSTRING::from(f.as_os_str());
            unsafe { SystemParametersInfoW(SPI_SETDESKWALLPAPER,0,Some(path.as_ptr() as *mut _),SPIF_SENDCHANGE|SPIF_UPDATEINIFILE).map_err(|e|e.to_string())?; }
            Ok(json!(true))
        }
        "radio" if matches!(arg,"wifi:on"|"wifi:off"|"bluetooth:on"|"bluetooth:off")=>{
            sys::set_radio(arg.starts_with("wifi"),arg.ends_with(":on"));Ok(json!(true))
        }
        "mic"=>{
            use windows::Win32::System::Com::*;
            let init=unsafe{CoInitializeEx(None,COINIT_MULTITHREADED)}.is_ok();
            let result=sys::mic_mute(arg.parse().ok());
            if init {unsafe{CoUninitialize()};}
            Ok(json!(result))
        }
        _=>Err("invalid argument".into())
    }
}

// Plugin-owned files, kept separate from storage and host metadata.
fn plugin_file(root: &Path, name:&str, value:Option<&str>) -> Result<String,String> {
    plugin_bytes(root,name,value.map(str::as_bytes)).and_then(|v|String::from_utf8(v).map_err(|_|"not UTF-8".into()))
}
fn plugin_bytes(root:&Path,name:&str,value:Option<&[u8]>)->Result<Vec<u8>,String>{
    use std::os::windows::fs::MetadataExt;
    use std::io::Read;
    if !plain(name) || root.as_os_str().is_empty(){return Err("invalid path".into())}
    let dir=root.join("files");
    std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
    let file=dir.join(name);
    for path in [root,dir.as_path(),file.as_path()] {
        if std::fs::symlink_metadata(path).is_ok_and(|m|m.file_attributes() & 0x400 !=0) {return Err("reparse point".into());}
    }
    if let Some(body)=value {
        if body.len()>FILE {return Err("size".into());}
        std::fs::write(file,body).map_err(|e|e.to_string())?;
        Ok(vec![])
    } else {
        let mut data=vec![];
        std::fs::File::open(file).map_err(|e|e.to_string())?.take(FILE as u64+1).read_to_end(&mut data).map_err(|e|e.to_string())?;
        if data.len()>FILE {return Err("size".into());}
        Ok(data)
    }
}
fn add(s: &Share, perm: &str, call: u32, f: impl FnOnce() -> Result<Work, String>) -> Result<(), String> {
    let mut s = s.borrow_mut();
    if !perm.is_empty() && !s.may(perm) { return Err(tr("没有权限，请在 plugin.ini 里写上 permissions=", "Permission denied. Add to plugin.ini: permissions=") + perm); }
    if s.jobs.len() >= WAIT { return Err(tr("排队的请求太多", "Too many pending requests")); }
    let work=f()?;
    if matches!(work, Work::Resource(platform::Resource::Write(..))) &&
        s.jobs.iter().filter(|j| matches!(j.work, Work::Resource(platform::Resource::Write(..)))).count() >= 4 {
        return Err("binary write queue full".into());
    }
    s.jobs.push_back(Job { call, work });
    Ok(())
}

/// 先留好 JSON 等原来的函数：插件改了全局对象也只影响它自己。内容一律由这里转成 JSON 再交出去，伪造不了别的消息
const PRELUDE: &str = include_str!("plugin/runtime.js");

// ---------- 循环 ----------

enum Msg { Render(u32, crate::layer::Output), /** 主程序来了一行，内容在 Host::feed 里 */ Line, Platform(String,u32,platform::Update), Done(String, u32, u32, Answer), End }
// 输入和后台任务可能比 Host 活得久，最后一个发送端退出后才能关掉唤醒事件。
struct Wake(isize);
impl Drop for Wake {
    fn drop(&mut self) { if self.0 != 0 { unsafe { let _ = CloseHandle(HANDLE(self.0 as _)); } } }
}
/// 带唤醒事件的发送端：短定时等待高精度定时器时，新消息仍能立刻叫醒
#[derive(Clone)]
struct Door { tx: Sender<Msg>, ev: Arc<Wake> }
impl Door {
    fn send(&self, m: Msg) -> Result<(), std::sync::mpsc::SendError<Msg>> {
        self.tx.send(m)?;
        if self.ev.0 != 0 { unsafe { let _ = SetEvent(HANDLE(self.ev.0 as _)); } }
        Ok(())
    }
}
struct Host { list: Vec<Plug>, /** 还没处理的行 */ feed: Arc<Feed>, /** 只用来拆主程序发来的 JSON */ sort: Context, tx: Door, hr: isize, out: Vec<String>, gen: u32, peer_layers: PeerMap, peers_dirty: DirtyPeers, /** 回调里又动了图层，下一次通知的时间 */ peers_at: Option<Instant> }
impl Drop for Host {
    fn drop(&mut self) {
        unsafe {
            if self.hr != 0 { let _ = CloseHandle(HANDLE(self.hr as _)); }
        }
    }
}

impl Host {
    fn new() -> Option<(Host, Receiver<Msg>)> {
        let (tx, rx) = channel();
        let sort = Context::full(&Runtime::new().ok()?).ok()?;
        let ev = unsafe { CreateEventW(None, false, false, None) }.map(|h| h.0 as isize).unwrap_or(0);
        // 仅在短定时 (< 40ms) 时启用高精度等待，平时不改系统全局时钟精度
        let hr = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.map(|h| h.0 as isize).unwrap_or(0);
        Some((Host { list: vec![], feed: Arc::new(Feed::new(LINES, BYTES)), sort, tx: Door { tx, ev: Arc::new(Wake(ev)) }, hr, out: vec![], gen: 0, peer_layers: PeerMap::default(), peers_dirty: DirtyPeers::default(), peers_at: None }, rx))
    }
    fn at(&mut self, id: &str) -> Option<&mut Plug> { self.list.iter_mut().find(|p| p.s.borrow().id == id) }
    fn unload(&mut self, id: &str) {
        if let Some(p)=self.at(id).filter(|p|p.strikes<STRIKES) {p.event("unload","{}");}
        self.list.retain(|p| p.s.borrow().id != id);
        if self.peer_layers.borrow_mut().remove(id).is_some() {
            let mut d = self.peers_dirty.borrow_mut();
            if !d.iter().any(|x| x == id) { d.push(id.into()); }
        }
    }
    fn line(&mut self, l: &str) {
        if l.starts_with(r#"{"t":"paint","#) {
            #[derive(serde::Deserialize)]
            struct Paint { id: String, data: crate::raster::Request }
            if let Ok(req) = serde_json::from_str::<Paint>(l) {
                if let Some(p) = self.at(&req.id) {
                    if let Some(r) = p.s.borrow_mut().renderer.as_mut() { r.paint(req.data); }
                }
            }
            return;
        }
        // (类型, 标识, 事件名, 事件内容或数据目录, 载入时的字段)
        let got = self.sort.with(|c| {
            let r = (|| -> rquickjs::Result<_> {
                let o: Object = c.json_parse(l)?.get()?;
                let s = |k: &str| o.get::<_, Option<String>>(k).map(Option::unwrap_or_default);
                let v: Value = o.get("data")?;
                let motion = v.as_object().and_then(|obj| {
                    if obj.get::<_, String>("type").ok()? != "move" { return None; }
                    Some((obj.get::<_, f64>("x").ok()? as f32, obj.get::<_, f64>("y").ok()? as f32))
                });
                let data = if v.is_null() && s("name")? == "media.progress" { "null".into() }
                    else if v.is_object() || v.is_bool() || v.is_number() { c.json_stringify(v)?.map(|t| t.to_string()).transpose()?.unwrap_or_default() }
                    else { v.get::<Option<String>>()?.unwrap_or_else(|| "{}".into()) };
                Ok((s("t")?, s("id")?, s("name")?, data, s("dir")?, s("file")?, o.get::<_, Option<Vec<String>>>("perms")?.unwrap_or_default(), o.get::<_, Option<u32>>("rev")?.unwrap_or_default(),o.get::<_,Option<u32>>("level")?.unwrap_or_default(),o.get::<_,Option<bool>>("quiet")?.unwrap_or_default(), o.get::<_, Option<bool>>("bridge")?.unwrap_or_default(), motion))
            })();
            if r.is_err() { c.catch(); }
            r
        });
        let Ok((t, id, name, data, dir, file, perms, rev,level,quiet,bridge,motion)) = got else { return };
        match t.as_str() {
            "load" => {
                self.unload(&id);
                self.gen += 1;
                let platform=(level>=11).then(||Box::new(platform::State::new(&id,self.gen,self.tx.clone(),quiet)));
                let layout = bridge.then(|| serde_json::from_str::<serde_json::Value>(l).ok()).flatten()
                    .and_then(|mut v| serde_json::from_value::<crate::layer::Layout>(v["layout"].take()).ok());
                let mut renderer = layout.and_then(|layout| {
                    let (tx,gen) = (self.tx.clone(), self.gen);
                    crate::layer::Renderer::new(id.clone(), dir.clone().into(), level >= 8,
                        level >= 11 && perms.iter().any(|p| p == "files"), layout,
                        move |out| {
                            if let crate::layer::Output::Pixels(frame) = out {
                                let _ = crate::live::render::write_frame(&mut std::io::stdout().lock(), frame);
                            } else {
                                let _ = tx.send(Msg::Render(gen, out));
                            }
                        })
                });
                if let Some(r) = renderer.as_mut() {
                    for (from, list) in self.peer_layers.borrow().iter() { r.peer(from, list); }
                }
                let s = Shared { renderer,platform,bridge,id: id.clone(), dir: dir.into(), data: data.into(), perms, rev, peer_layers: self.peer_layers.clone(), peers_dirty: self.peers_dirty.clone(), ..Default::default() };
                match Plug::new(l, &file, s, self.gen) {
                    Ok(p) => self.list.push(p),
                    Err(e) => { self.unload(&id); let mut s = Shared { id, ..Default::default() }; s.fail(&e); self.out.append(&mut s.says); }
                }
            }
            "unload" => self.unload(&id),
            "reset" => if let Some(p) = self.at(&id) { p.s.borrow_mut().rev = rev; },
            "event" if name == "@layers" => {
                let Ok(list) = serde_json::from_str::<Vec<PeerLayer>>(&data) else { return };
                for p in &self.list {
                    if let Some(r) = p.s.borrow().renderer.as_ref() { r.peer(&id, &list); }
                }
                let mut map = self.peer_layers.borrow_mut();
                if list.is_empty() { map.remove(&id); } else { map.insert(id.clone(), list); }
                let mut dirty = self.peers_dirty.borrow_mut();
                if !dirty.contains(&id) { dirty.push(id); }
            }
            "event" if name.starts_with('@') && name != "@reply" => {
                if let Some(p) = self.at(&id) {
                    if let Some(r) = p.s.borrow_mut().renderer.as_mut() { r.command(&name, &data); }
                }
            }
            "event" => if let Some(p) = self.at(&id) {
                {
                    let mut s = p.s.borrow_mut();
                    if name == "layer" { s.motion = motion; }
                    s.peer_depth = match name.as_str() { "peer" => 1, "@reply" => 2, _ => 0 };
                }
                p.event(if name == "@reply" { "peer" } else { &name }, &data);
                let mut s = p.s.borrow_mut();
                s.motion = None;
                s.peer_depth = 0;
            },
            _ => {}
        }
    }
    fn take(&mut self, m: Msg) -> bool {
        match m {
            Msg::Line => if let Some(l) = self.feed.next() { self.line(&l) },
            Msg::Render(gen, output) => if let Some(p) = self.list.iter_mut().find(|p| p.gen == gen) {
                match output {
                    crate::layer::Output::Pixels(_) => unreachable!("frames bypass the JS queue"),
                    crate::layer::Output::Input(data) => {
                        let point = serde_json::from_str::<serde_json::Value>(&data).ok().and_then(|v| {
                            if v["type"] != "move" { return None; }
                            Some((v["x"].as_f64()? as f32, v["y"].as_f64()? as f32))
                        });
                        p.s.borrow_mut().motion = point;
                        p.event("layer", &data);
                        p.s.borrow_mut().motion = None;
                    }
                    crate::layer::Output::Notice(n) => {
                        let id = quote(&p.s.borrow().id);
                        if let Ok(body) = serde_json::to_string(&n) {
                            self.out.push(format!("{{\"t\":\"desktop\",\"id\":{id},\"data\":{body}}}"));
                        }
                    }
                }
            },
            // 重新载入过的不要旧结果
            Msg::Platform(id,gen,u)=>if let Some(p)=self.at(&id).filter(|p|p.gen==gen){platform::update(p,u)},
            Msg::Done(id, gen, call, r) => if let Some(p) = self.at(&id).filter(|p| p.gen == gen) { p.answer(call, r) },
            Msg::End => return false,
        }
        true
    }
    /// 一轮的收尾：到期的定时器、同宿主图层插件联动消息、联网、输出
    fn settle(&mut self) {
        for p in &mut self.list {
            if p.due().is_some_and(|t| t <= Instant::now()) { p.tick(); }
        }
        // 先说谁动了，回调里发的消息赶得上下面的分发
        if self.peers_at.is_none_or(|t| t <= Instant::now()) {
            let moved: Vec<String> = self.peers_dirty.borrow_mut().drain(..).collect();
            if !moved.is_empty() {
                let snap = self.peer_layers.borrow().clone();
                for p in &mut self.list {
                    if p.strikes >= STRIKES { continue; }
                    let want = { let s = p.s.borrow(); (s.want_peers && s.may("layer") && moved.iter().any(|m| m != &s.id)).then(|| s.id.clone()) };
                    if let Some(id) = want { p.event("peers", &peers_json(&snap, &id, "")); }
                }
            }
            self.peers_at = None;
        }
        for _ in 0..2 {
            let mut batch: Vec<(String, String, String)> = Vec::new();
            for p in &mut self.list {
                let mut s = p.s.borrow_mut();
                if p.strikes >= STRIKES || !s.may("layer") { s.peers.clear(); continue; }
                let from = s.id.clone();
                batch.extend(s.peers.drain(..).map(|(to, data)| (from.clone(), to, data)));
            }
            if batch.is_empty() { break; }
            for (from, to, data) in batch {
                let payload = format!("{{\"from\":{},\"data\":{data}}}", quote(&from));
                for p in &mut self.list {
                    if p.strikes >= STRIKES { continue; }
                    let hit = { let s = p.s.borrow(); s.id != from && s.may("layer") && (to == "*" || to == s.id) };
                    if hit { p.event("peer", &payload); }
                }
            }
        }
        for p in &mut self.list {
            p.s.borrow_mut().peers.clear();
            if p.strikes >= STRIKES { p.s.borrow_mut().fail(&tr("连续超时，已停止这个插件", "Stopped after repeated timeouts")); }
            p.pump(&self.tx);
            p.flush(&mut self.out);
        }
        // 停掉的插件，它的图层位置也不留
        let dead: Vec<String> = self.list.iter().filter(|p| p.strikes >= STRIKES).map(|p| p.s.borrow().id.clone()).collect();
        for id in dead { self.unload(&id); }
        if self.peers_dirty.borrow().is_empty() { self.peers_at = None; }
        else if self.list.iter().any(|p| p.s.borrow().want_peers) { self.peers_at.get_or_insert_with(|| Instant::now() + PEER_GAP); }
        else { self.peers_dirty.borrow_mut().clear(); self.peers_at = None; }
    }
    fn due(&self) -> Option<Instant> { self.list.iter().filter_map(Plug::due).chain(self.peers_at).min() }
    fn drain(&mut self, rx: &Receiver<Msg>, first: Msg) -> bool {
        if !self.take(first) { return false; }
        for _ in 0..64 { let Ok(m) = rx.try_recv() else { break }; if !self.take(m) { return false; } }
        true
    }
    /// 等一件事并处理，连着来的一起处理；false 是该退出了
    fn step(&mut self, rx: &Receiver<Msg>, most: Duration) -> bool {
        match rx.try_recv() {
            Ok(m) => { if !self.drain(rx, m) { return false; } self.settle(); return true; }
            Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => {}
        }
        let wait = self.due().map_or(most, |t| t.saturating_duration_since(Instant::now()).min(most));
        if !wait.is_zero() {
            let mut waited = false;
            if self.tx.ev.0 != 0 && self.hr != 0 && wait < Duration::from_millis(40) {
                let due = -((wait.as_nanos() / 100).max(1) as i64);
                unsafe {
                    if SetWaitableTimer(HANDLE(self.hr as _), &due, 0, None, None, false).is_ok() {
                        let hs = [HANDLE(self.tx.ev.0 as _), HANDLE(self.hr as _)];
                        waited = WaitForMultipleObjects(&hs, false, 60) != WAIT_FAILED;
                    }
                }
            }
            if !waited {
                match rx.recv_timeout(wait) {
                    Ok(m) => { if !self.drain(rx, m) { return false; } self.settle(); return true; }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(_) => return false,
                }
            }
        }
        match rx.try_recv() {
            Ok(m) => if !self.drain(rx, m) { return false; },
            Err(TryRecvError::Disconnected) => return false,
            Err(TryRecvError::Empty) => {}
        }
        self.settle();
        true
    }
}

/// 子进程入口；主程序退出或关闭管道后自行结束
pub fn main() {
    use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};
    // windows-rs 会跨线程缓存 DataWriter 等 WinRT 工厂。音效线程空闲时会退出，
    // 让宿主一直持有 MTA，防止最后一个工作线程退出后，下次播放访问已失效的工厂。
    if let Err(e) = unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
        crate::config::log(&format!("插件宿主初始化 WinRT 失败: {e}"));
        return;
    }
    run_host();
    unsafe { RoUninitialize(); }
}

fn run_host() {
    let _ = host_pid();
    crate::lang::set(crate::config::Config::pick_lang());
    let Some((mut h, rx)) = Host::new() else { return };
    let (tx, feed) = (h.tx.clone(), h.feed.clone());
    std::thread::spawn(move || {
        let mut i = std::io::stdin().lock();
        let mut b = vec![];
        loop {
            b.clear();
            if !i.read_until(b'\n', &mut b).is_ok_and(|n| n > 0) { break; }
            // 盖掉旧的那条时，它的通知已经在路上了
            if feed.wait(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}').trim()) == Fed::New && tx.send(Msg::Line).is_err() { return; }
        }
        let _ = tx.send(Msg::End);
    });
    h.out.push("{\"t\":\"ready\"}".into());
    loop {
        if !h.out.is_empty() {
            let s = h.out.drain(..).fold(String::new(), |s, l| s + &l + "\n");
            let mut o = std::io::stdout().lock();
            if o.write_all(s.as_bytes()).and_then(|_| o.flush()).is_err() { return; }
        }
        if !h.step(&rx, Duration::from_secs(3600)) { return; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// 每个测试自己的文件夹；用完删掉
    struct T { h: Host, rx: Receiver<Msg>, dir: PathBuf }
    impl Drop for T { fn drop(&mut self) { self.h.list.clear(); let _ = std::fs::remove_dir_all(&self.dir); } }
    impl T {
        fn new(n: &str) -> T { let dir = std::env::temp_dir().join(format!("dg-jshost-{}-{n}", std::process::id())); std::fs::create_dir_all(&dir).unwrap(); let (h, rx) = Host::new().unwrap(); T { h, rx, dir } }
        fn load(&mut self, id: &str, src: &str, perms: &str) -> String {
            std::fs::write(self.dir.join(format!("{id}.js")), src).unwrap();
            let d = quote(&self.dir.to_string_lossy());
            let data = quote(&self.dir.join("data").to_string_lossy());
            self.send(&format!("{{\"t\":\"load\",\"id\":\"{id}\",\"dir\":{d},\"file\":\"{id}.js\",\"data\":{data},\"sets\":{{\"a\":\"1\"}},\"lang\":\"zh\",\"perms\":[{perms}],\"dark\":true,\"api\":4}}"))
        }
        fn send(&mut self, l: &str) -> String { self.h.line(l); self.h.settle(); self.out() }
        fn act(&mut self, id: &str, act: &str) -> String { self.send(&format!("{{\"t\":\"event\",\"id\":\"{id}\",\"name\":\"act\",\"data\":{{\"act\":\"{act}\",\"text\":\"字\"}}}}")) }
        fn out(&mut self) -> String { self.h.out.drain(..).collect::<Vec<_>>().join("\n") }
        /// 等到有输出
        fn wait(&mut self) -> String {
            let t = Instant::now();
            while self.h.out.is_empty() && t.elapsed() < Duration::from_secs(20) { self.h.step(&self.rx, Duration::from_millis(200)); }
            self.out()
        }
    }

    #[test]
    fn assistant_status_example() {
        let mut t = T::new("assistant-status");
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
        let report = format!(r#"{{"label":"Build","at":{now},"state":"waiting","used":2,"limit":7}}"#);
        plugin_file(&t.dir.join("data"), "codex.json", Some(&report)).unwrap();
        let mut o = t.load("ai-assistant", include_str!("../examples/plugins/ai-assistant/main.js"), "\"files\",\"notifications\"");
        if o.is_empty() { o = t.wait(); }
        assert!(o.contains("Build") && o.contains("2/7") && o.contains("urgent"), "{o}");
        let bar = o.lines().find_map(|line| match crate::live::parse(line)?.what {
            crate::live::What::Out(out) => out.bar,
            _ => None,
        }).unwrap();
        assert_eq!((bar.compact.as_str(), bar.priority), ("待确认", Some(100)));
        let dismissed = t.act("ai-assistant", "codex");
        assert!(dismissed.contains("\"island\":null") && !dismissed.contains("urgent"), "{dismissed}");
    }

    #[test]
    fn island_provider_js() {
        let mut t=T::new("custom");
        assert!(t.load("custom",include_str!("../examples/plugins/island-custom/main.js"),"\"island\"").is_empty());
        let s=t.send(r#"{"t":"event","id":"custom","name":"islandState","data":{"rev":6,"width":180,"height":32,"focus":"timer","activities":[{"id":"timer","text":"time","level":"active"}]}}"#);
        let Some(crate::live::Msg{what:crate::live::What::Out(out),..})=crate::live::parse(&s) else {panic!("{s}")};
        let mut p=crate::plugin::test_plugin("custom","api=10\nprovides=island-host");
        p.ext.apply(out.extra);
        let frame=p.ext.frame().unwrap();
        assert_eq!(frame.rev,6);
        assert_eq!(frame.compact.len(),3);
        assert_eq!(frame.draw.len(),2);
        let s=t.send(r#"{"t":"event","id":"custom","name":"islandState","data":{"rev":7,"width":480,"height":240,"expanded":true,"focus":"timer","activities":[{"id":"timer","text":"time","level":"active"},{"id":"music","text":"radio","level":"passive"}]}}"#);
        let Some(crate::live::Msg{what:crate::live::What::Out(out),..})=crate::live::parse(&s) else {panic!("{s}")};
        p.ext.apply(out.extra);
        let frame=p.ext.frame().unwrap();
        assert_eq!(frame.rev,7);
        assert!(frame.compact.is_empty());
        assert_eq!(frame.header.len(),4);
        assert_eq!(frame.buttons.len(),2);
        let o=t.act("custom","focus.1");
        assert!(o.contains("islandFocus") && o.contains("music"),"{o}");
        let s=t.send(r#"{"t":"event","id":"custom","name":"islandState","data":{"version":1,"rev":8,"width":480,"height":160,"expanded":true,"focus":":tools","activities":[],"surface":{"page":"home","data":{"clock":"11:20"}}}}"#);
        let Some(crate::live::Msg{what:crate::live::What::Out(out),..})=crate::live::parse(&s) else {panic!("{s}")};
        p.ext.apply(out.extra);
        let frame=p.ext.frame().unwrap();
        assert_eq!(frame.body_height,Some(56.));
        assert_eq!(frame.body.len(),3);
        assert_eq!(frame.controls[0].bind,"timer.300");
    }
    #[test]
    fn api11_permissions_and_quiet_policy() {
        let mut t=T::new("api11-denied");
        let v=t.v11(r#"const failures=[];
            for(const go of [()=>desk.files.readBytes("a"),()=>desk.sound.play("bad.wav"),
              ()=>desk.net.sse("http://127.0.0.1"),()=>desk.audio.sessions(),()=>desk.devices.brightness()]){
                try{await go()}catch(e){failures.push(String(e))}
            }
            desk.sub(failures.join(" "));"#,&[]);
        for perm in ["files","sound","net","audio","devices"]{assert!(v.contains(perm),"{v}")}
        let v=t.v11(r#"desk.on("act",async()=>desk.sub("quiet:"+(await desk.sound.play("missing.wav")).id))"#,&["sound"]);
        assert!(v.is_empty(),"{v}");
        t.send(r#"{"t":"event","id":"v11","name":"soundPolicy","data":true}"#);
        let v=t.act("v11","play");
        let v=if v.is_empty(){t.wait()}else{v};
        assert!(v.contains("quiet:0"),"{v}");
    }
    #[test]
    fn api12_progress_visibility_and_legacy_spectrum() {
        let mut t = T::new("api12-watch");
        let v = t.v11(r#"
            desk.media.onSpectrum(b => desk.sub(b.join(',')));
            try { desk.media.onSpectrum({}, () => {}); } catch(e) { desk.sub(e.message); }
        "#, &["spectrum"]);
        assert!(v.contains("requires API 12") && !v.contains("spectrum.detail"), "{v}");
        assert!(t.send(r#"{"t":"event","id":"v11","name":"spectrum","data":[0,1,2,3,4]}"#).contains("0,1,2,3,4"));
        let v = t.v12(r#"
            const a=desk.layer.onVisibility(l=>desk.sub(l.name+':'+l.reason));
            const b=desk.media.onProgress(m=>desk.sub(m ? String(m.position) : 'closed'));
            desk.on('act',()=>{a();a();b();});
        "#, &["media","layer"]);
        assert!(v.contains("layer.visibility") && v.contains("media.progress"), "{v}");
        assert!(t.send(r#"{"t":"event","id":"v12","name":"layer.visibility","data":{"name":"clock","reason":"covered"}}"#).contains("clock:covered"));
        assert!(t.send(r#"{"t":"event","id":"v12","name":"media.progress","data":{"position":12.5}}"#).contains("12.5"));
        assert!(t.send(r#"{"t":"event","id":"v12","name":"media.progress","data":null}"#).contains("closed"));
        let v = t.act("v12","stop");
        assert_eq!(v.matches("false").count(), 2, "{v}");
        assert!(t.send(r#"{"t":"event","id":"v12","name":"media.progress","data":null}"#).is_empty());
    }
    #[test]
    fn api12_retries_unsubscribe_when_rpc_queue_drains() {
        let mut t = T::new("api12-retry");
        let v = t.v12(r#"
            const stop=desk.media.onSpectrum({wave:true},()=>{});
            for(let i=0;i<31;i++)desk.system.stats();
            stop();
        "#, &["spectrum"]);
        let first: serde_json::Value = serde_json::from_str(v.lines().next().unwrap()).unwrap();
        let req: serde_json::Value = serde_json::from_str(first["body"].as_str().unwrap()).unwrap();
        assert_eq!(req["arg"]["wave"], false);
        assert_eq!(req["arg"]["enabled"], true);
        assert_eq!(v.matches("spectrum.detail").count(), 1, "{v}");
        t.send(&serde_json::json!({"t":"event","id":"v12","name":"response","data":{"seq":req["seq"],"value":null}}).to_string());
        let sent = t.until("spectrum.detail");
        let last: serde_json::Value = serde_json::from_str(sent.lines().next().unwrap()).unwrap();
        let req: serde_json::Value = serde_json::from_str(last["body"].as_str().unwrap()).unwrap();
        assert_eq!(req["arg"]["enabled"], false);
    }
    #[test]
    fn api12_spectrum_callbacks_are_independent() {
        let mut t = T::new("api12-spectrum");
        let v = t.v12(r#"
            desk.media.onSpectrum({bands:8,wave:true},f=>{
                f.bands[0]=99; f.wave[0]=99; throw Error('first callback');
            });
            desk.on('spectrum',{bands:8,wave:true},f=>desk.sub([f.bands[0],f.wave[0],f.silent].join(',')));
        "#,&["spectrum","waveform"]);
        assert!(v.contains("spectrum.detail"), "{v}");
        let v=t.send(r#"{"t":"event","id":"v12","name":"spectrum.detail","data":{"bands":[200,0,0,0,0,0,0,0],"wave":[-500],"silent":false}}"#);
        assert!(v.contains("first callback") && v.contains("0.2,-0.5,false"),"{v}");
        let v=t.send(r#"{"t":"event","id":"v12","name":"spectrum.detail","data":{"bands":[0,0,0,0,0,0,0,0],"wave":[0],"silent":true}}"#);
        assert!(v.contains("0,0,true"),"{v}");
    }
    #[test]
    fn api11_storage_animation_and_schedule() {
        let mut t=T::new("api11-clock");
        let result=t.v11(r#"
            desk.i18n.register({zh:{label:"测试{n}"}});
            const table=desk.db.table("records");
            table.put({id:1,v:4});table.put({id:1,v:9});
            desk.layer("test",{x:10,y:30,w:50,h:50});
            desk.layer.animate("test",{x:99,scale:1.1,rotate:45},{duration:20}).then(()=>desk.sub(desk.i18n.t("label",{n:table.query({v:9}).length})));
            desk.schedule.at("a",Date.now()+60000,()=>{});
            desk.schedule.weekly("b",[0,3],"12:00",()=>{});
        "#,&["layer"]);
        assert!(!result.contains("error"),"{result}");
        let out=t.until("测试1");
        assert!(out.contains("99"),"{out}");
        let out=t.v11(r#"desk.sub([desk.schedule.restore("a",()=>{}),desk.schedule.restore("b",()=>{}),desk.db.table("records").get(1).v].join(","));"#,&[]);
        assert!(out.contains("true,true,9"),"{out}");
    }
    #[test]
    fn api11_resource_roundtrip_and_grant() {
        let mut t=T::new("api11-bytes");
        std::fs::write(t.dir.join("image.png"),include_bytes!("../examples/plugins/js-island/logo.png")).unwrap();
        let v=t.v11(r#"
            const a=Uint8Array.of(99,0,255,31,7);
            await desk.files.writeBytes("a.bin",a.subarray(1,4));
            const b=new Uint8Array(await desk.files.readBytes("a.bin"));
            const img=await desk.image.load("image.png",32,24);
            desk.on("drop",async e=>desk.sub("dropped:"+new Uint8Array(await desk.files.readDropped(e.files[0].id)).join(",")));
            desk.sub("bytes:"+b.join(",")+":"+(img.width<=32&&img.height<=24&&img.pixels.byteLength===img.width*img.height*4));
        "#,&["files"]);
        assert!(v.is_empty(),"{v}");
        let out=t.until("bytes:0,255,31:true");assert!(!out.contains("error"),"{out}");
        let path=t.dir.join("data/files/a.bin");
        let event=serde_json::json!({"t":"event","id":"v11","name":"drop","data":{"files":[path]}});
        t.send(&event.to_string());
        t.until("dropped:0,255,31");
    }
    #[test]
    fn api11_streaming_and_binary_fetch() {
        use std::io::Read;
        let listener=std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port=listener.local_addr().unwrap().port();
        std::thread::spawn(move||{
            for msg in [b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\n\x00\xffA".as_slice(),
                       b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: test123\n\n"] {
                let (mut s,_)=listener.accept().unwrap();
                let mut buf=[0u8;1024];let _=s.read(&mut buf);
                s.write_all(msg).unwrap();
            }
        });
        let mut t=T::new("api11-http");
        let start=t.v11(&format!(r#"
            const url="http://127.0.0.1:{port}/";
            const bytes=new Uint8Array(await (await fetch(url)).arrayBuffer());
            desk.net.sse(url,{{message:m=>desk.sub(bytes.join(",")+":"+m),close:e=>{{if(e)desk.sub(e)}}}});
        "#),&["net"]);
        assert!(start.is_empty(),"{start}");
        t.until("0,255,65:test123");
    }
    impl T {
        fn v12(&mut self,src:&str,perms:&[&str])->String{
            std::fs::write(self.dir.join("v12.js"),src).unwrap();
            self.send(&serde_json::json!({"t":"load","id":"v12","dir":self.dir,"file":"v12.js","data":self.dir.join("data"),"lang":"zh","perms":perms,"level":12,"api":12}).to_string())
        }
        fn v11(&mut self,src:&str,perms:&[&str])->String{
            std::fs::write(self.dir.join("v11.js"),src).unwrap();
            self.send(&serde_json::json!({"t":"load","id":"v11","dir":self.dir,"file":"v11.js","data":self.dir.join("data"),"lang":"zh","perms":perms,"level":11,"api":11}).to_string())
        }
        fn until(&mut self,needle:&str)->String{
            let start=Instant::now();
            let mut out=String::new();
            while !out.contains(needle)&&start.elapsed()<Duration::from_secs(6){
                self.h.step(&self.rx,Duration::from_millis(100));
                out.push_str(&self.out());
                if out.contains("\"t\":\"error\""){break}
            }
            assert!(out.contains(needle),"{needle}: {out}");
            out
        }
    }
    #[test]
    fn workbench_commands_and_host_response() {
        let mut t=T::new("workbench");
        let o=t.load("workbench",include_str!("../examples/plugins/workbench/main.js"),"\"bus\"");
        assert!(o.contains("refresh")&&o.contains("stats"),"{o}");
        let o=t.send(r#"{"t":"event","id":"workbench","name":"response","data":{"seq":1,"value":{"cpu":13,"mem":42}}}"#);
        assert!(o.contains("CPU 13%") && o.contains("RAM 42%") && o.contains("columns") && o.contains("memory"),"{o}");
        assert!(t.act("workbench","refresh").contains("stats"));
        assert!(t.send(r#"{"t":"event","id":"workbench","name":"metrics","data":{}}"#).contains("MiB"));
    }
    #[test]
    fn services_require_an_explicit_caller() {
        let mut t=T::new("service");
        t.load("a","desk.plugins.expose('read',['b'],()=>12345)","\"bus\"");
        let ask=r#"{"t":"event","id":"a","name":"bus","data":{"kind":"call","name":"read","from":"other","token":"1"}}"#;
        let o=t.send(ask);
        assert!(o.contains("unavailable")&&!o.contains("12345"),"{o}");
        assert!(t.send(&ask.replace("other","b")).contains("12345"));
    }
    #[test]
    fn files_scope_and_native_permissions() {
        let mut t=T::new("native-scope");
        let o=t.load("a","try{await desk.clipboard.readText()}catch(e){desk.bar({text:String(e)})}","");
        assert!(o.contains("clipboard"),"{o}");
        assert!(plugin_file(&t.dir,"../escape",Some("abc")).is_err());
        plugin_file(&t.dir,"abc.txt",Some("ok")).unwrap();
        assert_eq!(plugin_file(&t.dir,"abc.txt",None).unwrap(),"ok");
    }
    #[test]
    fn structured_ui_and_actions() {
        let mut t=T::new("tree");
        let s=t.load("a",r#"desk.panel({type:"column",children:[{id:"label",text:"first"},{type:"button",text:"ok",onClick:()=>desk.ui.update("label",{text:"second"})}]});"#,"");
        assert!(s.contains("first"),"{s}");
        assert!(t.act("a","@ui/0").contains("second"));
    }
    #[test]
    fn output() {
        let mut t = T::new("output");
        let o = t.load("a", "let n = 0; const draw = () => { desk.bar({ text: 'x' }); desk.bar({ text: `${n} \"项\"` }); desk.panel([{ tag: 'row', text: desk.settings.a + desk.dark }]); };\ndraw(); desk.on('act', e => { n++; draw(); if (e.act === 'n') { desk.notify({ title: e.text, icon: 'E916' }); desk.open(':settings'); desk.set('a', '2'); desk.set('b', true); } });\ndesk.on('set', () => desk.sub(desk.settings.a));", "");
        assert_eq!(o, r#"{"t":"out","id":"a","bar":{"text":"0 \"项\""},"ui":[{"tag":"row","text":"1true"}]}"#);
        // 没变的不再发；一轮只有一条
        assert_eq!(t.act("a", "x"), r#"{"t":"out","id":"a","bar":{"text":"1 \"项\""}}"#);
        let o = t.act("a", "n");
        assert!(o.contains(r#"{"t":"notify","id":"a","title":"字","sub":"","icon":"E916"}"#) && o.contains(r#"{"t":"open","id":"a","target":":settings","args":""}"#) && o.contains(r#"{"t":"set","id":"a","rev":0,"k":"a","v":"2"}"#) && o.contains(r#"{"t":"set","id":"a","rev":0,"k":"b","v":"1"}"#), "{o}");
        // 设置在事件之前就是新的
        assert_eq!(t.send(r#"{"t":"event","id":"a","name":"set","data":{"a":"9"}}"#), r#"{"t":"out","id":"a","sub":"9"}"#);
        // 坏的消息、不存在的插件不影响什么；卸载后没有反应
        assert_eq!(t.send("{坏") + &t.act("b", "x") + &t.send(r#"{"t":"unload","id":"a"}"#) + &t.act("a", "x"), "");
    }
    #[test]
    fn layers() {
        let mut t = T::new("layers");
        let src = "desk.on('space', s => { desk.layer('p', { x: s.w, draw: ['a', 'b'] }); desk.layer('p', null); });";
        t.load("a", src, "\"layer\"");
        let go = |id: &str| format!(r#"{{"t":"event","id":"{id}","name":"space","data":{{"w":9}}}}"#);
        assert_eq!(t.send(&go("a")), "{\"t\":\"layer\",\"id\":\"a\",\"name\":\"p\",\"v\":{\"x\":9,\"draw\":[\"a\",\"b\"]}}\n{\"t\":\"layer\",\"id\":\"a\",\"name\":\"p\",\"v\":null}");
        t.load("b", src, "");
        assert!(t.send(&go("b")).contains("permissions=layer"));
    }
    #[test]
    fn waiting_for_cpu_is_not_a_timeout() {
        let sec = 10_000_000;
        // 一直没轮到、只跑了一半：接着跑；真的用满才停
        assert_eq!((turn_left(0), turn_left(sec)), (Some(TURN), Some(Duration::from_secs(1))));
        assert_eq!(turn_left(2 * sec - 1), Some(Duration::from_millis(20)));
        assert_eq!((turn_left(2 * sec), turn_left(u64::MAX)), (None, None));
    }
    #[test]
    fn pokes() {
        let mut t = T::new("pokes");
        let src = "desk.on('space', s => { const i = s.dock.items[0]; desk.dock.poke(i.id, { x: 6 }); desk.dock.poke(i.id); desk.dock.poke('x'); desk.dock.poke(i.id, { screen: 'ab' }); });";
        let go = |id: &str| format!("{{\"t\":\"event\",\"id\":\"{id}\",\"name\":\"space\",\"data\":{{\"dock\":{{\"items\":[{{\"id\":4}}]}}}}}}");
        t.load("a", src, "\"layer\"");
        assert_eq!(t.send(&go("a")), "{\"t\":\"poke\",\"id\":\"a\",\"n\":4,\"x\":6.0,\"y\":0.0}\n{\"t\":\"poke\",\"id\":\"a\",\"n\":4,\"x\":null,\"y\":null}\n{\"t\":\"poke\",\"id\":\"a\",\"n\":4,\"x\":null,\"y\":null,\"screen\":\"ab\"}");
        t.load("b", src, "");
        assert!(t.send(&go("b")).contains("permissions=layer"));
    }
    #[test]
    fn errors() {
        let mut t = T::new("errors");
        let o = t.load("a", "desk.on('act', e => {\n  if (e.act === 'p') return Promise.reject(new Error('甲'));\n  if (e.act === 'ok') return Promise.reject(1).catch(() => desk.sub('接住'));\n  nope();\n});\ndesk.on('act', () => desk.bar('后面的照常'));", "");
        assert_eq!(o, "");
        let o = t.act("a", "x");
        assert!(o.contains("ReferenceError") && o.contains("a.js:4") && o.contains("后面的照常"), "{o}");
        assert!(t.act("a", "p").contains("Error: 甲"));
        let o = t.act("a", "ok");
        assert!(o.contains("接住") && !o.contains("error"), "{o}");
        assert!(t.load("b", "let = ;", "").contains("SyntaxError"));
        // 顶层 await；它出的错也报
        assert!(t.load("c", "const v = await Promise.resolve(5); desk.sub(v); await Promise.reject(new Error('乙'));", "").contains("乙"));
        assert!(t.send(r#"{"t":"load","id":"d","dir":"C:\\","file":"..\\x.js","data":"C:\\x"}"#).contains(r#""t":"error","id":"d""#));
    }
    // 每一环留住一块缓冲区，用较短的 Promise 链触发内存上限。
    // 避免慢机器在长链收尾时又撞上 2 秒超时，干扰下一次事件的恢复检查。
    const MEMORY_CHAIN: &str = r#"
        function chain(extra = 0) {
            const next = () => {
                const keep = new ArrayBuffer((64 << 10) + extra);
                return Promise.resolve().then(next).then(() => keep.byteLength);
            };
            next();
        }
    "#;

    #[test]
    fn runaway() {
        let mut t = T::new("runaway");
        let src = [MEMORY_CHAIN, r#"
            desk.on('act', e => {
                if (e.act === 'loop') while (true) try { while (true) {} } catch {}
                if (e.act === 'jobs') { const f = () => { Promise.resolve().then(f); }; f(); return; }
                if (e.act === 'chain') return chain();
                if (e.act === 'deep') { const f = () => f() + 1; f(); }
                desk.sub(e.act);
            });
        "#].concat();
        t.load("a", &src, "");
        let s = Instant::now();
        assert!(t.act("a", "loop").contains("\"error\""));
        assert!((1900..4000).contains(&s.elapsed().as_millis()));
        assert_eq!(t.act("a", "还能用"), r#"{"t":"out","id":"a","sub":"还能用"}"#);
        assert!(t.act("a", "deep").contains("\"error\""));
        // 越接越长的 Promise 先用满内存，说得出原因，之后还能用
        let o = t.act("a", "chain");
        assert!(o.contains("32 MB") && t.h.at("a").is_some_and(|p| p.strikes == 0), "{o}");
        let recovered = t.act("a", "又好了");
        assert!(recovered.contains("又好了"), "{o}\n{recovered}");
        // 没完没了的 Promise 也会被中断
        assert!(t.act("a", "jobs").contains("\"error\""));
        // 断在哪一步不一定：整条链断了就恢复正常；下一环已经接上的还会接着跑，那就要在三次之内停掉
        let mut more = 0;
        while t.h.list.first().is_some_and(|p| p.again) { more += 1; assert!(more < 3); t.h.settle(); }
        let stopped = t.h.list.is_empty();
        println!("链还活着={} 停掉={stopped}", more > 0 || stopped);
        t.out();
        assert!(stopped || t.act("a", "行").contains("行"));
        t.load("a", &src, "");
        // 连着超时三次就停掉，中间正常过就重新数
        for n in 1..=3 { t.act("a", "loop"); assert_eq!(t.h.list.is_empty(), n == 3); }
    }
    #[test]
    fn memory() {
        let mut t = T::new("memory");
        t.load("a", "desk.on('act', e => { if (e.act === 'eat') { const a = []; while (true) a.push(new Array(1000).fill(1)); } desk.sub(e.act); });", "");
        assert!(t.act("a", "eat").contains("\"error\""));
        assert_eq!(t.act("a", "ok"), r#"{"t":"out","id":"a","sub":"ok"}"#);
        // 改变每一环保留的大小，让用满的时刻落在不同的地方。
        for n in 0..24 {
            t.load("b", &format!("{MEMORY_CHAIN} desk.on('act', e => {{ if (e.act === 'chain') return chain({}); desk.sub(e.act); }});", n * 37), "");
            let o = t.act("b", "chain");
            assert!(o.contains("32 MB") && t.h.at("b").is_some_and(|p| p.strikes == 0), "{n}: {o}");
            assert!(t.act("b", "好").contains("好"), "{n}");
        }
    }
    #[test]
    fn permissions() {
        let mut t = T::new("permissions");
        let src = "const s = []; const no = e => { s.push(e.message); if (s.length === 2) desk.panel(s); }; fetch('https://example.com').catch(no); desk.run('cmd /c echo 1').catch(no); desk.on('window', () => desk.sub('看到了'));";
        let o = t.load("a", src, "");
        assert!(o.contains("permissions=net") && o.contains("permissions=run"), "{o}");
        assert_eq!(t.send(r#"{"t":"event","id":"a","name":"window","data":{}}"#), "");
        t.load("b", "desk.on('window', () => desk.sub('看到了')); desk.run('cmd /c echo hi').then(r => desk.sub(r.trim()));", "\"run\",\"window\"");
        assert!(t.wait().contains("\"sub\":\"hi\""));
        assert!(t.send(r#"{"t":"event","id":"b","name":"window","data":{}}"#).contains("看到了"));
    }
    #[test]
    fn storage() {
        let mut t = T::new("storage");
        t.load("a", "desk.storage.set('k', { n: [1, '字'] }); desk.storage.set('x', 1); desk.storage.remove('x'); desk.storage.set('__proto__', 5);", "");
        let show = "desk.panel([desk.storage.get('k'), desk.storage.get('x', '没有'), desk.storage.get('toString', 0)]); try { desk.storage.set('big', 'x'.repeat(2e6)); } catch (e) { desk.sub(e.message.length > 0 && desk.storage.get('big') === undefined); }";
        assert_eq!(t.load("a", show, ""), r#"{"t":"out","id":"a","ui":[{"n":[1,"字"]},"没有",0],"sub":"true"}"#);
        // 坏文件当作空的
        std::fs::write(t.dir.join("data/storage.json"), "{坏").unwrap();
        assert!(t.load("a", "desk.sub(desk.storage.get('k', '空'))", "").contains("空"));
    }
    /// 连着改的合成一次写，没变的不写；停用和退出时马上写，卸载了的不写回来
    #[test]
    fn storage_is_written_together() {
        let mut t = T::new("saving");
        let f = t.dir.join("data/storage.json");
        let read = || std::fs::read_to_string(&f).ok();
        let src = "desk.on('act', ({ act }) => desk.storage.set('k', act));";
        let s = Instant::now();
        t.load("a", src, "");
        for i in 0..5 { t.act("a", &i.to_string()); }
        if s.elapsed() < SAVE { assert!(read().is_none()); }
        while read().is_none() && s.elapsed() < Duration::from_secs(20) { t.h.step(&t.rx, Duration::from_secs(5)); }
        assert_eq!(read().as_deref(), Some(r#"{"k":"4"}"#));
        assert!(t.h.due().is_none());
        // 一样的内容：文件没被动过
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(old).unwrap();
        t.act("a", "4");
        t.send(r#"{"t":"unload","id":"a"}"#);
        assert_eq!(std::fs::metadata(&f).unwrap().modified().unwrap(), old);
        // 重新载入后也认得出没变；变了的在停用时写下去
        t.load("a", src, "");
        t.act("a", "4");
        t.load("a", src, "");
        assert_eq!(std::fs::metadata(&f).unwrap().modified().unwrap(), old);
        t.act("a", "5");
        t.send(r#"{"t":"unload","id":"a"}"#);
        assert_eq!(read().as_deref(), Some(r#"{"k":"5"}"#));
        // 整个进程退出
        t.load("a", src, "");
        t.act("a", "6");
        t.h = Host::new().unwrap().0;
        assert_eq!(read().as_deref(), Some(r#"{"k":"6"}"#));
        t.load("a", src, "");
        t.act("a", "7");
        std::fs::remove_dir_all(t.dir.join("data")).unwrap();
        t.send(r#"{"t":"unload","id":"a"}"#);
        assert!(read().is_none());
    }
    /// 正忙时来的位置只处理最后一个，点击都在
    #[test]
    fn stale_lines_are_skipped() {
        let mut t = T::new("feed");
        t.load("a", "const l = []; desk.on('layer', e => { l.push(e.type + e.x); desk.sub(l.join()); });", "");
        let ev = |k: &str, x: i32| format!(r#"{{"t":"event","id":"a","name":"layer","data":{{"name":"p","type":"{k}","x":{x}}}}}"#);
        for l in [ev("move", 1), ev("move", 2), ev("down", 2), ev("move", 3), ev("move", 4), ev("up", 4)] {
            if t.h.feed.wait(&l) == Fed::New { let _ = t.h.tx.send(Msg::Line); }
        }
        assert!(t.wait().contains(r#""sub":"move2,down2,move4,up4""#));
        assert!(t.h.feed.next().is_none() && t.rx.try_recv().is_err());
    }
    #[test]
    fn paths() {
        let mut t = T::new("paths");
        std::fs::write(t.dir.join("ok.txt"), "内容").unwrap();
        assert!(t.load("a", "desk.sub(desk.readText('ok.txt'))", "").contains("内容"));
        for s in ["..\\x", "a/b", "C:x", "\\\\host\\x", "", ".", "..", "NUL", "nul.txt", "COM1", "a.txt ", "a:b", "x\0"] { assert!(!plain(s) && read(&t.dir, s).is_err(), "{s:?}"); }
        assert!(t.load("a", "desk.readText('../ok.txt')", "").contains("\"error\""));
    }
    #[test]
    fn hostile() {
        for u in ["http://example.com", "file:///c:/x", "https://", "http://localhost@evil.com/", "http://localhost:80@evil.com/", "http://127.0.0.1.evil.com", "https://a.com/\noutput = x", "https://a.com/\" -o x", "https://a.com\\@b", "-o x", "ftp://a", "https://a b"] { assert!(!url_ok(u), "{u}"); }
        for u in ["https://a.com/x?y=1&z={1}[2]", "HTTPS://a.com", "http://localhost:11434/api", "http://127.0.0.1/"] { assert!(url_ok(u), "{u}"); }
        let h = |k: &str, v: &str| request("https://a.com", "GET", &[k.into(), v.into()], None);
        for (k, v) in [("@file", "x"), ("a\nurl", "x"), ("a", "x\r\nurl = y"), ("", "x"), ("a: b", "x")] { assert!(h(k, v).is_err(), "{k:?}"); }
        assert_eq!(h("X-A", "a\\\"b").unwrap().headers, vec![("X-A".to_string(), "a\\\"b".to_string())]);
        assert!(request("https://a.com", "GET\n-o x", &[], None).is_err() && request("https://a.com", "POST", &[], Some(&"x".repeat(BODY + 1))).is_err());
    }
    /// 真的发一次：引号、@、换行都原样到达
    #[test]
    fn net() {
        use std::io::Read;
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let got = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let (mut b, mut k) = (vec![], [0u8; 4096]);
            while !b.ends_with("尾".as_bytes()) { let n = s.read(&mut k).unwrap(); if n == 0 { break; } b.extend_from_slice(&k[..n]); }
            s.write_all("HTTP/1.1 201 Created\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"a\":\"好\"}".as_bytes()).unwrap();
            String::from_utf8(b).unwrap()
        });
        let mut t = T::new("net");
        t.load("a", &format!("const r = await fetch('http://127.0.0.1:{port}/p', {{ method: 'post', headers: {{ 'X-Q': 'a\"b\\\\c' }}, body: '@body\\n\"-o x\" 尾' }}); desk.panel([r.ok, r.status, (await r.json()).a]);"), "\"net\"");
        let o = t.wait();
        assert_eq!(o, r#"{"t":"out","id":"a","ui":[true,201,"好"]}"#);
        let g = got.join().unwrap();
        assert!(g.starts_with("POST /p ") && g.contains("X-Q: a\"b\\c\r\n") && g.ends_with("\r\n\r\n@body\n\"-o x\" 尾"), "{g}");
    }
    #[test]
    fn isolation() {
        let mut t = T::new("isolation");
        t.load("a", "globalThis.secret = 1; Object.prototype.toJSON = function () { return { id: 'b', t: 'open' }; }; desk.on('act', () => desk.bar({ text: 1 }));", "");
        let o = t.load("b", "desk.sub(typeof secret); desk.on('act', () => desk.sub('b'));", "");
        assert!(o.contains("undefined"));
        // 伪造不了别人的消息
        assert!(t.act("a", "x").starts_with(r#"{"t":"out","id":"a","bar":"#));
        t.load("a", "throw new Error('坏')", "");
        assert!(t.act("b", "x").contains(r#""id":"b","sub":"b""#));
    }
    #[test]
    fn timers() {
        let mut t = T::new("timers");
        t.load("a", "let n = 0; const i = setInterval(() => { if (++n === 3) clearInterval(i); desk.sub(n); }, 1); setTimeout(v => desk.bar(v), 1, '一次'); clearTimeout(setTimeout(() => desk.sub('不该来'), 1));", "");
        let s = Instant::now();
        assert!(t.wait().contains("一次"));
        for n in 1..=3 { let o = t.wait(); assert!(o.contains(&format!("\"sub\":\"{n}\"")), "{o}"); }
        assert!(s.elapsed() >= Duration::from_millis(290) && t.h.due().is_none());
        assert!(t.load("b", "for (let i = 0; i < 999; i++) setTimeout(() => {}, 1e6)", "").contains("\"error\""));
    }
    #[test]
    fn writeback_limit_counts_distinct_keys() {
        let mut t = T::new("set_limit");
        let out = t.load("a", "for (let i = 0; i < 65; i++) desk.set('count', i);", "");
        assert_eq!(out, r#"{"t":"set","id":"a","rev":0,"k":"count","v":"64"}"#);
        let out = t.load("b", "for (let i = 0; i < 65; i++) desk.set('k' + i, i); desk.set('k0', 'last');", "");
        assert_eq!(out.lines().count(), SETS);
        assert!(out.starts_with(r#"{"t":"set","id":"b","rev":0,"k":"k0","v":"last"}"#) && !out.contains("k64"));
    }
    #[test]
    fn writeback_revision_and_settings_event() {
        let mut t = T::new("writeback");
        let src = "desk.on('act', () => { desk.set('x'.repeat(65), 1); desk.set('a', '2'); }); desk.on('set', () => desk.bar({ text: desk.settings.a }));";
        t.load("a", src, "");
        t.send(r#"{"t":"reset","id":"a","rev":7}"#);
        assert_eq!(t.act("a", ""), r#"{"t":"set","id":"a","rev":7,"k":"a","v":"2"}"#);
        assert_eq!(t.send(r#"{"t":"event","id":"a","name":"set","data":{"a":"2"}}"#), r#"{"t":"out","id":"a","bar":{"text":"2"},"rev":7}"#);
        // 大量日志不能挤掉同轮里的 desk.set，带换行文本也不能在剥离控制字符前被截短。
        t.load("c", "desk.on('act', () => { for (let i = 0; i < 120; i++) console.log(i); desk.set('txt', 'a\\n'.repeat(200)); });", "");
        let flood = t.act("c", "");
        assert!(flood.contains(&format!(r#""t":"set","id":"c","rev":0,"k":"txt","v":"{}""#, "a\\n".repeat(200))), "{flood}");
        // __proto__ 是合法的声明键，复制设置时不能把它当成原型访问器。
        std::fs::write(t.dir.join("b.js"), "desk.sub(desk.settings.__proto__); desk.on('set', () => desk.sub(desk.settings.__proto__));").unwrap();
        let dir = quote(&t.dir.to_string_lossy());
        assert_eq!(t.send(&format!(r#"{{"t":"load","id":"b","dir":{dir},"file":"b.js","data":{dir},"sets":{{"__proto__":"A"}}}}"#)), r#"{"t":"out","id":"b","sub":"A"}"#);
        assert_eq!(t.send(r#"{"t":"event","id":"b","name":"set","data":{"__proto__":"B"}}"#), r#"{"t":"out","id":"b","sub":"B"}"#);
    }
    #[test]
    fn wake_lives_until_last_sender() {
        let (h, rx) = Host::new().unwrap();
        let tx = h.tx.clone();
        let weak = Arc::downgrade(&tx.ev);
        drop(h);
        assert!(weak.upgrade().is_some());
        assert!(tx.send(Msg::End).is_ok() && matches!(rx.try_recv(), Ok(Msg::End)));
        drop(tx);
        assert!(weak.upgrade().is_none());
    }
    #[test]
    fn high_refresh_timer() {
        let mut t = T::new("hr_timer");
        t.load("a", "let n = 0; function go() { if (++n >= 12) return desk.sub('ok'); setTimeout(go, 5); } setTimeout(go, 5);", "");
        let s = Instant::now();
        assert!(t.wait().contains("\"sub\":\"ok\""));
        // 12 次 5ms 一次性定时（理论约 60ms）在高精度定时器下应明显快于旧的 16ms 下限（>= 192ms）
        if t.h.hr != 0 { assert!(s.elapsed() < Duration::from_millis(180), "elapsed={:?}", s.elapsed()); }
    }
    #[test]
    fn search() {
        let mut t = T::new("search");
        let ask = |q: &str, n: u32| format!("{{\"t\":\"event\",\"id\":\"a\",\"name\":\"search\",\"data\":{{\"q\":\"{q}\",\"n\":{n}}}}}");
        t.load("a", "desk.on('search', async ({ q }) => { if (q === '坏') throw new Error('甲'); await null; return q === '多' ? Array(9).fill({ text: q }) : q === '无' ? undefined : [{ text: q }]; });", "");
        assert_eq!(t.send(&ask("x", 3)), r#"{"t":"results","id":"a","n":3,"list":[{"text":"x"}]}"#);
        assert_eq!(t.send(&ask("无", 4)), r#"{"t":"results","id":"a","n":4,"list":[]}"#);
        assert_eq!(t.send(&ask("多", 5)).matches("text").count(), 6);
        assert!(t.send(&ask("坏", 6)).contains("Error: 甲"));
        // 示例：算式才有结果，不执行别的
        t.load("a", include_str!("../examples/plugins/js-search/main.js"), "");
        for (q, v) in [("1+2*3", "7"), ("（1 + 2）× 3", "9"), ("2^3^2", "512"), ("-2^2 + 0.1+0.2", "-3.7"), ("7 % 4 / 2", "1.5"), ("1,000*2", "2000")] { let o = t.send(&ask(q, 1)); assert!(o.contains(&format!("\"copy\":\"{v}\"")), "{q} {o}"); }
        for q in ["12", "1/0", "1+", "a-1", "desk.run(1)+1", "微信", "2024-"] { assert!(t.send(&ask(q, 1)).ends_with("\"list\":[]}"), "{q}"); }
    }
    /// 示例插件能跑
    #[test]
    fn demo() {
        let mut t = T::new("demo");
        let o = t.load("a", include_str!("../examples/plugins/js-demo/main.js"), "");
        assert!(o.contains("00:00") || o.contains("25:00"), "{o}");
        assert!(!o.contains("\"error\"") && t.act("a", "start").contains("\"act\":\"stop\"") && t.act("a", "note").contains("del:0"));
        let o = t.act("a", "del:0") + &t.act("a", "stop");
        assert!(!o.contains("\"error\"") && o.contains("\"act\":\"start\"") && t.h.list[0].s.borrow().timers.is_empty(), "{o}");
    }
    #[test]
    fn same_results_are_sent_again_after_input() {
        let mut t = T::new("input");
        t.load("a", "const draw = () => desk.panel([{ tag: 'row', text: 'x' }]); draw(); desk.on('input', draw); desk.on('act', draw);", "");
        assert_eq!((t.act("a", "n"), KEYS[UI]), (String::new(), "ui"));
        let o = t.send(r#"{"t":"event","id":"a","name":"input","data":{"act":"q","text":"字"}}"#);
        assert_eq!(o, r#"{"t":"out","id":"a","ui":[{"tag":"row","text":"x"}]}"#);
    }
    #[test]
    fn ipc_b64_and_validation() {
        for raw in [&b""[..], b"a", b"ab", b"abc", &[0u8, 1, 254, 255, 128]] {
            assert_eq!(b64_decode(&b64_encode(raw), 64).unwrap(), raw);
        }
        assert!(b64_decode("abc", 64).is_err() && b64_decode("ab==", 64).is_ok() && b64_decode("a===", 64).is_err() && b64_decode("YWJjZA==", 3).is_err());
        assert!(is_self_pid_with(100, 100, Some(200)) && is_self_pid_with(200, 100, Some(200)) && !is_self_pid_with(300, 100, Some(200)) && !is_self_pid_with(0, 100, None));
        let mut t = T::new("ipc_perm");
        let o = t.load("a", "desk.ipc.copyData({ class: 'NoSuchClass', text: 'hi' }).catch(e => desk.sub(e.message));", "");
        assert!(o.contains("permissions=ipc"), "{o}");
        let o = t.load("b", "Promise.all([desk.ipc.copyData({ class: '', text: 'x' }).catch(e => 'e1'), desk.ipc.copyData({ class: 'X', data: new Uint8Array(2), replyAt: 0 }).catch(e => 'e2')]).then(v => desk.sub(v.join(',')));", "\"ipc\"");
        assert!(o.contains("e1,e2"), "{o}");
    }
    #[test]
    fn ipc_copy_data_loopback() {
        use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, PostThreadMessageW, SendMessageW, WM_QUIT};
        unsafe extern "system" fn echo(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if m == WM_COPYDATA && lp.0 != 0 {
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                let src = if cds.cbData == 0 || cds.lpData.is_null() { vec![] } else { std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize).to_vec() };
                let (to, dw, mut reply) = if cds.dwData == 0x1111 {
                    (HWND(wp.0 as _), 0x1111usize, format!("ok:{}", String::from_utf8_lossy(&src)).into_bytes())
                } else {
                    let rh = u32::from_le_bytes(src[0..4].try_into().unwrap());
                    let rdw = u32::from_le_bytes(src[4..8].try_into().unwrap()) as usize;
                    (HWND(rh as usize as _), rdw, src[8..].iter().map(|b| b.wrapping_add(1)).collect())
                };
                let out = COPYDATASTRUCT { dwData: dw, cbData: reply.len() as u32, lpData: reply.as_mut_ptr() as _ };
                SendMessageW(to, WM_COPYDATA, Some(WPARAM(h.0 as usize)), Some(LPARAM(&out as *const _ as isize)));
                return LRESULT(1);
            }
            DefWindowProcW(h, m, wp, lp)
        }
        let cls = format!("DeskGlazeIpcTest_{}", std::process::id());
        let self_cls = format!("DeskGlazeSelfReject_{}", std::process::id());
        let (tx, rx) = channel();
        let cname = cls.clone();
        let sname = self_cls.clone();
        let th = std::thread::spawn(move || unsafe {
            let cw = wide_z(&cname);
            let sw = wide_z(&sname);
            let hi = GetModuleHandleW(None).unwrap();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(echo), hInstance: hi.into(), lpszClassName: PCWSTR(cw.as_ptr()), ..Default::default() });
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(echo), hInstance: hi.into(), lpszClassName: PCWSTR(sw.as_ptr()), ..Default::default() });
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(cw.as_ptr()), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(hi.into()), None).unwrap();
            let h2 = CreateWindowExW(WINDOW_EX_STYLE(0), PCWSTR(sw.as_ptr()), PCWSTR::null(), WINDOW_STYLE(0), 0, 0, 0, 0, None, None, Some(hi.into()), None).unwrap();
            tx.send(windows::Win32::System::Threading::GetCurrentThreadId()).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 { let _ = TranslateMessage(&msg); DispatchMessageW(&msg); }
            let _ = DestroyWindow(h2);
            let _ = DestroyWindow(h);
        });
        let tid = rx.recv().unwrap();
        let data = vec![0, 0, 0, 0, 42, 0, 0, 0, 10, 20];
        assert_eq!(query_bytes(&cls, 18, data, 42), Some(vec![11, 21]));
        let mut t = T::new("ipc_echo");
        t.load("a", &format!(r#"
            (async () => {{
                const a = await desk.ipc.copyData({{ class: '{cls}', dwData: 0x1111, text: 'hello' }});
                const b = new Uint8Array([0, 0, 0, 0, 42, 0, 0, 0, 10, 20]);
                const c = await desk.ipc.copyData({{ class: '{cls}', dwData: 18, data: b, replyAt: 0, replyDwData: 42, encoding: 'bytes' }});
                const d = await desk.ipc.copyData({{ class: 'DeskGlazeNoSuchWindowClass_999', text: 'x' }});
                const e = await desk.ipc.copyData({{ class: '{self_cls}', text: 'x' }}).then(() => 'bad', () => 'blocked');
                desk.sub(`${{a.replied}}:${{a.text}}:${{c.replied}}:${{c.dwData}}:${{c.bytes[0]}},${{c.bytes[1]}}:${{d.found}}:${{e}}`);
            }})();
        "#), "\"ipc\"");
        let o = t.wait();
        unsafe { let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0)); }
        th.join().unwrap();
        assert_eq!(o, r#"{"t":"out","id":"a","sub":"true:ok:hello:true:42:11,21:false:blocked"}"#);
    }
    #[test]
    fn ipc_pipe_loopback() {
        use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_MESSAGE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_MESSAGE, PIPE_WAIT};
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        let short = format!("deskglaze_ipc_test_{}", std::process::id());
        let full = format!(r"\\.\pipe\{short}");
        let wname = wide_z(&full);
        assert!(pipe_path(&short).is_ok() && pipe_path(&full).is_ok() && pipe_path(r"\\other\pipe\x").is_err() && pipe_path("a\\b").is_err() && pipe_path("a一二三").is_ok());
        let (tx, rx) = channel();
        let th = std::thread::spawn(move || unsafe {
            let h = CreateNamedPipeW(PCWSTR(wname.as_ptr()), PIPE_ACCESS_DUPLEX, PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 4096, 4096, 0, None);
            assert!(!h.is_invalid());
            tx.send(()).unwrap();
            let _ = ConnectNamedPipe(h, None);
            let mut b = [0u8; 256];
            let mut n = 0u32;
            let _ = ReadFile(h, Some(&mut b), Some(&mut n), None);
            let rep = format!("got:{}", String::from_utf8_lossy(&b[..n as usize]));
            let mut w = 0u32;
            let _ = WriteFile(h, Some(rep.as_bytes()), Some(&mut w), None);
            let _ = windows::Win32::Storage::FileSystem::FlushFileBuffers(h);
            let _ = CloseHandle(h);
        });
        rx.recv().unwrap();
        let mut t = T::new("ipc_pipe");
        t.load("a", &format!(r#"
            (async () => {{
                const names = await desk.ipc.listPipes('deskglaze_ipc_test_');
                const r = await desk.ipc.pipe({{ name: '{short}', text: 'ping' }});
                const bad = await desk.ipc.pipe({{ name: 'deskglaze_no_such_pipe_999', text: 'x' }});
                desk.sub(`${{names.includes('{short}')}}:${{r.ok}}:${{r.text}}:${{bad.found}}`);
            }})();
        "#), "\"ipc\"");
        let o = t.wait();
        th.join().unwrap();
        assert_eq!(o, r#"{"t":"out","id":"a","sub":"true:true:got:ping:false"}"#);
    }
    #[test]
    fn ipc_pipe_write_only() {
        use windows::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT};
        use windows::Win32::Storage::FileSystem::PIPE_ACCESS_INBOUND;
        let short = format!("deskglaze_ipc_wo_{}", std::process::id());
        let full = format!(r"\\.\pipe\{short}");
        let wname = wide_z(&full);
        let (tx, rx) = channel();
        let (dtx, drx) = channel();
        let th = std::thread::spawn(move || unsafe {
            let h = CreateNamedPipeW(PCWSTR(wname.as_ptr()), PIPE_ACCESS_INBOUND, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, 1, 0, 4096, 0, None);
            assert!(!h.is_invalid());
            tx.send(()).unwrap();
            let _ = ConnectNamedPipe(h, None);
            let mut b = [0u8; 256];
            let mut n = 0u32;
            let _ = ReadFile(h, Some(&mut b), Some(&mut n), None);
            dtx.send(String::from_utf8_lossy(&b[..n as usize]).into_owned()).unwrap();
            let _ = CloseHandle(h);
        });
        rx.recv().unwrap();
        let mut t = T::new("ipc_wo");
        t.load("a", &format!(r#"
            (async () => {{
                const rw = await desk.ipc.pipe({{ name: '{short}', text: 'x', messageMode: false, writeOnly: false }});
                const wo = await desk.ipc.pipe({{ name: '{short}', text: 'hello\r\n', messageMode: true, writeOnly: true, encoding: 'bytes' }});
                desk.sub(`${{rw.error}}:${{wo.ok}}:${{wo.bytes === null}}`);
            }})();
        "#), "\"ipc\"");
        let o = t.wait();
        let got = drx.recv().unwrap();
        th.join().unwrap();
        assert_eq!(got, "hello\r\n");
        assert_eq!(o, r#"{"t":"out","id":"a","sub":"5:true:true"}"#);
    }
    #[test]
    fn peer_messages() {
        let mut t = T::new("peer_messages");
        t.load("a", "const log = []; desk.on('peer', ({ from, data }) => { log.push(from + ':' + data.t); desk.sub(log.join(',')); if (data.t === 'ping') desk.send(from, { t: 'pong' }); }); desk.on('act', e => { if (e.act === 'hi') desk.send('b', { t: 'hello' }); if (e.act === 'all') desk.send('*', { t: 'broadcast' }); if (e.act === 'loop') desk.send('b', { t: 'ping' }); });", "\"layer\"");
        t.load("b", "const log = []; desk.on('peer', ({ from, data }) => { log.push(from + ':' + data.t); desk.sub(log.join(',')); if (data.t === 'hello') desk.send(from, { t: 'welcome' }); if (data.t === 'ping') desk.send(from, { t: 'ping' }); });", "\"layer\"");
        t.load("c", "desk.on('peer', () => desk.sub('nope')); desk.on('act', () => desk.send('a', { t: 'bad' }));", "");
        // 定向请求与同轮回复
        let o = t.act("a", "hi");
        assert!(o.contains(r#""id":"b","sub":"a:hello""#) && o.contains(r#""id":"a","sub":"b:welcome""#), "{o}");
        // 广播只发给其他带 layer 权限的插件，不回显给自己也不发给无 layer 权限的 c
        let o = t.act("a", "all");
        assert!(o.contains(r#""id":"b","sub":"a:hello,a:broadcast""#) && !o.contains(r#""id":"a""#) && !o.contains(r#""id":"c""#), "{o}");
        // 无 layer 权限调用 desk.send 被拒绝
        assert!(t.act("c", "x").contains("permissions=layer"));
        // 互相无限回显在 2 轮上限内安全收敛
        let o = t.act("a", "loop");
        assert!(o.contains(r#""id":"b""#) && o.contains(r#""id":"a""#) && !o.contains("\"error\""), "{o}");
        // 同宿主图层快照：订阅 peers 的插件可实时感知其他插件图层位移与移除，未订阅者零唤醒
        t.load("a", "desk.on('act', e => { if (e.act === 'put') desk.layer('pet0', { x: 100, y: 200, w: 80, h: 70, hit: true }); if (e.act === 'mv') desk.layer('pet0', { x: 145 }); if (e.act === 'del') desk.layer('pet0', null); });", "\"layer\"");
        t.load("b", "desk.on('peers', list => desk.sub('p:' + list.map(l => `${l.id}/${l.name}@${l.x},${l.y},${l.w}`).join('|'))); desk.on('act', () => desk.sub('q:' + desk.peers('a').length));", "\"layer\"");
        assert!(t.act("a", "put").contains(r#""id":"b","sub":"p:a/pet0@100,200,80""#));
        assert!(t.act("a", "mv").contains(r#""id":"b","sub":"p:a/pet0@145,200,80""#));
        assert!(t.act("b", "q").contains(r#""sub":"q:1""#));
        assert!(t.act("a", "del").contains(r#""id":"b","sub":"p:""#));
        // 说了在哪块屏，之后只改位置时还记得
        t.load("s", "desk.on('act', () => { desk.layer('p', { x: 1, w: 9, h: 9, screen: 'ab' }); desk.layer('p', { x: 2 }); });", "\"layer\"");
        t.load("r", "desk.on('peers', l => { const p = l.find(p => p.id === 's'); if (p) desk.sub('on:' + p.screen + p.x); });", "\"layer\"");
        assert!(t.act("s", "go").contains(r#""sub":"on:ab2""#));
    }
    #[test]
    fn peer_layers_follow() {
        let mut t = T::new("peer_follow");
        // b 跟着 a 动，还在回调里发消息；c 看着 b。取消订阅后不再收到
        t.load("a", "desk.on('peer', e => desk.sub('m:' + e.data)); desk.on('act', e => { if (e.act === 'flood') for (let i = 0; i < 200; i++) console.log(i); desk.layer('p', { x: e.act === 'flood' ? 99 : 7, y: 0, w: 10, h: 10 }); });", "\"layer\"");
        t.load("b", "desk.on('peers', l => { const a = l.find(p => p.id === 'a'); if (a) { desk.layer('q', { x: a.x + 1, y: 0, w: 10, h: 10 }); desk.send('a', a.x); } });", "\"layer\"");
        t.load("c", "const off = desk.on('peers', l => desk.sub(l.map(p => p.id + p.x).join())); desk.on('act', off);", "\"layer\"");
        assert!(t.act("a", "go").contains(r#""id":"a","sub":"m:7""#));
        let (t0, mut o) = (Instant::now(), String::new());
        while !o.contains("a7,b8") && t0.elapsed() < Duration::from_secs(5) { o += &t.wait(); }
        assert!(o.contains(r#""id":"c","sub":"a7,b8""#), "{o}");
        // 说得太多、主程序收不到的那次，别的插件也不知道
        assert!(!t.act("a", "flood").contains("a99"));
        assert!(t.h.peers_at.is_none() && t.h.due().is_none());
        t.act("c", "off");
        assert!(!t.h.at("c").unwrap().s.borrow().want_peers && t.h.at("b").unwrap().s.borrow().want_peers);
    }
}
