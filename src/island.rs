//! 灵动岛：顶部中央的黑色胶囊，同时承载多个「活动」——倒计时、秒表、应用进度、正在播放、插件内容、文件中转站。
//! 主活动在胶囊里，其余缩成右侧的小圆点；音量、充电、耳机、断网等短暂提示；鼠标停留展开，滚轮切换。
//! 没有内容时窗口隐藏，没有动画时不重绘；不开对应功能就不检测。
mod behavior;
mod chrome;
mod motion;
mod surface;
use crate::app::*;
use crate::gfx::*;
use crate::panel::{El, Tag};
use crate::popup::Act;
use crate::smart::{self, Kind};
use crate::*;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

/// 展开后页签那一行的高度
const HEAD: f32 = 40.0;
/// 插件页里标题下面最多多高，再多的到插件自己的面板里看
const TALL: f32 = 164.0;
/// 插件声明了 bare（不要标题、画布也上岛）时最多多高；屏幕矮的话还会再收
const TALL_BARE: f32 = 340.0;
/// 收起时画布的逻辑高度：胶囊的高矮随外观变，画布总在正中间，放不下就等比缩小
const THIN: f32 = 26.0;
/// 提供者的 opt_motion。三个延时按毫秒计，最后一项为弹簧角频率。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Motion { hover: u32, line: u32, leave: u32, frequency: u32 }
impl Motion {
    const DEFAULT: Self = Self { hover: 80, line: 24, leave: 180, frequency: 27 };
    fn read(value: &str) -> Self {
        let mut fields = value.split(',');
        let mut next = || fields.next()?.trim().parse::<u32>().ok();
        let (Some(hover @ 10..=1000), Some(line @ 10..=1000), Some(leave @ 50..=2000), Some(frequency @ 12..=40))
            = (next(), next(), next(), next()) else { return Self::DEFAULT };
        if fields.next().is_some() { return Self::DEFAULT; }
        Self { hover, line, leave, frequency }
    }
}
/// 展开时提示占的高度：加在最下面，上面的内容和按钮都不动
const TIP: f32 = 40.0;
/// 中转站最多放几个、一页几个；剪贴板、任务一页几条
const SHELF_MAX: usize = 50;
const SHELF_PAGE: usize = 12;
const CLIP_PAGE: usize = 6;
const JOB_PAGE: usize = 5;
/// 剪贴板历史留几条、最多固定几条、没固定的留多久（秒）
const CLIP_MAX: usize = 20;
const PIN_MAX: usize = 10;
const CLIP_LIFE: u64 = 8 * 3600;
/// 排着队的提示过了这么久（秒）就不再弹
const STALE: u64 = 10;
const GREEN: u32 = 0x30D158;
const ORANGE: u32 = 0xFF9F0A;
const RED: u32 = 0xFF453A;

/// 岛上的操作
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do { Media(u8), Timer(u32), Add(u32), Pause, Stop, Watch, WatchStop, Page(A), Browse, /** 收起时并排显示的一段：停留或点击都展开它 */ Side(A), Focus(isize), File(usize), CopyFiles, ClearFiles, Clip(usize), ClearClips, Go, /** 固定展开 */ Keep, Prefs, UpdateProvider, /** 切到播放器窗口 */ Player, Seek, Mute, Quick(u8), /** 插件页里的按钮，见 Island::acts */ El(usize), /** 打开插件自己的面板 */ Panel(usize),
    /** 列表往前、往后翻一页 */ Leaf(bool), /** 只从中转站拿走，不动原文件 */ Unfile(usize), /** 勾选文件 */ Mark(usize), /** 撤销清空 */ Unclear,
    /** 换一种写法复制，或者打开 */ ClipDo(usize), ClipPin(usize), ClipDel(usize), /** 重试刚才没复制成功的 */ Again,
    /** 用新的倒计时换掉正在走的 */ Swap, /** 不动正在走的倒计时 */ Nah, /** 自定义时长加减 */ Mins(bool),
    /** 音量条 */ Vol, /** 换输出设备 */ Out(usize), /** 切到正在用摄像头（真）或麦克风的应用 */ Who(bool), MicMute,
    /** 固定为主活动，再点一次取消 */ Lead(A), /** 拖着文件时的落点：假是暂存，真是复制路径 */ Put(bool), /** 切到结束了的任务的窗口 */ Past(usize) }

/// 短暂提示
#[derive(Clone)]
pub enum Flash { Volume(f32, bool), Power(u8, bool), /** 图标 颜色 标题 小字 点击 */ Msg(u32, u32, String, String, Option<Act>) }

/// 一个活动，展开后也是一页
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum A { Timer, Watch, Job(usize), Music(usize), Plug(usize), Privacy, Shelf, Clips, /** 最近的通知 */ Notes, Tools, /** 输出设备和音量 */ Sound, /** 没有任务在进行时，看结束了的 */ Past, /** 正拖着文件经过 */ Drop }

#[derive(Clone, PartialEq, Debug)]
struct Job { win: isize, name: String, pct: f32, state: u32 }

/// 一条复制过的文字
pub struct Clip { pub text: String, at: Instant, pin: bool, kind: Kind }
impl Clip { pub fn new(text: String) -> Clip { Clip { kind: smart::kind(&text), text, at: Instant::now(), pin: false } } }

/// 与窗口无关的状态：换材质、换缩放重建窗口时不丢
#[derive(Default)]
pub struct Isle {
    provider: Option<String>,
    context: behavior::Context,
    /// 倒计时：(结束时刻, 总秒数, 暂停时剩余秒数)
    timer: Option<(Instant, f32, Option<f32>)>,
    /// 秒表：(已累计秒数, 本段起点)
    watch: Option<(f32, Option<Instant>)>,
    jobs: Vec<Job>,
    pub shelf: Vec<String>,
    /// 最近复制的文字，只在内存里，退出即消失
    pub clips: Vec<Clip>,
    /// 看到列表的第几页，换页签时回到开头
    leaf: usize,
    /// 勾选的文件；清空前的文件，用来撤销；已经不在原处的文件
    pick: Vec<String>,
    undo: Vec<String>,
    gone: Vec<String>,
    /// 没复制成功的文字
    again: Option<String>,
    /// 已经有倒计时，又想开一个这么久的（秒）：等主人决定
    ask: Option<u32>,
    /// 自定义倒计时的分钟数，0 是还没调过
    mins: u32,
    /// 最近结束的任务：(名字, 窗口, 时间, 是不是出错)
    past: Vec<(String, isize, i64, bool)>,
    /// 固定的主活动，见 act_key
    lead: Option<String>,
    /// 输出设备：(id, 名称, 是否默认)
    outs: Vec<(String, String, bool)>,
    /// 麦克风现在是不是系统静音
    hush: Option<bool>,
    /// 正在使用麦克风 / 摄像头的应用
    mic: Option<String>,
    cam: Option<String>,
    /// 主人选中的那一页；空则自动选最要紧的
    page: Option<A>,
    /// 固定展开，鼠标离开也不收起
    pub keep: bool,
    low: bool,
    caps: Option<bool>,
    out: String,
    beat: u8,
    /// Idle labels requested by the provider.
    rest: Vec<String>,
    /// 通知页：(折行时的宽度, 每条和折好的正文)。只在看着这一页时更新
    notes: (f32, Vec<(notify::Note, Vec<String>)>),
}
impl Isle {
    fn left(&self) -> Option<f32> { self.timer.map(|t| t.2.unwrap_or_else(|| t.0.saturating_duration_since(Instant::now()).as_secs_f32())) }
    fn passed(&self) -> Option<f32> { self.watch.map(|w| w.0 + w.1.map(|t| t.elapsed().as_secs_f32()).unwrap_or(0.0)) }
    fn running(&self) -> bool { self.timer.is_some_and(|t| t.2.is_none()) || self.watch.is_some_and(|w| w.1.is_some()) }
}

#[derive(PartialEq)]
enum PageKey { Activity(A), Message(Instant), Volume, Power }

pub struct Island {
    pub surf: Surface,
    /// 当前与目标尺寸；动画期间固定的画布
    cur: (f32, f32),
    to: (f32, f32),
    canvas: (f32, f32),
    pub open: bool,
    peek: bool,
    wait_exit: bool,
    passing: bool,
    pub mouse: Option<(f32, f32)>,
    pub hits: Vec<(R, Do)>,
    /// 插件页里能点的元素：(插件, 动作)，和 hits 一起更新
    pub acts: Vec<(String, Act)>,
    pub flash: Option<(Flash, Instant)>,
    /// 展开时的提示：显示在当前页下面，不切页。和 flash 不会同时有
    tip: Option<(Flash, Instant)>,
    /// 正显示的提示很要紧（倒计时到了），别的先等着
    key: bool,
    /// 排队的提示：(提示, 什么时候来的, 要不要紧)
    wait: Vec<(Flash, Instant, bool)>,
    /// 正拖着文件经过：(几个, 之前是不是展开的)；指着哪个落点；已经离开，稍后恢复
    over: Option<(usize, bool)>,
    aim: Option<bool>,
    leaving: bool,
    /// 正在拖音量条
    slide: bool,
    resources: chrome::Resources,
    tween: Option<motion::Tween>,
    last: Instant,
    /// 尺寸变化的速度（弹簧）与是否回弹
    vel: (f32, f32),
    springy: bool,
    motion: Motion,
    motion_layer: Option<surface::MotionLayer>,
    /// The plugin prepares the destination immediately. Keep the departing
    /// layout for painting only, never for input or after a provider change.
    requested: Option<(A, bool)>,
    // Preserve the last presented surface until the new page supplies its real size.
    pending_layout: Option<Instant>,
    resizing_page: bool,
    outgoing: Option<std::sync::Arc<plugin::Frame>>,
    line_motion: bool,
    /// 展开内容的尺寸：收起途中仍按它排版
    full: (f32, f32),
    /// 音乐条的位置（窗口内逻辑坐标）；live 时由单独的小图层绘制，岛本身不用跟着每帧重画
    pub eq: Option<R>,
    /// 正在拖动进度条：0..1
    pub drag: Option<f32>,
    pub live: bool,
    /// 音乐条的颜色：随岛是黑底还是融入顶栏而变
    pub beat_c: C,
    /// 按下鼠标的位置和按在什么上面：移开几像素就把文件拖出去
    grab: Option<(i32, i32, Do)>,
    /// 换页时的淡入
    go: motion::Fade<PageKey>,
}

impl Island {
    pub fn new(scale: f32) -> windows::core::Result<Island> {
        let surf = Surface::bare(SURF_CLASS, false, scale)?;
        crate::drop::watch(surf.hwnd, crate::drop::Accept::Files);
        unsafe {
            DragAcceptFiles(surf.hwnd, true);
            for m in [WM_DROPFILES, 0x49] { let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None); }
        }
        Ok(Island { surf, go: motion::Fade::new(), cur: (0.0, 0.0), to: (0.0, 0.0), canvas: (0.0, 0.0), open: false, peek: false, wait_exit: false, passing: false, mouse: None, hits: vec![], acts: vec![], flash: None, tip: None, key: false, wait: vec![], over: None, aim: None, leaving: false, slide: false, resources: Default::default(), tween: None, last: Instant::now(), vel: (0.0, 0.0), springy: true, motion: Motion::DEFAULT, line_motion: false, motion_layer: None, requested: None, pending_layout: None, resizing_page: false, outgoing: None, full: (0.0, 0.0), eq: None, drag: None, live: false, beat_c: rgba(0xFFFFFF, 1.0), grab: None })
    }
    pub fn moving(&self) -> bool { self.cur != self.to }
    /// 正显示着提示
    pub fn busy(&self) -> bool { self.flash.is_some() || self.tip.is_some() }
    /// 大小没变，但正在换页
    pub fn turning(&self) -> bool { self.pending_layout.is_some() || self.go.active() }
    /// 画布重建时释放设备相关的图像
    pub fn forget_resources(&mut self) { self.resources = Default::default(); self.motion_layer = None; }
    pub fn visible(&self) -> bool { self.to.0 > 0.0 }
    /// 正要变成的大小
    pub fn size(&self) -> (f32, f32) { self.to }
    fn hit(&self, m: (f32, f32)) -> Option<Do> {
        self.hits.iter().rfind(|h| h.0.has(m.0, m.1)).map(|h| h.1)
    }
    // 收起途中仍在画展开页签。只有停稳后，Page 才代表只响应点击的小圆点。
    fn dot(&self, hit: Option<Do>) -> bool {
        !self.open && !self.moving() && matches!(hit, Some(Do::Page(_)))
    }
    fn step(&mut self) {
        let elapsed = self.last.elapsed().as_secs_f32();
        self.last = Instant::now();
        if let Some(tween) = &mut self.tween {
            // A late frame should not skip the steepest part of the opening curve.
            let dt = elapsed.min(glide::first_dt().max(0.012) * 1.5);
            self.cur = tween.advance(self.to, dt * glide::speed());
            if !self.moving() { self.tween = None; }
            return;
        }
        let dt = elapsed.min(0.04);
        // 展开时轻轻回弹，收起时干脆利落
        let z = if self.springy && self.to.1 >= self.cur.1 { 0.76 } else { 1.0 };
        let sp = fx::SPEED.load(std::sync::atomic::Ordering::Relaxed) as f32 / 100.0;
        spring(&mut self.cur.0, &mut self.vel.0, self.to.0, dt * sp, z, self.motion.frequency as f32);
        spring(&mut self.cur.1, &mut self.vel.1, self.to.1, dt * sp, z, self.motion.frequency as f32);
    }
}

/// 后台查到的已经不在的文件
static GONE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 自检：动画每一帧的绘制毫秒数
#[cfg(feature = "shot")]
pub static FRAMES: std::sync::Mutex<Vec<f32>> = std::sync::Mutex::new(Vec::new());
/// 弹簧：z 小于 1 时略微冲过头再回来
fn spring(x: &mut f32, v: &mut f32, to: f32, dt: f32, z: f32, w: f32) {
    // 小步积分，掉帧时也不会发散
    let n = (dt / 0.004).ceil().max(1.0);
    for _ in 0..n as i32 { *v += (w * w * (to - *x) - 2.0 * z * w * *v) * dt / n; *x += *v * dt / n; }
    if (to - *x).abs() < 0.5 && v.abs() < 12.0 { (*x, *v) = (to, 0.0); }
    *x = x.max(0.0);
}

/// 跳动的音柱：从低音到高音，高度来自正在播放的声音
pub fn bars(g: &Gfx, r: R, v: &[f32; crate::beat::N], c: C) {
    let w = 2.6;
    let gap = (r.w - w * v.len() as f32) / (v.len() - 1) as f32;
    for (i, k) in v.iter().enumerate() {
        let h = (r.h * k).max(w);
        g.fill(R::new(r.x + i as f32 * (w + gap), r.y + (r.h - h) / 2.0, w, h), w / 2.0, c);
    }
}

/// 与 bars 相同的样子，直接写进像素；r 是物理像素，s 是缩放
pub fn bars_px(px: &mut [u8], (w, h): (i32, i32), r: R, s: f32, v: &[f32; crate::beat::N], c: C) {
    let bw = 2.6 * s;
    let gap = (r.w - bw * v.len() as f32) / (v.len() - 1) as f32;
    let (rad, mid) = (bw / 2.0, r.y + r.h / 2.0);
    for (i, k) in v.iter().enumerate() {
        let (x0, half) = (r.x + i as f32 * (bw + gap), (r.h * k).max(bw) / 2.0);
        for x in (x0.floor() as i32 - 1).max(0)..(x0 + bw).ceil().min(w as f32 - 1.0) as i32 + 1 {
            for y in ((mid - half).floor() as i32 - 1).max(0)..((mid + half).ceil() as i32 + 1).min(h) {
                // 到胶囊中轴的距离 → 边缘抗锯齿
                let dy = ((y as f32 + 0.5 - mid).abs() - (half - rad)).max(0.0);
                let a = (rad - (x as f32 + 0.5 - x0 - rad).hypot(dy) + 0.5).clamp(0.0, 1.0) * c.a;
                if a <= 0.0 || x >= w { continue; }
                let p = &mut px[((y * w + x) * 4) as usize..][..4];
                for (p, c) in p.iter_mut().zip([c.b, c.g, c.r, 1.0]) { *p = (*p).max((c * a * 255.0) as u8); }
            }
        }
    }
}

/// 并排显示几个活动时，两段之间的空隙
const SIDE_GAP: f32 = 11.0;
/// 并排时挑哪几段：v 是 (宽度, 是不是主活动)，重要的在前。主活动一定在，其余放得下就放，最多 most 段；返回选中的下标，顺序不变
fn beside(v: &[(f32, bool)], room: f32, most: usize) -> Vec<usize> {
    let mut left = room - v.iter().find(|x| x.1).map_or(0.0, |x| x.0);
    let mut n = 1;
    (0..v.len()).filter(|i| {
        if v[*i].1 { return true; }
        let w = v[*i].0 + SIDE_GAP;
        let ok = n < most && w <= left;
        if ok { (left, n) = (left - w, n + 1); }
        ok
    }).collect()
}
/// 关掉「平常也显示」后留在屏幕上沿的细线：(宽, 高)
const LINE_BOX: (f32, f32) = (120.0, 6.0);
/// Margin used when wrapping notification text before projecting it.
const NOTE_X: f32 = 40.0;
fn mix(a: C, b: C, t: f32) -> C { let f = |a: f32, b: f32| a + (b - a) * t; C { r: f(a.r, b.r), g: f(a.g, b.g), b: f(a.b, b.b), a: f(a.a, b.a) } }

fn hms(s: f32) -> String { let s = s.max(0.0) as u64; if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) } }
fn base_name(p: &str) -> String { p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(p).to_string() }

// 设备异常断开或应用崩溃时，ConsentStore 可能永久保留 Stop=0。
// 只在发现未结束记录时查进程，复用 PID 和创建时间，避免同名程序重启后认领旧记录。
struct Usage { name: String, pid: u32, born: u64 }
fn owner_start(record: &str, plain: bool, started: u64, identity: &str, born: impl FnOnce() -> u64) -> Option<u64> {
    let matches = if plain { identity.replace('\\', "#").eq_ignore_ascii_case(record) }
        else { identity.split('!').next().is_some_and(|family| family.eq_ignore_ascii_case(record)) };
    matches.then(born).filter(|&t| t > 0 && t <= started)
}

fn usage_owner(record: &str, plain: bool, started: u64) -> Option<(u32, u64)> {
    use windows::Win32::System::{ProcessStatus::EnumProcesses, SystemInformation::*};
    let now = unsafe { GetSystemTimeAsFileTime() };
    let now = (now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64;
    if started < now.saturating_sub(unsafe { GetTickCount64() } * 10_000 + 10_000_000) { return None; }
    let mut ids = vec![0u32; 1024];
    loop {
        let mut len = 0;
        let bytes = (ids.len() * 4) as u32;
        unsafe { EnumProcesses(ids.as_mut_ptr(), bytes, &mut len).ok()?; }
        if len < bytes { ids.truncate(len as usize / 4); break; }
        ids.resize(ids.len() * 2, 0);
    }
    ids.into_iter().find_map(|pid| {
        let id = if plain { tasks::exe_of(pid) } else { tasks::process_aumid(pid) }?;
        owner_start(record, plain, started, &id, || tasks::start_of(pid)).map(|born| (pid, born))
    })
}

type Privacy = (Option<String>, Option<String>);
static PRIVACY: std::sync::Mutex<Option<Privacy>> = std::sync::Mutex::new(None);
// 在同一后台线程保留注册表监听。前台只发起查询，避免枚举进程时影响动画。
fn poll_privacy(hwnd: isize) {
    use std::sync::{mpsc, OnceLock};
    static TX: OnceLock<mpsc::SyncSender<isize>> = OnceLock::new();
    let _ = TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<isize>(1);
        let _ = std::thread::Builder::new().name("privacy".into()).spawn(move || {
            // display_name 通过 Shell 属性存储读取程序说明。
            use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
            let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            while let Ok(ui) = rx.recv() {
                let n = (using("microphone"), using("webcam"));
                *PRIVACY.lock().unwrap() = Some(n);
                unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PRIVACY), LPARAM(0)); }
            }
            if com.is_ok() { unsafe { CoUninitialize(); } }
        });
        tx
    }).try_send(hwnd);
}

/// 正在使用某项隐私能力的应用（Windows 自己的使用记录：开始过、还没结束）。
/// 使用记录在注册表里：挂一个变化通知，没变过就沿用上次的结果，不必每次都把整棵子树读一遍
fn using(cap: &str) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Registry::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    struct Watch { cap: String, key: HKEY, ev: HANDLE, last: Option<Usage> }
    thread_local! { static WATCH: std::cell::RefCell<Vec<Watch>> = const { std::cell::RefCell::new(Vec::new()) }; }
    let arm = |k: HKEY, e: HANDLE| unsafe { RegNotifyChangeKeyValue(k, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, Some(e), true).is_ok() };
    WATCH.with(|w| {
        let mut w = w.borrow_mut();
        if let Some(i) = w.iter().position(|u| u.cap == cap) {
            if unsafe { WaitForSingleObject(w[i].ev, 0) } != WAIT_OBJECT_0 {
                let last = w[i].last.as_ref()?;
                if tasks::start_of(last.pid) == last.born { return Some(last.name.clone()); }
                // 没写停止时间就退出了。原监听仍有效，继续查其他应用。
                w[i].last = using_scan(cap);
                return w[i].last.as_ref().map(|u| u.name.clone());
            }
            // 先重新挂上再读，读的途中又变也不会漏
            if arm(w[i].key, w[i].ev) { w[i].last = using_scan(cap); return w[i].last.as_ref().map(|u| u.name.clone()); }
            let u = w.remove(i);
            unsafe { let _ = RegCloseKey(u.key); let _ = CloseHandle(u.ev); }
            return using_scan(cap).map(|u| u.name);
        }
        unsafe {
            let mut k = HKEY::default();
            let path = format!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\{cap}");
            if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(&path), None, KEY_READ | KEY_NOTIFY, &mut k).is_ok() {
                match CreateEventW(None, false, false, None) {
                    Ok(e) if arm(k, e) => { let last = using_scan(cap); let name = last.as_ref().map(|u| u.name.clone()); w.push(Watch { cap: cap.into(), key: k, ev: e, last }); return name; }
                    Ok(e) => { let _ = CloseHandle(e); let _ = RegCloseKey(k); }
                    Err(_) => { let _ = RegCloseKey(k); }
                }
            }
        }
        // 监听不了：照旧每次都读
        using_scan(cap).map(|u| u.name)
    })
}
fn using_scan(cap: &str) -> Option<Usage> {
    use windows::core::{HSTRING, PCWSTR, PWSTR};
    use windows::Win32::System::Registry::*;
    let root = format!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\{cap}");
    for (path, plain) in [(root.clone(), false), (format!("{root}\\NonPackaged"), true)] {
        unsafe {
            let mut k = HKEY::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, &HSTRING::from(&path), None, KEY_READ, &mut k).is_err() { continue; }
            let mut hit = None;
            for i in 0..400 {
                let (mut b, mut n) = ([0u16; 300], 300u32);
                if RegEnumKeyExW(k, i, Some(PWSTR(b.as_mut_ptr())), &mut n, None, None, None, None).is_err() { break; }
                let get = |v: PCWSTR| { let (mut x, mut c) = (0u64, 8u32); RegGetValueW(k, PCWSTR(b.as_ptr()), v, RRF_RT_REG_QWORD, None, Some(&mut x as *mut _ as _), Some(&mut c)).is_ok().then_some(x) };
                if let (Some(started), Some(0)) = (get(windows::core::w!("LastUsedTimeStart")), get(windows::core::w!("LastUsedTimeStop"))) {
                    let s = String::from_utf16_lossy(&b[..n as usize]);
                    let Some((pid, born)) = usage_owner(&s, plain, started) else { continue };
                    let name = if plain { tasks::display_name(&s.replace('#', "\\")).unwrap_or_else(|| s.rsplit('#').next().unwrap_or("").trim_end_matches(".exe").into()) } else { s.split('_').next().unwrap_or("").rsplit('.').next().unwrap_or("").into() };
                    hit = Some(Usage { name, pid, born });
                    break;
                }
            }
            let _ = RegCloseKey(k);
            if hit.is_some() { return hit; }
        }
    }
    None
}

/// 媒体会话或名单里的 app 是不是这个程序：打包应用报 AUMID，桌面应用多半报 exe 名
pub(crate) fn same_app(app: &str, exe: &str, aumid: &str) -> bool {
    !app.is_empty() && (app.eq_ignore_ascii_case(aumid) || {
        let id = media::player_id(app);
        !id.is_empty() && id == media::player_id(exe)
    })
}

/// QQ 音乐关闭主窗口后，后台进程仍会留下暂停的系统会话。最小化的窗口仍在 wins 里。
pub(crate) fn player_visible(app: &str, playing: bool, wins: &[tasks::Win]) -> bool {
    let qq = |name: &str| media::player_id(name) == "qqmusic";
    playing || !qq(app) || wins.iter().any(|w| qq(&w.exe) || qq(&w.aumid))
}
/// 不上岛的应用，存成「应用?显示名/应用?显示名」，这两个符号都不会出现在文件名里
pub fn hush_list(s: &str) -> Vec<(&str, &str)> { s.split('/').filter_map(|x| x.split_once('?')).filter(|x| !x.0.is_empty()).collect() }
/// 名单里没有就加上，有就去掉
pub fn hush_flip(s: &str, app: &str, name: &str) -> String {
    let clean = |s: &str| s.chars().filter(|c| !c.is_control() && !matches!(c, '/' | '?')).collect::<String>();
    let (app, name) = (clean(app), clean(name));
    let mut v = hush_list(s);
    let n = v.len();
    v.retain(|x| !x.0.eq_ignore_ascii_case(&app));
    if v.len() == n && !app.is_empty() { v.push((&app, &name)); }
    v.iter().map(|x| format!("{}?{}", x.0, x.1)).collect::<Vec<_>>().join("/")
}

impl App {
    /// 正在播放的内容能不能上岛：视频默认不上，主人还可以单独去掉某个应用
    pub fn isle_hears(&self) -> bool {
        let set = |k| self.cfg.val(plugin::ISLE_PREFS, k).unwrap_or("");
        media::get(|n| player_visible(&n.app, n.playing, &self.wins)
            && (!n.video || set(plugin::ISLE_VIDEO) == "1")
            && !hush_list(set(plugin::ISLE_NOPLAY)).iter().any(|x| x.0.eq_ignore_ascii_case(&n.app))).unwrap_or(true)
    }
    /// 岛上有正在播放的内容
    fn isle_plays(&self) -> bool { media::playing() && self.isle_hears() }
    /// 这个窗口的任务栏进度不上岛：主人去掉的，或者它是正在用的播放器，报的是播放进度。浏览器报的只会是下载
    fn job_hushed(&self, w: &tasks::Win, player: &str) -> bool {
        same_app(player, &w.exe, &w.aumid) && !crate::dock::is_browser(&w.exe)
            || hush_list(self.cfg.val(plugin::ISLE_PREFS, plugin::ISLE_NOJOB).unwrap_or("")).iter().any(|x| same_app(x.0, &w.exe, &w.aumid))
    }
    /// 只读取当前提供者的功能开关和外观。
    fn feat(&self, k: &str) -> bool { self.plugins.isle().and_then(|p| p.ext.island.as_ref()).is_some_and(|i| i.enabled(k)) }

    /// 当前的活动，重要的在前；末尾总有一个工具页
    fn acts(&self) -> Vec<A> {
        let s = &self.isle;
        let mut v = vec![];
        if s.timer.is_some() { v.push(A::Timer); }
        v.extend((0..s.jobs.len()).map(A::Job));
        if s.watch.is_some() { v.push(A::Watch); }
        // 音乐和插件按主人排的先后；暂停的音乐让位，不要紧的插件排最后
        let (mut paused, mut low) = (None, vec![]);
        for id in self.plugins.isle_line() {
            let music = id == plugin::ISLE_MUSIC;
            let Some(id) = (if music { self.plugins.isle().map(|p| p.id.as_str()) } else { Some(id) }) else { continue };
            let Some(i) = self.plugins.list.iter().position(|p| p.id == id) else { continue };
            let p = &self.plugins.list[i];
            if music {
                if !p.visible() || media::get(|_|()).is_none() || !self.isle_hears() { continue; }
                if media::playing() { v.push(A::Music(i)); } else { paused = Some(A::Music(i)); }
            } else {
                match p.on_isle() { Some(plugin::Level::Passive) => low.push(A::Plug(i)), Some(_) => v.push(A::Plug(i)), None => {} }
            }
        }
        v.extend(paused);
        if s.mic.is_some() || s.cam.is_some() { v.push(A::Privacy); }
        if !s.shelf.is_empty() { v.push(A::Shelf); }
        v.extend(low);
        // 主人固定的主活动放最前；它不在的时候照常排，回来了又到最前
        if let Some(k) = s.lead.as_ref().and_then(|l| v.iter().position(|a| self.act_key(*a).as_ref() == Some(l))) { let a = v.remove(k); v.insert(0, a); }
        v.push(A::Tools);
        v
    }
    /// 活动的固定标识：序号会变，不能用来记。不能固定的返回 None
    fn act_key(&self, a: A) -> Option<String> {
        Some(match a { A::Timer => ":timer".into(), A::Watch => ":watch".into(), A::Job(_) => ":job".into(), A::Music(_) => ":music".into(), A::Shelf => ":shelf".into(), A::Privacy => ":mic".into(), A::Plug(k) => self.plugins.list.get(k)?.id.clone(), _ => return None })
    }
    /// 清单里 opt_名称= 的值
    fn isle_option(&self, k: &str) -> &str {
        self.plugins.isle().and_then(|p| p.ext.island.as_ref()?.option(k)).unwrap_or("")
    }
    fn isle_opt(&self, k: &str) -> u32 { self.isle_option(k).parse().unwrap_or(0) }
    /// 可访问的活动和系统能力。页签的样式、排列和折叠由提供者决定。
    fn pages(&self) -> Vec<A> {
        let v = self.acts();
        let mut o = vec![A::Tools];
        o.extend(v.iter().copied().filter(|a| matches!(a, A::Music(_))));
        o.extend(v.iter().copied().filter(|a| !matches!(a, A::Music(_) | A::Tools | A::Shelf) && !matches!(a, A::Job(k) if *k > 0)));
        if self.isle.jobs.is_empty() && !self.isle.past.is_empty() { o.push(A::Past); }
        if self.audio.is_some() { o.push(A::Sound); }
        o.push(A::Shelf);
        if self.feat("hist") { o.push(A::Clips); }
        o.push(A::Notes);
        o
    }
    /// 只当小圆点的插件
    fn minor(&self, a: A) -> bool { matches!(a, A::Plug(k) if self.plugins.list.get(k).is_none_or(|p| p.on_isle() == Some(plugin::Level::Passive))) }
    /// 只有暂停的音乐、不要紧的插件，没有别的活动：收起时回到平常的样子，它们缩成小圆点
    fn resting(&self) -> bool { !self.isle_plays() && self.acts().iter().all(|a| matches!(a, A::Music(_) | A::Tools) || self.minor(*a)) }
    /// 没有活动，又关掉了「平常也显示」：收起时只留一条细线
    fn isle_quiet(&self) -> bool {
        self.island.as_ref().is_some_and(|i| i.flash.is_none() && !i.peek && i.over.is_none())
            && (self.avoid_window() || !self.feat("idle") && self.resting()
                && !self.acts().iter().any(|a| matches!(a, A::Plug(_))))
    }
    fn isle_line(&self) -> bool { self.isle_quiet() && !self.island.as_ref().is_some_and(|i| i.open) }
    /// 平常显示的内容。1 时钟 2 日期 3 天气 4 处理器 5 内存 6 电量
    fn isle_rest(&self) -> Vec<String> {
        // 不显示就不取，天气也不联网
        if !self.feat("idle") && !self.island.as_ref().is_some_and(|i| i.peek) { return vec![]; }
        let n = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let slots = [self.isle_opt("left"), self.isle_opt("right"), self.isle_opt("third"), self.isle_opt("fourth")];
        let v = &slots[..match self.isle_opt("slots") { 1 => 1, 3 => 3, 4 => 4, _ => 2 }];
        let load = if v.iter().any(|k| matches!(k, 4 | 5)) { plugin::load() } else { (0, 0) };
        v.iter().copied().filter_map(|k| Some(match k {
            1 => crate::config::fmt_time("HH:mm", &n),
            2 => crate::config::fmt_time(t!("date.weekday"), &n),
            3 => {
                let city = self.isle_option("city");
                match crate::weather::get(city) {
                    Some(w) => format!("{}° {}", w.temp, crate::weather::name(w.code)),
                    None if city.trim().is_empty() => t!("island.city").into(),
                    None => t!("island.weather.wait").into(),
                }
            }
            4 => format!("CPU {}%", load.0),
            5 => t!("island.memory", load.1),
            6 => format!("{}%", self.st.battery?.0),
            _ => return None,
        })).collect()
    }
    /// 能翻的页：展开时是全部页签，收起时只有正在进行的活动
    fn turn(&self) -> Vec<A> {
        if self.island.as_ref().is_some_and(|i| i.open) { return self.pages(); }
        let mut v = self.acts();
        if v.len() > 1 && !self.resting() { v.pop(); }
        v
    }
    /// (主活动, 旁边的小圆点)
    fn stage(&self) -> (A, Vec<A>) {
        if self.island.as_ref().is_some_and(|i| i.over.is_some()) { return (A::Drop, vec![]); }
        let (v, all) = (self.turn(), self.acts());
        if !self.island.as_ref().is_some_and(|i| i.open) && self.resting() {
            // 点了某个插件的小圆点：先看它
            let k = self.isle.page.filter(|a| matches!(a, A::Plug(_)) && all.contains(a))
                .or_else(|| if self.feat("idle") { None } else { all.iter().find(|a| matches!(a,A::Plug(_))).copied() })
                .unwrap_or(A::Tools);
            return (k, all.into_iter().filter(|a| *a != k && *a != A::Tools).take(2).collect());
        }
        let want = self.isle.page.or(all.first().copied()).map(|a| if matches!(a, A::Job(_)) && !v.contains(&a) { A::Job(0) } else { a });
        let k = want.filter(|a| v.contains(a)).unwrap_or(v[0]);
        (k, all.into_iter().filter(|a| *a != k && *a != A::Tools).take(2).collect())
    }
    fn isle_h(&self) -> f32 { if self.cfg.bar_on() && !self.cfg.low() { if self.notch() { self.cfg.bar_gap + self.cfg.bar_h } else { (self.cfg.bar_h - 2.0).max(26.0) } } else { 32.0 } }
    /// 贴住屏幕上沿的刘海；否则是悬浮的胶囊
    fn notch(&self) -> bool { self.isle_opt("shape") == 0 }
    /// 收起时的 (宽, 高)；没有内容返回 None
    fn island_compact(&self) -> Option<(f32, f32)> {
        let i = self.island.as_ref()?;
        let h = self.isle_h();
        match &i.flash {
            Some((Flash::Msg(_, _, t, s, _), _)) => return Some((64.0 + ((self.g.width(t, 12.5, true) / 8.0).ceil() * 8.0).max(self.g.width(s, 11.5, false)).clamp(90.0, 300.0), if s.is_empty() { h } else { h.max(46.0) })),
            Some(_) => return Some((232.0, h)),
            None => {}
        }
        if self.isle_line() { return Some(LINE_BOX); }
        let v = self.isle_side();
        if !v.is_empty() { return Some((v.iter().map(|x| x.1).sum::<f32>() + (v.len() - 1) as f32 * SIDE_GAP, h)); }
        Some((self.isle_item_w(self.stage().0), h))
    }
    /// 收起时并排显示的活动和各自的宽度；没开这个功能、只有一个活动时是空的
    fn isle_side(&self) -> Vec<(A, f32)> {
        if !self.cfg.isle_multi || self.island.as_ref().is_none_or(|i| i.open || i.flash.is_some()) || self.resting() { return vec![]; }
        let main = self.stage().0;
        let v: Vec<(A, f32)> = self.acts().into_iter().filter(|a| *a == main || *a != A::Tools && !self.minor(*a)).map(|a| (a, self.isle_item_w(a))).collect();
        if v.len() < 2 || !v.iter().any(|x| x.0 == main) { return vec![]; }
        let mut room = ((self.screen.right - self.screen.left) as f32 / self.scale * 0.5).clamp(360.0, 860.0);
        if let n @ 240..=860 = self.isle_opt("span") { room = room.min(n as f32); }
        let most = match self.isle_opt("parts") { n @ 1..=4 => n as usize, _ => 4 };
        let k = beside(&v.iter().map(|x| (x.1, x.0 == main)).collect::<Vec<_>>(), room, most);
        if k.len() < 2 { vec![] } else { k.into_iter().map(|i| v[i]).collect() }
    }
    /// 旁边的小圆点；已经并排显示的不再重复
    fn isle_dots(&self, side: &[(A, f32)]) -> Vec<A> {
        let (main, dots) = self.stage();
        if side.is_empty() { return dots; }
        self.acts().into_iter().filter(|a| *a != main && *a != A::Tools && !side.iter().any(|x| x.0 == *a)).take(2).collect()
    }
    /// 收起时一个活动占的宽度
    fn isle_item_w(&self, a: A) -> f32 {
        let h = self.isle_h();
        let bold = self.cfg.bar_bold;
        let tw = |s: &str, step: f32| (self.g.width(s, 12.5, bold) / step).ceil() * step;
        match a {
            A::Tools | A::Clips | A::Notes | A::Sound | A::Past | A::Drop => {
                let min = self.isle_opt("min_width").min(600) as f32;
                let width = if self.isle.rest.is_empty() { 80.0 } else {
                    self.isle.rest.iter().map(|s| tw(s, 6.0)).sum::<f32>() + (self.isle.rest.len() - 1) as f32 * 16.0 + 24.0
                };
                width.max(min)
            }
            A::Timer => h + tw(&hms(self.isle.left().unwrap_or(0.0)), 12.0) + 14.0,
            A::Watch => h + tw(&hms(self.isle.passed().unwrap_or(0.0)), 12.0) + 14.0,
            A::Job(k) => h + tw(&self.isle.jobs[k].name, 12.0).min(150.0) + 56.0,
            A::Shelf => h + tw(&t!("island.files", self.isle.shelf.len()), 8.0) + 14.0,
            A::Privacy => h + tw(self.isle.cam.as_ref().or(self.isle.mic.as_ref()).map(String::as_str).unwrap_or(""), 12.0).min(160.0) + 16.0,
            A::Music(k) | A::Plug(k) => {
                let p = &self.plugins.list[k];
                if !p.isle_draw().is_empty() {
                    p.isle_w()
                } else {
                    let b = p.isle_bar();
                    let lead = if p.cover || b.icon != 0 || b.value.is_some() { h } else { 14.0 };
                    // 宽度取整，歌词换行时不频繁抖动
                    lead + tw(&b.text, 24.0).clamp(24.0, 300.0) + if p.anim { 34.0 } else { 14.0 }
                }
            }
        }
    }
    /// 顶栏要让出的宽度
    pub fn island_gap(&self) -> f32 {
        if self.away() || self.cfg.low() || self.isle_quiet() || !self.island.as_ref().is_some_and(|i| i.visible()) { return 0.0; }
        let n = if self.island.as_ref().is_some_and(|i| i.flash.is_some()) { 0 } else { self.isle_dots(&self.isle_side()).len() };
        self.island_compact().map(|c| c.0 + if self.notch() { 28.0 } else { 16.0 } + n as f32 * 2.0 * (self.isle_h() + 6.0)).unwrap_or(0.0)
    }
    /// 展开后的宽度
    fn isle_w(&self) -> f32 {
        match self.isle_opt("width") {
            0 => [520.0, 600.0, 440.0][self.isle_opt("size").min(2) as usize],
            n => (n as f32).clamp(440.0,720.0).min(((self.screen.right-self.screen.left) as f32/self.scale-48.0).max(440.0))
        }
    }
    fn provider_header(&self)->f32 {
        if self.plugins.island_frame().is_some_and(|f| !f.header.is_empty()) {
            self.isle_opt("header").min(96) as f32
        } else {0.0}
    }
    /// 展开后的高度
    fn isle_open_h(&self, a: A) -> f32 {
        HEAD + match a {
            A::Plug(k) => {
                let (els, h) = self.isle_els(k);
                (if self.plugins.list[k].isle_bare() && !els.is_empty() { 14.0 } else { 62.0 }) + h
            }
            _ => 120.0, // Stable viewport offered to the provider, independent of its response.
        }
    }

    /// 插件页标题下面的内容：取插件面板里岛上放得下的几种元素。画布只在插件声明了 bare 时才要，否则会把原来显示的几行挤掉。返回 (元素和位置, 高度)
    fn isle_els(&self, k: usize) -> (Vec<(El, R)>, f32) {
        let Some(p) = self.plugins.list.get(k) else { return (vec![], 0.0) };
        let bare = p.isle_bare();
        let v: Vec<El> = p.els().iter().filter(|e| matches!(e.tag, Tag::Row | Tag::Bar | Tag::Button | Tag::Cell) || bare && e.tag == Tag::Canvas).take(24).cloned().collect();
        let cap = if bare { TALL_BARE.min((self.screen.bottom - self.screen.top) as f32 / self.scale - HEAD - 14.0 - 24.0) } else { TALL };
        let l = panel::lay(&v, -panel::PAD, self.isle_w() - 36.0 + 2.0 * panel::PAD, |_, _| 1);
        let v: Vec<(El, R)> = l.at.into_iter().filter(|(_, r)| r.y + r.h <= cap).map(|(i, r)| (v[i].clone(), r)).collect();
        let h = v.iter().map(|(_, r)| r.y + r.h).fold(0.0, f32::max);
        (v, if h > 0.0 { h + 4.0 } else { 0.0 })
    }
    /// 岛上正在用的图片，清理缓存时要留着
    pub fn isle_pics(&self) -> Vec<String> {
        let Some(i) = &self.island else { return vec![] };
        let open = i.open || i.moving();
        self.plugins.list.iter().filter(|p| p.on_isle().is_some()).flat_map(|p| {
            let page = p.els().iter().filter(move |e| open && p.isle_bare() && e.tag == Tag::Canvas).flat_map(|e| &e.draw);
            p.isle_draw().iter().chain(page).filter_map(|o| match o { crate::canvas::Op::Img(_, f) => panel::pic_file(&p.id, &p.dir, f), _ => None })
        }).map(|f| f.to_string_lossy().into_owned()).collect()
    }
    /// 图标异步到达时，收起的通知横幅也需要补画。
    pub fn isle_pic_due(&self) -> bool {
        let pic = |a: A| matches!(a, A::Plug(k) | A::Music(k) if self.plugins.list[k].isle_draw().iter().any(|o| matches!(o, crate::canvas::Op::Img(..))));
        self.island.as_ref().is_some_and(|i| i.open || i.visible() && (
            matches!(i.flash.as_ref().map(|x|&x.0), Some(Flash::Msg(_,_,_,_,Some(Act::NoteOpen(..)))))
            || pic(self.stage().0) || self.isle_side().iter().any(|x| pic(x.0))))
    }
    /// 正展开着看的插件：它面板里的变量要跟着更新
    pub fn isle_plug(&self) -> Option<String> {
        if !self.island.as_ref().is_some_and(|i| i.open && i.flash.is_none()) { return None; }
        match self.stage().0 { A::Plug(k) => self.plugins.list.get(k).map(|p| p.id.clone()), _ => None }
    }
    /// 展开或翻到了某个插件：内容太旧就重新运行，和打开它的面板一样
    fn isle_show(&mut self) {
        if self.island.as_ref().is_some_and(|i| i.open) {
            match self.stage().0 {
                A::Shelf => self.isle_probe(),
                A::Sound => self.isle.outs = self.audio.as_ref().map(|a| a.outputs()).unwrap_or_default(),
                A::Privacy => self.isle.hush = sys::mic_mute(None),
                _ => {}
            }
        }
        let Some(id) = self.isle_plug() else { return };
        self.plugins.show(&id);
        self.plug_tick();
        self.island_update();
    }
    /// 要紧的插件活动弹一下；勿扰、全屏、正展开着看时不打断
    pub fn isle_pops(&mut self) {
        for id in std::mem::take(&mut self.plugins.pops) {
            if self.cfg.dnd || self.full || self.island.as_ref().is_none_or(|i| i.open) { continue; }
            let Some(p) = self.plugins.list.iter().find(|p| p.id == id && p.on_isle().is_some()) else { continue };
            let b = p.isle_bar();
            let f = Flash::Msg(if b.icon != 0 { b.icon } else { 0xEA86 }, b.color.unwrap_or(0x0A84FF), p.isle_text().into(), Some(p.isle_sub()).filter(|s| *s != p.isle_text()).unwrap_or("").into(), Some(Act::PlugOpen(id)));
            self.island_flash(f);
        }
    }

    /// 原生窗口跟随可用的提供者；切换提供者时保留活动和交互状态。
    pub fn island_sync(&mut self) {
        if self.away() { return self.home(|a| a.island_sync()); }
        let selected = self.plugins.isle().map(|p| p.id.as_str());
        let want = selected.is_some();
        if self.isle.provider.as_deref() != selected {
            self.isle.provider = selected.map(str::to_owned);
            // Preserve publisher activities, timers and the user's file shelf. A new
            // provider never inherits a previous provider's input or clipboard history.
            self.isle.clips.clear();
            self.isle.notes = Default::default();
            self.isle.ask = None;
            self.isle.leaf = 0;
            if let Some(i) = &mut self.island {
                i.acts.clear();
                i.requested = None;
                i.pending_layout = None;
                i.resizing_page = false;
                i.go = motion::Fade::new();
                i.outgoing = None;
                i.motion_layer = None;
                i.hits.clear();
                i.slide = false;
                i.drag = None;
                i.grab = None;
                i.over = None;
                i.aim = None;
                i.resources = Default::default();
                i.tween = None;
                i.vel = (0.,0.);
                i.eq = None;
            }
        }
        if want != self.island.is_some() { self.island = if want { Island::new(self.scale).ok() } else { None }; }
        // 复制链接时提示：只在打开时监听剪贴板
        thread_local! { static CLIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
        let clip = want && (self.feat("clip") || self.feat("hist"));
        if !self.feat("hist") { self.isle.clips.clear(); }
        if CLIP.replace(clip) != clip { unsafe { use windows::Win32::System::DataExchange::*; let _ = if clip { AddClipboardFormatListener(self.ctl) } else { RemoveClipboardFormatListener(self.ctl) }; } }
        if !want { notify::forget_all(); self.isle.notes = Default::default(); }
        if !self.feat("mic") { (self.isle.mic, self.isle.cam) = (None, None); self.isle_mic_back(); }
        self.isle_progress();
        if let Some(i) = &mut self.island { i.peek = false; i.wait_exit = false; }
        self.isle.context = if want { self.island_context() } else { Default::default() };
        self.isle.rest = if want { self.isle_rest() } else { vec![] };
        self.island_update();
    }

    pub fn focus_activity(&mut self,id:&str)->bool {
        let Some(a)=self.acts().into_iter().find(|a|self.act_key(*a).as_deref()==Some(id)) else {return false};
        self.isle_do(Do::Page(a));
        true
    }
    /// 内容变化后重新计算目标尺寸并重绘
    pub fn island_update(&mut self) {
        if self.away() { return self.home(|a| a.island_update()); }
        if let Some(i) = &mut self.island {
            if i.open {
                i.peek = false;
            } else if i.requested.is_some_and(|(_, open)| open) {
                i.wait_exit = true;
            }
        }
        self.update_input();
        self.isle_notes_load();
        let c = self.island_compact();
        let was = self.island_gap();
        let calm = !self.fx_ok();
        let page = self.stage().0;
        let (bw, big, springy) = (self.isle_w(), self.isle_open_h(page), self.feat("bounce"));
        if let Some(i) = &mut self.island {
            if i.requested != Some((page, i.open)) {
                let was_open = i.requested.is_some_and(|(_, open)| open);
                i.resizing_page = was_open && i.open && i.cur.1 > LINE_BOX.1;
                // No stale hit targets while waiting. Never delay native drop feedback.
                i.pending_layout = (!calm && i.open && i.flash.is_none() && page != A::Drop
                    && (i.pending_layout.is_some() || self.plugins.island_frame().is_some())
                    && !matches!(page, A::Plug(_))).then(Instant::now);
                i.outgoing = if !calm && i.flash.is_none() && i.requested == Some((page, !i.open)) {
                    self.plugins.island_frame().cloned()
                } else { None };
                // Disable the departing view before the first paint of the new one.
                i.hits.clear();
                i.acts.clear();
                i.requested = Some((page, i.open));
            }
        }
        if let (Some(i),Some(compact)) = (self.island.as_ref().filter(|_| self.plugins.isle().is_some_and(|p|!p.js.is_empty())),c) {
            let focus = self.act_key(page).unwrap_or_else(|| ":tools".into());
            let surface = self.provider_surface(page, i.open);
            self.plugins.publish_island(&focus,i.open,if i.open {(bw,big)} else {compact},surface);
        }
        if let Some(i) = &mut self.island {
            if i.pending_layout.is_some() {
                if i.flash.is_none() && !calm && self.plugins.island_frame().is_none()
                    && i.pending_layout.is_some_and(|t| t.elapsed().as_millis() < 40) {
                    return;
                }
                i.pending_layout = None;
                i.last = Instant::now();
            }
        }
        let big = match page {
            A::Plug(_) => big,
            _ => self.plugins.island_frame().filter(|f| !f.body.is_empty() || !f.layers.is_empty())
                .and_then(|f| f.body_height).map_or(big, |height| HEAD + height),
        } + self.provider_header();
        let motion = Motion::read(self.isle_option("motion"));
        let incoming = self.plugins.island_frame().map(AsRef::as_ref);
        let Some(i) = &mut self.island else { return };
        // A refresh may change the height while the same page stays open.
        if i.open && i.outgoing.is_none() && !i.moving() && i.cur == i.full && i.full.1 > 0. {
            i.resizing_page = true;
        }
        let previous = i.to;
        let transition = incoming.or(i.outgoing.as_deref()).and_then(|f|f.transition);
        i.motion = motion;
        let big = big + if i.tip.is_some() { TIP } else { 0.0 };
        let going = i.moving();
        i.line_motion = i.to == LINE_BOX || going && i.line_motion;
        i.springy = springy;
        if i.open && i.flash.is_none() && c.is_some() { i.full = (bw, big); }
        i.to = match c { Some(_) if i.open && i.flash.is_none() => (bw, big), Some(c) => c, None => (0.0, 0.0) };
        i.line_motion |= i.to == LINE_BOX;

        if c.is_none() { i.open = false; }
        // 首次出现从中间一点展开
        if i.cur.0 == 0.0 && i.to.0 > 0.0 { i.cur = (i.to.1, i.to.1); }
        if calm {
            i.cur = i.to;
            i.vel = (0.,0.);
            i.tween = None;
        } else if previous != i.to {
            i.tween = transition.map(|spec| {
                let timing = if i.outgoing.is_none() { spec.resize }
                    else if i.open { spec.open } else { spec.close };
                i.vel = (0.,0.);
                if timing.ms == 0. { i.cur = i.to; }
                motion::Tween::new(i.cur, timing)
            }).filter(|_| i.cur != i.to);
            if i.tween.is_some() { i.last = Instant::now(); }
        }
        // 给回弹留一点余量
        let room = |a: f32, b: f32| a.max(b) + (a - b).abs() * 0.08 + 2.0;
        let needed = (room(i.cur.0, i.to.0), room(i.cur.1, i.to.1));
        // Script replies can arrive mid-spring. Reuse the backing surface unless
        // the new destination actually exceeds it.
        i.canvas = if going {
            (i.canvas.0.max(needed.0), i.canvas.1.max(needed.1))
        } else { needed };
        // 正在动的时候只是换了内容：计时接着走，否则这一段时间就凭空丢了，看着像顿了一下
        if !going { i.last = Instant::now(); }
        // 还在动的话这一帧马上由 island_tick 画，不必先画一遍
        if !i.moving() { self.island_draw(); }
        if self.island_gap() != was { self.draw_bar(); }
    }
    /// 现在调音量，岛会不会显示；条件和 island_flash 里的一致，只在主位上调用
    pub fn isle_volume(&self) -> bool { !self.full && self.feat("volume") && self.island.as_ref().is_some_and(|i| !i.open && !(i.key && i.busy())) }
    pub fn island_flash(&mut self, f: Flash) { self.isle_tell(f, false); }
    /// 收起时变成提示的样子；展开时在页面下面加一行，不切页、不收起。key：要紧，别的提示等它显示完
    fn isle_tell(&mut self, f: Flash, key: bool) {
        if self.away() { return self.home(|a| a.isle_tell(f, key)); }
        let on = match &f { Flash::Volume(..) => self.feat("volume"), Flash::Power(..) => self.feat("power"), _ => true };
        let secs = match &f { Flash::Msg(_, _, _, s, go) => if go.is_some() || !s.is_empty() { self.cfg.toast_secs } else { 2.6 }, _ => 1.6 };
        let Some(i) = &mut self.island else { return };
        // 正展开着用时，调音量不提示，只更新音量条
        if i.open && matches!(f, Flash::Volume(..)) { return if !i.slide { self.island_draw() }; }
        if self.full || !on { return; }
        // 正拖着进度、音量、文件时不能改布局；要紧的没显示完，别的也等着。音量、电量过后再看没有意义，不排队
        if i.drag.is_some() || i.slide || i.over.is_some() || i.key && !key && i.busy() {
            if let Flash::Msg(_, _, t, ..) = &f {
                i.wait.retain(|w| !matches!(&w.0, Flash::Msg(_, _, x, ..) if x == t));
                i.wait.push((f, Instant::now(), key));
                if i.wait.len() > 3 { let k = i.wait.iter().position(|w| !w.2).unwrap_or(0); i.wait.remove(k); }
            }
            return;
        }
        i.key = key;
        if i.open { i.tip = Some((f, Instant::now())); } else { i.flash = Some((f, Instant::now())); }
        self.timer(T_FLASH, (secs * 1000.0) as u32);
        self.island_update();
        self.draw_bar();
    }
    /// 提示显示够了
    pub fn isle_flash_end(&mut self) {
        if let Some(i) = &mut self.island { (i.flash, i.tip, i.key) = (None, None, false); }
        self.isle_next();
        // 岛上还排着通知就接着显示
        self.next_toast();
        self.island_update();
        self.draw_bar();
        self.anim();
    }
    /// 接着显示排队的提示，太久的不要了
    fn isle_next(&mut self) {
        let full = self.full;
        let Some(i) = &mut self.island else { return };
        i.wait.retain(|w| !full && (w.2 || w.1.elapsed().as_secs() < STALE));
        if i.busy() || i.wait.is_empty() { return; }
        let (f, _, key) = i.wait.remove(i.wait.iter().position(|w| w.2).unwrap_or(0));
        self.isle_tell(f, key);
    }
    /// 复制文字，按真实结果提示
    fn isle_copy(&mut self, t: String, done: &str) {
        if tasks::copy_text(&t) { return self.say(0xE8C8, GREEN, done, ""); }
        self.isle.again = Some(t);
        self.isle_failed(Do::Again);
    }
    fn isle_failed(&mut self, again: Do) { self.island_flash(Flash::Msg(0xE783, RED, t!("island.copy.fail").into(), t!("island.copy.retry").into(), Some(Act::Isle(again)))); }
    pub fn say(&mut self, ic: u32, c: u32, t: &str, s: &str) { self.island_flash(Flash::Msg(ic, c, t.into(), s.into(), None)); }
    pub fn island_tick(&mut self) {
        #[cfg(feature = "shot")]
        let t = Instant::now();
        if let Some(at) = self.island.as_ref().and_then(|i| i.pending_layout) {
            if at.elapsed().as_millis() < 40 && self.plugins.island_frame().is_none() { return; }
            self.island_update();
            return;
        }
        if let Some(i) = &mut self.island {
            // Keep the last composited frame until both endpoints arrive. Never block the UI
            // thread or let an unresponsive provider hold up the native window.
            if !i.open && i.outgoing.is_some() && self.plugins.island_frame().is_none()
                && i.last.elapsed().as_millis() < 40 { return; }
            i.step();
        }
        self.island_draw();
        #[cfg(feature = "shot")]
        FRAMES.lock().unwrap().push(t.elapsed().as_secs_f32() * 1000.0);
    }

    // ---------- 事件来源 ----------

    /// 倒计时、秒表每半秒走一次；都停了就不再计时
    pub fn isle_beat(&mut self) {
        if self.isle.timer.is_some_and(|t| t.2.is_none()) && self.isle.left().is_some_and(|l| l <= 0.0) {
            let total = self.isle.timer.take().map(|t| t.1).unwrap_or(0.0);
            unsafe { let _ = windows::Win32::System::Diagnostics::Debug::MessageBeep(MB_ICONEXCLAMATION); }
            self.isle.ask = None;
            self.isle_tell(Flash::Msg(0xE916, ORANGE, t!("island.timer.end").into(), t!("island.timer.done", (total / 60.0).round().max(1.0)), None), true);
        }
        if self.isle.running() { self.timer(T_BEAT, 500); } else { self.untimer(T_BEAT); }
        if self.island.as_ref().is_some_and(|i| i.flash.is_none()) { self.island_update(); }
    }
    /// 每秒一次的轻量检查
    pub fn isle_second(&mut self) {
        if self.island.is_none() || self.full { return; }
        let context = self.island_context();
        if context != self.isle.context {
            self.isle.context = context;
            self.island_update();
            self.draw_bar();
            self.anim();
        }
        if self.island.as_ref().is_some_and(|i| i.open) && matches!(self.stage().0,A::Music(_) | A::Tools)
            || media::playing() && self.island.as_ref().is_some_and(|i| !i.open && i.flash.is_none()) && self.isle_hears() {
            self.island_update();
        }
        if self.feat("lock") {
            let on = unsafe { GetKeyState(VK_CAPITAL.0 as i32) } & 1 != 0;
            if self.isle.caps.replace(on).is_some_and(|o| o != on) { self.say(0xE84B, if on { GREEN } else { 0xFFFFFF }, if on { t!("island.caps.on") } else { t!("island.caps.off") }, ""); }
        }
        self.isle.beat = (self.isle.beat + 1) % 3;
        // 整分钟时立刻更新时间，其余三秒一次
        if self.isle.beat == 0 || unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wSecond == 0 {
            let r = self.isle_rest();
            if r != self.isle.rest { self.isle.rest = r; if self.stage().0 == A::Tools { self.island_update(); } }
        }
        if self.isle.beat == 0 {
            if self.feat("mic") {
                poll_privacy(self.ctl.0 as isize);
            }
            self.isle_battery();
            // 复制过的文字不久留
            let n = self.isle.clips.len();
            self.isle.clips.retain(|c| c.pin || c.at.elapsed().as_secs() < CLIP_LIFE);
            if self.isle.clips.len() != n { self.island_update(); }
        }
    }
    pub fn privacy_ready(&mut self) {
        let Some(n) = PRIVACY.lock().unwrap().take() else { return };
        if !self.feat("mic") || n == (self.isle.mic.clone(), self.isle.cam.clone()) { return; }
        (self.isle.mic, self.isle.cam) = n;
        if self.isle.mic.is_none() { self.isle_mic_back(); }
        self.isle.hush = self.isle.mic.as_ref().and_then(|_| sys::mic_mute(None));
        self.island_update();
        self.draw_bar();
    }
    /// 在岛上关的麦克风，用完了还原，免得下次开会没声音
    pub fn isle_mic_back(&mut self) {
        if sys::mic_restore() { self.say(0xE720, GREEN, t!("island.mic.back"), ""); }
    }
    pub fn isle_battery(&mut self) {
        let Some((p, ac)) = self.st.battery else { return };
        if ac || p > 25 { self.isle.low = false; }
        else if p <= 20 && !self.isle.low && self.feat("low") { self.isle.low = true; self.say(0xE850, RED, t!("island.battery.low"), &t!("island.battery.left", p)); }
    }
    pub fn isle_net(&mut self, n: sys::Net) {
        if !self.feat("net") { return; }
        match n { sys::Net::Off => self.say(0xEB55, RED, t!("island.net.off"), ""), sys::Net::Wifi => self.say(0xE701, GREEN, t!("island.net.wifi"), ""), sys::Net::Wired => self.say(0xE839, GREEN, t!("island.net.wired"), "") }
    }
    /// 换了输出设备：插上耳机、连上蓝牙音箱等
    pub fn isle_output(&mut self) {
        self.isle.outs = self.audio.as_ref().map(|a| a.outputs()).unwrap_or_default();
        let n = self.isle.outs.iter().find(|o| o.2).map(|o| o.1.clone()).unwrap_or_default();
        let old = std::mem::replace(&mut self.isle.out, n.clone());
        if !old.is_empty() && !n.is_empty() && old != n && self.feat("device") { self.say(0xE7F6, 0x64D2FF, &n, t!("island.output")); }
        if self.island.as_ref().is_some_and(|i| i.open) && self.stage().0 == A::Sound { self.island_update(); }
    }
    pub fn isle_dnd(&mut self) { if self.feat("dnd") { let on = self.cfg.dnd; self.say(0xE7ED, 0xBF5AF2, if on { t!("island.dnd.on") } else { t!("island.dnd.off") }, ""); } }
    /// 复制了网址：点一下打开
    pub fn isle_clip(&mut self) {
        // 密码管理器等声明「不要记录」的内容，历史和链接提示都不碰
        let Some(t) = tasks::clip_note() else { return };
        if self.feat("hist") {
            let v = &mut self.isle.clips;
            let mut c = Clip::new(t.clone());
            if let Some(k) = v.iter().position(|c| c.text == t) { c.pin = v.remove(k).pin; }
            let k = if c.pin { 0 } else { v.iter().take_while(|c| c.pin).count() };
            v.insert(k, c);
            v.truncate(CLIP_MAX);
            if self.island.as_ref().is_some_and(|i| i.open) { self.island_update(); }
        }
        if !self.feat("clip") { return; }
        let t = t.lines().next().unwrap_or("").trim().to_string();
        if !smart::is_link(&t) { return; }
        let host = t.split('/').nth(2).unwrap_or("").to_string();
        self.island_flash(Flash::Msg(0xE71B, 0x0A84FF, t!("island.link").into(), host, Some(Act::Launch(t, String::new()))));
    }
    /// 应用在任务栏上报告的进度（下载、复制、安装、转码……）
    pub fn isle_progress(&mut self) {
        let mut v = vec![];
        let player = media::get(|n| n.app.clone()).unwrap_or_default();
        if self.island.is_some() && self.feat("jobs") {
            let t = tray::TASKS.lock().unwrap();
            for w in &self.wins { if let Some(k) = t.get(&w.hwnd).filter(|k| k.state != 0 && !self.job_hushed(w, &player)) { v.push(Job { win: w.hwnd, name: self.name_of(w), pct: if k.state == 1 { -1.0 } else { (k.progress as f32 / 65534.0).clamp(0.0, 1.0) }, state: k.state }); } }
        }
        if v == self.isle.jobs { return; }
        let old = std::mem::replace(&mut self.isle.jobs, v);
        // 系统只告诉我们进度没有了，分不清是完成还是取消，所以只说「已结束」。窗口都关了、刚被去掉的不提
        let on = self.feat("jobs");
        let gone: Vec<Job> = old.into_iter().filter(|o| on && (o.pct > 0.9 || o.state == 4) && !self.isle.jobs.iter().any(|n| n.win == o.win)
            && self.wins.iter().any(|w| w.hwnd == o.win && !self.job_hushed(w, &player)) && unsafe { IsWindow(Some(tasks::hw(o.win))) }.as_bool()).collect();
        for j in &gone { self.isle.past.insert(0, (j.name.clone(), j.win, notify::now_filetime(), j.state == 4)); }
        self.isle.past.truncate(CLIP_MAX);
        let ok: Vec<&Job> = gone.iter().filter(|j| j.state != 4).collect();
        if let Some(j) = ok.first() {
            let names = ok.iter().map(|j| j.name.as_str()).collect::<Vec<_>>().join(" · ");
            self.island_flash(Flash::Msg(0xE73E, GREEN, names, t!("island.job.done").into(), Some(Act::Activate(j.win))));
        }
        self.island_update();
        self.draw_bar();
    }
    pub fn isle_drop(&mut self, files: Vec<String>) {
        let (mut path, mut was) = (false, None);
        if let Some(i) = &mut self.island { path = i.aim.take() == Some(true); was = i.over.take().map(|o| o.1); (i.leaving, i.mouse) = (false, None); }
        if path {
            // 回到拖进来之前的样子
            if let (Some(i), Some(w)) = (&mut self.island, was) { i.open = w; }
            self.isle_copy(files.join("\r\n"), &t!("island.paths.copied", files.len()));
            self.timer(T_ISLE, 450);
            self.island_update();
            self.anim();
            return self.isle_next();
        }
        let (_, dup, over) = smart::stash(&mut self.isle.shelf, files, SHELF_MAX);
        self.isle.undo.clear();
        (self.isle.page, self.isle.leaf) = (Some(A::Shelf), 0);
        // 放下后展开给主人看一眼，鼠标不在上面会自己收起
        if let Some(i) = &mut self.island { (i.open, i.flash) = (true, None); }
        self.isle_probe();
        if over > 0 { self.say(0xE783, ORANGE, &t!("island.shelf.over", over), &t!("island.shelf.max", SHELF_MAX)); }
        else if dup > 0 { self.say(0xE8B7, 0x64D2FF, &t!("island.shelf.dup", dup), ""); }
        self.timer(T_ISLE, if over + dup > 0 { 4000 } else { 2200 });
        self.island_update();
        self.draw_bar();
        self.isle_next();
    }
    /// 拖着文件经过：展开成两个落点；只高亮，松手才执行
    pub fn isle_over(&mut self, x: i32, y: i32) {
        let n = crate::drop::FILES.load(std::sync::atomic::Ordering::Relaxed);
        let Some(i) = self.island.as_mut().filter(|_| n > 0) else { return };
        let first = i.over.is_none();
        if first {
            // 要紧的提示先收着，过后接着显示
            let old = i.flash.take().or(i.tip.take());
            if let Some((f, t)) = old.filter(|_| std::mem::take(&mut i.key)) { i.wait.push((f, t, true)); }
            i.tip = None;
            i.over = Some((n, i.open));
            i.open = true;
        }
        let m = i.surf.to_logical(x, y);
        let aim = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).and_then(|h| match h.1 { Do::Put(p) => Some(p), _ => None });
        let was = std::mem::replace(&mut i.aim, aim);
        (i.mouse, i.leaving) = (Some(m), false);
        if first { self.untimer(T_ISLE); self.untimer(T_FLASH); self.island_update(); self.anim(); } else if was != aim { self.island_draw(); }
    }
    /// 拖着离开了，或者松手了。尺寸变化时会误报离开，等一下再恢复；松手的话文件马上就到，见 isle_drop
    pub fn isle_over_out(&mut self) {
        match &mut self.island { Some(i) if i.over.is_some() => i.leaving = true, _ => return self.island_leave() }
        self.timer(T_ISLE, 160);
    }
    /// 看看中转站里的文件还在不在。网络盘可能很慢，放到后台
    fn isle_probe(&mut self) {
        let (v, ui) = (self.isle.shelf.clone(), self.ctl.0 as isize);
        if v.is_empty() { return self.isle.gone.clear(); }
        std::thread::spawn(move || {
            *GONE.lock().unwrap() = v.into_iter().filter(|f| matches!(std::path::Path::new(f).try_exists(), Ok(false))).collect();
            unsafe { let _ = PostMessageW(Some(tasks::hw(ui)), WM_NOTE, WPARAM(NOTE_SHELF), LPARAM(0)); }
        });
    }
    pub fn isle_gone(&mut self) {
        let v = GONE.lock().unwrap().clone();
        if v != self.isle.gone { self.isle.gone = v; self.island_update(); }
    }
    /// 要复制、拖走哪些文件：有勾选的只要勾选的，已经不在的不算
    fn isle_picked(&self) -> Vec<String> {
        let s = &self.isle;
        s.shelf.iter().filter(|f| (s.pick.is_empty() || s.pick.contains(f)) && !s.gone.contains(f)).cloned().collect()
    }
    /// 正展开着看通知页
    fn isle_reads(&self) -> bool { self.island.as_ref().is_some_and(|i| i.open && i.flash.is_none()) && self.stage().0 == A::Notes }
    fn isle_notes_load(&mut self) {
        if !self.isle_reads() { return; }
        let v = notify::recent(|n| self.cfg.mutes.iter().any(|m| m == crate::center::group_key(n)));
        let w = self.isle_w() - 36.0 - NOTE_X;
        if self.isle.notes.0 == w && self.isle.notes.1.iter().map(|n| &n.0).eq(&v) { return; }
        let v = v.into_iter().map(|n| { let b = crate::center::wrap(&n.body, 2, w, |s| self.g.width(s, 12.0, false)); (n, b) }).collect();
        self.isle.notes = (w, v);
    }
    /// 来了新通知，或者有的被清掉了
    pub fn isle_notes_changed(&mut self) {
        if self.away() { return self.home(|a| a.isle_notes_changed()); }
        if self.isle_reads() { self.island_update(); }
    }
    pub fn feat_note(&self) -> bool { self.feat("note") }
    /// 通知并入灵动岛；返回是否已处理
    pub fn isle_note(&mut self, n: &notify::Note) -> bool {
        if self.island.is_none() || !self.feat("note") { return false; }
        let body = n.body.lines().next().unwrap_or("").to_string();
        self.island_flash(Flash::Msg(self.note_icon(n), 0x0A84FF, t!("island.note", n.app, n.title), if body.is_empty() { t!("island.note.open").into() } else { body }, Some(n.act())));
        true
    }

    pub fn isle_do(&mut self, d: Do) {
        let s = &mut self.isle;
        let sec = std::time::Duration::from_secs_f32;
        match d {
            Do::Media(k) => {
                if let Some(pid) = media::get(media::Now::local_pid).flatten() {
                    self.bg(move || { crate::ncm::command(pid, k); });
                    return;
                }
                return self.run(Act::Media(k));
            }
            // 已经有一个在走（暂停的也算）：先问，不直接换掉
            Do::Timer(n) if s.left().is_some_and(|l| l > 0.0) => {
                (s.ask, s.page) = (Some(n), Some(A::Timer));
                if let Some(i) = &mut self.island { (i.open, i.flash) = (true, None); }
                self.timer(T_ISLE, 5000);
                self.island_update();
                return self.anim();
            }
            Do::Timer(n) => { s.timer = Some((Instant::now() + sec(n as f32), n as f32, None)); s.page = Some(A::Timer); }
            Do::Swap => if let Some(n) = s.ask.take() { s.timer = Some((Instant::now() + sec(n as f32), n as f32, None)); },
            Do::Nah => s.ask = None,
            Do::Mins(up) => s.mins = smart::minutes(if s.mins == 0 { 15 } else { s.mins }, up),
            Do::Add(n) => if let (Some(t), _) = (&mut s.timer, s.ask.take()) { t.1 += n as f32; match &mut t.2 { Some(l) => *l += n as f32, None => t.0 += sec(n as f32) } },
            Do::Pause => { let l = s.left(); if let Some(t) = &mut s.timer { t.2 = match t.2 { Some(l) => { t.0 = Instant::now() + sec(l); None } None => l }; } }
            Do::Stop => (s.timer, s.ask) = (None, None),
            Do::Watch => { let p = s.passed(); s.watch = Some(match s.watch { None => (0.0, Some(Instant::now())), Some((_, Some(_))) => (p.unwrap_or(0.0), None), Some((a, None)) => (a, Some(Instant::now())) }); }
            Do::WatchStop => s.watch = None,
            Do::Browse => return self.browse_island(),
            Do::Page(a) | Do::Side(a) => { (s.page, s.leaf) = (Some(a), 0); self.isle_show(); }
            Do::Leaf(next) => {
                let (n, per) = match self.stage().0 { A::Shelf => (self.isle.shelf.len(), SHELF_PAGE), A::Clips => (self.isle.clips.len(), CLIP_PAGE), _ => (self.isle.jobs.len() + self.isle.past.len(), JOB_PAGE) };
                let (_, at, all) = smart::leaf(n, per, self.isle.leaf);
                self.isle.leaf = if next { (at + 1).min(all - 1) } else { at.saturating_sub(1) };
            }
            Do::Lead(a) => {
                let k = self.act_key(a);
                self.isle.lead = if self.isle.lead == k { None } else { k };
                self.isle.page = None;
            }
            Do::Past(k) => { if let Some(h) = s.past.get(k).map(|p| p.1) { if unsafe { IsWindow(Some(tasks::hw(h))) }.as_bool() { self.win_show(h); } } return; }
            Do::Put(_) | Do::Vol => return,
            Do::Out(k) => {
                let Some(id) = s.outs.get(k).map(|o| o.0.clone()) else { return };
                // 可能刚被拔掉：按现在的设备核对
                s.outs = self.audio.as_ref().map(|a| a.outputs()).unwrap_or_default();
                let ok = s.outs.iter().any(|o| o.0 == id) && sys::set_output(&id);
                if !ok { self.say(0xE783, RED, t!("island.output.fail"), ""); }
                return self.island_update();
            }
            Do::Who(cam) => {
                let Some(n) = (if cam { s.cam.clone() } else { s.mic.clone() }) else { return };
                let h = self.wins.iter().find(|w| self.name_of(w) == n || tasks::display_name(&w.exe).is_some_and(|x| x == n) || w.aumid.split('_').next().is_some_and(|x| x.rsplit('.').next() == Some(&n))).map(|w| w.hwnd);
                if let Some(h) = h { self.win_show(h); }
                return;
            }
            Do::MicMute => {
                let to = !s.hush.unwrap_or(false);
                s.hush = sys::mic_mute(Some(to));
                sys::MIC_OURS.store(s.hush == Some(true), std::sync::atomic::Ordering::Relaxed);
            }
            Do::El(n) => {
                match self.island.as_ref().and_then(|i| i.acts.get(n).cloned()) {
                    // 面板里的动作：带着它重新运行脚本，岛不收起
                    Some((id, Act::Ui(x))) => { self.plugins.act(self.ctl, &id, &x, ""); self.island_draw(); }
                    // 画布要知道点在哪里，见 isle_at
                    Some((_, Act::UiAt(..))) => {}
                    // 点了一条通知：岛先收起，不挡着要打开的窗口
                    Some((id, a)) if id.is_empty() => {
                        if let Some(i) = &mut self.island { (i.open, i.mouse) = (false, None); }
                        self.isle.page = None;
                        self.island_update();
                        self.anim();
                        self.run(a);
                    }
                    Some((_, a)) => self.run(a),
                    None => {}
                }
                return;
            }
            Do::Panel(k) => {
                let Some(id) = self.plugins.list.get(k).map(|p| p.id.clone()) else { return };
                if let Some(i) = &mut self.island { (i.open, i.mouse) = (false, None); }
                self.island_update();
                self.anim();
                return self.run(Act::PlugOpen(id));
            }
            Do::Keep => s.keep ^= true,
            Do::UpdateProvider => {
                if let Some(id) = self.plugins.isle().filter(|p| p.needs_island_update()).map(|p| p.id.clone()) {
                    self.open_plugin_settings(&id);
                    self.store_list(true, 0);
                }
                return;
            }
            Do::Prefs => {
                // 正看着某个插件时打开它的设置，否则是岛的设置
                let own = self.isle_plug().filter(|id| self.plugins.list.iter().any(|p| p.id == *id && p.has_prefs()));
                let id = own.or(self.plugins.isle().map(|p| p.id.clone()));
                if let Some(id) = id { self.run(Act::PlugPage(id)); }
                return;
            }
            Do::Player => return self.isle_player(),
            Do::Seek => return,
            Do::Mute => return self.run(Act::Mute),
            Do::Quick(k) => {
                self.run(match k { 0 => Act::Toggle("dnd"), 1 => Act::Mute, 2 => Act::Dark, 3 => Act::Launch(":shot".into(), String::new()), 4 => Act::Lock, _ => Act::Monitor });
                return self.island_draw();
            }
            Do::Focus(h) => { self.win_show(h); return; }
            Do::File(i) => { if let Some(f) = s.shelf.get(i) { tasks::launch("explorer.exe", &format!("/select,\"{f}\"")); } return; }
            Do::CopyFiles => {
                let v = self.isle_picked();
                if v.is_empty() { return; }
                if tasks::copy_files(&v) { return self.say(0xE8C8, GREEN, &t!("island.files.copied", v.len()), ""); }
                return self.isle_failed(Do::CopyFiles);
            }
            Do::ClearFiles => { (s.undo, s.leaf) = (std::mem::take(&mut s.shelf), 0); s.pick.clear(); self.icons.drop_shelf(&[]); }
            Do::Unclear => s.shelf = std::mem::take(&mut s.undo),
            Do::Unfile(k) => if k < s.shelf.len() { let f = s.shelf.remove(k); s.pick.retain(|x| *x != f); self.icons.drop_shelf(&s.shelf); },
            Do::Mark(k) => if let Some(f) = s.shelf.get(k) { if s.pick.contains(f) { s.pick.retain(|x| x != f); } else { s.pick.push(f.clone()); } },
            Do::Clip(k) => { let Some(t) = s.clips.get(k).map(|c| c.text.clone()) else { return }; return self.isle_copy(t, t!("island.copied")); }
            Do::ClipDo(k) => {
                let Some((t, kind)) = s.clips.get(k).map(|c| (c.text.trim().to_string(), c.kind)) else { return };
                match kind {
                    Kind::Link => tasks::launch(&t, ""),
                    // 只在文件夹里指出来，不直接运行
                    Kind::Path => if let Some(p) = smart::path(&t) { tasks::launch("explorer.exe", &format!("/select,\"{p}\"")); },
                    _ => if let Some(x) = smart::turn(&t) { let one: String = x.lines().next().unwrap_or("").chars().take(24).collect(); return self.isle_copy(x, &t!("island.copied.as", one)); },
                }
                return;
            }
            Do::ClipPin(k) => if k < s.clips.len() {
                let pins = s.clips.iter().filter(|c| c.pin).count();
                if !s.clips[k].pin && pins >= PIN_MAX { return self.say(0xE840, ORANGE, &t!("island.pin.max", PIN_MAX), ""); }
                let mut c = s.clips.remove(k);
                c.pin ^= true;
                let at = if c.pin { 0 } else { pins - 1 };
                s.clips.insert(at, c);
            },
            Do::ClipDel(k) => if k < s.clips.len() { s.clips.remove(k); },
            Do::Again => { if let Some(t) = s.again.take() { self.isle_copy(t, t!("island.copied")); } return; }
            Do::ClearClips => s.clips.clear(),
            Do::Go => {
                let keep = s.keep;
                let a = self.island.as_mut().and_then(|i| { i.key = false; i.flash.take().or(i.tip.take()) }).and_then(|f| match f.0 { Flash::Msg(_, _, _, _, a) => a, _ => None });
                // 点了展开时的提示：要打开别的窗口就先收起，不挡着
                if let Some(i) = self.island.as_mut().filter(|_| !keep && a.as_ref().is_some_and(|a| !matches!(a, Act::Isle(_)))) { if i.open { (i.open, i.mouse) = (false, None); } }
                self.island_update();
                self.anim();
                if let Some(a) = a { self.run(a); }
                return self.isle_next();
            }
        }
        if d == Do::Watch { self.isle.page = Some(A::Watch); }
        self.isle_beat();
        self.draw_bar();
    }

    /// 切到正在播放的应用；它收在托盘里时重新打开
    fn isle_player(&mut self) {
        let Some(app) = media::get(|n| n.app.to_lowercase()).filter(|a| !a.is_empty()) else { return };
        if let Some(h) = self.wins.iter().find(|w| same_app(&app, &w.exe, &w.aumid)).map(|w| w.hwnd) { return self.win_show(h); }
        if app.contains('!') { return tasks::launch(&format!("shell:AppsFolder\\{app}"), ""); }
        let it = crate::dock::flat(&self.dock.items).find(|i| same_app(&app, &i.target, &i.key)).cloned();
        if let Some(it) = it { self.start_app(&it); }
    }

    /// 自检：([主活动, 小圆点…], 音乐条之外的页签, 能点的元素)
    #[cfg(feature = "shot")]
    pub fn isle_now(&self) -> (Vec<A>, Vec<A>, Vec<(String, Act)>) {
        let (a, b) = self.stage();
        (std::iter::once(a).chain(b).collect(), self.pages(), self.island.as_ref().map(|i| i.acts.clone()).unwrap_or_default())
    }
    #[cfg(feature = "shot")]
    pub fn isle_page(&mut self, n: usize) {
        let v = self.pages();
        let Some(a) = v.get(n).copied() else { return };
        self.isle_do(Do::Page(a));
        if let Some(i) = &self.island { crate::config::log(&format!("岛第 {n}/{} 页 {a:?} 目标 {:?} 点击区 {}", v.len(), i.to, i.hits.len())); }
    }

    // ---------- 绘制 ----------

    pub fn island_draw(&mut self) {
        if self.away() { return self.home(|a| a.island_draw()); }
        let full = self.full;
        if !full && self.island.as_ref().is_some_and(|i| i.pending_layout.is_some()) { return; }
        let level = self.level;
        let vol = self.accent_fg();
        let header_limit = self.isle_opt("header").min(96) as f32;
        let provider=self.plugins.isle();
        let current = self.plugins.island_frame().map(AsRef::as_ref);
        let (line, quiet) = (self.isle_line(), self.isle_quiet());
        let act = self.stage().0;
        let side = self.isle_side();
        let rest = if line { vec![] } else { self.isle_dots(&side) };
        let pages = if act != A::Drop && self.island.as_ref().is_some_and(|i| i.open || i.moving()) {
            self.pages()
        } else { vec![] };
        let logo = self.alert_logo();
        let logos: Vec<_> = if act==A::Notes && provider.is_some_and(|p|p.may("notifications")) {
            self.isle.notes.1.iter().take(6).map(|(n,_)|self.island_logo(n)).collect()
        } else { vec![] };
        let hh = self.isle_h();
        let bar_bold = self.cfg.bar_bold;
        let els = match act { A::Plug(k) if self.island.as_ref().is_some_and(|i| i.open || i.moving()) => self.isle_els(k).0, _ => vec![] };
        let (g, s, st, plugins, icons) = (&self.g, self.scale, &self.isle, &self.plugins.list, &self.icons);
        let (notch, blend, hid, tall) = (self.notch(), self.isle_opt("blend"), self.bar.hidden(), self.slot_tall());
        let calm = !self.fx_ok();
        let Some(i) = &mut self.island else { return };
        if !i.moving() || full || i.flash.is_some() { i.outgoing = None; }
        if full || i.flash.is_some() { i.motion_layer = None; }
        let p = motion::expansion(i.cur.1, hh, i.full.1, i.open && i.resizing_page);
        let old = i.outgoing.as_deref();
        let (small, expanded) = if i.open { (old, current) } else { (current, old) };
        let header = if expanded.is_some_and(|f| !f.header.is_empty()) { header_limit } else { 0. };
        let spec = current.or(old).and_then(|f|f.transition);
        let split = spec.map_or(0.28, |m|m.split);
        let big = i.flash.is_none() && p > split && (i.open || i.moving());
        let frame = if big { expanded } else { small };
        let shell = frame.map(|f| &f.shell);
        let interactive = big && i.open && frame.is_some_and(|f|f.rev==self.plugins.island_rev);

        if full || i.cur.0 < 1.0 || (!i.visible() && !i.moving()) {
            i.go = motion::Fade::new();
            i.resources = Default::default();
            if i.surf.shown.get() { i.surf.show(false); }
            return;
        }
        // 动画途中画布大小固定，避免每帧重建位图；稳定后缩到刚好
        let bub = if i.flash.is_none() && !i.open { rest.len() as f32 * (hh + 6.0) } else { 0.0 };
        let (cw, ch) = if i.moving() { i.canvas } else { i.cur };
        let top_bar = self.cfg.bar_on() && !self.cfg.low();
        let on_bar = top_bar && self.cfg.bar_gap < 1.0;
        let sensor_h = if top_bar { (self.cfg.bar_gap + self.cfg.bar_h * 0.45).clamp(8.0, 20.0) } else { 8.0 };
        let line_color = |ink: C, hot: bool| if on_bar {
            C { a: if hot { 0.75 } else { 0.38 }, ..ink }
        } else { rgba(0xFFFFFF, if hot { 0.9 } else { 0.6 }) };
        if line && !i.moving() {
            // 窗口就是感应区：比线大一圈，鼠标靠近就算；没有顶栏时矮一些，少挡下面窗口的标题栏
            let (zw, zh) = (cw * 2.0, sensor_h);
            let (pw, ph) = ((zw * s).round() as i32, (zh * s).round() as i32);
            i.surf.place(self.screen.left + (self.screen.right - self.screen.left - pw) / 2, self.screen.top, pw, ph.max(tall));
            g.ink.set(self.bar.ink);
            let ink = g.fg();
            g.ink.set(0);
            // 在顶栏上用顶栏的文字颜色，深浅底都看得清；压在壁纸或窗口上时（没有顶栏、顶栏悬浮）用白线加深色描边
            let c = behavior::cursor();
            let q = &i.surf;
            if !(c.x >= q.x && c.x < q.x + q.w && c.y >= q.y && c.y < q.y + ph) {
                i.mouse = None;
                i.wait_exit = false;
            }
            let hot = i.mouse.is_some();
            i.surf.draw(g, |g| {
                // 全透明的地方鼠标会穿过去，铺一层看不出来的底才能感应
                g.fill(R::new(0.0, 0.0, zw, zh), 0.0, rgba(if g.lit() { 0 } else { 0xFFFFFF }, 0.01));
                if let Some(f)=shell.filter(|f|!f.sensor.is_empty()) {
                    let q=R::new((zw-cw)/2.,0.,cw,LINE_BOX.1);
                    g.ink.set(if on_bar {self.bar.ink}else{1});
                    crate::canvas::draw(g,q,1.,s,&f.sensor,|_,_|None);
                    g.ink.set(0);
                    return;
                }
                let q = R::new((zw - cw) / 2.0 + 10.0, 2.0, cw - 20.0, 2.4);
                if !on_bar { g.fill(q.inset(-0.8), 2.0, rgba(0, 0.28)); }
                g.fill(q, 1.2, line_color(ink, hot));
            });
            i.go = motion::Fade::new();
            i.resources = Default::default();
            i.hits.clear();
            i.acts.clear();
            let stop = i.eq.take().is_some();
            if !i.surf.shown.get() { i.surf.show(true); }
            if stop { self.anim(); }
            return;
        }
        // Provider overlays cannot cover publisher-owned canvases or live panel actions.
        let protected = matches!(act,A::Plug(n) if !plugins[n].isle_draw().is_empty())
            || side.iter().any(|(a,_)|matches!(a,A::Plug(n) if !plugins[*n].isle_draw().is_empty()));
        let pairs = motion::Pair::iter(small.filter(|_|!quiet && !protected && !matches!(act,A::Plug(_))),expanded);
        let shared = pairs.clone().next().is_some();
        // 四周留给两肩和投影
        const SIDE: f32 = 24.0;
        let top = self.cfg.bar_on() && !self.cfg.low();
        let y = if notch { 0.0 } else if top { self.cfg.bar_gap + (self.cfg.bar_h - hh) / 2.0 } else { 6.0 };
        // 悬浮的胶囊：窗口仍从屏幕上沿开始，上面那条空隙也归岛管
        let off = if notch { 0 } else { (y * s).round() as i32 - (2.0 * s) as i32 };
        let lead = off.max(0) as f32 / s;
        let (w, h) = (cw + 2.0 * (SIDE + bub), ch + 18.0 + lead);
        let (pw, ph) = ((w * s).round() as i32, (h * s).round() as i32);
        i.surf.place(self.screen.left + (self.screen.right - self.screen.left - pw) / 2, self.screen.top + off.min(0), pw, ph.max(tall));
        let r = R::new((w - i.cur.0) / 2.0, if notch { 0.0 } else { 2.0 + lead }, i.cur.0, i.cur.1);
        let rad = if notch { (r.h * 0.42).min(13.0 + 15.0 * p) } else { (r.h / 2.0).min(30.0) };
        let rad = match (small.and_then(|f|f.radius),expanded.and_then(|f|f.radius)) {
            (Some(a), Some(b)) => (a + (b-a)*p).min(r.h/2.),
            _ => frame.and_then(|f| f.radius).map_or(rad, |n| n.min(r.h/2.0))
        };
        let mut neck = 7.0 + 9.0 * p;
        i.resources.refresh(g,provider,frame);
        let resources = &i.resources;
        let (white, dim, faint) = (rgba(0xFFFFFF, 1.0), rgba(0xFFFFFF, 0.6), rgba(0xFFFFFF, 0.18));
        let color = |f:&plugin::Frame| rgba(f.bg.unwrap_or(0),f.opacity.unwrap_or(if f.bg.is_some(){0.98}else{0.97}));
        let base = match (small,expanded) {
            (Some(a),Some(b))=>mix(color(a),color(b),p),
            _=>frame.or(old).map_or(rgba(0,0.97),color)
        };
        let soft = small.or(expanded).is_none_or(|f|f.bg.is_none() || f.blend)
            && top && !hid && match blend { 1 => false, 2 => true, _ => self.bar.plate };
        let dk = if i.flash.is_some() { 1.0 }
            else if let Some(m)=spec { (0.5 + (p-split)/m.blend).clamp(0.,1.) }
            else { (p/0.22).min(1.) };
        g.ink.set(self.bar.ink);
        let (ink, ink2, groove, lit) = (g.fg(), g.fg2(), g.track(), g.lit());
        g.ink.set(0);
        let base = if soft { mix(groove, base, dk) } else { base };
        let inset = if soft { 1.0 - dk } else { 0.0 };
        let soft = soft && dk < 0.5;
        let (white, dim, faint) = if soft { (ink, ink2, groove) } else { (white, dim, faint) };
        let vol = if soft && !lit { g.accent } else { vol };
        i.beat_c = vol;
        let mouse = i.mouse;
        let mut hits: Vec<(R, Do)> = vec![];
        let mut acts: Vec<(String, Act)> = vec![];
        let eq = std::cell::Cell::new(None);
        let live = i.live && !i.moving();
        let drag = i.drag;
        // 只有一处能每帧跳动，并排时其余的停在这一刻
        let beats = |g: &Gfx, q: R| { let first = eq.get().is_none(); if first { eq.set(Some(q)); } if !live || !first { bars(g, q, &level, vol); } };
        let pic = |file:&str,sz| {
            let p=provider?;
            panel::pic_file(&p.id,&p.dir,file).and_then(|path|icons.pic(&path.to_string_lossy(),sz))
        };
        let visual = |g:&Gfx, a, v:&plugin::Visual, q, radius| {
            if let Some(owner)=provider {
                resources.paint(g,owner,a,v,q,radius,s,&logos,beats,pic);
            }
        };
        let part = |g:&Gfx, a:A, r:R, k:f32, slot:Option<&plugin::Part>| {
            let Some(slot)=slot else {return false};
            g.ink.set(if soft && !lit {2}else{1});
            crate::canvas::draw(g,r,k,s,&slot.draw,pic);
            for layer in &slot.layers {
                if let Some(q)=chrome::region(r,layer.rect,k) {visual(g,a,layer,q,layer.radius*k);}
            }
            g.ink.set(0);
            !slot.draw.is_empty() || !slot.layers.is_empty()
        };
        let flash = i.flash.as_ref().map(|f| &f.0);
        // 展开着换一页，新内容淡入；收起时换活动也一样
        let key = match &i.flash {
            Some((Flash::Msg(..),at)) => PageKey::Message(*at),
            Some((Flash::Volume(..),_)) => PageKey::Volume,
            Some((Flash::Power(..),_)) => PageKey::Power,
            None => PageKey::Activity(act),
        };
        let timing = spec.map_or(plugin::Timing { ms:160.,curve:plugin::Curve::Out },|m|m.page);
        let turn = i.go.update(key,timing,calm);
        let tip = i.tip.as_ref().map(|f| &f.0);
        // 两套内容此消彼长：先淡出收起时的，再淡入展开后的
        let show = if !i.moving() { 1.0 }
            else if quiet && !big { 0.0 }
            else { motion::opacity(p,split) };
        // 嵌在顶栏里：上下各留一点，不贴屏幕边
        let r = if notch && inset > 0.0 {
            let f = (r.h / hh).min(1.0) * inset;
            R::new(r.x, r.y + (self.cfg.bar_gap + 3.0) * f, r.w, r.h - (self.cfg.bar_gap + 6.0) * f)
        } else { r };
        // 细线的命中区高 6，实际笔画只有 2.4。由当前弹簧高度推导轮廓，
        // 中途反向也能沿同一条曲线回去，停稳换画布时不改变笔画。
        let k = if i.line_motion && i.moving() {
            let t = ((i.cur.1 - LINE_BOX.1) / (hh - LINE_BOX.1).max(1.0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else { 1.0 };
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let shape = if k < 1.0 {
            let width = lerp(LINE_BOX.0 - 20.0, r.w).min(w);
            R::new((w - width) / 2.0, lerp(2.0 - off.min(0) as f32 / s, r.y), width, lerp(2.4, r.h))
        } else { r };
        let base = if k < 1.0 { mix(line_color(ink, mouse.is_some()), base, k) } else { base };
        let shoulder = (1.0 - inset) * k;
        neck = (-shape.h / 2.0) * (1.0 - shoulder) + neck * shoulder;
        let capsule = shoulder <= 0.0;
        let show = show * k;
        // 展开的内容始终按最终大小排版，形状长到哪里就露出哪里
        let bounds = r;
        let r = if big {
            let left = if shared { r.x } else { (w - i.full.0) / 2.0 };
            R::new(left, r.y - (1.0 - show) * spec.map_or(10., |m|m.lift), i.full.0, i.full.1)
        } else { pairs.clone().find_map(|pair|pair.anchor(r,p)).unwrap_or(r) };
        let words = big && i.open && matches!(act, A::Music(_)) && provider.is_some_and(|p| p.may("media"))
            && frame.is_some_and(|f| f.layers.iter().any(|l| l.source == plugin::Resource::Words));
        let cache = big && (i.moving() || i.go.active() || words) && !matches!(act,A::Plug(_));
        let height = r.h - HEAD - header - if tip.is_some() { TIP } else { 0. };
        let layer = surface::MotionLayer::prepare(&mut i.motion_layer,g,frame.filter(|_|cache),r.w,height,header,s).cloned();
        i.surf.draw(g, |g| {
            let rad = shape.h / 2.0 * (1.0 - shoulder) + rad.min(shape.h / 2.0) * shoulder;
            let notch = notch && !capsule;
            if k < 1.0 {
                let span = (LINE_BOX.0 * 2.0).min(w);
                g.fill(R::new((w - span) / 2.0, 0.0, span, sensor_h), 0.0, rgba(if lit { 0 } else { 0xFFFFFF }, 0.01));
                if !on_bar { g.fill(shape.inset(-0.8), rad + 0.8, rgba(0, 0.28 * (1.0 - k))); }
            }
            // 鼠标顶到屏幕上沿时落在岛上方的空隙里：全透明的地方鼠标会穿过去，铺一层看不出来的底接住
            let catch = |q: R| if q.y > 0.0 { g.fill(R::new(q.x, 0.0, q.w, q.y + q.h / 2.0), 0.0, rgba(if lit { 0 } else { 0xFFFFFF }, 0.01)) };
            catch(shape);
            let Some(path) = (if notch { g.notch(shape, neck, rad, false) } else { g.round(shape, rad) }) else { return };
            if let Some(o) = if notch && neck > 0.0 { g.notch(shape, neck, rad, true) } else { Some(path.clone()) } {
                // 投影随展开加深。岛本身就是深色的，浓淡、宽窄与面板的投影相当就够，也跟着「阴影」设置走
                if p > 0.02 && g.shadow > 0.0 {
                    let passes = if i.moving() { 2 } else { 6 };
                    for step in (1..=passes).rev() {
                        g.line_path(&o, rgba(0, 0.108 * p * g.shadow / passes as f32), step as f32 * 18. / passes as f32);
                    }
                }
                g.path(&path, base);
                if let Some(f) = frame.filter(|f| !f.draw.is_empty()) {
                    g.layer(shape,&path,show);
                    crate::canvas::draw(g,shape,1.0,s,&f.draw,|_,_|None);
                    g.unlayer();
                }
                if inset < 1.0 { g.line_path(&o, rgba(0xFFFFFF, (if notch { 0.09 } else { 0.12 }) * k * (1.0 - inset)), 1.0); }
            }
            // 其他活动
            if bub > 0.0 && !i.moving() {
                let hh = if notch { hh - 6.0 } else if capsule { r.h } else { hh };
                for (k, a) in rest.iter().enumerate() {
                    let q = R::new(r.x + r.w + if notch { 12.0 } else { 6.0 } + k as f32 * (hh + 6.0), if notch { 3.0 } else { r.y }, hh, hh);
                    catch(q);
                    g.fill(q, hh / 2.0, base);
                    if !soft { g.stroke(q.inset(0.5), hh / 2.0 - 0.5, rgba(0xFFFFFF, 0.12), 1.0); }
                    if !part(g,*a,q,hh/24.,shell.and_then(|f|f.dots.get(k))) {
                        g.glyph(0xEA86,q,hh*0.48,dim);
                    }
                    hits.push((R::new(q.x, 0.0, q.w, q.y + q.h), Do::Page(*a)));
                }
            }
            let fade = show < 1.0 || i.moving() || turn < 1.0;
            if fade { g.layer(shape, &path, show * turn); } else { g.clip(Some(shape)); }
            let x = r.x + 18.0;
            if let Some(f) = flash {
                if f.paint(g,r,s,shell.and_then(|f|f.alert.as_ref()),logo.as_ref()) {hits.push((r,Do::Go));}
            } else if big {
                let (iw, y0) = (r.w - 36.0, r.y + HEAD + header);
                if let Some(image)=&layer {g.image(image,R::new(r.x,r.y,r.w,HEAD+header+height),1.);}
                if let (Some(f),Some(owner))=(frame.filter(|_|header>0.),provider) {
                    let region=R::new(r.x,r.y+HEAD,r.w,header);
                    g.clip(Some(region));
                    crate::canvas::draw(g,region,1.0,s,&f.header,|file,sz|
                        crate::panel::pic_file(&owner.id,&owner.dir,file).and_then(|path|icons.pic(&path.to_string_lossy(),sz)));
                    g.clip(None);
                    for ([x,y,w,h],action) in f.buttons.iter().filter(|_| interactive) {
                        let w=w.min(region.w-x);
                        let h=h.min(region.h-y);
                        if w<=0. || h<=0. {continue;}
                        hits.push((R::new(region.x+x,region.y+y,w,h), Do::El(acts.len())));
                        acts.push((owner.id.clone(), Act::Ui(action.clone())));
                    }
                }
                let over = |q: R| mouse.is_some_and(|m| q.has(m.0, m.1));
                if act!=A::Drop {
                    let strip=R::new(r.x,r.y,r.w,HEAD);
                    let panel=match act { A::Plug(k) if !plugins[k].panel.is_empty()=>Some(k), _=>None };
                    if let (Some(f),Some(p))=(shell,provider) {
                        if layer.is_none() {
                            crate::canvas::draw(g,strip,1.,s,&f.nav,|file,sz|
                                panel::pic_file(&p.id,&p.dir,file).and_then(|path|icons.pic(&path.to_string_lossy(),sz)));
                        }
                        for b in f.hits.iter().filter(|_|interactive) {
                            let Some(q)=chrome::region(strip,b.rect,1.) else {continue};
                            let action=if !b.act.is_empty(){
                                acts.push((p.id.clone(),Act::Ui(b.act.clone())));
                                Do::El(acts.len()-1)
                            }else{
                                let Some(d)=chrome::nav_action(&b.bind,&pages,panel) else {continue};
                                d
                            };
                            if over(q){g.fill(q,9.,faint);}
                            hits.push((q,action));
                        }
                    }
                    // Keep all activities reachable even with a partial or legacy provider.
                    if (interactive || shell.is_none()) && !hits.iter().any(|h|h.1==Do::Browse)
                        && pages.iter().any(|a|!hits.iter().any(|h|h.1==Do::Page(*a))) {
                        if let Some(label)=frame.map(|f|f.status.as_str()).filter(|s|!s.is_empty() && shell.is_none_or(|f|f.nav.is_empty())) {
                            g.text(label,strip.inset(10.),11.5,false,Al::R,dim);
                        }
                        let q=R::new(strip.x+10.,strip.y+5.,32.,30.);
                        g.fill(q,10.,base);
                        g.glyph(0xE712,q,16.,white);
                        hits.push((q,Do::Browse));
                    }
                }
                match act {
                    A::Plug(k) => {
                        let p = &plugins[k];
                        let top_off = if p.isle_bare() && !els.is_empty() {
                            2.0
                        } else {
                            // 有自己面板的，点标题打开
                            let head = R::new(x - 6.0, y0 - 2.0, iw + 12.0, 50.0);
                            let more = if p.panel.is_empty() { 0.0 } else { 24.0 };
                            if more > 0.0 {
                                if over(head) { g.fill(head, 12.0, rgba(0xFFFFFF, 0.10)); }
                                g.glyph(0xE76C, R::new(x + iw - 20.0, y0 + 13.0, 20.0, 20.0), 11.0, dim);
                                hits.push((head, Do::Panel(k)));
                            }
                            let b=p.isle_bar();
                            let q=R::new(x,y0+2.,42.,42.);
                            let color=b.color.map(|c|rgba(c,1.)).unwrap_or(vol);
                            if let Some(v)=b.value {
                                g.ring(x+21.,y0+23.,19.,2.8,1.,faint);
                                g.ring(x+21.,y0+23.,19.,2.8,v as f32/100.,color);
                            }
                            g.glyph(if b.icon==0 {0xEA86}else{b.icon},q,if b.value.is_some(){16.}else{24.},color);
                            g.text(p.isle_text(), R::new(x + 56.0, y0, iw - 56.0 - more, 26.0), 15.0, true, Al::L, white);
                            g.text(p.isle_sub(), R::new(x + 56.0, y0 + 26.0, iw - 56.0 - more, 18.0), 12.0, false, Al::L, dim);
                            48.0
                        };
                        // 动作执行中：顶边一条细线，和面板一样
                        if p.waiting() { g.fill(R::new(r.x + r.w / 2.0 - 18.0, y0 - 4.0, 36.0, 2.5), 1.2, vol); }
                        for (e, q) in &els {
                            let q = R::new(x + q.x, y0 + top_off + q.y, q.w, q.h);
                            if e.tag == Tag::Canvas {
                                // 岛有三种宽度，画布按原大小居中，放不下才缩小：高度是定死的，放大会被裁掉
                                let ck = if e.w > 0.0 { (q.w / e.w).min(1.0) } else { 1.0 };
                                let cw = if e.w > 0.0 { e.w * ck } else { q.w };
                                let cq = R::new(q.x + (q.w - cw) / 2.0, q.y, cw, q.h - 4.0);
                                g.ink.set(1);
                                crate::canvas::draw(g, cq, ck, s, &e.draw, |f, sz| crate::panel::pic_file(&p.id, &p.dir, f).and_then(|path| icons.pic(&path.to_string_lossy(), sz)));
                                g.ink.set(0);
                                if !e.act.is_empty() { hits.push((cq, Do::El(acts.len()))); acts.push((p.id.clone(), Act::UiAt(e.act.clone(), cq, ck))); }
                            } else {
                                element(g, e, q, over(q), white, dim, faint, vol);
                                if let Some(a) = e.click() { hits.push((q, Do::El(acts.len()))); acts.push((p.id.clone(), a)); }
                            }
                        }
                    }
                    _ => {
                        let region = R::new(r.x,y0,r.w,(r.y+r.h-y0-if tip.is_some(){TIP}else{0.}).max(0.));
                        if let (Some(f),Some(owner))=(frame.filter(|f| !f.body.is_empty() || !f.layers.is_empty()),provider) {
                            g.clip(Some(region));
                            if layer.is_none() {
                                crate::canvas::draw(g,region,1.0,s,&f.body,|file,sz|
                                    panel::pic_file(&owner.id,&owner.dir,file).and_then(|path|icons.pic(&path.to_string_lossy(),sz)));
                            }
                            for &(index,rect) in &f.shell.logos {
                                if let (Some(q),Some(logo))=(chrome::region(region,rect,1.),logos.get(index)) {logo.draw(g,q);}
                            }
                            for c in f.controls.iter().filter(|_| interactive) {
                                let [cx,cy,w,h]=c.rect;
                                let q=R::new(region.x+cx,region.y+cy,w.min(region.w-cx),h.min(region.h-cy));
                                if q.w<=0. || q.h<=0. {continue;}
                                let d=if c.bind.is_empty() {
                                    acts.push((owner.id.clone(), Act::Ui(c.act.clone())));
                                    Do::El(acts.len()-1)
                                } else {
                                    let d = if act == A::Tools && c.bind.starts_with("page.") {
                                        chrome::nav_action(&c.bind, &pages, None)
                                    } else {
                                        st.bind(owner, act, &c.bind, &mut acts)
                                    };
                                    let Some(d) = d else {continue};
                                    d
                                };
                                match d {
                                    Do::Seek => if let Some(p)=drag {
                                        g.fill(R::new(q.x,q.y+q.h/2.-2.,q.w*p,4.),2.,vol);
                                    },
                                    _ => {}
                                }
                                if over(q) {g.fill(q,8.,faint);}
                                hits.push((q,d));
                            }
                            g.clip(None);
                        } else if let Some(owner) = provider {
                            if owner.needs_island_update() {
                                let mid = region.x + region.w / 2.;
                                g.text(t!("island.upgrade"), R::new(region.x, y0 + 9., region.w, 30.), 14., true, Al::C, white);
                                let q = R::new(mid - 91., y0 + 49., 182., 35.);
                                g.fill(q, 17.5, if over(q) { vol } else { faint });
                                g.text(t!("island.upgrade.open"), q, 13., true, Al::C, if over(q) { rgba(0, 0.92) } else { white });
                                hits.push((q, Do::UpdateProvider));
                            } else if owner.js.is_empty() || !owner.err.is_empty() {
                                g.text(&owner.name, region, 14., true, Al::C, dim);
                            }
                        }
                    }
                }
                // 展开时的提示：在最下面一行，点了和收起时的提示一样
                if let Some(f) = tip {
                    let q = R::new(r.x + 12.0, r.y + r.h - TIP, r.w - 24.0, TIP - 8.0);
                    if f.paint(g,q,s,shell.and_then(|f|f.alert.as_ref()),logo.as_ref()) {
                        if over(q) {g.fill(q,12.,faint);}
                        hits.push((q,Do::Go));
                    }
                }
            } else {
                let whole = r;
                let one = [(act, r.w)];
                let mut x0 = r.x;
                for (n, &(act, w)) in (if side.is_empty() { &one[..] } else { &side[..] }).iter().enumerate() {
                    let r = R::new(x0, whole.y, w, whole.h);
                    if !side.is_empty() {
                        if n > 0 { g.fill(R::new(x0 - SIDE_GAP / 2.0 - 0.5, r.y + r.h * 0.28, 1.0, r.h * 0.44), 0.0, faint); }
                        hits.push((R::new(r.x - SIDE_GAP / 2.0, 0.0, r.w + SIDE_GAP, r.y + r.h), Do::Side(act)));
                    }
                    x0 += w + SIDE_GAP;
                    if let A::Plug(k)=act {
                        let p=&plugins[k];
                        if !p.isle_draw().is_empty(){
                            let iw = p.isle_w();
                            let ck = (r.w / iw).min(r.h / THIN).clamp(0.01, 1.0);
                            let dw = iw * ck;
                            let cr = R::new(r.x + (r.w - dw) / 2.0, r.y + (r.h - THIN * ck) / 2.0, dw, THIN * ck);
                            g.ink.set(if soft && !lit { 2 } else { 1 });
                            // 伸缩途中图片按最终大小取，不必每帧重新读一份
                            crate::canvas::draw(g, cr, ck, s / ck, p.isle_draw(), |f, sz| crate::panel::pic_file(&p.id, &p.dir, f).and_then(|path| icons.pic(&path.to_string_lossy(), sz)));
                            g.ink.set(0);
                            continue;
                        }
                    }
                    if part(g,act,r,1.,shell.and_then(|f|f.parts.get(n))) {continue;}
                    if side.is_empty() && !protected && frame.is_some_and(|f| !f.layers.is_empty()) {continue;}
                    if let Some(f)=frame.filter(|f|!f.compact.is_empty() && side.is_empty()){
                        crate::canvas::draw(g,r,1.,s,&f.compact,|_,_|None);
                    } else {
                        let text=match act{
                            A::Plug(k)|A::Music(k)=>plugins[k].isle_text().to_string(),
                            A::Tools=>st.rest.join("    "),
                            _ if i.moving() || provider.is_some_and(|p| !p.js.is_empty() && p.err.is_empty())=>continue,
                            _=>act.kind().to_string()
                        };
                        g.text(&text,r,12.5,bar_bold,Al::C,white);
                    }
                }
            }
            if let Some(f)=frame.filter(|_|flash.is_none() && !protected && !(big && matches!(act,A::Plug(_)))) {
                for v in &f.layers {
                    if pairs.clone().any(|pair|pair.contains(v)) {continue;}
                    if let Some(q)=chrome::region(r,v.rect,1.) {visual(g,act,v,q,v.radius);}
                }
            }
            if fade { g.unlayer(); } else { g.clip(None); }
            if shared {
                g.layer(shape,&path,turn);
                for pair in pairs {
                    let (q,radius)=pair.at(bounds,p);
                    visual(g,act,pair.small,q,radius);
                }
                g.unlayer();
            }
        });
        if i.moving() && (!i.open || !interactive) { hits.clear(); acts.clear(); }
        (i.hits, i.acts) = (hits, acts);
        // Keep the meter subscription while resizing. The overlay itself is suppressed by beat_tick.
        if !i.moving() {
            let changed = i.eq.is_some() != eq.get().is_some();
            i.eq = eq.get();
            if changed { self.anim(); }
        }
        // 仅重画当前演唱行的进度，复用页面底图，不触发 JS、Dock 或顶栏刷新。
        if words && media::get(|n| n.playing && n.word_progress().is_some()).unwrap_or(false) {
            self.timer(T_WORDS, 33);
        }
    }
    /// 黑底上的强调色：太暗时提亮
    pub fn accent_fg(&self) -> C {
        let a = self.g.accent;
        C { r: a.r * 0.8 + 0.2, g: a.g * 0.8 + 0.2, b: a.b * 0.8 + 0.2, a: 1.0 }
    }

    // ---------- 鼠标 ----------

    pub fn island_down(&mut self, b: u8, x: i32, y: i32) {
        // 按下到松开之间别让悬停展开，否则松开可能点到刚出现的页签。
        if b == 0 && self.island.as_ref().is_some_and(|i| !i.open && i.over.is_none()) { self.untimer(T_ISLE); }
        let Some(i) = &mut self.island else { return };
        let m = i.surf.to_logical(x, y);
        if let Some((q, _)) = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && h.1 == Do::Vol) {
            let k = (m.0 - q.x) / q.w;
            i.slide = true;
            unsafe { SetCapture(i.surf.hwnd); }
            return self.isle_vol(k);
        }
        if let Some((q, _)) = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && h.1 == Do::Seek) {
            i.drag = Some(((m.0 - q.x) / q.w).clamp(0.0, 1.0));
            unsafe { SetCapture(i.surf.hwnd); }
            self.island_draw();
            return;
        }
        i.grab = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && matches!(h.1, Do::File(_) | Do::CopyFiles)).map(|h| (x, y, h.1));
    }
    /// 音量条拖到了哪里
    fn isle_vol(&mut self, v: f32) {
        if let Some(a) = &self.audio { a.set(v); self.st.vol = a.get(); }
        self.island_update();
        self.draw_bar();
    }
    pub fn island_move(&mut self, x: i32, y: i32) {
        let Some(i) = &mut self.island else { return };
        if i.slide {
            let m = i.surf.to_logical(x, y);
            i.mouse = Some(m);
            let Some(q) = i.hits.iter().find(|h| h.1 == Do::Vol).map(|h| h.0) else { return };
            return self.isle_vol((m.0 - q.x) / q.w);
        }
        if i.drag.is_some() {
            let m = i.surf.to_logical(x, y);
            i.mouse = Some(m);
            if let Some((q, _)) = i.hits.iter().find(|h| h.1 == Do::Seek) { i.drag = Some(((m.0 - q.x) / q.w).clamp(0.0, 1.0)); }
            self.island_draw();
            return;
        }
        // 按住文件拖出去：交给系统的拖放，可以放进文件夹、聊天窗口、网页
        if let Some((gx, gy, d)) = i.grab {
            if (x - gx).abs() + (y - gy).abs() > 8 {
                i.grab = None;
                let i_hwnd = i.surf.hwnd.0 as isize;
                // 按住的那个在勾选里：勾选的一起走
                let one = match d { Do::File(k) => self.isle.shelf.get(k).filter(|f| !self.isle.pick.contains(f)).cloned(), _ => None };
                let v = one.map_or_else(|| self.isle_picked(), |f| vec![f]);
                let me = i_hwnd;
                crate::drop::MINE.store(me, std::sync::atomic::Ordering::Relaxed);
                let done = tasks::drag_files(&v);
                crate::drop::MINE.store(0, std::sync::atomic::Ordering::Relaxed);
                if done { self.isle.shelf.retain(|f| !v.contains(f) || std::path::Path::new(f).exists()); self.isle.pick.retain(|f| self.isle.shelf.contains(f)); self.icons.drop_shelf(&self.isle.shelf); }
                self.timer(T_ISLE, 450);
                self.island_update();
            }
            return;
        }
        let m = i.surf.to_logical(x, y);
        let (was, first) = (i.mouse.and_then(|m| i.hit(m)), i.mouse.is_none());
        i.mouse = Some(m);
        let hit = i.hit(m);
        // 圆点只响应点击。从圆点移回胶囊时重新计时，胶囊内移动不推迟展开。
        let enter = !i.open && (first || i.dot(was)) && !i.dot(hit);
        let returned = first && i.open && i.over.is_none();
        let motion = i.motion;
        let line = enter && self.isle_line();
        if enter {
            let delay = if line && self.isle_opt("press") != 2 { motion.line } else { motion.hover };
            self.timer(T_ISLE, delay);
        }
        else if returned { self.untimer(T_ISLE); }
        // The compositor tick already paints hover feedback during a transition.
        if (hit != was || line) && !self.island.as_ref().is_some_and(|i| i.moving() || i.turning()) {
            self.island_draw();
        }
    }
    pub fn island_leave(&mut self) {
        let Some(i) = &mut self.island else { return };
        if i.drag.is_some() || i.slide { return; }
        i.mouse = None;
        let leave = i.motion.leave;
        self.timer(T_ISLE, leave);
        if self.isle_line() { self.island_draw(); }
    }
    /// 停留 → 展开；离开 → 收起
    pub fn island_settle(&mut self) {
        let (line, press) = (self.isle_line(), self.isle_opt("press"));
        let click_only = press == 1 && (!line || self.isle_opt("context") == 1);
        let Some(i) = &mut self.island else { return };
        // 拖着文件离开了：恢复原来的样子
        if let Some((_, was)) = i.over {
            if !i.leaving { return; }
            (i.over, i.aim, i.mouse, i.leaving, i.open) = (None, None, None, false, was);
            self.island_update();
            self.anim();
            if was { self.timer(T_ISLE, 450); }
            return self.isle_next();
        }
        // 尺寸变化时系统会误报离开，以光标实际位置为准
        let p = behavior::cursor();
        let s = &i.surf;
        // 固定展开；或者设成点击才展开
        if i.open && (self.isle.keep || i.drag.is_some() || i.slide) { return; }
        let over = i.mouse.is_some() || ((i.open || i.peek) && p.x >= s.x && p.x < s.x + s.w && p.y >= s.y && p.y < s.y + s.h);
        if !i.open && press == 2 {
            // Enter once per visit. Only an explicit click can open a preview.
            if i.peek && !over || line && over && !i.passing && !i.wait_exit {
                i.wait_exit = !over;
                i.peek = over;
                self.isle.rest = self.isle_rest();
                self.island_update();
                self.draw_bar();
                self.anim();
            } else if i.peek && i.mouse.is_none() {
                let leave = i.motion.leave;
                self.timer(T_ISLE, leave);
            }
            return;
        }
        if click_only && !i.open { return; }
        let hit = i.mouse.and_then(|m| i.hit(m));
        if over != i.open && !i.dot(hit) && i.flash.is_none() {
            // 停在并排的哪一段上就展开哪一段
            if let Some(Do::Side(a)) = hit.filter(|_| !i.open) { self.isle.page = Some(a); }
            i.open = over;
            if !over {
                // 要紧的提示还没看完：收起后接着显示
                let t = i.tip.take();
                if i.key { i.flash = t; }
                (self.isle.ask, self.isle.leaf) = (None, 0);
            }
            // 收起后回到最要紧的活动，不停在工具页
            if !over && self.isle.page.is_some_and(|a| self.isle.lead.is_some() || matches!(a, A::Tools | A::Clips | A::Notes | A::Shelf | A::Sound | A::Past) || self.minor(a)) { self.isle.page = None; }
            self.island_update();
            self.anim();
            self.isle_show();
        }
        if let Some(i) = self.island.as_ref().filter(|i| over && i.mouse.is_none()) { self.timer(T_ISLE, i.motion.leave); }
    }
    /// 滚轮切换活动
    pub fn island_wheel(&mut self, d: i32) {
        // 只有指着音量条时滚轮才调音量
        if self.island.as_ref().is_some_and(|i| i.open && i.mouse.is_some_and(|m| i.hits.iter().any(|h| h.1 == Do::Vol && h.0.has(m.0, m.1)))) {
            let v = self.st.vol.map_or(0.0, |v| v.0);
            return self.isle_vol(v + d as f32 / 120.0 * 0.02);
        }
        let v = self.turn();
        let k = v.iter().position(|a| *a == self.stage().0).unwrap_or(0);
        self.isle_do(Do::Page(v[if d < 0 { (k + 1) % v.len() } else { (k + v.len() - 1) % v.len() }]));
    }
    pub fn is_isle(&self, h: isize) -> bool { self.island.as_ref().is_some_and(|i| i.surf.hwnd.0 as isize == h) }
    pub fn island_up(&mut self, b: u8, x: i32, y: i32) {
        let Some(i) = &mut self.island else { return };
        i.grab = None;
        let (vol, k) = (std::mem::take(&mut i.slide), i.drag.take());
        if vol || k.is_some() {
            unsafe { let _ = ReleaseCapture(); }
            if let Some(k) = k { media::seek(k as f64); }
            self.island_draw();
            self.timer(T_ISLE, 450);
            return self.isle_next();
        }
        let m = i.surf.to_logical(x, y);
        let hit = i.hit(m);
        match (b, hit) {
            // 点一下胶囊立即展开；中键播放 / 暂停
            (0, None | Some(Do::Side(_) | Do::Page(_))) if !i.open => {
                // 圆点复用展开后的页签动作。收起时要同时展开，否则暂停的音乐仍会缩回圆点。
                if let Some(Do::Side(a) | Do::Page(a)) = hit { (self.isle.page, self.isle.leaf) = (Some(a), 0); }
                (i.open, i.flash) = (true, None);
                self.island_update();
                self.anim();
                self.isle_show();
                self.timer(T_ISLE, 600);
            }
            (2, _) => self.isle_do(Do::Media(1)),
            (0, Some(Do::El(n))) if self.isle_at(n, m) => {}
            (0, Some(d)) => self.isle_do(d),
            // 右键插件的活动或小圆点是那个插件的菜单，其他地方是岛的
            (1, d) => {
                let Some(m) = self.isle_menu(match d { Some(Do::Page(a) | Do::Side(a)) => a, _ => self.stage().0 }) else { return };
                self.island_popup(m);
            }
            _ => {}
        }
    }
    /// 点了岛上的画布：告诉插件点在画布的哪里。第 n 个元素不是画布时返回 false
    fn isle_at(&mut self, n: usize, m: (f32, f32)) -> bool {
        let Some((id, Act::UiAt(x, r, k))) = self.island.as_ref().and_then(|i| i.acts.get(n).cloned()) else { return false };
        self.plugins.act(self.ctl, &id, &x, &format!("{:.0},{:.0}", (m.0 - r.x) / k, (m.1 - r.y) / k));
        self.island_draw();
        true
    }
}

/// 插件页里的一个元素：和面板里的意思一样，画成岛上的黑底配色
#[allow(clippy::too_many_arguments)]
fn element(g: &Gfx, e: &El, r: R, hot: bool, white: C, dim: C, faint: C, vol: C) {
    let tone = e.color.map_or(vol, |c| rgba(c, 1.0));
    let ink = e.color.map_or(if e.dim { dim } else { white }, |c| rgba(c, 1.0));
    let has = e.icon != 0 || e.wx.is_some();
    let icon = |q: R, size: f32, c: C| match e.wx { Some((code, day)) => crate::weather::icon(g, q, &crate::weather::Now { temp: 0, code, day }, rgba(0xE4E8F0, 1.0)), None if e.icon != 0 => g.glyph(e.icon, q, size, c), _ => {} };
    let hot = hot && e.live();
    // 主按钮、选中的格子是亮底，上面用黑字
    let dark = rgba(0, 0.88);
    match e.tag {
        Tag::Row => {
            if hot { g.fill(R::new(r.x - 6.0, r.y, r.w + 12.0, r.h), 8.0, rgba(0xFFFFFF, 0.10)); }
            let mut x = r.x;
            if let Some(on) = e.on {
                let (cx, cy) = (x + 9.0, r.y + r.h / 2.0);
                if on { g.circle(cx, cy, 8.5, tone); g.glyph(0xE73E, R::new(cx - 9.0, cy - 9.0, 18.0, 18.0), 9.5, dark); } else { g.stroke(R::new(cx - 8.0, cy - 8.0, 16.0, 16.0), 8.0, dim, 1.3); }
                x += 28.0;
            }
            if has { icon(R::new(x, r.y + r.h / 2.0 - 10.0, 20.0, 20.0), 14.0, ink); x += 28.0; }
            let rw = if e.right.is_empty() { 0.0 } else { g.width(&e.right, 12.0, false).min(r.w * 0.6) + 8.0 };
            let (y, h) = if e.sub.is_empty() { (r.y, r.h) } else { (r.y + 3.0, 22.0) };
            let w = r.x + r.w - rw - x;
            g.text(&e.text, R::new(x, y, w, h), 12.5, e.bold, Al::L, ink);
            g.text(&e.sub, R::new(x, r.y + 22.0, w, 16.0), 11.0, false, Al::L, dim);
            g.text(&e.right, R::new(r.x + r.w - rw, r.y, rw, r.h), 12.0, false, Al::R, dim);
        }
        Tag::Bar => {
            let v = e.pct().unwrap_or(0.0);
            g.text(&e.text, R::new(r.x, r.y + 2.0, r.w * 0.6, 18.0), 12.0, false, Al::L, if e.dim { dim } else { white });
            g.text(&if e.right.is_empty() { format!("{v:.0}%") } else { e.right.clone() }, R::new(r.x + r.w * 0.4, r.y + 2.0, r.w * 0.6, 18.0), 11.5, false, Al::R, dim);
            let q = R::new(r.x, r.y + 22.0, r.w, 5.0);
            g.fill(q, 2.5, faint);
            if v > 0.0 { g.fill(R { w: (q.w * v / 100.0).max(5.0), ..q }, 2.5, tone); }
        }
        Tag::Button => {
            let main = e.on == Some(true);
            g.fill(r, r.h / 2.0, if main { tone } else { rgba(0xFFFFFF, 0.14) });
            if hot { g.fill(r, r.h / 2.0, rgba(0xFFFFFF, 0.12)); }
            let c = if main { dark } else { ink };
            let k = if !has { 0.0 } else if e.text.is_empty() { 16.0 } else { 20.0 };
            let tw = g.width(&e.text, 12.0, true).min(r.w - 12.0 - k);
            let x = r.x + (r.w - tw - k) / 2.0;
            icon(R::new(x, r.y + (r.h - 16.0) / 2.0, 16.0, 16.0), 12.0, c);
            g.text(&e.text, R::new(x + k, r.y, tw + 3.0, r.h), 12.0, true, Al::L, c);
        }
        Tag::Cell => {
            let on = e.on == Some(true);
            let q = R::new(r.x + 2.0, r.y + 1.0, r.w - 4.0, r.h - 2.0);
            if on { g.fill(q, 9.0, tone); } else if hot { g.fill(q, 9.0, rgba(0xFFFFFF, 0.10)); }
            let (c, c2) = if on { (dark, rgba(0, 0.6)) } else { (ink, dim) };
            let mut y = r.y + 5.0;
            if let Some(v) = e.pct() {
                let x = r.x + r.w / 2.0;
                g.ring(x, r.y + 28.0, 20.0, 5.0, 1.0, faint);
                if v > 0.0 { g.ring(x, r.y + 28.0, 20.0, 5.0, v / 100.0, tone); }
                g.text(&format!("{v:.0}"), R::new(r.x, r.y + 18.0, r.w, 20.0), 12.5, true, Al::C, white);
                y += 50.0;
            }
            for (t, h, n, b, c) in [(&e.text, 17.0, 12.0, e.bold, c2), (&e.right, 19.0, 13.0, true, c), (&e.sub, 14.0, 10.0, false, c2)] {
                if !t.is_empty() { g.text(t, R::new(r.x, y, r.w, h), n, b, Al::C, c); y += h; }
                // 图标在文字和数值之间
                if has && std::ptr::eq(t, &e.text) { icon(R::new(r.x + r.w / 2.0 - 11.0, y + 2.0, 22.0, 22.0), 17.0, c); y += 26.0; }
            }
        }
        _ => {}
    }
}

/// 自检：布置各种活动
#[cfg(feature = "shot")]
mod diagnostics;
#[cfg(feature = "shot")]
pub use diagnostics::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn picks_what_fits_beside() {
        // 主活动总在，顺序不变；放不下的跳过，后面窄的还能放
        assert_eq!(beside(&[(100.0, true), (100.0, false), (100.0, false)], 500.0, 4), [0, 1, 2]);
        assert_eq!(beside(&[(100.0, false), (100.0, true)], 150.0, 4), [1]);
        assert_eq!(beside(&[(100.0, true), (300.0, false), (50.0, false)], 200.0, 4), [0, 2]);
        assert_eq!(beside(&[(10.0, false), (10.0, false), (10.0, false), (10.0, true)], 500.0, 3), [0, 1, 3]);
    }
    #[test]
    fn provider_motion() {
        assert_eq!(Motion::read("220,40,450,19"), Motion { hover: 220, line: 40, leave: 450, frequency: 19 });
        for bad in ["", "50,20", "0,10,220,27", "50,20,80,999", "50,20,80,22,"] {
            assert_eq!(Motion::read(bad), Motion::DEFAULT);
        }
    }
    #[test]
    fn springs() {
        for (z, lo, hi) in [(0.72, 1.0, 1.08), (1.0, 0.99, 1.005)] {
            // 正常帧率和严重掉帧都要停得下来
            for dt in [1.0 / 60.0, 0.04] {
                let (mut x, mut v, mut top, mut n) = (0.0f32, 0.0f32, 0.0f32, 0);
                while x != 100.0 { spring(&mut x, &mut v, 100.0, dt, z, Motion::DEFAULT.frequency as f32); top = top.max(x / 100.0); n += 1; assert!(n < 200); }
                assert!((lo..hi).contains(&top), "{z} {top}");
            }
        }
    }
    #[test]
    fn clock() {
        assert_eq!((hms(65.2), hms(3700.0), hms(-1.0)), ("1:05".into(), "1:01:40".into(), "0:00".into()));
        assert_eq!(base_name("C:\\a\\b.txt"), "b.txt");
        let mut s = Isle { timer: Some((Instant::now() + std::time::Duration::from_secs(60), 60.0, None)), ..Default::default() };
        assert!(s.running() && s.left().unwrap() > 59.0);
        s.timer.as_mut().unwrap().2 = Some(12.0);
        assert!(!s.running() && s.left() == Some(12.0));
    }
}

#[cfg(test)]
mod hush_tests {
    #[test]
    fn privacy_requires_same_owner_at_start() {
        let desktop = |born| super::owner_start("C:#Apps#cam.exe", true, 100, r"c:\apps\Cam.exe", || born).is_some();
        assert!(desktop(90));
        assert!(!desktop(101) && !desktop(0));
        assert!(!super::owner_start("C:#Apps#cam.exe", true, 100, r"D:\cam.exe", || 40).is_some());
        assert!(super::owner_start("Camera_123", false, 100, "Camera_123!App", || 40).is_some());
        assert!(!super::owner_start("Camera_12", false, 100, "Camera_123!App", || 40).is_some());
    }
    use super::*;
    #[test]
    fn paused_qq_needs_a_window() {
        let qq = tasks::Win { exe: r"C:\Apps\QQMusic.exe".into(), ..Default::default() };
        let other = tasks::Win { exe: r"C:\Apps\cloudmusic.exe".into(), ..Default::default() };
        for app in ["Tencent.QQMusic", "QQMusic.exe", "qqmusic"] {
            assert!(player_visible(app, true, &[]));
            assert!(!player_visible(app, false, std::slice::from_ref(&other)));
            assert!(player_visible(app, false, std::slice::from_ref(&qq)));
        }
        assert!(player_visible("OtherMusic.exe", false, &[]));
    }
    #[test]
    fn matches_players() {
        let qq = r"C:\Program Files\QQMusic\QQMusic.exe";
        let soda = r"D:\Apps\Soda Music\4.0.0\SodaMusic.exe";
        assert!(same_app("汽水音乐", soda, ""));
        assert!(same_app("汽水音乐", "SodaMusicLauncher.exe", ""));
        assert!(same_app("SodaMusic", soda, ""));
        assert!(!same_app("汽水音乐", "NotSodaMusic.exe", ""));
        assert!(!same_app("汽水音乐", qq, ""));
        assert!(same_app("Tencent.QQMusic", qq, ""));
        assert!(same_app("QQMusic.exe", qq, "") && same_app("qqmusic.EXE", qq, "x"));
        assert!(same_app("Chrome", r"C:\a\chrome.exe", "Chrome"));
        assert!(!same_app("", "", "") && !same_app("Music.exe", qq, ""));
    }
    #[test]
    fn flips_the_list() {
        let a = hush_flip("", "Chrome", "谷歌/浏览器?");
        assert_eq!(hush_list(&a), [("Chrome", "谷歌浏览器")]);
        let b = hush_flip(&a, "mpv.exe", "mpv");
        assert_eq!(hush_list(&b).len(), 2);
        assert_eq!(hush_flip(&b, "chrome", ""), "mpv.exe?mpv");
        assert_eq!((hush_flip(&a, "Chrome", "x"), hush_flip("", "", "x")), (String::new(), String::new()));
    }
}
