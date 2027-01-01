//! 插件的图层：JS 插件用 desk.layer(名字, { x, y, w, h, draw, hit, level, glass, material, alpha, blur, near }) 在屏幕任意位置放一块透明画布，之后只写要改的几项。
//! 主程序只管放在哪、画什么、把鼠标和周围的布局告诉插件；怎么动、动成什么样都由插件自己决定。
//! 坐标是所在那块屏的逻辑坐标，左上角是 0,0；不写 screen 就在主位那块屏上。画布上全透明的地方鼠标会穿过去。
//! 清单里写了 api=8 的，space 事件里还有 screens：每块屏的 { id, home, left, top, …, 和最外层一样的各项 }，图层写上 screen: id 就放到那块屏上。
//! id 重启、重新插上都不变，可以存下来。那块屏没接着时图层先藏着，接上了再出来。图层上的鼠标事件带 screen（x、y 按哪块屏算的）
//! 和 over: { screen, x, y }（鼠标实际在哪块屏的哪里），拖到别的屏就照 over 放。
//! level 写 'desktop' 就贴在桌面上，在所有窗口下面，适合小组件；glass 是底板圆角，材质默认跟随 Dock。写 null 关闭底板，就能完全自己画。
//! 贴着桌面的图层拖动时会吸附到旁边的图层，按住 Alt 不吸附；按住 Ctrl 点击可以多选，再从右键菜单里一起对齐。
//! 对齐后收到 type 为 place 的 layer 事件，带新的 x、y：照这个位置放并存下来，下次启动才还在那里。
//! near 写一个距离：鼠标离画布这么近时收到 type 为 near 的 layer 事件（带鼠标位置），走远了收到一次 far。
//! 清单里写了 api=8 的，space 事件里还有每一块的位置：dock.items 是 Dock 上的图标，bar.parts 是顶栏上的各块，都是 { id, kind, x, y, w, h }，
//! 坐标和图层一样是屏幕上的；id 这次运行里不变，同一个应用在两边一样。有 window 权限的再带上 name（应用或插件的名字）。
//! dock.plate 是绘制底板的 { x, y, w, h, radius }（逻辑像素），不含预留边距。分块样式和旧版宿主没有此字段。
//! desk.dock.poke(id, { x, y, screen }) 把 Dock 上的图标往那边拨一下，它自己晃着弹回来；不写往哪边就朝屏幕里弹，不写 screen 是主位那块屏的 Dock。
use crate::app::*;
use crate::canvas::{self, Op};
use crate::gfx::*;
use crate::popup;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::*;

/// 一个插件最多几块
const MOST: usize = 16;
/// 图层一共能铺满几块屏：单个插件的、所有插件加起来的。每个像素要占 4 字节，铺满一次 4K 屏就是 32 MB
const SHEETS: f32 = 4.0;
const SHEETS_ALL: f32 = 8.0;
/// 藏起来这么久（秒）就把画面占的内存还回去，要画什么还记着
const REST: u64 = 30;
/// 拖动、动画等连续变化合并到同一轮；静止时仅补查可能漏掉的系统通知。
const LOOK: u32 = 120;
const VERIFY: u32 = 1500;

#[derive(Default)]
pub(crate) struct LayoutWatch {
    enabled: bool,
    pending: bool,
    windows: bool,
    sampled: Option<Instant>,
    bounds: Vec<(usize, isize, RECT)>,
}
impl LayoutWatch {
    /// 已经安排的快照不延后，否则持续拖动时会一直等到松手。
    fn request(&mut self, window_only: bool) -> bool {
        if !self.enabled || window_only && !self.windows { return false; }
        if window_only { self.sampled = None; }
        !std::mem::replace(&mut self.pending, true)
    }
    fn needs_bounds(&self, now: Instant) -> bool {
        self.windows && self.sampled.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(VERIFY.into()))
    }
}
/// 左键已经松开、却一直没收到松开消息，等这么久再补（毫秒）
const LOST: u128 = 220;

/// 要改的几项；gone 是拿掉
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Put { pub motion: Option<(f32, f32)>, pub files:Option<bool>,pub opacity:Option<f32>,pub scale:Option<f32>,pub rotate:Option<f32>,pub name: String, pub x: Option<f32>, pub y: Option<f32>, pub w: Option<f32>, pub h: Option<f32>, pub draw: Option<Vec<Op>>, pub hit: Option<bool>, /** 贴着桌面 */ pub deep: Option<bool>, /** 毛玻璃底板的圆角，负数是不要 */ pub glass: Option<f32>,
    /** 外层是本次是否更新，内层为空恢复跟随 */ pub material: Option<Option<u8>>, pub alpha: Option<Option<f32>>, pub blur: Option<Option<f32>>,
    /** 鼠标离多近时告诉插件，0 是不用 */ pub near: Option<f32>, /** 放在哪块屏，空的是主位 */ pub screen: Option<String>, pub gone: bool }
impl Put {
    /// 界面还没来得及处理时，后来的盖在前面的上；有一方是拿掉就不能合并
    pub fn join(&mut self, n: &mut Put) -> bool {
        if self.name != n.name || self.gone || n.gone { return false; }
        macro_rules! over { ($($k:ident)*) => { $(if n.$k.is_some() { self.$k = n.$k.take(); })* } }
        if n.x.is_some() || n.y.is_some() { self.motion = n.motion; }
        over!(x y w h draw hit deep glass material alpha blur near screen files opacity scale rotate);
        true
    }
}

/// 图层提交慢时给主窗口留出处理输入的时间。只推迟绘制，插件消息仍然合并为最新状态。
#[derive(Default)]
pub(crate) struct Schedule {
    cursor: usize,
    resume: Option<Instant>,
}
impl Schedule {
    const BUDGET: Duration = Duration::from_millis(3);
    fn ready(&self, now: Instant) -> bool { self.resume.is_none_or(|t| now >= t) }
    fn finish(&mut self, start: Instant, now: Instant) {
        let elapsed = now.saturating_duration_since(start);
        // 分层窗口的提交也可能等待合成器。明显超预算时让出一到几帧，不在界面线程 sleep。
        self.resume = (elapsed >= Self::BUDGET * 2)
            .then(|| now + (elapsed * 2).min(Duration::from_millis(50)));
    }
}

/// 画过的帧：桌宠的动作来回就那么几十格，再轮到时直接贴上，不用再请显卡画一遍、读回来
#[derive(Default)]
struct Reel(Vec<(Vec<Op>, Vec<u128>, (i32, i32), Vec<u8>)>);
impl Reel {
    /// 高 DPI 下也缓存桌宠，帧数按原有内存预算缩减。
    const MOST: usize = 48;
    const BYTES: usize = Self::MOST * 160 * 160 * 4;
    /// 只有图片的才留：文字、颜色会跟着主题和壁纸变
    fn fits(v: &[Op], (w, h): (i32, i32)) -> bool { w > 0 && h > 0 && w.saturating_mul(h) <= 320 * 320 && !v.is_empty() && v.iter().all(|o| matches!(o, Op::Img(..) | Op::Sprite(..))) }
    /// 图片文件换过（时间对不上）就不算
    fn get(&self, v: &[Op], t: &[u128], size: (i32, i32)) -> Option<&[u8]> { self.0.iter().find(|f| f.2 == size && f.1 == t && f.0 == v).map(|f| &f.3[..]) }
    fn put(&mut self, v: &[Op], t: Vec<u128>, size: (i32, i32), px: Vec<u8>) {
        self.0.retain(|f| f.2 == size && f.0 != v);
        let cap = (Self::BYTES / px.len().max(1)).clamp(1, Self::MOST);
        if self.0.len() >= cap { self.0.remove(0); }
        self.0.push((v.to_vec(), t, size, px));
    }
}

/// 一块屏，和它在 App 里的位置（见 view.rs）
#[derive(Clone, Copy, Debug, PartialEq)]
struct Spot { at: Option<usize>, mon: isize, rect: RECT, scale: f32, hz: u32, full: bool }
impl Spot {
    fn size(&self) -> (f32, f32) { ((self.rect.right - self.rect.left) as f32 / self.scale, (self.rect.bottom - self.rect.top) as f32 / self.scale) }
    /// 桌面上的物理坐标 → 这块屏的逻辑坐标
    fn local(&self, c: POINT) -> (f32, f32) { ((c.x - self.rect.left) as f32 / self.scale, (c.y - self.rect.top) as f32 / self.scale) }
    fn pos(&self, at: (f32, f32)) -> (i32, i32) { pos(self.rect, self.scale, at) }
    /// 同一个地方，换成另一块屏的坐标
    fn onto(&self, to: &Spot, v: (f32, f32)) -> (f32, f32) {
        let one = |v: f32, a: i32, b: i32| (v * self.scale + (a - b) as f32) / to.scale;
        (one(v.0, self.rect.left, to.rect.left), one(v.1, self.rect.top, to.rect.top))
    }
}
/// 一块屏周围的布局，给要看所有屏的插件：head 是编号和位置，now 是（每一块的位置, 再加上名字）
pub struct Area { pub head: String, pub now: [String; 2], pub wins: String }

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Appearance { material: Option<u8>, alpha: Option<f32>, blur: Option<f32> }
impl Appearance {
    fn update(&mut self, p: &Put) -> bool {
        let old = *self;
        if let Some(v) = p.material { self.material = v; }
        if let Some(v) = p.alpha { self.alpha = v; }
        if let Some(v) = p.blur { self.blur = v; }
        *self != old
    }
    fn resolve(self, c: &crate::config::Opts) -> ((u8, f32), f32) {
        ((self.material.unwrap_or(c.style), self.alpha.unwrap_or(c.alpha)), self.blur.unwrap_or(c.blur))
    }
}

/// 只在连续两次移动回调都证明图层跟随指针时，才让已绘制的窗口先走。
/// at 始终是脚本给的位置，预测只影响显示，不参与吸附、跨屏换算和保存。
#[derive(Default)]
struct Follow {
    sample: Option<((f32, f32), (f32, f32))>,
    offset: Option<(f32, f32)>,
    display: Option<(f32, f32)>,
}
impl Follow {
    fn observe(&mut self, mouse: (f32, f32), at: (f32, f32)) {
        let offset = (at.0 - mouse.0, at.1 - mouse.1);
        if let Some((last, previous)) = self.sample {
            if close(offset, previous, 1.5) {
                if close(mouse, last, 3.0) { return; }
                self.offset = Some(offset);
            } else {
                self.offset = None;
            }
        }
        self.display = None;
        self.sample = Some((mouse, offset));
    }
    fn project(&mut self, mouse: (f32, f32), screen: (f32, f32), size: (f32, f32)) -> Option<(f32, f32)> {
        let (dx, dy) = self.offset?;
        let (x, y) = (mouse.0 + dx, mouse.1 + dy);
        // 边缘避让和跨屏由插件决定，不能替它越过边界。
        if x < 0.0 || y < 0.0 || x + size.0 > screen.0 || y + size.1 > screen.1 { return None; }
        self.display = Some((x, y));
        self.display
    }
}

pub struct Layer {
    follow: Follow,
    pub takes_files:bool, opacity:f32, zoom:f32, rotation:f32,
    appearance: Appearance,
    /// 放在哪块屏，空的是主位；见 view::tag
    screen: String,
    /// 拖着时换了缩放不同的屏：玻璃等松手再重建，不然窗口没了就接不到鼠标
    stale: bool,
    reel: Reel,
    pub plug: String, pub name: String, pub surf: Surface, pub at: (f32, f32), size: (f32, f32), draw: Vec<Op>, hit: bool, deep: bool, glass: Option<f32>, near: f32,
    /// 上次告诉插件的鼠标位置，不在附近时为空
    met: Option<(f32, f32)>,
    /// 要重画：内容变了，或者图片还没读好
    dirty: bool, down: bool, over: bool, moved: Instant, down_at: Instant,
    /// 按下时鼠标和图层的位置；按着的时候告诉过插件的鼠标位置
    grab: (f32, f32), from: (f32, f32), said: Vec<(f32, f32)>,
    /// 插件正让图层跟着鼠标走，也就是在拖动摆放
    drag: bool,
    /// 主人把它对齐到了别处，插件还不知道：显示的位置比插件说的多出这些；place 是告诉过插件的新位置
    off: (f32, f32), place: Option<(f32, f32)>,
    /// 选中等着对齐，过一阵没动静就取消
    pick: Option<Instant>,
    /// 从什么时候开始看不见
    hid: Option<Instant>,
}
/// 要占多少像素：没有内容、没有大小的不显示，不占
fn cost((w, h): (f32, f32), blank: bool) -> f32 { if blank || w < 1.0 || h < 1.0 { 0.0 } else { w * h } }
/// 从 old 变成 new 还放不放得下；变小总是可以。mine、all 是这个插件、所有插件现在占的，都算上了 old
fn fits(old: f32, new: f32, mine: f32, all: f32, screen: f32) -> bool { new <= old || mine - old + new <= screen * SHEETS && all - old + new <= screen * SHEETS_ALL }
/// 看不见的够久了没有；at 记着从何时开始
fn rested(at: &mut Option<Instant>, shown: bool, now: Instant) -> bool {
    if shown { *at = None; return false; }
    now.saturating_duration_since(*at.get_or_insert(now)).as_secs() >= REST
}
/// 告诉插件的作者放不下了；一秒可能来几十次，隔一阵才记一条
fn full(plug: &str, name: &str) {
    static SAID: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());
    let mut v = SAID.lock().unwrap();
    v.retain(|x| x.1.elapsed().as_secs() < 30);
    if v.iter().any(|x| x.0 == plug) { return; }
    v.push((plug.into(), Instant::now()));
    crate::plog::add(plug, "warn", &t!("layer.full", name));
}
/// 只统计图层额外要求的系统模糊，跟随全局的已经算在配置里。
pub fn effects(layers: &[Layer]) -> bool {
    layers.iter().any(|l| l.glass.is_some() && l.cost() > 0.0 && matches!(l.appearance.material, Some(crate::config::FROST | crate::config::LIQUID)))
}

/// 合成器变了，旧窗口上的画刷不能再用。拖动中的等松手再换。
pub fn refresh_glass(g: &Gfx, layers: &mut [Layer]) {
    for l in layers.iter_mut().filter(|l| l.glass.is_some()) {
        l.stale = true;
        l.fit(g, l.surf.scale);
    }
}

impl Layer {
    /// 样子变了就换一个窗口：穿透、玻璃都是建窗口时定下的
    // 交互图层靠分层窗口的逐像素透明度命中。只有大块纯装饰画布需要交换链。
    fn overlay(hit: bool, glass: bool, size: (f32, f32), scale: f32) -> bool {
        !hit && !glass && size.0 * size.1 * scale * scale >= 256. * 256.
    }
    fn window(g: &Gfx, scale: f32, hit: bool, deep: bool, glass: bool, size: (f32, f32)) -> Option<Surface> {
        let s = if Self::overlay(hit, glass, size, scale) {
            Surface::overlay(g, crate::SURF_CLASS, scale).ok()?
        } else {
            let s = if glass { Surface::new(g, crate::SURF_CLASS, false, scale) }
                    else { Surface::bare(crate::SURF_CLASS, false, scale) }.ok()?;
            if !hit { s.pass(); }
            s
        };
        if deep { s.sink(); }
        Some(s)
    }
    /// 窗口的高度；贴着桌面的不会盖在顶栏上
    fn high(&self, s: f32, tall: i32) -> i32 { ((self.size.1 * s).ceil() as i32).max(if self.deep { 0 } else { tall }) }
    fn cost(&self) -> f32 { cost(self.size, self.draw.is_empty() && self.glass.is_none()) }
    /// 先清按下状态，ReleaseCapture 产生的迟到消息不能重复松手，也不能释放别人的捕获。
    fn finish_press(&mut self) -> bool {
        if !std::mem::take(&mut self.down) { return false; }
        self.drag = false;
        self.said = Vec::new();
        self.follow = Follow::default();
        unsafe { if GetCapture() == self.surf.hwnd { let _ = ReleaseCapture(); } }
        true
    }
    /// 看不见又放了很久：位图换成一个点的，下次显示时按记着的内容重画
    fn rest(&mut self, g: &Gfx) {
        if self.surf.w.saturating_mul(self.surf.h) <= 1 { return; }
        if self.surf.direct() { return self.renew(g, self.surf.scale); }
        let (x, y) = (self.surf.x, self.surf.y);
        self.surf.place(x, y, 1, 1);
        // 系统手里也留着一份，一起换掉；这样不会让窗口露出来
        self.surf.patch(RECT { left: 0, top: 0, right: 1, bottom: 1 }, |px, _| px.fill(0));
        (self.dirty, self.reel) = (true, Reel::default());
    }
    fn renew(&mut self, g: &Gfx, scale: f32) { if let Some(s) = Self::window(g, scale, self.hit, self.deep, self.glass.is_some(), self.size) { if self.takes_files && self.hit { crate::drop::watch(s.hwnd, crate::drop::Accept::Files); } (self.surf, self.dirty, self.reel) = (s, true, Reel::default()); } }
    /// 换到缩放不同的屏
    fn fit(&mut self, g: &Gfx, scale: f32) {
        if self.surf.scale == scale && !self.stale { return; }
        if self.down || self.glass.is_none() {
            if self.surf.scale != scale { (self.surf.scale, self.dirty, self.stale, self.reel) = (scale, true, self.glass.is_some(), Reel::default()); }
        } else { self.stale = false; self.renew(g, scale); }
    }
    /// 换到另一块屏。正按着时，手里抓着的那一点跟过去，插件接着照原来的办法算
    fn hop(&mut self, screen: String, was: &Spot, to: &Spot) {
        self.follow = Follow::default();
        let grab = was.onto(to, self.grab);
        self.from = (grab.0 + self.from.0 - self.grab.0, grab.1 + self.from.1 - self.grab.1);
        self.grab = grab;
        for m in &mut self.said { *m = was.onto(to, *m); }
        self.met = self.met.map(|m| was.onto(to, m));
        (self.screen, self.off, self.place, self.pick, self.dirty) = (screen, (0.0, 0.0), None, None, true);
    }
    fn new(g: &Gfx, plug: &str, name: &str, scale: f32, (hit, deep, glass): (bool, bool, Option<f32>), size: (f32, f32)) -> Option<Layer> {
        let now = Instant::now();
        Some(Layer { takes_files:false, opacity:1., zoom:1., rotation:0., appearance: Appearance::default(), screen: String::new(), stale: false, reel: Reel::default(), plug: plug.into(), name: name.into(), surf: Self::window(g, scale, hit, deep, glass.is_some(), size)?, at: (0.0, 0.0), size, draw: vec![], hit, deep, glass, near: 0.0, met: None, dirty: true, down: false, over: false, moved: now, down_at: now, grab: (0.0, 0.0), from: (0.0, 0.0), said: vec![], drag: false, follow: Default::default(), off: (0.0, 0.0), place: None, pick: None, hid: None })
    }
}

/// 拖动时离对齐的位置这么近就吸过去；并排放时留的空隙；选中多久没动静就取消（秒）
const PULL: f32 = 12.0;
const SPACE: f32 = 12.0;
const PICKED: u64 = 30;

fn close(a: (f32, f32), b: (f32, f32), d: f32) -> bool { (a.0 - b.0).abs() <= d && (a.1 - b.1).abs() <= d }
/// 一个方向上的吸附：v 是起点，n 是长度，at 是能对上的位置
fn pull(v: f32, at: impl Iterator<Item = f32>) -> f32 { at.min_by(|a, b| (a - v).abs().total_cmp(&(b - v).abs())).filter(|a| (a - v).abs() <= PULL).unwrap_or(v) }
/// 拖到 at 时吸附到哪里：和旁边的图层对齐边，或者隔一条空隙并排
fn snap(at: (f32, f32), (w, h): (f32, f32), peers: &[R]) -> (f32, f32) {
    // 并排只看真的在旁边的，不在同一排、同一列的不算
    let beside = |a: f32, n: f32, b: f32, m: f32| a < b + m + PULL && b < a + n + PULL;
    let one = |v: f32, n: f32, b: f32, m: f32, side: bool| [Some(b), Some(b + m - n), side.then_some(b + m + SPACE), side.then_some(b - n - SPACE)].into_iter().flatten().collect::<Vec<_>>().into_iter().filter(move |x| (x - v).abs() <= PULL);
    (
        pull(at.0, peers.iter().flat_map(|p| one(at.0, w, p.x, p.w, beside(at.1, h, p.y, p.h)))),
        pull(at.1, peers.iter().flat_map(|p| one(at.1, h, p.y, p.h, beside(at.0, w, p.x, p.w)))),
    )
}
/// 一起对齐：1 左 2 右 3 上 4 下 5 竖着等距 6 横着等距。返回每块的新位置
fn align(v: &[R], how: u8) -> Vec<(f32, f32)> {
    let mut o: Vec<(f32, f32)> = v.iter().map(|r| (r.x, r.y)).collect();
    let (x0, y0) = (v.iter().map(|r| r.x).fold(f32::MAX, f32::min), v.iter().map(|r| r.y).fold(f32::MAX, f32::min));
    let (x1, y1) = (v.iter().map(|r| r.x + r.w).fold(f32::MIN, f32::max), v.iter().map(|r| r.y + r.h).fold(f32::MIN, f32::max));
    match how {
        1 => for p in &mut o { p.0 = x0; },
        2 => for (p, r) in o.iter_mut().zip(v) { p.0 = x1 - r.w; },
        3 => for p in &mut o { p.1 = y0; },
        4 => for (p, r) in o.iter_mut().zip(v) { p.1 = y1 - r.h; },
        5 | 6 if v.len() > 1 => {
            // 首尾两块不动，中间的把空隙匀开；本来就挤在一起的，依次隔开摆
            let tall = how == 5;
            let (at, n) = (|r: &R| if tall { r.y } else { r.x }, |r: &R| if tall { r.h } else { r.w });
            let mut k: Vec<usize> = (0..v.len()).collect();
            k.sort_by(|a, b| at(&v[*a]).total_cmp(&at(&v[*b])));
            let (first, last) = (&v[k[0]], &v[k[k.len() - 1]]);
            let gap = (at(last) + n(last) - at(first) - v.iter().map(n).sum::<f32>()) / (v.len() - 1) as f32;
            let gap = if gap < 0.0 { SPACE } else { gap };
            let mut to = at(first);
            for i in k { if tall { o[i].1 = to; } else { o[i].0 = to; } to += n(&v[i]) + gap; }
        }
        _ => {}
    }
    o
}

/// 有的任务栏小工具（X-Battery）会避开盖在任务栏上的小窗，把它托管进顶栏时，灵动岛和图层一挡，它就挪开，
/// 我们再把它拉回原位，就会来回跳。它只认比任务栏高不出 16 像素的窗口，所以这时把我们的小窗都加高到超过这个数；
/// 多出来的部分全透明，看不见，鼠标也会穿过去
const TALLER: i32 = 24;
fn tall(slots: bool, bar: f32, scale: f32) -> i32 { if slots { (bar * scale).ceil() as i32 + TALLER } else { 0 } }

fn rect(x: f32, y: f32, w: f32, h: f32) -> String { format!("\"x\":{x:.0},\"y\":{y:.0},\"w\":{w:.0},\"h\":{h:.0}") }

// 贴着底板运动的图层需要保留缩放后的亚像素坐标。
fn dock_plate(x: f32, y: f32, plate: Option<(R, f32)>) -> String {
    let Some((r, radius)) = plate else { return String::new() };
    format!(",\"plate\":{{\"x\":{:.2},\"y\":{:.2},\"w\":{:.2},\"h\":{:.2},\"radius\":{radius:.2}}}", x + r.x, y + r.y, r.w, r.h)
}

mod worker;
pub(crate) use worker::{Renderer, Output};
struct Scene {
    id: String,
    dir: std::path::PathBuf,
    bridge: worker::Bridge,
    wide: bool, files: bool, tall: i32,
    game_first: bool,
    displays: Vec<(String, Spot)>,
    peers: std::collections::HashMap<String, Vec<crate::live::PeerLayer>>,
    layers: Vec<Layer>,
    icons: Icons,
    g: Gfx,
    cfg: crate::config::Config,
    layer_due: bool,
    layer_schedule: Schedule,
    cover_px: Option<(u64, u32, Vec<u8>)>,
    cover_bmp: Option<(u64, Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>)>,
    /// 图片文件的位置：(什么时候确认的, 完整路径)
    paths: std::cell::RefCell<std::collections::HashMap<String, (Instant, String)>>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Layout {
    #[serde(default)]
    custom_font: String,
    screens: Vec<Display>, opts: crate::config::Opts, tones: Option<[(u32, u32); 2]>, dark: bool, tall: i32,
    #[serde(default)]
    game_first: bool,
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Display { tag: String, mon: isize, rect: [i32; 4], scale: f32, hz: u32, full: bool }

/// 坐标快照用于跨进程对齐、菜单和遮挡检测，不包含像素或绘制指令。
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Window {
    pub name: String, pub at: (f32,f32), pub size: (f32,f32), pub screen: String,
    pub hit: bool, pub deep: bool, pub shown: bool, pub files: bool, pub hwnd: isize,
    pub x: i32, pub y: i32, pub w: i32, pub h: i32, pub scale: f32,
}
impl Window {
    fn bounds(&self) -> RECT {
        RECT { left: self.x, top: self.y, right: self.x.saturating_add(self.w), bottom: self.y.saturating_add(self.h) }
    }
}
pub struct Remote {
    pub plug: String, window: Window, pick: Option<Instant>,
    covered: bool, visibility: Option<&'static str>,
}

fn visibility_reason(off: bool, screen_full: Option<bool>, game: bool, shown: bool, covered: bool) -> &'static str {
    if off { "displayOff" }
    else if screen_full.is_none() { "disconnected" }
    else if screen_full == Some(true) { "fullscreen" }
    else if game { "game" }
    else if !shown { "hidden" }
    else if covered { "covered" }
    else { "visible" }
}

fn visibility_event(l: &Window, reason: &str) -> String {
    serde_json::json!({"name":l.name, "screen":l.screen, "visible":reason == "visible",
        "covered":reason == "covered", "reason":reason}).to_string()
}

fn all_hidden<'a>(layers: impl Iterator<Item = &'a Remote>) -> bool {
    let mut any = false;
    for l in layers {
        if l.shown && !l.covered { return false; }
        any = true;
    }
    any // 只有面板、没有图层的插件也可以单独订阅频谱。
}
impl std::ops::Deref for Remote { type Target = Window; fn deref(&self) -> &Window { &self.window } }
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Notice {
    Windows(Vec<Window>), Menu(String,f32,f32), Pick(String), Clear, Drop(String,Vec<String>),
}

#[cfg(test)]
pub(crate) fn test_layout() -> Layout {
    Layout {
        screens: vec![Display { tag:"test".into(), mon:0, rect:[-24000,-24000,-22720,-23280], scale:1., hz:60, full:false }],
        custom_font: String::new(), opts: crate::config::Opts { desk_ink:false, accent_auto:false, ..Default::default() },
        tones:None, dark:false, tall:0, game_first:false,
    }
}

#[cfg(feature="shot")]
impl App {
    pub fn save_plugin_surface(&self, l: &Remote, path: &std::path::Path) {
        self.plugins.live.event(&l.plug,"@shot",&serde_json::json!({"save":path,"name":l.name}).to_string());
    }
    pub fn layer_mouse(&self, h:isize, kind:&str, button:u8) {
        if let Some(l) = self.layers.iter().find(|l|l.hwnd == h) {
            let pt = *crate::shot::CURSOR.lock().unwrap();
            self.plugins.live.event(&l.plug,"@shot",&serde_json::json!({"pt":pt,"kind":kind,"button":button,"name":l.name}).to_string());
        }
    }
    pub fn plugin_wheel(&self,h:isize,d:i32) {
        if let Some(l) = self.layers.iter().find(|l|l.hwnd == h) {
            self.plugins.live.event(&l.plug,"@shot",&serde_json::json!({"wheel":d,"name":l.name}).to_string());
        }
    }
}
impl App {
    fn spot_home(&self) -> Spot { Spot { at: None, mon: self.mon, rect: self.screen, scale: self.scale, hz: self.hz, full: self.full } }
    fn spots(&self) -> impl Iterator<Item = (&str, Spot)> {
        std::iter::once((self.id.as_str(), self.spot_home()))
            .chain(self.rest.iter().enumerate().map(|(i, v)| (v.id.as_str(), Spot { at: Some(i), mon: v.mon, rect: v.screen, scale: v.scale, hz: v.hz, full: v.full })))
    }
    /// 编号对应的屏，空的是主位；没接着时为空。这几个都只在主位上调用
    fn layer_spot(&self, tag: &str) -> Option<Spot> {
        if tag.is_empty() { return Some(self.spot_home()); }
        self.spots().find(|(id, _)| crate::view::tag(id) == tag).map(|s| s.1)
    }
    fn spot_or(&self, tag: &str) -> Spot { self.layer_spot(tag).unwrap_or_else(|| self.spot_home()) }
    /// 顶栏上的小窗至少要多高（物理像素），0 是不限
    pub fn slot_tall(&self) -> i32 { tall(self.cfg.tray_host && self.cfg.bar_on() && self.plugins.has_slots(), self.cfg.bar_h, self.scale) }
    // 只分发显示器和外观快照，界面进程不持有插件的窗口和绘制资源。
    pub(crate) fn publish_displays(&mut self) {
        if self.away() { return; }
        let layout = Layout {
            screens: self.spots().map(|(id,p)| Display {
                tag: crate::view::tag(id), mon: p.mon, rect: [p.rect.left,p.rect.top,p.rect.right,p.rect.bottom],
                // 只让渲染进程沿用全屏时的隐藏逻辑，插件的全屏事件仍取真实状态。
                scale: p.scale, hz: p.hz, full: p.full || crate::display_power::off(),
            }).collect(),
            custom_font: self.cfg.custom_font.clone(), opts: self.cfg.o, tones: self.cfg.tones, dark: self.g.dark, tall: self.slot_tall(),
            game_first: self.game.game_first,
        };
        self.plugins.live.layout(layout);
    }
    pub fn layer_redraw(&mut self) {
        self.publish_displays();
        self.plugins.tell_renderers("@redraw", "{}");
    }
    pub fn layer_sync(&mut self) {
        self.layer_watch = LayoutWatch { enabled: self.plugins.layered(), ..Default::default() };
        if self.layer_watch.enabled { self.timer(T_LAYER, VERIFY); self.layer_tick(); }
        else { self.untimer(T_LAYER); self.layers.clear(); }
    }
    pub(crate) fn layer_changed(&mut self, window_only: bool) {
        if self.layer_watch.request(window_only) { self.timer(T_LAYER, LOOK); }
    }
    pub fn layer_tick(&mut self) {
        if self.away() { return self.home(|a| a.layer_tick()); }
        if !self.layer_watch.enabled { return; }
        if std::mem::take(&mut self.layer_watch.pending) { self.timer(T_LAYER, VERIFY); }
        self.layer_clean();
        let ([basic, parts, names], layout) = self.plugins.layer_needs();
        let need_cov = self.needs_layer_cover();
        self.layer_watch.windows = layout || need_cov;
        if !self.layer_watch.windows {
            self.layer_watch.sampled = None;
            self.layer_watch.bounds.clear();
        }
        let at = Instant::now();
        if self.layer_watch.needs_bounds(at) {
            self.layer_watch.bounds = self.window_bounds();
            self.layer_watch.sampled = Some(at);
        }
        if self.layer_cover() { self.anim(); }
        if !basic && !parts && !names { return; }
        self.publish_displays();
        // 老插件收到的和以前一样；要名字的另写一份
        let now = [if basic { self.space(0) } else { String::new() }, if parts { self.space(1) } else { String::new() }, if names { self.space(2) } else { String::new() }];
        let wins = if layout { self.space_wins() } else { String::new() };
        // 要看所有屏的插件：主位在前，其余从左到右
        let mut areas = vec![];
        if parts || names {
            let head = |a: &App| format!("\"id\":\"{}\",\"home\":{},\"left\":{},\"top\":{}", crate::view::tag(&a.id), !a.away(), a.screen.left, a.screen.top);
            areas.push(Area { head: head(self), now: [now[1].clone(), now[2].clone()], wins: wins.clone() });
            for i in 0..self.rest.len() {
                areas.push(self.at_view(Some(i), |a| Area {
                    head: head(a), now: [if parts { a.space(1) } else { String::new() }, if names { a.space(2) } else { String::new() }],
                    wins: if layout { a.space_wins() } else { String::new() },
                }));
            }
        }
        self.plugins.space(&now, &wins, &areas);
        if self.layers.iter().any(|l| l.pick.is_some_and(|t| t.elapsed().as_secs() >= PICKED)) { self.layer_unpick(); }
    }
    pub(crate) fn layer_clean(&mut self) {
        let born = std::mem::take(&mut self.plugins.born);
        self.layers.retain(|l| !born.contains(&l.plug) && self.plugins.live.has(&l.plug));
        for id in born {
            self.plugins.push_cover(Some(&id));
        }
    }
    fn needs_layer_cover(&self) -> bool {
        !crate::display_power::off() && self.layers.iter().any(|l| l.shown && l.deep &&
            self.plugins.list.iter().any(|p| p.id == l.plug &&
                (p.watches("spectrum.detail") || p.watches("layer.visibility"))))
    }
    pub(crate) fn refresh_visibility(&mut self, id: &str) {
        for l in &mut self.layers {
            if l.plug == id { l.visibility = None; }
        }
        self.layer_tick();
    }
    /// 只向插件报告自己的图层。窗口边界复用布局采样，不向订阅者暴露遮挡来源。
    fn layer_cover(&mut self) -> bool {
        let off = crate::display_power::off();
        let game = self.game.game_first;
        let mut flipped = false;
        let mut front = None;
        for i in 0..self.layers.len() {
            let l = &self.layers[i];
            let Some(p) = self.plugins.list.iter().find(|p| p.id == l.plug) else { continue };
            let audio = p.watches("spectrum.detail");
            let visibility = p.watches("layer.visibility");
            if !audio && !visibility {
                let l = &mut self.layers[i];
                l.visibility = None;
                l.covered = false;
                continue;
            }
            let full = self.layer_spot(&l.screen).map(|s| s.full);
            let covered = !off && !game && full == Some(false) && l.shown && l.deep &&
                rect_covered_by_front(l.bounds(), front.get_or_insert_with(||
                    self.layer_watch.bounds.iter().map(|&(_, _, r)| r).collect::<Vec<_>>()));
            let reason = visibility_reason(off, full, game, l.shown, covered);
            let l = &mut self.layers[i];
            let now = reason != "visible";
            if l.covered != now && audio {
                flipped = true;
                self.plugins.live.event(&l.plug, "layer",
                    &serde_json::json!({"name":l.name,"type":"cover","covered":now}).to_string());
            }
            l.covered = now;
            if visibility && l.visibility != Some(reason) {
                self.plugins.live.event(&l.plug, "layer.visibility", &visibility_event(l, reason));
            }
            l.visibility = visibility.then_some(reason);
        }
        flipped
    }
    pub fn occluded_audio_plugins(&self) -> std::collections::HashSet<String> {
        self.plugins.list.iter().filter(|p| p.watches("spectrum.detail") &&
            all_hidden(self.layers.iter().filter(|l| l.plug == p.id)))
            .map(|p| p.id.clone()).collect()
    }

    /// 顶栏上的各块：(键, 是什么, 名字, 相对顶栏的位置)
    fn bar_parts(&self) -> Vec<(String, &'static str, &str, R)> {
        use crate::bar::Hit;
        self.bar.hits.iter().filter_map(|(r, h)| {
            let kind = h.kind()?;
            let item = match h {
                Hit::Task(k) => self.dock.items.iter().find(|i| i.key == *k),
                Hit::Win(w) => self.dock.items.iter().chain(&self.dock.others).find(|i| i.wins.contains(w)),
                _ => None,
            };
            // 应用按钮用应用自己的键，和 Dock 上的对得上；插件用标识，前面的插件关了也不会变
            let (key, name) = match h {
                Hit::Task(k) => (k.clone(), item.map_or("", |i| i.name.as_str())),
                Hit::Plug(i) => { let p = self.plugins.list.get(*i)?; (format!("#bar {}", p.id), p.name.as_str()) }
                h => (format!("#bar {h:?}"), item.map_or("", |i| i.name.as_str())),
            };
            Some((key, kind, name, *r))
        }).collect()
    }
    /// 周围的布局。看不见的不写：全屏、自动隐藏收起了的。more：0 只有大块，1 加上每一块的位置，2 再加上名字
    fn space(&self, more: u8) -> String {
        let part = |key: &str, kind: &str, name: &str, at: String| {
            let name = if more > 1 && !name.is_empty() { format!(",\"name\":{}", crate::live::quote(&name.chars().take(80).collect::<String>())) } else { String::new() };
            format!("{{\"id\":{},\"kind\":\"{kind}\",{at}{name}}}", crate::dock::tag_of(key))
        };
        let (s, q, c) = (self.scale, self.screen, &self.cfg);
        let (sw, sh) = ((q.right - q.left) as f32 / s, (q.bottom - q.top) as f32 / s);
        let mut o = format!("\"w\":{sw:.0},\"h\":{sh:.0},\"scale\":{s},\"hz\":{},\"full\":{},\"saver\":{},\"idle\":{}", self.hz, self.full, crate::sys::saver(), crate::sys::last_input().1 > 300_000);
        if self.full { return o; }
        if c.bar_on() && self.bar.hide < 0.02 {
            let a = self.bar_area();
            let y = if c.low() { sh - c.bar_gap - c.bar_h } else { c.bar_gap };
            // 有内容的几段：图标、文字、插件。空着的地方插件可以用
            let used = busy(self.bar.hits.iter().filter(|h| h.1 != crate::bar::Hit::Gap).map(|h| (h.0.x, h.0.x + h.0.w)).collect());
            let used: Vec<String> = used.iter().map(|(a, b)| format!("{{\"x\":{:.0},\"w\":{:.0}}}", a.floor(), (b - a).ceil())).collect();
            o += &format!(",\"bar\":{{{},\"low\":{},\"items\":[{}]}}", rect((a.left - q.left) as f32 / s, y, (a.right - a.left) as f32 / s, c.bar_h), c.low(), used.join(","));
            if more > 0 {
                o.pop();
                let x = (a.left - q.left) as f32 / s;
                let v: Vec<String> = self.bar_parts().into_iter().map(|(k, kind, name, r)| part(&k, kind, name, rect(x + r.x, y + r.y, r.w, r.h))).collect();
                o += &format!(",\"parts\":[{}]}}", v.join(","));
            }
        }
        if c.dock_on() && self.dock.risen() {
            let a = self.dock_area();
            // 底边的 Dock 用底板真正的上沿：占用的高度里还包含间隙
            let top = if c.dock_pos == 0 { (self.dock.surf.y - q.top) as f32 / s + self.dock.plate.y } else { (a.top - q.top) as f32 / s };
            o += &format!(",\"dock\":{{{},\"pos\":{}}}", rect((a.left - q.left) as f32 / s, top, (a.right - a.left) as f32 / s, (a.bottom - q.top) as f32 / s - top), c.dock_pos);
            if more > 0 {
                o.pop();
                let (x, y) = ((self.dock.surf.x - q.left) as f32 / s, (self.dock.surf.y - q.top) as f32 / s);
                o += &dock_plate(x, y, self.dock.painted_plate);
                let v: Vec<String> = self.dock.spots().into_iter().map(|(it, kind, r)| part(&it.key, kind, &it.name, rect(x + r.x, y + r.y, r.w, r.h))).collect();
                o += &format!(",\"items\":[{}]}}", v.join(","));
            }
        }
        // 灵动岛只在主位上
        if let Some(i) = self.island.as_ref().filter(|i| !self.away() && i.visible()) {
            let (w, h) = i.size();
            o += &format!(",\"island\":{{{},\"open\":{}}}", rect((i.surf.x - q.left) as f32 / s + (i.surf.w as f32 / s - w) / 2., (i.surf.y - q.top) as f32 / s, w, h), i.open || i.flash.is_some());
        }
        o
    }
    /// 去掉系统留的隐形边框，按真实的 Z 序排列，不携带标题或程序名。
    fn window_bounds(&self) -> Vec<(usize, isize, RECT)> {
        let z_rank = win_z_ranks();
        let mut ordered: Vec<(usize, isize, RECT)> = self.wins.iter().filter_map(|w| {
            let (h, mut r) = (crate::tasks::hw(w.hwnd), RECT::default());
            unsafe {
                if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || crate::tasks::cloaked(h) != 0 { return None; }
                if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).is_err() { GetWindowRect(h, &mut r).ok()?; }
            }
            if r.right <= r.left || r.bottom <= r.top { return None; }
            Some((z_rank.get(&w.hwnd).copied().unwrap_or(usize::MAX), w.hwnd, r))
        }).collect();
        ordered.sort_by_key(|(rank, hwnd, _)| (*rank, *hwnd));
        ordered
    }
    /// 分屏裁剪并过滤被前方单窗或多窗完全盖住的后台窗。
    fn space_wins(&self) -> String {
        let (s, q) = (self.scale, self.screen);
        let ordered = &self.layer_watch.bounds;
        let mut front_rects: Vec<RECT> = Vec::with_capacity(ordered.len());
        let mut out: Vec<String> = Vec::with_capacity(ordered.len().min(64));
        for &(_, hwnd, r) in ordered {
            if out.len() >= 64 { break; }
            if r.right <= q.left || r.left >= q.right || r.bottom <= q.top || r.top >= q.bottom { continue; }
            let seen = RECT { left: r.left.max(q.left), top: r.top.max(q.top), right: r.right.min(q.right), bottom: r.bottom.min(q.bottom) };
            if rect_covered_by_front(seen, &front_rects) { continue; }
            front_rects.push(r);
            out.push(format!("{{\"id\":\"{:x}\",{}}}", hwnd, rect((r.left - q.left) as f32 / s, (r.top - q.top) as f32 / s, (r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)));
        }
        out.join(",")
    }

    /// 插件拨了 Dock 上的图标。关了系统动画、Dock 没露出来时不动
    pub fn dock_pokes(&mut self) {
        let v = std::mem::take(&mut self.plugins.pokes);
        if v.is_empty() || !self.fx_ok() { return; }
        self.home(|a| for (id, by, tag) in v {
            let Some(p) = a.layer_spot(&tag) else { continue };
            a.at_view(p.at, |a| if !a.full && a.cfg.dock_on() && a.dock.risen() { a.dock.poke(id, by); });
        });
    }
    pub fn layer_put(&mut self) {
        if self.away() { return self.home(|a| a.layer_put()); }
        let previous = self.occluded_audio_plugins();
        self.layer_clean();
        let mut raised = Vec::new();
        for (id, notice) in std::mem::take(&mut self.plugins.windows) {
            if !self.plugins.live.has(&id) { continue; }
            match notice {
                Notice::Windows(items) => {
                    self.layers.retain(|l| {
                        let keep = l.plug != id || items.iter().any(|n| n.name == l.name);
                        if !keep && l.visibility.is_some() {
                            self.plugins.live.event(&id, "layer.visibility", &visibility_event(l, "removed"));
                        }
                        keep
                    });
                    for w in items {
                        let prev = self.layers.iter_mut().find(|l| l.plug == id && l.name == w.name);
                        if w.shown && !w.deep && prev.as_ref().is_none_or(|l| !l.shown || l.hwnd != w.hwnd) {
                            // 只用经过进程归属核对的窗口做遮挡检测，不向其发送同步窗口消息。
                            if self.plugins.live.owns(&id, w.hwnd) {
                                raised.push(Obstruction::remote(HWND(w.hwnd as _), w.bounds()));
                            }
                        }
                        if let Some(l) = prev {
                            if l.screen != w.screen { l.visibility = None; }
                            l.window = w;
                        } else {
                            self.layers.push(Remote { plug: id.clone(), window: w, pick: None, covered: false, visibility: None });
                        }
                    }
                }
                Notice::Menu(name, x, y) => {
                    let Some(k) = self.layers.iter().position(|l| l.plug == id && l.name == name && l.hit) else { continue };
                    let Some(p) = self.layer_spot(&self.layers[k].screen).filter(|p| !p.full) else { continue };
                    if let Some(i) = self.plugins.list.iter().position(|p| p.id == id) {
                        let mut m = self.layer_menu(k);
                        m.extend(self.layer_plugin_menu(i, x, y));
                        self.at_view(p.at, |a| a.toggle(popup::Kind::Menu(m), popup::At::Point(x, y)));
                    }
                }
                Notice::Pick(name) => if let Some(k) = self.layers.iter().position(|l| l.plug == id && l.name == name) { self.layer_pick(k); },
                Notice::Clear => self.layer_unpick(),
                Notice::Drop(name, paths) => {
                    if self.layers.iter().any(|l| l.plug == id && l.name == name && l.files) {
                        self.plugins.file_drop(&id, &name, &paths);
                    }
                }
            }
        }
        if !raised.is_empty() { self.raise_sensors(raised); }
        if self.needs_layer_cover() && !self.layer_watch.windows {
            self.layer_watch.windows = true;
            self.layer_watch.bounds = self.window_bounds();
            self.layer_watch.sampled = Some(Instant::now());
        }
        // 图层增删也会改变可见集合，即使现有图层的 covered 位没有翻转。
        if self.layer_cover() || previous != self.occluded_audio_plugins() { self.anim(); }
    }

    pub(crate) fn raise_top_layers(&self, chrome: &Surface, _: &mut Vec<Obstruction>) {
        let cb = chrome.bounds();
        for l in &self.layers {
            if !l.deep && l.shown && crate::gfx::overlaps(cb, l.bounds()) {
                self.plugins.live.event(&l.plug, "@raise", &crate::live::quote(&l.name));
            }
        }
    }
    pub fn live_pics(&mut self) -> Vec<String> { self.home(|a| a.isle_pics()) }
    fn layer_fits(&self, l: &Remote) -> bool {
        let (w,h) = self.spot_or(&l.screen).size();
        l.deep && l.hit && l.shown && l.size.0 >= 8. && l.size.1 >= 8. && (l.size.0 < w * 0.8 || l.size.1 < h * 0.8)
    }
    fn sync_picks(&self) {
        for l in &self.layers {
            if l.deep && l.hit {
                self.plugins.live.event(&l.plug, "@pick", &serde_json::to_string(&(&l.name, l.pick.is_some())).unwrap());
            }
        }
    }
    pub fn layer_pick(&mut self, k: usize) {
        if !self.layer_fits(&self.layers[k]) { return; }
        let now = Instant::now();
        // 只能和同一块屏上的一起对齐
        let mon = self.spot_or(&self.layers[k].screen).mon;
        for i in 0..self.layers.len() {
            if self.layers[i].pick.is_some() && self.spot_or(&self.layers[i].screen).mon != mon { self.layers[i].pick = None; }
        }
        let l = &mut self.layers[k];
        l.pick = if l.pick.is_some() { None } else { Some(now) };
        for l in &mut self.layers { if l.pick.is_some() { l.pick = Some(now); } }
        self.sync_picks();
    }
    fn layer_unpick(&mut self) { if self.layers.iter_mut().map(|l| l.pick.take().is_some()).fold(false, |a,b| a || b) { self.sync_picks(); } }
    /// 右键菜单里对齐的那几项
    fn layer_menu(&self, k: usize) -> Vec<popup::Mi> {
        let n = self.layers.iter().filter(|l| l.pick.is_some()).count();
        if n == 0 || !self.layers[k].deep { return vec![]; }
        let it = |t: &str, how| popup::mi(t, popup::Act::LayerAlign(how));
        let mut v = vec![];
        if n > 1 {
            v.extend([it(t!("layer.left"), 1), it(t!("layer.right"), 2), it(t!("layer.top"), 3), it(t!("layer.bottom"), 4)]);
            if n > 2 { v.extend([it(t!("layer.down"), 5), it(t!("layer.across"), 6)]); }
        }
        v.extend([it(&t!("layer.none", n), 0), popup::sep()]);
        v
    }
    /// 对齐选中的图层，见 align；0 是取消选择
    pub fn layer_align(&mut self, how: u8) {
        if self.away() { return self.home(|a| a.layer_align(how)); }
        if how == 0 { return self.layer_unpick(); }
        let k: Vec<usize> = (0..self.layers.len()).filter(|i| self.layers[*i].pick.is_some()).collect();
        let v: Vec<R> = k.iter().map(|i| { let l = &self.layers[*i]; R::new(l.at.0, l.at.1, l.size.0, l.size.1) }).collect();
        let Some(p) = k.first().map(|i| self.spot_or(&self.layers[*i].screen)) else { return };
        let (w, h) = p.size();
        for (i, to) in k.into_iter().zip(align(&v, how)) {
            let l = &mut self.layers[i];
            let round = |v: f32, m: f32| (v.clamp(0.0, m.max(0.0)) * 10.0).round() / 10.0;
            let to = (round(to.0, w - l.size.0), round(to.1, h - l.size.1));
            l.pick = Some(Instant::now());
            if close(to, l.at, 0.05) { continue; }
            self.plugins.live.event(&l.plug, "@place", &serde_json::to_string(&(&l.name, to)).unwrap());
        }
    }
}
/// 遍历 Win32 顶层窗口链表，返回从最前（0）到最后的实时 Z 序排名
impl Scene {
    fn spot_home(&self) -> Spot { self.displays[0].1 }
    fn spots(&self) -> impl Iterator<Item = (&str, Spot)> {
        self.displays.iter().map(|(tag,p)| (tag.as_str(), *p))
    }
    /// 编号对应的屏，空的是主位；没接着时为空。这几个都只在主位上调用
    fn layer_spot(&self, tag: &str) -> Option<Spot> {
        if tag.is_empty() { return Some(self.spot_home()); }
        self.spots().find(|(id, _)| *id == tag).map(|s| s.1)
    }
    fn spot_or(&self, tag: &str) -> Spot { self.layer_spot(tag).unwrap_or_else(|| self.spot_home()) }
    /// 图层现在能不能显示：那块屏接着，也没有全屏
    fn layer_open(&self, l: &Layer) -> bool { self.layer_spot(&l.screen).is_some_and(|p| !p.full) }
    /// 旧窗口被隐藏、重建或移除时，系统可能不再把松手事件交给它。
    fn cancel_layer_press(&mut self, l: &mut Layer) {
        if !l.finish_press() { return; }
        worker::interactive(false);
        l.dirty |= l.surf.lift(false);
        let (x, y) = crate::dock::cursor_pt();
        let c = POINT { x, y };
        let p = self.spot_or(&l.screen);
        let ((x, y), more) = (p.local(c), self.layer_over(&l.plug, &p, c));
        self.bridge.input(format!("{{\"name\":{},\"type\":\"up\",\"x\":{:.1},\"y\":{:.1},\"button\":0{more}}}", crate::live::quote(&l.name), x - l.off.0, y - l.off.1));
    }
    /// 鼠标事件里多带的几项：坐标按哪块屏算的，鼠标实际在哪块屏的哪里。老插件不带
    fn layer_over(&self, _plug: &str, p: &Spot, c: POINT) -> String {
        if !self.wide { return String::new(); }
        let find = |mon: isize| self.spots().find(|s| s.1.mon == mon).unwrap_or((self.displays[0].0.as_str(), self.spot_home()));
        let (id, o) = find(self.spots().find(|s| in_rect(c, s.1.rect)).map_or_else(|| crate::view::mon_at(c.x, c.y), |s| s.1.mon));
        let (x, y) = o.local(c);
        format!(",\"screen\":\"{}\",\"over\":{{\"screen\":\"{}\",\"x\":{x:.1},\"y\":{y:.1}}}", find(p.mon).0, id)
    }
    fn sync_layer_effects(&mut self, old: bool) {
        if old != effects(&self.layers) {
            crate::app::sync_glass(&mut self.g, &self.cfg, &mut self.layers);
        }
    }
    fn layer_tick(&mut self) {
        let mut v = std::mem::take(&mut self.layers);
        for l in &mut v {
            // 截图工具等吞掉松手消息时，在原有的布局检查中补发一次。
            if l.down && l.down_at.elapsed().as_millis() >= LOST && !crate::dock::button_down() {
                self.cancel_layer_press(l);
            }
            // 那块屏拔掉了、被全屏占着：先藏起来，回来了再画
            let Some(p) = self.layer_spot(&l.screen).filter(|p| !p.full) else {
                self.cancel_layer_press(l);
                l.over = false;
                if l.surf.shown.get() { l.surf.show(false); }
                l.dirty = true;
                if rested(&mut l.hid, l.surf.shown.get(), Instant::now()) { l.rest(&self.g); }
                continue;
            };
            // 换了缩放：窗口按新的比例来
            l.fit(&self.g, p.scale);
            l.surf.follow();
            // 开关了插槽插件、顶栏换了高度，或者显示器挪了地方
            if l.surf.shown.get() && (l.surf.h != l.high(p.scale, self.layer_tall(&p)) || (l.surf.x, l.surf.y) != p.pos(l.follow.display.unwrap_or(l.at))) { l.dirty = true; }
            if rested(&mut l.hid, l.surf.shown.get(), Instant::now()) { l.rest(&self.g); }
        }
        self.layers = v;
        self.layer_near();
        self.layer_draw();
    }
    fn layer_tall(&self, p: &Spot) -> i32 { if p.at.is_none() { self.tall } else { 0 } }
    /// 插件改了图层
    fn layer_put(&mut self, patches: Vec<Put>) {
        let old_effects = effects(&self.layers);
        // 按最大的那块屏算，挪到小屏上不会因此放不下
        let most = self.spots().map(|(_, p)| { let (w, h) = p.size(); w * h }).fold(0.0, f32::max);
        let mut layers = std::mem::take(&mut self.layers);
        for mut p in patches {
            let plug = self.id.clone();
            let k = layers.iter().position(|l| l.plug == plug && l.name == p.name);
            if p.gone { if let Some(k) = k { self.cancel_layer_press(&mut layers.remove(k)); } continue; }
            let was = k.map(|k| layers[k].screen.clone()).unwrap_or_default();
            let tag = p.screen.clone().unwrap_or_else(|| was.clone());
            let (to, open) = (self.spot_or(&tag), self.layer_spot(&tag).is_some_and(|p| !p.full));
            let old = self.spot_or(&was);
            let (sw, sh) = to.size();
            // 放不下：新的不放，原来有的保持原来的大小
            let had = k.map(|k| &layers[k]);
            let size = had.map_or((0.0, 0.0), |l| l.size);
            let blank = p.draw.as_ref().map_or(had.is_none_or(|l| l.draw.is_empty()), |d| d.is_empty()) && p.glass.map_or(had.is_none_or(|l| l.glass.is_none()), |r| r < 0.0);
            let next_size = (p.w.unwrap_or(size.0).clamp(0.0, sw), p.h.unwrap_or(size.1).clamp(0.0, sh));
            let (before, after) = (had.map_or(0.0, Layer::cost), cost(next_size, blank));
            let sum = |own: bool| layers.iter().filter(|l| !own || l.plug == plug).map(Layer::cost).sum::<f32>();
            if after > before && !fits(before, after, sum(true), sum(false), most) {
                full(&plug, &p.name);
                if k.is_none() { continue; }
                (p.w, p.h) = (None, None);
                // 原来没显示的，也不能靠着加内容显示出来
                if before == 0.0 { (p.draw, p.glass) = (None, None); }
            }
            let k = match k {
                Some(k) => k,
                None => {
                    if layers.iter().filter(|l| l.plug == plug).count() >= MOST { continue; }
                    // 一开始就按要的样子建窗口，免得建好又重建
                    let look = (p.hit.unwrap_or(true), p.deep.unwrap_or(false), p.glass.filter(|r| *r >= 0.0).map(|r| r.min(100.0)));
                    let Some(l) = Layer::new(&self.g, &plug, &p.name, to.scale, look, next_size) else { continue };
                    layers.push(l);
                    layers.len() - 1
                }
            };
            // 透明捕获层和同尺寸的穿透绘制层可以同时跟随同一次拖动。
            let movement = p.motion.and_then(|m| {
                let owner = layers.iter().find(|l| l.down && l.plug == plug && l.screen == tag)?;
                if owner.name != p.name && (p.hit.unwrap_or(layers[k].hit) || next_size != owner.size) { return None; }
                let mouse = (m.0 + owner.off.0, m.1 + owner.off.1);
                if !owner.said.iter().any(|&s| close(s, mouse, 0.2)) { return None; }
                Some((mouse, *owner.said.last()?))
            });
            let l = &mut layers[k];
            if !open { self.cancel_layer_press(l); l.over = false; }
            if tag != l.screen { l.hop(tag, &old, &to); }
            l.fit(&self.g, to.scale);
            if !open && l.surf.shown.get() { l.surf.show(false); l.dirty = true; }
            let (at, size) = (l.at, l.size);
            if p.x.is_some() || p.y.is_some() {
                let say = (p.x.unwrap_or(at.0 - l.off.0), p.y.unwrap_or(at.1 - l.off.1));
                // 插件认了对齐后的位置，往后就照它说的放
                if l.place.is_some_and(|t| close(say, t, 1.0)) { (l.off, l.place) = ((0.0, 0.0), None); }
                l.at = (say.0 + l.off.0, say.1 + l.off.1);
                let go = (l.at.0 - l.from.0, l.at.1 - l.from.1);
                // 位置和刚才的鼠标对得上才是在拖；插件自己限制了范围、按着是在调别的，都不插手
                if l.down && !close(go, (0.0, 0.0), 3.0) { l.drag = l.said.iter().any(|m| close(go, (m.0 - l.grab.0, m.1 - l.grab.1), 1.5)); }
            }
            l.size = (p.w.unwrap_or(size.0).clamp(0.0, sw), p.h.unwrap_or(size.1).clamp(0.0, sh));
            let was = (l.hit, l.deep, l.glass);
            (l.hit, l.deep) = (p.hit.unwrap_or(l.hit), p.deep.unwrap_or(l.deep));
            if let Some(r) = p.glass { l.glass = Some(r).filter(|r| *r >= 0.0).map(|r| r.min(100.0)); }
            let grow = self.g.kind == RENDER_GPU && !l.surf.direct()
                && !Layer::overlay(l.hit, l.glass.is_some(), size, to.scale)
                && Layer::overlay(l.hit, l.glass.is_some(), l.size, to.scale);
            if grow || (was.0, was.1, was.2.is_some()) != (l.hit, l.deep, l.glass.is_some()) {
                self.cancel_layer_press(l);
                l.over = false;
                l.stale = false;
                l.renew(&self.g, to.scale);
            }
            l.dirty |= was.2 != l.glass;
            l.dirty |= l.appearance.update(&p);
            if let Some(want)=p.files{
                let allow=want && self.files;
                if allow!=l.takes_files{
                    l.takes_files=allow;
                    if allow{crate::drop::watch(l.surf.hwnd,crate::drop::Accept::Files);}
                    else{unsafe{let _=windows::Win32::System::Ole::RevokeDragDrop(l.surf.hwnd);}}
                }
            }
            let old=(l.opacity,l.zoom,l.rotation);
            l.opacity=p.opacity.unwrap_or(l.opacity).clamp(0.,1.);
            l.zoom=p.scale.unwrap_or(l.zoom).clamp(0.001,8.);
            l.rotation=p.rotate.unwrap_or(l.rotation).rem_euclid(360.);
            l.dirty |= old!=(l.opacity,l.zoom,l.rotation);
            l.near = p.near.unwrap_or(l.near).clamp(0.0, 4000.0);
            if let Some(d) = p.draw.filter(|d| *d != l.draw) { (l.draw, l.dirty) = (d, true); }
            l.dirty |= l.size != size;
            // 按着时改了大小：是在拉边，不是拖动
            if l.down && l.size != size { l.said.clear(); l.drag = false; }
            if !open || l.size != size || l.glass.is_some() || l.hit && !l.down {
                l.follow = Follow::default();
            } else if p.x.is_some() || p.y.is_some() {
                if let Some((mouse, latest)) = movement.filter(|_| p.x.is_some() && p.y.is_some()) {
                    l.follow.observe(mouse, l.at);
                    l.follow.project(latest, (sw, sh), l.size);
                } else if l.at != at {
                    l.follow = Follow::default();
                }
            }
            // 正被拖着走：Windows 10 上先去掉玻璃再动，松手恢复
            if l.down && l.at != at && l.surf.lift(true) { l.dirty = true; }
            // 只是挪动就不重画
            if !l.dirty && l.at != at {
                let (x, y) = to.pos(l.follow.display.unwrap_or(l.at));
                if (x, y) != (l.surf.x, l.surf.y) { l.surf.shift(x, y); }
            }
        }
        self.layers = layers;
        self.sync_layer_effects(old_effects);
        self.layer_draw();
    }
    pub(crate) fn layer_reset_device(&mut self) {
        for l in &mut self.layers {
            if l.surf.direct() || Layer::overlay(l.hit, l.glass.is_some(), l.size, l.surf.scale) {
                l.renew(&self.g, l.surf.scale);
            }
        }
    }
    /// 画布重建后全部重画
    pub fn layer_redraw(&mut self) { for l in &mut self.layers { (l.dirty, l.reel) = (true, Reel::default()); } self.layer_draw(); }
    /// 有变化的下一帧画。插件一条消息常常带着好几块，当场都画完要停顿几十毫秒
    pub fn layer_draw(&mut self) { self.layer_due = self.layers.iter().any(|l| l.dirty && self.layer_open(l)); }
    /// 画变了的小组件，一帧里最多花几毫秒，画不完的下一帧接着画
    pub fn layer_frame(&mut self) {
        let t0 = Instant::now();
        if !self.layer_schedule.ready(t0) { return; }
        self.layer_due = false;
        if !self.layers.iter().any(|l| l.dirty) { return; }
        worker::drew();
        let mut v = std::mem::take(&mut self.layers);
        // 用完时间后从被推迟的图层继续，持续重画的全屏特效不能堵住后面的桌宠。
        let start = std::mem::take(&mut self.layer_schedule.cursor) % v.len();
        for offset in 0..v.len() {
            let i = (start + offset) % v.len();
            let l = &mut v[i];
            if !l.dirty { continue; }
            let Some(p) = self.layer_spot(&l.screen).filter(|p| !p.full) else { continue };
            if offset > 0 && t0.elapsed() > Schedule::BUDGET {
                self.layer_schedule.cursor = i;
                self.layer_due = true;
                break;
            }
            let (s, q, mon, tall) = (p.scale, p.rect, p.mon, self.layer_tall(&p));
            if l.size.0 < 1.0 || l.size.1 < 1.0 || l.draw.is_empty() && l.glass.is_none() {
                self.cancel_layer_press(l);
                l.over = false;
                if l.surf.shown.get() { l.surf.show(false); }
                l.dirty = false;
                continue;
            }
            // 同一张精灵图可能出现多次，查缓存、等解码和实际绘制共享一次路径解析。
            let mut files = std::collections::HashMap::new();
            for (f, _) in canvas::pics(&l.draw, 1.0, s) {
                files.entry(f).or_insert_with(|| self.pic_path(f));
            }
            let file = |f: &str| files.get(f).and_then(Option::as_deref);
            let pic = |f: &str, n: i32| file(f).map_or(AppIcon::Missing, |path| self.icons.picture(path, n, true));
            let (x, y) = pos(q, s, l.follow.display.unwrap_or(l.at));
            let size = ((l.size.0 * s).ceil() as i32, l.high(s, tall));
            let was_shown = l.surf.shown.get();
            let reel = (!l.surf.direct() && l.opacity==1. && l.zoom==1. && l.rotation==0. && l.glass.is_none() && l.pick.is_none() && Reel::fits(&l.draw, size)).then(|| canvas::pics(&l.draw, 1.0, s).map(|(f, _)| file(f).map_or(0, |path| self.icons.pic_stamp(path).0)).collect::<Vec<_>>());
            if let Some(px) = reel.as_ref().and_then(|t| l.reel.get(&l.draw, t, size)) {
                l.surf.place(x, y, size.0, size.1);
                l.surf.poke(|to, _, _| if to.len() == px.len() { to.copy_from_slice(px) });
                l.dirty = false;
                continue;
            }
            // 只为仍在加载的图保留上一帧。缺图时画其余内容，不把残缺帧放进缓存。
            let mut wait = false;
            let mut complete = true;
            for (f, n) in canvas::pics(&l.draw, 1.0, s) {
                match pic(f, n) {
                    AppIcon::Ready(_) => {}
                    AppIcon::Wait => wait = true,
                    AppIcon::Missing => complete = false,
                }
            }
            // 完全透明的装饰层可以预取图片，但无需分配画布、读回或向桌面提交空帧。
            if l.opacity == 0. && !l.hit && l.glass.is_none() {
                if was_shown { l.surf.show(false); }
                l.dirty = false;
                continue;
            }
            if wait && l.surf.shown.get() { continue; }
            l.surf.place(x, y, size.0, size.1);
            let full = R::new(0.0, 0.0, l.size.0, l.size.1);
            let (look, blur) = l.appearance.resolve(&self.cfg);
            let glass = l.glass.map(|r| r.min(full.w.min(full.h) / 2.0));
            if let Some(r) = glass {
                l.surf.glass((look.0 < crate::config::CLEAR).then_some(full), r, blur);
            }
            // 小组件的文字跟着它背后的壁纸变深浅；自己写死了颜色的不受影响
            let ink = if l.deep && self.cfg.desk_ink {
                crate::wall::pick(mon);
                let b = |v: i32, n: i32, a: i32, m: i32| ((v - a) as f32 / m.max(1) as f32, (v + n - a) as f32 / m.max(1) as f32);
                let ((x0, x1), (y0, y1)) = (b(x, l.surf.w, q.left, q.right - q.left), b(y, l.surf.h, q.top, q.bottom - q.top));
                crate::wall::get().and_then(|w| w.shade([x0, y0, x1, y1])).map_or(0, |v| {
                    let t = self.g.tint(look.0, look.1);
                    // 拖动时底板不透明，字要按底板的颜色来
                    let a = if glass.is_none() { 0.0 } else if l.surf.lifted() { 1.0 } else { t.a.clamp(0.0, 1.0) };
                    if v * (1.0 - a) + crate::wall::lum(t.b, t.g, t.r) * a > 0.55 { 2 } else { 1 }
                })
            } else { 0 };
            let pick = l.pick.is_some();
            let alpha = (l.opacity * 255.).round() as u8;
            let cover = if canvas::uses_cover(&l.draw) {
                if let Some((rev, sz, ref px)) = self.cover_px {
                    if self.cover_bmp.as_ref().map(|c| c.0) != Some(rev) {
                        self.cover_bmp = Some((rev, self.g.bitmap(sz, px)));
                    }
                } else {
                    self.cover_bmp = None;
                }
                self.cover_bmp.as_ref().and_then(|c| c.1.as_ref())
            } else {
                None
            };
            let draw = |g: &Gfx| {
                if let Some(r) = glass {
                    // 明确指定材质时，整套风格的描边、渐变等不再覆盖它。
                    if l.appearance.material.is_some() { g.glass_plate(full, r, look); }
                    else { g.plate(full, r, look); }
                }
                g.ink.set(ink);
                g.transformed(full,l.zoom,l.rotation,||canvas::draw_with_cover(g, full, 1.0, s, &l.draw, |f, n| match pic(f, n) { AppIcon::Ready(b) => Some(b), _ => None }, cover));
                g.ink.set(0);
                if pick {
                    let r = glass.unwrap_or(12.0);
                    g.fill(full, r, C { a: 0.10, ..g.accent });
                    g.stroke(full.inset(1.0), (r - 1.0).max(0.0), g.accent, 2.0);
                }
            };
            if l.surf.direct() {
                if !l.surf.draw_overlay(&self.g, alpha, draw) {
                    self.layer_due = true;
                    continue;
                }
            } else {
                l.surf.draw_a(&self.g, alpha, draw);
            }
            l.dirty = wait;
            if let Some(t) = reel.filter(|_| complete && !wait) { if let Some(px) = l.surf.pixels() { l.reel.put(&l.draw, t, size, px); } }
        }
        self.layers = v;
        crate::wall::pick(self.spot_home().mon);
        self.layer_schedule.finish(t0, Instant::now());
    }
    /// 图片在哪。桌宠一秒要画几十次，找到的一秒内不再去磁盘上确认，和修改时间的缓存一样；没找到的每次都重新找
    fn pic_path(&self, f: &str) -> Option<String> {
        let mut known = self.paths.borrow_mut();
        if let Some((_, p)) = known.get(f).filter(|v| v.0.elapsed().as_millis() < 1000) { return Some(p.clone()); }
        let p = crate::panel::pic_file(&self.id, &self.dir, f).map(|p| p.to_string_lossy().into_owned());
        if known.len() > 256 { known.clear(); }
        match &p { Some(p) => { known.insert(f.into(), (Instant::now(), p.clone())); } None => { known.remove(f); } }
        p
    }
    /// 鼠标到了要留意的图层附近：动了才说，走远了说一次
    fn layer_near(&mut self) {
        let mut c = POINT::default();
        if !self.layers.iter().any(|l| l.near > 0.0 || l.met.is_some()) || unsafe { GetCursorPos(&mut c) }.is_err() { return; }
        for k in 0..self.layers.len() {
            let p = self.spot_or(&self.layers[k].screen);
            let m = in_rect(c, p.rect).then(|| p.local(c));
            let more = if self.layers[k].near > 0.0 || self.layers[k].met.is_some() { self.layer_over(&self.layers[k].plug, &p, c) } else { continue };
            let l = &mut self.layers[k];
            // 拖着的时候不说 far，松手后再看
            if l.down { continue; }
            let now = m.filter(|m| l.near > 0.0 && l.surf.shown.get() && gap(*m, l.at, l.size) <= l.near);
            if now == l.met { continue; }
            // 移到别的屏时只发一次 far，沿用上次在这块屏上的坐标。
            let Some((x, y)) = m.or(l.met) else { continue };
            l.met = now;
            let what = if now.is_some() { "near" } else { "far" };
            self.bridge.input(format!("{{\"name\":{},\"type\":\"{what}\",\"x\":{:.0},\"y\":{:.0}{more}}}", crate::live::quote(&l.name), x - l.off.0, y - l.off.1));
        }
    }
    /// 滚轮：delta 是格数，往上为正
    pub fn layer_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(l) = self.layers.iter().find(|l| l.surf.hwnd.0 as isize == h) else { return false };
        self.bridge.input(format!("{{\"name\":{},\"type\":\"wheel\",\"delta\":{}}}", crate::live::quote(&l.name), d as f32 / 120.0));
        true
    }
    /// 图层上的鼠标：按下之后一直跟到松开。不是图层返回假
    pub fn layer_mouse(&mut self, h: isize, what: &str, b: u8) -> bool {
        let Some(k) = self.layers.iter().position(|l| l.surf.hwnd.0 as isize == h) else { return false };
        let mut c = POINT::default();
        unsafe { let _ = GetCursorPos(&mut c); }
        // 自检时假装鼠标在这里
        #[cfg(feature = "shot")]
        if let Some((x, y)) = *crate::shot::CURSOR.lock().unwrap() { c = POINT { x, y }; }
        let p = self.spot_or(&self.layers[k].screen);
        let ((x, y), more) = (p.local(c), self.layer_over(&self.layers[k].plug, &p, c));
        let pace = (1000 / p.hz.max(60)).saturating_sub(1).clamp(3, 15) as u128;
        let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        if what == "down" && b == 0 {
            // 按住 Ctrl 点桌面上的小组件是选中它，插件收不到这一下
            if self.layers[k].deep && held(VK_CONTROL) { self.bridge.notice(Notice::Pick(self.layers[k].name.clone())); return true; }
            self.bridge.notice(Notice::Clear);
            self.layer_draw();
            if !self.game_first { worker::interactive(true); }
        }
        let peers = if self.layers[k].deep && self.layers[k].down && self.layers[k].drag && !held(VK_MENU) { self.layer_peers(k) } else { vec![] };
        let l = &mut self.layers[k];
        // 吸附时把鼠标说得偏一点：插件照着它算出来的就是吸附后的位置，存下来的也是
        let (x, y) = if peers.is_empty() { (x, y) } else {
            let to = (l.from.0 + x - l.grab.0, l.from.1 + y - l.grab.1);
            let at = snap(to, l.size, &peers);
            (x + at.0 - to.0, y + at.1 - to.1)
        };
        let mut say = what;
        // 换了地方，背后的壁纸不一样了，文字深浅重新算
        if what == "up" && l.deep && self.cfg.desk_ink { l.dirty = true; }
        let land = matches!(what, "up" | "cancel") && l.surf.lift(false);
        l.dirty |= land;
        match what {
            "down" if b == 0 => {
                (l.grab, l.from, l.said, l.drag) = ((x, y), l.at, vec![(x, y)], false);
                (l.down, l.down_at) = (true, Instant::now());
                unsafe { SetCapture(l.surf.hwnd); }
            }
            "up" if b == 0 => { if !l.finish_press() { return true; } }
            // 按着时被系统打断，也当作松开
            "cancel" => { if !l.finish_press() { return true; } say = "up"; }
            "leave" => if l.down || !std::mem::take(&mut l.over) { return true; },
            "move" => {
                if !std::mem::replace(&mut l.over, true) && !l.down { say = "enter"; }
                // 没按着时不必事事告诉插件；按着时跟随屏幕刷新率节流
                else if !l.down || l.moved.elapsed().as_millis() < pace { return true; }
                l.moved = Instant::now();
                // 插件在别的线程里，它的回应可能晚几次
                if l.down { if l.said.len() >= 24 { l.said.remove(0); } l.said.push((x, y)); }
            }
            _ => {}
        }
        let (plug, name, off) = (l.plug.clone(), l.name.clone(), l.off);
        let release = say == "up" && (b == 0 || what == "cancel");
        if release { worker::interactive(false); }
        if say == "move" && l.down || release || say == "down" && b == 0 {
            let screen = l.screen.clone();
            for item in self.layers.iter_mut().filter(|item| item.plug == plug && (item.name == name || !item.hit)) {
                if say != "move" { item.follow = Follow::default(); continue; }
                if item.screen != screen || !item.surf.shown.get() { continue; }
                if let Some(at) = item.follow.project((x, y), p.size(), item.size) {
                    let (px, py) = p.pos(at);
                    if (px, py) != (item.surf.x, item.surf.y) { item.surf.shift(px, py); }
                }
            }
        }
        if what == "up" && b == 1 {
            self.bridge.notice(Notice::Menu(plug.clone(), x, y));
        }
        self.bridge.input(format!("{{\"name\":{},\"type\":\"{say}\",\"x\":{:.1},\"y\":{:.1},\"button\":{b}{more}}}", crate::live::quote(&name), x - off.0, y - off.1));
        if land { self.layer_draw(); }
        true
    }
    /// 能对齐的图层：贴着桌面、看得见、点得到，铺满屏幕的装饰不算
    fn layer_fits(&self, l: &Layer) -> bool {
        let (w, h) = self.spot_or(&l.screen).size();
        l.deep && l.hit && l.surf.shown.get() && l.size.0 >= 8.0 && l.size.1 >= 8.0 && (l.size.0 < w * 0.8 || l.size.1 < h * 0.8)
    }
    fn layer_peers(&self, k: usize) -> Vec<R> {
        let mon = self.spot_or(&self.layers[k].screen).mon;
        let local = self.layers.iter().enumerate().filter(|(i, l)| *i != k && self.spot_or(&l.screen).mon == mon && self.layer_fits(l)).map(|(_, l)| R::new(l.at.0, l.at.1, l.size.0, l.size.1));
        let other = self.peers.values().flatten().filter(|l| l.hit && l.deep && self.spot_or(&l.screen).mon == mon);
        local.chain(other.map(|l| R::new(l.x,l.y,l.w,l.h))).collect()
    }
}
fn win_z_ranks() -> std::collections::HashMap<isize, usize> {
    let mut map = std::collections::HashMap::with_capacity(128);
    unsafe {
        let mut cur = GetTopWindow(None).unwrap_or_default();
        let mut rank = 0usize;
        while !cur.0.is_null() && rank < 2048 {
            if map.insert(cur.0 as isize, rank).is_none() {
                rank += 1;
            } else {
                break;
            }
            cur = GetWindow(cur, GW_HWNDNEXT).unwrap_or_default();
        }
    }
    map
}
/// 判断目标窗口矩形（向内缩 4px 忽略阴影/边框误差）是否已被前方窗口集合 front 的 2D 并集完全盖住
fn rect_covered_by_front(target: RECT, front: &[RECT]) -> bool {
    let inner = RECT {
        left: target.left + 4,
        top: target.top + 4,
        right: target.right - 4,
        bottom: target.bottom - 4,
    };
    // 太小的不判断，照常告诉插件
    if inner.right - inner.left < 12 || inner.bottom - inner.top < 12 { return false; }
    let mut pieces = vec![inner];
    for f in front {
        if pieces.is_empty() { return true; }
        let mut next = Vec::with_capacity(pieces.len() + 3);
        for p in pieces {
            if f.right <= p.left || f.left >= p.right || f.bottom <= p.top || f.top >= p.bottom {
                next.push(p);
                continue;
            }
            if f.top > p.top {
                next.push(RECT { left: p.left, top: p.top, right: p.right, bottom: f.top });
            }
            if f.bottom < p.bottom {
                next.push(RECT { left: p.left, top: f.bottom, right: p.right, bottom: p.bottom });
            }
            let mid_top = p.top.max(f.top);
            let mid_bot = p.bottom.min(f.bottom);
            if mid_bot > mid_top {
                if f.left > p.left {
                    next.push(RECT { left: p.left, top: mid_top, right: f.left, bottom: mid_bot });
                }
                if f.right < p.right {
                    next.push(RECT { left: f.right, top: mid_top, right: p.right, bottom: mid_bot });
                }
            }
        }
        next.retain(|q| q.right - q.left >= 12 && q.bottom - q.top >= 12);
        pieces = next;
        if pieces.len() > 128 { break; }
    }
    pieces.is_empty()
}
/// 点到矩形的距离，在里面是 0
fn gap(m: (f32, f32), at: (f32, f32), size: (f32, f32)) -> f32 { (at.0 - m.0).max(m.0 - at.0 - size.0).max(0.0).hypot((at.1 - m.1).max(m.1 - at.1 - size.1).max(0.0)) }
/// 挨得很近的几段并成一段
fn busy(mut v: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    v.retain(|r| r.1 > r.0);
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    v.into_iter().fold(vec![], |mut o: Vec<(f32, f32)>, r| { match o.last_mut() { Some(l) if r.0 <= l.1 + 12.0 => l.1 = l.1.max(r.1), _ => o.push(r) } o })
}
fn pos(q: RECT, s: f32, at: (f32, f32)) -> (i32, i32) { (q.left + (at.0 * s).round() as i32, q.top + (at.1 * s).round() as i32) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dock_plate_uses_drawn_bounds_in_screen_units() {
        assert!(dock_plate(0., 0., None).is_empty());
        let plate = R::new(1.25, 8., 44., 520.5);
        let field = dock_plate(5.5, 100., Some((plate, 44. * 0.42)));
        let dock: serde_json::Value = serde_json::from_str(&format!("{{\"pos\":1{field}}}")).unwrap();
        assert_eq!(dock["plate"], serde_json::json!({"x":6.75,"y":108.0,"w":44.0,"h":520.5,"radius":18.48}));
    }

    #[test]
    fn layout_events_coalesce_and_window_bounds_expire() {
        let mut watch = LayoutWatch::default();
        assert!(!watch.request(false));
        watch.enabled = true;
        assert!(!watch.request(true)); // 只订阅 Dock 和顶栏，不必响应窗口移动。
        let now = Instant::now();
        watch.windows = true;
        watch.sampled = Some(now);
        assert!(watch.request(false));
        assert!(!watch.needs_bounds(now + Duration::from_millis(LOOK.into())));
        assert!(watch.needs_bounds(now + Duration::from_millis(VERIFY.into())));
        // 本轮已经约好，窗口移动仍需让旧边界失效。
        assert!(!watch.request(true));
        assert!(watch.needs_bounds(now));
        assert!(!watch.request(true));
        assert!(std::mem::take(&mut watch.pending));
        assert!(watch.request(true));
    }
    #[test]
    fn drag_follows_latest_cursor_without_replaying_old_positions() {
        let mut f = Follow::default();
        let (screen, size) = ((1280., 720.), (72., 72.));
        f.observe((100., 80.), (64., 72.));
        assert_eq!(f.project((180., 120.), screen, size), None);
        f.observe((110., 90.), (74., 82.));
        // 回复还在路上时指针已经到了 180,120，下一帧不能倒退到 74,82。
        assert_eq!(f.project((180., 120.), screen, size), Some((144., 112.)));
        f.observe((119., 94.), (83., 86.));
        assert_eq!(f.project((188., 130.), screen, size), Some((152., 122.)));
        assert_eq!(f.project((1290., 300.), screen, size), None);
        // 脚本改成吸附或限制范围后，它自己的位置立即生效。
        f.observe((210., 150.), (90., 140.));
        assert_eq!(f.project((220., 160.), screen, size), None);
        assert!(f.display.is_none());
    }
    #[test]
    fn drag_ignores_clicks_and_stationary_widgets() {
        let mut f = Follow::default();
        for x in [30., 30., 30.5, 50., 70.] {
            f.observe((x, 30.), (10., 10.));
            assert!(f.project((90., 40.), (800., 600.), (90., 50.)).is_none());
        }
    }
    #[test]
    fn visibility_and_audio_follow_windows_added_hidden_and_removed() {
        let layer = |shown, covered| Remote {
            plug: "vis".into(), pick: None, covered, visibility: None,
            window: Window { name:"clock".into(), at:(0.,0.), size:(80.,80.), screen:"B".into(),
                hit:false, deep:true, shown, files:false, hwnd:0, x:0, y:0, w:80, h:80, scale:1. }
        };
        let mut layers = vec![layer(true, true)];
        assert!(all_hidden(layers.iter()));
        layers.push(layer(true, false));
        assert!(!all_hidden(layers.iter()));
        layers[1].window.shown = false;
        assert!(all_hidden(layers.iter()));
        layers.pop();
        assert!(all_hidden(layers.iter()));
        let reason = |off, full, shown, covered| visibility_reason(off, full, false, shown, covered);
        assert_eq!(reason(true, Some(true), false, false), "displayOff");
        assert_eq!(reason(false, None, false, false), "disconnected");
        assert_eq!(reason(false, Some(true), false, false), "fullscreen");
        assert_eq!(reason(false, Some(false), false, false), "hidden");
        assert_eq!(reason(false, Some(false), true, true), "covered");
        assert_eq!(reason(false, Some(false), true, false), "visible");
        let msg: serde_json::Value = serde_json::from_str(&visibility_event(&layers[0], "removed")).unwrap();
        assert!(msg["visible"] == false && msg["screen"] == "B" && msg["reason"] == "removed");
        layers.clear();
        assert!(!all_hidden(layers.iter()));
    }
    #[test]
    fn reel_keeps_only_matching_frames() {
        let pic = |n: f32| vec![Op::Sprite([0.0, 0.0, 9.0, 9.0, 8.0, 6.0, n], "a.png".into(), 0.0)];
        let size = (2, 1);
        assert!(Reel::fits(&pic(0.0), size) && !Reel::fits(&[], size) && !Reel::fits(&pic(0.0), (0, 5)) && !Reel::fits(&pic(0.0), (400, 400)));
        assert!(!Reel::fits(&[pic(0.0), vec![Op::Text([0.0; 5], canvas::Side::L, canvas::Ink::Fg, "字".into(), false)]].concat(), size));
        let mut r = Reel::default();
        r.put(&pic(1.0), vec![7], size, vec![1; 8]);
        assert_eq!(r.get(&pic(1.0), &[7], size), Some(&[1u8; 8][..]));
        // 换了格子、文件、大小都不能用旧的
        assert!(r.get(&pic(2.0), &[7], size).is_none() && r.get(&pic(1.0), &[8], size).is_none() && r.get(&pic(1.0), &[7], (1, 2)).is_none());
        // 文件更新后替换掉，不留两份；换了大小，旧的全扔
        r.put(&pic(1.0), vec![8], size, vec![2; 8]);
        assert_eq!((r.0.len(), r.get(&pic(1.0), &[8], size)), (1, Some(&[2u8; 8][..])));
        for i in 0..100 { r.put(&pic(i as f32), vec![8], size, vec![3; 8]); }
        assert_eq!(r.0.len(), Reel::MOST);
        r.put(&pic(1.0), vec![8], (1, 1), vec![4; 4]);
        assert_eq!(r.0.len(), 1);
    }
    #[test]
    fn room_for_layers() {
        let one = 3840.0 * 2160.0;
        assert_eq!((cost((10.0, 5.0), false), cost((10.0, 5.0), true), cost((0.0, 5.0), false)), (50.0, 0.0, 0.0));
        // 铺满整块屏的几层没问题，十几层不行
        let most = (0..MOST).take_while(|n| fits(0.0, one, *n as f32 * one, *n as f32 * one, one)).count();
        assert_eq!(most, 4);
        // 所有插件加起来也有上限；缩小、不变总是可以
        assert!(fits(0.0, one, 0.0, one * 7.0, one) && !fits(0.0, one, 0.0, one * 8.0, one));
        assert!(fits(one, one, one * 9.0, one * 9.0, one) && fits(one, 1.0, one * 9.0, one * 9.0, one) && !fits(1.0, one, one * 4.0, one * 4.0, one));
    }
    #[test]
    fn rests_after_a_while() {
        let (t, mut at) = (Instant::now(), None);
        let s = |n| t + std::time::Duration::from_secs(n);
        assert!(!rested(&mut at, false, s(0)) && !rested(&mut at, false, s(REST - 1)) && rested(&mut at, false, s(REST)));
        // 露过面就重新算
        assert!(!rested(&mut at, true, s(REST)) && !rested(&mut at, false, s(REST + 1)) && !rested(&mut at, false, s(REST * 2)));
        assert!(rested(&mut at, false, s(REST * 2 + 1)));
    }
    #[test]
    fn appearance_follows_only_unset_fields() {
        use crate::config::{Opts, LIQUID, SOLID, FROST};
        let mut c = Opts { style: LIQUID, alpha: 0.2, blur: 0.4, ..Default::default() };
        let mut a = Appearance::default();
        assert_eq!(a.resolve(&c), ((LIQUID, 0.2), 0.4));
        assert!(a.update(&Put { material: Some(Some(FROST)), alpha: Some(Some(0.0)), ..Default::default() }));
        assert!(!a.update(&Put { x: Some(12.0), ..Default::default() }));
        (c.style, c.alpha, c.blur) = (SOLID, 0.9, 0.6);
        assert_eq!(a.resolve(&c), ((FROST, 0.0), 0.6));
        assert!(a.update(&Put { material: Some(None), alpha: Some(None), blur: Some(Some(1.0)), ..Default::default() }));
        assert_eq!(a.resolve(&c), ((SOLID, 0.9), 1.0));
    }
    #[test]
    fn slow_layer_yields_without_losing_the_next_update() {
        let mut plan = Schedule::default();
        let now = Instant::now();
        let ms = Duration::from_millis;
        plan.finish(now, now + ms(2));
        assert!(plan.ready(now + ms(2)));
        plan.finish(now, now + ms(10));
        assert!(!plan.ready(now + ms(18)));
        assert!(plan.ready(now + ms(30)));
        plan.finish(now, now + ms(150));
        assert!(plan.ready(now + ms(200)));
    }
    #[test]
    fn only_large_pass_through_layers_use_composition() {
        assert!(Layer::overlay(false, false, (2048., 1280.), 1.25));
        assert!(!Layer::overlay(true, false, (2048., 1280.), 1.25));
        assert!(!Layer::overlay(false, true, (2048., 1280.), 1.25));
        assert!(!Layer::overlay(false, false, (1., 1.), 1.25));
        let pic = canvas::parse("sprite 0 0 160 160 4 4 0 cat.png");
        assert!(Reel::fits(&pic, (320, 320)));
        let mut r = Reel::default();
        for i in 0..20 {
            r.put(&canvas::parse(&format!("sprite 0 0 160 160 5 4 {i} cat.png")), vec![7], (320, 320), vec![1; 320*320*4]);
        }
        assert_eq!(r.0.len(), 12);
    }
    #[cfg(not(feature = "shot"))]
    #[test]
    #[ignore = "需要硬件显卡和窗口站，创建隐藏窗口"]
    fn overlay_keeps_alpha_and_click_through_on_fallback() {
        let g = Gfx::new(RENDER_GPU).unwrap();
        let class = windows::core::w!("STATIC");
        let mut s = Surface::overlay(&g, class, 1.25).unwrap();
        assert!(s.direct());
        s.shown.set(true);
        let mut snapshots = vec![];
        for _ in 0..2 {
            s.place(-9000, -9000, 400, 320);
            let draw = |g: &Gfx| g.fill(R::new(20., 20., 100., 100.), 5., rgba(0xFF8040, 0.6));
            if s.direct() {
                assert!(s.draw_overlay(&g, 180, draw) && s.direct());
            } else {
                assert!(s.try_draw_in(&g, 180, None, draw));
            }
            let ex = unsafe { GetWindowLongW(s.hwnd, GWL_EXSTYLE) } as u32;
            let flags = (WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_NOACTIVATE).0;
            assert_eq!(ex & flags, flags);
            assert!(!unsafe { IsWindowVisible(s.hwnd) }.as_bool());
            let px = s.test_pixels();
            assert_eq!(px[3], 0);
            assert_eq!(px[4 * (400 * 50 + 50) + 3], 153);
            snapshots.push(px);
            s.layered();
            assert!(!s.direct());
        }
        assert_eq!(snapshots[0].iter().zip(&snapshots[1]).filter(|(a,b)| a != b).count(), 0);
    }

    /// 同一线程、同一设备交替画顶栏、Dock、展开的岛和全屏图层。仅测提交开销，不要求特定显卡速度。
    #[cfg(not(feature = "shot"))]
    #[test]
    #[ignore = "需要硬件显卡和窗口站，创建隐藏窗口"]
    fn overlay_desktop_profile() {
        let g = Gfx::new(RENDER_GPU).unwrap();
        assert_eq!(g.kind, RENDER_GPU);
        let class = windows::core::w!("STATIC");
        let hidden = |mut s: Surface, w, h| {
            s.shown.set(true);
            s.place(-9000, -9000, w, h);
            s
        };
        let ui = [(2560, 58), (1560, 122), (650, 460)]
            .map(|(w, h)| hidden(Surface::bare(class, false, 1.).unwrap(), w, h));
        let image = g.bitmap(2048, &vec![180; 2048 * 2048 * 4]).unwrap();
        for direct in [false, true] {
            let mut layer = hidden(if direct { Surface::overlay(&g, class, 1.).unwrap() }
                else { Surface::bare(class, false, 1.).unwrap() }, 2560, 1600);
            let mut times = vec![];
            let mut skipped = 0;
            for frame in 0..121 {
                let start = Instant::now();
                let paint = |g: &Gfx| g.image(&image, R::new(-(frame as f32), 0., 3000., 1600.), 0.9);
                if !direct && frame % 5 == 0 { assert!(layer.try_draw_in(&g, 255, None, paint)); }
                for s in &ui {
                    let rect = R::new(0., 0., s.w as f32, s.h as f32);
                    assert!(s.try_draw_in(&g, 255, None, |g| g.fill(rect, 12., rgba(0x243650, 0.9))));
                }
                if direct && frame % 5 == 0 && !layer.draw_overlay(&g, 255, paint) { skipped += 1; }
                if frame > 0 && frame % 5 == 0 { times.push(start.elapsed().as_micros()); }
                std::thread::sleep(Duration::from_micros(8333).saturating_sub(start.elapsed()));
            }
            assert_eq!(layer.direct(), direct);
            assert!(skipped < 25);
            assert!(!unsafe { IsWindowVisible(layer.hwnd) }.as_bool());
            times.sort_unstable();
            println!("direct={direct} n={} skipped={skipped} p50_us={} p95_us={} max_us={}",
                times.len(), times[times.len()/2], times[times.len()*95/100], times.last().unwrap());
        }
    }

    fn test_layer() -> Layer {
        Layer {
            takes_files:false, opacity:1., zoom:1., rotation:0., appearance: Appearance::default(), screen: String::new(), stale: false, surf: Surface::bare(windows::core::w!("STATIC"), false, 1.0).unwrap(), reel: Reel::default(), plug: "a".into(), name: "p".into(), at: (0.0, 0.0), size: (300.0, 200.0),
            draw: canvas::parse("circle 1 1 1 fg"), hit: true, deep: false, glass: None, near: 0.0, met: None, dirty: false, down: false, over: false, moved: Instant::now(), down_at: Instant::now(),
            grab: (0.0, 0.0), from: (0.0, 0.0), said: vec![], drag: false, follow: Default::default(), off: (0.0, 0.0), place: None, pick: None, hid: None,
        }
    }
    #[test]
    fn interrupted_drag_finishes_once_and_leaves_other_capture_alone() {
        let mut l = test_layer();
        let other = test_layer();
        l.down = true;
        l.drag = true;
        l.said.push((1., 2.));
        unsafe { SetCapture(other.surf.hwnd); }
        assert!(l.finish_press() && !l.finish_press());
        assert!(!l.down && !l.drag && l.said.capacity() == 0);
        unsafe {
            assert_eq!(GetCapture(), other.surf.hwnd);
            SetCapture(l.surf.hwnd);
            l.down = true;
            assert!(l.finish_press() && GetCapture().0.is_null());
        }
    }
    #[test]
    fn desktop_and_top_layers_request_system_blur() {
        use crate::config::{LIQUID, FROST, CLEAR, SOLID};
        let mut layers = [test_layer()];
        layers[0].deep = true;
        layers[0].glass = Some(24.0);
        for m in [LIQUID, FROST, CLEAR, SOLID] {
            layers[0].appearance.material = Some(m);
            assert_eq!(effects(&layers), m < CLEAR);
        }
        layers[0].deep = false;
        layers[0].appearance.material = Some(LIQUID);
        assert!(effects(&layers));
        layers[0].glass = None;
        assert!(!effects(&layers));
    }
    /// 释放后窗口不会露出来，要画的还在
    #[test]
    fn resting_keeps_the_content() {
        let g = Gfx::new(RENDER_OLD).unwrap();
        let mut l = test_layer();
        l.surf.place(-9000, -9000, 300, 200);
        assert_eq!(l.surf.pixels().unwrap().len(), 300 * 200 * 4);
        l.rest(&g);
        assert_eq!((l.surf.pixels().unwrap().len(), l.dirty, l.size, l.draw.len(), l.surf.shown.get()), (4, true, (300.0, 200.0), 1, false));
        // 再来一次什么也不做
        l.dirty = false;
        l.rest(&g);
        assert!(!l.dirty);
    }
    #[test]
    fn snaps_to_neighbours() {
        let p = [R::new(100.0, 100.0, 200.0, 100.0)];
        // 左边对齐、右边对齐、并排留空隙
        assert_eq!(snap((108.0, 400.0), (80.0, 60.0), &p), (100.0, 400.0));
        assert_eq!(snap((215.0, 400.0), (80.0, 60.0), &p), (220.0, 400.0));
        assert_eq!(snap((306.0, 104.0), (80.0, 60.0), &p), (312.0, 100.0));
        assert_eq!(snap((104.0, 220.0), (80.0, 60.0), &p), (100.0, 212.0));
        // 离得远的不动；不在同一排的不会吸到它旁边
        assert_eq!(snap((330.0, 400.0), (80.0, 60.0), &p), (330.0, 400.0));
        assert_eq!(snap((311.0, 400.0), (80.0, 60.0), &p), (311.0, 400.0));
        assert_eq!(snap((108.0, 108.0), (80.0, 60.0), &[]), (108.0, 108.0));
    }
    #[test]
    fn aligns_together() {
        let v = [R::new(10.0, 0.0, 50.0, 20.0), R::new(30.0, 100.0, 80.0, 20.0), R::new(20.0, 30.0, 40.0, 20.0)];
        assert_eq!(align(&v, 1), [(10.0, 0.0), (10.0, 100.0), (10.0, 30.0)]);
        assert_eq!(align(&v, 2), [(60.0, 0.0), (30.0, 100.0), (70.0, 30.0)]);
        assert_eq!(align(&v, 3), [(10.0, 0.0), (30.0, 0.0), (20.0, 0.0)]);
        assert_eq!(align(&v, 4), [(10.0, 100.0), (30.0, 100.0), (20.0, 100.0)]);
        // 首尾不动，中间的匀开，顺序按位置来
        assert_eq!(align(&v, 5), [(10.0, 0.0), (30.0, 100.0), (20.0, 50.0)]);
        // 叠在一起的依次隔开
        assert_eq!(align(&[R::new(0.0, 0.0, 50.0, 9.0), R::new(10.0, 0.0, 50.0, 9.0)], 6), [(0.0, 0.0), (62.0, 0.0)]);
    }
    #[test]
    fn home_monitor_bounds() {
        let r = RECT { left: -1920, top: -80, right: 0, bottom: 1000 };
        let inside = |x, y| in_rect(POINT { x, y }, r);
        assert!(inside(-1920, -80) && inside(-1, 999));
        assert!(!inside(-1921, 0) && !inside(0, 0));
        assert!(!inside(-1, -81) && !inside(-1, 1000));
    }
    #[test]
    fn crosses_screens() {
        let s = |left, top, w, h, scale| Spot { at: None, mon: 0, rect: RECT { left, top, right: left + w, bottom: top + h }, scale, hz: 60, full: false };
        // 左边一块 100% 的副屏，主屏 150%
        let (main, side) = (s(0, 0, 2400, 1500, 1.5), s(-1920, 200, 1920, 1080, 1.0));
        assert_eq!((main.size(), side.size()), ((1600.0, 1000.0), (1920.0, 1080.0)));
        assert_eq!(side.local(POINT { x: -1, y: 200 }), (1919.0, 0.0));
        // 同一个物理位置，来回换算不变
        assert_eq!(main.onto(&side, (-10.0, 200.0)), (1905.0, 100.0));
        assert_eq!(side.onto(&main, (1905.0, 100.0)), (-10.0, 200.0));
        assert_eq!(main.pos((-10.0, 200.0)), side.pos((1905.0, 100.0)));
    }
    #[test]
    fn taller_than_bar() {
        // 任务栏小工具按「高出任务栏 16 像素以上」来忽略窗口，各种缩放下都要超过
        for s in [1.0, 1.25, 1.5, 1.75, 2.0, 3.0] { for bar in [24.0f32, 30.0, 33.0, 48.0] { assert!(tall(true, bar, s) > (bar * s).round() as i32 + 17); } }
        assert_eq!(tall(false, 30.0, 1.5), 0);
    }
    #[test]
    fn gaps() {
        assert_eq!(busy(vec![(100.0, 130.0), (0.0, 20.0), (25.0, 60.0), (30.0, 40.0), (70.0, 70.0)]), [(0.0, 60.0), (100.0, 130.0)]);
        assert_eq!((gap((5.0, 5.0), (0.0, 0.0), (10.0, 10.0)), gap((13.0, 14.0), (0.0, 0.0), (10.0, 10.0))), (0.0, 5.0));
    }
    #[test]
    fn joins() {
        let mut a = Put { name: "a".into(), x: Some(1.0), y: Some(2.0), ..Default::default() };
        assert!(a.join(&mut Put { name: "a".into(), x: Some(5.0), hit: Some(false), ..Default::default() }));
        assert_eq!((a.x, a.y, a.hit), (Some(5.0), Some(2.0), Some(false)));
        // 别的图层、拿掉的不合并
        assert!(!a.join(&mut Put { name: "b".into(), ..Default::default() }) && !a.join(&mut Put { name: "a".into(), gone: true, ..Default::default() }));
    }
    #[test]
    fn z_occlusion_single_and_union() {
        let rc = |l, t, r, b| RECT { left: l, top: t, right: r, bottom: b };
        let agy = rc(100, 325, 1820, 1080);
        let notepad = rc(648, 186, 1828, 786);
        let chrome_hidden = rc(150, 350, 1650, 1050);
        let wechat_union_hidden = rc(700, 220, 1600, 820);
        let thin_sliver = rc(95, 325, 1820, 1080); // 仅左侧露出 5px（扣掉 4px 仅剩 1px < 12px）

        // 单窗完全覆盖后台窗
        assert!(rect_covered_by_front(chrome_hidden, &[agy]));
        // 前台窗未盖住的部分（记事本上方露出 139px）保留
        assert!(!rect_covered_by_front(notepad, &[agy]));
        // 二者叠加（Antigravity + Notepad 联合覆盖 WeChat）判定为完全遮挡
        assert!(rect_covered_by_front(wechat_union_hidden, &[agy, notepad]));
        // 两个左右并排前景窗联合覆盖后台窗
        assert!(rect_covered_by_front(rc(200, 150, 1700, 900), &[rc(0, 0, 965, 1080), rc(955, 0, 1920, 1080)]));
        // 极细边框缝隙忽略
        assert!(rect_covered_by_front(thin_sliver, &[agy]));
        // 前面没有窗口时，再小也不算被盖住
        assert!(!rect_covered_by_front(rc(0, 0, 10, 10), &[]) && !rect_covered_by_front(agy, &[]));
    }
}
