//! A single native renderer per app. Its control pipe carries only endpoint pairs.
//! Each worker has its own two pipes, bounded input queue and STA, including pixel
//! replies. Neither scripts nor the main UI share an I/O wait with another client.
use super::*;
use crate::layer::{Output, Renderer};
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::os::windows::process::CommandExt;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Weak;
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId};

static SERVING: AtomicBool = AtomicBool::new(false);
pub(crate) fn serving() -> bool {
    SERVING.load(Ordering::Relaxed)
}

struct Server(Mutex<Child>);
static SERVER: Mutex<Weak<Server>> = Mutex::new(Weak::new());

#[cfg(test)]
#[path = "render_pipe_tests.rs"]
mod tests;

fn pipe() -> io::Result<(File, File)> {
    let (mut r, mut w) = (HANDLE::default(), HANDLE::default());
    unsafe {
        windows::Win32::System::Pipes::CreatePipe(&mut r, &mut w, None, 65536)?;
        Ok((File::from_raw_handle(r.0), File::from_raw_handle(w.0)))
    }
}

// Only the drawing child gets the two handles. In particular there are no
// inheritable handles that concurrently starting JS processes could keep open.
fn endpoint(child: &Child, file: &File) -> io::Result<usize> {
    let mut copy = HANDLE::default();
    unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            HANDLE(file.as_raw_handle()),
            HANDLE(child.as_raw_handle()),
            &mut copy,
            0,
            false,
            DUPLICATE_SAME_ACCESS,
        )?;
    }
    Ok(copy.0 as usize)
}

fn connect(exe: &std::ffi::OsStr) -> io::Result<(Arc<Server>, u32, File, File)> {
    let (input, requests) = pipe()?;
    let (replies, output) = pipe()?;
    let mut slot = SERVER.lock().unwrap();
    let server = match slot.upgrade() {
        Some(s) if s.0.lock().unwrap().try_wait()?.is_none() => s,
        _ => {
            let c = Command::new(exe)
                .arg("--plugin-render")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(0x0800_4000)
                .spawn()?;
            let s = Arc::new(Server(Mutex::new(c)));
            *slot = Arc::downgrade(&s);
            s
        }
    };
    let mut c = server.0.lock().unwrap();
    let pair = [endpoint(&c, &input)?, endpoint(&c, &output)?];
    let pid = c.id();
    writeln!(c.stdin.as_mut().unwrap(), "{} {}", pair[0], pair[1])?;
    drop(c);
    Ok((server, pid, requests, replies))
}

pub(super) struct Channel {
    pub feed: Arc<Feed>,
    pub(super) pid: AtomicU32,
    tid: AtomicU32,
    failed: AtomicBool,
}

impl Channel {
    pub fn new(id: &str, layout: &str, rest: &str) -> serde_json::Result<Arc<Self>> {
        // The renderer never needs user settings, JS source or non-rendering permissions.
        #[derive(serde::Deserialize)]
        struct Options {
            dir: String,
            #[serde(default)]
            level: u32,
            #[serde(default)]
            perms: Vec<String>,
        }
        let info: Options = serde_json::from_str(&format!("{{{rest}}}"))?;
        let layers = info.perms.iter().any(|p| p == "layer");
        let files = info.level >= 11 && info.perms.iter().any(|p| p == "files");
        let wide = info.level >= 8;
        let feed = Arc::new(Feed::new(256, 4 << 20));
        feed.send(&format!(r#"{{"id":{},"dir":{},"layout":{layout},"layers":{layers},"files":{files},"wide":{wide}}}"#,quote(id),quote(&info.dir)));
        Ok(Arc::new(Self {
            feed,
            pid: 0.into(),
            tid: 0.into(),
            failed: false.into(),
        }))
    }
    // Keep the coalesced layout / peer snapshots for the first frame. A tray
    // script that never draws does not need pipes, a window thread or a GPU.
    fn wait_for_draw(&self) -> bool {
        let mut q = self.feed.q.lock().unwrap();
        while !q.shut {
            if q.v.iter().any(|m| {
                m.text.starts_with(r#"{"t":"layer","#) || m.text.starts_with(r#"{"t":"paint","#)
            }) || q.v.len() >= self.feed.lines / 2
                || q.bytes >= self.feed.bytes / 2
            {
                return true;
            }
            q = self.feed.bell.wait(q).unwrap();
        }
        false
    }
    pub fn failed(&self) -> bool {
        self.failed.load(Ordering::Acquire)
    }
    pub fn fail(&self) {
        self.failed.store(true, Ordering::Release);
        self.feed.shut(true);
    }
    pub fn owns(&self, hwnd: isize) -> bool {
        let mut pid = 0;
        let tid = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                HWND(hwnd as _),
                Some(&mut pid),
            )
        };
        tid != 0
            && tid == self.tid.load(Ordering::Acquire)
            && pid == self.pid.load(Ordering::Acquire)
    }
    pub fn start(
        self: &Arc<Self>,
        exe: std::ffi::OsString,
        id: String,
        script: Arc<Feed>,
        child: Arc<Mutex<Option<Child>>>,
        tell: impl Fn(Msg) + Send + 'static,
    ) -> io::Result<()> {
        let channel = self.clone();
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                if !channel.wait_for_draw() {
                    return;
                }
                if let Err(e) = channel.run(&exe, &id, script, tell) {
                    crate::config::log(&format!("插件 {id} 绘制管道异常: {e}"));
                }
                // Normal unload closes the request queue first. A broken renderer
                // otherwise follows the existing per-instance restart path.
                if !channel.feed.q.lock().unwrap().shut {
                    channel.fail();
                    if let Some(c) = child.lock().unwrap().as_mut() {
                        let _ = c.kill();
                    }
                }
            })?;
        Ok(())
    }
    fn run(
        &self,
        exe: &std::ffi::OsStr,
        id: &str,
        script: Arc<Feed>,
        tell: impl Fn(Msg),
    ) -> io::Result<()> {
        let (_server, pid, mut w, r) = connect(exe)?;
        self.pid.store(pid, Ordering::Release);
        let queue = self.feed.clone();
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                while let Some(mut s) = queue.pull() {
                    s.push('\n');
                    if w.write_all(s.as_bytes()).is_err() {
                        break;
                    }
                }
            })?;
        let mut r = BufReader::new(r);
        let mut line = Vec::new();
        loop {
            line.clear();
            if !matches!((&mut r).take(LINE).read_until(b'\n', &mut line),Ok(n) if n>0 && line.ends_with(b"\n"))
            {
                break;
            }
            if let Some(header) = line.strip_prefix(b"DGPIX ") {
                let Some(frame) = read_frame(header, &mut r) else {
                    break;
                };
                tell(Msg {
                    id: id.into(),
                    what: What::Pixels(frame),
                });
                continue;
            }
            let Ok(s) = std::str::from_utf8(&line) else {
                break;
            };
            if let Some(tid) = s.strip_prefix("STA ") {
                let Ok(tid) = tid.trim().parse() else { break };
                self.tid.store(tid, Ordering::Release);
            } else if let Some(data) = s.strip_prefix("INPUT ") {
                let msg = format!(
                    r#"{{"t":"event","id":{},"name":"layer","data":{}}}"#,
                    quote(id),
                    data.trim_end()
                );
                if script.send(&msg) == Fed::Full {
                    break;
                }
            } else if let Some(m) =
                parse(s).filter(|m| m.id == id && matches!(m.what, What::Desktop(_)))
            {
                tell(m);
            }
        }
        Ok(())
    }
}

pub(crate) fn write_frame(w: &mut impl Write, f: crate::raster::Frame) -> io::Result<()> {
    writeln!(w, "DGPIX {} {} {}", f.ticket, f.w, f.h)?;
    w.write_all(&f.pixels)?;
    w.flush()
}

pub(crate) fn serve() {
    SERVING.store(true, Ordering::Relaxed);
    if let Err(e) = crate::gfx::share_plugin_devices() {
        crate::config::log(&format!("共享绘制设备初始化失败: {e}"));
        return;
    }
    crate::lang::set(crate::config::Config::pick_lang());
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let Some((r, w)) = line.split_once(' ') else {
            break;
        };
        let (Ok(r), Ok(w)) = (r.parse::<usize>(), w.parse::<usize>()) else {
            break;
        };
        if r == 0 || w == 0 || r == w {
            break;
        }
        // The only writer is the parent, which transferred each endpoint once.
        let (r, w) = unsafe { (File::from_raw_handle(r as _), File::from_raw_handle(w as _)) };
        let _ = std::thread::Builder::new().spawn(move || {
            use windows::Win32::System::WinRT::*;
            unsafe {
                if RoInitialize(RO_INIT_MULTITHREADED).is_err() {
                    return;
                }
            }
            let _ = session(r, w);
            unsafe {
                RoUninitialize();
            }
        });
    }
}

#[derive(serde::Deserialize)]
struct Init {
    id: String,
    dir: std::path::PathBuf,
    layout: crate::layer::Layout,
    wide: bool,
    layers: bool,
    files: bool,
}

fn session(r: File, output: File) -> io::Result<()> {
    let mut r = BufReader::new(r);
    let mut line = String::new();
    (&mut r).take(LINE).read_line(&mut line)?;
    let Init {
        id,
        dir,
        layout,
        wide,
        layers,
        files,
    } = serde_json::from_str(&line)?;
    let key = quote(&id);
    let sent = std::cell::Cell::new(false);
    let Some(mut renderer) = Renderer::new(id.clone(), dir, wide, files, layout, move |msg| {
        let mut stream = &output;
        if !sent.replace(true) {
            let _ = writeln!(stream, "STA {}", unsafe { GetCurrentThreadId() });
        }
        let _ = match msg {
            Output::Pixels(px) => write_frame(&mut stream, px),
            Output::Input(data) => writeln!(stream, "INPUT {data}"),
            Output::Notice(n) => {
                if let Ok(data) = serde_json::to_string(&n) {
                    let _ = writeln!(stream, r#"{{"t":"desktop","id":{key},"data":{data}}}"#);
                }
                Ok(())
            }
        };
    }) else {
        return Ok(());
    };
    loop {
        line.clear();
        if (&mut r).take(4 << 20).read_line(&mut line)? == 0 || !line.ends_with('\n') {
            break;
        }
        if line.starts_with(r#"{"t":"layer","#) {
            if layers {
                if let Some(Msg {
                    id: from,
                    what: What::Layer(p),
                }) = parse(&line)
                {
                    if from == id {
                        renderer.submit(p);
                    }
                }
            }
        } else if line.starts_with(r#"{"t":"paint","#) {
            #[derive(serde::Deserialize)]
            struct Paint {
                data: crate::raster::Request,
            }
            if let Ok(p) = serde_json::from_str::<Paint>(&line) {
                renderer.paint(p.data);
            }
        } else {
            #[derive(serde::Deserialize)]
            struct Command {
                id: String,
                name: String,
                data: serde_json::Value,
            }
            let Ok(m) = serde_json::from_str::<Command>(&line) else {
                continue;
            };
            if m.name == "@layers" {
                if let Ok(list) = serde_json::from_value::<Vec<PeerLayer>>(m.data) {
                    renderer.peer(&m.id, &list);
                }
            } else if m.id == id {
                let data = match m.data {
                    serde_json::Value::String(s) => s,
                    v => v.to_string(),
                };
                renderer.command(&m.name, &data);
            }
        }
    }
    Ok(())
}
