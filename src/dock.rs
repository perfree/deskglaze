//! Dock：放大动画、运行指示、进度 / 角标、拖拽排序、自动隐藏
pub mod launch;
use crate::app::*;
use crate::bar::Hit;
use crate::config::{Opts, Pin, CLEAR, FLAT, FROST, SOLID, STAND, TILES};
use crate::gfx::*;
use crate::glide::Carry;
use crate::popup::*;
use crate::tasks;
use crate::*;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum K { Apps, App, Sep, Bin, Plug, Prefs, /** 没有顶栏时放在 Dock 上的托盘 */ Tray, /** 几个图标叠成的一组，成员在 kids 里 */ Group }

#[derive(Clone, Debug)]
pub struct Item { pub k: K, pub key: String, pub name: String, pub target: String, pub args: String, pub cwd: String, pub icon: String, pub pinned: bool, pub wins: Vec<isize>, pub exe: String, pub aumid: String, pub pin_id: String, pub tray: bool, /** 属于哪个分组，空的是单独一个 */ pub group: String, pub kids: Vec<Item> }

/// 逐个应用看：分组里的也算
pub fn flat(v: &[Item]) -> impl Iterator<Item = &Item> { v.iter().flat_map(|i| if i.k == K::Group { &i.kids[..] } else { std::slice::from_ref(i) }) }
pub fn flat_mut(v: &mut [Item]) -> impl Iterator<Item = &mut Item> { v.iter_mut().flat_map(|i| if i.k == K::Group { &mut i.kids[..] } else { std::slice::from_mut(i) }) }
fn unfold(v: Vec<Item>) -> Vec<Item> { v.into_iter().flat_map(|i| if i.k == K::Group { i.kids } else { vec![i] }).collect() }
/// 同组的收成一个，排在第一个成员的位置；只剩一个成员的组就此解散
fn fold(v: Vec<Item>) -> Vec<Item> {
    let mut o: Vec<Item> = vec![];
    for i in v {
        if i.k != K::App || !i.pinned || i.group.is_empty() { o.push(i); continue; }
        match o.iter_mut().find(|g| g.k == K::Group && g.group == i.group) { Some(g) => g.kids.push(i), None => o.push(Item::pack(vec![i])) }
    }
    o.into_iter().map(|g| if g.k == K::Group { Item::pack(g.kids) } else { g }).map(|mut g| if g.k == K::Group && g.kids.len() == 1 { Item { group: String::new(), ..g.kids.remove(0) } } else { g }).collect()
}
// 自定义分隔线和应用共用固定顺序。自动分隔线没有 target，永远不会写入配置。
const DIVIDER: &str = "#divider:";
fn insert_divider(pins: &mut Vec<Pin>, after: &str, args: &str, cwd: &str) -> bool {
    let Some(i) = pins.iter().position(|p| p.target == after && p.args == args && p.cwd == cwd) else { return false };
    if pins[i].target.starts_with(DIVIDER) || pins.get(i + 1).is_some_and(|p| p.target.starts_with(DIVIDER)) { return false; }
    let target = (1..).map(|n| format!("{DIVIDER}{n}")).find(|key| !pins.iter().any(|p| p.target == *key)).unwrap();
    pins.insert(i + 1, Pin { target, ..Default::default() });
    true
}
impl Item {
    fn divider(&self) -> bool { self.k == K::Sep && self.target.starts_with(DIVIDER) }
    // 先按归组键精确匹配；仅普通桌面固定项可借助启动器的 ID 对齐。
    // 不按显示名或文件名模糊合并，保留 PWA、宿主程序和商店应用的独立身份。
    fn launcher_matches(&self, exe: &str, id: &str) -> bool {
        if !self.pinned || self.k != K::App || self.pin_id.is_empty() || self.key.contains(['|', '!'])
            || self.pin_id.contains('!') || id.contains('!') {
            return false;
        }
        if self.pin_id.eq_ignore_ascii_case(id) { return !is_browser(exe) && tasks::host(exe).is_none(); }
        // 部分豆包版本未向窗口或托盘提供开始菜单的应用 ID。
        self.pin_id.eq_ignore_ascii_case("Doubao.ChatApp") && id.is_empty()
            && exe.rsplit(['\\', '/']).next().is_some_and(|s| s.eq_ignore_ascii_case("Doubao.exe"))
    }
    fn matches_window(&self, w: &tasks::Win) -> bool {
        self.key == w.key || !w.key.contains('|') && self.launcher_matches(&w.exe, &w.aumid)
    }
    fn matches_tray(&self, exe: &str, id: &str) -> bool {
        tray::matches_key(&self.key, exe, id) || self.launcher_matches(exe, id)
    }
    pub fn tray_key(&self) -> &str {
        if self.tray && !self.exe.is_empty() && !self.key.contains('!') { &self.exe } else { &self.key }
    }
    fn can_shift_to(&self, dst: &Item) -> bool {
        let from = class(self.k);
        let to = if dst.divider() { 1 } else { class(dst.k) };
        // 固定项不能拖进运行区，未固定应用拖到固定区时必须能重新启动。
        from != 0 && from == to && (!self.pinned || dst.pinned) && (!dst.pinned || self.can_open())
    }
    fn saved(&self) -> bool { self.pinned && !self.target.is_empty() && (self.k == K::App || self.divider()) }
}
/// 没用过的分组编号
fn new_group(v: &[Item]) -> String { (1..).map(|n| n.to_string()).find(|n| !flat(v).any(|i| i.group == *n)).unwrap() }
/// a 拖到 b 上能不能合成一组
fn joins(a: &Item, b: &Item) -> bool {
    let ok = |i: &Item| i.k == K::App && !i.target.is_empty() && (i.pinned || i.can_open());
    a.key != b.key && ok(a) && (b.k == K::Group || ok(b))
}
/// 能互相换位置的归为一类
/// 没有顶栏时放到 Dock 上的顶栏插件，标识的开头
pub const FILL: &str = "#bar:";
fn class(k: K) -> u8 { match k { K::App | K::Group => 1, K::Plug => 2, _ => 0 } }

impl Item {
    /// 把几个应用叠成一组；窗口、托盘状态是大家的总和
    pub fn pack(kids: Vec<Item>) -> Item {
        let id = kids.first().map(|i| i.group.clone()).unwrap_or_default();
        let name = kids.iter().map(|i| i.name.as_str()).collect::<Vec<_>>().join(" · ");
        Item { k: K::Group, key: format!("#group:{id}"), name, target: String::new(), args: String::new(), cwd: String::new(), icon: String::new(), pinned: true, wins: kids.iter().flat_map(|i| i.wins.clone()).collect(), exe: String::new(), aumid: String::new(), pin_id: String::new(), tray: kids.iter().any(|i| i.tray), group: id, kids }
    }
    /// 分组里窗口 h 所属的那个应用；不是分组就是自己
    pub fn of(&self, h: isize) -> &Item { self.kids.iter().find(|i| i.wins.contains(&h)).unwrap_or(self) }
    /// 固定的本地文件夹（网络路径不查，免得卡住）
    /// 目标是 Java / Python 的，图标和身份都要看窗口
    pub fn hosted(&self) -> bool { self.key.contains('|') && tasks::host(&self.target).is_some() }
    /// 找图标用的名字：应用名、程序名、应用标识
    fn names(&self) -> Vec<String> {
        // Java / Python 代为启动的（如 FinalShell），程序名都是 java、python：照它找会换成 Java、Python 的图标，盖住窗口上自己的
        if self.hosted() { return vec![self.name.clone(), self.aumid.clone()]; }
        // 没在运行的固定项不知道程序在哪，归组键里常常有
        let k = self.key.split('|').next().unwrap_or("");
        let exe = if !self.exe.is_empty() { &self.exe } else if k.contains(":\\") { k } else { &self.target };
        vec![self.name.clone(), crate::iconset::prog(exe), self.aumid.clone(), crate::iconset::prog(&self.target)]
    }
    /// 图标要跟着窗口变的。打包应用的窗口图标不可靠；文件资源管理器的随文件夹变，任务栏上不跟
    pub fn follows(&self) -> bool {
        self.k == K::App && self.icon.is_empty() && !self.wins.is_empty() && !self.target.starts_with("shell:") && !self.aumid.contains('!') && !self.exe.to_lowercase().ends_with("\\explorer.exe")
    }
    /// 再次打开的办法没有把握的（如 Minecraft，要由它的启动器打开）不能固定，也不能新开窗口
    pub fn can_open(&self) -> bool { !self.hosted() || !self.args.is_empty() }
    /// Everything 可配置为双击托盘才打开。沿用固定项和参数唤醒对应实例，
    /// 避免先单击再补双击时切换两次。直接操作托盘图标仍按真实鼠标事件发送。
    pub fn use_tray_click(&self) -> bool {
        if !self.wins.is_empty() { return false; }
        let exe = if self.exe.is_empty() { &self.key } else { &self.exe };
        let name = exe.rsplit(['\\', '/']).next().unwrap_or_default();
        // 浏览器常驻的托盘入口可能属于 Gemini 等后台功能，按固定目标和参数启动。
        !is_browser(exe) && !["Everything.exe", "Everything64.exe", "Everything32.exe"].iter().any(|n| name.eq_ignore_ascii_case(n))
    }
    pub fn folder(&self) -> bool { self.pinned && !self.target.starts_with("\\\\") && !self.target.is_empty() && is_dir(&self.target) }
    fn previewable(&self, c: &Opts) -> bool {
        self.k == K::App && (c.previews && !self.wins.is_empty() || c.stack_hover && self.folder())
    }
    /// 图标缓存键：自定义图标换了文件就换键
    pub fn icon_key(&self) -> std::borrow::Cow<'_, str> { if self.icon.is_empty() { (&self.key).into() } else { format!("{}#{}", self.key, self.icon).into() } }
}

/// 是不是文件夹。Dock 动画的每一帧都会对每个图标问一遍，两秒内不重复询问磁盘
fn is_dir(p: &str) -> bool {
    thread_local! { static SEEN: std::cell::RefCell<std::collections::HashMap<String, (std::time::Instant, bool)>> = Default::default(); }
    SEEN.with(|s| {
        let mut s = s.borrow_mut();
        if let Some(v) = s.get(p).filter(|v| v.0.elapsed().as_millis() < 2000) { return v.1; }
        let d = std::path::Path::new(p).is_dir();
        if s.len() > 256 { s.clear(); }
        s.insert(p.into(), (std::time::Instant::now(), d));
        d
    })
}

pub const LAUNCH_GUARD_MS: u128 = 800;
pub const WAKE_GUARD_MS: u128 = 500;
/// Dock 单击托盘后保留这次操作的目标，只给仍未开窗的同一图标补发双击。
pub struct TrayWake {
    pub key: String,
    icon: (isize, u32),
    foreground: HWND,
    started: Instant,
}
impl TrayWake {
    fn retry(&self, icon: Option<(isize, u32)>, foreground: HWND, visible: bool) -> bool {
        !visible && self.started.elapsed() < Duration::from_secs(1)
            && icon == Some(self.icon) && foreground == self.foreground
    }
}
pub const LAUNCH_FOCUS_MS: u128 = 6000;
/// 点击图标后，鼠标至少移动该物理像素并落到别处才解除悬停静默
pub const MUTE_MOVE_PX: i32 = 8;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum HoverAct { None, Arm, Switch, Leave, Cancel }

pub fn cursor_pt() -> (i32, i32) {
    let mut p = POINT::default();
    unsafe { let _ = GetCursorPos(&mut p); }
    (p.x, p.y)
}

/// 主键还按着没有；左右键互换时是右键
pub fn button_down() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    unsafe { GetAsyncKeyState(if GetSystemMetrics(SM_SWAPBUTTON) != 0 { VK_RBUTTON } else { VK_LBUTTON }.0 as i32) < 0 }
}
pub fn live_cursor() -> bool {
    #[cfg(feature = "shot")]
    { crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) }
    #[cfg(not(feature = "shot"))]
    { true }
}

/// 点击图标后禁止原地自动重弹预览；只有真正离开区域，或实际移动足够距离并离开原图标才解除
pub fn should_clear_mute(
    mute: Option<(&str, (i32, i32))>,
    cur_key: Option<&str>,
    cur_pt: (i32, i32),
    on_surface: bool,
) -> bool {
    let Some((mkey, mpt)) = mute else { return false };
    if !on_surface { return true; }
    let dist = (cur_pt.0 - mpt.0).abs() + (cur_pt.1 - mpt.1).abs();
    dist >= MUTE_MOVE_PX && cur_key != Some(mkey)
}

/// 鼠标在 Dock 上移动时决定窗口和文件夹预览的悬停动作
#[allow(clippy::too_many_arguments)]
pub fn hover_move_act(
    was: Option<usize>,
    now: Option<usize>,
    previewable: bool,
    previews: bool,
    preview_open: bool,
    preview_same: bool,
    other_pop: bool,
    armed: bool,
    muted: bool,
    just_unmuted: bool,
) -> HoverAct {
    if !previews || other_pop { return HoverAct::Cancel; }
    if muted {
        return if preview_open { HoverAct::Leave } else { HoverAct::Cancel };
    }
    if preview_open {
        if now.is_some() && previewable {
            return if preview_same { HoverAct::None } else { HoverAct::Switch };
        }
        return if now != was || just_unmuted { HoverAct::Leave } else { HoverAct::None };
    }
    if now.is_some() && previewable {
        if now != was || just_unmuted || !armed { HoverAct::Arm } else { HoverAct::None }
    } else {
        HoverAct::Cancel
    }
}

/// 按实际单元格宽度和底板与图标的纵向并集命中，放大凸出的部分也可点。
fn hit_at(rects: &[R], is_sep: impl Fn(usize) -> bool, plate: R, icon: f32, gap: f32, x: f32, y: f32) -> Option<usize> {
    rects.iter().enumerate().position(|(i, r)| {
        if is_sep(i) || y < r.y.min(plate.y) || y > (r.y + r.h).max(plate.y + plate.h) { return false; }
        let pad = (gap / 2.0) * if icon > 0.0 { (r.w / icon).max(1.0) } else { 1.0 };
        x >= r.x - pad && x < r.x + r.w + pad
    })
}

#[derive(Clone, Copy, PartialEq, Debug)]
/// Wake 是把窗口切到前面，Tray 是唤醒缩进托盘的应用
pub enum ClickKind { Launch, Wake, Tray, Min }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ClickAct { Launch, TrayWake, Show, Cycle, Min, Ignore }

/// 决定点击 Dock 应用图标的动作：优先唤醒缩进托盘的实例，并吸收误双击引起的双开、刚唤起即最小化或刚最小化又弹开。
/// gap：切到前面、最小化之后多少毫秒内的点击不算，用户可以调，0 是每次都算；启动和唤醒托盘的间隔不受它影响
pub fn decide_click(
    win_count: usize,
    active: bool,
    has_tray: bool,
    shift: bool,
    click_min: bool,
    gap: u128,
    prev: Option<(ClickKind, u128)>,
) -> ClickAct {
    if shift { return ClickAct::Launch; }
    let recent = |kind: ClickKind, limit: u128| prev.is_some_and(|(k, ms)| k == kind && ms < limit);
    if win_count == 0 {
        return if has_tray {
            if recent(ClickKind::Tray, WAKE_GUARD_MS) { ClickAct::Ignore } else { ClickAct::TrayWake }
        } else if recent(ClickKind::Launch, LAUNCH_GUARD_MS) {
            ClickAct::Ignore
        } else {
            ClickAct::Launch
        };
    }
    if active {
        if recent(ClickKind::Wake, gap) || recent(ClickKind::Tray, WAKE_GUARD_MS) || recent(ClickKind::Launch, WAKE_GUARD_MS) {
            return ClickAct::Ignore;
        }
        if win_count == 1 {
            if click_min && !recent(ClickKind::Min, gap) { ClickAct::Min } else { ClickAct::Ignore }
        } else {
            ClickAct::Cycle
        }
    } else if recent(ClickKind::Wake, gap) || recent(ClickKind::Tray, WAKE_GUARD_MS) || recent(ClickKind::Min, gap) {
        ClickAct::Ignore
    } else {
        ClickAct::Show
    }
}

/// 从 Dock 冷启动的应用冒出首个新窗口时，若仍压在后台且用户期间未切去别的应用，则主动拉到前台
pub fn should_focus_launched(
    pending_key: &str,
    launched_ms: u128,
    fg_at_launch: isize,
    cur_fg: isize,
    win_key: &str,
    win_hwnd: isize,
) -> bool {
    launched_ms < LAUNCH_FOCUS_MS
        && !pending_key.is_empty()
        && pending_key == win_key
        && win_hwnd != cur_fg
        && cur_fg == fg_at_launch
}

pub struct Drag {
    pub key: String, start: (f32, f32), pos: (f32, f32), on: bool,
    /// 正停在哪一项的正中；停够了变成 merge：此时松手就合成一组
    over: Option<String>, merge: Option<String>,
    /// 从展开的分组里拖出来的：放在 Dock 外面不算移除
    kept: bool,
}
/// 拨一下晃多久（秒）；一个图标最多同时叠几下
const SWAY: f32 = 0.9;
const POKES: usize = 4;
/// 晃到剩多少像素就算停了，再小看不出来
const SWAY_END: f32 = 0.4;
/// 只有图标在晃时隔多久画一次：约 40 帧，肉眼差别很小，显卡和桌面合成都省得多
const SWAY_GAP: std::time::Duration = std::time::Duration::from_millis(22);
const SWAY_FADE: f32 = 5.5;
const SWAY_TURN: f32 = 15.0;
/// 从 t 秒往后最多还能晃到最远处的几成
fn sway_left(t: f32) -> f32 {
    let top = (SWAY_TURN / SWAY_FADE).atan() / SWAY_TURN;
    (-SWAY_FADE * (t - top)).exp() / (SWAY_TURN * top).sin()
}
/// 拨出去 by（内部坐标），过了 t 秒还看得出在晃
fn swaying(by: (f32, f32), t: f32, scale: f32) -> bool { t < SWAY && by.0.abs().max(by.1.abs()) * scale * sway_left(t) >= SWAY_END }
/// 拨出去以后来回晃着停下，最远正好到 1
fn sway(t: f32) -> f32 {
    const A: f32 = SWAY_FADE;
    const W: f32 = SWAY_TURN;
    if !(0.0..SWAY).contains(&t) { return 0.0; }
    let top = (W / A).atan() / W;
    (-A * (t - top)).exp() * (W * t).sin() / (W * top).sin() * ((SWAY - t) / 0.15).min(1.0)
}
/// 晃开的图标连同角标、进度条最多占多大：角标会伸出图标右边和上边一点
fn swing_box(r: R) -> R { R::new(r.x - 6.0, r.y - 6.0, r.w + 20.0, r.h + 12.0) }
/// 两块合起来
fn both(a: R, b: R) -> R {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    R::new(x, y, (a.x + a.w).max(b.x + b.w) - x, (a.y + a.h).max(b.y + b.h) - y)
}
/// 几下叠在一起偏了多少（内部坐标）。不能晃出 Dock 的窗口，也不能盖住下面的指示点
fn swayed(v: impl Iterator<Item = ((f32, f32), f32)>, icon: f32) -> (f32, f32) {
    let (x, y) = v.fold((0.0, 0.0), |a, (by, t)| { let k = sway(t); (a.0 + by.0 * k, a.1 + by.1 * k) });
    (x.clamp(-0.4 * icon, 0.4 * icon), y.clamp(-0.4 * icon, 0.1 * icon))
}
/// 屏幕上的方向 → 内部方向（内部一律按底边算）
fn turn_in(pos: u8, (x, y): (f32, f32)) -> (f32, f32) { match pos { 0 => (x, y), 3 => (x, -y), 1 => (y, -x), _ => (y, x) } }
/// 告诉插件的编号：这次运行里不变，编号本身看不出是什么
pub fn tag_of(key: &str) -> u32 {
    static SEEN: std::sync::LazyLock<std::sync::Mutex<HashMap<String, u32>>> = std::sync::LazyLock::new(Default::default);
    let mut v = SEEN.lock().unwrap();
    if let Some(n) = v.get(key) { return *n; }
    let n = v.len() as u32 + 1;
    v.insert(key.into(), n);
    n
}
/// 停多久算要合成一组（毫秒）
const MERGE: u32 = 160;

#[derive(Clone, Copy)]
enum Bounce { Launch(Instant), Message(Instant) }

impl Bounce {
    fn height(self, now: Instant) -> f32 {
        let (start, period, height, decay) = match self {
            Self::Launch(t) => (t, 0.6, 0.38, 2.2),
            Self::Message(t) => (t, 0.45, 0.28, 1.15),
        };
        let t = now.saturating_duration_since(start).as_secs_f32();
        if t >= self.duration() { return 0.0; }
        (t * std::f32::consts::PI / period).sin().abs() * height * (1.0 - t / decay)
    }
    fn duration(self) -> f32 { match self { Self::Launch(_) => 1.8, Self::Message(_) => 0.9 } }
    fn active(self, c: &Opts, now: Instant) -> bool {
        let start = match self {
            Self::Launch(t) => t,
            Self::Message(t) if c.notify_bounce && !c.dnd => t,
            _ => return false,
        };
        now.saturating_duration_since(start).as_secs_f32() < self.duration()
    }
}

// 先按应用标识匹配，再用程序路径。浏览器安装的网页应用不能共用浏览器的提醒。
fn message_target(item: &Item, note: &notify::Note, exe: &str, fg: isize) -> bool {
    if item.k == K::Group { return item.kids.iter().any(|kid| message_target(kid, note, exe, fg)); }
    if item.k != K::App || item.wins.contains(&fg) || note.aumid.is_empty() { return false; }
    if item.aumid.eq_ignore_ascii_case(&note.aumid) || item.key.eq_ignore_ascii_case(&note.aumid) { return true; }
    if item.key.contains('|') || note.aumid.contains("_crx_") || note.aumid.contains("-pwa") { return false; }
    let path = if item.exe.is_empty() { &item.key } else { &item.exe };
    note.matches_icon(path, &item.aumid) || !exe.is_empty() && (path.eq_ignore_ascii_case(exe) || tray::matches_key(&item.key, exe, ""))
}

pub struct Dock {
    pub surf: Surface,
    pub sensor: Surface,
    pub items: Vec<Item>,
    /// 运行中但不显示的应用：设置里关掉了，或者窗口都在别的虚拟桌面上（顶栏、灵动岛仍要用到名称）
    pub others: Vec<Item>,
    /// 各应用的先后，包括眼下在别的虚拟桌面上的
    order: Vec<String>,
    /// 鼠标（逻辑坐标）；None 表示不在 Dock 上
    pub mouse: Option<(f32, f32)>,
    last_x: f32,
    amp: f32,
    pub hide: f32,
    /// 与 plate 和 rects 一起保存本帧真实位移，供命中测试和神奇动画反算。
    slide: f32,
    pub dirty: bool,
    bounce: HashMap<String, Bounce>,
    /// 插件拨过的图标：(哪个, 往哪边拨多远, 何时)
    pokes: Vec<(String, (f32, f32), Instant)>,
    /// 这一次只有图标在晃，别的都没变：只重画晃到的那一块
    pub only_sway: bool,
    /// 上次画的时候晃开的图标占了哪一块，和当时的窗口大小
    swung: Option<(R, (i32, i32))>,
    /// 自检：上次只画了哪一块；把晃动停在拨出去后的第几秒
    #[cfg(feature = "shot")]
    pub patched: Option<R>,
    #[cfg(feature = "shot")]
    pub sway_at: Option<f32>,
    pub drag: Option<Drag>,
    /// 正在拖动，或松手后还没停稳
    pub carry: Option<Carry>,
    /// 名称气泡、悬浮底色的淡入淡出，图标增减时的让位
    go: crate::glide::Glide,
    /// 上次画的有哪些；增减后正在让位
    keys: Vec<String>, flow: bool,
    /// 上次每个图标画的图和位置（相对这条边的起点）：它没了以后拿来淡出。正在淡出的：(图, 位置, 从何时起)
    faces: Vec<(String, ID2D1Bitmap, R)>, gone: Vec<(String, ID2D1Bitmap, R)>,
    /// 名称气泡里最后写的什么、在哪：鼠标走了以后淡出
    tip: Option<(String, R)>,
    rects: Vec<R>,
    pub plate: R,
    /// 本帧供绘制和插件共用的窗口内底板矩形和圆角。分块样式没有整条底板。
    pub(crate) painted_plate: Option<(R, f32)>,
    /// 下沉模式上浮后仍接住原来停在边缘的鼠标。
    edge_hit: bool,
    pub last: Instant,
    pub bin_full: bool,
    /// 实际显示的图标大小（条目过多时小于设置值）
    icon: f32,
    gap: f32,
    /// 悬停计时器是否在走
    pub armed: bool,
    /// 点击图标后的悬停静默：(应用键, 点击时的屏幕物理坐标)
    pub hover_mute: Option<(String, (i32, i32))>,
    cover: Option<(u64, Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>)>,
    /// 不确定进度里来回走的那一段
    pub sweep: tray::Sweep,
    /// 叠在画好的 Dock 上的角标图
    spots: Vec<Spot>,
    wheel: Instant,
    last_click: Option<(String, ClickKind, Instant)>,
    number_cycle: Option<(String, Vec<isize>, usize, Instant)>,
    /// 有窗口挡在 Dock 的位置上
    pub blocked: bool,
    /// 后面垫着窗口，不是桌面：玻璃边缘不能再折射壁纸
    pub over_win: bool,
    /// 开始菜单压在上面，先收起
    pub duck: bool,
    /// 有窗口正往图标里收：收起着的先探出来接
    pub peek: bool,
    /// 全屏应用上主动唤出的面板关闭前，保留本屏顶栏和 Dock。
    pub panel_game: isize,
    /// 自动隐藏：鼠标刚离开，等到这时再收起；中途回来就不收
    stay: Option<Instant>,
    /// 0 底边 1 左 2 右。内部一律按「底边」计算，落笔和取鼠标坐标时再转
    pos: u8,
}

const PAD: f32 = 7.0;
const FOOT: f32 = 9.0;

/// 自检用：整条重画、只补角标的次数
#[cfg(feature = "shot")]
pub static DRAWN: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
#[cfg(feature = "shot")]
fn drawn(i: usize) { DRAWN[i].fetch_add(1, std::sync::atomic::Ordering::Relaxed); }

/// 一个角标图：哪个窗口的、在 Dock 窗口里的物理像素 (左, 上, 边长)、盖住的原来的像素、画的是第几张。
/// 应用拿它做动画时每秒换几十张，换图只改这一小块，不重画整条 Dock
struct Spot { win: isize, at: (i32, i32, i32), under: Vec<u8>, rev: u64 }
impl Spot {
    fn new(px: &mut [u8], size: (i32, i32), win: isize, at: (i32, i32, i32), p: &tray::Pic) -> Spot {
        let under = Self::rows(size, at).flat_map(|r| px[r].to_vec()).collect();
        lay(px, size, at, p.size, &p.px);
        Spot { win, at, under, rev: p.rev }
    }
    fn turn(&mut self, px: &mut [u8], size: (i32, i32), p: &tray::Pic) {
        let mut k = 0;
        for r in Self::rows(size, self.at) { let n = r.len(); px[r].copy_from_slice(&self.under[k..k + n]); k += n; }
        lay(px, size, self.at, p.size, &p.px);
        self.rev = p.rev;
    }
    /// 露在窗口里的每一行，是像素里的哪一段
    fn rows((w, h): (i32, i32), (x, y, n): (i32, i32, i32)) -> impl Iterator<Item = std::ops::Range<usize>> {
        (y.clamp(0, h)..(y + n).clamp(0, h)).map(move |j| ((j * w + x.clamp(0, w)) * 4) as usize..((j * w + (x + n).clamp(0, w)) * 4) as usize)
    }
}

impl Dock {
    pub fn new(g: &Gfx, scale: f32) -> windows::core::Result<Dock> {
        let (surf, sensor) = (Surface::new(g, SURF_CLASS, false, scale)?, Surface::bare(SURF_CLASS, false, scale)?);
        crate::drop::watch(surf.hwnd, crate::drop::Accept::Dock);
        crate::drop::watch(sensor.hwnd, crate::drop::Accept::Hover);
        unsafe {
            DragAcceptFiles(surf.hwnd, true);
            for m in [WM_DROPFILES, 0x49] { let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None); }
        }
        Ok(Dock {
            order: vec![],
            surf, sensor, items: vec![], others: vec![], mouse: None, last_x: 0.0, amp: 0.0, hide: 0.0, slide: 0.0, dirty: true, edge_hit: false,
            bounce: HashMap::new(), pokes: vec![], only_sway: false, swung: None, painted_plate: None,
            #[cfg(feature = "shot")]
            patched: None,
            #[cfg(feature = "shot")]
            sway_at: None,
            drag: None, stay: None, carry: None, rects: vec![], plate: R::default(), last: Instant::now(), bin_full: false, icon: 48.0, gap: 6.0, armed: false, hover_mute: None, cover: None, sweep: Default::default(), go: Default::default(), keys: vec![], flow: false, faces: vec![], gone: vec![], tip: None, spots: vec![], wheel: Instant::now(), last_click: None, number_cycle: None, blocked: false, over_win: false, duck: false, peek: false, panel_game: 0, pos: 0,
        })
    }
    // 内部坐标从桌面向屏幕边缘递增。顶部 Dock 按屏幕下沿对齐图标，
    // 放大先用上方的空隙，空间不足时才向桌面延伸。收起位移始终跟随底板。
    fn icon_y(pos: u8, py: f32, ph: f32, foot: f32, size: f32, edge: f32) -> f32 {
        if pos == 3 { (py + foot).min(edge - size) } else { py + ph - foot - size }
    }
    fn plate_h(c: &Opts) -> f32 { c.icon + PAD + FOOT + c.dock_h }
    /// 底板上沿和相对停稳位置的位移。画布给名称气泡和放大图标留的空白
    /// 不参与滑动。隐藏终点越过边缘 4 个逻辑像素，按实际绘制坐标计算位移。
    fn slide_at(c: &Opts, h: f32, scale: f32, hide: f32) -> (f32, f32) {
        let depth = c.margin + Self::plate_h(c);
        let snap = |y: f32| (y * scale).round() / scale;
        let home = h - depth;
        let py = snap(home + hide * (depth + 4.0));
        (py, py - snap(home))
    }
    /// 需要向系统申请保留的高度
    pub fn reserve(&self, c: &Opts) -> f32 { Self::plate_h(c) + c.margin + c.margin.min(6.0) }
    fn size(k: K, c: &Opts) -> f32 { if k == K::Sep { c.divider_width } else { c.icon + c.gap + if c.finish == TILES { 10.0 } else { 0.0 } } }
    fn base(&self, c: &Opts) -> f32 { self.items.iter().map(|i| Self::size(i.k, c)).sum::<f32>() }
    /// 静止时底板宽度：内容宽度与「最小宽度」设置取大者
    fn rest(base: f32, c: &Opts, sw: f32) -> f32 { (base + 2.0 * PAD).max(sw * c.dock_w / 100.0).min(sw) }

    /// 画布重建后封面要重新读
    pub fn forget_cover(&mut self) { self.cover = None; self.faces.clear(); self.gone.clear(); }
    /// 自动隐藏，已经完全收起
    pub fn hidden(&self) -> bool { self.hide > 0.98 }
    /// 完全露在外面，没有收起也不在半路
    pub fn risen(&self) -> bool { self.hide < 0.02 }
    #[cfg(feature = "shot")]
    pub fn moving(&self, c: &Opts) -> bool { self.gliding(c) || self.swaying() }
    /// 有图标被插件拨得还在晃
    pub fn swaying(&self) -> bool { !self.pokes.is_empty() }
    /// 这一帧要不要画。只有图标在晃时不跟满刷新率
    pub fn due(&self, c: &Opts) -> bool { self.dirty || self.gliding(c) || self.swaying() && self.last.elapsed() >= SWAY_GAP }
    /// 图标晃动以外的动画
    pub fn gliding(&self, c: &Opts) -> bool {
        self.drag.as_ref().is_some_and(|d| d.on && live_cursor() && (d.kept || !button_down())) || self.amp != self.amp_to(c) || self.hide != self.hide_to(c) || !self.bounce.is_empty() || self.carry.as_ref().is_some_and(|c| c.moving()) || self.go.moving()
    }
    fn amp_to(&self, c: &Opts) -> f32 { if c.magnify && self.mouse.is_some() && self.drag.as_ref().is_none_or(|d| !d.on) { 1.0 } else { 0.0 } }
    fn partial(c: &Opts) -> bool { c.dock_float && !c.autohide && c.dock_visible < 100.0 }

    /// 沿用自动隐藏的滑动坐标，不移动窗口，越过边缘的内容由本屏画布裁剪。
    fn rest_hide(c: &Opts, icon: f32) -> f32 {
        if !Self::partial(c) { return 0.0; }
        let ph = Self::plate_h(&Opts { icon, ..*c });
        let depth = ph + c.margin;
        // 高底板配小图标时也至少露出一段能点击的图标。
        let inset = if c.dock_pos == 3 { FOOT } else { PAD } + c.dock_h / 2.0;
        let visible = (ph * c.dock_visible / 100.0).max(inset + 6.0);
        (depth - visible) / (depth + 4.0)
    }

    fn hide_to(&self, c: &Opts) -> f32 {
        if self.drag.is_some() { return 0.0; }
        if c.autohide && self.duck { return 1.0; }
        if self.mouse.is_some() || self.stay.is_some() || self.peek || self.panel_game != 0 { return 0.0; }
        if c.autohide && (c.hide_when == 0 || self.blocked) { 1.0 } else { Self::rest_hide(c, self.icon) }
    }

    pub fn step(&mut self, c: &Opts) {
        let dt = self.last.elapsed().as_secs_f32();
        self.last = Instant::now();
        let (amp, hide) = (self.amp_to(c), self.hide_to(c));
        let still = self.go.still.get();
        self.amp = if still { amp } else { amplify(self.amp, amp, dt, c.rate()) };
        self.hide = if !c.slide_fx || still { hide } else { crate::glide::auto_hide(self.hide, hide, dt, c.rate()) };
        self.bounce.retain(|_, b| b.active(c, self.last));
        let scale = self.surf.scale;
        self.pokes.retain(|p| swaying(p.1, p.2.elapsed().as_secs_f32(), scale));
        self.dirty = true;
    }
    pub fn bounce(&mut self, k: &str) { self.bounce.insert(k.into(), Bounce::Launch(Instant::now())); self.dirty = true; }

    /// 每个图标：(条目, 是什么, 窗口内的逻辑坐标)。按上次画的来，分隔线不算
    pub fn spots(&self) -> Vec<(&Item, &'static str, R)> {
        let h = self.dim().1;
        self.keys.iter().zip(&self.rects).filter_map(|(k, r)| {
            let it = self.items.iter().find(|i| i.key == *k)?;
            let what = match it.k { K::App => "app", K::Group => "group", K::Apps => "apps", K::Bin => "bin", K::Prefs => "settings", K::Tray => "tray", K::Plug => "plugin", K::Sep => return None };
            Some((it, what, Self::out(self.pos, h, *r)))
        }).collect()
    }
    #[cfg(feature = "shot")]
    pub fn clear_pokes(&mut self) { self.pokes.clear(); }
    #[cfg(feature = "shot")]
    pub fn poked(&self) -> usize { self.pokes.len() }
    /// 拨一下图标：(x, y) 是屏幕方向上拨出去多远，不写就往屏幕里弹。没有这个图标、它正晃得厉害就不理
    pub fn poke(&mut self, id: u32, by: Option<(f32, f32)>) -> bool {
        let Some(k) = self.items.iter().find(|i| i.k != K::Sep && tag_of(&i.key) == id).map(|i| i.key.clone()) else { return false };
        if self.pokes.iter().filter(|p| p.0 == k).count() >= POKES { return false; }
        let by = by.map_or((0.0, -self.icon * 0.3), |v| turn_in(self.pos, v));
        self.pokes.push((k, by, Instant::now()));
        true
    }

    pub fn at(&self, x: f32, y: f32) -> Option<usize> {
        // 底板外的透明空隙可维持展开，但不能触发图标预览或点击。
        if self.hidden() { return None; }
        let mut hit = self.plate;
        if self.edge_hit { hit.h = self.dim().1 - hit.y; }
        hit_at(&self.rects, |i| self.items.get(i).is_none_or(|it| it.k == K::Sep), hit, self.icon, self.gap, x, y)
    }
    pub fn center(&self, i: usize) -> f32 { self.rects.get(i).map(|r| r.x + r.w / 2.0).unwrap_or(0.0) }
    pub fn top(&self) -> f32 { self.plate.y }
    fn cursor_pos(&self) -> Option<(f32, f32)> {
        if !live_cursor() || !self.surf.shown.get() { return None; }
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) }.ok()?;
        // 左侧 Dock 的最外列映射成 y=h，右侧和底部的 y=h 却已属于相邻屏。
        in_rect(p, self.surf.bounds()).then(|| self.pt(p.x - self.surf.x, p.y - self.surf.y))
    }
    pub fn cursor_on_dock(&self) -> Option<(f32, f32)> {
        let (x, y) = self.cursor_pos()?;
        let (w, h) = self.dim();
        let over = over_range(self.plate, &self.rects, self.icon, w, h, self.slide, self.mouse.is_some() && !self.risen(), x, y);
        (over || self.at(x, y).is_some()).then_some((x, y))
    }
    pub fn cursor_over(&self) -> bool { self.cursor_on_dock().is_some() }
    /// 光标当前实际落在哪个 Dock 图标上（兼容放大凸出底板顶部的图标）
    pub fn cursor_at(&self) -> Option<usize> {
        let (x, y) = self.cursor_pos()?;
        self.at(x, y)
    }
    /// (沿边长度, 厚度)，逻辑像素
    fn dim(&self) -> (f32, f32) { let (w, h) = (self.surf.w as f32 / self.surf.scale, self.surf.h as f32 / self.surf.scale); if matches!(self.pos, 0 | 3) { (w, h) } else { (h, w) } }
    /// 窗口内的物理坐标 → 内部坐标
    pub fn pt(&self, x: i32, y: i32) -> (f32, f32) {
        Self::point(self.pos, self.surf.w, self.surf.h, self.surf.scale, x, y)
    }
    fn point(pos: u8, width: i32, height: i32, scale: f32, x: i32, y: i32) -> (f32, f32) {
        let (along, across) = match pos { 0 => (x, y), 3 => (x, height - y), 1 => (y, width - x), _ => (y, x) };
        (along as f32 / scale, across as f32 / scale)
    }
    /// 内部坐标的矩形 → 窗口内的逻辑坐标
    fn out(pos: u8, h: f32, r: R) -> R { match pos { 0 => r, 3 => R::new(r.x, h - r.y - r.h, r.w, r.h), 1 => R::new(h - r.y - r.h, r.x, r.h, r.w), _ => R::new(r.y, r.x, r.h, r.w) } }
    fn plate_rect(pos: u8, bounds: RECT, scale: f32, plate: R, hidden: bool) -> Option<RECT> {
        if hidden || plate.w <= 0.0 || plate.h <= 0.0 || scale <= 0.0 { return None; }
        let (bw, bh) = ((bounds.right - bounds.left) as f32 / scale, (bounds.bottom - bounds.top) as f32 / scale);
        let h = if matches!(pos, 0 | 3) { bh } else { bw };
        let r = Self::out(pos, h, plate);
        let left = (bounds.left + (r.x * scale).floor() as i32).max(bounds.left);
        let top = (bounds.top + (r.y * scale).floor() as i32).max(bounds.top);
        let right = (bounds.left + ((r.x + r.w) * scale).ceil() as i32).min(bounds.right);
        let bottom = (bounds.top + ((r.y + r.h) * scale).ceil() as i32).min(bounds.bottom);
        (right > left && bottom > top).then_some(RECT { left, top, right, bottom })
    }
    /// Dock 当前实际画出的底板在屏幕上的物理矩形；完全收起或未显示时返回 None
    pub fn visible_plate(&self) -> Option<RECT> {
        if !self.surf.shown.get() { return None; }
        Self::plate_rect(self.pos, self.surf.bounds(), self.surf.scale, self.plate, self.hidden())
    }
}

/// 窗口是否真的压到区域上：窗口四周有几像素看不见的边框，擦边不算
pub fn meets(w: RECT, d: RECT) -> bool { w.left + 10 < d.right && w.right - 10 > d.left && w.top + 2 < d.bottom && w.bottom - 10 > d.top }
/// 窗口有没有压住这块屏上的区域。最大化的窗口四边会伸到隔壁屏，缩放越大伸得越多，只算在它所在的屏上；
/// 其余按看得见的边框再比一次，横跨两块屏的照样算
pub fn presses(w: RECT, d: RECT, zoomed: impl Fn() -> bool, here: impl Fn() -> bool, seen: impl Fn() -> RECT) -> bool {
    meets(w, d) && if zoomed() { here() } else { meets(seen(), d) }
}

/// 只缓动放大幅度，横向中心始终跟着鼠标。移开时图标略慢地落回去。
fn amplify(v: f32, to: f32, dt: f32, speed: f32) -> f32 {
    crate::glide::approach(v, to, dt, (if to == 1.0 { 0.030 } else { 0.045 }) / speed)
}

fn bell_int(t: f32, range: f32) -> f32 {
    let t = t.clamp(-range, range);
    0.5 * t + range / (2.0 * std::f32::consts::PI) * (std::f32::consts::PI * t / range).sin()
}

/// 鼠标附近按余弦积分放大；返回每项宽度倍率与使鼠标点不动的位移。
/// 使用连续积分可消除横扫图标/分隔线时的宽度波纹与左右未放大图标抖动
pub fn magnify(sizes: &[f32], mx: f32, amp: f32, mag: f32, range: f32) -> (Vec<f32>, f32) {
    let gain = amp * (mag - 1.0);
    if gain == 0.0 || range <= 0.0 || sizes.is_empty() { return (vec![1.0; sizes.len()], 0.0); }
    let mut x = 0.0;
    let first = bell_int(-mx, range);
    let mut prev = first;
    let mut out = Vec::with_capacity(sizes.len());
    for &s in sizes {
        x += s;
        let end = bell_int(x - mx, range);
        out.push(if s > 0.0 { 1.0 + gain * (end - prev) / s } else { 1.0 });
        prev = end;
    }
    // 鼠标下基准点映射后的位置；位于 [range, base - range] 内时 off 恒为 -gain * range / 2
    let off = gain * first;
    (out, off)
}

/// 放大完全展开时的稳定总宽增量（连续积分的精确上界）
pub fn magnify_extra(sizes: &[f32], mag: f32, range: f32) -> f32 {
    if mag <= 1.0 || range <= 0.0 || sizes.is_empty() { return 0.0; }
    let base: f32 = sizes.iter().sum();
    (mag - 1.0) * 2.0 * bell_int(base / 2.0, range)
}

/// 悬浮放大时稳定底板的左右边界（不随 mx 位置变化，仅随 amp 平滑展开/收回）
fn plate_span(w: f32, left: f32, base: f32, half: f32, extra: f32, align: u8, from: f32, span: f32) -> (f32, f32) {
    let (rest_l, rest_r) = (w / 2.0 - half, w / 2.0 + half);
    let (exp_l, exp_r) = match align {
        0 => (left - PAD, (left + base + extra + PAD).max(rest_r)),
        2 => ((left - extra - PAD).min(rest_l), left + base + PAD),
        _ => ((left - extra / 2.0 - PAD).min(rest_l), (left + base + extra / 2.0 + PAD).max(rest_r)),
    };
    (exp_l.max(from + 2.0).min(rest_l), exp_r.min(from + span - 2.0).max(rest_r))
}

/// 单击时文件夹在前，悬停时优先列出应用和快捷方式。同类按修改时间倒序。
pub fn listing(dir: &str, apps_first: bool) -> (Vec<(bool, String, String)>, usize) {
    use std::os::windows::fs::MetadataExt;
    let mut v: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().take(2000).filter_map(|e| { let m = e.metadata().ok()?; (m.file_attributes() & 6 == 0).then(|| (!m.is_dir(), std::cmp::Reverse(m.last_write_time()), e.file_name().to_string_lossy().to_string(), e.path())) }).collect();
    v.sort_by_cached_key(|(file, time, name, _)| (!(apps_first && *file && is_app(name)), *file, *time));
    let n = v.len();
    (v.into_iter().take(32).map(|(file, _, name, p)| (file, name, p.to_string_lossy().into())).collect(), n)
}

/// 标题里的未读数，如「(12) 收件箱」
pub fn unread(t: &str) -> Option<String> {
    let r = t.strip_prefix('(').or_else(|| t.strip_prefix('（'))?;
    let n: String = r.chars().take_while(|c| c.is_ascii_digit()).collect();
    let rest = &r[n.len()..];
    let plus = rest.starts_with('+');
    let rest = rest.trim_start_matches('+');
    (!n.is_empty() && n.len() < 5 && n != "0" && (rest.starts_with(')') || rest.starts_with('）'))).then(|| if plus || n.len() > 2 { "99+".into() } else { n })
}

/// `ITaskbarList3::SetOverlayIcon` 叠加图标是否应视为未读红点：
/// 主流桌面浏览器会用叠加图标贴多账号/配置文件头像而非未读通知（已安装的 Chromium PWA 含 `._crx_` 除外）
pub fn overlay_is_badge(exe: &str, aumid: &str) -> bool {
    !is_browser(exe) || aumid.as_bytes().windows(6).any(|w| w.eq_ignore_ascii_case(b"._crx_"))
}
/// 是不是主流的桌面浏览器
pub fn is_browser(exe: &str) -> bool {
    let name = exe.rsplit(['\\', '/']).next().unwrap_or("");
    const BROWSERS: &[&str] = &[
        "chrome.exe", "msedge.exe", "brave.exe", "firefox.exe", "vivaldi.exe", "opera.exe",
        "chromium.exe", "arc.exe", "zen.exe", "floorp.exe", "waterfox.exe", "librewolf.exe",
        "centbrowser.exe", "360chrome.exe", "360chromex.exe", "360se.exe", "qqbrowser.exe",
        "sogouexplorer.exe", "quark.exe", "ucbrowser.exe", "thorium.exe", "helium.exe",
        "yandex.exe",
    ];
    BROWSERS.iter().any(|b| name.eq_ignore_ascii_case(b))
}

/// 各应用的先后。now 是刚才列着的，可能拖动过，照它的来；其余的在别的虚拟桌面上，留在原来的位置，切回去时不会乱
fn keep_order(was: &[String], now: &[&str]) -> Vec<String> {
    let mut next = now.iter().copied();
    let mut v: Vec<&str> = was.iter().filter_map(|k| if now.contains(&k.as_str()) { next.next() } else { Some(k) }).collect();
    v.extend(next);
    v.into_iter().map(String::from).collect()
}

/// 边缘感应条厚度（物理像素）：按缩放等比放宽，避免高 DPI 或远程缩放窗口下仅 1~2 像素难以命中
fn sensor_thick(scale: f32) -> i32 { (6.0 * scale).round().clamp(4.0, 16.0) as i32 }

/// 感应条的 (左, 上, 宽, 高)：d 是 Dock 露出时占的区域。两端各让 1 像素，取整后也不会伸到底板外面
fn sensor_at(d: RECT, pos: u8, t: i32) -> (i32, i32, i32, i32) {
    let (w, h) = (d.right - d.left, d.bottom - d.top);
    let thick = t.clamp(1, (if matches!(pos, 0 | 3) { h } else { w }).max(1));
    match pos {
        3 => (d.left + 1, d.top, (w - 2).max(1), thick),
        0 => (d.left + 1, d.bottom - thick, (w - 2).max(1), thick),
        1 => (d.left, d.top + 1, thick, (h - 2).max(1)),
        _ => (d.right - thick, d.top + 1, thick, (h - 2).max(1)),
    }
}

/// 判断光标是否落在 Dock 有效区域内；正在滑出途中按完全露出后的目标上沿宽限，防止远程光标触底回弹时在半路被掐断收回
#[allow(clippy::too_many_arguments)]
fn over_range(plate: R, rects: &[R], icon: f32, w: f32, h: f32, slide: f32, waking: bool, x: f32, y: f32) -> bool {
    let pad_x = icon * 0.5;
    let (lo, hi) = if plate.w > 0.0 { ((plate.x - pad_x).max(0.0), (plate.x + plate.w + pad_x).min(w)) } else { (0.0, w) };
    let cur_top = rects.iter().map(|r| r.y).fold(plate.y, f32::min).min(h - 8.0);
    let top = if waking && plate.w > 0.0 {
        let risen_top = (plate.y - slide).max(0.0);
        cur_top.min(risen_top)
    } else {
        cur_top
    };
    x >= lo && x < hi && y >= top && y <= h + 0.5
}
/// 等着收起时多久看一次鼠标
const STAY_MS: u32 = 60;
/// 等着收起的 Dock 接下来等到什么时候，None 是不用再等。back：鼠标回到图标上了，由它自己撑着；over：还在 Dock 的范围里，重新计时
fn stay_next(stay: Option<Instant>, now: Instant, back: bool, over: bool, wait: Duration) -> Option<Instant> {
    let t = stay?;
    if back { None } else if over { Some(now + wait) } else { (now < t).then_some(t) }
}

impl App {
    /// 只消费这次到达的通知，和系统横幅、灵动岛用同一套静音规则。
    pub fn bounce_notifications(&mut self) {
        let notes = notify::take_arrivals();
        if notes.is_empty() || !self.cfg.notify_bounce || self.cfg.dnd || !self.fx_ok() { return; }
        for note in notes {
            if note.is_local() && !notify::waiting(&note.aumid) { continue; }
            if self.cfg.mutes.iter().any(|m| m == crate::center::group_key(&note)) { continue; }
            let exe = if note.is_local() { note.aumid.clone() } else { self.note_exe(&note.aumid).unwrap_or_default() };
            if !exe.is_empty() && self.cfg.mutes.iter().any(|m| m.eq_ignore_ascii_case(&exe)) { continue; }
            self.each(|a| {
                if !a.cfg.dock_on() || a.dock.hidden() { return; }
                let Some(it) = a.dock.items.iter().find(|it| message_target(it, &note, &exe, a.fg)) else { return };
                // 连续到达的消息共用一次动画，不打断正在进行的启动弹跳。
                a.dock.bounce.entry(it.key.clone()).or_insert_with(|| Bounce::Message(Instant::now()));
                a.dock.dirty = true;
            });
        }
    }

    /// 固定项 + 运行中的窗口 → Dock 条目
    pub fn dock_pixels(&self) -> i32 {
        let c = &self.cfg;
        (c.icon * if c.magnify { c.mag_scale } else { 1.0 } * self.max_scale()).ceil().clamp(64.0, 256.0) as i32
    }
    pub fn sync_dock(&mut self) {
        self.home(|a| a.listers = a.find_listers());
        if self.cfg.bin_visible() { tasks::bin_async(self.ctl); }
        let tray_live = tray::live_entries();
        let mut slots = vec![];
        self.each(|a| {
            a.sync_one(&tray_live);
            if a.cfg.dock_numbers && a.cfg.dock_on() {
                slots.push((a.screen, numbered(&a.dock.items).take(10).count()));
            }
        });
        crate::winkey::dock_slots(slots);
        // 释放已关闭应用的图标；各屏的 Dock 共用一份缓存，都用不到的才释放。在别的虚拟桌面上的留着，切过去时不用重新读
        let live: Vec<String> = self.rest.iter().map(|v| &v.dock).chain([&self.dock]).flat_map(|d| flat(&d.items).chain(&d.others).map(|i| i.icon_key().into_owned())).collect();
        let store = self.on_pop(|a| a.panel_id().is_some()) || self.home(|a| a.prefs_mut().is_some_and(|p| p.page.as_deref() == Some(crate::store::PAGE) || matches!(p.tab, crate::settings::PLUG | crate::settings::ABOUT | crate::settings::SUPPORT)));
        let isle = self.live_pics();
        let cards = self.home(|a| a.prefs_mut().is_some());
        self.icons.retain(|k| k.starts_with("bin:") || cards && k.starts_with(crate::app::CARD) || self.icons.pic_used(k, &isle) || store && k.starts_with(crate::app::PIC) || live.iter().any(|l| l == k));
    }
    /// 托盘图标增减时只同步固定项的后台托盘态，避免闪烁/提示更新引起整栏重排
    pub fn sync_tray_dock(&mut self) {
        let tray_live = tray::live_entries();
        self.each(|a| {
            let mut hit = false;
            for i in flat_mut(&mut a.dock.items).filter(|i| i.k == K::App && i.pinned && i.wins.is_empty() && !i.folder()) {
                let matched = (!a.wins.iter().any(|w| i.matches_window(w)))
                    .then(|| tray_live.iter().find(|(e, am)| i.matches_tray(e, am)))
                    .flatten();
                let on = matched.is_some();
                let exe = matched.map(|(e, _)| e.as_str()).unwrap_or("");
                if i.tray != on || i.exe != exe {
                    i.tray = on;
                    i.exe = exe.into();
                    i.aumid = matched.map(|(_, am)| am.clone()).unwrap_or_default();
                    if on { a.dock.bounce.remove(&i.key); }
                    hit = true;
                }
            }
            if hit {
                a.dock.dirty = true;
                if a.cfg.has("tasks") { a.draw_bar(); }
            }
        });
    }
    fn sync_one(&mut self, tray_live: &[(String, String)]) {
        let mut old = unfold(std::mem::take(&mut self.dock.items));
        let mut order = keep_order(&self.dock.order, &old.iter().filter(|i| i.k == K::App).map(|i| i.key.as_str()).collect::<Vec<_>>());
        old.append(&mut self.dock.others);
        let mk = |k, name: &str, key: &str| Item { k, key: key.into(), name: name.into(), target: String::new(), args: String::new(), cwd: String::new(), icon: String::new(), pinned: true, wins: vec![], exe: String::new(), aumid: String::new(), pin_id: String::new(), tray: false, group: String::new(), kids: vec![] };
        let mut v = vec![];
        if self.cfg.apps_button { v.push(mk(K::Apps, t!("dock.apps"), "#apps")); }
        for p in &self.cfg.pins {
            if p.target.starts_with(DIVIDER) {
                v.push(Item { target: p.target.clone(), ..mk(K::Sep, "", &p.target) });
                continue;
            }
            let (key, pin_id) = old.iter().find(|i| i.pinned && i.k == K::App && i.target == p.target && i.args == p.args)
                .map(|i| (i.key.clone(), i.pin_id.clone())).unwrap_or_else(|| tasks::pin_identity(&p.target, &p.args));
            v.push(Item { pin_id, target: p.target.clone(), args: p.args.clone(), cwd: p.cwd.clone(), icon: p.icon.clone(), group: p.group.clone(), ..mk(K::App, &p.name, &key) });
        }
        let (mut running, mut others) = (vec![], vec![]);
        // 别的虚拟桌面上的放到最后看：这边一个窗口都没有的应用才归到 others
        let (away, here): (Vec<_>, Vec<_>) = self.wins.iter().filter(|w| w.away || self.lists(w)).partition(|w| w.away);
        for w in here.into_iter().chain(away) {
            let pin = v.iter().position(|i| i.k == K::App && i.key == w.key)
                .or_else(|| v.iter().position(|i| i.k == K::App && i.matches_window(w)));
            let hit = pin.map(|i| &mut v[i]).or_else(|| running.iter_mut().chain(&mut others).find(|i: &&mut Item| i.key == w.key));
            match hit {
                Some(_) if w.away => {}
                Some(i) => { i.wins.push(w.hwnd); if i.exe.is_empty() { i.exe = w.exe.clone(); i.aumid = w.aumid.clone(); } }
                None => {
                    let target = w.home();
                    let target = tasks::steady(&target).into_owned();
                    let name = old.iter().find(|i| !i.pinned && i.key == w.key).map(|i| i.name.clone())
                        .or_else(|| if w.key.contains('|') { Some(w.title.clone()) } else { tasks::display_name(&target) })
                        .filter(|s| !s.is_empty()).unwrap_or_else(|| w.title.clone());
                    (if w.away { &mut others } else { &mut running }).push(Item { k: K::App, key: w.key.clone(), name, target, args: w.open.1.clone(), cwd: String::new(), icon: String::new(), pinned: false, wins: vec![w.hwnd], exe: w.exe.clone(), aumid: w.aumid.clone(), pin_id: String::new(), tray: false, group: String::new(), kids: vec![] });
                }
            }
        }
        // 固定项没有可见窗口、但缩在系统托盘里运行：保持运行态并回填 exe，以便唤醒与亮起未读红点
        for i in v.iter_mut().filter(|i| i.k == K::App && i.pinned && i.wins.is_empty() && !i.folder()) {
            if !self.wins.iter().any(|w| i.matches_window(w)) {
                if let Some((exe, aumid)) = tray_live.iter().find(|(e, a)| i.matches_tray(e, a)) {
                    i.tray = true;
                    i.exe = exe.clone();
                    if i.aumid.is_empty() { i.aumid = aumid.clone(); }
                }
            }
        }
        // 新出现的应用排在后面，已有的保持顺序
        running.sort_by_key(|r| order.iter().position(|k| *k == r.key).unwrap_or(usize::MAX));
        let all = || v.iter().chain(&running).chain(&others).filter(|i| i.k == K::App).map(|i| &i.key);
        order.retain(|k| all().any(|a| a == k));
        for k in all() { if !order.contains(k) { order.push(k.clone()); } }
        self.dock.order = order;
        for r in v.iter().chain(running.iter()) { if (!r.wins.is_empty() || r.tray) && old.iter().any(|o| o.key == r.key && o.wins.is_empty() && !o.tray) { self.dock.bounce.remove(&r.key); } }
        // 任务栏按窗口列出时，每个窗口都要有归属
        if !self.cfg.show_running && !(self.cfg.listing() && self.cfg.has("tasks")) { others.append(&mut running); }
        if !running.is_empty() { if !v.is_empty() { v.push(mk(K::Sep, "", "#sep1")); } v.extend(running); }
        // 设置窗口打开或最小化时占一个位置，点它还原
        if !self.away() && (self.prefs_mut().is_some() || self.prefs_motion.is_some()) { v.push(mk(K::Prefs, t!("dock.settings"), "#prefs")); }
        let playing = media::playing();
        let plugs: Vec<Item> = self.plugins.dock_order(&self.cfg.plugins).into_iter().map(|i| &self.plugins.list[i]).filter(|p| p.dock_visible(playing)).map(|p| Item { target: p.id.clone(), ..mk(K::Plug, &p.name, &format!("#plug:{}", p.id)) }).collect();
        if !plugs.is_empty() { if !v.is_empty() { v.push(mk(K::Sep, "", "#sep3")); } v.extend(plugs); }
        if self.dock_fill() {
            let mut w: Vec<Item> = self.fill_plugs().into_iter().map(|i| &self.plugins.list[i]).map(|p| Item { target: p.id.clone(), ..mk(K::Plug, &p.name, &format!("{FILL}{}", p.id)) }).collect();
            if self.cfg.tray_host && self.cfg.in_zones("tray") { w.push(mk(K::Tray, t!("mod.tray"), "#tray")); }
            if !w.is_empty() { if !v.is_empty() { v.push(mk(K::Sep, "", "#sep4")); } v.extend(w); }
        }
        if self.cfg.bin_visible() { self.dock.bin_full = tasks::bin_cached(); }
        if self.cfg.show_bin && !v.iter().any(|i| i.target == crate::drop::BIN) {
            if !v.is_empty() { v.push(mk(K::Sep, "", "#sep2")); }
            v.push(mk(K::Bin, t!("dock.bin"), "#bin"));
        }
        // 单独设过图标的；其次是图标文件夹和图标插件里的
        for i in v.iter_mut().chain(&mut others).filter(|i| i.k == K::App && i.icon.is_empty()) {
            if let Some(f) = self.art(&[&i.key, &i.target], || i.names()).map(String::from) { i.icon = f; }
        }
        // Explorer 的系统名称随语言包切换，保留用户自己改过的名称。
        for i in v.iter_mut().chain(&mut others) {
            if i.k == K::App && i.key.to_ascii_lowercase().ends_with("\\explorer.exe")
                && matches!(i.name.as_str(), "文件资源管理器" | "File Explorer" | "访达") {
                i.name = t!("app.explorer").into();
            }
        }
        // 先匹配程序和图标，再覆盖显示名，避免别名影响图标包。
        for p in self.cfg.pins.iter().filter(|p| !p.alias.is_empty()) {
            if let Some(i) = v.iter_mut().find(|i| i.k == K::App && i.pinned && i.matches_pin(p)) { i.name.clone_from(&p.alias); }
        }
        if self.cfg.apps_end && v.first().is_some_and(|i| i.k == K::Apps) { let a = v.remove(0); if v.first().is_some_and(|i| i.k == K::Sep && !i.divider()) { v.remove(0); } v.push(a); }
        // 只有任务栏时没有地方展开，照旧一个个列出
        if self.cfg.dock_on() { v = fold(v); }
        (self.dock.items, self.dock.others) = (v, others);
        self.layout_dock();
    }

    /// 只在封面需要增减位置时重排，换曲或更新进度只需重绘。
    pub(crate) fn dock_media_changed(&mut self) {
        let playing = media::playing();
        let mut redraw = false;
        let mut resize = false;
        for p in self.plugins.at(plugin::Place::Dock).filter(|p| p.cover) {
            redraw = true;
            if p.cover_hide && self.dock.items.iter().any(|i| i.key.starts_with("#plug:") && i.target == p.id) != p.dock_visible(playing) {
                resize = true;
                break;
            }
        }
        if resize { self.sync_dock(); } else if redraw { self.dirty_docks(); }
    }

    /// 这块屏没有顶栏，顶栏里的托盘和插件改放在 Dock 上。只在主位上放一份
    pub fn dock_fill(&self) -> bool { self.cfg.dock_tray && !self.away() && self.cfg.dock_on() && !self.cfg.bar_on() }
    /// 有顶栏的话会显示在上面的插件
    pub fn fill_plugs(&self) -> Vec<usize> {
        let c = &self.cfg;
        self.plugins.lineup(&c.plugins, plugin::Place::Bar).into_iter().filter(|i| {
            let p = &self.plugins.list[*i];
            p.fill_dock() && (c.in_zones("plugins") || c.alone(&p.id) || p.replaces.iter().any(|m| c.in_zones(m)))
        }).collect()
    }

    pub fn layout_dock(&mut self) {
        // 任务按钮的位置要跟着变，下一帧和 Dock 一起画
        if self.cfg.has("tasks") { self.bar.dirty = true; }
        let mut c = self.cfg.o;
        self.dock.pos = c.dock_pos;
        if !c.dock_on() { self.dock.rects.clear(); self.dock.mouse = None; self.dock.dirty = true; return; }
        // 沿着哪条边、从哪里开始、有多长
        let (a0, sw) = self.dock_span();
        let extra = |c: &Opts| if c.magnify { (c.mag_scale - 1.0) * c.icon * 4.0 } else { 0.0 };
        let width = |c: &Opts, d: &Dock| (d.base(c) + extra(c) + 2.0 * PAD + (c.icon + 16.0).max(40.0)).max(260.0);
        // 太多图标时自动缩小，避免超出屏幕
        while width(&c, &self.dock) > sw && c.icon > 24.0 { c.icon -= 2.0; }
        self.dock.icon = c.icon;
        self.dock.gap = Dock::size(K::App, &c) - c.icon;
        let c = &c;
        let rest = Dock::rest(self.dock.base(c), c, sw);
        let w = width(c, &self.dock).max(rest + (c.icon + 16.0).max(24.0));
        // 名称气泡在底边时占高度，在两侧时占宽度
        let tip = if matches!(c.dock_pos, 0 | 3) { 44.0 } else if c.labels { 250.0 } else { 20.0 };
        let h = c.icon * if c.magnify { c.mag_scale } else { 1.0 } + PAD + FOOT + c.dock_h + c.margin + tip;
        let s = self.scale;
        let (pw, ph, len) = ((w.min(sw) * s).round() as i32, (h * s).round() as i32, (sw * s).round() as i32);
        // 底板在窗口内居中；靠边对齐时窗口可以略微伸出屏幕
        let side = (((pw as f32 / s - rest) / 2.0 - c.margin.max(4.0)) * s) as i32;
        let a = (a0 * s).round() as i32 + match c.align { 0 => -side, 2 => len - pw + side, _ => (len - pw) / 2 };
        let q = self.screen;
        let low = q.bottom - (c.bar_bot() * s).round() as i32;
        let at = |t: i32| match c.dock_pos { 0 => (q.left + a, low - t, pw, t), 3 => (q.left + a, q.top + (c.bar_top() * s).round() as i32, pw, t), 1 => (q.left, q.top + a, t, pw), _ => (q.right - t, q.top + a, t, pw) };
        let (x, y, w, h) = at(ph);
        self.dock.surf.place(x, y, w, h);
        self.dock.dirty = true;
    }

    /// Dock 完全露出时占的屏幕区域（物理像素）
    pub fn dock_area(&self) -> RECT {
        let (s, q, d) = (self.scale, self.screen, &self.dock);
        let t = (d.reserve(&self.cfg) * s) as i32;
        let (a, n) = ((d.plate.x * s) as i32, (d.plate.w * s) as i32);
        match self.cfg.dock_pos {
            3 => RECT { left: d.surf.x + a, right: d.surf.x + a + n, top: d.surf.y, bottom: d.surf.y + t },
            0 => { let b = q.bottom - (self.cfg.bar_bot() * s).round() as i32; RECT { left: d.surf.x + a, right: d.surf.x + a + n, top: b - t, bottom: b } }
            p => { let (l, r) = if p == 1 { (q.left, q.left + t) } else { (q.right - t, q.right) }; RECT { left: l, right: r, top: d.surf.y + a, bottom: d.surf.y + a + n } }
        }
    }
    /// 屏幕边缘感应条，只在 Dock 收起或正在收起时留着：露出来以后还留着，会和 Dock 抢鼠标，来回弹出、收起。
    /// 和底板一样长：更长的话，停在底板两端外面会叫出 Dock，却又不算在 Dock 上
    fn sync_dock_sensor(&mut self) {
        let c = &self.cfg.o;
        if self.full || !c.dock_on() || !c.autohide || self.dock.duck || self.dock.hide_to(c) < 1.0 || self.dock.plate.w <= 0.0 {
            if self.dock.sensor.shown.get() { self.dock.sensor.show(false); }
            return;
        }
        let q = sensor_at(self.dock_area(), c.dock_pos, sensor_thick(self.scale));
        if self.dock.sensor.show_sensor(&self.g, q) { self.sensor_shown(&self.dock.sensor); }
    }
    /// Dock 所在边的可用范围：(起点, 长度)
    fn dock_span(&self) -> (f32, f32) {
        let (w, h) = ((self.screen.right - self.screen.left) as f32 / self.scale, (self.screen.bottom - self.screen.top) as f32 / self.scale);
        if matches!(self.cfg.dock_pos, 0 | 3) { (0.0, w) } else { (self.cfg.bar_top(), h - self.cfg.bar_total()) }
    }

    pub fn draw_dock(&mut self) {
        if crate::display_power::off() { return; }
        self.dock.dirty = false;
        let only_sway = std::mem::take(&mut self.dock.only_sway);
        // 不显示时没有东西可滑，留着会一直以为还在动
        if self.full || !self.cfg.dock_on() { self.dock.carry = None; }
        if self.full || !self.cfg.dock_on() { self.dock.sweep.set(vec![], (0, 0), 1.0); }
        let spotted = !self.dock.spots.is_empty();
        self.dock.spots.clear();
        if self.full { return self.sync_dock_sensor(); }
        if !self.cfg.dock_on() {
            for s in [&self.dock.surf, &self.dock.sensor] { if s.shown.get() { s.show(false); } }
            return;
        }
        let appearing = !self.dock.surf.shown.get();
        let mut c = self.cfg.o;
        c.icon = self.dock.icon;
        let s = self.scale;
        let (w, h) = self.dock.dim();
        let pos = c.dock_pos;
        let out = move |r: R| Dock::out(pos, h, r);
        let (a0, span) = self.dock_span();
        let from = (if matches!(pos, 0 | 3) { self.screen.left - self.dock.surf.x } else { self.screen.top - self.dock.surf.y }) as f32 / s + a0;
        let (py, slide) = Dock::slide_at(&c, h, s, self.dock.hide);
        let ph = Dock::plate_h(&c);
        let foot = FOOT + c.dock_h / 2.0;
        if let Some(m) = self.dock.mouse { self.dock.last_x = m.0; }
        let sizes: Vec<f32> = self.dock.items.iter().map(|i| Dock::size(i.k, &c)).collect();
        let base: f32 = sizes.iter().sum();
        let half = Dock::rest(base, &c, span) / 2.0;
        // 底板拉长后图标也跟着靠边，而不是总在中间
        let left = match c.align { 0 => w / 2.0 - half + PAD, 2 => w / 2.0 + half - PAD - base, _ => (w - base) / 2.0 };
        let range = c.icon * 2.8;
        let mx = (self.dock.last_x - left).clamp(0.0, base);
        let (ks, off) = magnify(&sizes, mx, self.dock.amp, c.mag_scale, range);
        let total: f32 = sizes.iter().zip(&ks).map(|(s, k)| s * k).sum();
        // 底板只随 amp 平滑展开/收回，并对齐到物理像素，避免扫过图标/分隔线时左右抖动
        let extra = if c.magnify { magnify_extra(&sizes, c.mag_scale, range) * self.dock.amp } else { 0.0 };
        let (pl_raw, pr_raw) = plate_span(w, left, base, half, extra, c.align, from, span);
        let snap = |v: f32| (v * s).round() / s;
        let (pl, pr) = ((pl_raw * s).floor() / s, (pr_raw * s).ceil() / s);
        let plate_h = snap(py + ph) - py;
        // 图标落在稳定底板内边距内，且不超出屏幕左右边缘
        let mut x = (left + off).min(pr - PAD - total).max(pl + PAD);
        let mut rects = vec![];
        for (i, k) in ks.iter().enumerate() {
            let cw = sizes[i] * k;
            if self.dock.items[i].k == K::Sep { rects.push(R::new(x, py, cw, plate_h)); } else {
                let sz = c.icon * k;
                let y = Dock::icon_y(pos, py, plate_h, foot, sz, h + slide);
                rects.push(R::new(x + (cw - sz) / 2.0, y, sz, sz));
            }
            x += cw;
        }
        // 拖动时旁边的滑过去让位，底板变宽变窄也跟着滑。按没放大时的位置算还差多少，鼠标经过时的放大不掺进来
        let carry = self.dock.carry.take();
        let (mut off, mut dl, mut dr) = (vec![0.0; sizes.len()], 0.0, 0.0);
        // 开了、关了应用：新图标长出来，关掉的淡出，旁边的滑过去让位
        let calm = !self.fx_ok();
        let mut born = vec![1.0f32; sizes.len()];
        {
            let d = &mut self.dock;
            d.go.still.set(calm);
            let keys: Vec<String> = d.items.iter().map(|i| i.key.clone()).collect();
            if keys != d.keys {
                // 只换了先后（拖动排序）时由 carry 管；头一次画直接就位
                let same = keys.len() == d.keys.len() && keys.iter().all(|k| d.keys.contains(k));
                d.flow = !d.keys.is_empty() && !same && carry.is_none() && !calm && d.surf.shown.get();
                if d.flow {
                    for (k, b, r) in std::mem::take(&mut d.faces) {
                        if keys.contains(&k) { continue; }
                        d.go.put(&format!("gone{k}"), 1.0);
                        d.gone.retain(|g| g.0 != k);
                        d.gone.push((k, b, r));
                    }
                }
                // 没了的忘掉：再打开时算新来的，重新长出来
                for k in d.keys.iter().filter(|k| !keys.contains(k)) { d.go.lose(&format!("x{k}")); d.go.lose(&format!("in{k}")); d.go.lose(&format!("press{k}")); }
                d.gone.retain(|g| !keys.contains(&g.0));
                d.keys = keys;
            }
            let ends = ((left - PAD).min(w / 2.0 - half) - from, (left + base + PAD).max(w / 2.0 + half) - from);
            let mut a = left - from;
            for (i, it) in d.items.iter().enumerate() {
                let (key, grow) = (format!("x{}", it.key), format!("in{}", it.key));
                if d.flow { off[i] = d.go.at(&key, a) - a; born[i] = d.go.come(&grow); } else { d.go.put(&key, a); d.go.put(&grow, 1.0); }
                a += sizes[i];
            }
            if d.flow { (dl, dr) = (d.go.at("#l", ends.0) - ends.0, d.go.at("#r", ends.1) - ends.1); } else { d.go.put("#l", ends.0); d.go.put("#r", ends.1); }
            let go = &d.go;
            d.gone.retain(|g| go.at(&format!("gone{}", g.0), 0.0) > 0.01);
            if d.flow && !d.go.sliding() { d.flow = false; d.go.forget("gone"); d.gone.clear(); }
        }
        if let Some(k) = &carry {
            off.fill(0.0);
            let mut a = left - from;
            for (i, it) in self.dock.items.iter().enumerate() { if it.key != k.key { off[i] = k.off(&it.key, a); } a += sizes[i]; }
            (dl, dr) = (k.off("#l", (left - PAD).min(w / 2.0 - half) - from), k.off("#r", (left + base + PAD).max(w / 2.0 + half) - from));
        }
        // 拿着的：(第几个, 画在哪, 拿起来的程度)，略微放大
        let held = carry.as_ref().and_then(|k| {
            let i = self.dock.items.iter().position(|i| i.key == k.key)?;
            let (q, up) = (rects[i], k.lift());
            let (x, y) = k.want(q);
            let (x, y) = k.xy((x - from, y.max(0.0)), (q.x - from, q.y));
            Some((i, R::new(x + from, y, q.w, q.h).inset(-0.04 * q.w * up), up))
        });
        self.dock.carry = carry.filter(|k| !k.drawn());
        let plate = R::new(pl + dl, py, pr + dr - pl - dl, plate_h);
        self.dock.rects = rects.clone();
        self.dock.plate = plate;
        self.dock.edge_hit = Dock::partial(&c);
        self.dock.slide = slide;
        // 真正画出来的底板：半截的只到图标腰部
        let face = if c.finish == STAND {
            let cut = snap(plate_h * 0.46);
            R::new(plate.x, if pos == 3 { plate.y } else { plate.y + cut }, plate.w, plate_h - cut)
        } else { plate };
        let rad = (plate_h * c.radius).min(face.h / 2.0);
        let painted = (c.finish != TILES).then_some((out(face), rad));
        self.dock.painted_plate = painted;
        self.dock.surf.glass(painted.filter(|_| self.dock.hide < 0.98 && c.style < CLEAR).map(|p| p.0), rad, c.blur);
        let hover = self.dock.mouse.and_then(|m| self.dock.at(m.0, m.1));
        // 鼠标先落进底板上方阴影区并停住时，放大动画会把图标顶到光标下面；此时补挂悬停计时
        if !self.full && !self.dock.armed
            && self.dock.drag.is_none() && self.dock.hover_mute.is_none()
            && hover.is_some_and(|i| self.dock.items[i].previewable(&c))
            && (!live_cursor() || (self.dock.cursor_at() == hover && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 && GetAsyncKeyState(VK_RBUTTON.0 as i32) >= 0 }))
        {
            let cur_key = hover.map(|i| self.dock.items[i].key.as_str());
            let preview = self.pop.as_ref().and_then(|p| p.kind.hover_key());
            let preview_open = preview.is_some();
            let preview_same = preview_open && preview == cur_key;
            let other_pop = self.pop.is_some() && !preview_open;
            if !other_pop && !preview_same {
                self.dock.armed = true;
                if !c.autohide && !c.bar_autohide { self.untimer(T_LEAVE); }
                self.timer(T_HOVER, if preview_open { 60 } else { 420 });
            }
        }
        let menu_open = self.pop.is_some();
        let tk = tray::TASKS.lock().unwrap().clone();
        let pics = if c.badges { tray::PICS.lock().unwrap().clone() } else { HashMap::new() };
        let icon_px = self.dock_pixels();
        let idle_app = !self.cfg.idle_player.is_empty() && !media::playing();
        let idle_icon = |p: &plugin::Plugin| idle_app && p.cover && p.cover_player && !p.cover_hide;
        let imgs: Vec<_> = self.dock.items.iter().map(|i| match i.k {
            K::App if i.target == crate::drop::BIN && i.icon.is_empty() => {
                let t = if self.dock.bin_full { "bin:1" } else { "bin:0" };
                self.icons.get(t, t, 0, icon_px)
            }
            K::App => self.icons.get(&i.icon_key(), if i.icon.is_empty() { &i.target } else { &i.icon }, i.wins.first().copied().unwrap_or(0), icon_px),
            K::Group => None,
            K::Bin => self.builtin(if self.dock.bin_full { "#bin1" } else { "#bin" }).or_else(|| { let t = if self.dock.bin_full { "bin:1" } else { "bin:0" }; self.icons.get(t, t, 0, icon_px) }),
            K::Plug => self.cfg.image(&i.key).and_then(|f| self.icons.custom_px(f, icon_px)).or_else(|| {
                if !idle_app || !self.plugins.list.iter().any(|p| p.id == i.target && idle_icon(p)) { return None; }
                self.icons.custom_px(&self.cfg.idle_player, icon_px)
            }),
            K::Apps => self.builtin("#apps"),
            K::Prefs => self.builtin("#prefs"),
            _ => None,
        }).collect();
        let minis: HashMap<usize, Vec<_>> = self.dock.items.iter().enumerate().filter(|i| i.1.k == K::Group).map(|(i, it)| (i, self.minis(it, icon_px))).collect();
        if self.plugins.at(plugin::Place::Dock).any(|p| p.cover) || self.dock_fill() && self.plugins.at(plugin::Place::Bar).any(|p| p.cover) {
            let d = &mut self.dock;
            if media::get(|n| if d.cover.as_ref().map(|c| c.0) != Some(n.rev) { d.cover = Some((n.rev, n.cover.as_ref().and_then(|(k, px)| self.g.bitmap(*k, px)))); }).is_none() { d.cover = None; }
        } else { self.dock.cover = None; }
        let hidden = self.dock.hidden();
        let waking = c.autohide && self.dock.mouse.is_some() && !self.dock.risen() && !self.dock.duck;
        let plugins = &self.plugins.list;
        let (ox, oy) = (self.dock.surf.x - self.screen.left, self.dock.surf.y - self.screen.top);
        #[cfg(feature = "shot")]
        let sway_at = self.dock.sway_at;
        let age = |t: &Instant| {
            #[cfg(feature = "shot")]
            if let Some(t) = sway_at { return t; }
            t.elapsed().as_secs_f32()
        };
        let sways: Vec<_> = self.dock.items.iter().map(|it| swayed(self.dock.pokes.iter().filter(|p| p.0 == it.key).map(|p| (p.1, age(&p.2))), c.icon)).collect();
        let swing = sways.iter().enumerate().filter(|(_, v)| **v != (0.0, 0.0))
            .map(|(i, v)| out(swing_box(R { x: rects[i].x + off[i] + v.0, y: rects[i].y + v.1, ..rects[i] }))).reduce(both);
        let Dock { surf, items, bounce, drag, cover, go, gone, faces, tip: last_tip, flow, over_win, swung,
            #[cfg(feature = "shot")]
            patched,
            .. } = &mut self.dock;
        let (wins, flash, fg_win) = (&self.wins, &self.flash, self.fg);
        // 正在滑动、拖动时反正每帧都重画，直接画在 Dock 上
        let still = slide == 0.0 && held.is_none() && !*flow && drag.as_ref().is_none_or(|d| !d.on);
        let apart = self.busy && still;
        // 应用给的角标图是另外叠上去的，要按整张画面取底色，有的话还是整个画
        let part = if only_sway && still && !spotted && !hidden && !waking && surf.shown.get()
            && !items.iter().any(|it| it.wins.iter().any(|h| pics.contains_key(h))) {
            swung.filter(|v| v.1 == (surf.w, surf.h)).map(|v| swing.map_or(v.0, |s| both(v.0, s)))
        } else { None };
        // 没有晃开的，下次就从图标们原来的位置算起：一块空的
        *swung = Some((swing.or(part).unwrap_or(out(R::new(plate.x, plate.y, 1.0, 1.0))), (surf.w, surf.h)));
        #[cfg(feature = "shot")]
        { *patched = part; }
        let (mut runs, mut spots) = (vec![], vec![]);
        faces.clear();
        for (i, it) in items.iter().enumerate() {
            if let (Some(b), false) = (&imgs[i], it.k == K::Sep) { faces.push((it.key.clone(), b.clone(), R { x: rects[i].x + off[i] - from, y: rects[i].y - slide, ..rects[i] })); }
        }
        surf.draw_then(&self.g, 255, part, |g| {
            let mut tags = vec![];
            // 仅在底板还没滑到感应条时接住鼠标。展开后留出透明空隙，让下方应用继续接收点击。
            if waking {
                let eh = (sensor_thick(s) as f32 / s).min(h);
                if py > h - eh { g.fill(out(R::new(plate.x, h - eh, plate.w, eh)), 0.0, rgba(0, 0.005)); }
            }
            if hidden {
                // 收起后连弹跳图标和上次的名称也要清干净，感应条仍然有效。
                *last_tip = None;
                go.lose("#tip");
                return tags;
            }
            // 只留了壁纸底部的像素，两侧的 Dock 不做壁纸折射
            if pos == 0 && !*over_win { g.origin.set(Some((ox, oy, s))); }
            // 透明命中层：覆盖放大后的图标顶部，并向左右各扩展约半个图标宽，防止移到边缘/间隙时穿透隐藏
            let hit_top = rects.iter().zip(items.iter()).filter(|(_, it)| it.k != K::Sep).map(|(r, _)| r.y).fold(py, f32::min);
            let pad_x = c.icon * 0.5;
            let hit_l = ((plate.x - pad_x).max(0.0) * s).floor() / s;
            let hit_r = ((plate.x + plate.w + pad_x).min(w) * s).ceil() / s;
            let hit_y0 = (hit_top * s).floor() / s;
            let hit_bottom = if Dock::partial(&c) { h } else if pos == 3 { rects.iter().map(|r| r.y + r.h).fold(py + plate_h, f32::max) } else { py + plate_h };
            let hit_y1 = (hit_bottom * s).ceil() / s;
            g.fill(out(R::new(hit_l, hit_y0, hit_r - hit_l, hit_y1 - hit_y0)), 0.0, rgba(0, 0.005));
            // 全透明底板保留最小命中 Alpha（约 1/255），防止鼠标停在图标间隙时穿透触发隐藏
            let plate_alpha = if c.style == CLEAR { c.alpha.max(0.005) } else { c.alpha };
            if let Some((r, radius)) = painted { g.plate(r, radius, (c.style, plate_alpha)); }
            if c.finish == FLAT && matches!(pos, 1 | 2) && rad <= 0.0 { g.fill(out(R::new(face.x, face.y, face.w, 2.0)), 0.0, g.accent); }
            g.origin.set(None);
            // 刚关掉的：原地缩小、淡出
            for (k, b, r) in gone.iter() {
                let k = go.at(&format!("gone{k}"), 0.0);
                let r = R { x: r.x + from, y: r.y + slide, ..*r };
                g.image(b, out(r.inset(r.w * 0.25 * (1.0 - k))), k);
            }
            // 拿着的最后画，压在别的上面
            let top = held.map(|h| h.0);
            for i in (0..items.len()).filter(|i| Some(*i) != top).chain(top) {
                let it = &items[i];
                let mut r = rects[i];
                r.x += off[i];
                if it.k == K::Sep {
                    // 一块块分开的，空隙本身就是分隔
                    let d = if c.finish == STAND { 6.0 } else { 9.0 };
                    if c.finish != TILES || it.divider() {
                        let width = if it.divider() { 2.0 } else { 1.0 };
                        g.fill(out(R::new(r.x + (r.w - width) / 2.0, face.y + d, width, face.h - 2.0 * d)), width / 2.0, g.line());
                    }
                    continue;
                }
                if c.finish == TILES {
                    let x = held.filter(|h| h.0 == i).map_or(r.x, |h| h.1.x);
                    let q = R::new(x - 5.0, py, r.w + 10.0, plate_h);
                    // 每块单独一片模糊太费，液态玻璃也改成磨砂底色，浓一些才托得住图标
                    let look = match c.style { CLEAR => (CLEAR, plate_alpha), SOLID => (SOLID, c.alpha), _ => (FROST, c.alpha.max(0.6)) };
                    g.plate(out(q), q.w.min(q.h) * c.radius, look);
                }
                if let Some(b) = bounce.get(&it.key) {
                    r.y -= b.height(Instant::now()) * c.icon * c.motion().bounce;
                }
                let down = drag.as_ref().is_some_and(|d| !d.on && d.key == it.key);
                let press = go.lit(&format!("press{}", it.key), down);
                if press > 0.0 { r = r.inset(r.w * c.motion().press * press); }
                let by = if top == Some(i) { (0.0, 0.0) } else { sways[i] };
                (r.x, r.y) = (r.x + by.0, r.y + by.1);
                let mut op = if c.dim && it.k == K::App && it.wins.is_empty() && !it.tray && !it.folder() { 0.5 } else { 1.0 };
                // 新图标长出来
                if born[i] < 1.0 { r = r.inset(r.w * 0.25 * (1.0 - born[i])); op *= born[i]; }
                if c.hover_box && !c.magnify {
                    let k = go.lit(&format!("h{}", it.key), hover == Some(i));
                    if k > 0.0 { let h = g.hover(); g.fill(out(r.inset(-3.0)), c.icon * 0.26, C { a: h.a * k, ..h }); }
                }
                if let Some((_, q, up)) = held.filter(|h| h.0 == i) { r = q; op *= 1.0 - 0.25 * up; }
                // 松手就和它合成一组
                if drag.as_ref().is_some_and(|d| d.merge.as_ref() == Some(&it.key)) {
                    let q = out(r.inset(-5.0));
                    g.fill(q, c.icon * 0.28, g.hover());
                    g.stroke(q.inset(0.6), c.icon * 0.28, g.accent, 1.6);
                }
                // 指示点留在原地
                let cx = r.x - by.0 + r.w / 2.0;
                let r = out(r);
                if let (K::Apps | K::Prefs, Some(b)) = (it.k, &imgs[i]) { g.image(b, r, op); }
                else if it.k == K::Apps { apps_icon(g, r); }
                else if it.k == K::Prefs { prefs_icon(g, r); }
                else if it.k == K::Tray { tray_icon(g, r); }
                else if let Some(v) = minis.get(&i) { tile(g, r, v, op); }
                else if it.k == K::Plug { if let Some(p) = plugins.iter().find(|p| p.id == it.target) { widget(g, r, p, cover.as_ref().filter(|_| !idle_icon(p)).and_then(|c| c.1.as_ref()), imgs[i].as_ref()); } }
                else if let Some(b) = &imgs[i] { g.image(b, r, op); }
                else {
                    // 图标还在加载或缺失：首字占位
                    g.fill(r.inset(r.w * 0.08), r.w * 0.22, rgba(0x8E8E93, 0.9));
                    let ch: String = it.name.chars().take(1).collect();
                    g.text(&ch, r, r.h * 0.45, true, Al::C, rgba(0xFFFFFF, 1.0));
                }
                // 运行指示点；前台应用更醒目（仅在有窗口时显示，缩进托盘只通过亮度区分）
                if !it.wins.is_empty() || it.k == K::Prefs {
                    let on = it.wins.contains(&fg_win);
                    let y = if pos == 3 { rects[i].y - (FOOT - 4.6) } else { py + ph - c.dock_h / 2.0 - 4.6 };
                    let q = out(R::new(cx, y, 0.0, 0.0));
                    crate::bar::mark(g, &c, c.dot(), (q.x, q.y), c.icon * 0.72, on, matches!(pos, 1 | 2), false, it.wins.len());
                }
                // 进度条
                let p = it.wins.iter().filter_map(|h| tk.get(h)).find(|t| t.has_progress());
                if let Some(p) = p {
                    let b = R::new(r.x + r.w * 0.12, r.y + r.h * 0.80, r.w * 0.76, 5.0);
                    g.fill(b, 2.5, rgba(0, 0.55));
                    let (at, f) = p.span(0.03);
                    let col = match p.state { 4 => rgba(0xFF453A, 1.0), 8 => rgba(0xFFD60A, 1.0), _ => rgba(0x32D74B, 1.0) };
                    if p.state == 1 && apart { runs.push(R::new(b.x + 1.0, b.y + 1.0, b.w - 2.0, 3.0)); }
                    else { g.fill(R::new(b.x + 1.0 + (b.w - 2.0) * at, b.y + 1.0, (b.w - 2.0) * f, 3.0), 1.5, col); }
                }
                // 应用给的角标图：和系统任务栏一样叠在右下角，有进度条时放在它上面
                let own = it.wins.iter().find_map(|h| tk.get(h).filter(|t| t.pic != 0).and_then(|_| pics.get(h)).map(|q| (*h, q)));
                if let Some((hw, q)) = own {
                    let n = r.h * 0.44;
                    let b = R::new(r.x + r.w - n * 0.9, r.y + r.h * if p.is_some() { 0.78 } else { 1.04 } - n, n, n);
                    if still { tags.push((hw, q.clone(), b)); } else if let Some(k) = g.bitmap(q.size, &q.px) { g.image(&k, b, op); }
                }
                // 角标：标题未读数 > 应用设置的叠加图标（没有图可画时；浏览器的是账号头像，不算）/ 请求注意
                let n = it.wins.iter().filter_map(|h| wins.iter().find(|w| w.hwnd == *h)).find_map(|w| unread(&w.title));
                let badge = |h: &isize| tk.get(h).is_some_and(|t| t.overlay) && {
                    let (exe, aumid) = wins.iter().find(|w| w.hwnd == *h).map_or((&it.exe, &it.aumid), |w| (&w.exe, &w.aumid));
                    overlay_is_badge(exe, aumid)
                };
                let dot = it.wins.iter().any(|h| flash.contains(h) || own.is_none() && badge(h)) || crate::notify::waiting(&it.exe) || it.kids.iter().any(|k| crate::notify::waiting(&k.exe));
                if n.is_some() || dot {
                    let bh = (r.h * 0.34).clamp(13.0, 22.0);
                    let t = n.unwrap_or_default();
                    let bw = if t.is_empty() { bh * 0.62 } else { (g.width(&t, bh * 0.66, true) + bh * 0.55).max(bh) };
                    let bh = if t.is_empty() { bw } else { bh };
                    let b = R::new(r.x + r.w - bw * 0.8, r.y - bh * 0.1, bw, bh);
                    g.fill(b, bh / 2.0, rgba(0xFF3B30, 1.0));
                    g.text(&t, b, bh * 0.66, true, Al::C, rgba(0xFFFFFF, 1.0));
                }
            }
            // 名称气泡
            let tip = match drag.as_ref().filter(|d| d.on) {
                Some(d) if d.pos.1 < py - 24.0 => items.iter().position(|i| i.key == d.key && i.pinned && !d.kept && matches!(i.k, K::App | K::Group)).map(|i| (i, t!("dock.remove").to_string())),
                Some(_) => None,
                None => hover.filter(|_| !menu_open && c.labels).map(|i| (i, items[i].name.clone())),
            };
            let shown = go.lit("#tip", tip.is_some());
            if let Some((i, t)) = tip {
                let tw = g.width(&t, 13.0, false).min(if matches!(pos, 0 | 3) { 300.0 } else { 200.0 });
                let cx = (rects[i].x + rects[i].w / 2.0).clamp(tw / 2.0 + 16.0, (w - tw / 2.0 - 16.0).max(tw / 2.0 + 16.0));
                let q = out(rects[i]);
                let b = match pos {
                    0 => R::new(cx - tw / 2.0 - 11.0, (rects[i].y - 36.0).max(2.0), tw + 22.0, 26.0),
                    3 => R::new(cx - tw / 2.0 - 11.0, q.y + q.h + 10.0, tw + 22.0, 26.0),
                    1 => R::new(q.x + q.w + 14.0, q.y + q.h / 2.0 - 13.0, tw + 22.0, 26.0),
                    _ => R::new((q.x - 36.0 - tw).max(2.0), q.y + q.h / 2.0 - 13.0, tw + 22.0, 26.0),
                };
                *last_tip = Some((t, b));
            }
            // 气泡淡入淡出：鼠标走了，最后那个名称留在原地慢慢消失
            if shown <= 0.0 { *last_tip = None; }
            if let Some((t, b)) = last_tip.as_ref() {
                let (q, k) = (g.soft(8.0).min(13.0), shown);
                let see = |c: C| C { a: c.a * k, ..c };
                g.fill(*b, q, see(if g.dark { rgba(0x323235, 0.96) } else { rgba(0xFAFAFC, 0.96) }));
                g.stroke(b.inset(0.5), q, see(if g.dark { rgba(0xFFFFFF, 0.20) } else { rgba(0, 0.10) }), 0.8);
                g.text(t, R::new(b.x + 11.0, b.y, b.w - 21.0, b.h), 13.0, false, Al::L, see(g.fg()));
            }
            #[cfg(feature = "shot")]
            drawn(0);
            tags
        }, |tags, px, size| spots = tags.into_iter().map(|(hw, q, r)| Spot::new(px, size, hw, ((r.x * s).round() as i32, (r.y * s).round() as i32, (r.w * s).round() as i32), &q)).collect());
        self.dock.spots = spots;
        let from = (self.dock.surf.x, self.dock.surf.y);
        self.dock.sweep.set(runs, from, s);
        self.sync_dock_sensor();
        if appearing && self.dock.surf.shown.get() { self.raise_view_chrome(&self.dock.surf); }
    }
    /// 角标的动画换了一帧：只改它那一小块。马上要整条重画的、没在显示的不用管
    pub fn dock_badges(&mut self) {
        let Dock { surf, spots, dirty, .. } = &mut self.dock;
        if spots.is_empty() || *dirty || !surf.shown.get() { return; }
        let pics = tray::PICS.lock().unwrap().clone();
        for p in spots {
            let Some(q) = pics.get(&p.win).filter(|q| q.rev != p.rev) else { continue };
            let (x, y, n) = p.at;
            surf.patch(RECT { left: x, top: y, right: x + n, bottom: y + n }, |px, size| p.turn(px, size, q));
            #[cfg(feature = "shot")]
            drawn(1);
        }
    }

    // ---------- 交互 ----------

    pub fn dock_move(&mut self, x: i32, y: i32) {
        let p = self.dock.pt(x, y);
        let was = self.dock.mouse.and_then(|m| self.dock.at(m.0, m.1));
        self.dock.mouse = Some(p);
        self.dock.dirty = true;
        if let Some(d) = &mut self.dock.drag {
            d.pos = p;
            if !d.on && ((d.start.0 - p.0).abs() + (d.start.1 - p.1).abs()) > 8.0 {
                // 锁定后仍保留普通单击。越过拖动阈值就取消这次按下，松手也不误开别的应用。
                if self.cfg.dock_lock {
                    self.dock.drag = None;
                    unsafe { let _ = ReleaseCapture(); }
                    return;
                }
                d.on = true;
                let key = d.key.clone();
                self.close_pop();
                self.dock.carry = Some(Carry::new(&key, p));
                // 先按原来的先后画一次，记下各自从哪里出发
                self.draw_dock();
            }
            if self.dock.drag.as_ref().is_some_and(|d| d.on) {
                if let Some(k) = &mut self.dock.carry { k.nudge(p); }
                return self.reorder();
            }
        }
        let now = self.dock.at(p.0, p.1);
        if now!=was && self.plugins.watching("dock.itemHovered"){
            if let Some(i)=now{self.plugins.signal("dock.itemHovered",&format!(r#"{{"id":{}}}"#,tag_of(&self.dock.items[i].key)));}
        }
        let cur_key = now.map(|i| self.dock.items[i].key.as_str());
        let unmuted = self.dock.hover_mute.as_ref().is_some_and(|(key, pt)| {
            let cur_pt = if live_cursor() { cursor_pt() } else { (self.dock.surf.x + x, self.dock.surf.y + y) };
            should_clear_mute(Some((key.as_str(), *pt)), cur_key, cur_pt, true)
        });
        if unmuted { self.dock.hover_mute = None; }
        let eligible = now.is_some_and(|i| self.dock.items[i].previewable(&self.cfg));
        let preview = self.pop.as_ref().and_then(|p| p.kind.hover_key());
        let preview_open = preview.is_some();
        let preview_same = preview_open && preview == cur_key;
        let other_pop = self.pop.is_some() && !preview_open;
        let muted = self.dock.hover_mute.is_some();
        match hover_move_act(was, now, eligible, self.cfg.previews || self.cfg.stack_hover, preview_open, preview_same, other_pop, self.dock.armed, muted, unmuted) {
            HoverAct::Arm => { self.dock.armed = true; self.timer(T_HOVER, 420); }
            HoverAct::Switch if now.is_some_and(|i| self.dock.items[i].folder()) => {
                // 快速扫过一排文件夹时不逐个读取。
                self.close_pop();
                self.dock.armed = true;
                self.timer(T_HOVER, 260);
            }
            HoverAct::Switch => self.hover_preview(),
            HoverAct::Leave => { self.dock.armed = false; self.untimer(T_HOVER); self.timer(T_LEAVE, 220); }
            HoverAct::Cancel => { self.dock.armed = false; self.untimer(T_HOVER); }
            HoverAct::None => {}
        }
    }

    pub fn hover_preview(&mut self) {
        if self.full || self.dock.drag.is_some() || self.bar.hold.is_some() || self.bar.plugin_drag.is_some() || self.tray_drag.is_some() { return; }
        let live = live_cursor();
        if live && unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 || GetAsyncKeyState(VK_RBUTTON.0 as i32) < 0 } { return; }
        if self.pop.as_ref().is_some_and(|p| p.kind.hover_key().is_none()) { return; }
        if live && matches!(self.bar.hover, Some(Hit::Task(_) | Hit::Win(_))) && !self.bar.cursor_over() {
            self.bar.hover = None;
            self.draw_bar();
        }
        let i = match &self.bar.hover {
            Some(h @ (Hit::Task(_) | Hit::Win(_))) => self.bar_item(h),
            _ => if live {
                let at = self.dock.cursor_at();
                if at.is_none() {
                    if !self.dock.cursor_over() {
                        self.dock.hover_mute = None;
                        if self.dock.mouse.is_some() { self.dock.mouse = None; self.dock.dirty = true; }
                    }
                    return;
                }
                at
            } else {
                self.dock.mouse.and_then(|m| self.dock.at(m.0, m.1))
            },
        };
        let Some(i) = i else { return };
        // 任务栏上单独的窗口按钮：看它自己的应用，不是整组
        let it = match &self.bar.hover { Some(Hit::Win(w)) => self.dock.items[i].of(*w), _ => &self.dock.items[i] };
        if let Some((mkey, mpt)) = &self.dock.hover_mute {
            let dist = if live { let pt = cursor_pt(); (pt.0 - mpt.0).abs() + (pt.1 - mpt.1).abs() } else { MUTE_MOVE_PX };
            if it.key == *mkey || dist < MUTE_MOVE_PX { return; }
        }
        if self.pop.as_ref().and_then(|p| p.kind.hover_key()) == Some(it.key.as_str()) { return; }
        let at = self.above(i);
        if self.cfg.stack_hover && !matches!(self.bar.hover, Some(Hit::Task(_) | Hit::Win(_))) && it.k == K::App && it.folder() {
            let folder = crate::fan::Folder::load(it, self.ctl.0 as isize);
            return self.open(Kind::Folder(folder), at);
        }
        if !self.cfg.previews || it.k != K::App || it.wins.is_empty() { if self.pop.is_some() { self.close_pop(); } return; }
        self.open(Kind::Preview(it.key.clone()), at);
    }

    /// Dock 第 i 项上方的弹出位置（屏幕逻辑坐标）
    pub fn above(&self, i: usize) -> At {
        let s = self.scale;
        // 从任务栏上打开，或者没有 Dock
        let on_bar = matches!(self.bar.hover, Some(Hit::Task(_) | Hit::Win(_) | Hit::Start));
        if on_bar || !self.cfg.dock_on() {
            if self.dock.items[i].k == K::Apps { return self.start_at(); }
            let r = self.task_rect(i);
            return At::Mid(if r.w > 0.0 { r.x + r.w / 2.0 } else { (self.screen.right - self.screen.left) as f32 / s / 2.0 });
        }
        self.along(self.dock.center(i), 6.0 + self.dock.icon * if self.cfg.magnify { self.cfg.mag_scale } else { 1.0 } + PAD + FOOT + self.cfg.dock_h / 2.0 + self.cfg.margin)
    }
    /// Dock 上 x 处、离屏幕边缘 off 的弹出位置
    fn along(&self, x: f32, off: f32) -> At {
        let (dx, dy) = ((self.dock.surf.x - self.screen.left) as f32 / self.scale, (self.dock.surf.y - self.screen.top) as f32 / self.scale);
        match self.dock.pos { 3 => At::Under(dx + x, dy + off), 0 => At::Above(dx + x, off + self.cfg.bar_bot()), p => At::Beside(dy + x, off, p == 2) }
    }

    fn reorder(&mut self) {
        let Some(d) = &self.dock.drag else { return };
        let Some(from) = self.dock.items.iter().position(|i| i.key == d.key) else { return };
        // 只在同一区段内交换；未固定的应用拖进固定区即固定
        // 应用按图标的中心算：抓着边角拖时，看着对准了就是对准了
        let x = self.dock.carry.as_ref().filter(|_| class(self.dock.items[from].k) == 1).and_then(|k| self.dock.rects.get(from).map(|q| k.want(*q).0 + q.w / 2.0)).unwrap_or(d.pos.0);
        let lit = d.merge.clone();
        let to = if d.pos.1 < self.dock.top() - 30.0 { None } else { self.dock.rects.iter().position(|r| x >= r.x && x < r.x + r.w) };
        let mut over = None;
        if let Some(to) = to {
            let r = self.dock.rects[to];
            match aim((x - r.x) / r.w, to > from, joins(&self.dock.items[from], &self.dock.items[to]), lit.as_ref() == Some(&self.dock.items[to].key)) {
                Aim::Swap => self.shift_item(from, to),
                Aim::Join => over = Some(self.dock.items[to].key.clone()),
                Aim::Wait => {}
            }
        }
        let Some(d) = &mut self.dock.drag else { return };
        if d.over == over { return; }
        (d.merge, d.over) = (None, over);
        if d.over.is_some() { self.timer(T_MERGE, MERGE); } else { self.untimer(T_MERGE); }
    }
    /// 在别的图标正中停够了
    pub fn merge_due(&mut self) {
        if let Some(d) = &mut self.dock.drag { if d.on && d.over.is_some() { d.merge = d.over.clone(); self.dock.dirty = true; } }
    }
    /// 把 from 并进 to：to 是分组就加进去，是应用就两个合成新的一组
    fn join(&mut self, from: &str, to: &str) {
        let v = &mut self.dock.items;
        let Some(a) = v.iter().position(|i| i.key == from) else { return };
        let Some(t) = v.iter().find(|i| i.key == to) else { return };
        if !joins(&v[a], t) { return; }
        let id = if t.k == K::Group { t.group.clone() } else { new_group(v) };
        let it = Item { pinned: true, group: id.clone(), ..v.remove(a) };
        let Some(b) = v.iter().position(|i| i.key == to) else { return };
        let mut kids = if v[b].k == K::Group { std::mem::take(&mut v[b].kids) } else { vec![Item { pinned: true, group: id, ..v[b].clone() }] };
        kids.push(it);
        v[b] = Item::pack(kids);
        self.dock.carry = None;
    }
    /// 从展开的分组里拖出一个：它离开分组，接着在 Dock 上拖
    pub fn fan_pull(&mut self, key: &str) {
        // 按着的鼠标直接转交给 Dock，中间不能放开：放开过再抢，移到 Dock 外面以后就收不到松手了
        unsafe { SetCapture(self.dock.surf.hwnd); }
        self.close_pop();
        let Some(g) = self.dock.items.iter().position(|i| i.kids.iter().any(|k| k.key == key)) else { unsafe { let _ = ReleaseCapture(); } return };
        let mut kids = std::mem::take(&mut self.dock.items[g].kids);
        let Some(k) = kids.iter().position(|k| k.key == key) else { return };
        let it = Item { group: String::new(), ..kids.remove(k) };
        self.dock.items[g] = Item::pack(kids);
        self.dock.items.insert(g + 1, it);
        self.dock.items = fold(unfold(std::mem::take(&mut self.dock.items)));
        // 途中有窗口开关会按配置重排，先记下来
        self.save_pins();
        self.layout_dock();
        self.draw_dock();
        let c = cursor_pt();
        let p = self.dock.pt(c.0 - self.dock.surf.x, c.1 - self.dock.surf.y);
        self.dock.mouse = Some(p);
        self.dock.drag = Some(Drag { key: key.into(), start: p, pos: p, on: true, over: None, merge: None, kept: true });
        self.dock.carry = Some(Carry::new(key, p).center());
        self.dock.dirty = true;
        self.reorder();
    }
    /// 拖着图标时每帧核对一次真正的鼠标：系统漏给了移动、松手的消息，图标也不会粘在鼠标上
    pub fn drag_check(&mut self) {
        let Some(d) = self.dock.drag.as_ref().filter(|d| d.on && live_cursor()) else { return };
        let c = cursor_pt();
        let (x, y) = (c.0 - self.dock.surf.x, c.1 - self.dock.surf.y);
        if !button_down() { return self.dock_up(0, x, y); }
        let p = self.dock.pt(x, y);
        if (p.0 - d.pos.0).abs() + (p.1 - d.pos.1).abs() > 1.0 { self.dock_move(x, y); }
    }
    /// 解散分组，或者（给的是组里的应用时）把它移出来
    pub fn ungroup(&mut self, key: &str) {
        for i in self.dock.items.iter_mut().filter(|i| i.k == K::Group) {
            let all = i.key == key;
            for k in i.kids.iter_mut().filter(|k| all || k.key == key) { k.group.clear(); }
        }
        self.save_pins();
        self.cfg.save();
        self.sync_dock();
    }
    /// 把一项挪到另一项的位置
    pub fn shift_item(&mut self, from: usize, to: usize) {
        let k = self.dock.items[from].k;
        if to == from || !self.dock.items[from].can_shift_to(&self.dock.items[to]) { return; }
        if k == K::Plug {
            let (a,b)=(&self.dock.items[from],&self.dock.items[to]);
            if a.key.starts_with("#plug:") && b.key.starts_with("#plug:") && self.plugins.list.iter().any(|p|p.ext.dock.is_some()) {
                let mut ids:Vec<_>=self.dock.items.iter().filter(|x|x.key.starts_with("#plug:")).map(|x|x.target.clone()).collect();
                if let (Some(i),Some(j))=(ids.iter().position(|s|s==&a.target),ids.iter().position(|s|s==&b.target)) {
                    let id=ids.remove(i);ids.insert(j,id);
                    self.cfg.put(":dock",":order",ids.join(","));
                    self.plugins.set(&self.cfg.sets);
                }
            } else {self.plug_move(&a.target.clone(),&b.target.clone());}
        }
        let pin = self.dock.items[to].pinned;
        let mut it = self.dock.items.remove(from);
        it.pinned = pin;
        self.dock.items.insert(to, it);
    }

    pub fn dock_down(&mut self, b: u8, x: i32, y: i32) {
        self.home(|a| a.close_win_v_clips());
        let p = self.dock.pt(x, y);
        let i = self.dock.at(p.0, p.1);
        self.untimer(T_HOVER);
        self.dock.armed = false;
        if let Some(i) = i {
            self.dock.hover_mute = Some((self.dock.items[i].key.clone(), cursor_pt()));
        }
        // 按下时面板就会收起；记住它属于谁，松开时不要又打开
        self.pressed = match &self.pop { Some(Popup { kind: Kind::Apps, .. }) => "#apps".into(), Some(Popup { kind: Kind::Menu(_) | Kind::Monitor | Kind::Tray | Kind::Panel(_) | Kind::Fan(_), .. }) => self.pop_from.clone(), _ => String::new() };
        if i.is_some() && self.pop.is_some() { self.take_front(); }
        if !matches!(self.pop, Some(Popup { kind: Kind::Preview(_), .. })) || b == 1 { self.close_pop(); }
        if b == 0 {
            if let Some(i) = i {
                self.dock.dirty = true;
                self.dock.drag = Some(Drag { key: self.dock.items[i].key.clone(), start: p, pos: p, on: false, over: None, merge: None, kept: false });
                unsafe { SetCapture(self.dock.surf.hwnd); }
            }
        }
    }

    /// 放下拖着的一项；out 是拖到了 Dock 外面，固定的应用就此移除
    fn dock_put(&mut self, key: &str, out: bool) {
        if let Some(k) = &mut self.dock.carry { k.release(); }
        // 放下后鼠标还停在原处，不要马上弹出预览
        self.untimer(T_HOVER);
        self.dock.armed = false;
        self.dock.hover_mute = Some((key.to_string(), cursor_pt()));
        if out {
            let mut left = self.dock.items.clone();
            left.retain(|i| i.key != key);
            self.cfg.pins.retain(|q| flat(&left).any(|i| i.matches_pin(q)));
        } else { self.save_pins(); }
        self.cfg.save();
        self.sync_dock();
        if key.starts_with("#plug:") { self.home(|a| a.draw_prefs()); }
    }
    /// 拖到一半鼠标被抢走：就地放下，见 bar_lost
    pub fn dock_lost(&mut self) {
        let Some(d) = self.dock.drag.take_if(|d| d.on) else { return };
        self.dock_put(&d.key, false);
        self.dock.mouse = None;
    }
    pub fn dock_up(&mut self, b: u8, x: i32, y: i32) {
        unsafe { let _ = ReleaseCapture(); }
        let p = self.dock.pt(x, y);
        if let Some(d) = self.dock.drag.take() {
            self.dock.dirty = true;
            if d.on {
                self.untimer(T_MERGE);
                let out = p.1 < self.dock.top() - 24.0;
                match (&d.merge, &d.over) {
                    _ if out => {}
                    (Some(to), _) => self.join(&d.key, to),
                    // 没停够就松手：还是排到它的位置
                    (None, Some(to)) => {
                        let at = |k: &str| self.dock.items.iter().position(|i| i.key == k);
                        if let (Some(a), Some(b)) = (at(&d.key), at(to)) { self.shift_item(a, b); }
                    }
                    _ => {}
                }
                self.dock_put(&d.key, out && !d.kept);
                if !self.dock.plate.has(p.0, p.1) { self.dock.mouse = None; }
                return;
            }
            // 按下到松开之间，封面可能因暂停自动隐藏，不能点到刚移过来的邻居。
            if b == 0 && self.dock.at(p.0, p.1).is_none_or(|i| self.dock.items[i].key != d.key) { return; }
        } else if b == 0 { return; } // 不是在图标上按下的，或者拖到一半被打断了：松开不算点击
        let Some(i) = self.dock.at(p.0, p.1) else {
            // 空白处右键：Dock 自身的菜单
            if b == 1 && self.dock.plate.has(p.0, p.1) {
                let at = self.along(p.0, self.dock.reserve(&self.cfg));
                let line = self.dock.rects.iter().zip(&self.dock.items).find(|(r, i)| i.divider() && r.has(p.0, p.1));
                let menu = match line {
                    Some((_, i)) => vec![crate::popup::mi(t!("menu.divider.remove"), crate::popup::Act::Unpin(i.key.clone()))],
                    None => self.dock_self_menu(),
                };
                self.open(Kind::Menu(menu), at);
            }
            return;
        };
        self.untimer(T_HOVER);
        self.dock.armed = false;
        self.dock.hover_mute = Some((self.dock.items[i].key.clone(), cursor_pt()));
        match b {
            1 => { let m = self.dock_menu(i); let at = self.above(i); self.open(Kind::Menu(m), at); }
            2 => self.dock_middle(i),
            _ => self.dock_click(i),
        }
    }
    pub fn dock_middle(&mut self, i: usize) {
        let it = self.dock.items[i].clone();
        match self.cfg.middle {
            _ if it.k != K::App => {}
            0 => { self.step_out(); self.start_app(&it); }
            1 => if let Some(h) = self.mru.iter().find(|h| it.wins.contains(h)).or(it.wins.first()) { self.win_close(*h) },
            _ => {}
        }
    }

    pub fn add_divider(&mut self, key: &str) {
        let Some(i) = self.dock.items.iter().find(|i| i.key == key && i.pinned) else { return };
        let last = i.kids.last().unwrap_or(i);
        let (target, args, cwd) = (last.target.clone(), last.args.clone(), last.cwd.clone());
        // 同一折叠组的成员在旧配置中可能不相邻，先按屏幕上的顺序展开。
        self.save_pins();
        if insert_divider(&mut self.cfg.pins, &target, &args, &cwd) {
            self.cfg.save();
            self.sync_dock();
        }
    }

    pub fn save_pins(&mut self) {
        for i in flat_mut(&mut self.dock.items).filter(|i| i.k == K::App && i.pinned && i.icon.is_empty() && i.hosted()) {
            if let Some(f) = i.wins.first().and_then(|h| tasks::keep_icon(*h, &i.key)) { self.icons.forget(&f); i.icon = f; }
        }
        self.cfg.pins = flat(&self.dock.items).filter(|i| i.saved()).map(|i| {
            let old = self.cfg.pins.iter().find(|p| i.matches_pin(p));
            Pin {
                name: old.map_or(&i.name, |p| &p.name).clone(),
                alias: old.map(|p| p.alias.clone()).unwrap_or_default(),
                target: i.target.clone(), args: i.args.clone(), cwd: i.cwd.clone(),
                icon: if self.icon_lent(i) { String::new() } else { i.icon.clone() }, group: i.group.clone(),
            }
        }).collect();
    }

    /// 分组里前四个应用的图标
    pub fn minis(&self, it: &Item, px: i32) -> Vec<Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>> {
        it.kids.iter().take(4).map(|k| self.icons.get(&k.icon_key(), if k.icon.is_empty() { &k.target } else { &k.icon }, k.wins.first().copied().unwrap_or(0), px)).collect()
    }
    /// 设置自定义图标；空字符串恢复默认。key 是 Dock 条目、应用面板的目标，或 # 开头的内置图标
    pub fn set_icon(&mut self, key: &str, file: String) {
        let old = self.cfg.clone();
        // Dock 与应用面板用不同的标识指同一个应用，一起改
        let mut keys = vec![key.to_string()];
        if !key.starts_with('#') {
            if key.starts_with(crate::launcher::PREFIX) { keys.push(tasks::target_key(key)); }
            let name = flat(&self.dock.items).find(|i| keys.contains(&i.key)).map(|i| i.name.clone());
            if let Some(n) = name { keys.extend(APPS.lock().unwrap().iter().filter(|a| a.name == n).map(|a| a.target.clone())); }
            for p in self.cfg.pins.iter_mut() { if flat(&self.dock.items).any(|i| i.matches_pin(p) && keys.contains(&i.key)) { p.icon.clear(); } }
        }
        keys.sort();
        keys.dedup();
        for k in &keys { self.cfg.set_image(k, &file); }
        self.icons.forget(&file);
        self.apply(&old);
    }
    /// 应用的图标图片：主人选的（ids 是它在配置里可能用的键），其次是图标文件夹、图标插件里对得上名字的
    pub fn art(&self, ids: &[&str], names: impl FnOnce() -> Vec<String>) -> Option<&str> {
        ids.iter().find_map(|k| self.cfg.image(k)).or_else(|| self.art_by(names))
    }
    fn art_by(&self, names: impl FnOnce() -> Vec<String>) -> Option<&str> {
        if self.pack.is_empty() && self.arts.is_empty() { return None; }
        let v = names();
        crate::iconset::find(&self.pack, &self.arts, &v.iter().map(String::as_str).collect::<Vec<_>>())
    }
    /// 现在的图标是按名字自动找来的，不是主人选的
    fn icon_lent(&self, i: &Item) -> bool {
        let f = i.icon.as_str();
        !f.is_empty() && ![&i.key, &i.target].iter().any(|k| self.cfg.image(k) == Some(f)) && (crate::iconset::lent(&self.arts, f) || self.art_by(|| i.names()) == Some(f))
    }
    /// 主人换过图标，可以恢复
    pub fn icon_own(&self, i: &Item) -> bool { !i.icon.is_empty() && !self.icon_lent(i) }
    /// 通知用的应用图标
    pub fn note_pic(&self, n: &crate::notify::Note) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap> {
        if n.plug().is_some() { return None; }
        // Resolve app IDs against known executables. Never use the display name
        // as a path or change the launch target of a notification.
        let direct = !tasks::is_notify_icon_aumid(&n.aumid) && n.aumid.contains(":\\");
        let mapped = if direct || !n.has_chat_alias() { None } else {
            self.wins.iter().find(|w| n.matches_icon(&w.exe, &w.aumid)).map(|w| w.exe.clone())
                .or_else(|| self.dock.items.iter().find(|i| n.matches_icon(&i.exe, &i.aumid)).map(|i| i.exe.clone()))
                .or_else(|| tray::ICONS.lock().unwrap().iter().find(|i| n.matches_icon(&i.exe, &i.aumid)).map(|i| i.exe.clone()))
                .or_else(|| APPS.lock().unwrap().iter().find(|i| i.tier == 0 && n.matches_icon(&i.exe, "")).map(|i| i.target.clone()))
        };
        if n.aumid.is_empty() && mapped.is_none() { return None; }
        let t = crate::notify::target(&n.aumid);
        let source = mapped.as_deref().unwrap_or(&t);
        let (id_buf, id_len) = note_art_ids(&t, source);
        let names = || {
            let exe = if t.is_empty() { String::new() } else {
                APPS.lock().unwrap().iter().find(|a| a.target == t).map(|a| a.exe.clone()).unwrap_or_default()
            };
            note_icon_names(n, &t, source, exe)
        };
        let (primary, secondary) = note_shell_targets(&t, source);
        self.art(&id_buf[..id_len], names).and_then(|f| self.icons.custom(f))
            .or_else(|| primary.and_then(|s| self.icons.get(s, s, 0, 64)))
            .or_else(|| secondary.and_then(|s| self.icons.get(s, s, 0, 64)))
    }
    /// 托盘图标。启用了图标包时，应用平时的那张换成和 Dock 上一样的
    pub fn tray_pic(&self, i: &crate::tray::Icon) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap> {
        // 安全删除硬件由 Explorer 托管，不能替换成文件夹图标。
        let own = if self.arts.is_empty() || i.hotplug() || !i.wont.plain(std::time::Instant::now()) { None } else { self.art(&[&i.exe], || {
            // 和 Item::names 一样，不照 java、python 找
            let exe = if tasks::host(&i.exe).is_some() { String::new() } else { crate::iconset::prog(&i.exe) };
            vec![exe, i.aumid.clone()]
        }) };
        // 照托盘的大小读：大图直接缩到这么小有锯齿
        let n = ((self.cfg.bar_icon + 1.0) * self.scale * 2.0).round() as i32;
        own.and_then(|f| self.icons.get(&format!("file:{n}:{f}"), f, 0, n)).or_else(|| self.bar.tray.borrow().get(&i.rev).cloned().flatten())
    }
    /// 内置图标：有自定义图片就用它，其次是图标插件的
    pub fn builtin(&self, k: &str) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap> { self.cfg.image(k).or_else(|| crate::iconset::builtin(&self.arts, k)).and_then(|f| self.icons.custom_px(f, self.dock_pixels())) }

    /// 滚轮在同一应用的窗口间切换
    pub fn dock_wheel(&mut self, d: i32) {
        if d == 0 || self.dock.wheel.elapsed().as_millis() < 160 { return; }
        let Some(i) = self.dock.mouse.and_then(|m| self.dock.at(m.0, m.1)) else { return };
        let it = &self.dock.items[i];
        if it.k == K::Plug && self.plugins.list.iter().any(|p| p.id == it.target && p.cover && p.cover_wheel) {
            self.dock.wheel = Instant::now();
            return self.isle_do(crate::island::Do::Media(if d > 0 { 0 } else { 2 }));
        }
        if !self.cfg.wheel { return; }
        let w = &it.wins;
        if w.is_empty() { return; }
        let n = w.len();
        let to = match w.iter().position(|h| *h == self.fg) { Some(k) => (k + if d < 0 { 1 } else { n - 1 }) % n, None => 0 };
        self.dock.wheel = Instant::now();
        self.win_show(w[to]);
    }

    pub fn start_app(&mut self, it: &Item) {
        // 在分组里的，让整组跳
        let top = self.dock.items.iter().find(|i| i.kids.iter().any(|k| k.key == it.key)).map_or(it.key.clone(), |g| g.key.clone());
        if self.cfg.bounce { self.dock.bounce(&top); }
        let k = it.key.clone();
        self.home(|a| a.pending_launch = Some((k, a.fg, Instant::now())));
        if it.wins.is_empty() && !it.folder() && unsafe { GetKeyState(VK_SHIFT.0 as i32) } >= 0 && self.genie_ok() {
            unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(windows::Win32::UI::WindowsAndMessaging::ASFW_ANY); }
            let (exe_hint, target, args, cwd) = (it.exe.clone(), it.target.clone(), it.args.clone(), it.cwd.clone());
            let _ = std::thread::Builder::new().stack_size(512 * 1024).spawn(move || {
                unsafe { let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED); }
                let exe = if !exe_hint.is_empty() {
                    exe_hint
                } else if target.to_lowercase().ends_with(".lnk") {
                    tasks::resolve_link(&target).map(|x| x.0).unwrap_or_default()
                } else {
                    tasks::env_path(target.strip_prefix("runas:").unwrap_or(&target))
                };
                if exe.to_lowercase().ends_with(".exe") { crate::fx::prep_exe(&exe); }
                tasks::launch_pin(&target, &args, &cwd);
                unsafe { windows::Win32::System::Com::CoUninitialize(); }
            });
            return;
        }
        tasks::launch_pin(&it.target, &it.args, &it.cwd);
    }

    pub fn dock_number(&mut self, slot: usize) {
        let Some((i, it)) = numbered(&self.dock.items).nth(slot).map(|(i, it)| (i, it.clone())) else { return };
        if it.k == K::Group || it.folder() { return self.dock_click(i); }
        let far = self.far_wins(&it);
        let wins = if far.is_empty() { &it.wins } else { &far };
        if wins.is_empty() { return self.app_click(&it); }
        let prev = self.dock.number_cycle.take().filter(|(key, _, _, at)| *key == it.key && at.elapsed().as_millis() < 1500);
        let (order, k) = cycle_number(wins, self.fg, &self.mru, prev.map(|(_, v, k, _)| (v, k)));
        let h = order[k];
        self.dock.number_cycle = Some((it.key, order, k, Instant::now()));
        self.step_out();
        self.close_pop();
        self.win_show(h);
    }

    pub fn dock_click(&mut self, i: usize) {
        let it = self.dock.items[i].clone();
        if self.plugins.watching("dock.itemClicked"){self.plugins.signal("dock.itemClicked",&format!(r#"{{"id":{}}}"#,tag_of(&it.key)));}
        match it.k {
            K::Apps | K::Plug | K::Tray if self.pressed == it.key => {}
            K::Tray => { let at = self.above(i); self.toggle(Kind::Tray, at); self.pop_from = it.key; }
            K::Apps => { let at = self.above(i); self.toggle(Kind::Apps, at); }
            K::Bin => { self.close_pop(); tasks::launch("shell:RecycleBinFolder", ""); }
            K::Sep => {}
            K::Prefs => { self.close_pop(); self.prefs_click(); }
            K::Plug if self.plugins.list.iter().any(|p| p.id == it.target && p.ext.dock_line.as_ref().is_some_and(|l| !l.act.is_empty())) => {
                let act = self.plugins.list.iter().find(|p| p.id == it.target).unwrap().ext.dock_line.as_ref().unwrap().act.clone();
                self.plugins.act(self.ctl, &it.target, &act, "");
            }
            K::Plug if self.plugins.list.iter().any(|p| p.id == it.target && p.panel == "monitor") => { let at = self.above(i); self.open_monitor(at); self.pop_from = it.key; }
            K::Plug if self.plugins.list.iter().any(|p| p.id == it.target && p.panel == "custom") => {
                let float = self.plugins.list.iter().any(|p| p.id == it.target && p.panel_float);
                let at = if float { At::Spot } else { self.above(i) };
                self.open_panel(&it.target, at);
                self.pop_from = it.key;
            }
            K::Plug => {
                if let Some(p) = self.plugins.list.iter().find(|p| p.id == it.target && p.cover && p.cover_player) {
                    let file = &self.cfg.idle_player;
                    if !p.cover_hide && !file.is_empty() && !media::playing() && std::path::Path::new(file).is_file() {
                        tasks::launch(file, "");
                        return self.close_pop();
                    }
                    if self.show_player() { return self.close_pop(); }
                }
                let (m, at) = (self.item_menu(&it), self.above(i));
                self.toggle(Kind::Menu(m), at);
                self.pop_from = it.key;
            }
            K::App | K::Group if it.k == K::Group || self.cfg.stack && it.folder() => {
                if self.pressed == it.key { return; }
                let at = self.above(i);
                self.open_fan(&it, at);
                self.pop_from = it.key;
            }
            K::Group => {}
            K::App => self.app_click(&it),
        }
    }
    /// 点了展开的分组里的一个
    pub fn kid_click(&mut self, key: &str) {
        let it = flat(&self.dock.items).find(|i| i.key == key).cloned();
        self.close_pop();
        if let Some(it) = it { self.app_click(&it); }
    }
    /// 应用只在别的屏上开着时，那边的窗口；开了「点图标时切到其他屏上的窗口」才有
    fn far_wins(&self, it: &Item) -> Vec<isize> {
        if !self.cfg.wins_jump || !self.cfg.wins_here || !it.wins.is_empty() || it.folder() { return vec![]; }
        self.wins.iter().filter(|w| !w.away && it.matches_window(w)).map(|w| w.hwnd).collect()
    }
    pub fn dock_wake(&mut self, key: String, h: isize, uid: u32) {
        self.tray_click(h, uid, 0);
        self.pending_wake = Some(TrayWake {
            key, icon: (h, uid), foreground: unsafe { GetForegroundWindow() }, started: Instant::now(),
        });
        self.timer(T_DOCK_WAKE, 450);
    }
    pub fn dock_wake_due(&mut self) {
        self.untimer(T_DOCK_WAKE);
        let Some(a) = self.pending_wake.take() else { return };
        let (h, uid) = a.icon;
        let visible = self.wins.iter().any(|w| w.key == a.key) || crate::fx::visible_main(h).is_some();
        if !a.retry(tray::target_for(&a.key), unsafe { GetForegroundWindow() }, visible) { return; }
        let icon = tray::ICONS.lock().unwrap().iter().find(|i| i.hwnd == h && i.uid == uid
            && tray::matches_key(&a.key, &i.exe, &i.aumid)).cloned();
        if let Some(icon) = icon {
            let (x, y) = cursor_pt();
            // 不再发送第二次单击或启动进程，避免把已经打开的窗口切回托盘。
            tray::click(&icon, 0, tray::Phase::Dbl, x, y);
        }
    }
    fn app_click(&mut self, it: &Item) {
        {
            {
                let far = self.far_wins(it);
                let wins = if far.is_empty() { &it.wins } else { &far };
                self.step_out();
                self.close_pop();
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let tray_hit = (it.use_tray_click() && !self.wins.iter().any(|w| it.matches_window(w)))
                    .then(|| tray::target_for(it.tray_key()))
                    .flatten();
                let act = wins.contains(&self.fg) && !unsafe { IsIconic(tasks::hw(self.fg)) }.as_bool();
                let prev = self.dock.last_click.as_ref().filter(|(k, _, _)| *k == it.key).map(|(_, kind, t)| (*kind, t.elapsed().as_millis()));
                // 别的屏上的窗口只切过去，不从这边把它最小化
                match decide_click(wins.len(), act, tray_hit.is_some(), shift, self.cfg.click_min && far.is_empty(), (self.cfg.click_gap * 1000.0).round() as u128, prev) {
                    ClickAct::Launch => {
                        if !shift { self.dock.last_click = Some((it.key.clone(), ClickKind::Launch, Instant::now())); }
                        self.start_app(it);
                    }
                    ClickAct::TrayWake => if let Some((h, u)) = tray_hit {
                        self.dock.last_click = Some((it.key.clone(), ClickKind::Tray, Instant::now()));
                        self.dock_wake(it.tray_key().to_owned(), h, u);
                    },
                    ClickAct::Min => {
                        self.dock.last_click = Some((it.key.clone(), ClickKind::Min, Instant::now()));
                        self.win_min(self.fg);
                    }
                    ClickAct::Cycle => {
                        // 已激活的多窗口应用连续点击直接轮切，不加延迟
                        self.dock.last_click = None;
                        let k = wins.iter().position(|h| *h == self.fg).unwrap_or(0);
                        self.win_show(wins[(k + 1) % wins.len()]);
                    }
                    ClickAct::Show => {
                        let h = self.mru.iter().find(|h| wins.contains(h)).or(wins.first()).copied();
                        if let Some(h) = h {
                            self.dock.last_click = Some((it.key.clone(), ClickKind::Wake, Instant::now()));
                            self.win_show(h);
                        }
                    }
                    ClickAct::Ignore => {}
                }
            }
        }
    }

    /// 从别处（标题栏按钮等）操作的窗口：用它所在屏上的图标，那里没有就找别的屏
    pub fn spot_out(&mut self, h: isize) -> crate::fx::Spot {
        let has = |d: &Dock| d.items.iter().any(|i| i.wins.contains(&h));
        let m = crate::view::mon_of(h);
        let i = self.home(|a| match a.rest.iter().position(|v| v.mon == m) {
            Some(i) if has(&a.rest[i].dock) => Some(i),
            _ if has(&a.dock) => None,
            _ => a.rest.iter().position(|v| has(&v.dock)),
        });
        self.at_view(i, |a| a.spot(h))
    }
    /// 从这块屏的 Dock、顶栏上操作的窗口
    pub fn spot_here(&mut self, h: isize) -> crate::fx::Spot { if self.dock.items.iter().any(|i| i.wins.contains(&h)) { self.spot(h) } else { self.spot_out(h) } }
    /// 窗口对应的 Dock 图标中心（屏幕物理像素）；没有图标时用 Dock 中间。
    /// Dock 收起着时给的是它伸出来以后的位置，另记离屏幕边缘还有多远
    fn spot(&self, h: isize) -> crate::fx::Spot {
        let i = self.dock.items.iter().position(|i| i.wins.contains(&h));
        self.item_spot(h, i)
    }
    pub fn prefs_spot(&self) -> Option<crate::fx::Spot> {
        let i = self.dock.items.iter().position(|i| i.k == K::Prefs)?;
        if self.cfg.dock_on() { self.dock.rects.get(i)?; }
        Some(self.item_spot(0, Some(i)).sunk())
    }
    fn item_spot(&self, h: isize, i: Option<usize>) -> crate::fx::Spot {
        let s = self.scale;
        if !self.cfg.dock_on() && !self.cfg.bar_on() { return crate::fx::Spot { x: (self.screen.left + self.screen.right) as f32 / 2.0, y: self.screen.bottom as f32, w: 30.0 * s, side: 0, off: 0.0 }; }
        if !self.cfg.dock_on() {
            // 只有任务栏：收进任务图标；没放任务图标时收到栏的中间
            let b = &self.bar.surf;
            let r = Some(self.bar.rect(&Hit::Win(h))).filter(|r| r.w > 0.0).or(i.map(|i| self.task_rect(i))).unwrap_or_default();
            let x = if r.w > 0.0 { b.x as f32 + (r.x + r.w / 2.0) * s } else { b.x as f32 + b.w as f32 / 2.0 };
            let y = if self.cfg.low() { b.y as f32 + b.h as f32 / 2.0 } else { self.screen.bottom as f32 };
            return crate::fx::Spot { x, y, w: 30.0 * s, side: 0, off: 0.0 };
        }
        let r = i.and_then(|i| self.dock.rects.get(i)).copied().unwrap_or(R::new(self.dock.plate.x + self.dock.plate.w / 2.0 - 20.0, self.dock.plate.y, 40.0, self.dock.plate.h));
        let (side, h) = (self.dock.pos, self.dock.dim().1);
        let q = Dock::out(side, h, R::new(r.x, r.y - self.dock.slide, r.w, r.h));
        let (x, y) = (self.dock.surf.x as f32 + (q.x + q.w / 2.0) * s, self.dock.surf.y as f32 + (q.y + q.h / 2.0) * s);
        let edge = match side { 3 => y - self.screen.top as f32, 1 => x - self.screen.left as f32, 2 => self.screen.right as f32 - x, _ => self.screen.bottom as f32 - y };
        let off = if Dock::partial(&self.cfg) { (self.dock.slide * s).min(edge) } else if self.dock.hide > 0.02 { edge } else { 0.0 };
        let p = crate::fx::Spot { x, y, w: r.w * s * 0.8, side, off };
        // 开始菜单压着时不探出来
        if self.dock.duck { p.sunk() } else { p }
    }

    /// 鼠标离开了 Dock。自动隐藏时先不收：手稍微滑出去一点，还来得及回来
    pub fn dock_left(&mut self) {
        self.dock.mouse = None;
        self.dock.dirty = true;
        if self.cfg.autohide && !self.dock.hidden() && self.cfg.hide_wait > 0.0 {
            self.dock.stay = Some(Instant::now() + Duration::from_secs_f32(self.cfg.hide_wait));
            self.timer(T_STAY, STAY_MS);
        }
    }
    /// 等着收起的 Dock 到时间没有。鼠标在它和屏幕边缘之间的空隙里也算没离开
    pub fn stay_check(&mut self) {
        let mut wait = false;
        self.each(|a| {
            let over = live_cursor() && a.dock.cursor_over();
            let next = stay_next(a.dock.stay, Instant::now(), a.dock.mouse.is_some() || !a.cfg.autohide, over, Duration::from_secs_f32(a.cfg.hide_wait));
            if next.is_none() && a.dock.stay.is_some() { a.dock.dirty = true; }
            a.dock.stay = next;
            wait |= next.is_some();
        });
        if !wait { self.untimer(T_STAY); }
    }

    /// 从别处拖着东西经过 Dock 或顶栏
    pub fn drag_over(&mut self, h: isize, x: i32, y: i32, shell: bool) {
        let mut on = None;
        if h == self.dock.surf.hwnd.0 as isize {
            let p = self.dock.pt(x, y);
            if self.dock.mouse != Some(p) { self.dock.mouse = Some(p); self.dock.dirty = true; }
            on = self.dock.at(p.0, p.1).map(|i| &self.dock.items[i]).filter(|i|
                if shell { i.k == K::Apps && !self.cfg.groups.is_empty() } else { i.k == K::App }
            ).map(|i| (i.key.clone(), i.wins.clone()));
        } else if h == self.bar.surf.hwnd.0 as isize {
            // 自动隐藏的顶栏，拖着东西经过时也不收
            if !self.bar.mouse { self.bar.mouse = true; self.bar.dirty = true; }
            let hit = self.bar_hit(x, y).filter(|h| matches!(h, Hit::Task(_) | Hit::Win(_)));
            on = match &hit {
                Some(Hit::Win(w)) => Some((format!("#{w}"), vec![*w])),
                Some(t) => self.bar_item(t).map(|i| &self.dock.items[i]).map(|i| (i.key.clone(), i.wins.clone())),
                None => None,
            };
            if hit != self.bar.hover { self.bar.hover = hit; self.draw_bar(); }
        } else if let Some(p) = self.pop.as_mut().filter(|p| p.surf.hwnd.0 as isize == h && matches!(p.kind, Kind::Preview(_))) {
            let was = p.hit();
            p.mouse = p.surf.to_logical(x, y);
            if let Some(Act::Activate(w)) = p.hit_act() { on = Some((format!("#pick:{w}"), vec![w])); }
            if p.hit() != was { self.pop_soon(); }
        } else if self.is_isle(h) { self.isle_over(x, y); } else { self.on_move(h, x, y); }
        let on = on.filter(|o| !o.1.is_empty() || o.0 == "#apps");
        if self.spring.as_ref().map(|s| &s.id) == on.as_ref().map(|o| &o.0) { return; }
        match on {
            Some((id, wins)) => {
                let card = id.starts_with("#pick:");
                if !card && !matches!(&self.pop, Some(p) if matches!(&p.kind,Kind::Preview(k) if k == &id)) { self.close_pop(); }
                self.spring = Some(crate::drop::Spring::new(id, &wins, &self.mru, self.fg));
                self.timer(T_SPRING, if card { crate::drop::PICK } else { crate::drop::FIRST });
            }
            None => { self.spring = None; self.untimer(T_SPRING); }
        }
    }
    pub fn drag_out(&mut self, h: isize) {
        self.spring = None;
        self.untimer(T_SPRING);
        if self.is_isle(h) { return self.isle_over_out(); }
        self.on_leave(h);
    }
    /// 停够了：把窗口切到前面。不能走 step_out，它按的 Esc 会取消拖放
    pub fn spring_go(&mut self) {
        self.untimer(T_SPRING);
        if self.spring.as_ref().is_some_and(|s| s.id == "#apps") {
            if let Some(i) = self.dock.items.iter().position(|i| i.k == K::Apps) {
                // 临时用分栏布局，方便直接拖到任一自定义组，不改用户的视图和分类设置。
                self.apps_next = Some(4);
                self.open(Kind::Apps, self.above(i));
            }
            return;
        }
        if let Some(s) = &self.spring {
            if self.cfg.previews && !self.full && s.multiple() {
                let key = s.id.clone();
                if matches!(&self.pop,Some(p) if matches!(&p.kind,Kind::Preview(k) if k == &key)) { return; }
                if let Some(i) = self.dock.items.iter().position(|it| it.key == key) {
                    self.open(Kind::Preview(key), self.above(i));
                    if matches!(&self.pop, Some(p) if matches!(p.kind,Kind::Preview(_))) { return; }
                }
            }
        }
        let chosen = self.spring.as_ref().is_some_and(|s| s.id.starts_with("#pick:"));
        let Some((h, more)) = self.spring.as_mut().and_then(|s| s.next()) else { return };
        if chosen {
            if !self.pop.as_ref().is_some_and(|p| matches!(p.kind,Kind::Preview(_)) && matches!(p.hit_act(),Some(Act::Activate(w)) if w == h)) { return; }
            self.close_pop_ex(false);
        }
        if tasks::is_window(h) && (h != self.fg || unsafe { IsIconic(tasks::hw(h)) }.as_bool()) { self.win_show(h); }
        if more { self.timer(T_SPRING, crate::drop::NEXT); }
    }

    pub fn dock_shell_drop(&mut self, targets: Vec<&str>, x: i32, y: i32) {
        if self.cfg.dock_lock { return; }
        let (x, y) = self.dock.pt(x, y);
        let group = self.dock.at(x, y).and_then(|i| self.dock.items.get(i))
            .filter(|i| i.k == K::Group).map(|i| i.group.clone()).unwrap_or_default();
        for target in targets {
            let Some(name) = crate::drop::shell_label(target) else { continue };
            if let Some(pin) = self.cfg.pins.iter_mut().find(|p| p.target == target) {
                if !group.is_empty() { pin.group = group.clone(); }
            } else {
                self.cfg.pins.push(Pin { name: name.into(), target: target.into(), group: group.clone(), ..Default::default() });
            }
        }
        self.cfg.save();
        self.sync_dock();
    }

    pub fn dock_drop(&mut self, files: Vec<String>, x: i32, y: i32) {
        let (x, y) = self.dock.pt(x, y);
        let it = self.dock.at(x, y).map(|i| &self.dock.items[i]);
        self.dock.mouse = None;
        self.dock.dirty = true;
        match it {
            Some(it) if it.k == K::Plug && self.plugins.file_drop(&it.target, "dock", &files) => return,
            Some(it) if it.k == K::Bin || it.target == crate::drop::BIN => return tasks::recycle(&files, self.ctl),
            _ => {}
        }
        // 落在已有图标上也能固定文件夹和快捷方式。混合拖入时只把普通文档交给应用。
        let (pins, docs) = split_drop(&files);
        if let Some(it) = it.filter(|i| i.k == K::App && !i.target.starts_with("shell:") && !i.folder()) {
            for f in docs {
                if it.args.is_empty() && it.cwd.is_empty() { tasks::launch(&it.target, &format!("\"{f}\"")); }
                else { tasks::launch_pin(&it.target, &it.with_file(f), &it.cwd); }
            }
        }
        if !self.cfg.dock_lock { self.pin_paths(pins); }
    }

    /// 拖入和右键选择的路径都用同一套命名、去重和保存规则。
    pub fn pin_paths<'a>(&mut self, paths: impl IntoIterator<Item = &'a str>) {
        if append_pins(&mut self.cfg.pins, paths) {
            self.save_cfg();
            self.sync_dock();
        }
    }
}

fn split_drop(files: &[String]) -> (Vec<&str>, Vec<&str>) {
    files.iter().map(String::as_str).partition(|f| can_pin(f))
}

fn append_pins<'a>(pins: &mut Vec<Pin>, paths: impl IntoIterator<Item = &'a str>) -> bool {
    let before = pins.len();
    for f in paths {
        let target = tasks::steady(f);
        if pins.iter().any(|p| p.target.eq_ignore_ascii_case(&target)) { continue; }
        let p = std::path::Path::new(f);
        let name = if p.is_dir() { p.file_name() } else { p.file_stem() };
        let name = name.map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.into());
        pins.push(Pin { name, target: target.into_owned(), ..Default::default() });
    }
    pins.len() != before
}

fn is_app(f: &str) -> bool {
    let Some(ext) = f.as_bytes().last_chunk::<4>() else { return false };
    [b".lnk", b".exe", b".url"].iter().any(|e| ext.eq_ignore_ascii_case(*e))
}
/// 拖着图标经过另一个时：换位置、合成一组，还是再等等
#[derive(PartialEq, Debug)]
enum Aim { Swap, Join, Wait }
/// at：拖着的图标的中心在那个图标上的位置 0..1；right：它在被拖的右边；on：已经亮起合并的框，不容易丢。
/// 不能合的一碰到就换，能合的快要越过去才换
fn aim(at: f32, right: bool, joins: bool, on: bool) -> Aim {
    let past = if right { at } else { 1.0 - at };
    let (lo, hi) = if on { (0.02, 0.95) } else { (0.12, 0.86) };
    if !joins || past > hi { Aim::Swap } else if past > lo { Aim::Join } else { Aim::Wait }
}
/// 分组的图标：浅色底板上最多四个小图标
pub fn tile(g: &Gfx, r: R, pics: &[Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>], op: f32) {
    let q = r.inset(r.w * 0.04);
    let mut c = if g.dark { rgba(0xFFFFFF, 0.18) } else { rgba(0xFFFFFF, 0.55) };
    c.a *= op;
    g.fill(q, q.w * 0.24, c);
    g.stroke(q.inset(0.4), q.w * 0.24, if g.dark { rgba(0xFFFFFF, 0.18) } else { rgba(0, 0.12) }, 0.8);
    let (n, gap) = (q.w * 0.36, q.w * 0.093);
    for (i, p) in pics.iter().take(4).enumerate() {
        let b = R::new(q.x + gap + (i % 2) as f32 * (n + gap), q.y + gap + (i / 2) as f32 * (n + gap), n, n);
        match p { Some(p) => g.image(p, b, op), None => g.fill(b.inset(1.0), n * 0.22, rgba(0x8E8E93, 0.7 * op)) }
    }
}
/// 除应用外，文件夹和网址快捷方式也能固定
pub fn can_pin(f: &str) -> bool { crate::drop::shell_label(f).is_some() || is_app(f) || std::path::Path::new(f).is_dir() }

/// Dock 小组件：封面 / 环形进度 / 图标加文字 / 大字加小字
/// 托盘：和插件一样的深色底，一个向上的箭头，和系统任务栏展开托盘的一样
fn tray_icon(g: &Gfx, r: R) {
    let q = r.inset(r.w * 0.05);
    let rad = q.w * 0.23;
    g.fill(q, rad, rgba(0x1C1C1E, 0.94));
    g.stroke(q.inset(0.5), rad, rgba(0xFFFFFF, 0.16), 1.0);
    g.glyph(0xE70E, q, q.h * 0.40, rgba(0xFFFFFF, 1.0));
}
pub(crate) fn widget(g: &Gfx, r: R, p: &plugin::Plugin, cover: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>, custom: Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap>) {
    let bar = p.ext.dock_line.as_ref().unwrap_or(&p.bar);
    let sub = if p.ext.dock_line.is_some() { &p.ext.dock_sub } else { &p.sub };
    let q = r.inset(r.w * 0.05);
    let rad = q.w * 0.23;
    if p.cover {
        if let Some(b) = cover { g.image_round(b, q, rad); return g.stroke(q.inset(0.5), rad, rgba(0xFFFFFF, 0.25), 1.0); }
    }
    // 自选图标替换静态图形。实时封面优先，保留文字、进度环等数据。
    if let Some(b) = custom.filter(|_| bar.text.is_empty() && sub.is_empty() && bar.value.is_none()) {
        return g.image(b, r, 1.0);
    }
    let background = custom.filter(|_| bar.value.is_some() || !sub.is_empty());
    if let Some(b) = background { g.image_round(b, q, rad); }
    g.fill(q, rad, rgba(0x1C1C1E, if background.is_some() { 0.52 } else { 0.94 }));
    g.stroke(q.inset(0.5), rad, rgba(0xFFFFFF, 0.16), 1.0);
    let white = rgba(0xFFFFFF, 1.0);
    let c = bar.color.map(|c| rgba(c, 1.0)).unwrap_or(g.accent);
    let (t, cx, cy) = (&bar.text, q.x + q.w / 2.0, q.y + q.h / 2.0);
    // 文字按宽度缩小，保证放得下
    let fit = |s: &str, size: f32, w: f32| { let tw = g.width(s, 20.0, true) * size / 20.0; if tw > w { size * w / tw } else { size } };
    if let Some(v) = bar.value {
        let c = if bar.color.is_none() && v >= 85 { rgba(0xFF453A, 1.0) } else { c };
        let (rr, w) = (q.w * 0.37, q.w * 0.085);
        g.ring(cx, cy, rr, w, 1.0, rgba(0x3A3A3C, 1.0));
        g.ring(cx, cy, rr, w, v as f32 / 100.0, c);
        g.text(t, q, fit(t, q.h * 0.25, q.w * 0.56), true, Al::C, white);
    } else if !sub.is_empty() {
        g.text(&sub, R::new(q.x, q.y + q.h * 0.10, q.w, q.h * 0.30), fit(&sub, q.h * 0.20, q.w * 0.88), true, Al::C, c);
        g.text(t, R::new(q.x, q.y + q.h * 0.38, q.w, q.h * 0.46), fit(t, q.h * 0.36, q.w * 0.88), true, Al::C, white);
    } else {
        let ic = if bar.icon != 0 { bar.icon } else if p.cover { 0xE8D6 } else { 0xEA86 };
        if t.is_empty() { return g.glyph(ic, q, q.h * 0.44, white); }
        if let Some(b) = custom {
            g.image(b, R::new(q.x + q.w * 0.29, q.y + q.h * 0.08, q.w * 0.42, q.h * 0.42), 1.0);
        } else {
            g.glyph(ic, R::new(q.x, q.y + q.h * 0.10, q.w, q.h * 0.42), q.h * 0.30, c);
        }
        g.text(t, R::new(q.x, q.y + q.h * 0.52, q.w, q.h * 0.36), fit(t, q.h * 0.23, q.w * 0.86), true, Al::C, white);
    }
}

/// DeskGlaze 的标志：渐变底上一块玻璃和三个圆角图标，与系统的灰色齿轮区分开
pub fn prefs_icon(g: &Gfx, r: R) {
    let q = r.inset(r.w * 0.05);
    let rad = q.w * 0.23;
    let n = 14;
    let mix = |t: f32| { let f = |a: f32, b: f32| a + (b - a) * t; C { r: f(0.27, 0.49), g: f(0.75, 0.30), b: f(0.98, 0.96), a: 1.0 } };
    // 逐条画出上下渐变，每条都是完整圆角方块的一段
    for i in 0..n {
        let h = q.h / n as f32;
        g.clip(Some(R::new(q.x, q.y + h * i as f32, q.w, h + 0.5)));
        g.fill(q, rad, mix(i as f32 / (n - 1) as f32));
        g.clip(None);
    }
    let u = q.w / 100.0;
    let p = R::new(q.x + 14.0 * u, q.y + 47.0 * u, 72.0 * u, 34.0 * u);
    g.fill(p, 11.0 * u, rgba(0xFFFFFF, 0.36));
    g.stroke(p.inset(0.4), 11.0 * u, rgba(0xFFFFFF, 0.85), (1.6 * u).max(0.6));
    for i in 0..3 { g.fill(R::new(p.x + (7.0 + i as f32 * 20.5) * u, p.y + 8.0 * u, 17.0 * u, 17.0 * u), 5.0 * u, rgba(0xFFFFFF, 1.0)); }
    g.fill(R::new(q.x + 14.0 * u, q.y + 20.0 * u, 72.0 * u, 11.0 * u), 5.5 * u, rgba(0xFFFFFF, 0.55));
}

pub fn apps_icon(g: &Gfx, r: R) {
    let q = r.inset(r.w * 0.06);
    g.fill(q, q.w * 0.23, rgba(0xDADDE3, 1.0));
    g.fill(R::new(q.x, q.y, q.w, q.h * 0.5), q.w * 0.23, rgba(0xF1F3F6, 0.7));
    let c = [0xFF5F57, 0xFEBC2E, 0x28C840, 0x0A84FF, 0xBF5AF2, 0xFF9F0A, 0x64D2FF, 0xFF375F, 0x30D158];
    let u = q.w / 13.0;
    for (i, c) in c.iter().enumerate() {
        let (a, b) = ((i % 3) as f32, (i / 3) as f32);
        g.fill(R::new(q.x + u * (2.0 + a * 3.25), q.y + u * (2.0 + b * 3.25), u * 2.5, u * 2.5), u * 0.7, rgba(*c, 1.0));
    }
}

fn numbered(items: &[Item]) -> impl Iterator<Item = (usize, &Item)> {
    items.iter().enumerate().filter(|(_, it)| matches!(it.k, K::App | K::Group))
}

// 激活后系统会重排窗口。连按期间沿用最初的顺序，避免三个窗口只能来回切两个。
fn cycle_number(wins: &[isize], fg: isize, mru: &[isize], prev: Option<(Vec<isize>, usize)>) -> (Vec<isize>, usize) {
    if let Some((v, k)) = prev.filter(|(v, _)| v.len() == wins.len() && v.iter().all(|h| wins.contains(h))) {
        return (v, (k + 1) % wins.len());
    }
    let k = wins.iter().position(|h| *h == fg).map(|k| (k + 1) % wins.len())
        .or_else(|| mru.iter().find_map(|h| wins.iter().position(|w| w == h))).unwrap_or(0);
    (wins.to_vec(), k)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn separator_width_changes_spacing_without_resizing_icons() {
        let mut c = Opts::default();
        let icon = Dock::size(K::App, &c);
        assert_eq!(Dock::size(K::Sep, &c), 13.);
        c.divider_width = 42.;
        assert_eq!(Dock::size(K::Sep, &c), 42.);
        assert_eq!(Dock::size(K::App, &c), icon);
    }

    #[test]
    fn desktop_launcher_tracks_window_and_tray_without_using_the_label() {
        let mut pin = super::groups::app("豆包", "");
        pin.pin_id = "Doubao.ChatApp".into();
        pin.key = r"c:\app\launcher.exe".into();
        let mut w = tasks::Win { key: r"c:\app\doubao.exe".into(), exe: r"C:\app\Doubao.exe".into(), ..Default::default() };
        assert!(pin.matches_window(&w) && pin.matches_tray(&w.exe, ""));
        assert!(!pin.matches_tray(r"C:\apps\NotDoubao.exe", ""));
        w.aumid = "Other".into();
        assert!(!pin.matches_window(&w));
        pin.pin_id = "OTHER".into();
        pin.name = "custom".into();
        assert!(pin.matches_window(&w));
        w.key.push_str("|Profile");
        assert!(!pin.matches_window(&w));
        assert!(!pin.matches_tray("chrome.exe", "Other"));
        assert!(!pin.matches_tray("javaw.exe", "Other"));
    }

    #[test]
    fn numbered_apps_keep_order_during_activation() {
        let mut v = vec![super::groups::app("launcher", ""), super::groups::app("a", ""), super::groups::app("line", ""), super::groups::app("b", "")];
        v[0].k = K::Apps;
        v[2].k = K::Sep;
        assert_eq!(numbered(&v).map(|(i, _)| i).collect::<Vec<_>>(), [1, 3]);
        let a = cycle_number(&[1,2,3], 7, &[7,2], None);
        assert_eq!(a.0[a.1], 2);
        let b = cycle_number(&[2,1,3], 2, &[2,7], Some(a));
        assert_eq!(b.0[b.1], 3);
        let c = cycle_number(&[3,2,1], 3, &[3,2], Some(b));
        assert_eq!(c.0[c.1], 1);
        assert_eq!(cycle_number(&[2], 2, &[], Some(c)), (vec![2], 0));
    }
    #[test]
    fn hosted_apps_are_not_named_after_the_runtime() {
        let it = |key: &str, exe: &str| Item { k: K::App, key: key.into(), name: "FinalShell 4.6.5".into(), target: exe.into(), args: String::new(), cwd: String::new(), icon: String::new(), pinned: false, wins: vec![1], exe: exe.into(), aumid: String::new(), pin_id: String::new(), tray: false, group: String::new(), kids: vec![] };
        let java = "D:\\soft\\finalshell\\jre\\bin\\java.exe";
        assert_eq!(it("java|finalshell.jar", java).names(), ["FinalShell 4.6.5", ""]);
        assert!(!it("python|d:\\a.py", "D:\\py\\python.exe").names().contains(&"python".into()));
        // 直接打开的解释器、网页应用照旧
        assert!(it(&java.to_lowercase(), java).names().contains(&"java".into()));
        assert!(it("c:\\chrome.exe|x_crx_y", "C:\\chrome.exe").names().contains(&"chrome".into()));
    }
    #[test]
    fn overlap() {
        let r = |a, b, c, d| RECT { left: a, top: b, right: c, bottom: d };
        let d = r(900, 1500, 1500, 1600);
        assert!(meets(r(-8, -8, 2568, 1608), d) && meets(r(1000, 800, 1400, 1530), d));
        // 并排在旁边、在上方、只有隐形边框擦到的都不算
        assert!(!meets(r(0, 800, 908, 1600), d) && !meets(r(1000, 100, 1400, 1501), d));
        // 主屏顶栏，150% 缩放：副屏在左边、在上边，最大化或贴边的窗口伸过来 12 像素都不算
        let bar = r(0, 0, 2560, 45);
        let left = r(-1932, -12, 12, 1092);
        let above = r(-12, -1092, 2572, 12);
        assert!(meets(left, bar) && meets(above, bar));
        for w in [left, above] { assert!(!presses(w, bar, || true, || false, || w)); }
        assert!(!presses(left, bar, || false, || false, || r(-1920, 0, 0, 1080)) && !presses(above, bar, || false, || false, || r(0, -1080, 2560, 0)));
        // 本屏最大化的、横跨两块屏真的压住的照样算
        assert!(presses(r(-12, -12, 2572, 1612), bar, || true, || true, || bar));
        assert!(presses(r(-1000, 10, 312, 900), bar, || false, || false, || r(-990, 10, 300, 890)));
        // 副屏在下边时，底边的栏也一样
        let low = r(0, 1555, 2560, 1600);
        let below = r(-12, 1588, 2572, 2692);
        assert!(meets(below, low) && !presses(below, low, || true, || false, || below) && !presses(below, low, || false, || false, || r(0, 1600, 2560, 2680)));
    }
    #[test]
    fn badge_leaves_no_trace() {
        // 底下是每个像素都不同的画面，一处角标在中间，一处有一半伸出窗口
        let size = (40, 30);
        let back: Vec<u8> = (0..40 * 30).flat_map(|i: i32| [i as u8, (i * 3) as u8, (i * 7) as u8, 255]).collect();
        let pic = |size: u32, c: [u8; 4]| tray::Pic { rev: c[3] as u64 + 1, size, px: c.repeat((size * size) as usize), at: Instant::now() };
        for at in [(8, 6, 21), (30, 20, 21), (-5, -4, 13), (60, 60, 9)] {
            let mut px = back.clone();
            let mut p = Spot::new(&mut px, size, 1, at, &pic(16, [0, 0, 200, 255]));
            assert_eq!(px == back, at.0 == 60);
            // 换了好几张，再换成全透明的：和没画过一样
            for c in [[0, 90, 0, 90], [9, 9, 9, 255]] { p.turn(&mut px, size, &pic(32, c)); }
            let q = pic(16, [0; 4]);
            p.turn(&mut px, size, &q);
            assert!(px == back && p.rev == q.rev, "{at:?}");
        }
    }
    #[test]
    fn poke_sways_and_settles() {
        let v: Vec<f32> = (0..=100).map(|i| sway(SWAY * i as f32 / 100.0)).collect();
        assert!((v.iter().copied().fold(0.0, f32::max) - 1.0).abs() < 0.02 && v.iter().all(|x| *x > -0.6));
        assert!(v[0] == 0.0 && v[100] == 0.0 && v[99].abs() < 0.01 && sway(9.0) == 0.0);
        // 提前停下时剩的幅度确实看不出来；拨得越轻停得越早
        for (by, scale) in [(3.0, 1.0), (14.0, 1.5), (40.0, 2.0)] {
            let end = (0..=900).map(|i| i as f32 / 1000.0).find(|t| !swaying((0.0, -by), *t, scale)).unwrap();
            assert!((0..=900).map(|i| i as f32 / 1000.0).filter(|t| *t >= end).all(|t| sway(t).abs() * by * scale <= SWAY_END + 0.01), "{by} {end}");
            assert!(end > 0.3);
        }
        assert!(swaying((0.0, -3.0), 0.4, 2.0) && !swaying((0.0, -3.0), 0.6, 1.0) && !swaying((0.0, 0.0), 0.0, 1.0));
        // 叠几下、拨得再狠也有个限度
        let far = swayed([((900.0, -900.0), 0.08), ((900.0, -900.0), 0.08)].into_iter(), 50.0);
        assert_eq!((far, swayed([((0.0, 900.0), 0.08)].into_iter(), 50.0).1), ((20.0, -20.0), 5.0));
        // 朝屏幕里拨，在哪条边都是离开那条边：内部一律是往上
        assert_eq!((turn_in(0, (0.0, -9.0)).1, turn_in(1, (9.0, 0.0)).1, turn_in(2, (-9.0, 0.0)).1), (-9.0, -9.0, -9.0));
        // 和落笔时的转法对得上
        for pos in 0..4 {
            let (a, by) = (R::new(40.0, 30.0, 10.0, 10.0), turn_in(pos, (3.0, 5.0)));
            let (p, q) = (Dock::out(pos, 100.0, a), Dock::out(pos, 100.0, R { x: a.x + by.0, y: a.y + by.1, ..a }));
            assert_eq!((q.x - p.x, q.y - p.y), (3.0, 5.0));
        }
        assert!(tag_of("甲") == tag_of("甲") && tag_of("甲") != tag_of("乙"));
    }
    #[test]
    fn top_dock_grows_up_until_the_screen_edge() {
        let rect = |pos, margin: f32, size, slide: f32| {
            let py = 180.0 - margin - 64.0 + slide;
            Dock::out(pos, 180.0, R::new(0.0, Dock::icon_y(pos, py, 64.0, FOOT, size, 180.0 + slide), size, size))
        };
        let small = rect(3, 26.0, 48.0, 0.0);
        let large = rect(3, 26.0, 74.0, 0.0);
        assert_eq!(small.y + small.h, large.y + large.h);
        assert!(large.y < small.y);
        assert_eq!(rect(3, 0.0, 96.0, 0.0).y, 0.0);
        let plate = R::new(0., 90., 200., 64.);
        let grown = Dock::out(3, 180., large);
        assert_eq!(hit_at(&[grown], |_| false, plate, 48., 6., 10., 170.), Some(0));
        assert_eq!(hit_at(&[grown], |_| false, plate, 48., 6., 10., 179.), None);
        assert_eq!(rect(3, 0.0, 96.0, 12.0).y, -12.0);
        assert_eq!(rect(0, 4.0, 74.0, 0.0).y, 180.0 - 4.0 - FOOT - 74.0);
    }
    #[test]
    fn magnification_tracks_across_refresh_rates() {
        for hz in [60, 120, 144, 240] {
            let dt = 1.0 / hz as f32;
            // 第一帧只按一个短步起动，不能把之前闲置的时间也算进去。
            let mut x = amplify(0.0, 1.0, 1.0, 1.0);
            assert!(x > 0.0 && x < 0.25);
            for _ in 0..(hz / 12) { x = amplify(x, 1.0, dt, 1.0); }
            assert!(x > 0.9 && x < 1.0);
            let back = amplify(x, 0.0, dt, 1.0);
            assert!(back > 0.0 && back < x && amplify(back, 1.0, dt, 1.0) > back);
            assert!(amplify(back, 1.0, dt, 0.5) < amplify(back, 1.0, dt, 2.0));
            for _ in 0..(hz / 3) { x = amplify(x, 0.0, dt, 1.0); }
            assert_eq!(x, 0.0);
        }
    }
    #[test]
    fn magnify_keeps_point_under_mouse() {
        let s = [54.0; 8];
        for mx in [0.0, 27.0, 100.0, 216.0, 431.0] {
            let (k, off) = magnify(&s, mx, 1.0, 1.6, 134.0);
            // 连续积分下，鼠标基准点映射后应保持不动；线性估算误差也极小
            let exact = off + mx + 0.6 * (bell_int(0.0, 134.0) - bell_int(-mx, 134.0));
            assert!((exact - mx).abs() < 0.001, "{mx}: {exact}");
            let (mut x, mut a, mut hit) = (0.0, off, None);
            for (i, z) in s.iter().enumerate() {
                if mx >= x && mx < x + z { hit = Some(a + (mx - x) * k[i]); }
                x += z;
                a += z * k[i];
            }
            assert!((hit.unwrap() - mx).abs() < 1.0, "{mx}");
        }
        let (k, off) = magnify(&s, 100.0, 0.0, 1.6, 134.0);
        assert!(k.iter().all(|k| *k == 1.0) && off.abs() < 0.001);
    }
    #[test]
    fn magnify_plate_is_stable_across_sweep() {
        let sep = Dock::size(K::Sep, &Opts::default());
        let sizes = vec![54.0, 54.0, 54.0, 54.0, 54.0, sep, 54.0, 54.0, 54.0, 54.0, sep, 54.0];
        let base: f32 = sizes.iter().sum();
        let rng = 48.0 * 2.8;
        let extra = magnify_extra(&sizes, 1.6, rng);
        // 处于中间区间 [rng, base - rng] 时，左右边界和总宽应零波纹（严格恒定）
        let mut mid_ref = None;
        for step in 0..=200 {
            let mx = base * step as f32 / 200.0;
            let (ks, off) = magnify(&sizes, mx, 1.0, 1.6, rng);
            let total: f32 = sizes.iter().zip(&ks).map(|(s, k)| s * k).sum();
            assert!(total <= base + extra + 0.001, "mx={mx} total={total}");
            if mx >= rng && mx <= base - rng {
                let cur = (off, off + total, total);
                match mid_ref {
                    None => mid_ref = Some(cur),
                    Some(r) => {
                        assert!((cur.0 - r.0).abs() < 0.001 && (cur.1 - r.1).abs() < 0.001 && (cur.2 - r.2).abs() < 0.001, "mx={mx} cur={cur:?} ref={r:?}");
                    }
                }
            }
        }
        for sizes in [vec![54.0; 10], sizes, vec![54.0, 54.0]] {
            let base: f32 = sizes.iter().sum();
            let extra = magnify_extra(&sizes, 1.6, rng);
            let half = (base + 2.0 * PAD) / 2.0;
            let left = (1200.0 - base) / 2.0;
            let (pl, pr) = plate_span(1200.0, left, base, half, extra, 1, 0.0, 1200.0);
            for step in 0..=200 {
                let mx = base * step as f32 / 200.0;
                let (ks, _) = magnify(&sizes, mx, 1.0, 1.6, rng);
                let total: f32 = sizes.iter().zip(&ks).map(|(s, k)| s * k).sum();
                assert!(total <= pr - pl - 2.0 * PAD + 0.001, "mx={mx} total={total} inner={}", pr - pl - 2.0 * PAD);
                assert_eq!(plate_span(1200.0, left, base, half, extra, 1, 0.0, 1200.0), (pl, pr));
            }
        }
        assert_eq!(magnify_extra(&[54.0; 5], 1.0, 134.0), 0.0);
    }
    #[test]
    fn order_across_desktops() {
        let s = |v: &[&str]| v.iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let was = s(&["a", "x", "c"]);
        // 另一个桌面上只有 x：别的留在原位，切回来还是原来的先后
        assert_eq!(keep_order(&was, &["x"]), was);
        assert_eq!(keep_order(&was, &[]), was);
        // 都列着时照拖动后的来
        assert_eq!(keep_order(&was, &["c", "a", "x"]), s(&["c", "a", "x"]));
        // 只在看得见的几个之间拖动：看不见的位置不变
        assert_eq!(keep_order(&s(&["a", "x", "c", "y"]), &["y", "x"]), s(&["a", "y", "c", "x"]));
        // 新出现的排在后面；两个固定项指向同一个程序时也不丢
        assert_eq!(keep_order(&was, &["x", "n"]), s(&["a", "x", "c", "n"]));
        assert_eq!(keep_order(&s(&["p", "a"]), &["p", "p", "a"]), s(&["p", "p", "a"]));
    }
    #[test]
    fn titles() {
        assert_eq!(unread("(12) 收件箱").as_deref(), Some("12"));
        assert_eq!(unread("(99+) Chat").as_deref(), Some("99+"));
        assert_eq!(unread("(草稿) a"), None);
        assert_eq!(unread("报告 (2)"), None);
    }
    #[test]
    fn sensor_within_the_plate() {
        let d = RECT { left: 700, top: 1360, right: 1200, bottom: 1440 };
        assert_eq!(sensor_at(d, 0, 3), (701, 1437, 498, 3));
        assert_eq!((sensor_thick(1.0), sensor_thick(1.25), sensor_thick(2.0)), (6, 8, 12));
        let (x, y, w, h) = sensor_at(d, 0, sensor_thick(1.25));
        assert_eq!((x, y, w, h), (701, 1432, 498, 8));
        assert!(x >= d.left && x + w <= d.right && y >= d.top && y + h <= d.bottom);
        let d = RECT { left: 0, top: 300, right: 80, bottom: 900 };
        assert_eq!((sensor_at(d, 1, 3), sensor_at(d, 2, 3)), ((0, 301, 3, 598), (77, 301, 3, 598)));
        let (l, r) = (sensor_at(d, 1, sensor_thick(1.25)), sensor_at(d, 2, sensor_thick(1.25)));
        assert_eq!((l, r), ((0, 301, 8, 598), (72, 301, 8, 598)));
    }
    #[test]
    fn sensor_to_dock_matches_drawn_edge_in_all_directions() {
        let (scale, h) = (1.25, 144.0);
        let plate = R::new(90.0, 73.0, 520.0, 64.0);
        for pos in 0..=3 {
            let (w, height) = if matches!(pos, 0 | 3) { (875, 180) } else { (180, 875) };
            let surf = RECT { left: -1920, top: -900, right: -1920 + w, bottom: -900 + height };
            let area = if matches!(pos, 0 | 3) { RECT { left: surf.left + 113, right: surf.left + 762, ..surf } }
                else { RECT { top: surf.top + 113, bottom: surf.top + 762, ..surf } };
            let (x, y, sw, sh) = sensor_at(area, pos, sensor_thick(scale));
            let edge = Dock::out(pos, h, R::new(plate.x, h - 8.0 / scale, plate.w, 8.0 / scale));
            for (sx, sy) in [(0, 0), (sw - 1, sh - 1)] {
                let (dx, dy) = (x + sx - surf.left, y + sy - surf.top);
                let (along, across) = Dock::point(pos, w, height, scale, dx, dy);
                assert!(edge.has((dx as f32 + 0.5) / scale, (dy as f32 + 0.5) / scale));
                assert!((plate.x..plate.x + plate.w).contains(&along));
                assert_eq!(along, if sx == 0 { 114.0 } else { 760.0 } / scale);
                assert!((h - 8.0 / scale..=h).contains(&across));
                assert!(over_range(plate, &[], 48.0, 700.0, h, 0.0, false, along, across));
            }
            // 向屏幕内侧走 40 物理像素，左右两侧都映射到同一逻辑深度。
            let (dx, dy) = [(250, 140), (40, 250), (140, 250), (250, 40)][pos as usize];
            assert_eq!(Dock::point(pos, w, height, scale, dx, dy), (200.0, 112.0));
            assert!(Dock::out(pos, h, plate).has(dx as f32 / scale, dy as f32 / scale));
        }
    }
    #[test]
    fn dock_gap_holds_only_until_the_cursor_leaves() {
        let plate = R::new(90.0, 73.0, 520.0, 64.0);
        let over = |x, y| over_range(plate, &[], 48.0, 700.0, 144.0, 0.0, false, x, y);
        assert!(over(200.0, 143.0) && over(200.0, 144.0));
        assert!(!over(65.0, 143.0) && !over(634.0, 143.0));
        assert!(!over(200.0, 72.0));
    }
    #[test]
    fn floating_dock_keeps_visible_icons_clickable_on_every_edge() {
        for pos in 0..4 {
            for scale in [1., 1.25, 1.5, 2.] {
                for (icon, margin, extra) in [(48., 6., 0.), (24., 40., 40.), (80., 0., 12.)] {
                    let mut c = Opts { dock_pos: pos, icon, margin, dock_h: extra, dock_float: true, autohide: false, ..Default::default() };
                    assert_eq!(Dock::rest_hide(&c, icon), 0.);
                    let (w, h) = (300., 250.);
                    let ph = Dock::plate_h(&c);
                    for pct in [30., 50., 80.] {
                        c.dock_visible = pct;
                        let hide = Dock::rest_hide(&c, icon);
                        assert!(hide > 0. && hide < 0.98);
                        let (py, slide) = Dock::slide_at(&c, h, scale, hide);
                        assert!(h - py >= ph * pct / 100. - 0.51 / scale);
                        let y = Dock::icon_y(pos, py, ph, FOOT + extra / 2., icon, h + slide);
                        assert!(y < h - 5.);
                        let r = R::new(100., y, icon, icon);
                        let point = Dock::out(pos, h, R::new(r.x + icon / 2., y + 3., 0., 0.));
                        let (ww, hh) = if matches!(pos, 0 | 3) { (w,h) } else { (h,w) };
                        let (x,y) = Dock::point(pos, (ww*scale) as i32, (hh*scale) as i32, scale, (point.x*scale) as i32, (point.y*scale) as i32);
                        assert_eq!(hit_at(&[r], |_| false, R::new(90., py, 120., ph), icon, c.gap, x, y), Some(0));
                    }
                    c.autohide = true;
                    assert_eq!(Dock::rest_hide(&c, icon), 0.);
                    (c.autohide,c.dock_float) = (false,false);
                    assert_eq!(Dock::rest_hide(&c, icon), 0.);
                }
            }
        }
    }

    #[test]
    fn dock_slide_excludes_label_canvas_and_preserves_the_raised_spot() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0] {
            for pos in 0..=3 {
                for (icon, mag, margin, extra) in [(24., 1., 0., 0.), (48., 1.6, 7., 0.), (80., 2.2, 40., 40.)] {
                    let c = Opts { icon, mag_scale: mag, margin, dock_h: extra, dock_pos: pos, ..Default::default() };
                    let depth = Dock::plate_h(&c) + c.margin;
                    for tip in [20., 44., 250.] {
                        let h = ((depth + icon * (mag - 1.) + tip) * scale).round() / scale;
                        let (home, offset) = Dock::slide_at(&c, h, scale, 0.);
                        assert_eq!(offset, 0.);
                        assert!(((h - home) - depth).abs() <= 0.51 / scale);
                        let (hidden, travel) = Dock::slide_at(&c, h, scale, 1.);
                        assert!(hidden > h && (travel - depth - 4.).abs() <= 0.51 / scale);
                        // 120 Hz 唤出的第一步即使有侧边长标签，底板也应该已经进入屏幕。
                        let start = (-0.008_f32 / 0.05).exp();
                        assert!(Dock::slide_at(&c, h, scale, start).0 < h);
                        let mut last = home;
                        for hide in [0., 0.15, 0.5, 0.9, 1.] {
                            let (py, slide) = Dock::slide_at(&c, h, scale, hide);
                            assert!(py >= last && py <= hidden);
                            last = py;
                            let rect = |top| Dock::out(pos, h, R::new(35., top + PAD, icon, icon));
                            let (q, target) = (rect(py - slide), rect(home));
                            assert!((q.x - target.x).abs() < 0.001 && (q.y - target.y).abs() < 0.001);
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn cursor_over_allows_target_area_while_rising() {
        let (w, h, icon) = (700.0, 144.0, 48.0);
        let c = Opts { icon, margin: 7., dock_h: 0., ..Default::default() };
        let (py, slide) = Dock::slide_at(&c, h, 1.0, 0.96);
        let plate = R::new(90.0, py, 520.0, 64.0);
        let rects = [R::new(100.0, py + 8.0, 48.0, 48.0)];
        // 尚未滑出屏幕时，光标触底回弹到目标区 y=100 仍应保持唤醒，不能点到隐藏的图标。
        assert!(py > h && over_range(plate, &rects, icon, w, h, slide, true, 350.0, 100.0));
        assert_eq!(hit_at(&rects, |_| false, plate, icon, 6., 120., 100.), None);
        // 移到目标底板上方（屏幕中央）或左右边界外则返回 false，正常收起
        assert!(!over_range(plate, &rects, icon, w, h, slide, true, 350.0, 50.0));
        assert!(!over_range(plate, &rects, icon, w, h, slide, true, 10.0, 100.0));
        // 非唤醒态（正在收起）不享受滑出宽限
        assert!(!over_range(plate, &rects, icon, w, h, slide, false, 350.0, 100.0));
    }
    #[test]
    fn stays_a_while_after_mouse_leaves() {
        let (t, w) = (Instant::now(), Duration::from_millis(400));
        let ms = |n| t + Duration::from_millis(n);
        let stay = Some(t + w);
        // 没在等；还没到时间；到时间了
        assert_eq!(stay_next(None, t, false, true, w), None);
        assert_eq!(stay_next(stay, ms(399), false, false, w), stay);
        assert_eq!(stay_next(stay, ms(400), false, false, w), None);
        // 停在 Dock 下方的空隙里：一直不收；回到图标上：交还给 mouse
        assert_eq!(stay_next(stay, ms(900), false, true, w), Some(ms(1300)));
        assert_eq!(stay_next(stay, ms(100), true, true, w), None);
    }
    #[test]
    fn overlay_badge_skips_browser_profiles() {
        // 浏览器普通窗口的 SetOverlayIcon 是账号/配置文件头像，不误画成未读红点
        assert!(!overlay_is_badge(r"C:\Program Files\Google\Chrome\Application\chrome.exe", "Chrome"));
        assert!(!overlay_is_badge(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", "MSEdge.UserData.Profile1"));
        assert!(!overlay_is_badge(r"C:\Program Files\Mozilla Firefox\firefox.exe", ""));
        assert!(!overlay_is_badge("Brave.EXE", ""));
        // 通过浏览器安装的 PWA（AUMID 含 ._crx_）仍保留 setAppBadge 红点
        assert!(overlay_is_badge(r"C:\Program Files\Google\Chrome\Application\chrome.exe", "Chrome._crx_hnpfjngllnobngcgfapefoaidbinmjnm"));
        assert!(overlay_is_badge(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe", "MSEdge._CRX_abcdef"));
        // 聊天/办公等常规应用继续保留叠加角标红点
        assert!(overlay_is_badge(r"C:\Users\demo\AppData\Local\Discord\Discord.exe", ""));
        assert!(overlay_is_badge(r"C:\Program Files\Tencent\WeChat\WeChat.exe", ""));
        assert!(overlay_is_badge("", ""));
    }
    #[test]
    fn tray_retry_requires_same_hidden_target_and_foreground() {
        let mut wake = TrayWake { key: "app".into(), icon: (123, 8), foreground: HWND::default(), started: Instant::now() };
        assert!(wake.retry(Some(wake.icon), wake.foreground, false));
        assert!(!wake.retry(Some(wake.icon), wake.foreground, true));
        assert!(!wake.retry(Some((123, 9)), wake.foreground, false));
        assert!(!wake.retry(None, wake.foreground, false));
        assert!(!wake.retry(Some(wake.icon), tasks::hw(10), false));
        wake.started -= Duration::from_secs(2);
        assert!(!wake.retry(Some(wake.icon), wake.foreground, false));
    }
    #[test]
    fn everything_reopens_through_its_pin() {
        let mut it = super::groups::app(r"c:\tools\everything.exe", "");
        it.target = r"D:\Shortcuts\Search.lnk".into();
        it.tray = true;
        let click = |it: &Item, prev| decide_click(it.wins.len(), false, it.tray && it.use_tray_click(), false, true, 0, prev);
        assert_eq!(click(&it, None), ClickAct::Launch);
        it.exe = r"C:\Tools\Everything64.EXE".into();
        assert_eq!(click(&it, Some((ClickKind::Launch, 100))), ClickAct::Ignore);
        it.wins.push(42);
        assert_eq!(click(&it, None), ClickAct::Show);
        it.wins.clear();
        it.exe = r"C:\Everything\MyEverything.exe".into();
        assert_eq!(click(&it, None), ClickAct::TrayWake);
    }
    #[test]
    fn user_dividers_share_pin_order_only() {
        let mut pins = vec!["a", "b", "c"].into_iter().map(|t| Pin { target: t.into(), ..Default::default() }).collect();
        assert!(insert_divider(&mut pins, "a", "", ""));
        assert!(!insert_divider(&mut pins, "a", "", ""));
        assert!(insert_divider(&mut pins, "b", "", ""));
        assert_ne!(pins[1].target, pins[3].target);
        let mut cfg = crate::config::Config::parse("dock_pos=3");
        cfg.pins = pins.clone();
        cfg.group_put("Desktop", crate::drop::PC);
        cfg.group_put("Desktop", crate::drop::BIN);
        let loaded = crate::config::Config::parse(&cfg.text());
        assert_eq!(loaded.dock_pos, 3);
        assert_eq!(loaded.pins, pins);
        assert_eq!(loaded.groups, cfg.groups);
        let mut line = super::groups::app("sep", "");
        line.k = K::Sep;
        line.target.clear();
        let app = super::groups::app("app", "");
        assert!(!line.saved() && !app.can_shift_to(&line));
        line.target = pins[1].target.clone();
        assert!(line.saved() && app.can_shift_to(&line));
        assert!(!joins(&app, &line));
        let group = Item::pack(vec![super::groups::app("a", "1"), super::groups::app("b", "1")]);
        assert!(group.can_shift_to(&line));
        assert!(!line.can_shift_to(&app));
    }
    #[test]
    fn browser_tray_is_not_a_window() {
        let mut it = super::groups::app(r"c:\browser\chrome.exe", "");
        it.tray = true;
        assert!(!it.use_tray_click());
        it.exe = r"C:\Browser\CHROME.EXE".into();
        assert!(!it.use_tray_click());
        it.exe = "msedge.exe".into();
        assert!(!it.use_tray_click());
        it.exe = "Weixin.exe".into();
        assert!(it.use_tray_click());
    }
    #[test]
    fn dock_click_tray_and_double_click_guard() {
        let decide_click = |n, act, tray, shift, min, prev| super::decide_click(n, act, tray, shift, min, WAKE_GUARD_MS, prev);
        // 缩进托盘的后台应用：优先唤醒托盘，Shift 仍可强制新开
        assert_eq!(decide_click(0, false, true, false, true, None), ClickAct::TrayWake);
        assert_eq!(decide_click(0, false, true, true, true, Some((ClickKind::Tray, 100))), ClickAct::Launch);
        // 双击托盘应用：窗口还没出来前忽略第 2 下，防止反复切换显示/隐藏；窗口已秒开则不立刻最小化
        assert_eq!(decide_click(0, false, true, false, true, Some((ClickKind::Tray, 200))), ClickAct::Ignore);
        assert_eq!(decide_click(1, true, true, false, true, Some((ClickKind::Tray, 200))), ClickAct::Ignore);
        assert_eq!(decide_click(0, false, true, false, true, Some((ClickKind::Tray, WAKE_GUARD_MS))), ClickAct::TrayWake);

        // 未运行应用：双击防重入，超时后允许再次启动
        assert_eq!(decide_click(0, false, false, false, true, None), ClickAct::Launch);
        assert_eq!(decide_click(0, false, false, false, true, Some((ClickKind::Launch, 250))), ClickAct::Ignore);
        assert_eq!(decide_click(0, false, false, false, true, Some((ClickKind::Launch, LAUNCH_GUARD_MS))), ClickAct::Launch);
        // 启动极快的应用双击第 2 下时已成前台：不立刻最小化
        assert_eq!(decide_click(1, true, false, false, true, Some((ClickKind::Launch, 250))), ClickAct::Ignore);

        // 后台单窗口：第 1 下唤起，第 2 下在双击间隔内不最小化；超过间隔再点正常最小化
        assert_eq!(decide_click(1, false, false, false, true, None), ClickAct::Show);
        assert_eq!(decide_click(1, true, false, false, true, Some((ClickKind::Wake, 180))), ClickAct::Ignore);
        assert_eq!(decide_click(1, false, false, false, true, Some((ClickKind::Wake, 180))), ClickAct::Ignore);
        assert_eq!(decide_click(1, true, false, false, true, Some((ClickKind::Wake, WAKE_GUARD_MS))), ClickAct::Min);

        // 前台单窗口双击：第 1 下最小化后，500ms 内无论动画中还是已最小化都吸收第 2 下，超过间隔再点正常还原
        assert_eq!(decide_click(1, true, false, false, true, Some((ClickKind::Min, 150))), ClickAct::Ignore);
        assert_eq!(decide_click(1, false, false, false, true, Some((ClickKind::Min, 250))), ClickAct::Ignore);
        assert_eq!(decide_click(1, false, false, false, true, Some((ClickKind::Min, WAKE_GUARD_MS))), ClickAct::Show);
        assert_eq!(decide_click(1, true, false, false, false, None), ClickAct::Ignore);

        // 多窗口应用：刚从后台双击唤起时留在最近窗口；已激活时连续点击畅通轮切
        assert_eq!(decide_click(3, true, false, false, true, Some((ClickKind::Wake, 180))), ClickAct::Ignore);
        assert_eq!(decide_click(3, true, false, false, true, None), ClickAct::Cycle);

        // 冷启动补拉前台：超时前、窗口压在后台且用户未切换别的应用时拉起
        assert!(should_focus_launched("weixin.exe", 1200, 10, 10, "weixin.exe", 20));
        assert!(!should_focus_launched("weixin.exe", 1200, 10, 20, "weixin.exe", 20));
        assert!(!should_focus_launched("weixin.exe", 1200, 10, 30, "weixin.exe", 20));
        assert!(!should_focus_launched("weixin.exe", LAUNCH_FOCUS_MS, 10, 10, "weixin.exe", 20));
        assert!(!should_focus_launched("weixin.exe", 1200, 10, 10, "qq.exe", 20));
    }
    #[test]
    fn click_gap_is_adjustable() {
        let go = |n, act, tray, gap, kind, ms| decide_click(n, act, tray, false, true, gap, Some((kind, ms)));
        // 间隔调短：过了就算，没过照样不算
        assert_eq!(go(1, true, false, 200, ClickKind::Wake, 300), ClickAct::Min);
        assert_eq!(go(1, true, false, 200, ClickKind::Wake, 150), ClickAct::Ignore);
        assert_eq!(go(1, false, false, 200, ClickKind::Min, 300), ClickAct::Show);
        // 调到 0：每次点击都算
        assert_eq!(go(1, true, false, 0, ClickKind::Wake, 0), ClickAct::Min);
        assert_eq!(go(1, false, false, 0, ClickKind::Min, 0), ClickAct::Show);
        assert_eq!(go(3, true, false, 0, ClickKind::Wake, 0), ClickAct::Cycle);
        // 启动、唤醒托盘的保护不变
        assert_eq!(go(0, false, false, 0, ClickKind::Launch, 250), ClickAct::Ignore);
        assert_eq!(go(1, true, false, 0, ClickKind::Launch, 250), ClickAct::Ignore);
        assert_eq!(go(0, false, true, 0, ClickKind::Tray, 250), ClickAct::Ignore);
        assert_eq!(go(1, true, false, 0, ClickKind::Tray, 250), ClickAct::Ignore);
        assert_eq!(go(1, false, false, 0, ClickKind::Tray, 250), ClickAct::Ignore);
    }
    #[test]
    fn hover_preview_blocks_repop_after_click_until_moved() {
        let mute = Some(("chrome.exe", (1200, 1410)));
        assert!(!should_clear_mute(mute, Some("chrome.exe"), (1200, 1410), true));
        assert!(!should_clear_mute(mute, Some("chrome.exe"), (1225, 1408), true));
        assert!(!should_clear_mute(mute, Some("explorer.exe"), (1203, 1412), true));
        assert!(should_clear_mute(mute, Some("explorer.exe"), (1240, 1410), true));
        assert!(should_clear_mute(mute, None, (1200, 1390), true));
        assert!(should_clear_mute(mute, None, (1200, 1300), false));

        // 点击静默中：即使未武装也不允许重弹
        assert_eq!(hover_move_act(None, Some(1), true, true, false, false, false, false, true, false), HoverAct::Cancel);
        assert_eq!(hover_move_act(Some(1), Some(1), true, true, false, false, false, false, true, false), HoverAct::Cancel);
        assert_eq!(hover_move_act(Some(1), Some(1), true, true, true, true, false, false, true, false), HoverAct::Leave);
        // 离开被点击图标解除静默后立即重新计时
        assert_eq!(hover_move_act(Some(2), Some(2), true, true, false, false, false, false, false, true), HoverAct::Arm);
        // 关键回归：鼠标先落阴影区被放大图标包住导致 was==now 但尚未 armed 时，必须启动计时；已 armed 时微动不重置
        assert_eq!(hover_move_act(Some(1), Some(1), true, true, false, false, false, false, false, false), HoverAct::Arm);
        assert_eq!(hover_move_act(Some(1), Some(1), true, true, false, false, false, true, false, false), HoverAct::None);
        assert_eq!(hover_move_act(None, Some(1), true, true, false, false, false, false, false, false), HoverAct::Arm);
        assert_eq!(hover_move_act(Some(1), Some(2), true, true, false, false, false, true, false, false), HoverAct::Arm);
        assert_eq!(hover_move_act(None, Some(1), false, true, false, false, false, false, false, false), HoverAct::Cancel);
        assert_eq!(hover_move_act(Some(1), None, false, true, false, false, false, true, false, false), HoverAct::Cancel);
        // 预览已打开时：仍在同一应用不动作，换到别的运行中应用（哪怕 was==now）立刻切换，划到无窗口项只触发一次 Leave
        assert_eq!(hover_move_act(Some(1), Some(1), true, true, true, true, false, false, false, false), HoverAct::None);
        assert_eq!(hover_move_act(Some(2), Some(2), true, true, true, false, false, false, false, false), HoverAct::Switch);
        assert_eq!(hover_move_act(Some(1), Some(2), true, true, true, false, false, false, false, false), HoverAct::Switch);
        assert_eq!(hover_move_act(Some(1), None, false, true, true, false, false, false, false, false), HoverAct::Leave);
        assert_eq!(hover_move_act(Some(3), Some(3), false, true, true, false, false, false, false, false), HoverAct::None);
        assert_eq!(hover_move_act(None, Some(1), true, true, false, false, true, false, false, false), HoverAct::Cancel);
        assert_eq!(hover_move_act(None, Some(1), true, false, false, false, false, false, false, false), HoverAct::Cancel);

        // 放大后图标间缩放缝隙无死区，且未放大图标上方透明区不误命中
        let icon = 48.0;
        let gap = 6.0;
        let k = 1.6;
        let cw = (icon + gap) * k; // 86.4
        let sz = icon * k;         // 76.8
        let pad = (cw - sz) / 2.0; // 4.8
        let rects = [
            R::new(100.0 + pad, 51.0, sz, sz),               // 放大图标 0
            R::new(100.0 + cw + pad, 51.0, sz, sz),          // 放大图标 1
            R::new(100.0 + 2.0 * cw, 73.0, 13.0, 64.0),      // 分隔线 2
            R::new(100.0 + 2.0 * cw + 16.0, 80.0, 48.0, 48.0), // 未放大图标 3
        ];
        let sep = [false, false, true, false];
        let is_sep = |i: usize| sep.get(i).copied().unwrap_or(true);
        let plate = R::new(90., 73., 520., 64.);
        // 落在图标 0 与图标 1 正中间的放大缝隙（旧版按 3.0 算这里返回 None）
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 100.0 + cw - 0.5, 90.0), Some(0));
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 100.0 + cw + 0.5, 90.0), Some(1));
        // 分隔线不命中
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 100.0 + 2.0 * cw + 6.0, 90.0), None);
        // 放大图标顶部凸出底板的部分可命中，但未放大图标上方透明区（y=60 < plate_y=73）不误命中
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 140.0, 60.0), Some(0));
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 100.0 + 2.0 * cw + 30.0, 60.0), None);
        assert_eq!(hit_at(&rects, is_sep, plate, icon, gap, 100.0 + 2.0 * cw + 30.0, 85.0), Some(3));
    }

    #[test]
    fn plate_rect_tracks_visibility_and_edges() {
        let bot = RECT { left: 0, top: 928, right: 1920, bottom: 1048 };
        // 底边全宽 Dock（dock_w = 100, margin = 0）：展开时覆盖底板范围，收起时不参与遮挡
        assert_eq!(
            Dock::plate_rect(0, bot, 1.0, R::new(0.0, 56.0, 1920.0, 64.0), false),
            Some(RECT { left: 0, top: 984, right: 1920, bottom: 1048 })
        );
        assert_eq!(Dock::plate_rect(0, bot, 1.0, R::new(0.0, 180.0, 1920.0, 64.0), true), None);
        // 滑出动画末尾底板已越出窗口下沿时不再遮挡
        assert_eq!(Dock::plate_rect(0, bot, 1.0, R::new(0.0, 122.0, 1920.0, 64.0), false), None);
        // 内容宽度 Dock（dock_w = 0）只扣减底板自身宽度；悬空 margin = 8 时留出下方缝隙
        assert_eq!(
            Dock::plate_rect(0, bot, 1.0, R::new(660.0, 48.0, 600.0, 64.0), false),
            Some(RECT { left: 660, top: 976, right: 1260, bottom: 1040 })
        );
        // 左右两侧 Dock 按物理缩放映射
        let left = RECT { left: 0, top: 48, right: 300, bottom: 1080 };
        assert_eq!(
            Dock::plate_rect(1, left, 1.5, R::new(100.0, 128.0, 400.0, 64.0), false),
            Some(RECT { left: 12, top: 198, right: 108, bottom: 798 })
        );
        let right = RECT { left: 1620, top: 48, right: 1920, bottom: 1080 };
        assert_eq!(
            Dock::plate_rect(2, right, 1.5, R::new(100.0, 128.0, 400.0, 64.0), false),
            Some(RECT { left: 1812, top: 198, right: 1908, bottom: 798 })
        );
    }
}

fn note_art_ids<'a>(t: &'a str, source: &'a str) -> ([&'a str; 2], usize) {
    let mut ids = [""; 2];
    let mut len = 0;
    if !t.is_empty() { ids[len] = t; len += 1; }
    if !source.is_empty() && source != t { ids[len] = source; len += 1; }
    (ids, len)
}

fn note_icon_names(n: &crate::notify::Note, t: &str, source: &str, app_exe: String) -> Vec<String> {
    // 代记的名字后面可能带着编号，图标包里没有，去掉再找一遍；也有程序本来就叫这样的名字，所以原样的在前
    let app = if n.is_local() { crate::tray::bare(&n.app) } else { &n.app };
    vec![n.app.clone(), app.to_string(), crate::iconset::prog(t), crate::iconset::prog(source), app_exe]
}

fn note_shell_targets<'a>(t: &'a str, source: &'a str) -> (Option<&'a str>, Option<&'a str>) {
    let primary = (!source.is_empty()).then_some(source);
    let secondary = (source != t && !t.is_empty()).then_some(t);
    (primary, secondary)
}

#[cfg(test)]
mod groups {
    use super::*;
    #[test]
    fn note_pic_keeps_icon_pack_match_when_synthetic_aumid_unresolved() {
        let n = notify::Note { pid: 0, id: 9, app: "DemoTool".into(), aumid: "NotifyIconGeneratedAumid_9999".into(), title: "".into(), body: "".into(), time: 1 };
        let (ids, len) = note_art_ids("", "");
        assert_eq!(len, 0);
        assert!(ids[..len].is_empty());
        assert_eq!(note_shell_targets("", ""), (None, None));
        let names = note_icon_names(&n, "", "", String::new());
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let pack = HashMap::from([("demotool".to_string(), "demo.png".to_string())]);
        assert_eq!(crate::iconset::find(&pack, &[], &refs), Some("demo.png"));

        let (ids, len) = note_art_ids("D:\\Tools\\demo.exe", "D:\\Tools\\demo.exe");
        assert_eq!(&ids[..len], &["D:\\Tools\\demo.exe"]);
        assert_eq!(note_shell_targets("D:\\Tools\\demo.exe", "D:\\Tools\\demo.exe"), (Some("D:\\Tools\\demo.exe"), None));

        let (ids, len) = note_art_ids("", "C:\\Apps\\Weixin.exe");
        assert_eq!(&ids[..len], &["C:\\Apps\\Weixin.exe"]);
        assert_eq!(note_shell_targets("", "C:\\Apps\\Weixin.exe"), (Some("C:\\Apps\\Weixin.exe"), None));
    }

    #[test]
    fn folder_hover_is_independent_of_click_and_window_previews() {
        let folder = Item { target: std::env::temp_dir().to_string_lossy().into_owned(), ..app("folder", "") };
        let mut opts = Opts { previews: false, stack: false, ..Default::default() };
        assert!(folder.previewable(&opts));
        assert!(!Item { pinned: false, ..folder.clone() }.previewable(&opts));
        assert!(!Item { target: r"\\host\share".into(), ..folder.clone() }.previewable(&opts));
        opts.stack_hover = false;
        opts.previews = true;
        assert!(!folder.previewable(&opts));
        assert!(Item { wins: vec![1], ..app("player", "") }.previewable(&opts));
    }

    #[test]
    fn dragging_apps_and_folders_pins_paths_without_passing_them_to_an_app() {
        let d = std::env::temp_dir().join(format!("deskglaze-{}.工具", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let files = [r"C:\My Tools\Tool.EXE", &d.to_string_lossy(), r"C:\编辑器.lnk", r"C:\网站.Url", r"C:\报告.pdf"].map(String::from);
        let (paths, docs) = split_drop(&files);
        assert_eq!(docs, [r"C:\报告.pdf"]);
        let mut pins = vec![];
        assert!(append_pins(&mut pins, paths));
        assert!(!append_pins(&mut pins, [r"c:\my tools\tool.exe", r"C:\编辑器.LNK"]));
        assert_eq!(pins.iter().map(|p| &p.target).collect::<Vec<_>>(), files[..4].iter().collect::<Vec<_>>());
        assert_eq!(pins[1].name, d.file_name().unwrap().to_string_lossy());
        assert_eq!((&*pins[0].name, &*pins[2].name, &*pins[3].name), ("Tool", "编辑器", "网站"));
        std::fs::remove_dir(d).unwrap();
    }

    #[test]
    fn message_bounce_hits_app_or_group_but_not_foreground_or_sibling_pwa() {
        let n = notify::Note { pid: 0, id: 15, app: "微信".into(), aumid: "Tencent.Weixin".into(), title: "".into(), body: "".into(), time: 1 };
        let wx = Item { wins: vec![21], exe: r"C:\Apps\Weixin.exe".into(), ..app("wx", "1") };
        let group = Item::pack(vec![wx, app("other", "1")]);
        assert!(message_target(&group, &n, "", 0));
        assert!(!message_target(&group, &n, "", 21));
        let local = notify::Note { aumid: r"c:\apps\Weixin.exe".into(), ..n.clone() };
        assert!(message_target(&group, &local, "", 0));
        let pwa = Item { exe: "browser.exe".into(), aumid: "app_crx_first".into(), ..app("browser.exe|app_crx_first", "") };
        let mut web = notify::Note { aumid: "app_crx_second".into(), app: "Web".into(), ..n };
        assert!(!message_target(&pwa, &web, "browser.exe", 0));
        web.aumid = "app_crx_first".into();
        assert!(message_target(&pwa, &web, "browser.exe", 0));
    }
    #[test]
    fn message_bounce_settles_in_two_hops_and_respects_settings() {
        let start = Instant::now();
        let b = Bounce::Message(start);
        let mut c = Opts::default();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(b.height(start), 0.0);
        assert!(b.height(at(225)) > b.height(at(675)) && b.height(at(675)) > 0.0);
        assert!(b.height(at(450)) < 0.001 && b.active(&c, at(899)));
        assert!(!b.active(&c, at(900)) && b.height(at(900)) == 0.0);
        c.dnd = true;
        assert!(!b.active(&c, start));
        c.dnd = false;
        c.notify_bounce = false;
        assert!(!b.active(&c, start) && Bounce::Launch(start).active(&c, start));
    }
    pub(super) fn app(n: &str, group: &str) -> Item { Item { k: K::App, key: n.into(), name: n.into(), target: format!("{n}.exe"), args: String::new(), cwd: String::new(), icon: String::new(), pinned: true, wins: vec![], exe: String::new(), aumid: String::new(), pin_id: String::new(), tray: false, group: group.into(), kids: vec![] } }
    fn names(v: &[Item]) -> Vec<String> { v.iter().map(|i| i.name.clone()).collect() }
    #[test]
    fn folds_and_unfolds() {
        let v = vec![app("a", ""), Item { wins: vec![7], ..app("b", "1") }, app("c", ""), Item { wins: vec![8, 9], ..app("d", "1") }, app("e", "2")];
        let f = fold(v);
        // 同组的收到第一个成员的位置；只剩一个的解散
        assert_eq!(names(&f), ["a", "b · d", "c", "e"]);
        assert!(f[1].k == K::Group && f[1].wins == [7, 8, 9] && f[1].of(8).name == "d" && f[1].of(5).k == K::Group);
        assert!(f[3].k == K::App && f[3].group.is_empty());
        assert_eq!(flat(&f).map(|i| i.name.as_str()).collect::<String>(), "abdce");
        assert_eq!(new_group(&f), "2");
        // 再折一次不变
        assert_eq!(names(&fold(unfold(f.clone()))), names(&f));
        // 没固定的不进组
        assert_eq!(fold(vec![app("a", "1"), Item { pinned: false, ..app("b", "1") }]).len(), 2);
    }
    #[test]
    fn aims() {
        // 从左往右拖过去：先等，到正中合，越过正中换位置；反过来也一样
        assert_eq!([0.1, 0.2, 0.8, 0.9].map(|x| aim(x, true, true, false)), [Aim::Wait, Aim::Join, Aim::Join, Aim::Swap]);
        assert_eq!([0.1, 0.5, 0.9].map(|x| aim(x, false, true, false)), [Aim::Swap, Aim::Join, Aim::Wait]);
        // 框亮起后手抖一下不会丢
        assert_eq!([0.05, 0.9, 0.97].map(|x| aim(x, true, true, true)), [Aim::Join, Aim::Join, Aim::Swap]);
        // 不能合的一碰到就换
        assert_eq!(aim(0.1, true, false, false), Aim::Swap);
        let g = Item::pack(vec![app("a", "1"), app("b", "1")]);
        assert!(joins(&app("c", ""), &g) && joins(&app("c", ""), &app("a", "")) && !joins(&g, &app("c", "")) && !joins(&app("a", ""), &app("a", "")));
        assert!(!joins(&app("a", ""), &Item { k: K::Bin, ..app("bin", "") }));
    }
}
