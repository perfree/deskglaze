//! 灵动岛：顶部中央的黑色胶囊，同时承载多个「活动」——倒计时、秒表、应用进度、正在播放、插件内容、文件中转站。
//! 主活动在胶囊里，其余缩成右侧的小圆点；音量、充电、耳机、断网等短暂提示；鼠标停留展开，滚轮切换。
//! 没有内容时窗口隐藏，没有动画时不重绘；不开对应功能就不检测。
mod behavior;
mod chrome;
mod headset;
mod indicator;
mod motion;
mod notices;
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
const CLIP_IMG_BUDGET: usize = tasks::HISTORY_PNG_LIMIT;
const CLIP_IMG_HARD_CAP: usize = 48 << 20;
/// 排着队的提示过了这么久（秒）就不再弹
const STALE: u64 = 10;
const GREEN: u32 = 0x30D158;
const ORANGE: u32 = 0xFF9F0A;
const RED: u32 = 0xFF453A;

/// 岛上的操作
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Do { Media(u8), Timer(u32), Add(u32), Pause, Stop, Watch, WatchStop, Page(A), Browse, /** 收起时并排显示的一段：停留或点击都展开它 */ Side(A), Focus(isize), File(usize), CopyFiles, ClearFiles, Clip(usize), ClearClips, Shot, Go, /** 固定展开 */ Keep, Prefs, UpdateProvider, /** 切到播放器窗口 */ Player, Seek, Mute, Quick(u8), /** 插件页里的按钮，见 Island::acts */ El(usize), /** 打开插件自己的面板 */ Panel(usize),
    /** 列表往前、往后翻一页 */ Leaf(bool), /** 只从中转站拿走，不动原文件 */ Unfile(usize), /** 勾选文件 */ Mark(usize), /** 撤销清空 */ Unclear,
    /** 换一种写法复制，或者打开 */ ClipDo(usize), ClipPin(usize), ClipDel(usize), /** 重试刚才没复制成功的 */ Again,
    /** 用新的倒计时换掉正在走的 */ Swap, /** 不动正在走的倒计时 */ Nah, /** 自定义时长加减 */ Mins(bool),
    /** 删除通知页上指定的一条或本页全部 */ RemoveNotes(Option<usize>),
    /** 音量条 */ Vol, /** 换输出设备 */ Out(usize), Headset, Dismiss, Inbox, /** 切到正在用摄像头（真）或麦克风的应用 */ Who(bool), MicMute,
    /** 固定为主活动，再点一次取消 */ Lead(A), /** 拖着文件时的落点：假是暂存，真是复制路径 */ Put(bool), /** 切到结束了的任务的窗口 */ Past(usize) }

/// 短暂提示
#[derive(Clone)]
pub enum Flash { Volume(f32, bool), Power(u8, bool), /** 图标 颜色 标题 小字 点击 */ Msg(u32, u32, String, String, Option<Act>) }

/// 一个活动，展开后也是一页
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum A { Timer, Watch, Job(usize), Music(usize), Plug(usize), Privacy, Shelf, Clips, Weather, /** 最近的通知 */ Notes, Tools, /** 输出设备和音量 */ Sound, /** 没有任务在进行时，看结束了的 */ Past, /** 正拖着文件经过 */ Drop }

#[derive(Clone, PartialEq, Debug)]
struct Job { win: isize, name: String, pct: f32, state: u32 }

pub const CLIPS_KEY: &str = ":island-clips";
static NEXT_CLIP_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// 剪贴板图片内容（附带单调唯一编号用于 GPU 缩略图缓存键，Arc<Vec<u8>> 零拷贝共享）
#[derive(Clone)]
pub struct ClipImage {
    pub id: u64,
    pub hash: u64,
    pub w: u32,
    pub h: u32,
    pub png: std::sync::Arc<Vec<u8>>,
    pub thumb_w: u32,
    pub thumb_h: u32,
    pub thumb_px: std::sync::Arc<Vec<u8>>,
}

/// 复制失败等待重试的内容
#[derive(Clone)]
enum ClipRetry {
    Text(String),
    Image(std::sync::Arc<Vec<u8>>),
}

/// 一条复制过的文字或图片（均带单调唯一编号与捕获顺序，防止异步图片解码晚到插队）
pub struct Clip { pub id: u64, pub order: u64, pub text: String, pub image: Option<ClipImage>, at: Instant, pin: bool, kind: Kind }
impl Clip {
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn new(text: String) -> Clip {
        Self::new_ordered(text, tasks::next_clip_order())
    }
    pub fn new_ordered(text: String, order: u64) -> Clip {
        let id = NEXT_CLIP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Clip { id, order, kind: smart::kind(&text), text, image: None, at: Instant::now(), pin: false }
    }
    #[cfg_attr(not(feature = "shot"), allow(dead_code))]
    pub fn from_image(img: tasks::ClipImg) -> Clip {
        Self::from_image_ordered(img, tasks::next_clip_order())
    }
    pub fn from_image_ordered(img: tasks::ClipImg, order: u64) -> Clip {
        let id = NEXT_CLIP_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let text = format!("{} × {}", img.w, img.h);
        Clip {
            id,
            order,
            text,
            image: Some(ClipImage {
                id,
                hash: img.hash,
                w: img.w,
                h: img.h,
                png: img.png,
                thumb_w: img.thumb_w,
                thumb_h: img.thumb_h,
                thumb_px: img.thumb_px,
            }),
            at: Instant::now(),
            pin: false,
            kind: Kind::Text,
        }
    }
    fn same_content(&self, other: &Clip) -> bool {
        match (&self.image, &other.image) {
            // 先比缩略图哈希和尺寸快速短路，再精确比对 PNG 字节避免高清细节差异图误去重
            (Some(a), Some(b)) => a.hash == b.hash && a.w == b.w && a.h == b.h && a.png == b.png,
            (None, None) => self.text == other.text,
            _ => false,
        }
    }
}

/// 插入剪贴板历史：按捕获顺序排位、按内容去重并保留固定状态、限制总条数与图片内存软/硬预算
fn push_clip(v: &mut Vec<Clip>, mut c: Clip) {
    if let Some(k) = v.iter().position(|x| x.same_content(&c)) {
        let old = v.remove(k);
        c.pin = old.pin;
        c.order = c.order.max(old.order);
    }
    let pins = v.iter().take_while(|x| x.pin).count();
    let at = if c.pin {
        v[..pins].iter().position(|x| x.order <= c.order).unwrap_or(pins)
    } else {
        pins + v[pins..].iter().position(|x| x.order <= c.order).unwrap_or(v.len() - pins)
    };
    let new_id = c.id;
    v.insert(at, c);
    v.truncate(CLIP_MAX);
    let img_total = |v: &[Clip]| v.iter().filter_map(|x| x.image.as_ref().map(|i| i.png.len())).sum::<usize>();
    // 取消固定会改变显示顺序，不能用列表位置代替捕获时间。
    let oldest = |items: &[Clip], include_pins: bool| {
        items.iter().enumerate()
            .filter(|(_, x)| (include_pins || !x.pin) && x.image.is_some() && x.id != new_id)
            .min_by_key(|(_, x)| x.order)
            .map(|(index, _)| index)
    };
    // 超过软预算时优先淘汰最旧的未固定图片（保留刚刚新复制的那一张）
    while img_total(v) > CLIP_IMG_BUDGET {
        let Some(drop_idx) = oldest(v, false) else { break };
        v.remove(drop_idx);
    }
    // 若大量固定大图仍突破硬上限，兜底淘汰最旧的非当前固定图片以防内存无界增长
    while img_total(v) > CLIP_IMG_HARD_CAP {
        let Some(drop_idx) = oldest(v, true) else { break };
        v.remove(drop_idx);
    }
}

fn fmt_bytes(n: usize) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", (n / 1024).max(1))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WinVPendingPick {
    Slot(usize),
    ClipId(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipPageSnapshot {
    rev: u64,
    ids: [u64; CLIP_PAGE],
    count: usize,
}

impl ClipPageSnapshot {
    fn images(self, clips: &[Clip]) -> [Option<&ClipImage>; CLIP_PAGE] {
        self.ids.map(|id| {
            if id == 0 { return None; }
            clips.iter().find(|c| c.id == id)?.image.as_ref()
        })
    }
}

fn push_clip_snapshot(snaps: &mut std::collections::VecDeque<ClipPageSnapshot>, snap: ClipPageSnapshot) {
    // 同一个已发布的画面只允许绑定一份条目快照。
    if snaps.back().is_some_and(|b| b.rev == snap.rev) { return; }
    snaps.push_back(snap);
    while snaps.len() > 8 {
        snaps.pop_front();
    }
}

fn snapshot_for_rev(snaps: &std::collections::VecDeque<ClipPageSnapshot>, rev: u64) -> Option<ClipPageSnapshot> {
    snaps.iter().rev().find(|s| s.rev == rev).copied()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VisibleClipsState {
    NotYetRendered,
    Rendered(ClipPageSnapshot),
    UnknownFrame,
}

fn pending_pick_for_slot(visible: VisibleClipsState, slot: usize) -> Option<WinVPendingPick> {
    match visible {
        VisibleClipsState::Rendered(vis) if slot < vis.count => Some(WinVPendingPick::ClipId(vis.ids[slot])),
        VisibleClipsState::Rendered(_) | VisibleClipsState::UnknownFrame => None,
        VisibleClipsState::NotYetRendered => Some(WinVPendingPick::Slot(slot)),
    }
}

fn win_v_allowed(enabled: bool, conflict: bool, any_full: bool) -> bool {
    enabled && !conflict && !any_full
}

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
    /// 最近复制的文字和图片，只在内存里，退出即消失
    pub clips: Vec<Clip>,
    /// 看到列表的第几页，换页签时回到开头
    leaf: usize,
    /// 勾选的文件；清空前的文件，用来撤销；已经不在原处的文件
    pick: Vec<String>,
    undo: Vec<String>,
    gone: Vec<String>,
    /// 没复制成功的文字或图片
    again: Option<ClipRetry>,
    /// 全屏/游戏期间暂存的纯图片剪贴板序号：(seq, order, hist_gen, img_gen)
    pending_clip_img: Option<(u32, u64, u64, u64)>,
    /// 当前是否由 Win+V 呼出（选条自动粘贴、点岛外或 Esc 收起）
    pub win_v_mode: bool,
    /// 按下 Win+V 时的原前台窗口句柄与进程号
    pub win_v_target: isize,
    pub win_v_target_pid: u32,
    /// 打开剪贴板页（Win+V 或普通 :clipboard）瞬间的前台窗口句柄，用于跨/同进程失焦校验
    pub clips_fg: isize,
    /// 按 island_rev 绑定的当页剪贴板条目 ID 快照队列（供异步帧返回前锁定可见条目）
    clip_snapshots: std::collections::VecDeque<ClipPageSnapshot>,
    /// 最近一次真正绘制到屏幕上的剪贴板帧快照（独立于有界队列，不被后续刷新挤出）
    rendered_clips: Option<ClipPageSnapshot>,
    /// 本次展开周期内是否已经真正成功上屏过一次剪贴板帧（区分首帧未绘与快照缺失）
    clips_presented: bool,
    /// Win+V 展开动画或新帧返回前已拦截的数字键请求（有可见旧帧时锁定条目 ID，首帧前缓冲槽位）
    win_v_pending_pick: Option<WinVPendingPick>,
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
    headsets: Option<bluetooth::headsets::Monitor>,
    headset: Option<bluetooth::headsets::Headset>,
    headset_ready: bool,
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

fn island_accent(a: C) -> C {
    C { r: a.r * 0.8 + 0.2, g: a.g * 0.8 + 0.2, b: a.b * 0.8 + 0.2, a: 1.0 }
}

/// 常态灵动岛的 (顶边偏移, 高度)，绘制和窗口避让共用。
fn compact_placement(c: &config::Opts, notch: bool, lyrics: impl FnOnce() -> bool) -> (f32, f32) {
    let top = c.bar_top();
    if top == 0.0 { return (if notch { 0.0 } else { 6.0 }, 32.0); }
    let h = if notch { c.bar_gap + c.bar_h } else { (c.bar_h - 2.0).max(26.0).min(top) };
    // 双行歌词尽量留足 32，不能伸进顶栏下的工作区触发窗口避让。
    let lyric_h = top.min(32.0);
    let h = if h < lyric_h && lyrics() { lyric_h } else { h };
    let y = if notch { 0.0 } else { (top - h) / 2.0 };
    (y, h)
}

/// 双行插件从中线往上排 14。顶栏较矮时按 28 高排版，再等比缩入音乐槽。
fn slot_scale(a: A, h: f32, lyrics: bool) -> f32 {
    if lyrics && matches!(a, A::Music(_)) && h < 28.0 { h / 28.0 } else { 1.0 }
}

fn preview_image_size(ow: u32, oh: u32) -> (f32, f32) {
    let (w, h) = (ow.max(1) as f32, oh.max(1) as f32);
    let fit = (320.0 / w).min(200.0 / h).min(1.0);
    (w * fit, h * fit)
}

fn seek_at(track: R, x: f32) -> f32 { ((x - track.x) / track.w).clamp(0., 1.) }

pub struct Island {
    pub surf: Surface,
    frosted: bool,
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
    inbox: notices::Inbox,
    /// 正显示的提示很要紧（倒计时到了），别的先等着
    key: bool,
    /// 排队的提示：(提示, 什么时候来的, 要不要紧)
    wait: Vec<(Flash, Instant, bool)>,
    /// 正拖着文件经过：(几个, 之前是不是展开的)；指着哪个落点；已经离开，稍后恢复
    over: Option<(usize, bool)>,
    aim: Option<bool>,
    leaving: bool,
    /// 记录按下时的音量条，插件换帧期间也能连续调节。
    slide: Option<R>,
    resources: chrome::Resources,
    tween: Option<motion::Tween>,
    last: Option<Instant>,
    /// 尺寸变化的速度（弹簧）与是否回弹
    vel: (f32, f32),
    springy: bool,
    motion: Motion,
    motion_layer: Option<surface::MotionLayer>,
    /// The plugin prepares the destination immediately. Keep the departing
    /// layout for painting only, never for input or after a provider change.
    requested: Option<(A, bool)>,
    // Only an already expanded page waits for its replacement. At open time
    // animate the shell immediately using the last measured size of this page.
    pending_layout: Option<Instant>,
    measured: Option<(A, f32)>,
    resizing_page: bool,
    outgoing: Option<std::sync::Arc<plugin::Frame>>,
    line_motion: bool,
    /// 展开内容的尺寸：收起途中仍按它排版
    full: (f32, f32),
    /// 音乐条的位置（窗口内逻辑坐标）；live 时由单独的小图层绘制，岛本身不用跟着每帧重画
    pub eq: Option<R>,
    /// 按下时的进度条。插件换帧会暂时清空命中区域，拖动期间仍按原范围计算。
    drag: Option<R>,
    /// 松手时的进度只保留到插件交回新画面。
    released_seek: Option<f32>,
    pub live: bool,
    /// 音乐条的颜色：随岛是黑底还是融入顶栏而变
    pub beat_c: C,
    /// 按下鼠标的位置和按在什么上面：移开几像素就把文件拖出去
    grab: Option<(i32, i32, Do)>,
    /// 换页时的淡入
    go: motion::Fade<PageKey>,
    /// 图片剪贴板悬停 180ms 后的岛下大图预览浮窗（鼠标穿透、不抢焦点）
    pub preview: Option<Surface>,
    hover_clip_id: Option<u64>,
    preview_pending_id: Option<u64>,
    preview_bmp: Option<(u64, ID2D1Bitmap, u32, u32, usize)>,
}

impl Island {
    pub fn seek_fraction(&self) -> Option<f32> {
        Some(seek_at(self.drag?, self.mouse?.0))
    }
    // 截图提示可以从 flash 移到展开页底部的 tip，只有正在进行的手势需要避让。
    fn busy_for_clips(&self) -> bool {
        self.over.is_some() || self.slide.is_some() || self.drag.is_some()
    }

    pub(crate) fn busy_for_offer(&self) -> bool {
        self.key || self.slide.is_some() || self.over.is_some() || self.drag.is_some() || self.grab.is_some()
    }
    pub(crate) fn offering(&self) -> bool {
        self.flash.as_ref().or(self.tip.as_ref()).is_some_and(|v| crate::capture_offer::picture(&v.0))
    }
    fn surface(scale: f32, glass: Option<&Gfx>) -> windows::core::Result<Surface> {
        let surf = match glass {
            Some(g) => Surface::new(g, SURF_CLASS, false, scale)?,
            None => Surface::bare(SURF_CLASS, false, scale)?,
        };
        crate::drop::watch(surf.hwnd, crate::drop::Accept::Files);
        unsafe {
            DragAcceptFiles(surf.hwnd, true);
            for m in [WM_DROPFILES, 0x49] { let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None); }
        }
        Ok(surf)
    }
    pub fn new(scale: f32, glass: Option<&Gfx>) -> windows::core::Result<Island> {
        let surf = Self::surface(scale, glass)?;
        Ok(Island { surf, frosted: glass.is_some(), go: motion::Fade::new(), cur: (0.0, 0.0), to: (0.0, 0.0), canvas: (0.0, 0.0), open: false, peek: false, wait_exit: false, passing: false, mouse: None, hits: vec![], acts: vec![], flash: None, tip: None, inbox: Default::default(), key: false, wait: vec![], over: None, aim: None, leaving: false, slide: None, resources: Default::default(), tween: None, last: None, vel: (0.0, 0.0), springy: true, motion: Motion::DEFAULT, line_motion: false, motion_layer: None, requested: None, pending_layout: None, measured: None, resizing_page: false, outgoing: None, full: (0.0, 0.0), eq: None, drag: None, released_seek: None, live: false, beat_c: rgba(0xFFFFFF, 1.0), grab: None, preview: None, hover_clip_id: None, preview_pending_id: None, preview_bmp: None })
    }
    pub fn moving(&self) -> bool { self.cur != self.to }
    /// 正显示着提示
    pub fn busy(&self) -> bool { self.flash.is_some() || self.tip.is_some() }
    /// 大小没变，但正在换页
    pub fn turning(&self) -> bool { self.pending_layout.is_some() || self.go.active() }
    /// 画布重建时释放设备相关的图像
    pub fn forget_resources(&mut self) {
        self.resources = Default::default();
        self.motion_layer = None;
        self.preview_bmp = None;
        self.hover_clip_id = None;
        self.preview_pending_id = None;
        tasks::cancel_preview_decode();
        if let Some(s) = &self.preview {
            if s.shown.get() { s.show(false); }
        }
    }
    pub fn visible(&self) -> bool { self.to.0 > 0.0 }
    pub(crate) fn expanded_or_preview(&self) -> bool { self.open || self.peek }
    /// 正要变成的大小
    pub fn size(&self) -> (f32, f32) { self.to }
    fn hit(&self, m: (f32, f32)) -> Option<Do> {
        self.hits.iter().rfind(|h| h.0.has(m.0, m.1)).map(|h| h.1)
    }
    // 收起途中仍在画展开页签。只有停稳后，Page 才代表只响应点击的小圆点。
    fn dot(&self, hit: Option<Do>) -> bool {
        !self.open && !self.moving() && matches!(hit, Some(Do::Page(_)))
    }
    fn step(&mut self, profile: crate::motion::Profile) {
        let now = Instant::now();
        let elapsed = self.last.replace(now).map_or_else(glide::first_dt, |t| now.duration_since(t).as_secs_f32());
        if let Some(tween) = &mut self.tween {
            // A late frame should not skip the steepest part of the opening curve.
            let dt = elapsed.min(glide::first_dt().max(0.012) * 1.5);
            (self.cur, self.vel) = tween.advance(self.to, dt * glide::speed());
            if !self.moving() { self.tween = None; self.vel = (0., 0.); }
            return;
        }
        let dt = elapsed.min(0.04);
        // 展开时轻轻回弹，收起时干脆利落
        let z = if self.springy && self.to.1 >= self.cur.1 { profile.damping } else { 1.0 };
        let sp = glide::speed();
        spring(&mut self.cur.0, &mut self.vel.0, self.to.0, dt * sp, z, self.motion.frequency as f32);
        spring(&mut self.cur.1, &mut self.vel.1, self.to.1, dt * sp, z, self.motion.frequency as f32);
    }
}

/// 后台查到的已经不在的文件
static GONE: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// 自检：动画每一帧的绘制毫秒数
#[cfg(feature = "shot")]
pub static FRAMES: std::sync::Mutex<Vec<f32>> = std::sync::Mutex::new(Vec::new());
use crate::motion::spring;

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
/// Margin used when wrapping notification text before projecting it.
const NOTE_X: f32 = 40.0;
fn mix(a: C, b: C, t: f32) -> C { let f = |a: f32, b: f32| a + (b - a) * t; C { r: f(a.r, b.r), g: f(a.g, b.g), b: f(a.b, b.b), a: f(a.a, b.a) } }

// 按时间格式预留空间，数字跳动和分钟进位都不会移动旁边的活动。
fn time_sample(seconds: f32) -> &'static str {
    if seconds >= 360000. { "888:88:88" } else if seconds >= 3600. { "88:88:88" } else { "88:88" }
}

fn horizontal_offset(percent: i32, screen: f32, expanded: f32, compact: f32) -> f32 {
    // 按固定的展开宽度定位。活动数量或歌词宽度变化时，仅在即将越界时才移动。
    let room = |width: f32| ((screen - width) * 0.5 - 24.).max(0.);
    let center = room(expanded) * percent.clamp(-100, 100) as f32 / 100.;
    let limit = room(compact);
    center.clamp(-limit, limit)
}

fn lyric_width(custom: u32, screen: f32, auto: impl FnOnce() -> f32) -> f32 {
    if custom == 0 { return auto(); }
    (custom as f32).clamp(160., 960.).min((screen - 48.).max(160.))
}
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

// 角标和点击必须认出同一个来源。桌面应用的媒体标识可能既不是进程名也不是窗口 AUMID。
struct PlayerSource { app: String, path: Option<String> }

impl PlayerSource {
    fn current() -> Option<Self> {
        let app = media::get(|n| n.app.clone()).filter(|s| !s.is_empty())?;
        Some(Self { path: media::session_exe(&app), app })
    }

    fn matches(&self, exe: &str, id: &str) -> bool {
        same_app(&self.app, exe, id) || self.path.as_ref().is_some_and(|p| {
            !p.is_empty() && (p.eq_ignore_ascii_case(exe) || p.eq_ignore_ascii_case(id))
        })
    }

    fn matches_item(&self, it: &crate::dock::Item) -> bool {
        it.k == crate::dock::K::App && (self.matches(&it.target, &it.key)
            || it.pinned && same_app(&self.app, &it.key, &it.pin_id))
    }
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
        if !self.module_on("show_music") { return false; }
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
    pub(crate) fn feat(&self, k: &str) -> bool { self.plugins.isle().and_then(|p| p.ext.island.as_ref()).is_some_and(|i| i.enabled(k)) }
    pub(crate) fn hist_img_on(&self) -> bool { self.feat("hist_img") && self.isle_clips_available() }
    pub(crate) fn defer_clip_img_capture(&self) -> bool { self.game.active || self.any_full() }

    /// 当前的活动，重要的在前；末尾总有一个工具页
    fn acts(&self) -> Vec<A> {
        let s = &self.isle;
        let mut v = vec![];
        let open = self.island.as_ref().is_some_and(|i| i.open);
        if s.timer.is_some() && (open || self.module_on("show_timer")) { v.push(A::Timer); }
        v.extend((0..s.jobs.len()).map(A::Job));
        if s.watch.is_some() && (open || self.module_on("show_watch")) { v.push(A::Watch); }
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
                match p.island_level(open) { Some(plugin::Level::Passive) => low.push(A::Plug(i)), Some(_) => v.push(A::Plug(i)), None => {} }
            }
        }
        v.extend(paused);
        if s.mic.is_some() || s.cam.is_some() { v.push(A::Privacy); }
        if !s.shelf.is_empty() && self.module_on("show_files") { v.push(A::Shelf); }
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
    // 未声明开关的旧版或第三方提供者沿用原有行为。
    fn module_on(&self, key: &str) -> bool { self.isle_option(key) != "0" }
    /// 可访问的活动和系统能力。页签的样式、排列和折叠由提供者决定。
    fn pages(&self) -> Vec<A> {
        let v = self.acts();
        let mut o = vec![A::Tools];
        o.extend(v.iter().copied().filter(|a| matches!(a, A::Music(_))));
        o.extend(v.iter().copied().filter(|a| !matches!(a, A::Music(_) | A::Tools | A::Shelf) && !matches!(a, A::Job(k) if *k > 0)));
        if self.feat("jobs") && self.isle.jobs.is_empty() && !self.isle.past.is_empty() { o.push(A::Past); }
        if self.module_on("show_audio") && (self.audio.is_some() || self.isle.headset.is_some()) { o.push(A::Sound); }
        if self.module_on("show_files") { o.push(A::Shelf); }
        if self.feat("hist") { o.push(A::Clips); }
        if self.isle_opt("forecast") == 1 && self.isle_opt("scene") == 1 && self.module_on("show_weather") { o.push(A::Weather); }
        if self.module_on("show_notes") { o.push(A::Notes); }
        o
    }
    /// 只当小圆点的插件
    fn minor(&self, a: A) -> bool { matches!(a, A::Plug(k) if self.plugins.list.get(k).is_none_or(|p| p.on_isle() == Some(plugin::Level::Passive))) }
    /// 只有暂停的音乐、不要紧的插件，没有别的活动：收起时回到平常的样子，它们缩成小圆点
    fn resting(&self) -> bool { !self.isle_plays() && self.acts().iter().all(|a| matches!(a, A::Music(_) | A::Tools) || self.minor(*a)) }
    /// 没有活动，又关掉了「平常也显示」：收起时只留一条细线
    fn isle_quiet(&self) -> bool {
        self.island.as_ref().is_some_and(|i| i.flash.is_none() && !i.peek && i.over.is_none())
            && (self.full && self.cfg.isle_fullscreen || self.avoid_window() || !self.feat("idle") && self.resting()
                && !self.acts().iter().any(|a| matches!(a, A::Plug(_))))
    }
    fn isle_line(&self) -> bool { self.isle_quiet() && !self.island.as_ref().is_some_and(|i| i.open) }
    /// 旧配置的 2 一直表示日期和星期。7 和 8 可独立排列，也可只选其中一项。
    fn isle_rest(&self) -> Vec<String> {
        // 不显示就不取，天气也不联网
        if !self.feat("idle") && !self.island.as_ref().is_some_and(|i| i.peek) { return vec![]; }
        self.home_slots()
    }
    fn home_slots(&self) -> Vec<String> {
        let n = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let slots = [self.isle_opt("left"), self.isle_opt("right"), self.isle_opt("third"), self.isle_opt("fourth")];
        let v = &slots[..match self.isle_opt("slots") { 1 => 1, 3 => 3, 4 => 4, _ => 2 }];
        let load = if v.iter().any(|k| matches!(k, 4 | 5)) { plugin::load() } else { (0, 0) };
        v.iter().copied().filter_map(|k| Some(match k {
            1 => crate::config::fmt_time("HH:mm", &n),
            2 => crate::config::fmt_time(t!("date.weekday"), &n),
            7 => crate::config::fmt_time(t!("date.day"), &n),
            8 => crate::config::fmt_time("ddd", &n),
            3 => crate::weather::summary(self.isle_option("city")),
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
    fn isle_placement(&self) -> (f32, f32) {
        compact_placement(&self.cfg, self.notch(), || self.isle_option("music") == "{lyric}" && self.isle_plays())
    }
    fn isle_h(&self) -> f32 { self.isle_placement().1 }
    /// 贴住屏幕上沿的刘海；否则是悬浮的胶囊
    fn notch(&self) -> bool { self.isle_opt("shape") == 0 }
    /// 收起时的 (宽, 高)；没有内容返回 None
    fn island_compact(&self) -> Option<(f32, f32)> {
        let i = self.island.as_ref()?;
        let h = self.isle_h();
        match &i.flash {
            Some((f,_)) if crate::capture_offer::picture(f) => return Some((254.,h.max(54.))),
            Some((Flash::Msg(_, _, t, s, _), _)) => {
                let decor = i.inbox.decor();
                let text = ((self.g.width(t,12.5,true)/8.).ceil()*8.).max(self.g.width(s,11.5,false)).clamp(90.,300.);
                return Some((64. + text + decor.width(), if s.is_empty() { h } else { h.max(46.) + decor.extra() }));
            }
            Some(_) => return Some((232.0, h)),
            None => {}
        }
        if self.isle_line() { return Some(self.indicator().size()); }
        Some((self.capsule_width(), h))
    }
    fn capsule_width(&self) -> f32 {
        let v = self.isle_side();
        if !v.is_empty() { return v.iter().map(|x| x.1).sum::<f32>() + (v.len() - 1) as f32 * SIDE_GAP; }
        self.isle_item_w(self.stage().0)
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
            A::Tools | A::Clips | A::Weather | A::Notes | A::Sound | A::Past | A::Drop => {
                let min = self.isle_opt("min_width").min(600) as f32;
                let width = if self.isle.rest.is_empty() { 80.0 } else {
                    self.isle.rest.iter().map(|s| tw(s, 6.0)).sum::<f32>() + (self.isle.rest.len() - 1) as f32 * 16.0 + 24.0
                };
                width.max(min)
            }
            A::Timer | A::Watch => {
                let seconds = if a == A::Timer { self.isle.timer.map(|t| t.1) } else { self.isle.passed() };
                h + self.g.width(time_sample(seconds.unwrap_or_default()), 12., true).ceil() + 16.
            }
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
                    let mode = if matches!(a, A::Music(_)) && p.may("media") { self.isle_option("music") } else { "" };
                    let auto = || {
                        // 按曲目信息定宽，不随每一句歌词变化。
                        let text = match mode {
                            "{lyric}" => media::get(|n| tw(&n.title, 12.).max(tw(&n.artist, 12.)).clamp(144., 192.)),
                            "{title}" => media::get(|n| tw(&n.title, 24.).clamp(24., 300.)),
                            _ => None,
                        };
                        lead + text.unwrap_or_else(|| tw(&b.text, 24.).clamp(24., 300.)) + if p.anim { 34. } else { 14. }
                    };
                    if mode == "{lyric}" {
                        lyric_width(self.isle_opt("lyric_width"), (self.screen.right - self.screen.left) as f32 / self.scale, auto)
                    } else { auto() }
                }
            }
        }
    }
    // 细线、胶囊、展开窗、菜单和遮挡判定共用一个中心。两侧给动画和阴影留空间。
    fn island_offset(&self) -> f32 {
        let percent = self.isle_option("offset").parse::<i32>().unwrap_or(0);
        if percent == 0 { return 0.; }
        let dots = self.isle_dots(&self.isle_side()).len() as f32;
        let span = (self.capsule_width() + 2. * dots * (self.isle_h() + 6.)).max(self.indicator().size().0);
        let logical = horizontal_offset(percent, (self.screen.right - self.screen.left) as f32 / self.scale, self.isle_w(), span);
        (logical * self.scale).round() / self.scale
    }

    pub(crate) fn island_slot(&self) -> (f32, f32) {
        let gap = self.island_gap();
        (gap, if gap > 0. { self.island_offset() } else { 0. })
    }
    /// 顶栏要让出的宽度
    fn island_gap(&self) -> f32 {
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
        let v: Vec<El> = p.els().iter().filter(|e| e.on_island(bare)).take(24).cloned().collect();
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
        self.plugins.list.iter().filter(|p| p.island_level(open).is_some()).flat_map(|p| {
            let page = p.els().iter().filter(move |e| open && !e.panel_only && p.isle_bare() && e.tag == Tag::Canvas).flat_map(|e| &e.draw);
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
            let Some(p) = self.plugins.list.iter().find(|p| p.id == id && p.island_level(false).is_some()) else { continue };
            let b = p.isle_bar();
            let f = Flash::Msg(if b.icon != 0 { b.icon } else { 0xEA86 }, b.color.unwrap_or(0x0A84FF), p.isle_text().into(), Some(p.isle_sub()).filter(|s| *s != p.isle_text()).unwrap_or("").into(), Some(Act::PlugOpen(id)));
            self.island_flash(f);
        }
    }

    /// 原生窗口跟随可用的提供者；切换提供者时保留活动和交互状态。
    pub(crate) fn sync_clip_watch(&self) {
        thread_local! { static CLIP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
        let clip = (self.cfg.isle_shot_secs > 0 && self.island.is_some()) || self.feat("clip") || self.feat("hist")
            || self.plugins.watching("clipboard.changed");
        if CLIP.replace(clip) != clip { unsafe { use windows::Win32::System::DataExchange::*; let _ = if clip { AddClipboardFormatListener(self.ctl) } else { RemoveClipboardFormatListener(self.ctl) }; } }
    }
    pub fn island_sync(&mut self) {
        if self.away() { return self.home(|a| a.island_sync()); }
        let selected = self.plugins.isle().map(|p| p.id.as_str());
        let want = selected.is_some();
        if self.isle.provider.as_deref() != selected {
            self.isle.provider = selected.map(str::to_owned);
            self.reset_notices();
            // Preserve publisher activities, timers and the user's file shelf. A new
            // provider never inherits a previous provider's input or clipboard history.
            tasks::bump_clip_hist_gen();
            self.isle.clips.clear();
            self.isle.again = None;
            self.isle.pending_clip_img = None;
            self.isle_preview_hide();
            self.invalidate_clip_hits();
            self.isle.clip_snapshots.clear();
            self.isle.rendered_clips = None;
            self.isle.clips_presented = false;
            crate::winkey::clear_winv_snapshot();
            crate::winkey::clear_winv_captures();
            self.isle.win_v_pending_pick = None;
            self.isle.notes = Default::default();
            self.isle.ask = None;
            self.isle.leaf = 0;
            self.close_win_v_clips();
            if let Some(i) = &mut self.island {
                i.acts.clear();
                i.requested = None;
                i.pending_layout = None;
                i.measured = None;
                i.resizing_page = false;
                i.go = motion::Fade::new();
                i.outgoing = None;
                i.motion_layer = None;
                i.hits.clear();
                i.slide = None;
                i.drag = None;
                i.released_seek = None;
                i.grab = None;
                i.over = None;
                i.aim = None;
                i.resources = Default::default();
                i.tween = None;
                i.vel = (0.,0.);
                i.eq = None;
            }
        }
        let frost = want && self.isle_opt("material") == 3;
        if frost && !self.cfg.needs_glass() && !self.g.has_glass() { self.g.enable_glass(true); }
        let glass = (frost && self.g.has_glass()).then_some(&self.g);
        if !want { self.island = None; }
        else if let Some(i) = &mut self.island {
            if i.frosted != glass.is_some() {
                if let Ok(surf) = Island::surface(self.scale, glass) {
                    i.surf = surf;
                    i.frosted = glass.is_some();
                    i.passing = false;
                    i.mouse = None;
                    i.live = false;
                }
            }
        } else { self.island = Island::new(self.scale, glass).ok(); }
        if !self.module_on("show_files") {
            if let Some(i) = &mut self.island {
                if let Some((_, open)) = i.over.take() { i.open = open; }
                i.aim = None;
            }
        }
        // 关闭截图预览时释放图片，保留其他功能需要的剪贴板监听。
        if !want || self.cfg.isle_shot_secs == 0 {
            crate::capture_offer::cancel_pending_reads();
            self.offer = Default::default();
            if !self.hist_img_on() { tasks::clear_shared_clip_image_cache(); }
            self.untimer(crate::capture_offer::TIMER);
            if self.island.as_ref().is_some_and(Island::offering) {
                self.untimer(T_FLASH);
                self.isle_flash_end();
            }
        }
        self.sync_clip_watch();
        self.sync_headsets();
        self.sync_notices();
        if !self.feat("hist") {
            tasks::bump_clip_hist_gen();
            self.isle.clips.clear();
            self.isle.again = None;
            self.isle.pending_clip_img = None;
            self.isle_preview_hide();
            self.invalidate_clip_hits();
            self.isle.clip_snapshots.clear();
            self.isle.rendered_clips = None;
            self.isle.clips_presented = false;
            crate::winkey::clear_winv_snapshot();
            crate::winkey::clear_winv_captures();
            self.isle.win_v_pending_pick = None;
            self.close_win_v_clips();
        } else if !self.hist_img_on() {
            let n = self.isle.clips.len();
            self.isle.clips.retain(|c| c.image.is_none());
            if matches!(self.isle.again, Some(ClipRetry::Image(_))) {
                self.isle.again = None;
            }
            self.isle.pending_clip_img = None;
            tasks::clear_clip_img_tasks();
            if self.cfg.isle_shot_secs == 0 { tasks::clear_shared_clip_image_cache(); }
            if self.isle.clips.len() != n {
                self.invalidate_clip_hits();
                self.isle_preview_hide();
            }
        }
        if !want { notify::forget_all(); self.isle.notes = Default::default(); }
        if !self.feat("mic") { (self.isle.mic, self.isle.cam) = (None, None); self.isle_mic_back(); }
        self.isle_progress();
        if let Some(i) = &mut self.island { i.peek = false; i.wait_exit = false; }
        self.isle.rest = if want { self.isle_rest() } else { vec![] };
        self.isle.context = if want { self.island_context() } else { Default::default() };
        self.island_update();
        if want && self.full && self.cfg.isle_fullscreen { self.isle_top(); }
        self.sync_win_v_hook();
    }

    /// Win+V 剪贴板会话是否可用（要求场景模式 + 非空 JS + 插件权限与状态健康）
    pub fn island_winv_ready(&self) -> bool {
        // 任一显示器全屏都让系统处理，钩子另行检查刷新间隙内刚进入全屏的前台窗口。
        win_v_allowed(self.cfg.win_v, self.win_v_conflict, self.any_full())
            && self.island.is_some()
            && self.isle_clips_available()
            && self.isle_option("scene") == "1"
            && self.plugins.isle().is_some_and(|p| p.may("island") && !p.js.is_empty() && !p.needs_island_update() && p.err.is_empty())
    }

    /// 岛内菜单关闭后，若未固定且非 Win+V 会话且鼠标不在岛上，重新启动离开收起定时器
    pub(crate) fn rearm_island_leave(&mut self) {
        if !self.isle.keep && !self.isle.win_v_mode {
            if let Some(leave) = self.island.as_ref().filter(|i| i.open && i.mouse.is_none()).map(|i| i.motion.leave) {
                self.timer(T_ISLE, leave);
            }
        }
    }

    /// 清除已经失效的剪贴板列表命中区，避免重绘失败后旧坐标点击误操作新数组索引
    fn invalidate_clip_hits(&mut self) {
        if let Some(i) = &mut self.island {
            i.hits.retain(|h| !matches!(h.1, Do::Clip(_) | Do::ClipDo(_) | Do::ClipPin(_) | Do::ClipDel(_)));
        }
    }

    /// 同步 Win+V 全局钩子：仅在钩子实际激活且无状态变化时跳过；若 SetWindowsHookExW 失败不误缓存 true
    pub fn sync_win_v_hook(&mut self) {
        if self.away() { return self.home(|a| a.sync_win_v_hook()); }
        let want = !cfg!(feature = "shot") && self.island_winv_ready();
        if want == self.win_v_hook_on && (!want || crate::winkey::is_win_v_active()) { return; }
        let applied = crate::winkey::set_win_v(want, false);
        self.win_v_hook_on = want && applied;
    }

    /// 同步 Win+V 展开态：失去可用性时先收起活动会话；切页/收起时清理监听并在仍展开时补回离开计时
    pub(crate) fn sync_winv_open_state(&mut self) {
        let open = self.island.as_ref().is_some_and(|i| i.open);
        let ready = open && self.island_winv_ready();
        if self.isle.win_v_mode && open && !ready {
            self.collapse_clips_session();
            return;
        }
        let on_clips = open && ready && self.stage().0 == A::Clips;
        if !on_clips {
            self.isle.win_v_pending_pick = None;
            self.isle.clip_snapshots.clear();
            self.isle.rendered_clips = None;
            self.isle.clips_presented = false;
            crate::winkey::clear_winv_snapshot();
            self.isle.clips_fg = 0;
            if self.isle.win_v_mode {
                self.isle.win_v_mode = false;
                self.isle.win_v_target = 0;
                self.isle.win_v_target_pid = 0;
                tasks::cancel_pending_paste();
                crate::winkey::clear_winv_captures();
                self.sync_quiet_watch();
                if open { self.rearm_island_leave(); }
            }
        }
        crate::winkey::set_winv_open(self.isle.win_v_mode && on_clips);
    }

    pub(crate) fn open_win_v_clips_with_target(&mut self, hook_target: Option<(isize, u32)>) {
        if self.away() { return self.home(|a| a.open_win_v_clips_with_target(hook_target)); }
        if !self.island_winv_ready() {
            crate::winkey::cancel_winv_opening();
            crate::winkey::clear_winv_captures();
            return;
        }
        if self.island.as_ref().is_some_and(Island::busy_for_clips) {
            crate::winkey::cancel_winv_opening();
            crate::winkey::clear_winv_captures();
            return;
        }
        let already_on_clips = self.island.as_ref().is_some_and(|i| i.open) && self.stage().0 == A::Clips;
        tasks::cancel_pending_paste();
        // 先关闭其他已获焦弹窗（如应用启动器），再按钩子快照确定粘贴目标
        self.each(|a| a.close_pop());
        let (cur_fg, cur_pid) = match hook_target {
            Some((fg, pid)) if fg != 0 && pid == std::process::id() => {
                // 钩子触发时焦点在本进程弹窗上：关闭弹窗后重采底层应用窗口
                let nf = unsafe { GetForegroundWindow() }.0 as isize;
                let np = if nf != 0 { crate::taskbar::pid_of(tasks::hw(nf)) } else { 0 };
                (nf, np)
            }
            Some((fg, pid)) => {
                // 严格锁定钩子按键瞬间的前台目标（无有效目标则置 0，仅复制不误粘贴到切换后的应用 B）
                (fg, pid)
            }
            None => {
                let fg = unsafe { GetForegroundWindow() }.0 as isize;
                let pid = if fg != 0 { crate::taskbar::pid_of(tasks::hw(fg)) } else { 0 };
                (fg, pid)
            }
        };
        self.isle.win_v_mode = true;
        self.isle.clips_fg = cur_fg;
        self.isle.win_v_target = cur_fg;
        self.isle.win_v_target_pid = cur_pid;
        self.isle.win_v_pending_pick = None;
        if already_on_clips {
            // 原地从普通入口切到 Win+V 时保留当前仍在屏的快照，防止新帧返回前误按第 1 页槽位选条
            if let Some(vis) = self.isle.rendered_clips {
                self.isle.clip_snapshots.retain(|s| s.rev == vis.rev);
            } else {
                self.isle.clip_snapshots.clear();
            }
        } else {
            self.isle.rendered_clips = None;
            self.isle.clips_presented = false;
            self.isle.clip_snapshots.clear();
            crate::winkey::clear_winv_snapshot();
        }
        (self.isle.page, self.isle.leaf) = (Some(A::Clips), 0);
        if let Some(i) = &mut self.island {
            if let Some(flash) = i.flash.take() { i.tip = Some(flash); }
            (i.open, i.peek) = (true, false);
        }
        self.untimer(T_ISLE);
        crate::winkey::set_winv_open(true);
        self.sync_quiet_watch();
        self.island_update();
        self.anim();
        self.isle_show();
    }

    /// 按 Win+V 切换灵动岛剪贴板展开/收起；按消息携带的 req_id 精确消费并校验代际
    pub fn toggle_win_v_clips(&mut self, req_id: usize) {
        if self.away() { return self.home(|a| a.toggle_win_v_clips(req_id)); }
        let Some(req) = crate::winkey::take_winv_open_req(req_id) else { return };
        if !self.cfg.win_v || req.gen != crate::winkey::current_winv_open_gen() { return; }
        if !self.island_winv_ready() {
            self.close_win_v_clips();
            self.sync_win_v_hook();
            return;
        }
        if req.toggle_close {
            self.close_win_v_clips();
        } else {
            let already = self.isle.win_v_mode && self.island.as_ref().is_some_and(|i| i.open) && self.stage().0 == A::Clips;
            if already {
                self.close_win_v_clips();
            } else {
                self.open_win_v_clips_with_target(Some((req.fg_hwnd, req.fg_pid)));
            }
        }
    }

    /// 结束 Win+V 会话但保持灵动岛展开（供岛自身导航菜单与右键菜单使用）
    pub(crate) fn end_clips_session_keep_open(&mut self) {
        if self.away() { return self.home(|a| a.end_clips_session_keep_open()); }
        if !self.isle.win_v_mode { return; }
        self.isle.win_v_mode = false;
        self.isle.clips_fg = 0;
        self.isle.win_v_target = 0;
        self.isle.win_v_target_pid = 0;
        self.isle.win_v_pending_pick = None;
        self.isle.rendered_clips = None;
        self.isle.clips_presented = false;
        tasks::cancel_pending_paste();
        crate::winkey::cancel_winv_opening();
        crate::winkey::clear_winv_snapshot();
        crate::winkey::clear_winv_captures();
        crate::winkey::set_winv_open(false);
        self.sync_quiet_watch();
    }

    fn collapse_clips_session(&mut self) {
        self.isle.win_v_mode = false;
        self.isle.clips_fg = 0;
        self.isle.win_v_target = 0;
        self.isle.win_v_target_pid = 0;
        self.isle.win_v_pending_pick = None;
        self.isle.rendered_clips = None;
        self.isle.clips_presented = false;
        self.isle.clip_snapshots.clear();
        crate::winkey::cancel_winv_opening();
        crate::winkey::clear_winv_snapshot();
        crate::winkey::clear_winv_captures();
        crate::winkey::set_winv_open(false);
        if let Some(i) = &mut self.island {
            (i.open, i.mouse) = (false, None);
            if i.key || i.inbox.active() || i.offering() { i.flash = i.tip.take(); }
        }
        if !self.isle.keep {
            self.isle.page = None;
            self.isle.leaf = 0;
        }
        self.untimer(T_ISLE);
        self.sync_quiet_watch();
        self.island_update();
        self.anim();
    }

    /// 收起由 Win+V 呼出的灵动岛剪贴板；即使会话尚未建立也同步取消 300ms 展开窗口与排队打开请求
    pub fn close_win_v_clips(&mut self) {
        if self.away() { return self.home(|a| a.close_win_v_clips()); }
        crate::winkey::cancel_winv_opening();
        crate::winkey::clear_winv_captures();
        if !self.isle.win_v_mode { return; }
        self.collapse_clips_session();
    }

    fn visible_clips_state(&self) -> VisibleClipsState {
        if let Some(snap) = self.isle.rendered_clips {
            return VisibleClipsState::Rendered(snap);
        }
        if self.isle.clips_presented {
            VisibleClipsState::UnknownFrame
        } else {
            VisibleClipsState::NotYetRendered
        }
    }

    fn win_v_pick_ready(&self) -> bool {
        if !self.isle.win_v_mode
            || !self.island_winv_ready()
            || !self.island.as_ref().is_some_and(|i| i.open && !i.moving())
            || self.stage().0 != A::Clips
        {
            return false;
        }
        let rev = self.plugins.island_rev;
        self.plugins.island_frame().is_some_and(|f| f.rev == rev && (!f.body.is_empty() || !f.layers.is_empty()))
            && self.isle.rendered_clips.is_some_and(|s| s.rev == rev)
            && self.isle.clip_snapshots.back().is_some_and(|s| s.rev == rev)
    }

    pub(crate) fn flush_win_v_pending_pick(&mut self) {
        if !self.win_v_pick_ready() { return; }
        let Some(pending) = self.isle.win_v_pending_pick.take() else { return };
        match pending {
            WinVPendingPick::Slot(slot) => self.pick_win_v_clip_slot(slot),
            WinVPendingPick::ClipId(want_id) => {
                if let Some(k) = self.isle.clips.iter().position(|c| c.id == want_id) {
                    self.isle_do(Do::Clip(k));
                }
            }
        }
    }

    fn pick_win_v_clip_slot(&mut self, slot: usize) {
        if !self.isle.win_v_mode || !self.island_winv_ready() || self.stage().0 != A::Clips {
            return;
        }
        if self.isle.win_v_pending_pick.is_some() { return; }
        if !self.win_v_pick_ready() {
            self.isle.win_v_pending_pick = pending_pick_for_slot(self.visible_clips_state(), slot);
            return;
        }
        self.isle.win_v_pending_pick = None;
        let rev = self.plugins.island_rev;
        let Some(snap) = self.isle.rendered_clips.filter(|s| s.rev == rev)
            .or_else(|| snapshot_for_rev(&self.isle.clip_snapshots, rev))
        else { return };
        if slot >= snap.count { return; }
        let want_id = snap.ids[slot];
        if let Some(k) = self.isle.clips.iter().position(|c| c.id == want_id) {
            self.isle_do(Do::Clip(k));
        }
    }

    /// 处理由 WM_WINV 精确 ID 投递的数字快选与翻页事件（旧代次或已取消的消息不会出队新捕获）
    pub fn handle_win_v_key(&mut self, cid: usize) {
        if self.away() { return self.home(|a| a.handle_win_v_key(cid)); }
        let Some(ev) = crate::winkey::take_winv_key_event(cid) else { return };
        match ev {
            crate::winkey::WinVKeyEvent::Pick { slot, capture } => self.pick_win_v_clip_captured(slot, capture),
            crate::winkey::WinVKeyEvent::Page { next } => self.leaf_win_v_clips(next),
        }
    }

    fn pick_win_v_clip_captured(&mut self, slot: usize, captured: crate::winkey::WinVKeyCapture) {
        if !self.isle.win_v_mode || !self.island_winv_ready() || self.stage().0 != A::Clips {
            return;
        }
        if self.isle.win_v_pending_pick.is_some() {
            return;
        }
        match captured {
            crate::winkey::WinVKeyCapture::OutOfRange => {}
            crate::winkey::WinVKeyCapture::ClipId(want_id) => {
                if !self.win_v_pick_ready() {
                    self.isle.win_v_pending_pick = Some(WinVPendingPick::ClipId(want_id));
                    return;
                }
                if let Some(k) = self.isle.clips.iter().position(|c| c.id == want_id) {
                    self.isle_do(Do::Clip(k));
                }
            }
            crate::winkey::WinVKeyCapture::NotRendered => self.pick_win_v_clip_slot(slot),
        }
    }

    /// Win+V 展开态按左右键翻页
    pub fn leaf_win_v_clips(&mut self, next: bool) {
        if self.away() { return self.home(|a| a.leaf_win_v_clips(next)); }
        if !self.isle.win_v_mode || !self.island_winv_ready() || !self.island.as_ref().is_some_and(|i| i.open) || self.stage().0 != A::Clips { return; }
        self.isle_do(Do::Leaf(next));
    }

    #[cfg(feature = "shot")]
    pub fn open_island_clips(&mut self) {
        if self.away() { return self.home(|a| a.open_island_clips()); }
        if self.island.is_none() || !self.feat("hist") { return; }
        self.isle_preview_hide();
        (self.isle.page, self.isle.leaf) = (Some(A::Clips), 0);
        if let Some(i) = &mut self.island {
            (i.open, i.flash, i.peek) = (true, None, false);
        }
        self.untimer(T_ISLE);
        self.island_update();
        self.anim();
        self.isle_show();
    }

    /// 隐藏并释放图片剪贴板悬停大图预览位图与在途解码
    pub(crate) fn isle_preview_hide(&mut self) {
        self.untimer(T_ISLE_PREVIEW);
        tasks::cancel_preview_decode();
        if let Some(i) = &mut self.island {
            i.hover_clip_id = None;
            i.preview_pending_id = None;
            i.preview_bmp = None;
            if let Some(s) = &i.preview {
                if s.shown.get() { s.show(false); }
            }
        }
    }

    /// 历史列表变化、定时过期或帧重绘后，按当前指针位置重新校验悬停条目身份；不匹配则立即隐藏预览并取消旧解码
    fn sync_hover_clip_preview(&mut self) {
        let Some(cur_hover) = self.island.as_ref().and_then(|i| {
            if i.hover_clip_id.is_some() || i.preview_pending_id.is_some() || i.preview.as_ref().is_some_and(|s| s.shown.get()) {
                Some(i.hover_clip_id)
            } else {
                None
            }
        }) else { return };
        let on_clips = self.stage().0 == A::Clips;
        if self.full || !on_clips || !self.island.as_ref().is_some_and(|i| i.open && !i.moving()) {
            self.isle_preview_hide();
            return;
        }
        let frame_pending = self.plugins.isle().is_some_and(|p| !p.js.is_empty())
            && !self.plugins.island_frame().is_some_and(|f| f.rev == self.plugins.island_rev);
        if frame_pending && self.island.as_ref().is_some_and(|i| i.hits.is_empty()) {
            // 提供者刷新过渡帧暂清空了点击区；只要该图片条目仍在历史中就保留悬停，待新帧绘制后再按真实命中区复核
            let still_exists = cur_hover.is_some_and(|id| self.isle.clips.iter().any(|c| c.id == id && c.image.is_some()));
            if !still_exists { self.isle_preview_hide(); }
            return;
        }
        let over_img = self.island.as_ref().and_then(|i| {
            let m = i.mouse?;
            match i.hit(m)? {
                Do::Clip(k) => self.isle.clips.get(k).filter(|c| c.image.is_some()).map(|c| c.id),
                _ => None,
            }
        });
        if cur_hover != over_img || over_img.is_none() {
            self.isle_preview_hide();
        }
    }

    /// 空闲内存回收时丢弃已隐藏的大图预览独立 Surface 与过期共享解码缓存
    pub(crate) fn isle_preview_trim(&mut self) {
        tasks::evict_expired_shared_clip_image(std::time::Duration::from_secs(5));
        if let Some(i) = &mut self.island {
            if i.hover_clip_id.is_none() && i.preview_pending_id.is_none() && i.preview.as_ref().is_some_and(|s| !s.shown.get()) {
                i.preview = None;
                i.preview_bmp = None;
            }
        }
    }

    /// 后台悬停大图解码完成后回到界面线程上传位图并绘制预览窗
    pub fn isle_preview_ready(&mut self) {
        if self.away() { return self.home(|a| a.isle_preview_ready()); }
        let Some(r) = tasks::take_ready_preview() else { return };
        if let Some(i) = &mut self.island {
            if i.preview_pending_id == Some(r.img_id) {
                i.preview_pending_id = None;
            }
        }
        if self.full
            || self.stage().0 != A::Clips
            || !self.island.as_ref().is_some_and(|i| i.open && !i.moving() && i.hover_clip_id == Some(r.clip_id))
        {
            return;
        }
        let Some(bmp) = self.g.bitmap_wh(r.pw, r.ph, &r.px) else { return self.isle_preview_hide() };
        if let Some(i) = &mut self.island {
            i.preview_pending_id = None;
            i.preview_bmp = Some((r.img_id, bmp, r.ow, r.oh, r.byte_len));
        }
        self.isle_preview_show();
    }

    /// 悬停 180ms 后在灵动岛下方紧贴弹出等比大图预览（鼠标穿透、不抢焦点；未缓存位图走后台线程解码）
    pub(crate) fn isle_preview_show(&mut self) {
        if self.away() { return self.home(|a| a.isle_preview_show()); }
        if self.full || self.stage().0 != A::Clips || !self.island.as_ref().is_some_and(|i| i.open && !i.moving()) {
            return self.isle_preview_hide();
        }
        let Some(clip_id) = self.island.as_ref().and_then(|i| i.hover_clip_id) else { return self.isle_preview_hide() };
        let Some((k, img)) = self.isle.clips.iter().enumerate()
            .find_map(|(k, c)| (c.id == clip_id).then(|| c.image.as_ref().map(|img| (k, img.clone()))).flatten())
        else {
            return self.isle_preview_hide();
        };
        let scale = self.scale;
        let notch = self.notch();
        let (isle_y, screen, ctl) = (self.isle_placement().0, self.screen, self.ctl);
        let max_px_w = (320.0 * scale).round().max(1.0) as u32;
        let max_px_h = (200.0 * scale).round().max(1.0) as u32;
        let g = &self.g;
        let Some(i) = &mut self.island else { return };
        if i.preview_bmp.as_ref().map(|b| b.0) != Some(img.id) {
            i.preview_bmp = None;
            if let Some(s) = &i.preview {
                if s.shown.get() { s.show(false); }
            }
            if i.preview_pending_id != Some(img.id) {
                i.preview_pending_id = Some(img.id);
                tasks::request_preview_decode(clip_id, img.id, img.w, img.h, img.png.clone(), max_px_w, max_px_h, ctl);
            }
            return;
        }
        let Some((_, ref bmp, ow, oh, byte_len)) = i.preview_bmp else { return self.isle_preview_hide() };
        if i.preview.is_none() {
            let Ok(surf) = Surface::bare(SURF_CLASS, false, scale) else { return };
            surf.pass();
            i.preview = Some(surf);
        }
        let Some(surf) = &mut i.preview else { return };
        // 等比适配 320×200 逻辑像素内（统一缩放比例、小图不放大，细长图靠卡片留白保证最小高度）
        let (dw, dh) = preview_image_size(ow, oh);
        let img_box_h = dh.max(24.0);
        const PAD: f32 = 14.0;
        const CAP_H: f32 = 24.0;
        let cw = (dw + 16.0).max(152.0);
        let ch = img_box_h + 12.0 + CAP_H;
        let (sw, sh) = (cw + 2.0 * PAD, ch + 2.0 * PAD);
        let (pw, ph) = ((sw * scale).round() as i32, (sh * scale).round() as i32);

        // 水平居中对齐所悬停卡片，垂直紧贴灵动岛胶囊下沿 6px，同时钳位在当前显示器工作区范围内
        let anchor_lx = i.hits.iter().find(|h| h.1 == Do::Clip(k)).map(|h| h.0.x + h.0.w / 2.0).unwrap_or(i.surf.w as f32 / scale / 2.0);
        let center_px = i.surf.x + (anchor_lx * scale).round() as i32;
        let px = (center_px - pw / 2).clamp(screen.left + 8, (screen.right - pw - 8).max(screen.left + 8));
        let off = if notch { 0 } else { (isle_y * scale).round() as i32 - (2.0 * scale) as i32 };
        let lead = off.max(0) as f32 / scale;
        let cap_bot = i.surf.y + ((if notch { 0.0 } else { 2.0 + lead } + i.cur.1) * scale).round() as i32;
        let py = (cap_bot + (6.0 * scale).round() as i32 - (PAD * scale).round() as i32)
            .clamp(screen.top + 4, (screen.bottom - ph - 4).max(screen.top + 4));
        surf.place(px, py, pw, ph);

        let caption = format!("{ow} × {oh}  ·  {}", fmt_bytes(byte_len));
        let card = R::new(PAD, PAD, cw, ch);
        let img_r = R::new(card.x + (cw - dw) / 2.0, card.y + 8.0 + (img_box_h - dh) / 2.0, dw, dh);
        let cap_r = R::new(card.x + 8.0, card.y + img_box_h + 10.0, cw - 16.0, CAP_H);
        let img_rad = 8.0_f32.min(dw / 2.0).min(dh / 2.0);
        surf.draw(g, |g| {
            if let Some(path) = g.round(card, 14.0) {
                if g.shadow > 0.0 {
                    for step in (1..=6).rev() {
                        g.line_path(&path, rgba(0, 0.11 * g.shadow / 6.0), step as f32 * 2.5);
                    }
                }
                g.path(&path, rgba(0x0E1015, 0.96));
                g.line_path(&path, rgba(0xFFFFFF, 0.14), 1.0);
            }
            g.fill(img_r, img_rad, rgba(0xFFFFFF, 0.06));
            g.image_round(bmp, img_r, img_rad);
            if dw >= 2.0 && dh >= 2.0 {
                g.stroke(img_r.inset(0.4), (img_rad - 0.4).max(0.0), rgba(0xFFFFFF, 0.12), 0.8);
            }
            g.text(&caption, cap_r, 11.5, false, Al::C, rgba(0xFFFFFF, 0.72));
        });
        if !surf.shown.get() { surf.show(true); }
    }

    pub fn focus_activity(&mut self,id:&str)->bool {
        let Some(a)=self.acts().into_iter().find(|a|self.act_key(*a).as_deref()==Some(id)) else {return false};
        self.isle_do(Do::Page(a));
        true
    }
    pub(crate) fn island_full_changed(&mut self) {
        if self.island.is_none() { return; }
        if self.full {
            self.isle_preview_hide();
            self.close_win_v_clips();
            self.sync_win_v_hook();
            self.reset_notices();
            self.untimer(T_ISLE);
            if !self.cfg.isle_fullscreen {
                self.update_input();
                return self.island_draw();
            }
            // 从顶边重新唤出，进入全屏之前的悬停、预览或通知不能直接展开面板。
            if let Some(i) = &mut self.island {
                (i.open, i.peek, i.wait_exit, i.mouse) = (false, false, false, None);
                (i.flash, i.tip, i.key) = (None, None, false);
            }
            self.isle.keep = false;
            self.island_update();
            self.isle_top();
        } else {
            self.sync_win_v_hook();
            self.isle.context = self.island_context();
            self.island_update();
            self.isle_top();
            self.flush_pending_clip_img();
        }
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
        let calm = !self.island_motion_ok();
        let page = self.stage().0;
        let line_box = self.indicator().size();
        let (bw, big, springy) = (self.isle_w(), self.isle_open_h(page), self.feat("bounce"));
        // 收起时提前请求播放器图标，避免首次展开才开始异步加载。
        if matches!(page, A::Music(_)) && self.isle_opt("cover_player") == 1
            && self.island.as_ref().is_some_and(|i| !i.open && i.requested != Some((page, false)))
            && self.plugins.isle().is_some_and(|p| p.may("media")) {
            let _ = self.player_icon();
        }
        if let Some(i) = &mut self.island {
            if i.requested != Some((page, i.open)) {
                let was_open = i.requested.is_some_and(|(_, open)| open);
                i.resizing_page = was_open && i.open && i.cur.1 > line_box.1;
                // No stale hit targets while waiting. Never delay native drop feedback.
                // 首次展开也保留紧凑画面，给插件与切页相同的 40ms 回传布局。绝不阻塞消息循环。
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
        if page == A::Clips && self.island.as_ref().is_some_and(|i| i.open)
            && self.isle_option("scene") == "1"
            && self.plugins.isle().is_some_and(|p| p.may("island") && !p.js.is_empty())
        {
            let (range, _, _) = smart::leaf(self.isle.clips.len(), CLIP_PAGE, self.isle.leaf);
            let mut ids = [0u64; CLIP_PAGE];
            let mut count = 0usize;
            for k in range {
                if let Some(item) = self.isle.clips.get(k) {
                    if count < CLIP_PAGE { ids[count] = item.id; count += 1; }
                }
            }
            push_clip_snapshot(&mut self.isle.clip_snapshots, ClipPageSnapshot { rev: self.plugins.island_rev, ids, count });
        }
        if let Some(i) = &mut self.island {
            if i.pending_layout.is_some() {
                if i.flash.is_none() && !calm && self.plugins.island_frame().is_none()
                    && i.pending_layout.is_some_and(|t| t.elapsed().as_millis() < 40) {
                    return;
                }
                i.pending_layout = None;
                i.last = None;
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
        // Retain dimensions only. Input, controls and artwork must still come from
        // the correct provider revision. A late reply retargets the active tween.
        let big = if !i.open || matches!(page, A::Plug(_) | A::Drop) || i.flash.is_some() {
            big
        } else if incoming.is_some() {
            i.measured = Some((page, big));
            big
        } else {
            i.measured.filter(|(a, _)| *a == page).map_or(big, |(_, h)| h)
        };
        // A refresh may change the height while the same page stays open.
        if i.open && i.outgoing.is_none() && !i.moving() && i.cur == i.full && i.full.1 > 0. {
            i.resizing_page = true;
        }
        let previous = i.to;
        let transition = incoming.or(i.outgoing.as_deref()).and_then(|f|f.transition);
        i.motion = motion;
        let big = big + if i.tip.is_some() { TIP } else { 0.0 };
        let going = i.moving();
        i.line_motion = i.to == line_box || going && i.line_motion;
        i.springy = springy;
        if i.open && i.flash.is_none() && c.is_some() { i.full = (bw, big); }
        i.to = match c { Some(_) if i.open && i.flash.is_none() => (bw, big), Some(c) => c, None => (0.0, 0.0) };
        i.line_motion |= i.to == line_box;

        if c.is_none() { i.open = false; }
        let open_now = i.open;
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
                if timing.ms == 0. { i.cur = i.to; }
                motion::Tween::new(i.cur, timing, (going && i.last.is_some()).then_some(i.vel))
                    .with_profile(self.cfg.motion())
            }).filter(|_| i.cur != i.to);
            if !i.moving() { i.vel = (0., 0.); }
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
        if !going { i.last = None; }
        // 还在动的话这一帧马上由 island_tick 画，不必先画一遍
        let moving_now = i.moving();
        if !moving_now { self.island_draw(); }
        if !open_now || self.isle.win_v_mode { self.sync_winv_open_state(); }
        self.sync_win_v_hook();
        if !moving_now { self.flush_win_v_pending_pick(); }
        self.sync_hover_clip_preview();
        if self.cfg.bar_on() && self.island_slot() != self.bar.isle_slot { self.draw_bar(); }
    }
    /// 现在调音量，岛会不会显示；条件和 island_flash 里的一致，只在主位上调用
    pub fn isle_volume(&self) -> bool { !self.full && self.feat("volume") && self.island.as_ref().is_some_and(|i| !i.open && !i.inbox.active() && !(i.key && i.busy())) }
    pub fn island_flash(&mut self, f: Flash) { self.isle_tell(f, false); }
    /// 收起时变成提示的样子；展开时在页面下面加一行，不切页、不收起。key：要紧，别的提示等它显示完
    fn isle_tell(&mut self, f: Flash, key: bool) {
        if self.away() { return self.home(|a| a.isle_tell(f, key)); }
        let on = match &f { Flash::Volume(..) => self.feat("volume"), Flash::Power(..) => self.feat("power"), _ => true };
        let shot = crate::capture_offer::picture(&f);
        let secs = match &f { _ if shot => 5., Flash::Msg(_, _, _, s, go) => if go.is_some() || !s.is_empty() { self.cfg.toast_secs } else { 2.6 }, _ => 1.6 };
        let Some(i) = &mut self.island else { return };
        // 正展开着用时，调音量不提示，只更新音量条
        if i.open && matches!(f, Flash::Volume(..)) { return if i.slide.is_none() { self.island_update() }; }
        if self.full || !on { return; }
        // 正拖着进度、音量、文件时不能改布局；要紧的没显示完，别的也等着。音量、电量过后再看没有意义，不排队
        if i.drag.is_some() || i.slide.is_some() || i.over.is_some() || (i.key || (i.inbox.active() && !shot)) && !key && i.busy() {
            if let Flash::Msg(_, _, t, ..) = &f {
                i.wait.retain(|w| !matches!(&w.0, Flash::Msg(_, _, x, ..) if x == t));
                i.wait.push((f, Instant::now(), key));
                if i.wait.len() > 3 { let k = i.wait.iter().position(|w| !w.2).unwrap_or(0); i.wait.remove(k); }
            }
            return;
        }
        // 截图只在内存中保留五秒。暂停通知，预览结束后再恢复原来的通知队列。
        if key || shot { i.inbox.suspend(); }
        i.key = key;
        if i.open { i.tip = Some((f, Instant::now())); } else { i.flash = Some((f, Instant::now())); }
        self.timer(T_FLASH, (secs * 1000.0) as u32);
        self.island_update();
        self.draw_bar();
    }
    /// 提示显示够了
    pub fn isle_flash_end(&mut self) {
        if let Some(i) = &mut self.island { i.inbox.finish(); (i.flash, i.tip, i.key) = (None, None, false); }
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
        if i.busy() { return; }
        if i.wait.is_empty() { return self.present_notice(); }
        let (f, _, key) = i.wait.remove(i.wait.iter().position(|w| w.2).unwrap_or(0));
        self.isle_tell(f, key);
    }
    /// 复制文字，按真实结果提示
    fn isle_copy(&mut self, t: String, done: &str) {
        if tasks::copy_text(&t) { return self.say(0xE8C8, GREEN, done, ""); }
        self.isle.again = Some(ClipRetry::Text(t));
        self.isle_failed(Do::Again);
    }
    /// 异步将图片 1:1 写回剪贴板，结果通过 NOTE_CLIP_COPIED / NOTE_CLIP_COPY_FAIL 回报界面线程
    fn isle_copy_image(&mut self, png: std::sync::Arc<Vec<u8>>) {
        tasks::copy_image_async(png, self.ctl, None);
    }
    /// 后台图片写回剪贴板失败后，在界面线程弹出可重试提示
    pub fn isle_clip_copy_failed(&mut self) {
        if self.away() { return self.home(|a| a.isle_clip_copy_failed()); }
        let Some(png) = tasks::take_failed_clip_img() else { return };
        if !self.hist_img_on() { return; }
        self.isle.again = Some(ClipRetry::Image(png));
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
            if !self.island.as_ref().is_some_and(Island::moving) {
                self.flush_win_v_pending_pick();
                return;
            }
        }
        if let Some(i) = &mut self.island {
            i.step(self.cfg.motion());
        }
        self.island_draw();
        if !self.island.as_ref().is_some_and(Island::moving) {
            self.flush_win_v_pending_pick();
        }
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
        if self.island.is_none() { return; }
        if self.full {
            // 只刷新主动展开的面板。收起后不恢复后台轮询或插件定时器。
            if self.cfg.isle_fullscreen && self.island.as_ref().is_some_and(Island::expanded_or_preview) {
                self.island_update();
            }
            return;
        }
        self.headset_tick();
        let context = self.island_context();
        if context != self.isle.context {
            self.isle.context = context;
            self.island_update();
            self.draw_bar();
            self.anim();
        }
        if self.island.as_ref().is_some_and(|i| i.open) && matches!(self.stage().0,A::Music(_) | A::Tools | A::Weather)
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
            if self.isle.clips.len() != n {
                self.invalidate_clip_hits();
                self.island_update();
                self.sync_hover_clip_preview();
            }
        }
        if self.isle.win_v_mode && !crate::quiet::fresh() {
            let cur_fg = unsafe { GetForegroundWindow() }.0 as isize;
            if cur_fg != 0 && cur_fg != self.isle.clips_fg {
                self.close_win_v_clips();
            }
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
        self.refresh_headsets();
        self.isle.outs = self.audio.as_ref().map(|a| a.outputs()).unwrap_or_default();
        let n = self.isle.outs.iter().find(|o| o.2).map(|o| o.1.clone()).unwrap_or_default();
        let old = std::mem::replace(&mut self.isle.out, n.clone());
        if !old.is_empty() && !n.is_empty() && old != n && self.feat("device") {
            if let Some(h) = self.isle.headset.as_ref().filter(|h| n.contains(&h.name)) {
                self.island_flash(headset::alert(h));
            } else { self.say(0xE7F6, 0x64D2FF, &n, t!("island.output")); }
        }
        if self.island.as_ref().is_some_and(|i| i.open) && self.stage().0 == A::Sound { self.island_update(); }
    }
    pub fn isle_dnd(&mut self) {
        if self.cfg.dnd {
            crate::capture_offer::cancel_pending_reads();
            self.offer = Default::default();
            self.untimer(crate::capture_offer::TIMER);
            if !self.hist_img_on() { tasks::clear_shared_clip_image_cache(); }
            if self.island.as_ref().is_some_and(Island::offering) {
                self.untimer(T_FLASH);
                self.isle_flash_end();
            }
            self.reset_notices();
            self.island_update();
        }
        if self.feat("dnd") { let on = self.cfg.dnd; self.say(0xE7ED, 0xBF5AF2, if on { t!("island.dnd.on") } else { t!("island.dnd.off") }, ""); }
    }
    /// 退出游戏或全屏后补捕期间最后一张尚未被覆盖的剪贴板图片
    pub(crate) fn flush_pending_clip_img(&mut self) {
        if self.defer_clip_img_capture() { return; }
        let Some((seq, order, hist_gen, img_gen)) = self.isle.pending_clip_img.take() else { return };
        if !self.hist_img_on()
            || hist_gen != tasks::current_clip_hist_gen()
            || img_gen != tasks::current_clip_img_gen()
            || tasks::clip_seq() != seq
            || tasks::is_self_clip_seq(seq)
        {
            return;
        }
        tasks::enqueue_clip_capture(seq, order, hist_gen, img_gen, false, true, false, self.cfg.isle_shot_secs > 0 && !self.cfg.dnd, self.ctl);
    }
    /// 剪贴板更新：仅做非阻塞格式检查后交由后台线程读取文字或解码图片，与 5 秒截图预览按序号共享解码结果；
    /// 游戏/全屏期间不立即做大图转码，仅记录纯图片序号待退出后补捕。
    pub fn isle_clip(&mut self) {
        self.offer_begin();
        self.isle.pending_clip_img = None;
        let want_hist = self.feat("hist");
        let want_img = self.hist_img_on();
        let want_link = self.feat("clip");
        if !want_hist && !want_link { return; }
        let seq = tasks::clip_seq();
        if tasks::is_self_clip_seq(seq) || !tasks::has_any_clip_format(want_img) { return; }
        let order = tasks::next_clip_order();
        let hist_gen = tasks::current_clip_hist_gen();
        let img_gen = tasks::current_clip_img_gen();
        let defer_img = want_img && self.defer_clip_img_capture();
        if defer_img {
            let has_text = unsafe { windows::Win32::System::DataExchange::IsClipboardFormatAvailable(13) }.is_ok();
            if has_text {
                tasks::enqueue_clip_capture(seq, order, hist_gen, img_gen, want_hist, false, want_link, false, self.ctl);
            } else {
                self.isle.pending_clip_img = Some((seq, order, hist_gen, img_gen));
            }
            return;
        }
        tasks::enqueue_clip_capture(seq, order, hist_gen, img_gen, want_hist, want_img, want_link, self.cfg.isle_shot_secs > 0 && !self.cfg.dnd, self.ctl);
    }
    /// 后台剪贴板文字读取或图片解码完成，按捕获顺序和代次安全回 UI 线程入库
    pub fn isle_clip_img_ready(&mut self) {
        if self.away() { return self.home(|a| a.isle_clip_img_ready()); }
        let items = tasks::drain_ready_clips();
        if items.is_empty() { return; }
        let cur_gen = tasks::current_clip_hist_gen();
        let cur_img_gen = tasks::current_clip_img_gen();
        let mut changed = false;
        for item in items {
            let hist_ok = item.want_hist && self.feat("hist") && item.hist_gen == cur_gen;
            match item.payload {
                tasks::ReadyClipPayload::Text(t) => {
                    if hist_ok {
                        push_clip(&mut self.isle.clips, Clip::new_ordered(t.clone(), item.order));
                        changed = true;
                    }
                    if item.want_link && self.feat("clip") {
                        let first = t.lines().next().unwrap_or("").trim().to_string();
                        if smart::is_link(&first) {
                            let host = first.split('/').nth(2).unwrap_or("").to_string();
                            self.island_flash(Flash::Msg(0xE71B, 0x0A84FF, t!("island.link").into(), host, Some(Act::Launch(first, String::new()))));
                        }
                    }
                }
                tasks::ReadyClipPayload::Image(img) => {
                    if item.want_img && self.hist_img_on() && item.hist_gen == cur_gen && item.img_gen == cur_img_gen {
                        push_clip(&mut self.isle.clips, Clip::from_image_ordered(img, item.order));
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.invalidate_clip_hits();
            if self.island.as_ref().is_some_and(|i| i.open) { self.island_update(); }
            self.sync_hover_clip_preview();
        }
    }
    /// 应用在任务栏上报告的进度（下载、复制、安装、转码……）
    pub fn isle_progress(&mut self) {
        let mut v = vec![];
        let player = media::get(|n| n.app.clone()).unwrap_or_default();
        if self.island.is_some() && self.feat("jobs") {
            let t = tray::TASKS.lock().unwrap();
            for w in &self.wins { if let Some(k) = t.get(&w.hwnd).filter(|k| k.has_progress() && !self.job_hushed(w, &player)) { v.push(Job { win: w.hwnd, name: self.name_of(w), pct: if k.state == 1 { -1.0 } else { (k.progress as f32 / 65534.0).clamp(0.0, 1.0) }, state: k.state }); } }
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
        if !self.module_on("show_files") { return; }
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
        if !self.module_on("show_files") { return; }
        let n = crate::drop::FILES.load(std::sync::atomic::Ordering::Relaxed);
        let Some(i) = self.island.as_mut().filter(|_| n > 0) else { return };
        let first = i.over.is_none();
        if first {
            // 要紧的提示先收着，过后接着显示
            let old = i.flash.take().or(i.tip.take());
            i.inbox.suspend();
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
        let buttons = if self.isle_opt("note_actions") == 1 { 36. } else { 0. };
        let w = self.isle_w() - 36.0 - NOTE_X - buttons;
        if self.isle.notes.0 == w && self.isle.notes.1.iter().map(|n| &n.0).eq(&v) { return; }
        let v = v.into_iter().map(|n| { let b = crate::center::wrap(&n.body, 2, w, |s| self.g.width(s, 12.0, false)); (n, b) }).collect();
        // 等待插件重画期间，旧按钮不能删除新排到同一位置的通知。
        if let Some(i) = &mut self.island { i.hits.retain(|h| !matches!(h.1, Do::RemoveNotes(_))); }
        self.isle.notes = (w, v);
    }
    /// 来了新通知，或者有的被清掉了
    pub fn isle_notes_changed(&mut self) {
        if self.away() { return self.home(|a| a.isle_notes_changed()); }
        self.prune_notices();
        if self.isle_reads() { self.island_update(); }
    }
    pub fn feat_note(&self) -> bool { self.module_on("show_notes") && self.feat("note") }
    /// 通知并入灵动岛；返回是否已处理
    pub fn isle_note(&mut self, n: &notify::Note) -> bool {
        if self.island.is_none() || !self.feat_note() { return false; }
        if self.island_queue() { self.enqueue_notice(n); return true; }
        let body = n.body.lines().next().unwrap_or("").to_string();
        self.island_flash(Flash::Msg(self.note_icon(n), 0x0A84FF, t!("island.note", n.app, n.title), if body.is_empty() { t!("island.note.open").into() } else { body }, Some(n.act())));
        true
    }

    pub(crate) fn isle_clips_available(&self) -> bool {
        self.feat("hist") && self.plugins.isle().is_some_and(|p| p.may("clipboard"))
    }
    /// 全局热键不接管 Win+V，也不自动启用历史。给鼠标移入面板留出时间。
    pub(crate) fn toggle_isle_clips(&mut self) -> bool {
        if self.full || !self.isle_clips_available() { return false; }
        let Some(i) = &mut self.island else { return false };
        if i.busy_for_clips() { return false; }
        if i.open && self.isle.page == Some(A::Clips) {
            if self.isle.win_v_mode {
                self.isle.keep = false;
                self.collapse_clips_session();
                return true;
            }
            i.open = false;
            self.isle.keep = false;
            self.isle.page = None;
            self.isle.leaf = 0;
            if i.key || i.inbox.active() || i.offering() { i.flash = i.tip.take(); }
            self.untimer(T_ISLE);
            self.island_update();
            self.anim();
            return true;
        }
        if let Some(flash) = i.flash.take() { i.tip = Some(flash); }
        self.open_island_page(A::Clips);
        self.isle_top();
        self.timer(T_ISLE, 5000);
        true
    }

    fn open_island_page(&mut self, page: A) {
        if !self.pages().contains(&page) { return; }
        let Some(i) = &mut self.island else { return };
        i.open = true;
        self.isle.page = Some(page);
        self.isle.leaf = 0;
        self.isle_show();
        self.island_update();
        self.anim();
        self.timer(T_ISLE, 600);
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
                if let Some(i) = &mut self.island {
                    i.open = true;
                    if i.inbox.active() && i.flash.is_some() { i.tip = i.flash.take(); }
                    else { i.flash = None; }
                }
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
            Do::Page(a) | Do::Side(a) => {
                (s.page, s.leaf, s.win_v_pending_pick) = (Some(a), 0, None);
                if a != A::Clips {
                    s.clip_snapshots.clear();
                    s.rendered_clips = None;
                }
                self.isle_preview_hide();
                self.isle_show();
                self.sync_winv_open_state();
            }
            Do::Leaf(next) => {
                let (n, per) = match self.stage().0 { A::Shelf => (self.isle.shelf.len(), SHELF_PAGE), A::Clips => (self.isle.clips.len(), CLIP_PAGE), _ => (self.isle.jobs.len() + self.isle.past.len(), JOB_PAGE) };
                let (_, at, all) = smart::leaf(n, per, self.isle.leaf);
                self.isle.leaf = if next { (at + 1).min(all - 1) } else { at.saturating_sub(1) };
                self.isle_preview_hide();
                self.isle.win_v_pending_pick = None;
            }
            Do::Lead(a) => {
                let k = self.act_key(a);
                self.isle.lead = if self.isle.lead == k { None } else { k };
                self.isle.page = None;
            }
            Do::Past(k) => { if let Some(h) = s.past.get(k).map(|p| p.1) { if unsafe { IsWindow(Some(tasks::hw(h))) }.as_bool() { self.win_show(h); } } return; }
            Do::Put(_) | Do::Vol => return,
            Do::Headset => return self.open_island_page(A::Sound),
            Do::Dismiss => {
                self.untimer(T_FLASH);
                return self.isle_flash_end();
            }
            Do::Inbox => {
                self.reset_notices();
                self.open_island_page(A::Notes);
                return self.isle_next();
            }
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
            Do::RemoveNotes(index) => {
                if !self.isle_reads() || !self.plugins.island_frame().is_some_and(|f| f.rev == self.plugins.island_rev) { return; }
                let page = &self.isle.notes.1;
                let notes: Vec<_> = page.iter().enumerate().filter(|(i, _)| index.is_none_or(|k| *i == k))
                    .map(|(_, (note, _))| note.clone()).collect();
                if notes.is_empty() { return; }
                notify::dismiss_recent(&notes);
                self.remove_notices(|n| notes.contains(n));
                self.island_update();
                self.anim();
                return;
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
                    if self.open_plugin_settings(&id) { self.store_list(true, 0); }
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
            Do::Player => { self.show_player(); return; }
            Do::Seek => return,
            Do::Mute => return self.run(Act::Mute),
            Do::Quick(2) => {
                let scope = sys::DarkScope::from(self.cfg.isle_dark_scope);
                scope.set(!scope.active());
                return self.island_update();
            }
            Do::Quick(k) => {
                self.run(match k { 0 => Act::Toggle("dnd"), 1 => Act::Mute, 3 => Act::Launch(":shot".into(), String::new()), 4 => Act::Lock, _ => Act::Monitor });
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
            Do::Clip(k) => {
                let Some(item) = s.clips.get(k).map(|c| match &c.image {
                    Some(img) => ClipRetry::Image(img.png.clone()),
                    None => ClipRetry::Text(c.text.clone()),
                }) else { return };
                self.isle_preview_hide();
                self.isle.again = None;
                let win_v = self.isle.win_v_mode;
                let paste = if win_v && self.cfg.win_v_paste && unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } >= 0 {
                    tasks::PasteTarget::new(self.isle.win_v_target, self.isle.win_v_target_pid)
                } else { None };
                return match item {
                    ClipRetry::Image(png) => {
                        if win_v { self.close_win_v_clips(); }
                        tasks::copy_image_async(png, self.ctl, paste);
                    }
                    ClipRetry::Text(t) if win_v => {
                        let Some(seq) = tasks::copy_text_seq(&t) else {
                            self.isle.again = Some(ClipRetry::Text(t));
                            return self.isle_failed(Do::Again);
                        };
                        self.close_win_v_clips();
                        if let Some(target) = paste {
                            tasks::send_paste_to(target, seq, self.ctl);
                        } else {
                            self.say(0xE8C8, GREEN, t!("island.copied"), "");
                        }
                    }
                    ClipRetry::Text(t) => self.isle_copy(t, t!("island.copied")),
                };
            }
            Do::ClipDo(k) => {
                let Some((t, kind)) = s.clips.get(k).filter(|c| c.image.is_none()).map(|c| (c.text.trim().to_string(), c.kind)) else { return };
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
                self.invalidate_clip_hits();
                self.isle_preview_hide();
            },
            Do::ClipDel(k) => if k < s.clips.len() { s.clips.remove(k); s.again = None; self.invalidate_clip_hits(); self.isle_preview_hide(); },
            Do::Again => {
                match s.again.take() {
                    Some(ClipRetry::Text(t)) => self.isle_copy(t, t!("island.copied")),
                    Some(ClipRetry::Image(png)) => self.isle_copy_image(png),
                    None => {}
                }
                return;
            }
            Do::ClearClips => { tasks::bump_clip_hist_gen(); s.clips.clear(); s.again = None; self.invalidate_clip_hits(); self.isle_preview_hide(); },
            Do::Shot => { self.offer_save(false); return; }
            Do::Go => {
                let keep = s.keep;
                self.untimer(T_FLASH);
                if let Some(i) = &mut self.island { i.inbox.finish(); }
                let a = self.island.as_mut().and_then(|i| { i.key = false; i.flash.take().or(i.tip.take()) }).and_then(|f| match f.0 { Flash::Msg(_, _, _, _, a) => a, _ => None });
                // 点了展开时的提示：要打开别的窗口就先收起，不挡着
                if let Some(i) = self.island.as_mut().filter(|_| !keep && a.as_ref().is_some_and(|a| !matches!(a, Act::Isle(_)))) { if i.open { (i.open, i.mouse) = (false, None); } }
                self.island_update();
                self.anim();
                if let Some(a) = a { self.run(a); }
                self.isle_next();
                return self.next_toast();
            }
        }
        if d == Do::Watch { self.isle.page = Some(A::Watch); }
        self.isle_beat();
        self.draw_bar();
    }

    /// 只从当前会话匹配本机已有的应用，插件仅指定图标位置。
    fn player_icon(&self) -> Option<ID2D1Bitmap> {
        let source = PlayerSource::current()?;
        if let Some(w) = self.wins.iter().find(|w| source.matches(&w.exe, &w.aumid)) {
            return self.icons.get(&w.key, &w.exe, w.hwnd, 48);
        }
        let target = crate::dock::flat(&self.dock.items).find(|it| source.matches_item(it))
            .map(|it| it.target.clone())
            .or_else(|| tray::live_entries().into_iter().find(|(exe,id)| source.matches(exe,id)).map(|t| t.0))
            .unwrap_or_else(|| format!("shell:AppsFolder\\{}", source.app));
        self.icons.get(&target, &target, 0, 48)
    }

    /// 切到正在播放的应用；它收在托盘里时重新打开
    pub(crate) fn show_player(&mut self) -> bool {
        let Some(source) = PlayerSource::current() else { return false };
        if let Some(h) = self.wins.iter().find(|w| source.matches(&w.exe, &w.aumid)).map(|w| w.hwnd) { self.win_show(h); return true; }
        if let Some((exe,_)) = tray::live_entries().into_iter().find(|(exe,id)| source.matches(exe,id)) {
            if let Some((h,uid)) = tray::target_for(&exe) { self.dock_wake(exe,h,uid); return true; }
        }
        if source.app.contains('!') { tasks::launch(&format!("shell:AppsFolder\\{}", source.app), ""); return true; }
        let it = crate::dock::flat(&self.dock.items).find(|i| source.matches_item(i)).cloned();
        if let Some(it) = it { self.start_app(&it); return true; }
        // 未接管托盘时也可唤起已注册的弥音。只用本地已知 ID，不执行会话提供的路径。
        if media::player_id(&source.app) == "melune-desktop" && tasks::aumid_exe("com.xhd2005.puretone").is_some() {
            tasks::launch(r"shell:AppsFolder\com.xhd2005.puretone", "");
            return true;
        }
        false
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
        if crate::display_power::off() { return; }
        if self.away() { return self.home(|a| a.island_draw()); }
        let full = self.full && !(self.cfg.isle_fullscreen && self.island.as_ref().is_some_and(Island::expanded_or_preview));
        let full_line = full && (self.cfg.isle_fullscreen || behavior::auto_avoid(self.isle_opt("avoid")));
        let indicator = self.indicator();
        let line_box = indicator.size();
        if !full && self.island.as_ref().is_some_and(|i| i.pending_layout.is_some()) { return; }
        let level = self.level;
        let vol = self.accent_fg();
        let header_limit = self.isle_opt("header").min(96) as f32;
        let provider=self.plugins.isle();
        let _owner = crate::raster::owner(provider.map_or("", |p| p.id.as_str()));
        let current = self.plugins.island_frame().map(AsRef::as_ref);
        let (line, quiet) = (self.isle_line(), self.isle_quiet());
        let act = self.stage().0;
        let side = self.isle_side();
        let rest = if line { vec![] } else { self.isle_dots(&side) };
        let pages = if act != A::Drop && self.island.as_ref().is_some_and(|i| i.open || i.moving()) {
            self.pages()
        } else { vec![] };
        let cover_click = self.isle_opt("cover_player") == 1 && provider.is_some_and(|p| p.may("media"));
        let lyrics = self.isle_option("music") == "{lyric}" && provider.is_some_and(|p| p.may("media"));
        let lyric_mode = self.cfg.isle_lyric_progress && lyrics;
        let player_icon = if matches!(act,A::Music(_)) && provider.is_some_and(|p| p.may("media"))
            && current.into_iter().chain(self.island.as_ref().and_then(|i| i.outgoing.as_deref()))
                .any(|f| f.layers.iter().any(|v| v.source == plugin::Resource::MediaSource)) {
            self.player_icon()
        } else { None };
        let logo = self.alert_logo();
        let logos: Vec<_> = if act==A::Notes && provider.is_some_and(|p|p.may("notifications")) {
            self.isle.notes.1.iter().take(6).map(|(n,_)|self.island_logo(n)).collect()
        } else { vec![] };
        let (y, hh) = self.isle_placement();
        let shift = (self.island_offset() * self.scale).round() as i32;
        let bar_bold = self.cfg.bar_bold;
        let els = match act { A::Plug(k) if self.island.as_ref().is_some_and(|i| i.open || i.moving()) => self.isle_els(k).0, _ => vec![] };
        let (g, s, st, plugins, icons) = (&self.g, self.scale, &self.isle, &self.plugins.list, &self.icons);
        let (notch, blend, hid, tall) = (self.notch(), self.isle_opt("blend"), self.bar.hidden(), self.slot_tall());
        let calm = !self.island_motion_ok();
        let clips_scene_ready = self.isle_option("scene") == "1"
            && provider.is_some_and(|p| p.may("island") && !p.js.is_empty() && !p.needs_island_update() && p.err.is_empty());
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
        let clips_frame_expected = big && i.open && act == A::Clips && clips_scene_ready;
        let painted_clips_rev = if clips_frame_expected {
            frame.filter(|f| !f.body.is_empty() || !f.layers.is_empty()).map(|f| f.rev)
        } else {
            None
        };

        if (full && !full_line) || i.cur.0 < 1.0 || (!i.visible() && !i.moving()) {
            i.go = motion::Fade::new();
            i.forget_resources();
            if i.surf.shown.get() { i.surf.show(false); }
            return;
        }
        // 动画途中画布大小固定，避免每帧重建位图；稳定后缩到刚好
        let bub = if i.flash.is_none() && !i.open { rest.len() as f32 * (hh + 6.0) } else { 0.0 };
        let (cw, ch) = if i.moving() { i.canvas } else { i.cur };
        let top_bar = self.cfg.bar_on() && !self.cfg.low();
        let on_bar = !full && top_bar && self.cfg.bar_gap < 1.0;
        let sensor_h = if top_bar { (self.cfg.bar_gap + self.cfg.bar_h * 0.45).clamp(8.0, 20.0) } else { 8.0 };
        let sensor_h = sensor_h.max(line_box.1);
        let outline = !on_bar && indicator.color.is_none() && indicator.opacity.is_none();
        let line_color = |ink: C, hot: bool| indicator.ink(if on_bar {
            C { a: if hot { 0.75 } else { 0.38 }, ..ink }
        } else { rgba(0xFFFFFF, if hot { 0.9 } else { 0.6 }) });
        if full_line || line && !i.moving() {
            if i.frosted { i.surf.glass(None, 0., 0.); }
            let (cw, sensor_h) = if full_line { line_box } else { (cw, sensor_h) };
            // 窗口就是感应区：比线大一圈，鼠标靠近就算；没有顶栏时矮一些，少挡下面窗口的标题栏
            let (zw, zh) = (cw + cw.min(120.), sensor_h);
            let (pw, ph) = ((zw * s).round() as i32, (zh * s).round() as i32);
            i.surf.place(self.screen.left + (self.screen.right - self.screen.left - pw) / 2 + shift, self.screen.top, pw, ph.max(tall));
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
                if !i.passing { g.fill(R::new(0.0, 0.0, zw, zh), 0.0, rgba(if g.lit() { 0 } else { 0xFFFFFF }, 0.01)); }
                if let Some(f)=shell.filter(|f|!full && indicator.color.is_none() && !f.sensor.is_empty()) {
                    let q=R::new((zw-cw)/2.,0.,cw,line_box.1);
                    g.ink.set(if on_bar {self.bar.ink}else{1});
                    crate::canvas::draw(g,q,1.,s,&f.sensor,|_,_|None);
                    g.ink.set(0);
                    return;
                }
                let radius = indicator.stroke / 2.;
                let q = R::new((zw - indicator.width) / 2., line_box.1 / 2. - radius, indicator.width, indicator.stroke);
                if outline { g.fill(q.inset(-0.8), radius + 0.8, rgba(0, 0.28)); }
                g.fill(q, radius, line_color(ink, hot));
            });
            i.go = motion::Fade::new();
            i.forget_resources();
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
        let compact_scale = if side.is_empty() { slot_scale(act, hh, lyrics) } else { 1. };
        let pairs = motion::Pair::iter(small.filter(|_|!quiet && !protected && !matches!(act,A::Plug(_))),expanded,compact_scale);
        let shared = pairs.clone().next().is_some();
        let album = pairs.clone().find(|pair| pair.small.source == plugin::Resource::Artwork);
        let badge = |v: &plugin::Visual| big && v.source == plugin::Resource::MediaSource
            && album.is_some() && !pairs.clone().any(|pair| pair.contains(v));
        // 四周留给两肩和投影
        const SIDE: f32 = 24.0;
        // 悬浮的胶囊：窗口仍从屏幕上沿开始，上面那条空隙也归岛管
        let off = if notch { 0 } else { (y * s).round() as i32 - (2.0 * s) as i32 };
        let lead = off.max(0) as f32 / s;
        let (w, h) = (cw + 2.0 * (SIDE + bub), ch + 18.0 + lead);
        let (pw, ph) = ((w * s).round() as i32, (h * s).round() as i32);
        let grew = pw > i.surf.w || ph.max(tall) > i.surf.h;
        i.surf.place(self.screen.left + (self.screen.right - self.screen.left - pw) / 2 + shift, self.screen.top + off.min(0), pw, ph.max(tall));
        let r = R::new((w - i.cur.0) / 2.0, if notch { 0.0 } else { 2.0 + lead }, i.cur.0, i.cur.1);
        let rad = if notch { (r.h * 0.42).min(13.0 + 15.0 * p) } else { (r.h / 2.0).min(30.0) };
        let rad = match (small.and_then(|f|f.radius),expanded.and_then(|f|f.radius)) {
            (Some(a), Some(b)) => (a + (b-a)*p).min(r.h/2.),
            _ => frame.and_then(|f| f.radius).map_or(rad, |n| n.min(r.h/2.0))
        };
        // JS 回帧前可能仍在画上一页，缩略图和数字键必须指向同一份快照。
        let clip_snapshot = painted_clips_rev.and_then(|rev| {
            snapshot_for_rev(&st.clip_snapshots, rev).or_else(|| st.rendered_clips.filter(|s| s.rev == rev))
        });
        let images = clip_snapshot.map(|snap| snap.images(&st.clips));
        let clip_page = images.as_ref().map_or(&[][..], |images| &images[..]);
        i.resources.refresh(g,provider,frame,clip_page);
        let resources = &i.resources;
        let (white, dim, faint) = (rgba(0xFFFFFF, 1.0), rgba(0xFFFFFF, 0.6), rgba(0xFFFFFF, 0.18));
        let color = |f:&plugin::Frame| rgba(f.bg.unwrap_or(0),f.opacity.unwrap_or(if f.bg.is_some(){0.98}else{0.97}));
        let base = match (small,expanded) {
            (Some(a),Some(b))=>mix(color(a),color(b),p),
            _=>frame.or(old).map_or(rgba(0,0.97),color)
        };
        let soft = small.or(expanded).is_none_or(|f|f.bg.is_none() || f.blend)
            && top_bar && !hid && match blend { 1 => false, 2 => true, _ => self.bar.plate };
        let dk = if i.flash.is_some() { 1.0 }
            else if let Some(m)=spec { (0.5 + (p-split)/m.blend).clamp(0.,1.) }
            else { (p/0.22).min(1.) };
        g.ink.set(self.bar.ink);
        let (ink, ink2, groove, lit) = (g.fg(), g.fg2(), g.track(), g.lit());
        g.ink.set(0);
        let base = if soft { mix(groove, base, dk) } else { base };
        let rim = if soft { dk } else { 1.0 };
        let soft = soft && dk < 0.5;
        let (white, dim, faint) = if soft { (ink, ink2, groove) } else { (white, dim, faint) };
        let vol = if soft && !lit { g.accent } else { vol };
        let beat_color = std::cell::Cell::new(vol);
        let mouse = i.mouse;
        let mut hits: Vec<(R, Do)> = vec![];
        let mut acts: Vec<(String, Act)> = vec![];
        let eq = std::cell::Cell::new(None);
        let live = i.live && !i.moving();
        if interactive || !big || !i.open || !matches!(act, A::Music(_)) { i.released_seek = None; }
        let preview = i.seek_fraction().or(i.released_seek);
        // 只有一处能每帧跳动，并排时其余的停在这一刻
        let beats = |g: &Gfx, q: R, color: C| {
            let first = eq.get().is_none();
            if first { eq.set(Some(q)); beat_color.set(color); }
            if !live || !first { bars(g, q, &level, color); }
        };
        let pic = |file:&str,sz| {
            let p=provider?;
            panel::pic_file(&p.id,&p.dir,file).and_then(|path|icons.pic(&path.to_string_lossy(),sz))
        };
        // 音量变化不必等插件返回新帧。只有音量页可以使用这两个原生图层。
        let audio = self.st.vol;
        let visual = |g:&Gfx, a, v:&plugin::Visual, q:R, radius| {
            if let Some(owner)=provider {
                if a == A::Sound && owner.may("audio") {
                    let (value, muted) = audio.unwrap_or_default();
                    match v.source {
                        plugin::Resource::Volume => {
                            g.fill(q, q.h / 2., rgba(0xffffff, 0.2));
                            let w = q.w * if muted { 0. } else { value };
                            if w > 0. { g.fill(R {w, ..q}, w.min(q.h) / 2., vol); }
                            return;
                        }
                        plugin::Resource::VolumePercent => {
                            g.text(&format!("{}%", (value * 100.).round() as u32), q, 12., false, Al::R, white);
                            return;
                        }
                        _ => {}
                    }
                }
                if v.source == plugin::Resource::MediaSource && matches!(a, A::Music(_)) && owner.may("media") {
                    if let Some(icon) = &player_icon {
                        g.image_round(icon, q, q.w / 4.);
                    }
                    return;
                }
                let color = v.color.map_or(vol, |c| rgba(c, 1.));
                resources.paint(g,owner,a,v,q,radius,s,&logos,clip_page,|g,q| beats(g,q,color),pic);
            }
        };
        let mut compact_words = false;
        let mut part = |g:&Gfx, a:A, r:R, k:f32, slot:Option<&plugin::Part>, dot:bool| {
            let Some(slot)=slot else {return false};
            g.ink.set(if soft && !lit {2}else{1});
            let lyric = if !dot && lyric_mode && matches!(a, A::Music(_)) {
                chrome::compact_lyric(g, r, k, s, slot, vol, pic)
            } else { None };
            if let Some(animate) = lyric {
                compact_words |= animate;
            } else {
                crate::canvas::draw(g,r,k,s,&slot.draw,pic);
            }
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
        let decor = i.inbox.decor();
        // 两套内容此消彼长：先淡出收起时的，再淡入展开后的
        let show = if !i.moving() { 1.0 }
            else if quiet && !big { 0.0 }
            else { motion::opacity(p,split) };
        // 细线的感应区比笔画高。由当前弹簧高度推导轮廓，
        // 中途反向也能沿同一条曲线回去，停稳换画布时不改变笔画。
        let k = if i.line_motion && i.moving() {
            let t = ((i.cur.1 - line_box.1) / (hh - line_box.1).max(1.0)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        } else { 1.0 };
        let lerp = |a: f32, b: f32| a + (b - a) * k;
        let shape = if k < 1.0 {
            let width = lerp(indicator.width, r.w).min(w);
            R::new((w - width) / 2.0, lerp((line_box.1 - indicator.stroke) / 2. - off.min(0) as f32 / s, r.y), width, lerp(indicator.stroke, r.h))
        } else { r };
        let base = if k < 1.0 { mix(line_color(ink, mouse.is_some()), base, k) } else { base };
        // 贴顶刘海只在收为细线时收起两肩。融入顶栏时保留贴顶轮廓，悬浮胶囊仍渐变到全圆角。
        let neck = lerp(-shape.h / 2.0, 7.0 + 9.0 * p);
        let corner = if notch { k } else { k * rim };
        let show = show * k;
        // 展开的内容始终按最终大小排版，形状长到哪里就露出哪里
        let bounds = r;
        let r = if big {
            let left = if shared { r.x } else { (w - i.full.0) / 2.0 };
            R::new(left, r.y - motion::lift(p, split) * spec.map_or(10., |m|m.lift), i.full.0, i.full.1)
        } else { pairs.clone().find_map(|pair|pair.anchor(r,p)).unwrap_or(r) };
        let words = big && i.open && matches!(act, A::Music(_)) && provider.is_some_and(|p| p.may("media"))
            && frame.is_some_and(|f| f.layers.iter().any(|l| l.source == plugin::Resource::Words));
        let cache = !crate::raster::active() && big && (i.moving() || i.go.active() || words) && !matches!(act,A::Plug(_));
        let height = r.h - HEAD - header - if tip.is_some() { TIP } else { 0. };
        let layer = surface::MotionLayer::prepare(&mut i.motion_layer,g,frame.filter(|_|cache),r.w,height,header,s).cloned();
        let rad = shape.h / 2.0 * (1.0 - corner) + rad.min(shape.h / 2.0) * corner;
        if i.frosted {
            // 刘海的上角在屏幕外裁掉，细线与胶囊间过渡时同步淡出模糊层。
            let extra = if notch { rad * k } else { 0. };
            let plate = R::new(shape.x, shape.y - extra, shape.w, shape.h + extra);
            i.surf.glass((k > 0. && base.a > 0.).then_some(plate), rad, g.blur * k);
        }
        let presented = i.surf.try_draw_in(g, 255, None, |g| {
            let notch = notch && k > 0.0;
            if k < 1.0 {
                let span = (line_box.0 + line_box.0.min(120.)).min(w);
                g.fill(R::new((w - span) / 2.0, 0.0, span, sensor_h), 0.0, rgba(if lit { 0 } else { 0xFFFFFF }, 0.01));
                if outline { g.fill(shape.inset(-0.8), rad + 0.8, rgba(0, 0.28 * (1.0 - k))); }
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
                // 分层窗口中完全透明的像素会穿透，保留最低可命中的透明度。
                g.path(&path, C { a: base.a.max(1. / 255.), ..base });
                if let Some(f) = frame.filter(|f| !f.draw.is_empty()) {
                    g.layer(shape,&path,show);
                    crate::canvas::draw(g,shape,1.0,s,&f.draw,|_,_|None);
                    g.unlayer();
                }
                if rim > 0.0 { g.line_path(&o, rgba(0xFFFFFF, (if notch { 0.09 } else { 0.12 }) * k * rim), 1.0); }
            }
            // 其他活动
            if bub > 0.0 && !i.moving() {
                let hh = if notch { hh - 6.0 } else { hh };
                for (k, a) in rest.iter().enumerate() {
                    let q = R::new(r.x + r.w + if notch { 12.0 } else { 6.0 } + k as f32 * (hh + 6.0), if notch { 3.0 } else { r.y }, hh, hh);
                    catch(q);
                    g.fill(q, hh / 2.0, base);
                    if !soft { g.stroke(q.inset(0.5), hh / 2.0 - 0.5, rgba(0xFFFFFF, 0.12), 1.0); }
                    if !part(g,*a,q,hh/24.,shell.and_then(|f|f.dots.get(k)),true) {
                        g.glyph(0xEA86,q,hh*0.48,dim);
                    }
                    hits.push((R::new(q.x, 0.0, q.w, q.y + q.h), Do::Page(*a)));
                }
            }
            let fade = show < 1.0 || i.moving() || turn < 1.0;
            if fade { g.layer(shape, &path, show * turn); } else { g.clip(Some(shape)); }
            let x = r.x + 18.0;
            if let Some(f) = flash {
                if crate::capture_offer::picture(f) {
                    self.offer.paint(g, r);
                    hits.push((r, Do::Shot));
                } else {
                    let content = decor.paint(g,r,false,vol,&mut hits);
                    if f.paint(g,content,s,shell.and_then(|f|f.alert.as_ref()),logo.as_ref()) {hits.push((content,Do::Go));}
                }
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
                        let _page = crate::raster::owner(&p.id);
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
                            let mut drawn_controls: Vec<(R, Do)> = Vec::new();
                            for c in f.controls.iter().filter(|c| interactive || preview.is_some() && c.bind == "seek" || c.bind == "volume") {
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
                                if let (Do::Seek, Some(p)) = (d, preview) {
                                    surface::draw_seek(g, &f.body, c.rect, q, p, base, vol);
                                }
                                drawn_controls.push((q, d));
                            }
                            let top_over = if interactive { drawn_controls.iter().rposition(|(q, _)| over(*q)) } else { None };
                            for (idx, (q, d)) in drawn_controls.into_iter().enumerate() {
                                // 沿用旧画面预览进度，不恢复旧按钮的点击区域。
                                if top_over == Some(idx) {
                                    let (rad, tint) = if matches!(d, Do::Clip(_)) { (11., rgba(0xFFFFFF, 0.10)) } else { (8., faint) };
                                    g.fill(q, rad, tint);
                                } else if d == Do::Vol && (i.slide.is_some() || (!interactive && over(q))) {
                                    g.fill(q, 8., faint);
                                }
                                if interactive { hits.push((q, d)); }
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
                            } else if frame.is_none() {
                                g.text(t!("panel.loading"), region, 14., false, Al::C, dim);
                            }
                        }
                    }
                }
                // 展开时的提示：在最下面一行，点了和收起时的提示一样
                if let Some(f) = tip {
                    let q = R::new(r.x + 12.0, r.y + r.h - TIP, r.w - 24.0, TIP - 8.0);
                    if crate::capture_offer::picture(f) {
                        self.offer.paint(g, q);
                        hits.push((q, Do::Shot));
                    } else {
                        let content = decor.paint(g,q,true,vol,&mut hits);
                        if f.paint(g,content,s,shell.and_then(|f|f.alert.as_ref()),logo.as_ref()) {
                            if over(content) {g.fill(content,12.,faint);}
                            hits.push((content,Do::Go));
                        }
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
                            let _compact = crate::raster::owner(&p.id);
                            crate::canvas::draw(g, cr, ck, s / ck, p.isle_draw(), |f, sz| crate::panel::pic_file(&p.id, &p.dir, f).and_then(|path| icons.pic(&path.to_string_lossy(), sz)));
                            g.ink.set(0);
                            continue;
                        }
                    }
                    let slot = shell.and_then(|f|f.parts.get(n));
                    let k = slot_scale(act, hh, lyrics);
                    if cover_click && matches!(act, A::Music(_)) && !i.open && !i.moving() {
                        // 单项封面参与共享动画，并排时由各个槽位独立绘制。
                        let layers = if side.is_empty() { frame.map(|f| &f.layers) } else { slot.map(|s| &s.layers) };
                        if let Some(q) = layers.and_then(|ls| ls.iter().find(|v| v.source == plugin::Resource::Artwork))
                            .and_then(|v| chrome::region(r, v.rect, k)) {
                            hits.push((q, Do::Player));
                        }
                    }
                    if part(g,act,r,k,slot,false) {continue;}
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
                let k = if big { 1. } else { compact_scale };
                for v in &f.layers {
                    if badge(v) || pairs.clone().any(|pair|pair.contains(v)) {continue;}
                    if let Some(q)=chrome::region(r,v.rect,k) {visual(g,act,v,q,v.radius*k);}
                }
            }
            if fade { g.unlayer(); } else { g.clip(None); }
            if shared {
                g.layer(shape,&path,turn);
                for pair in pairs.clone() {
                    let (q,radius)=pair.at(bounds,p);
                    visual(g,act,pair.small,q,radius);
                }
                g.unlayer();
                // 播放器角标位于共享封面上层，随展开内容一起淡入，不能被封面盖到动画结束。
                if let Some(album) = album.as_ref().filter(|_| big && show > 0. && !protected) {
                    for v in frame.into_iter().flat_map(|f| &f.layers).filter(|v| badge(v)) {
                        if let Some(q) = album.overlay(bounds, p, v.rect).or_else(|| chrome::region(r, v.rect, 1.)) {
                            g.layer(shape, &path, show * turn);
                            visual(g, act, v, q, v.radius);
                            g.unlayer();
                        }
                    }
                }
            }
        });
        drop(pairs);
        if i.moving() && (!i.open || !interactive) { hits.clear(); acts.clear(); }
        if presented { (i.hits, i.acts) = (hits, acts); }
        // Keep the meter subscription while resizing. The overlay itself is suppressed by beat_tick.
        if !i.moving() {
            let changed = i.eq.is_some() != eq.get().is_some();
            i.eq = eq.get();
            i.beat_c = beat_color.get();
            if changed { self.anim(); }
        }
        if grew { self.island_grew(); }
        // 仅在歌词可见时刷新岛内的演唱进度，不触发 JS、Dock 或顶栏刷新。
        if (compact_words && !calm)
            || (words && media::get(|n| n.playing && n.word_progress().is_some()).unwrap_or(false)) {
            self.timer(T_WORDS, 33);
        }
        if presented {
            if painted_clips_rev.is_some() {
                self.isle.rendered_clips = clip_snapshot;
                self.isle.clips_presented = true;
            } else if clips_frame_expected {
                self.isle.rendered_clips = None;
            } else {
                self.isle.rendered_clips = None;
                self.isle.clips_presented = false;
            }
            if let Some(snap) = self.isle.rendered_clips {
                crate::winkey::set_winv_snapshot(snap.ids, snap.count);
            } else if clips_frame_expected && self.isle.clips_presented {
                // 已呈现过的剪贴板场景退化为空帧或未知快照时发布 0 条有效快照，使钩子捕获 OutOfRange 而非 NotRendered，避免盲粘新帧
                crate::winkey::set_winv_snapshot([0; 6], 0);
            } else {
                crate::winkey::clear_winv_snapshot();
            }
        }
        self.sync_hover_clip_preview();
    }
    /// 黑底上的强调色：太暗时提亮
    pub fn accent_fg(&self) -> C {
        island_accent(self.g.accent)
    }

    // ---------- 鼠标 ----------

    pub fn island_down(&mut self, b: u8, x: i32, y: i32) {
        // 岛不抢焦点，点回岛上不会让菜单失焦。右键留给 island_up 切换菜单。
        if b != 1 && matches!(self.pop, Some(popup::Popup { kind: popup::Kind::Menu(_), .. })) { self.close_pop(); }
        // 按下到松开之间别让悬停展开，否则松开可能点到刚出现的页签。
        if b == 0 && self.island.as_ref().is_some_and(|i| !i.open && i.over.is_none()) { self.untimer(T_ISLE); }
        let Some(i) = &mut self.island else { return };
        let m = i.surf.to_logical(x, y);
        if let Some((q, _)) = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && h.1 == Do::Vol) {
            let k = seek_at(*q, m.0);
            i.mouse = Some(m);
            i.slide = Some(*q);
            unsafe { SetCapture(i.surf.hwnd); }
            return self.isle_vol(k);
        }
        if let Some((q, _)) = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && h.1 == Do::Seek) {
            i.mouse = Some(m);
            i.drag = Some(*q);
            unsafe { SetCapture(i.surf.hwnd); }
            self.island_draw();
            return;
        }
        i.grab = i.hits.iter().rfind(|h| h.0.has(m.0, m.1)).filter(|h| b == 0 && matches!(h.1, Do::File(_) | Do::CopyFiles | Do::Shot)).map(|h| (x, y, h.1));
    }
    /// 音量条拖到了哪里
    fn isle_vol(&mut self, v: f32) {
        let old = self.st.vol;
        if let Some(a) = &self.audio { a.set(v); self.st.vol = a.get(); }
        if old != self.st.vol { self.plugins.tell("volume", Some("audio"), "{}"); }
        let live = self.island.as_ref().is_some_and(|i| i.slide.is_some())
            && self.plugins.island_frame().is_some_and(|f| f.layers.iter().any(|l| l.source == plugin::Resource::Volume));
        if live && old.map(|v|v.1) == self.st.vol.map(|v|v.1) { self.island_draw(); }
        else { self.island_update(); }
        self.dirty_bars();
    }
    pub fn island_move(&mut self, x: i32, y: i32) {
        let on_clips = self.stage().0 == A::Clips;
        let frame_pending = self.plugins.isle().is_some_and(|p| !p.js.is_empty())
            && !self.plugins.island_frame().is_some_and(|f| f.rev == self.plugins.island_rev);
        let Some(i) = &mut self.island else { return };
        if i.passing { return; }
        if let Some(q) = i.slide {
            let m = i.surf.to_logical(x, y);
            i.mouse = Some(m);
            return self.isle_vol(seek_at(q, m.0));
        }
        if i.drag.is_some() {
            i.mouse = Some(i.surf.to_logical(x, y));
            self.island_draw();
            return;
        }
        // 按住文件拖出去：交给系统的拖放，可以放进文件夹、聊天窗口、网页
        if let Some((gx, gy, d)) = i.grab {
            if (x - gx).abs() + (y - gy).abs() > 8 {
                i.grab = None;
                if d == Do::Shot { return self.offer_save(true); }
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
        // 剪贴板图片卡悬停 180ms 弹出岛下大图预览；过渡空点击区刷新期间保留悬停身份等待新帧复核
        let keep_transitional_hover = frame_pending && i.hits.is_empty() && i.hover_clip_id.is_some();
        let over_img = if keep_transitional_hover {
            i.hover_clip_id
        } else if i.open && !i.moving() && on_clips {
            match hit {
                Some(Do::Clip(k)) => self.isle.clips.get(k).filter(|c| c.image.is_some()).map(|c| c.id),
                _ => None,
            }
        } else { None };
        let preview_changed = i.hover_clip_id != over_img;
        let preview_shown = i.preview.as_ref().is_some_and(|s| s.shown.get());
        if preview_changed {
            i.hover_clip_id = over_img;
            if over_img.is_some() {
                i.preview_pending_id = None;
            }
        }
        // 圆点只响应点击。从圆点移回胶囊时重新计时，胶囊内移动不推迟展开。
        let enter = !i.open && (first || i.dot(was)) && !i.dot(hit);
        let returned = first && i.open && i.over.is_none();
        let motion = i.motion;
        self.hold_notice();
        let line = enter && self.isle_line();
        if preview_changed {
            if over_img.is_some() {
                tasks::cancel_preview_decode();
                if preview_shown { self.isle_preview_show(); } else { self.timer(T_ISLE_PREVIEW, 180); }
            } else {
                self.isle_preview_hide();
            }
        }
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
        self.isle_preview_hide();
        let Some(i) = &mut self.island else { return };
        if i.drag.is_some() || i.slide.is_some() { return; }
        i.mouse = None;
        let leave = i.motion.leave;
        self.hold_notice();
        self.timer(T_ISLE, leave);
        if self.isle_line() { self.island_draw(); }
    }
    /// 停留 → 展开；离开 → 收起
    pub fn island_settle(&mut self) {
        let (line, press) = (self.isle_line(), self.isle_opt("press"));
        let click_only = press == 1 && (self.full || !line || self.isle_opt("context") == 1);
        let Some(i) = &mut self.island else { return };
        if self.full && i.passing { return; }
        if i.flash.as_ref().is_some_and(|(f,_)| crate::capture_offer::picture(f)) { return; }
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
        // 固定展开、Win+V 会话态、菜单打开或正在拖动滑块时不自动因鼠标离开而收起
        if i.open && (self.isle.keep || self.isle.win_v_mode || i.drag.is_some() || i.slide.is_some()
            || matches!(self.pop, Some(popup::Popup { kind: popup::Kind::Menu(_), .. }))) { return; }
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
                if i.key || i.inbox.active() { i.flash = t; }
                (self.isle.ask, self.isle.leaf) = (None, 0);
            }
            // 收起后回到最要紧的活动，不停在工具页
            if !over && self.isle.page.is_some_and(|a| self.isle.lead.is_some() || matches!(a, A::Tools | A::Clips | A::Weather | A::Notes | A::Shelf | A::Sound | A::Past) || self.minor(a)) { self.isle.page = None; }
            if !over { self.isle_preview_hide(); }
            self.island_update();
            self.anim();
            self.isle_show();
        }
        if let Some(i) = self.island.as_ref().filter(|i| over && i.mouse.is_none()) { self.timer(T_ISLE, i.motion.leave); }
    }
    /// 滚轮切换活动
    pub fn island_wheel(&mut self, d: i32) {
        if self.island.as_ref().is_some_and(|i| i.slide.is_some() || i.drag.is_some()) { return; }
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
        let (vol, track) = (i.slide.take(), i.drag.take());
        if vol.is_some() || track.is_some() {
            unsafe { let _ = ReleaseCapture(); }
            if let Some(q) = track {
                let m = i.surf.to_logical(x, y);
                i.mouse = Some(m);
                let fraction = seek_at(q, m.0);
                i.released_seek = Some(fraction);
                media::seek(fraction as f64);
                self.island_update();
                self.anim();
            } else if let Some(q) = vol {
                let m = i.surf.to_logical(x, y);
                i.mouse = Some(m);
                self.isle_vol(seek_at(q, m.0));
            }
            self.timer(T_ISLE, 450);
            return self.isle_next();
        }
        let m = i.surf.to_logical(x, y);
        let hit = i.hit(m);
        match (b, hit) {
            (0, None) if !i.open && i.inbox.active() => self.isle_do(Do::Inbox),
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
    fn narrow_bars_scale_only_the_two_line_music_slot() {
        for h in [24., 25., 26., 27., 28., 30., 32.] {
            let k = slot_scale(A::Music(0), h, true);
            assert_eq!(h / k, h.max(28.));
            assert_eq!(slot_scale(A::Music(0), h, false), 1.);
            assert_eq!(slot_scale(A::Timer, h, true), 1.);
        }
        let c = config::Opts { bar_h: 30., bar_gap: 4., ..Default::default() };
        assert_eq!(compact_placement(&c, true, || true), (0., 34.));
        assert_eq!(compact_placement(&c, false, || true), (3., 32.));
        let low = config::Opts { bar_pos: 1, ..c };
        assert_eq!(compact_placement(&low, false, || true), (6., 32.));
    }

    #[test]
    fn seek_tracks_both_directions_and_clamps_outside_the_bar() {
        let track = R::new(102., 40., 320., 25.);
        assert_eq!(seek_at(track, 342.), 0.75);
        assert_eq!(seek_at(track, 182.), 0.25);
        assert_eq!(seek_at(track, -1.), 0.);
        assert_eq!(seek_at(track, 500.), 1.);
    }
    #[test]
    fn picks_what_fits_beside() {
        // 主活动总在，顺序不变；放不下的跳过，后面窄的还能放
        assert_eq!(beside(&[(100.0, true), (100.0, false), (100.0, false)], 500.0, 4), [0, 1, 2]);
        assert_eq!(beside(&[(100.0, false), (100.0, true)], 150.0, 4), [1]);
        assert_eq!(beside(&[(100.0, true), (300.0, false), (50.0, false)], 200.0, 4), [0, 2]);
        assert_eq!(beside(&[(10.0, false), (10.0, false), (10.0, false), (10.0, true)], 500.0, 3), [0, 1, 3]);
    }
    #[test]
    fn horizontal_position_respects_screen_edges() {
        assert_eq!(horizontal_offset(0, 1280., 520., 200.), 0.);
        assert_eq!(horizontal_offset(-100, 1280., 520., 200.), -356.);
        assert_eq!(horizontal_offset(75, 1280., 520., 200.), 267.);
        assert_eq!(horizontal_offset(900, 1280., 520., 200.), 356.);
        assert_eq!(horizontal_offset(-100, 480., 520., 200.), 0.);
        assert_eq!(horizontal_offset(75, 1280., 520., 560.), 267.);
        assert_eq!(horizontal_offset(-100, 1280., 520., 960.), -136.);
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
        for t in [0., 4., 59., 60., 599., 600., 610., 611., 612., 3599.] {
            assert_eq!(time_sample(t), "88:88");
        }
        assert_eq!(time_sample(3600.), time_sample(35999.));
        assert_eq!(lyric_width(0, 1280., || 222.), 222.);
        assert_eq!(lyric_width(550, 1280., || panic!()), 550.);
        assert_eq!(lyric_width(9999, 800., || panic!()), 752.);
        assert_eq!(base_name("C:\\a\\b.txt"), "b.txt");
        let mut s = Isle { timer: Some((Instant::now() + std::time::Duration::from_secs(60), 60.0, None)), ..Default::default() };
        assert!(s.running() && s.left().unwrap() > 59.0);
        s.timer.as_mut().unwrap().2 = Some(12.0);
        assert!(!s.running() && s.left() == Some(12.0));
    }
    #[test]
    fn clip_image_dedup_and_memory_budget_preserve_pins() {
        let mk = |hash: u64, bytes: usize, fill: u8| {
            Clip::from_image(tasks::ClipImg {
                hash,
                w: 800,
                h: 600,
                png: std::sync::Arc::new(vec![fill; bytes]),
                thumb_w: 16,
                thumb_h: 12,
                thumb_px: std::sync::Arc::new(vec![0u8; 16 * 12 * 4]),
            })
        };
        // 两张同尺寸图片顺序改变时，旧画面仍显示原图。已移除的图片不替换为新条目。
        let a = mk(11, 10, 1);
        let b = mk(12, 10, 2);
        let page = ClipPageSnapshot { rev: 7, ids: [a.id, b.id, 0, 0, 0, 0], count: 2 };
        let mut reordered = vec![b, a];
        assert_eq!(page.images(&reordered)[0].unwrap().hash, 11);
        reordered.pop();
        assert!(page.images(&reordered)[0].is_none());

        // 较早的 A 取消固定后在 B 前面，超预算仍优先淘汰 A。
        let mut unpinned = vec![mk(1, 13 << 20, 1), mk(2, 13 << 20, 2)];
        push_clip(&mut unpinned, Clip::new("after".into()));
        assert_eq!(unpinned.len(), 2);
        assert_eq!(unpinned[1].image.as_ref().unwrap().hash, 2);
        drop(unpinned);

        let mut v = vec![];
        push_clip(&mut v, mk(1, 10 << 20, 1));
        v[0].pin = true;
        push_clip(&mut v, mk(2, 10 << 20, 2));
        push_clip(&mut v, mk(3, 10 << 20, 3));
        // 总计 30 MB > 24 MB：固定项 #1 与刚加入的 #3 保留，最旧未固定项 #2 被淘汰
        assert_eq!(v.len(), 2);
        assert!(v[0].pin && v[0].image.as_ref().unwrap().hash == 1);
        assert_eq!(v[1].image.as_ref().unwrap().hash, 3);
        // 再次复制相同内容 #1：去重且保留固定状态
        push_clip(&mut v, mk(1, 10 << 20, 1));
        assert_eq!(v.len(), 2);
        assert!(v[0].pin && v[0].image.as_ref().unwrap().hash == 1);
        // 相同缩略图哈希但不同 PNG 字节：绝不误去重覆盖已固定图片
        push_clip(&mut v, mk(1, 2 << 20, 9));
        assert_eq!(v.len(), 3);
        assert!(v[0].pin && v[0].image.as_ref().unwrap().png[0] == 1);
        assert!(!v[1].pin && v[1].image.as_ref().unwrap().png[0] == 9);
    }
    #[test]
    fn clip_capture_order_preserved_when_async_image_arrives_late() {
        let mk_img = |hash: u64, order: u64| {
            Clip::from_image_ordered(
                tasks::ClipImg {
                    hash,
                    w: 120,
                    h: 80,
                    png: std::sync::Arc::new(vec![hash as u8; 64]),
                    thumb_w: 12,
                    thumb_h: 8,
                    thumb_px: std::sync::Arc::new(vec![0u8; 12 * 8 * 4]),
                },
                order,
            )
        };
        let mut v = vec![];
        push_clip(&mut v, Clip::new_ordered("pinned".into(), 1));
        v[0].pin = true;
        push_clip(&mut v, Clip::new_ordered("newer text".into(), 11));
        push_clip(&mut v, mk_img(42, 10));
        assert_eq!(v.len(), 3);
        assert!(v[0].pin && v[0].text == "pinned");
        assert_eq!(v[1].text, "newer text");
        assert_eq!(v[2].image.as_ref().unwrap().hash, 42);
        push_clip(&mut v, mk_img(99, 12));
        assert_eq!(v[0].text, "pinned");
        assert_eq!(v[1].image.as_ref().unwrap().hash, 99);
        assert_eq!(v[2].text, "newer text");
        assert_eq!(v[3].image.as_ref().unwrap().hash, 42);
    }

    #[test]
    fn preview_image_preserves_aspect_ratio_without_upscaling() {
        assert_eq!(preview_image_size(3200, 100), (320.0, 10.0));
        let (tw, th) = preview_image_size(3200, 1);
        assert!((tw - 320.0).abs() < 1e-4 && (th - 0.1).abs() < 1e-4);
        assert_eq!(preview_image_size(8, 8), (8.0, 8.0));
        assert_eq!(preview_image_size(640, 400), (320.0, 200.0));
    }

    #[test]
    fn legacy_island_plugin_without_hist_img_disables_image_history() {
        let legacy = crate::plugin::Plugin::parse_in(
            "zh",
            "legacy-isle",
            std::path::PathBuf::new(),
            "name=岛\napi=11\nprovides=island-host\nflash_hist=1\n".into(),
            &[],
        );
        let opts = legacy.ext.island.as_ref().unwrap();
        assert!(opts.enabled("hist"));
        assert!(!opts.enabled("hist_img"));
        assert!(!(opts.enabled("hist") && opts.enabled("hist_img")));

        let opt_in = crate::plugin::Plugin::parse_in(
            "zh",
            "optin-isle",
            std::path::PathBuf::new(),
            "name=岛\napi=11\nprovides=island-host\nflash_hist=1\nflash_hist_img=1\n".into(),
            &[],
        );
        let opts2 = opt_in.ext.island.as_ref().unwrap();
        assert!(opts2.enabled("hist") && opts2.enabled("hist_img"));
    }

    #[test]
    fn win_v_respects_explicit_hotkeys_and_fullscreen() {
        assert!(win_v_allowed(true, false, false));
        assert!(!win_v_allowed(false, false, false));
        assert!(!win_v_allowed(true, true, false));
        assert!(!win_v_allowed(true, false, true));
    }

    #[test]
    fn win_v_pending_pick_locks_visible_frame_clip_id() {
        let mut snaps = std::collections::VecDeque::new();
        let rev10 = ClipPageSnapshot { rev: 10, ids: [101, 102, 0, 0, 0, 0], count: 2 };
        push_clip_snapshot(&mut snaps, rev10);
        push_clip_snapshot(&mut snaps, ClipPageSnapshot { rev: 11, ids: [999, 101, 102, 0, 0, 0], count: 3 });
        // 旧帧 rev=10 仍在屏时按 1，应锁定该帧条目 ID 101 而非新帧槽位 0 (999)
        assert_eq!(pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 0), Some(WinVPendingPick::ClipId(101)));
        assert_eq!(pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 2), None);
        // 已有帧在屏但快照不可用时必须放弃，不能盲选新帧槽位
        assert_eq!(pending_pick_for_slot(VisibleClipsState::UnknownFrame, 0), None);
        // 首帧尚未到达时缓冲槽位号
        assert_eq!(pending_pick_for_slot(VisibleClipsState::NotYetRendered, 1), Some(WinVPendingPick::Slot(1)));
        // 队列超过 8 帧后旧快照被淘汰，但独立保存的 rendered_clips 仍锁定条目 101
        for rev in 12..=20 {
            push_clip_snapshot(&mut snaps, ClipPageSnapshot { rev, ids: [rev, 0, 0, 0, 0, 0], count: 1 });
        }
        assert_eq!(snaps.len(), 8);
        assert_eq!(snapshot_for_rev(&snaps, 10), None);
        assert_eq!(pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 0), Some(WinVPendingPick::ClipId(101)));
        assert_eq!(snapshot_for_rev(&snaps, 20).map(|s| s.ids[0]), Some(20));
        // 延迟回帧 + 新条目插队回归：rev=10 在屏仍为 [A=101, B=102]，新复制 C=202 插入首位后产生 rev=21；
        // 按下数字 1 时锁定的 pending 必须命中条目 A (101) 在新数组里的索引 1，绝不粘贴新插入的 C (202)
        let clips_after_insert = [202u64, 101u64, 102u64];
        let picked = pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 0);
        assert_eq!(picked, Some(WinVPendingPick::ClipId(101)));
        let idx = match picked {
            Some(WinVPendingPick::ClipId(want)) => clips_after_insert.iter().position(|id| *id == want),
            _ => None,
        };
        assert_eq!(idx, Some(1));
        // 延迟回帧期间连按两键或后续越界键不得覆盖或清空首个已接受的 pending 选择
        let mut pending: Option<WinVPendingPick> = None;
        if pending.is_none() {
            pending = pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 0);
        }
        assert_eq!(pending, Some(WinVPendingPick::ClipId(101)));
        if pending.is_none() {
            pending = pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 1);
        }
        if pending.is_none() {
            pending = pending_pick_for_slot(VisibleClipsState::Rendered(rev10), 5);
        }
        assert_eq!(pending, Some(WinVPendingPick::ClipId(101)));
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
        let source = PlayerSource { app: "org.example.player".into(), path: Some(r"C:\Sound\One.exe".into()) };
        assert!(source.matches(r"c:\sound\ONE.exe", ""));
        assert!(!source.matches(r"D:\One.exe", ""));
        assert!(same_app("com.xhd2005.puretone", r"C:\Apps\Melune\melune-desktop.exe", ""));
        assert!(!same_app("melune", "other-melune-desktop.exe", ""));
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
