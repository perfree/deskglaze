//! 插件的图层：JS 插件用 desk.layer(名字, { x, y, w, h, draw, hit, level, glass, near }) 在屏幕任意位置放一块透明画布，之后只写要改的几项。
//! 主程序只管放在哪、画什么、把鼠标和周围的布局告诉插件；怎么动、动成什么样都由插件自己决定。
//! 坐标是主位那块屏的逻辑坐标，左上角是 0,0。画布上全透明的地方鼠标会穿过去。
//! level 写 'desktop' 就贴在桌面上，在所有窗口下面，适合小组件；glass 是毛玻璃底板的圆角，和 Dock 一样的材质。
//! 贴着桌面的图层拖动时会吸附到旁边的图层，按住 Alt 不吸附；按住 Ctrl 点击可以多选，再从右键菜单里一起对齐。
//! 对齐后收到 type 为 place 的 layer 事件，带新的 x、y：照这个位置放并存下来，下次启动才还在那里。
//! near 写一个距离：鼠标离画布这么近时收到 type 为 near 的 layer 事件（带鼠标位置），走远了收到一次 far。
//! 清单里写了 api=8 的，space 事件里还有每一块的位置：dock.items 是 Dock 上的图标，bar.parts 是顶栏上的各块，都是 { id, kind, x, y, w, h }，
//! 坐标和图层一样是屏幕上的；id 这次运行里不变，同一个应用在两边一样。有 window 权限的再带上 name（应用或插件的名字）。
//! desk.dock.poke(id, { x, y }) 把 Dock 上的图标往那边拨一下，它自己晃着弹回来；不写往哪边就朝屏幕里弹。
use crate::app::*;
use crate::canvas::{self, Op};
use crate::gfx::*;
use crate::popup;
use std::collections::HashSet;
use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_CONTROL, VK_MENU};
use windows::Win32::UI::WindowsAndMessaging::*;

/// 一个插件最多几块
const MOST: usize = 16;
/// 多久看一次周围的布局（毫秒）
const LOOK: u32 = 120;
/// 左键已经松开、却一直没收到松开消息，等这么久再补（毫秒）
const LOST: u128 = 220;

/// 要改的几项；gone 是拿掉
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Put { pub name: String, pub x: Option<f32>, pub y: Option<f32>, pub w: Option<f32>, pub h: Option<f32>, pub draw: Option<Vec<Op>>, pub hit: Option<bool>, /** 贴着桌面 */ pub deep: Option<bool>, /** 毛玻璃底板的圆角，负数是不要 */ pub glass: Option<f32>, /** 鼠标离多近时告诉插件，0 是不用 */ pub near: Option<f32>, /** 图层光标：0 默认箭头，1 手指，2 隐藏（配合自绘手套等） */ pub cursor: Option<u8>, pub gone: bool }
impl Put {
    /// 界面还没来得及处理时，后来的盖在前面的上；有一方是拿掉就不能合并
    pub fn join(&mut self, n: &mut Put) -> bool {
        if self.name != n.name || self.gone || n.gone { return false; }
        macro_rules! over { ($($k:ident)*) => { $(if n.$k.is_some() { self.$k = n.$k.take(); })* } }
        over!(x y w h draw hit deep glass near cursor);
        true
    }
}

/// 仅记录非默认光标的插件图层 HWND（空闲时为空，零额外分配）
static SURF_CURSOR: std::sync::Mutex<Vec<(isize, u8)>> = std::sync::Mutex::new(Vec::new());
pub fn surf_cursor(hwnd: isize) -> u8 {
    SURF_CURSOR.lock().unwrap().iter().find(|(h, _)| *h == hwnd).map_or(0, |(_, c)| *c)
}
fn apply_win_cursor(c: u8) {
    unsafe {
        match c {
            2 => { SetCursor(None); }
            1 => { SetCursor(LoadCursorW(None, IDC_HAND).ok()); }
            _ => { SetCursor(LoadCursorW(None, IDC_ARROW).ok()); }
        }
    }
}
/// 判断窗口是否可见且正合法拥有光标（持有鼠标捕获，或无其他捕获者且指针正位于该窗口上）
fn hwnd_owns_cursor(hwnd: HWND) -> bool {
    if hwnd.0.is_null() { return false; }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() { return false; }
        let cap = GetCapture();
        if !cap.0.is_null() { return cap == hwnd; }
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_err() { return false; }
        let hit = WindowFromPoint(pt);
        hit == hwnd || GetAncestor(hit, GA_ROOT) == hwnd
    }
}
fn sync_surf_cursor(hwnd: HWND, c: u8) {
    if hwnd.0.is_null() { return; }
    let id = hwnd.0 as isize;
    let vis = unsafe { IsWindowVisible(hwnd).as_bool() };
    let eff = if vis { c } else { 0 };
    {
        let mut v = SURF_CURSOR.lock().unwrap();
        if eff == 0 {
            v.retain(|(h, _)| *h != id);
        } else if let Some((_, cur)) = v.iter_mut().find(|(h, _)| *h == id) {
            *cur = eff;
        } else {
            v.push((id, eff));
        }
    }
    if vis && hwnd_owns_cursor(hwnd) {
        apply_win_cursor(eff);
    }
}
/// 在隐藏、重建或销毁图层窗口前撤销自定义光标权限；仅在仍拥有捕获/光标或指针仍停留在隐身态时归还默认箭头，避免覆盖接手界面的光标
fn revoke_surf_cursor(hwnd: HWND) {
    if hwnd.0.is_null() { return; }
    let id = hwnd.0 as isize;
    let had_custom = {
        let mut v = SURF_CURSOR.lock().unwrap();
        let len = v.len();
        v.retain(|(h, _)| *h != id);
        v.len() < len
    };
    let captured = unsafe { GetCapture() } == hwnd;
    let owned = captured || hwnd_owns_cursor(hwnd);
    if captured {
        unsafe { let _ = ReleaseCapture(); }
    }
    if had_custom && (owned || (unsafe { GetCapture() }.0.is_null() && unsafe { GetCursor() }.0.is_null())) {
        apply_win_cursor(0);
    }
}
fn release_drag_cursor(hwnd: HWND, cursor: u8, release_cap: bool) {
    let was_cap = unsafe { GetCapture() } == hwnd;
    if release_cap && was_cap {
        unsafe { let _ = ReleaseCapture(); }
    }
    // 拖拽期间隐藏了系统指针且松手/中断后控制已不在本图层、无新捕获者且指针仍隐身时，归还默认箭头而不覆盖其他界面已设的光标
    if cursor == 2 && unsafe { GetCapture() }.0.is_null() && !hwnd_owns_cursor(hwnd) && unsafe { GetCursor() }.0.is_null() {
        apply_win_cursor(0);
    }
}
/// 隐藏或重建图层前统一结束进行中的按下手势：先向插件补发一次 `up`（若曾按下），再撤销光标权限并清空悬停/按下状态
fn end_layer_gesture(plugins: &mut crate::plugin::Host, screen: RECT, scale: f32, l: &mut Layer) {
    let was_down = std::mem::take(&mut l.down);
    l.over = false;
    if was_down {
        let c = crate::dock::cursor_pt();
        let (x, y) = ((c.0 - screen.left) as f32 / scale, (c.1 - screen.top) as f32 / scale);
        if l.surf.lift(false) { l.dirty = true; }
        plugins.layer_event(
            &l.plug,
            &format!(
                "{{\"name\":{},\"type\":\"up\",\"x\":{:.1},\"y\":{:.1},\"button\":0}}",
                crate::live::quote(&l.name),
                x - l.off.0,
                y - l.off.1,
            ),
        );
    }
    revoke_surf_cursor(l.surf.hwnd);
}

pub struct Layer {
    pub plug: String, pub name: String, pub surf: Surface, pub at: (f32, f32), size: (f32, f32), draw: Vec<Op>, hit: bool, deep: bool, glass: Option<f32>, near: f32, cursor: u8,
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
}
impl Drop for Layer {
    fn drop(&mut self) {
        revoke_surf_cursor(self.surf.hwnd);
    }
}
impl Layer {
    /// 样子变了就换一个窗口：穿透、玻璃都是建窗口时定下的
    fn window(g: &Gfx, scale: f32, hit: bool, deep: bool, glass: bool) -> Option<Surface> {
        let s = if deep { Surface::desktop(glass.then_some(g), crate::SURF_CLASS, scale) }
            else if glass { Surface::new(g, crate::SURF_CLASS, false, scale) }
            else { Surface::bare(crate::SURF_CLASS, false, scale) }.ok()?;
        if !hit { s.pass(); }
        Some(s)
    }
    /// 窗口的高度；贴着桌面的不会盖在顶栏上
    fn high(&self, s: f32, tall: i32) -> i32 { ((self.size.1 * s).ceil() as i32).max(if self.deep { 0 } else { tall }) }
    fn renew(&mut self, g: &Gfx, scale: f32) -> bool {
        if let Some(s) = Self::window(g, scale, self.hit, self.deep, self.glass.is_some()) {
            revoke_surf_cursor(self.surf.hwnd);
            (self.over, self.down) = (false, false);
            (self.surf, self.dirty) = (s, true);
            return true;
        }
        false
    }
    fn new(g: &Gfx, plug: &str, name: &str, scale: f32, (hit, deep, glass): (bool, bool, Option<f32>)) -> Option<Layer> {
        let now = Instant::now();
        Some(Layer { plug: plug.into(), name: name.into(), surf: Self::window(g, scale, hit, deep, glass.is_some())?, at: (0.0, 0.0), size: (0.0, 0.0), draw: vec![], hit, deep, glass, near: 0.0, cursor: 0, met: None, dirty: true, down: false, over: false, moved: now, down_at: now, grab: (0.0, 0.0), from: (0.0, 0.0), said: vec![], drag: false, off: (0.0, 0.0), place: None, pick: None })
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

impl App {
    /// 顶栏上的小窗至少要多高（物理像素），0 是不限
    pub fn slot_tall(&self) -> i32 { tall(self.cfg.tray_host && self.cfg.bar_on() && self.plugins.has_slots(), self.cfg.bar_h, self.scale) }
    /// 有插件要用图层时才定时看布局；都关了就收掉
    pub fn layer_sync(&mut self) {
        if self.plugins.layered() { self.timer(T_LAYER, LOOK); self.layer_tick(); } else { self.untimer(T_LAYER); self.layers.clear(); }
    }
    pub fn layer_tick(&mut self) {
        if self.away() { return self.home(|a| a.layer_tick()); }
        self.layer_clean();
        let (full, scale, tall) = (self.full, self.scale, self.slot_tall());
        // 换了缩放：窗口按新的比例重建
        for l in &mut self.layers {
            if l.surf.scale != scale {
                end_layer_gesture(&mut self.plugins, self.screen, scale, l);
                l.renew(&self.g, scale);
            }
            l.surf.follow();
            // 开关了插槽插件，或者顶栏换了高度
            if l.surf.shown.get() && l.surf.h != l.high(scale, tall) { l.dirty = true; }
            if full && l.surf.shown.get() {
                end_layer_gesture(&mut self.plugins, self.screen, scale, l);
                l.surf.show(false);
                l.dirty = true;
            }
        }
        // 整组层级由切窗、首次显示和每秒巡检恢复，前驱不可达时不在布局计时器里反复提顶。
        // 老插件收到的和以前一样；要名字的另写一份
        let (parts, names) = self.plugins.wants_parts();
        let now = [self.space(0), if parts { self.space(1) } else { String::new() }, if names { self.space(2) } else { String::new() }];
        let wins = if self.plugins.wants_layout() { self.space_wins() } else { String::new() };
        self.plugins.space(&now, &wins);
        self.layer_near();
        if self.layers.iter().any(|l| l.pick.is_some_and(|t| t.elapsed().as_secs() >= PICKED)) { self.layer_unpick(); }
        self.layer_draw();
    }
    /// 关掉的、重新载入的插件，它的图层都收掉，用过的图也不留
    fn layer_clean(&mut self) {
        let born = std::mem::take(&mut self.plugins.born);
        let before = self.layers.len();
        self.layers.retain(|l| !born.contains(&l.plug) && self.plugins.list.iter().any(|p| p.on && p.id == l.plug));
        if (self.layers.len() < before || !born.is_empty()) && self.pop.is_none() {
            let live = self.live_pics();
            self.icons.drop_pics(self.prefs.is_some(), &live);
            self.timer(T_TRIM, 5000);
        }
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
                let v: Vec<String> = self.dock.spots().into_iter().map(|(it, kind, r)| part(&it.key, kind, &it.name, rect(x + r.x, y + r.y, r.w, r.h))).collect();
                o += &format!(",\"items\":[{}]}}", v.join(","));
            }
        }
        if let Some(i) = self.island.as_ref().filter(|i| i.visible()) {
            let (w, h) = i.size();
            o += &format!(",\"island\":{{{},\"open\":{}}}", rect((sw - w) / 2.0, (i.surf.y - q.top) as f32 / s, w, h), i.open || i.flash.is_some());
        }
        o
    }
    /// 看得见的窗口的位置，没有标题和程序名。去掉系统留的隐形边框；按真实屏幕从前到后（Z 序）排列，并过滤被前方单窗或多窗完全盖住的后台窗
    fn space_wins(&self) -> String {
        let (s, q) = (self.scale, self.screen);
        let z_rank = win_z_ranks();
        let desk_front = desktop_shell_front().and_then(|(h, r)| z_rank.get(&(h.0 as isize)).map(|&rank| (rank, r)));
        let mut ordered: Vec<(usize, isize, RECT)> = self.wins.iter().filter_map(|w| {
            let (h, mut r) = (crate::tasks::hw(w.hwnd), RECT::default());
            unsafe {
                if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() || crate::tasks::cloaked(h) != 0 { return None; }
                if DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as _, size_of::<RECT>() as u32).is_err() { GetWindowRect(h, &mut r).ok()?; }
            }
            if r.right <= q.left || r.left >= q.right || r.bottom <= q.top || r.top >= q.bottom || r.right <= r.left || r.bottom <= r.top { return None; }
            Some((z_rank.get(&w.hwnd).copied().unwrap_or(usize::MAX), w.hwnd, r))
        }).collect();
        ordered.sort_by_key(|(rank, hwnd, _)| (*rank, *hwnd));

        let mut front_rects: Vec<RECT> = Vec::with_capacity(ordered.len() + 1);
        let mut desk_pushed = false;
        let mut out: Vec<String> = Vec::with_capacity(ordered.len().min(64));
        for (rank, hwnd, r) in ordered {
            if out.len() >= 64 { break; }
            if let Some((dr, drect)) = desk_front {
                if !desk_pushed && rank > dr {
                    front_rects.push(drect);
                    desk_pushed = true;
                }
            }
            let seen = RECT { left: r.left.max(q.left), top: r.top.max(q.top), right: r.right.min(q.right), bottom: r.bottom.min(q.bottom) };
            if rect_covered_by_front(seen, &front_rects) { continue; }
            front_rects.push(r);
            out.push(format!("{{\"id\":\"{:x}\",{}}}", hwnd, rect((r.left - q.left) as f32 / s, (r.top - q.top) as f32 / s, (r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s)));
        }
        out.join(",")
    }

    /// 插件改了图层
    pub fn layer_put(&mut self) {
        if self.away() { return self.home(|a| a.layer_put()); }
        self.layer_clean();
        let q = self.screen;
        let (sw, sh) = ((q.right - q.left) as f32 / self.scale, (q.bottom - q.top) as f32 / self.scale);
        for (plug, p) in std::mem::take(&mut self.plugins.puts) {
            let k = self.layers.iter().position(|l| l.plug == plug && l.name == p.name);
            if p.gone { if let Some(k) = k { self.layers.remove(k); } continue; }
            let k = match k {
                Some(k) => k,
                None => {
                    if self.layers.iter().filter(|l| l.plug == plug).count() >= MOST { continue; }
                    // 一开始就按要的样子建窗口，免得建好又重建
                    let look = (p.hit.unwrap_or(true), p.deep.unwrap_or(false), p.glass.filter(|r| *r >= 0.0).map(|r| r.min(100.0)));
                    let Some(l) = Layer::new(&self.g, &plug, &p.name, self.scale, look) else { continue };
                    self.layers.push(l);
                    self.layers.len() - 1
                }
            };
            let l = &mut self.layers[k];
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
            if (was.0, was.1, was.2.is_some()) != (l.hit, l.deep, l.glass.is_some()) {
                end_layer_gesture(&mut self.plugins, q, self.scale, l);
                if !l.renew(&self.g, self.scale) { (l.hit, l.deep, l.glass) = was; }
            }
            l.dirty |= was.2 != l.glass;
            l.near = p.near.unwrap_or(l.near).clamp(0.0, 4000.0);
            if let Some(c) = p.cursor.filter(|c| *c != l.cursor) {
                l.cursor = c;
                if l.surf.shown.get() { sync_surf_cursor(l.surf.hwnd, c); }
            }
            if let Some(d) = p.draw.filter(|d| *d != l.draw) { (l.draw, l.dirty) = (d, true); }
            l.dirty |= l.size != size;
            // 按着时改了大小：是在拉边，不是拖动
            if l.down && l.size != size { l.said.clear(); l.drag = false; }
            // 正被拖着走：Windows 10 上先去掉玻璃再动，松手恢复
            if l.down && l.at != at && l.surf.lift(true) { l.dirty = true; }
            // 只是挪动就不重画
            if !l.dirty && l.at != at { let (x, y) = pos(q, self.scale, l.at); l.surf.shift(x, y); }
        }
        self.layer_draw();
    }
    /// 插件拨了 Dock 上的图标。关了系统动画、Dock 没露出来时不动
    pub fn dock_pokes(&mut self) {
        let v = std::mem::take(&mut self.plugins.pokes);
        if v.is_empty() || !self.fx_ok() { return; }
        self.home(|a| if !a.full && a.cfg.dock_on() && a.dock.risen() { for (id, by) in v { a.dock.poke(id, by); } });
    }
    /// 画布重建后全部重画
    pub fn layer_redraw(&mut self) { for l in &mut self.layers { l.dirty = true; } self.layer_draw(); }
    /// 有变化的下一帧画。插件一条消息常常带着好几块，当场都画完要停顿几十毫秒
    pub fn layer_draw(&mut self) { self.layer_due = !self.full && self.layers.iter().any(|l| l.dirty); }
    /// 画变了的小组件，一帧里最多花几毫秒，画不完的下一帧接着画
    pub fn layer_frame(&mut self) {
        self.layer_due = false;
        if self.full || !self.layers.iter().any(|l| l.dirty) { return; }
        let t0 = Instant::now();
        let (s, q, tall) = (self.scale, self.screen, self.slot_tall());
        let mut v = std::mem::take(&mut self.layers);
        let mut newly_shown_top = Vec::new();
        for l in v.iter_mut().filter(|l| l.dirty) {
            if t0.elapsed().as_micros() > 3000 { self.layer_due = true; break; }
            if l.size.0 < 1.0 || l.size.1 < 1.0 || l.draw.is_empty() && l.glass.is_none() {
                if l.surf.shown.get() {
                    end_layer_gesture(&mut self.plugins, q, s, l);
                    l.surf.show(false);
                }
                l.dirty = false;
                continue;
            }
            let Some(p) = self.plugins.list.iter().find(|p| p.id == l.plug) else { continue };
            // 只为仍在加载且没有替代位图的图片保留上一帧。文件不存在或解码失败时照常画其他内容。
            let mut wait = false;
            let mut missing = false;
            for (f, n) in canvas::pics(&l.draw, 1.0, s) {
                let Some(path) = crate::panel::pic_file(&p.id, &p.dir, f) else { continue };
                let (bm, done) = self.icons.pic_for_layer(&path.to_string_lossy(), n);
                if !done {
                    wait = true;
                    missing |= bm.is_none();
                }
            }
            if missing && l.surf.shown.get() { continue; }
            let pic = |f: &str, n: i32| crate::panel::pic_file(&p.id, &p.dir, f).and_then(|f| self.icons.pic_for_layer(&f.to_string_lossy(), n).0);
            let was_shown = l.surf.shown.get();
            let (x, y) = pos(q, s, l.at);
            l.surf.place(x, y, (l.size.0 * s).ceil() as i32, l.high(s, tall));
            let (full, look) = (R::new(0.0, 0.0, l.size.0, l.size.1), (self.cfg.style, self.cfg.alpha));
            let glass = l.glass.map(|r| r.min(full.w.min(full.h) / 2.0));
            if let Some(r) = glass {
                l.surf.liquid.set(look.0 == crate::config::LIQUID);
                l.surf.glass((look.0 < crate::config::CLEAR).then_some(full), r, self.cfg.blur);
            }
            // 小组件的文字跟着它背后的壁纸变深浅；自己写死了颜色的不受影响
            let ink = if l.deep && self.cfg.desk_ink {
                crate::wall::pick(self.mon);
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
            l.surf.draw(&self.g, |g| {
                if let Some(r) = glass { g.plate(full, r, look); }
                g.ink.set(ink);
                canvas::draw(g, full, 1.0, s, &l.draw, pic);
                g.ink.set(0);
                if pick {
                    let r = glass.unwrap_or(12.0);
                    g.fill(full, r, C { a: 0.10, ..g.accent });
                    g.stroke(full.inset(1.0), (r - 1.0).max(0.0), g.accent, 2.0);
                }
            });
            if !was_shown && l.surf.shown.get() && !l.deep {
                newly_shown_top.push(crate::app::Obstruction::new(&l.surf));
            }
            if !was_shown && l.surf.shown.get() && l.cursor != 0 {
                sync_surf_cursor(l.surf.hwnd, l.cursor);
            }
            l.dirty = wait;
        }
        self.layers = v;
        if !newly_shown_top.is_empty() {
            let mut plugs = Vec::new();
            for l in &self.layers {
                if newly_shown_top.iter().any(|o| o.hwnd == l.surf.hwnd) && !plugs.contains(&l.plug.as_str()) { plugs.push(l.plug.as_str()); }
            }
            self.raise_top_plugin_groups(plugs, &mut newly_shown_top);
            self.raise_sensors(newly_shown_top);
        }
    }
    /// 按插件整组避让临时系统界面，通过的图层按全局 Z 序共用一条提顶链。
    fn raise_top_plugin_groups(&self, mut hit_plugs: Vec<&str>, out: &mut Vec<crate::app::Obstruction>) {
        retain_unblocked_plugs(&mut hit_plugs, |plug| {
            self.layers.iter().any(|l| !l.deep && l.surf.shown.get() && l.plug == plug && l.surf.blocked_by_transient())
        });
        if hit_plugs.is_empty() { return; }
        let ranks = win_z_ranks();
        let visible = self.layers.iter().enumerate()
            .filter(|(_, l)| !l.deep && l.surf.shown.get())
            .map(|(i, l)| (i, l.plug.as_str(), l.surf.hwnd.0 as isize));
        let order = plugin_layer_order(&hit_plugs, visible, &ranks);
        let group: Vec<_> = order.iter().map(|&(_, i)| &self.layers[i].surf).collect();
        let chrome: Vec<_> = self.chrome_surfaces().collect();
        let main = self.at.and_then(|i| self.rest.get(i)).map_or(&self.bar, |v| &v.bar).surf.hwnd;
        repair_group(&group, &chrome, &ranks, |h| self.above_layers(h), |h| {
            if h == main { crate::tray::raise_bar(h); }
        }, out);
    }
    /// 保持非桌面插件图层（如桌面宠物）位于刚提顶的顶栏/Dock 之上
    pub(crate) fn raise_top_layers(&self, chrome: &crate::gfx::Surface, raised: &mut Vec<crate::app::Obstruction>) {
        let cb = chrome.bounds();
        let mut hit_plugs: Vec<&str> = Vec::new();
        for l in &self.layers {
            if !l.deep && l.surf.shown.get() && crate::gfx::overlaps(cb, l.surf.bounds())
                && l.surf.coverage_including(l.surf.bounds(), |h| chrome.contains_hwnd(h), |h, _| chrome.contains_hwnd(h)) == Coverage::Covered
                && !hit_plugs.contains(&l.plug.as_str())
            {
                hit_plugs.push(&l.plug);
            }
        }
        if hit_plugs.is_empty() { return; }
        self.raise_top_plugin_groups(hit_plugs, raised);
    }
    /// 普通窗、桌面或某块屏的常驻栏盖住插件时，按原相对 Z 序整组恢复。
    pub(crate) fn heal_top_layers(&self, affected: &mut Vec<crate::app::Obstruction>) {
        if self.home_full() || self.layers.is_empty() || !crate::dock::live_cursor() { return; }
        let mut hit_plugs: Vec<&str> = Vec::new();
        for l in &self.layers {
            if l.deep || !l.surf.shown.get() || hit_plugs.contains(&l.plug.as_str()) { continue; }
            let covered = l.surf.lost_topmost() || layer_covered(&l.surf, |h| self.chrome_surfaces().any(|s| s.contains_hwnd(h)));
            if covered { hit_plugs.push(&l.plug); }
        }
        if hit_plugs.is_empty() { return; }
        self.raise_top_plugin_groups(hit_plugs, affected);
    }
    /// 图层正在用的图片
    pub fn layer_pics(&self) -> Vec<String> {
        self.layers.iter().filter_map(|l| Some((l, self.plugins.list.iter().find(|p| p.id == l.plug)?)))
            .flat_map(|(l, p)| canvas::pics(&l.draw, 1.0, 1.0).filter_map(|(f, _)| crate::panel::pic_file(&p.id, &p.dir, f))).map(|f| f.to_string_lossy().into_owned()).collect()
    }
    /// 岛和图层正在用的图片，清理缓存时要留着
    pub fn live_pics(&mut self) -> Vec<String> { self.home(|a| { let mut v = a.isle_pics(); v.extend(a.layer_pics()); v }) }

    /// 鼠标到了要留意的图层附近：动了才说，走远了说一次
    fn layer_near(&mut self) {
        // 截图工具会吞掉松开的消息，图层就一直以为还按着：补一次 up，插件照常收尾
        if self.layers.iter().any(|l| l.down && l.down_at.elapsed().as_millis() >= LOST) && !crate::dock::button_down() {
            let c = crate::dock::cursor_pt();
            let (x, y) = ((c.0 - self.screen.left) as f32 / self.scale, (c.1 - self.screen.top) as f32 / self.scale);
            for l in &mut self.layers {
                if !std::mem::take(&mut l.down) { continue; }
                release_drag_cursor(l.surf.hwnd, l.cursor, true);
                self.plugins.layer_event(&l.plug, &format!("{{\"name\":{},\"type\":\"up\",\"x\":{:.1},\"y\":{:.1},\"button\":0}}", crate::live::quote(&l.name), x - l.off.0, y - l.off.1));
            }
        }
        let mut c = POINT::default();
        if !self.layers.iter().any(|l| l.near > 0.0 || l.met.is_some()) || unsafe { GetCursorPos(&mut c) }.is_err() { return; }
        let m = in_rect(c, self.screen).then(|| ((c.x - self.screen.left) as f32 / self.scale, (c.y - self.screen.top) as f32 / self.scale));
        for l in &mut self.layers {
            // 拖着的时候不说 far，松手后再看
            if l.down { continue; }
            let now = m.filter(|m| l.near > 0.0 && l.surf.shown.get() && gap(*m, l.at, l.size) <= l.near);
            if now == l.met { continue; }
            // 移到别的屏时只发一次 far，沿用上次在主位屏上的坐标。
            let Some((x, y)) = m.or(l.met) else { continue };
            l.met = now;
            let what = if now.is_some() { "near" } else { "far" };
            self.plugins.layer_event(&l.plug, &format!("{{\"name\":{},\"type\":\"{what}\",\"x\":{:.0},\"y\":{:.0}}}", crate::live::quote(&l.name), x - l.off.0, y - l.off.1));
        }
    }
    /// 滚轮：delta 是格数，往上为正
    pub fn layer_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(l) = self.layers.iter().find(|l| l.surf.hwnd.0 as isize == h) else { return false };
        self.plugins.layer_event(&l.plug.clone(), &format!("{{\"name\":{},\"type\":\"wheel\",\"delta\":{}}}", crate::live::quote(&l.name), d as f32 / 120.0));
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
        let (x, y) = ((c.x - self.screen.left) as f32 / self.scale, (c.y - self.screen.top) as f32 / self.scale);
        let pace = (1000 / self.hz.max(60)).saturating_sub(1).clamp(3, 15) as u128;
        let held = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
        if what == "down" && b == 0 {
            // 按住 Ctrl 点桌面上的小组件是选中它，插件收不到这一下
            if self.layers[k].deep && held(VK_CONTROL) { self.layer_pick(k); return true; }
            self.layer_unpick();
            self.layer_draw();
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
            "up" if b == 0 => {
                if !std::mem::take(&mut l.down) { return true; }
                release_drag_cursor(l.surf.hwnd, l.cursor, true);
            }
            // 按着时被系统打断，也当作松开
            "cancel" => {
                if !std::mem::take(&mut l.down) { return true; }
                release_drag_cursor(l.surf.hwnd, l.cursor, false);
                say = "up";
            }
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
        if what == "up" && b == 1 {
            if let Some(i) = self.plugins.list.iter().position(|p| p.id == plug) { let mut m = self.layer_menu(k); m.extend(self.plugin_menu(i)); self.toggle(popup::Kind::Menu(m), popup::At::Point(x, y)); }
        }
        self.plugins.layer_event(&plug, &format!("{{\"name\":{},\"type\":\"{say}\",\"x\":{:.1},\"y\":{:.1},\"button\":{b}}}", crate::live::quote(&name), x - off.0, y - off.1));
        if land { self.layer_draw(); }
        true
    }
    /// 能对齐的图层：贴着桌面、看得见、点得到，铺满屏幕的装饰不算
    fn layer_fits(&self, l: &Layer) -> bool {
        let (w, h) = ((self.screen.right - self.screen.left) as f32 / self.scale, (self.screen.bottom - self.screen.top) as f32 / self.scale);
        l.deep && l.hit && l.surf.shown.get() && l.size.0 >= 8.0 && l.size.1 >= 8.0 && (l.size.0 < w * 0.8 || l.size.1 < h * 0.8)
    }
    fn layer_peers(&self, k: usize) -> Vec<R> {
        self.layers.iter().enumerate().filter(|(i, l)| *i != k && self.layer_fits(l)).map(|(_, l)| R::new(l.at.0, l.at.1, l.size.0, l.size.1)).collect()
    }
    pub fn layer_pick(&mut self, k: usize) {
        if !self.layer_fits(&self.layers[k]) { return; }
        let now = Instant::now();
        let l = &mut self.layers[k];
        (l.pick, l.dirty) = (if l.pick.is_some() { None } else { Some(now) }, true);
        for l in &mut self.layers { if l.pick.is_some() { l.pick = Some(now); } }
        self.layer_draw();
    }
    fn layer_unpick(&mut self) { for l in &mut self.layers { if l.pick.take().is_some() { l.dirty = true; } } }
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
        if how == 0 { self.layer_unpick(); return self.layer_draw(); }
        let k: Vec<usize> = (0..self.layers.len()).filter(|i| self.layers[*i].pick.is_some()).collect();
        let v: Vec<R> = k.iter().map(|i| { let l = &self.layers[*i]; R::new(l.at.0, l.at.1, l.size.0, l.size.1) }).collect();
        let (w, h) = ((self.screen.right - self.screen.left) as f32 / self.scale, (self.screen.bottom - self.screen.top) as f32 / self.scale);
        for (i, to) in k.into_iter().zip(align(&v, how)) {
            let l = &mut self.layers[i];
            let round = |v: f32, m: f32| (v.clamp(0.0, m.max(0.0)) * 10.0).round() / 10.0;
            let to = (round(to.0, w - l.size.0), round(to.1, h - l.size.1));
            (l.pick, l.dirty) = (Some(Instant::now()), true);
            if close(to, l.at, 0.05) { continue; }
            l.off = (l.off.0 + to.0 - l.at.0, l.off.1 + to.1 - l.at.1);
            (l.at, l.place) = (to, Some(to));
            let (x, y) = pos(self.screen, self.scale, to);
            l.surf.shift(x, y);
            self.plugins.layer_event(&l.plug, &format!("{{\"name\":{},\"type\":\"place\",\"x\":{:.1},\"y\":{:.1}}}", crate::live::quote(&l.name), to.0, to.1));
        }
    }
}
/// 遍历 Win32 顶层窗口链表，返回从最前（0）到最后的实时 Z 序排名
pub(crate) fn win_z_ranks() -> std::collections::HashMap<isize, usize> {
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
pub(crate) fn desktop_shell() -> Option<(HWND, u32)> {
    let shell = unsafe { GetShellWindow() };
    if shell.0.is_null() { return None; }
    let pid = crate::taskbar::pid_of(shell);
    (pid != 0).then_some((shell, pid))
}
/// 其他进程也能创建同名窗口，只信任系统桌面壳进程的宿主。
pub(crate) fn hosts_desktop(h: HWND, shell_pid: u32) -> bool {
    crate::taskbar::pid_of(h) == shell_pid
        && unsafe { FindWindowExW(Some(h), None, windows::core::w!("SHELLDLL_DefView"), None) }.is_ok_and(|c| !c.0.is_null())
}
/// 桌面图标通常在 Progman 下，也可能由同一进程的顶层 WorkerW 承载。
pub(crate) fn desktop_shell_front() -> Option<(HWND, RECT)> {
    let (shell, shell_pid) = desktop_shell()?;
    let host = |h| unsafe {
        if !hosts_desktop(h, shell_pid) || !IsWindowVisible(h).as_bool() || crate::tasks::cloaked(h) != 0 { return None; }
        let mut r = RECT::default();
        GetWindowRect(h, &mut r).ok()?;
        (r.right > r.left && r.bottom > r.top).then_some((h, r))
    };
    if let Some(desk) = host(shell) { return Some(desk); }
    let mut after = None;
    for _ in 0..64 {
        let h = unsafe { FindWindowExW(None, after, windows::core::w!("WorkerW"), None) }.ok()?;
        if h.0.is_null() || Some(h) == after { break; }
        if let Some(desk) = host(h) { return Some(desk); }
        after = Some(h);
    }
    None
}

/// Win+D 后即使前台已经切走，仍只需从桌面往后查。平时桌面在末尾，无需遍历全部窗口。
#[derive(Default)]
pub(crate) struct DesktopCover {
    rect: RECT,
    behind: HashSet<isize>,
}
impl DesktopCover {
    pub(crate) fn current() -> Self {
        let Some((desk, rect)) = desktop_shell_front() else { return Self::default() };
        let mut behind = HashSet::new();
        let mut cur = desk;
        for _ in 0..2048 {
            let Ok(next) = (unsafe { GetWindow(cur, GW_HWNDNEXT) }) else { break };
            if next.0.is_null() || next == desk || !behind.insert(next.0 as isize) { break; }
            cur = next;
        }
        Self { rect, behind }
    }
    pub(crate) fn hides(&self, hwnd: isize, r: RECT, screen: RECT) -> bool {
        if !self.behind.contains(&hwnd) { return false; }
        // 跨屏窗口只检查当前屏上的部分，桌面没有完全盖住时保留。
        let on_mon = RECT {
            left: r.left.max(screen.left), top: r.top.max(screen.top),
            right: r.right.min(screen.right), bottom: r.bottom.min(screen.bottom),
        };
        on_mon.left < on_mon.right && on_mon.top < on_mon.bottom
            && on_mon.left >= self.rect.left && on_mon.top >= self.rect.top
            && on_mon.right <= self.rect.right && on_mon.bottom <= self.rect.bottom
    }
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
/// 自有置顶窗口只有常驻栏参与判定，外部沿用顶栏和 Dock 的判定规则。
fn layer_covered(s: &Surface, chrome: impl Fn(HWND) -> bool) -> bool {
    s.coverage_including(s.bounds(), &chrome, |h, _| {
        chrome(h) || crate::taskbar::pid_of(h) != std::process::id() && crate::app::sunk_occluder(h)
    }) == Coverage::Covered
}

/// 高权限窗口可能不让我们排在它后面。只往下找，绝不从它上面绕过去。
fn below_ceiling(first: HWND, mut next: impl FnMut(HWND) -> Option<HWND>, mut place: impl FnMut(HWND) -> Option<HWND>) -> Option<HWND> {
    let mut cur = first;
    for _ in 0..2048 {
        if let Some(anchor) = place(cur) { return Some(anchor); }
        let after = next(cur)?;
        if after == cur || after == first { break; }
        cur = after;
    }
    None
}

/// 桌宠下一帧就可能飞到菜单上。自家弹层一律留在前面，外部置顶窗只在相交时避让。
fn repair_group(group: &[&Surface], chrome: &[&Surface], ranks: &std::collections::HashMap<isize, usize>,
    protected: impl Fn(HWND) -> bool, mut bar_moved: impl FnMut(HWND), out: &mut Vec<Obstruction>) {
    let Some(first) = group.first() else { return };
    let rank = |h: HWND| ranks.get(&(h.0 as isize)).copied();
    let last = |s: &Surface| s.under_hwnd().unwrap_or(s.hwnd);
    let mut ceiling = None;
    let mut sunk = false;
    let mut bars: Vec<(usize, &Surface)> = Vec::new();
    for s in group {
        if rank(s.hwnd).is_none() { return; }
        let status = s.coverage(s.bounds(), |h, _| crate::taskbar::pid_of(h) != std::process::id() && crate::app::sunk_occluder(h));
        if status == Coverage::SkipRaise { return; }
        sunk |= s.lost_topmost() || status == Coverage::Covered;
    }
    let visible_top = |h: HWND| unsafe { on_top(h) && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && crate::tasks::cloaked(h) == 0 };
    for (&id, &pos) in ranks {
        let h = HWND(id as _);
        if !visible_top(h) || !protected(h) { continue; }
        if crate::taskbar::pid_of(h) != std::process::id() {
            let mut r = RECT::default();
            if unsafe { GetWindowRect(h, &mut r) }.is_err() || !group.iter().any(|s| crate::gfx::overlaps(s.bounds(), r)) { continue; }
        }
        if ceiling.is_none_or(|(old, _)| pos > old) { ceiling = Some((pos, h)); }
    }
    for &bar in chrome {
        if !group.iter().any(|s| crate::gfx::overlaps(s.bounds(), bar.bounds())) { continue; }
        if let Some(pos) = std::iter::once(bar.hwnd).chain(bar.under_hwnd()).filter(|&h| visible_top(h)).filter_map(rank).min() {
            bars.push((pos, bar));
        }
    }
    bars.sort_by_key(|x| x.0);
    let mut tail = last(group.last().unwrap());
    let mut limit = rank(tail).unwrap_or(usize::MAX);
    if let Some((floor, ceil)) = ceiling {
        let anchor = below_ceiling(ceil, |h| unsafe { GetWindow(h, GW_HWNDNEXT) }.ok().filter(|w| on_top(*w)), |h| {
            if group.iter().any(|s| s.contains_hwnd(h)) { return None; }
            let a = chrome.iter().find(|s| s.contains_hwnd(h)).map_or(h, |s| last(s));
            if rank(a)? < floor || !crate::zorder::safe_anchor(a, true) { return None; }
            first.raise_behind(a).then_some(a)
        });
        let Some(a) = anchor else { return };
        limit = rank(a).unwrap();
    } else if sunk {
        if !first.raise_checked() { return; }
        limit = 0;
    }
    // 只是常驻栏挡住时让栏退一步，避免把插件提到远处的画中画前面。
    if ceiling.is_some() || sunk {
        tail = last(first);
        for s in &group[1..] {
            if !s.raise_behind(tail) { return; }
            tail = last(s);
        }
    }
    for (_, bar) in bars.into_iter().filter(|(pos, _)| *pos <= limit) {
        if bar.blocked_by_transient() || !bar.raise_behind(tail) { return; }
        tail = last(bar);
        bar_moved(bar.hwnd);
    }
    for s in group {
        if !out.iter().any(|o| o.hwnd == s.hwnd) { out.push(Obstruction::new(s)); }
    }
}

/// 过滤掉组内存在被瞬态系统界面阻断的插件，避免同插件部分提顶永久打乱 Z 序
fn retain_unblocked_plugs(hit_plugs: &mut Vec<&str>, is_blocked: impl Fn(&str) -> bool) {
    hit_plugs.retain(|plug| !is_blocked(plug));
}
/// 窗口重建后，插件的存储顺序和当前前后关系可能不同，甚至多个插件的图层会交错。
fn plugin_layer_order<'a>(plugs: &[&str], visible: impl Iterator<Item = (usize, &'a str, isize)>, ranks: &std::collections::HashMap<isize, usize>) -> Vec<(usize, usize)> {
    let mut order: Vec<_> = visible.filter(|(_, plug, _)| plugs.contains(plug))
        .map(|(i, _, hwnd)| (ranks.get(&hwnd).copied().unwrap_or(usize::MAX), i))
        .collect();
    order.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    order
}

fn pos(q: RECT, s: f32, at: (f32, f32)) -> (i32, i32) { (q.left + (at.0 * s).round() as i32, q.top + (at.1 * s).round() as i32) }

#[cfg(test)]
mod tests {
    use super::*;
    fn ordered(windows: &[HWND]) {
        let ranks = win_z_ranks();
        let positions: Vec<_> = windows.iter().map(|h| ranks[&(h.0 as isize)]).collect();
        assert!(positions.windows(2).all(|p| p[0] < p[1]), "相对次序错误 {positions:?}");
    }

    fn surface(x: i32, glass: bool) -> Surface {
        unsafe {
            let mut s = Surface::bare(windows::core::w!("Static"), false, 1.0).unwrap();
            if glass { s.test_under(); }
            s.place(x, -28500, 50, 50);
            for h in s.under_hwnd().into_iter().chain([s.hwnd]) {
                SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                SetWindowPos(h, Some(HWND_TOPMOST), s.x, s.y, s.w, s.h, SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOOWNERZORDER).unwrap();
            }
            s.shown.set(true);
            s
        }
    }

    #[test]
    fn only_chrome_and_its_glass_trigger_topmost_layer_repair() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let make = |glass| surface(-28500, glass);
            let plugin = make(false);
            let (bar, dock) = (make(true), make(true));
            let panel = make(false);
            let chrome = [&bar, &dock];
            let is_chrome = |h| chrome.iter().any(|s| s.contains_hwnd(h));
            assert!(!layer_covered(&plugin, |_| false));
            for s in chrome {
                assert!(layer_covered(&plugin, |h| s.hwnd == h));
                assert!(layer_covered(&plugin, |h| s.under_hwnd() == Some(h)));
                assert!(!crate::app::sunk_occluder(s.hwnd));
            }
            let pinned = make(false);
            let repair = || repair_group(&[&plugin], &chrome, &win_z_ranks(), |h| h == panel.hwnd || h == pinned.hwnd, |_| {}, &mut vec![]);
            repair();
            assert!(!layer_covered(&plugin, is_chrome));
            ordered(&[pinned.hwnd, panel.hwnd, plugin.hwnd]);
            let under = dock.under_hwnd().unwrap();
            SetWindowPos(under, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            assert!(layer_covered(&plugin, is_chrome), "单独挪动的穿透玻璃也要自愈");
            // 玻璃越过了弹层，单提插件会连弹层一起盖掉。
            repair();
            assert!(!layer_covered(&plugin, is_chrome));
            ordered(&[pinned.hwnd, panel.hwnd, plugin.hwnd, dock.hwnd, under]);
        }
    }

    #[test]
    fn denied_ceiling_only_searches_downward() {
        let (ceil, busy, bar, glass) = (HWND(1 as _), HWND(2 as _), HWND(3 as _), HWND(4 as _));
        let mut tried = Vec::new();
        let after = below_ceiling(ceil, |h| if h == ceil { Some(busy) } else { Some(bar) }, |h| {
            tried.push(h);
            (h == bar).then_some(glass)
        });
        assert_eq!(after, Some(glass));
        assert_eq!(tried, [ceil, busy, bar]);
        assert_eq!(below_ceiling(ceil, |_| None, |_| None), None);
    }

    #[test]
    fn dropped_surface_keeps_its_glass_when_the_anchor_is_unavailable() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let plugin = surface(-28500, true);
            let glass = plugin.under_hwnd().unwrap();
            let bar = surface(-28500, true);
            let ceiling = surface(-28500, false);
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            SetWindowPos(plugin.hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, f).unwrap();
            assert!(plugin.lost_topmost() && on_top(glass));
            let mark = windows::core::w!("DeskGlaze.Fade");
            SetPropW(ceiling.hwnd, mark, Some(HANDLE(1 as _))).unwrap();
            assert!(!plugin.raise_behind(ceiling.hwnd));
            assert!(!on_top(plugin.hwnd) && !on_top(glass));
            ordered(&[ceiling.hwnd, bar.hwnd, plugin.hwnd, glass]);
            repair_group(&[&plugin], &[&bar], &win_z_ranks(), |h| h == ceiling.hwnd, |_| {}, &mut vec![]);
            RemovePropW(ceiling.hwnd, mark).unwrap();
            assert!(!plugin.lost_topmost());
            ordered(&[ceiling.hwnd, plugin.hwnd, glass, bar.hwnd, bar.under_hwnd().unwrap()]);
        }
    }

    #[test]
    fn chrome_only_repair_does_not_jump_to_the_front() {
        let _lock = crate::fx::z_test_lock();
        let plugin = surface(-28500, true);
        let bar = surface(-28500, true);
        let other = surface(-28100, false);
        let mut moved = vec![];
        repair_group(&[&plugin], &[&bar], &win_z_ranks(), |_| false, |h| moved.push(h), &mut vec![]);
        assert_eq!(moved, [bar.hwnd]);
        ordered(&[other.hwnd, plugin.hwnd, plugin.under_hwnd().unwrap(), bar.hwnd, bar.under_hwnd().unwrap()]);
    }

    #[test]
    fn moving_layers_stay_below_distant_preview_island_and_glance() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            let src = CreateWindowExW(WS_EX_NOACTIVATE, windows::core::w!("Static"), None, WS_POPUP | WS_VISIBLE, -28200, -28500, 128, 128, None, None, None, None).unwrap();
            let panel = surface(-28100, true);
            let island = surface(-28300, false);
            let glass = panel.under_hwnd().unwrap();
            let g = crate::glance::Glance::new(src.0 as isize, glass).unwrap();
            let b = surface(-28700, true);
            let a = surface(-28500, true);
            let bar = surface(-28500, true);
            let protect = |h| panel.contains_hwnd(h) || island.contains_hwnd(h) || g.contains_hwnd(h);
            let mut out = vec![];
            repair_group(&[&a, &b], &[&bar], &win_z_ranks(), protect, |_| {}, &mut out);
            assert_eq!(out.len(), 2);
            ordered(&[island.hwnd, panel.hwnd, glass, g.hwnd(), a.hwnd, a.under_hwnd().unwrap(), b.hwnd, b.under_hwnd().unwrap(), bar.hwnd]);
            panel.raise();
            g.follow(glass);
            ordered(&[panel.hwnd, glass, g.hwnd(), island.hwnd, a.hwnd, b.hwnd]);
            // 弹出的系统菜单只挡到组里一块时，也不能把另一块单独提到它上面。
            let class = windows::core::w!("Xaml_WindowedPopupClass");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: class, ..Default::default() });
            let menu = CreateWindowExW(WS_EX_TOPMOST | WS_EX_NOACTIVATE, class, None, WS_POPUP | WS_VISIBLE,
                -28500, -28500, 45, 45, None, None, Some(hi), None).unwrap();
            out.clear();
            repair_group(&[&a, &b], &[&bar], &win_z_ranks(), protect, |_| {}, &mut out);
            assert!(out.is_empty());
            ordered(&[menu, a.hwnd, b.hwnd, bar.hwnd]);
            let _ = DestroyWindow(menu);
            drop(g);
            let _ = DestroyWindow(src);
        }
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
    #[test]
    fn desktop_only_hides_windows_behind_it_on_the_covered_monitor() {
        let rc = |left, top, right, bottom| RECT { left, top, right, bottom };
        let left = rc(-1920, 0, 0, 1080);
        let right = rc(0, 0, 1920, 1080);
        let spanning = rc(-400, 20, 800, 900);
        let desk = DesktopCover { rect: left, behind: HashSet::from([42]) };
        assert!(desk.hides(42, left, left));
        assert!(!desk.hides(43, left, left)); // 新打开的前窗
        assert!(desk.hides(42, spanning, left));
        assert!(!desk.hides(42, spanning, right));
        assert!(!desk.hides(42, right, left)); // 当前屏没有交集
        let partial = DesktopCover { rect: rc(-1920, 0, -1, 1080), ..desk };
        assert!(!partial.hides(42, spanning, left));
    }

    #[test]
    fn plugin_layers_keep_global_z_order_after_rebuild() {
        let visible = [(0, "A", 10), (1, "A", 11), (2, "B", 20), (3, "B", 21), (4, "C", 30)];
        // A 重建后最靠前，B 的一层夹在 A 的两层之间，未参与恢复的 C 不入链。
        let ranks = std::collections::HashMap::from([(11, 1), (20, 2), (10, 3), (21, 4), (30, 0)]);
        let order = plugin_layer_order(&["A", "B"], visible.into_iter(), &ranks);
        assert_eq!(order, [(1, 1), (2, 2), (3, 0), (4, 3)]);
    }

    #[test]
    fn group_transient_filter_defers_whole_plugin() {
        let mut plugs = vec!["capybara", "paper-plane"];
        // capybara 组内有上层被系统菜单阻断，整组暂缓；未受阻插件照常保留
        retain_unblocked_plugs(&mut plugs, |p| p == "capybara");
        assert_eq!(plugs, vec!["paper-plane"]);
    }
}
