//! 插件进程的 STA 窗口线程。脚本只将增量写入有界队列，绘图期间不持锁。
use super::*;
use std::sync::{Arc, Mutex};
use windows::core::w;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};

pub(crate) enum Output {
    Input(String),
    Notice(Notice),
    Pixels(crate::raster::Frame),
}
pub(super) struct Bridge(Box<dyn Fn(Output) + Send>);
impl Bridge {
    pub(super) fn input(&self, data: String) {
        (self.0)(Output::Input(data));
    }
    pub(super) fn notice(&self, n: Notice) {
        (self.0)(Output::Notice(n));
    }
}

pub(super) fn interactive(active: bool) {
    use windows::Win32::System::Threading::*;
    if crate::live::render::serving() {
        // 提升正在拖动的那一个窗口线程，不能改变整个绘制服务的优先级。
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), if active { THREAD_PRIORITY_ABOVE_NORMAL } else { THREAD_PRIORITY_NORMAL });
        }
        return;
    }
    let class = if active {
        NORMAL_PRIORITY_CLASS
    } else {
        BELOW_NORMAL_PRIORITY_CLASS
    };
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), class);
    }
}

struct Start {
    id: String,
    dir: std::path::PathBuf,
    wide: bool,
    files: bool,
    bridge: Bridge,
}
#[derive(Default)]
struct Pending {
    layout: Option<Layout>,
    peers: std::collections::HashMap<String, Vec<crate::live::PeerLayer>>,
    patches: Vec<Put>,
    canvases: Vec<crate::raster::Request>,
    commands: Vec<(String, String)>,
    cover_cmd: Option<String>,
    stop: bool,
}
struct Mail {
    pending: Mutex<Pending>,
    event: isize,
}
impl Drop for Mail {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(HANDLE(self.event as _));
        }
    }
}
impl Mail {
    fn wake(&self) {
        unsafe {
            let _ = SetEvent(HANDLE(self.event as _));
        }
    }
}
pub(crate) struct Renderer {
    start: Option<Start>,
    mail: Arc<Mail>,
}
impl Drop for Renderer {
    fn drop(&mut self) {
        self.mail.pending.lock().unwrap().stop = true;
        self.mail.wake();
    }
}
impl Renderer {
    pub fn new(
        id: String,
        dir: std::path::PathBuf,
        wide: bool,
        files: bool,
        layout: Layout,
        send: impl Fn(Output) + Send + 'static,
    ) -> Option<Self> {
        let event = unsafe { CreateEventW(None, false, false, None).ok()?.0 as isize };
        let pending = Mutex::new(Pending {
            layout: Some(layout),
            ..Default::default()
        });
        Some(Self {
            start: Some(Start {
                id,
                dir,
                wide,
                files,
                bridge: Bridge(Box::new(send)),
            }),
            mail: Arc::new(Mail { pending, event }),
        })
    }
    fn ensure(&mut self) {
        if let Some(init) = self.start.take() {
            let mail = self.mail.clone();
            let thread = std::thread::Builder::new()
                .name("plugin-render".into())
                .spawn(move || {
                    if let Err(e) = unsafe { run(init, mail) } {
                        crate::config::log(&format!("插件窗口初始化失败: {e}"));
                        // 共享模式下退出线程即关闭本实例的回复管道，不能终止其他绘制线程。
                        if !crate::live::render::serving() { std::process::exit(1); }
                    }
                });
            if let Err(e) = thread {
                crate::config::log(&format!("无法启动插件绘制线程: {e}"));
                if !crate::live::render::serving() { std::process::exit(1); }
            }
        }
        self.mail.wake();
    }
    pub fn submit(&mut self, mut p: Put) {
        {
            let mut q = self.mail.pending.lock().unwrap();
            if q.patches
                .iter_mut()
                .rev()
                .find(|v| v.name == p.name)
                .is_some_and(|v| v.join(&mut p))
            {
                return;
            }
            if q.patches.len() >= 64 {
                // 删除是顺序屏障，不能跨过删除合并。
                if p.gone {
                    q.patches.retain(|old| old.name != p.name);
                }
                if q.patches.len() >= 64 {
                    return;
                }
            }
            q.patches.push(p);
        }
        self.ensure();
    }
    pub fn peer(&self, id: &str, items: &[crate::live::PeerLayer]) {
        self.mail
            .pending
            .lock()
            .unwrap()
            .peers
            .insert(id.into(), items.to_vec());
        if self.start.is_none() {
            self.mail.wake();
        }
    }
    pub fn paint(&mut self, q: crate::raster::Request) {
        let mut mail = self.mail.pending.lock().unwrap();
        if mail.canvases.len() < 12 {
            mail.canvases.push(q);
        }
        drop(mail);
        self.ensure();
    }
    pub fn command(&mut self, name: &str, data: &str) {
        {
            let mut q = self.mail.pending.lock().unwrap();
            if name == "@layout" {
                q.layout = serde_json::from_str(data).ok();
            } else if name == "@cover" {
                // 封面可在渲染线程懒启动前到达，单独保留最新一份以免丢失
                q.cover_cmd = Some(data.into());
            } else if self.start.is_none() && q.commands.len() < 64 {
                q.commands.push((name.into(), data.into()));
            }
        }
        if self.start.is_none() {
            self.mail.wake();
        }
    }
}

impl Scene {
    fn layout(&mut self, layout: Layout, ctl: HWND) {
        // 按住时也可能切进游戏。不能等到窗口收到松手才把插件降回后台。
        if self.game_first != layout.game_first {
            self.game_first = layout.game_first;
            if self.layers.iter().any(|l| l.down) { interactive(!self.game_first); }
        }
        let before = self.cfg.render;
        self.cfg.o = layout.opts;
        self.cfg.custom_font.clone_from(&layout.custom_font);
        self.cfg.tones = layout.tones;
        self.tall = layout.tall;
        self.displays = layout
            .screens
            .into_iter()
            .enumerate()
            .map(|(i, d)| {
                let [left, top, right, bottom] = d.rect;
                (
                    d.tag,
                    Spot {
                        at: i.checked_sub(1),
                        mon: d.mon,
                        rect: RECT {
                            left,
                            top,
                            right,
                            bottom,
                        },
                        scale: d.scale,
                        hz: d.hz,
                        full: d.full,
                    },
                )
            })
            .collect();
        if before != self.cfg.render && self.g.revive(self.cfg.render).is_ok() {
            self.icons.clear();
            self.cover_bmp = None;
            self.layer_reset_device();
        }
        crate::app::look(&mut self.g, &self.cfg, &mut self.layers);
        self.g.dark = layout.dark;
        self.wall(ctl);
        self.layer_tick();
        self.layer_redraw();
    }
    fn wall(&self, ctl: HWND) {
        if self.cfg.accent_auto
            || self
                .layers
                .iter()
                .any(|l| l.deep && self.cfg.desk_ink || l.glass.is_some())
        {
            crate::wall::load(
                ctl,
                self.displays
                    .iter()
                    .map(|(_, p)| (p.mon, p.rect, (self.cfg.bar_total() * p.scale) as i32))
                    .collect(),
            );
        }
    }
    fn control(&mut self, name: &str, data: &str, ctl: HWND) {
        match name {
            "@redraw" => {
                self.wall(ctl);
                self.layer_redraw();
            }
            "@cover" => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                    let rev = v["rev"].as_u64().unwrap_or(0);
                    let sz = v["size"].as_u64().unwrap_or(0) as u32;
                    let b64 = v["b64"].as_str().unwrap_or_default();
                    let next = if rev == 0 || sz == 0 || sz > 256 || b64.is_empty() {
                        None
                    } else {
                        let expect = (sz as usize) * (sz as usize) * 4;
                        crate::jshost::b64_decode(b64, expect).ok().filter(|px| px.len() == expect).map(|px| (rev, sz, px))
                    };
                    if self.cover_px.as_ref().map(|c| c.0) != next.as_ref().map(|c| c.0) {
                        self.cover_px = next;
                        self.cover_bmp = None;
                        let mut any = false;
                        for l in &mut self.layers {
                            if canvas::uses_cover(&l.draw) { l.dirty = true; any = true; }
                        }
                        if any { self.layer_draw(); }
                    }
                }
            }
            "@pick" => {
                if let Ok((name, active)) = serde_json::from_str::<(String, bool)>(data) {
                    if let Some(l) = self.layers.iter_mut().find(|l| l.name == name) {
                        l.pick = active.then(Instant::now);
                        l.dirty = true;
                        self.layer_draw();
                    }
                }
            }
            "@place" => {
                if let Ok((name, to)) = serde_json::from_str::<(String, (f32, f32))>(data) {
                    if let Some(k) = self.layers.iter().position(|l| l.name == name) {
                        let p = self.spot_or(&self.layers[k].screen);
                        let l = &mut self.layers[k];
                        l.off = (l.off.0 + to.0 - l.at.0, l.off.1 + to.1 - l.at.1);
                        (l.at, l.place, l.dirty) = (to, Some(to), true);
                        let (x, y) = p.pos(to);
                        l.surf.shift(x, y);
                        self.bridge.input(format!(
                            "{{\"name\":{},\"type\":\"place\",\"x\":{:.1},\"y\":{:.1}}}",
                            crate::live::quote(&name),
                            to.0,
                            to.1
                        ));
                        self.layer_draw();
                    }
                }
            }
            "@raise" => {
                if let Some(l) = self
                    .layers
                    .iter()
                    .find(|l| l.name == data && !l.deep && l.surf.shown.get())
                {
                    l.surf.raise();
                }
            }
            #[cfg(feature = "shot")]
            "@shot" => self.shot(data),
            _ => {}
        }
    }
    #[cfg(feature = "shot")]
    fn shot(&mut self, data: &str) {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(data) else {
            return;
        };
        let Some(l) = self
            .layers
            .iter()
            .find(|l| Some(l.name.as_str()) == v["name"].as_str())
        else {
            return;
        };
        let h = l.surf.hwnd.0 as isize;
        if let Some(path) = v["save"].as_str() {
            l.surf.save(std::path::Path::new(path));
        } else if let Some(d) = v["wheel"].as_i64() {
            self.layer_wheel(h, d as i32);
        } else if let Some(kind) = v["kind"].as_str() {
            *crate::shot::CURSOR.lock().unwrap() = serde_json::from_value(v["pt"].clone()).ok();
            self.layer_mouse(h, kind, v["button"].as_u64().unwrap_or_default() as u8);
            *crate::shot::CURSOR.lock().unwrap() = None;
        }
    }
    fn input(&mut self, e: crate::Ev, more: &mut bool) {
        use crate::Ev::*;
        match e {
            Move(h, _, _) => {
                self.layer_mouse(h, "move", 0);
            }
            Leave(h) => {
                self.layer_mouse(h, "leave", 0);
            }
            Down(h, b, _, _) => {
                self.layer_mouse(h, "down", b);
            }
            Up(h, b, _, _) => {
                self.layer_mouse(h, "up", b);
            }
            Cancel(h) => {
                self.layer_mouse(h, "cancel", 0);
            }
            Wheel(h, d) => {
                self.layer_wheel(h, d);
            }
            Drop(h, files, _, _) if self.files => {
                if let Some(l) = self
                    .layers
                    .iter()
                    .find(|l| l.surf.hwnd.0 as isize == h && l.takes_files)
                {
                    let paths = files
                        .into_iter()
                        .filter(|f| f.len() < 4096)
                        .take(16)
                        .collect();
                    self.bridge.notice(Notice::Drop(l.name.clone(), paths));
                }
            }
            Note(crate::NOTE_ICON) => *more = true,
            Note(crate::NOTE_WALL) => {
                if self.cfg.accent_auto {
                    if let Some(w) = crate::wall::get() {
                        self.g.accent = rgba(w.tone, 1.);
                    }
                }
                self.layer_redraw();
            }
            _ => {}
        }
    }
    // 帧写入本插件专属的回复管道，慢接收端不会占用别的窗口线程。
    fn paint(&self, surface: &mut Option<Surface>, req: &crate::raster::Request) -> bool {
        let Some((w, h, scale)) = req.extent() else {
            return true;
        };
        if surface.is_none() {
            *surface = Surface::bare(crate::SURF_CLASS, false, scale).ok();
        }
        let Some(buf) = surface else { return true };
        drew();
        let mut files = std::collections::HashMap::new();
        for (f, n) in canvas::pics(&req.ops, req.zoom, req.scale) {
            let image = files.entry((f, n)).or_insert_with(|| {
                crate::panel::pic_file(&self.id, &self.dir, f).map_or(AppIcon::Missing, |p| {
                    self.icons.picture(&p.to_string_lossy(), n, true)
                })
            });
            if matches!(image, AppIcon::Wait) {
                return false;
            }
        }
        buf.scale = scale;
        buf.place(0, 0, w as i32, h as i32);
        let ok = buf.draw_hidden(&self.g, 255, |g| {
            g.ink.set(req.ink);
            canvas::draw(
                g,
                R::new(0., 0., req.size[0], req.size[1]),
                req.zoom,
                req.scale,
                &req.ops,
                |f, n| match files.get(&(f, n)) {
                    Some(AppIcon::Ready(b)) => Some(b.clone()),
                    _ => None,
                },
            );
            g.ink.set(0);
        });
        if !ok {
            // 设备丢失时在下一轮重建设备后重试，避免首张面板一直空白。
            return !self.g.lost.get();
        }
        if let Some(px) = buf
            .pixels()
            .filter(|b| Some(b.len()) == crate::raster::bytes(w, h))
        {
            (self.bridge.0)(Output::Pixels(crate::raster::Frame { ticket: req.ticket, w, h, pixels: px }));
        }
        true
    }
    fn windows(&self) -> Vec<Window> {
        self.layers
            .iter()
            .map(|l| Window {
                name: l.name.clone(),
                at: l.at,
                size: l.size,
                screen: l.screen.clone(),
                hit: l.hit,
                deep: l.deep,
                shown: l.surf.shown.get(),
                files: l.takes_files,
                hwnd: l.surf.hwnd.0 as isize,
                x: l.surf.x,
                y: l.surf.y,
                w: l.surf.w,
                h: l.surf.h,
                scale: l.surf.scale,
            })
            .collect()
    }
}

const TRIM_AFTER: Duration = Duration::from_secs(5);
/// 整个绘制进程这么久没画过东西，才把驱动和堆攒着的内存还给系统
const QUIET: Duration = Duration::from_secs(15);
/// 进程里所有插件共用：最后一次画是什么时候，画完以后还过没有
static DRAWN: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
/// 要画东西了
pub(super) fn drew() { *DRAWN.lock().unwrap() = Some((Instant::now(), false)); }
/// 安静够久、而且还没还过
fn quiet(v: Option<(Instant, bool)>, now: Instant) -> bool { v.is_some_and(|(at, done)| !done && now.saturating_duration_since(at) >= QUIET) }
/// 都不画了就还一次内存；返回是不是不用再惦记
fn give_back(g: &Gfx) -> bool {
    {
        let mut v = DRAWN.lock().unwrap();
        if !quiet(*v, Instant::now()) { return v.is_none_or(|v| v.1); }
        if let Some(v) = v.as_mut() { v.1 = true; }
    }
    g.relax();
    use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
    unsafe {
        if let Ok(h) = GetProcessHeap() { let _ = HeapCompact(h, HEAP_FLAGS(0)); }
        let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
    }
    true
}

// 只使用嵌入画布的插件不需要检查鼠标和桌面窗口。资源清理完毕后可一直等消息。
fn wait_ms(now: Instant, deadlines: [Option<Instant>; 3], more: bool, painting: bool) -> u32 {
    let timeout = if more { 1 } else if painting { 6 } else { u32::MAX };
    let Some(at) = deadlines.into_iter().flatten().min() else { return timeout };
    let ms = at.saturating_duration_since(now).as_nanos().div_ceil(1_000_000);
    ms.clamp(1, timeout as u128) as u32
}

fn frame_rate(game_first: bool, hz: u32) -> u32 {
    if game_first { 20 } else { hz.clamp(60, 240) }
}

unsafe fn run(init: Start, mail: Arc<Mail>) -> windows::core::Result<()> {
    OleInitialize(None)?;
    let hi: HINSTANCE = GetModuleHandleW(None)?.into();
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(crate::surf_proc),
        hInstance: hi,
        lpszClassName: crate::SURF_CLASS,
        ..Default::default()
    });
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(crate::ctl_proc),
        hInstance: hi,
        lpszClassName: crate::CTL_CLASS,
        ..Default::default()
    });
    // 图层的毛玻璃垫在单独的窗口上，少了这个类就只能退回纯色
    RegisterClassW(&WNDCLASSW {
        lpfnWndProc: Some(crate::plain_proc),
        hInstance: hi,
        lpszClassName: crate::GLASS_CLASS,
        ..Default::default()
    });
    let ctl = crate::ctl_window(w!("plugin-render"))?;
    let initial = mail.pending.lock().unwrap().layout.take().unwrap();
    let mut scene = Scene {
        id: init.id,
        dir: init.dir,
        bridge: init.bridge,
        wide: init.wide,
        files: init.files,
        displays: vec![],
        game_first: false,
        tall: 0,
        peers: Default::default(),
        layers: vec![],
        icons: Icons::new(ctl),
        g: Gfx::new(initial.opts.render)?,
        cfg: crate::config::Config {
            o: initial.opts, custom_font: initial.custom_font.clone(),
            ..Default::default()
        },
        layer_due: false,
        layer_schedule: Default::default(),
        cover_px: None,
        cover_bmp: None,
        paths: Default::default(),
    };
    scene.layout(initial, ctl);
    let mut windows = vec![];
    let mut surface = None;
    let mut canvases = std::collections::VecDeque::new();
    let mut more = false;
    let mut next = Instant::now();
    let mut tick = next;
    let mut trim = Some(next + TRIM_AFTER);
    let mut last_canvas = None;
    let handles = [HANDLE(mail.event as _)];
    loop {
        // 窗口回调重入时只入队，回到循环再处理。
        let mut m = MSG::default();
        for _ in 0..64 {
            if !PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                break;
            }
            if m.message == WM_QUIT {
                break;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        let pending = std::mem::take(&mut *mail.pending.lock().unwrap());
        if pending.stop {
            break;
        }
        if let Some(layout) = pending.layout {
            scene.layout(layout, ctl);
        }
        if let Some(cover) = pending.cover_cmd {
            scene.control("@cover", &cover, ctl);
        }
        for (id, items) in pending.peers {
            if items.is_empty() {
                scene.peers.remove(&id);
            } else {
                scene.peers.insert(id, items);
            }
        }
        if !pending.patches.is_empty() {
            let had_wall = scene.layers.iter().any(|l| l.deep || l.glass.is_some());
            scene.layer_put(pending.patches);
            if !had_wall && scene.layers.iter().any(|l| l.deep || l.glass.is_some()) {
                scene.wall(ctl);
            }
        }
        for q in pending.canvases {
            if canvases.len() < 16 {
                canvases.push_back(q);
            }
        }
        for (name, data) in pending.commands {
            scene.control(&name, &data, ctl);
        }
        while let Some(e) = crate::QUEUE.with(|q| q.borrow_mut().pop_front()) {
            scene.input(e, &mut more);
        }
        if more {
            more = scene.icons.drain_layer_pics(&scene.g);
            scene.layer_draw();
        }
        let now = Instant::now();
        if !scene.layers.is_empty() && now >= tick {
            scene.layer_tick();
            tick = now + Duration::from_millis(LOOK as u64);
        }
        if scene.g.lost.get() {
            scene.g.revive(scene.cfg.render)?;
            scene.icons.clear();
            scene.cover_bmp = None;
            scene.layer_reset_device();
            scene.layer_redraw();
        }
        if !scene.layers.is_empty() || !canvases.is_empty() {
            trim.get_or_insert(now + TRIM_AFTER);
        }
        if trim.is_some_and(|t| now >= t) {
            if canvases.is_empty() && last_canvas.is_some_and(|t| now.saturating_duration_since(t) >= TRIM_AFTER) {
                surface = None;
                last_canvas = None;
            }
            let idle = scene.layers.is_empty() && canvases.is_empty() && last_canvas.is_none();
            if idle {
                scene.icons.clear();
                scene.cover_bmp = None;
            } else {
                scene.icons.pics_trim(&[], false);
            }
            let again = scene.g.slim();
            // 桌宠睡着、小组件不变时图层还在，也算安静
            if give_back(&scene.g) && idle && !again {
                trim = None;
            } else {
                trim = Some(now + TRIM_AFTER);
            }
        }
        if scene.layer_due && now >= next {
            scene.layer_frame();
            let hz = scene
                .displays
                .iter()
                .map(|(_, p)| p.hz)
                .max()
                .unwrap_or(60);
            next = now + Duration::from_secs_f64(1. / frame_rate(scene.game_first, hz) as f64);
            if let Some(resume) = scene.layer_schedule.resume {
                next = next.max(resume);
            }
        }
        for _ in 0..canvases.len().min(3) {
            let q = canvases.pop_front().unwrap();
            last_canvas = Some(Instant::now());
            if !scene.paint(&mut surface, &q) {
                canvases.push_back(q);
            }
        }
        let snapshot = scene.windows();
        if windows != snapshot {
            windows = snapshot;
            scene.bridge.notice(Notice::Windows(windows.clone()));
        }
        if !crate::QUEUE.with(|q| q.borrow().is_empty()) {
            continue;
        }
        let wait = wait_ms(
            Instant::now(),
            [(!scene.layers.is_empty()).then_some(tick), scene.layer_due.then_some(next), trim],
            more,
            !canvases.is_empty(),
        );
        MsgWaitForMultipleObjectsEx(Some(&handles), wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
    }
    if scene.layers.iter().any(|l| l.down) {
        interactive(false);
    }
    drop(surface);
    drop(scene);
    let _ = DestroyWindow(ctl);
    OleUninitialize();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_limits_plugin_frames_and_old_layouts_default_to_desktop() {
        let mut layout = serde_json::to_value(test_layout()).unwrap();
        layout.as_object_mut().unwrap().remove("game_first");
        let old: Layout = serde_json::from_value(layout.clone()).unwrap();
        assert!(!old.game_first);
        assert_eq!(frame_rate(old.game_first, 144), 144);
        layout["game_first"] = true.into();
        let playing: Layout = serde_json::from_value(layout).unwrap();
        assert_ne!(playing, old);
        assert_eq!(frame_rate(playing.game_first, 240), 20);
        assert_eq!(frame_rate(playing.game_first, 60), 20);
        assert_eq!(frame_rate(old.game_first, 360), 240);
    }

    #[test]
    fn memory_goes_back_once_after_the_whole_process_is_quiet() {
        let at = Instant::now();
        assert!(!quiet(None, at) && !quiet(Some((at, false)), at + QUIET - Duration::from_millis(1)));
        assert!(quiet(Some((at, false)), at + QUIET) && !quiet(Some((at, true)), at + QUIET * 9));
    }
    #[test]
    fn idle_canvas_waits_for_messages_without_polling() {
        let now = Instant::now();
        let tick = now + Duration::from_millis(LOOK.into());
        let next = now + Duration::from_millis(8);
        let trim = now + TRIM_AFTER;
        assert_eq!(wait_ms(now, [None; 3], false, false), u32::MAX);
        assert_eq!(wait_ms(now, [None, None, Some(trim)], false, false), 5000);
        assert_eq!(wait_ms(now, [Some(tick), None, Some(trim)], false, false), LOOK);
        assert_eq!(wait_ms(now, [Some(tick), Some(next), Some(trim)], false, false), 8);
        assert_eq!(wait_ms(now, [None; 3], false, true), 6);
        assert_eq!(wait_ms(now, [None; 3], true, false), 1);
    }
}
