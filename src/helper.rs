//! 应用列表的临时子进程：枚举应用、取图标会把 Shell 和第三方扩展加载进进程且不再释放，
//! 放到子进程里，面板关闭即结束，内存全部归还；扩展崩溃也不影响 Dock。
//! 协议（管道，小端）：子 → 父先发应用列表，再按请求逐个发图标；父 → 子每行一个目标。
use crate::launcher::Item;
use crate::tasks::{self, Pixels};
mod quiet;
use std::io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::os::windows::io::OwnedHandle;
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

const MAX: u32 = 4 << 20;

fn put(o: &mut impl Write, b: &[u8]) -> std::io::Result<()> {
    o.write_all(&(b.len() as u32).to_le_bytes())?;
    o.write_all(b)
}
fn num(i: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    i.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn get(i: &mut impl Read) -> std::io::Result<Vec<u8>> {
    let n = num(i)?;
    if n > MAX { return Err(std::io::ErrorKind::InvalidData.into()); }
    let mut b = vec![0; n as usize];
    i.read_exact(&mut b)?;
    Ok(b)
}
fn text(i: &mut impl Read) -> std::io::Result<String> { get(i).map(|b| String::from_utf8_lossy(&b).into_owned()) }

fn put_list(o: &mut impl Write, v: &[Item]) -> std::io::Result<()> {
    o.write_all(&(v.len() as u32).to_le_bytes())?;
    for i in v { for s in i.pack() { put(o, s.as_bytes())?; } }
    o.flush()
}
fn get_list(i: &mut impl Read) -> std::io::Result<Vec<Item>> {
    (0..num(i)?).map(|_| Ok(Item::unpack(text(i)?, text(i)?, &text(i)?))).collect()
}
fn put_icon(o: &mut impl Write, key: &str, p: &Option<Pixels>) -> std::io::Result<()> {
    put(o, key.as_bytes())?;
    let (n, px) = p.as_ref().map(|p| (p.0, &p.1[..])).unwrap_or((0, &[]));
    o.write_all(&n.to_le_bytes())?;
    put(o, px)?;
    o.flush()
}
fn get_icon(i: &mut impl Read) -> std::io::Result<(String, Option<Pixels>)> {
    let (k, n, px) = (text(i)?, num(i)?, get(i)?);
    // 像素数对不上就当作没有图标
    Ok((k, (n > 0 && px.len() as u64 == n as u64 * n as u64 * 4).then_some((n, px))))
}

/// 子进程入口；父进程退出或关闭管道后自行结束。
/// 图标由几个线程同时取：慢在等待磁盘和 Shell 扩展，不是计算。缩放和底板也在这里做完，界面线程拿到就能画
pub fn child(size: i32, tile: bool, list: bool) {
    use windows::Win32::System::Com::*;
    crate::tile::ON.store(tile, std::sync::atomic::Ordering::Relaxed);
    let o = Mutex::new(std::io::BufWriter::new(std::io::stdout()));
    if list && put_list(&mut *o.lock().unwrap(), &tasks::all_apps()).is_err() { return; }
    let (tx, rx) = channel::<String>();
    let rx = Mutex::new(rx);
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
                loop {
                    let Ok(t) = rx.lock().unwrap().recv() else { return };
                    // Shell 同时应付多个请求时偶尔会失败，稍等再试
                    let p = (0..4).find_map(|k| { if k > 0 { std::thread::sleep(std::time::Duration::from_millis(40 << k)); } tasks::shell_icon(&t, size) }).filter(|_| !tasks::generic(&t)).map(|p| crate::tile::apply(crate::launcher::shrink(p, size as u32)));
                    if put_icon(&mut *o.lock().unwrap(), &t, &p).is_err() { std::process::exit(0); }
                }
            });
        }
        for t in std::io::stdin().lock().lines() { let Ok(t) = t else { break }; let _ = tx.send(t); }
        drop(tx);
    });
}

/// 子进程由工作线程启动，界面线程不等待。(已关闭, 进程)
type Slot = Arc<Mutex<(bool, Option<OwnedHandle>)>>;
pub const MANAGER: &str = "#pick-task-manager";
pub const PLAYER: &str = "#pick-idle-player";
pub const FONT: &str = "#pick-font";
pub const APPS: &str = "#pick-custom-apps";
pub const DOCK: &str = "#pick-dock";

pub fn pick_font(current: &str) {
    use windows::Win32::Graphics::Gdi::LOGFONTW;
    use windows::Win32::UI::Controls::Dialogs::*;
    let mut font = LOGFONTW::default();
    let mut flags = CF_SCREENFONTS | CF_FORCEFONTEXIST | CF_NOVERTFONTS | CF_NOSIZESEL | CF_NOSTYLESEL;
    if crate::config::valid_font(current) {
        for (to, ch) in font.lfFaceName.iter_mut().zip(current.encode_utf16()) { *to = ch; }
        flags |= CF_INITTOLOGFONTSTRUCT;
    }
    let mut dialog = CHOOSEFONTW {
        lStructSize: size_of::<CHOOSEFONTW>() as u32, lpLogFont: &mut font, Flags: flags, ..Default::default()
    };
    if unsafe { ChooseFontW(&mut dialog) }.as_bool() {
        let n = font.lfFaceName.iter().position(|&c| c == 0).unwrap_or(font.lfFaceName.len());
        print!("{}", String::from_utf16_lossy(&font.lfFaceName[..n]));
    }
}
/// 选择程序或图标文件的子进程：文件对话框会把 Shell 和扩展加载进来，用完即退出。结果写到标准输出
pub fn pick_file(program_title: Option<&str>) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::*;
    let wide = |s: String| s.encode_utf16().collect::<Vec<u16>>();
    let (filter, title) = if let Some(title) = program_title {
        ("*.exe\0*.exe".to_owned(), title)
    } else {
        (format!("{}\0*.png;*.ico;*.jpg;*.jpeg;*.webp;*.bmp;*.exe", t!("pick.kinds")), t!("pick.title"))
    };
    let kinds = wide(format!("{filter}\0\0"));
    let title = wide(format!("{title}\0"));
    let mut b = [0u16; 1024];
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32, lpstrFile: PWSTR(b.as_mut_ptr()), nMaxFile: b.len() as u32,
        lpstrFilter: PCWSTR(kinds.as_ptr()), lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_HIDEREADONLY, ..Default::default()
    };
    if unsafe { GetOpenFileNameW(&mut o) }.as_bool() {
        let n = b.iter().position(|&c| c == 0).unwrap_or(0);
        print!("{}", String::from_utf16_lossy(&b[..n]));
    }
}
/// 备份存到哪里，或者导入哪个备份
pub fn pick_backup(save: bool) {
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::UI::Controls::Dialogs::*;
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (kinds, title, ext) = (wide(&format!("{}\0*.zip\0", t!("pick.backup"))), wide(if save { t!("set.backup.save") } else { t!("set.backup.load") }), wide("zip"));
    let mut b = [0u16; 1024];
    if save {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        for (o, c) in b.iter_mut().zip(format!("DeskGlaze-{}-{:02}-{:02}.zip", t.wYear, t.wMonth, t.wDay).encode_utf16()) { *o = c; }
    }
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32, lpstrFile: PWSTR(b.as_mut_ptr()), nMaxFile: b.len() as u32,
        lpstrFilter: PCWSTR(kinds.as_ptr()), lpstrTitle: PCWSTR(title.as_ptr()), lpstrDefExt: PCWSTR(ext.as_ptr()),
        Flags: OFN_NOCHANGEDIR | OFN_EXPLORER | OFN_HIDEREADONLY | if save { OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST } else { OFN_FILEMUSTEXIST }, ..Default::default()
    };
    if unsafe { if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) } }.as_bool() {
        let n = b.iter().position(|&c| c == 0).unwrap_or(0);
        print!("{}", String::from_utf16_lossy(&b[..n]));
    }
}
/// 选择要放进分组、应用面板或 Dock 的项目，可以多选，每行输出一个。
pub fn pick_many(kind: &str) {
    use windows::core::HSTRING;
    use windows::Win32::System::Com::*;
    use windows::Win32::UI::Shell::*;
    let pick = || -> windows::core::Result<Vec<String>> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
            let d: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            // 选中快捷方式时要它本身，不要它指向的文件
            let o = d.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_ALLOWMULTISELECT | FOS_NODEREFERENCELINKS;
            d.SetOptions(if matches!(kind, "folder" | "dock-folders") { o | FOS_PICKFOLDERS } else { o })?;
            if matches!(kind, "custom-apps" | "dock-apps") {
                use windows::core::w;
                use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
                let spec = if kind == "dock-apps" { w!("*.exe;*.lnk;*.url") } else { w!("*.exe;*.lnk") };
                d.SetFileTypes(&[COMDLG_FILTERSPEC { pszName: spec, pszSpec: spec }])?;
            }
            let title = match kind {
                "custom-apps" | "dock-apps" => t!("set.apps.add"),
                "dock-folders" => t!("group.folders"),
                _ => t!("group.pick"),
            };
            d.SetTitle(&HSTRING::from(title))?;
            d.Show(None)?;
            let v = d.GetResults()?;
            (0..v.GetCount()?).map(|i| { let p = v.GetItemAt(i)?.GetDisplayName(SIGDN_FILESYSPATH)?; let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); Ok(s) }).collect()
        }
    };
    let Ok(v) = pick() else { return };
    // 选完要把面板重新打开，先让出前台权限
    unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY); }
    print!("{}", v.join("\n"));
}
/// 在工作线程调用：打开选择框并等待结果
pub fn ask_file() -> Option<String> { ask(&["--pick"]) }
pub fn start_pins() -> Option<String> {
    let (child, input, mut output) = quiet::spawn("--start-pins").ok()?;
    drop(input);
    let mut bytes = vec![];
    let read = output.read_to_end(&mut bytes);
    quiet::finish(child, read.is_err());
    read.ok()?;
    Some(String::from_utf8_lossy(&bytes).trim().to_string()).filter(|s| !s.is_empty())
}
pub fn ask(args: &[&str]) -> Option<String> {
    let c = Command::new(std::env::current_exe().ok()?).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).spawn().ok()?;
    unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(c.id()); }
    let o = c.wait_with_output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).trim().to_string()).filter(|s| !s.is_empty())
}

pub struct Helper { slot: Slot, tx: Sender<String>, background: Arc<AtomicBool> }

fn end(c: OwnedHandle) {
    // 子进程只读取信息，直接结束是安全的
    quiet::finish(c, true);
}

/// 一直读到子进程结束或内容不对
fn read(o: &mut impl Read, on_list: impl FnOnce(Vec<Item>), on_icon: impl Fn(String, Option<Pixels>)) {
    let Ok(v) = get_list(o) else { return };
    on_list(v);
    while let Ok((k, p)) = get_icon(o) { on_icon(k, p); }
}

// 枚举过应用以后，后台预热只需要图标。每隔一批检查 Shell 扩展保留的
// 私有提交，超过预算时等回包全部读完再换进程。列表只发一次。
fn recycle(slot: &Slot) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::ProcessStatus::*;
    let s = slot.lock().unwrap();
    let Some(c) = &s.1 else { return true };
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe { GetProcessMemoryInfo(HANDLE(c.as_raw_handle()), &mut m as *mut _ as _, size_of_val(&m) as u32).is_ok() && m.PrivateUsage >= 16 << 20 }
}

fn launch(slot: &Slot, tile: bool, list: bool, size: i32) -> std::io::Result<(PipeWriter, BufReader<PipeReader>)> {
    if slot.lock().unwrap().0 { return Err(std::io::ErrorKind::Interrupted.into()); }
    let mode = if list { "--apps" } else { "--app-icons" };
    let (c, input, output) = quiet::spawn(&format!("{mode} {} {size}", tile as u8))?;
    let mut s = slot.lock().unwrap();
    if s.0 { drop(s); end(c); return Err(std::io::ErrorKind::Interrupted.into()); }
    s.1 = Some(c);
    Ok((input, BufReader::new(output)))
}

/// 缓存能直接画首屏时，把 Shell 枚举移到展开之后。缺图立即启动，面板已关则取消。
fn first_request(rx: &Receiver<String>, delay: Duration) -> Result<Option<String>, RecvTimeoutError> {
    match rx.recv_timeout(delay) {
        Ok(key) => Ok(Some(key)),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(e) => Err(e),
    }
}

impl Helper {
    /// on_end：没启动起来或者管道断了，不会再有新的。关闭（drop）后也会来一次
    pub fn start(tile: bool, warm: bool, cached: impl FnOnce() -> bool + Send + 'static, size: i32, on_list: impl FnOnce(Vec<Item>) + Send + 'static, on_icon: impl Fn(String, Option<Pixels>) + Send + 'static, on_end: impl FnOnce() + Send + 'static) -> std::io::Result<Helper> {
        let (tx, rx) = channel::<String>();
        let slot = Slot::default();
        let s = slot.clone();
        let background = Arc::new(AtomicBool::new(warm));
        let warming = background.clone();
        // 启动进程要几十毫秒，写管道也可能阻塞，都不能放在界面线程
        std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
            // 复用管道线程先取磁盘图标，保证缓存一定先于 Shell 列表返回。
            let first = if cached() && !warm {
                let Ok(first) = first_request(&rx, Duration::from_millis(190)) else { return on_end() };
                first
            } else { None };
            let (mut i, mut o) = match launch(&s, tile, true, size) {
                Ok(p) => p,
                Err(e) => { if !s.lock().unwrap().0 { crate::config::log(&format!("应用列表进程启动失败: {e}")); } return on_end(); }
            };
            if warm {
                // 后台一次只发一个，避免多份高分辨率 Shell 图标同时解码。前台仍走并行路径。
                let run = move || -> std::io::Result<()> {
                    on_list(get_list(&mut o)?);
                    let mut tasks = rx.into_iter().enumerate();
                    while let Some((n, t)) = tasks.next() {
                        if !warming.load(Relaxed) {
                            // 面板在预热途中打开，交还给并行管道。上一条请求已经完整收回。
                            std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
                                for key in std::iter::once(t).chain(tasks.map(|(_, k)| k)) {
                                    if writeln!(i, "{key}").is_err() { break; }
                                }
                            })?;
                            while let Ok((k, p)) = get_icon(&mut o) { on_icon(k, p); }
                            break;
                        }
                        if n % 16 == 0 && recycle(&s) {
                            let old = s.lock().unwrap().1.take();
                            if let Some(c) = old { end(c); }
                            (i, o) = launch(&s, tile, false, size)?;
                        }
                        writeln!(i, "{t}")?;
                        let (k, p) = get_icon(&mut o)?;
                        if k != t { return Err(std::io::ErrorKind::InvalidData.into()); }
                        on_icon(k, p);
                    }
                    Ok(())
                };
                let _ = run();
                return on_end();
            }
            let _ = std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
                read(&mut o, on_list, on_icon);
                on_end();
            });
            for t in first.into_iter().chain(rx) { if writeln!(i, "{t}").is_err() { return; } }
        })?;
        Ok(Helper { slot, tx, background })
    }
    pub fn foreground(&self) { self.background.store(false, Relaxed); }
    pub fn icon(&self, target: &str) { let _ = self.tx.send(target.into()); }
}
impl Drop for Helper {
    fn drop(&mut self) {
        let c = { let mut s = self.slot.lock().unwrap(); s.0 = true; s.1.take() };
        if let Some(c) = c { let _ = std::thread::Builder::new().stack_size(64 * 1024).spawn(move || end(c)); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_grace_preserves_first_request_and_cancels_on_close() {
        let (tx, rx) = channel();
        assert_eq!(first_request(&rx, Duration::ZERO), Ok(None));
        tx.send("one".into()).unwrap();
        tx.send("two".into()).unwrap();
        drop(tx);
        let first = first_request(&rx, Duration::from_secs(1)).unwrap();
        assert_eq!(first.into_iter().chain(rx.try_iter()).collect::<Vec<_>>(), ["one", "two"]);
        assert_eq!(first_request(&rx, Duration::from_secs(1)), Err(RecvTimeoutError::Disconnected));
    }
    #[test]
    fn protocol() {
        let v = vec![Item::new("画图", "a!b", "", ""), Item::default()];
        let mut b = vec![];
        put_list(&mut b, &v).unwrap();
        put_icon(&mut b, "k", &Some((2, vec![7; 16]))).unwrap();
        put_icon(&mut b, "none", &None).unwrap();
        put_icon(&mut b, "bad", &Some((3, vec![7; 16]))).unwrap();
        let mut r = &b[..];
        assert_eq!(get_list(&mut r).unwrap(), v);
        assert!(matches!(get_icon(&mut r).unwrap(), (k, Some((2, p))) if k == "k" && p.len() == 16));
        assert!(get_icon(&mut r).unwrap().1.is_none());
        assert!(get_icon(&mut r).unwrap().1.is_none());
        assert!(get_icon(&mut r).is_err());
        // 断在哪里都会读完返回，好通知界面别再等
        for n in [0, 3, b.len() / 2, b.len()] {
            let (list, icons) = (std::cell::Cell::new(0), std::cell::Cell::new(0));
            read(&mut &b[..n], |v| list.set(v.len()), |_, _| icons.set(icons.get() + 1));
            assert!(if n == b.len() { (list.get(), icons.get()) == (2, 3) } else if n < 4 { list.get() == 0 } else { icons.get() < 3 }, "{n}");
        }
    }
}
