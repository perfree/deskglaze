//! 应用状态与事件处理。
use crate::bar::{Bar, BarFit, Hit, Status};
use crate::config::{log, Config, Pin};
use crate::dock::Dock;
use crate::fx;
use crate::gfx::*;
use crate::launcher::{Cache, Item, Used};
use crate::layer::DesktopCover;
use crate::popup::*;
use crate::taskbar::AppBar;
use crate::tasks::{self, Tasks, Win};
use crate::*;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};

pub const T_REFRESH: usize = 1;
pub const T_CLOCK: usize = 2;
pub const T_IME: usize = 3;
pub const T_HOVER: usize = 4;
pub const T_LEAVE: usize = 5;
pub const T_TOAST: usize = 6;
pub const T_DISPLAY: usize = 7;
pub const T_TRIM: usize = 8;
pub const T_RESERVE: usize = 9;
pub const T_PLUG: usize = 10;
pub const T_ICONS: usize = 11;
/// 图标还没传完，接着传
pub const T_MORE: usize = 92;
/// 退出全屏、动画走完以后
pub const T_BACK: usize = 93;
/// 前台窗口最大化、进出全屏后，马上核对
pub const T_SHAPE: usize = 94;
pub const T_ISLE: usize = 12;
pub const T_FLASH: usize = 13;
pub const T_ANIM: usize = 14;
pub const T_STATUS: usize = 15;
pub const T_WARM: usize = 16;
/// 刚关掉的应用面板留着的缓存到期
pub const T_SPARE: usize = 97;
pub const T_BEAT: usize = 17;
pub const T_FIT: usize = 18;
pub const T_CORNER: usize = 19;
pub const T_TIP: usize = 20;
pub const T_SHOP: usize = 21;
/// 图标还在读时让微光动起来
pub const T_LOAD: usize = 77;
pub const T_PANEL: usize = 22;
pub const T_DESK: usize = 24;
pub const T_BIN: usize = 90;
pub const T_BUSY: usize = 91;
pub const T_TRAY_OPEN: usize = 25;
pub const T_TRAY_MENU: usize = 26;
pub const T_DOCK_WAKE: usize = 49;
pub const T_APPS_TIP: usize = 27;
pub const T_MENU_SUB: usize = 28;
pub const T_TIPS: usize = 29;
pub const T_SEEK: usize = 30;
/// 拖着东西停在图标上
pub const T_SPRING: usize = 31;
/// 开始菜单开着时留意它什么时候关
pub const T_START: usize = 32;
/// 接完窗口，探出来的 Dock 缩回去
pub const T_PEEK: usize = 33;
/// 在预览卡片上停够了，看完整窗口
pub const T_GLANCE: usize = 34;
/// 拖着的图标在另一个正中停够了，松手就合成一组
pub const T_MERGE: usize = 35;
/// 鼠标离开了自动隐藏的 Dock，看它回不回来
pub const T_STAY: usize = 41;
/// 托盘/任务栏闪烁代记去抖：短暂等待真实系统通知或应用自绘弹窗落定
pub const T_ALERT: usize = 36;
/// 看一眼布局，告诉用图层的插件
pub const T_LAYER: usize = 39;
/// 音柱两次重画至少隔这么久：高刷新率的屏幕上也只画每秒 60 到 80 次，60 Hz 的屏幕还是逐帧
const BEAT: std::time::Duration = std::time::Duration::from_millis(12);
pub const T_UPDATE: usize = 40;
pub const T_SAVE: usize = 42;
/// 收起滚轮调音量时的音量条，见 osd.rs
pub const T_OSD: usize = 43;
/// 插件自定义面板的实时输入防抖
pub const T_PANEL_IN: usize = 44;
/// Alt+Tab 切换器开启期间轮询 Alt 松开，防钩子丢失事件
pub const T_SWITCH: usize = 45;
/// Alt+Tab 首次按下后的延迟显示定时器（默认 180ms，可在设置中调整）
pub const T_SWITCH_SHOW: usize = 46;
/// 拖设置窗口时补上被略过的最后一次移动
pub const T_DRAG: usize = 47;
const T_TRAY_BLINK: usize = 48;
/// 画布换大过：隔一阵看看还用不用得着，用不着就缩回去
pub const T_SLIM: usize = 95;
const SLIM_MS: u32 = 30_000;
/// 藏着备用的 Alt+Tab 窗口放久了就不留了
pub const T_SWITCH_OLD: usize = 96;
pub const HOT_ALTTAB_NEXT: usize = 0x4001;
pub const HOT_ALTTAB_PREV: usize = 0x4002;
pub const CORNERS: [&str; 9] = ["corner.none", "corner.apps", "corner.control", "corner.notes", "corner.tasks", "corner.desktop", "corner.lock", "corner.monitor", "corner.search"];

/// 图标加载线程的产出：(缓存键, 像素)
static LOADED: Mutex<Vec<(String, Option<tasks::Pixels>)>> = Mutex::new(Vec::new());
/// 控制中心异步信息
#[derive(Clone, Default)]
pub struct Info { pub wifi: Option<bool>, pub ssid: Option<String>, pub bt: Option<bool>, pub media: Option<sys::Media>, pub bright: Option<f32>, /** 蓝牙外设的电量 */ pub gear: Vec<crate::gear::Gear> }
pub static INFO: Mutex<Option<Info>> = Mutex::new(None);
/// 应用面板图标的像素尺寸，够高分屏和大图标用
pub const APP_ICON: i32 = 97;
/// 应用列表的打开序号：丢弃上一次子进程迟到的结果
static APPS_GEN: AtomicUsize = AtomicUsize::new(0);
/// 已通知界面但尚未处理：图标成批到达时只发一条消息
static ICON_NOTED: AtomicBool = AtomicBool::new(false);
fn icon_ready(ui: isize) {
    if !ICON_NOTED.swap(true, SeqCst) { unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_ICON), LPARAM(0)); } }
}
/// 选好的自定义图标：(Dock 条目键, 文件)
pub static PICKED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
pub static APPS: Mutex<Vec<Item>> = Mutex::new(Vec::new());
/// 列表与缓存不同，关闭时需要写盘
static APPS_NEW: AtomicBool = AtomicBool::new(false);
/// 哪一次打开的列表已经到了、哪一次的子进程已经断了，对应 APPS_GEN
static APPS_LISTED: AtomicUsize = AtomicUsize::new(usize::MAX);
static APPS_DEAD: AtomicUsize = AtomicUsize::new(usize::MAX);
/// 关掉应用面板后缓存再留多久，马上又打开时不用重读几 MB
const SPARE_MS: u32 = 30_000;
/// 后台准备时这么久没有新图标到，就不等了
const WARM_MS: u32 = 60_000;
/// 插件、面板、商店的图片解开后一共占多少，超了就清掉最久没用的
const PICS: usize = 48 << 20;
/// 一张解好的图片：文件、是不是文件现在的内容、占多少、多久没画过（毫秒）
struct Pic<'a> { file: &'a str, now: bool, bytes: usize, idle: u128 }
/// 超过 max 时该清掉哪些，先清旧版本，再清同一文件不再用的大小，最后是最久没画的。
/// 刚画过的不动，live（岛和图层正显示着）的留着最近用的大小，否则下次重画又要重新读；open 是有面板开着，不动的画面上也可能有
fn pics_over(v: &[Pic], max: usize, live: impl Fn(&str) -> bool, open: bool) -> Vec<usize> {
    let mut sum: usize = v.iter().map(|p| p.bytes).sum();
    if sum <= max { return vec![]; }
    let mut last: HashMap<&str, u128> = HashMap::new();
    for p in v.iter().filter(|p| p.now) { let l = last.entry(p.file).or_insert(p.idle); *l = p.idle.min(*l); }
    let mut o: Vec<(u8, std::cmp::Reverse<u128>, usize)> = v.iter().enumerate().filter(|(_, p)| p.idle >= 10_000).filter_map(|(i, p)| {
        let at = if !p.now { 0 } else if p.idle > last[p.file] + 2000 { 1 } else if live(p.file) || open && p.idle < 120_000 { return None } else { 2 };
        Some((at, std::cmp::Reverse(p.idle), i))
    }).collect();
    o.sort();
    o.into_iter().map(|x| x.2).take_while(|i| { let go = sum > max; sum -= v[*i].bytes; go }).collect()
}
/// 这次新取到的图标，关闭时并入缓存
static FRESH: Mutex<Vec<(String, Option<tasks::Pixels>)>> = Mutex::new(Vec::new());
/// 应用面板的图标在 Icons::map 里的键前缀，与 Dock 的图标互不影响
const APP: &str = "app:";
/// 插件商店的图片，离开那一页后释放
pub const PIC: &str = "pic:";
/// 灵动岛中转站里的文件图标，文件离开中转站就释放
pub const SHELF: &str = "shelf:";
/// 设置里小样用的图标和壁纸：「card:配色,统一形状,强调色#原来的键」，离开设置后释放
pub const CARD: &str = "card:";
/// 从键里读出 (配色方式和颜色, 要不要统一形状)
fn card_look(k: &str) -> Option<(u32, bool)> {
    let mut p = k.strip_prefix(CARD)?.split_once('#')?.0.split(',');
    let look: u32 = p.next()?.parse().ok()?;
    let tile = p.next()? == "1";
    Some((look << 24 | u32::from_str_radix(p.next()?, 16).ok()?, tile))
}
/// 输入法的图标：原样显示，不加底板、不改色调
pub const TIP: &str = "tip:";
pub enum AppIcon { Ready(ID2D1Bitmap), Wait, Missing }

type IconRequest = (String, String, isize, i32, bool);

pub struct Icons {
    ctl: HWND,
    map: RefCell<HashMap<String, Option<ID2D1Bitmap>>>,
    tx: Sender<IconRequest>,
    helper: RefCell<Option<crate::helper::Helper>>,
    cache: RefCell<Option<Cache>>,
    /// 已向子进程要过的
    asked: RefCell<HashSet<String>>,
    /// 确认没有图标的应用目标、输入法图标键，以及加载失败的完整图片键
    none: RefCell<HashSet<String>>,
    /// 只是在后台准备缓存，面板没有打开
    warming: std::cell::Cell<bool>,
    /// 后台准备时：上次看到取了几个；列表到了、该要的都要了
    warm_seen: std::cell::Cell<usize>,
    filled: std::cell::Cell<bool>,
    /// 刚关掉的面板用的 (底板开关, 缓存)，和磁盘上的一样，到期释放
    spare: RefCell<Option<(bool, Cache)>>,
    /// 图片（PIC）上次画的时间
    drawn: RefCell<HashMap<String, Instant>>,
    /// 图片文件的修改时间与原生最大边长，一秒内不重复询问磁盘（面板、通知中心、图层重画都会来取图）
    stamp: RefCell<HashMap<String, (Instant, u128, i32)>>,
    /// 当前 apps cache / helper 实际使用的底板开关，避免切换时把旧缓存贴上新标记
    apps_tile: std::cell::Cell<bool>,
}
impl Icons {
    fn new(ctl: HWND) -> Icons {
        let (tx, rx) = channel::<IconRequest>();
        let ui = ctl.0 as isize;
        let _ = std::thread::Builder::new().stack_size(1024 * 1024).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let mut looks = tasks::Looks::default();
            while let Ok((key, target, win, size, check)) = rx.recv() {
                // Java / Python 程序自己的图标只有窗口上有，exe 的是 Java、Python 的
                let own = if win != 0 && tasks::host(&target).is_some() { tasks::window_icon(win) } else { None };
                let plain = || match target.as_str() {
                    "bin:0" => tasks::stock_icon(SIID_RECYCLER),
                    "bin:1" => tasks::stock_icon(SIID_RECYCLERFULL),
                    "" => None,
                    t if key.starts_with(TIP) => tasks::file_icon(t, size),
                    // 指明是图片的（通知头像等）不看扩展名：应用存的头像常常没有
                    t if key.starts_with(PIC) || tasks::is_image(t) || tasks::kept_icon(t) => tasks::image_icon(t, size),
                    t => tasks::shell_icon(t, size),
                };
                // 自选的图标（键里带 #）不跟着窗口变
                let px = if own.is_some() { own }
                    else if win != 0 && !key.contains('#') { match looks.load(&key, win, check, plain) { Some(p) => p, None => continue } }
                    else { plain().or_else(|| if win != 0 { tasks::window_icon(win) } else { None }) };
                let px = if target.starts_with("bin:") || key.starts_with(PIC) || key.starts_with(TIP) { px } else if let Some((_, on)) = card_look(&key) { px.map(|p| crate::tile::apply_as(p, on)) } else { px.map(crate::tile::apply) };
                LOADED.lock().unwrap().push((key, px));
                icon_ready(ui);
            }
        });
        Self::with_sender(ctl, tx)
    }
    fn with_sender(ctl: HWND, tx: Sender<IconRequest>) -> Self {
        Icons { ctl, warm_seen: Default::default(), filled: Default::default(), spare: Default::default(), drawn: Default::default(), map: Default::default(), tx, helper: Default::default(), cache: Default::default(), asked: Default::default(), none: Default::default(), warming: Default::default(), stamp: Default::default(), apps_tile: Default::default() }
    }
    /// 应用面板打开：先用磁盘缓存显示，同时启动临时子进程核对列表、补齐图标。
    /// warm 为真时只在缓存缺失或过旧时更新缓存，不显示
    pub fn apps_open(&self, ctl: HWND, warm: bool) {
        // 后台准备到一半时打开面板：接着用同一个子进程
        if self.helper.borrow().is_some() {
            if !self.apps_dead() {
                if !warm {
                    self.warming.set(false);
                    if let Some(h) = &*self.helper.borrow() { h.foreground(); }
                }
                return;
            }
            // 那个已经断了：收好取到的，重新来
            self.warm_fail();
        }
        let tile = crate::tile::ON.load(SeqCst);
        if warm && Cache::fresh(tile) { return; }
        APPS_GEN.fetch_add(1, SeqCst);
        FRESH.lock().unwrap().clear();
        let spare = self.spare.borrow_mut().take().filter(|s| s.0 == tile && s.1.same()).map(|s| s.1);
        unsafe { let _ = KillTimer(Some(self.ctl), T_SPARE); }
        // 留着的那份和 APPS 里的列表是一起的
        let cached = match spare { Some(c) => Some((None, c)), None => Cache::load(tile).map(|(v, c)| (Some(v), c)) };
        self.apps_tile.set(tile);
        APPS_NEW.store(cached.is_none(), SeqCst);
        if let Some((v, c)) = cached { if let Some(v) = v { *APPS.lock().unwrap() = v; } *self.cache.borrow_mut() = Some(c); }
        self.warming.set(warm);
        self.warm_seen.set(0);
        self.filled.set(false);
        let gen = APPS_GEN.load(SeqCst);
        let ui = ctl.0 as isize;
        let h = crate::helper::Helper::start(
            tile, warm,
            move |v| {
                if APPS_GEN.load(SeqCst) != gen { return; }
                let mut a = APPS.lock().unwrap();
                if *a != v { *a = v; APPS_NEW.store(true, SeqCst); }
                APPS_LISTED.store(gen, SeqCst);
                unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_APPS), LPARAM(0)); }
            },
            move |k, p| {
                if APPS_GEN.load(SeqCst) != gen { return; }
                LOADED.lock().unwrap().push((format!("{APP}{k}"), p.clone()));
                FRESH.lock().unwrap().push((k, p));
                icon_ready(ui);
            },
            move || {
                if APPS_GEN.load(SeqCst) != gen { return; }
                APPS_DEAD.store(gen, SeqCst);
                unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_APPS), LPARAM(0)); }
            },
        );
        match h {
            Ok(h) => { *self.helper.borrow_mut() = Some(h); if warm { unsafe { SetTimer(Some(ctl), T_WARM, WARM_MS, None); } } }
            Err(e) => { log(&format!("应用列表进程启动失败: {e}")); if warm { self.warm_fail(); } }
        }
    }
    /// 列表到齐：把还没有的图标都要来（过旧的缓存全部重取）
    fn apps_fill(&self) {
        for i in APPS.lock().unwrap().iter().filter(|i| i.tier < 2) {
            let have = self.cache.borrow().as_ref().is_some_and(|c| !c.old && c.get(&i.target).is_some());
            if !have { self.ask(&i.target); }
        }
        // 系统固定项读完也会走到这里，那时列表不一定到了
        self.filled.set(APPS_LISTED.load(SeqCst) == APPS_GEN.load(SeqCst));
        self.warm_done();
    }
    fn ask(&self, t: &str) {
        if self.asked.borrow().contains(t) { return; }
        if let Some(h) = &*self.helper.borrow() { h.icon(t); self.asked.borrow_mut().insert(t.into()); }
    }
    fn warm_done(&self) {
        if !self.warming.get() { return; }
        if self.apps_dead() { return self.warm_fail(); }
        let got = FRESH.lock().unwrap().len();
        if self.filled.get() && got >= self.asked.borrow().len() { self.apps_close(); }
    }
    fn apps_dead(&self) -> bool { APPS_DEAD.load(SeqCst) == APPS_GEN.load(SeqCst) }
    /// 不等了：取到的照样存下；一个都没有就别动磁盘上的，下次再来
    fn warm_fail(&self) {
        log(&format!("应用列表没有取完，已取到 {} 个图标", FRESH.lock().unwrap().len()));
        if FRESH.lock().unwrap().is_empty() { APPS_NEW.store(false, SeqCst); }
        self.apps_close();
    }
    /// T_WARM 到了：正在后台准备的话看看有没有进展，没有就不等了。返回 false 是没在准备
    fn warm_wait(&self) -> bool {
        if !self.warming.get() { return false; }
        let n = FRESH.lock().unwrap().len();
        if n > self.warm_seen.replace(n) { unsafe { SetTimer(Some(self.ctl), T_WARM, WARM_MS, None); } } else { self.warm_fail(); }
        true
    }
    /// 关闭：结束子进程，新取到的图标写入缓存，内存全部归还；名称列表（几十 KB）留着
    pub fn apps_close(&self) {
        APPS_GEN.fetch_add(1, SeqCst);
        *self.helper.borrow_mut() = None;
        let (fresh, old) = (std::mem::take(&mut *FRESH.lock().unwrap()), self.cache.borrow_mut().take());
        let items = APPS.lock().unwrap().clone();
        let new = APPS_NEW.swap(false, SeqCst);
        // 只有「没取到图标」的结果时缓存内容不会变，不必把几 MB 的缓存整个重写一遍；过旧的缓存仍要重写以更新日期
        // 分组里文件的图标不进缓存，每次现取
        let gain = fresh.iter().any(|f| f.1.is_some() && items.iter().any(|i| i.target == f.0)) || !fresh.is_empty() && old.as_ref().is_some_and(|c| c.old);
        if !items.is_empty() && (new || gain) { Cache::save(self.apps_tile.get(), items, old, fresh); }
        // 内容没变：留一会儿，马上又打开时接着用。要写盘的上面拿走了，下次读新的
        else if let Some(c) = old.filter(|c| !new && !gain && !c.old && !self.warming.get()) {
            *self.spare.borrow_mut() = Some((self.apps_tile.get(), c));
            unsafe { SetTimer(Some(self.ctl), T_SPARE, SPARE_MS, None); }
        }
        if self.warming.get() { unsafe { let _ = KillTimer(Some(self.ctl), T_WARM); } }
        self.map.borrow_mut().retain(|k, _| !k.starts_with(APP));
        self.asked.borrow_mut().clear();
        self.none.borrow_mut().retain(|k| k.starts_with(TIP) || k.starts_with(PIC));
        self.warming.set(false);
    }
    /// 应用面板的图标：内存 → 磁盘缓存 → 向子进程要
    pub fn app(&self, g: &Gfx, target: &str) -> AppIcon {
        let k = format!("{APP}{target}");
        if let Some(Some(b)) = self.map.borrow().get(&k) { return AppIcon::Ready(b.clone()); }
        if self.none.borrow().contains(target) { return AppIcon::Missing; }
        if let Some((n, px)) = self.cache.borrow().as_ref().and_then(|c| c.get(target)) {
            if let Some(b) = g.bitmap(n, &crate::tile::tone(px)) { self.map.borrow_mut().insert(k, Some(b.clone())); return AppIcon::Ready(b); }
        }
        // 已经到货、但到的时候这一格还没显示过：从暂存里取
        if let Some((_, p)) = FRESH.lock().unwrap().iter().find(|f| f.0 == target) {
            let Some(b) = p.as_ref().and_then(|(n, px)| g.bitmap(*n, &crate::tile::tone(px))) else { self.none.borrow_mut().insert(target.into()); return AppIcon::Missing };
            self.map.borrow_mut().insert(k, Some(b.clone()));
            return AppIcon::Ready(b);
        }
        self.map.borrow_mut().entry(k).or_insert(None);
        self.ask(target);
        AppIcon::Wait
    }
    fn touch_pic(&self, key: &str) {
        let mut d = self.drawn.borrow_mut();
        if let Some(t) = d.get_mut(key) { *t = Instant::now(); } else { d.insert(key.into(), Instant::now()); }
    }
    fn pic_bytes(k: &str, b: &Option<ID2D1Bitmap>) -> usize { b.as_ref().filter(|_| k.starts_with(PIC)).map_or(0, |b| { let s = unsafe { b.GetPixelSize() }; s.width as usize * s.height as usize * 4 }) }
    /// 图片占得太多了，该清一清
    fn pics_full(&self) -> bool { self.map.borrow().iter().map(|(k, b)| Self::pic_bytes(k, b)).sum::<usize>() > PICS }
    fn pics_trim(&self, live: &[String], open: bool) {
        let mut gone = Vec::new();
        {
            let (map, drawn, stamp) = (self.map.borrow(), self.drawn.borrow(), self.stamp.borrow());
            let none = self.none.borrow();
            let v: Vec<(&String, Pic)> = map.iter().filter_map(|(k, b)| {
                let (t, file) = k.strip_prefix(PIC)?.split_once(':')?.1.split_once(':')?;
                let bytes = Self::pic_bytes(k, b);
                let now = stamp.get(file).is_none_or(|s| s.1.to_string() == t);
                let idle = drawn.get(k).map_or(u128::MAX / 2, |d| d.elapsed().as_millis());
                // 过期的失败记录也要清理，正在加载或还在显示的坏图不能反复排队。
                if bytes == 0 {
                    if none.contains(k) && (!now || !open && idle >= 10_000 && !live.iter().any(|f| f == file)) { gone.push(k.clone()); }
                    return None;
                }
                Some((k, Pic { file, now, bytes, idle }))
            }).collect();
            let (keys, v): (Vec<_>, Vec<_>) = v.into_iter().unzip();
            gone.extend(pics_over(&v, PICS, |f| live.iter().any(|l| l == f), open).into_iter().map(|i| keys[i].clone()));
        }
        let mut map = self.map.borrow_mut();
        for k in &gone { map.remove(k); }
        self.prune_pics(&map);
    }
    /// 图片文件的修改时间和原本的大小，一秒内不重复查
    pub fn pic_stamp(&self, file: &str) -> (u128, i32) {
        let known = self.stamp.borrow().get(file).filter(|s| s.0.elapsed().as_millis() < 1000).map(|s| (s.1, s.2));
        known.unwrap_or_else(|| {
            let t = std::fs::metadata(file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis()).unwrap_or(0);
            let mut s = self.stamp.borrow_mut();
            let max_dim = s.get(file).filter(|s| s.1 == t).map_or_else(|| img_max_dim(file), |s| s.2);
            if s.len() > 256 { s.clear(); }
            s.insert(file.into(), (Instant::now(), t, max_dim));
            (t, max_dim)
        })
    }
    /// 取图片并在新档位解码期间复用同文件既有已解码位图，避免面板、岛屿与图层切换尺寸时短暂空白或卡住旧帧
    pub fn pic(&self, file: &str, size: i32) -> Option<ID2D1Bitmap> {
        self.pic_for_layer(file, size).0
    }
    /// 图层取图：返回 (可用位图, 目标档位是否已结束加载)。加载中或失败都可复用同文件的其他档位
    pub fn pic_for_layer(&self, file: &str, size: i32) -> (Option<ID2D1Bitmap>, bool) {
        let (t, max_dim) = self.pic_stamp(file);
        let size = size.min(max_dim);
        let tail = format!("{t}:{file}");
        let key = format!("{PIC}{size}:{tail}");
        self.touch_pic(&key);
        if let Some(b) = self.get(&key, file, 0, size) {
            return (Some(b), true);
        }
        let fallback = self.map.borrow().iter()
            .filter_map(|(k, v)| {
                let b = v.as_ref()?;
                let (sz, tl) = pic_key_parts(k)?;
                (tl == tail).then_some((sz, k, b))
            })
            .min_by_key(|(sz, _, _)| (if *sz >= size { 0u8 } else { 1u8 }, (*sz - size).abs()))
            .map(|(_, k, b)| { self.touch_pic(k); b.clone() });
        // 失败键在 map 里仍占位，get 不会重复排队，图层也无需继续等。
        (fallback, self.missing(&key))
    }
    /// 通知自带的头像：（图片，是否裁成圆形）。没有、还没读好、读不了都是 None，这时画应用图标
    pub fn note(&self, id: u32) -> Option<(ID2D1Bitmap, bool)> {
        let (f, round) = crate::notify::logo(id)?;
        Some((self.pic(&f, 64)?, round))
    }
    /// 面板关了：释放它的图片，灵动岛正在用的留着；商店还开着时那一页会自己管理
    pub fn drop_pics(&self, keep: bool, isle: &[String]) {
        if !keep {
            self.retain_keys(|k| !k.starts_with(PIC) || self.pic_used(k, isle));
            self.stamp.borrow_mut().retain(|f, _| isle.contains(f));
        }
    }
    /// 是不是这些文件的图片；文件改过的话只算最新的那份
    pub fn pic_used(&self, key: &str, files: &[String]) -> bool {
        let Some((t, f)) = key.strip_prefix(PIC).and_then(|k| k.split_once(':')).and_then(|(_, k)| k.split_once(':')) else { return false };
        files.iter().any(|x| x == f) && self.stamp.borrow().get(f).is_none_or(|s| s.1.to_string() == t)
    }
    /// 中转站变了：只留还在里面的文件的图标
    pub fn drop_shelf(&self, keep: &[String]) { self.map.borrow_mut().retain(|k, _| k.strip_prefix(SHELF).is_none_or(|f| keep.iter().any(|x| x == f))); }
    /// 编译进程序的图片，按显示的大小解码。整理图标时会一起清掉，下次要用再解
    pub fn art(&self, g: &Gfx, key: &str, png: &[u8], size: i32) -> Option<ID2D1Bitmap> {
        let k = format!("art:{size}:{key}");
        if let Some(b) = self.map.borrow().get(&k) { return b.clone(); }
        let b = crate::tasks::image_bytes(png, size).and_then(|(n, px)| g.bitmap(n, &px));
        self.map.borrow_mut().insert(k, b.clone());
        b
    }
    /// 自定义图标（应用面板、内置图标用）
    pub fn custom(&self, file: &str) -> Option<ID2D1Bitmap> { self.get(&format!("file:{file}"), file, 0, APP_ICON) }
    /// 取图标；没有则排队加载并返回 None
    pub fn get(&self, key: &str, target: &str, win: isize, size: i32) -> Option<ID2D1Bitmap> {
        if let Some(b) = self.map.borrow().get(key) { return b.clone(); }
        self.map.borrow_mut().insert(key.into(), None);
        let _ = self.tx.send((key.into(), target.into(), win, size, false));
        None
    }
    /// 读过了，确实没有；还在读的不算
    pub fn missing(&self, key: &str) -> bool { self.none.borrow().contains(key) }
    /// 重新读取，读到之前仍显示原来的
    pub fn again(&self, key: &str, target: &str, win: isize, size: i32) {
        if !self.map.borrow().contains_key(key) { return; }
        let sent = self.tx.send((key.into(), target.into(), win, size, true));
        if sent.is_ok() && key.starts_with(PIC) { self.none.borrow_mut().remove(key); }
    }
    /// 只接收仍在缓存里的请求。图片占位的 None 要等到解码或创建位图失败后才算终态。
    fn finish_load(&self, key: String, bitmap: Option<ID2D1Bitmap>) {
        if let Some(slot) = self.map.borrow_mut().get_mut(&key) {
            *slot = bitmap;
            if key.starts_with(PIC) {
                if slot.is_none() { self.none.borrow_mut().insert(key); }
                else { self.none.borrow_mut().remove(&key); }
            }
        }
    }
    /// 返回 (有应用列表的图标, 有其他图标, 有商店的图片, 还有没传完的)
    fn drain(&self, g: &Gfx) -> (bool, bool, bool, bool) {
        ICON_NOTED.store(false, SeqCst);
        let mut r = (false, false, false);
        // 图标一来几十个：一次最多传几毫秒，剩下的下一条消息接着传，中间让动画走一帧
        let (t0, mut all) = (Instant::now(), std::mem::take(&mut *LOADED.lock().unwrap()).into_iter());
        while let Some((k, p)) = all.next() {
            // 预热只需要 FRESH，已关面板或已淘汰的图片不再上传到显卡。
            if !self.map.borrow().contains_key(&k) {
                if t0.elapsed().as_micros() > 3000 { break; }
                continue;
            }
            let b = p.and_then(|(n, px)| if k.starts_with(PIC) || k.starts_with(TIP) { g.bitmap(n, &px) } else if let Some((l, _)) = card_look(&k) { g.bitmap(n, &crate::tile::tone_as(&px, l)) } else { g.bitmap(n, &crate::tile::tone(&px)) });
            if let Some(t) = k.strip_prefix(APP) { r.0 = true; if b.is_none() { self.none.borrow_mut().insert(t.into()); } } else if k.strip_prefix(PIC).and_then(|k| k.splitn(3, ':').nth(2)).is_some_and(crate::store::is_pic) { r.2 = true } else { r.1 = true }
            if b.is_none() && k.starts_with(TIP) { self.none.borrow_mut().insert(k.clone()); }
            self.finish_load(k, b);
            if t0.elapsed().as_micros() > 3000 { break; }
        }
        let rest: Vec<_> = all.collect();
        if !rest.is_empty() {
            LOADED.lock().unwrap().splice(0..0, rest);
            return (r.0, r.1, r.2, true);
        }
        self.warm_done();
        (r.0, r.1, r.2, false)
    }
    /// 设置里小样用的应用图标。look 是配色方式，accent 是染色用的颜色，与正用着的配色无关
    pub fn card(&self, look: u8, tile: bool, accent: u32, key: &str, target: &str, win: isize) -> Option<ID2D1Bitmap> {
        self.get(&format!("{CARD}{look},{},{:06X}#{key}", tile as u8, if look == 2 { accent & 0xFFFFFF } else { 0 }), target, win, 64)
    }
    /// 设置里小样用的壁纸：(清楚的, 模糊的)
    pub fn card_wall(&self, g: &Gfx) -> Option<(ID2D1Bitmap, ID2D1Bitmap)> {
        let w = crate::wall::get()?;
        let take = |n: &str, p: &crate::wall::Pic| {
            let k = format!("{CARD}{n}{:p}", std::sync::Arc::as_ptr(&w));
            if let Some(Some(b)) = self.map.borrow().get(&k) { return Some(b.clone()); }
            // 换过壁纸，旧的不要了
            self.map.borrow_mut().retain(|k, _| !k.starts_with(&format!("{CARD}{n}")));
            let b = g.bitmap_wh(p.0, p.1, &p.2)?;
            self.map.borrow_mut().insert(k, Some(b.clone()));
            Some(b)
        };
        Some((take("wall", &w.mini)?, take("fog", &w.fog)?))
    }
    /// 失败记录和图片占位一起淘汰，避免影响应用面板和输入法独立维护的记录
    fn prune_pics(&self, map: &HashMap<String, Option<ID2D1Bitmap>>) {
        self.drawn.borrow_mut().retain(|k, _| map.contains_key(k));
        self.none.borrow_mut().retain(|k| !k.starts_with(PIC) || map.contains_key(k));
    }
    fn retain_keys(&self, keep: impl Fn(&str) -> bool) {
        let mut map = self.map.borrow_mut();
        map.retain(|k, _| keep(k));
        self.prune_pics(&map);
    }
    pub fn clear(&self) { self.retain_keys(|_| false); self.spare_drop(); }
    fn spare_drop(&self) { self.spare.borrow_mut().take(); unsafe { let _ = KillTimer(Some(self.ctl), T_SPARE); } }
    /// 同一路径换了内容时重新读取
    pub fn forget(&self, file: &str) { self.retain_keys(|k| !k.ends_with(file) || file.is_empty()); }
    /// 应用面板的图标由 apps_close 释放
    pub fn retain(&self, f: impl Fn(&str) -> bool) { self.retain_keys(|k| k.starts_with(APP) || k.starts_with("file:") || k.starts_with(SHELF) || k.starts_with(TIP) || f(k)); }
}

pub struct App {
    pub g: Gfx,
    pub cfg: Config,
    pub ctl: HWND,
    pub scale: f32,
    pub hz: u32,
    pub screen: RECT,
    /// 当前这块屏的标识和句柄；其余的屏在 rest，at 是临时换进来的那块（见 view.rs）
    pub id: String,
    pub mon: isize,
    pub rest: Vec<crate::view::View>,
    pub at: Option<usize>,
    /// 能列出窗口的屏
    pub listers: Vec<isize>,
    /// 各屏各边上次占用的像素
    room: Vec<[i32; 4]>,
    /// 从别处拖着东西，正停在哪个应用上
    pub spring: Option<crate::drop::Spring>,
    /// 插件放在屏幕上的画布
    pub layers: Vec<crate::layer::Layer>,
    /// 开始菜单最近一次出现
    start_at: Instant,
    pub st: Status,
    pub icons: Icons,
    pub(crate) tasks: Tasks,
    /// 在后台枚举窗口、查输入法
    scout: tasks::Scout,
    ime_ask: sys::ImeAsk,
    /// 新窗口在等这一次枚举的结果：(窗口, 请求编号)
    born_wait: Vec<(isize, u64)>,
    /// Dock 和顶栏的样子变了，下一帧重新排版
    pub relay: bool,
    /// 同上，但只有 Dock 变了
    pub relay_dock: bool,
    /// 约好了核对窗口：1 样子变了，2 只是挪了地方
    shape: u8,
    /// 有设置用得到窗口位置
    fit_on: bool,
    /// 刚退出全屏，插件还没恢复
    back: bool,
    /// 有小组件等着重画
    pub layer_due: bool,
    pub wins: Vec<Win>,
    pub fg: isize,
    game: crate::compat::Foreground,
    pub mru: Vec<isize>,
    pub flash: HashSet<isize>,
    pub tray_blink: tray::UnreadBlink,
    pub bar: Bar,
    pub dock: Dock,
    pub pop: Option<Popup>,
    pub toast: Option<Popup>,
    pending_overlays: RefCell<PendingOverlays>,
    pub audio: Option<sys::Audio>,
    pub top: AppBar,
    pub bot: AppBar,
    pub full: bool,
    pub full_win: isize,
    pending: bool,
    pub cfg_unsaved: bool,
    cfg_save_try: u8,
    look: (isize, usize, String),
    pub closed_at: Option<(u32, Instant)>,
    /// 当前面板是从 Dock 哪一项打开的；这次按下时收起了哪一项的面板
    pub pop_from: String,
    pub pressed: String,
    /// 任务栏上各窗口按钮的顺序
    pub win_order: Vec<isize>,
    /// 最近一次右键托盘图标；随后冒出来的窗口是它的菜单，不做动画
    pub tray_at: Option<Instant>,
    /// 从溢出面板右键托盘图标后，盯着它的右键菜单何时关闭
    pub tray_menu: Option<crate::popup::TrayMenu>,
    /// 从 Dock 冷启动但还没出现窗口的应用：(key, 启动时的前台窗口, 启动时刻)
    pub pending_launch: Option<(String, isize, Instant)>,
    pub pending_wake: Option<crate::dock::TrayWake>,
    /// 最近刚通过点击通知打开的程序：(exe 小写, 点击时刻)；短暂窗口内忽略该程序的闪烁代记
    pub note_opened: Vec<(String, Instant)>,
    /// 待落定的闪烁代记：(exe, 首次触发时刻)
    pub pending_alerts: Vec<(String, Instant)>,
    /// 正在按住或拖动的托盘图标
    pub tray_drag: Option<crate::bar::TrayDrag>,
    pub no_fx: Vec<isize>,
    /// 图标可能换了的窗口，下次刷新时重新读取
    redo_icon: Vec<isize>,
    /// 每个应用看的是哪个窗口的图标
    fronts: Vec<(String, isize)>,
    /// 分组、文件夹正在展开
    pub fanning: bool,
    /// 有应用在忙但没给进度，进度条正在来回走
    pub busy: bool,
    /// 触发角：鼠标在哪个角、停了几拍
    at_corner: (u8, u8),
    pub plugins: crate::plugin::Host,
    hot: usize,
    /// 被其他程序占用或写错的快捷键
    pub hot_bad: Vec<String>,
    /// 这次打开的应用面板用哪种样式，None 是设置里选的；快捷键「:apps:样式」用。next 是即将打开的那次
    pub apps_as: Option<u8>, pub apps_next: Option<u8>,
    icons_due: bool, status_due: bool,
    /// 设置窗口，与弹出面板互不影响
    pub prefs: Option<Popup>,
    /// 设置窗口被拖到了哪块屏上；0 是没拖走，还在主位
    pub prefs_on: isize,
    /// 设置页各分组卡片的高度
    pub tall: RefCell<Vec<f32>>,
    pub island: Option<crate::island::Island>,
    pub osd: Option<crate::gfx::Surface>,
    pub osd_fade: crate::fade::Fade,
    pub isle: crate::island::Isle,
    /// 换布局之前的配置，可以退回
    pub undo: Option<Config>,
    /// 换风格之前的外观
    pub undo_look: Option<crate::config::Opts>,
    /// 顶栏音乐动画的叠加层：只有十几像素宽，跳动时不必重绘整条顶栏
    eq: Option<Surface>,
    /// 平滑后的输出电平
    pub level: [f32; crate::beat::N],
    /// 应用面板里正在做悬浮动画的格子
    pub lift: std::cell::RefCell<Vec<crate::launcher::Lift>>,
    lift_at: Instant,
    /// 应用面板最近一帧的布局几何（用于分组拖拽、提示气泡与方向键导航）
    pub apps_geo: RefCell<crate::launcher::AppsGeo>,
    /// 自定义实时面板最近一帧的可导航行与防抖输入
    pub panel_nav: RefCell<Vec<crate::panel::PanelNav>>,
    pub panel_in: Option<(String, String, String)>,
    /// 最近告诉插件的文字；以及当时面板是第几版，插件给出新的一版之前，列表还是上一次搜索的
    pub panel_sent: String,
    pub panel_wait: Option<u32>,
    wheel: i32,
    /// 音乐条：该不该跳、是否还在动、上一帧的时刻，以及灵动岛上的小图层
    dance: bool,
    beating: bool,
    beat_at: Instant,
    eq2: Option<Surface>,
    pub born: Instant,
    /// 面板上的右键菜单：叠在 pop 之上，不抢焦点，面板保持打开
    pub sub: Option<Popup>,
    /// 正在等待悬停展开级联子菜单的父菜单句柄（支持任意深度的级联链）
    pub menu_sub_hwnd: isize,
    /// 右键菜单里启动了别的东西，面板随之关闭
    pub leave: bool,
    /// 这次点击只用来收起菜单，松开时不再触发
    eat: bool,
    /// 分组里的文件，以及算出它们时的分组
    pub extra: RefCell<(Vec<crate::config::Group>, Vec<crate::launcher::Item>)>,
    /// 应用使用统计，打开应用面板时更新
    pub used: Used,
    /// 搜索框光标的位置
    pub caret: std::cell::Cell<(f32, f32)>,
    /// 刚画的这一帧里有图片在加载或淡入
    pub shimmer: std::cell::Cell<bool>,
    /// 面板里还有图标没读好，微光要接着动
    pub loading: std::cell::Cell<bool>,
    /// 设置窗口的过渡
    pub glide: crate::glide::Glide,
    /// 商店图片第一次显示的时间，用来淡入
    pub seen: RefCell<HashMap<String, std::time::Instant>>,
    /// 通知中心：展开的应用、各卡片的玻璃区域、折行结果
    pub note_open: HashSet<String>,
    pub cards: RefCell<Vec<(R, f32)>>,
    pub wraps: RefCell<HashMap<(u32, usize), Vec<String>>>,
    /// 图标文件夹：文件名（小写）→ 路径
    pub pack: HashMap<String, String>,
    /// 图标插件的图标，和它们是照什么准备的
    pub arts: Vec<crate::iconset::Set>,
    arts_of: Vec<(crate::iconset::Spec, Option<(u64, std::time::SystemTime)>)>,
    /// 窗口还在屏幕上时留下的预览帧，最小化后 DWM 缩略图绑不上
    pub shots: HashMap<isize, Instant>,
    shot_i: usize,
    /// 主程序当前是否已注册 Alt+Tab 替代热键
    alt_tab_reg: bool,
    /// 自研 Alt+Tab 切换器状态
    pub switcher: crate::switcher::State,
    /// 可复用的隐藏切换器窗口（避免每次 Alt+Tab 重建 DirectComposition 与位图）
    pub switcher_cache: Option<Popup>,
}
pub fn pack_dir() -> std::path::PathBuf { crate::config::dir().join("icons") }
fn pack() -> HashMap<String, String> {
    std::fs::read_dir(pack_dir()).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| { let s = p.to_string_lossy().to_lowercase(); tasks::is_image(&s) || s.ends_with(".ico") })
        .filter_map(|p| Some((p.file_stem()?.to_string_lossy().to_lowercase(), p.to_string_lossy().into_owned()))).collect()
}

impl Drop for App {
    fn drop(&mut self) {
        if self.alt_tab_reg {
            crate::winkey::set_alt_tab(false, true);
            unsafe {
                let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_NEXT as i32);
                let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_PREV as i32);
            }
        }
        self.top.release();
        self.bot.release();
    }
}

/// 界面线程探测 JPEG 段头时允许读取的最大总字节数（防止异常文件同步扫描阻塞界面）
const JPEG_PROBE_LIMIT: usize = 64 * 1024;

fn pic_key_parts(key: &str) -> Option<(i32, &str)> {
    let (sz, tail) = key.strip_prefix(PIC)?.split_once(':')?;
    Some((sz.parse().ok()?, tail))
}

/// 解析 PNG / BMP / WebP 文件头中的原生最大边长（仅读取前 32 字节，零解码开销）
fn img_header_max_dim(b: &[u8]) -> Option<i32> {
    let clamp_dim = |w: u32, h: u32| -> Option<i32> {
        (w > 0 && h > 0).then(|| (w.max(h).min(i32::MAX as u32) as i32).clamp(64, 4096))
    };
    if b.len() >= 24 && &b[0..8] == b"\x89PNG\r\n\x1a\n" && &b[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
        let h = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
        return clamp_dim(w, h);
    }
    if b.len() >= 26 && &b[0..2] == b"BM" {
        let dib = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
        let (w, h) = if dib == 12 {
            (u16::from_le_bytes([b[18], b[19]]) as u32, u16::from_le_bytes([b[20], b[21]]) as u32)
        } else if dib >= 40 {
            (
                i32::from_le_bytes([b[18], b[19], b[20], b[21]]).unsigned_abs(),
                i32::from_le_bytes([b[22], b[23], b[24], b[25]]).unsigned_abs(),
            )
        } else {
            (0, 0)
        };
        return clamp_dim(w, h);
    }
    if b.len() >= 30 && &b[0..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        let (w, h) = match &b[12..16] {
            b"VP8X" => (
                (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16) + 1,
                (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16) + 1,
            ),
            b"VP8L" if b[20] == 0x2f => {
                let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            b"VP8 " if b[23..26] == [0x9d, 0x01, 0x2a] => (
                (u16::from_le_bytes([b[26], b[27]]) & 0x3fff) as u32,
                (u16::from_le_bytes([b[28], b[29]]) & 0x3fff) as u32,
            ),
            _ => (0, 0),
        };
        return clamp_dim(w, h);
    }
    None
}

/// 在严格有界的内存前缀中沿 JPEG 段头查找 SOFn 帧尺寸，不触发逐字节磁盘读取
fn jpeg_max_dim(b: &[u8]) -> Option<i32> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 { return None; }
    let mut i = 2usize;
    for _ in 0..64 {
        while i < b.len() && b[i] != 0xFF { i += 1; }
        while i < b.len() && b[i] == 0xFF { i += 1; }
        if i >= b.len() { return None; }
        let m = b[i];
        i += 1;
        if matches!(m, 0x00 | 0xD9 | 0xDA) { return None; }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) { continue; }
        if i + 2 > b.len() { return None; }
        let len = u16::from_be_bytes([b[i], b[i + 1]]) as usize;
        if len < 2 || i + len > b.len() { return None; }
        if matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) && len >= 7 {
            let h = u16::from_be_bytes([b[i + 3], b[i + 4]]) as u32;
            let w = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
            return (w > 0 && h > 0).then(|| (w.max(h) as i32).clamp(64, 4096));
        }
        i += len;
    }
    None
}

/// 读取 PNG / BMP / WebP / JPEG 原生最大边长，避免小图集在高分桶重复解码，同时让非 PNG 4K 图集也能保持 4096 清晰度
fn img_max_dim(file: &str) -> i32 {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(file) else { return 4096 };
    let mut b = [0u8; 32];
    let n = f.read(&mut b).unwrap_or(0);
    if let Some(dim) = img_header_max_dim(&b[..n]) { return dim; }
    if n >= 2 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut buf = Vec::with_capacity(4096);
        buf.extend_from_slice(&b[..n]);
        let _ = f.take(JPEG_PROBE_LIMIT.saturating_sub(n) as u64).read_to_end(&mut buf);
        if let Some(dim) = jpeg_max_dim(&buf) { return dim; }
    }
    4096
}

/// 把用不着的内存还给系统。打开一次应用面板要解开两百来个图标，关掉后这些内存已经释放，
/// 但堆不会主动退给系统，进程就一直「占着」几十 MB：让各个堆把空闲的整块退掉，再把暂时不用的页面交出去
fn trim() {
    use windows::Win32::System::Memory::{GetProcessHeaps, HeapCompact, HEAP_FLAGS};
    unsafe {
        let mut v = [HANDLE::default(); 64];
        let n = GetProcessHeaps(&mut v) as usize;
        for h in v.iter().take(n.min(v.len())) { let _ = HeapCompact(*h, HEAP_FLAGS(0)); }
        let _ = windows::Win32::System::ProcessStatus::EmptyWorkingSet(windows::Win32::System::Threading::GetCurrentProcess());
    }
}

/// 占着的物理内存是不是又涨上去了（窗口动画、灵动岛、通知横幅用过之后也会留下一截）
fn heavy() -> bool {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    let mut m = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
    unsafe { GetProcessMemoryInfo(windows::Win32::System::Threading::GetCurrentProcess(), &mut m, m.cb).is_ok() && m.WorkingSetSize > 64 << 20 }
}

/// 光标在哪个角：1 左上 2 右上 3 左下 4 右下，0 都不是
fn corner_of(s: RECT, x: i32, y: i32) -> u8 {
    let (l, r, t, b) = ((s.left..s.left + 3).contains(&x), (s.right - 3..s.right).contains(&x), (s.top..s.top + 3).contains(&y), (s.bottom - 3..s.bottom).contains(&y));
    if t && l { 1 } else if t && r { 2 } else if b && l { 3 } else if b && r { 4 } else { 0 }
}

/// 首次运行：沿用系统任务栏上已固定的应用
fn import_pins() -> Vec<Pin> {
    let win = std::env::var("SystemRoot").unwrap_or("C:\\Windows".into());
    let mut v = vec![Pin { name: t!("app.explorer").into(), target: format!("{win}\\explorer.exe"), ..Default::default() }];
    let d = std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| !x.eq_ignore_ascii_case("lnk")) { continue; }
        let name = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
        if name.eq_ignore_ascii_case("file explorer") || name == "文件资源管理器" { continue; }
        v.push(Pin { name, target: p.to_string_lossy().into(), ..Default::default() });
    }
    v
}

/// 把外观设置同步到绘图层
fn look(g: &mut Gfx, c: &Config, layers: &mut [crate::layer::Layer]) {
    g.dark = c.dark();
    (g.pal, g.tones) = (if c.tones.is_some() { c.palette.max(1) } else { c.palette }, c.tones);
    let accent = if c.accent_auto { crate::wall::get().map(|w| w.tone).unwrap_or(c.accent) } else { c.accent };
    g.accent = rgba(accent, 1.0);
    (g.edge, g.shadow, g.cast) = (c.edge, c.shadow, crate::gfx::cast(c.shadow_dist, c.shadow_angle));
    crate::wall::set_power(c.lens_power);
    g.finish.set(c.finish);
    g.set_font(c.font);
    fx::SPEED.store((c.speed * 100.0) as u32, SeqCst);
    view::set_ui(c.ui_scale, c.text_follow);
    crate::tile::LOOK.store((c.icon_look as u32) << 24 | if c.icon_look == 2 { accent } else { 0 }, SeqCst);
    (g.style, g.alpha, g.blur) = (c.style, c.alpha, c.blur);
    sync_glass(g, c, layers);
    crate::tile::ON.store(c.tile, SeqCst);
}

pub(crate) fn sync_glass(g: &mut Gfx, c: &Config, layers: &mut [crate::layer::Layer]) {
    let was = g.has_glass();
    g.enable_glass(c.needs_glass() || crate::layer::effects(layers));
    if was != g.has_glass() { crate::layer::refresh_glass(g, layers); }
}

fn save_retry(tries: &mut u8) -> Option<u32> {
    const BACKOFF: [u32; 5] = [1000, 2000, 5000, 15000, 30000];
    let ms = *BACKOFF.get(*tries as usize)?;
    *tries += 1;
    Some(ms)
}

fn can_raise_panel(kind: &Kind, view_full: bool) -> bool {
    !view_full && !matches!(kind, Kind::Settings)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BarExposure {
    /// 窗口被桌面（Win+D 等）压在下面，实际不可见
    HiddenByDesktop,
    /// 窗口在采样行 y 上露出的水平物理像素区间（可能为空：被其他弹窗/浮窗盖住了该行）
    Visible(Vec<(i32, i32)>),
}

/// 从可见水平区间 spans 中扣除遮挡区间 [cut_l, cut_r)
fn subtract_span(spans: &mut Vec<(i32, i32)>, cut_l: i32, cut_r: i32) {
    if cut_r <= cut_l { return; }
    let mut out = Vec::with_capacity(spans.len() + 1);
    for &(l, r) in spans.iter() {
        if cut_r <= l || cut_l >= r {
            out.push((l, r));
        } else {
            if cut_l > l { out.push((l, cut_l)); }
            if cut_r < r { out.push((cut_r, r)); }
        }
    }
    *spans = out;
}

/// 优先采用 DWM 去除隐形边框后的可见矩形；仅当它与 GetWindowRect 偏差合理（未滞后一帧）时生效
fn pick_visible_rect(wr: RECT, ef: Option<RECT>) -> Option<RECT> {
    if wr.right <= wr.left || wr.bottom <= wr.top { return None; }
    let use_ef = ef.filter(|e| {
        e.right > e.left && e.bottom > e.top
            && (e.left - wr.left).abs() <= 32 && (wr.right - e.right).abs() <= 32
            && (e.top - wr.top).abs() <= 32 && (wr.bottom - e.bottom).abs() <= 32
    });
    Some(use_ef.unwrap_or(wr))
}

fn visible_rect(h: HWND) -> Option<RECT> {
    let mut wr = RECT::default();
    unsafe { GetWindowRect(h, &mut wr).ok()?; }
    let mut ef = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut ef as *mut _ as _, size_of::<RECT>() as u32).is_ok()
    };
    pick_visible_rect(wr, ok.then_some(ef))
}

/// 窗口矩形是否在当前屏幕上真实贴合顶栏（或底栏）并覆盖足够宽度
fn covers_bar_edge(win: RECT, screen: RECT, edge: i32, low: bool, zoomed: bool) -> bool {
    let sw = screen.right - screen.left;
    if sw <= 0 || win.right <= win.left || win.bottom <= win.top { return false; }
    let ix = win.right.min(screen.right) - win.left.max(screen.left);
    if ix <= 0 { return false; }
    let spans_y = if low { win.top < edge - 4 && win.bottom > screen.top } else { win.bottom > edge + 4 && win.top < screen.bottom };
    if !spans_y { return false; }
    if zoomed { return ix >= sw / 2; }
    let touches_edge = if low { win.bottom >= edge - 2 } else { win.top <= edge + 2 };
    touches_edge && ix >= sw * 95 / 100
}

/// 计算贴着顶栏（或底栏）内侧的取色起点纵坐标（向下连取 ROWS 行取中位色），并限制在屏幕范围内
fn bar_sample_y(win: RECT, screen: RECT, edge: i32, low: bool) -> i32 {
    if screen.bottom <= screen.top { return screen.top; }
    let y = if low { win.bottom.min(edge) - 4 } else { win.top.max(edge) + 1 };
    y.clamp(screen.top, (screen.bottom - crate::wall::ROWS).max(screen.top))
}

/// 仅沿用同样处于「跟随窗口颜色」模式时的上次颜色，不把「加深/纯黑」模式的 0 当作颜色
fn prev_match_color(over: Option<(u8, u32)>) -> Option<u32> {
    over.filter(|o| o.0 == 2).map(|o| o.1)
}

pub(crate) fn is_desktop_window(p: HWND) -> bool {
    if p == unsafe { GetDesktopWindow() } { return true; }
    let Some((shell, pid)) = crate::layer::desktop_shell() else { return false };
    if p == shell { return true; }
    if taskbar::pid_of(p) != pid { return false; }
    let mut name = [0u16; 32];
    let n = unsafe { GetClassNameW(p, &mut name) } as usize;
    let class = &name[..n];
    (class.iter().copied().eq(view::WORKER_CLASS.encode_utf16()) || class.iter().copied().eq("Progman".encode_utf16()))
        && crate::layer::hosts_desktop(p, pid)
}

/// 异常遮挡判定：仅在被普通非置顶窗口（含桌面）或 Win+D 升起的系统桌面壳盖住时触发恢复；
/// 屏幕键盘、置顶便签、画中画等外部主动置顶窗口保持在上方，不与之争抢置顶。
pub(crate) fn occludes_topmost(topmost: bool, desktop_shell: bool) -> bool {
    !topmost || desktop_shell
}

pub(crate) fn sunk_occluder(h: HWND) -> bool {
    occludes_topmost(crate::gfx::on_top(h), false) || is_desktop_window(h)
}

/// 常驻栏、岛和音柱按从底到顶的次序恢复，整组共用最低的相交外部置顶窗作为上界。
pub(crate) fn raise_residents(chain: &[&Surface]) -> bool {
    raise_residents_with(chain, |h| taskbar::pid_of(h) != std::process::id(), is_desktop_window)
}

pub(crate) fn raise_residents_with(chain: &[&Surface], external: impl Fn(HWND) -> bool, desktop: impl Fn(HWND) -> bool) -> bool {
    let Some((top, lower)) = chain.split_last() else { return false };
    if chain.iter().any(|s| s.blocked_by_transient()) { return false; }
    let ceiling = tasks::top_windows().into_iter().rev().find(|&h| {
        let mut r = RECT::default();
        visible_top(h) && external(h) && !desktop(h) && unsafe { GetWindowRect(h, &mut r) }.is_ok()
            && chain.iter().any(|s| overlaps(s.bounds(), r))
    });
    let Some(ceiling) = ceiling else { return chain.iter().all(|s| s.raise_checked()) };
    // 没权限紧跟上界时只往下找，不能穿过桌面壳，也不能回退到绝对置顶。
    let next = |h| unsafe { GetWindow(h, GW_HWNDNEXT) }.ok().filter(|&w| on_top(w) && !desktop(w));
    // 先排音柱。上界不可用时可暂借仍在置顶层的岛（含玻璃），再把岛接回音柱后面。
    let anchor = crate::layer::below_ceiling(ceiling, next, |h| {
        if h == crate::tray::own() || top.contains_hwnd(h) { return None; }
        top.raise_behind(h).then_some(h)
    });
    if anchor.is_none() { return false; }
    let mut tail = top.under_hwnd().unwrap_or(top.hwnd);
    for s in lower.iter().rev() {
        if !s.raise_behind(tail) { return false; }
        tail = s.under_hwnd().unwrap_or(s.hwnd);
    }
    true
}

fn is_transparent_overlay(p: HWND) -> bool {
    let ex = unsafe { GetWindowLongW(p, GWL_EXSTYLE) as u32 };
    if ex & WS_EX_TRANSPARENT.0 != 0 { return true; }
    if ex & WS_EX_LAYERED.0 != 0 {
        let (mut alpha, mut flags) = (255u8, LAYERED_WINDOW_ATTRIBUTES_FLAGS(0));
        if unsafe { GetLayeredWindowAttributes(p, None, Some(&mut alpha), Some(&mut flags)) }.is_ok()
            && flags.contains(LWA_ALPHA) && alpha == 0
        {
            return true;
        }
    }
    false
}

struct BarOwn {
    bar: HWND,
    bar_sensor: HWND,
    dock: HWND,
    dock_sensor: HWND,
    dock_plate: Option<RECT>,
}

/// 沿 Z 序向上检查窗口 h 在采样行 y 的可见性：
/// - 若上方存在覆盖本屏的桌面窗口（Progman / 承载 SHELLDLL_DefView 的 WorkerW），说明处于显示桌面（Win+D），返回 HiddenByDesktop；
/// - 否则扣掉上方可见不透明浮窗/面板在 y 行的遮挡区间，只留下 h 自己露出的水平范围。
///   本屏 Dock 按实际画出的底板范围扣减（收起时不扣减），并跳过近乎透明的边缘感应条。
fn bar_window_exposure(h: HWND, win: RECT, screen: RECT, y: i32, own: &BarOwn) -> BarExposure {
    let mut spans = vec![(win.left.max(screen.left), win.right.min(screen.right))];
    let mut cur = h;
    for _ in 0..1024 {
        let Ok(p) = (unsafe { GetWindow(cur, GW_HWNDPREV) }) else { break };
        if p.0.is_null() || p == cur { break; }
        cur = p;
        if p == own.bar || p == own.bar_sensor || p == own.dock_sensor { continue; }
        if !unsafe { IsWindowVisible(p).as_bool() && !IsIconic(p).as_bool() } { continue; }
        if tasks::cloaked(p) != 0 || crate::fx::is_faded(p) { continue; }
        if is_transparent_overlay(p) { continue; }
        let pr = if p == own.dock {
            let Some(pr) = own.dock_plate else { continue };
            pr
        } else {
            let Some(pr) = visible_rect(p) else { continue };
            if is_desktop_window(p) && overlaps(pr, screen) {
                return BarExposure::HiddenByDesktop;
            }
            pr
        };
        if pr.top < y + crate::wall::ROWS && pr.bottom > y {
            subtract_span(&mut spans, pr.left, pr.right);
        }
    }
    BarExposure::Visible(spans)
}

/// 新提顶的窗口，或定时检查时确实遮住感应条的窗口（后者只影响该屏）。
pub(crate) struct Obstruction {
    pub(crate) hwnd: HWND,
    bounds: RECT,
    monitor: Option<isize>,
}

impl Obstruction {
    pub(crate) fn new(s: &Surface) -> Self {
        Self { hwnd: s.hwnd, bounds: s.bounds(), monitor: None }
    }

    fn affects(&self, mon: isize, area: RECT) -> bool {
        self.monitor.is_none_or(|m| m == mon) && overlaps(self.bounds, area)
    }
}

/// (显示器，根窗口) -> 本次需要避开的遮挡窗口。每轮只留下仍显示、非全屏的根。
type PendingOverlays = HashMap<(isize, isize), Vec<HWND>>;

struct OverlayPass {
    previous: PendingOverlays,
    pending: PendingOverlays,
    retry: bool,
}

impl OverlayPass {
    fn should_raise(&mut self, key: (isize, isize), sources: impl Iterator<Item = HWND>,
        check: impl FnOnce(&[HWND]) -> Coverage) -> bool {
        let mut waiting = self.previous.remove(&key).unwrap_or_default();
        // 插件等首次显示只处理自己的遮挡。旧请求留给下一次定时检查。
        let mut targets = if self.retry { std::mem::take(&mut waiting) } else { Vec::new() };
        for h in sources {
            if !targets.contains(&h) { targets.push(h); }
        }
        if !targets.is_empty() {
            match check(&targets) {
                Coverage::Covered => return true,
                Coverage::Clear => {}
                Coverage::SkipRaise => {
                    for h in targets {
                        if waiting.len() == 48 { break; }
                        if !waiting.contains(&h) { waiting.push(h); }
                    }
                }
            }
        }
        if !waiting.is_empty() { self.pending.insert(key, waiting); }
        false
    }
}

fn chain_coverage(nodes: impl Iterator<Item = Coverage>) -> Coverage {
    let mut result = Coverage::Clear;
    for node in nodes {
        match node {
            Coverage::SkipRaise => return Coverage::SkipRaise,
            Coverage::Covered => result = Coverage::Covered,
            Coverage::Clear => {}
        }
    }
    result
}

impl App {
    pub fn new(ctl: HWND, top: HWND, bot: HWND) -> windows::core::Result<App> {
        // 上次导入到一半就断了的，先放回原来的再读设置
        crate::backup::recover(&crate::config::dir());
        let mut cfg = Config::load();
        if cfg.first_run {
            cfg.pins = import_pins();
            if !cfg!(feature = "shot") { crate::settings::onboarding::prepare(&mut cfg); }
        }
        // 安装器仅在用户主动勾选时传入。未勾选的升级保留原有选择。
        let enable_admin = !cfg.admin && !cfg!(feature = "shot")
            && std::env::args().nth(1).as_deref() == Some("--enable-admin") && admin::useful();
        if enable_admin { cfg.admin = true; }
        if cfg.first_run || enable_admin { cfg.save(); }
        crate::catalog::recover(&crate::config::dir());
        // 先读插件：主题要在建窗口之前换好
        let mut plugins = crate::plugin::Host::default();
        if !cfg.plugins.is_empty() { plugins.load(&cfg, false); }
        cfg.adopt(&plugins.enlist(&cfg.plugins));
        cfg.dress(plugins.looks(&cfg.plugins));
        let mut g = Gfx::new(cfg.render)?;
        look(&mut g, &cfg, &mut []);
        let all = view::displays();
        let view::Info { id, mon, rect: screen, scale, hz, .. } = all[view::pick_home(&all, &cfg.home)].clone();
        let mut a = App {
            icons: Icons::new(ctl), tasks: Tasks::new(), scout: tasks::Scout::new(ctl.0 as isize), ime_ask: sys::ImeAsk::new(ctl.0 as isize), born_wait: vec![], relay: false, relay_dock: false, back: false, shape: 0, fit_on: false, layer_due: false, osd_fade: crate::fade::Fade::new(), wins: vec![], fg: 0, game: Default::default(), mru: vec![], flash: HashSet::new(), tray_blink: Default::default(),
            bar: Bar::new(&g, scale)?, dock: Dock::new(&g, scale)?, pop: None, toast: None, audio: sys::Audio::new(ctl),
            pending_overlays: RefCell::default(),
            top: AppBar::new(top, ABE_TOP), bot: AppBar::new(bot, ABE_BOTTOM), full: false, full_win: 0, pending: false, cfg_unsaved: false, cfg_save_try: 0, look: (0, 0, String::new()), closed_at: None,
            pop_from: String::new(), pressed: String::new(), win_order: vec![], tray_at: None, tray_menu: None, pending_launch: None, note_opened: vec![], pending_alerts: vec![], tray_drag: None, no_fx: vec![], redo_icon: vec![], fronts: vec![], fanning: false, busy: false, at_corner: (0, 0),
            plugins, hot: 0, hot_bad: vec![], apps_as: None, apps_next: None, icons_due: false, status_due: false, prefs: None, prefs_on: 0, tall: Default::default(), island: None, osd: None, isle: Default::default(), undo: None, undo_look: None, eq: None, level: Default::default(), lift: Default::default(), lift_at: Instant::now(), apps_geo: Default::default(), panel_nav: Default::default(), panel_in: None, panel_sent: String::new(), panel_wait: None, wheel: 0, dance: false, beating: false, beat_at: Instant::now(), eq2: None, born: Instant::now(),
            sub: None, menu_sub_hwnd: 0, leave: false, eat: false, extra: Default::default(), used: Default::default(), caret: Default::default(), shimmer: Default::default(), loading: Default::default(), glide: Default::default(), seen: Default::default(), note_open: Default::default(), cards: Default::default(), wraps: Default::default(), pack: pack(), arts: vec![], arts_of: vec![], shots: HashMap::new(), shot_i: 0, alt_tab_reg: false, switcher: Default::default(), switcher_cache: None,
            pending_wake: None,
            g, cfg, ctl, scale, hz, screen, id, mon, rest: vec![], at: None, listers: vec![], st: Default::default(), room: vec![], spring: None, layers: vec![], start_at: Instant::now(),
        };
        a.rebuild_rest(&all);
        a.wall();
        crate::desk::remember();
        // 守护进程先就位，才允许隐藏任务栏
        if a.cfg.hide_taskbar {
            if taskbar::spawn_watchdog() { taskbar::hide(); } else { log("守护进程启动失败，保留系统任务栏"); }
        }
        // 卡死后要靠它重启；窗口动画预先关掉的系统过渡，异常退出后也由它还原
        else if !cfg!(feature = "shot") { taskbar::spawn_watchdog(); }
        a.look_under();
        tray::badges(a.cfg.badges);
        if a.cfg.tray_host { tray::start(ctl); }
        if a.cfg.admin { admin::start(ctl); }
        a.arts_sync();
        a.arrange();
        tasks::set_shots_enabled(a.cfg.previews);
        if a.cfg.previews && !cfg!(feature = "shot") { tasks::load_shots(); }
        a.fg = unsafe { GetForegroundWindow().0 as isize };
        a.refresh();
        for w in &a.wins {
            let h = tasks::hw(w.hwnd);
            if unsafe { IsIconic(h) }.as_bool() { crate::zorder::minimized(h, None); }
        }
        a.bar_status();
        a.isle_output();
        sys::watch_net(ctl);
        tasks::watch_bin(ctl);
        sys::watch_desktops(ctl);
        if !cfg!(feature = "shot") || std::env::var_os("DESKGLAZE_HOT").is_some() { crate::hot::watch(ctl); }
        notify::start(ctl);
        notify::own(a.cfg.own_toasts);
        a.arm_clock();
        a.timer(T_IME, 1000);
        a.timer(T_TIPS, 250);
        a.timer(T_TRIM, 8000);
        a.timer(T_RESERVE, 1200);
        a.timer(T_WARM, 5000);
        a.timer(T_DESK, 3000);
        if !cfg!(feature = "shot") { a.timer(T_UPDATE, 30_000); }
        crate::watch_windows(&a.cfg, true);
        fx::desktop_clicks(a.cfg.desk_dbl);
        crate::winkey::set_target(ctl);
        crate::winkey::ui_heartbeat();
        a.hotkeys();
        a.fit_arm();
        a.corner_arm();
        if !a.cfg.plugins.is_empty() {
            a.sync_dock();
            a.plug_sync();
        }
        if a.cfg.first_run && !cfg!(feature = "shot") { a.open_guide(); }
        Ok(a)
    }

    /// 核对中英文状态，ask 时连同是哪个输入法。在后台问，问到了走 ime_got
    fn ime_poll(&mut self, ask: bool) {
        // 没显示输入法状态就不去询问
        if !self.shows("ime") { return self.ime_show(Default::default()); }
        // 焦点在自己的窗口里，之后又没动过键盘鼠标：不会变，不用每秒让界面线程上的输入法组件答一遍
        let last = sys::last_input().0;
        if !ask && sys::ours_front() && self.st.tip_at.is_some_and(|t| (t.0, t.1) == (self.fg, last)) { return; }
        if ask { self.st.tip_at = Some((self.fg, sys::last_input().0, Instant::now())); }
        self.ime_ask.ask(self.fg, ask);
    }
    fn ime_got(&mut self) {
        let Some(n) = sys::ime_now() else { return };
        if let Some(t) = n.tip { self.st.tip = t; }
        // 问的时候前台又换了：这个答案过时了，马上重问
        if n.fg != self.fg { if self.fg != 0 && !self.all_full() { self.ime_poll(false); } return; }
        if !self.shows("ime") { return; }
        let (pic, name) = if n.fits { n.file } else { Default::default() };
        // 画面正动着，这次没问：停下来再问
        let Some(s) = n.ime else { self.st.tip_at = None; return };
        self.ime_show((s, pic, name));
    }
    fn ime_show(&mut self, (s, pic, name): (String, String, String)) {
        if s != self.st.ime || pic != self.st.ime_pic || name != self.st.ime_name { (self.st.ime, self.st.ime_pic, self.st.ime_name) = (s, pic, name); self.draw_bars(); }
    }
    pub fn timer(&self, id: usize, ms: u32) { unsafe { SetTimer(Some(self.ctl), id, ms, None); } }
    pub fn untimer(&self, id: usize) { unsafe { let _ = KillTimer(Some(self.ctl), id); } }

    /// 保存失败后独立重试，不用等插件再写一次。
    pub fn save_cfg(&mut self) -> bool {
        if self.cfg.save() {
            self.cfg_unsaved = false;
            self.cfg_save_try = 0;
            self.untimer(T_SAVE);
            return true;
        }
        self.cfg_unsaved = true;
        if let Some(ms) = save_retry(&mut self.cfg_save_try) { self.timer(T_SAVE, ms); }
        false
    }

    fn arm_clock(&self) {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let ms = if self.cfg.secs() && self.shows("clock") { 1000 - t.wMilliseconds as u32 } else { (60 - t.wSecond as u32) * 1000 - t.wMilliseconds as u32 };
        self.timer(T_CLOCK, ms + 5);
    }

    fn sync_alt_tab_hotkeys(&mut self) {
        if self.cfg.alt_tab && !self.alt_tab_reg {
            let ok1 = unsafe { RegisterHotKey(Some(self.ctl), HOT_ALTTAB_NEXT as i32, MOD_ALT | MOD_NOREPEAT, crate::winkey::ALT_TAP.0 as u32) }.is_ok();
            let ok2 = unsafe { RegisterHotKey(Some(self.ctl), HOT_ALTTAB_PREV as i32, MOD_ALT | MOD_SHIFT | MOD_NOREPEAT, crate::winkey::ALT_TAP.0 as u32) }.is_ok();
            if ok1 && ok2 {
                self.alt_tab_reg = true;
                crate::winkey::ui_heartbeat();
                crate::winkey::set_alt_tab(!cfg!(feature = "shot"), false);
            } else {
                log("Alt+Tab 快捷键不可用");
                unsafe {
                    let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_NEXT as i32);
                    let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_PREV as i32);
                }
                crate::winkey::set_alt_tab(false, false);
            }
        } else if !self.cfg.alt_tab && self.alt_tab_reg {
            crate::winkey::set_alt_tab(false, false);
            unsafe {
                let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_NEXT as i32);
                let _ = UnregisterHotKey(Some(self.ctl), HOT_ALTTAB_PREV as i32);
            }
            self.alt_tab_reg = false;
            self.switcher_cancel_any(0);
        }
        crate::winkey::set_alt_tab_skip_full(self.cfg.alt_tab_skip_full);
    }

    fn hotkeys(&mut self) {
        for i in 1..=self.hot { unsafe { let _ = UnregisterHotKey(Some(self.ctl), i as i32); } }
        self.hot_bad.clear();
        self.hot = self.cfg.hotkeys.len();
        let mut win = false;
        let mut doubles: Vec<(u8, usize, bool, u64)> = vec![];
        for (i, h) in self.cfg.hotkeys.iter().enumerate() {
            if let Some(m) = crate::winkey::parse_double(&h.keys) {
                if doubles.iter().any(|d| d.0 == m) {
                    log(&format!("快捷键冲突: {}", h.keys));
                    self.hot_bad.push(h.keys.clone());
                } else {
                    use std::hash::{Hash, Hasher};
                    let mut hs = std::collections::hash_map::DefaultHasher::new();
                    (i + 1, &h.target, &h.args).hash(&mut hs);
                    let vk = crate::winkey::double_vk(m).0 as u32;
                    let via_hk = unsafe { RegisterHotKey(Some(self.ctl), i as i32 + 1, crate::winkey::double_mod(m) | MOD_NOREPEAT, vk) }.is_ok();
                    if !via_hk { log(&format!("双击快捷键未能注册原生热键（将回退为消息投递）: {}", h.keys)); }
                    doubles.push((m, i + 1, via_hk, hs.finish()));
                }
                continue;
            }
            let key = sys::parse_hotkey(&h.keys);
            let ok = key.is_some_and(|(m, k)| unsafe { RegisterHotKey(Some(self.ctl), i as i32 + 1, HOT_KEY_MODIFIERS(m) | MOD_NOREPEAT, k) }.is_ok());
            if !ok { log(&format!("快捷键不可用: {}", h.keys)); self.hot_bad.push(h.keys.clone()); }
            win |= ok && key.is_some_and(|k| k.1 == crate::winkey::TAP.0 as u32);
        }
        // 离屏自检不碰键盘
        let shot = cfg!(feature = "shot");
        if shot { doubles.clear(); }
        crate::winkey::configure(win && !shot, self.ctl.0 as isize, &doubles, false);
        admin::keys(win);
        self.sync_alt_tab_hotkeys();
    }
    /// 快捷键打开插件面板：与点顶栏插件图标完全同一条路径（锚点、动画、toggle 语义一致）；
    /// 插件不在顶栏显示时锚在屏幕中间上方
    pub fn open_plugin(&mut self, id: &str) {
        let Some(i) = self.plugins.list.iter().position(|p| p.id == id && p.on) else {
            return log(&format!("快捷键指向的插件不存在或未启用: {id}"));
        };
        let w = (self.screen.right - self.screen.left) as f32 / self.scale;
        let r = self.bar.rect(&Hit::Plug(i));
        match self.plugins.list[i].panel.as_str() {
            "custom" => { let at = if self.plugins.list[i].panel_float { At::Spot } else if r.w > 0.0 { At::Mid(r.x + r.w / 2.0) } else { At::Mid(w / 2.0) }; self.open_panel(id, at) }
            "monitor" => self.open_monitor(At::BelowRight(if r.w > 0.0 { r.x + r.w } else { w - 8.0 })),
            _ => log(&format!("插件没有面板，快捷键无事可做: {id}")),
        }
    }
    fn hotkey(&mut self, i: usize) {
        // Alt+Tab 步进由 WM_ALTTAB 唤醒进程内队列严格按 FIFO 驱动，WM_HOTKEY 仅负责获取 Win32 前台切换锁豁免
        if i == HOT_ALTTAB_NEXT || i == HOT_ALTTAB_PREV {
            if let Some(v) = self.switcher_open_view() {
                self.at_view(v, |a| {
                    if let Some(p) = &a.pop {
                        if p.surf.shown.get() {
                            unsafe { let _ = SetForegroundWindow(p.surf.hwnd); }
                        }
                    }
                });
            }
            return;
        }
        let Some(h) = i.checked_sub(1).and_then(|i| self.cfg.hotkeys.get(i)).cloned() else { return };
        if let Some((id,key))=h.target.strip_prefix(":command:").and_then(|t|t.split_once(':')) {
            if self.plugins.list.iter().any(|p|p.on && p.id==id && p.ext.commands().any(|x|x.0==key)) {
                self.plugins.act(self.ctl,id,key,"");
            }
            return;
        }
        self.command(&h.target, &h.args);
    }
    /// 打开一个程序、网址，或者执行「:名称」命令。快捷键、插件的 open= 和 JS 的 desk.open 都走这里
    pub fn command(&mut self, target: &str, args: &str) {
        match target {
            ":apps" => self.open_apps(None),
            t if t.starts_with(":apps:") => match t[":apps:".len()..].parse::<u8>() {
                Ok(v) if (v as usize) < crate::launcher::VIEWS.len() => self.open_apps(Some(v)),
                _ => log(&format!("没有这种面板样式: {t}")),
            },
            ":settings" => self.open_by_code(4),
            t if t.starts_with(":settings:") => self.open_plugin_settings(&t[":settings:".len()..]),
            ":control" => self.open_by_code(1),
            ":monitor" => self.open_by_code(10),
            ":taskmgr" => tasks::launch(self.cfg.task_manager_target(), ""),
            ":autohide" => self.flip("autohide"),
            ":notes" => self.open_notes(),
            ":calendar" => self.open_by_code(2),
            ":tasks" => tasks::keys(&[VK_LWIN, VK_TAB]),
            ":desktop" | ":shot" | ":record" | ":cast" => tasks::system(target),
            ":lock" => sys::lock(),
            ":dnd" => self.flip("dnd"),
            ":dark" => sys::set_dark(!sys::dark()),
            ":prev" | ":playpause" | ":next" => { let c = match target { ":prev" => 0, ":next" => 2, _ => 1 }; self.bg(move || sys::media_cmd(c)); }
            t if t.starts_with(":plugin:") => self.open_plugin(&t[":plugin:".len()..]),
            t if t.starts_with(':') => log(&format!("没有这个命令: {t}")),
            t => tasks::launch(t, args),
        }
    }

    /// 运行到期的插件并安排下一次；没有启用插件时不留任何定时器
    pub fn plug_tick(&mut self) {
        if self.away() { return self.home(|a| a.plug_tick()); }
        if self.all_full() { return self.untimer(T_PLUG); }
        let fill = self.dock_fill();
        let bar = self.shows_plugs() || fill;
        self.plugins.theme(self.g.dark);
        let [b, d, i] = self.plugins.tick(self.ctl, sys::saver(), bar, self.cfg.tray_host);
        let seen = if self.plugins.counting() { self.plug_seen() } else { [false; 3] };
        let c = self.plugins.count(seen);
        // 灵动岛正展开着某个插件：算出它面板里的变量，有变量的过一会儿再算
        let page = self.isle_plug().and_then(|id| self.plugins.view(&id));
        if i || c[2] || page.is_some() { self.island_update(); }
        if b || c[0] {
            self.draw_bars();
            // 顶栏的插件正放在 Dock 上：有了内容才占位置，没有了就拿走
            if fill {
                let now = self.dock.items.iter().filter_map(|i| i.key.strip_prefix(crate::dock::FILL));
                if now.eq(self.fill_plugs().iter().map(|i| self.plugins.list[*i].id.as_str())) { self.dirty_docks(); } else { self.sync_dock(); }
            }
        }
        if d || c[1] { self.dirty_docks(); }
        match self.plugins.wait(bar, self.cfg.tray_host, seen).into_iter().chain(page).min() { Some(ms) => self.timer(T_PLUG, ms), None => self.untimer(T_PLUG) }
    }

    /// 哪些位置的插件现在看得见：[顶栏, Dock, 灵动岛]。看不见的倒计时不必每秒刷新
    fn plug_seen(&mut self) -> [bool; 3] {
        let mut s = [false, false, !self.full && self.island.as_ref().is_some_and(|i| i.visible())];
        self.each(|a| if !a.full { s[0] |= a.cfg.bar_on() && !a.bar.hidden() || a.dock_fill() && !a.dock.hidden(); s[1] |= a.cfg.dock_on() && !a.dock.hidden(); });
        s
    }

    /// 启用的插件变了：按需开关媒体监听、托盘插槽、灵动岛
    pub fn plug_sync(&mut self) {
        if self.away() { return self.home(|a| a.plug_sync()); }
        let (on, lyrics, online) = self.plugins.media_needs();
        media::want(on, lyrics, online, self.ctl);
        let slots = self.plugins.slots();
        let changed = !slots.is_empty() || self.bar.slot.host.is_some() || self.rest.iter().any(|v| v.bar.slot.host.is_some());
        tray::set_slots(slots);
        if changed { self.draw_bars(); }
        self.plug_tick();
        self.island_sync();
        self.anim();
        self.layer_sync();
    }

    /// 音乐动画：音乐条在单独的小图层上逐帧画（beat_tick）；这里只管歌词换句和进度
    pub fn anim(&mut self) {
        if self.away() { return self.home(|a| a.anim()); }
        let bar = self.bar.eq.filter(|_| self.cfg.bar_on() && !self.full);
        let open = self.island.as_ref().is_some_and(|i| i.open);
        let isle = self.island.as_ref().is_some_and(|i| i.visible() && i.flash.is_none()) && (self.plugins.at(plugin::Place::Island).any(|p| p.anim) || open) && self.isle_hears();
        let run = !self.full && (bar.is_some() || isle) && media::playing() && !sys::saver();
        crate::beat::want(run);
        self.dance = run;
        if run { self.beating = true; }
        if bar.is_none() { self.eq_off(); }
        if isle && run { self.island_draw(); }
        // 正在换句时逐帧，其余时候等到下一句
        let wait = media::get(|n| { let (v, c) = n.lines(); let p = n.position() + 0.15; let since = c.and_then(|c| v.get(c)).map(|l| p - l.0).unwrap_or(9.0); let next = v.get(c.map(|c| c + 1).unwrap_or(0)).map(|l| l.0 - p).unwrap_or(9.0); if open && since < crate::island::SLIDE + 0.03 { 15 } else { ((next * 1000.0) as u32).clamp(15, if open { 250 } else { 1000 }) } }).unwrap_or(250);
        if run && isle { self.timer(T_ANIM, wait); } else { self.untimer(T_ANIM); }
    }
    /// 每个显示帧一次：音柱跟着声音走，上得快、落得慢；停止播放后缓缓归零再歇下来
    /// 收起顶栏上的音柱。只藏不销毁：放着音乐进出全屏时，重建窗口要停顿几十毫秒
    fn eq_off(&self) { if let Some(q) = self.eq.as_ref().filter(|q| q.shown.get()) { q.show(false); } }
    fn beat_tick(&mut self) {
        let dt = self.beat_at.elapsed().as_secs_f32().min(0.05);
        self.beat_at = Instant::now();
        let to = if self.dance { crate::beat::bands().unwrap_or_else(|| { let p = self.audio.as_ref().map(|a| a.peak()).unwrap_or(0.0).powf(1.5); let t = self.born.elapsed().as_secs_f32(); std::array::from_fn(|i| p * (0.6 + 0.4 * (t * (7.0 + i as f32 * 1.7) + i as f32 * 1.9).sin())) }) } else { Default::default() };
        for (v, to) in self.level.iter_mut().zip(to) { *v += (to - *v) * (1.0 - (-dt / if to > *v { 0.028 } else { 0.13 }).exp()); }
        self.beating = self.dance || self.level.iter().any(|v| *v > 0.02);
        if !self.beating { self.level = Default::default(); }
        let (s, level, tall) = (self.scale, self.level, self.slot_tall());
        if let Some(r) = self.bar.eq.filter(|_| self.cfg.bar_on() && !self.full && self.bar.hide < 0.02) {
            if self.eq.is_none() { self.eq = Surface::bare(SURF_CLASS, false, s).ok().inspect(|s| s.pass()); }
            if let Some(q) = &mut self.eq {
                q.place(self.screen.left + (r.x * s) as i32, self.screen.top + (r.y * s) as i32 + self.bar.surf.y - self.screen.top, (r.w * s).round() as i32, ((r.h * s).round() as i32).max(tall));
                self.g.ink.set(self.bar.ink);
                let c = self.g.fg();
                self.g.ink.set(0);
                q.poke(|px, w, h| crate::island::bars_px(px, (w, h), R::new(s, r.h * 0.25 * s, (r.w - 2.0) * s, r.h * 0.5 * s), s, &level, c));
            }
        } else {
            // 顶栏滑走时立即隐藏悬浮音柱，避免停在半空
            self.eq_off();
        }
        let full = self.home_full();
        let Some(i) = &mut self.island else { self.eq2 = None; return };
        let vol = i.beat_c;
        let mut live = false;
        if let Some(r) = i.eq.filter(|_| !full && self.beating && i.surf.shown.get() && !i.moving()) {
            if self.eq2.is_none() { self.eq2 = Surface::bare(SURF_CLASS, false, s).ok().inspect(|s| s.pass()); }
            if let Some(q) = &mut self.eq2 {
                if !i.live && q.shown.get() { q.show(false); }
                q.place(i.surf.x + (r.x * s) as i32 - 1, i.surf.y + (r.y * s) as i32, (r.w * s).ceil() as i32 + 3, ((r.h * s).ceil() as i32 + 1).max(tall));
                let fx = |v: f32| v - v.floor();
                live = q.poke_ordered(
                    |px, w, h| crate::island::bars_px(px, (w, h), R::new(1.0 + fx(r.x * s), fx(r.y * s), r.w * s, r.h * s), s, &level, vol),
                    || raise_residents(&[&i.surf, q]));
            }
        }
        // 菜单等暂时挡住定位时，保留岛上那份音柱，下一帧再试。
        if std::mem::replace(&mut i.live, live) != live { self.island_draw(); }
        if let Some(q) = self.eq2.as_ref().filter(|q| !live && q.shown.get()) { q.show(false); }
    }

    pub fn wall(&mut self) {
        let mut v = vec![];
        self.each(|a| v.push((a.mon, a.screen, (a.cfg.bar_total() * a.scale) as i32)));
        crate::wall::load(self.ctl, v);
    }

    /// 设置变化后统一生效：只处理真正改变的部分
    pub fn apply(&mut self, old: &Config) {
        if self.away() { return self.home(|a| a.apply(old)); }
        // 配置可能整份换过
        self.mask();
        // 换了绘制方式：画布和存着的图片都要重建，先做，后面才画得出来
        if self.cfg.render != old.render { self.repaint(); }
        if self.cfg.lang != old.lang {
            // 农历没改过默认值时，跟着语言开关
            let same = self.cfg.lunar == crate::lang::zh();
            crate::lang::set(self.cfg.lang);
            if same { self.cfg.lunar = crate::lang::zh(); }
            self.cfg.localize();
            self.plugins.load(&self.cfg, true);
        }
        // 主题插件的设置、启用状态先更新，外观才是新的
        self.plugins.set(&self.cfg.sets);
        if self.cfg.plugins != old.plugins { self.plugins.sync(&self.cfg.plugins, false); }
        self.cfg.adopt(&self.plugins.enlist(&self.cfg.plugins));
        self.cfg.dress(self.plugins.looks(&self.cfg.plugins));
        let glass = self.g.has_glass();
        let (tone, ui) = (crate::tile::LOOK.load(SeqCst), view::ui());
        look(&mut self.g, &self.cfg, &mut self.layers);
        if tone != crate::tile::LOOK.load(SeqCst) { self.icons.clear(); }
        self.corner_arm();
        let n = self.cfg.clone();
        tray::badges(n.badges);
        if n.tray_host != old.tray_host { if n.tray_host { tray::start(self.ctl) } else { tray::stop() } }
        if !n.tray_drag { self.tray_drag_cancel(); }
        if n.admin != old.admin { if n.admin { admin::start(self.ctl) } else { admin::stop() } }
        if n.own_toasts != old.own_toasts { notify::own(n.own_toasts); }
        if n.previews != old.previews || tasks::shots_enabled() != n.previews {
            tasks::set_shots_enabled(n.previews);
            if !n.previews {
                self.shots.clear();
                self.each(|a| if matches!(a.pop, Some(Popup { kind: Kind::Preview(_), .. })) { a.close_pop(); });
            } else {
                self.remember_shots(None);
            }
        }
        if n.hide_taskbar != old.hide_taskbar {
            crate::desk::before_change();
            self.timer(T_DESK, 3000);
            if n.hide_taskbar { if taskbar::spawn_watchdog() { taskbar::hide(); } } else { taskbar::restore(true); }
            self.look_under();
            self.timer(T_RESERVE, 1200);
        }
        if n.hotkeys != old.hotkeys || n.alt_tab != old.alt_tab {
            if !n.alt_tab { self.switcher_cancel_any(0); self.switcher_cache = None; }
            self.hotkeys();
        }
        if n.alt_tab_skip_full != old.alt_tab_skip_full {
            crate::winkey::set_alt_tab_skip_full(n.alt_tab_skip_full);
        }
        if n.clock != old.clock || n.zones != old.zones || n.bar != old.bar { self.timer(T_CLOCK, 10); }
        if n.tile != old.tile { self.icons.apps_close(); self.icons.clear(); self.timer(T_WARM, 1500); }
        crate::watch_windows(&n, !self.game.active);
        if n.tray_blink != old.tray_blink || n.tray_host != old.tray_host { self.update_tray_blink(false); }
        fx::desktop_clicks(n.desk_dbl);
        if old.desk_dbl && !n.desk_dbl { crate::desk::restore_visibility(None); }
        self.save_cfg();
        // 换主位、改界面缩放要重建界面，放到这次操作之后
        if n.home != old.home || ui != view::ui() { self.timer(T_DISPLAY, 10); }
        self.prepare_layout(old);
        self.arts_sync();
        self.sync_dock();
        self.plug_sync();
        if n.isle_multi != old.isle_multi || n.isle_timers != old.isle_timers { self.island_update(); }
        let layer_look = |c: &Config| (
            (c.desk_ink, c.style, c.alpha, c.blur, c.finish, c.edge, c.shadow, c.shadow_dist, c.shadow_angle),
            (c.theme, c.palette, c.accent, c.accent_auto, c.tones, c.font),
        );
        if layer_look(&n) != layer_look(old) { self.layer_redraw(); }
        if glass != self.g.has_glass() {
            self.tray_drag_cancel();
            self.toast = None;
            self.sub = None;
            self.switcher_cache = None;
            if let Ok(i) = crate::island::Island::new(self.scale) { if self.island.is_some() { self.island = Some(i); self.island_update(); } }
            (self.eq, self.eq2) = (None, None);
            // 毛玻璃开关需要重建窗口，设置面板也一起重开
            self.rebuild_surfaces();
            self.prefs_rebuild();
        } else { self.arrange(); }
        self.fit_arm();
        self.over();
        self.each(|a| a.draw_pop());
        self.draw_prefs();
    }
    /// 图标插件有增减、换了图片：重新准备。返回图标是不是已经换好，要解压的稍后由 NOTE_ICONSET 告知
    pub fn arts_sync(&mut self) -> bool {
        let v: Vec<_> = self.plugins.arts(&self.cfg.plugins).into_iter().map(|s| { let t = s.stamp(); (s, t) }).collect();
        if v == self.arts_of { return false; }
        self.arts_of = v;
        match crate::iconset::load(self.arts_of.iter().map(|x| x.0.clone()).collect(), self.ctl.0 as isize) { Some(b) => { self.arts_put(b); true } None => false }
    }
    fn arts_put(&mut self, (sets, errs): (Vec<crate::iconset::Set>, Vec<(String, String)>)) {
        self.arts = sets;
        for (id, e) in errs {
            log(&format!("图标插件 {id}: {e}"));
            crate::plog::add(&id, "error", &e);
            if let Some(p) = self.plugins.list.iter_mut().find(|p| p.id == id) { p.err = e; }
        }
    }
    pub fn arts_draw(&mut self) {
        self.sync_dock();
        self.dirty_docks();
        self.draw_bars();
        self.each(|a| a.draw_pop());
        if self.toast.is_some() { self.draw_toast(); }
        self.draw_prefs();
    }
    pub fn reload(&mut self) {
        // 图片可能换了内容、名字没变
        self.arts_of.clear();
        let old = std::mem::replace(&mut self.cfg, Config::load());
        self.pack = pack();
        self.icons.clear();
        self.plugins.load(&self.cfg, true);
        self.apply(&old);
    }

    /// 屏幕底边被占用的高度（顶栏在底部时也算）；hide 为真时自动隐藏的 Dock 不算
    pub fn floor(&self, hide: bool) -> f32 {
        let c = &self.cfg;
        self.stack(c.dock_on() && c.dock_pos == 0 && !(hide && c.autohide), hide)
    }
    /// 屏幕底边的顶栏和 Dock 叠起来多高；dock 表示要不要算上 Dock
    fn stack(&self, dock: bool, hide: bool) -> f32 {
        let c = &self.cfg;
        // 自动隐藏的顶栏不占地方；上面还有一直显示的 Dock 时，Dock 的位置没变，仍要一起算
        let bar = if hide && c.bar_autohide && c.low() && !dock { 0.0 } else { c.bar_bot() };
        bar + if dock { self.dock.reserve(c) } else { 0.0 }
    }
    /// 各边要占的物理像素：左 上 右 下
    pub(crate) fn edges(&self) -> [i32; 4] {
        let c = &self.cfg;
        let px = |v: f32| (v * self.scale).round() as i32;
        let side = |p: u8| if c.dock_room() && c.dock_pos == p { px(self.dock.reserve(c)) } else { 0 };
        // 收起后给屏幕边缘留的一条缝，默认不留
        let thin = if c.bar_on() && c.bar_autohide && c.bar_sliver { 2 } else { 0 };
        let (top, low) = if c.low() { (0, thin) } else { (thin, 0) };
        let dock = c.dock_room() && c.dock_pos == 0;
        // 系统任务栏自己占的那一条不归我们预留；上面叠着 Dock 时才从屏幕底边一起算
        let bot = if dock || c.low() { self.stack(dock, true) } else { 0.0 };
        [side(1), px(c.top_reserve(self.bar.blocked)).max(top), side(2), px(bot).max(low)]
    }
    /// 看一眼系统任务栏还在不在底边、有多高；返回有没有变
    pub fn look_under(&mut self) -> bool {
        let new = taskbar::look_under();
        if new { self.mask(); }
        new
    }
    /// 占位、定位、重绘全部
    pub fn arrange(&mut self) { self.arrange_views(crate::desk::Change::Layout); }
    fn arrange_views(&mut self, change: crate::desk::Change) {
        let mut room = vec![];
        self.each(|a| room.push(a.edges()));
        if change.needs_snapshot(&self.room, &room) {
            crate::desk::before_change();
            self.timer(T_DESK, 3000);
        }
        // 改变占位后 Explorer 可能异步重排，不能只凭 AppBar 缓存判断登记成功。
        if room != self.room { self.timer(T_RESERVE, 500); }
        self.room = room;
        self.each(|a| a.arrange_one());
    }
    fn arrange_one(&mut self) {
        let [l, t, r, b] = self.edges();
        let dock = self.cfg.dock_room();
        // 顶栏和 Dock 都在底边时合成一条，免得系统把两条错开
        let bottom_bar = self.cfg.low() && b > 0 && !(dock && self.cfg.dock_pos == 0);
        if t > 0 || bottom_bar {
            self.top.side(if bottom_bar { ABE_BOTTOM } else { ABE_TOP });
            self.top.reserve(self.screen, if bottom_bar { b } else { t });
        } else { self.top.release(); }
        if dock {
            let (e, n) = match self.cfg.dock_pos { 1 => (ABE_LEFT, l), 2 => (ABE_RIGHT, r), _ => (ABE_BOTTOM, b) };
            self.bot.side(e);
            self.bot.reserve(self.screen, n);
        } else { self.bot.release(); }
        self.draw_bar();
        self.layout_dock();
    }

    /// Explorer 切换任务栏状态是异步的，可能冲掉占位；核对实际工作区，不符就重新登记
    fn check_reserve(&mut self) {
        if self.full { return; }
        let Some(r) = view::work_of(self.mon) else { return };
        let (e, s) = (self.edges(), self.screen);
        if r.left < s.left + e[0] || r.top < s.top + e[1] || r.right > s.right - e[2] || r.bottom > s.bottom - e[3] {
            self.top.release();
            self.bot.release();
            self.arrange_one();
        } else if self.cfg.hide_taskbar {
            // 系统任务栏可能停在任何一边；e 的顺序和 ABE_LEFT、TOP、RIGHT、BOTTOM 一致
            for (i, gap) in [r.left > s.left, r.top > s.top, r.right < s.right, r.bottom < s.bottom].into_iter().enumerate() {
                if gap && e[i] == 0 { taskbar::free_side(s, r, i as u32); }
            }
        }
    }

    /// 收起不抢焦点的面板
    pub fn quiet_close(&mut self) {
        if !self.fades().any(|p| p.quiet) { return; }
        self.each(|a| if a.pop.as_ref().is_some_and(|p| p.quiet) { a.close_pop(); });
    }
    /// 画布重建之后：存着的图片都是旧画布上的，全部丢掉重新读，再整个重画
    pub fn repaint(&mut self) {
        if self.away() { return self.home(|a| a.repaint()); }
        if let Err(e) = self.g.revive(self.cfg.render) { return log(&format!("重建画布失败: {e}")); }
        // 设置窗口可能是直接用显卡上屏的：画布换了，窗口也换一个
        self.prefs_rebuild();
        self.icons.clear();
        self.switcher_cache = None;
        self.switcher.clear_bitmaps();
        self.each(|a| { a.bar.tray.borrow_mut().clear(); a.dock.forget_cover(); });
        if let Some(i) = &mut self.island { i.forget_cover(); }
        self.redraw_all();
        self.island_update();
        self.draw_toast();
        self.layer_redraw();
    }
    pub fn redraw_all(&mut self) {
        self.each(|a| { a.draw_bar(); a.layout_dock(); a.draw_pop(); });
        self.draw_prefs();
    }

    pub fn dirty(&mut self) {
        if !self.pending { self.pending = true; self.timer(T_REFRESH, 60); }
    }

    /// 现在的窗口。只显示当前虚拟桌面的窗口时，别的桌面上的不列出；正在闪烁提醒的照样列，系统任务栏也是这样
    fn scan(&mut self) -> Vec<Win> {
        let mut v = self.tasks.list();
        for w in &mut v { w.away &= self.cfg.desk_here && !self.flash.contains(&w.hwnd); }
        v
    }

    /// 把窗口置为最近使用（不改动 self.fg，供设置窗口等自身界面使用）
    pub fn touch_mru(&mut self, id: isize) {
        if id == 0 { return; }
        self.mru.retain(|h| *h != id);
        self.mru.insert(0, id);
        self.mru.truncate(64);
    }

    /// 请后台重新枚举窗口，好了走 found
    pub(crate) fn refresh_soon(&mut self) -> Option<u64> {
        self.pending = false;
        let n = self.scout.ask();
        if n.is_none() { self.refresh(); }
        n
    }
    fn found(&mut self) {
        let Some(mut f) = tasks::found() else { return };
        self.tasks.z_order = f.z_order;
        for w in &mut f.wins { w.away &= self.cfg.desk_here && !self.flash.contains(&w.hwnd); }
        self.adopt(f.wins);
        // 等着做打开动画的新窗口：清单里有它了，才知道从哪个图标出来
        let (now, wait) = std::mem::take(&mut self.born_wait).into_iter().partition::<Vec<_>, _>(|b| b.1 <= f.seq);
        self.born_wait = wait;
        for (h, _) in now { self.born_open(h); }
    }
    fn born_open(&mut self, h: isize) { let s = self.spot_out(h); let _ = fx::send(fx::Cmd::Open(h, s)); }
    pub(crate) fn refresh(&mut self) {
        self.pending = false;
        let w = self.scan();
        self.adopt(w);
    }
    /// 换上刚枚举到的窗口
    fn adopt(&mut self, w: Vec<Win>) {
        let mut fg_changed = false;
        let f = unsafe { GetForegroundWindow() };
        if !f.0.is_null() && taskbar::pid_of(f) != std::process::id() {
            let id = f.0 as isize;
            if self.fg != id {
                self.fg = id;
                fg_changed = true;
                // 换了应用（Alt+Tab、弹出了新窗口）：不抢焦点的面板不会自己知道，这里替它收起
                if !crate::quiet::fresh() { self.quiet_close(); }
                self.each(|a| if a.dock.panel_game != 0 && a.dock.panel_game != id { a.close_pop(); });
                if self.plugins.wants_window() { self.plugins.window(&tasks::title_of(f), &tasks::exe_of(taskbar::pid_of(f)).unwrap_or_default()); }
            }
            self.mru.retain(|h| *h != id);
            self.mru.insert(0, id);
            self.mru.truncate(64);
            self.flash.remove(&id);
        }
        self.check_full();
        if fg_changed { self.heal_z_order(); }
        let ids = |v: &[Win]| v.iter().map(|w| (w.hwnd, w.key.clone(), w.mon, w.away)).collect::<Vec<_>>();
        let badges = |v: &[Win]| v.iter().map(|w| crate::dock::unread(&w.title)).collect::<Vec<_>>();
        let changed = ids(&w) != ids(&self.wins);
        let badge = changed || badges(&w) != badges(&self.wins);
        let mut focus_new = None;
        if let Some((key, fg0, t)) = self.pending_launch.as_ref() {
            let ms = t.elapsed().as_millis();
            if let Some(nw) = w.iter().find(|nw| nw.key == *key && !self.wins.iter().any(|ow| ow.hwnd == nw.hwnd)) {
                if crate::dock::should_focus_launched(key, ms, *fg0, self.fg, &nw.key, nw.hwnd) {
                    focus_new = Some(nw.hwnd);
                }
                self.pending_launch = None;
            } else if ms >= crate::dock::LAUNCH_FOCUS_MS || self.fg != *fg0 {
                self.pending_launch = None;
            }
        }
        // 收到关闭窗口事件时，暂停中的 QQ 音乐不一定会再发媒体事件。
        let player_changed = changed && self.island.is_some() && media::get(|n| {
            island::player_visible(&n.app, n.playing, &self.wins) != island::player_visible(&n.app, n.playing, &w)
        }).unwrap_or(false);
        self.wins = w;
        if player_changed { self.island_update(); self.anim(); }
        if self.pending_wake.as_ref().is_some_and(|a| self.wins.iter().any(|w| w.key == a.key)) {
            self.pending_wake = None;
            self.untimer(T_DOCK_WAKE);
        }
        crate::wincard::prune_mru(&mut self.mru, &self.wins, self.prefs.as_ref().map(|p| p.surf.hwnd.0 as isize));
        self.remember_shots(None);
        self.win_order.retain(|h| self.wins.iter().any(|w| w.hwnd == *h));
        for w in &self.wins { if !self.win_order.contains(&w.hwnd) { self.win_order.push(w.hwnd); } }
        if let Some(w) = self.wins.iter().find(|w| w.hwnd == self.fg) {
            let exe = w.exe.clone();
            self.pending_alerts.retain(|(e, _)| !e.eq_ignore_ascii_case(&exe));
            notify::seen(&exe);
        }
        // 正在显示的代记横幅若随后被应用自己的贴边弹窗顶替，立即收掉避免双弹窗
        if matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if n.is_local() && self.has_own_popup(&n.aumid)) {
            self.toast = None;
            self.untimer(T_TOAST);
            self.next_toast();
        }
        self.flash.retain(|h| self.wins.iter().any(|w| w.hwnd == *h));
        if fg_changed || badge { self.update_tray_blink(false); }
        if changed || self.dock.items.is_empty() { self.sync_dock(); } else { self.sync_tray_dock(); }
        self.check_icons();
        self.busy_tick();
        if let Some(h) = focus_new { tasks::activate(h); }
        // 只在看得见的内容变化时重绘（有些应用的标题每秒变很多次）
        let mut names = String::new();
        self.each(|a| names += &(a.active().map(|w| a.name_of(w)).unwrap_or_default() + "\n"));
        let look = (self.fg, self.flash.len(), names);
        self.over();
        if changed || badge || look != self.look {
            self.look = look;
            self.dirty_docks();
            self.draw_bars();
        }
        self.on_pop(|a| if let Some(Popup { kind: Kind::Preview(k), .. }) = &a.pop {
            let k = k.clone();
            if !a.wins.iter().any(|w| w.key == k && !w.away) { a.close_pop(); } else if changed { a.draw_pop(); }
        } else if matches!(a.pop, Some(Popup { kind: Kind::Switcher, .. })) {
            a.switcher_sync_live();
        });
        if changed && self.switcher.pending_show {
            self.switcher_sync_pending();
        }
    }

    /// 窗口报告图标变了，或应用换了排在最前的窗口：看看 Dock 上的图标要不要跟着换
    fn check_icons(&mut self) {
        let redo = std::mem::take(&mut self.redo_icon);
        let mut now = vec![];
        for i in self.rest.iter().map(|v| &v.dock).chain([&self.dock]).flat_map(|d| crate::dock::flat(&d.items).chain(&d.others)).filter(|i| i.follows()) {
            let f = (i.key.clone(), i.wins[0]);
            if now.contains(&f) { continue; }
            if redo.contains(&f.1) || !self.fronts.contains(&f) { self.icons.again(&i.icon_key(), &i.target, f.1, 96); }
            now.push(f);
        }
        self.fronts = now;
    }
    /// 让「不确定」的进度条动起来：只在有应用在忙、并且看得见时才计时
    fn busy_tick(&mut self) {
        let on = !self.all_full() && !sys::saver() && { let t = tray::TASKS.lock().unwrap(); self.wins.iter().any(|w| t.get(&w.hwnd).is_some_and(|t| t.state == 1)) };
        if on != self.busy {
            self.busy = on;
            if on { self.timer(T_BUSY, 66); } else { self.untimer(T_BUSY); }
            self.dirty_docks();
            if self.shows("tasks") { self.draw_bars(); }
        }
    }
    fn busy_draw(&mut self) {
        self.busy_tick();
        self.each(|a| {
            let (d, b) = ((a.dock.surf.x, a.dock.surf.y), (a.bar.surf.x, a.bar.surf.y));
            a.dock.sweep.draw(d, a.scale);
            a.bar.sweep.draw(b, a.scale);
        });
    }

    /// 窗口还看得见时留下预览帧（交给后台线程抓，帧存在 tasks 里）。
    /// 还没有缓存帧的可见窗口会优先全部排入队列，已有缓存的仍按每次最多两扇、3 秒冷却刷新以控 CPU。
    pub fn remember_shots(&mut self, key: Option<&str>) {
        if !self.cfg.previews {
            self.shots.clear();
            tasks::clear_shots();
            return;
        }
        if self.game.active || self.all_full() { return; }
        self.shots.retain(|h, _| self.wins.iter().any(|w| w.hwnd == *h));
        tasks::keep_shots(|h| self.wins.iter().any(|w| w.hwnd == h));
        let now = Instant::now();
        let cand: Vec<isize> = self.wins.iter().filter(|w| {
            let hw = tasks::hw(w.hwnd);
            // 非最小化的窗口由 DWM 实时预览；已接管收起动画的窗口只需先补一张兜底帧。
            // 其余窗口（含捕获降级时）仍由助手按原规则刷新。
            key.is_none_or(|k| w.key == k) && !unsafe { IsIconic(hw) }.as_bool() && !fx::is_faded(hw) && !tasks::self_drawn(hw)
                && !(fx::captures_preview(hw) && tasks::has_shot(w.hwnd))
        }).map(|w| w.hwnd).collect();
        if cand.is_empty() { return; }
        if key.is_some() {
            for h in cand { self.shots.insert(h, now); tasks::shoot(h); }
            return;
        }
        // 优先补齐所有尚无预览帧的可见窗口，避免 3 号以后的窗口最小化时没有缓存
        let mut missing = false;
        for &h in &cand {
            if !tasks::has_shot(h) && self.shots.get(&h).is_none_or(|t| now.duration_since(*t).as_millis() >= 3000) {
                self.shots.insert(h, now);
                tasks::shoot(h);
                missing = true;
            }
        }
        if missing { return; }
        let n = cand.len();
        self.shot_i %= n;
        let mut taken = 0;
        for i in 0..n {
            if taken == 2 { break; }
            let h = cand[(self.shot_i + i) % n];
            if self.shots.get(&h).is_some_and(|t| now.duration_since(*t).as_millis() < 3000) { continue; }
            self.shots.insert(h, now);
            tasks::shoot(h);
            taken += 1;
        }
        self.shot_i = (self.shot_i + taken.max(1)) % n;
    }

    fn corner_arm(&self) {
        let c = &self.cfg;
        if [c.hot_a, c.hot_b, c.hot_c, c.hot_d].iter().any(|v| *v > 0) { self.timer(T_CORNER, 80); } else { self.untimer(T_CORNER); }
    }
    /// 鼠标停在屏幕角落约 0.2 秒后触发一次，离开角落才能再次触发
    fn corner(&mut self) {
        let mut p = POINT::default();
        unsafe { let _ = GetCursorPos(&mut p); }
        let k = corner_of(self.screen, p.x, p.y);
        if k != self.at_corner.0 { self.at_corner = (k, 0); }
        // 全屏游戏、按着鼠标拖东西时不触发
        if k == 0 || self.full || unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 } { return; }
        self.at_corner.1 = self.at_corner.1.saturating_add(1);
        if self.at_corner.1 == 3 { self.corner_run(k); }
    }
    pub fn corner_run(&mut self, k: u8) {
        let c = &self.cfg;
        let win = |k| tasks::keys(&[VK_LWIN, k]);
        match [c.hot_a, c.hot_b, c.hot_c, c.hot_d][k as usize - 1] {
            1 => self.open_by_code(3), 2 => self.open_by_code(1), 3 => self.open_notes(), 4 => win(VK_TAB), 5 => tasks::system(":desktop"), 6 => sys::lock(), 7 => self.open_by_code(10), 8 => win(VK_S),
            _ => {}
        }
    }

    /// 只在有设置用得到窗口位置时才定时查看
    fn fit_arm(&mut self) {
        let mut on = self.cfg.bar_max != 0;
        self.each(|a| {
            a.bar.fit = None;
            if a.cfg.dodge() { on = true } else { a.dock.blocked = false }
            if a.cfg.dock_bends() { on = true } else { a.dock.over_win = false }
            if a.cfg.bar_dodge() { on = true } else { a.bar.blocked = false }
            a.bar.dirty = true;
        });
        self.fit_on = on;
        if on { self.timer(T_FIT, 350); self.fit_views(); } else { self.untimer(T_FIT); }
    }
    /// 各屏分别判断最大化状态，只有实际占位变化时才通知 Explorer 重新布局。
    fn fit_views(&mut self) {
        if !cfg!(feature = "shot") && self.cfg.bar_max != 0 {
            let f = unsafe { GetForegroundWindow() };
            let id = f.0 as isize;
            if id != 0 && id != self.fg && taskbar::pid_of(f) != std::process::id() {
                self.refresh();
            }
        }
        let mut changed = false;
        self.each(|a| {
            let before = a.cfg.top_reserve(a.bar.blocked);
            a.fit();
            changed |= before != a.cfg.top_reserve(a.bar.blocked);
        });
        if changed { self.arrange_views(crate::desk::Change::AutoHide); }
    }
    /// 菜单、面板还开着，或正按着/拖动图标时先不收起顶栏
    pub fn bar_busy(&self) -> bool {
        self.dock.panel_game != 0 || !self.bar.hidden() && (self.pop.is_some() || self.bar.hold.is_some() || (!self.away() && self.tray_drag.is_some()))
    }
    /// 切换模式或重新启用顶栏时，首次布局就要用当前窗口判断占位，避免误触发桌面整理。
    fn prepare_layout(&mut self, old: &Config) {
        let mut scanned = self.cfg.desk_here != old.desk_here;
        let desk = std::cell::LazyCell::new(DesktopCover::current);
        if scanned { self.wins = self.scan(); }
        self.each(|a| {
            if !a.cfg.dynamic_top() || old.view_bar_opts(&a.id).dynamic_top() { return; }
            // 新窗口可能还在等待延迟刷新。各屏共用一次即时扫描。
            if !scanned { a.wins = a.scan(); scanned = true; }
            a.bar.blocked = a.full || a.maxed(&desk);
        });
    }
    /// 窗口最大化、移动没有可靠的系统通知：隔一会儿看一眼，几次系统调用而已
    pub fn fit(&mut self) {
        if self.full {
            // 无边框全屏窗口不一定在窗口清单里，仍需让 fit_views 释放顶部占位。
            if self.cfg.dynamic_top() { self.bar.blocked = true; }
            return;
        }
        if self.cfg.bar_max != 0 {
            let n = self.bar_fit_state();
            if self.bar.fit != Some(n) {
                self.bar.fit = Some(n);
                self.over_one();
            }
        }
        // 顶栏和 Dock 在这一轮共用一次桌面查询，不需要避让时不查询。
        let desk = std::cell::LazyCell::new(DesktopCover::current);
        if self.cfg.bar_dodge() {
            let b = self.bar_area();
            let on = if self.cfg.bar_hide_when == 2 { self.covered(b, &desk) } else { self.maxed(&desk) };
            if on != self.bar.blocked { self.bar.blocked = on; self.bar.dirty = true; }
        }
        let bends = self.cfg.dock_bends();
        if !bends && !self.cfg.dodge() { return; }
        let d = self.dock_area();
        if bends {
            let on = self.covered(d, &desk);
            if on != self.dock.over_win { self.dock.over_win = on; self.dock.dirty = true; }
        }
        if !self.cfg.dodge() { return; }
        let on = if self.cfg.hide_when == 2 { self.covered(d, &desk) } else { self.maxed(&desk) };
        if on != self.dock.blocked { self.dock.blocked = on; self.dock.dirty = true; }
    }

    /// 开始菜单、搜索总在 Dock 上面，压住时让自动隐藏的 Dock 先收起，关了再回来。
    /// 关闭没有可靠的通知，开着时才定时看；刚出现时它可能还没到前台，多等一会儿
    fn start_check(&mut self) {
        let r = tasks::start_rect();
        self.each(|a| {
            let on = r.is_some_and(|r| a.cfg.dock_on() && a.cfg.autohide && crate::dock::meets(r, a.dock_area()));
            if on != a.dock.duck { a.dock.duck = on; a.dock.dirty = true; }
        });
        if r.is_some() || self.start_at.elapsed().as_millis() < 1000 { self.timer(T_START, 100); } else { self.untimer(T_START); }
    }

    /// 有没有看得见的窗口符合条件。先比位置，绝大多数窗口到这里就排除了；查询是否被隐藏要跨进程，放在最后
    fn any_win(&self, desk: &DesktopCover, hit: impl Fn(isize, RECT) -> bool) -> bool {
        self.wins.iter().any(|w| {
            let (h, mut r) = (tasks::hw(w.hwnd), RECT::default());
            unsafe { let _ = GetWindowRect(h, &mut r); }
            if !hit(w.hwnd, r) || !unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() } || tasks::cloaked(h) != 0 {
                return false;
            }
            !desk.hides(w.hwnd, r, self.screen)
        })
    }
    /// 有没有窗口压住这块屏上的区域
    fn covered(&self, d: RECT, desk: &DesktopCover) -> bool {
        self.any_win(desk, |h, r| crate::dock::presses(r, d, || unsafe { IsZoomed(tasks::hw(h)) }.as_bool(), || view::mon_of(h) == self.mon, || visible_rect(tasks::hw(h)).unwrap_or(r)))
    }
    /// 这块屏上有最大化或铺满的窗口。最大化的窗口四边会伸到隔壁屏几像素，按所在的屏判断
    fn maxed(&self, desk: &DesktopCover) -> bool {
        let s = self.screen;
        self.any_win(desk, |h, r| view::mon_of(h) == self.mon && (r.left <= s.left && r.right >= s.right && r.bottom >= s.bottom || unsafe { IsZoomed(tasks::hw(h)) }.as_bool()))
    }

    /// 判断窗口句柄 h 是否属于真实应用窗口（排除桌面、壁纸、系统壳与非任务栏工具窗）
    fn is_bar_app_window(&self, h: isize) -> bool {
        if h == 0 { return false; }
        if self.wins.iter().any(|w| w.hwnd == h) { return true; }
        let hw = tasks::hw(h);
        if view::is_shell(&tasks::class_of(hw)) || is_desktop_window(hw) { return false; }
        let ex = unsafe { GetWindowLongW(hw, GWL_EXSTYLE) as u32 };
        let app = ex & WS_EX_APPWINDOW.0 != 0;
        if !app && (ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0) { return false; }
        if !unsafe { GetPropW(hw, w!("ITaskList_Deleted")) }.0.is_null() { return false; }
        let root = unsafe { GetAncestor(hw, GA_ROOTOWNER) }.0 as isize;
        root != 0 && root != h && self.wins.iter().any(|w| w.hwnd == root)
    }

    fn bar_exposure(&self, h: HWND, win: RECT, y: i32) -> BarExposure {
        let own = BarOwn {
            bar: self.bar.surf.hwnd,
            bar_sensor: self.bar.sensor.hwnd,
            dock: self.dock.surf.hwnd,
            dock_sensor: self.dock.sensor.hwnd,
            dock_plate: self.dock.visible_plate(),
        };
        bar_window_exposure(h, win, self.screen, y, &own)
    }

    /// 这块屏上最近用过、当前真正露在桌面之上的应用窗口；没有时为 0
    fn recent_above_desktop(&self) -> isize {
        let (low, bh) = (self.cfg.low(), (self.cfg.bar_total() * self.scale).round() as i32);
        let edge = if low { self.screen.bottom - bh } else { self.screen.top + bh };
        self.mru.iter().copied().find(|&h| {
            if !self.wins.iter().any(|w| w.hwnd == h && w.mon == self.mon) { return false; }
            let hw = tasks::hw(h);
            if !unsafe { IsWindowVisible(hw).as_bool() && !IsIconic(hw).as_bool() } { return false; }
            if tasks::cloaked(hw) != 0 || crate::fx::is_faded(hw) { return false; }
            let Some(r) = visible_rect(hw) else { return false };
            let y = bar_sample_y(r, self.screen, edge, low);
            !matches!(self.bar_exposure(hw, r, y), BarExposure::HiddenByDesktop)
        }).unwrap_or(0)
    }

    /// 这块屏上最靠前的、实际可见的最大化（或贴边铺满）应用窗口；0 没有
    fn back_max(&self) -> isize {
        let (low, bh) = (self.cfg.low(), (self.cfg.bar_total() * self.scale).round() as i32);
        let edge = if low { self.screen.bottom - bh } else { self.screen.top + bh };
        let ordered = self.tasks.z_order.iter().copied()
            .filter(|h| self.wins.iter().any(|w| w.hwnd == *h))
            .chain(self.wins.iter().map(|w| w.hwnd).filter(|h| !self.tasks.z_order.contains(h)));
        for h in ordered {
            let w = tasks::hw(h);
            let (vis, zoomed) = unsafe { (IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool(), IsZoomed(w).as_bool()) };
            if !vis || view::mon_of(h) != self.mon || tasks::cloaked(w) != 0 || crate::fx::is_faded(w) { continue; }
            let Some(r) = visible_rect(w) else { continue };
            if !covers_bar_edge(r, self.screen, edge, low, zoomed) { continue; }
            let y = bar_sample_y(r, self.screen, edge, low);
            if !matches!(self.bar_exposure(w, r, y), BarExposure::HiddenByDesktop) {
                return h;
            }
        }
        0
    }

    fn bar_fit_state(&self) -> BarFit {
        let raw = self.front();
        let front = if self.is_bar_app_window(raw) { raw } else { self.recent_above_desktop() };
        let back = if self.cfg.bar_max_any { self.back_max() } else { 0 };
        let (zoomed, cloaked, behind_desktop, rect) = if front != 0 {
            let h = tasks::hw(front);
            let r = visible_rect(h).unwrap_or_default();
            let (low, bh) = (self.cfg.low(), (self.cfg.bar_total() * self.scale).round() as i32);
            let edge = if low { self.screen.bottom - bh } else { self.screen.top + bh };
            let y = bar_sample_y(r, self.screen, edge, low);
            let behind = r.right > r.left && r.bottom > r.top
                && matches!(self.bar_exposure(h, r, y), BarExposure::HiddenByDesktop);
            (
                unsafe { IsZoomed(h).as_bool() },
                tasks::cloaked(h) != 0 || crate::fx::is_faded(h),
                behind,
                [r.left, r.top, r.right, r.bottom],
            )
        } else {
            (false, false, false, [0; 4])
        };
        BarFit { raw, front, back, zoomed, cloaked, behind_desktop, rect }
    }

    /// 检查应用窗口 f 在当前屏上是否真实可见且贴合顶栏；符合时返回应设置的 bar.over
    fn bar_over_for(&self, f: isize, k: u8) -> Option<(u8, u32)> {
        if f == 0 { return None; }
        let h = tasks::hw(f);
        let (vis, zoomed) = unsafe {
            (IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool(), IsZoomed(h).as_bool())
        };
        if !vis || tasks::cloaked(h) != 0 || crate::fx::is_faded(h) { return None; }
        if view::mon_of(f) != self.mon { return None; }
        let r = visible_rect(h)?;
        let s = self.screen;
        let (low, bh) = (self.cfg.low(), (self.cfg.bar_total() * self.scale).round() as i32);
        let edge = if low { s.bottom - bh } else { s.top + bh };
        if !covers_bar_edge(r, s, edge, low, zoomed) { return None; }
        let y = bar_sample_y(r, s, edge, low);
        let spans = match self.bar_exposure(h, r, y) {
            BarExposure::HiddenByDesktop => return None,
            BarExposure::Visible(spans) => spans,
        };
        let c = if k == 2 {
            // 仅从目标窗口未被遮挡的水平区间取色；整行被弹窗/浮窗挡住时沿用上次窗口颜色
            crate::wall::row_spans(y, &spans)
                .or_else(|| prev_match_color(self.bar.over))
                .unwrap_or(0x202020)
        } else {
            0
        };
        Some((k, c))
    }

    /// 前台窗口最大化（或铺满到顶栏）时按设置改变顶栏颜色
    fn over(&mut self) {
        let mut mons = vec![];
        self.each(|a| {
            a.over_one();
            if (a.cfg.bar_on() || a.cfg.dock_on()) && !a.full { mons.push((a.mon, a.cfg.bar_on() && !a.cfg.low())); }
        });
        crate::seam::sync(mons);
    }
    fn over_one(&mut self) {
        let k = self.cfg.bar_max;
        if k == 0 || !self.cfg.bar_on() || self.full {
            self.bar.back = 0;
            if self.bar.over.take().is_some() { self.draw_bar(); }
            return;
        }
        self.bar.back = if self.cfg.bar_max_any { self.back_max() } else { 0 };
        let raw = self.front();
        // 桌面、壁纸、开始菜单与非应用工具窗不直接参与变色，改为查看它们后面最近露出的应用窗口
        let f = if self.is_bar_app_window(raw) { raw } else { self.recent_above_desktop() };
        let n = self.bar_over_for(f, k).or_else(|| self.bar_over_for(self.bar.back, k));
        if n != self.bar.over { self.bar.over = n; self.draw_bar(); }
    }

    fn check_full(&mut self) { self.check_full_for(unsafe { GetForegroundWindow() }); }

    pub(crate) fn check_full_for(&mut self, foreground: HWND) {
        let (was, mut any) = (self.full, false);
        let front = view::FullWindow::read(foreground);
        self.each(|a| {
            let previous = a.full_win;
            a.full_win = a.full_now(&front);
            let full = a.full_win != 0;
            if full == a.full { return; }
            // 只记多屏上的状态变化，限制日志量，不采集标题和进程路径。
            static CHANGES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if !a.rest.is_empty() && CHANGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 16 {
                let s = a.screen;
                let class = tasks::class_of(tasks::hw(if full { a.full_win } else { previous }));
                log(&format!("全屏避让 {} 屏幕=({}, {}) {}×{} 窗口类={class}", if full { "进入" } else { "退出" },
                    s.left, s.top, s.right - s.left, s.bottom - s.top));
            }
            any = true;
            a.full = full;
            // check_reserve 跳过全屏的显示器，副屏单独退出全屏也要补查。
            if !full { a.timer(T_RESERVE, 500); }
            if full {
                a.close_pop();
                a.bar.mouse = false;
                a.bar.hover = None;
                a.bar.surf.show(false);
                a.bar.sensor.show(false);
                a.place_slot(None);
                a.dock.mouse = None;
                a.dock.sensor.show(false);
            }
            // 退出全屏：顶栏、Dock 从屏幕边上滑出来。先按收起的样子画好再露面，不会闪一下
            if !full {
                if a.cfg.slide_fx && a.fx_ok() {
                    (a.bar.hide, a.dock.hide) = (1.0, 1.0);
                    (a.bar.last, a.dock.last) = (Instant::now(), Instant::now());
                }
                a.draw_bar();
                a.draw_dock();
                (a.bar.dirty, a.dock.dirty) = (true, true);
            }
            a.dock.surf.show(!full && a.cfg.dock_on());
            // 藏起来以后把玻璃收掉：留着的话，退出全屏时会先按原来的位置闪一下空底板，再滑出来
            if full { for s in [&a.bar.surf, &a.dock.surf] { s.glass(None, 0.0, 0.0); } }
        });
        let (main, rest) = (self.full_win, &self.rest);
        if self.game.update(self.cfg.game_mode, |id| id == main || rest.iter().any(|v| v.full_win == id)) {
            let resume = !self.game.active;
            crate::watch_windows(&self.cfg, resume);
            fx::arm(self.genie_ok() && self.born.elapsed().as_secs() > 3);
            if !resume { fx::tend(&[]); }
        }
        if !any { return; }
        self.over();
        // 每块屏都全屏时插件全部暂停。退出后等顶栏、Dock 滑到位再一起恢复，不和动画抢时间
        if self.all_full() { self.back = false; self.untimer(T_BACK); self.plug_tick(); } else { self.back = true; self.timer(T_BACK, 350); }
        if self.full != was {
            self.island_draw();
            if !self.full { self.isle_top(); }
            self.anim();
        }
    }

    fn update_tray_blink(&mut self, tick: bool) {
        // 变亮时也要刷新刚刚已读的图标。收在「更多」里的图标不用重画整条顶栏。
        let dirty = |a: &mut Self| {
            if a.bar.hits.iter().any(|(_, h)| matches!(h, Hit::Tray(w, id) if a.tray_blink.contains(*w, *id))) {
                a.bar.dirty = true;
            }
        };
        let was = self.tray_blink.active();
        if was { self.each(dirty); }
        if self.cfg.tray_host && self.cfg.tray_blink {
            let icons = tray::snap(|_| true);
            let tasks = tray::TASKS.lock().unwrap().clone();
            self.tray_blink.update(&icons, &self.wins, self.fg, &self.flash, &tasks);
        } else {
            if self.tray_blink.empty() { return; }
            self.tray_blink = Default::default();
        }
        let active = self.tray_blink.active();
        if !was && active { self.timer(T_TRAY_BLINK, 500); }
        if was && !active { self.untimer(T_TRAY_BLINK); }
        if tick { self.tray_blink.tick(); }
        if was || active {
            if active { self.each(dirty); }
            self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Tray, .. })) { a.pop_soon(); });
        }
    }

    pub fn bar_status(&mut self) {
        self.st.net = sys::net();
        self.st.battery = sys::battery();
        self.st.desks = sys::desktops();
        self.st.vol = self.audio.as_ref().and_then(|a| a.get());
    }

    pub fn info_async(&self) {
        let ui = self.ctl.0 as isize;
        let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let (wifi, bt) = sys::radios();
            let ssid = if wifi == Some(false) { None } else { crate::wifi::connected_ssid() };
            *INFO.lock().unwrap() = Some(Info { wifi, ssid, bt, media: sys::media(), bright: sys::brightness(), gear: if bt == Some(false) { vec![] } else { crate::gear::list() } });
            let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_INFO), LPARAM(0));
            CoUninitialize();
        });
    }
    /// 在工作线程执行后刷新控制中心
    pub fn bg(&self, f: impl FnOnce() + Send + 'static) {
        let ui = self.ctl.0 as isize;
        let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            f();
            std::thread::sleep(std::time::Duration::from_millis(250));
            let _ = PostMessageW(Some(HWND(ui as _)), WM_OPEN, WPARAM(100), LPARAM(0));
            CoUninitialize();
        });
    }

    pub fn animating(&self) -> bool { self.beating || self.lively() }
    /// 只有音柱在跳，而且还没到画下一次的时候：主循环接着等，不用每个显示帧都走一遍
    pub fn beat_rests(&self) -> bool { !self.beat_due() && !self.lively() }
    fn beat_due(&self) -> bool { self.beat_at.elapsed() >= BEAT }
    /// 音柱以外，有没有东西在动
    fn lively(&self) -> bool {
        let bar_anim = self.bar.dirty || self.bar.moving(&self.cfg.o, self.bar_busy())
            || self.rest.iter().any(|v| {
                let c = self.cfg.view_bar_opts(&v.id);
                let busy = v.dock.panel_game != 0 || !v.bar.hidden() && (v.pop.is_some() || v.bar.hold.is_some());
                v.bar.dirty || v.bar.moving(&c, busy)
            });
        self.fanning || self.relay || self.relay_dock || self.layer_due || self.osd.is_some() && self.osd_fade.moving() || self.fades().any(|p| p.restless()) || self.island.as_ref().is_some_and(|i| i.turning()) || crate::fade::busy() || self.fades().any(|p| p.fading()) || self.prefs_moving() || bar_anim || self.lift.borrow().iter().any(|l| l.moving()) || self.apps_drag_scrolling() || self.dock.dirty || self.dock.moving(&self.cfg) || self.rest.iter().any(|v| v.dock.dirty || v.dock.moving(&self.cfg)) || self.island.as_ref().is_some_and(|i| i.moving())
    }

    /// 开着的各个面板
    fn fades(&self) -> impl Iterator<Item = &Popup> {
        [&self.pop, &self.sub, &self.prefs].into_iter()
            .chain(self.rest.iter().flat_map(|v| [&v.pop, &v.sub]))
            .chain([&self.toast]).flatten()
    }
    /// 面板的打开、关闭动画按现在的设置来；打开或关闭面板之前调用
    pub fn pop_fx(&self) {
        let motion = self.fx_ok();
        self.glide.still.set(!motion);
        crate::fade::set(if self.cfg.panel_fx && motion { self.cfg.speed } else { 0.0 });
    }
    pub fn tick(&mut self) {
        // 音柱跟着音乐一直在跳，不算
        if self.fades().any(|p| p.restless() || p.fading()) || self.prefs_moving() || self.relay || self.relay_dock || self.dock.moving(&self.cfg) || self.bar.moving(&self.cfg.o, false) {
            sys::MOVED.store(unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }, std::sync::atomic::Ordering::Relaxed);
        }
        if self.layer_due { self.home(|a| a.layer_frame()); }
        if self.g.lost.get() { self.repaint(); }
        if self.g.grew() { self.timer(T_SLIM, SLIM_MS); }
        crate::fade::tick();
        for p in [&mut self.pop, &mut self.sub, &mut self.prefs, &mut self.toast].into_iter().chain(self.rest.iter_mut().flat_map(|v| [&mut v.pop, &mut v.sub])).flatten() { p.fade_step(); }
        if let Some(o) = self.osd.as_ref().filter(|_| self.osd_fade.moving()) {
            self.osd_fade.step();
            let (a, x, y) = self.osd_fade.pose(o.scale);
            o.pose(a, x, y);
        }
        let dock = std::mem::take(&mut self.relay_dock);
        if std::mem::take(&mut self.relay) { self.each(|a| { a.layout_dock(); a.bar.dirty = true; }); }
        else if dock { self.each(|a| { let was = a.bar.dirty; a.layout_dock(); a.bar.dirty = was; }); }
        if self.island.as_ref().is_some_and(|i| i.moving() || i.turning()) { self.island_tick(); }
        // 顶栏、灵动岛自己在动时，音柱要逐帧跟着
        if self.beating && (self.beat_due() || self.bar.dirty || self.bar.moving(&self.cfg.o, self.bar_busy()) || self.island.as_ref().is_some_and(|i| i.moving() || i.turning())) { self.beat_tick(); }
        if self.fanning { self.fanning = self.on_pop(|a| a.fan_tick()); }
        self.each(|a| a.drag_check());
        self.on_pop(|a| { a.lift_tick(); a.apps_drag_tick(); });
        if self.toast.as_ref().is_some_and(|p| p.stale) { self.draw_toast(); }
        // 设置窗口：有东西滑动时只画那一块；内容变了要整个画
        let whole = self.prefs.as_ref().is_some_and(|p| p.stale && !p.bit);
        if self.prefs_moving() || self.prefs.as_ref().is_some_and(|p| p.stale) {
            if self.glide.wheel.get().is_some() { self.glide.rolls(); }
            if let Some(p) = &mut self.prefs { p.scroll = self.glide.roll(p.scroll, p.max); } else { self.glide.cancel_wheel(); }
            self.glide.frame();
            if whole { self.glide.part.set(None); }
            self.draw_prefs();
            self.glide.part.set(None);
        }
        self.pops_frame();
        for i in std::iter::once(None).chain((0..self.rest.len()).map(Some)) {
            let run_bar = match i {
                Some(i) => {
                    let v = &self.rest[i];
                    let c = self.cfg.view_bar_opts(&v.id);
                    let busy = v.dock.panel_game != 0 || !v.bar.hidden() && (v.pop.is_some() || v.bar.hold.is_some());
                    v.bar.dirty || v.bar.moving(&c, busy)
                }
                None => self.bar.dirty || self.bar.moving(&self.cfg.o, self.bar_busy()),
            };
            if run_bar {
                self.at_view(i, |a| {
                    let was = a.bar.hidden();
                    let busy = a.bar_busy();
                    a.bar.step(&a.cfg.o, busy);
                    a.draw_bar();
                    if was != a.bar.hidden() {
                        // 岛融在顶栏里时，顶栏收起后要换回自己的底色
                        if !a.away() { a.eq_off(); a.island_draw(); }
                        if !a.back { a.plug_tick(); }
                    }
                });
            }
            let d = match i { Some(i) => &self.rest[i].dock, None => &self.dock };
            if !d.dirty && !d.moving(&self.cfg) { continue; }
            self.at_view(i, |a| {
                let was = a.dock.hidden();
                a.dock.step(&a.cfg.o);
                let flipped = was != a.dock.hidden();
                if flipped && !a.back { a.plug_tick(); }
                a.draw_dock();
                if flipped && a.cfg.bar_max == 2 { a.over_one(); }
            });
        }
    }

    /// 应用面板的悬浮动画：只在有格子还没停稳时重画
    fn lift_tick(&mut self) {
        let dt = self.lift_at.elapsed().as_secs_f32().min(0.034);
        self.lift_at = Instant::now();
        if !self.lift.borrow().iter().any(|l| l.moving()) { return; }
        if !matches!(self.pop, Some(Popup { kind: Kind::Apps, .. })) { return self.lift.borrow_mut().clear(); }
        {
            let mut v = self.lift.borrow_mut();
            for l in v.iter_mut() {
                if self.cfg.apps_fx == 3 { l.highlight(dt); }
                else { l.step(dt, self.cfg.apps_fx == 2); }
            }
            v.retain(|l| l.hot || l.moving());
        }
        self.pop_soon();
    }

    pub fn handle(&mut self, e: Ev) {
        #[cfg(feature = "shot")]
        let _slow = crate::shot::trace(&e);
        // 先找到事件属于哪块屏；不属于任何界面的（定时器、系统通知）在主位处理
        let to = match &e {
            Ev::Move(h, ..) | Ev::Leave(h) | Ev::Down(h, ..) | Ev::Up(h, ..) | Ev::Dbl(h, ..) | Ev::Wheel(h, _) | Ev::Key(h, _) | Ev::Char(h, _) | Ev::Blur(h) | Ev::Focus(h) | Ev::Cancel(h) | Ev::Drop(h, ..) | Ev::Over(h, ..) | Ev::Out(h) => self.view_of(*h),
            // 用快捷键或命令行打开的面板，出现在鼠标所在的屏
            Ev::Hotkey(_) | Ev::Open(1..=10) => self.mouse_view(),
            _ => None,
        };
        self.at_view(to, |a| {
            if matches!(e, Ev::Down(..) | Ev::Dbl(..)) { a.close_others(); }
            a.handle_here(e)
        });
        if self.g.lost.get() { self.repaint(); }
        if self.g.grew() { self.timer(T_SLIM, SLIM_MS); }
    }
    fn handle_here(&mut self, e: Ev) {
        let h = match &e {
            Ev::Move(h, ..) | Ev::Leave(h) | Ev::Down(h, ..) | Ev::Up(h, ..) | Ev::Dbl(h, ..) | Ev::Wheel(h, _) | Ev::Key(h, _) | Ev::Char(h, _) | Ev::Blur(h) | Ev::Focus(h) | Ev::Cancel(h) => *h,
            _ => 0,
        };
        if self.sub.is_some() && h != 0 {
            if self.is_sub_child(h) { return self.in_sub_child(h, |a| a.route(e)); }
            if self.is_sub(h) { return self.in_sub(|a| a.route(e)); }
            match &e {
                // 菜单开着时，键盘归菜单；点面板或设置窗口别处只收起菜单
                Ev::Key(_, k) if self.is_pop(h) || self.is_prefs(h) => { let k = *k; return self.in_sub(|a| a.pop_key(k)); }
                Ev::Char(..) if self.is_pop(h) || self.is_prefs(h) => return,
                Ev::Down(..) | Ev::Dbl(..) => { self.cancel_menu_sub(); self.sub = None; self.eat = self.is_pop(h) || self.is_prefs(h); if self.eat { return; } }
                Ev::Wheel(..) => { self.cancel_menu_sub(); self.sub = None; }
                Ev::Blur(_) if self.is_prefs(h) => { self.cancel_menu_sub(); self.sub = None; }
                _ => {}
            }
        } else if self.sub.is_none() && h != 0 && self.is_pop_child(h) {
            return self.in_pop_child(h, |a| a.route(e));
        }
        if self.eat && matches!(e, Ev::Up(..)) { self.eat = false; return; }
        if h != 0 && self.is_prefs(h) { return self.in_prefs(|a| a.route(e)); }
        self.route(e)
    }

    fn route(&mut self, e: Ev) {
        match e {
            Ev::Wall => self.wall(),
            Ev::Focus(h) => {
                if self.is_pop(h) && self.tray_menu.as_ref().is_some_and(|m| m.seen) {
                    self.tray_menu = None;
                    self.untimer(T_TRAY_MENU);
                }
                if let Some(Popup { kind: Kind::Settings, surf, .. }) = &self.pop {
                    let sh = surf.hwnd.0 as isize;
                    surf.raise();
                    if sh == h { self.touch_mru(h); }
                }
                if self.is_prefs(h) { self.touch_mru(h); }
                if self.is_pop(h) || self.is_prefs(h) { self.store_seen(60); }
            }
            Ev::Dirty => self.dirty(),
            // 有的程序分几步才变到位，合在一起看。只是拖动时，用得到窗口位置才看，也不用那么勤
            Ev::Shape(new) => {
                if new && self.shape != 1 { self.shape = 1; self.timer(T_SHAPE, 25); }
                else if self.shape == 0 && self.fit_on { self.shape = 2; self.timer(T_SHAPE, 100); }
            }
            Ev::Timer(T_SHAPE) => {
                self.untimer(T_SHAPE);
                if std::mem::take(&mut self.shape) == 1 { self.check_full(); }
                if self.fit_on {
                    self.fit_views();
                    // 颜色取自屏幕，窗口还在放大时取到的不准：下一次定时查看再取一遍
                    if self.cfg.bar_max == 2 { self.each(|a| a.bar.fit = None); }
                }
            }
            Ev::Press(h) => {
                if (self.cfg.genie_min || self.cfg.genie_close) && self.genie_ok() && !self.no_fx.contains(&h) && fx::allow_press(h, unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }) {
                    let s = self.spot_out(h);
                    fx::press_cmd(h, s);
                }
            }
            Ev::Shrunk(h) => if self.cfg.genie_min && self.genie_ok() { let s = self.spot_out(h); let _ = fx::send(fx::Cmd::Shrink(h, s)); } else { fx::leave(h); },
            Ev::Peek(h) => if self.cfg.autohide {
                self.each(|a| if a.dock.items.iter().any(|i| i.wins.contains(&h)) { a.dock.peek = true; a.dock.dirty = true; });
                self.timer(T_PEEK, 300 + 43_000 / fx::SPEED.load(SeqCst).clamp(50, 200));
            },
            Ev::Timer(T_MERGE) => { self.untimer(T_MERGE); self.each(|a| a.merge_due()); }
            Ev::Timer(T_ALERT) => self.flush_alerts(),
            Ev::Timer(T_GLANCE) => { self.untimer(T_GLANCE); self.on_pop(|a| a.glance_show()); }
            Ev::Timer(T_PEEK) => { self.untimer(T_PEEK); self.each(|a| if std::mem::take(&mut a.dock.peek) { a.dock.dirty = true; }); }
            Ev::Born(h) => match self.refresh_soon() { Some(n) => self.born_wait.push((h, n)), None => self.born_open(h) },
            Ev::Drag(h) => if self.cfg.wobble && self.fx_ok() { let _ = fx::send(fx::Cmd::Drag(h)); },
            Ev::Shell(c, h) => {
                if c & 0xFFFF == 2 { crate::zorder::forget(tasks::hw(h)); }
                if c & 0xFFFF == 1 {
                    self.no_fx.retain(|x| *x != h);
                    if self.tray_at.is_some_and(|t| t.elapsed().as_millis() < 1500) { self.no_fx.truncate(31); self.no_fx.insert(0, h); }
                }
                // 6 是标题或图标变了
                if c & 0xFF == 6 && !self.redo_icon.contains(&h) && self.wins.iter().any(|w| w.hwnd == h) { self.redo_icon.push(h); }
                match c & 0xFF {
                    6 if c & 0x8000 != 0 => {
                        let live_fg = if cfg!(feature = "shot") { self.fg } else { unsafe { GetForegroundWindow() }.0 as isize };
                        if h != self.fg && h != live_fg && self.flash.insert(h) {
                            // 只管常驻托盘的程序：聊天软件都在此列，安装包、编译器之类不算
                            let exe = self.wins.iter().find(|w| w.hwnd == h).map(|w| w.exe.clone()).unwrap_or_default();
                            if tray::ICONS.lock().unwrap().iter().any(|i| i.exe.eq_ignore_ascii_case(&exe)) {
                                notify::poll();
                                self.alert(&exe);
                            }
                        }
                    }
                    4 => { self.flash.remove(&h); }
                    _ => {}
                }
                self.dirty();
            }
            Ev::FullScreen => self.dirty(),
            Ev::TaskbarState => self.timer(T_RESERVE, 500),
            Ev::Timer(T_BUSY) => self.busy_draw(),
            // 换输入法没有通知，问一次要 2 毫秒：动过键盘鼠标、停下手才问，一直在动就每秒一次，没人用时不问；
            // 顺带复用该 250ms 节拍在有近期输入时补检边缘感应条（覆盖拖拽松手与远程绝对定位跳变）
            Ev::Timer(T_TIPS) => {
                if !self.all_full() {
                    let (at, ago) = sys::last_input();
                    if self.shows("ime") && self.fg != 0
                        && self.st.tip_at.is_none_or(|t| t.1 != at && (ago >= 200 || t.2.elapsed().as_millis() >= 1000))
                    {
                        self.ime_poll(true);
                    }
                    self.edge_poll(ago);
                }
            }
            Ev::Timer(T_BIN) => { self.untimer(T_BIN); if self.cfg.show_bin { tasks::bin_async(self.ctl); } }
            Ev::Timer(T_REFRESH) => { self.untimer(T_REFRESH); self.refresh_soon(); }
            Ev::Note(NOTE_WINS) => self.found(),
            Ev::Note(NOTE_IME) => self.ime_got(),
            Ev::Timer(T_CLOCK) => {
                self.arm_clock();
                if self.bar.minute_changed() {
                    // 「夜间自动」按钟点切换
                    if self.cfg.theme == 3 && self.cfg.dark() != self.g.dark { self.g.dark = self.cfg.dark(); self.redraw_all(); }
                    self.st.battery = sys::battery(); notify::send(notify::Cmd::Sync); taskbar::keep_hidden(); self.each(|a| a.check_reserve());
                    // 每分钟看一眼：内存又涨上去了就还一次
                    if heavy() { self.timer(T_TRIM, 3000); }
                    // 主人改了系统时间：插件约的时间重新算
                    self.plug_tick();
                    if self.cfg.show_bin { tasks::bin_async(self.ctl); }
                    // 只改缩放时系统不一定通知
                    if self.moved(&view::displays()) { self.timer(T_DISPLAY, 600); } }
                self.draw_bars();
            }
            Ev::Timer(T_TRAY_BLINK) => self.update_tray_blink(true),
            Ev::Timer(T_IME) => {
                if !self.tray_blink.active() { self.update_tray_blink(false); }
                crate::winkey::ui_heartbeat();
                crate::zorder::sweep();
                self.check_full();
                self.heal_z_order();
                crate::seam::check();
                let on = self.genie_ok() && self.born.elapsed().as_secs() > 3;
                fx::arm(on);
                fx::tend(&if on && self.cfg.genie_min { self.wins.iter().filter(|w| !w.away && !self.no_fx.contains(&w.hwnd)).map(|w| w.hwnd).collect::<Vec<_>>() } else { vec![] });
                // 标签页切换等会改变窗口颜色却没有事件，每秒核对一次
                if self.cfg.bar_max == 2 && (self.bar.over.is_some() || self.rest.iter().any(|v| v.bar.over.is_some())) { self.over(); }
                // 用快捷键把窗口挪到别的屏没有通知
                if !self.rest.is_empty() && self.wins.iter().any(|w| view::mon_of(w.hwnd) != w.mon) { self.dirty(); }
                notify::poll();
                self.isle_second();
                if let Some(id)=self.prefs_mut().filter(|v|!v.min).and_then(|v|v.page.clone()) {
                    self.plugins.live.event(&id,"metrics","{}");
                }
                if !self.all_full() && self.fg != 0 {
                    self.ime_poll(self.st.tip_at.is_none_or(|t| t.0 != self.fg));
                }
                // 补抓尚无预览帧的可见窗口（例如刚恢复或启动时还在渲染的窗口），每秒最多 1 扇且 4 秒冷却
                if self.cfg.previews && !self.game.active && !self.all_full() {
                    let now = Instant::now();
                    if let Some(h) = self.wins.iter().map(|w| w.hwnd).find(|&h| {
                        let hw = tasks::hw(h);
                        !tasks::has_shot(h)
                            && self.shots.get(&h).is_none_or(|t| now.duration_since(*t).as_millis() >= 4000)
                            && !unsafe { IsIconic(hw) }.as_bool()
                            && !fx::is_faded(hw)
                            && !tasks::self_drawn(hw)
                    }) {
                        self.shots.insert(h, now);
                        tasks::shoot(h);
                    }
                }
            }
            Ev::Timer(T_FIT) => self.fit_views(),
            Ev::Timer(T_SPRING) => self.spring_go(),
            Ev::Timer(T_DRAG) => self.win_drag_late(),
            Ev::Timer(T_START) => self.start_check(),
            Ev::Timer(T_LAYER) => self.layer_tick(),
            Ev::Timer(T_DESK) => { self.untimer(T_DESK); crate::desk::settle(); }
            Ev::Timer(T_TRAY_MENU) => self.home(|a| a.tray_menu_tick()),
            Ev::Timer(T_DOCK_WAKE) => self.dock_wake_due(),
            Ev::Timer(T_TRAY_OPEN) => { self.untimer(T_TRAY_OPEN); self.home(|a| a.tray_drag_open_pop()); }
            Ev::Timer(T_APPS_TIP) => { self.untimer(T_APPS_TIP); self.on_pop(|a| a.apps_tip_fire()); }
            Ev::Timer(T_MENU_SUB) => {
                let target = self.menu_sub_hwnd;
                self.cancel_menu_sub();
                if target != 0 {
                    self.on_pop(|a| {
                        if a.is_sub_child(target) { a.in_sub_child(target, |a| a.menu_sub_fire()); }
                        else if a.is_sub(target) { a.in_sub(|a| a.menu_sub_fire()); }
                        else if a.is_pop_child(target) { a.in_pop_child(target, |a| a.menu_sub_fire()); }
                        else if a.is_pop(target) { a.menu_sub_fire(); }
                    });
                }
            }
            Ev::Timer(T_CORNER) => { let i = self.mouse_view(); self.at_view(i, |a| a.corner()) }
            Ev::Timer(T_TIP) => { self.untimer(T_TIP); if let Some(k) = self.bar.on_tray { self.tray_tell(k, tray::Hover::Stay); } }
            Ev::Timer(T_HOVER) => { self.untimer(T_HOVER); self.each(|a| a.dock.armed = false); let i = self.mouse_view(); self.at_view(i, |a| a.hover_preview()); }
            Ev::Timer(T_LEAVE) => {
                self.untimer(T_LEAVE);
                self.each(|a| a.leave_check());
            }
            Ev::Timer(T_STAY) => self.stay_check(),
            Ev::Timer(T_OSD) => {
                self.untimer(T_OSD);
                self.pop_fx();
                if let Some(mut o) = self.osd.take() { crate::fade::bury(&mut o, &[], std::mem::replace(&mut self.osd_fade, crate::fade::Fade::new()), None); }
            }
            Ev::Timer(T_SWITCH) => self.switcher_poll_any(),
            Ev::Timer(T_SWITCH_SHOW) => self.switcher_show_due(),
            Ev::Timer(T_TOAST) => { self.untimer(T_TOAST); self.toast = None; self.next_toast(); }
            Ev::Timer(T_DISPLAY) => { self.untimer(T_DISPLAY); self.relocate(); }
            Ev::Timer(T_RESERVE) => { self.untimer(T_RESERVE); taskbar::keep_hidden(); if self.look_under() { self.arrange(); } self.each(|a| a.check_reserve()); }
            Ev::Timer(T_TRIM) => {
                // 启动期加载的、面板开着时用过的临时内存归还系统：启动后一次，之后每次面板关掉几秒后一次
                self.untimer(T_TRIM);
                // 归还时要停顿二十来毫秒，之后还得重新读回来：画面正动着就再等等
                if sys::moved_ago() < 1500 { return self.timer(T_TRIM, 2000); }
                // 面板、设置窗口还开着就等它关了再说，否则刚还回去马上又要用
                if self.pop.is_some() || self.prefs.is_some() || self.rest.iter().any(|v| v.pop.is_some()) { return self.timer(T_TRIM, 5000); }
                self.g.relax();
                trim();
            }
            Ev::Timer(T_SLIM) => {
                // 画面正动着就再等等
                if sys::moved_ago() < 1500 { return self.timer(T_SLIM, 2000); }
                if self.g.slim() { self.timer(T_SLIM, SLIM_MS); } else { self.untimer(T_SLIM); }
            }
            Ev::Timer(T_SWITCH_OLD) => { self.untimer(T_SWITCH_OLD); self.switcher_cache = None; }
            Ev::Timer(T_STATUS) => {
                self.untimer(T_STATUS);
                self.status_due = false;
                sys::net_async(self.ctl);
                self.st.battery = sys::battery();
                self.st.desks = sys::desktops();
                self.draw_bars();
                self.plugins.tell("desktop",None,"{}");
            }
            // 提前备好应用面板的缓存，第一次打开也不用等
            Ev::Timer(T_WARM) => { self.untimer(T_WARM); if !self.icons.warm_wait() { self.icons.apps_open(self.ctl, true); } }
            Ev::Timer(T_SPARE) => self.icons.spare_drop(),
            Ev::Timer(T_PLUG) => self.plug_tick(),
            Ev::Timer(T_SEEK) => self.seek_tick(),
            Ev::Timer(T_ANIM) => self.anim(),
            Ev::Timer(T_SHOP) => { self.untimer(T_SHOP); self.prefs_soon(); }
            Ev::Timer(T_LOAD) => {
                self.untimer(T_LOAD);
                // 面板还在淡入淡出时不重画：那一下要十几毫秒，会让动画顿一下。先保证跟手
                if self.fades().any(|p| p.fading()) { return self.timer(T_LOAD, 40); }
                self.on_pop(|a| if a.pop.is_some() { a.draw_pop(); });
            }
            Ev::Timer(T_PANEL) => self.on_pop(|a| a.panel_tick()),
            Ev::Timer(T_PANEL_IN) => self.on_pop(|a| a.panel_input_flush()),
            Ev::Timer(T_BEAT) => self.isle_beat(),
            Ev::Timer(T_UPDATE) => self.update_tick(),
            Ev::Timer(T_SAVE) => { self.untimer(T_SAVE); if self.cfg_unsaved { self.save_cfg(); } }
            Ev::Timer(T_ISLE) => { self.untimer(T_ISLE); self.island_settle(); }
            Ev::Timer(T_FLASH) => {
                self.untimer(T_FLASH);
                self.isle_flash_end();
            }
            Ev::Timer(T_BACK) => {
                self.untimer(T_BACK);
                self.back = false;
                self.plug_tick();
                // 全屏时留着的插件提醒现在弹
                if !self.full { self.next_toast(); }
            }
            Ev::Timer(T_MORE) => { self.untimer(T_MORE); self.note(NOTE_ICON); }
            Ev::Timer(T_ICONS) => {
                self.untimer(T_ICONS);
                // 面板还在淡入：重画一次要十几毫秒，夹在动画中间就是一顿。等它开完再补图标
                if self.fades().any(|p| matches!(p.kind, Kind::Apps) && p.fading()) { return self.timer(T_ICONS, 40); }
                self.icons_due = false;
                self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Apps, .. })) { a.draw_pop(); });
            }
            Ev::Timer(_) => {}
            Ev::Hotkey(i) => self.hotkey(i),
            Ev::Note(n) => self.note(n),
            Ev::AltTabStep(delta, sid, is_new) => {
                if self.cfg.alt_tab && self.alt_tab_reg {
                    self.switcher_step_session(delta, sid, is_new);
                }
            }
            Ev::AltTabUp(sid) => self.switcher_commit_any(sid),
            Ev::AltTabCancel(sid) => self.switcher_cancel_any(sid),
            Ev::Display => { self.tray_drag_cancel(); self.timer(T_DISPLAY, 600); }
            Ev::Text => if self.moved(&view::displays()) { self.timer(T_DISPLAY, 600); },
            Ev::Theme => {
                look(&mut self.g, &self.cfg, &mut self.layers);
                self.plugins.theme(self.g.dark);
                self.layer_redraw();
                self.redraw_all();
            }
            Ev::Power => {
                let old = std::mem::replace(&mut self.st.battery, sys::battery());
                self.plugins.tell("power",None,"{}");
                // 睡醒了：睡着时到点的马上补上
                self.plug_tick();
                self.draw_bars();
                if let (Some(a), Some(b)) = (old, self.st.battery) { if a.1 != b.1 { self.island_flash(crate::island::Flash::Power(b.0, b.1)); } }
            }
            Ev::Toast(h) => {
                if self.cfg.own_toasts && notify::allowed() {
                    notify::send(notify::Cmd::Quiet);
                    // 系统横幅已按应用关掉（见 notify::banners）。头一回发通知的应用还没来得及关，这里把它的横幅移出屏幕，尽力而为
                    unsafe { let _ = SetWindowPos(tasks::hw(h), None, -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER | SWP_ASYNCWINDOWPOS); }
                } else {
                    notify::send(notify::Cmd::Sync);
                }
            }
            Ev::Open(k) => self.open_by_code(k),
            Ev::Move(h, x, y) => self.on_move(h, x, y),
            Ev::Leave(h) => self.on_leave(h),
            Ev::Down(h, b, x, y) => self.on_down(h, b, x, y),
            Ev::Up(h, b, x, y) => self.on_up(h, b, x, y),
            Ev::Dbl(h, x, y) => {
                if h == self.bar.surf.hwnd.0 as isize { self.bar_down(0, x, y, true); } else if self.on_title(x, y) { self.run(Act::Win(2)); } else { self.on_down(h, 0, x, y); }
            }
            Ev::Wheel(h, d) => {
                if self.layer_wheel(h, d) { return; }
                if h == self.bar.surf.hwnd.0 as isize {
                    match self.cfg.bar_wheel {
                        0 => self.wheel_volume(d),
                        // 触控板会连发很多小滚动，攒够一格再切
                        1 => { self.wheel += d; if self.wheel.abs() >= 120 { let to = if self.wheel > 0 { VK_LEFT } else { VK_RIGHT }; self.wheel = 0; tasks::keys(&[VK_LWIN, VK_CONTROL, to]); } }
                        _ => {}
                    }
                } else if h == self.dock.surf.hwnd.0 as isize { self.dock_wheel(d); }
                else if self.is_isle(h) { self.island_wheel(d); }
                else if self.is_pop(h) { self.pop_wheel(d); }
            }
            Ev::Key(h, k) => {
                if VIRTUAL_KEY(k) == VK_ESCAPE && self.tray_drag.is_some() { self.tray_drag_cancel(); return; }
                if VIRTUAL_KEY(k) == VK_ESCAPE && self.apps_drag_cancel(true) { return; }
                if self.is_pop(h) { self.pop_key(k) }
            }
            Ev::Char(h, c) => if self.is_pop(h) { self.pop_char(c) },
            Ev::Blur(_) if matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) => self.finish_prefs(),
            Ev::Blur(h) if matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) && self.is_pop(h) => self.switcher_cancel(),
            Ev::Blur(h) => if self.is_pop(h) {
                // 焦点跟随鼠标时，从面板移到顶栏的途中可能短暂激活后面的游戏。
                // 出界点击由 quiet 的鼠标监听处理，真正切到别的应用仍然收起。
                if self.dock.panel_game != 0 && unsafe { GetForegroundWindow() }.0 as isize == self.dock.panel_game { return; }
                if (self.tray_menu.is_some() || self.tray_drag.is_some()) && matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) { return; }
                let k = self.pop.as_ref().map(|p| p.kind.id()).unwrap_or(0);
                self.close_pop();
                self.closed_at = Some((k, Instant::now()));
            },
            Ev::Cancel(h) => {
                if self.layer_mouse(h, "cancel", 0) { return; }
                if self.is_pop(h) && self.pop.as_mut().is_some_and(Popup::cancel_selection_drag) { return; }
                if matches!(&self.pop, Some(Popup { kind: Kind::Settings, drag: Some(_), .. })) && self.is_pop(h) {
                    return self.finish_prefs();
                }
                if self.tray_drag.as_ref().is_some_and(|d| d.cap.0 as isize == h) { self.tray_drag_cancel(); }
                else if self.is_pop(h) && matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) { self.switcher.mouse_press = None; }
                else if self.is_pop(h) && (self.grip_drop() || self.apps_drag_cancel(false)) {}
                else if h == self.bar.surf.hwnd.0 as isize { self.bar_lost(); }
                else if h == self.dock.surf.hwnd.0 as isize { self.dock_lost(); }
            }
            Ev::Drop(h, f, x, y) => if h == self.dock.surf.hwnd.0 as isize { self.dock_drop(f, x, y) } else { self.isle_drop(f) },
            Ev::Over(h, x, y) => self.drag_over(h, x, y),
            Ev::Out(h) => self.drag_out(h),
            Ev::Start => { self.start_at = Instant::now(); self.start_check(); }
        }
    }

    /// 鼠标离开一会儿了：收回 Dock 的放大、顶栏和窗口预览
    fn leave_check(&mut self) {
        let dock_pt = self.dock.cursor_on_dock();
        let over_dock = dock_pt.is_some();
        let over_bar = self.bar.cursor_over();
        if !over_dock && !over_bar {
            self.dock.hover_mute = None;
        } else if self.dock.hover_mute.is_some() && self.dock.mouse.is_none() && self.bar.hover.is_none() {
            // 动画遮罩等导致 WM_MOUSELEAVE 已触发而光标尚在区域内时，继续跟进直到真正离开或重新收到移动消息
            self.timer(T_LEAVE, 220);
        }
        if self.bar.mouse && !over_bar {
            self.bar.mouse = false;
            self.bar.dirty = true;
        } else if self.bar.mouse && over_bar && self.cfg.bar_autohide {
            self.timer(T_LEAVE, 220);
        }
        if self.dock.mouse.is_some() && self.dock.drag.is_none() {
            // 底板和屏幕边缘之间的空隙是透明的，鼠标从那里离开时没有消息，要自己接着看
            if let Some(now) = dock_pt {
                // 光标停在原处等待 Dock 滑上来时，同步一次真实坐标以校准放大中心和图标命中
                if self.dock.mouse != Some(now) {
                    self.dock.mouse = Some(now);
                    self.dock.dirty = true;
                }
                if self.cfg.autohide { self.timer(T_LEAVE, 220); }
            } else {
                self.dock_left();
            }
        }
        let over_item = self.dock.mouse.and_then(|m| self.dock.at(m.0, m.1)).is_some_and(|i| !self.dock.items[i].wins.is_empty());
        let over = self.pop.as_ref().is_some_and(|p| p.under_cursor()) || over_item || matches!(self.bar.hover, Some(crate::bar::Hit::Task(_) | crate::bar::Hit::Win(_)));
        if matches!(self.pop, Some(Popup { kind: Kind::Preview(_), .. })) && !over { self.close_pop(); }
    }

    fn relocate(&mut self) {
        crate::desk::check();
        let all = view::displays();
        let i = all[view::pick_home(&all, &self.cfg.home)].clone();
        let (s, k) = (i.rect, i.scale);
        self.switcher_cancel_any(0);
        self.each(|a| a.close_pop());
        self.switcher_cache = None;
        self.toast = None;
        let stale = self.stale(&all);
        if k != self.scale {
            let same = (&i.id, s) == (&self.id, self.screen);
            // 设置窗口要关掉：没写完的先存下
            if !same { self.finish_prefs(); }
            let was = std::mem::replace(&mut self.scale, k);
            // 只是缩放变了：设置窗口留着，左上角不动。多半正是在里面调的
            if same {
                let to = |a: At| if let At::Free(x, y) = a { At::Free(x * was / k, y * was / k) } else { a };
                if let Some(p) = &mut self.prefs { (p.at, p.back) = (to(p.at), to(p.back)); }
                self.prefs_rebuild();
            } else { self.prefs = None; }
            if let (Ok(b), Ok(d)) = (Bar::new(&self.g, k), Dock::new(&self.g, k)) {
                self.bar.surf = b.surf;
                self.bar.sensor = b.sensor;
                self.dock.surf = d.surf;
                self.dock.sensor = d.sensor;
            }
            self.icons.retain(|_| false);
            (self.eq, self.eq2) = (None, None);
            self.island = None;
        }
        (self.screen, self.id, self.mon, self.hz) = (s, i.id, i.mon, i.hz);
        // 旧屏的占位和窗口一起释放，再按现在接着的屏重建
        if stale { self.rebuild_rest(&all); }
        self.mask();
        self.wall();
        taskbar::keep_hidden();
        self.wins = self.scan();
        self.sync_dock();
        self.arrange();
        self.fit_arm();
        self.island_sync();
        self.isle_top();
        self.timer(T_RESERVE, 1500);
        self.draw_prefs();
        self.dirty();
    }

    pub fn rebuild_surfaces(&mut self) {
        self.each(|a| a.rebuild_one());
        self.arrange();
        self.isle_top();
    }
    fn rebuild_one(&mut self) {
        if let (Ok(b), Ok(d)) = (Bar::new(&self.g, self.scale), Dock::new(&self.g, self.scale)) {
            self.bar.surf = b.surf;
            self.bar.sensor = b.sensor;
            self.dock.surf = d.surf;
            self.dock.sensor = d.sensor;
        }
    }
    /// at_view 换入副屏时主位保存在 rest[at]，横幅、岛和插件图层不随视图交换。
    pub(crate) fn home_full(&self) -> bool { self.at.and_then(|i| self.rest.get(i)).map_or(self.full, |v| v.full) }

    /// 提供者共用原生岛，音柱单独绘制，恢复时从底到顶一起排。
    fn island_surfaces(&self) -> impl Iterator<Item = &Surface> {
        self.island.iter().map(|i| &i.surf).chain(&self.eq2).filter(|s| s.shown.get())
    }

    pub fn isle_top(&self) {
        if !self.home_full() { raise_residents(&self.island_surfaces().collect::<Vec<_>>()); }
    }

    // at_view 只交换当前视图与 rest 中的一项。窗口 Z 序属于整个桌面，
    // 因此在副屏上也要考虑主位的岛、横幅、设置及其他屏的菜单。
    pub(crate) fn is_own_overlay(&self, h: HWND) -> bool {
        self.island_surfaces().any(|s| s.contains_hwnd(h)) || self.osd.as_ref().is_some_and(|s| s.contains_hwnd(h))
            || self.fades().any(|p| p.has_hwnd(h.0 as isize))
    }

    /// 只认各屏常驻栏及其玻璃，不含感应条、岛和菜单。
    pub(crate) fn chrome_surfaces(&self) -> impl Iterator<Item = &Surface> {
        std::iter::once([&self.bar.surf, &self.dock.surf])
            .chain(self.rest.iter().map(|v| [&v.bar.surf, &v.dock.surf])).flatten()
    }

    pub(crate) fn above_layers(&self, h: HWND) -> bool {
        if taskbar::pid_of(h) != std::process::id() { return !is_desktop_window(h); }
        self.island_surfaces().any(|s| s.contains_hwnd(h))
            || self.osd.as_ref().is_some_and(|s| s.contains_hwnd(h))
            || self.tray_drag.as_ref().and_then(|d| d.ghost.as_ref()).is_some_and(|s| s.contains_hwnd(h))
            || crate::fade::contains(h)
            || self.fades().any(|root| std::iter::successors(Some(root), |p| p.child.as_deref()).any(|p|
                p.surf.contains_hwnd(h) || p.glance.as_ref().is_some_and(|g| g.contains_hwnd(h))
                    || p.pull.as_ref().and_then(|d| d.ghost.as_ref()).is_some_and(|s| s.contains_hwnd(h))))
    }

    pub(crate) fn sensors(&self) -> impl Iterator<Item = (isize, &Surface)> {
        std::iter::once((self.mon, self.full, &self.dock, &self.bar))
            .chain(self.rest.iter().map(|v| (v.mon, v.full, &v.dock, &v.bar)))
            .filter(|(_, full, _, _)| !full)
            .flat_map(|(mon, _, d, b)| [(mon, &d.sensor), (mon, &b.sensor)])
            .filter(|(_, s)| s.shown.get())
    }

    /// 相交只用于筛选。必须在目标上方重新找到原遮挡，整条菜单都安全才从父到子提顶。
    fn raise_overlays(&self, affected: &[Obstruction], retry: bool) {
        if affected.is_empty() && (!retry || self.pending_overlays.borrow().is_empty()) { return; }
        let mut pass = OverlayPass { previous: self.pending_overlays.take(), pending: HashMap::new(), retry };
        let mut covered = |mon, chain: &[&Surface]| {
            let key = (mon, chain[0].hwnd.0 as isize);
            let sources = affected.iter().filter(|w| chain.iter().any(|s| w.affects(mon, s.bounds()))).map(|w| w.hwnd);
            pass.should_raise(key, sources, |targets| {
                chain_coverage(chain.iter().map(|s| s.coverage(s.bounds(), |h, _| targets.contains(&h))))
            })
        };
        let home_full = self.home_full();
        let home = self.at.and_then(|i| self.rest.get(i)).map_or(self.mon, |v| v.mon);
        if let Some(s) = self.osd.as_ref().filter(|s| s.shown.get() && covered(home, &[s])) { s.raise(); }
        if !home_full {
            let island: Vec<_> = self.island_surfaces().collect();
            if !island.is_empty() && covered(home, &island) { raise_residents(&island); }
        }
        let roots = std::iter::once((self.mon, self.full, [&self.pop, &self.sub]))
            .chain(self.rest.iter().map(|v| (v.mon, v.full, [&v.pop, &v.sub])))
            .chain(std::iter::once((home, home_full, [&self.toast, &self.prefs])))
            .flat_map(|(mon, full, ps)| ps.into_iter().flatten().map(move |p| (mon, full, p)));
        for (mon, full, root) in roots {
            if !root.surf.shown.get() || !can_raise_panel(&root.kind, full) { continue; }
            let chain: Vec<_> = std::iter::successors(Some(root), |p| p.child.as_deref())
                .filter(|p| p.surf.shown.get() && can_raise_panel(&p.kind, full)).map(|p| &p.surf).collect();
            if covered(mon, &chain) {
                for s in chain { s.raise(); }
                for p in std::iter::successors(Some(root), |p| p.child.as_deref()) {
                    if let Some(g) = &p.glance { g.follow(p.surf.under_hwnd().unwrap_or(p.surf.hwnd)); }
                }
            }
        }
        self.pending_overlays.replace(pass.pending);
    }

    pub(crate) fn sensor_shown(&self, sensor: &Surface) {
        self.raise_overlays(&[Obstruction::new(sensor)], false);
    }

    pub(crate) fn raise_sensors(&self, mut raised: Vec<Obstruction>) {
        if raised.is_empty() { return; }
        self.repair_sensors(&mut raised);
        self.raise_overlays(&raised, false);
    }

    /// Dock 提顶或顶栏首次显示之后恢复上层窗口。托管插槽跟随实际宿主栏。
    pub(crate) fn raise_view_chrome(&self, chrome: &Surface) {
        let mut raised = vec![Obstruction::new(chrome)];
        // lift_sunk 会处理其他屏的栏，全屏与否按图层所在屏判断。
        self.raise_top_layers(chrome, &mut raised);
        self.raise_sensors(raised);
    }

    /// 切窗、Win+D 或每秒检查一次。先修复常驻栏、岛与置顶图层，再扫描感应条，最后合并恢复弹层。
    pub(crate) fn heal_z_order(&self) {
        if self.all_full() { return; }
        for (_, bar, dock) in std::iter::once((self.full, &self.bar, &self.dock))
            .chain(self.rest.iter().map(|v| (v.full, &v.bar, &v.dock))).filter(|v| !v.0)
        {
            bar.surf.repair_under();
            dock.surf.repair_under();
        }
        self.lift_sunk();
        let mut layer_raised = Vec::new();
        if crate::dock::live_cursor() {
            self.heal_top_layers(&mut layer_raised);
        }
        let mut affected = Vec::new();
        self.repair_sensors(&mut affected);
        for w in layer_raised {
            if !affected.iter().any(|a| a.hwnd == w.hwnd) {
                affected.push(w);
            }
        }
        self.raise_overlays(&affected, true);
    }

    /// 系统的窗口次序偶尔会乱（如 Win+D 或异常切窗）：我们本应置顶却被摘掉置顶标记或排到普通窗口/桌面下面，之后不会自己回来。
    /// 顶栏、Dock、岛丢失置顶标记或被未置顶窗口/系统桌面壳盖住时提回去；外部主动置顶窗口（屏幕键盘、画中画、便签等）与系统菜单、输入法均保持避让
    fn lift_sunk(&self) {
        if !crate::dock::live_cursor() { return; }
        let mut lost = Vec::new();
        let views = std::iter::once((self.full, &self.bar, &self.dock)).chain(self.rest.iter().map(|v| (v.full, &v.bar, &v.dock)));
        for (_, b, d) in views.filter(|v| !v.0) {
            for (name, surface, hidden) in [("顶栏", &b.surf, b.hidden()), ("Dock", &d.surf, d.hidden())] {
                if hidden { continue; }
                if let Some(reason) = surface.chrome_repair_reason() { lost.push((surface, name, reason)); }
            }
        }
        // 图层首次出现时可能因系统菜单暂缓重排，菜单关闭后也要能补回岛和音柱。
        let layer = |h| self.layers.iter().any(|l| l.surf.shown.get() && l.surf.contains_hwnd(h));
        let isle = !self.home_full() && self.island_surfaces().any(|s| s.lost_topmost()
            || s.coverage_including(s.bounds(), layer, |h, _| layer(h) || sunk_occluder(h)) == Coverage::Covered);
        if lost.is_empty() && !isle { return; }
        // 留下现场，方便找是谁弄乱的；只记类名，记几次就够了
        static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 5 {
            let details = lost.iter().map(|(s, name, reason)| format!("{name}({}, {}) {reason}", s.x, s.y)).collect::<Vec<_>>().join(" ");
            log(&format!("窗口次序乱了，重新置顶: {details} {}", gfx::band_edge()));
        }
        for (s, _, _) in lost {
            if raise_residents(&[s]) {
                self.raise_view_chrome(s);
            }
        }
        self.isle_top();
        crate::tray::raise_slot_owner();
    }

    /// 首次显示只修复被新窗口盖住的感应条。定时检查还记录同屏可能同时遮住弹层的工具条。
    fn repair_sensors(&self, affected: &mut Vec<Obstruction>) {
        if !crate::dock::live_cursor() { return; }
        let sources = affected.len();
        for (mon, s) in self.sensors() {
            let area = s.bounds();
            if sources != 0 && !affected[..sources].iter().any(|w| w.affects(mon, area)) { continue; }
            let before = affected.len();
            let coverage = s.coverage(area, |h, bounds| {
                if sources != 0 { return affected[..sources].iter().any(|w| w.hwnd == h); }
                if self.is_own_overlay(h) || self.sensors().any(|(_, q)| q.hwnd == h) { return false; }
                if !affected.iter().any(|w| w.hwnd == h && w.monitor == Some(mon)) {
                    affected.push(Obstruction { hwnd: h, bounds, monitor: Some(mon) });
                }
                true
            });
            if coverage != Coverage::Covered { affected.truncate(before); continue; }
            s.raise();
            affected.push(Obstruction::new(s));
        }
    }

    /// 移动、触屏按下和轮询共用同一个入口。mouse 在首帧前就置位，迟到的消息不能重复提顶。
    pub fn wake_dock_from_sensor(&mut self, x: i32, y: i32) {
        if self.full || !self.cfg.dock_on() || !self.cfg.autohide || self.dock.duck
            || !self.dock.sensor.shown.get() || self.dock.mouse.is_some() { return; }
        let d = &mut self.dock;
        d.mouse = Some(d.pt(d.sensor.x + x - d.surf.x, d.sensor.y + y - d.surf.y));
        d.dirty = true;
        if crate::dock::live_cursor() {
            fx::warm();
            if self.dock.surf.covered_by(self.dock_area(), |p| taskbar::pid_of(p) == std::process::id())
                && raise_residents(&[&self.dock.surf])
            {
                self.raise_view_chrome(&self.dock.surf);
            }
        }
        self.timer(T_LEAVE, 450);
    }

    pub fn wake_bar_from_sensor(&mut self) {
        if self.full || !self.cfg.bar_on() || !self.cfg.bar_autohide || !self.bar.sensor.shown.get() || self.bar.mouse { return; }
        self.bar.mouse = true;
        self.bar.dirty = true;
        self.timer(T_LEAVE, 450);
    }

    /// 拖拽松手或远程绝对定位后可能没有移动消息。先命中可见感应条，再检查实际接收输入的窗口。
    fn edge_poll(&mut self, ago: u32) {
        if ago > 600 || !crate::dock::live_cursor() || self.sensors().next().is_none() { return; }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() { return; }
        let Some(id) = self.sensors().find(|(_, s)| in_rect(pt, s.bounds())).map(|(_, s)| s.hwnd.0 as isize) else { return };
        if crate::dock::button_down() { return; }
        let h = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
        let own_non_overlay = taskbar::pid_of(h) == std::process::id() && !self.is_own_overlay(h);
        if h.0 as isize != id && !own_non_overlay { return; }
        let to = self.view_of(id);
        self.at_view(to, |a| {
            if id == a.dock.sensor.hwnd.0 as isize {
                a.wake_dock_from_sensor(pt.x - a.dock.sensor.x, pt.y - a.dock.sensor.y);
            } else if id == a.bar.sensor.hwnd.0 as isize {
                a.wake_bar_from_sensor();
            }
        });
    }

    pub fn note(&mut self, n: usize) {
        match n {
            NOTE_WALL => {
                if self.cfg.accent_auto {
                    let tone = crate::tile::LOOK.load(SeqCst);
                    look(&mut self.g, &self.cfg, &mut self.layers);
                    if tone != crate::tile::LOOK.load(SeqCst) { self.icons.clear(); }
                }
                self.draw_prefs();
                self.draw_bars();
                self.dirty_docks();
                if self.cfg.desk_ink || self.cfg.accent_auto { self.home(|a| a.layer_redraw()); }
            }
            NOTE_TRAY => { tray::save_seats(); let v = std::mem::take(&mut *tray::ALERT.lock().unwrap()); for e in v { self.alert(&e); }
                self.sync_tray_dock(); self.draw_bar(); self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Tray, .. })) { a.pop_soon(); }); }
            NOTE_TASKS => { self.busy_tick(); self.dirty_docks(); if self.shows("tasks") { self.draw_bars(); } self.isle_progress(); }
            NOTE_BADGE => self.each(|a| a.dock_badges()),
            NOTE_EXPLORER => {
                crate::desk::restore_visibility(None);
                // Explorer 重启：任务栏会重新出现，再次隐藏并重新占位
                if self.cfg.hide_taskbar { taskbar::hide(); }
                self.each(|a| { a.top.release(); a.bot.release(); });
                self.arrange();
            }
            // 断网、唤醒时会连着来很多次，合并处理
            NOTE_STATUS => if !self.status_due { self.status_due = true; self.timer(T_STATUS, 80); },
            NOTE_NET => {
                let n = *sys::NET.lock().unwrap();
                if n != self.st.net { self.st.net = n; self.plugins.tell("network",None,"{}"); self.draw_bars(); self.isle_net(n); }
            }
            NOTE_NICS => self.draw_prefs(),
            NOTE_VOLUME => {
                let old = std::mem::replace(&mut self.st.vol, self.audio.as_ref().and_then(|a| a.get()));
                if old!=self.st.vol { self.plugins.tell("volume",Some("audio"),"{}"); }
                self.dirty_bars();
                if let (true, Some((v, m))) = (old != self.st.vol, self.st.vol) { self.island_flash(crate::island::Flash::Volume(v, m)); }
                self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Control, .. })) { a.pop_soon(); });
            }
            NOTE_AUDIODEV => {
                self.plugins.tell("outputs",Some("audio"),"{}");
                if let Some(a) = &mut self.audio { a.rebind(); }
                self.note(NOTE_VOLUME);
                self.isle_output();
            }
            NOTE_NOTIF => {
                self.plugins.tell("notifications",Some("notifications"),"{}");
                self.wraps.borrow_mut().clear();
                self.dedup_local_notes();
                self.next_toast();
                self.dirty_docks();
                self.draw_bars();
                self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Notes, .. })) { a.pop_soon(); });
                self.isle_notes_changed();
            }
            NOTE_ICON => {
                // 商店的图片一次来几十张，只有设置窗口用得上，不要连累 Dock、顶栏和小组件重画
                let (apps, other, shop, more) = self.icons.drain(&self.g);
                // 用定时器接着来：消息排在绘制前面，直接再发一条会一口气传完
                if more { self.timer(T_MORE, 1); }
                if (other || shop) && self.icons.pics_full() {
                    let (live, open) = (self.live_pics(), self.pop.is_some() || self.prefs.is_some() || self.rest.iter().any(|v| v.pop.is_some()));
                    self.icons.pics_trim(&live, open);
                }
                if other { self.dirty_docks(); if !self.cfg.icons.is_empty() || !self.arts.is_empty() || self.shows("tasks") || self.shows("ime") { self.dirty_bars(); } }
                if other || shop { self.prefs_soon(); }
                if other { self.home(|a| a.layer_draw()); }
                if other && self.isle_pic_due() { self.island_draw(); }
                // 图标陆续到达，攒一批再重绘整个面板
                if (apps || other && !(self.pack.is_empty() && self.arts.is_empty())) && !self.icons_due { self.icons_due = true; self.timer(T_ICONS, 70); }
                if self.toast.is_some() { self.draw_toast(); }
                if other { self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Notes | Kind::Panel(_) | Kind::Fan(_) | Kind::Switcher, .. })) { a.pop_soon(); }); }
            }
            NOTE_APPS => { self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Apps, .. })) { a.pop_soon(); }); self.icons.apps_fill(); }
            NOTE_AWAY => self.each(|a| {
                if a.dock.panel_game != 0 || a.pop.as_ref().is_some_and(|p| p.quiet) { a.close_pop(); }
            }),
            NOTE_ICONSET => if let Some(b) = crate::iconset::take() { self.arts_put(b); self.arts_draw(); },
            NOTE_BIN => {
                let full = tasks::bin_cached();
                let mut changed = false;
                self.each(|a| if a.dock.bin_full != full { a.dock.bin_full = full; changed = true; });
                if changed { self.dirty_docks(); }
            }
            NOTE_CLIP => self.isle_clip(),
            NOTE_SHELF => self.isle_gone(),
            NOTE_DESKTOP_CLICK => crate::desk::double_click(self.cfg.desk_dbl),
            NOTE_MON => self.mon_tick(),
            NOTE_WIFI => self.wifi_tick(),
            NOTE_SLOT => { self.draw_bars(); self.draw_prefs(); }
            NOTE_PICS => self.prefs_soon(),
            NOTE_UPDATE => self.update_note(),
            // 清单取回来了，或者装好了一个插件
            NOTE_STORE => { self.plug_reload(false); self.draw_prefs(); self.update_note(); }
            NOTE_HOT => {
                self.plug_reload(false);
                for id in std::mem::take(&mut *crate::hot::CHANGED.lock().unwrap()) {
                    if !self.plugins.list.iter().any(|p| p.id == id && p.on) { continue; }
                    crate::plog::add(&id, "info", t!("plugin.reloaded"));
                    // 清单没变时 load 会留着原来的状态，只改了脚本的要另外叫它重新运行；JS 插件会重新载入
                    self.plugins.refresh(&id);
                }
                self.plug_tick();
                self.draw_prefs();
            }
            NOTE_INFO => self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Control, .. })) { a.pop_soon(); }),
            NOTE_MEDIA => { self.plugins.media_changed(); self.plug_tick(); self.isle_progress(); self.island_update(); if self.plugins.at(plugin::Place::Dock).any(|p| p.cover) { self.dirty_docks(); } self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Preview(_), .. })) { a.pop_soon(); }); self.anim(); }
            NOTE_PLUGIN => {
                let changed = self.plugins.drain(self.ctl);
                self.plugin_requests();
                let hints_dirty = std::mem::take(&mut self.plugins.hints_dirty);
                let had_sets = !self.plugins.sets_out.is_empty();
                let dirty = self.plugins.writeback(&mut self.cfg, |id, k| self.prefs.as_ref().is_some_and(|p| p.editing_set(id, k)));
                if had_sets { self.cfg_save_try = 0; }
                if dirty {
                    // 布局、主题等清单属性变了才需要完整应用，普通字段只通知脚本并保存。
                    if self.plugins.set(&self.cfg.sets) { self.apply(&self.cfg.clone()); }
                    else { self.save_cfg(); }
                } else if had_sets && self.cfg_unsaved {
                    // 上次保存失败，同值回写也重新试。
                    self.save_cfg();
                }
                if changed || dirty {
                    self.on_pop(|a| if a.panel_id().is_some() { a.panel_tick(); } else if matches!(&a.pop, Some(Popup { kind: Kind::Control, drag: None, .. })) { a.pop_soon(); });
                    self.dirty_bars();
                    self.island_update();
                    self.isle_pops();
                    self.dirty_docks();
                    self.draw_prefs();
                    self.plug_tick();
                    self.next_toast();
                    for (t, a) in std::mem::take(&mut self.plugins.opens) {
                        if let Some(id) = t.strip_prefix(":settings:") { self.open_plugin_settings_from_script(id); }
                        else { self.command(&t, &a); }
                    }
                } else if hints_dirty {
                    self.draw_prefs();
                }
                if !self.plugins.puts.is_empty() { self.layer_put(); }
                self.dock_pokes();
                if dirty && self.pop.is_none() {
                    let live = self.live_pics();
                    self.icons.drop_pics(self.prefs.is_some(), &live);
                    self.timer(T_TRIM, 5000);
                }
                if std::mem::take(&mut self.plugins.seek.fresh) { self.seek_draw(); }
            }
            // 安装被拒绝或失败：关掉开关并保存，下次启动不再询问
            NOTE_ADMIN => if self.cfg.admin { self.flip("admin"); },
            NOTE_HELPER => {
                admin::keys_again();
                fx::helper_back();
                self.draw_prefs();
            }
            NOTE_PICKED => {
                let v = std::mem::take(&mut *PICKED.lock().unwrap());
                for (k, f) in v {
                    if k == crate::helper::MANAGER {
                        if crate::config::task_manager_path(&f) {
                            self.cfg.task_manager = f;
                            self.save_cfg();
                            self.draw_prefs();
                        }
                    } else if k == crate::backup::LOADED { self.reload(); self.draw_prefs(); }
                    else if k == crate::backup::DONE { self.draw_prefs(); }
                    else if let Some(n) = k.strip_prefix(crate::launcher::PICK) { self.group_picked(n, &f); }
                    else { self.set_icon(&k, f); }
                }
            }
            _ => {}
        }
    }

    /// 全屏、省电、系统里关了动画时都不做窗口动画
    pub fn fx_ok(&self) -> bool {
        if taskbar::safe_graphics() { return false; }
        let mut on = windows::core::BOOL(1);
        unsafe { let _ = SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some(&mut on as *mut _ as _), Default::default()); }
        on.as_bool() && !self.game.active && !self.any_full() && !sys::saver()
    }
    pub fn genie_ok(&self) -> bool { self.cfg.genie_enabled() && self.fx_ok() }
    pub fn win_min(&mut self, h: isize) {
        if self.cfg.genie_min && self.genie_ok() && fx::send(fx::Cmd::Min(h, self.spot_here(h))).is_ok() { return; }
        // 未走神奇动画时，最小化前留一帧最新预览
        if self.cfg.previews && (!tasks::has_shot(h) || self.shots.get(&h).is_none_or(|t| t.elapsed().as_millis() >= 3000)) {
            self.shots.insert(h, Instant::now());
            return tasks::minimize_shot(h);
        }
        tasks::minimize(h);
    }
    pub fn win_close(&mut self, h: isize) {
        // 已最小化的窗口看不见，直接关
        if unsafe { IsIconic(tasks::hw(h)) }.as_bool() || !self.cfg.genie_close || !self.genie_ok() || fx::send(fx::Cmd::Close(h, self.spot_here(h))).is_err() { tasks::close(h); }
    }
    pub fn win_show(&mut self, h: isize) {
        if unsafe { IsIconic(tasks::hw(h)) }.as_bool() && self.cfg.genie_min && self.genie_ok() {
            unsafe { let _ = AllowSetForegroundWindow(ASFW_ANY); }
            if fx::send(fx::Cmd::Restore(h, self.spot_here(h))).is_ok() { return; }
        }
        tasks::activate(h);
    }

    pub fn is_sub(&self, h: isize) -> bool { self.sub.as_ref().is_some_and(|p| p.surf.hwnd.0 as isize == h) }
    pub fn is_sub_child(&self, h: isize) -> bool { self.sub.as_ref().is_some_and(|p| p.has_child_hwnd(h)) }
    pub fn is_pop_child(&self, h: isize) -> bool { self.pop.as_ref().is_some_and(|p| p.has_child_hwnd(h)) }
    pub fn cancel_menu_sub(&mut self) { self.untimer(T_MENU_SUB); self.menu_sub_hwnd = 0; }
    pub fn arm_menu_sub(&mut self, ms: u32) {
        self.menu_sub_hwnd = self.pop.as_ref().map_or(0, |p| p.surf.hwnd.0 as isize);
        if self.menu_sub_hwnd != 0 { self.timer(T_MENU_SUB, ms); } else { self.untimer(T_MENU_SUB); }
    }
    /// 在右键菜单的上下文中执行，做法与 in_prefs 相同
    pub fn in_sub(&mut self, f: impl FnOnce(&mut Self)) {
        std::mem::swap(&mut self.pop, &mut self.sub);
        f(self);
        std::mem::swap(&mut self.pop, &mut self.sub);
        if std::mem::take(&mut self.leave) { self.sub = None; self.close_pop(); } else if self.sub.is_none() { self.draw_pop(); self.apps_focus(); }
    }
    /// 在面板右键菜单的任意层级联子菜单上下文中执行；子菜单动作触发收起时连同整条父链一并关闭
    pub fn in_sub_child(&mut self, h: isize, f: impl FnOnce(&mut Self)) {
        let Some((stack, target)) = Popup::take_descendant(&mut self.sub, h) else { return };
        let host = self.pop.take();
        self.pop = Some(target);
        self.sub = host;
        f(self);
        let after_child = self.pop.take();
        let after_host = self.sub.take();
        self.pop = after_host;
        if let Some(c) = after_child {
            if c.surf.hwnd.0 as isize == h {
                self.sub = Some(Popup::restore_chain(stack, c));
            } else {
                self.cancel_menu_sub();
                drop(stack);
                self.sub = Some(c);
            }
        } else {
            self.cancel_menu_sub();
            drop(stack);
            if std::mem::take(&mut self.leave) { self.close_pop(); } else { self.draw_pop(); self.apps_focus(); }
        }
    }
    /// 在独立顶层菜单的任意层级联子菜单上下文中执行
    pub fn in_pop_child(&mut self, h: isize, f: impl FnOnce(&mut Self)) {
        let Some((stack, target)) = Popup::take_descendant(&mut self.pop, h) else { return };
        self.pop = Some(target);
        f(self);
        if let Some(c) = self.pop.take() {
            if c.surf.hwnd.0 as isize == h {
                self.pop = Some(Popup::restore_chain(stack, c));
            } else {
                self.cancel_menu_sub();
                drop(stack);
                self.pop = Some(c);
            }
        } else {
            self.cancel_menu_sub();
            drop(stack);
        }
    }
    /// 在鼠标处打开右键菜单，面板不关闭
    pub fn open_sub(&mut self, m: Vec<Mi>, x: i32, y: i32) {
        let Some(p) = &self.pop else { return };
        let at = At::Point((p.surf.x + x - self.screen.left) as f32 / self.scale, (p.surf.y + y - self.screen.top) as f32 / self.scale);
        self.open_sub_at(m, at);
    }
    /// 在指定位置打开子菜单（右键菜单或下拉菜单），宿主窗口不关闭
    pub fn open_sub_at(&mut self, m: Vec<Mi>, at: At) {
        self.pop_fx();
        let Ok(s) = Surface::new(&self.g, SURF_CLASS, false, self.scale) else { return };
        self.sub = Some(Popup::new(Kind::Menu(m), s, at));
        std::mem::swap(&mut self.pop, &mut self.sub);
        self.draw_pop();
        std::mem::swap(&mut self.pop, &mut self.sub);
    }

    pub fn is_pop(&self, h: isize) -> bool { self.pop.as_ref().is_some_and(|p| p.surf.hwnd.0 as isize == h) }

    /// 这块屏的顶栏菜单对着哪个窗口
    pub fn active(&self) -> Option<&Win> { let f = self.front(); self.wins.iter().find(|w| w.hwnd == f) }

    pub fn name_of(&self, w: &Win) -> String {
        if let Some(i) = std::iter::once(&self.dock).chain(self.rest.iter().map(|v| &v.dock)).flat_map(|d| d.items.iter().chain(&d.others)).find(|i| i.key == w.key) { return i.name.clone(); }
        w.title.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bar_sample_y, can_raise_panel, chain_coverage, covers_bar_edge, pick_visible_rect, prev_match_color,
        pics_over, subtract_span, transient, Kind, Obstruction, OverlayPass, Pic,
    };
    use crate::gfx::Coverage;
    use std::collections::HashMap;
    use windows::Win32::Foundation::{HWND, RECT};

    #[test]
    fn pictures_within_budget() {
        let p = |file, now, bytes, idle| Pic { file, now, bytes, idle };
        let v = [p("a", true, 10, 0), p("a", true, 10, 30_000), p("a", false, 10, 20_000), p("b", true, 10, 60_000), p("c", true, 10, 90_000), p("d", true, 10, 5_000)];
        let go = |max, live: &'static str, open| pics_over(&v, max, |f| f == live, open);
        assert!(go(60, "", false).is_empty(), "没超就不动");
        // 旧版本、旧大小先走，再是最久没画的
        assert_eq!((go(50, "", false), go(40, "", false), go(30, "", false)), (vec![2], vec![2, 1], vec![2, 1, 4]));
        // 正显示着的、刚画过的怎么都不清
        assert_eq!(go(0, "c", false), [2, 1, 3]);
        assert_eq!(go(0, "", true), [2, 1]);
        // 同一张图同时画成两个大小：都算在用
        let two = [p("a", true, 10, 50_000), p("a", true, 10, 50_500)];
        assert!(pics_over(&two, 0, |f| f == "a", false).is_empty());
    }

    #[test]
    fn obstruction_scope_respects_monitor_and_overlap() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let scoped = Obstruction { hwnd: HWND(1 as _), bounds: r(0, 0, 200, 200), monitor: Some(1) };
        let global = Obstruction { hwnd: HWND(2 as _), bounds: r(0, 0, 200, 200), monitor: None };
        assert!(scoped.affects(1, r(100, 100, 300, 300)));
        assert!(!scoped.affects(2, r(100, 100, 300, 300)));
        assert!(!scoped.affects(1, r(200, 0, 400, 200)));
        assert!(global.affects(2, r(100, 100, 300, 300)));
        assert!(!global.affects(2, r(200, 0, 400, 200)));
    }

    #[test]
    fn deferred_overlay_retries_until_transient_clears_or_target_vanishes() {
        let (toolbar, sensor) = (HWND(10 as _), HWND(20 as _));
        let key = (1, 100);
        // 1. 定时恢复命中工具条，但级联子菜单上方有输入法，跳过并记住工具条。
        let mut p1 = OverlayPass { previous: HashMap::new(), pending: HashMap::new(), retry: true };
        assert!(!p1.should_raise(key, [toolbar].into_iter(), |_| chain_coverage([Coverage::Covered, Coverage::SkipRaise].into_iter())));
        assert_eq!(p1.pending.get(&key), Some(&vec![toolbar]));
        // 2. 另一屏新显示感应条（retry=false，且无交集源）：不提前检查也不丢弃待重试记录。
        let mut p2 = OverlayPass { previous: p1.pending, pending: HashMap::new(), retry: false };
        assert!(!p2.should_raise(key, std::iter::empty(), |_| unreachable!()));
        assert_eq!(p2.pending.get(&key), Some(&vec![toolbar]));
        // 3. 输入法关闭后定时重试：工具条仍在上方且全链安全，提顶并清除记录。
        let mut p3 = OverlayPass { previous: p2.pending.clone(), pending: HashMap::new(), retry: true };
        assert!(p3.should_raise(key, std::iter::empty(), |targets| {
            assert_eq!(targets, &[toolbar]);
            chain_coverage([Coverage::Covered, Coverage::Clear].into_iter())
        }));
        assert!(!p3.pending.contains_key(&key));
        // 4. 若原遮挡已消失（Clear），定时重试不提顶并清除记录。
        let mut p4 = OverlayPass { previous: p2.pending, pending: HashMap::new(), retry: true };
        assert!(!p4.should_raise(key, std::iter::empty(), |_| Coverage::Clear));
        assert!(p4.pending.is_empty());
        // 5. 同屏新源与旧待重试均被瞬态拦截时去重保留。
        let mut p5 = OverlayPass { previous: HashMap::from([(key, vec![toolbar])]), pending: HashMap::new(), retry: true };
        assert!(!p5.should_raise(key, [toolbar, sensor].into_iter(), |_| Coverage::SkipRaise));
        assert_eq!(p5.pending.get(&key), Some(&vec![toolbar, sensor]));
    }

    #[test]
    fn fullscreen_view_blocks_its_overlays_but_not_other_views() {
        let toast = Kind::Toast(crate::notify::Note { id: 1, app: String::new(), aumid: String::new(), title: String::new(), body: String::new(), time: 0 });
        assert!(!can_raise_panel(&toast, true));
        assert!(can_raise_panel(&toast, false));
        assert!(can_raise_panel(&Kind::Menu(vec![]), false));
        assert!(!can_raise_panel(&Kind::Menu(vec![]), true));
        assert!(!can_raise_panel(&Kind::Settings, false));
    }

    #[test]
    fn menus_and_ime_are_exempt_from_edge_repair() {
        for class in ["#32768", "MSCTFIME UI", "IME", "Xaml_WindowedPopupClass", "Windows.UI.Core.CoreWindow"] {
            assert!(transient(class));
        }
        assert!(!transient("tooltips_class32"));
        assert!(!transient("RemoteToolbar"));
    }

    #[test]
    fn save_retries_are_bounded() {
        let mut tries = 0;
        for ms in [1000, 2000, 5000, 15000, 30000] { assert_eq!(super::save_retry(&mut tries), Some(ms)); }
        assert_eq!(super::save_retry(&mut tries), None);
        assert_eq!(tries, 5);
    }

    #[test]
    fn bar_edge_coverage_and_span_occlusion() {
        let r = |left, top, right, bottom| RECT { left, top, right, bottom };
        let screen = r(0, 0, 1920, 1080);
        // 顶部最大化 / 贴边宽窗匹配；普通浮窗、跑出屏外大部分、悬在顶栏上方都不匹配
        assert!(covers_bar_edge(r(0, 30, 1920, 1080), screen, 30, false, true));
        assert!(covers_bar_edge(r(0, 30, 1920, 1080), screen, 30, false, false));
        assert!(!covers_bar_edge(r(0, 200, 1920, 500), screen, 30, false, false));
        assert!(!covers_bar_edge(r(0, -200, 1920, -10), screen, 30, false, false));
        assert!(!covers_bar_edge(r(1800, 0, 3800, 1080), screen, 30, false, false));
        // 底部栏模式同样校验垂直覆盖与水平交集
        assert!(covers_bar_edge(r(0, 0, 1920, 1050), screen, 1050, true, false));
        assert!(!covers_bar_edge(r(0, 1060, 1920, 1400), screen, 1050, true, false));
        // 采样起点纵坐标紧挨着栏内侧且留出 ROWS 行不越出屏幕
        assert_eq!(bar_sample_y(r(0, 30, 1920, 1080), screen, 30, false), 31);
        assert_eq!(bar_sample_y(r(0, 0, 1920, 1050), screen, 1050, true), 1046);
        assert_eq!(bar_sample_y(r(0, 1079, 1920, 1080), screen, 1079, false), 1077);
        // DWM 扩展边框有效时去隐形边，滞后时回退到 GetWindowRect
        assert_eq!(pick_visible_rect(r(-8, 22, 1928, 1088), Some(r(0, 30, 1920, 1080))), Some(r(0, 30, 1920, 1080)));
        assert_eq!(pick_visible_rect(r(0, 0, 1920, 1080), Some(r(0, 0, 10, 10))), Some(r(0, 0, 1920, 1080)));
        // 水平遮挡扣减：保留目标窗口左右露出的区间；全被挡住则为空
        let mut spans = vec![(0, 1920)];
        subtract_span(&mut spans, 500, 1400);
        assert_eq!(spans, vec![(0, 500), (1400, 1920)]);
        subtract_span(&mut spans, -100, 2000);
        assert!(spans.is_empty());
        // 只有模式 2 的上次颜色可以复用
        assert_eq!(prev_match_color(Some((2, 0x202124))), Some(0x202124));
        assert_eq!(prev_match_color(Some((1, 0))), None);
        assert_eq!(prev_match_color(Some((3, 0))), None);
    }

    #[test]
    fn sunk_recovery_respects_external_topmost_but_heals_normal_and_desktop() {
        let should_raise = |lost_topmost: bool, cov: Coverage| lost_topmost || cov == Coverage::Covered;
        let eval_cov = |windows: &[(bool, bool, bool)]| {
            // (topmost, desktop_shell, transient)
            let mut covered = false;
            for &(topmost, desktop_shell, is_transient) in windows {
                if is_transient { return Coverage::SkipRaise; }
                covered |= super::occludes_topmost(topmost, desktop_shell);
            }
            if covered { Coverage::Covered } else { Coverage::Clear }
        };
        // 被外部主动置顶窗口（屏幕键盘、画中画、便签等）盖住且自身仍置顶：不提顶
        assert!(!should_raise(false, eval_cov(&[(true, false, false)])));
        // 被普通非置顶窗口盖住：提顶
        assert!(should_raise(false, eval_cov(&[(false, false, false)])));
        // 被系统桌面（非置顶或 Win+D 临时升起的 WorkerW）盖住：提顶
        assert!(should_raise(false, eval_cov(&[(false, true, false)])));
        assert!(should_raise(false, eval_cov(&[(true, true, false)])));
        // 自身被摘掉 WS_EX_TOPMOST 标记时，即便上方仅有置顶窗口也恢复置顶标记
        assert!(should_raise(true, eval_cov(&[(true, false, false)])));
        // 上方有菜单/输入法等瞬态窗口时避让
        assert!(!should_raise(false, eval_cov(&[(false, false, false), (true, false, true)])));
    }

    #[test]
    fn failed_layer_picture_stops_waiting_until_retry_or_file_change() {
        let (tx, rx) = super::channel();
        let icons = super::Icons::with_sender(super::HWND::default(), tx);
        let file = r"C:\plugin\bad.png";
        let stamp = |t| icons.stamp.borrow_mut().insert(file.into(), (super::Instant::now(), t, 128));
        stamp(1);
        assert!(!icons.pic_for_layer(file, 64).1);
        let key = rx.try_recv().unwrap().0;
        assert!(!icons.missing(&key));
        icons.finish_load(key.clone(), None);
        assert!(icons.missing(&key));
        let (bitmap, done) = icons.pic_for_layer(file, 64);
        assert!(bitmap.is_none() && done);
        assert!(rx.try_recv().is_err());

        icons.again(&key, file, 0, 64);
        assert!(!icons.missing(&key) && !icons.pic_for_layer(file, 64).1);
        assert_eq!(rx.try_recv().unwrap().0, key);
        assert!(rx.try_recv().is_err());
        icons.finish_load(key.clone(), None);
        stamp(2);
        assert!(!icons.pic_for_layer(file, 64).1);
        let updated = rx.try_recv().unwrap().0;
        assert_ne!(updated, key);
        icons.finish_load(updated.clone(), None);
        icons.pics_trim(&[file.into()], false);
        assert!(!icons.missing(&key) && !icons.drawn.borrow().contains_key(&key));
        assert!(icons.missing(&updated) && icons.drawn.borrow().contains_key(&updated));
        assert!(icons.pic_for_layer(file, 64).1 && rx.try_recv().is_err());
        icons.drop_pics(false, &[file.into()]);
        assert!(!icons.missing(&key) && icons.missing(&updated));
        icons.drop_pics(false, &[]);
        assert!(!icons.missing(&updated) && icons.drawn.borrow().is_empty());
        // 缓存淘汰以后才到的结果不能恢复失败标记。
        icons.finish_load(updated.clone(), None);
        assert!(!icons.missing(&updated));
    }

    #[test]
    fn picture_failures_follow_cache_eviction() {
        let (tx, _rx) = super::channel();
        let icons = super::Icons::with_sender(super::HWND::default(), tx);
        let keys = ["pic:64:1:a.png", "pic:64:1:b.png", "pic:128:1:b.png"];
        icons.none.borrow_mut().insert("tip:ime".into());
        for key in keys {
            icons.map.borrow_mut().insert(key.into(), None);
            icons.finish_load(key.into(), None);
        }
        icons.forget("a.png");
        assert!(!icons.missing(keys[0]) && icons.missing(keys[1]));
        icons.retain(|k| k == keys[2]);
        assert!(!icons.missing(keys[1]) && icons.missing(keys[2]));
        icons.clear();
        assert!(!icons.missing(keys[2]) && icons.missing("tip:ime"));
        assert!(icons.map.borrow().is_empty());
    }

    #[test]
    fn image_headers_support_4096_across_formats() {
        // PNG 1024x512 & 4096x2048
        let mut png = [0u8; 24];
        png[0..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&1024u32.to_be_bytes());
        png[20..24].copy_from_slice(&512u32.to_be_bytes());
        assert_eq!(super::img_header_max_dim(&png), Some(1024));
        png[16..20].copy_from_slice(&4096u32.to_be_bytes());
        assert_eq!(super::img_header_max_dim(&png), Some(4096));

        // BMP 4096x-3000 (top-down negative height)
        let mut bmp = [0u8; 26];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&4096i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-3000i32).to_le_bytes());
        assert_eq!(super::img_header_max_dim(&bmp), Some(4096));

        // WebP VP8X 4096x2048
        let mut webp_x = [0u8; 30];
        webp_x[0..4].copy_from_slice(b"RIFF");
        webp_x[8..12].copy_from_slice(b"WEBP");
        webp_x[12..16].copy_from_slice(b"VP8X");
        let (wm1, hm1) = (4095u32, 2047u32);
        webp_x[24..27].copy_from_slice(&wm1.to_le_bytes()[0..3]);
        webp_x[27..30].copy_from_slice(&hm1.to_le_bytes()[0..3]);
        assert_eq!(super::img_header_max_dim(&webp_x), Some(4096));

        // WebP VP8L 3072x1536
        let mut webp_l = [0u8; 30];
        webp_l[0..4].copy_from_slice(b"RIFF");
        webp_l[8..12].copy_from_slice(b"WEBP");
        webp_l[12..16].copy_from_slice(b"VP8L");
        webp_l[20] = 0x2f;
        let bits = (3071u32 & 0x3fff) | ((1535u32 & 0x3fff) << 14);
        webp_l[21..25].copy_from_slice(&bits.to_le_bytes());
        assert_eq!(super::img_header_max_dim(&webp_l), Some(3072));

        // WebP VP8 lossy 2880x1920
        let mut webp_v = [0u8; 30];
        webp_v[0..4].copy_from_slice(b"RIFF");
        webp_v[8..12].copy_from_slice(b"WEBP");
        webp_v[12..16].copy_from_slice(b"VP8 ");
        webp_v[23..26].copy_from_slice(&[0x9d, 0x01, 0x2a]);
        webp_v[26..28].copy_from_slice(&2880u16.to_le_bytes());
        webp_v[28..30].copy_from_slice(&1920u16.to_le_bytes());
        assert_eq!(super::img_header_max_dim(&webp_v), Some(2880));

        // JPEG SOF0 3840x2160 after APP0，以及异常纯零前缀快速终止
        let jpeg = [
            0xFF, 0xD8,
            0xFF, 0xE0, 0x00, 0x04, 0x00, 0x00,
            0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x08, 0x70, 0x0F, 0x00, 0x01, 0x01, 0x11, 0x00,
            0xFF, 0xD9,
        ];
        assert_eq!(super::jpeg_max_dim(&jpeg), Some(3840));
        let mut bad_jpeg = vec![0u8; super::JPEG_PROBE_LIMIT];
        bad_jpeg[0] = 0xFF;
        bad_jpeg[1] = 0xD8;
        assert_eq!(super::jpeg_max_dim(&bad_jpeg), None);
    }
}
