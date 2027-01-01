//! 顶栏
mod adaptive;
pub(crate) mod edge;
mod floating;
mod plugin_drag;
mod tray_tip;
use crate::app::App;
use crate::dock::K;
use crate::gfx::*;
use crate::glide::{rubber, Carry};
use crate::popup::*;
use crate::tasks;
use crate::*;
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;

#[derive(Clone, Debug, PartialEq)]
pub enum Hit { Logo, User, App, Edit, Window, Native(usize), Tray(isize, u32), More, PluginOverflow(usize), ImeSystem, ImeProvider, Desk, Control, Clock, Bell, Plug(usize), Gap, Start, /** Dock 条目的键 */ Task(String), /** 单个窗口 */ Win(isize) }

impl Hit {
    /// 告诉插件这一块是什么；空着的地方不说
    pub fn kind(&self) -> Option<&'static str> {
        Some(match self {
            Hit::Logo => "logo", Hit::User => "user", Hit::App => "title", Hit::Edit | Hit::Window | Hit::Native(_) => "menu", Hit::Tray(..) => "tray", Hit::More | Hit::PluginOverflow(_) => "more", Hit::ImeSystem | Hit::ImeProvider => "ime",
            Hit::Desk => "desktop", Hit::Control => "control", Hit::Clock => "clock", Hit::Bell => "bell", Hit::Plug(_) => "plugin", Hit::Start => "start", Hit::Task(_) | Hit::Win(_) => "app", Hit::Gap => return None,
        })
    }
}

/// 正按着的任务按钮、插件或托盘图标：松开才算点击，移动超过几像素算拖动
pub struct Hold { hit: Hit, b: u8, x: f32, pub on: bool, tray_owner: Option<tray::MenuPress> }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TrayFrom { Bar, Pop }

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum TrayDrop {
    /// 顶栏托盘区：(插入下标, 插入线逻辑 x)
    Bar(usize, f32),
    /// 拖到「更多」按钮或拖离顶栏，松手收进「更多」
    Collapse,
    /// 溢出面板网格的插入下标
    Pop(usize),
    None,
}

/// 正在按住或拖动的托盘图标
pub struct TrayDrag {
    pub hwnd: isize,
    pub uid: u32,
    pic: Option<ID2D1Bitmap>,
    pub from: TrayFrom,
    pub cap: HWND,
    pub start: (i32, i32),
    pub on: bool,
    pub drop: TrayDrop,
    pub ghost: Option<Surface>,
    badge: u8,
    pub opened: bool,
    pub over_more: bool,
}

/// 系统状态，所有屏的顶栏共用
pub struct Status { pub net: sys::Net, pub battery: Option<(u8, bool)>, pub desks: (usize, usize), pub vol: Option<(f32, bool)>, pub ime: String,
    /// 当前输入法、它的图标和名字、此刻该画的图标和名字（没有图标才写名字，都空：只显示中英文）
    pub tip: Option<sys::Tip>, /** 上次问的时候：前台窗口、最后一次键鼠操作、时间 */ pub tip_at: Option<(isize, u32, std::time::Instant)>, pub ime_pic: String, pub ime_name: String }
impl Default for Status { fn default() -> Status { Status { net: sys::Net::Off, battery: None, desks: (1, 0), vol: None, ime: String::new(), tip: None, tip_at: None, ime_pic: String::new(), ime_name: String::new() } } }

/// 底板多高（逻辑坐标）。窗口高度和给它留的位置是取整后的像素，贴边时底板要铺满这个高度，
/// 不然 125%、175% 缩放下会和最大化的窗口差出一条缝，透出壁纸
fn plate_h(h: f32, gap: f32, px: i32, s: f32) -> f32 { if gap == 0.0 { px as f32 / s } else { h } }

/// 顶栏自动隐藏的目标值：1.0 收起，0.0 展开
pub fn bar_hide_to(bar_on: bool, autohide: bool, hide_when: u8, blocked: bool, mouse: bool, busy: bool) -> f32 {
    if bar_on && autohide && (hide_when == 0 || blocked) && !mouse && !busy { 1.0 } else { 0.0 }
}

/// 单块屏幕上次检查顶栏变色时的窗口状态快照，变化时才重新判定
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BarFit {
    pub raw: isize,
    pub front: isize,
    pub back: isize,
    pub zoomed: bool,
    pub cloaked: bool,
    pub behind_desktop: bool,
    pub rect: [i32; 4],
}

pub struct Bar {
    pub slot: crate::slots::Slot,
    pub surf: Surface,
    pub sensor: Surface,
    pub(crate) edge: Option<edge::Edge>,
    pub hits: Vec<(R, Hit)>,
    /// 各区按原顺序收起的插件。
    overflow: [Vec<usize>; 3],
    plugin_zones: [Vec<usize>; 3],
    pub(crate) plugin_drag: Option<plugin_drag::PluginDrag>,
    pub hover: Option<Hit>,
    /// 音乐动画的位置
    pub eq: Option<R>,
    /// 不确定进度里来回走的那一段
    pub sweep: tray::Sweep,
    /// 前台窗口最大化时的变色方式与颜色
    pub over: Option<(u8, u32)>,
    /// 这块屏上最大化着的窗口，不管是不是在前台；0 没有，或者没开「后面有最大化的窗口时也算」
    pub back: isize,
    /// 这块屏上次判断顶栏变色时的窗口状态，避免多屏互相覆盖或漏判桌面切换
    pub fit: Option<BarFit>,
    /// 实际文字颜色：0 跟随主题 1 浅色 2 深色
    pub ink: u8,
    minute: u16,
    pub hold: Option<Hold>,
    /// 正在拖动排序，或松手后还没停稳
    pub carry: Option<Carry>,
    /// 悬浮高亮的淡入淡出，任务按钮增减时的让位
    pub go: crate::glide::Glide,
    /// 上次画的任务按钮有哪些；增减后正在让位
    tasks: Vec<String>, flow: bool,
    departures: std::cell::RefCell<crate::gfx::Departures>,
    laid: Option<Laid>,
    /// 离屏自检：上次只补画了哪一块
    #[cfg(feature = "shot")]
    pub patched: Option<R>,
    /// 鼠标正停在哪个托盘图标上
    on_tray: Option<tray_tip::Hover>,
    /// 顶栏有自己的底色，不是只有文字浮在壁纸上
    pub plate: bool,
    /// 已绘制的灵动岛留白宽度和相对屏幕中心的偏移。
    pub isle_slot: (f32, f32),
    /// 自动隐藏时鼠标是否正在顶栏/边缘感应区上
    pub mouse: bool,
    /// 自动隐藏进度：0.0 完全显示，1.0 完全收起
    pub hide: f32,
    /// 下一帧需要重画顶栏（例如隐藏/唤出状态刚变化）
    pub dirty: bool,
    /// 有窗口最大化或挡在顶栏位置上
    pub blocked: bool,
    /// 窗口最大化时的底色
    tone: u32,
    /// 顶栏底板的物理像素水平范围 (left, right)
    pub span: (i32, i32),
    pub last: std::time::Instant,
    pub tray: RefCell<HashMap<u64, Option<ID2D1Bitmap>>>,
    tray_slots: RefCell<Vec<TraySlot>>,
}

impl Bar {
    pub fn new(g: &Gfx, scale: f32) -> windows::core::Result<Bar> {
        let (surf, sensor) = (Surface::new(g, SURF_CLASS, false, scale)?, Surface::bare(SURF_CLASS, false, scale)?);
        for s in [&surf, &sensor] { crate::drop::watch(s.hwnd, crate::drop::Accept::Hover); }
        Ok(Bar {
            edge: None,
            slot: Default::default(),
            surf, sensor, hits: vec![], overflow: Default::default(), plugin_zones: Default::default(), plugin_drag: None, hover: None, eq: None, sweep: Default::default(), over: None, tone: 0, back: 0, fit: None, ink: 0, minute: 99, hold: None, carry: None, go: Default::default(), tasks: vec![], flow: false, departures: Default::default(), laid: None, #[cfg(feature = "shot")] patched: None, on_tray: None, plate: false, isle_slot: (0., 0.), mouse: false, hide: 0.0, dirty: false, blocked: false, span: (0, 0), last: std::time::Instant::now(), tray: Default::default(), tray_slots: Default::default(),
        })
    }
    pub fn minute_changed(&mut self) -> bool {
        let m = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wMinute;
        std::mem::replace(&mut self.minute, m) != m
    }
    /// 自动隐藏，已经完全收起
    pub fn hidden(&self) -> bool { self.hide > 0.98 }
    pub fn hide_to(&self, c: &crate::config::Opts, busy: bool) -> f32 {
        bar_hide_to(c.bar_on(), c.bar_autohide, c.bar_hide_when, self.blocked, self.mouse, busy)
    }
    pub fn moving(&self, c: &crate::config::Opts, busy: bool) -> bool {
        self.hide != self.hide_to(c, busy) || self.carry.as_ref().is_some_and(|c| c.moving()) || self.go.moving()
    }
    pub fn step(&mut self, c: &crate::config::Opts, busy: bool) {
        let dt = self.last.elapsed().as_secs_f32();
        self.last = std::time::Instant::now();
        let to = self.hide_to(c, busy);
        self.hide = if !c.slide_fx || self.go.still.get() { to } else { crate::glide::auto_hide(self.hide, to, dt, c.rate()) };
        self.dirty = false;
    }
    pub fn rect(&self, h: &Hit) -> R { self.hits.iter().find(|x| x.1 == *h).map(|x| x.0).unwrap_or_default() }
    pub fn cursor_over(&self) -> bool {
        if !crate::dock::live_cursor() || !self.surf.shown.get() { return false; }
        let p = crate::dock::cursor_pt();
        let s = &self.surf;
        let (l, r) = if self.span.1 > self.span.0 { self.span } else { (s.x, s.x + s.w) };
        p.0 >= l && p.0 < r && p.1 >= s.y && p.1 < s.y + s.h
    }
}

pub const WEEK: [&str; 7] = ["week.0", "week.1", "week.2", "week.3", "week.4", "week.5", "week.6"];

/// 传统 Win32 程序的菜单栏：(序号, 文字)
pub fn native_menu(h: isize) -> Vec<(usize, String)> {
    unsafe {
        let m = GetMenu(tasks::hw(h));
        let n = GetMenuItemCount(Some(m));
        if m.0.is_null() || !(1..=14).contains(&n) { return vec![]; }
        (0..n).filter_map(|i| {
            let mut b = [0u16; 64];
            let k = GetMenuStringW(m, i as u32, Some(&mut b), MF_BYPOSITION);
            let s = clean(&String::from_utf16_lossy(&b[..k.max(0) as usize]));
            (!s.is_empty() && !GetSubMenu(m, i).0.is_null()).then_some((i as usize, s))
        }).collect()
    }
}

/// 去掉 & 加速键标记及「(F)」后缀
pub fn clean(s: &str) -> String {
    let mut t = s.split('\t').next().unwrap_or("").to_string();
    if let Some(p) = t.find("(&") {
        if let Some(e) = t[p..].find(')') { t.replace_range(p..p + e + 1, ""); }
    }
    t.replace("&&", "\u{1}").replace('&', "").replace('\u{1}', "&").trim().to_string()
}

pub fn wifi_glyph(n: sys::Net) -> u32 { match n { sys::Net::Off => 0xEB55, sys::Net::Wifi => 0xE701, sys::Net::Wired => 0xE839 } }
pub fn vol_glyph(v: Option<(f32, bool)>) -> u32 {
    match v {
        None | Some((_, true)) => 0xE74F,
        Some((v, _)) if v <= 0.005 => 0xE992,
        Some((v, _)) if v < 0.34 => 0xE993,
        Some((v, _)) if v < 0.67 => 0xE994,
        _ => 0xE995,
    }
}

/// 拖动时认出某一块
/// 离开作用域时自动结束的半透明层
struct Sheer<'a>(Option<&'a Gfx>);
impl<'a> Sheer<'a> { fn on(g: &'a Gfx, r: R, k: f32) -> Sheer<'a> { if k < 1.0 { g.sheer(r, k); Sheer(Some(g)) } else { Sheer(None) } } }
impl Drop for Sheer<'_> { fn drop(&mut self) { if let Some(g) = self.0 { g.unlayer(); } } }
fn name(h: &Hit) -> String { format!("{h:?}") }

/// 定时变化的内容：只有它变了时，不必重画整条顶栏
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part { Clock, Plugins, Tray }
impl Part {
    fn has(self, h: &Hit) -> bool {
        match self { Part::Clock => *h == Hit::Clock, Part::Plugins => matches!(h, Hit::Plug(_) | Hit::PluginOverflow(_)), Part::Tray => matches!(h, Hit::Tray(..) | Hit::More) }
    }
}
/// 上次画完时顶栏的样子。除了各块的内容，别的都一样才能只补一部分
#[derive(PartialEq)]
struct Laid { at: (i32, i32, i32, i32), scale: f32, look: (u8, f32), full: f32, tone: u32, ink: u8, lit: bool, /** 每块：点击目标、位置、宽度、内容的指纹 */ row: Vec<(Hit, f32, f32, u64)> }
impl Laid {
    /// 要重画的水平范围：指定的那几块，加上位置、宽度、内容变了的。None 要整条画
    fn touched(&self, now: &Laid, part: Part) -> Option<(f32, f32)> {
        if (self.at, self.scale, self.look, self.full, self.tone, self.ink, self.lit) != (now.at, now.scale, now.look, now.full, now.tone, now.ink, now.lit) || self.row.len() != now.row.len() { return None; }
        let mut span: Option<(f32, f32)> = None;
        for (a, b) in self.row.iter().zip(&now.row).filter(|(a, b)| a != b || part.has(&b.0)) {
            for (_, x, w, _) in [a, b] { span = Some(span.map_or((*x, x + w), |s| (s.0.min(*x), s.1.max(x + w)))); }
        }
        span
    }
}

/// 顶栏上的一小块：宽度、点击目标、画法
struct Piece { w: f32, hit: Hit, d: D }

/// 右键输入法图标或名称打开它自己的菜单，右键中／英或语言缩写打开系统设置。
fn ime_pieces(mode: &str, name: &str, icon: Option<f32>, bold: bool, width: impl Fn(&str) -> f32) -> Vec<Piece> {
    let label = |s: &str, hit, pad| Piece { w: width(s).max(14.0) + pad, hit, d: D::Text(s.to_owned(), bold, Al::C) };
    let brand = match icon {
        Some(n) => Piece { w: n + 11.0, hit: Hit::ImeProvider, d: D::Ime },
        None if !name.is_empty() => label(name, Hit::ImeProvider, 11.0),
        None => return vec![label(mode, Hit::ImeSystem, 16.0)],
    };
    vec![brand, label(mode, Hit::ImeSystem, 10.0)]
}
enum D { Logo, User, Start, Task(usize), Win(usize, isize), Line, Clock(String, String), Text(String, bool, Al), Status { outside: Option<(String, f32)> }, Desks, Tray(usize), TraySpace, Glyph(u32), Plug(usize), Bell(usize), Ime, Gap, Slot }

#[derive(Clone, Copy)]
struct TraySlot { id: (isize, u32), until: Option<std::time::Instant> }

// 部分应用用隐藏/删除再登记来闪烁。只保留布局空位，绝不延长已删除图标的点击、回调或图像寿命。
fn tray_spaces(slots: &mut Vec<TraySlot>, icons: &[tray::Icon], show: &[usize], now: std::time::Instant) -> Option<u32> {
    let id = |i: &tray::Icon| (i.hwnd, i.uid);
    let mut next: Vec<_> = show.iter().map(|&k| TraySlot { id: id(&icons[k]), until: None }).collect();
    let mut deadline = None;
    for (index, old) in slots.iter().enumerate() {
        if next.len() >= slots.len() { break; }
        // 手动收进「更多」的图标仍可见，应立即让出位置。
        if icons.iter().any(|i| id(i) == old.id && shown(i)) { continue; }
        let until = old.until.unwrap_or(now + std::time::Duration::from_millis(1100));
        if until <= now { continue; }
        next.insert(index.min(next.len()), TraySlot { id: old.id, until: Some(until) });
        deadline = Some(until.min(deadline.unwrap_or(until)));
    }
    *slots = next;
    deadline.map(|t| (t - now).as_millis() as u32 + 1)
}

/// 第 from 个拖到左边在 x 处时该排第几；rs 是各项从左到右的位置。
/// 它的前沿过了谁的中点就越过谁。各项有宽有窄，所以按「把它抽走、后面的往前补齐」来比：结果只取决于 x，不会来回跳
fn slot(rs: &[R], from: usize, x: f32) -> usize {
    rs.iter().enumerate().filter(|(i, r)| *i != from && x > r.x + r.w / 2.0 - if *i > from { rs[from].w } else { 0.0 }).count()
}

/// 顶栏可能比屏幕短，只保留与岛相交的部分。平衡、压缩、悬浮放大和绘制共用同一组宽度。
fn island_space(width: f32, (gap, shift): (f32, f32)) -> Option<[f32; 3]> {
    if gap <= 0. || width <= 0. { return None; }
    let center = width * 0.5 + shift;
    let left = (center - gap * 0.5).clamp(0., width);
    let end = (center + gap * 0.5).clamp(0., width);
    (end > left).then_some([left, end - left, width - end])
}

/// 灵动岛两侧独立布局。只在固定模块本身已经挤满时收起应用菜单，插件留在原区。
fn balance(l: &mut Vec<Piece>, r: &mut [Piece], [left, _, right]: [f32; 3], legacy: impl Fn(usize) -> bool) {
    let sum = |v: &[Piece]| v.iter().map(|p| p.w).sum::<f32>();
    let menu = |p: &Piece| matches!(p.hit, Hit::Native(_) | Hit::Edit | Hit::Window);
    let mut fixed: f32 = l.iter().filter(|p| !matches!(p.hit, Hit::Plug(_))).map(|p| p.w).sum();
    if l.iter().any(|p| matches!(p.hit, Hit::Plug(_))) { fixed += 28.; }
    while fixed > left {
        let Some(i) = l.iter().rposition(menu) else { break };
        fixed -= l.remove(i).w;
    }
    // 只有未声明紧凑文字、也没有图标的旧插件才截短文字。其余由 adaptive 按优先级处理。
    let clip = |p: &Piece| matches!(p.hit, Hit::Plug(i) if legacy(i));
    for (v, limit) in [(l.as_mut_slice(), left), (r, right)] {
        const MIN: f32 = 72.0;
        let (over, slack) = (sum(v) - limit, v.iter().filter(|p| clip(p)).map(|p| (p.w - MIN).max(0.0)).sum::<f32>());
        if over <= 0.0 || slack <= 0.0 { continue; }
        // 多压半个像素，免得舍入后仍差一点
        let k = ((over + 0.5) / slack).min(1.0);
        for p in v.iter_mut().filter(|p| clip(p)) { p.w -= (p.w - MIN).max(0.0) * k; }
    }
}

/// 三个区域各自的起点与放得下的块。右侧优先，中间其次，左侧用剩余空间；返回 [(起点, 起始下标, 结束下标); 3]
fn arrange(w: [&[f32]; 3], x0: f32, x1: f32, isle: Option<[f32; 3]>) -> [(f32, usize, usize); 3] {
    let total = x1 - x0;
    // 右侧放不下时从最左边的块开始舍弃
    let most = isle.map_or(total * 0.75, |space| space[2]);
    let (mut rs, mut rw) = (w[2].len(), 0.0);
    while rs > 0 && rw + w[2][rs - 1] <= most { rs -= 1; rw += w[2][rs]; }
    let r0 = x1 - rw;
    let (mut ce, mut cw) = (0, 0.0);
    while ce < w[1].len() && cw + w[1][ce] <= r0 - x0 { cw += w[1][ce]; ce += 1; }
    // 中间区域尽量居中，被右侧挤到时左移
    let c0 = isle.map_or_else(|| (x0 + (total - cw) / 2.0).min(r0 - cw).max(x0), |space| x0 + space[0]);
    if isle.is_some() { ce = w[1].len(); }
    let limit = if ce > 0 { c0 } else { r0 };
    let (mut le, mut lw) = (0, 0.0);
    while le < w[0].len() && x0 + lw + w[0][le] <= limit { lw += w[0][le]; le += 1; }
    [(x0, 0, le), (c0, 0, ce), (r0, rs, w[2].len())]
}

// 固定模块或托盘超宽时，省略号也留在原区，从本区优先保留的一端腾出位置。
fn arrange_bar(zones: &mut [Vec<Piece>; 3], x0: f32, x1: f32, space: Option<[f32; 3]>) -> [(f32, usize, usize); 3] {
    let pos = arrange_tray(zones, x0, x1, space);
    let mut changed = false;
    for (z, &(start, from, to)) in pos.iter().enumerate() {
        let row = &mut zones[z];
        let Some(i) = row.iter().position(|p| p.hit == Hit::PluginOverflow(z)) else { continue };
        if (from..to).contains(&i) {
            let x = start + row[from..i].iter().map(|p| p.w).sum::<f32>();
            let mid = (x0 + x1) * 0.5;
            if space.is_some() || z == 1 || (z == 0 && x + row[i].w <= mid) || (z == 2 && x >= mid) { continue; }
        }
        row.remove(i);
        let button = Piece { w: 28., hit: Hit::PluginOverflow(z), d: D::Glyph(0xE712) };
        if z == 2 { row.push(button); } else { row.insert(0, button); }
        changed = true;
    }
    if changed { arrange_tray(zones, x0, x1, space) } else { pos }
}

// 常驻和系统提升的图标可超过自动上限。先按实际宽度布局，若托盘被截断，
// 给「更多」留出位置。只收起本屏放不下的项，不改常驻偏好和排序。
fn arrange_tray(zones: &mut [Vec<Piece>; 3], x0: f32, x1: f32, space: Option<[f32; 3]>) -> [(f32, usize, usize); 3] {
    let layout = |rows: &[Vec<Piece>; 3]| {
        let ws: [Vec<f32>; 3] = std::array::from_fn(|z| rows[z].iter().map(|p| p.w).collect());
        arrange([&ws[0], &ws[1], &ws[2]], x0, x1, space)
    };
    let pos = layout(zones);
    let tray = |p: &Piece| matches!(p.hit, Hit::Tray(..) | Hit::More);
    for (z, &(_, from, to)) in pos.iter().enumerate() {
        let row = &mut zones[z];
        if !row[..from].iter().chain(&row[to..]).any(tray) { continue; }
        let mut at = row.iter().position(tray).unwrap();
        let mut room: f32 = row[from..to].iter().filter(|p| tray(p) || matches!(p.d, D::TraySpace)).map(|p| p.w).sum();
        // 左侧和中间区域尾部的时钟等也需要预留空间。
        if z != 2 {
            room -= row[to..].iter().filter(|p| !tray(p) && !matches!(p.d, D::TraySpace)).map(|p| p.w).sum::<f32>();
        }
        // 极窄时该区没有完整的托盘格子，把入口挪到优先保留的一端。
        if room < 24.0 {
            row.retain(|p| !tray(p) && !matches!(p.d, D::TraySpace));
            at = if z == 2 { row.len() } else { 0 };
        } else {
            room -= 24.0;
            row.retain(|p| {
                if matches!(p.hit, Hit::Tray(..)) {
                    if room < p.w { return false; }
                    room -= p.w;
                    true
                } else { p.hit != Hit::More && !matches!(p.d, D::TraySpace) }
            });
        }
        row.insert(at.min(row.len()), Piece { w: 24.0, hit: Hit::More, d: D::Glyph(0xE70D) });
        return layout(zones);
    }
    pos
}

/// 叠成两行时的字号：两行都要放进顶栏
// 测量和绘制必须用相同字号，双行给上下两行各留出行距。
fn plugin_font(size: Option<f32>, bar: f32, height: f32, stacked: bool) -> f32 {
    if stacked {
        size.unwrap_or(bar - 3.0).min(height / 2.0 - 3.5).max(8.0)
    } else {
        size.unwrap_or(bar).min(height - 4.0)
    }
}
/// 上方右角留给最大化窗口的标题栏按钮。所有坐标都用虚拟桌面的物理像素。
fn bar_sensor_at(a: RECT, screen: RECT, low: bool, scale: f32) -> (i32, i32, i32, i32) {
    let end = if low { a.right } else { a.right.min(screen.right - (150.0 * scale).round() as i32) };
    let h = (4.0 * scale).round().clamp(3.0, 12.0) as i32;
    (a.left, if low { screen.bottom - h } else { screen.top }, (end - a.left).max(1), h)
}

impl App {
    /// 按这块屏的实际像素取，小图标才清晰
    fn ime_icon(&self) -> Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap> {
        let (k, n) = self.ime_key()?;
        self.icons.get(&k, &self.st.ime_pic, 0, n)
    }
    fn ime_key(&self) -> Option<(String, i32)> {
        let f = &self.st.ime_pic;
        let n = ((self.cfg.bar_icon + 1.0) * self.scale).round() as i32;
        (!f.is_empty()).then(|| (format!("{}{n}:{f}", crate::app::TIP), n))
    }

    fn pieces(&self, m: &str, tray: &[tray::Icon]) -> Vec<Piece> {
        let (g, st, c) = (&self.g, &self.st, &self.cfg);
        let f = c.bar_font;
        let text = |s: String, bold: bool, max: f32, hit: Hit| { let bold = bold || c.bar_bold; Piece { w: g.width(&s, f, bold).min(max) + 21.0, hit, d: D::Text(s, bold, Al::L) } };
        match m {
            "logo" => vec![Piece { w: 36.0, hit: Hit::Logo, d: D::Logo }],
            "user" => {
                let n = if c.bar_user == 1 { 0.0 } else { g.width(&crate::user::get().0, f, c.bar_bold).min(160.0) + 2.0 };
                let p = if c.bar_user == 2 { 0.0 } else { (c.bar_h - 10.0).min(24.0) };
                vec![Piece { w: n + p + if n > 0.0 && p > 0.0 { 22.0 } else { 14.0 }, hit: Hit::User, d: D::User }]
            }
            "app" => vec![text(self.active().map(|a| self.name_of(a)).unwrap_or(t!("bar.desktop").into()), true, 260.0, Hit::App)],
            "menu" => {
                let Some(a) = self.active() else { return vec![] };
                let v = native_menu(a.hwnd);
                if v.is_empty() { return vec![text(t!("bar.edit").into(), false, 260.0, Hit::Edit), text(t!("bar.window").into(), false, 260.0, Hit::Window)]; }
                v.into_iter().map(|(i, s)| text(s, false, 260.0, Hit::Native(i))).collect()
            }
            "plugins" => {
                let mut v: Vec<Piece> = self.plugins.lineup(&c.plugins, crate::plugin::Place::Bar).into_iter().filter(|i| !self.stands(&self.plugins.list[*i])).flat_map(|i| self.plug_piece(i)).collect();
                if c.tray_host && self.plugins.has_slots() && self.slot_here() && self.slot_alone().is_none() {
                    let w = tray::slot_snap().total_w;
                    v.push(Piece { w, hit: Hit::Gap, d: D::Slot });
                }
                v
            }
            m if m.starts_with('@') => {
                let id = &m[1..];
                if c.tray_host && self.plugins.has_slots() && self.slot_here() && self.slot_alone() == Some(id) {
                    vec![Piece { w: tray::slot_snap().total_w, hit: Hit::Gap, d: D::Slot }]
                } else {
                    self.plugins.list.iter().position(|p| p.id == id).and_then(|i| self.plug_piece(i)).into_iter().collect()
                }
            }
            // 应用只能查到一个图标位置，托盘只放在主位
            "tray" if self.away() => vec![],
            "tray" => {
                let (show, rest) = c.tray_view(tray);
                let mut slots = self.bar.tray_slots.borrow_mut();
                let w = c.bar_icon + 12.0;
                if let Some(ms) = tray_spaces(&mut slots, tray, &show, std::time::Instant::now()) {
                    self.timer(crate::app::T_TRAY_LAYOUT, ms);
                }
                let mut v: Vec<Piece> = show.into_iter().map(|k| { let i = &tray[k]; Piece { w, hit: Hit::Tray(i.hwnd, i.uid), d: D::Tray(k) } }).collect();
                for (k, slot) in slots.iter().enumerate() {
                    if slot.until.is_some() { v.insert(k, Piece { w, hit: Hit::Gap, d: D::TraySpace }); }
                }
                if !rest.is_empty() { v.insert(0, Piece { w: 24.0, hit: Hit::More, d: D::Glyph(0xE70D) }); }
                v
            }
            "desks" if st.desks.0 > 1 => vec![Piece { w: st.desks.0.min(9) as f32 * 11.0 + 12.0, hit: Hit::Desk, d: D::Desks }],
            // 几个中文输入法都显示「中」，靠图标区分
            "ime" if !st.ime.is_empty() => {
                if !c.pinyin_icon && st.tip.is_some_and(sys::Tip::ms_pinyin) {
                    return ime_pieces(&st.ime, "", None, c.bar_bold, |s| g.width(s, f, c.bar_bold));
                }
                let icon = self.ime_icon().map(|_| c.bar_icon + 1.0);
                // 还在读图标时先不画名字，避免闪烁。
                let loading = icon.is_none() && self.ime_key().is_some_and(|(k, _)| !self.icons.missing(&k));
                ime_pieces(&st.ime, if loading { "" } else { &st.ime_name }, icon, c.bar_bold, |s| g.width(s, f, c.bar_bold))
            }
            "status" => {
                let n = c.st_net as u8 as f32 + c.st_volume as u8 as f32 + c.st_control as u8 as f32;
                let state = st.battery.filter(|_| c.st_battery);
                if n == 0.0 && state.is_none() { return vec![]; }
                let outside = state.filter(|_| c.st_percent && c.st_percent_pos == 1).map(|(p, _)| {
                    let label = format!("{p}%");
                    // 以满电宽度预留空间，切换位数时相邻图标不动。
                    let w = g.width("100%", f - 1.0, false).max(g.width(&label, f - 1.0, false));
                    (label, w + 6.0)
                });
                let bat = if state.is_some() { BATTERY_SLOT + outside.as_ref().map_or(0.0, |v| v.1) } else { 0.0 };
                vec![Piece { w: n * (c.bar_icon + 11.0) + bat + 6.0, hit: Hit::Control, d: D::Status { outside } }]
            }
            "notif" => vec![Piece { w: c.bar_icon + 13.0, hit: Hit::Bell, d: D::Bell(notify::LIST.lock().unwrap().len()) }],
            "start" => vec![Piece { w: c.bar_h + 2.0, hit: Hit::Start, d: D::Start }],
            // 按窗口列出：左边是固定的启动图标（位置不变），右边每个窗口一个等宽按钮
            "tasks" if c.listing() => {
                let q = (c.bar_h - 4.0).clamp(26.0, 38.0);
                let mut v: Vec<Piece> = self.dock.items.iter().enumerate().filter(|i| matches!(i.1.k, K::App | K::Group) && i.1.pinned).map(|(i, it)| Piece { w: q, hit: Hit::Task(it.key.clone()), d: D::Task(i) }).collect();
                let wins: Vec<(usize, isize)> = self.win_order.iter().filter_map(|h| self.dock.items.iter().position(|i| i.wins.contains(h)).map(|i| (i, *h))).collect();
                if wins.is_empty() { return v; }
                let room = (self.screen.right - self.screen.left) as f32 / self.scale * 0.58 - v.len() as f32 * q;
                if !v.is_empty() { v.push(Piece { w: 11.0, hit: Hit::Gap, d: D::Line }); }
                let w = (room / wins.len() as f32).clamp(c.bar_h, 168.0);
                v.extend(wins.into_iter().map(|(i, h)| Piece { w, hit: Hit::Win(h), d: D::Win(i, h) }));
                v
            }
            "tasks" => {
                let v: Vec<usize> = (0..self.dock.items.len()).filter(|&i| matches!(self.dock.items[i].k, K::App | K::Group)).collect();
                let room = (self.screen.right - self.screen.left) as f32 / self.scale * 0.5 / v.len().max(1) as f32;
                v.into_iter().map(|i| Piece { w: c.bar_h.min(room.max(26.0)), hit: Hit::Task(self.dock.items[i].key.clone()), d: D::Task(i) }).collect()
            }
            // 够高时分两行：时间在上，日期在下
            "clock" if c.clock.contains("  ") => {
                let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
                let (d, h) = c.clock.split_once("  ").unwrap();
                let (d, h) = (crate::config::fmt_time(d.trim(), &t), crate::config::fmt_time(h.trim(), &t));
                let w = if c.bar_h >= 40.0 {
                    g.width(&d, f - 1.0, c.bar_bold).max(g.width(&h, f, true))
                } else { g.width(&d, f - 0.5, c.bar_bold) + 9.0 + g.width(&h, f, true) };
                vec![Piece { w: w.min(500.0) + 22.0, hit: Hit::Clock, d: D::Clock(h, d) }]
            }
            "clock" => {
                let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
                vec![text(crate::config::fmt_time(&c.clock, &t), true, 500.0, Hit::Clock)]
            }
            _ => vec![],
        }
    }

    /// 插件在顶栏上的一块；没有内容时是 None
    fn plug_piece(&self, i: usize) -> Option<Piece> {
        let (g, c, p) = (&self.g, &self.cfg, &self.plugins.list[i]);
        if p.place != crate::plugin::Place::Bar || !p.visible() { return None; }
        if p.bar.box_w > 0.0 {
            return Some(Piece { w: (p.bar.box_w + 8.0).min(328.0), hit: Hit::Plug(i), d: D::Plug(i) });
        }
        let f = plugin_font(p.bar_font, c.bar_font, c.bar_h, false);
        let ic = if p.bar.icon != 0 { c.bar_icon + 5.0 } else { 0.0 };
        // 叠成两行的按较长的一行算
        let wide = |t: &str| p.rows(t).map_or_else(|| g.width(t, f, c.bar_bold), |(a, b)| {
            let s = plugin_font(p.bar_font, c.bar_font, c.bar_h, true);
            g.width(a, s, c.bar_bold).max(g.width(b, s, c.bar_bold))
        });
        // 留好了宽度的正好用那么宽；没有留的取整到 8，内容变化时相邻的不跟着抖
        let (now, room) = (wide(&p.bar.text), if p.wide.is_empty() { 0.0 } else { wide(&p.wide) });
        let tw = if p.bar.text.is_empty() { 0.0 } else if now <= room { room.ceil() } else { (now / 8.0).ceil() * 8.0 };
        Some(Piece { w: tw.min(320.0) + ic + 14.0 + if p.anim && !self.away() { 24.0 } else { 0.0 }, hit: Hit::Plug(i), d: D::Plug(i) })
    }
    /// 不跟着「插件」模块走的：单独放在顶栏某处，或者代替了某个内置模块
    fn stands(&self, p: &crate::plugin::Plugin) -> bool { self.cfg.alone(&p.id) || p.replaces.iter().any(|m| self.cfg.in_zones(m)) }
    /// 若有已启用的插槽插件单独放在顶栏某处（@id），由首个插槽承载共享的 D::Slot 占位
    fn slot_alone(&self) -> Option<&str> {
        self.plugins.list.iter().find(|p| p.on && p.is_slot() && self.cfg.alone(&p.id)).map(|p| p.id.as_str())
    }
    /// 代替内置模块 m 的插件；它没有内容时返回 None，照常显示内置的
    fn stand_in(&self, m: &str) -> Option<Piece> {
        let i = self.plugins.replacement(&self.cfg, m)?;
        self.plug_piece(i)
    }
    /// 有没有插件要在顶栏上显示
    pub fn shows_plugs(&self) -> bool {
        self.shows("plugins") || self.plugins.list.iter().any(|p| p.on && p.place == crate::plugin::Place::Bar && (self.shows(&format!("@{}", p.id)) || p.replaces.iter().any(|m| self.shows(m))))
    }

    /// 顶栏完全露出时占的屏幕区域（物理像素）
    pub fn bar_area(&self) -> RECT {
        let (s, q, c) = (self.scale, self.screen, &self.cfg);
        let sw = (q.right - q.left) as f32 / s;
        let pw = sw * c.bar_w / 100.0 - 2.0 * c.bar_gap;
        let l = q.left + (((sw - pw) / 2.0) * s).round() as i32;
        let r = l + (pw * s).round() as i32;
        let h = (c.bar_total() * s).round() as i32;
        if c.low() {
            RECT { left: l, right: r, top: q.bottom - h, bottom: q.bottom }
        } else {
            RECT { left: l, right: r, top: q.top, bottom: q.top + h }
        }
    }

    /// 有延迟时不放置挡住点击的窗口。0 ms 保留原来的即时感应条和拖放行为。
    pub fn sync_bar_sensor(&mut self) {
        if !self.full && self.cfg.bar_on() && self.cfg.bar_autohide && self.bar.hidden() {
            let a = self.bar_area();
            self.bar.span = (a.left, a.right);
            let q = bar_sensor_at(a, self.screen, self.cfg.low(), self.scale);
            if self.cfg.bar_reveal_ms.round() > 0.0 {
                if self.bar.sensor.shown.get() { self.bar.sensor.show(false); }
                edge::track(&mut self.bar.edge, self.bar.sensor.hwnd, q);
                return;
            }
            self.bar.edge = None;
            if self.bar.sensor.show_sensor(&self.g, q) { self.sensor_shown(&self.bar.sensor); }
        } else {
            self.bar.edge = None;
            if self.bar.sensor.shown.get() { self.bar.sensor.show(false); }
        }
    }

    pub fn draw_bar(&mut self) { self.draw_bar_in(None) }
    /// 只有 part 那几块的内容变了；别处也有变化、正在动时自动整条重画
    pub fn draw_bar_in(&mut self, part: Option<Part>) {
        if crate::display_power::off() { return; }
        if self.full || !self.cfg.bar_on() || !self.bar.hidden() { self.bar.edge = None; }
        // 不显示时没有东西可滑，留着会一直以为还在动
        if self.full || !self.cfg.bar_on() || self.bar.hidden() {
            self.tray_hover(TrayFrom::Bar, None);
            self.bar.carry = None;
            self.bar.sweep.set(vec![], (0, 0), 1.0);
        }
        if self.full {
            if self.bar.sensor.shown.get() { self.bar.sensor.show(false); }
            self.place_slot(None);
            return;
        }
        if !self.cfg.bar_on() {
            for s in [&self.bar.surf, &self.bar.sensor] { if s.shown.get() { s.show(false); } }
            if !self.away() {
                *tray::BAR.lock().unwrap() = None;
                *tray::MORE.lock().unwrap() = None;
            }
            self.place_slot(None);
            self.bar.hits.clear();
            self.bar.eq = None;
            return;
        }
        // 收起时保留各模块的位置：快捷键打开的面板仍要对准它们
        if self.bar.hidden() {
            self.bar.hover = None;
            self.bar.surf.glass(None, 0.0, 0.0);
            if self.bar.surf.shown.get() { self.bar.surf.show(false); }
            self.sync_bar_sensor();
            self.place_slot(None);
            return;
        }
        let appearing = !self.bar.surf.shown.get();
        if self.bar.sensor.shown.get() { self.bar.sensor.show(false); }
        let c = self.cfg.o;
        let s = self.scale;
        let (sw, h) = ((self.screen.right - self.screen.left) as f32 / s, c.bar_total());
        let top = if c.low() { self.screen.bottom - (h * s).round() as i32 } else { self.screen.top };
        self.bar.surf.place(self.screen.left, top, self.screen.right - self.screen.left, (h * s).round() as i32);
        let a = self.bar_area();
        self.bar.span = (a.left, a.right);
        // 不贴边或不满宽时是悬浮条
        let pw = sw * c.bar_w / 100.0 - 2.0 * c.bar_gap;
        let slide = if c.low() { self.bar.hide * (h + 2.0) } else { -self.bar.hide * (h + 2.0) };
        let plate = R::new((sw - pw) / 2.0, c.bar_gap + slide, pw, plate_h(c.bar_h, c.bar_gap, self.bar.surf.h, s));
        let float = c.float_islands || c.bar_gap > 0.0 || c.bar_w < 100.0;
        let rad = c.bar_radius.min(c.bar_h / 2.0);
        let mut look = c.bar_look();
        // 液态玻璃的顶栏与 macOS 一样只有壁纸和文字，没有底板
        if c.bar_style == 0 && look.0 == crate::config::LIQUID && !float { look = (crate::config::CLEAR, 0.0); }
        let over = self.bar.over;
        // 窗口最大化时换底色：渐变过去，不是一下子变黑
        self.bar.go.still.set(!self.fx_ok());
        let firm = self.bar.go.at_len("底板", over.is_some_and(|o| o.0 == 1) as u8 as f32, 0.22);
        if firm > 0.0 { look = (crate::config::FROST, look.1 + (0.82 - look.1) * firm); }
        let solid = match over { Some((2, k)) => Some(k), Some((3, _)) => Some(0), _ => None };
        if let Some(k) = solid { self.bar.tone = k; }
        let (full, tone) = (self.bar.go.at_len("底色", solid.is_some() as u8 as f32, 0.22), self.bar.tone);
        let was = (self.bar.plate, self.bar.ink);
        self.bar.plate = solid.is_some() || look.0 != crate::config::CLEAR || look.1 > 0.25;
        let see = look.0 != crate::config::SOLID && look.1 <= 0.5;
        self.bar.ink = match (c.bar_ink, solid) {
            (0, Some(k)) => if crate::wall::lum((k & 255) as f32, (k >> 8 & 255) as f32, (k >> 16) as f32) > 150.0 { 2 } else { 1 },
            (0, None) if see => crate::wall::get().map(|w| if (if c.low() { w.bot } else { w.top }) > 0.62 { 2 } else { 1 }).unwrap_or(0),
            (k, _) => k,
        };
        let blur = look.0 < crate::config::CLEAR && full < 1.0;
        if !c.float_islands { self.bar.surf.glass(blur.then_some(plate), rad, c.blur); }

        // 只在取快照时占锁：绘制可能被显示系统拖住（如睡眠唤醒），占着锁会堵死托盘线程，进而卡住所有应用
        let mut tray = tray::snap(|rev| self.bar.tray.borrow().contains_key(&rev));
        {
            // 图标位图按版本号缓存，旧的丢弃
            let mut m = self.bar.tray.borrow_mut();
            m.retain(|r, _| tray.iter().any(|i| i.rev == *r));
            for i in tray.iter() {
                if let Some((n, px)) = &i.px { m.entry(i.rev).or_insert_with(|| self.g.bitmap(*n, px)); }
            }
        }
        let mut zones: [Vec<Piece>; 3] = std::array::from_fn(|z| self.cfg.zones[z].iter().flat_map(|m| { let m = crate::config::mod_id(*m); self.stand_in(m).map(|p| vec![p]).unwrap_or_else(|| self.pieces(m, &tray)) }).collect());
        let pad = 8.0 + rad * 0.3;
        self.bar.isle_slot = self.island_slot();
        let available = plate.w - 2.0 * pad;
        let space = island_space(available, self.bar.isle_slot);
        if let Some([_, gap, _]) = space {
            let mid = std::mem::replace(&mut zones[1], vec![Piece { w: gap, hit: Hit::Gap, d: D::Gap }]);
            zones[2].splice(0..0, mid);
        }
        if let Some(limits) = space {
            let [l, _, r] = &mut zones;
            balance(l, r, limits, |i| {
                let l = &self.plugins.list[i].bar;
                l.compact.is_empty() && l.icon == 0 && l.priority.is_none() && l.box_w == 0.0
            });
        }
        if c.float_islands { self.expand_module(&mut zones, available, space); }
        for (ids, row) in self.bar.plugin_zones.iter_mut().zip(&zones) {
            ids.clear();
            ids.extend(row.iter().filter_map(|p| if let Hit::Plug(i) = p.hit { Some(i) } else { None }));
        }
        let (compact, mut overflow) = adaptive::fit(&mut zones, available, space, |i| self.cfg.bar_more.contains(&self.plugins.list[i].id), |i| {
            let p = &self.plugins.list[i];
            let line = &p.bar;
            let icon = if line.icon != 0 { c.bar_icon + 14.0 } else { 0.0 };
            let short = if line.compact.is_empty() || line.box_w > 0.0 { 0.0 } else {
                self.g.width(&line.compact, c.bar_font, c.bar_bold).ceil() + if icon == 0.0 { 14.0 } else { icon + 5.0 }
            };
            let priority = if self.cfg.bar_keep.last() == Some(&p.id) { 102 }
                else if self.cfg.bar_keep.contains(&p.id) { 101 } else { line.priority.unwrap_or(50) };
            adaptive::Options { priority, short, icon }
        }, |z| {
            let label = t!("bar.plugin.more");
            Piece { w: self.g.width(label, c.bar_font, c.bar_bold).ceil() + 28.0,
                hit: Hit::PluginOverflow(z), d: D::Text(label.into(), c.bar_bold, Al::C) }
        });
        if !self.cfg.bar_more_order.is_empty() {
            for ids in &mut overflow {
                ids.sort_by_key(|&i| self.cfg.bar_more_order.iter().position(|id| id == &self.plugins.list[i].id).unwrap_or(usize::MAX));
            }
        }
        self.bar.overflow = overflow;
        let pics = ["#logo", "#apps", "#control", "#bell"].map(|k| self.builtin(k));
        let tk = tray::TASKS.lock().unwrap().clone();
        let mut eq = None;
        let mut slot_right: Option<i32> = None;
        let away = self.away();
        let pos = arrange_bar(&mut zones, plate.x + pad, plate.x + plate.w - pad, space);
        let cards = if c.float_islands {
            let cards = floating::plates(&zones, &pos, plate);
            self.bar.surf.glass_cards(if blur { &cards } else { &[] }, c.blur);
            cards
        } else { vec![] };
        for i in &mut tray { i.rect = RECT::default(); }

        let mut hits: Vec<(R, Hit)> = vec![];
        // 单独放的不参加拖动排序
        // 任务按钮增减：别的滑过去让位。其他时候位置变了（时间、网速变宽）照旧直接就位
        let now: Vec<String> = zones.iter().flatten().filter(|p| matches!(p.hit, Hit::Task(_) | Hit::Win(_))).map(|p| name(&p.hit)).collect();
        self.bar.go.still.set(!self.fx_ok());
        let fresh = !self.bar.surf.shown.get() || self.bar.tasks.is_empty();
        if now != self.bar.tasks {
            self.bar.flow = !fresh && self.bar.carry.is_none();
            // 关掉的忘掉：再打开时重新淡入
            for k in self.bar.tasks.iter().filter(|k| !now.contains(k)) {
                if self.bar.flow {
                    if let Some((r, _)) = self.bar.hits.iter().find(|(_, hit)| name(hit) == *k) {
                        self.bar.departures.borrow_mut().take(&self.bar.surf, &self.g, &self.bar.go, format!("exit{k}"), *r);
                    }
                }
                for prefix in ["x0", "k0", "h"] { self.bar.go.lose(&format!("{prefix}{k}")); }
            }
            self.bar.tasks = now;
        }
        let (b, st, g, plugins) = (&self.bar, &self.st, &self.g, &self.plugins.list);
        let drag = (!away).then(|| self.tray_drag.as_ref().filter(|d| d.on)).flatten();
        let drag_bar_idx = drag.filter(|d| d.from == TrayFrom::Bar).and_then(|d| {
            zones.iter().flatten().filter_map(|p| match p.hit { Hit::Tray(hw, u) => Some((hw, u)), _ => None }).position(|k| k == (d.hwnd, d.uid))
        });
        let (f, y, bh) = (c.bar_font, plate.y, plate.h);
        let mid = y + bh / 2.0;
        g.ink.set(b.ink);
        let (apart, mut runs) = (self.busy && b.carry.is_none() && b.hide == 0.0 && (full == 0.0 || full == 1.0) && (firm == 0.0 || firm == 1.0), vec![]);
        // 电量、音量、窗口标题这些变了不一定单独通知，每次都比一下，变了就一起补画
        let mark_of = |p: &Piece| {
            use std::hash::{Hash, Hasher};
            let mut m = std::hash::DefaultHasher::new();
            let win = |h: &isize| (*h, *h == self.fg, self.flash.contains(h), tk.get(h).map(|t| (t.progress, t.state)));
            match &p.d {
                D::Clock(a, z) => (a, z).hash(&mut m),
                D::Text(t, bold, _) => (t, bold).hash(&mut m),
                D::Status { .. } => (st.battery, c.st_percent, c.st_percent_pos, st.net as u8, vol_glyph(st.vol)).hash(&mut m),
                D::Desks => st.desks.hash(&mut m),
                D::Bell(n) => (*n > 0, c.dnd).hash(&mut m),
                D::Ime => self.ime_key().map(|k| k.0).hash(&mut m),
                D::Glyph(k) => k.hash(&mut m),
                D::Tray(i) => (tray[*i].rev, self.tray_blink.opacity(&tray[*i]).to_bits()).hash(&mut m),
                D::Task(i) => self.dock.items[*i].wins.iter().map(win).collect::<Vec<_>>().hash(&mut m),
                D::Win(_, h) => (win(h), self.wins.iter().find(|w| w.hwnd == *h).map(|w| &w.title)).hash(&mut m),
                D::Plug(i) => { let l = &plugins[*i].bar; (&l.text, &l.compact, l.icon, l.color, l.box_w.to_bits(), plugins[*i].anim).hash(&mut m) }
                D::Logo | D::User | D::Start | D::Line | D::TraySpace | D::Gap | D::Slot => {}
            }
            m.finish()
        };
        let laid = Laid {
            at: (b.surf.x, b.surf.y, b.surf.w, b.surf.h), scale: s, look, full, tone, ink: b.ink, lit: g.lit(),
            row: pos.iter().enumerate().flat_map(|(z, &(x, from, to))| zones[z][from..to].iter().scan(x, |x, p| { let at = *x; *x += p.w; Some((p.hit.clone(), at, p.w, mark_of(p))) })).collect(),
        };
        let rest = !appearing && !b.dirty && !b.flow && b.carry.is_none() && b.hide == 0.0 && !b.go.moving() && b.departures.borrow().is_empty()
            && drag.is_none() && b.plugin_drag.is_none() && !c.float_islands && !b.surf.lifted();
        let span = part.filter(|_| rest).and_then(|p| b.laid.as_ref()?.touched(&laid, p));
        // 正好切在两块之间：多留一点会切到旁边胶囊的圆角，边上的抗锯齿就和整条画的不一样
        let part = span.map(|(l, r)| R::new(l, 0.0, r - l, b.surf.h as f32 / s));
        let drawn = b.surf.try_draw_in(g, 255, part, |g| {
            if c.float_islands {
                for &(r, radius) in &cards {
                    if full < 1.0 { g.plate(r, radius, look); }
                    if full > 0.0 { g.fill(r, radius, rgba(tone, full)); }
                }
            } else if full >= 1.0 {} else if float || rad > 0.0 { g.plate(plate, rad, look); } else {
                // 底色跟着文字走：深色壁纸上是深底白字，不会发灰
                let t = g.wear(plate, g.tint(look.0, look.1));
                g.fill(plate, 0.0, match b.ink { _ if g.pal > 0 && look.0 != crate::config::CLEAR => t, 1 if see => rgba(0x1E1E20, t.a), 2 if see => rgba(0xF6F6F8, t.a), _ => t });
                if look.0 == crate::config::CLEAR { g.fade(plate, if g.lit() { rgba(0, 0.20) } else { rgba(0xFFFFFF, 0.22) }, c.low()); }
                else { g.trim(plate, c.low(), t.a); }
            }
            if !c.float_islands && full > 0.0 { g.fill(plate, rad, rgba(tone, full)); }
            let fg = g.fg();
            // 分组胶囊：每个区域一块，或每个模块一块
            let pill = |x: f32, w: f32| if w > 4.0 { g.fill(R::new(x, y + 2.0, w, bh - 4.0), (bh - 4.0) / 2.0, if g.lit() { rgba(0x1E1E20, 0.46) } else { rgba(0xFFFFFF, 0.58) }); };
            // 每一块：(内容, 自己的位置, 现在画在哪)
            let mut row: Vec<(&Piece, f32, f32)> = vec![];
            for (z, &(mut x, from, to)) in pos.iter().enumerate() { for p in &zones[z][from..to] { row.push((p, x, x)); x += p.w; } }
            // 点击范围延伸到屏幕边缘；拖动时也按各自的位置算
            hits = row.iter().filter(|p| !matches!(p.0.d, D::Gap | D::Line | D::Slot | D::TraySpace)).map(|p| (R::new(p.1, 0.0, p.0.w, h), p.0.hit.clone())).collect();
            // 拖动排序：拿着的跟着鼠标，同类的滑过去让位
            let mut held = None;
            if let Some(k) = &b.carry {
                let kind = |i: usize| std::mem::discriminant(&row[i].0.hit);
                held = row.iter().position(|p| name(&p.0.hit) == k.key);
                let same: Vec<usize> = (0..row.len()).filter(|i| held.is_some_and(|h| kind(*i) == kind(h))).collect();
                for &i in &same {
                    let (p, x, _) = row[i];
                    row[i].2 = if held == Some(i) {
                        let (a, z) = (row[same[0]], row[same[same.len() - 1]]);
                        k.xy((rubber(k.want(R::new(x, 0.0, p.w, h)).0, a.1, z.1 + z.0.w - p.w), 0.0), (x, 0.0)).0
                    } else { x + k.off(&name(&p.hit), x) };
                }
            }
            // 点击目标相同的有好几块时，按先后各认各的
            let mut met: HashMap<String, u32> = HashMap::new();
            let mut born: Vec<f32> = vec![1.0; row.len()];
            for (i, q) in row.iter_mut().enumerate().filter(|_| b.carry.is_none()) {
                if matches!(q.0.d, D::Gap | D::Line | D::Slot | D::TraySpace) { continue; }
                let id = name(&q.0.hit);
                let nth = { let n = met.entry(id.clone()).or_default(); *n += 1; *n - 1 };
                let (key, grow) = (format!("x{nth}{id}"), format!("k{nth}{id}"));
                let task = matches!(q.0.hit, Hit::Task(_) | Hit::Win(_));
                if !b.flow { b.go.put(&key, q.1); if task { b.go.put(&grow, 1.0); } continue; }
                q.2 = b.go.at(&key, q.1);
                if task { born[i] = b.go.come(&grow); }
            }
            let mut n = 0;
            for &(x, from, to) in pos.iter().filter(|_| !c.float_islands) {
                let v = &row[n..n + to - from];
                n += to - from;
                let solo = |p: &Piece| matches!(p.d, D::Gap | D::Line | D::Win(..) | D::Slot) || matches!(p.d, D::Plug(i) if self.plugins.list.get(i).is_some_and(|q| q.bar.box_w > 0.0));
                if c.bar_pill == 1 && !v.is_empty() && !v.iter().any(|p| matches!(p.0.d, D::Gap)) { pill(x, v.iter().map(|p| p.0.w).sum()); }
                if c.bar_pill == 2 {
                    // 连着的任务图标、托盘图标算一块
                    let kind = |p: &Piece| match p.d { D::Task(_) => 1, D::Tray(_) | D::TraySpace => 2, _ => 0 };
                    let mut k = 0;
                    while k < v.len() {
                        let (p, own, now) = v[k];
                        let mut n = 1;
                        while kind(p) != 0 && k + n < v.len() && kind(v[k + n].0) == kind(p) { n += 1; }
                        let w: f32 = v[k..k + n].iter().map(|p| p.0.w).sum();
                        if !solo(p) { pill(if kind(p) == 0 { now } else { own } + 1.5, w - 3.0); }
                        k += n;
                    }
                }
            }
            b.departures.borrow_mut().draw(g, &b.go);
            // 分两遍：拿着的最后画，压在别的上面
            for last in [false, true] {
                for (at, &(p, _, x)) in row.iter().enumerate().filter(|r| (Some(r.0) == held) == last) {
                    let r = R::new(x, y, p.w, bh);
                    if matches!(p.d, D::Status { .. }) && g.out(r, 4.0) { continue; }
                    if let D::Line = p.d { g.fill(R::new(x + 5.0, y + bh * 0.24, 1.0, bh * 0.52), 0.0, g.line()); continue; }
                    let hot = b.go.lit(&format!("h{}", name(&p.hit)), b.hover.as_ref() == Some(&p.hit));
                    if hot > 0.0 {
                        let color = g.hover();
                        let (dx, radius) = if c.float_islands { (1.5, (bh - 6.0) * 0.5) } else { (0.0, 5.0f32.max(rad - 3.0)) };
                        g.fill(R::new(r.x + dx, y + 3.0, r.w - dx * 2., bh - 6.0), radius, C { a: color.a * hot, ..color });
                    }
                    // 新出现的任务按钮淡入
                    let _born = Sheer::on(g, r, born[at]);
                    if let Some(k) = b.carry.as_ref().filter(|_| last) { g.lifted(R::new(x + 1.0, y + 2.5, p.w - 2.0, bh - 5.0), if c.bar_pill == 2 { bh / 2.0 - 2.5 } else { 6.0f32.max(rad - 2.5) }, k.lift()); }
                    match &p.d {
                        D::Slot => { slot_right = Some(self.screen.left + ((x + p.w) * s).round() as i32); continue; }
                        D::Gap | D::Line | D::TraySpace => continue,
                        D::Logo => match &pics[0] { Some(b) => { let n = bh.min(22.0) - 2.0; g.image(b, R::new(x + 18.0 - n / 2.0, mid - n / 2.0, n, n), 1.0) } None => logo(g, c.logo, x + 18.0, mid, fg, 1.0) },
                        D::User => {
                            let (name, pic) = crate::user::get();
                            let mut x = x + 7.0;
                            if c.bar_user != 2 {
                                let n = (bh - 10.0).min(24.0);
                                let q = R::new(x, mid - n / 2.0, n, n);
                                match Some(pic).filter(|p| !p.is_empty()).and_then(|p| self.icons.custom(p)) {
                                    Some(b) => g.image_round(&b, q, n / 2.0),
                                    None => { g.fill(q, n / 2.0, g.track()); g.glyph(0xE77B, q, n * 0.56, fg); }
                                }
                                x += n + 7.0;
                            }
                            if c.bar_user != 1 { g.text(name, R::new(x, y, r.x + p.w - 4.0 - x, bh), f, c.bar_bold, Al::L, fg); }
                        }
                        D::Start => {
                            let n = (bh - 16.0).clamp(16.0, 30.0);
                            match &pics[1] { Some(b) => g.image(b, R::new(x + (p.w - n) / 2.0, mid - n / 2.0, n, n), 1.0), None => logo(g, c.logo, x + p.w / 2.0, mid, g.accent, n / 15.0) }
                        }
                        D::Clock(time, date) => {
                            let (left, width) = (x + 10.0, p.w - 20.0);
                            if c.bar_h >= 40.0 {
                                g.text(time, R::new(left, mid - 17.0, width, 18.0), f, true, Al::R, fg);
                                g.text(date, R::new(left, mid + 1.0, width, 16.0), f - 1.0, c.bar_bold, Al::R, opacity(fg, 0.86));
                            } else {
                                let tw = (g.width(time, f, true) + 1.0).min(width);
                                g.text(date, R::new(left, y, (width - tw - 8.0).max(0.0), bh), f - 0.5, c.bar_bold, Al::L, opacity(fg, 0.9));
                                g.text(time, R::new(left + width - tw, y, tw, bh), f, true, Al::R, fg);
                            }
                        }
                        D::Task(i) => {
                            let it = &self.dock.items[*i];
                            // 按窗口列出时，这里只是启动图标，状态由窗口按钮表示
                            let list = c.listing();
                            let on = !list && it.wins.contains(&self.fg);
                            let q = R::new(x + 1.5, y + 3.0, p.w - 3.0, bh - 6.0);
                            if !list && it.wins.iter().any(|h| self.flash.contains(h)) { g.fill(q, 6.0, rgba(0xFF9F0A, 0.45)); } else if on { g.fill(q, 6.0, g.track()); }
                            let n = (bh - 16.0).clamp(16.0, if list { 22.0 } else { 30.0 });
                            let ir = R::new(x + (p.w - n) / 2.0, mid - n / 2.0 - if bh > 34.0 && !list { 1.0 } else { 0.0 }, n, n);
                            if it.k == K::Group { crate::dock::tile(g, ir.inset(-1.0), &self.minis(it, 64), 1.0); }
                            else { match self.icons.get(&it.icon_key(), if it.icon.is_empty() { &it.target } else { &it.icon }, it.wins.first().copied().unwrap_or(0), 64) {
                                Some(b) => g.image(&b, ir, 1.0),
                                None => g.fill(ir.inset(1.0), n * 0.22, g.track()),
                            } }
                            if list { continue; }
                            let state = it.wins.iter().filter_map(|h| tk.get(h)).find(|t| t.has_progress());
                            if let Some(t) = state { gauge(g, q, t, apart.then_some(&mut runs)); }
                            else if !it.wins.is_empty() { mark(g, &c, if c.dot_style == 0 { 2 } else { c.dot_style }, (x + p.w / 2.0, y + bh - 3.4), p.w - 14.0, on, false, true, it.wins.len()); }
                        }
                        D::Win(i, hw) => {
                            let it = self.dock.items[*i].of(*hw);
                            let on = *hw == self.fg;
                            let q = R::new(x + 1.5, y + 3.0, p.w - 3.0, bh - 6.0);
                            g.fill(q, 6.0, if self.flash.contains(hw) { rgba(0xFF9F0A, 0.45) } else if on { g.track() } else { g.card() });
                            let n = (bh - 16.0).clamp(14.0, 20.0);
                            let wide = p.w > n + 40.0;
                            let ir = R::new(if wide { x + 9.0 } else { x + (p.w - n) / 2.0 }, mid - n / 2.0, n, n);
                            match self.icons.get(&it.icon_key(), if it.icon.is_empty() { &it.target } else { &it.icon }, *hw, 64) {
                                Some(b) => g.image(&b, ir, 1.0),
                                None => g.fill(ir.inset(1.0), n * 0.22, g.track()),
                            }
                            if wide { g.text(self.wins.iter().find(|w| w.hwnd == *hw).map(|w| w.title.as_str()).unwrap_or(&it.name), R::new(ir.x + n + 7.0, y, p.w - n - 25.0, bh), f - 0.5, false, Al::L, fg); }
                            if let Some(t) = tk.get(hw).filter(|t| t.has_progress()) { gauge(g, q, t, apart.then_some(&mut runs)); }
                            else if on { mark(g, &c, if c.dot_style == 0 { 3 } else { c.dot_style }, (x + p.w / 2.0, y + bh - 3.4), p.w - 14.0, true, false, true, 1); }
                        }
                        D::Ime => {
                            let n = c.bar_icon + 1.0;
                            if let Some(b) = self.ime_icon() { g.image(&b, R::new(x + (p.w - n) / 2.0, mid - n / 2.0, n, n), 1.0); }
                        }
                        D::Text(s, bold, _) if matches!(p.hit, Hit::PluginOverflow(_)) => {
                            g.text(s, R::new(x + 7., y, p.w - 26., bh), f, *bold, Al::C, fg);
                            g.glyph(0xE70D, R::new(x + p.w - 17., y, 11., bh), 9., fg);
                        }
                        D::Text(s, bold, Al::C) => g.text(s, r, f, *bold, Al::C, fg),
                        D::Text(s, bold, _) => g.text(s, R::new(x + 10.0, y, p.w - 19.0, bh), f, *bold, Al::L, fg),
                        D::Glyph(k) => {
                            if p.hit == Hit::More && drag.is_some_and(|d| d.drop == TrayDrop::Collapse || d.over_more) {
                                let q = R::new(r.x + 1.0, y + 3.0, r.w - 2.0, bh - 6.0);
                                g.fill(q, 6.0, C { a: 0.22, ..g.accent });
                                g.stroke(q.inset(0.5), 6.0, g.accent, 1.2);
                            }
                            g.glyph(*k, r, 10.0, fg);
                        }
                        D::Desks => for i in 0..st.desks.0.min(9) {
                            let on = i == st.desks.1;
                            g.circle(x + 11.5 + i as f32 * 11.0, mid, if on { 3.6 } else { 2.6 }, if on { fg } else { g.fg2() });
                        },
                        D::Tray(i) => {
                            let ic = &mut tray[*i];
                            let n = c.bar_icon + 1.0;
                            let op = if drag.is_some_and(|d| (d.hwnd, d.uid) == (ic.hwnd, ic.uid)) { 0.35 } else { self.tray_blink.opacity(ic) };
                            if let Some(bm) = self.tray_pic(ic) { g.image(&bm, R::new(x + (p.w - n) / 2.0, mid - n / 2.0, n, n), op); }
                            let (l, t) = (self.screen.left, b.surf.y);
                            ic.rect = RECT { left: l + (x * s) as i32, top: t + (c.bar_gap * s) as i32, right: l + ((x + p.w) * s) as i32, bottom: t + ((c.bar_gap + bh) * s) as i32 };
                        }
                        D::Plug(i) => {
                            let l = &plugins[*i].bar;
                            if let Some(mode) = compact.get(i) {
                                let col=l.color.map(|k|rgba(k,1.)).unwrap_or(fg);
                                if *mode == adaptive::Mode::Icon {
                                    g.glyph(l.icon,r,c.bar_icon-1.,col);
                                } else {
                                    let mut label = r;
                                    label.x+=7.; label.w-=14.;
                                    if l.icon!=0 {
                                        g.glyph(l.icon,R::new(label.x,y,c.bar_icon,bh),c.bar_icon-1.,col);
                                        label.x+=c.bar_icon+5.; label.w-=c.bar_icon+5.;
                                    }
                                    g.text(&l.compact, label, f, c.bar_bold, Al::C, col);
                                }
                                continue;
                            }
                            if l.box_w > 0.0 {
                                let box_r = R::new(x + 2.0, y + 4.0, p.w - 4.0, bh - 8.0);
                                let rad_b = (box_r.h / 2.0).min(10.0);
                                g.fill(box_r, rad_b, g.card());
                                g.stroke(box_r.inset(0.4), (rad_b - 0.4).max(0.0), g.line(), 0.9);
                                if hot > 0.0 { let c = g.hover(); g.fill(box_r, rad_b, C { a: c.a * hot, ..c }); }
                                let col = l.color.map(|k| rgba(k, 1.0)).unwrap_or_else(|| g.fg2());
                                let mut tx = box_r.x + 10.0;
                                if l.icon != 0 { g.glyph(l.icon, R::new(tx, box_r.y, c.bar_icon, box_r.h), (c.bar_icon - 1.5).max(10.0), col); tx += c.bar_icon + 6.0; }
                                g.text(&l.text, R::new(tx, box_r.y, (box_r.x + box_r.w - 10.0 - tx).max(0.0), box_r.h), (f - 0.5).max(10.0), c.bar_bold, Al::L, col);
                                continue;
                            }
                            let col = l.color.map(|k| rgba(k, 1.0)).unwrap_or(fg);
                            let mut x = x + 7.0;
                            if l.icon != 0 { g.glyph(l.icon, R::new(x, y, c.bar_icon, bh), c.bar_icon - 1.0, col); x += c.bar_icon + 5.0; }
                            let tw = r.x + p.w - 6.0 - x - if plugins[*i].anim && !away { 24.0 } else { 0.0 };
                            if let Some((a, b)) = plugins[*i].rows(&l.text) {
                                let s = plugin_font(plugins[*i].bar_font, f, bh, true);
                                let h = s + 2.5;
                                g.text(a, R::new(x, mid - h, tw, h), s, c.bar_bold, Al::L, col);
                                g.text(b, R::new(x, mid, tw, h), s, c.bar_bold, Al::L, col);
                            } else {
                                let size = plugin_font(plugins[*i].bar_font, f, bh, false);
                                g.text(&l.text, R::new(x, y, tw, bh), size, c.bar_bold, Al::L, col);
                            }
                            if plugins[*i].anim && !away && eq.is_none() { eq = Some(R::new(r.x + p.w - 26.0, c.bar_gap, 20.0, bh)); }
                        }
                        D::Bell(n) => {
                            match &pics[3] { Some(b) => g.image(b, R::new(x + (p.w - c.bar_icon) / 2.0, mid - c.bar_icon / 2.0, c.bar_icon, c.bar_icon), if c.dnd { 0.45 } else { 1.0 }), None => g.glyph(if c.dnd { 0xE7ED } else { 0xEA8F }, r, c.bar_icon, fg) }
                            if *n > 0 && !c.dnd { g.circle(x + p.w / 2.0 + c.bar_icon * 0.32, mid - c.bar_icon * 0.30, 3.2, rgba(0xFF3B30, 1.0)); }
                        }
                        D::Status { outside } => {
                            let mut k = x + 3.0;
                            if let Some(state) = st.battery.filter(|_| c.st_battery) {
                                if let Some((label, w)) = outside {
                                    // 小缩放时电池接近占满槽位，给百分号留出 3 个物理像素。
                                    g.text(label, R::new(k, y, w - 3.0 / s, bh), f - 1.0, false, Al::R, fg);
                                    k += w;
                                }
                                battery(g, R::new(k, y, BATTERY_SLOT, bh), s, state, c.st_percent && outside.is_none(), fg);
                                k += BATTERY_SLOT;
                            }
                            if c.st_net {
                                network(g, k + (c.bar_icon + 11.0) * 0.5, mid, c.bar_icon, st.net, fg);
                                k += c.bar_icon + 11.0;
                            }
                            if c.st_volume {
                                g.glyph(vol_glyph(st.vol), R::new(k, y, c.bar_icon + 11.0, bh), c.bar_icon, fg);
                                k += c.bar_icon + 11.0;
                            }
                            if c.st_control {
                                if let Some(b) = &pics[2] {
                                    g.image(b, R::new(k + 5.5, mid - c.bar_icon / 2.0, c.bar_icon, c.bar_icon), 1.0);
                                } else {
                                    control_icon(g, k + (c.bar_icon + 11.0) / 2.0, mid, c.bar_icon, fg);
                                }
                            }
                        }
                    }
                }
            }
            if let Some(lx) = b.plugin_drag.as_ref().and_then(|d| d.bar_line()) {
                g.fill(R::new(lx - 1.5, y + 4., 3., bh - 8.), 1.5, g.accent);
            }
            if let Some(d) = drag {
                if let TrayDrop::Bar(idx, lx) = d.drop {
                    if d.from == TrayFrom::Pop || drag_bar_idx != Some(idx) {
                        g.fill(R::new(lx - 1.5, y + 4.0, 3.0, bh - 8.0), 1.5, g.accent);
                    }
                }
            }
        });
        g.ink.set(0);
        self.bar.laid = drawn.then_some(laid);
        #[cfg(feature = "shot")] { self.bar.patched = part; }
        if !away {
            tray::set_rects(&tray);
            // 收起来的图标，应用问位置时答这个按钮
            let (l, t) = (self.screen.left, self.bar.surf.y);
            *tray::MORE.lock().unwrap() = hits.iter().find(|h| h.1 == Hit::More).map(|(r, _)| RECT { left: l + (r.x * s) as i32, top: t + (r.y * s) as i32, right: l + ((r.x + r.w) * s) as i32, bottom: t + ((r.y + r.h) * s) as i32 });
            *tray::BAR.lock().unwrap() = Some((RECT { left: self.screen.left, top, right: self.screen.right, bottom: top + (h * s).round() as i32 }, if c.low() { 3 } else { 1 }));
        }
        let slot_host = slot_right.map(|slot_right| {
            let bar_rc = RECT {
                left: self.screen.left + (plate.x * s).round() as i32,
                top: self.bar.surf.y + (plate.y * s).round() as i32,
                right: self.screen.left + ((plate.x + plate.w) * s).round() as i32,
                bottom: self.bar.surf.y + ((plate.y + plate.h) * s).round() as i32,
            };
            tray::SlotHost { bar: bar_rc, slot_right, scale: s, visible: true }
        });
        self.place_slot(slot_host);
        // 完全收起时 surf 不可见。首次绘制的 show(true) 会提顶，随后再恢复插件和各屏弹层。
        if appearing && self.bar.surf.shown.get() { self.raise_view_chrome(&self.bar.surf); }
        self.bar.hits = hits;
        self.sync_tray_tip(TrayFrom::Bar);
        if self.bar.carry.as_ref().is_some_and(|c| c.drawn()) { self.bar.carry = None; }
        if self.bar.flow && !self.bar.go.sliding() { self.bar.flow = false; }
        if !away && was != (self.bar.plate, self.bar.ink) && self.island.is_some() { self.island_draw(); }
        // 动画层跟着内容移动；出现或消失时才需要重新安排
        let from = (self.bar.surf.x, self.bar.surf.y);
        self.bar.sweep.set(runs, from, self.scale);
        if !away && self.bar.eq != eq { self.bar.eq = eq; self.anim(); }
    }

    pub fn bar_hit(&self, x: i32, y: i32) -> Option<Hit> {
        let (x, y) = self.bar.surf.to_logical(x, y);
        self.bar.hits.iter().find(|h| h.0.has(x, y)).map(|h| h.1.clone())
    }

    /// 任务按钮对应的 Dock 条目
    pub fn bar_item(&self, h: &Hit) -> Option<usize> {
        match h { Hit::Task(k) => self.dock.items.iter().position(|i| i.key == *k), Hit::Win(w) => self.dock.items.iter().position(|i| i.wins.contains(w)), _ => None }
    }
    /// 条目在栏上的位置：鼠标正指着它的某个窗口按钮时用那个按钮
    pub fn task_rect(&self, i: usize) -> R {
        if let Some(h) = self.bar.hover.as_ref().filter(|h| self.bar_item(h) == Some(i)) { return self.bar.rect(h); }
        self.bar.rect(&Hit::Task(self.dock.items[i].key.clone()))
    }

    pub fn bar_down(&mut self, b: u8, x: i32, y: i32, dbl: bool) {
        self.tray_hover(TrayFrom::Bar, None);
        self.home(|a| a.close_win_v_clips());
        let hit = self.bar_hit(x, y);
        if b == 0 && !dbl && self.cfg.tray_drag && !self.away() {
            if let Some(Hit::Tray(hw, u)) = hit {
                if !matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) { self.close_pop(); }
                self.tray_drag_start(hw, u, TrayFrom::Bar, self.bar.surf.hwnd, self.bar.surf.x + x, self.bar.surf.y + y);
                return;
            }
        }
        // 插件只有左键能拖，右键照旧按下就出菜单
        if b == 0 {
            if let Some(Hit::Plug(i)) = hit {
                return self.start_plugin_drag(i, false, x, y);
            }
        }
        if let Some(h @ (Hit::Task(_) | Hit::Win(_) | Hit::Tray(..))) = hit {
            if matches!(h, Hit::Task(_) | Hit::Win(_)) {
                if self.pop.is_some() { self.take_front(); }
                self.untimer(crate::app::T_HOVER);
                self.dock.armed = false;
                self.dock.hover_mute = self.bar_item(&h).map(|i| (self.dock.items[i].key.clone(), crate::dock::cursor_pt()));
            }
            self.bar.hold = Some(Hold { hit: h.clone(), b, x: self.bar.surf.to_logical(x, y).0, on: false, tray_owner: None });
            unsafe { SetCapture(self.bar.surf.hwnd); }
            if let Hit::Tray(hw, u) = h {
                let pt = self.bar.surf.screen_point(x, y);
                self.close_pop();
                self.tray_send((hw, u), b, if dbl { tray::Phase::Dbl } else { tray::Phase::Down }, pt, None);
            }
            return;
        }
        self.bar_click(if dbl { 3 } else { b }, x, y);
    }
    pub fn bar_up(&mut self, b: u8, x: i32, y: i32) {
        if self.plugin_drag_up(self.bar.surf.hwnd.0 as isize, b, x, y) { return; }
        let Some(d) = self.bar.hold.take() else { return };
        if !self.bar.cursor_over() { self.bar.mouse = false; }
        self.bar.dirty = true;
        unsafe { let _ = ReleaseCapture(); }
        if d.on {
            if let Some(c) = &mut self.bar.carry { c.release(); }
            if matches!(d.hit, Hit::Task(_)) { self.save_pins(); self.cfg.save(); self.sync_dock(); }
            self.bar.hover = self.bar_hit(x, y);
            return self.draw_bar();
        }
        if d.b != b { return; }
        let hit = self.bar_hit(x, y);
        // 右键按住期间可能重新登记，交给 tray_send 核实收到按下的是哪个图标。
        if d.tray_owner.is_none() && hit.as_ref() != Some(&d.hit) { return; }
        if let Some(Hit::Tray(hw, u)) = hit {
            self.tray_send((hw, u), b, tray::Phase::Up, self.bar.surf.screen_point(x, y), d.tray_owner);
        } else if d.tray_owner.is_none() {
            self.bar_click(b, x, y);
        }
    }
    /// 拖到一半鼠标被抢走（弹出了系统对话框、锁屏）：就地放下，不会一直粘在鼠标上
    pub fn bar_lost(&mut self) {
        if self.bar.hold.as_ref().is_some_and(|d| d.on) { self.bar_up(0, -1, -1); }
        // 按下就弹出的菜单可能接管鼠标，松开会交给菜单，不再交给顶栏。
        else if self.bar.hold.as_ref().is_some_and(|d| d.tray_owner.is_some()) { self.bar.hold = None; }
    }
    /// 按住任务按钮拖动：越过哪个就排到哪里。返回是否正在按住
    pub fn bar_drag(&mut self, x: i32, y: i32) -> bool {
        let lx = self.bar.surf.to_logical(x, y).0;
        let Some(d) = &mut self.bar.hold else { return false };
        // 顶栏的合并任务按钮和 Dock 共用固定顺序。
        if d.b != 0 || matches!(d.hit, Hit::Tray(..)) || self.cfg.dock_lock && matches!(d.hit, Hit::Task(_)) { return true; }
        if !d.on {
            if (lx - d.x).abs() <= 8.0 { return true; }
            d.on = true;
            let hit = d.hit.clone();
            self.untimer(crate::app::T_HOVER);
            self.close_pop();
            self.bar.carry = Some(Carry::new(&name(&hit), (lx, 0.0)));
            self.bar.hover = Some(hit);
            // 先按原来的先后画一次，记下各自从哪里出发
            self.draw_bar();
        }
        let (Some(hit), Some(c)) = (self.bar.hold.as_ref().map(|d| d.hit.clone()), &mut self.bar.carry) else { return true };
        c.nudge((lx, 0.0));
        // 只在同类之间排
        let (rs, hs): (Vec<R>, Vec<Hit>) = self.bar.hits.iter().filter(|h| std::mem::discriminant(&h.1) == std::mem::discriminant(&hit)).cloned().unzip();
        let Some(from) = hs.iter().position(|h| *h == hit) else { return true };
        let to = slot(&rs, from, c.want(rs[from]).0);
        if to == from { return true; }
        match (&hit, &hs[to]) {
            (a @ Hit::Task(_), b @ Hit::Task(_)) => if let (Some(i), Some(j)) = (self.bar_item(a), self.bar_item(b)) {
                self.shift_item(i, j);
                // 固定的和没固定的不能混排，这时没有换成
                if self.bar_item(a) != Some(i) { self.dock.dirty = true; self.draw_bar(); }
            },
            (Hit::Win(a), Hit::Win(b)) => {
                let at = |h: &isize| self.win_order.iter().position(|x| x == h);
                if let (Some(i), Some(j)) = (at(a), at(b)) { let h = self.win_order.remove(i); self.win_order.insert(j, h); self.draw_bars(); }
            }
            _ => {}
        }
        true
    }
    /// 把启用的插件排到同一处的另一个插件那里；拖动时连续调用，松手后才保存
    pub fn plug_move(&mut self, id: &str, to: &str) { self.cfg.plug_move(id, to, &self.plugins.row(id)); }

    pub fn ime_fallback(&mut self) {
        let r = self.bar.rect(&Hit::ImeProvider);
        if r.w > 0.0 { self.open(Kind::Menu(ime_unavailable_menu()), At::Mid(r.x + r.w / 2.0)); }
    }
    /// btn：0 左 1 右 2 中 3 双击
    pub fn bar_click(&mut self, btn: u8, x: i32, y: i32) {
        self.home(|a| a.close_win_v_clips());
        let Some(h) = self.bar_hit(x, y) else {
            self.close_pop();
            if btn == 3 {
                match self.cfg.bar_dbl {
                    1 => { let f = self.front(); if f != 0 { tasks::zoom(f); } }
                    2 => { let w = (self.screen.right - self.screen.left) as f32 / self.scale; self.open(Kind::Apps, At::Mid(w / 2.0)); }
                    3 => tasks::system(":desktop"),
                    4 => self.command(":taskmgr", ""),
                    _ => {}
                }
                return;
            }
            // 空白处右键：顶栏菜单
            if btn == 1 { let p = self.bar.surf.to_logical(x, y).0; let m = self.bar_self_menu(); self.open(Kind::Menu(m), At::Below(p)); }
            return;
        };
        let r = self.bar.rect(&h);
        if let Hit::Task(_) | Hit::Win(_) = &h {
            let Some(i) = self.bar_item(&h) else { return };
            self.untimer(crate::app::T_HOVER);
            self.dock.armed = false;
            self.dock.hover_mute = Some((self.dock.items[i].key.clone(), crate::dock::cursor_pt()));
            if let (Hit::Win(w), 0 | 3) = (&h, btn) {
                let w = *w;
                self.step_out();
                self.close_pop();
                if w == self.fg && !unsafe { IsIconic(tasks::hw(w)) }.as_bool() { if self.cfg.click_min { self.win_min(w); } } else { self.win_show(w); }
                return;
            }
            if let (Hit::Win(w), 2, 1) = (&h, btn, self.cfg.middle) { return self.win_close(*w); }
            return match btn { 1 => { let m = match &h { Hit::Win(w) => self.item_menu(self.dock.items[i].of(*w)), _ => self.dock_menu(i) }; self.open(Kind::Menu(m), At::Mid(r.x + r.w / 2.0)) } 2 => self.dock_middle(i), _ => self.dock_click(i) };
        }
        if btn == 1 && h == Hit::Start { return self.logo_menu(true, r.x); }
        if btn == 1 && h == Hit::Clock { return self.open_notes(); }
        if btn == 1 && h == Hit::More {
            let mut m = vec![mi(t!("bar.tray.drag"), Act::Toggle("tray_drag")).check(self.cfg.tray_drag)];
            if !self.cfg.trays.is_empty() || !self.cfg.tray_order.is_empty() { m.push(mi(t!("bar.tray.reset"), Act::TrayAuto)); }
            m.push(mi(t!("bar.tray.settings"), Act::Goto(crate::settings::TRAY)));
            return self.toggle(Kind::Menu(m), At::BelowRight(r.x + r.w + 60.0));
        }
        if btn == 1 && h == Hit::Control {
            let f = |t: &str, k: &'static str, on: bool| mi(t, Act::Toggle(k)).check(on);
            let c = &self.cfg;
            let m = vec![f(t!("bar.show.battery"), "st_battery", c.st_battery), f(t!("bar.show.percent"), "st_percent", c.st_percent), f(t!("bar.show.net"), "st_net", c.st_net), f(t!("bar.show.volume"), "st_volume", c.st_volume), mi(t!("bar.show.control"), Act::Goto(crate::settings::CONTROL)), mi(t!("menu.settings"), Act::Settings)];
            return self.toggle(Kind::Menu(m), At::Below(r.x));
        }
        match h {
            Hit::Start => { let at = self.start_at(); self.toggle(Kind::Apps, at) }
            Hit::Logo => self.logo_menu(btn == 1, r.x),
            Hit::User => self.toggle(Kind::Menu(self.user_menu()), At::Below(r.x)),
            Hit::App => self.toggle(Kind::Menu(self.app_menu()), At::Below(r.x)),
            Hit::Edit => self.toggle(Kind::Menu(edit_menu()), At::Below(r.x)),
            Hit::Window => self.toggle(Kind::Menu(self.window_menu()), At::Below(r.x)),
            Hit::Native(i) => { let m = self.native_popup(i); self.toggle(Kind::Menu(m), At::Below(r.x)) }
            Hit::PluginOverflow(z) => {
                let menu = self.plugin_overflow_menu(z, r);
                self.toggle(Kind::Menu(menu),At::Mid(r.x+r.w/2.));
            }
            Hit::More => self.toggle(Kind::Tray, At::BelowRight(r.x + r.w + 60.0)),
            Hit::ImeSystem if btn == 1 => self.open(Kind::Menu(ime_menu()), At::Mid(r.x + r.w / 2.0)),
            Hit::ImeProvider if btn == 1 => {
                self.close_pop();
                let b = &self.bar.surf;
                let px = |n: f32| (n * b.scale).round() as i32;
                let area = RECT { left: b.x + px(r.x), top: b.y + px(r.y), right: b.x + px(r.x + r.w), bottom: b.y + px(r.y + r.h) };
                sys::ime_context(b.hwnd.0 as isize, unsafe { GetForegroundWindow() }.0 as isize, self.st.tip, POINT { x: b.x + x, y: b.y + y }, area);
            }
            Hit::ImeSystem | Hit::ImeProvider => { self.close_pop(); tasks::keys(&[VK_LWIN, VK_SPACE]); }
            Hit::Desk => { self.close_pop(); tasks::keys(&[VK_LWIN, VK_TAB]); }
            Hit::Control => self.open_control(At::BelowRight(r.x + r.w)),
            Hit::Clock => self.toggle(Kind::Clock, At::BelowRight(r.x + r.w)),
            Hit::Bell => self.open_notes(),
            Hit::Plug(i) => {
                if btn == 1 || !self.activate_bar_plugin(i, r) {
                    let m = self.plugin_menu(i);
                    self.toggle(Kind::Menu(m), At::Below(r.x));
                }
            }
            Hit::Tray(..) | Hit::Gap | Hit::Task(_) | Hit::Win(_) => {}
        }
    }

    /// 顶栏和“更多”共用左键动作。没有主动作时，由调用处在对应位置打开菜单。
    pub(crate) fn activate_bar_plugin(&mut self, i: usize, r: R) -> bool {
        let Some(p) = self.plugins.list.get(i) else { return false };
        match p.panel.as_str() {
            "monitor" => self.open_monitor(At::BelowRight(r.x + r.w)),
            "custom" => {
                let at = if p.panel_float { At::Spot } else { At::Mid(r.x + r.w / 2.) };
                let id = p.id.clone();
                self.open_panel(&id, at);
            }
            _ if (!p.js.is_empty() || !p.replaces.is_empty()) && !(p.bar.act.is_empty() && p.bar.open.is_empty()) => {
                let (id, l) = (p.id.clone(), p.bar.clone());
                self.close_pop();
                if l.act.is_empty() { self.command(&l.open, &l.args) } else { self.plugins.act(self.ctl, &id, &l.act, "") }
            }
            _ => return false,
        }
        true
    }

    /// 从开始按钮打开应用面板的位置：按钮靠左时贴着它，否则在屏幕中间
    pub fn start_at(&self) -> At {
        let w = (self.screen.right - self.screen.left) as f32 / self.scale;
        let r = self.bar.rect(&Hit::Start);
        if r.x < w * 0.22 { At::Below(r.x.max(8.0)) } else { At::Mid(w / 2.0) }
    }

    /// 左键唤醒（包括拖动判定结束后的点击）：按下和松开一起补上。
    pub fn tray_click(&mut self, hw: isize, uid: u32, btn: u8) {
        let pt = crate::dock::cursor_pt();
        self.tray_send((hw, uid), btn, tray::Phase::Down, pt, None);
        self.tray_send((hw, uid), btn, tray::Phase::Up, pt, None);
    }
    /// 坐标来自本次鼠标消息。等队列处理到点击时，光标可能已经移开。
    pub(crate) fn tray_send(&mut self, (hw, uid): (isize, u32), btn: u8, ph: tray::Phase, pt: (i32, i32), owner: Option<tray::MenuPress>) {
        let i = tray::ICONS.lock().unwrap().iter().find(|i| i.hwnd == hw && i.uid == uid).cloned();
        let Some(i) = i else { return };
        if owner.is_some_and(|pressed| !pressed.matches(&i)) { return; }
        if btn == 1 { self.tray_at = Some(std::time::Instant::now()); crate::fx::hush(); }
        if btn == 1 && matches!(ph, tray::Phase::Down) {
            let pressed = Some(tray::MenuPress::new(&i));
            if let Some(m) = &mut self.tray_menu { m.press = pressed; }
            else if let Some(hold) = &mut self.bar.hold { hold.tray_owner = pressed; }
            tray::request_callback(&i);
        }
        if i.cbmsg != 0 && btn == 0 && !matches!(ph, tray::Phase::Up) && self.genie_ok() && !crate::fx::prep_hwnd(hw) && self.cfg.genie_tray {
            if let Some(w) = crate::fx::visible_main(hw) {
                let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
                if !self.no_fx.contains(&w) && crate::fx::allow_tray_press(w, now) {
                    let was_fg = w == self.fg || unsafe { GetForegroundWindow() } == tasks::hw(w);
                    let s = self.spot_out(w);
                    let _ = crate::fx::send(crate::fx::Cmd::TrayHide(w, s, was_fg));
                }
            }
        }
        // 点托盘图标时，系统任务栏自己会成为前台窗口，随后主人点哪里前台都会变。不少应用的菜单（ToDesk 这类自绘、
        // 不抢前台的弹窗）就靠「前台变了」来收起。顶栏点了不激活，前台还是原来那个应用，主人再点它时前台没变，菜单就一直挂着。
        // 所以和任务栏一样先成为前台；面板里点的不用，面板本来就是前台
        if !matches!(ph, tray::Phase::Up) && !cfg!(feature = "shot") {
            unsafe {
                if crate::taskbar::pid_of(GetForegroundWindow()) != std::process::id() { let _ = SetForegroundWindow(self.ctl); }
            }
        }
        // 不知道点击发给谁：应用只在第一次登记时说明，我们启动得比它晚、请它重新登记又不理会，就无从得知。
        // 左键改成直接打开它：有窗口就切过去，没有就再启动一次（这类常驻程序再启动多半是把自己的窗口叫出来）
        if i.cbmsg == 0 {
            if !matches!(ph, tray::Phase::Up) { return; }
            if i.hotplug() {
                // 只收到图标更新、没有点击回调时，交给系统的安全删除硬件对话框。
                if btn < 2 { tasks::launch(r"%SystemRoot%\System32\rundll32.exe", "shell32.dll,Control_RunDLL hotplug.dll"); }
            } else if i.exe.to_lowercase().ends_with("\\securityhealthsystray.exe") {
                if btn < 2 { tasks::launch("windowsdefender:", ""); }
            } else if btn == 0 && !i.exe.is_empty() {
                match self.wins.iter().find(|w| w.exe.eq_ignore_ascii_case(&i.exe)).map(|w| w.hwnd) {
                    Some(h) => self.win_show(h),
                    None if i.shadow_lock() => {} // 无回调时不能再启动一个锁屏进程
                    None if i.aumid.contains('!') => tasks::launch(&format!("shell:AppsFolder\\{}", i.aumid), ""),
                    // 有的托盘程序只管图标，界面是另一个程序，再启动它没有用，还可能被它的自我保护拒绝（火绒就是）
                    None => tasks::open_tray_app(i.exe.clone()),
                }
            }
            return;
        }
        // 按下时还没有回调，松手前补登记成功了。只给核实过的同一图标补发按下。
        if owner.is_some_and(|press| press.waiting) { tray::click(&i, btn, tray::Phase::Down, pt.0, pt.1); }
        tray::click(&i, btn, ph, pt.0, pt.1);
    }

    pub fn tray_drag_start(&mut self, hwnd: isize, uid: u32, from: TrayFrom, cap: HWND, sx: i32, sy: i32) {
        let ic = tray::snap(|_| true);
        let Some(icon) = ic.iter().find(|i| (i.hwnd, i.uid) == (hwnd, uid)) else { return };
        self.tray_drag = Some(TrayDrag {
            hwnd, uid, pic: self.tray_pic(icon), from, cap, start: (sx, sy),
            on: false, drop: TrayDrop::None, ghost: None, badge: 255, opened: false, over_more: false,
        });
        unsafe { SetCapture(cap); }
    }

    fn drag_screen(&self, h: isize, x: i32, y: i32) -> Option<(i32, i32)> {
        if h == self.bar.surf.hwnd.0 as isize { Some((self.bar.surf.x + x, self.bar.surf.y + y)) }
        else { self.pop.as_ref().filter(|p| p.surf.hwnd.0 as isize == h).map(|p| (p.surf.x + x, p.surf.y + y)) }
    }

    /// 使用上次真正画出的图标来分配面板和拖动位置。图标数组在刷新时可能重排。
    pub(crate) fn visible_tray(&self, icons: &[tray::Icon]) -> (Vec<usize>, Vec<usize>) {
        let (mut show, mut rest) = self.cfg.tray_view(icons);
        if !self.dock_fill() && self.bar.hits.iter().any(|(_, h)| *h == Hit::More) {
            show.retain(|&i| {
                let icon = &icons[i];
                if self.bar.hits.iter().any(|(_, h)| *h == Hit::Tray(icon.hwnd, icon.uid)) { true }
                else { rest.push(i); false }
            });
        }
        (show, rest)
    }
    fn tray_drop_at(&self, d: &TrayDrag, sx: i32, sy: i32) -> (TrayDrop, bool) {
        let s = self.scale;
        if let Some(p) = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Tray) && p.tab == 0) {
            let (px, py) = ((sx - p.surf.x) as f32 / s, (sy - p.surf.y) as f32 / s);
            let (pw, ph) = (p.surf.w as f32 / s - 2.0 * M, p.surf.h as f32 / s - 2.0 * M);
            let ic = tray::snap(|_| true);
            let (_, rest) = self.visible_tray(&ic);
            let peers = rest.iter().filter(|&&i| (ic[i].hwnd, ic[i].uid) != (d.hwnd, d.uid)).count();
            if let Some(idx) = tray_drop_pop(px, py, pw, ph, peers, d.from == TrayFrom::Bar) {
                return (TrayDrop::Pop(idx), false);
            }
        }
        let (bx, by) = ((sx - self.bar.surf.x) as f32 / s, (sy - self.bar.surf.y) as f32 / s);
        let (bh, low) = (self.cfg.bar_total(), self.cfg.low());
        let more = self.bar.hits.iter().find(|h| h.1 == Hit::More).map(|h| h.0);
        let trays: Vec<(R, isize, u32)> = self.bar.hits.iter().filter_map(|(r, h)| match *h { Hit::Tray(hw, u) => Some((*r, hw, u)), _ => None }).collect();
        let in_y = if low { by >= -18.0 && by <= bh + 10.0 } else { by >= -10.0 && by <= bh + 18.0 };
        let over_more = in_y && d.from == TrayFrom::Bar && more.is_some_and(|m| bx >= m.x - 6.0 && bx <= m.x + m.w + 4.0);
        (tray_drop_bar(bx, by, bh, low, d.from, (d.hwnd, d.uid), more, &trays), over_more)
    }

    fn tray_drag_ghost(&mut self, sx: i32, sy: i32) {
        let s = self.scale;
        let (gw, gh) = ((104.0 * s).round() as i32, (62.0 * s).round() as i32);
        let (gx, gy) = (sx - (52.0 * s).round() as i32, sy - (20.0 * s).round() as i32);
        let Some(d) = &mut self.tray_drag else { return };
        let badge: u8 = match (d.from, d.drop) {
            (TrayFrom::Bar, TrayDrop::Collapse | TrayDrop::Pop(_)) => 2,
            (TrayFrom::Pop, TrayDrop::Bar(..)) => 3,
            (_, TrayDrop::Bar(..) | TrayDrop::Pop(_)) => 1,
            _ => 0,
        };
        if d.ghost.is_none() {
            d.ghost = Surface::bare(SURF_CLASS, false, s).ok().inspect(|surf| surf.pass());
        }
        let Some(ghost) = d.ghost.as_mut() else { return };
        if d.badge == badge && ghost.shown.get() {
            ghost.shift(gx, gy);
            return;
        }
        d.badge = badge;
        let pic = d.pic.clone();
        let ic_size = (self.cfg.bar_icon + 3.0).clamp(16.0, 22.0);
        ghost.place(gx, gy, gw, gh);
        ghost.draw(&self.g, |g| {
            let tile = R::new(36.0, 4.0, 32.0, 32.0);
            let bg = if g.dark { rgba(0x323235, 0.94) } else { rgba(0xFAFAFC, 0.96) };
            let bd = if badge > 0 { g.accent } else if g.dark { rgba(0xFFFFFF, 0.24) } else { rgba(0, 0.14) };
            g.fill(tile, 9.0, bg);
            g.stroke(tile.inset(0.6), 9.0, bd, if badge > 0 { 1.5 } else { 0.9 });
            if let Some(bm) = &pic {
                g.image(bm, R::new(52.0 - ic_size / 2.0, 20.0 - ic_size / 2.0, ic_size, ic_size), 1.0);
            }
            let tag = match badge { 2 => Some(t!("bar.tray.stow")), 3 => Some(t!("bar.tray.keep")), _ => None };
            if let Some(t) = tag {
                let tw = g.width(t, 10.5, false) + 14.0;
                let pill = R::new(52.0 - tw / 2.0, 40.0, tw, 18.0);
                g.fill(pill, 9.0, g.accent);
                g.text(t, pill, 10.5, false, Al::C, rgba(0xFFFFFF, 1.0));
            }
        });
        ghost.raise();
    }

    pub fn tray_drag_move(&mut self, h: isize, x: i32, y: i32) -> bool {
        if self.tray_drag.as_ref().is_none_or(|d| d.cap.0 as isize != h) { return false; }
        let Some((sx, sy)) = self.drag_screen(h, x, y) else { return true };
        let mut started = false;
        if let Some(d) = &mut self.tray_drag {
            if !d.on {
                if ((sx - d.start.0).abs() + (sy - d.start.1).abs()) as f32 <= 7.0 * self.scale { return true; }
                d.on = true;
                started = true;
            }
        }
        if started {
            self.bar.hover = None;
            self.untimer(crate::app::T_HOVER);
        }
        let (drop, over_more) = {
            let d = self.tray_drag.as_ref().unwrap();
            self.tray_drop_at(d, sx, sy)
        };
        let (changed, was_more) = {
            let d = self.tray_drag.as_mut().unwrap();
            let c = d.drop != drop || d.over_more != over_more;
            let wm = d.over_more;
            (d.drop, d.over_more) = (drop, over_more);
            (c, wm)
        };
        if over_more && !matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) {
            if !was_more { self.timer(crate::app::T_TRAY_OPEN, 220); }
        } else if was_more {
            self.untimer(crate::app::T_TRAY_OPEN);
        }
        self.tray_drag_ghost(sx, sy);
        if started || changed {
            self.draw_bar();
            if matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) { self.draw_pop(); }
            if let Some(g) = self.tray_drag.as_ref().and_then(|d| d.ghost.as_ref()) { g.raise(); }
        }
        true
    }

    pub fn tray_drag_open_pop(&mut self) {
        let ok = self.tray_drag.as_ref().is_some_and(|d| d.on && d.from == TrayFrom::Bar && d.over_more)
            && !matches!(self.pop, Some(Popup { kind: Kind::Tray, .. }));
        if !ok { return; }
        let r = self.bar.rect(&Hit::More);
        if r.w <= 0.0 { return; }
        if let Some(d) = &mut self.tray_drag { d.opened = true; }
        self.open(Kind::Tray, At::BelowRight(r.x + r.w + 60.0));
        if let Some(g) = self.tray_drag.as_ref().and_then(|d| d.ghost.as_ref()) { g.raise(); }
    }

    pub fn tray_drag_up(&mut self, h: isize, b: u8, x: i32, y: i32) -> bool {
        if self.tray_drag.as_ref().is_none_or(|d| d.cap.0 as isize != h) { return false; }
        if b != 0 { return true; }
        let pt = self.drag_screen(h, x, y);
        let Some(d) = self.tray_drag.take() else { return false };
        if !self.bar.cursor_over() { self.bar.mouse = false; }
        self.bar.dirty = true;
        self.untimer(crate::app::T_TRAY_OPEN);
        unsafe { let _ = ReleaseCapture(); }
        if !d.on {
            let same = match d.from {
                TrayFrom::Bar => self.bar_hit(x, y) == Some(Hit::Tray(d.hwnd, d.uid)),
                TrayFrom::Pop => self.pop.as_mut().is_some_and(|p| {
                    p.mouse = p.surf.to_logical(x, y);
                    p.hit_act().is_some_and(|a| matches!(a, Act::Tray(hw, u) if (hw, u) == (d.hwnd, d.uid)))
                }),
            };
            if same { self.close_pop(); self.tray_click(d.hwnd, d.uid, 0); }
            self.draw_bar();
            return true;
        }
        let drop = pt.map(|(sx, sy)| self.tray_drop_at(&d, sx, sy).0).unwrap_or(d.drop);
        let ic = tray::snap(|_| true);
        if let Some(live) = ic.iter().find(|i| (i.hwnd, i.uid) == (d.hwnd, d.uid)) {
            let key = self.cfg.tray_key(live, &ic);
            let (bar_vis, pop_vis) = self.visible_tray(&ic);
            let peers = |v: &[usize]| -> Vec<String> {
                v.iter().filter(|&&i| (ic[i].hwnd, ic[i].uid) != (d.hwnd, d.uid)).map(|&i| self.cfg.tray_key(&ic[i], &ic)).collect()
            };
            match drop {
                TrayDrop::Bar(idx, _) => {
                    let p = peers(&bar_vis);
                    if d.from == TrayFrom::Pop { self.cfg.keep_tray(&key, true, &ic); }
                    self.cfg.move_tray(&key, &p, idx);
                    self.cfg.save();
                }
                TrayDrop::Pop(idx) => {
                    let p = peers(&pop_vis);
                    if d.from == TrayFrom::Bar { self.cfg.keep_tray(&key, false, &ic); }
                    self.cfg.move_tray(&key, &p, idx);
                    self.cfg.save();
                }
                TrayDrop::Collapse if d.from == TrayFrom::Bar => {
                    let p = peers(&pop_vis);
                    self.cfg.keep_tray(&key, false, &ic);
                    self.cfg.move_tray(&key, &p, p.len());
                    self.cfg.save();
                }
                _ => {}
            }
        }
        let (_, rest_after) = self.visible_tray(&ic);
        if d.opened || (rest_after.is_empty() && matches!(self.pop, Some(Popup { kind: Kind::Tray, tab: 0, .. }))) {
            self.close_pop();
        }
        self.draw_bars();
        if matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) { self.draw_pop(); }
        self.draw_prefs();
        true
    }

    pub fn tray_drag_cancel(&mut self) {
        let Some(d) = self.tray_drag.take() else { return };
        if !self.bar.cursor_over() { self.bar.mouse = false; }
        self.bar.dirty = true;
        self.untimer(crate::app::T_TRAY_OPEN);
        unsafe { if GetCapture() == d.cap { let _ = ReleaseCapture(); } }
        if d.opened { self.close_pop(); }
        self.draw_bar();
        if matches!(self.pop, Some(Popup { kind: Kind::Tray, .. })) { self.draw_pop(); }
    }
}

/// 顶栏及拖离顶栏时的托盘落点计算（逻辑坐标）
pub fn tray_drop_bar(bx: f32, by: f32, bh: f32, low: bool, from: TrayFrom, dragged: (isize, u32), more: Option<R>, trays: &[(R, isize, u32)]) -> TrayDrop {
    let in_y = if low { by >= -18.0 && by <= bh + 10.0 } else { by >= -10.0 && by <= bh + 18.0 };
    if in_y {
        if from == TrayFrom::Bar && more.is_some_and(|m| bx >= m.x - 6.0 && bx <= m.x + m.w + 4.0) {
            return TrayDrop::Collapse;
        }
        if !trays.is_empty() {
            let left = more.map(|m| m.x + m.w).unwrap_or(trays[0].0.x - 18.0);
            let right = trays.last().unwrap().0.x + trays.last().unwrap().0.w + 18.0;
            if bx >= left && bx <= right {
                let peers: Vec<R> = trays.iter().filter(|t| (t.1, t.2) != dragged).map(|t| t.0).collect();
                if peers.is_empty() { return TrayDrop::Bar(0, trays[0].0.x); }
                let idx = peers.iter().filter(|r| bx >= r.x + r.w / 2.0).count();
                let lx = if idx == 0 { peers[0].x } else { peers[idx - 1].x + peers[idx - 1].w };
                return TrayDrop::Bar(idx, lx);
            }
        } else if from == TrayFrom::Pop {
            if let Some(m) = more {
                if bx >= m.x - 16.0 && bx <= m.x + m.w + 64.0 { return TrayDrop::Bar(0, m.x + m.w); }
            }
        }
    }
    if from == TrayFrom::Bar {
        let pull = if low { -by } else { by - bh };
        if pull >= 26.0 { return TrayDrop::Collapse; }
    }
    TrayDrop::None
}

/// 溢出面板网格内的落点下标；在面板外返回 None
pub fn tray_drop_pop(px: f32, py: f32, pw: f32, ph: f32, peers: usize, insert: bool) -> Option<usize> {
    let m = crate::popup::M;
    if px < m || px > m + pw || py < m || py > m + ph { return None; }
    let shift = if insert { 21.0 } else { 0.0 };
    let max_col = if insert { 6.0 } else { 5.0 };
    let col = ((px - (m + 10.0) + shift) / 42.0).floor().clamp(0.0, max_col) as usize;
    let row = ((py - (m + 10.0)) / 42.0).floor().max(0.0) as usize;
    Some((row * 6 + col).min(peers))
}

impl crate::config::Config {
    /// (直接显示的, 收进「更多」的)，都是 tray 里的下标
    pub fn tray_split(&self, tray: &[tray::Icon]) -> (Vec<usize>, Vec<usize>) {
        let vis: Vec<usize> = (0..tray.len()).filter(|&i| shown(&tray[i])).collect();
        // 单独指定过这个图标的照办，否则按整个程序的
        let set = |k: String| self.trays.iter().find(|t| t.0 == k).map(|t| t.1);
        let want: Vec<_> = vis.iter().map(|&i| set(tray[i].own()).or_else(|| set(tray[i].key()))).collect();
        let (a, b) = tray::split(&want, &vis.iter().map(|&i| tray[i].promoted).collect::<Vec<_>>(), self.tray_max as usize);
        (a.into_iter().map(|k| vis[k]).collect(), b.into_iter().map(|k| vis[k]).collect())
    }
    /// (顶栏从左到右显示的, 溢出面板里从前往后显示的)，按自定义顺序排好
    pub fn tray_view(&self, tray: &[tray::Icon]) -> (Vec<usize>, Vec<usize>) {
        let (mut show, mut rest) = self.tray_split(tray);
        show.reverse();
        if !self.tray_order.is_empty() {
            let rank = |i: usize| {
                let ic = &tray[i];
                let own = ic.own();
                self.tray_order.iter().position(|k| *k == own)
                    .or_else(|| self.tray_order.iter().position(|k| *k == ic.key()))
                    .unwrap_or(usize::MAX)
            };
            show.sort_by_key(|&i| rank(i));
            rest.sort_by_key(|&i| rank(i));
        }
        (show, rest)
    }
    /// 主人把 k 改成常驻或收起。名额变了会牵动没设置过的图标时，先把它们现在的样子记住：拨一个只变一个
    pub fn keep_tray(&mut self, k: &str, on: bool, tray: &[tray::Icon]) {
        let was = self.tray_split(tray).0;
        self.set_tray_keep(k, on);
        let now = self.tray_split(tray).0;
        let free: Vec<usize> = (0..tray.len()).filter(|&i| shown(&tray[i]) && !self.trays.iter().any(|t| t.0 == tray[i].own() || t.0 == tray[i].key())).collect();
        if free.iter().all(|i| was.contains(i) == now.contains(i)) { return; }
        for i in free { let k = self.tray_key(&tray[i], tray); self.set_tray_keep(&k, was.contains(&i)); }
    }
    /// 改这个图标时记在哪个键下：程序有几个图标、或者单独指定过它，就只改它；否则记程序名
    pub fn tray_key(&self, i: &tray::Icon, all: &[tray::Icon]) -> String {
        let own = i.own();
        if tray::twin(i, all) || self.trays.iter().any(|t| t.0 == own) || self.tray_order.iter().any(|k| *k == own) { own } else { i.key() }
    }
}
/// Explorer 的音量、网络等由控制中心代替，保留「安全删除硬件」入口。
/// 快照会省去已缓存图标的像素，用 rev 判断有没有图。
pub fn shown(i: &tray::Icon) -> bool { !i.hidden && i.rev != 0 && (!i.explorer() || i.hotplug()) }

/// 任务按钮底部的进度条
fn gauge(g: &Gfx, q: R, t: &tray::Task, apart: Option<&mut Vec<R>>) {
    let (at, k) = t.span(0.04);
    let b = R::new(q.x + 5.0, q.y + q.h - 2.0, q.w - 10.0, 2.6);
    g.fill(b, 1.3, g.track());
    if let Some(v) = apart.filter(|_| t.state == 1) { return v.push(b); }
    g.fill(R { x: b.x + b.w * at, w: b.w * k, ..b }, 1.3, match t.state { 4 => rgba(0xFF453A, 1.0), 8 => rgba(0xFFD60A, 1.0), _ => rgba(0x32D74B, 1.0) });
}
/// 运行指示。style：1 圆点 2 短线 3 长条 4 方块 5 无；wide 是长条的长度，side 为真时竖着画
/// 几个点的中心相对正中的偏移：最多三个，只有圆点和方块才分开画
fn spread(style: u8, wins: usize, many: bool) -> Vec<f32> {
    let n = if many && matches!(style, 1 | 4) { wins.clamp(1, 3) } else { 1 };
    (0..n).map(|i| (i as f32 - (n - 1) as f32 / 2.0) * 7.0).collect()
}
/// 运行指示。wins 是窗口个数
#[allow(clippy::too_many_arguments)]
pub fn mark(g: &Gfx, o: &crate::config::Opts, style: u8, (x, y): (f32, f32), wide: f32, on: bool, side: bool, bar: bool, wins: usize) {
    for d in spread(style, wins, o.dot_many) { mark_one(g, o, style, if side { (x, y + d) } else { (x + d, y) }, wide, on, side, bar); }
}
// 自动模式保留原有的前后台颜色与透明度。自定义色使用用户指定的不透明度。
fn indicator_tint(o: &crate::config::Opts, base: C, bar: bool) -> C {
    if bar { return base; }
    match o.dock_dot_color {
        Some(rgb) => rgba(rgb, o.dock_dot_opacity),
        None => opacity(base, o.dock_dot_opacity),
    }
}

pub(crate) fn indicator_color(g: &Gfx, o: &crate::config::Opts, on: bool, bar: bool) -> C {
    use crate::config::{BOLD, FLAT, NEON, TILES};
    // 这几种底板带着强调色，指示也用强调色才搭；主人自己选过样式的照旧
    let own = !bar && o.dot_style == 0 && matches!(o.finish, BOLD | NEON | FLAT | TILES);
    let c = match (on, own || o.dot_accent || (bar && o.dot_style == 0)) { (true, true) => g.accent, (false, _) if own => C { a: 0.6, ..g.accent }, (true, false) => g.fg(), _ => g.fg2() };
    indicator_tint(o, c, bar)
}

#[allow(clippy::too_many_arguments)]
fn mark_one(g: &Gfx, o: &crate::config::Opts, style: u8, (x, y): (f32, f32), wide: f32, on: bool, side: bool, bar: bool) {
    let c = indicator_color(g, o, on, bar);
    let (w, h) = match style {
        1 => { let k = if on { 2.2 } else { 1.9 }; return g.circle(x, y, k, c); }
        2 => (if on { 15.0 } else { 6.0 }, 2.6),
        3 => (if on { wide } else { wide * 0.55 }, 2.6),
        4 => (if on { 5.0 } else { 4.0 }, if on { 5.0 } else { 4.0 }),
        _ => return,
    };
    let (w, h) = if side { (h, w) } else { (w, h) };
    g.fill(R::new(x - w / 2.0, y - h / 2.0, w, h), if style == 4 { 1.0 } else { 1.3 }, c);
}

/// 自绘标志：四格圆角方块
pub fn logo(g: &Gfx, kind: u8, cx: f32, cy: f32, c: C, k: f32) {
    match kind {
        1 => { g.stroke(R::new(cx - 6.0 * k, cy - 6.0 * k, 12.0 * k, 12.0 * k), 6.0 * k, c, 2.2 * k); return g.circle(cx, cy, 2.2 * k, c); }
        2 => { for i in 0..3 { g.fill(R::new(cx - 7.0 * k, cy + (i as f32 * 4.8 - 5.6) * k, 14.0 * k, 1.8 * k), 0.9 * k, c); } return; }
        3 => return g.glyph(0xE735, R::new(cx - 10.0 * k, cy - 10.0 * k, 20.0 * k, 20.0 * k), 15.0 * k, c),
        4 => { for i in 0..9 { g.circle(cx + ((i % 3) as f32 - 1.0) * 5.4 * k, cy + ((i / 3) as f32 - 1.0) * 5.4 * k, 1.7 * k, c); } return; }
        5 => { g.stroke(R::new(cx - 6.6 * k, cy - 6.6 * k, 13.2 * k, 13.2 * k), 6.6 * k, c, 1.7 * k); return; }
        _ => {}
    }
    for (i, j) in [(-1.0, -1.0), (0.0, -1.0), (-1.0, 0.0), (0.0, 0.0)] {
        g.fill(R::new(cx + (i * 7.0 + 0.4) * k, cy + (j * 7.0 + 0.4) * k, 6.0 * k, 6.0 * k), 1.8 * k, c);
    }
}

pub(crate) fn control_icon(g: &Gfx, cx: f32, cy: f32, size: f32, fg: C) {
    let scale = size / 16.0;
    let width = 16.0 * scale;
    let height = 5.8 * scale;
    let radius = height / 2.0;
    let left = cx - width / 2.0;
    let offset = 3.85 * scale;
    let top = R::new(left, cy - offset - radius, width, height);
    let bottom = R::new(left, cy + offset - radius, width, height);
    g.stroke(top, radius, fg, 1.25 * scale);
    g.fill(bottom, radius, opacity(fg, 0.22));
    g.stroke(bottom, radius, fg, 1.25 * scale);
    g.circle(left + 3.4 * scale, cy - offset, 1.45 * scale, fg);
    g.circle(left + width - 3.4 * scale, cy + offset, 1.45 * scale, fg);
}

const BATTERY_SLOT: f32 = 40.0;

// 150% 下为 36 × 19 像素。低 DPI 留足 12 像素字号，凸头也算在固定槽位内。
fn battery_frame(cx: f32, cy: f32, s: f32) -> R {
    let w = (24.0 * s).round().max(29.0);
    let h = (w * 19.0 / 36.0).round();
    R::new((cx * s - w * 0.55).round() / s, (cy * s - h * 0.5).round() / s, w / s, h / s)
}

fn battery(g: &Gfx, slot: R, s: f32, (p, ac): (u8, bool), percent: bool, fg: C) {
    let (x, y) = (slot.x + slot.w * 0.5, slot.y + slot.h * 0.5);
    let frame = battery_frame(x, y, s);
    let u = frame.w / 36.0;
    let (cx, cy) = (frame.x + frame.w * 0.5, frame.y + frame.h * 0.5);
    let p = p.min(100);
    let light = crate::wall::lum(fg.b, fg.g, fg.r) > 0.5;
    // 空槽跟随前景色淡化，避免在浅色主题下与电量同色。内置数字需要不透明的衬底。
    let empty = if percent { rgba(if light { 0xADADB1 } else { 0x68686D }, 1.0) } else { opacity(fg, 0.30) };
    let charge = if !ac && p <= 20 { rgba(if light { 0xFF6056 } else { 0xBC292B }, 1.0) }
        else if percent { rgba(if light { 0xFFFFFF } else { 0x151517 }, 1.0) } else { fg };
    g.fill(R::new(cx + 19.5 * u, cy - 3.5 * u, 2.5 * u, 7.0 * u), 1.25 * u, opacity(fg, 0.55));

    // 无数字时在闪电边缘镂空，保留透明顶栏下的壁纸。
    let mask_bounds = R::new(-13.75, -7.75, 27.5, 15.5);
    let charging = if ac && !percent {
        // 闪电轮廓距中心最多 6.5 个单位。扣除取整偏移和半个像素的抗锯齿余量。
        let room = slot.h * 0.5 - (cy - y).abs() - 0.5 / s;
        g.scaled_charge(cx, cy, (1.83 * u).min(room / 6.5), mask_bounds)
    } else { None };
    if let Some((_, mask)) = &charging { g.layer(frame.inset(-3.0 * u), mask, 1.0); }

    // 分界对齐物理像素，两个互补裁剪共用同一圆角轮廓。
    let pixels = (frame.w * s).round();
    let split = match p {
        0 => 0.0,
        100 => frame.w,
        _ => (pixels * p as f32 / 100.0).round().clamp(1.0, pixels - 1.0) / s,
    };
    for (left, width, color) in [(frame.x, split, charge), (frame.x + split, frame.w - split, empty)] {
        if width <= 0.0 { continue; }
        g.clip(Some(R::new(left, frame.y, width, frame.h)));
        g.fill(frame, 6.0 * u, color);
        g.clip(None);
    }
    if let Some((bolt, _)) = &charging { g.unlayer(); g.path(bolt, fg); }
    if !percent { return; }

    // 整串排版保留字体的字距。先给小闪电留位，宽字体超出时再等比缩放。
    let digits = p.to_string();
    let text = rgba(if light { 0x151517 } else { 0xFFFFFF }, 1.0);
    let reserve = if ac { 8.2 * u } else { 0.0 };
    let w = g.width(&digits, 15.0 * u, true);
    let scale = ((32.0 * u - reserve) / w.max(1.0)).min(1.0);
    let (tx, ty) = (cx - reserve * 0.5, cy - 0.8 * u);
    let r = R::new(tx - w * 0.5 - u, ty - 10.5 * u, w + 2.0 * u, 21.0 * u);
    g.zoom((tx, ty), scale, || g.text(&digits, r, 15.0 * u, true, Al::C, text));
    if ac {
        let bolt_x = cx + w * scale * 0.5 + 0.8 * u;
        if let Some((bolt, _)) = g.scaled_charge(bolt_x, cy, 0.82 * u, mask_bounds) { g.path(&bolt, text); }
    }
}

fn network(g: &Gfx, x: f32, y: f32, size: f32, net: sys::Net, fg: C) {
    let s = size / 16.0;
    if net == sys::Net::Wired {
        g.stroke(R::new(x - 7.5*s, y - 5.8*s, 15.0*s, 9.3*s), 1.7*s, fg, 1.5*s);
        g.fill(R::new(x - 1.2*s, y + 3.5*s, 2.4*s, 2.5*s), 0.4*s, fg);
        g.fill(R::new(x - 4.5*s, y + 5.5*s, 9.0*s, 1.5*s), 0.75*s, fg);
        return;
    }
    let ink = if net == sys::Net::Off { opacity(fg, 0.45) } else { fg };
    let cy = y + 5.3*s;
    g.circle(x, cy, 1.45*s, ink);
    for radius in [4.3, 7.9, 11.5] {
        let arc: [_; 13] = std::array::from_fn(|i| {
            let a = (i as f32 - 6.0) * 0.128;
            (x + a.sin()*radius*s, cy - a.cos()*radius*s)
        });
        g.poly(&arc, ink, 2.05*s);
        for (px, py) in [arc[0], arc[12]] { g.circle(px, py, 1.025*s, ink); }
    }
    if net == sys::Net::Off { g.poly(&[(x - 6.6*s, y - 6.6*s), (x + 6.6*s, y + 6.6*s)], fg, 1.65*s); }
}

#[cfg(test)]
mod tests {
    #[test]
    fn battery_keeps_contrast_and_fits_short_bar() {
        use super::{battery, Gfx, R, Surface, RENDER_CPU};
        let mut g = Gfx::new(RENDER_CPU).unwrap();
        g.dark = false;
        let mut surf = Surface::bare(windows::core::w!("STATIC"), false, 0.75).unwrap();
        surf.place(0, 0, 60, 30);
        // 24 高的栏在 75% 下占第 6..24 行，外面留透明区检查越界。
        let slot = R::new(20., 8., 40., 24.);
        for pal in [7, 8] { // 浅色 Everforest 和 Solarized
            g.pal = pal;
            assert!(surf.draw_hidden(&g, 255, |g| {
                g.fill(slot, 0., g.base(1.));
                battery(g, slot, 0.75, (50, false), false, g.fg());
            }));
            let px = surf.pixels().unwrap();
            let green = |x: usize| px[(15 * 60 + x) * 4 + 1];
            assert!(green(36) > green(20) + 60, "palette {pal}");
        }
        assert!(surf.draw_hidden(&g, 255, |g| battery(g, slot, 0.75, (60, true), false, g.fg())));
        let px = surf.pixels().unwrap();
        for (y, row) in px.chunks_exact(60 * 4).enumerate() {
            if !(6..24).contains(&y) { assert!(row.iter().all(|&v| v == 0), "row {y}"); }
        }
    }

    #[test]
    fn plugin_font_respects_bar_and_row_height() {
        use super::plugin_font;
        assert_eq!(plugin_font(None, 13., 30., false), 13.);
        assert_eq!(plugin_font(None, 13., 30., true), 10.);
        assert_eq!(plugin_font(Some(16.), 13., 40., true), 16.);
        assert_eq!(plugin_font(Some(16.), 13., 30., true), 11.5);
        assert_eq!(plugin_font(Some(22.), 13., 24., false), 20.);
    }
    #[test]
    fn ime_separate_targets() {
        let pieces = |mode, name, icon| super::ime_pieces(mode, name, icon, false, |_| 14.0);
        for pair in [pieces("中", "微信", Some(17.0)), pieces("英", "微信", None)] {
            assert_eq!(pair.iter().map(|p| &p.hit).collect::<Vec<_>>(), [&Hit::ImeProvider, &Hit::ImeSystem]);
            assert!(pair.iter().all(|p| p.hit.kind() == Some("ime")));
        }
        let keyboard = pieces("ENG", "", None);
        assert_eq!(keyboard.len(), 1);
        assert_eq!(keyboard[0].hit, Hit::ImeSystem);
    }
    #[test]
    fn repaints_only_what_changed() {
        use super::{Hit, Laid, Part};
        let laid = |row: &[(Hit, f32, f32, u64)], ink| Laid { at: (0, 0, 100, 30), scale: 1.0, look: (0, 0.5), full: 0.0, tone: 0, ink, lit: true, row: row.to_vec() };
        let old = laid(&[(Hit::Logo, 0.0, 30.0, 0), (Hit::Tray(1, 1), 50.0, 20.0, 0), (Hit::Clock, 70.0, 30.0, 0)], 1);
        assert_eq!(old.touched(&old, Part::Clock), Some((70.0, 100.0)));
        assert_eq!(old.touched(&old, Part::Tray), Some((50.0, 70.0)));
        // 没有这一块、底色变了、多了少了都整条画
        assert_eq!(old.touched(&old, Part::Plugins), None);
        assert_eq!(old.touched(&laid(&old.row, 2), Part::Clock), None);
        assert_eq!(old.touched(&laid(&old.row[..2], 1), Part::Clock), None);
        // 时间变宽，把旁边的挤过去：新旧位置都要重画
        let wide = laid(&[(Hit::Logo, 0.0, 30.0, 0), (Hit::Tray(1, 1), 45.0, 20.0, 0), (Hit::Clock, 65.0, 35.0, 0)], 1);
        assert_eq!(old.touched(&wide, Part::Clock), Some((45.0, 100.0)));
        // 别的块内容悄悄变了，也要一起画
        let other = laid(&[(Hit::Logo, 0.0, 30.0, 7), (Hit::Tray(1, 1), 50.0, 20.0, 0), (Hit::Clock, 70.0, 30.0, 0)], 1);
        assert_eq!(old.touched(&other, Part::Tray), Some((0.0, 70.0)));
        // 闪烁的托盘图标只留空位
        let gone = laid(&[(Hit::Logo, 0.0, 30.0, 0), (Hit::Gap, 50.0, 20.0, 0), (Hit::Clock, 70.0, 30.0, 0)], 1);
        assert_eq!(old.touched(&gone, Part::Tray), Some((50.0, 70.0)));
    }
    #[test]
    fn one_dot_per_window() {
        use super::spread;
        assert_eq!((spread(1, 0, true), spread(1, 1, true), spread(1, 2, true)), (vec![0.0], vec![0.0], vec![-3.5, 3.5]));
        // 最多三个；短线、长条和关掉时只有一个
        assert_eq!((spread(4, 3, true), spread(1, 9, true)), (vec![-7.0, 0.0, 7.0], vec![-7.0, 0.0, 7.0]));
        assert_eq!((spread(2, 5, true), spread(3, 5, true), spread(1, 5, false)), (vec![0.0], vec![0.0], vec![0.0]));
    }
    use super::{arrange, arrange_tray, balance, island_space, slot, Hit, Piece, D, tray_drop_bar, tray_drop_pop, TrayDrop, TrayFrom};
    use crate::gfx::R;
    #[test]
    fn sensor_reserves_only_the_top_right_corner() {
        let screen = super::RECT { left: -1920, top: -240, right: 0, bottom: 840 };
        assert_eq!(super::bar_sensor_at(screen, screen, false, 1.25), (-1920, -240, 1732, 5));
        assert_eq!(super::bar_sensor_at(screen, screen, true, 1.25), (-1920, 835, 1920, 5));
        let a = super::RECT { left: -1500, right: -400, ..screen };
        assert_eq!(super::bar_sensor_at(a, screen, false, 2.0), (-1500, -240, 1100, 8));
    }
    #[test]
    fn drag_slots() {
        // 按给定宽度从 100 起排开，把 id 的左边依次拖到 xs，记下 (到哪里时, 换成的先后)
        let run = |ws: &[f32], id: usize, xs: &mut dyn Iterator<Item = i32>| {
            let mut v: Vec<usize> = (0..ws.len()).collect();
            let mut seen = vec![];
            for x in xs {
                let mut l = 100.0;
                let rs: Vec<R> = v.iter().map(|k| { let r = R::new(l, 0.0, ws[*k], 30.0); l += ws[*k]; r }).collect();
                let from = v.iter().position(|k| *k == id).unwrap();
                let to = slot(&rs, from, x as f32);
                if to != from { let k = v.remove(from); v.insert(to, k); seen.push((x, v.clone())); }
            }
            seen
        };
        // 窄的越过宽的：前沿过了中点就换，只换一次，不来回跳；往回拖在同一处换回来
        let ws = [40.0, 200.0, 60.0];
        assert_eq!(run(&ws, 0, &mut (100..600)), [(201, vec![1, 0, 2]), (331, vec![1, 2, 0])]);
        assert_eq!(run(&ws, 0, &mut (100..600).chain((0..600).rev())), [(201, vec![1, 0, 2]), (331, vec![1, 2, 0]), (330, vec![1, 0, 2]), (200, vec![0, 1, 2])]);
        // 宽的越过窄的：盖住窄的一半就换，不用整个拖过去
        assert_eq!(run(&ws, 1, &mut (140..600)), [(171, vec![0, 2, 1])]);
        assert_eq!(run(&ws, 1, &mut (0..140).rev()), [(120, vec![1, 0, 2])]);
        // 一下甩到头也能到位；停在自己的位置上不变
        assert_eq!(run(&ws, 0, &mut [900, 900].into_iter()), [(900, vec![1, 2, 0])]);
        assert!(run(&ws, 1, &mut [140, 121, 170].into_iter()).is_empty());
        assert!(run(&[50.0], 0, &mut [0, 900].into_iter()).is_empty());
    }
    #[test]
    fn zones() {
        // 正常：左贴左、中居中、右贴右
        let p = arrange([&[50.0, 50.0], &[100.0], &[30.0, 70.0]], 0.0, 1000.0, None);
        assert_eq!(p, [(0.0, 0, 2), (450.0, 0, 1), (900.0, 0, 2)]);
        // 左侧太长：截断，不与中间重叠
        assert_eq!(arrange([&[200.0; 9], &[100.0], &[]], 0.0, 1000.0, None)[0].2, 2);
        // 右侧太长：舍弃最左边的块
        assert_eq!(arrange([&[], &[], &[400.0, 400.0, 300.0]], 0.0, 1000.0, None)[2], (300.0, 1, 3));
        // 有灵动岛：空位始终在正中，右侧放不下的舍弃，左侧也不越过
        assert_eq!(arrange([&[200.0; 9], &[200.0], &[100.0; 6]], 0.0, 1000.0, Some([400., 200., 400.])), [(0.0, 0, 2), (400.0, 0, 1), (600.0, 2, 6)]);
    }
    #[test]
    fn tray_reserves_more_before_clipping_pinned_icons() {
        for z in [0, 1, 2] {
            for already_more in [true, false] {
                let mut zones: [Vec<Piece>; 3] = Default::default();
                let row = &mut zones[z];
                if already_more { row.push(Piece { w: 24., hit: Hit::More, d: D::Glyph(0xE70D) }); }
                for i in 0..24 { row.push(Piece { w: 27., hit: Hit::Tray(1, i), d: D::Tray(i as usize) }); }
                row.push(Piece { w: 80., hit: Hit::Clock, d: D::Gap });
                let (_, a, b) = arrange_tray(&mut zones, 0., 440., None)[z];
                let visible = &zones[z][a..b];
                assert_eq!(visible.iter().filter(|p| p.hit == Hit::More).count(), 1);
                assert!(visible.iter().any(|p| matches!(p.hit, Hit::Tray(..))));
                assert!(visible.iter().any(|p| p.hit == Hit::Clock));
            }
        }
    }
    #[test]
    fn shifted_island_reserves_only_the_intersection() {
        let space = island_space(1000., (200., 150.));
        assert_eq!(space, Some([550., 200., 250.]));
        assert_eq!(arrange([&[100.; 7], &[200.], &[100.; 6]], 12., 1012., space),
            [(12., 0, 5), (562., 0, 1), (812., 4, 6)]);
        assert_eq!(island_space(300., (200., -200.)), Some([0., 50., 250.]));
        assert_eq!(island_space(300., (200., 300.)), None);
        assert_eq!(island_space(300., (400., 0.)), Some([0., 300., 0.]));
    }
    #[test]
    fn beside_island() {
        let p = |w: f32, hit: Hit| Piece { w, hit, d: D::Gap };
        let run = |mut l: Vec<Piece>, mut r: Vec<Piece>| {
            balance(&mut l, &mut r, [400., 200., 400.], |_| true);
            [l, r].map(|v| v.into_iter().map(|p| (p.w.round() as i32, p.hit)).collect::<Vec<_>>())
        };
        // 放得下：原样
        assert!(run(vec![p(50.0, Hit::Logo)], vec![p(100.0, Hit::Plug(0)), p(80.0, Hit::Clock)]) == [vec![(50, Hit::Logo)], vec![(100, Hit::Plug(0)), (80, Hit::Clock)]]);
        // 即使对面有空位，插件也留在原区；左侧菜单不为右侧插件让位。
        let v = run(vec![p(50., Hit::Logo), p(150., Hit::Native(0)), p(150., Hit::Native(1))],
            vec![p(100., Hit::Plug(0)), p(350., Hit::Clock)]);
        assert_eq!(v[0], [(50, Hit::Logo), (150, Hit::Native(0)), (150, Hit::Native(1))]);
        assert_eq!(v[1], [(72, Hit::Plug(0)), (350, Hit::Clock)]);
        assert_eq!(run(vec![p(350., Hit::App), p(100., Hit::Plug(0))], vec![p(100., Hit::Clock)]),
            [vec![(350, Hit::App), (72, Hit::Plug(0))], vec![(100, Hit::Clock)]]);
        // 两边都满：压短文字，一个也不少
        let v = run(vec![p(350.0, Hit::App)], vec![p(200.0, Hit::Clock), p(200.0, Hit::Plug(0)), p(100.0, Hit::Plug(1))]);
        assert_eq!((v[0].len(), v[1].len()), (1, 3));
        assert!(v[1].iter().map(|p| p.0).sum::<i32>() <= 400);
        // 声明式插槽也不跨区、不压缩
        let mut l = vec![p(80.0, Hit::Logo)];
        let mut r = vec![Piece { w: 260.0, hit: Hit::Gap, d: D::Slot }, p(220.0, Hit::Clock)];
        balance(&mut l, &mut r, [400., 200., 400.], |_| true);
        assert_eq!(l.len(), 1);
        assert!(matches!(r[0].d, D::Slot));
        assert_eq!(r.iter().map(|p| p.w.round() as i32).collect::<Vec<_>>(), vec![260, 220]);
        let mut l = vec![p(250.0, Hit::App)];
        let mut r = vec![Piece { w: 240.0, hit: Hit::Gap, d: D::Slot }, p(220.0, Hit::Clock)];
        balance(&mut l, &mut r, [400., 200., 400.], |_| true);
        assert_eq!(r[0].w.round() as i32, 240);
    }
    #[test]
    fn menu_text() {
        assert_eq!(super::clean("文件(&F)"), "文件");
        assert_eq!(super::clean("&Open...\tCtrl+O"), "Open...");
        assert_eq!(super::clean("A && B"), "A & B");
    }
    #[test]
    fn tray_blink_keeps_space_but_does_not_extend_a_real_removal() {
        let start = std::time::Instant::now();
        let t = |ms| start + std::time::Duration::from_millis(ms);
        let mut icons: Vec<_> = (1..=3).map(|uid| crate::tray::Icon { uid, rev: 1, ..Default::default() }).collect();
        let mut slots = vec![];
        assert_eq!(super::tray_spaces(&mut slots, &icons, &[0,1,2], start), None);
        icons[1].hidden = true;
        assert!(super::tray_spaces(&mut slots, &icons, &[0,2], t(10)).is_some());
        assert_eq!(slots.len(), 3);
        assert!(slots[1].until.is_some());
        icons[1].hidden = false;
        assert!(super::tray_spaces(&mut slots, &icons, &[0,1,2], t(700)).is_none());
        assert!(slots.iter().all(|x| x.until.is_none()));
        icons.remove(1);
        for ms in [800, 1000, 1700] {
            assert!(super::tray_spaces(&mut slots, &icons, &[0,1], t(ms)).is_some());
        }
        assert!(super::tray_spaces(&mut slots, &icons, &[0,1], t(2000)).is_none());
        assert_eq!(slots.len(), 2);
        assert!(super::tray_spaces(&mut slots, &icons, &[0], t(2100)).is_none());
        assert_eq!(slots.len(), 1);
    }

    #[test]
    fn tray_order_and_view() {
        let mk = |uid: u32, exe: &str, n: u8| crate::tray::Icon {
            hwnd: uid as isize, uid, rev: 1, exe: format!("C:\\{exe}"), seat: crate::tray::Seat { n, ..Default::default() }, ..Default::default()
        };
        let ic = vec![mk(1, "a.exe", 1), mk(2, "b.exe", 1), mk(3, "c.exe", 1), mk(4, "d.exe", 1)];
        let mut c = crate::config::Config::default();
        // 默认未排序时，顶栏保持逆序（新图标靠左）
        assert_eq!(c.tray_view(&ic), (vec![3, 2, 1, 0], vec![]));
        // 顶栏把最右的 a.exe 拖到最左（下标 0）
        c.move_tray("a.exe", &["d.exe".into(), "c.exe".into(), "b.exe".into()], 0);
        assert_eq!(c.tray_view(&ic), (vec![0, 3, 2, 1], vec![]));
        // 把 c.exe 和 b.exe 收进「更多」，再在溢出面板内把 b 排到 c 前面
        c.set_tray_keep("c.exe", false);
        c.set_tray_keep("b.exe", false);
        assert_eq!(c.tray_view(&ic), (vec![0, 3], vec![2, 1]));
        c.move_tray("b.exe", &["c.exe".into()], 0);
        assert_eq!(c.tray_view(&ic), (vec![0, 3], vec![1, 2]));
        // 同一程序多开：旧顺序里的 weixin.exe 拆成 :1 / :2 后，再新开 :3 排在它们后面
        c.tray_order = vec!["a.exe".into(), "weixin.exe".into(), "d.exe".into()];
        c.move_tray("weixin.exe:2", &["a.exe".into(), "weixin.exe:1".into(), "d.exe".into()], 1);
        let tw = vec![mk(1, "a.exe", 1), mk(2, "weixin.exe", 1), mk(3, "weixin.exe", 2), mk(4, "weixin.exe", 3), mk(5, "d.exe", 1)];
        assert_eq!(c.tray_view(&tw).0, vec![0, 2, 1, 3, 4]);
    }
    #[test]
    fn tray_keep_moves_one() {
        let mk = |n: u32| crate::tray::Icon { hwnd: n as isize, uid: n, rev: 1, exe: format!("C:\\t{n}.exe"), seat: crate::tray::Seat { n: 1, ..Default::default() }, ..Default::default() };
        // 图标数在上限以内、刚好超出、超出很多：不管拨哪个，别的都不动
        for n in [3, 8, 9, 12] {
            let ic: Vec<_> = (1..=n).map(mk).collect();
            for i in 0..ic.len() {
                let mut c = crate::config::Config::default();
                for j in [i, (i + 5) % ic.len(), i] {
                    let mut want = c.tray_split(&ic).0;
                    let on = !want.contains(&j);
                    if on { want.push(j); want.sort(); } else { want.retain(|x| *x != j); }
                    let k = c.tray_key(&ic[j], &ic);
                    c.keep_tray(&k, on, &ic);
                    assert_eq!(c.tray_split(&ic).0, want, "{n} 个图标，拨第 {j} 个");
                }
            }
        }
        // 不牵动别的就不多记，上限照样管着它们
        let ic: Vec<_> = (1..=5).map(mk).collect();
        let mut c = crate::config::Config::default();
        c.keep_tray("t2.exe", false, &ic);
        assert_eq!(c.trays, [("t2.exe".to_string(), false)]);
        // 记住之后新来的图标仍按上限安排，不挤走已有的
        let ic: Vec<_> = (1..=10).map(mk).collect();
        let mut c = crate::config::Config::default();
        c.keep_tray("t9.exe", true, &ic[..9]);
        assert_eq!(c.tray_split(&ic), (vec![0, 1, 2, 3, 4, 5, 6, 8], vec![7, 9]));
        // 同一程序开了两份：各记各的
        let mut ic: Vec<_> = (1..=9).map(mk).collect();
        ic[8].exe = ic[0].exe.clone();
        ic[8].seat.n = 2;
        let mut c = crate::config::Config::default();
        c.keep_tray("t1.exe:2", true, &ic);
        assert_eq!(c.tray_split(&ic), (vec![0, 1, 2, 3, 4, 5, 6, 8], vec![7]));
    }
    #[test]
    fn tray_drop_zones() {
        let more = Some(R::new(100.0, 0.0, 24.0, 30.0));
        let trays = vec![
            (R::new(124.0, 0.0, 28.0, 30.0), 1, 1),
            (R::new(152.0, 0.0, 28.0, 30.0), 2, 2),
            (R::new(180.0, 0.0, 28.0, 30.0), 3, 3),
        ];
        // 顶栏内把第 1 个拖到最右、拖到「更多」按钮、向下拖出顶栏收起
        assert_eq!(tray_drop_bar(205.0, 15.0, 30.0, false, TrayFrom::Bar, (1, 1), more, &trays), TrayDrop::Bar(2, 208.0));
        assert_eq!(tray_drop_bar(112.0, 15.0, 30.0, false, TrayFrom::Bar, (1, 1), more, &trays), TrayDrop::Collapse);
        assert_eq!(tray_drop_bar(160.0, 62.0, 30.0, false, TrayFrom::Bar, (1, 1), None, &trays), TrayDrop::Collapse);
        // 底部任务栏模式：向上拖出收起
        assert_eq!(tray_drop_bar(160.0, -30.0, 30.0, true, TrayFrom::Bar, (1, 1), None, &trays), TrayDrop::Collapse);
        // 从溢出面板拖到顶栏中间；顶栏为空时拖到「更多」旁边也能常驻
        assert_eq!(tray_drop_bar(145.0, 15.0, 30.0, false, TrayFrom::Pop, (9, 9), more, &trays), TrayDrop::Bar(1, 152.0));
        assert_eq!(tray_drop_bar(130.0, 15.0, 30.0, false, TrayFrom::Pop, (9, 9), more, &[]), TrayDrop::Bar(0, 124.0));
        // 溢出面板内排序、跨栏插入（含满 6 格末尾）、面板外取消
        let m = crate::popup::M;
        assert_eq!(tray_drop_pop(m - 2.0, m + 20.0, 270.0, 92.0, 3, false), None);
        assert_eq!(tray_drop_pop(m + 60.0, m + 25.0, 270.0, 92.0, 3, false), Some(1));
        assert_eq!(tray_drop_pop(m + 250.0, m + 25.0, 270.0, 92.0, 6, true), Some(6));
    }

    #[test]
    fn dock_indicator_tint_does_not_change_the_bar() {
        use super::{indicator_tint, rgba};
        let mut o = crate::config::Opts::default();
        let base = rgba(0x001122, 0.6);
        assert_eq!(indicator_tint(&o, base, false), base);
        o.dock_dot_opacity = 0.5;
        assert_eq!(indicator_tint(&o, base, false), rgba(0x001122, 0.3));
        o.dock_dot_color = Some(0xAB3088);
        assert_eq!(indicator_tint(&o, base, false), rgba(0xAB3088, 0.5));
        assert_eq!(indicator_tint(&o, base, true), base);
        o.dock_dot_opacity = 0.0;
        assert_eq!(indicator_tint(&o, base, false).a, 0.0);
    }

    #[test]
    fn plate_fills_window() {
        use super::plate_h;
        for s in [1.0f32, 1.25, 1.5, 1.75, 2.0, 2.25] {
            for h in 24..=48 {
                let px = (h as f32 * s).round() as i32;
                assert_eq!(crate::gfx::snap(plate_h(h as f32, 0.0, px, s) * s), px as f32, "{h} {s}");
            }
        }
        // 悬浮的条四周本来就空着，高度不变
        assert_eq!(plate_h(30.0, 6.0, 53, 1.25), 30.0);
    }

    #[test]
    fn bar_autohide_target() {
        use super::bar_hide_to;
        // Off when bar is disabled or autohide is disabled
        assert_eq!(bar_hide_to(false, true, 0, true, false, false), 0.0);
        assert_eq!(bar_hide_to(true, false, 0, true, false, false), 0.0);

        // Always mode (0): hides when idle, shows on hover or while busy
        assert_eq!(bar_hide_to(true, true, 0, false, false, false), 1.0);
        assert_eq!(bar_hide_to(true, true, 0, true, false, false), 1.0);
        assert_eq!(bar_hide_to(true, true, 0, false, true, false), 0.0);
        assert_eq!(bar_hide_to(true, true, 0, false, false, true), 0.0);

        // Maximized (1) and Covered (2) modes: stays visible when unblocked,
        // hides when blocked, reveals on hover or while busy
        for mode in [1, 2] {
            assert_eq!(bar_hide_to(true, true, mode, false, false, false), 0.0);
            assert_eq!(bar_hide_to(true, true, mode, true, false, false), 1.0);
            assert_eq!(bar_hide_to(true, true, mode, true, true, false), 0.0);
            assert_eq!(bar_hide_to(true, true, mode, true, false, true), 0.0);
        }
    }
}
