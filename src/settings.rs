//! 设置窗口：左侧分类、右侧分组卡片，每一行对应配置里的一个键，改完立即生效。
//! 与弹出面板不同，它是一个普通窗口：可拖动、调大小、最小化、最大化，点别处不会消失。
use crate::app::*;
use crate::config::*;
use crate::gfx::*;
use crate::glide::{hop, rubber};
use crate::plugin::Ctl;
use crate::popup::*;
use crate::*;
use windows::Win32::UI::Input::Ime::ImmAssociateContextEx;

#[path = "onboarding.rs"]
pub mod onboarding;
#[path = "donor_view.rs"]
mod donor_view;
pub use donor_view::{DonorAction, DonorView};

mod window;
mod market;
pub use window::PrefsMotion;

/// 边栏宽度
const SIDE: f32 = 208.0;
/// 内容区左边缘
const CX: f32 = M + SIDE;
/// 标题行高度
const TOP: f32 = 52.0;
// 测量文字和绘制使用同一套设置窗口字号，不改变桌面面板和插件自绘内容。
const PAGE_TITLE: f32 = 16.5;
const GROUP_TITLE: f32 = 13.5;
const LABEL_SIZE: f32 = 12.5;
const CONTROL_SIZE: f32 = 12.0;
/// 设置列表中单行开关、滑块和分段选择的行高
const CONTROL_ROW: f32 = 38.0;
/// Windows 样式的窗口按钮：一个多宽、多高
const BTN: (f32, f32) = (44.0, 32.0);
/// 没调过大小时的窗口大小、最小的大小；内容一行最宽多少，再宽就居中留白
const SIZE: (f32, f32) = (960.0, 720.0);
const LEAST: (f32, f32) = (716.0, 420.0);
const WIDE: f32 = 820.0;
/// 搜索框的输入焦点，与插件的键区分开
pub const FIND: &str = "#find";
pub const CLOCK_FORMAT: &str = "#clock_format";
use crate::lang::tr;
const TABS: [(&str, u32, u32); 14] = [
    ("nav.style", 0xE790, 0xBF5AF2),
    ("nav.dock", 0xE90E, 0x0A84FF),
    ("nav.bar", 0xE7F4, 0x5E5CE6),
    ("set.apps", 0xE71D, 0xFF9F0A),
    ("nav.windows", 0xE7C4, 0x0EA5E9),
    ("tab.panels", 0xE737, 0x00A5A8),
    ("nav.icons", 0xEB9F, 0xFF375F),
    ("tab.control", 0xE9E9, 0x64748B),
    ("nav.notifications", 0xEA8F, 0xFF453A),
    ("nav.keys", 0xE765, 0xAC8E68),
    ("tab.system", 0xE713, 0x8E8E93),
    ("tab.plugins", 0xEA86, 0x0BA86B),
    ("tab.about", 0xE946, 0x3A7BD5),
    ("tab.support", 0xEB52, 0xFF5365),
];
/// Act::Tab、Act::Goto 的编号：第几页 + 第几小节 × 100
pub const APPS: usize = 3;
pub const SWITCHER: usize = 4;
const PANELS: usize = 5;
const ICONS: usize = 6;
pub const CONTROL: usize = 7;
const NOTES: usize = 8;
const KEYS: usize = 9;
pub(crate) const SYS: usize = 10;
pub const UPDATE: usize = 100 + SYS;
pub(crate) const BACKUP: usize = 300 + SYS;
const BUG: usize = 100 + ABOUT;
pub const TRAY: usize = 402;
pub const PLUG: usize = 11;
pub const STORE_SOURCE: usize = 100 + PLUG;
pub const ABOUT: usize = 12;
pub const SUPPORT: usize = 13;
const WEBSITE: &str = env!("CARGO_PKG_HOMEPAGE");
const REPO: &str = env!("CARGO_PKG_REPOSITORY");
use crate::people::AUTHOR;

// 保留已有页面编号供菜单、向导和外部跳转使用，合并的页面只从新位置建立搜索索引。
const SIDEBAR: [usize; 11] = [
    0, 1, 2, APPS, SWITCHER, CONTROL, NOTES, PLUG, SYS,
    ABOUT, SUPPORT,
];
const SIDEBAR_DIVIDER: f32 = 12.0;

fn destination(id: usize) -> (usize, usize) {
    match id % 100 {
        PANELS => (0, 3),
        ICONS => (0, 4),
        KEYS => (SWITCHER, 2),
        tab if SIDEBAR.contains(&tab) => (tab, id / 100),
        _ => (0, 0),
    }
}

fn sidebar_layout(h: f32) -> [(usize, R); SIDEBAR.len()] {
    let top = TOP + 36.0;
    let step = ((h - top - 8.0 - SIDEBAR_DIVIDER) / SIDEBAR.len() as f32).min(36.0);
    let mut y = M + top;
    SIDEBAR.map(|id| {
        if id == ABOUT { y += SIDEBAR_DIVIDER; }
        let rect = R::new(M + 10.0, y, SIDE - 20.0, step - 2.0);
        y += step;
        (id, rect)
    })
}

pub(crate) const DOT_PICKER: &str = "#pick-dock-indicator";

/// Windows COLORREF 是 00BBGGRR，配置与画笔使用 00RRGGBB。
fn swap_rgb(rgb: u32) -> u32 { rgb.swap_bytes() >> 8 }

fn pick_dot_color(owner: isize, initial: u32) -> Option<u32> {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::Dialogs::*;
    let mut colors = [COLORREF(0xFFFFFF); 16];
    for (slot, color) in colors.iter_mut().zip(ACCENTS) { *slot = COLORREF(swap_rgb(color)); }
    let mut dialog = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: HWND(owner as _),
        rgbResult: COLORREF(swap_rgb(initial)),
        lpCustColors: colors.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN | CC_ANYCOLOR,
        ..Default::default()
    };
    unsafe { ChooseColorW(&mut dialog) }.as_bool().then(|| swap_rgb(dialog.rgbResult.0))
}

const ACCENTS: [u32; 8] = [0x0A84FF, 0x5E5CE6, 0xBF5AF2, 0xFF375F, 0xFF453A, 0xFF9F0A, 0x30D158, 0x8E8E93];
const APP_KEYS: [(&str, &str); 5] = [("set.off", ""), ("set.hotkey.win", "win"), ("set.hotkey.alt", "alt+space"), ("Ctrl+`", "ctrl+`"), ("set.hotkey.ctrlalt", "ctrl+alt+space")];
pub const PLUG_KEYS: [(&str, &str); 9] = [("set.off", ""), ("set.hotkey.dctrl", "double+ctrl"), ("set.hotkey.dalt", "double+alt"), ("set.hotkey.dshift", "double+shift"), ("set.hotkey.alt", "alt+space"), ("set.hotkey.ctrlalt", "ctrl+alt+space"), ("Ctrl+Shift+Space", "ctrl+shift+space"), ("Ctrl+Alt+K", "ctrl+alt+k"), ("Ctrl+Shift+K", "ctrl+shift+k")];
pub fn hotkey_label(k: &str) -> String {
    if k.is_empty() { return tr("set.off").into(); }
    if let Some((label, _)) = PLUG_KEYS.iter().find(|(l, v)| *l == k || v.eq_ignore_ascii_case(k)) { return tr(label).into(); }
    match k.to_ascii_lowercase().as_str() {
        "win" => tr("set.hotkey.win").into(),
        "ctrl+`" => "Ctrl+`".into(),
        "double+win" => "Double Win".into(),
        "ctrl+shift+v" => "Ctrl+Shift+V".into(),
        "ctrl+alt+v" => "Ctrl+Alt+V".into(),
        _ => k.into(),
    }
}

/// bar 是顶栏的 (材质, 底色浓度)：1 毛玻璃 3 透明 4 纯色
struct Preset { name: &'static str, note: &'static str, style: u8, alpha: f32, blur: f32, radius: f32, margin: f32, bar: (u8, f32), tile: bool, /** 图标配色、顶栏胶囊 */ look: u8, pill: u8, /** 配色 */ pal: u8, /** 底板的画法 */ finish: u8, /** 新风格才有：顶栏的 (悬浮间距, 圆角) */ float: Option<(f32, f32)> }
/// 前 OLD 套的数值不要改：有人正用着。后面几套各有各的轮廓，不带配色
#[cfg(test)]
const OLD: usize = 15;
fn material_alpha(style: u8) -> f32 {
    match style { LIQUID => 0.24, CLEAR => 0.0, SOLID => 1.0, _ => 0.42 }
}

const fn fresh(name: &'static str, note: &'static str, (style, alpha): (u8, f32), radius: f32, bar: (u8, f32), float: (f32, f32), finish: u8) -> Preset {
    Preset { name, note, style, alpha, blur: 1.0, radius, margin: 0.0, bar, tile: true, look: 0, pill: 0, pal: 0, finish, float: Some(float) }
}
const PRESETS: [Preset; 23] = [
    Preset { name: "set.liquid", note: "macOS 27", style: LIQUID, alpha: 0.24, blur: 1.0, radius: 0.38, margin: 7.0, bar: (3, 0.0), tile: true, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "preset.clear_glass", note: "macOS 26", style: LIQUID, alpha: 0.06, blur: 0.55, radius: 0.42, margin: 7.0, bar: (3, 0.0), tile: true, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "set.frost", note: "macOS 11–15", style: FROST, alpha: 0.42, blur: 1.0, radius: 0.30, margin: 6.0, bar: (1, 0.35), tile: true, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "preset.classic", note: "OS X 10.10", style: FROST, alpha: 0.62, blur: 1.0, radius: 0.07, margin: 0.0, bar: (1, 0.80), tile: false, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "set.clear", note: "preset.clear.note", style: CLEAR, alpha: 0.0, blur: 0.0, radius: 0.3, margin: 6.0, bar: (3, 0.0), tile: true, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "set.solid", note: "preset.solid.note", style: SOLID, alpha: 1.0, blur: 0.0, radius: 0.3, margin: 6.0, bar: (4, 1.0), tile: true, look: 0, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "preset.pill", note: "preset.pill.note", style: FROST, alpha: 0.50, blur: 1.0, radius: 0.50, margin: 9.0, bar: (3, 0.0), tile: true, look: 0, pill: 1, pal: 0, finish: 0, float: None },
    Preset { name: "preset.tint", note: "preset.tint.note", style: LIQUID, alpha: 0.14, blur: 1.0, radius: 0.40, margin: 7.0, bar: (3, 0.0), tile: true, look: 2, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "set.mono", note: "preset.mono.note", style: FROST, alpha: 0.70, blur: 1.0, radius: 0.24, margin: 6.0, bar: (1, 0.70), tile: true, look: 1, pill: 0, pal: 0, finish: 0, float: None },
    Preset { name: "preset.nord", note: "preset.nord.note", style: FROST, alpha: 0.72, blur: 1.0, radius: 0.30, margin: 7.0, bar: (1, 0.72), tile: true, look: 0, pill: 0, pal: 1, finish: 0, float: None },
    Preset { name: "preset.mocha", note: "Catppuccin", style: SOLID, alpha: 1.0, blur: 0.0, radius: 0.36, margin: 8.0, bar: (4, 1.0), tile: true, look: 0, pill: 0, pal: 2, finish: 0, float: None },
    Preset { name: "preset.dracula", note: "Dracula", style: SOLID, alpha: 1.0, blur: 0.0, radius: 0.20, margin: 6.0, bar: (4, 1.0), tile: true, look: 0, pill: 0, pal: 3, finish: 0, float: None },
    Preset { name: "preset.tokyo", note: "preset.tokyo.note", style: FROST, alpha: 0.64, blur: 1.0, radius: 0.46, margin: 9.0, bar: (3, 0.0), tile: true, look: 0, pill: 1, pal: 5, finish: 0, float: None },
    Preset { name: "preset.sakura", note: "preset.sakura.note", style: LIQUID, alpha: 0.42, blur: 1.0, radius: 0.48, margin: 8.0, bar: (1, 0.50), tile: true, look: 0, pill: 0, pal: 10, finish: 0, float: None },
    Preset { name: "preset.midnight", note: "preset.midnight.note", style: SOLID, alpha: 1.0, blur: 0.0, radius: 0.28, margin: 5.0, bar: (4, 1.0), tile: true, look: 0, pill: 0, pal: 11, finish: 0, float: None },
    fresh("preset.isle", "preset.isle.note", (FROST, 0.62), 0.50, (1, 0.62), (6.0, 15.0), LIFT),
    Preset { pill: 2, ..fresh("preset.tiles", "preset.tiles.note", (SOLID, 0.92), 0.30, (3, 0.0), (3.0, 0.0), TILES) },
    fresh("preset.shelf", "preset.shelf.note", (LIQUID, 0.30), 0.18, (3, 0.0), (0.0, 0.0), STAND),
    fresh("preset.bold", "preset.bold.note", (SOLID, 1.0), 0.18, (4, 1.0), (6.0, 9.0), BOLD),
    fresh("preset.neon", "preset.neon.note", (SOLID, 0.94), 0.26, (4, 0.94), (6.0, 10.0), NEON),
    fresh("preset.blend", "preset.blend.note", (FROST, 0.50), 0.38, (1, 0.50), (0.0, 0.0), BLEND),
    fresh("preset.wire", "preset.wire.note", (FROST, 0.30), 0.0, (1, 0.30), (0.0, 0.0), WIRE),
    fresh("preset.flat", "preset.flat.note", (SOLID, 1.0), 0.0, (4, 1.0), (0.0, 0.0), FLAT),
];
impl Preset {
    /// 经典风格：顶栏始终贴边、满宽，与 macOS 一致。
    /// 新风格只管长相：配色、Dock 离屏幕边缘多远、顶栏多宽都不碰
    fn put(&self, o: &mut Opts) {
        o.finish = self.finish;
        if let Some((gap, rad)) = self.float {
            (o.style, o.alpha, o.blur, o.tile, o.icon_look, o.bar_pill) = (self.style, self.alpha, self.blur, self.tile, self.look, self.pill);
            // 贴着屏幕边的 Dock 保持直角
            o.radius = if o.margin > 0.0 { self.radius } else { 0.0 };
            ((o.bar_style, o.bar_alpha), o.bar_gap, o.bar_radius) = (self.bar, gap, rad);
            return;
        }
        (o.style, o.alpha, o.blur, o.radius, o.margin, o.tile) = (self.style, self.alpha, self.blur, self.radius, self.margin, self.tile);
        (o.icon_look, o.bar_pill) = (self.look, self.pill);
        if o.palette != self.pal { o.set_pal(self.pal); }
        ((o.bar_style, o.bar_alpha), o.bar_gap, o.bar_radius, o.bar_w) = (self.bar, 0.0, 0.0, 100.0);
    }
    /// 换布局会动 Dock 的边距，不算换了风格
    fn on(&self, o: &Opts) -> bool { let mut n = *o; self.put(&mut n); n.margin = o.margin; n == *o }
}
/// 正用着的风格原本的 Dock 圆角
pub fn style_radius(o: &Opts) -> Option<f32> { PRESETS.iter().find(|p| p.on(o)).map(|p| p.radius) }
/// 把风格会改的那些项从 a 换回来，别的不动
fn relook(o: &mut Opts, a: &Opts) {
    (o.style, o.alpha, o.blur, o.radius, o.margin, o.tile, o.icon_look, o.bar_pill, o.finish) = (a.style, a.alpha, a.blur, a.radius, a.margin, a.tile, a.icon_look, a.bar_pill, a.finish);
    (o.palette, o.accent, o.accent_auto) = (a.palette, a.accent, a.accent_auto);
    (o.bar_style, o.bar_alpha, o.bar_gap, o.bar_radius, o.bar_w) = (a.bar_style, a.bar_alpha, a.bar_gap, a.bar_radius, a.bar_w);
}

/// 风格、布局的卡片：小样多高、上下两张隔多远
const CARD_H: f32 = 104.0;
const CARD_STEP: f32 = 154.0;
/// 小样后面的壁纸：模糊过的那张和它铺在哪里，底板用它冒充毛玻璃
pub struct Back(Option<(windows::Win32::Graphics::Direct2D::ID2D1Bitmap, R)>);
impl Back {
    /// 在 r 里露出模糊的壁纸，op 是模糊的强弱
    pub fn frost(&self, g: &Gfx, r: R, rad: f32, op: f32) { if let Some((b, at)) = &self.0 { g.image_part(b, *at, r, rad, op); } }
}
pub type Pics = Vec<Option<windows::Win32::Graphics::Direct2D::ID2D1Bitmap>>;
/// 小样里的第 i 个图标：第一个是应用按钮，后面是 Dock 上的应用，不够就用设置图标补一个
pub fn card_icon(g: &Gfx, pics: &Pics, i: usize, q: R, op: f32) {
    match (i, i.checked_sub(1).and_then(|k| pics.get(k))) {
        (0, _) => crate::dock::apps_icon(g, q),
        (_, Some(Some(b))) => g.image(b, q, op),
        (_, None) if i == pics.len() + 1 => crate::dock::prefs_icon(g, q),
        _ => {
            let icons = [(0x1477DD,0xE714), (0x187D88,0xE8A5), (0xCC4270,0xE8D6), (0x64778E,0xE74D)];
            let (color, glyph) = icons[i % icons.len()];
            g.fill(q.inset(q.w * 0.04), q.w * 0.22, rgba(color, op));
            g.glyph(glyph, q, q.w * 0.52, rgba(0xFFFFFF, op));
        }
    }
}

/// 设置里的卡片、按钮：比面板的更实，加一圈细边，分组才看得清
fn plate(g: &Gfx, r: R, rad: f32) {
    let (fill, edge) = match (g.dark, g.pal) {
        (true, _) => (rgba(0xFFFFFF, 0.07), rgba(0xFFFFFF, 0.06)),
        (false, 0) => (rgba(0xF8F8FA, 1.0), rgba(0, 0.12)),
        (false, _) => (rgba(0xFFFFFF, 1.0), rgba(0, 0.05)),
    };
    g.fill(r, rad, fill);
    g.stroke(r.inset(0.4), rad - 0.4, edge, 0.8);
}
/// 浮起来的卡片：下面一圈柔和的影子，加一道强调色的边；k 是浮起的程度
fn float(g: &Gfx, r: R, rad: f32, k: f32) {
    if k > 0.0 {
        for (d, a) in [(9.0, 0.025), (5.0, 0.035), (2.0, 0.05)] { g.fill(R::new(r.x - d, r.y - d + 4.0, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, rgba(0, a * k)); }
        // 深色的卡片是半透明的，先垫一层，影子才不会透上来
        if g.dark { g.fill(r, rad, rgba(0x2C2C2F, k)); }
    }
    plate(g, r, rad);
}
/// 标题旁的小胶囊徽标（如「实验性」）
fn badge(g: &Gfx, x: f32, cy: f32, text: &str) {
    let bw = (g.width(text, 11.0, true) + 14.0).ceil();
    let bh = 20.0;
    let r = R::new(x, cy - bh / 2.0, bw, bh);
    g.fill(r, bh / 2.0, rgba(0xFF9F0A, if g.dark { 0.18 } else { 0.14 }));
    g.stroke(r.inset(0.4), bh / 2.0 - 0.4, rgba(0xFF9F0A, if g.dark { 0.36 } else { 0.32 }), 0.8);
    g.text(text, r, 11.0, true, Al::C, if g.dark { rgba(0xFFB340, 1.0) } else { rgba(0xB25E00, 1.0) });
}
fn mix(a: C, b: C, k: f32) -> C { let f = |a: f32, b: f32| a + (b - a) * k; C { r: f(a.r, b.r), g: f(a.g, b.g), b: f(a.b, b.b), a: f(a.a, b.a) } }

/// 模块位置那块板：区域名字的宽度、一个模块的高度、之间的空隙
const BOARD_X: f32 = 64.0;
const CHIP: f32 = 28.0;
const GAP: f32 = 7.0;
const ZONES: [&str; 4] = ["set.zone.left", "set.zone.center", "set.zone.right", "set.zone.hide"];
fn mod_of(key: &str) -> Option<u8> { key.strip_prefix("#mod")?.parse().ok() }
pub fn mod_key(m: u8) -> String { format!("#mod{m}") }
fn mod_widths(g: &Gfx) -> Vec<f32> { (0..crate::config::mods_len() as u8).map(|m| (g.width(&crate::config::mod_name(m), 12.5, false).min(140.0) + 26.0).ceil()).collect() }

/// 各模块排在哪：一排放不下就折行
struct Board { /** (模块, 区, 位置) */ at: Vec<(u8, usize, R)>, rows: [R; 4], h: f32 }
impl Board {
    fn lists(zones: &[Vec<u8>; 3]) -> [Vec<u8>; 4] {
        let rest = (0..MODS.len() as u8).filter(|m| !zones.iter().any(|z| z.contains(m))).collect();
        [zones[0].clone(), zones[1].clone(), zones[2].clone(), rest]
    }
    /// 一个区里每个模块的 (左边, 第几行)
    fn flow(l: &[u8], ws: &[f32], w: f32) -> Vec<(f32, usize)> {
        let (mut x, mut n) = (0.0, 0);
        l.iter().map(|m| {
            let mw = ws[*m as usize];
            if x > 0.0 && x + mw > w { (x, n) = (0.0, n + 1); }
            let at = (x, n);
            x += mw + GAP;
            at
        }).collect()
    }
    fn lines(l: &[u8], ws: &[f32], w: f32) -> usize { Self::flow(l, ws, w).last().map_or(1, |a| a.1 + 1) }
    /// held：正拿着的模块。每排都按「它放在这里」留够高度，拖动时各排的位置才不会来回跳
    fn new(zones: &[Vec<u8>; 3], ws: &[f32], w: f32, held: Option<u8>) -> Board {
        let (l, mut at, mut y) = (Self::lists(zones), vec![], 0.0);
        let rows = std::array::from_fn(|z| {
            let n = match held {
                None => Self::lines(&l[z], ws, w),
                Some(m) => {
                    let v: Vec<u8> = l[z].iter().copied().filter(|x| *x != m).collect();
                    (0..=v.len()).map(|i| { let mut v = v.clone(); v.insert(i, m); Self::lines(&v, ws, w) }).max().unwrap_or(1)
                }
            };
            for (m, (x, k)) in l[z].iter().zip(Self::flow(&l[z], ws, w)) { at.push((*m, z, R::new(x, y + 9.0 + k as f32 * (CHIP + GAP), ws[*m as usize], CHIP))); }
            let r = R::new(0.0, y, w, 18.0 + n as f32 * (CHIP + GAP) - GAP);
            y += r.h;
            r
        });
        Board { at, rows, h: y }
    }
    /// 拿着的 m 左边缘、纵向中心在 p：该放进哪个区的第几个。只看其余模块的位置，与 m 现在排在哪无关，不会来回换
    fn drop(zones: &[Vec<u8>; 3], ws: &[f32], w: f32, m: u8, p: (f32, f32)) -> (usize, usize) {
        let b = Self::new(zones, ws, w, Some(m));
        let z = b.rows.iter().position(|r| p.1 < r.y + r.h).unwrap_or(3);
        let l: Vec<u8> = Self::lists(zones)[z].iter().copied().filter(|x| *x != m).collect();
        // 快到边上时仍算最后一行
        let last = ((b.rows[z].h - 18.0 + GAP) / (CHIP + GAP)).round() as usize - 1;
        let k = (((p.1 - b.rows[z].y - 9.0 + GAP / 2.0) / (CHIP + GAP)).floor().max(0.0) as usize).min(last);
        let n = l.iter().zip(Self::flow(&l, ws, w)).take_while(|(x, a)| a.1 < k || a.1 == k && a.0 + ws[**x as usize] / 2.0 < p.0).count();
        (z, n)
    }
}

/// 搜索到的一项设置：在哪一页、哪一小节，名称，说明和选项，所在位置的名字，在页面里的位置
#[derive(Clone, Debug)]
pub struct Found { tab: usize, sec: usize, binding: Option<&'static str>, pub name: String, more: String, path: Vec<String>, r: R }
impl Found {
    /// 位置名，连续重复的只写一次
    fn place(&self) -> String { let mut v: Vec<&str> = self.path.iter().map(String::as_str).filter(|s| !s.is_empty()).collect(); v.dedup(); v.join(" › ") }
    /// 每个词都要对上，越小越靠前：名称 0–2，说明和选项 3，所在的页和小节 4
    fn score(&self, words: &[String]) -> Option<u32> {
        thread_local! { static READ: std::cell::RefCell<std::collections::HashMap<String, String>> = Default::default(); }
        let hit = |t: &str, w: &str| READ.with(|m| {
            let mut m = m.borrow_mut();
            let r = m.entry(t.to_string()).or_insert_with(|| crate::pinyin::read(t));
            crate::pinyin::hit(t, r, w)
        });
        // 单个字母在说明里几乎总能找到，不算
        let long = |w: &str| w.chars().count() > 1 || !w.is_ascii();
        words.iter().map(|w| {
            if let Some(k) = hit(&self.name, w) { return Some(k as u32); }
            if long(w) && self.name.to_lowercase().contains(w) { return Some(2); }
            if long(w) && self.more.to_lowercase().contains(w) { return Some(3); }
            if long(w) && self.path.iter().any(|t| hit(t, w).is_some() || t.to_lowercase().contains(w)) { return Some(4); }
            // 中文查询常把页面与选项连写，如“顶栏预览”“Dock指示点”。
            let page = self.path.first()?.to_lowercase();
            let rest = w.strip_prefix(&page).filter(|q| q.starts_with(|c: char| !c.is_ascii()))?;
            (self.name.contains(rest) || self.more.contains(rest) || self.path.iter().skip(1).any(|p| p.contains(rest))).then_some(4)
        }).sum()
    }
}

/// 逐行排版；滚出可视区的部分不接收点击。
/// 卡片要先知道高度才能画底色：测量那一遍记下各组高度，正式绘制时取用
/// 装着的插件在商店里的情况，见 plug_tip
#[derive(Default)]
struct Tip { /** 作者 · 版本 */ meta: String, by: String, repo: String, /** 源代码的网页 */ page: String, /** 更新卡片专用目标版本（商店版本为空时留空，避免将本地版本误标在商店更新说明上方） */ up_ver: String, /** 等着确认时，要确认的事 */ ask: String, /** 更新按钮 */ up: Option<(&'static str, Act)>, /** 商店中存在此插件条目 */ in_store: bool, /** 有新版本时对应新版本的更新说明 */ up_news: Vec<String>, /** 与本地版本严格一致时来自商店的 (版本, 更新说明) */ same_news: Option<(String, Vec<String>)>, /** 来自商店的作者备注 */ notes: Vec<String> }

thread_local! {
    /// 单帧设置页两遍排版（dry 测量 + 正式绘制）共享的商店只读快照（Arc 浅拷贝，无 Entry 深拷贝）
    static FRAME_SHOP: std::cell::RefCell<Option<std::sync::Arc<crate::store::Shop>>> = const { std::cell::RefCell::new(None) };
}
fn with_frame_shop<T>(f: impl FnOnce(&crate::store::Shop) -> T) -> T {
    let snap = FRAME_SHOP.with_borrow(|s| s.clone())
        .unwrap_or_else(|| std::sync::Arc::new(crate::store::SHOP.lock().unwrap().clone()));
    f(&snap)
}
/// 严格版本匹配：双方版本均非空时必须相等（不因 Have::Same 绕过内存滞后）；仅双空且 Have::Same 时放行
fn versions_match_for_news(local_ver: &str, store_ver: &str, have: crate::store::Have) -> bool {
    if !local_ver.is_empty() && !store_ver.is_empty() {
        local_ver == store_ver
    } else if local_ver.is_empty() && store_ver.is_empty() {
        have == crate::store::Have::Same
    } else {
        false
    }
}
/// 更新卡片目标版本文案：商店版本号缺失时返回空串（回退通用提示，绝不将本地版本号误标在商店更新说明上方）
fn update_ver_label(up: bool, local_ver: &str, store_ver: &str) -> String {
    if !up || store_ver.is_empty() {
        String::new()
    } else if !local_ver.is_empty() && local_ver != store_ver {
        format!("{local_ver} → {store_ver}")
    } else {
        store_ver.to_string()
    }
}

fn news_heading(ver: &str) -> String {
    if ver.is_empty() { t!("update.news").into() } else { t!("set.store.news", ver) }
}
/// 单卡多段落正文排版（逐段 wrap_kept，避免 panel::fold 不按换行符切段）
fn draw_paragraphs(r: &mut Rows, paras: &[String]) {
    let g = r.g;
    r.row();
    let mw = r.e() - r.x();
    let mut ly = r.y + 11.0;
    for (pi, para) in paras.iter().enumerate() {
        if pi > 0 { ly += 8.0; }
        for line in crate::panel::wrap_kept(g, para, 12.5, mw, usize::MAX).iter() {
            g.text(line, R::new(r.x(), ly, mw, 20.0), 12.5, false, Al::L, g.fg());
            ly += 20.0;
        }
    }
    r.y = (ly + 11.0).max(r.y + 42.0);
    r.end();
}
/// 单卡内悬挂缩进圆点列表（可在独立小节卡片或更新卡片子行中复用）
fn draw_bullets(r: &mut Rows, items: &[String], accent_dot: bool, subheading: Option<&str>) {
    let g = r.g;
    r.row();
    let mw = r.e() - r.x();
    let tw = (mw - 14.0).max(60.0);
    let mut ly = r.y + 10.0;
    if let Some(sub) = subheading {
        g.text(sub, R::new(r.x(), ly, mw, 17.0), 11.5, true, Al::L, g.fg2());
        ly += 21.0;
    }
    let dot = if accent_dot { g.accent } else { g.fg2() };
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 { ly += 5.0; }
        let lines = crate::panel::wrap_kept(g, item, 12.0, tw, usize::MAX);
        if !g.dry.get() { g.circle(r.x() + 4.0, ly + 9.5, 2.2, dot); }
        for line in lines.iter() {
            g.text(line, R::new(r.x() + 14.0, ly, tw, 19.0), 12.0, false, Al::L, g.fg());
            ly += 19.0;
        }
    }
    r.y = (ly + 10.0).max(r.y + 40.0);
}
struct Rows<'a> { g: &'a Gfx, hits: &'a mut Vec<(R, Act)>, m: (f32, f32), y: f32, top: f32, bot: f32, o: Opts, tall: &'a std::cell::RefCell<Vec<f32>>, gi: usize, from: Option<f32>, last: f32, glide: &'a crate::glide::Glide,
    /** 这一栏的左边缘和宽度，内容最上端 */ cx: f32, w: f32, y0: f32, /** 第几页、第几小节 */ tab: usize, sec: usize, /** 当前小标题 */ hd: String, /** 搜索时不画，只记下有哪些条目 */ log: Option<&'a std::cell::RefCell<Vec<Found>>>, /** 设置列表里拿着的一行 */ carry: Option<&'a crate::glide::Carry>, /** 插件页选的分类 */ plug: &'a str, /** 上一条说明写到哪 */ noted: f32, /** 正在输入的框 */ focus: Option<&'a str>, cursor: &'a input::Cursor, /** 日历页正在编辑的来源和草稿 */ cal_src: &'a str, auth: bool, draft: Option<&'a str>, /** 光标的位置，给输入法候选窗定位用 */ caret: &'a std::cell::Cell<(f32, f32)>, /** 条件子项缩进态 */ sub: bool }
fn cal_key(id: &str, field: &str) -> String { format!("cal:{id}:{field}") }
pub(crate) fn cal_target(key: &str) -> Option<(&str, &str)> {
    let (id, field) = key.strip_prefix("cal:")?.rsplit_once(':')?;
    matches!(field, "name" | "url" | "account" | "pass").then_some((id, field))
}
/// 日历来源某个字段当前保存的值；密码取自加密的凭据文件
fn cal_value(id: &str, field: &str) -> String {
    if field == "pass" { return crate::caldav::secret(id); }
    crate::caldav::sources().into_iter().find(|s| s.id == id).map(|s| match field {
        "name" => s.name, "url" => s.url, "account" => s.account, _ => String::new(),
    }).unwrap_or_default()
}
impl Rows<'_> {
    fn x(&self) -> f32 { self.cx + if self.sub { 46.0 } else { 30.0 } }
    /// 控件的左、右边缘
    fn l(&self) -> f32 { self.cx + 30.0 + ((self.w - 60.0) * 0.31).clamp(142.0, 220.0) }
    fn e(&self) -> f32 { self.cx + self.w - 30.0 }
    /// 记下一个条目，或者给刚跳到的那个打底光。高度在下一行开始时才知道
    fn seen_in(&mut self, r: R, t: &str, more: &str) {
        let y = r.y - self.y0;
        if let Some(l) = self.log {
            let mut path = vec![tr(TABS[self.tab].0).to_string()];
            path.push(self.hd.clone());
            l.borrow_mut().push(Found { tab: self.tab, sec: self.sec, binding: None, name: t.trim().into(), more: more.into(), path, r: R { y, ..r } });
        } else if !self.g.dry.get() {
            if let Some((h, k)) = self.glide.glow(r.x, y) {
                let q = R { h, ..r };
                self.glide.mark(q.inset(-2.0));
                let a = self.g.accent;
                self.g.fill(q.inset(2.0), 10.0, C { a: 0.30 * k, ..a });
            }
        }
    }
    fn seen(&mut self, t: &str, more: &str) { self.seen_in(R::new(self.cx + 18.0, self.y, self.w - 36.0, 0.0), t, more) }
    fn bind(&self, key: &'static str) {
        if let Some(log) = self.log {
            if let Some(row) = log.borrow_mut().last_mut() { row.binding = Some(key); }
        }
    }
    /// 给刚记下的条目补上高度
    fn shut(&self) { if let Some(l) = self.log { if let Some(f) = l.borrow_mut().last_mut().filter(|f| f.r.h == 0.0 && (f.tab, f.sec) == (self.tab, self.sec)) { f.r.h = self.y - self.y0 - f.r.y; } } }
    /// 选项、说明里的字也能搜到
    fn more(&self, t: &str) { if let Some(l) = self.log { if let Some(f) = l.borrow_mut().last_mut().filter(|f| (f.tab, f.sec) == (self.tab, self.sec)) { f.more += " "; f.more += t; } } }
    fn over(&self, r: R) -> bool { r.has(self.m.0, self.m.1) && self.m.1 >= self.top && self.m.1 < self.bot }
    /// 鼠标指着卡片 q 的程度，0..1，移上去、移开都慢慢变。正在滚动时不算：卡片从鼠标下经过，不该一张张亮起来
    fn warm(&self, key: &str, q: R, calm: bool) -> f32 {
        if self.g.dry.get() { return 0.0; }
        let to = if self.over(q) && self.glide.wheel.get().is_none() && !self.glide.held.get() { 1.0 } else { 0.0 };
        if calm { to } else { self.glide.at_in(&format!("悬{key}"), to, q.inset(-14.0)) }
    }
    fn hit(&mut self, r: R, a: Act) {
        let (t, b) = (r.y.max(self.top), (r.y + r.h).min(self.bot));
        if b > t { self.hits.push((R::new(r.x, t, r.w, b - t), a)); }
    }
    /// 这一组里叫 t 的东西滑到 to；测量时直接就位
    fn go(&self, t: &str, part: &str, to: f32) -> f32 {
        if self.g.dry.get() { return to; }
        self.glide.at_in(&format!("{}{part}{t}", self.gi), to, R::new(self.cx, self.y - 1.0, self.w, 58.0))
    }
    /// 开始一行：需要时开新卡片，行间画细线
    fn row(&mut self) {
        if self.last == self.y { return; }
        self.shut();
        // 说明下面直接接着卡片时留出距离，看得出它说的是上面那一组
        if self.from.is_none() && self.noted == self.y { self.y += 6.0; }
        self.last = self.y;
        if self.from.is_some() { self.g.fill(R::new(self.x(), self.y - 0.5, self.e() - self.x(), 0.7), 0.0, self.g.line()); return; }
        self.from = Some(self.y);
        if !self.g.dry.get() { if let Some(h) = self.tall.borrow().get(self.gi) { plate(self.g, R::new(self.cx + 18.0, self.y, self.w - 36.0, *h), 10.0); } }
        self.gi += 1;
    }
    /// 结束当前卡片
    fn end(&mut self) {
        self.shut();
        let Some(f) = self.from.take() else { return };
        if self.g.dry.get() { self.tall.borrow_mut().push(self.y - f); }
        self.y += 8.0;
    }
    fn head(&mut self, t: &str) { self.head_badge(t, ""); }
    fn head_badge(&mut self, t: &str, tag: &str) {
        self.end();
        self.hd = t.into();
        self.y += 10.0;
        let x = self.cx + 20.0;
        self.g.text(t, R::new(x, self.y, 400.0, 20.0), GROUP_TITLE, true, Al::L, self.g.fg());
        if !self.g.dry.get() && !tag.is_empty() {
            badge(self.g, x + self.g.width(t, GROUP_TITLE, true) + 8.0, self.y + 10.0, tag);
        }
        self.y += 28.0;
    }
    fn note(&mut self, t: &str) {
        self.end();
        self.more(t);
        let width = self.w - 52.0;
        let draw = |line: &str, y| self.g.text(line, R::new(self.cx + 26.0, y - 3.0, width, 18.0), 11.0, false, Al::L, self.g.fg2());
        if self.g.width(t, 11.0, false) <= width {
            draw(t, self.y);
            self.y += 16.0;
        } else {
            for line in crate::panel::wrap_kept(self.g, t, 11.0, width, usize::MAX).iter() {
                draw(line, self.y);
                self.y += 16.0;
            }
        }
        self.y += 4.0;
        self.noted = self.y;
    }
    fn label(&mut self, t: &str) { self.seen(t, ""); self.g.text(t, R::new(self.x(), self.y, self.l() - self.x(), CONTROL_ROW), LABEL_SIZE, false, Al::L, self.g.fg()); }
    fn switch(&mut self, t: &str, sub: &str, v: bool, a: Act) {
        let key = if let Act::Toggle(k) = a { Some(k) } else { None };
        self.switch_in(t, sub, self.w - 150.0, v, a);
        if let Some(k) = key { self.bind(k); self.reset_button(k, self.e() - 70.0, (self.last + self.y) * 0.5); }
    }
    /// sw：说明文字的宽度，右边还有按钮时窄一些
    fn switch_in(&mut self, t: &str, sub: &str, sw: f32, v: bool, a: Act) {
        self.row();
        self.seen(t, sub);
        let g = self.g;
        let lines = (!sub.is_empty() && g.width(sub, 11.0, false) > sw).then(|| crate::panel::wrap_kept(g, sub, 11.0, sw, usize::MAX));
        let h = if sub.is_empty() { CONTROL_ROW } else { 48.0 + lines.as_ref().map_or(0, |v| v.len().saturating_sub(1)) as f32 * 16.0 };
        g.text(t, R::new(self.x(), self.y + if sub.is_empty() { 0.0 } else { 6.0 }, sw, if sub.is_empty() { h } else { 20.0 }), LABEL_SIZE, false, Al::L, g.fg());
        if let Some(lines) = lines {
            for (i, line) in lines.iter().enumerate() {
                g.text(line, R::new(self.x(), self.y + 25.0 + i as f32 * 16.0, sw, 16.0), 11.0, false, Al::L, g.fg2());
            }
        } else if !sub.is_empty() { g.text(sub, R::new(self.x(), self.y + 25.0, sw, 16.0), 11.0, false, Al::L, g.fg2()); }
        let b = R::new(self.e() - 34.0, self.y + h / 2.0 - 10.0, 34.0, 20.0);
        let k = self.go(t, "开关", v as u8 as f32);
        g.fill(b, b.h / 2.0, mix(g.track(), g.accent, k));
        g.knob(R::new(b.x + 2.0 + (b.w - b.h) * k, b.y + 2.0, b.h - 4.0, b.h - 4.0));
        // 插件启停会加载或卸载脚本，只允许点击开关本身。
        let hit = switch_target(&a, R::new(self.cx + 18.0, self.y, self.w - 36.0, h), b);
        self.hit(hit, a);
        self.y += h;
    }
    /// 单选的一行，选中的在右边打勾
    /// 一行只看的：左边名称，右边内容；a 有值时点了打开
    fn info(&mut self, t: &str, v: &str, a: Option<Act>) {
        self.row();
        self.seen(t, v);
        let g = self.g;
        let q = R::new(self.cx + 18.0, self.y, self.w - 36.0, 38.0);
        let link = a.is_some();
        if link && self.over(q) { g.fill(q.inset(3.0), 9.0, g.hover()); }
        let k = g.width(t, LABEL_SIZE, false) + 16.0;
        g.text(t, R::new(self.x(), q.y, k, q.h), LABEL_SIZE, false, Al::L, g.fg());
        g.text(v, R::new(self.x() + k, q.y, self.e() - self.x() - k - if link { 20.0 } else { 0.0 }, q.h), 12.5, false, Al::R, if link { g.accent } else { g.fg2() });
        if link { g.glyph(0xE8A7, R::new(self.e() - 14.0, q.y, 14.0, q.h), 11.0, g.accent); }
        if let Some(a) = a { self.hit(q, a); }
        self.y += q.h;
    }
    fn genie_admin(&mut self, prompt: crate::admin::Prompt) {
        use crate::admin::Prompt;
        let (tip, label, act) = match prompt {
            Prompt::Start => (t!("set.genie.admin"), t!("set.admin.start"), Act::StartAdmin),
            Prompt::Starting => (t!("set.genie.admin"), t!("set.admin.starting"), Act::None),
            Prompt::Update => {
                let me = std::env::current_exe().unwrap_or_default().to_string_lossy().to_string();
                (t!("set.admin.old"), t!("set.admin.update"), Act::Launch(me, "--admin-update".into()))
            }
        };
        self.row();
        self.seen(label, tip);
        let g = self.g;
        let button = g.width(label, 12.0, true) + 26.0;
        let width = self.e() - self.x() - button - 16.0;
        let lines = crate::panel::wrap_kept(g, tip, 11.5, width, usize::MAX);
        let height = (lines.len() as f32 * 17.0 + 16.0).max(46.0);
        let center = self.y + height / 2.0;
        let top = center - lines.len() as f32 * 8.5;
        for (i, line) in lines.iter().enumerate() {
            g.text(line, R::new(self.x(), top + i as f32 * 17.0, width, 17.0), 11.5, false, Al::L, g.fg2());
        }
        self.pill(R::new(self.e() - button, center - 14.0, button, 28.0), label, act);
        self.y += height;
    }
    /// 显眼的小按钮；动作是 None 时正忙，画得淡
    fn pill(&mut self, q: R, t: &str, a: Act) {
        let g = self.g;
        let busy = matches!(a, Act::None);
        g.fill(q, q.h / 2.0, if busy { g.track() } else { g.accent });
        if !busy && self.over(q) { g.fill(q, q.h / 2.0, rgba(0xFFFFFF, 0.14)); }
        g.text(t, q, 12.0, true, Al::C, if busy { g.fg2() } else { rgba(0xFFFFFF, 1.0) });
        self.hit(q, a);
    }
    /// 商店卡片上的作者和版本，点了打开源代码
    fn maker(&mut self, q: R, t: &str, page: String) {
        let g = self.g;
        let n = g.width(t, 11.0, false).min(q.w - 15.0) + 1.0;
        let b = R::new(q.x, q.y, n + 14.0, q.h);
        let c = if self.over(b) { g.accent } else { g.fg2() };
        g.text(t, R { w: n, ..q }, 11.0, false, Al::L, c);
        g.glyph(0xE8A7, R::new(q.x + n + 3.0, q.y, 11.0, q.h), 9.0, c);
        self.hit(b, Act::Launch(page, String::new()));
    }
    fn radio(&mut self, t: &str, sub: &str, on: bool, a: Act) {
        self.row();
        self.seen(t, sub);
        let g = self.g;
        g.text(t, R::new(self.x(), self.y + 7.0, self.w - 120.0, 20.0), LABEL_SIZE, false, Al::L, g.fg());
        g.text(sub, R::new(self.x(), self.y + 26.0, self.w - 120.0, 16.0), 11.0, false, Al::L, g.fg2());
        if on { g.glyph(0xE73E, R::new(self.e() - 28.0, self.y + 11.0, 28.0, 28.0), 14.0, g.accent); }
        self.hit(R::new(self.cx + 18.0, self.y, self.w - 36.0, 50.0), a);
        self.y += 50.0;
    }
    fn flip(&mut self, t: &str, k: &'static str) { let v = self.o.flag(k).is_some_and(|b| *b); self.switch(t, onboarding::help(k), v, Act::Toggle(k)); }
    fn control_label(&mut self, t: &str, end: f32) {
        self.seen(t, "");
        self.g.text(t, R::new(self.x(), self.y, end - self.x() - 8.0, CONTROL_ROW), LABEL_SIZE, false, Al::L, self.g.fg());
    }
    fn slide_at(&mut self, t: &str, v: f32, show: &str, a: Act) {
        self.row();
        let x = self.l().max(self.e() - 330.0);
        self.control_label(t, x);
        let g = self.g;
        g.text(show, R::new(self.e() - 64.0, self.y, 64.0, CONTROL_ROW), CONTROL_SIZE, false, Al::R, g.fg2());
        let mut h = vec![];
        slider(g, &mut h, x, self.y + (CONTROL_ROW - 26.0) / 2.0, self.e() - x - 74.0, v, 0, a);
        for (r, a) in h { self.hit(r, a); }
        self.y += CONTROL_ROW;
    }
    fn slide(&mut self, t: &str, k: &'static str, show: impl Fn(f32) -> String) {
        let Some((v, lo, hi)) = self.o.num(k) else { return };
        let v = *v;
        let value = show(v);
        self.slide_at(t, (v - lo) / (hi - lo), &value, Act::Slide(k));
        self.bind(k);
        if self.g.width(&value, CONTROL_SIZE, false) < 40.0 { self.reset_button(k, self.e() - 66.0, self.y - CONTROL_ROW / 2.0); }
    }
    /// 右侧分段选择
    fn seg(&mut self, t: &str, left: f32, opts: &[&str], cur: Option<usize>, a: impl Fn(usize) -> Act) -> f32 {
        self.row();
        let g = self.g;
        // 短选项靠右收紧，较长的译文仍可用满控件区。
        let tw: Vec<f32> = opts.iter().map(|s| g.width(s, CONTROL_SIZE, true) + 12.0).collect();
        let sum = tw.iter().sum::<f32>();
        let label_end = self.x() + g.width(t, LABEL_SIZE, false) + 12.0;
        let preferred = (sum + 26.0 * opts.len() as f32).max(228.0);
        let width = preferred.min((self.e() - label_end).max(sum)).min(self.e() - left);
        let bg = R::new(self.e() - width, self.y + (CONTROL_ROW - 26.0) / 2.0, width, 26.0);
        self.control_label(t, bg.x);
        self.more(&opts.join(" "));
        g.fill(bg, bg.h / 2.0, g.track());
        let extra = (bg.w - sum) / opts.len() as f32;
        let mut x = bg.x;
        if let Some(c) = cur.filter(|c| *c < opts.len()) {
            let (px, pw) = (tw[..c].iter().sum::<f32>() + extra * c as f32, tw[c] + extra);
            g.knob(R::new(bg.x + self.go(t, "左", px), bg.y, self.go(t, "宽", pw), bg.h).inset(2.0));
        }
        for (i, s) in opts.iter().enumerate() {
            let r = R::new(x, bg.y, tw[i] + extra, bg.h);
            x += r.w;
            let on = cur == Some(i);
            if !on && self.over(r) { g.fill(r.inset(2.0), 11.0, g.hover()); }
            g.text(s, r, CONTROL_SIZE, on, Al::C, if on { g.on_knob() } else { g.fg() });
            self.hit(r, a(i));
        }
        self.y += CONTROL_ROW;
        bg.x
    }
    fn pick(&mut self, t: &str, k: &'static str, opts: &[&str]) {
        let c = self.o.pick(k).map(|p| *p.0 as usize);
        let x = self.seg(t, self.l(), opts, c, |i| Act::Pick(k, i as u8));
        self.bind(k);
        if self.g.width(t, LABEL_SIZE, false) < x - self.x() - 28.0 { self.reset_button(k, x - 26.0, self.y - CONTROL_ROW / 2.0); }
    }
    /// 选项很多时用下拉菜单选择
    fn dropdown(&mut self, t: &str, k: &'static str, opts: &'static [&'static str]) {
        let Some(v) = self.o.pick(k).map(|p| *p.0 as usize) else { return };
        self.choice_row(t, tr(opts[v.min(opts.len() - 1)]), v != 0, Act::Drop(k, opts));
        self.more(&opts.iter().map(|s| tr(s)).collect::<Vec<_>>().join(" "));
    }
    fn choice_row(&mut self, t: &str, value: &str, active: bool, action: Act) {
        self.row();
        let g = self.g;
        self.label(t);
        let b = R::new(self.e() - 170.0, self.y + 6.0, 170.0, 26.0);
        g.fill(b, 13.0, g.track());
        if self.over(b) { g.fill(b, 13.0, g.hover()); }
        g.text(value, R::new(b.x + 14.0, b.y, b.w - 38.0, b.h), 12.0, active, Al::L, g.fg());
        g.glyph(0xE70D, R::new(b.x + b.w - 26.0, b.y, 20.0, b.h), 9.0, g.fg2());
        self.hit(b, action);
        self.y += 38.0;
    }
    /// 颜色圆点；None 是「自动」
    fn dots(&mut self, t: &str, cs: &[Option<u32>], cur: Option<u32>, a: impl Fn(Option<u32>) -> Act) {
        self.row();
        let g = self.g;
        self.label(t);
        let mut x = self.e() - cs.len() as f32 * 30.0;
        for c in cs {
            let q = R::new(x + 4.0, self.y + 6.0, 26.0, 26.0);
            g.circle(q.x + 13.0, q.y + 13.0, 9.0, c.map(|c| rgba(c, 1.0)).unwrap_or(g.track()));
            if c.is_none() { g.text("A", q, 11.0, true, Al::C, g.fg()); }
            if *c == cur { g.stroke(q.inset(1.0), 12.0, if let Some(c) = c { rgba(*c, 1.0) } else { g.fg2() }, 1.8); }
            self.hit(q, a(*c));
            x += 30.0;
        }
        self.y += 38.0;
    }
    fn dot_picker(&mut self, color: Option<u32>) {
        self.row();
        self.label(t!("set.dot.custom"));
        let q = R::new(self.e() - 116.0, self.y + 6.0, 116.0, 26.0);
        let text = color.map_or_else(|| t!("set.auto").to_owned(), |c| format!("#{c:06X}"));
        self.g.text(&text, R::new(q.x - 108.0, q.y, 76.0, q.h), 12.5, false, Al::R, self.g.fg2());
        let swatch = R::new(q.x - 25.0, q.y + 5.0, 16.0, 16.0);
        self.g.fill(swatch, 8.0, crate::bar::indicator_color(self.g, &self.o, true, false));
        self.g.stroke(swatch, 8.0, self.g.line(), 1.0);
        self.btn(q, t!("set.dot.choose"), self.g.fg(), Act::PickDotColor);
        self.more(t!("set.dot.choose"));
        self.y += 38.0;
    }
    /// 图标预览 + 更换 / 恢复
    fn icon(&mut self, name: &str, key: &str, set: bool, draw: impl Fn(&Gfx, R)) {
        self.row();
        self.seen(name, "");
        let g = self.g;
        if self.y < self.bot && self.y + 44.0 > self.top && !g.dry.get() { draw(g, R::new(self.x(), self.y + 6.0, 32.0, 32.0)); }
        g.text(name, R::new(self.x() + 44.0, self.y, self.w - 290.0, 44.0), LABEL_SIZE, false, Al::L, g.fg());
        let fg = g.fg();
        self.btn(R::new(self.e() - 58.0, self.y + 9.0, 58.0, 26.0), t!("set.icon.change"), fg, Act::PickIcon(key.into()));
        if set { self.btn(R::new(self.e() - 122.0, self.y + 9.0, 58.0, 26.0), t!("set.icon.reset"), fg, Act::ClearIcon(key.into())); }
        self.y += 44.0;
    }
    fn btn(&mut self, r: R, t: &str, c: C, a: Act) {
        let g = self.g;
        let rad = (r.h * 0.3).min(9.0);
        plate(g, r, rad);
        if self.over(r) { g.fill(r, rad, g.hover()); }
        g.text(t, r, CONTROL_SIZE, false, Al::C, c);
        self.hit(r, a);
    }
    /// 一行等宽按钮
    fn btns(&mut self, v: Vec<(&str, C, Act)>) {
        self.end();
        if self.log.is_some() { for (t, ..) in &v { self.seen(t, ""); } } else { self.seen("", ""); }
        let n = v.len() as f32;
        let w = (self.w - 36.0 - (n - 1.0) * 8.0) / n;
        for (i, (t, c, a)) in v.into_iter().enumerate() { self.btn(R::new(self.cx + 18.0 + i as f32 * (w + 8.0), self.y, w, 30.0), t, c, a); }
        self.y += 40.0;
        if let Some(l) = self.log { for f in l.borrow_mut().iter_mut().rev().take(n as usize) { f.r.h = 30.0; } }
    }
    /// 几排格子里选一个：选项多、一条分段放不下时用。选中的用强调色填满，和鼠标指着的分得清
    fn tiles(&mut self, cols: usize, opts: &[String], cur: Option<usize>, a: impl Fn(usize) -> Act) {
        let g = self.g;
        let w = (self.w - 36.0 - 8.0 * (cols - 1) as f32) / cols as f32;
        for (i, t) in opts.iter().enumerate() {
            let q = R::new(self.cx + 18.0 + (i % cols) as f32 * (w + 8.0), self.y + (i / cols) as f32 * 38.0, w, 30.0);
            if cur == Some(i) {
                g.fill(q, 9.0, g.accent);
                g.text(t, q, CONTROL_SIZE, true, Al::C, rgba(0xFFFFFF, 1.0));
                self.hit(q, a(i));
            } else { self.btn(q, t, g.fg(), a(i)); }
        }
        self.y += opts.len().div_ceil(cols) as f32 * 38.0 + 6.0;
    }
    /// 筛选条：(标识, 名称, 几个)，放不下就换行。没有东西的分类不列出来
    fn chips(&mut self, v: &[(String, String, usize)], cur: &str, a: impl Fn(String) -> Act) {
        let g = self.g;
        let left = self.cx + 18.0;
        // 市场的分类较多，收紧横向留白，仍按实际文字宽度换行。
        let (padding, gap) = if v.len() > 8 { (14.0, 5.0) } else { (20.0, 6.0) };
        let mut x = left;
        for (k, t, n) in v {
            let on = k == cur;
            if *n == 0 && !on && !k.is_empty() && k != crate::store::HAVE { continue; }
            let t = format!("{t} {n}");
            let w = g.width(&t, 12.0, false) + padding;
            if x > left && x + w > self.cx + self.w - 18.0 { self.y += 32.0; x = left; }
            let q = R::new(x, self.y, w, 26.0);
            x += w + gap;
            g.fill(q, 13.0, if on { g.accent } else { g.track() });
            if !on && self.over(q) { g.fill(q, 13.0, g.hover()); }
            g.text(&t, q, 12.0, false, Al::C, if on { rgba(0xFFFFFF, 1.0) } else { g.fg() });
            self.hit(q, a(k.clone()));
        }
        self.y += 38.0;
    }
    /// 小样、色块外面的一圈：选中是强调色，指着是灰的。rad 是里面那块的圆角
    fn ring(&self, b: R, rad: f32, on: bool, q: R) {
        if on || self.over(q) { self.g.stroke(b.inset(-2.5), rad + 2.5, if on { self.g.accent } else { self.g.track() }, 2.4); }
    }
    /// 一行放几张卡片、每张多宽
    fn cells(&self, w: f32, lo: usize, hi: usize) -> (usize, f32) {
        let n = (((self.w - 24.0) / (w + 12.0)) as usize).clamp(lo, hi);
        (n, (self.w - 36.0 - 12.0 * (n - 1) as f32) / n as f32)
    }
    fn field(&mut self, t: &str, v: &str, on: bool, a: Act) {
        self.text_field(t, v, on, a, false);
    }
    fn text_field(&mut self, t: &str, v: &str, on: bool, a: Act, compact: bool) {
        self.row();
        let g = self.g;
        self.seen(t, "");
        let x = self.x();
        let available = self.e() - x;
        let label = g.width(t, LABEL_SIZE, false).ceil() + 12.;
        let left = field_start(available, self.l() - x, label, compact);
        if let Some(w) = left {
            g.text(t, R::new(x, self.y, w, CONTROL_ROW), LABEL_SIZE, false, Al::L, g.fg());
        } else {
            // 窄窗口保留完整说明，输入框换到下一行。
            self.y += 6.;
            for line in crate::panel::wrap_kept(g, t, LABEL_SIZE, available, usize::MAX).iter() {
                g.text(line, R::new(x, self.y, available, 18.), LABEL_SIZE, false, Al::L, g.fg());
                self.y += 18.;
            }
        }
        let start = x + left.unwrap_or(0.);
        let r = R::new(start, self.y + 6.0, self.e() - start, 26.0);
        g.fill(r, 7.0, g.track());
        if on { g.stroke(r.inset(0.5), 6.5, g.accent, 1.6); }
        let cx = self.cursor.draw(g, v, R::new(r.x + 9.0, r.y, r.w - 18.0, r.h), 12.5, false, on);
        if on && !g.dry.get() { self.caret.set((cx, r.y + 4.0)); }
        self.hit(r, a);
        self.y += 38.0;
    }
    fn field_combo(&mut self, t: &str, v: &str, placeholder: Option<&str>, on: bool, a: Act, drop_a: Act) {
        self.row();
        let g = self.g;
        self.label(t);
        let full = R::new(self.l(), self.y + 6.0, self.e() - self.l(), 26.0);
        let r = R::new(full.x, full.y, (full.w - 30.0).max(60.0), 26.0);
        let b = R::new(full.x + full.w - 26.0, full.y, 26.0, 26.0);
        g.fill(r, 7.0, g.track());
        if on { g.stroke(r.inset(0.5), 6.5, g.accent, 1.6); }
        let area = R::new(r.x + 9.0, r.y, r.w - 18.0, r.h);
        let cx = if !on && v.is_empty() { g.text(placeholder.unwrap_or(""), area, 12.5, false, Al::L, g.fg2()); area.x } else { self.cursor.draw(g, v, area, 12.5, false, on) };
        if on && !g.dry.get() { self.caret.set((cx, r.y + 4.0)); }
        g.fill(b, 7.0, g.track());
        if self.over(b) { g.fill(b, 7.0, g.hover()); }
        g.glyph(0xE70D, b, 9.5, g.fg2());
        self.hit(r, a);
        self.hit(b, drop_a);
        self.y += 38.0;
    }
}

fn field_start(width: f32, default: f32, label: f32, compact: bool) -> Option<f32> {
    let left = if compact { (width - 196.).max(label) } else { default.max(label) };
    (left + 100. <= width).then_some(left)
}

/// 方案文件，就是一份完整的配置
fn slot(i: u8) -> std::path::PathBuf { dir().join(format!("slot{i}.ini")) }
thread_local! { static SLOT_AT: std::cell::Cell<[Option<(std::time::Instant, Option<std::time::SystemTime>)>; 4]> = const { std::cell::Cell::new([None; 4]) }; }
/// 方案文件的保存时间。设置页每次重画（鼠标划过、滚动的每一帧）都要显示它，一秒内不重复询问磁盘；保存后用 slot_touch 立刻作废
fn slot_time(i: u8) -> Option<std::time::SystemTime> {
    let mut v = SLOT_AT.get();
    if let Some((at, t)) = v[i as usize & 3] { if at.elapsed().as_millis() < 1000 { return t; } }
    let t = slot(i).metadata().and_then(|m| m.modified()).ok();
    v[i as usize & 3] = Some((std::time::Instant::now(), t));
    SLOT_AT.set(v);
    t
}
fn slot_touch() { SLOT_AT.set([None; 4]); }
fn px(v: f32) -> String { format!("{v:.0}") }
fn switch_target(action: &Act, row: R, knob: R) -> R {
    if matches!(action, Act::Plug(_)) { knob } else { row }
}

fn pc(v: f32) -> String { format!("{:.0}%", v * 100.0) }
fn auto_px(v: f32) -> String { if v == 0.0 { t!("set.auto").into() } else { px(v) } }

/// 鼠标在哪个窗口的什么地方：设置窗口的哪条边，或者能点的东西（HAND），决定光标形状
const HAND: u8 = 16;
static EDGE: std::sync::Mutex<(isize, u8)> = std::sync::Mutex::new((0, 0));
pub fn apply_cursor(h: isize) {
    // 远程端可能只在查看器内绘制指针，鼠标经过面板时不能重新显示它隐藏的系统指针。
    if crate::compat::preserve_hidden_cursor() { return; }
    unsafe { SetCursor(LoadCursorW(None, cursor(h)).ok()); }
}

pub fn cursor(h: isize) -> PCWSTR {
    let (w, e) = *EDGE.lock().unwrap();
    match if w == h { e } else { 0 } { 1 | 2 => IDC_SIZEWE, 4 | 8 => IDC_SIZENS, 5 | 10 => IDC_SIZENWSE, 6 | 9 => IDC_SIZENESW, HAND => IDC_HAND, _ => IDC_ARROW }
}
/// 鼠标移到了设置窗口的 a 上，或者别的面板里能点的东西上。WM_SETCURSOR 比鼠标移动先到，所以变了就当场换
pub fn edge(h: isize, a: Option<Act>, hand: bool) {
    let e = if let Some(Act::WinSize(e)) = a { e } else if hand { HAND } else { 0 };
    let old = std::mem::replace(&mut *EDGE.lock().unwrap(), (h, e));
    if old != (h, e) { apply_cursor(h); }
}

impl App {
    /// 最大化时左上角的位置，以及最多能有多大：让开顶栏和一直显示的 Dock
    fn prefs_room(&self) -> ((f32, f32), (f32, f32)) {
        let (c, s) = (&self.cfg, self.scale);
        if let Some((_, w)) = self.other(self.prefs_on) { return ((w.x + 8.0, w.y + 6.0), (w.w - 16.0, w.h - 12.0)); }
        let (sw, sh) = ((self.screen.right - self.screen.left) as f32 / s, (self.screen.bottom - self.screen.top) as f32 / s);
        let side = |p: u8| if c.dock_on() && c.dock_pos == p && !c.autohide { self.dock.reserve(c) } else { 0.0 };
        let (l, r) = (side(1), side(2));
        let top = c.bar_top() + side(3);
        ((l + 8.0, top + 6.0), (sw - l - r - 16.0, sh - top - self.floor(true) - 12.0))
    }
    /// 设置窗口的大小：屏幕放不下就缩小
    fn prefs_size(&self, zoom: bool) -> (f32, f32) {
        let full = self.prefs_room().1;
        let full = (full.0.max(LEAST.0), full.1.max(320.0));
        if zoom { return full; }
        let (w, h) = if self.cfg.win.0 > 0.0 { self.cfg.win } else { SIZE };
        (w.clamp(LEAST.0, full.0), h.clamp(LEAST.1.min(full.1), full.1))
    }
    /// 内容那一栏的左边缘和宽度
    fn column(w: f32) -> (f32, f32) { let (all, w) = (w - SIDE, (w - SIDE).min(WIDE)); (CX + ((all - w) / 2.0).round(), w) }

    /// 一页分成哪几小节，没有就是不分
    fn secs(&self, tab: usize) -> Vec<&'static str> {
        match tab {
            0 => vec![t!("set.sec.styles"), t!("tab.layout"), t!("set.sec.colors"), t!("set.sec.edge"), t!("nav.icons")],
            1 => vec![t!("set.dock.size"), t!("set.show"), t!("set.behavior")],
            2 => vec![t!("set.sec.main"), t!("set.look"), t!("set.sec.items"), t!("set.time"), t!("set.sec.tray")],
            APPS => vec![t!("set.sec.main"), t!("set.sec.content")],
            SWITCHER => vec![t!("tab.switcher"), t!("set.switcher.layout"), t!("nav.keys"), t!("set.hot")],
            NOTES => vec![t!("tab.notes"), t!("set.calendar")],
            ABOUT => vec![t!("tab.about"), t!("bug.title")],
            SYS => {
                let mut v = vec![t!("set.sec.main"), t!("set.update"), t!("set.anim"), t!("set.backup")];
                if crate::view::displays().len() > 1 { v.push(t!("set.screens")); }
                v
            }
            _ => vec![],
        }
    }
    fn page(&self, r: &mut Rows, donors: DonorView) {
        let intro = match (r.tab, r.sec) {
            (0, 4) => tr(onboarding::INTRO[ICONS]),
            (SWITCHER, 2 | 3) => tr(onboarding::INTRO[KEYS]),
            (NOTES, 1) => t!("intro.calendar"),
            (ABOUT, 1) => return self.sec_bug(r),
            _ => tr(onboarding::INTRO[r.tab]),
        };
        if r.tab == SUPPORT { return self.tab_support(r, intro, donors); }
        // Dock 第一节直接从总开关开始，说明文字仍参与搜索。
        if r.tab == 1 { return self.tab_dock(r, intro); }
        r.note(intro);
        match r.tab {
            0 => self.tab_style(r),
            2 => self.tab_bar(r),
            APPS => self.tab_apps(r),
            SWITCHER if r.sec >= 2 => self.tab_keys(r),
            SWITCHER => self.tab_switcher(r),
            CONTROL => self.tab_control(r),
            NOTES => self.tab_note(r),
            SYS => self.tab_sys(r),
            ABOUT => self.tab_about(r),
            PLUG => self.tab_plug(r),
            _ => unreachable!(),
        }
    }
    /// 所有设置项：把每一页不画地走一遍记下来，不用另外维护一份清单
    fn index(&self, zoom: bool) -> Vec<Found> {
        let (g, (cx, w)) = (&self.g, Self::column(self.prefs_size(zoom).0));
        let (log, tall, mut hits) = (std::cell::RefCell::new(Vec::<Found>::new()), Default::default(), vec![]);
        g.dry.set(true);
        for tab in SIDEBAR {
            let secs = self.secs(tab);
            for sec in 0..secs.len().max(1) {
                let n = log.borrow().len();
                let mut r = Rows { g, hits: &mut hits, m: (-1.0, -1.0), y: 0.0, top: 0.0, bot: 0.0, o: self.cfg.o, tall: &tall, gi: 0, from: None, last: f32::MIN, glide: &self.glide, cx, w, y0: 0.0, tab, sec, hd: String::new(), log: Some(&log), carry: None, plug: "", noted: f32::MIN, focus: None, cursor: &input::Cursor::default(), cal_src: "", auth: false, draft: None, caret: &self.caret, sub: false };
                self.page(&mut r, DonorView::default());
                r.end();
                if let Some(t) = secs.get(sec) { for f in log.borrow_mut()[n..].iter_mut() { f.path.insert(1, t.to_string()); } }
            }
        }
        g.dry.set(false);
        log.into_inner()
    }
    /// 用真实的设置搜索索引检查每种布局。只在内存中切换，不写用户配置。
    #[cfg(feature = "shot")]
    pub(crate) fn check_settings_layouts(&mut self) {
        let old = self.cfg.clone();
        for layout in &crate::layout::LAYOUTS {
            self.cfg = Config::default();
            layout.put(&mut self.cfg);
            let index = self.index(false);
            let has = |tab, sec, name: &str| {
                assert!(index.iter().any(|f| (f.tab, f.sec, f.name.as_str()) == (tab, sec, name)),
                    "{} missing {name} at {tab}/{sec}", layout.name);
            };
            for name in [t!("set.previews"), t!("set.glance"), t!("set.click_min"), t!("set.click_gap"), t!("set.middle")] {
                has(1, 2, name);
                if self.cfg.in_zones("tasks") { has(2, 0, name); }
            }
            for name in [t!("set.dot"), t!("set.dot.accent"), t!("set.dot.many")] {
                has(1, 0, name);
                if self.cfg.in_zones("tasks") { has(2, 0, name); }
            }
            for name in [t!("set.dot.custom"), t!("set.dot.opacity")] {
                has(1, 0, name);
                assert!(!index.iter().any(|f| f.tab != 1 && f.name == name));
            }
            has(0, 3, t!("set.radius"));
            has(0, 4, t!("set.tile"));
            has(1, 1, t!("set.running"));
            has(2, 1, t!("set.islands"));
            has(2, 4, t!("set.pinyin.icon"));
            has(NOTES, 1, t!("cal.add.caldav"));
            has(SWITCHER, 0, t!("set.hotkey.switcher"));
            has(SWITCHER, 2, t!("set.hotkey.dock"));
            has(SWITCHER, 3, t!("set.hot.lt"));
            has(SYS, 0, t!("set.mac.names"));
            has(SYS, 3, t!("set.backup.save"));
            has(ABOUT, 1, t!("bug.with_log"));
            let matches = self.matches(index, &[t!("set.previews").to_lowercase()]);
            let tabs: Vec<_> = matches.iter().filter(|f| f.binding == Some("previews")).map(|f| f.tab).collect();
            assert_eq!(tabs, vec![if self.cfg.dock { 1 } else { 2 }], "{}", layout.name);
        }
        self.cfg.dot_style = 5;
        let index = self.index(false);
        assert!(!index.iter().any(|f| [t!("set.dot.accent"), t!("set.dot.many"), t!("set.dot.opacity")].contains(&f.name.as_str())));
        self.cfg = old;
    }

    // 先按关键词匹配页面，再对共享配置去重。指定“顶栏”仍能直达顶栏，
    // 不指定时优先选择已启用的页面。同名不同配置（如多处的圆角）不能合并。
    fn matches(&self, index: Vec<Found>, words: &[String]) -> Vec<Found> {
        let mut rows: Vec<_> = index.into_iter().filter_map(|f| Some((f.score(words)?, f))).collect();
        rows.sort_by_key(|(score, f)| (*score, (f.tab == 1 && !self.cfg.dock) || (f.tab == 2 && !self.cfg.bar)));
        let mut seen = std::collections::HashSet::new();
        rows.into_iter().map(|(_, f)| f).filter(|f| f.binding.is_none_or(|key| seen.insert(key))).collect()
    }

    /// 按搜索框里的字重新找一遍
    fn look(&mut self) {
        let Some((q, zoom)) = self.prefs_mut().map(|p| (p.find.to_lowercase(), p.zoom)) else { return };
        let words: Vec<String> = q.split_whitespace().map(String::from).collect();
        let found = if words.is_empty() { vec![] } else { self.matches(self.index(zoom), &words) };
        if let Some(p) = self.prefs_mut() { p.found = found; }
    }
    /// 打开第 i 个搜索结果：翻到那一页，滚到它那里，亮一下
    fn jump(&mut self, i: usize) {
        let Some((f, zoom)) = self.prefs_mut().and_then(|p| Some((p.found.get(i)?.clone(), p.zoom))) else { return };
        if f.tab == PLUG && f.name == t!("set.store") {
            return self.setting(Act::PlugPage(crate::store::PAGE.into()));
        }
        // 搜完以后窗口可能变过大小、设置可能改过，位置按现在的算
        let r = self.index(zoom).into_iter().find(|x| (x.tab, x.sec, &x.name, &x.path) == (f.tab, f.sec, &f.name, &f.path)).map_or(f.r, |x| x.r);
        if let Some(p) = self.prefs_mut() { (p.tab, p.sec, p.page, p.scroll, p.finding, p.sel) = (f.tab, f.sec, None, (r.y - 90.0).max(0.0), false, 0); p.plug.clear(); }
        crate::store::clear_ask(None);
        self.cancel_menu_sub();
        self.sub = None;
        self.glide.light(r);
        self.refresh_lists();
        self.draw_pop();
    }
    /// 方向键选中的结果滚进视野
    pub fn find_show(&mut self) {
        let Some(zoom) = self.prefs_mut().map(|p| p.zoom) else { return };
        let vh = self.prefs_size(zoom).1 - TOP - 20.0;
        self.glide.cancel_wheel();
        if let Some(p) = self.prefs_mut() { let y = p.sel as f32 * 50.0; p.scroll = p.scroll.clamp((y + 50.0 - vh).max(0.0), y); }
        self.draw_pop();
    }
    /// 提交输入时窗口可能正换在 pop 里，也可能不在
    fn draw_prefs_now(&mut self) { if matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) { self.draw_pop() } else { self.draw_prefs() } }

    /// 设置页输入框的光标位置交给输入法：拼写串和候选窗跟着光标，不再跑到窗口左上角
    pub fn ime_follow(&self, p: &Popup) {
        if !matches!(p.kind, Kind::Settings) || p.focus.is_none() { return; }
        let (x, y) = self.caret.get();
        use windows::Win32::UI::Input::Ime::*;
        let pt = POINT { x: (x * self.scale) as i32, y: (y * self.scale) as i32 };
        unsafe {
            let c = ImmGetContext(p.surf.hwnd);
            if c.0.is_null() { return; }
            let _ = ImmSetCompositionWindow(c, &COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: pt, ..Default::default() });
            let _ = ImmSetCandidateWindow(c, &CANDIDATEFORM { dwStyle: CFS_CANDIDATEPOS, ptCurrentPos: POINT { y: pt.y + (24.0 * self.scale) as i32, ..pt }, ..Default::default() });
            let _ = ImmReleaseContext(p.surf.hwnd, c);
        }
    }

    /// 鼠标一秒能报上千次，每次都挪窗口只会让系统忙不过来：Windows 10 上每帧最多一次，漏掉的由定时器补上
    pub fn win_drag_paced(&mut self, a: &Act) {
        let pace = (1000 / self.hz.max(60)).saturating_sub(1).clamp(3, 15) as u128;
        if let Some(p) = self.pop.as_mut().filter(|_| sys::win10()) {
            if p.moved.is_some_and(|t| t.elapsed().as_millis() < pace) { return self.timer(crate::app::T_DRAG, 10); }
            p.moved = Some(std::time::Instant::now());
        }
        self.win_drag(a);
    }
    /// 补上最后一次被略过的移动
    pub fn win_drag_late(&mut self) {
        self.untimer(crate::app::T_DRAG);
        self.in_prefs(|a| if let Some((_, k)) = a.pop.as_ref().filter(|p| matches!(p.kind, Kind::Settings)).and_then(|p| p.drag.clone()) {
            if matches!(k, Act::WinMove | Act::WinSize(_)) { a.win_drag(&k); }
        });
    }
    /// 松手：停到鼠标最后的位置，恢复玻璃（随后由调用方重画）
    pub fn win_drop(&mut self, a: &Act) {
        self.untimer(crate::app::T_DRAG);
        if self.pop.as_ref().is_some_and(|p| p.moved.is_some()) { self.win_drag(a); }
        if let Some(p) = &mut self.pop { p.moved = None; p.surf.lift(false); }
    }
    /// 拖标题栏移动，拖边和角调大小
    pub fn win_drag(&mut self, a: &Act) {
        let mut c = POINT::default();
        unsafe { let _ = GetCursorPos(&mut c); }
        let (s, o) = (self.scale, (self.screen.left, self.screen.top));
        let (small, ((_, top), most)) = (self.prefs_size(false), self.prefs_room());
        let Some(p) = &mut self.pop else { return };
        if let Act::WinSize(e) = a {
            let (b, dx, dy) = (p.base, (c.x - p.grab.0) as f32 / s, (c.y - p.grab.1) as f32 / s);
            let (w, h) = (b.w + if e & 1 != 0 { -dx } else if e & 2 != 0 { dx } else { 0.0 }, b.h + if e & 4 != 0 { -dy } else if e & 8 != 0 { dy } else { 0.0 });
            // 往上拉到顶栏为止，否则下边会跟着跑
            let high = if e & 4 != 0 { most.1.min(b.y + b.h - top + 6.0) } else { most.1 };
            let (w, h) = (w.min(most.0).max(LEAST.0).round(), h.min(high).max(LEAST.1.min(most.1)).round());
            let at = (if e & 1 != 0 { b.x + b.w - w } else { b.x }, if e & 4 != 0 { b.y + b.h - h } else { b.y });
            if self.cfg.win == (w, h) { return; }
            self.cfg.win = (w, h);
            p.at = At::Free(at.0, at.1);
            p.surf.lift(true);
            return self.draw_pop();
        }
        let (mut nx, mut ny) = (c.x - p.grab.0, c.y - p.grab.1);
        if (nx, ny) == (p.surf.x, p.surf.y) { return; }
        // 最大化时拖标题栏：先变回原来的大小，鼠标仍在标题栏上同样的比例处
        let back = p.zoom;
        if back {
            if (nx - p.surf.x).abs().max((ny - p.surf.y).abs()) < 5 { return; }
            p.zoom = false;
            p.grab.0 = ((p.grab.0 as f32 / p.surf.w as f32) * (small.0 + 2.0 * M) * s) as i32;
            (nx, ny) = (c.x - p.grab.0, c.y - p.grab.1);
        }
        // 标题栏的中点到了哪块屏，窗口就归哪块屏
        self.prefs_on = crate::view::mon_at(nx + (if back { small.0 / 2.0 + M } else { p.surf.w as f32 / s / 2.0 } * s) as i32, ny + ((M + 20.0) * s) as i32);
        p.at = At::Free((nx - o.0) as f32 / s + M, (ny - o.1) as f32 / s + M);
        // 刚开始拖：先换成不带玻璃的样子
        if p.surf.lift(true) || back { self.draw_pop(); }
        if let Some(p) = self.pop.as_mut().filter(|_| !back) { p.surf.shift(nx, ny); }
    }

    /// Windows 样式的窗口按钮，在右上角，从左到右是最小化、最大化或还原、关闭；左上角空出来写窗口名字。返回最左边在哪
    fn win_btns(&self, g: &Gfx, p: &Popup, ww: f32, rad: f32, hits: &mut Vec<(R, Act)>) -> f32 {
        let title = if p.guide.as_ref().is_some_and(|d| !d.paused) { t!("set.win.title") } else { "DeskGlaze" };
        g.text(title, R::new(M + 12.0, M + 11.0, SIDE - 24.0, 28.0), LABEL_SIZE, true, Al::L, g.fg());
        let left = M + ww - 3.0 * BTN.0;
        for (i, (act, k)) in [(1, 0xE921), (2, if p.zoom { 0xE923 } else { 0xE922 }), (0, 0xE8BB)].into_iter().enumerate() {
            let b = R::new(left + i as f32 * BTN.0, M, BTN.0, BTN.1);
            let (on, shut) = (b.has(p.mouse.0, p.mouse.1), act == 0);
            if on {
                // 关闭在窗口的角上，底色跟着窗口的圆角走
                g.clip(Some(b));
                if shut { g.fill(R::new(b.x - 40.0, b.y, b.w + 40.0, b.h + 40.0), rad, rgba(0xE81123, 1.0)); } else { g.fill(b, 0.0, g.hover()); }
                g.clip(None);
            }
            g.glyph(k, b, 10.0, if on && shut { rgba(0xFFFFFF, 1.0) } else { g.fg() });
            hits.push((b, Act::Win(act)));
        }
        left
    }


    /// 市场搜索独立于左侧的设置搜索，保持在标题栏内，给 Windows 窗口按钮留出位置。
    fn store_search(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, cx: f32, right: f32) {
        let w = (right - cx - g.width(tr(TABS[PLUG].0), PAGE_TITLE, true) - 44.0).min(230.0);
        let q = R::new(right - w, M + 11.0, w, 30.0);
        let on = p.focus.as_deref() == Some("find");
        plate(g, q, 8.0);
        if on { g.stroke(q.inset(0.5), 7.5, g.accent, 1.5); }
        else if q.has(p.mouse.0, p.mouse.1) { g.fill(q, 8.0, g.hover()); }
        g.glyph(0xE721, R::new(q.x + 8.0, q.y, 18.0, q.h), 12.0, g.fg2());
        let t = R::new(q.x + 30.0, q.y, q.w - 58.0, q.h);
        if p.query.is_empty() { g.text(t!("set.store.search"), t, 12.5, false, Al::L, g.fg2()); }
        let x = p.cursor.draw(g, &p.query, t, 12.5, false, on);
        if on && !g.dry.get() { self.caret.set((x, t.y + 4.0)); }
        hits.push((q, Act::PlugFocus("find".into())));
        if !p.query.is_empty() {
            let clear = R::new(right - 26.0, q.y + 4.0, 22.0, 22.0);
            if clear.has(p.mouse.0, p.mouse.1) { g.fill(clear, 11.0, g.hover()); }
            g.glyph(0xE711, clear, 8.0, g.fg2());
            hits.push((clear, Act::StoreClear));
        }
    }

    /// 固定导航和市场工具栏。分类在列表内，滚动时仍可切换页面、搜索和展开下载源。
    fn plugin_tabs(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, cx: f32, w: f32, store: bool) {
        let y = M + TOP - 4.0;
        let mut x = cx + 18.0;
        for (market, title) in [(true, t!("set.store")), (false, t!("set.store.installed"))] {
            let active = market == store;
            let ink = if active { g.accent } else { g.fg() };
            let q = R::new(x, y, g.width(title, GROUP_TITLE, true).ceil() + 30.0, 34.0);
            if active {
                g.fill(R::new(x, y + 31.0, q.w, 3.0), 1.5, ink);
            } else {
                if q.has(p.mouse.0, p.mouse.1) { g.fill(q, 8.0, g.hover()); }
                hits.push((q, Act::PlugPage(if market { crate::store::PAGE.into() } else { String::new() })));
            }
            if market { market::storefront(g, x + 12.0, y + 15.0, ink); }
            else { g.glyph(TABS[PLUG].1, R::new(x + 2.0, y, 20.0, 30.0), 16.0, ink); }
            g.text(title, R::new(x + 26.0, y, q.w - 26.0, 30.0), GROUP_TITLE, true, Al::L, ink);
            x += q.w + 16.0;
        }
        if !store { return; }

        let label = t!("set.source");
        let bw = g.width(label, 12.0, false).ceil() + 36.0;
        let source = R::new(cx + w - 18.0 - bw, y + 2.0, bw, 27.0);
        plate(g, source, 8.0);
        if source.has(p.mouse.0, p.mouse.1) { g.fill(source, 8.0, g.hover()); }
        let ink = if p.sec == 1 { g.accent } else { g.fg() };
        g.text(label, R { w: bw - 13.0, ..source }, 12.0, false, Al::C, ink);
        g.glyph(if p.sec == 1 { 0xE70E } else { 0xE70D }, R::new(source.x + bw - 21.0, source.y, 14.0, source.h), 9.0, ink);
        hits.push((source, Act::Sec(usize::from(p.sec != 1))));

        let hot = self.cfg.val(crate::store::PAGE, "sort") == Some("hot");
        let labels = [t!("set.store.sort.best"), t!("set.store.sort.hot")];
        let sw = (labels.iter().map(|t| g.width(t, 12.0, true)).fold(0.0, f32::max) + 24.0).min((source.x - 10.0 - x) / 2.0);
        let track = R::new(source.x - 10.0 - sw * 2.0, source.y, sw * 2.0, source.h);
        g.fill(track, 13.5, g.track());
        g.knob(R::new(track.x + if hot { sw } else { 0.0 }, track.y, sw, track.h).inset(2.0));
        for (i, t) in labels.into_iter().enumerate() {
            let q = R::new(track.x + i as f32 * sw, track.y, sw, track.h);
            let active = (i == 1) == hot;
            g.text(t, q, 12.0, active, Al::C, if active { g.on_knob() } else { g.fg() });
            hits.push((q, Act::PlugSet("sort".into(), if i == 1 { "hot" } else { "" }.into())));
        }
    }

    /// 普通设置的侧栏和分节。向导只替换导航，复用同一个滚动视口和窗口按钮。
    fn prefs_nav(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, (cx, w, h, edge): (f32, f32, f32, f32),
                 (find, store, page, store_title): (bool, bool, Option<&plugin::Plugin>, Option<&str>)) -> (usize, f32) {
        let secs = if find || page.is_some() || store || store_title.is_some() { vec![] } else { self.secs(p.tab) };
        let sec = p.sec.min(secs.len().saturating_sub(1));
        self.guide_link(g, p, hits);
        // 搜索框
        let on = p.focus.as_deref() == Some(FIND);
        let q = R::new(M + 10.0, M + TOP - 4.0, SIDE - 20.0, 30.0);
        g.fill(q, 8.0, g.track());
        if on { g.stroke(q.inset(0.5), 7.5, g.accent, 1.5); } else if q.has(p.mouse.0, p.mouse.1) { g.fill(q, 8.0, g.hover()); }
        g.glyph(0xE721, R::new(q.x + 7.0, q.y, 20.0, q.h), 12.0, g.fg2());
        hits.push((q, Act::PlugFocus(FIND.into())));
        let t = R::new(q.x + 30.0, q.y, q.w - 54.0, q.h);
        if p.find.is_empty() { g.text(t!("set.find"), t, 12.5, false, Al::L, g.fg2()); }
        let fcx = p.cursor.draw(g, &p.find, t, 12.5, false, on);
        if on && !g.dry.get() { self.caret.set((fcx, t.y + 4.0)); }
        if !p.find.is_empty() {
            let x = R::new(q.x + q.w - 26.0, q.y + 4.0, 22.0, 22.0);
            if x.has(p.mouse.0, p.mouse.1) { g.fill(x, 11.0, g.hover()); }
            g.glyph(0xE711, x, 8.0, g.fg2());
            hits.push((x, Act::FindClear));
        }
        for (i, r) in sidebar_layout(h) {
            if i == ABOUT {
                let y = r.y - SIDEBAR_DIVIDER / 2.0 - 1.0;
                g.fill(R::new(r.x + 9.0, y - 0.35, r.w - 18.0, 0.7), 0.0, g.line());
            }
            let (t, ic, c) = TABS[i];
            let t = tr(t);
            // 选中的底色在原地亮起来，上一项同时暗下去
            let want = if !find && p.tab == i { 1.0 } else { 0.0 };
            let on = if g.dry.get() { want } else { self.glide.at_in(&format!("#tab{i}"), want, r.inset(-1.0)) };
            if on > 0.0 {
                g.fill(r, 8.0, C { a: g.accent.a * on, ..g.accent });
            }
            if !g.dry.get() {
                let hot = (find || p.tab != i) && r.has(p.mouse.0, p.mouse.1);
                let k = self.glide.slow_in(&format!("#over{i}"), hot as u8 as f32, crate::glide::QUICK, r.inset(-1.0));
                if k > 0.0 { g.fill(r, 8.0, C { a: g.hover().a * k, ..g.hover() }); }
            }
            let k = (r.h - 4.0).min(20.0);
            let q = R::new(r.x + 19.0 - k / 2.0, r.y + (r.h - k) / 2.0, k, k);
            g.fill(q, k * 0.26, rgba(c, 1.0));
            g.wash(q, k * 0.26, &[rgba(0xFFFFFF, 0.22), rgba(0xFFFFFF, 0.0)]);
            // 图标与强调色相近时也分得开
            if on > 0.0 { g.stroke(q.inset(-0.5), k * 0.26 + 0.5, rgba(0xFFFFFF, 0.55 * on), 1.0); }
            g.glyph(ic, q, k * 0.60, rgba(0xFFFFFF, 1.0));
            let fg = mix(mix(g.fg(), g.fg2(), 0.25), rgba(0xFFFFFF, 1.0), on);
            let reserve = if i == PLUG { 36.0 } else { 2.0 };
            g.text(t, R::new(r.x + 38.0, r.y, r.w - 38.0 - reserve, r.h), LABEL_SIZE.min(r.h - 2.0), false, Al::L, fg);
            if i == PLUG && !g.dry.get() {
                let updates = FRAME_SHOP.with_borrow(|shop| match shop {
                    Some(s) => s.available_updates(&self.plugins.list),
                    None => crate::store::SHOP.try_lock().map_or(0, |s| s.available_updates(&self.plugins.list)),
                });
                if updates > 0 {
                    let label = if updates > 99 { "99+".into() } else { updates.to_string() };
                    let w = (g.width(&label, 10.5, true) + 9.0).max(19.0);
                    let h = (r.h - 1.0).min(19.0);
                    let b = R::new(r.x + r.w - w - 8.0, r.y + (r.h - h) / 2.0, w, h);
                    g.fill(b, h / 2.0, mix(rgba(0x098653, 1.0), rgba(0xFFFFFF, 1.0), on));
                    g.text(&label, b, 10.5, true, Al::C, mix(rgba(0xFFFFFF, 1.0), rgba(0x08794B, 1.0), on));
                }
            }
            hits.push((r, Act::Tab(i)));
        }

        // 标题；插件子页面多一个返回按钮
        let mut tx = cx + 20.0;
        let back_to = if store_title.is_some() { Some(crate::store::PAGE.to_string()) } else if page.is_some() { Some(String::new()) } else { None };
        if let Some(to) = back_to {
            let b = R::new(cx + 16.0, M + 11.0, 30.0, 28.0);
            g.fill(b, 14.0, g.track());
            if b.has(p.mouse.0, p.mouse.1) { g.fill(b, 14.0, g.hover()); }
            g.glyph(0xE76B, b, 11.0, g.fg());
            hits.push((b, Act::PlugPage(to)));
            tx = cx + 58.0;
        }
        let title = if find { t!("set.find.title") } else if let Some(t) = store_title { t } else { page.map(|x| x.name.as_str()).unwrap_or(tr(TABS[p.tab].0)) };
        g.text(title, R::new(tx, M + 11.0, 380.0, 30.0), PAGE_TITLE, true, Al::L, g.fg());
        // 插件页的几个动作放在标题右边，滚到哪都点得到；从右往左排
        if p.tab == PLUG && !find && !store && page.is_none() && store_title.is_none() {
            let mut x = (cx + w - 18.0).min(edge - 10.0);
            for (t, a) in [(t!("set.plugins.folder"), Act::PlugDir), (t!("set.reload"), Act::PlugReload)] {
                let bw = g.width(t, 12.5, false) + 26.0;
                let b = R::new(x - bw, M + 12.0, bw, 28.0);
                x -= bw + 8.0;
                plate(g, b, 8.4);
                if b.has(p.mouse.0, p.mouse.1) { g.fill(b, 8.4, g.hover()); }
                g.text(t, b, 12.5, false, Al::C, g.fg());
                hits.push((b, a));
            }
        }

        if p.tab == PLUG && !find && page.is_none() && store_title.is_none() {
            if store { self.store_search(g, p, hits, cx, (cx + w - 18.0).min(edge - 10.0)); }
            self.plugin_tabs(g, p, hits, cx, w, store);
            return (p.sec, 40.0);
        }
        // 小节：标题下面的一排，不跟着滚
        if !secs.is_empty() {
            let tw: Vec<f32> = secs.iter().map(|t| g.width(t, CONTROL_SIZE, true) + 12.0).collect();
            let sum = tw.iter().sum::<f32>();
            let pad = ((w - 36.0 - sum) / secs.len() as f32).clamp(0.0, 22.0);
            let bg = R::new(cx + 18.0, M + TOP - 4.0, sum + pad * secs.len() as f32, 30.0);
            g.fill(bg, bg.h / 2.0, g.track());
            let left = |i: usize| tw[..i].iter().sum::<f32>() + pad * i as f32;
            let go = |k: &str, to: f32| if g.dry.get() { to } else { self.glide.at_in(&format!("#{}{k}", p.tab), to, bg.inset(-2.0)) };
            g.knob(R::new(bg.x + go("左", left(sec)), bg.y, go("宽", tw[sec] + pad), bg.h).inset(2.0));
            for (i, t) in secs.iter().enumerate() {
                let r = R::new(bg.x + left(i), bg.y, tw[i] + pad, bg.h);
                if i != sec && r.has(p.mouse.0, p.mouse.1) { g.fill(r.inset(2.0), 13.0, g.hover()); }
                g.text(t, r, CONTROL_SIZE, i == sec, Al::C, if i == sec { g.on_knob() } else { g.fg() });
                hits.push((r, Act::Sec(i)));
            }
        }
        (sec, if secs.is_empty() { 0.0 } else { 36.0 })
    }

    pub fn settings(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>) -> (f32, f32, f32) {
        let (ww, h) = self.prefs_size(p.zoom);
        let cw = ww - SIDE;
        let (cx, w) = Self::column(ww);
        let rad = self.pop_rad(&p.kind);
        // 默认浅色沿用窗口的浅灰侧栏，内容区为白色。自定义配色仍使用其底色。
        g.clip(Some(R::new(CX, M, cw, h)));
        let ground = if g.pal > 0 { g.base(1.0) } else if g.dark { rgba(0x1C1C1E, 1.0) } else { rgba(0xFFFFFF, 1.0) };
        g.fill(R::new(CX - 40.0, M, cw + 40.0, h), rad, ground);
        g.clip(None);
        g.fill(R::new(CX - 0.7, M + 1.0, 0.7, h - 2.0), 0.0, g.line());
        hits.push((R::new(M, M, ww, TOP), Act::WinMove));

        // 窗口按钮，最大化后第三个变成还原。标题右边的东西不能伸到 edge 以右
        let edge = if self.cfg.win_btn == 1 { self.win_btns(g, p, ww, rad, hits) } else { f32::MAX };
        // 红黄绿按钮，鼠标靠近时显示符号
        let near = R::new(M + 10.0, M + 10.0, 70.0, 28.0).has(p.mouse.0, p.mouse.1);
        for (i, (c, k)) in [(0xFF5F57, 0xE711), (0xFEBC2E, 0xE738), (0x28C840, if p.zoom { 0xE73F } else { 0xE740 })].into_iter().enumerate().filter(|_| edge == f32::MAX) {
            let (x, y) = (M + 25.0 + i as f32 * 20.0, M + 24.0);
            g.circle(x, y, 6.3, rgba(c, 1.0));
            g.stroke(R::new(x - 6.0, y - 6.0, 12.0, 12.0), 6.0, rgba(0, 0.14), 0.6);
            if near { g.glyph(k, R::new(x - 6.0, y - 6.0, 12.0, 12.0), 7.0, rgba(0, 0.62)); }
            hits.push((R::new(x - 10.0, y - 11.0, 20.0, 22.0), Act::Win(i as u8)));
        }

        let guide = p.guide.as_deref().filter(|g| !g.paused);
        let find = guide.is_none() && p.finding && !p.find.trim().is_empty();
        let page = p.page.as_ref().filter(|_| !find && guide.is_none()).and_then(|id| self.plugins.list.iter().find(|x| x.id == *id));
        let store = guide.is_none() && !find && p.page.as_deref() == Some(crate::store::PAGE);
        let store_item = p.page.as_deref().filter(|_| !find && guide.is_none()).and_then(crate::store::detail_id);
        let need_shop = guide.is_none() && !find && (p.tab == PLUG || p.page.is_some());
        if g.dry.get() {
            FRAME_SHOP.with_borrow_mut(|slot| *slot = need_shop.then(|| std::sync::Arc::new(crate::store::SHOP.lock().unwrap().clone())));
        }
        let store_title = store_item.map(|id| {
            with_frame_shop(|s| s.list.iter().find(|e| e.id == id).map(|e| e.name.clone())).unwrap_or_else(|| self.plug_name(id).to_string())
        });
        let (sec, tabs_height) = if let Some(guide) = guide {
            guide.chrome(g, p, hits, cx, w, h);
            (0, 0.0)
        } else {
            self.prefs_nav(g, p, hits, (cx, w, h, edge), (find, store, page, store_title.as_deref()))
        };
        let (top, bot) = (M + TOP + tabs_height, M + h - if guide.is_some() { 62.0 } else { 1.0 });
        if g.dry.get() { self.tall.borrow_mut().clear(); }
        // 换页时新内容整页原地淡入
        let k = if g.dry.get() { 1.0 } else { self.glide.page(&if let Some(d) = guide { format!("guide/{}", d.step) } else if find { "搜索".into() } else { format!("{}/{sec}/{}/{}", p.zoom, p.tab, p.page.as_deref().unwrap_or("")) }) };
        let view = R::new(CX, top, cw, bot - top);
        if !g.dry.get() {
            self.glide.view.set(Some(R::new(CX, top - 2.0, cw, bot - top + 3.0)));
            if self.glide.turning() || self.glide.wheel.get().is_some() { self.glide.rolls(); }
        }
        if k < 1.0 { g.sheer(view, k); }
        g.clip(Some(view));
        let y0 = top - p.scroll;
        let mut r = Rows { g, hits, m: p.mouse, y: y0, top, bot, o: self.cfg.o, tall: &self.tall, gi: 0, from: None, last: f32::MIN, glide: &self.glide, cx, w, y0, tab: p.tab, sec, hd: String::new(), log: None, carry: p.carry.as_ref(), plug: &p.plug, noted: f32::MIN, focus: p.focus.as_deref(), cursor: &p.cursor, cal_src: &p.cal_src, auth: p.cal_auth, draft: p.draft.as_deref(), caret: &self.caret, sub: false };
        match (guide, page, store_item) {
            (Some(d), _, _) => self.guide_page(&mut r, d),
            (_, Some(x), _) => self.page_plug(&mut r, x, p),
            (_, _, Some(id)) => self.page_store_item(&mut r, id, p),
            _ if store => self.page_store(&mut r, p),
            _ if find => self.page_find(&mut r, p),
            _ => {
                // 小节里直接从卡片开始的，与上面留一点空
                if tabs_height > 0.0 { r.y += 6.0; }
                r.y0 = r.y;
                self.page(&mut r, p.donors)
            }
        }
        r.end();
        if !g.dry.get() { FRAME_SHOP.with_borrow_mut(|slot| *slot = None); }
        let max = (r.y + p.scroll - bot + 14.0).max(0.0);
        g.clip(None);
        if k < 1.0 { g.unlayer(); }
        // 还有内容时在边缘淡出，不生硬地切断
        let solid = C { a: 1.0, ..ground };
        let more = ((max - p.scroll) / 24.0).clamp(0.0, 1.0);
        if more > 0.0 && guide.is_none() {
            // 与窗口同样的圆角，不从角上溢出去
            g.clip(Some(R::new(CX, bot - 26.0, cw, 27.0)));
            g.wash(R::new(CX - 40.0, bot - 52.0, cw + 39.0, 52.0), rad - 1.0, &[C { a: 0.0, ..solid }, C { a: 0.0, ..solid }, C { a: 0.85 * more, ..solid }]);
            g.clip(None);
        }
        let under = (p.scroll / 16.0).clamp(0.0, 1.0);
        if under > 0.0 { let l = g.line(); g.fill(R::new(CX, top - 0.7, cw, 0.7), 0.0, C { a: l.a * under, ..l }); }
        let rail = (max > 0.0).then(|| crate::launcher::Rail { x: CX + cw - 10.0, top: top + 2.0, bot, at: p.scroll, max });
        if let Some(r) = rail { r.draw(g, p, hits, C { a: g.track().a * 1.8, ..g.track() }); }
        if !g.dry.get() {
            if let Some((q, Act::ResetOption(_))) = hits.iter().rev().find(|(q,_)| q.has(p.mouse.0,p.mouse.1)) {
                let tip = t!("set.reset");
                let w = g.width(tip, 12.0, false) + 20.0;
                let b = R::new(q.x + 12.0 - w / 2.0, q.y - 29.0, w, 26.0);
                plate(g, b, 7.0);
                g.text(tip, b, 12.0, false, Al::C, g.fg());
            }
        }
        if !g.dry.get() { self.glide.rail.set(rail); }
        // 四边和四角：拖动调大小
        if !p.zoom {
            for (x, w, a) in [(M - 3.0, 8.0, 1u8), (M + 14.0, ww - 28.0, 0), (M + ww - 5.0, 8.0, 2)] {
                for (y, h, b) in [(M - 3.0, 8.0, 4u8), (M + 14.0, h - 28.0, 0), (M + h - 5.0, 8.0, 8)] {
                    let e = a | b;
                    // 角上放宽一些，好点中
                    let r = if a > 0 && b > 0 { R::new(if a == 1 { x } else { x - 6.0 }, if b == 4 { y } else { y - 6.0 }, 14.0, 14.0) } else { R::new(x, y, w, h) };
                    if e > 0 { hits.push((r, Act::WinSize(e))); }
                }
            }
        }
        (ww, h, max)
    }

    /// 搜索结果：每行一项，写明在哪一页
    fn page_find(&self, r: &mut Rows, p: &Popup) {
        let g = r.g;
        if p.found.is_empty() {
            g.text(&t!("set.find.none", p.find.trim()), R::new(r.cx + 18.0, r.y + 40.0, r.w - 36.0, 24.0), LABEL_SIZE, false, Al::C, g.fg2());
            r.y += 100.0;
            return;
        }
        r.y += 2.0;
        for (i, f) in p.found.iter().enumerate() {
            r.row();
            let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 50.0);
            if q.y < r.bot && q.y + q.h > r.top {
                if i == p.sel { let a = g.accent; g.fill(q.inset(3.0), 9.0, C { a: 0.18, ..a }); }
                if r.over(q) { g.fill(q.inset(3.0), 9.0, g.hover()); }
                let (_, ic, c) = TABS[f.tab];
                let b = R::new(r.x(), q.y + 13.0, 24.0, 24.0);
                g.fill(b, 6.0, rgba(c, 1.0));
                g.glyph(ic, b, 13.0, rgba(0xFFFFFF, 1.0));
                g.text(&f.name, R::new(b.x + 36.0, q.y + 7.0, q.w - 90.0, 20.0), LABEL_SIZE, false, Al::L, g.fg());
                g.text(&f.place(), R::new(b.x + 36.0, q.y + 26.0, q.w - 90.0, 16.0), 11.0, false, Al::L, g.fg2());
                g.glyph(0xE76C, R::new(r.e() - 12.0, q.y, 12.0, q.h), 9.0, g.fg2());
                r.hit(q, Act::Jump(i));
            }
            r.y += 50.0;
        }
    }

    fn tab_style(&self, r: &mut Rows) {
        let g = r.g;
        if r.sec == 0 {
            let (n, cw) = r.cells(160.0, 3, 5);
            for (i, p) in PRESETS.iter().enumerate() {
                self.card(r, (i, n, cw), (tr(p.name), tr(p.note)), p.on(&self.cfg.o), Act::Preset(i), |b, k| self.sample(g, b, p, k));
            }
            r.y += 4.0 + PRESETS.len().div_ceil(n) as f32 * CARD_STEP;
            if self.undo_look.is_some() { r.btns(vec![(t!("set.style.undo"), g.accent, Act::Preset(usize::MAX))]); }
            r.note(t!("set.style.note"));
            r.head(t!("set.slots"));
            for i in 1..=3u8 {
                let have = slot_time(i).map(|t| t.elapsed().map(|d| d.as_secs()).unwrap_or(0));
                r.row();
                r.seen(&t!("set.slot", i), "");
                g.text(&t!("set.slot", i), R::new(r.x(), r.y, 70.0, 38.0), LABEL_SIZE, false, Al::L, g.fg());
                g.text(&match have { None => t!("set.slot.none").into(), Some(s) if s < 60 => t!("set.slot.now").into(), Some(s) => t!("set.slot.ago", crate::monitor::span(s)) }, R::new(r.x() + 74.0, r.y, 200.0, 38.0), 11.5, false, Al::L, g.fg2());
                let fg = g.fg();
                r.btn(R::new(r.e() - 64.0, r.y + 6.0, 64.0, 26.0), if have.is_some() { t!("set.slot.over") } else { t!("set.slot.save") }, fg, Act::Slot(i, true));
                if have.is_some() { let c = g.accent; r.btn(R::new(r.e() - 134.0, r.y + 6.0, 64.0, 26.0), t!("set.slot.use"), c, Act::Slot(i, false)); }
                r.y += 38.0;
            }
            if self.undo.is_some() { r.btns(vec![(t!("set.slot.undo"), g.accent, Act::Layout(usize::MAX))]); }
            r.note(t!("set.slot.note"));
            return;
        }
        if r.sec == 1 { return self.tab_layout(r); }
        if r.sec == 2 {
            r.head(t!("set.palette"));
            let sw = (r.w - 36.0 - 30.0) / 4.0;
            for (i, p) in crate::config::PALS.iter().enumerate() {
                let q = R::new(r.cx + 18.0 + (i % 4) as f32 * (sw + 10.0), r.y + (i / 4) as f32 * 44.0, sw, 36.0);
                let (bg, fg) = if g.dark { p.dark } else { p.light };
                r.seen_in(q, tr(p.name), "");
                g.fill(q, 10.0, rgba(bg, 1.0));
                g.stroke(q.inset(0.5), 9.5, g.line(), 1.0);
                g.circle(q.x + 16.0, q.y + 18.0, 5.5, rgba(p.accent, 1.0));
                g.text(tr(p.name), R::new(q.x + 28.0, q.y, sw - 32.0, 36.0), 12.0, true, Al::L, rgba(fg, 1.0));
                let on = self.cfg.palette as usize == i;
                r.ring(q, 10.0, on, q);
                r.hit(q, Act::Pick("palette", i as u8));
            }
            r.y += 3.0 * 44.0;
            r.head(t!("set.look"));
            r.pick(t!("set.mode"), "theme", &[t!("set.mode.auto"), t!("set.light"), t!("set.dark"), t!("set.mode.night")]);
            let cs: Vec<_> = std::iter::once(None).chain(ACCENTS.map(Some)).collect();
            r.dots(t!("set.accent"), &cs, (!self.cfg.accent_auto).then_some(self.cfg.accent), |c| Act::Accent(c.unwrap_or(u32::MAX)));
            r.note(t!("set.accent.note"));
            r.pick(t!("set.font"), "font", &[t!("set.font.system"), t!("set.font.yahei"), t!("set.font.dengxian"), t!("set.font.song"), t!("set.font.kai")]);
            let custom = self.cfg.font == 5 && !self.cfg.custom_font.is_empty();
            r.choice_row(t!("set.font.custom"), if custom { &self.cfg.custom_font } else { t!("set.font.choose") }, custom, Act::PickFont);
            r.switch(t!("set.desk.ink"), t!("set.desk.ink.sub"), self.cfg.desk_ink, Act::Toggle("desk_ink"));
            r.pick(t!("set.win.btn"), "win_btn", &["macOS", "Windows"]);
            r.head(t!("set.ui"));
            r.slide(t!("set.ui.scale"), "ui_scale", pc);
            r.switch(t!("set.ui.follow"), t!("set.ui.follow.sub"), self.cfg.text_follow, Act::Toggle("text_follow"));
            r.note(t!("set.ui.note"));
            return;
        }
        if r.sec == 4 { return self.tab_icons(r); }
        r.head(t!("set.global.material"));
        self.material(r);
        if self.cfg.needs_glass() { r.slide(t!("set.blur"), "blur", pc); }
        if self.cfg.any_liquid() { r.slide(t!("set.lens.power"), "lens_power", pc); }
        if !sys::transparency() { r.note(t!("set.transparency")); }
        r.head(t!("set.edge"));
        r.dropdown(t!("set.finish"), "finish", &crate::config::FINISHES);
        r.slide(t!("set.border"), "edge", pc);
        r.slide(t!("set.shadow"), "shadow", pc);
        r.slide(t!("set.shadow.dist"), "shadow_dist", pc);
        r.slide(t!("set.shadow.angle"), "shadow_angle", |v| format!("{v:.0}°"));
        r.note(t!("set.shadow.note"));
        self.tab_panel(r);
    }

    // 顶栏与弹出面板选择跟随 Dock 时也使用这两个值。
    fn material(&self, r: &mut Rows) {
        r.pick(t!("set.material"), "style", &[t!("set.frost"), t!("set.liquid"), t!("set.clear"), t!("set.solid")]);
        r.slide(t!("set.tint"), "alpha", pc);
        r.note(t!("set.material.shared"));
    }

    fn tab_layout(&self, r: &mut Rows) {
        use crate::layout::LAYOUTS;
        let g = r.g;
        let (n, cw) = r.cells(160.0, 3, 5);
        for (i, p) in LAYOUTS.iter().enumerate() {
            self.card(r, (i, n, cw), (tr(p.name), tr(p.note)), p.on(&self.cfg), Act::Layout(i), |b, k| {
                let back = self.backdrop(g, b, k);
                p.sample(g, b, k, &back, &self.card_icons(self.cfg.icon_look, self.cfg.tile));
            });
        }
        r.y += LAYOUTS.len().div_ceil(n) as f32 * CARD_STEP + 6.0;
        if self.undo.is_some() { r.btns(vec![(t!("set.layout.undo"), g.accent, Act::Layout(usize::MAX))]); }
        r.note(t!("set.layout.note1"));
        r.note(t!("set.layout.note2"));
    }

    fn tab_icons(&self, r: &mut Rows) {
        let g = r.g;
        r.head(t!("set.icons.style"));
        r.flip(t!("set.tile"), "tile");
        r.pick(t!("set.icon.look"), "icon_look", &[t!("set.icon.original"), t!("set.mono"), t!("set.icon.accent"), t!("set.icon.soft")]);
        r.head(t!("set.icons.builtin"));
        let bin = |t: &str| self.icons.get(t, t, 0, 96);
        for (k, name) in [("#prefs", t!("set.icons.prefs")), ("#apps", t!("set.icons.apps")), ("#logo", t!("set.icons.logo")), ("#control", t!("tab.control")), ("#bell", t!("set.icons.bell")), ("#bin", t!("set.icons.bin")), ("#bin1", t!("set.icons.bin1"))] {
            let set = self.cfg.image(k).is_some();
            let y = r.y;
            r.icon(name, k, set, |g, q| {
                if let Some(b) = self.builtin(k) { return g.image(&b, q, 1.0); }
                match k {
                    "#prefs" => crate::dock::prefs_icon(g, q),
                    "#apps" => crate::dock::apps_icon(g, q),
                    "#logo" => crate::bar::logo(g, self.cfg.logo, q.x + q.w / 2.0, q.y + q.h / 2.0, g.fg(), 1.3),
                    "#control" => crate::bar::control_icon(g, q.x + q.w / 2.0, q.y + q.h / 2.0, 18.0, g.fg()),
                    "#bell" => g.glyph(0xEA8F, q, 18.0, g.fg()),
                    _ => if let Some(b) = bin(if k == "#bin" { "bin:0" } else { "bin:1" }) { g.image(&b, q, 1.0) },
                }
            });
            debug_assert!(r.y > y);
        }
        r.head(t!("set.icons.folder"));
        let fg = g.fg();
        r.btns(vec![(t!("set.icons.folder.open"), fg, Act::IconDir), (t!("set.reload"), fg, Act::Reload), (t!("set.icons.reset"), rgba(0xFF3B30, 1.0), Act::IconReset)]);
        r.note(&t!("set.icons.found", self.pack.len()));
        r.head(t!("set.icons.dock"));
        for it in crate::dock::flat(&self.dock.items).filter(|i| i.k == crate::dock::K::App) {
            r.icon(&it.name, &it.key, self.icon_own(it), |g, q| if let Some(b) = self.icons.get(&it.icon_key(), if it.icon.is_empty() { &it.target } else { &it.icon }, it.wins.first().copied().unwrap_or(0), 96) { g.image(&b, q, 1.0) });
        }
        for it in self.dock.items.iter().filter(|i| i.k == crate::dock::K::Plug) {
            let Some(p) = self.plugins.list.iter().find(|p| p.id == it.target) else { continue };
            let file = self.cfg.image(&it.key);
            r.icon(&it.name, &it.key, file.is_some(), |g, q| {
                let custom = file.and_then(|f| self.icons.custom_px(f, 96));
                crate::dock::widget(g, q, p, None, custom.as_ref());
            });
        }
        r.note(t!("set.icons.note"));
    }

    fn tab_control(&self, r: &mut Rows) {
        let g = r.g;
        for (kind, t) in [(0u8, t!("set.ctl.tiles")), (1, t!("set.ctl.rows")), (2, t!("set.ctl.buttons"))] {
            r.head(t);
            let l = self.cfg.ctl_line(kind);
            for (n, i) in l.iter().copied().enumerate() {
                let Some((_, name, ic, _)) = crate::config::ctl(i) else { continue };
                let on = self.cfg.control.contains(&i);
                let y = r.y;
                r.switch(&format!("        {name}"), "", on, Act::Ctl(i));
                g.glyph(ic, R::new(r.x(), y, 22.0, 38.0), 15.0, if on { g.fg() } else { g.fg2() });
                for (k, (c, d)) in [(0xE70E, -1), (0xE70D, 1)].into_iter().enumerate() {
                    if if d < 0 { n == 0 } else { n + 1 >= l.len() } { continue; }
                    let q = R::new(r.e() - 108.0 + k as f32 * 28.0, y + 6.0, 26.0, 26.0);
                    if r.over(q) { g.fill(q, 13.0, g.hover()); }
                    g.glyph(c, q, 10.0, g.fg2());
                    r.hit(q, Act::CtlMove(i, d));
                }
            }
        }
        r.btns(vec![(t!("set.reset"), g.fg(), Act::CtlReset)]);
        r.note(t!("set.ctl.note"));
    }

    /// 一张卡片：小样、名字、说明。指着它时整张浮起来，f 按进度 k（0..1）画小样
    fn card(&self, r: &mut Rows, (i, n, w): (usize, usize, f32), (name, note): (&str, &str), on: bool, a: Act, f: impl Fn(R, f32)) {
        let g = r.g;
        let q = R::new(r.cx + 18.0 + (i % n) as f32 * (w + 12.0), r.y + 4.0 + (i / n) as f32 * CARD_STEP, w, CARD_STEP - 10.0);
        let b = R::new(q.x, q.y, w, CARD_H);
        r.seen_in(q, name, note);
        if !g.dry.get() {
            let area = q.inset(-9.0);
            let k = self.glide.slow_in(&format!("卡片{i}"), r.over(q) as u8 as f32, 0.55, area);
            if !g.out(area, 0.0) {
                g.zoom((b.x + b.w / 2.0, b.y + b.h / 2.0), 1.0 + 0.035 * k, || {
                    // 浮起来的影子
                    if k > 0.01 { for d in 1..=6 { let d = d as f32 * 1.4; g.stroke(R::new(b.x - d, b.y - d + 2.0, b.w + 2.0 * d, b.h + 2.0 * d), 12.0 + d, rgba(0, 0.07 * k * (1.0 - d / 10.0)), 1.6); } }
                    if let Some(p) = g.round(b, 12.0) { g.layer(b, &p, 1.0); f(b, k); g.unlayer(); }
                    g.stroke(b.inset(0.4), 11.6, rgba(0, 0.14), 0.8);
                    if on { g.stroke(b.inset(-2.5), 14.5, g.accent, 2.4); } else if k > 0.01 { g.stroke(b.inset(-1.5), 13.5, C { a: 0.55 * k, ..g.accent }, 1.6); }
                });
                g.text(name, R::new(q.x, q.y + CARD_H + 5.0, w, 18.0), 12.5, on, Al::C, g.fg());
                g.text(note, R::new(q.x, q.y + CARD_H + 22.0, w, 16.0), 10.5, false, Al::C, g.fg2());
            }
        }
        r.hit(q, a);
    }
    /// 小样的桌面：主人自己的壁纸，指着时慢慢推近
    fn backdrop(&self, g: &Gfx, b: R, k: f32) -> Back {
        let Some((pic, fog)) = self.icons.card_wall(g) else {
            g.wash(b, 0.0, &[0x24406F, 0x4E7FB8, 0xB9D3EA].map(|c| rgba(c, 1.0)));
            return Back(None);
        };
        let z = unsafe { pic.GetSize() };
        let s = (b.w / z.width).max(b.h / z.height) * (1.0 + 0.07 * k);
        let (w, h) = (z.width * s, z.height * s);
        let at = R::new(b.x + (b.w - w) / 2.0, b.y + (b.h - h) / 2.0, w, h);
        g.image_part(&pic, at, b, 0.0, 1.0);
        Back(Some((fog, at)))
    }
    /// 小样里的应用图标：Dock 上的前几个，读不到图标的跳过
    fn card_icons(&self, look: u8, tile: bool) -> Pics {
        let a = self.g.accent;
        let c = |v: f32| (v * 255.0).round() as u32;
        let accent = c(a.r) << 16 | c(a.g) << 8 | c(a.b);
        crate::dock::flat(&self.dock.items).filter(|i| i.k == crate::dock::K::App).take(8)
            .map(|i| self.icons.card(look, tile, accent, &i.icon_key(), if i.icon.is_empty() { &i.target } else { &i.icon }, i.wins.first().copied().unwrap_or(0))).filter(|b| b.is_some()).take(5).collect()
    }

    /// 风格小样：主人的壁纸和应用，加上这套风格的顶栏和 Dock
    fn sample(&self, g: &Gfx, b: R, p: &Preset, k: f32) {
        let back = self.backdrop(g, b, k);
        let pics = self.card_icons(p.look, p.tile);
        // 经典风格自带配色；新的用正在用的配色
        let (bg, fg) = { let p = &crate::config::PALS[p.pal as usize]; if g.dark { p.dark } else { p.light } };
        let (was, ink) = (g.finish.replace(p.finish), g.ink.get());
        // 底板：玻璃的先露出模糊的壁纸
        let board = |r: R, rad: f32, s: u8, a: f32| {
            if s < CLEAR { back.frost(g, r, rad, p.blur); }
            // 借用「透明」的底色，正用着哪种材质都画得一样
            if p.float.is_some() { g.plate(r, rad, (if s == SOLID { SOLID } else { CLEAR }, a)); }
            else if s != CLEAR {
                for d in 1..=4 { let d = d as f32; g.stroke(R::new(r.x - d, r.y - d + 0.6, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, rgba(0, 0.045 * (1.0 - d / 5.0)), 1.1); }
                g.fill(r, rad, rgba(bg, if s == SOLID { 1.0 } else { a }));
                if s == FROST { g.stroke(r.inset(0.4), rad, rgba(0xFFFFFF, if g.dark { 0.2 } else { 0.5 }), 0.7); }
            }
            if s == LIQUID { g.liquid(r, rad); }
        };
        // 顶栏
        let (gap, brad) = p.float.unwrap_or_default();
        let (m, h) = (gap * 0.75, 14.0);
        let bar = R::new(b.x + m, b.y + m, b.w - 2.0 * m, h);
        let (bs, ba) = (p.bar.0 - 1, p.bar.1);
        // 看得见壁纸的顶栏，文字按壁纸明暗挑颜色，与真的一样
        let see = bs != SOLID && ba <= 0.5;
        let lit = if see { crate::wall::get().is_none_or(|w| w.top <= 0.62) } else { g.dark };
        if see { g.ink.set(if lit { 1 } else { 2 }); }
        if bs != CLEAR {
            if gap > 0.0 { board(bar, brad.min(h / 2.0), bs, ba); } else {
                if bs < CLEAR { back.frost(g, bar, 0.0, p.blur); }
                let t = if p.float.is_none() && p.pal > 0 { rgba(bg, ba) } else if see { rgba(if lit { 0x1E1E20 } else { 0xF6F6F8 }, ba) } else if p.float.is_none() { rgba(bg, ba) } else { g.wear(bar, g.tint(SOLID, ba)) };
                g.fill(bar, 0.0, t);
                g.trim(bar, false, t.a);
            }
        }
        let c = if p.pill > 0 || see { if p.pill > 0 || lit { rgba(0xFFFFFF, 0.95) } else { rgba(0x101012, 0.9) } } else if p.float.is_none() { rgba(fg, 0.95) } else { g.fg() };
        let app = crate::dock::flat(&self.dock.items).find(|i| i.k == crate::dock::K::App).map(|i| i.name.as_str()).unwrap_or("DeskGlaze");
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let (app, time) = (app.chars().take(8).collect::<String>(), format!("{:02}:{:02}", t.wHour, t.wMinute));
        let (aw, tw) = (g.width(&app, 7.0, true).ceil() + 1.0, g.width(&time, 7.0, false).ceil() + 1.0);
        let (l, e) = (bar.x + 7.0, bar.x + bar.w - 7.0);
        if p.pill > 0 {
            let pill = |x: f32, w: f32| g.fill(R::new(x, bar.y + 1.0, w, h - 2.0), h / 2.0 - 1.0, rgba(0x1E1E20, 0.55));
            if p.pill == 1 { pill(l - 4.0, 13.0 + aw + 6.0); pill(e - tw - 27.0, tw + 31.0); } else { pill(l - 4.0, 13.0); pill(l + 11.0, aw + 6.0); pill(e - tw - 28.0, 23.0); pill(e - tw - 3.0, tw + 6.0); }
        }
        let shift = if p.pill == 2 { 14.0 } else { 12.0 };
        crate::bar::logo(g, self.cfg.logo, l + 2.5, bar.y + h / 2.0, c, 0.42);
        g.text(&app, R::new(l + shift, bar.y, aw, h), 7.0, true, Al::L, c);
        g.text(&time, R::new(e - tw, bar.y, tw, h), 7.0, false, Al::R, c);
        for (i, ic) in [0xE701, 0xE767].into_iter().enumerate() { g.glyph(ic, R::new(e - tw - 25.0 + i as f32 * 10.0, bar.y, 9.0, h), 6.5, c); }
        g.ink.set(ink);
        // Dock
        let tiles = p.finish == TILES;
        let (n, s) = (if tiles { 5 } else { 6 }, 20.0);
        let step = if tiles { 31.0 } else { 24.0 };
        let w = n as f32 * step + if tiles { 0.0 } else { 7.0 };
        // 经典风格里贴着底边的那套
        let edge = p.float.is_none() && p.margin == 0.0;
        let d = R::new(b.x + (b.w - w) / 2.0, b.y + b.h - 31.0 - if edge { 0.0 } else { 7.0 }, w, 31.0);
        let face = if p.finish == STAND { R::new(d.x, d.y + 14.0, d.w, d.h - 14.0) } else { d };
        if !tiles { board(face, (d.h * p.radius).min(face.h / 2.0), p.style, p.alpha); }
        for i in 0..n {
            let x = d.x + (w - n as f32 * step) / 2.0 + i as f32 * step + (step - s) / 2.0;
            let up = 8.0 * hop(k, i);
            if tiles { board(R::new(x - 4.0, d.y - up * 0.6, s + 8.0, d.h), (s + 8.0) * p.radius, p.style, p.alpha); }
            card_icon(g, &pics, i, R::new(x, d.y + 4.0 - up, s, s), 1.0);
            // 开着的应用
            if i == 1 || i == 3 {
                let c = if matches!(p.finish, BOLD | NEON | FLAT | TILES) { g.accent } else if p.float.is_none() && p.style != CLEAR { rgba(fg, 0.9) } else if p.style == CLEAR { rgba(0xFFFFFF, 0.9) } else { g.fg() };
                let w = match p.finish { FLAT => 12.0, NEON => 6.0, _ => 2.0 };
                g.fill(R::new(x + (s - w) / 2.0, d.y + d.h - 4.2, w, 2.0), if p.finish == BOLD { 0.3 } else { 1.0 }, c);
            }
        }
        g.finish.set(was);
    }

    fn tab_dock(&self, r: &mut Rows, intro: &str) {
        if r.sec == 0 {
            r.switch(t!("set.dock.show"), "", self.cfg.dock, Act::Toggle("dock"));
            r.more(onboarding::help("dock"));
            r.more(intro);
            if !self.cfg.dock { r.note(t!("set.dock.none")); }
            let pixels = |v: f32| format!("{v:.0} px");
            r.head(t!("set.position"));
            r.pick(t!("set.place"), "dock_pos", &[t!("set.bottom"), t!("set.left.side"), t!("set.right.side"), t!("set.top")]);
            let (start, end) = if matches!(self.cfg.dock_pos, 0 | 3) {
                (t!("set.align.left"), t!("set.align.right"))
            } else {
                (t!("set.align.top"), t!("set.align.bottom"))
            };
            r.pick(t!("set.align"), "align", &[start, t!("set.align.center"), end]);
            r.slide(t!("set.dock.margin"), "margin", pixels);
            r.head(t!("set.dock.dimensions"));
            r.slide(t!("set.icon.size"), "icon", pixels);
            r.slide(t!("set.icon.gap"), "gap", pixels);
            r.slide(t!("set.divider.width"), "divider_width", pixels);
            r.slide(t!("set.dock.min"), "dock_w", |v| if v == 0.0 { t!("set.auto").into() } else { format!("{v:.0}%") });
            r.slide(t!("set.dock.extra"), "dock_h", pixels);
            r.slide(t!("set.radius"), "radius", |v| pc(v * 2.0));
            r.head(t!("set.dock.material"));
            self.material(r);
            self.indicators(r, true);
            return;
        }
        r.note(intro);
        if r.sec == 2 {
            self.guide_demo(r, self.cfg.o);
            r.head(t!("set.dock.hover"));
            r.flip(t!("set.magnify"), "magnify");
            if self.cfg.magnify { r.slide(t!("set.magnify.scale"), "mag_scale", |v| format!("{v:.2}x")); }
            r.flip(t!("set.labels"), "labels");
            if !self.cfg.magnify { r.flip(t!("set.hover"), "hover_box"); }
            r.flip(t!("set.bounce"), "bounce");
            r.flip(t!("set.notify.bounce"), "notify_bounce");
            r.head(t!("set.dock.visibility"));
            r.flip(t!("set.dock.hide"), "autohide");
            if self.cfg.autohide {
                r.pick(t!("set.dock.hide.when"), "hide_when", &[t!("set.always"), t!("set.dock.hide.max"), t!("set.dock.hide.cover")]);
                r.slide(t!("set.dock.hide.wait"), "hide_wait", |v| t!("set.dock.hide.secs", format!("{v:.1}")));
            } else {
                r.switch(t!("set.dock.float"), t!("set.dock.float.sub"), self.cfg.dock_float, Act::Toggle("dock_float"));
                if self.cfg.dock_float {
                    r.slide(t!("set.dock.visible"), "dock_visible", |v| format!("{v:.0}%"));
                    r.note(t!("set.dock.visible.sub"));
                }
            }
            r.head(t!("set.actions"));
            r.switch(t!("set.dock.lock"), t!("set.dock.lock.sub"), self.cfg.dock_lock, Act::Toggle("dock_lock"));
            r.switch(t!("set.stack"), t!("set.stack.sub"), self.cfg.stack, Act::Toggle("stack"));
            r.switch(t!("set.stack.hover"), t!("set.stack.hover.sub"), self.cfg.stack_hover, Act::Toggle("stack_hover"));
            r.flip(t!("set.wheel"), "wheel");
            self.task_actions(r);
            return;
        }
        r.flip(t!("set.apps_button"), "apps_button");
        if self.cfg.apps_button { r.flip(t!("set.apps_end"), "apps_end"); }
        r.flip(t!("set.dim"), "dim");
        r.switch(t!("set.badges"), t!("set.badges.sub"), self.cfg.badges, Act::Toggle("badges"));
        r.flip(t!("set.running"), "show_running");
        self.desktop_scope(r);
        r.flip(t!("set.bin"), "show_bin");
        r.switch(t!("set.dock.tray"), t!("set.dock.tray.sub"), self.cfg.dock_tray, Act::Toggle("dock_tray"));
        r.note(t!("set.dock.note"));
    }

    // Dock 与顶栏使用同一组任务操作，不能让任一方的总开关决定另一方的可用性。
    fn desktop_scope(&self, r: &mut Rows) {
        r.switch(t!("set.desk.wins"), t!("set.desk.wins.sub"), self.cfg.desk_here, Act::Toggle("desk_here"));
    }

    fn task_actions(&self, r: &mut Rows) {
        r.head(t!("set.task.actions"));
        r.flip(t!("set.previews"), "previews");
        if self.cfg.previews { r.switch(t!("set.glance"), t!("set.glance.sub"), self.cfg.glance, Act::Toggle("glance")); }
        r.flip(t!("set.click_min"), "click_min");
        if self.cfg.click_min { r.slide(t!("set.click_gap"), "click_gap", |v| if v < 0.005 { t!("set.off").into() } else { t!("set.dock.hide.secs", format!("{v:.2}")) }); }
        r.pick(t!("set.middle"), "middle", &[t!("set.middle.new"), t!("set.middle.close"), t!("set.none")]);
        r.note(t!("set.task.shared"));
    }

    fn indicators(&self, r: &mut Rows, dock: bool) {
        r.head(t!("set.indicators"));
        r.pick(t!("set.dot"), "dot_style", &[t!("set.dot.default"), t!("set.dot.dot"), t!("set.dot.dash"), t!("set.dot.bar"), t!("set.dot.square"), t!("set.none")]);
        r.more(t!("set.dot.alias"));
        if self.cfg.dot_style == 5 { return; }
        r.flip(t!("set.dot.accent"), "dot_accent");
        if matches!(self.cfg.dot_style, 0 | 1 | 4) {
            r.switch(t!("set.dot.many"), t!("set.dot.many.sub"), self.cfg.dot_many, Act::Toggle("dot_many"));
        }
        r.note(t!("set.dot.shared"));
        if dock {
            r.head(t!("set.dot.color"));
            let colors: Vec<_> = std::iter::once(None).chain(ACCENTS.map(Some)).collect();
            r.dots(t!("set.dot.palette"), &colors, self.cfg.dock_dot_color, Act::DotColor);
            r.more(t!("set.dot.color.alias"));
            r.dot_picker(self.cfg.dock_dot_color);
            r.slide(t!("set.dot.opacity"), "dock_dot_opacity", pc);
            r.note(t!("set.dot.color.note"));
        }
    }

    fn tab_bar(&self, r: &mut Rows) {
        if r.sec == 0 {
            r.flip(t!("set.bar.show"), "bar");
            if !self.cfg.bar { r.note(t!("set.bar.disabled")); }
            r.pick(t!("set.place"), "bar_pos", &[t!("set.top"), t!("set.bar.bottom")]);
            r.flip(t!("set.bar.hide"), "bar_autohide");
            if self.cfg.bar_autohide {
                r.pick(t!("set.dock.hide.when"), "bar_hide_when", &[t!("set.always"), t!("set.dock.hide.max"), t!("set.dock.hide.cover")]);
                r.slide(t!("set.bar.reveal"), "bar_reveal_ms", |v| format!("{v:.0} ms"));
                r.note(t!("set.bar.hide.note"));
                r.switch(t!("set.bar.sliver"), t!("set.bar.sliver.sub"), self.cfg.bar_sliver, Act::Toggle("bar_sliver"));
            }
            r.head(t!("set.user"));
            r.switch(t!("set.user.show"), t!("set.user.sub"), self.cfg.zone_of(12) < 3, Act::Toggle("user"));
            if self.cfg.zone_of(12) < 3 { r.pick(t!("set.display"), "bar_user", &[t!("set.user.both"), t!("set.user.pic"), t!("set.user.name")]); }
            r.head(t!("set.actions"));
            r.pick(t!("set.scroll"), "bar_wheel", &[t!("set.scroll.volume"), t!("set.scroll.desks"), t!("set.none")]);
            r.dropdown(t!("set.double"), "bar_dbl", &["set.none", "set.double.zoom", "set.apps", "set.double.desktop", "monitor.taskmgr"]);
            if self.cfg.in_zones("tasks") {
                r.head(t!("mod.tasks"));
                r.flip(t!("set.task_names"), "task_names");
                r.note(t!("set.tasks.note"));
                self.desktop_scope(r);
                self.task_actions(r);
                self.indicators(r, false);
            }
            return;
        }
        if r.sec == 1 {
            r.head(t!("set.bar.color"));
            r.pick(t!("set.material"), "bar_style", &[t!("set.same.dock"), t!("set.frost"), t!("set.liquid.short"), t!("set.clear"), t!("set.solid")]);
            if self.cfg.bar_style != 0 { r.slide(t!("set.tint"), "bar_alpha", pc); }
            r.pick(t!("set.ink"), "bar_ink", &[t!("set.auto"), t!("set.light"), t!("set.dark")]);
            r.pick(t!("set.bar.max"), "bar_max", &[t!("set.bar.max.same"), t!("set.bar.max.darker"), t!("set.bar.max.window"), t!("set.black")]);
            if self.cfg.bar_max != 0 { r.switch(t!("set.bar.max.any"), t!("set.bar.max.any.sub"), self.cfg.bar_max_any, Act::Toggle("bar_max_any")); }
            r.note(t!("set.ink.note"));
            r.head(t!("set.shape"));
            r.flip(t!("set.islands"), "float_islands");
            r.pick(t!("set.pills"), "bar_pill", &[t!("set.pills.off"), t!("set.pills.zone"), t!("set.pills.module")]);
            r.flip(t!("set.bold"), "bar_bold");
            r.slide(t!("set.height"), "bar_h", px);
            r.slide(t!("set.width"), "bar_w", |v| format!("{v:.0}%"));
            r.slide(t!("set.float"), "bar_gap", px);
            r.slide(t!("set.radius"), "bar_radius", px);
            r.slide(t!("set.text.size"), "bar_font", px);
            r.slide(t!("set.icon.size"), "bar_icon", px);
            return;
        }
        if r.sec == 2 {
            r.head(t!("set.modules"));
            self.board(r);
            r.note(t!("set.modules.note"));
            return;
        }
        if r.sec == 3 {
            r.seen(t!("set.clock"), "");
            let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
            let focused = r.focus == Some(CLOCK_FORMAT);
            let value = r.draft.filter(|_| focused).unwrap_or(&self.cfg.clock);
            let format = value.trim();
            let base = format.replace(":ss", "").replace(" {lunar}", "");
            let fs = crate::lang::CLOCKS.map(tr);
            r.tiles(3, &fs.map(|f| fmt_time(f, &t)), fs.iter().position(|f| base == *f), |i| Act::ClockFmt(fs[i]));
            r.shut();
            r.field(t!("set.clock.custom"), value, focused, Act::PlugFocus(CLOCK_FORMAT.into()));
            r.info(t!("set.clock.preview"), &fmt_time(if format.is_empty() { &self.cfg.clock } else { format }, &t), None);
            r.note(t!("set.clock.help"));
            // 非标准秒位（如“ss 秒”）只能在格式框里修改，避免开关误改用户的分隔符。
            if self.cfg.clock.contains("mm") && !self.cfg.clock.replace("mm:ss", "").contains('s') {
                r.switch(t!("set.secs"), t!("set.secs.sub"), self.cfg.secs(), Act::Toggle("secs"));
            }
            r.switch(t!("set.clock_lunar"), "", self.cfg.clock_lunar(), Act::Toggle("clock_lunar"));
            r.note(t!("set.time.note"));
            return;
        }
        r.head(t!("tab.icons"));
        r.pick(t!("set.logo"), "logo", &[t!("set.logo.window"), t!("set.logo.ring"), t!("set.logo.lines"), t!("set.logo.star"), t!("set.logo.dots"), t!("set.logo.circle")]);
        r.flip(t!("set.pinyin.icon"), "pinyin_icon");
        r.flip(t!("set.battery"), "st_battery");
        if self.cfg.st_battery {
            r.flip(t!("set.battery.percent"), "st_percent");
            if self.cfg.st_percent {
                r.pick(t!("set.battery.percent.position"), "st_percent_pos", &[t!("set.battery.percent.inside"), t!("set.battery.percent.outside")]);
            }
        }
        r.flip(t!("set.net"), "st_net");
        r.flip(t!("set.volume"), "st_volume");
        r.flip(t!("tab.control"), "st_control");
        r.head(t!("set.tray"));
        r.switch(t!("set.tray.drag"), t!("set.tray.drag.sub"), self.cfg.tray_drag, Act::Toggle("tray_drag"));
        let ic = tray::snap(|_| true);
        let (show, rest) = self.cfg.tray_split(&ic);
        let mut all = [show.clone(), rest].concat();
        all.sort();
        for &n in &all {
            let i = &ic[n];
            let y = r.y;
            r.switch(&format!("        {}", tray::label(i, &ic)), "", show.contains(&n), Act::TrayKeep(self.cfg.tray_key(i, &ic), !show.contains(&n)));
            if let Some(b) = self.tray_pic(i) { r.g.image(&b, R::new(r.x(), y + 10.0, 18.0, 18.0), 1.0); }
        }
        r.slide(t!("set.tray.max"), "tray_max", px);
        if !self.cfg.trays.is_empty() || !self.cfg.tray_order.is_empty() { let fg = r.g.fg(); r.btns(vec![(t!("set.tray.reset"), fg, Act::TrayAuto)]); }
        r.note(t!("set.tray.note"));
        if !self.cfg.trays.is_empty() { r.note(t!("set.tray.kept")); }
        if all.iter().any(|&n| tray::twin(&ic[n], &ic)) { r.note(t!("set.tray.twin")); }
    }

    /// 模块位置：左、中、右、隐藏各一排，按住拖到哪就放哪，点一下出菜单
    fn board(&self, r: &mut Rows) {
        let g = r.g;
        r.row();
        let (x, y) = (r.x() + BOARD_X, r.y);
        let b = Board::new(&self.cfg.zones, &mod_widths(g), r.e() - x, r.carry.filter(|c| c.held()).and_then(|c| mod_of(&c.key)));
        let area = R::new(r.cx, y - 18.0, r.w, b.h + 36.0);
        for (z, (t, line)) in ZONES.into_iter().zip(&b.rows).enumerate() {
            let top = y + line.y;
            if z > 0 { g.fill(R::new(r.x(), top - 0.5, r.e() - r.x(), 0.7), 0.0, g.line()); }
            g.text(tr(t), R::new(r.x(), top + 9.0, BOARD_X - 8.0, CHIP), LABEL_SIZE, false, Al::L, g.fg2());
            if b.at.iter().all(|a| a.1 != z) { g.text(t!("set.zone.empty"), R::new(x, top + 9.0, 300.0, CHIP), 12.0, false, Al::L, C { a: 0.6 * g.fg2().a, ..g.fg2() }); }
        }
        let held = r.carry.and_then(|c| Some((mod_of(&c.key)?, c)));
        // 拿着的最后画，压在别的上面
        for (m, _, q) in b.at.iter().filter(|a| held.is_none_or(|h| h.0 != a.0)).chain(b.at.iter().filter(|a| held.is_some_and(|h| h.0 == a.0))) {
            let name = &crate::config::mod_name(*m);
            let mut p = R { x: x + q.x, y: y + q.y, ..*q };
            r.seen_in(p, name, &ZONES.map(tr).join(" "));
            let mut up = 0.0;
            if !g.dry.get() {
                // 拿着的也要记下新位置，放下后才不会从老地方再滑一次
                let go = |k: &str, to: f32| self.glide.at_in(&format!("模块{k}{m}"), to, area);
                (p.x, p.y) = (x + go("横", q.x), y + go("竖", q.y));
                if let Some((_, c)) = held.filter(|h| h.0 == *m) {
                    let slot = R { x: x + q.x, y: y + q.y, ..*q };
                    c.see(y, R::new(x, y, r.e() - x, b.h));
                    let want = c.want(slot);
                    (p.x, p.y) = c.xy((rubber(want.0, x, r.e() - q.w), rubber(want.1, y, y + b.h - q.h)), (slot.x, slot.y));
                    up = c.lift();
                    self.glide.mark(area);
                }
            }
            let rad = CHIP / 2.0;
            g.fill(p, rad, g.track());
            g.lifted(p, rad, up);
            if up == 0.0 && r.carry.is_none() && r.over(p) { g.fill(p, rad, g.hover()); }
            g.text(name, p, 12.5, false, Al::C, if self.cfg.zone_of(*m) < 3 || up > 0.0 { g.fg() } else { g.fg2() });
            r.hit(p, Act::ModGrip(*m));
        }
        r.y = y + b.h;
    }
    /// 拖着模块：照它现在的位置，排到该去的地方
    pub fn mod_drag(&mut self, m: u8) {
        let Some(p) = &mut self.pop else { return };
        let (now, Some(c)) = (p.mouse, &mut p.carry) else { return };
        c.nudge(now);
        // 手抖几个像素算点击
        if p.base.w == 0.0 && (now.0 - p.base.x).abs().max((now.1 - p.base.y).abs()) < 4.0 { return; }
        p.base.w = 1.0;
        let Some((_, area)) = c.seat() else { return };
        let ws = mod_widths(&self.g);
        let b = Board::new(&self.cfg.zones, &ws, area.w, Some(m));
        let Some(q) = b.at.iter().find(|a| a.0 == m).map(|a| a.2) else { return };
        let to = c.want(R { x: area.x + q.x, y: area.y + q.y, ..q });
        let (z, n) = Board::drop(&self.cfg.zones, &ws, area.w, m, (to.0 - area.x, to.1 - area.y + CHIP / 2.0));
        let old = self.cfg.zones.clone();
        self.cfg.place_at(m, z, n);
        if old != self.cfg.zones { self.draw_bars(); }
    }
    fn mod_apply(&mut self) {
        let c = self.cfg.clone();
        self.apply(&c);
        // 时间、插件刚放上顶栏时要重新安排刷新
        self.timer(T_CLOCK, 10);
    }
    /// 松手。没拖动过就是点了一下：出菜单选位置
    pub fn mod_drop(&mut self, m: u8, x: i32, y: i32) {
        let Some(p) = &self.pop else { return };
        if p.base.w > 0.0 { return self.mod_apply(); }
        let at = At::Point((p.surf.x + x - self.screen.left) as f32 / self.scale, (p.surf.y + y - self.screen.top) as f32 / self.scale);
        let z = self.cfg.zone_of(m);
        let v = ZONES.iter().enumerate().map(|(k, t)| mi(tr(t), Act::Place(m, k)).check(k == z)).collect();
        self.draw_pop();
        // 设置窗口正换在 pop 里：先换回去，菜单按普通弹出菜单打开
        self.in_prefs(|a| a.open(Kind::Menu(v), at));
    }

    fn tab_panel(&self, r: &mut Rows) {
        r.head(t!("tab.panels"));
        r.pick(t!("set.material"), "panel_style", &[t!("set.same.dock"), t!("set.frost"), t!("set.liquid.short"), t!("set.clear"), t!("set.solid")]);
        if self.cfg.panel_style != 0 { r.slide(t!("set.tint"), "panel_alpha", pc); }
        r.slide(t!("set.radius"), "panel_radius", auto_px);
        r.note(t!("set.panels.note"));
        r.more(t!("set.panels"));
        r.more(t!("intro.panels"));
    }

    fn tab_apps(&self, r: &mut Rows) {
        if r.sec == 0 {
            r.head(t!("set.apps.open"));
            self.apps_key(r);
            r.head(t!("set.apps.view"));
            r.seen(t!("set.apps.view"), &crate::launcher::VIEWS.map(tr).join(" "));
            r.tiles(4, &crate::launcher::VIEWS.map(|v| tr(v).to_string()), Some(self.cfg.apps_view as usize), |i| Act::Pick("apps_view", i as u8));
            r.dropdown(t!("set.apps.files"), "apps_files", &["set.off", "set.auto", "set.apps.everything", "set.apps.windows"]);
            if self.cfg.apps_files != 0 { r.note(t!("set.apps.files.note")); }
            r.shut();
            r.note(t!("set.apps.switch"));
            if self.cfg.apps_view == 3 || !self.cfg.hotkey_of(":apps:3").is_empty() { r.pick(t!("set.apps.start"), "start_pins", &[t!("set.apps.start.dock"), t!("set.apps.start.menu")]); }
            r.pick(t!("set.apps.fx"), "apps_fx", &[t!("set.fx.zoom"), t!("set.fx.lift"), t!("set.fx.bounce"), t!("set.fx.light")]);
            r.pick(t!("set.material"), "apps_style", &[t!("set.same.panel"), t!("set.frost"), t!("set.liquid.short"), t!("set.clear"), t!("set.solid")]);
            if self.cfg.apps_style != 0 { r.slide(t!("set.tint"), "apps_alpha", pc); }
            if self.cfg.apps_view != 2 { r.dropdown(t!("set.apps.pos"), "apps_pos", &crate::launcher::POSITIONS); }
            if self.cfg.apps_view != 2 { r.slide(t!("set.radius"), "apps_radius", auto_px); }
            if matches!(self.cfg.apps_view, 0 | 1) {
                r.slide(t!("set.width"), "apps_w", px);
                r.slide(t!("set.height"), "apps_h", px);
            }
            if matches!(self.cfg.apps_view, 0 | 2) {
                r.slide(t!("set.icon.size"), "apps_icon", px);
                r.flip(t!("set.apps.names"), "apps_names");
            }
            return;
        }
        r.dropdown(t!("set.apps.tab"), "apps_tab", &crate::launcher::TABS);
        r.head(t!("set.apps.folders"));
        r.pick(t!("set.apps.group_view"), "apps_group_view", &[t!("group.view.short.folder"), t!("group.view.short.list")]);
        if self.cfg.apps_group_view == 0 {
            r.slide(t!("set.icon.size"), "group_icon", px);
            r.slide(t!("set.icon.gap"), "group_gap", px);
            r.slide(t!("set.radius"), "group_radius", pc);
            r.slide(t!("set.group.alpha"), "group_alpha", pc);
            self.folder_preview(r);
        }
        r.head(t!("set.sec.content"));
        r.flip(t!("set.apps.tools"), "apps_tools");
        r.flip(t!("set.apps.junk"), "apps_junk");
        if !self.cfg.hidden.is_empty() { let fg = r.g.fg(); r.btns(vec![(&t!("set.apps.unhide", self.cfg.hidden.len()), fg, Act::AppsUnhide)]); }
        r.note(t!("set.apps.note"));
        r.head(t!("set.apps.custom"));
        for path in &self.cfg.custom_apps {
            r.row();
            let file = crate::launcher::Item::file(path);
            r.seen(&file.name, path);
            let w = (r.e() - r.x() - 108.).max(0.);
            r.g.text(&file.name, R::new(r.x(), r.y + 3., w, 21.), LABEL_SIZE, false, Al::L, r.g.fg());
            r.g.text(path, R::new(r.x(), r.y + 24., w, 17.), 11., false, Al::L, r.g.fg2());
            r.btn(R::new(r.e() - 96., r.y + 9., 96., 27.), t!("set.apps.remove"), r.g.fg(), Act::RemoveApp(path.clone()));
            r.y += 46.;
        }
        r.btns(vec![(t!("set.apps.add"), r.g.fg(), Act::AddApps)]);
    }

    /// 文件夹展开面板的实时效果预览：拖动图标大小、间距、圆角、背景透明度滑块时逐帧同步展示
    fn folder_preview(&self, r: &mut Rows) {
        r.row();
        r.seen(t!("set.group.preview"), "");
        let g = r.g;
        let top_y = r.y;
        let left = r.x();
        let width = r.e() - left;
        let box_h = 204.0;
        let total_h = box_h + 44.0;
        if !g.dry.get() && top_y < r.bot && top_y + total_h > r.top {
            let meta = format!("{:.0}px · {:.0}px · {:.0}% · {:.0}%", self.cfg.group_icon, self.cfg.group_gap, self.cfg.group_radius * 100.0, self.cfg.group_alpha * 100.0);
            g.text(t!("set.group.preview"), R::new(left, top_y + 6.0, 200.0, 22.0), 12.5, false, Al::L, g.fg2());
            g.text(&meta, R::new(left + 120.0, top_y + 6.0, width - 120.0, 22.0), 11.5, false, Al::R, g.fg2());

            let b = R::new(left, top_y + 32.0, width, box_h);
            // 柔和桌面背景底纹，方便直观看清背景透明度变化
            if g.dark {
                g.wash(b, 12.0, &[0x182548, 0x243A73, 0x3B4C86, 0x263159].map(|c| rgba(c, 1.0)));
            } else {
                g.wash(b, 12.0, &[0x7AAAF4, 0x9AC5F8, 0xC6DEF9, 0xE7C9EC].map(|c| rgba(c, 1.0)));
            }
            g.clip(Some(b));
            g.circle(b.x + b.w * 0.20, b.y + b.h * 0.28, 52.0, rgba(0xFF9EC4, if g.dark { 0.28 } else { 0.48 }));
            g.circle(b.x + b.w * 0.80, b.y + b.h * 0.72, 58.0, rgba(0x7FE3D6, if g.dark { 0.24 } else { 0.50 }));
            g.circle(b.x + b.w * 0.52, b.y + b.h * 0.88, 44.0, rgba(0xFFD68A, if g.dark { 0.22 } else { 0.44 }));

            // 按比例模拟 draw_folder_overlay 的真实展开面板效果
            let scale = 0.68f32;
            let fic = self.cfg.group_icon * scale;
            let gap = self.cfg.group_gap * scale;
            let ga = self.cfg.group_alpha;
            let crad = self.cfg.group_radius * 28.0 * scale;

            let samples: [(&str, u32, u32); 5] = [
                ("AI", 0xE99A, 0x7A5AF8),
                ("Chat", 0xE8BD, 0x30B94D),
                ("Web", 0xE774, 0x0A84FF),
                ("Code", 0xE943, 0x5E5CE6),
                ("Media", 0xE8B2, 0xFF375F),
            ];
            let show_names = self.cfg.apps_names;
            let cell_w = (fic + if show_names { 24.0 } else { 12.0 }).max(46.0);
            let cell_h = if show_names { fic + 28.0 } else { fic + 14.0 };
            let max_cw = (b.w - 32.0).max(200.0);
            let max_cols = (((max_cw - 28.0) + gap) / (cell_w + gap)).floor().clamp(2.0, 5.0) as usize;
            let fcols = samples.len().min(max_cols);
            let grid_w = fcols as f32 * cell_w + fcols.saturating_sub(1) as f32 * gap;
            let cw_card = (grid_w + 30.0).clamp(220.0f32.min(max_cw), max_cw);
            let rows_n = samples.len().div_ceil(fcols).min(2);
            let head_h = 34.0;
            let content_h = rows_n as f32 * cell_h + rows_n.saturating_sub(1) as f32 * gap + 14.0;
            let ch_card = (head_h + content_h + 10.0).clamp(112.0, b.h - 20.0);
            let card = R::new(b.x + (b.w - cw_card) / 2.0, b.y + (b.h - ch_card) / 2.0, cw_card, ch_card);

            if ga > 0.005 {
                let fill_c = if g.dark { rgba(0x28282E, ga * 0.94) } else { rgba(0xFFFFFF, ga * 0.94) };
                g.fill(card, crad, fill_c);
                let inner_c = if g.dark { rgba(0xFFFFFF, 0.14 * ga.max(0.25)) } else { rgba(0xFFFFFF, 0.65 * ga.max(0.25)) };
                let outer_c = if g.dark { rgba(0xFFFFFF, 0.10 * ga.max(0.25)) } else { rgba(0x000000, 0.06 * ga.max(0.25)) };
                g.stroke(card.inset(0.5), (crad - 0.5).max(0.0), inner_c, 0.8);
                g.stroke(card.inset(-0.4), crad + 0.4, outer_c, 0.7);
            }

            // 预览卡片顶栏
            let gname = self.cfg.groups.first().map(|x| x.name.as_str()).unwrap_or("AI");
            let tw = g.width(gname, 12.0, true).min(card.w * 0.45);
            g.text(gname, R::new(card.x + 14.0, card.y + 6.0, tw + 2.0, 22.0), 12.0, true, Al::L, g.fg());
            g.text("5", R::new(card.x + 14.0 + tw + 6.0, card.y + 7.0, 18.0, 20.0), 10.0, false, Al::L, g.fg2());
            for (idx, glyph) in [(0, 0xE711), (1, 0xE712), (2, 0xE8CB), (3, 0xE710)] {
                g.glyph(glyph, R::new(card.x + card.w - 28.0 - idx as f32 * 20.0, card.y + 8.0, 18.0, 18.0), 9.0, g.fg2());
            }
            g.fill(R::new(card.x + 12.0, card.y + head_h, card.w - 24.0, 0.6), 0.0, g.line());

            // 预览卡片内图标网格
            let body = R::new(card.x + 8.0, card.y + head_h + 4.0, card.w - 16.0, (card.h - head_h - 10.0).max(20.0));
            g.clip(Some(body));
            let gx0 = body.x + ((body.w - grid_w) / 2.0).max(0.0);
            let gy0 = body.y + 4.0;
            for (i, (label, glyph, tint)) in samples.iter().enumerate() {
                let rx = gx0 + (i % fcols) as f32 * (cell_w + gap);
                let ry = gy0 + (i / fcols) as f32 * (cell_h + gap);
                let iq = R::new(rx + (cell_w - fic) / 2.0, ry + 4.0, fic, fic);
                let irad = (fic * 0.24).min(14.0);
                g.fill(iq, irad, rgba(*tint, 1.0));
                g.fill(R::new(iq.x, iq.y, iq.w, iq.h * 0.48), irad, rgba(0xFFFFFF, 0.14));
                g.glyph(*glyph, iq, (fic * 0.46).max(11.0), rgba(0xFFFFFF, 1.0));
                if show_names {
                    g.text(label, R::new(rx + 2.0, ry + fic + 8.0, cell_w - 4.0, 16.0), 9.5, false, Al::C, g.fg());
                }
            }
            g.clip(None);
            g.clip(None);
            g.stroke(b.inset(0.5), 12.0, g.line(), 0.8);
        }
        r.y += total_h;
    }

    fn tab_note(&self, r: &mut Rows) {
        if r.sec == 1 {
            r.head(t!("set.calendar"));
            r.switch(t!("set.lunar"), t!("set.lunar.sub"), self.cfg.lunar, Act::Toggle("lunar"));
            r.switch(t!("set.cal_show"), t!("set.cal_show.sub"), self.cfg.cal_show, Act::Toggle("cal_show"));
            r.flip(t!("set.week_sun"), "week_sun");
            r.flip(t!("set.cal.badges"), "cal_badges");
            if self.cfg.cal_badges {
                let sources = crate::caldav::sources();
                let source = sources.iter().find(|s| s.enabled && s.id == self.cfg.badge_source);
                if sources.iter().any(|s| s.enabled) {
                    r.choice_row(t!("set.cal.source"), source.map_or(t!("set.cal.choose"), |s| s.name.as_str()), source.is_some(), Act::BadgeMenu);
                }
                r.note(t!("set.cal.badges.sub"));
            }
            r.head(t!("cal.sec"));
            self.calendar_list(r);
            r.note(t!("cal.foot"));
            return;
        }
        r.head(t!("notes.title"));
        r.pick(t!("set.notes.position"), "notes_pos", &[t!("set.right.side"), t!("set.left.side"), t!("set.notes.follow")]);
        r.note(t!("set.notes.note"));
        r.head(t!("set.banner"));
        r.flip(t!("set.toasts"), "own_toasts");
        r.flip(t!("set.dnd"), "dnd");
        r.pick(t!("set.position"), "toast_pos", &[t!("set.corner.rt"), t!("set.corner.ct"), t!("set.corner.lt"), t!("set.corner.rb")]);
        r.slide(t!("set.toast.secs"), "toast_secs", |v| t!("set.seconds", format!("{v:.0}")));
        if !notify::allowed() { r.note(t!("set.notes.allow")); }
        r.head(t!("set.chat"));
        r.note(t!("set.chat.qq"));
        r.switch(t!("set.chat.feishu"), t!("set.chat.preview"), self.cfg.preview_feishu, Act::Toggle("preview_feishu"));
        r.switch(t!("set.chat.dingtalk"), t!("set.chat.preview"), self.cfg.preview_dingtalk, Act::Toggle("preview_dingtalk"));
        r.switch(t!("set.chat.flash"), t!("set.chat.sub"), self.cfg.tray_notes, Act::Toggle("tray_notes"));
        r.switch(t!("set.chat.blink"), t!("set.chat.blink.sub"), self.cfg.tray_blink, Act::Toggle("tray_blink"));
    }

    /// 多显示器：每块屏各自开关顶栏、Dock
    fn sec_screens(&self, r: &mut Rows) {
        let all = crate::view::displays();
        if all.len() < 2 { return; }
        let c = &self.cfg;
        for (n, i) in all.iter().enumerate() {
            let (n, w, h) = (n + 1, i.rect.right - i.rect.left, i.rect.bottom - i.rect.top);
            let (top, dock) = if i.primary { (t!("set.screen.bar.main", n, w, h), t!("set.screen.dock.main", n, w, h)) } else { (t!("set.screen.bar", n, w, h), t!("set.screen.dock", n, w, h)) };
            let (b, d) = c.on_screen(&i.id);
            r.switch(&top, "", c.bar && b, Act::Screen(i.id.clone(), false));
            r.switch(&dock, "", c.dock && d, Act::Screen(i.id.clone(), true));
        }
        let names: Vec<String> = std::iter::once(t!("set.screen.main").to_string()).chain((1..=all.len()).map(|n| t!("set.screen.n", n))).collect();
        let cur = if c.home.is_empty() { Some(0) } else { all.iter().position(|i| i.id == c.home).map(|i| i + 1) };
        r.seg(t!("set.screen.home"), r.l(), &names.iter().map(String::as_str).collect::<Vec<_>>(), cur, |k| Act::Home(k.checked_sub(1).map(|k| all[k].id.clone()).unwrap_or_default()));
        if c.tray_host && self.plugins.has_slots() {
            let mut options: Vec<_> = names.iter().map(String::as_str).collect();
            options[0] = t!("set.screen.all");
            let current = if c.slot_screen.is_empty() { Some(0) } else { all.iter().position(|v| v.id == c.slot_screen).map(|i| i + 1) };
            r.seg(t!("set.screen.slot"), r.l(), &options, current, |i| Act::Pick("slot_screen", i as u8));
            r.note(t!("set.screen.slot.note"));
        }
        r.switch(t!("set.screen.wins"), t!("set.screen.wins.sub"), c.wins_here, Act::Toggle("wins_here"));
        if c.wins_here { r.switch(t!("set.screen.jump"), t!("set.screen.jump.sub"), c.wins_jump, Act::Toggle("wins_jump")); }
        r.note(t!("set.screen.note"));
    }

    fn tab_sys(&self, r: &mut Rows) {
        match r.sec {
            1 => return self.sec_update(r),
            2 => return self.sec_anim(r),
            3 => return self.sec_backup(r),
            4 => return self.sec_screens(r),
            _ => {}
        }
        r.head(t!("set.lang"));
        r.dropdown(t!("set.lang.pick"), "lang", &crate::lang::OPTIONS);
        r.switch(t!("set.mac.names"), t!("set.mac.names.sub"), self.cfg.plugins.iter().any(|id| id == plugin::MAC_NAMES), Act::Plug(plugin::MAC_NAMES.into()));
        r.head(t!("tab.system"));
        r.flip(t!("set.taskbar"), "hide_taskbar");
        r.switch(t!("set.desk.dbl"), t!("set.desk.dbl.sub"), self.cfg.desk_dbl, Act::Toggle("desk_dbl"));
        if self.cfg.desk_dbl {
            r.switch(t!("set.desk.remember"), t!("set.desk.remember.sub"), self.cfg.desk_remember, Act::Toggle("desk_remember"));
        }
        r.flip(t!("set.tray.host"), "tray_host");
        r.switch(t!("set.admin"), t!("set.admin.sub"), self.cfg.admin, Act::Toggle("admin"));
        if self.cfg.admin && crate::admin::stale() {
            r.note(t!("set.admin.old"));
            let (fg, me) = (r.g.fg(), std::env::current_exe().unwrap_or_default().to_string_lossy().to_string());
            r.btns(vec![(t!("set.admin.update"), fg, Act::Launch(me, "--admin-update".into()))]);
        }
        if !self.cfg.admin && crate::admin::installed() {
            let (fg, me) = (r.g.fg(), std::env::current_exe().unwrap_or_default().to_string_lossy().to_string());
            r.btns(vec![(t!("set.admin.drop"), fg, Act::Launch(me, "--admin-remove".into()))]);
        }
        r.switch(t!("set.autostart"), t!("help.login"), crate::autostart::on(), Act::Toggle("autostart"));
        r.head(t!("monitor.taskmgr"));
        let mut buttons = vec![(t!("set.manager.choose"), r.g.fg(), Act::PickManager)];
        if !self.cfg.task_manager.is_empty() {
            buttons.push((t!("set.reset"), r.g.fg(), Act::ResetManager));
        }
        r.btns(buttons);
        r.note(if self.cfg.task_manager.is_empty() { t!("set.manager.default") } else { &self.cfg.task_manager });
        r.btns(vec![(t!("menu.quit"), rgba(0xFF3B30, 1.0), Act::Quit)]);
        r.note(&t!("set.ram", crate::plugin::private_bytes() >> 20));
    }

    fn sec_backup(&self, r: &mut Rows) {
        r.head(t!("set.config"));
        let fg = r.g.fg();
        let ini = dir().join("config.ini").to_string_lossy().to_string();
        r.btns(vec![(t!("set.config.edit"), fg, Act::Launch("notepad.exe".into(), format!("\"{ini}\""))), (t!("set.reload"), fg, Act::Reload)]);
        r.btns(vec![(t!("set.backup.save"), fg, Act::Backup(true)), (t!("set.backup.load"), fg, Act::Backup(false))]);
        r.note(t!("set.backup.note"));
        r.note(t!("set.backup.care"));
        self.dav_rows(r);
        let last = crate::backup::LAST.lock().unwrap().clone();
        if !last.is_empty() { r.note(&last); }
    }

    /// 备份到 WebDAV
    fn dav_rows(&self, r: &mut Rows) {
        use crate::dav;
        r.head("WebDAV");
        let (s, fg, red) = (dav::state(), r.g.fg(), rgba(0xFF3B30, 1.0));
        let mask = "•".repeat(s.acc.pass.chars().count());
        for (t, k, v) in [(t!("set.dav.url"), dav::URL, &s.acc.url), (t!("set.dav.user"), dav::USER, &s.acc.user), (t!("set.dav.pass"), dav::PASS, &mask)] {
            let on = r.focus == Some(k);
            r.field(t, v, on, Act::PlugFocus(k.into()));
        }
        if !s.busy.is_empty() { r.note(tr(s.busy)); }
        else if s.ask {
            r.note(t!("set.dav.sure"));
            r.note(t!("set.dav.sure2"));
            r.btns(vec![(t!("set.dav.yes"), red, Act::Dav(2)), (t!("set.dav.no"), fg, Act::Dav(3))]);
        } else if !s.acc.url.trim().is_empty() {
            r.btns(vec![(t!("set.dav.up"), fg, Act::Dav(0)), (t!("set.dav.down"), fg, Act::Dav(1))]);
        }
        r.note(t!("set.dav.note"));
        r.note(t!("set.dav.note2"));
    }

    /// 「通知与日历 → 日历」里的日历来源：列表或某个来源的编辑
    fn calendar_list(&self, r: &mut Rows) {
        let g = r.g;
        let fg = g.fg();
        let sources = crate::caldav::sources();
        let (err, _) = crate::caldav::status();
        if !r.cal_src.is_empty() && sources.iter().any(|s| s.id == r.cal_src) { return self.calendar_edit(r); }
        if sources.is_empty() {
            let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 132.0);
            r.seen_in(q, t!("cal.empty"), t!("cal.foot"));
            g.text(t!("cal.empty"), R::new(q.x + 12.0, q.y + 26.0, q.w - 24.0, 40.0), LABEL_SIZE, false, Al::C, g.fg2());
            r.hit(q, Act::CalSource(3, String::new()));
            r.y += q.h + 8.0;
        }
        for src in &sources {
            let kind = if src.kind == "caldav" { t!("cal.kind.caldav") } else { t!("cal.kind.ics") };
            let sub = if src.account.is_empty() { format!("{kind} · {}", t!("cal.noaccount")) } else { format!("{kind} · {}", src.account) };
            r.row();
            r.seen(&src.name, &sub);
            let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 56.0);
            if r.over(q) { g.fill(q.inset(3.0), 9.0, g.hover()); }
            let b = R::new(r.x() + 2.0, r.y + 11.0, 34.0, 34.0);
            g.fill(b, 9.0, rgba(if src.kind == "caldav" { 0xFF9500 } else { 0x0A84FF }, 0.18));
            g.glyph(if src.kind == "caldav" { 0xE787 } else { 0xE774 }, b, 15.0, rgba(if src.kind == "caldav" { 0xFF9500 } else { 0x0A84FF }, 1.0));
            g.text(&src.name, R::new(b.x + 46.0, r.y + 7.0, r.w - 220.0, 22.0), GROUP_TITLE, true, Al::L, fg);
            g.text(&sub, R::new(b.x + 46.0, r.y + 28.0, r.w - 220.0, 18.0), 11.0, false, Al::L, g.fg2());
            let sw = R::new(r.e() - 42.0, r.y + 56.0 / 2.0 - 10.5, 40.0, 21.0);
            // 动画键用来源 id：同名来源各自独立，不会互相打架导致页面反复重绘
            let k = r.go(&src.id, "开关", src.enabled as u8 as f32);
            g.fill(sw, 10.5, mix(g.track(), g.accent, k));
            g.knob(R::new(sw.x + 2.0 + 13.0 * k, sw.y + 2.0, 23.0, 17.0));
            r.hit(R::new(q.x, q.y, q.w - 52.0, q.h), Act::CalSource(6, src.id.clone()));
            r.hit(sw, Act::CalSource(5, src.id.clone()));
            r.y += q.h;
            let error = crate::caldav::source_error(&src.id);
            if !error.is_empty() { r.note(&format!("{}: {error}", t!("cal.failed"))); }
        }
        r.end();
        // 添加：主按钮 CalDAV，旁边一个轻量的 ICS 订阅入口
        let bw = g.width(t!("cal.add.caldav"), 12.5, false) + 46.0;
        let b = R::new(r.cx + 18.0, r.y + 6.0, bw, 32.0);
        g.fill(b, 16.0, g.accent);
        if r.over(b) { g.fill(b, 16.0, rgba(0xFFFFFF, 0.10)); }
        g.glyph(0xE710, R::new(b.x + 12.0, b.y, 16.0, b.h), 11.0, rgba(0xFFFFFF, 1.0));
        g.text(t!("cal.add.caldav"), R::new(b.x + 30.0, b.y, b.w - 42.0, b.h), 12.5, true, Al::L, rgba(0xFFFFFF, 1.0));
        r.seen(t!("cal.add.caldav"), t!("cal.add.ics"));
        r.hit(b, Act::CalSource(3, String::new()));
        let t = t!("cal.add.ics");
        let w = g.width(t, 12.5, false) + 28.0;
        let b2 = R::new(b.x + b.w + 8.0, b.y, w, 32.0);
        if r.over(b2) { g.fill(b2, 16.0, g.hover()); }
        g.text(t, b2, 12.5, false, Al::C, fg);
        r.hit(b2, Act::CalSource(4, String::new()));
        r.y += 46.0;
        if !err.is_empty() { r.note(&err); }
    }
    /// 单个日历来源的编辑（在日历小节内展开）
    fn calendar_edit(&self, r: &mut Rows) {
        let g = r.g;
        let fg = g.fg();
        let sources = crate::caldav::sources();
        let (err, _) = crate::caldav::status();
        let Some(src) = sources.into_iter().find(|s| s.id == r.cal_src) else {
            r.note(t!("cal.empty"));
            return;
        };
        let cur_focus = r.focus.map(str::to_string);
        let cur_draft = r.draft.map(str::to_string);
        let open = |field: &str| cur_focus.as_deref().and_then(cal_target).is_some_and(|(id, f)| id == src.id && f == field);
        let val = |field: &str| -> String {
            if open(field) {
                return cur_draft.clone().unwrap_or_default();
            }
            cal_value(&src.id, field)
        };
        let back = R::new(r.cx + 18.0, r.y, 74.0, 28.0);
        if r.over(back) { g.fill(back, 8.0, g.hover()); }
        g.glyph(0xE72B, R::new(back.x + 4.0, back.y, 16.0, back.h), 11.0, g.accent);
        g.text(t!("cal.back"), R::new(back.x + 24.0, back.y, back.w - 24.0, back.h), 12.5, true, Al::L, g.accent);
        r.hit(back, Act::CalSource(7, String::new()));
        let title = if src.kind == "caldav" { t!("cal.kind.caldav") } else { t!("cal.kind.ics") };
        g.text(title, R::new(back.x + back.w + 4.0, back.y, 180.0, back.h), 12.5, false, Al::L, g.fg2());
        r.y += 40.0;
        r.head(t!("cal.sec"));
        let key = |field: &str| cal_key(&src.id, field);
        r.field(t!("cal.name"), &val("name"), open("name"), Act::PlugFocus(key("name")));
        r.field(if src.kind == "caldav" { t!("cal.url.caldav") } else { t!("cal.url.ics") }, &val("url"), open("url"), Act::PlugFocus(key("url")));
        let auth = r.auth || src.kind == "caldav";
        if src.kind == "caldav" || auth {
            r.field(t!("cal.account"), &val("account"), open("account"), Act::PlugFocus(key("account")));
            // 密码框始终只画圆点：聚焦编辑时按草稿里真实密码的长度画，草稿本身仍是明文供保存用
            let focused = open("pass");
            let shown = if focused { "•".repeat(val("pass").chars().count()) } else if crate::caldav::has_credential(&src.id) { "•".repeat(8) } else { String::new() };
            let label = if src.kind == "caldav" { t!("cal.pass") } else { t!("cal.pass.optional") };
            r.field(label, &shown, focused, Act::PlugFocus(key("pass")));
        }
        r.note(if src.kind == "caldav" { t!("cal.note.caldav") } else { t!("cal.note.ics") });
        let error = crate::caldav::source_error(&src.id);
        if !error.is_empty() { r.note(&format!("{}: {error}", t!("cal.failed"))); }
        r.end();
        r.switch(t!("cal.enabled"), "", src.enabled, Act::CalSource(5, src.id.clone()));
        r.end();
        let red = rgba(0xFF3B30, 1.0);
        let bw = 84.0;
        let left = r.cx + 18.0;
        let right = r.cx + r.w - 18.0;
        r.btn(R::new(left, r.y + 4.0, bw, 30.0), t!("cal.delete"), red, Act::CalSource(2, src.id.clone()));
        if src.kind == "ics" && !auth {
            let t = t!("cal.auth");
            let w = g.width(t, 12.5, false) + 32.0;
            r.btn(R::new(right - bw - 8.0 - w, r.y + 4.0, w, 30.0), t, fg, Act::CalSource(9, src.id.clone()));
        }
        r.btn(R::new(right - bw, r.y + 4.0, bw, 30.0), t!("cal.sync"), fg, Act::CalSource(1, src.id.clone()));
        r.y += 44.0;
        if !err.is_empty() { r.note(&err); }
    }

    fn sec_anim(&self, r: &mut Rows) {
        self.guide_demo(r, self.cfg.o);
        r.switch(t!("set.panelfx"), t!("set.panelfx.sub"), self.cfg.panel_fx, Act::Toggle("panel_fx"));
        r.switch(t!("set.slide"), t!("set.slide.sub"), self.cfg.slide_fx, Act::Toggle("slide_fx"));
        r.switch(t!("set.genie"), t!("set.genie.sub"), self.cfg.genie, Act::Toggle("genie"));
        if self.cfg.genie {
            if let Some(prompt) = crate::admin::prompt(self.cfg.admin) { r.genie_admin(prompt); }
            r.flip(t!("set.genie.min"), "genie_min");
            r.flip(t!("set.genie.open"), "genie_open");
            r.flip(t!("set.genie.close"), "genie_close");
            r.flip(t!("set.genie.tray"), "genie_tray");
        }
        r.switch(t!("set.wobble"), t!("set.wobble.sub"), self.cfg.wobble, Act::Toggle("wobble"));
        r.pick(t!("set.motion"), "motion_style", &[t!("set.motion.normal"), t!("set.motion.live"), t!("set.motion.calm")]);
        r.row();
        r.label(t!("set.motion.preview"));
        if !r.g.dry.get() {
            // One shot on selection. Keep a linear clock for the actual island curve.
            let area = R::new(r.l(), r.y, r.e() - r.l(), 38.0);
            let profile = self.cfg.motion();
            let eased = r.glide.slow_in("motion-demo", 1.0, 0.54 * profile.panel_time, area);
            let t = 1.0 - (1.0 - eased).max(0.0).cbrt();
            let k = crate::motion::island_response(t, profile.spring_strength).0;
            let width = (area.w - 16.0).clamp(36.0, 158.0);
            let w = 24.0 + (width - 24.0) * k;
            let x = area.x + (area.w - w) * 0.5;
            r.g.fill(R::new(x, r.y + 9.0, w, 20.0), 10.0, r.g.accent);
            r.g.circle(x + w - 10.0, r.y + 19.0, 3.5, r.g.on_knob());
        }
        r.y += 38.0;
        r.slide(t!("set.speed"), "speed", |v| format!("{v:.1}x"));
        r.head(t!("set.performance"));
        r.switch(t!("set.game"), t!("set.game.sub"), self.cfg.game_mode, Act::Toggle("game_mode"));
        r.switch(t!("set.recording"), t!("set.recording.sub"), self.cfg.recording_mode, Act::Toggle("recording_mode"));
        r.pick(t!("set.remote"), "remote_mode", &[t!("set.remote.auto"), t!("set.remote.on"), t!("set.remote.off")]);
        r.note(t!("set.remote.sub"));
        r.pick(t!("set.render"), "render", &[t!("set.render.auto"), t!("set.render.gpu"), t!("set.render.cpu"), t!("set.render.old")]);
        let now = match self.g.kind { crate::gfx::RENDER_GPU => t!("set.render.gpu"), crate::gfx::RENDER_CPU => t!("set.render.cpu"), _ => t!("set.render.old") };
        r.note(&t!("set.render.now", now));
    }

    /// 打开应用面板的快捷键：应用面板页和快捷键页都有
    fn apps_key(&self, r: &mut Rows) {
        let key = self.cfg.apps_key();
        r.seg(t!("set.hotkey.apps"), (r.l() - 32.0).max(r.x() + 110.0), &APP_KEYS.map(|k| tr(k.0)), APP_KEYS.iter().position(|k| k.1 == key), |i| Act::AppsKey(APP_KEYS[i].1));
        if !self.hot_bad.is_empty() { r.note(&t!("set.hotkey.bad", self.hot_bad.join(t!("set.sep")))); }
        if key != "win" { return; }
        r.note(t!("set.hotkey.win.note"));
        // 管理员窗口在前台时要靠助手
        if !crate::admin::useful() { return; }
        if !self.cfg.admin { r.note(t!("set.hotkey.win.admin")); } else if crate::admin::stale() {
            r.note(t!("set.hotkey.win.old"));
            let (fg, me) = (r.g.fg(), std::env::current_exe().unwrap_or_default().to_string_lossy().to_string());
            r.btns(vec![(t!("set.admin.update"), fg, Act::Launch(me, "--admin-update".into()))]);
        }
    }

    fn hotkey_row(&self, r: &mut Rows, t: &str, target: &str) {
        let cur = self.cfg.hotkey_of(target);
        let text = hotkey_label(cur);
        r.choice_row(t, &text, !cur.is_empty(), Act::HotkeyDrop(target.into()));
        if !cur.is_empty() && self.hot_bad.iter().any(|k| k.eq_ignore_ascii_case(cur)) {
            r.note(&t!("set.hotkey.bad", cur));
        }
    }

    /// 接管 Alt+Tab 的快捷键选择
    fn switcher_hotkey(&self, r: &mut Rows) {
        r.seg(t!("set.hotkey.switcher"), (r.l() - 32.0).max(r.x() + 110.0), &[t!("set.off"), "Alt+Tab"], Some(usize::from(self.cfg.alt_tab)), |i| Act::SwitcherKey(i == 1));
        r.note(t!("set.hotkey.alttab.note"));
    }

    fn tab_switcher(&self, r: &mut Rows) {
        use crate::switcher::views::{View, NAMES};
        let view = View::from_id(self.cfg.switcher_view);
        if r.sec == 0 {
            r.head_badge(t!("set.apps.open"), t!("set.experimental"));
            self.switcher_hotkey(r);
            self.desktop_scope(r);
            if self.cfg.alt_tab {
                r.switch(t!("set.switcher.here"), t!("set.switcher.here.sub"), self.cfg.switcher_here, Act::Toggle("switcher_here"));
                r.switch(t!("set.switcher.delay"), t!("set.switcher.delay.sub"), self.cfg.switcher_delay_on, Act::Toggle("switcher_delay_on"));
                if self.cfg.switcher_delay_on {
                    r.slide(t!("set.switcher.delay.ms"), "switcher_delay", |v| format!("{v:.0} ms"));
                }
                r.switch(t!("set.switcher.skip_full"), t!("set.switcher.skip_full.sub"), self.cfg.alt_tab_skip_full, Act::Toggle("alt_tab_skip_full"));
            }
            r.head(t!("set.apps.view"));
            r.dropdown(t!("set.switcher.view"), "switcher_view", &NAMES);
            r.pick(t!("set.material"), "switcher_style", &[t!("set.same.panel"), t!("set.frost"), t!("set.liquid.short"), t!("set.clear"), t!("set.solid")]);
            if self.cfg.switcher_style != 0 { r.slide(t!("set.tint"), "switcher_alpha", pc); }
            if !view.full() { r.slide(t!("set.radius"), "switcher_radius", auto_px); }
            return;
        }
        r.head(t!("set.switcher.view"));
        r.seen(t!("set.switcher.view"), &NAMES.map(tr).join(" "));
        r.bind("switcher_view");
        let cols = if r.w >= 540. { 4 } else { 3 };
        let width = (r.w - 36. - 8. * (cols - 1) as f32) / cols as f32;
        let height = (width * 0.56).clamp(56., 90.) + 32.;
        for (i, key) in NAMES.iter().enumerate() {
            let q = R::new(r.cx + 18. + (i % cols) as f32 * (width + 8.),
                r.y + (i / cols) as f32 * (height + 8.), width, height);
            if !r.g.dry.get() && q.y < r.bot && q.y + q.h > r.top {
                let selected = i == self.cfg.switcher_view as usize;
                let g = r.g;
                g.fill(q, 10., if selected { opacity(g.accent, 0.16) } else if r.over(q) { g.hover() } else { g.card() });
                if selected { g.stroke(q.inset(0.8), 9., g.accent, 1.6); }
                crate::switcher::views::sample(g, View::from_id(i as u8),
                    R::new(q.x + 6., q.y + 6., width - 12., height - 34.), self.cfg.switcher_side == 1);
                let label = tr(key);
                let size = if g.width(label, 12., selected) > width - 6. { 10.5 } else { 12. };
                g.text(label, R::new(q.x + 2., q.y + height - 27., width - 4., 24.), size, selected, Al::C, g.fg());
            }
            r.hit(q, Act::Pick("switcher_view", i as u8));
        }
        r.y += NAMES.len().div_ceil(cols) as f32 * (height + 8.);
        if view == View::Sidebar {
            r.pick(t!("set.position"), "switcher_side", &[t!("set.left.side"), t!("set.right.side")]);
        }
        if view == View::Icons { r.note(t!("set.switcher.icons.note")); }
        if view != View::Grid {
            r.note(t!("set.switcher.note"));
            return;
        }
        r.slide(t!("set.switcher.size"), "switcher_w", px);
        r.slide(t!("set.switcher.cols"), "switcher_cols", |v| t!("set.switcher.cols.fmt", format!("{v:.0}")));
        r.slide(t!("set.switcher.rows"), "switcher_rows", |v| t!("set.switcher.rows.fmt", format!("{v:.0}")));
        r.slide(t!("set.switcher.gap"), "switcher_gap", px);
        self.switcher_preview(r);
        let d = Opts::default();
        let changed = self.cfg.switcher_w != d.switcher_w
            || self.cfg.switcher_cols != d.switcher_cols
            || self.cfg.switcher_rows != d.switcher_rows
            || self.cfg.switcher_gap != d.switcher_gap;
        if changed {
            let fg = r.g.fg();
            r.btns(vec![(t!("set.switcher.reset"), fg, Act::SwitchReset)]);
        }
        r.note(t!("set.switcher.note"));
    }

    /// 窗口切换器布局实时示意图：拖动滑块时等比展示卡片排布、选中态与悬停态
    fn switcher_preview(&self, r: &mut Rows) {
        r.row();
        r.seen(t!("set.switcher.preview"), "");
        let g = r.g;
        let top_y = r.y;
        let left = r.x();
        let width = r.e() - left;
        let box_h = 204.0;
        let total_h = box_h + 44.0;
        if !g.dry.get() && top_y < r.bot && top_y + total_h > r.top {
            let (sw, sh) = ((self.screen.right - self.screen.left) as f32 / self.scale, (self.screen.bottom - self.screen.top) as f32 / self.scale);
            let lay = crate::switcher::Layout::from_opts(&self.cfg.o, sw, sh);
            let meta = format!("{:.0}×{:.0} · {} × {} · {:.0}", lay.card_w, lay.card_h, t!("set.switcher.cols.fmt", lay.max_cols), t!("set.switcher.rows.fmt", lay.max_rows), lay.gap);
            g.text(t!("set.switcher.preview"), R::new(left, top_y + 6.0, 200.0, 22.0), 12.5, false, Al::L, g.fg2());
            g.text(&meta, R::new(left + 120.0, top_y + 6.0, width - 120.0, 22.0), 11.5, false, Al::R, g.fg2());

            let b = R::new(left, top_y + 32.0, width, box_h);
            if g.dark {
                g.wash(b, 12.0, &[0x182548, 0x243A73, 0x3B4C86, 0x263159].map(|c| rgba(c, 1.0)));
            } else {
                g.wash(b, 12.0, &[0x7AAAF4, 0x9AC5F8, 0xC6DEF9, 0xE7C9EC].map(|c| rgba(c, 1.0)));
            }
            g.clip(Some(b));
            g.circle(b.x + b.w * 0.22, b.y + b.h * 0.28, 52.0, rgba(0xFF9EC4, if g.dark { 0.26 } else { 0.45 }));
            g.circle(b.x + b.w * 0.80, b.y + b.h * 0.72, 58.0, rgba(0x7FE3D6, if g.dark { 0.22 } else { 0.48 }));

            let (cols, rows) = (lay.max_cols, lay.max_rows);
            let out = 12.0f32;
            let foot = 22.0f32;
            let raw_w = cols as f32 * lay.card_w + (cols - 1) as f32 * lay.gap + 2.0 * out;
            let raw_h = rows as f32 * lay.card_h + (rows - 1) as f32 * lay.gap + 2.0 * out + foot;
            let sc = ((b.w - 32.0) / raw_w).min((b.h - 24.0) / raw_h).clamp(0.12, 0.72);
            let pw = raw_w * sc;
            let ph = raw_h * sc;
            let panel = R::new(b.x + (b.w - pw) / 2.0, b.y + (b.h - ph) / 2.0, pw, ph);
            let look = self.pop_look(&Kind::Switcher);
            let rad = (self.pop_rad(&Kind::Switcher) * sc).clamp(4.0, 18.0);
            let bg_alpha = match look.0 {
                CLEAR => 0.14,
                SOLID => look.1.max(0.92),
                _ => (look.1 * 0.88).clamp(0.28, 0.94),
            };
            let bg_c = if g.dark { rgba(0x1E1E24, bg_alpha) } else { rgba(0xF6F6F8, bg_alpha) };
            let edge = if g.dark { rgba(0xFFFFFF, 0.16) } else { rgba(0x000000, 0.12) };
            g.fill(panel, rad, bg_c);
            g.stroke(panel.inset(0.4), (rad - 0.4).max(1.0), edge, 0.9);

            let cw = lay.card_w * sc;
            let ch = lay.card_h * sc;
            let gap = lay.gap * sc;
            let ox = panel.x + out * sc;
            let oy = panel.y + out * sc;
            let crad = (6.0 * sc).max(3.0);
            let head_h = (28.0 * sc).max(6.0);
            let pad = (8.0 * sc).max(2.0);
            for i in 0..(cols * rows) {
                let (c, row) = (i % cols, i / cols);
                let card = R::new(ox + c as f32 * (cw + gap), oy + row as f32 * (ch + gap), cw, ch);
                if i == 0 {
                    g.fill(card, crad, g.hover());
                    g.stroke(card.inset(0.8), (crad - 0.8).max(2.0), g.accent, 1.8);
                } else if i == 1 {
                    g.fill(card, crad, C { a: g.hover().a * 0.72, ..g.hover() });
                    g.stroke(card.inset(0.4), (crad - 0.4).max(2.0), edge, 0.8);
                    let xsz = (12.0 * sc).max(6.0);
                    g.circle(card.x + card.w - xsz * 0.8, card.y + head_h * 0.5, xsz * 0.45, g.hover());
                } else {
                    g.fill(card, crad, rgba(if g.dark { 0xFFFFFF } else { 0 }, 0.05));
                }
                let thumb = R::new(card.x + pad, card.y + head_h, (card.w - 2.0 * pad).max(4.0), (card.h - head_h - pad).max(4.0));
                g.fill(thumb, (4.0 * sc).max(2.0), if g.dark { rgba(0x2C2C34, 0.82) } else { rgba(0xFFFFFF, 0.82) });
            }
            let bar_w = (pw * 0.42).max(36.0);
            let bar_y = panel.y + ph - (foot * sc * 0.65).max(8.0);
            g.fill(R::new(panel.x + (pw - bar_w) / 2.0, bar_y, bar_w, 3.0), 1.5, C { a: 0.45, ..g.fg2() });

            g.clip(None);
            g.stroke(b.inset(0.5), 12.0, g.line(), 0.8);
        }
        r.y += total_h;
    }
    fn tab_keys(&self, r: &mut Rows) {
        if r.sec == 3 {
            r.head(t!("set.hot"));
            for (t, k) in [(t!("set.hot.lt"), "hot_a"), (t!("set.hot.rt"), "hot_b"), (t!("set.hot.lb"), "hot_c"), (t!("set.hot.rb"), "hot_d")] { r.dropdown(t, k, &crate::app::CORNERS); }
            r.note(t!("set.hot.note"));
            return;
        }
        r.head(t!("set.hotkeys"));
        // 搜索结果里只留各自独立分类页里的那一个
        if r.log.is_none() { self.apps_key(r); }
        self.hotkey_row(r, t!("set.hotkey.clips"), crate::island::CLIPS_KEY);
        if !self.isle_clips_available() { r.note(t!("set.hotkey.clips.need")); }
        r.switch(t!("set.hotkey.winv"), t!("set.hotkey.winv.sub"), self.cfg.win_v, Act::Toggle("win_v"));
        if self.cfg.win_v {
            r.switch(t!("set.hotkey.winv.paste"), t!("set.hotkey.winv.paste.sub"), self.cfg.win_v_paste, Act::Toggle("win_v_paste"));
        }
        r.switch(t!("set.hotkey.dock"), t!("set.hotkey.dock.sub"), self.cfg.dock_numbers, Act::Toggle("dock_numbers"));
        let plugs: Vec<(String, String)> = self.plugins.list.iter().filter(|p| p.on && p.panel == "custom").map(|p| (p.id.clone(), p.name.clone())).collect();
        if !plugs.is_empty() {
            r.head(t!("set.hotkey.plugins"));
            for (id, name) in &plugs {
                self.hotkey_row(r, name, &format!(":plugin:{id}"));
            }
            r.note(t!("set.hotkey.plugins.note"));
        }
        r.head(t!("set.hotkey.views"));
        for (i, v) in crate::launcher::VIEWS.iter().enumerate() { self.hotkey_row(r, tr(v), &format!(":apps:{i}")); }
        r.note(t!("set.hotkey.views.note"));
        let views = |t: &str| t.strip_prefix(":apps:").and_then(|x| x.parse::<usize>().ok()).is_some_and(|i| i < crate::launcher::VIEWS.len());
        let others: Vec<_> = self.cfg.hotkeys.iter().filter(|h| h.target != ":apps" && h.target != crate::island::CLIPS_KEY && !views(&h.target) && !plugs.iter().any(|(id, _)| h.target == format!(":plugin:{id}"))).collect();
        if !others.is_empty() {
            r.head(t!("set.hotkey.custom"));
            for h in others {
                r.note(&format!("{} → {}", hotkey_label(&h.keys), h.target));
            }
        }
        r.note(t!("set.hotkey.note"));
    }

    /// 反馈问题，见 feedback.rs
    fn sec_bug(&self, r: &mut Rows) {
        const LINE: f32 = 19.0;
        let g = r.g;
        let d = feedback::DRAFT.lock().unwrap();
        r.head(t!("bug.what"));
        r.seen(t!("bug.title"), t!("bug.hint"));
        let on = r.focus == Some(feedback::FOCUS);
        let lines = input::lines(&d.text, r.w - 66.0, |s| g.width(s, LABEL_SIZE, false));
        let show = lines.len().clamp(5, 12);
        let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, show as f32 * LINE + 20.0);
        plate(g, q, 12.0);
        if on { g.stroke(q.inset(0.5), 11.5, g.accent, 1.6); }
        let (x, y) = (q.x + 14.0, q.y + 10.0);
        if d.text.is_empty() { g.text(t!("bug.hint"), R::new(x, y, q.w - 28.0, LINE), LABEL_SIZE, false, Al::L, g.fg2()); }
        r.cursor.multiline(g, &d.text, &lines, R::new(x, y, q.w - 28.0, show as f32 * LINE), (LABEL_SIZE, LINE), on);
        if on && !g.dry.get() { self.caret.set((x, y + (show.max(1) - 1) as f32 * LINE)); }
        r.hit(q, Act::PlugFocus(feedback::FOCUS.into()));
        r.y += q.h + 10.0;
        r.shut();
        r.switch(t!("bug.with_log"), t!("bug.with_log.sub"), d.log, Act::Bug(3));
        r.end();
        r.btns(vec![(t!("bug.open"), g.accent, Act::Bug(0)), (t!("bug.copy"), g.fg(), Act::Bug(1)), (t!("bug.view"), g.fg(), Act::Bug(2))]);
        r.note(if d.said.is_empty() { t!("bug.note") } else { tr(d.said) });
        // 搜索时不必去读日志和显卡
        if r.log.is_some() { return; }
        let mut list = |t: &str, v: &[String]| {
            r.head(t);
            r.row();
            r.y += 9.0;
            for l in v.iter().flat_map(|l| crate::panel::wrap(g, l, 11.5, r.w - 62.0, 3)) {
                g.text(&l, R::new(r.x(), r.y, r.w - 56.0, 17.0), 11.5, false, Al::L, g.fg2());
                r.y += 17.0;
            }
            r.y += 9.0;
        };
        list(t!("bug.about"), &feedback::about(&self.cfg));
        if d.log {
            let v = feedback::recent();
            if v.is_empty() { list(t!("bug.log"), &[t!("bug.log.none").to_string()]); } else { list(&t!("bug.log.last", v.len()), &v[v.len().saturating_sub(8)..]); }
        }
    }

    /// 在线更新，见 update.rs
    fn sec_update(&self, r: &mut Rows) {
        let u = crate::update::UP.lock().unwrap();
        let (state, btns, news) = u.view();
        let (fg, hot) = (r.g.fg(), r.g.accent);
        r.switch(t!("set.update.auto"), t!("set.update.sub"), self.cfg.update, Act::Toggle("update"));
        r.end();
        for t in &state { r.note(t); }
        r.btns(btns.iter().map(|b| (b.0.as_str(), if b.1 { hot } else { fg }, b.2.clone())).collect());
        let Some((tag, news)) = news else { return };
        r.head(t!("update.news"));
        if r.log.is_some() { return; }
        // 说明可能很长，折好的行留着，宽度、字体变了才重新折
        type Laid = (String, Vec<(crate::news::Kind, bool, String)>);
        thread_local!(static LAID: std::cell::RefCell<Laid> = Default::default());
        use crate::news::Kind::*;
        let w = r.w - 52.0;
        let key = format!("{tag} {} {w} {}", news.len(), r.g.width("更新 Notes 0", 12.5, false));
        LAID.with_borrow_mut(|c| {
            if c.0 != key {
                let v = news.iter().flat_map(|(k, t)| {
                    let (size, w) = match k { Head => (13.0, w * 0.94), Sub => (12.5, w * 0.94), Item => (12.5, w - 14.0), Text => (12.5, w) };
                    crate::panel::wrap(r.g, t, size, w, usize::MAX).into_iter().enumerate().map(|(i, l)| (*k, i == 0, l)).collect::<Vec<_>>()
                }).collect();
                *c = (key, v);
            }
            let x = r.cx + 26.0;
            for (i, (k, first, t)) in c.1.iter().enumerate() {
                let (size, bold, dx, gap) = match k { Head => (13.0, true, 0.0, 12.0), Sub => (12.5, true, 0.0, 6.0), Item => (12.5, false, 14.0, 2.0), Text => (12.5, false, 0.0, 4.0) };
                if *first && i > 0 { r.y += gap; }
                if *first && *k == Item { r.g.text("·", R::new(x + 2.0, r.y, 10.0, 19.0), size, true, Al::L, r.g.fg2()); }
                r.g.text(t, R::new(x + dx, r.y, w - dx, 19.0), size, bold, Al::L, if *k == Text { r.g.fg2() } else { fg });
                r.y += 19.0;
            }
        });
        r.y += 12.0;
    }

    /// 圆形头像；还没下载到时是名字的第一个字，底色按名字定
    fn face(&self, r: &Rows, q: R, name: &str, file: Option<&std::path::Path>) {
        let g = r.g;
        if g.dry.get() || q.y >= r.bot || q.y + q.h <= r.top { return; }
        if let Some(b) = file.and_then(|f| self.icons.pic(&f.to_string_lossy(), (q.w * self.scale).round() as i32)) { return g.image_round(&b, q, q.w / 2.0); }
        g.fill(q, q.w / 2.0, rgba(ACCENTS[name.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % (ACCENTS.len() - 1)], 1.0));
        g.text(&name.chars().take(1).collect::<String>().to_uppercase(), q, q.w * 0.44, true, Al::C, rgba(0xFFFFFF, 1.0));
    }

    /// 关于：项目、作者、贡献者、捐赠
    fn tab_about(&self, r: &mut Rows) {
        let g = r.g;
        let (white, web) = (rgba(0xFFFFFF, 1.0), |u: String| Act::Launch(u, String::new()));
        // 项目：底色与仓库横幅一致，深浅外观下都一样
        let about = crate::panel::wrap(g, t!("about.text"), 12.5, r.w - 80.0, usize::MAX);
        r.seen("DeskGlaze", t!("about.text"));
        let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 92.0 + about.len() as f32 * 20.0 + 12.0);
        g.wash(q, 14.0, &[rgba(0x2B1C66, 1.0), rgba(0x243A8F, 1.0), rgba(0x0D6E84, 1.0)]);
        let b = R::new(q.x + 22.0, q.y + 20.0, 52.0, 52.0);
        g.fill(b, 14.0, rgba(0xFFFFFF, 0.16));
        g.stroke(b.inset(0.4), 13.6, rgba(0xFFFFFF, 0.34), 0.8);
        crate::bar::logo(g, self.cfg.logo, b.x + 26.0, b.y + 26.0, white, 1.8);
        let label = t!("tab.support");
        let bw = g.width(label, LABEL_SIZE, true).ceil() + 56.0;
        let button = R::new(q.x + q.w - bw - 22.0, b.y + 8.0, bw, 36.0);
        let text_w = button.x - b.x - 78.0;
        g.text(t!("about.name"), R::new(b.x + 68.0, b.y + 2.0, text_w, 28.0), PAGE_TITLE, true, Al::L, white);
        g.text(&t!("about.version", env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_LICENSE")), R::new(b.x + 68.0, b.y + 30.0, text_w, 18.0), 12.0, false, Al::L, rgba(0xFFFFFF, 0.78));
        g.fill(button, 18.0, rgba(0xFFFFFF, if r.over(button) { 0.32 } else { 0.18 }));
        g.stroke(button.inset(0.5), 17.5, rgba(0xFFFFFF, 0.48), 1.0);
        g.glyph(TABS[SUPPORT].1, R::new(button.x + 14.0, button.y, 18.0, button.h), 15.0, rgba(0xFFD1AC, 1.0));
        g.text(label, R::new(button.x + 38.0, button.y, bw - 42.0, button.h), LABEL_SIZE, true, Al::L, white);
        r.hit(button, Act::Tab(SUPPORT));
        for (i, l) in about.iter().enumerate() { g.text(l, R::new(q.x + 22.0, q.y + 88.0 + i as f32 * 20.0, q.w - 40.0, 20.0), 12.5, false, Al::L, rgba(0xFFFFFF, 0.92)); }
        r.y += q.h;
        r.shut();
        r.y += 10.0;
        let fg = g.fg();
        r.btns(vec![(t!("guide.replay"), g.accent, Act::Guide(onboarding::Action::Start)), (t!("guide.news"), fg, Act::Guide(onboarding::Action::News)), (t!("set.update"), fg, Act::Tab(UPDATE))]);
        r.btns(vec![(t!("about.website"), g.accent, web(WEBSITE.into())), (t!("about.home"), fg, web(REPO.into())), (t!("bug.title"), fg, Act::Tab(BUG))]);

        // GitHub 没有一点就加星的网址，只能打开项目页，写明再点哪里
        let gold = rgba(0xFFB020, 1.0);
        let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 56.0);
        r.seen_in(q, t!("about.star"), "star github");
        g.fill(q, 12.0, C { a: if r.over(q) { 0.24 } else { 0.15 }, ..gold });
        g.stroke(q.inset(0.5), 11.5, C { a: 0.45, ..gold }, 1.0);
        g.glyph(0xE735, R::new(q.x + 14.0, q.y + 11.0, 34.0, 34.0), 21.0, gold);
        let t = t!("about.star.go");
        let bw = g.width(t, 12.5, true) + 32.0;
        let b = R::new(q.x + q.w - 14.0 - bw, q.y + 13.0, bw, 30.0);
        g.text(t!("about.star"), R::new(q.x + 58.0, q.y + 8.0, b.x - q.x - 68.0, 20.0), GROUP_TITLE, true, Al::L, fg);
        g.text(t!("about.star.sub"), R::new(q.x + 58.0, q.y + 29.0, b.x - q.x - 68.0, 17.0), 11.5, false, Al::L, g.fg2());
        g.fill(b, 15.0, gold);
        g.text(t, b, 12.5, true, Al::C, rgba(0x3A2500, 1.0));
        r.hit(q, web(REPO.into()));
        r.y += q.h + 4.0;

        let (list, me, loading, failed) = crate::people::get(|p| (p.list.iter().map(|x| (x.clone(), p.face(x.id))).collect::<Vec<_>>(), p.author(), p.loading, p.failed));
        r.head(t!("about.author"));
        r.row();
        r.seen(AUTHOR, t!("about.author"));
        let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 54.0);
        if r.over(q) { g.fill(q.inset(3.0), 9.0, g.hover()); }
        let b = R::new(r.x(), q.y + 10.0, 34.0, 34.0);
        self.face(r, b, AUTHOR, me.as_deref());
        g.text(AUTHOR, R::new(b.x + 46.0, q.y + 8.0, q.w - 110.0, 20.0), LABEL_SIZE, true, Al::L, fg);
        g.text(&format!("github.com/{AUTHOR}"), R::new(b.x + 46.0, q.y + 28.0, q.w - 110.0, 16.0), 11.0, false, Al::L, g.fg2());
        g.glyph(0xE76C, R::new(r.e() - 12.0, q.y, 12.0, q.h), 9.0, g.fg2());
        r.hit(q, web(format!("https://github.com/{AUTHOR}")));
        r.y += q.h;

        r.head(t!("about.people"));
        r.seen(t!("about.people"), &list.iter().map(|p| p.0.name.as_str()).collect::<Vec<_>>().join(" "));
        let (left, end) = (r.cx + 18.0, r.cx + r.w - 18.0);
        let mut x = left;
        for (p, f) in &list {
            let w = g.width(&p.name, 12.5, false) + 52.0;
            if x > left && x + w > end { (x, r.y) = (left, r.y + 44.0); }
            let q = R::new(x, r.y, w, 36.0);
            plate(g, q, 18.0);
            if r.over(q) { g.fill(q, 18.0, g.hover()); }
            self.face(r, R::new(q.x + 5.0, q.y + 5.0, 26.0, 26.0), &p.name, f.as_deref());
            g.text(&p.name, R::new(q.x + 38.0, q.y, w - 40.0, q.h), 12.5, false, Al::L, fg);
            r.hit(q, web(format!("https://github.com/{}", p.name)));
            x += w + 8.0;
        }
        r.y += 46.0;
        r.note(if loading { t!("about.people.loading") } else if failed { t!("about.people.failed") } else { t!("about.people.note") });
    }

    fn tab_plug(&self, r: &mut Rows) {
        use crate::store::{HAVE, UP};
        // 插件每行的高度
        const LINE: f32 = 56.0;
        let g = r.g;
        // 标题栏和固定换页按钮也能通过设置搜索找到。
        if r.log.is_some() {
            r.seen(t!("set.store"), t!("set.store.alias"));
            for t in [t!("set.store.installed"), t!("set.plugins.folder"), t!("set.reload")] { r.seen(t, ""); }
        }
        r.y += 2.0;
        let installed = self.plugins.list.iter().filter(|p| plugin::listed(&p.id));
        let (banned, kind, kinds, tips, oops) = with_frame_shop(|s| {
            let banned = s.banned.clone();
            let m: std::collections::HashMap<&str, String> = installed.clone().map(|p| (p.id.as_str(), s.kind_of(&p.id, &p.tag))).collect();
            let v = s.kinds(&m.values().map(String::as_str).collect::<Vec<_>>());
            let tips: std::collections::HashMap<&str, Tip> = installed.clone().map(|p| (p.id.as_str(), self.plug_tip(s, p))).collect();
            (banned, m, v, tips, s.oops.clone())
        });
        let calm = !self.fx_ok();
        for (id, why) in banned.iter() { r.note(&t!("set.store.banned", self.plug_name(id), why)); }
        // 分类和商店的是同一套
        let ups = tips.values().filter(|t| t.up.is_some()).count();
        if !oops.is_empty() { r.note(&oops); }
        r.note(t!("set.plugins.resources"));
        // 选着的那一类可能随着最后一个插件卸载、更新完没有了
        let pick = if r.plug == HAVE || r.plug == UP && ups > 0 || kinds.iter().any(|k| k.0 == r.plug) { r.plug } else { "" };
        if !kind.is_empty() {
            let on = installed.filter(|p| p.on).count();
            let v: Vec<_> = [(String::new(), t!("apps.tab.all").to_string(), kind.len()), (HAVE.into(), t!("set.plugins.on").to_string(), on), (UP.into(), t!("set.plugins.up").to_string(), ups)].into_iter().chain(kinds).collect();
            r.chips(&v, pick, Act::PlugKind);
        }
        let mut none = true;
        for (w, t) in [(plugin::Place::Bar, if pick.is_empty() { t!("set.plugins.bar") } else { t!("tab.bar") }), (plugin::Place::Dock, "Dock"), (plugin::Place::Island, t!("set.plugins.island"))] {
            let v: Vec<_> = self.plugins.lineup(&self.cfg.plug_line(), w).into_iter().map(|i| &self.plugins.list[i]).filter(|p| match pick { "" => true, HAVE => p.on, UP => tips[p.id.as_str()].up.is_some(), k => kind[p.id.as_str()] == k }).collect();
            if v.is_empty() { continue; }
            none = false;
            r.head(t);
            let on = v.iter().filter(|p| p.on).count();
            g.text(&t!("set.plugins.count", on, v.len()), R::new(r.cx + r.w - 226.0, r.y - 26.0, 200.0, 20.0), 11.5, false, Al::R, g.fg2());
            let slots = v.iter().any(|p| p.is_slot() && p.on).then(crate::tray::slot_snap);
            // 底板和分隔线先画好，内容再盖上去：换了先后各行滑到新位置，拿着的跟着鼠标、最后画，压在别的上面
            let (top, len, name) = (r.y, v.len(), r.gi);
            for n in 0..len { r.y = top + n as f32 * LINE; r.row(); }
            let area = R::new(r.cx, top - 18.0, r.w, len as f32 * LINE + 36.0);
            let held = r.carry.and_then(|c| v.iter().position(|p| p.id == c.key).map(|i| (i, c)));
            for n in (0..len).filter(|n| held.is_none_or(|h| h.0 != *n)).chain(held.map(|h| h.0)) {
                let (p, own) = (v[n], n as f32 * LINE);
                r.y = top + own;
                if !g.dry.get() {
                    // 拿着的也要记下新位置，放下后才不会从老地方再滑一次
                    r.y = top + self.glide.at_in(&format!("{name}行{pick}{}", p.id), own, area);
                    if let Some((_, c)) = held.filter(|h| h.0 == n) {
                        let q = R::new(r.cx + 18.0, top + own, r.w - 36.0, LINE);
                        c.see(top, q);
                        r.y = c.xy((0.0, rubber(c.want(q).1, top, top + (len - 1) as f32 * LINE)), (0.0, q.y)).1;
                        g.lifted(R { y: r.y, ..q }, 10.0, c.lift());
                        self.glide.mark(area);
                    }
                }
                // 这一行的底板已经有了
                r.last = r.y;
                let slot_err = p.slot_err();
                // 区分运行状态/故障提示与普通描述，确保更新预览只替换普通描述、绝不遮盖排障提示
                let status_sub: Option<String> = if !slot_err.is_empty() {
                    Some(slot_err)
                } else if p.is_slot() && p.on {
                    let s = slots.as_ref().unwrap();
                    let mut text: String = if !self.cfg.tray_host {
                        t!("slot.need.tray").into()
                    } else if !self.cfg.bar_on() {
                        t!("slot.need.bar").into()
                    } else if !self.cfg.in_zones("plugins") && !self.plugins.list.iter().any(|q| q.on && q.is_slot() && self.cfg.alone(&q.id)) {
                        t!("slot.need.zone").into()
                    } else if !s.host_on {
                        t!("slot.host.wait").into()
                    } else if self.full || self.bar.hidden() {
                        t!("slot.hidden").into()
                    } else if let Some(it) = s.items.iter().find(|it| it.id == p.id && it.found) {
                        if !s.shown {
                            t!("slot.crowded").into()
                        } else {
                            let mut t = t!("slot.on", format!("{:.0}", it.w));
                            if it.capped { t += t!("slot.capped"); }
                            if it.overlap { t += t!("slot.overlap"); }
                            t
                        }
                    } else {
                        t!("slot.wait", p.slot_class)
                    };
                    if !p.err.is_empty() { text += &t!("slot.run.err", p.err); }
                    Some(text)
                } else if !p.err.is_empty() {
                    Some(p.err.clone())
                } else if w == plugin::Place::Island && p.on && p.joins() && self.plugins.isle().is_none() {
                    Some(t!("set.isle.need").into())
                } else {
                    None
                };
                let q = R::new(r.e() - 80.0, r.y + 14.0, 28.0, 28.0);
                // 岛上活动的先后在灵动岛自己的设置页里排
                // 只看一类时看不到全部的先后，不能排
                let sort = w != plugin::Place::Island && len > 1 && pick.is_empty();
                let grip = R::new(r.cx + 18.0, r.y, 18.0, LINE);
                // 拖动点和上下箭头只在鼠标指着这一行时出现，平时列表干净
                let line = R::new(r.cx + 18.0, r.y, r.w - 36.0, LINE);
                let lit = match held { Some(h) => h.0 == n, None => r.over(line) };
                let up = if held.is_none() { r.warm(&p.id, line, calm) } else { 0.0 };
                if up > 0.0 { g.fill(line.inset(3.0), 9.0, C { a: g.hover().a * 0.75 * up, ..g.hover() }); }
                if sort && lit {
                    let hot = held.is_some() || r.over(grip);
                    for k in 0..6 { g.circle(grip.x + 8.0 + (k % 2) as f32 * 4.0, grip.y + 23.0 + (k / 2) as f32 * 5.0, 1.1, if hot { g.fg() } else { g.fg2() }); }
                }
                let tip = &tips[p.id.as_str()];
                let room = if sort { 146.0 } else { 90.0 };
                // 优先级：二次风险确认 > 运行状态/异常提示 > 新版本更新摘要 > 普通描述
                let sub = if !tip.ask.is_empty() {
                    tip.ask.clone()
                } else if let Some(st) = status_sub {
                    st
                } else if tip.up.is_some() && !tip.up_news.is_empty() {
                    t!("set.plugins.up.news", tip.up_news[0])
                } else {
                    p.desc.clone()
                };
                let bw = tip.up.as_ref().map_or(0.0, |u| (g.width(u.0, 12.0, true) + 24.0).max(54.0));
                self.plug_row(r, p, if sub.is_empty() { t!("set.plugins.nodesc") } else { &sub }, &tip.meta, room + if bw > 0.0 { bw + 10.0 } else { 0.0 }, LINE, up);
                if let Some((t, act)) = &tip.up { r.pill(R::new(r.e() - room - bw, r.y - LINE + 15.0, bw, 26.0), t, act.clone()); }
                r.shut();
                if p.has_prefs() || p.alive() || p.dresses() || p.place == plugin::Place::Bar || tip.up.is_some() || !p.notes.is_empty() || !p.news.is_empty() || !p.about.is_empty() {
                    if r.over(q) { g.fill(q, 14.0, g.hover()); }
                    g.glyph(0xE713, q, 14.0, g.fg2());
                    r.hit(q, Act::PlugPage(p.id.clone()));
                }
                if !sort { continue; }
                r.hit(grip, Act::PlugGrip(p.id.clone()));
                for (k, (c, d)) in [(0xE70E, -1), (0xE70D, 1)].into_iter().enumerate() {
                    if if d < 0 { n == 0 } else { n + 1 >= len } { continue; }
                    let q = R { x: q.x - 60.0 + k as f32 * 28.0, ..q };
                    if r.over(q) { g.fill(q, 14.0, g.hover()); }
                    if lit { g.glyph(c, q, 10.0, g.fg2()); }
                    r.hit(q, Act::PlugShift(p.id.clone(), d));
                }
            }
            r.y = top + len as f32 * LINE;
        }
        if none && !kind.is_empty() {
            g.text(if pick == HAVE { t!("set.plugins.noton") } else { t!("set.store.nokind") }, R::new(r.cx + 18.0, r.y + 30.0, r.w - 36.0, 24.0), LABEL_SIZE, false, Al::C, g.fg2());
            r.y += 90.0;
        }
        if kind.is_empty() {
            r.note(t!("set.plugins.none"));
            r.btns(vec![(t!("set.store.go"), g.accent, Act::PlugPage(crate::store::PAGE.into()))]);
        }
        r.note(t!("set.plugins.note"));
        self.old_rows(r);
    }
    /// 换下来的旧插件占了多少，可以清掉
    fn old_rows(&self, r: &mut Rows) {
        use crate::catalog::olds::{mb, state};
        let (s, fg, red) = (state(self.ctl.0 as isize), r.g.fg(), rgba(0xFF3B30, 1.0));
        if let Some((n, b)) = s.done { r.note(&t!("set.olds.done", n, mb(b))); }
        let Some(o) = s.now.filter(|o| o.all > 0) else { return };
        r.note(&t!("set.olds", o.all, mb(o.bytes)));
        if o.all > o.free { r.note(&t!("set.olds.kept", o.all - o.free)); }
        if s.busy { r.note(t!("set.olds.busy")); }
        else if o.free == 0 { }
        else if s.ask {
            r.note(&t!("set.olds.sure", o.free, mb(o.free_bytes)));
            r.btns(vec![(t!("set.olds.yes"), red, Act::PlugOld(2)), (t!("set.dav.no"), fg, Act::PlugOld(0))]);
        } else { r.btns(vec![(t!("set.olds.clean"), fg, Act::PlugOld(1))]); }
    }

    /// 装着的这个在商店里的情况；商店里没有的是空的
    fn plug_tip(&self, s: &crate::store::Shop, p: &plugin::Plugin) -> Tip {
        let Some(e) = s.list.iter().find(|e| e.id == p.id && e.have != crate::store::Have::No) else { return Tip { meta: p.version.clone(), ..Tip::default() } };
        let busy = s.busy.as_deref() == Some(e.id.as_str());
        let up = busy || !s.look && e.newer(&p.version);
        let asked = !busy && !s.ask.is_empty() && s.ask == crate::catalog::key(e);
        let up_ver = update_ver_label(up, &p.version, &e.version);
        let ver = if !up_ver.is_empty() { up_ver.clone() } else { p.version.clone() };
        let mut ask = vec![];
        if asked {
            if let Some(k) = e.pick.as_ref().filter(|k| !k.more.is_empty()) { let t = plugin::perm_text(&plugin::perms(&k.more.join(","))); ask.push(if t.is_empty() { t!("set.store.ask.more").to_string() } else { t!("set.store.ask.perm", t) }); }
            if e.have == crate::store::Have::Edited { ask.push(t!("set.store.ask.edited").into()); }
            if crate::catalog::risky(e) { ask.push(t!("set.store.ask.run").into()); }
        }
        let same_ver = versions_match_for_news(&p.version_key, &e.version_key, e.have);
        Tip {
            meta: [e.by.as_str(), &ver].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" · "),
            by: e.by.clone(), repo: e.repo().into(), page: e.page(), up_ver, ask: ask.join("；"),
            up: up.then(|| if busy { (t!("set.store.busy"), Act::None) } else { (if asked { t!("set.store.ask.go") } else { t!("store.update") }, Act::StoreGet(e.id.clone())) }),
            in_store: true,
            up_news: if up { e.news.clone() } else { vec![] },
            same_news: (!up && same_ver && !e.news.is_empty()).then(|| (e.version.clone(), e.news.clone())),
            notes: e.notes.clone(),
        }
    }
    /// 插件列表的一行：图标、名称、作者和版本、说明、开关。room：右边留给按钮和开关的宽度
    fn plug_row(&self, r: &mut Rows, p: &plugin::Plugin, sub: &str, meta: &str, room: f32, h: f32, up: f32) {
        let g = r.g;
        r.row();
        r.seen(&p.name, sub);
        if !p.desc.is_empty() && sub != p.desc { r.more(&p.desc); }
        // 没启用的淡一些，一眼看出哪些在用
        let k = r.go(&p.id, "开关", p.on as u8 as f32);
        let q = R::new(r.x() + 10.0, r.y + (h - 34.0) / 2.0, 34.0, 34.0);
        if !g.dry.get() && q.y < r.bot && q.y + q.h > r.top {
            // 鼠标移上来时图标略微放大；图片仍按原来的大小取，不会重新读一份
            let (size, q) = (q.w, q.inset(-2.0 * up));
            let op = 0.5 + 0.5 * k;
            match self.icons.pic(&p.dir.join("icon.png").to_string_lossy(), (size * self.scale).round() as i32) {
                Some(b) => g.image_in(&b, q, 8.0, op),
                // 没带图片的：按名字定一个颜色，画它在顶栏上的图标或者名称的第一个字
                None => {
                    let c = ACCENTS[p.id.bytes().fold(0usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % (ACCENTS.len() - 1)];
                    g.fill(q, 8.0, rgba(c, op));
                    let ink = rgba(0xFFFFFF, 0.6 + 0.4 * k);
                    if p.icon != 0 { g.glyph(p.icon, q, 17.0, ink); } else { g.text(&p.name.chars().take(1).collect::<String>(), q, 15.0, true, Al::C, ink); }
                }
            }
        }
        let x = q.x + q.w + 12.0;
        let w = r.e() - room - x;
        let tag = t!("set.store.script");
        // 会运行命令的标出来；具体命令在它自己的设置页里
        let tw = if p.run.is_empty() { 0.0 } else { g.width(tag, 10.0, false) + 12.0 };
        let nw = g.width(&p.name, LABEL_SIZE, true).min(w - tw - 8.0) + 2.0;
        g.text(&p.name, R::new(x, r.y + 9.0, nw, 20.0), LABEL_SIZE, true, Al::L, mix(g.fg2(), g.fg(), k));
        if tw > 0.0 {
            let t = R::new(x + nw + 6.0, r.y + 11.5, tw, 16.0);
            g.fill(t, 5.0, g.track());
            g.text(tag, t, 10.0, false, Al::C, g.fg2());
        }
        // 剩下的地方写得下才写作者和版本
        let mx = nw + 8.0 + if tw > 0.0 { tw + 6.0 } else { 0.0 };
        if g.width(meta, 11.0, false) <= w - mx { g.text(meta, R::new(x + mx, r.y + 10.0, w - mx + 2.0, 19.0), 11.0, false, Al::L, g.fg2()); }
        g.text(sub, R::new(x, r.y + 30.0, w, 16.0), 11.0, false, Al::L, if p.err.is_empty() { g.fg2() } else { rgba(0xFF453A, 1.0) });
        let b = R::new(r.e() - 40.0, r.y + h / 2.0 - 10.5, 40.0, 21.0);
        g.fill(b, 10.5, mix(g.track(), g.accent, k));
        g.knob(R::new(b.x + 2.0 + 13.0 * k, b.y + 2.0, 23.0, 17.0));
        r.hit(b, Act::Plug(p.id.clone()));
        r.y += h;
    }

    fn plugin_usage(&self,r:&mut Rows,x:&plugin::Plugin,u:&plugin::Usage) {
        let g=r.g;
        let layers=self.layers.iter().filter(|l|l.plug==x.id).count();
        let traffic=if u.network<1048576{format!("{:.1} KiB",u.network as f64/1024.)}else{format!("{:.2} MiB",u.network as f64/1048576.)};
        let cells=[
            ("JS CPU",u.cpu.map_or("—".into(),|n|format!("{n:.1}%"))),
            (t!("set.plugin.heap"),format!("{:.2} MiB",u.heap)),
            (t!("set.plugin.network"),traffic),
            (t!("set.plugin.timers"),u.timers.to_string()),
            (t!("set.plugin.jobs"),format!("{} / {}",u.tasks,u.queued)),
            (t!("set.plugin.layers"),layers.to_string()),
        ];
        r.head_badge(t!("set.plugin.usage"),if !x.js.is_empty(){t!("set.plugin.isolated")}else{""});
        let w=(r.e()-r.x())/3.;
        for row in cells.chunks_exact(3){
            r.row();
            for (i,(title,value)) in row.iter().enumerate(){
                let x=r.x()+w*i as f32;
                g.text(title,R::new(x,r.y+8.,w-6.,16.),11.,false,Al::L,g.fg2());
                g.text(value,R::new(x,r.y+25.,w-6.,24.),GROUP_TITLE,true,Al::L,g.fg());
            }
            r.y+=58.;
        }
        r.end();
        r.note(&t!("set.plugin.resources",format!("{:.2}",u.micros as f64/1000.),u.slow,u.streams,u.sounds));
        let services=x.services().map(|(k,v)|format!("{k} v{v}")).collect::<Vec<_>>();
        if !services.is_empty(){r.info(t!("set.plugin.services"),&services.join("  ·  "),None);r.end();}
    }

    /// 单个插件的设置：内容由它的 plugin.ini 中 set= 行声明
    fn page_plug(&self, r: &mut Rows, x: &plugin::Plugin, p: &Popup) {
        let g = r.g;
        r.y += 4.0;
        r.switch(t!("set.enable"), if x.desc.is_empty() { t!("set.plugins.nodesc") } else { &x.desc }, x.on, Act::Plug(x.id.clone()));
        r.end();
        if x.needs_island_update() { r.note(t!("set.isle.upgrade")); }
        let (tip, oops, busy) = with_frame_shop(|s| {
            let tip = self.plug_tip(s, x);
            let oops = (s.oops_id == x.id && !s.oops.is_empty()).then(|| s.oops.clone());
            (tip, oops, s.busy.is_some())
        });
        if let Some((t, act)) = &tip.up {
            r.row();
            r.seen(t!("set.plugins.new"), &tip.up_ver);
            let bw = (g.width(t, 12.0, true) + 28.0).max(64.0);
            let w = r.e() - r.x() - bw - 16.0;
            g.text(t!("set.plugins.new"), R::new(r.x(), r.y + 7.0, w, 20.0), LABEL_SIZE, true, Al::L, g.fg());
            g.text(if tip.ask.is_empty() { if tip.up_ver.is_empty() { t!("set.plugins.new.sub") } else { &tip.up_ver } } else { &tip.ask }, R::new(r.x(), r.y + 26.0, w, 16.0), 11.0, false, Al::L, g.fg2());
            r.pill(R::new(r.e() - bw, r.y + 11.0, bw, 28.0), t, act.clone());
            r.y += 50.0;
            if !tip.up_news.is_empty() {
                draw_bullets(r, &tip.up_news, true, Some(t!("update.news")));
            }
            r.end();
        }
        if !tip.by.is_empty() { r.info(t!("about.author"), &tip.by, None); }
        if !tip.repo.is_empty() { r.info(t!("set.plugins.repo"), &tip.repo, Some(Act::Launch(tip.page.clone(), String::new()))); }
        if !x.version.is_empty() { r.info(t!("set.plugins.ver"), &x.version, None); }
        r.end();
        if let Some(oops) = oops { r.note(&oops); }
        // 展开页只展示摘要。即使隐藏了顶栏，也能从插件详情打开完整编辑面板。
        if x.on && x.isle_expanded && x.panel == "custom" && !x.too_new() {
            r.btns(vec![(t!("menu.plugin.panel"), r.g.fg(), Act::PlugOpen(x.id.clone()))]);
            r.end();
        }
        let mut group_parent: Option<&str> = None;
        let mut group_top = 0.0f32;
        let mut group_bot = 0.0f32;
        let flush_group = |r: &Rows, parent: &mut Option<&str>, top: f32, bot: f32| {
            if parent.take().is_some() && !r.g.dry.get() && bot > top {
                let c = C { a: 0.55, ..r.g.accent };
                r.g.fill(R::new(r.cx + 33.0, top + 7.0, 3.0, (bot - top - 14.0).max(8.0)), 1.5, c);
            }
        };
        let shown = x.fields_shown(|k| self.cfg.val(&x.id, k));
        let multi = |r: &mut Rows| r.switch(t!("set.isle.multi"), t!("set.isle.multi.sub"), self.cfg.isle_multi, Act::Toggle("isle_multi"));
        let mut multi_shown = false;
        for (fi, root) in x.field_rows() {
            let f = &x.fields[fi];
            if !shown.get(fi).copied().unwrap_or(false) { continue; }
            if f.isle_multi {
                if !multi_shown {
                    flush_group(r, &mut group_parent, group_top, group_bot);
                    r.sub = false;
                    multi(r);
                    multi_shown = true;
                }
                if !self.cfg.isle_multi { continue; }
            }
            let parent = if f.isle_multi { Some(":isle_multi") } else { root.map(|i| x.fields[i].key.as_str()) };
            let is_sub = parent.is_some();
            if group_parent != parent {
                flush_group(r, &mut group_parent, group_top, group_bot);
            }
            r.sub = is_sub;
            let v = self.cfg.val(&x.id, &f.key).unwrap_or(&f.def);
            let k = f.key.clone();
            match &f.ctl {
                Ctl::Switch => r.switch(&f.name, "", v == "1", Act::PlugSet(k, if v == "1" { "0" } else { "1" }.into())),
                Ctl::Slider { lo, hi, unit, .. } => {
                    let held = p.slid.filter(|_| matches!(&p.drag, Some((_, Act::PlugSlide(key))) if key == &k));
                    let n = held.unwrap_or_else(|| v.parse().unwrap_or(*lo));
                    let position = (n as f64 - *lo as f64) / (*hi as f64 - *lo as f64);
                    r.slide_at(&f.name, position as f32, &format!("{n} {unit}"), Act::PlugSlide(k));
                }
                Ctl::Choice(c) if c.len() > 8 => {
                    let label = c.iter().find(|x| x.1 == v).map_or(v, |x| x.0.as_str());
                    r.choice_row(&f.name, label, v != f.def, Act::PlugFieldDrop(k));
                    r.more(&c.iter().map(|x| x.0.as_str()).collect::<Vec<_>>().join(" "));
                }
                Ctl::Choice(c) => { r.seg(&f.name, r.l(), &c.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), c.iter().position(|c| c.1 == v), |i| Act::PlugSet(k.clone(), c[i].1.clone())); }
                Ctl::Color => {
                    let cs: Vec<_> = std::iter::once(None).chain(ACCENTS.map(Some)).collect();
                    r.dots(&f.name, &cs, u32::from_str_radix(v.trim_start_matches('#'), 16).ok(), |c| Act::PlugSet(k.clone(), c.map(|c| format!("#{c:06X}")).unwrap_or_default()));
                }
                Ctl::Text => {
                    let focused = p.focus.as_ref() == Some(&k);
                    let cur = p.draft.as_deref().filter(|_| focused).unwrap_or(v);
                    if let Some(opts) = x.field_opts.get(&k).filter(|o| !o.is_empty()) {
                        let ph = opts.iter().find(|(_, val)| val.is_empty()).map(|(label, _)| label.as_str());
                        r.field_combo(&f.name, cur, ph, focused, Act::PlugFocus(k.clone()), Act::PlugFieldDrop(k));
                    } else {
                        r.text_field(&f.name, cur, focused, Act::PlugFocus(k), x.is_provider());
                    }
                }
            }
            if is_sub {
                if group_parent.is_none() {
                    group_parent = parent;
                    group_top = r.last;
                }
                group_bot = r.y;
            }
            // 跟在提供者的双行歌词选项下，切换灵动岛插件时沿用同一个开关。
            if v == "{lyric}" && matches!(f.ctl, Ctl::Choice(_)) && x.is_provider() && x.may("media") {
                r.sub = true;
                r.switch(t!("set.isle.lyric.progress"), t!("set.isle.lyric.progress.sub"),
                    self.cfg.isle_lyric_progress, Act::Toggle("isle_lyric_progress"));
                if is_sub { group_bot = r.y; }
            }
        }
        flush_group(r, &mut group_parent, group_top, group_bot);
        r.sub = false;
        r.end();
        if let Some(m) = (x.place == plugin::Place::Bar && !x.dresses()).then(|| crate::config::own(&x.id)).flatten() {
            let z = self.cfg.zone_of(m);
            r.seg(t!("set.plugins.where"), r.l(), &[t!("set.plugins.where.group"), t!("set.zone.left"), t!("set.zone.center"), t!("set.zone.right")], Some((z + 1) % 4), |i| Act::Place(m, (i + 3) % 4));
            r.end();
        }
        if x.cover && x.has_dock() && x.cover_player && !x.cover_hide {
            let mut buttons = vec![(t!("set.player.choose"), r.g.fg(), Act::PickPlayer)];
            if !self.cfg.idle_player.is_empty() { buttons.push((t!("set.reset"), r.g.fg(), Act::ResetPlayer)); }
            r.btns(buttons);
            r.note(if self.cfg.idle_player.is_empty() { t!("set.player.default") } else { &self.cfg.idle_player });
            r.end();
        }
        if x.panel == "custom" {
            self.hotkey_row(r, t!("set.hotkey.panel"), &format!(":plugin:{}", x.id));
            r.end();
        }
        if x.ext.dock.is_some() && x.place==plugin::Place::Bar {
            for (key,title,hidden) in [(":bar",t!("set.plugin.bar"),x.ext.hide_bar),(":dock",t!("set.plugin.dock"),x.ext.hide_dock)] {
                r.switch(title,"",!hidden,Act::PlugSet(key.into(),if hidden {"1"} else {"0"}.into()));
            }
            r.end();
        }
        for (id, title) in x.ext.commands() {
            self.hotkey_row(r, title, &format!(":command:{}:{id}",x.id));
            r.end();
        }
        if x.may("sound"){
            r.switch(t!("set.plugin.sound"),t!("set.plugin.sound.sub"),!x.ext.muted,Act::PlugSet(":sound".into(),if x.ext.muted{"1"}else{"0"}.into()));
            r.end();
        }
        if let Some(u)=x.ext.stats.as_deref() {self.plugin_usage(r,x,u);}
        for warning in &x.ext.diagnostics {r.note(warning);}
        for m in &x.replaces {
            if let Some(winner) = self.plugins.replacement(&self.cfg,m).map(|i| &self.plugins.list[i]).filter(|p|x.on && p.id!=x.id) {
                r.note(&format!("{m} → {}",winner.name));
            }
        }
        if x.is_slot() && self.plugins.list.iter().filter(|q| q.on && q.is_slot()).count() > 1 {
            r.note(t!("slot.shared"));
        }
        if !x.replaces.is_empty() { r.note(&t!("set.plugins.replaces", x.replaces.iter().filter_map(|m| MODS.iter().find(|k| k.0 == m)).map(|k| tr(k.1)).collect::<Vec<_>>().join("、"))); }
        if !x.looks.is_empty() { r.note(t!("set.plugins.theme")); }
        if !x.art.none() { r.note(t!("set.plugins.icons")); }
        if x.fields.iter().any(|f| f.ctl == Ctl::Text && x.field_shown(f, |k| self.cfg.val(&x.id, k))) { r.note(t!("set.field.note")); }
        if x.isle_on && x.joins() { r.switch(t!("set.isle.allow"), if self.plugins.isle().is_some() { t!("set.isle.allow.sub") } else { t!("set.isle.need") }, x.isle_ok, Act::IsleAllow(x.id.clone())); r.end(); }
        else if x.joins() && self.plugins.isle().is_none() { r.note(t!("set.isle.need")); }
        if x.is_provider() {
            let active = self.plugins.isle().is_some_and(|p| p.id == x.id);
            if x.on && !active { r.btns(vec![(t!("set.isle.select"), r.g.fg(), Act::PlugSet(plugin::PROVIDER.into(), x.id.clone()))]); }
            if active { r.note(t!("set.isle.active")); }
            if !multi_shown { multi(r); }
            r.switch(t!("set.isle.fullscreen"), t!("set.isle.fullscreen.sub"), self.cfg.isle_fullscreen, Act::Toggle("isle_fullscreen"));
            r.switch(t!("set.isle.motion"), t!("set.isle.motion.sub"), self.cfg.isle_motion, Act::Toggle("isle_motion"));
            r.dropdown(t!("set.isle.shots"), "isle_shot_secs", &["set.off", "set.sec.1", "set.sec.2", "set.sec.3", "set.sec.4", "set.sec.5"]);
            r.note(t!("set.isle.shots.sub"));
            r.switch(t!("set.isle.timers"), t!("set.isle.timers.sub"), self.cfg.isle_timers, Act::Toggle("isle_timers"));
            r.pick(t!("set.isle.dark"), "isle_dark_scope", &[t!("set.isle.dark.both"), t!("set.isle.dark.apps"), t!("set.isle.dark.system")]);
            let smart = self.cfg.val(plugin::ISLE_PREFS, plugin::ISLE_SMART) != Some("0");
            if active {
                self.hotkey_row(r, t!("set.hotkey.clips"), crate::island::CLIPS_KEY);
                r.switch(t!("set.hotkey.winv"), t!("set.hotkey.winv.sub"), self.cfg.win_v, Act::Toggle("win_v"));
                if self.cfg.win_v {
                    r.switch(t!("set.hotkey.winv.paste"), t!("set.hotkey.winv.paste.sub"), self.cfg.win_v_paste, Act::Toggle("win_v_paste"));
                }
            }
            r.switch(t!("set.isle.smart"), t!("set.isle.smart.sub"), smart, Act::PlugSet(plugin::ISLE_SMART.into(), if smart { "0" } else { "1" }.into()));
            self.isle_order(r);
            self.isle_hush(r);
        }
        if let Some(cur) = &x.nic {
            let set = |n: &str| Act::PlugSet(plugin::NIC.into(), n.into());
            let all = sys::NICS.lock().unwrap();
            r.head(t!("set.nic"));
            r.radio(t!("set.nic.auto"), t!("set.nic.auto.sub"), cur.is_empty(), set(""));
            for n in all.iter() { r.radio(&n.name, &if n.up { n.desc.clone() } else { t!("set.nic.off", n.desc) }, n.name == *cur, set(&n.name)); }
            // 选的那块不在了：仍然列出来，看得出现在选的是什么
            if !cur.is_empty() && !all.is_empty() && !all.iter().any(|n| n.name == *cur) { r.radio(cur, t!("set.nic.gone"), true, set(cur)); }
            r.end();
        }
        if !tip.in_store && !x.about.is_empty() {
            r.head(t!("set.store.about"));
            draw_paragraphs(r, &x.about);
        }
        if tip.up.is_none() {
            let cur_news: Option<(&str, &[String])> = if !x.news.is_empty() {
                Some((x.version.as_str(), &x.news))
            } else {
                tip.same_news.as_ref().map(|(v, n)| (v.as_str(), n.as_slice()))
            };
            if let Some((ver, news)) = cur_news {
                r.head(&news_heading(ver));
                draw_bullets(r, news, false, None);
                r.end();
            }
        }
        let plug_notes: &[String] = if !x.notes.is_empty() { &x.notes } else { &tip.notes };
        if !plug_notes.is_empty() {
            r.head(t!("set.store.notes"));
            draw_bullets(r, plug_notes, false, None);
            r.end();
        }
        if !x.err.is_empty() { r.note(&x.err); }
        if x.too_new() && x.err.is_empty() { r.note(t!("set.plugins.old")); }
        if !x.perms.is_empty() { r.note(&t!("set.plugins.perms", plugin::perm_text(&x.perms))); } else if !x.js.is_empty() { r.note(t!("set.plugins.noperms")); }
        if x.search { r.note(t!("set.plugins.search")); }
        if !x.run.is_empty() { r.note(&t!("set.plugins.run", x.run)); r.note(t!("set.plugins.raw")); }
        let log = crate::plog::last(&x.id, 8);
        if !log.is_empty() { r.note(t!("set.plugins.log")); for l in &log { r.note(l); } }
        if x.dir.as_os_str().is_empty() { return; }
        let mut buttons = vec![];
        if tip.in_store {
            buttons.push((t!("set.plugins.detail"), r.g.fg(), Act::PlugPage(crate::store::detail_page(&x.id))));
        }
        buttons.push((t!("set.reset"), r.g.fg(), Act::PlugReset));
        buttons.push((t!("set.plugins.folder"), r.g.fg(), Act::Launch(x.dir.to_string_lossy().into(), String::new())));
        let instance=x.dir.file_name().is_some_and(|n|n.to_string_lossy()!=x.id);
        if !instance {
            buttons.push((t!("set.uninstall"), if busy { r.g.fg2() } else { rgba(0xFF453A, 1.0) }, if busy { Act::None } else { Act::PlugDrop(x.id.clone()) }));
        }
        r.btns(buttons);
        if !instance {r.note(t!("set.uninstall.note"));}
    }

    /// 灵动岛的设置页：哪些活动能上岛、谁在前
    fn isle_order(&self, r: &mut Rows) {
        let g = r.g;
        // 没装能上岛的插件就没什么可排
        let v = self.plugins.isle_line();
        if v.len() < 2 { return; }
        r.head(t!("set.isle.order"));
        for (n, id) in v.iter().enumerate() {
            let y = r.y;
            match self.plugins.list.iter().find(|p| p.id == *id) {
                Some(p) => {
                    let sub = if !p.on { t!("set.isle.off") } else if p.desc.is_empty() { t!("set.plugins.nodesc") } else { &p.desc };
                    // 只能待在岛上的插件，关掉它就是停用
                    let (on, act) = if p.isle_on { (p.isle_ok, Act::IsleAllow(p.id.clone())) } else { (p.on, Act::Plug(p.id.clone())) };
                    r.switch_in(&p.name, sub, r.w - 176.0, on, act);
                }
                None => {
                    r.row();
                    r.seen(t!("set.isle.music"), t!("set.isle.music.sub"));
                    g.text(t!("set.isle.music"), R::new(r.x(), y + 7.0, r.w - 176.0, 20.0), LABEL_SIZE, false, Al::L, g.fg());
                    g.text(t!("set.isle.music.sub"), R::new(r.x(), y + 26.0, r.w - 176.0, 16.0), 11.0, false, Al::L, g.fg2());
                    r.y = y + 50.0;
                }
            }
            r.shut();
            for (k, (c, d)) in [(0xE70E, -1), (0xE70D, 1)].into_iter().enumerate() {
                if if d < 0 { n == 0 } else { n + 1 == v.len() } { continue; }
                let q = R::new(r.e() - 106.0 + k as f32 * 28.0, y + 11.0, 28.0, 28.0);
                if r.over(q) { g.fill(q, 14.0, g.hover()); }
                g.glyph(c, q, 10.0, g.fg2());
                r.hit(q, Act::IsleShift(id.to_string(), d));
            }
        }
        r.end();
        r.note(t!("set.isle.order.note"));
    }

    /// 灵动岛的设置页：视频要不要上岛，哪些应用的播放、进度不上岛
    fn isle_hush(&self, r: &mut Rows) {
        let val = |k| self.cfg.val(plugin::ISLE_PREFS, k).unwrap_or("");
        r.head(t!("set.isle.hush"));
        let on = val(plugin::ISLE_VIDEO) == "1";
        r.switch(t!("set.isle.video"), t!("set.isle.video.sub"), on, Act::PlugSet(plugin::ISLE_VIDEO.into(), if on { "0" } else { "1" }.into()));
        for (job, k, sub) in [(false, plugin::ISLE_NOPLAY, t!("set.isle.hush.play")), (true, plugin::ISLE_NOJOB, t!("set.isle.hush.job"))] {
            for (app, name) in crate::island::hush_list(val(k)) { r.switch(name, sub, false, Act::IsleHush(job, app.into(), name.into())); }
        }
        r.end();
        r.note(t!("set.isle.hush.note"));
    }

    /// 插件商店：清单、下载源（复用单帧 Arc 快照，两遍排版完全一致且不持锁绘制）
    fn page_store(&self, r: &mut Rows, p: &Popup) {
        use crate::store::{self, Have};
        let g = r.g;
        with_frame_shop(|s| {
        r.y += 4.0;
        let src = self.store_src();
        if p.sec == 1 {
            r.seg(t!("set.source"), r.l() - 70.0, &store::SOURCES.map(tr), Some(src), |i| Act::PlugSet("source".into(), i.to_string()));
            if src == 5 { r.field(t!("set.source.url"), self.cfg.val(store::PAGE, "url").unwrap_or(""), p.focus.as_deref() == Some("url"), Act::PlugFocus("url".into())); }
            r.note(match src {
                1 => t!("set.source.github"),
                3 => t!("set.source.m1"),
                4 => t!("set.source.m2"),
                5 => t!("set.source.own"),
                2 => t!("set.source.cdn"),
                _ if crate::dist::on(crate::dist::Role::Store) => t!("set.source.auto.cn"),
                _ => t!("set.source.auto"),
            });
            r.y += 6.0;
        }
        for (id, why) in s.banned.iter() { r.note(&t!("set.store.banned", self.plug_name(id), why)); }
        if s.look && !s.loading && s.err.is_empty() { r.note(t!("set.store.look")); }
        if !s.err.is_empty() { r.note(&s.err); }
        if !s.oops.is_empty() { r.note(&s.oops); }
        if s.late && !s.loading && s.err.is_empty() { r.note(t!("set.store.late")); }
        if s.list.is_empty() { r.note(if s.loading { t!("set.store.loading") } else if s.err.is_empty() { t!("set.store.empty") } else { "" }); }
        r.end();
        let hot = self.cfg.val(store::PAGE, "sort") == Some("hot");
        // 清单更新后分类可能消失，按「全部」展示。
        let kinds = s.kinds(&s.list.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>());
        let pick = if p.shop == store::HAVE || p.shop == store::BEST && s.list.iter().any(|e| e.best.is_some()) || kinds.iter().any(|k| k.0 == p.shop) { p.shop.as_str() } else { "" };
        // 推荐的插件单独放在最上面；搜索、选分类时和别的一样
        let top = s.list.iter().find(|e| pick.is_empty() && p.query.trim().is_empty() && e.id == s.top);
        let mut found: Vec<&store::Entry> = s.list.iter().filter(|e| s.fits(e, pick, &p.query) && !top.is_some_and(|t| t.id == e.id)).collect();
        store::sort(&mut found, hot);
        let (cols, cw) = r.cells(230.0, 2, 3);
        let (ph, ch) = (118.0, 210.0);
        let px = |n: f32| (n * self.scale).round() as i32;
        // 系统关了动画就不闪
        let calm = !self.fx_ok();
        // 图片：(位图, 淡入到几分, 还在加载)；已缓存但解码失败直接退回静态占位，不再死循环闪烁
        let load = |id: &str, f: &Option<store::File>, n: f32| -> (Option<_>, f32, bool) {
            let Some(f) = f else { return (None, 1.0, false) };
            let cached = s.pics.contains(&f.sha);
            let b = if cached { self.icons.pic(&store::pic(f).to_string_lossy(), px(n)) } else if !store::want(s, self.ctl.0 as isize, id, f, src, self.cfg.val(store::PAGE, "url").unwrap_or("")) { return (None, 1.0, false) } else { None };
            let mut seen = self.seen.borrow_mut();
            if b.is_none() {
                seen.remove(&f.sha);
                return if cached { (None, 1.0, false) } else { (None, 0.0, true) };
            }
            let k = if calm { 1.0 } else { (seen.entry(f.sha.clone()).or_insert_with(std::time::Instant::now).elapsed().as_secs_f32() / 0.28).min(1.0) };
            (b, 1.0 - (1.0 - k).powi(3), k < 1.0)
        };
        // 插件没带预览图，或者没下载到：深色底上放它的图标，不像是图片坏了
        let cover = |e: &store::Entry, q: R, rad: f32| {
            g.fill(q, rad, rgba(0x232845, 1.0));
            g.wash(q, rad, &[rgba(0x5661A8, 0.75), rgba(0x5661A8, 0.0)]);
            let n = (q.h * 0.46).round();
            let k = R::new(q.x + (q.w - n) / 2.0, q.y + (q.h - n) / 2.0, n, n);
            match load(&e.id, &e.icon, n) { (Some(b), k1, _) => g.image_in(&b, k, 0.0, k1), _ => g.glyph(0xEA86, k, n * 0.6, rgba(0xFFFFFF, 0.6)) }
        };
        // 作者和版本
        let by = |e: &store::Entry| { let n = if e.by.is_empty() { t!("set.store.noauthor") } else { &e.by }; if e.version.is_empty() { n.to_string() } else { format!("{n} · {}", e.version) } };
        // 没装过或要更新，但这个程序太旧
        let stuck = |e: &store::Entry| e.too_new() && !matches!(e.have, Have::Same | Have::Newer);
        // 点过一次、等着确认的：把要紧的都写出来
        let asked = |e: &store::Entry| !s.ask.is_empty() && s.ask == crate::catalog::key(e);
        let quiz = |e: &store::Entry, q: R, rad: f32| {
            g.fill(q, rad, rgba(0x14161F, 0.95));
            let p = e.pick.as_ref();
            let mut v = vec![(by(e), true), (p.map_or("", |p| p.repo()).to_string(), false)];
            if crate::catalog::risky(e) { v.push((t!("set.store.ask.run").into(), true)); }
            if let Some(p) = p.filter(|p| !p.more.is_empty()) { let t = plugin::perm_text(&plugin::perms(&p.more.join(","))); v.push((if t.is_empty() { t!("set.store.ask.more").into() } else { t!("set.store.ask.perm", t) }, true)); }
            if e.have == Have::Edited { v.push((t!("set.store.ask.edited").into(), true)); }
            let mut y = q.y + 7.0;
            for (t, hot) in v { for l in crate::panel::wrap(g, &t, 11.0, q.w - 20.0, 2) { if y + 15.0 > q.y + q.h { return; } g.text(&l, R::new(q.x + 10.0, y, q.w - 14.0, 15.0), 11.0, false, Al::L, rgba(0xFFFFFF, if hot { 0.95 } else { 0.65 })); y += 15.0; } y += 2.0; }
        };
        // 会运行脚本或带 run 权限保留显著警示，含 external-open 与其他权限用不截断短词胶囊展示，完整说明放详情页
        let badge_tag = |e: &store::Entry, max_w: f32| -> String {
            if e.run || e.perms.iter().any(|p| p == "run") { return t!("set.store.script").to_string(); }
            let mut tags: Vec<&str> = Vec::new();
            if e.pick.as_ref().is_some_and(|pk| pk.caps.iter().any(|c| c == "external-open")) {
                tags.push(plugin::perm_short("run"));
            }
            for p in &e.perms {
                let s = plugin::perm_short(p);
                if !tags.contains(&s) { tags.push(s); }
            }
            if tags.is_empty() { return String::new(); }
            let fits = |s: &str| g.width(s, 10.5, false) + 16.0 <= max_w;
            if tags.len() <= 2 {
                let all = tags.join(" · ");
                if fits(&all) { return all; }
                if tags.len() == 2 {
                    let one = format!("{} +1", tags[0]);
                    if fits(&one) { return one; }
                }
                return tags[0].to_string();
            }
            let two = format!("{} · {} +{}", tags[0], tags[1], tags.len() - 2);
            if fits(&two) { return two; }
            let one = format!("{} +{}", tags[0], tags.len() - 1);
            if fits(&one) { return one; }
            tags[0].to_string()
        };
        // 按钮：(文字, 是否显眼, 动作)
        let deed = |e: &store::Entry| match e.have {
            _ if s.busy.as_deref() == Some(e.id.as_str()) => (t!("set.store.busy"), false, Act::None),
            Have::No | Have::Differs | Have::Edited if s.look => (t!("set.store.get"), false, Act::None),
            _ if asked(e) => (t!("set.store.ask.go"), true, Act::StoreGet(e.id.clone())),
            Have::No => (t!("set.store.get"), true, Act::StoreGet(e.id.clone())),
            _ if e.newer(self.plugins.list.iter().find(|x| x.id == e.id).map_or("", |x| &x.version)) => (t!("store.update"), true, Act::StoreGet(e.id.clone())),
            _ if self.plugins.list.iter().any(|x| x.id == e.id && x.on) => (t!("set.store.prefs"), false, Act::PlugPage(e.id.clone())),
            _ => (t!("set.enable"), false, Act::Plug(e.id.clone())),
        };
        if let Some(e) = top {
            // 推荐来自当前清单。搜索或筛选后回到普通卡片，安装确认仍使用原来的权限提示。
            let compact = r.bot - r.top < 440.0 && !asked(e);
            let c = R::new(r.cx + 18.0, r.y, r.w - 36.0, if compact { 104.0 } else { 158.0 });
            r.y += c.h + 12.0;
            if c.y <= r.bot && c.y + c.h >= r.top && !g.dry.get() {
                r.hit(c, Act::PlugPage(store::detail_page(&e.id)));
                let up = r.warm(&e.id, c, calm);
                let c = R { y: c.y - 2.0 * up, ..c };
                market::backdrop(g, c);
                let art = R::new(c.x + c.w * 0.54, c.y + 8.0, c.w * 0.46 - 14.0, c.h - 16.0);
                if asked(e) {
                    quiz(e, art, 12.0);
                } else if e.id == "island" {
                    market::island(g, art);
                } else {
                    let (pic, k, busy) = load(&e.id, &e.preview, art.w);
                    if busy && !calm { self.shimmer.set(true); }
                    if let Some(b) = pic { g.image_fill(&b, art, 12.0, k, 1.0 + 0.04 * up); }
                    else { cover(e, art, 12.0); }
                }
                let (x, y) = (c.x + 22.0, c.y + if compact { 8.0 } else { 14.0 });
                let w = art.x - x - 12.0;
                let white = rgba(0xFFFFFF, 1.0);
                g.text(&e.name, R::new(x, y, w, 30.0), if compact { PAGE_TITLE } else { 18.0 }, true, Al::L, white);
                let tag = badge_tag(e, w);
                if !compact {
                    let ink = g.ink.replace(1);
                    let meta = format!("{} · {}", by(e), t!("set.store.times", store::times(e.installs)));
                    r.maker(R::new(x, y + 30.0, w, 17.0), &meta, e.page());
                    g.ink.set(ink);
                }
                let desc = if compact && !tag.is_empty() { &tag } else { &e.desc };
                for (i, line) in crate::panel::wrap_kept(g, desc, 12.0, w, if compact || !tag.is_empty() { 1 } else { 2 }).iter().enumerate() {
                    g.text(line, R::new(x, y + if compact { 30.0 } else { 50.0 } + i as f32 * 17.0, w, 17.0), 12.0, false, Al::L, rgba(0xFFFFFF, 0.94));
                }
                if !compact && !tag.is_empty() { g.text(&tag, R::new(x, y + 68.0, w, 17.0), 11.5, true, Al::L, rgba(0xFFDE9A, 1.0)); }
                let details = t!("set.store.details");
                let b = R::new(x, c.y + c.h - if compact { 40.0 } else { 48.0 }, g.width(details, 12.5, true).ceil() + 30.0, 29.0);
                g.fill(b, 14.5, rgba(0xFFFFFF, if r.over(b) { 0.86 } else { 1.0 }));
                g.text(details, b, 12.5, true, Al::C, rgba(0x121956, 1.0));
                let (label, _, act) = deed(e);
                let next = R::new(b.x + b.w + 9.0, b.y, w - b.w - 9.0, b.h);
                if stuck(e) {
                    g.text(t!("set.store.old"), next, 11.0, true, Al::L, rgba(0xFFDE9A, 1.0));
                } else {
                    let b = R { w: (g.width(label, 12.5, true) + 30.0).min(next.w), ..next };
                    g.fill(b, 14.5, rgba(0xFFFFFF, if r.over(b) { 0.28 } else { 0.15 }));
                    g.stroke(b.inset(0.5), 14.0, rgba(0xFFFFFF, 0.46), 1.0);
                    g.text(label, b, 12.5, true, Al::C, if matches!(act, Act::None) { rgba(0xFFFFFF, 0.58) } else { white });
                    r.hit(b, act);
                }
            }
        }
        if !s.list.is_empty() {
            let v: Vec<_> = [(String::new(), t!("apps.tab.all").to_string(), s.list.len()), (store::BEST.into(), t!("set.store.best").to_string(), s.list.iter().filter(|e| e.best.is_some()).count()), (store::HAVE.into(), t!("set.store.installed").to_string(), s.list.iter().filter(|e| e.have != Have::No).count())].into_iter().chain(kinds).collect();
            r.chips(&v, pick, Act::StoreTab);
        }
        if found.is_empty() && top.is_none() && !s.list.is_empty() {
            let t = if !p.query.trim().is_empty() { t!("set.store.nomatch") } else if pick == store::HAVE { t!("set.store.noinstalled") } else { t!("set.store.nokind") };
            g.text(t, R::new(r.cx + 18.0, r.y + 30.0, r.w - 36.0, 24.0), LABEL_SIZE, false, Al::C, g.fg2());
            r.y += 90.0;
        }
        for (i, e) in found.iter().enumerate() {
            let c = R::new(r.cx + 18.0 + (i % cols) as f32 * (cw + 12.0), r.y + (i / cols) as f32 * (ch + 12.0), cw, ch);
            // 懒加载：只取看得见的和紧挨着的一排，其余的滚动到了再说
            if c.y > r.bot + ch || c.y + c.h < r.top - ch { continue; }
            let (shot_b, shot_k, m1) = load(&e.id, &e.preview, cw);
            let (icon_b, icon_k, m2) = load(&e.id, &e.icon, 34.0);
            if c.y > r.bot || c.y + c.h < r.top { continue; }
            if (m1 || m2) && !calm { self.shimmer.set(true); }
            // 鼠标移上来：浮起一点，预览图略微放大；点卡片本体进入商店详情页，按钮和作者外链后压入仍优先直达
            r.hit(c, Act::PlugPage(store::detail_page(&e.id)));
            let up = r.warm(&e.id, c, calm);
            let c = R { y: c.y - 3.0 * up, ..c };
            let (t, main, act) = deed(e);
            float(g, c, 12.0, up);
            let shot = R::new(c.x, c.y, c.w, ph);
            // 流光从左上往右下依次扫过
            let wave = ((self.born.elapsed().as_secs_f32() / 1.3 + 1.0 - (i % cols + i / cols) as f32 * 0.09).fract() * 1.25).min(1.0);
            let hold = |q: R, rad: f32, busy: bool| if busy && !calm { g.shine(q, rad, wave) } else { g.fill(q, rad, g.track()) };
            if shot_k < 1.0 { hold(shot, 12.0, m1); }
            match &shot_b { Some(b) => g.image_fill(b, shot, 12.0, shot_k, 1.0 + 0.05 * up), None if !m1 => cover(e, shot, 12.0), _ => {} }
            if asked(e) { quiz(e, shot, 12.0); }
            if up > 0.0 { g.stroke(c.inset(0.75), 11.25, C { a: 0.6 * up, ..g.accent }, 1.5); }
            let max_tag_w = (c.w - 16.0 - if e.best.is_some() { g.width(t!("set.store.best"), 10.5, true) + 22.0 } else { 0.0 }).max(48.0);
            let tag = if asked(e) { String::new() } else { badge_tag(e, max_tag_w) };
            if !asked(e) {
                if e.best.is_some() {
                    let t = t!("set.store.best");
                    let q = R::new(c.x + 8.0, c.y + 8.0, g.width(t, 10.5, true) + 16.0, 20.0);
                    g.fill(q, 10.0, rgba(0xFFB020, 1.0));
                    g.text(t, q, 10.5, true, Al::C, rgba(0x3A2500, 1.0));
                }
                {
                    let t = t!("set.store.times", store::times(e.installs));
                    let w = g.width(&t, 10.5, false) + 16.0;
                    let q = R::new(c.x + 8.0, c.y + ph - 28.0, w, 20.0);
                    g.fill(q, 10.0, rgba(0, 0.55));
                    g.text(&t, q, 10.5, false, Al::C, rgba(0xFFFFFF, 0.95));
                }
            }
            if !tag.is_empty() {
                let w = (g.width(&tag, 10.5, false) + 16.0).min(max_tag_w);
                let q = R::new(c.x + c.w - 8.0 - w, c.y + 8.0, w, 20.0);
                g.fill(q, 10.0, rgba(0, 0.55));
                g.text(&tag, q, 10.5, false, Al::C, rgba(0xFFFFFF, 0.95));
            }
            let q = R::new(c.x + 10.0, c.y + ph + 10.0, 34.0, 34.0);
            if icon_b.is_none() && m2 { hold(q, 8.0, true); }
            match &icon_b { Some(b) => g.image_in(b, q, 0.0, icon_k), None if m2 => {} None => { g.fill(q, 8.0, g.track()); g.text(&e.name.chars().take(1).collect::<String>(), q, 15.0, true, Al::C, g.fg2()); } }
            g.text(&e.name, R::new(q.x + 42.0, q.y, cw - 126.0, 19.0), LABEL_SIZE, true, Al::L, g.fg());
            r.maker(R::new(q.x + 42.0, q.y + 18.0, cw - 126.0, 15.0), &by(e), e.page());
            let bt = R::new(c.x + c.w - 66.0, q.y + 4.0, 56.0, 26.0);
            // 按钮的位置写不下这句，放在说明的第二行
            let stuck = stuck(e);
            if stuck { g.text(t!("set.store.old"), R::new(c.x + 11.0, q.y + 56.0, cw - 18.0, 15.0), 11.0, true, Al::L, rgba(0xFF9F0A, 1.0)); } else if main {
                g.fill(bt, 13.0, g.accent);
                if r.over(bt) { g.fill(bt, 13.0, rgba(0xFFFFFF, 0.14)); }
                g.text(t, bt, 12.5, true, Al::C, rgba(0xFFFFFF, 1.0));
                r.hit(bt, act);
            } else { r.btn(bt, t, if matches!(act, Act::None) { g.fg2() } else { g.fg() }, act); }
            for (n, l) in crate::panel::wrap_kept(g, &e.desc, 11.0, cw - 22.0, if stuck { 1 } else { 2 }).iter().enumerate() { g.text(l, R::new(c.x + 11.0, q.y + 41.0 + n as f32 * 15.0, cw - 18.0, 15.0), 11.0, false, Al::L, g.fg2()); }
        }
        r.y += found.len().div_ceil(cols) as f32 * (ch + 12.0);
        r.end();
        r.btns(vec![(if s.loading { t!("set.store.refreshing") } else { t!("set.store.refresh") }, g.fg(), Act::StoreList), (t!("set.store.submit"), g.fg(), Act::Launch(store::HOME.into(), String::new()))]);
        let on = self.store_tally();
        r.switch(t!("set.store.count"), t!("set.store.count.sub"), on, Act::PlugSet("count".into(), if on { "0" } else { "1" }.into()));
        r.end();
        r.note(t!("set.store.note1"));
        r.note(t!("set.store.note2"));
        });
    }

    /// 商店插件详情页：复用单帧 Arc 快照无锁绘制，不克隆 Entry，展示头图、完整说明、统一风险与逐项白话权限、仓库与安装管理
    fn page_store_item(&self, r: &mut Rows, id: &str, _p: &Popup) {
        use crate::store::{self, Have};
        let g = r.g;
        let src = self.store_src();
        with_frame_shop(|s| {
        let Some(e) = s.list.iter().find(|e| e.id == id) else {
            r.y += 10.0;
            r.note(if s.loading { t!("set.store.loading") } else if !s.err.is_empty() { s.err.as_str() } else { t!("set.store.nomatch") });
            r.btns(vec![(t!("set.store"), g.fg(), Act::PlugPage(store::PAGE.into()))]);
            return;
        };
        let kind_label = s.label(&e.kind);
        let banned_why = s.banned.iter().find(|b| b.0 == id).map(|b| b.1.as_str());
        let oops = (s.oops_id == id && !s.oops.is_empty()).then_some(s.oops.as_str());
        let list_err = (!s.err.is_empty()).then_some(s.err.as_str());
        let (loading, look, top_id, ask_key, busy_id) = (s.loading, s.look, s.top.as_str(), s.ask.as_str(), s.busy.as_deref());
        let prev_cached = e.preview.as_ref().is_some_and(|f| s.pics.contains(&f.sha));
        let icon_cached = e.icon.as_ref().is_some_and(|f| s.pics.contains(&f.sha));
        let px = |n: f32| (n * self.scale).round() as i32;
        let calm = !self.fx_ok();
        let own_url = self.cfg.val(store::PAGE, "url").unwrap_or("");
        let load = |f: &Option<store::File>, cached: bool, n: f32| -> (Option<_>, f32, bool) {
            let Some(f) = f else { return (None, 1.0, false) };
            let b = if cached {
                self.icons.pic(&store::pic(f).to_string_lossy(), px(n))
            } else {
                if !store::want(s, self.ctl.0 as isize, &e.id, f, src, own_url) { return (None, 1.0, false); }
                None
            };
            let mut seen = self.seen.borrow_mut();
            if b.is_none() {
                seen.remove(&f.sha);
                return if cached { (None, 1.0, false) } else { (None, 0.0, true) };
            }
            let k = if calm { 1.0 } else { (seen.entry(f.sha.clone()).or_insert_with(std::time::Instant::now).elapsed().as_secs_f32() / 0.28).min(1.0) };
            (b, 1.0 - (1.0 - k).powi(3), k < 1.0)
        };
        let by = { let n = if e.by.is_empty() { t!("set.store.noauthor") } else { &e.by }; if e.version.is_empty() { n.to_string() } else { format!("{n} · {}", e.version) } };
        let stuck = e.too_new() && !matches!(e.have, Have::Same | Have::Newer);
        let asked = !ask_key.is_empty() && ask_key == crate::catalog::key(e);
        let any_busy = busy_id.is_some();
        let is_busy = busy_id == Some(e.id.as_str());
        let inst = self.plugins.list.iter().find(|x| x.id == e.id);
        let (bt_label, main, act) = match e.have {
            _ if is_busy => (t!("set.store.busy"), false, Act::None),
            Have::No | Have::Differs | Have::Edited if look => (t!("set.store.get"), false, Act::None),
            _ if asked => (t!("set.store.ask.go"), true, Act::StoreGet(e.id.clone())),
            Have::No => (t!("set.store.get"), true, Act::StoreGet(e.id.clone())),
            _ if e.newer(inst.map_or("", |x| &x.version)) => (t!("store.update"), true, Act::StoreGet(e.id.clone())),
            _ if inst.is_some_and(|x| x.on) => (t!("set.store.prefs"), false, Act::PlugPage(e.id.clone())),
            _ => (t!("set.enable"), false, Act::Plug(e.id.clone())),
        };

        // 顶部头图与操作摘要卡
        let cw = r.w - 36.0;
        let ph = (cw * 0.36).round().clamp(144.0, 192.0);
        let head_h = 74.0;
        let c = R::new(r.cx + 18.0, r.y + 4.0, cw, ph + head_h);
        let hero_vis = c.y <= r.bot && c.y + c.h >= r.top;
        let (shot_b, shot_k, m1) = if hero_vis { load(&e.preview, prev_cached, cw) } else { (None, 1.0, false) };
        let (icon_b, icon_k, m2) = if hero_vis { load(&e.icon, icon_cached, 44.0) } else { (None, 1.0, false) };
        if hero_vis && (m1 || m2) && !calm { self.shimmer.set(true); }
        let wave = ((self.born.elapsed().as_secs_f32() / 1.3).fract() * 1.25).min(1.0);
        let hold = |q: R, rad: f32, busy: bool| if busy && !calm { g.shine(q, rad, wave) } else { g.fill(q, rad, g.track()) };
        float(g, c, 14.0, 0.0);
        let shot = R::new(c.x, c.y, c.w, ph);
        let shot_top = R::new(c.x, c.y, c.w, ph + 14.0);
        g.clip(Some(shot));
        if shot_k < 1.0 { hold(shot_top, 14.0, m1); }
        match &shot_b {
            Some(b) => g.image_fill(b, shot_top, 14.0, shot_k, 1.0),
            None if !m1 => {
                g.fill(shot_top, 14.0, rgba(0x232845, 1.0));
                g.wash(shot_top, 14.0, &[rgba(0x5661A8, 0.75), rgba(0x5661A8, 0.0)]);
                let n = (shot.h * 0.42).round();
                let k = R::new(shot.x + (shot.w - n) / 2.0, shot.y + (shot.h - n) / 2.0, n, n);
                match &icon_b { Some(b) => g.image_in(b, k, 0.0, icon_k), None => g.glyph(0xEA86, k, n * 0.6, rgba(0xFFFFFF, 0.6)) }
            }
            _ => {}
        }
        g.clip(None);
        g.fill(R::new(c.x, c.y + ph, c.w, 0.7), 0.0, g.line());
        let mut bx = c.x + 12.0;
        if e.best.is_some() {
            let t = t!("set.store.best");
            let w = g.width(t, 10.5, true) + 16.0;
            let q = R::new(bx, c.y + 12.0, w, 20.0);
            g.fill(q, 10.0, rgba(0xFFB020, 1.0));
            g.text(t, q, 10.5, true, Al::C, rgba(0x3A2500, 1.0));
            bx += w + 6.0;
        }
        if top_id == e.id {
            let t = t!("set.store.top");
            let w = g.width(t, 10.5, true) + 16.0;
            let q = R::new(bx, c.y + 12.0, w, 20.0);
            g.fill(q, 10.0, g.accent);
            g.text(t, q, 10.5, true, Al::C, rgba(0xFFFFFF, 1.0));
        }
        let iq = R::new(c.x + 16.0, c.y + ph + 15.0, 44.0, 44.0);
        if icon_b.is_none() && m2 { hold(iq, 10.0, true); }
        match &icon_b {
            Some(b) => g.image_in(b, iq, 0.0, icon_k),
            None if m2 => {}
            None => {
                g.fill(iq, 10.0, g.track());
                g.text(&e.name.chars().take(1).collect::<String>(), iq, 18.0, true, Al::C, g.fg2());
            }
        }
        let bt_w = if stuck { g.width(t!("set.store.old"), 11.5, true) + 8.0 } else { (g.width(bt_label, 12.5, true) + 32.0).max(76.0) };
        let bt = R::new(c.x + c.w - 16.0 - bt_w, c.y + ph + 22.0, bt_w, 30.0);
        if stuck {
            g.text(t!("set.store.old"), bt, 11.5, true, Al::R, rgba(0xFF9F0A, 1.0));
        } else if main {
            g.fill(bt, 15.0, g.accent);
            if r.over(bt) { g.fill(bt, 15.0, rgba(0xFFFFFF, 0.14)); }
            g.text(bt_label, bt, 12.5, true, Al::C, rgba(0xFFFFFF, 1.0));
            r.hit(bt, act.clone());
        } else {
            r.btn(bt, bt_label, if matches!(act, Act::None) { g.fg2() } else { g.fg() }, act.clone());
        }
        let tx = iq.x + iq.w + 12.0;
        let tw = (bt.x - tx - 14.0).max(80.0);
        g.text(&e.name, R::new(tx, c.y + ph + 15.0, tw, 22.0), GROUP_TITLE, true, Al::L, g.fg());
        let sub = [by, kind_label.clone(), t!("set.store.times", store::times(e.installs))].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
        g.text(&sub, R::new(tx, c.y + ph + 40.0, tw, 18.0), 12.0, false, Al::L, g.fg2());
        r.y = c.y + c.h + 12.0;

        if look && !loading && list_err.is_none() { r.note(t!("set.store.look")); }
        if let Some(why) = banned_why { r.note(&t!("set.store.banned", e.name, why)); }
        if asked {
            let mut warns: Vec<String> = vec![];
            if crate::catalog::risky(e) { warns.push(t!("set.store.ask.run").into()); }
            if let Some(pk) = e.pick.as_ref().filter(|pk| !pk.more.is_empty()) {
                let pt = plugin::perm_text(&plugin::perms(&pk.more.join(",")));
                warns.push(if pt.is_empty() { t!("set.store.ask.more").into() } else { t!("set.store.ask.perm", pt) });
            }
            if e.have == Have::Edited { warns.push(t!("set.store.ask.edited").into()); }
            if !warns.is_empty() {
                r.row();
                let mw = r.e() - r.x();
                let mut ly = r.y + 10.0;
                for w in &warns {
                    for l in crate::panel::wrap_kept(g, w, 12.0, mw, 4).iter() {
                        g.text(l, R::new(r.x(), ly, mw, 18.0), 12.0, true, Al::L, rgba(0xFF9F0A, 1.0));
                        ly += 18.0;
                    }
                    ly += 2.0;
                }
                r.y = (ly + 8.0).max(r.y + 40.0);
                r.end();
            }
        }
        if let Some(oops) = oops { r.note(oops); }
        if let Some(err) = list_err { r.note(err); }

        // 完整简介、作者备注与版本更新内容（严格按版本号对齐，不将旧版或本地开发版更新说明误标到商店不同版本上）
        let mw = r.e() - r.x();
        let has_update = inst.is_some() && (is_busy || (!look && e.newer(inst.map_or("", |x| &x.version))));
        let desc_fallback = [if e.desc.is_empty() { t!("set.plugins.nodesc").to_string() } else { e.desc.clone() }];
        let about_paras: &[String] = if !e.about.is_empty() {
            &e.about
        } else if let Some(x) = inst.filter(|x| !x.about.is_empty()) {
            &x.about
        } else {
            &desc_fallback
        };
        let notes_list: &[String] = if !e.notes.is_empty() {
            &e.notes
        } else if let Some(x) = inst.filter(|x| !x.notes.is_empty()) {
            &x.notes
        } else {
            &[]
        };
        let (news_list, news_ver): (&[String], &str) = if !e.news.is_empty() {
            (&e.news, e.version.as_str())
        } else if !has_update {
            if let Some(x) = inst.filter(|x| !x.news.is_empty() && versions_match_for_news(&x.version_key, &e.version_key, e.have)) {
                (&x.news, x.version.as_str())
            } else {
                (&[], "")
            }
        } else {
            (&[], "")
        };
        if has_update && !news_list.is_empty() {
            r.head(&news_heading(news_ver));
            draw_bullets(r, news_list, true, None);
            r.end();
        }
        r.head(t!("set.store.about"));
        draw_paragraphs(r, about_paras);
        if !notes_list.is_empty() {
            r.head(t!("set.store.notes"));
            draw_bullets(r, notes_list, false, None);
            r.end();
        }
        if !has_update && !news_list.is_empty() {
            r.head(&news_heading(news_ver));
            draw_bullets(r, news_list, false, None);
            r.end();
        }

        // 权限与运行方式：与 catalog::risky 统一口径，高风险警示与声明权限分开展示
        r.head(t!("set.store.perms"));
        let has_ext_open = e.pick.as_ref().is_some_and(|pk| pk.caps.iter().any(|c| c == "external-open"));
        let is_risky = crate::catalog::risky(e);
        if e.run || has_ext_open {
            r.row();
            let title = if e.run { t!("set.store.script") } else { plugin::perm_short("run") };
            let sub_lines = crate::panel::wrap_kept(g, t!("set.store.ask.run"), 11.5, mw, 4);
            let h = 30.0 + sub_lines.len().max(1) as f32 * 16.0 + 8.0;
            g.text(title, R::new(r.x(), r.y + 8.0, mw, 20.0), LABEL_SIZE, true, Al::L, rgba(0xFF9F0A, 1.0));
            for (i, l) in sub_lines.iter().enumerate() {
                g.text(l, R::new(r.x(), r.y + 28.0 + i as f32 * 16.0, mw, 16.0), 11.5, false, Al::L, g.fg2());
            }
            r.y += h;
        }
        if !is_risky && e.perms.is_empty() {
            r.row();
            g.text(t!("set.plugins.noperms"), R::new(r.x(), r.y, mw, 40.0), 12.5, false, Al::L, g.fg2());
            r.y += 40.0;
        } else {
            for perm in &e.perms {
                if perm == "run" && has_ext_open && !e.run { continue; }
                r.row();
                let hot = perm == "run";
                let sub_lines = crate::panel::wrap_kept(g, plugin::perm_label(perm), 11.5, mw, 4);
                let h = 30.0 + sub_lines.len().max(1) as f32 * 16.0 + 8.0;
                g.text(plugin::perm_short(perm), R::new(r.x(), r.y + 8.0, mw, 20.0), LABEL_SIZE, hot, Al::L, if hot { rgba(0xFF9F0A, 1.0) } else { g.fg() });
                for (i, l) in sub_lines.iter().enumerate() {
                    g.text(l, R::new(r.x(), r.y + 28.0 + i as f32 * 16.0, mw, 16.0), 11.5, false, Al::L, g.fg2());
                }
                r.y += h;
            }
        }
        r.end();
        if let Some(pk) = &e.pick {
            if pk.caps.iter().any(|c| c == "theme") { r.note(t!("set.plugins.theme")); }
            if pk.caps.iter().any(|c| c == "icons") { r.note(t!("set.plugins.icons")); }
            if pk.caps.iter().any(|c| c == "search") { r.note(t!("set.plugins.search")); }
        }

        // 基本信息
        r.head(t!("set.store.info"));
        r.info(t!("about.author"), if e.by.is_empty() { t!("set.store.noauthor") } else { &e.by }, None);
        if !e.version.is_empty() {
            let ver = match inst.filter(|x| !x.version.is_empty() && x.version != e.version && e.newer(&x.version)) {
                Some(x) => format!("{} → {}", x.version, e.version),
                None => e.version.clone(),
            };
            r.info(t!("set.plugins.ver"), &ver, None);
        }
        r.info(t!("set.store.kind"), &kind_label, None);
        r.info(t!("set.store.times.label"), &store::times(e.installs), None);
        let bytes = e.pick.as_ref().map_or_else(|| e.files.iter().map(|f| f.size).sum::<usize>(), |pk| pk.pack.size);
        let size_text = if bytes >= 1 << 20 { format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0)) } else if bytes >= 1024 { format!("{:.1} KB", bytes as f64 / 1024.0) } else { format!("{bytes} B") };
        r.info(t!("set.store.size"), &size_text, None);
        r.info(t!("set.plugins.repo"), e.repo(), Some(Act::Launch(e.page(), String::new())));
        r.end();

        if let Some(x) = inst {
            let mut buttons = vec![];
            if !matches!(act, Act::PlugPage(_)) && (x.has_prefs() || x.alive() || x.dresses() || x.place == plugin::Place::Bar) {
                buttons.push((t!("set.store.prefs"), g.fg(), Act::PlugPage(x.id.clone())));
            }
            buttons.push((t!("set.plugins.folder"), g.fg(), Act::Launch(x.dir.to_string_lossy().into(), String::new())));
            let instance = x.dir.file_name().is_some_and(|n| n.to_string_lossy() != x.id);
            if !instance {
                buttons.push((t!("set.uninstall"), if any_busy { g.fg2() } else { rgba(0xFF453A, 1.0) }, if any_busy { Act::None } else { Act::PlugDrop(x.id.clone()) }));
            }
            r.btns(buttons);
        }
        r.note(t!("set.store.note1"));
        if is_risky { r.note(t!("set.store.note2")); }
        });
    }
    pub fn store_list(&self, force: bool, gap: u64) { crate::store::refresh(self.ctl.0 as isize, force, gap, self.store_src(), self.cfg.val(crate::store::PAGE, "url").unwrap_or("")); }
    /// 设置窗口重新露面时，要是正停在商店页，也自动取一次新的
    pub fn store_seen(&mut self, gap: u64) {
        if self.prefs_mut().is_some_and(|p| !p.min && crate::store::in_store(p.page.as_deref())) { self.store_list(false, gap); }
    }
    /// 关于页预取捐赠榜，直接进入支持页也取最新数据。绘制和建立搜索索引不联网。
    fn refresh_lists(&mut self) {
        let Some(tab) = self.prefs_mut().filter(|p| !p.min && !p.finding).map(|p| p.tab) else { return };
        if tab == ABOUT { crate::people::refresh(self.ctl.0 as isize); }
        if matches!(tab, ABOUT | SUPPORT) { crate::donors::refresh(self.ctl.0 as isize); }
    }
    fn plug_name<'a>(&'a self, id: &'a str) -> &'a str { self.plugins.list.iter().find(|p| p.id == id).map_or(id, |p| &p.name) }
    /// 装插件时计不计数，默认计
    fn store_tally(&self) -> bool { self.cfg.val(crate::store::PAGE, "count") != Some("0") }
    pub fn store_src(&self) -> usize { self.cfg.val(crate::store::PAGE, "source").and_then(|v| v.parse().ok()).filter(|n| *n < crate::store::SOURCES.len()).unwrap_or(0) }
    /// 插件文件有增减：重新扫描并刷新各处
    pub fn plug_reload(&mut self, force: bool) {
        let c = self.cfg.clone();
        self.plugins.load(&c, force);
        crate::lang::terms(self.plugins.terms(&c.plugins, crate::lang::code()));
        // 主题、控制中心里的插件可能增减了
        if self.cfg.dressed() || self.plugins.list.iter().any(|p| p.on && (p.shape.is_some() || !p.looks.is_empty())) { self.apply(&c); }
        if self.arts_sync() { self.arts_draw(); }
        self.sync_dock();
        self.plug_sync();
        self.sanitize_prefs_plugin_edit();
        self.draw_bars();
    }

    /// 检查当前设置页聚焦的插件文本框或拖动的插件滑块是否仍存在且可见；隐藏或被热更新移除时立即清理草稿、焦点和捕获
    pub(crate) fn plugin_text_visible(&self, id: &str, k: &str) -> bool {
        validate_plug_text_visible(&self.plugins.list, &self.cfg, id, self.store_src(), k)
    }
    pub(crate) fn plug_focus_allowed(&self, page: &str, k: &str) -> bool {
        validate_plug_focus(&self.plugins.list, &self.cfg, page, self.store_src(), k)
    }
    pub(crate) fn resolve_plug_set(&self, page: &str, k: &str, v: &str) -> Option<(String, String)> {
        validate_plug_set(&self.plugins.list, &self.cfg, page, k, v)
    }
    fn plugin_slider_visible(&self, id: &str, k: &str) -> bool {
        self.plugins.list.iter().find(|x| x.id == id)
            .and_then(|x| x.fields.iter().find(|f| f.key == k && matches!(f.ctl, Ctl::Slider { .. })).map(|f| x.field_shown(f, |pk| self.cfg.val(&x.id, pk))))
            .unwrap_or(false)
    }
    pub fn sanitize_prefs_plugin_edit(&mut self) {
        let state = self.prefs_mut().map(|p| (p.page.clone(), p.focus.clone(), p.drag.as_ref().map(|(_, a)| a.clone())));
        let Some((Some(id), focus, drag)) = state else { return };
        if id.is_empty() || (id.starts_with(':') && id != crate::store::PAGE) { return; }
        if let Some(fk) = focus.filter(|k| k != FIND && k != feedback::FOCUS && !crate::dav::mine(k) && cal_target(k).is_none() && !(id == crate::store::PAGE && k == "find")) {
            if !self.plugin_text_visible(&id, &fk) {
                if let Some(p) = self.prefs_mut() {
                    p.focus = None;
                    p.cursor = input::Cursor::default();
                    p.draft = None;
                    if p.cancel_selection_drag() {
                        unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } }
                    }
                    unsafe { let _ = ImmAssociateContextEx(p.surf.hwnd, Default::default(), 0); }
                }
            }
        }
        match drag {
            Some(Act::PlugSlide(sk)) if !self.plugin_slider_visible(&id, &sk) => {
                if let Some(p) = self.prefs_mut() {
                    p.drag = None;
                    p.slid = None;
                    p.prefs_pressed = false;
                    unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } }
                }
            }
            Some(Act::PlugFocus(dk)) if !self.plug_focus_allowed(&id, &dk) => {
                if let Some(p) = self.prefs_mut() {
                    if p.cancel_selection_drag() {
                        unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } }
                    }
                }
            }
            _ => {}
        }
        if matches!(&self.sub, Some(Popup { kind: Kind::Menu(items), .. }) if items.iter().any(|m| matches!(&m.act, Act::PlugSet(mk, mv) if self.resolve_plug_set(&id, mk, mv).is_none()))) {
            self.cancel_menu_sub();
            self.sub = None;
        }
    }

    // ---------- 窗口 ----------

    /// 在设置窗口的上下文中执行：弹出面板的代码都围绕 self.pop，临时把设置窗口换进去
    pub fn in_prefs(&mut self, f: impl FnOnce(&mut Self)) {
        std::mem::swap(&mut self.pop, &mut self.prefs);
        f(self);
        std::mem::swap(&mut self.pop, &mut self.prefs);
    }
    /// 设置窗口里有东西在动，要逐帧重画
    pub fn prefs_moving(&self) -> bool { self.glide.moving() || self.prefs.as_ref().is_some_and(|p| p.carry.as_ref().is_some_and(|c| c.moving())) }
    pub fn is_prefs(&self, h: isize) -> bool { self.prefs.as_ref().is_some_and(|p| p.surf.hwnd.0 as isize == h) }
    pub fn prefs_mut(&mut self) -> Option<&mut Popup> { if matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) { self.pop.as_mut() } else { self.prefs.as_mut().filter(|p| matches!(p.kind, Kind::Settings)) } }

    /// 打开、还原或切到前台
    pub fn open_prefs(&mut self) {
        self.show_prefs(false);
    }
    pub fn open_guide(&mut self) { self.show_prefs(true); }
    fn show_prefs(&mut self, first: bool) {
        // 设置窗口只在主位的屏上
        if self.away() { return self.home(|a| a.show_prefs(first)); }
        self.close_win_v_clips();
        self.pop_fx();
        let fresh = self.prefs.is_none();
        if fresh {
            let Ok(s) = self.prefs_surf() else { return };
            // 上次关掉时停在哪一页不算数：新开的窗口直接就位，否则整页一边淡入一边跟着窗口滑进来，每帧都要重画
            let still = self.glide.still.get();
            self.glide = Default::default();
            self.glide.still.set(still);
            self.prefs = Some(Popup::new(Kind::Settings, s, At::Center));
            if let Some(p) = &mut self.prefs { onboarding::init(p, first); }
            self.prefs_on = 0;
        }
        let hid = self.prefs.as_ref().is_some_and(|p| p.min || !p.surf.shown.get());
        if hid {
            self.enter_prefs(fresh);
            crate::store::clear_ask(None);
            self.store_seen(5);
            self.refresh_lists();
        }
        self.draw_prefs();
        if let Some(p) = &self.prefs {
            let ph = p.surf.hwnd.0 as isize;
            p.surf.raise();
            #[cfg(not(feature = "shot"))]
            unsafe { let _ = SetForegroundWindow(p.surf.hwnd); }
            if tasks::is_fg_for(ph) {
                self.touch_mru(ph);
            }
        }
        self.sync_dock();
    }
    /// 切页或失焦时结束输入和拖动，普通按压也不能留到下一页。返回 false 表示当前输入保存失败，调用方应中止切换（但拖动/鼠标捕获仍须完整释放）
    pub fn finish_prefs(&mut self) -> bool {
        let ok = self.commit();
        self.glide.held.set(false);
        let Some(p) = self.prefs_mut() else { return ok };
        p.prefs_pressed = false;
        // 正拖着滚动条时切走了：松手的消息不会再来
        if p.grip.take().is_some() { unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } } }
        let Some((_, a)) = p.drag.take() else { return ok };
        let moved = std::mem::take(&mut p.base).w > 0.0;
        p.carry = None;
        p.moved = None;
        let land = p.surf.lift(false);
        unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } }
        match a {
            Act::ModGrip(_) if moved => self.mod_apply(),
            Act::PlugSlide(k) => self.plug_slid(&k),
            Act::Slide(_) | Act::PlugGrip(_) => { let c = self.cfg.clone(); self.apply(&c); }
            Act::WinSize(_) => { self.save_cfg(); }
            _ => {}
        }
        // 拖到一半被打断：玻璃也要恢复
        if land { self.draw_prefs_now(); }
        ok
    }
    fn load_prefs_plugins(&mut self) -> bool {
        // load 会覆盖插件的设置快照，先让运行中的插件收到 set。
        if !self.finish_prefs() { return false; }
        self.plugins.load(&self.cfg, false);
        true
    }
    /// 打开设置并直达某个插件的详细设置页（如 `:settings:capybara`）；若当前草稿保存失败则中止并返回 false
    pub fn open_plugin_settings(&mut self, id: &str) -> bool { self.open_plugin_settings_in(id, false) }
    pub fn open_plugin_settings_from_script(&mut self, id: &str) -> bool { self.open_plugin_settings_in(id, true) }
    fn open_plugin_settings_in(&mut self, id: &str, from_script: bool) -> bool {
        if self.away() { return self.home(|a| a.open_plugin_settings_in(id, from_script)); }
        if from_script && self.prefs.as_ref().is_some_and(Popup::prefs_busy) { return false; }
        if id.is_empty() { if !from_script { self.open_prefs(); } return false; }
        // 全部禁用时可能还没读清单。先确认插件存在，免得无效跳转也提交草稿。
        let loaded = self.plugins.list.iter().any(|x| x.id == id);
        if !loaded && !id.contains(['/', '\\', ':']) && id != "." && id != ".." && plugin::user_dir().join(id).join("plugin.ini").is_file() {
            if from_script { self.plugins.load(&self.cfg, false); } else if !self.load_prefs_plugins() { return false; }
        }
        let Some(nic) = self.plugins.list.iter().find(|x| x.id == id).map(|x| x.nic.is_some()) else {
            if !from_script { self.open_prefs(); }
            return false;
        };
        if loaded && !from_script && !self.finish_prefs() { return false; }
        self.glide.cancel_wheel();
        crate::store::clear_ask(None);
        self.cancel_menu_sub();
        self.sub = None;
        self.open_prefs();
        let Some(p) = self.prefs_mut() else { return false };
        (p.tab, p.sec, p.scroll, p.page) = (PLUG, 0, 0.0, Some(id.into()));
        p.query.clear();
        p.unfind();
        if nic { sys::nics_async(self.ctl); }
        self.draw_prefs();
        true
    }
    fn prefs_surf(&self) -> windows::core::Result<Surface> {
        let s = Surface::swift(&self.g, SURF_CLASS, true, self.scale)?;
        s.as_settings(t!("dock.settings"))?;
        unsafe { let _ = ImmAssociateContextEx(s.hwnd, Default::default(), 0); }
        Ok(s)
    }
    /// 毛玻璃开关变化后换一个新的窗口表面
    pub fn prefs_rebuild(&mut self) {
        if self.prefs_mut().is_none() { return; }
        let Ok(s) = self.prefs_surf() else { return };
        self.prefs_motion = None;
        if let Some(p) = self.prefs_mut() {
            p.surf = s;
            if p.min { p.surf.minimize_settings(); }
        }
    }
    /// Dock 上的设置图标：前台时最小化，否则打开
    pub fn prefs_click(&mut self) {
        if self.away() { return self.home(|a| a.prefs_click()); }
        let front = unsafe { GetForegroundWindow() };
        match &self.prefs {
            Some(p) if !p.min && p.surf.hwnd == front && self.cfg.click_min => {
                self.dismiss_prefs(false);
            }
            _ => self.open_prefs(),
        }
    }
    fn win(&mut self, k: u8) {
        if k <= 1 { return self.in_prefs(|a| { a.dismiss_prefs(k == 0); }); }
        if !self.commit() { return; }
        let at = self.prefs_room().0;
        let Some(p) = &mut self.pop else { return };
        p.zoom ^= true;
        if p.zoom { p.back = p.at; p.at = At::Free(at.0, at.1); } else { p.at = p.back; }
        self.draw_pop();
    }
    /// 文字输入结束，保存并让插件用上新值。返回 false 表示没存上：草稿仍归原来的输入框，
    /// 调用方不能继续切字段、切页，否则草稿里的密码会漏进别的输入框
    pub fn commit(&mut self) -> bool {
        let Some(p) = self.prefs_mut() else { return true };
        let Some(k) = p.focus.take() else { return true };
        let hwnd = p.surf.hwnd;
        let draft = p.draft.take();
        p.cursor = input::Cursor::default();
        unsafe { let _ = ImmAssociateContextEx(hwnd, Default::default(), 0); }
        if k == CLOCK_FORMAT {
            let format = draft.as_deref().unwrap_or_default().trim();
            if format.is_empty() || format == self.cfg.clock {
                self.draw_prefs_now();
            } else {
                let old = self.cfg.clone();
                self.cfg.clock = format.into();
                self.apply(&old);
            }
            return true;
        }
        if let Some((id, field)) = cal_target(&k) {
            let src = crate::caldav::sources().into_iter().find(|s| s.id == id);
            let mut changed = false;
            if field == "pass" {
                let pass = draft.unwrap_or_default();
                if pass.is_empty() || pass == cal_value(id, "pass") { self.draw_prefs_now(); return true; }
                let account = src.as_ref().map(|s| s.account.as_str()).unwrap_or("");
                let (name, url) = (src.as_ref().map(|s| s.name.as_str()).unwrap_or(""), src.as_ref().map(|s| s.url.as_str()).unwrap_or(""));
                match crate::caldav::save_source(id, name, url, account, &pass) {
                    Ok(()) => changed = true,
                    Err(e) => {
                        // 保存失败：草稿和焦点都留着让用户重试，并告诉用户为什么没存上
                        crate::caldav::report_error(id, format!("保存失败：{e}"));
                        crate::config::log(&format!("日历：保存密码失败 {e}"));
                        return self.commit_failed(&k, Some(pass));
                    }
                }
            } else if let (Some(mut s), Some(v)) = (src, draft) {
                if v == cal_value(id, field) { self.draw_prefs_now(); return true; }
                match field {
                    "name" => s.name = v.trim().into(),
                    "url" => s.url = v.trim().into(),
                    "account" => s.account = v.trim().into(),
                    _ => {}
                }
                // 地址或账户变了，保存后立刻同步，不用再找同步按钮；只改名时刷新本地标签即可
                changed = matches!(field, "url" | "account");
                if field == "name" && !changed { crate::caldav::refresh(self.ctl.0 as isize); }
                if let Err(e) = crate::caldav::save_source(id, &s.name, &s.url, &s.account, "") {
                    crate::caldav::report_error(id, format!("保存失败：{e}"));
                    crate::config::log(&format!("日历：保存来源失败 {e}"));
                    return self.commit_failed(&k, Some(v));
                }
            }
            crate::caldav::report_error(id, String::new());
            if changed {
                crate::caldav::refresh(self.ctl.0 as isize);
                crate::caldav::sync(self.ctl.0 as isize);
            }
            self.draw_prefs_now();
            return true;
        }
        // 搜索不改设置，只收起光标
        if k == FIND || k == feedback::FOCUS { self.draw_prefs_now(); return true; }
        if crate::dav::mine(&k) { crate::dav::save(); self.draw_prefs_now(); return true; }
        if let (Some(id), Some(v)) = (self.prefs_mut().and_then(|p| p.page.clone()), draft) {
            if self.plugin_text_visible(&id, &k) {
                self.cfg.put(&id, &k, v);
                self.sanitize_prefs_plugin_edit();
            } else {
                self.draw_prefs_now();
                return true;
            }
        }
        let c = self.cfg.clone();
        self.apply(&c);
        true
    }
    /// 日历字段保存失败：把草稿和焦点还给原来的输入框，返回 false 阻止调用方继续操作
    fn commit_failed(&mut self, k: &str, draft: Option<String>) -> bool {
        if let Some(p) = self.prefs_mut() {
            p.draft = draft;
            p.focus = Some(k.to_string());
        }
        self.draw_prefs_now();
        false
    }    /// 编辑当前文本框
    pub fn edit(&mut self, action: input::Edit) {
        let Some(p) = self.prefs_mut() else { return };
        let reading = matches!(action, input::Edit::Copy | input::Edit::SelectAll);
        if p.focus.as_deref() == Some(CLOCK_FORMAT) {
            let mut value = p.draft.take().unwrap_or_else(|| self.cfg.clock.clone());
            if let Some(p) = self.prefs_mut() {
                p.cursor.edit(&mut value, action, 128);
                value.retain(|c| !c.is_control());
                p.draft = Some(value);
            }
            return self.draw_prefs_now();
        }
        if let Some((id, field)) = p.focus.as_deref().and_then(cal_target) {
            let mut v = p.draft.clone().unwrap_or_else(|| cal_value(id, field));
            let limit = if field == "url" { 2048 } else { 300 };
            // 密码框走 secret：划线选区照常，复制、剪切和撤销都不碰明文
            p.cursor.apply(&mut v, action, limit, field == "pass");
            if !reading { p.draft = Some(v.chars().filter(|c| !c.is_control()).take(limit).collect()); }
            return self.draw_prefs_now();
        }
        if p.focus.as_deref() == Some(FIND) {
            p.cursor.edit(&mut p.find, action, 40);
            if reading { return self.draw_pop(); }
            p.find = p.find.chars().filter(|c| !c.is_control()).take(40).collect();
            (p.finding, p.scroll, p.sel) = (true, 0.0, 0);
            self.glide.cancel_wheel();
            self.look();
            return self.draw_pop();
        }
        if p.focus.as_deref() == Some(feedback::FOCUS) {
            let mut d = feedback::DRAFT.lock().unwrap();
            p.cursor.edit(&mut d.text, action, feedback::MOST);
            d.text = d.text.chars().filter(|c| *c == '\n' || !c.is_control()).take(feedback::MOST).collect();
            if !reading { d.said = ""; }
            drop(d);
            return self.draw_pop();
        }
        if let Some(k) = p.focus.as_deref().filter(|k| crate::dav::mine(k)) {
            crate::dav::edit(k, |v| p.cursor.apply(v, action, 300, k == crate::dav::PASS));
            return self.draw_pop();
        }
        let (Some(id), Some(k)) = (p.page.clone(), p.focus.clone()) else { return };
        // 搜索词不存进配置
        if id == crate::store::PAGE && k == "find" {
            p.cursor.edit(&mut p.query, action, 40);
            if reading { return self.draw_pop(); }
            p.query = p.query.chars().filter(|c| !c.is_control()).take(40).collect();
            p.scroll = 0.0;
            crate::store::clear_ask(None);
            self.glide.cancel_wheel();
            return self.draw_pop();
        }
        if !self.plugin_text_visible(&id, &k) {
            self.sanitize_prefs_plugin_edit();
            return self.draw_pop();
        }
        let Some(p) = self.prefs_mut() else { return };
        let mut v = p.draft.clone().unwrap_or_else(|| {
            self.cfg.val(&id, &k).or_else(|| self.plugins.list.iter().find(|x| x.id == id)
                .and_then(|x| x.fields.iter().find(|f| f.key == k)).map(|f| f.def.as_str())).unwrap_or_default().into()
        });
        if let Some(p) = self.prefs_mut() { p.cursor.edit(&mut v, action, 300); }
        if reading { return self.draw_pop(); }
        let v = v.chars().filter(|c| !c.is_control()).take(300).collect();
        if id == crate::store::PAGE { self.cfg.put(&id, &k, v); }
        else if let Some(p) = self.prefs_mut() { p.draft = Some(v); }
        self.draw_pop();
    }
    /// 拖动插件滑块：只改数值，松手后插件才重新载入
    pub fn plug_slide(&mut self, k: &str, v: f32) {
        let Some(id) = self.prefs_mut().and_then(|p| p.page.clone()) else { return };
        let Some(Ctl::Slider { lo, hi, step, .. }) = self.plugins.list.iter().find(|x| x.id == id).and_then(|x| x.fields.iter().find(|f| f.key == k)).map(|f| f.ctl.clone()) else { return };
        let n = plugin::snap(lo, hi, step, lo as f64 + v as f64 * (hi as f64 - lo as f64));
        if let Some(p) = self.prefs_mut() { p.slid = Some(n); }
    }
    pub fn plug_slid(&mut self, k: &str) {
        let Some(p) = self.prefs_mut() else { return };
        let (Some(id), Some(n)) = (p.page.clone(), p.slid.take()) else { return };
        if !self.plugin_slider_visible(&id, k) {
            self.sanitize_prefs_plugin_edit();
            return;
        }
        let old = self.cfg.clone();
        self.cfg.put(&id, k, n.to_string());
        self.sanitize_prefs_plugin_edit();
        self.apply(&old);
    }

    // ---------- 修改 ----------

    pub fn flip(&mut self, k: &str) {
        if let Some(d) = self.prefs_mut().and_then(|p| p.guide.as_deref_mut()) { d.follow_live(k); }
        let old = self.cfg.clone();
        match k {
            "dnd" => { self.cfg.dnd ^= true; self.isle_dnd(); }
            "autostart" => crate::autostart::set(!crate::autostart::on()),
            "user" => self.cfg.flip_user(),
            "clock_lunar" => { let v = !self.cfg.clock_lunar(); self.cfg.set_clock_lunar(v); }
            "secs" => { let v = !self.cfg.secs(); self.cfg.set_secs(v); }
            _ => if let Some(b) = self.cfg.flag(k) { *b ^= true },
        }
        self.apply(&old);
    }

    pub fn setting(&mut self, a: Act) {
        self.glide.cancel_wheel();
        if let Act::Guide(action) = a { return self.guide_action(action); }
        if matches!(a, Act::Tab(_) | Act::PlugPage(_) | Act::PlugFocus(_)) {
            if let Some(g) = self.prefs_mut().and_then(|p| p.guide.as_deref_mut()) { g.paused = true; }
        }
        let old = self.cfg.clone();
        let page = self.prefs_mut().and_then(|p| p.page.clone()).unwrap_or_default();
        match a {
            Act::Win(k) => return self.win(k),
            Act::Donors(action) => {
                match action {
                    DonorAction::Refresh => crate::donors::refresh(self.ctl.0 as isize),
                    DonorAction::Show(view) => if let Some(p) = self.prefs_mut() { p.donors = view; },
                }
                return self.draw_prefs_now();
            }
            Act::CalSource(op, id) => {
                match op {
                    3 | 4 => {
                        let id = crate::caldav::add_source(if op == 3 { 0 } else { 1 });
                        if let Some(p) = self.prefs_mut() { p.cal_src = id; p.scroll = 0.0; p.focus = None; p.draft = None; p.cal_auth = false; }
                        self.calendar_timer();
                    }
                    5 => {
                        let now = crate::caldav::sources().iter().find(|s| s.id == id).is_some_and(|s| s.enabled);
                        if let Err(e) = crate::caldav::set_enabled(&id, !now) {
                            crate::caldav::report_error(&id, format!("保存失败：{e}"));
                            crate::config::log(&format!("日历：切换来源失败 {e}"));
                        } else {
                            crate::caldav::report_error(&id, String::new());
                            crate::caldav::refresh(self.ctl.0 as isize); self.calendar_timer(); crate::caldav::sync(self.ctl.0 as isize);
                        }
                    }
                    1 => { crate::caldav::sync(self.ctl.0 as isize); }
                    2 => {
                        if let Err(e) = crate::caldav::remove_source(&id) {
                            crate::caldav::report_error(&id, format!("删除失败：{e}"));
                            crate::config::log(&format!("日历：删除来源失败 {e}"));
                            return self.draw_prefs_now();
                        }
                        if self.cfg.badge_source == id { self.cfg.badge_source.clear(); self.save_cfg(); }
                        crate::caldav::refresh(self.ctl.0 as isize);
                        if let Some(p) = self.prefs_mut() { if p.cal_src == id { p.cal_src.clear(); } p.focus = None; p.draft = None; p.cal_auth = false; p.scroll = 0.0; }
                        self.calendar_timer();
                        crate::caldav::sync(self.ctl.0 as isize);
                    }
                    6 => { if let Some(p) = self.prefs_mut() { p.cal_src = id; p.draft = None; p.focus = None; p.cal_auth = false; p.scroll = 0.0; } }
                    7 => { if let Some(p) = self.prefs_mut() { p.cal_src.clear(); p.draft = None; p.focus = None; p.cal_auth = false; p.scroll = 0.0; } }
                    9 => {
                        // 订阅需要认证时，在详情页展开账户和密码两个输入框
                        if let Some(p) = self.prefs_mut() { p.focus = None; p.draft = None; p.cal_auth = true; }
                    }
                    0 => {
                        if let Some(p) = self.prefs_mut() { p.focus = None; p.draft = None; }
                        crate::caldav::sync(self.ctl.0 as isize);
                    }
                    _ => {}
                }
                return self.draw_prefs_now();
            }            Act::ResetOption(k) => onboarding::reset(&mut self.cfg.o, k),
            Act::Tab(i) => {
                if !self.commit() { return self.draw_pop(); }
                let (i, sec) = destination(i);
                if i == PLUG {
                    if !self.load_prefs_plugins() { return self.draw_pop(); }
                    crate::store::scan(self.ctl.0 as isize);
                    // 主动打开市场时与向导和搜索入口一样刷新清单。
                    self.store_list(false, 5);
                    if self.store_tally() && crate::store::owed() { crate::store::count(""); }
                }
                // 换到别的页：小节的滑块直接就位，不从上次停的地方滑过来
                if self.prefs_mut().is_some_and(|p| p.tab != i) { self.glide.forget(&format!("#{i}")); }
                if let Some(p) = self.prefs_mut() {
                    (p.tab, p.sec, p.scroll, p.page) = (i, sec, 0.0, None);
                    if i == PLUG {
                        p.page = Some(crate::store::PAGE.into());
                        p.shop.clear();
                        p.query.clear();
                        p.store_scroll = 0.0;
                    }
                    p.unfind();
                }
                crate::store::clear_ask(None);
                self.cancel_menu_sub();
                self.sub = None;
                self.refresh_lists();
                return self.draw_pop();
            }
            Act::Sec(i) => { if let Some(p) = self.prefs_mut() { (p.sec, p.scroll) = (i, 0.0); } return self.draw_pop(); }
            Act::FindClear => { if let Some(p) = self.prefs_mut() { p.unfind(); p.scroll = 0.0; } return self.draw_pop(); }
            Act::Jump(i) => return self.jump(i),
            Act::PlugPage(id) => {
                if !self.load_prefs_plugins() { return self.draw_pop(); }
                let prev = self.prefs_mut().and_then(|p| p.page.clone());
                let to_detail = crate::store::detail_id(&id);
                let from_store = prev.as_deref() == Some(crate::store::PAGE);
                let from_detail = prev.as_deref().and_then(crate::store::detail_id).is_some();
                // 离开商店、返回商店列表或切换至其他插件详情时清理待确认态；从商店列表或同一插件设置页进入其商店详情时保留
                let keep_id = if from_store || prev.as_deref() == to_detail { to_detail } else { None };
                crate::store::clear_ask(keep_id);
                let keeping_ask = keep_id.is_some_and(crate::store::has_ask_for);
                self.cancel_menu_sub();
                self.sub = None;
                if !id.is_empty() && !id.starts_with(':') {
                    self.plugins.live.event(&id, "metrics", "{}");
                }
                crate::store::scan(self.ctl.0 as isize);
                if crate::store::in_store(Some(&id)) && !from_store && !from_detail && !keeping_ask { self.store_list(false, 5); }
                if id.is_empty() && self.cfg.update { self.store_list(false, 600); }
                if !id.is_empty() && !id.starts_with(':') && self.plugins.list.iter().any(|p| p.id == id && p.nic.is_some()) { sys::nics_async(self.ctl); }
                if let Some(p) = self.prefs_mut() {
                    let keep_store_state = (from_store && to_detail.is_some()) || (from_detail && id == crate::store::PAGE);
                    let next_scroll = if from_store && to_detail.is_some() {
                        p.store_scroll = p.scroll;
                        0.0
                    } else if from_detail && id == crate::store::PAGE {
                        p.store_scroll
                    } else {
                        p.store_scroll = 0.0;
                        0.0
                    };
                    (p.tab, p.sec, p.scroll, p.page) = (PLUG, 0, next_scroll, Some(id).filter(|s| !s.is_empty()));
                    if !keep_store_state { p.query.clear(); }
                    p.unfind();
                }
                return self.draw_pop();
            }
            Act::PlugFocus(k) => {
                // 上一个框保存失败时草稿还归它：不能切走，否则密码会漏进新字段
                if self.prefs_mut().is_some_and(|p| p.focus.as_deref() != Some(k.as_str())) && !self.commit() { return self.draw_pop(); }
                let page = self.prefs_mut().and_then(|p| p.page.clone()).unwrap_or_default();
                if !self.plug_focus_allowed(&page, &k) {
                    self.sanitize_prefs_plugin_edit();
                    return self.draw_prefs_now();
                }
                if let Some(p) = self.prefs_mut() {
                    if k == FIND { (p.finding, p.sel) = (true, 0); if !p.find.is_empty() { p.scroll = 0.0; } }
                    p.focus = Some(k);
                    unsafe { let _ = ImmAssociateContextEx(p.surf.hwnd, Default::default(), windows::Win32::UI::Input::Ime::IACE_DEFAULT); }
                }
                return self.draw_pop();
            }
            Act::PlugSet(k, v) => {
                let page = self.prefs_mut().and_then(|p| p.page.clone()).unwrap_or_default();
                let Some((sec, canon)) = self.resolve_plug_set(&page, &k, &v) else {
                    self.sanitize_prefs_plugin_edit();
                    return self.draw_prefs_now();
                };
                if let Some(p) = self.prefs_mut() {
                    if p.focus.as_deref() == Some(k.as_str()) {
                        p.focus = None;
                        p.cursor = input::Cursor::default();
                        p.draft = None;
                        unsafe { let _ = ImmAssociateContextEx(p.surf.hwnd, Default::default(), 0); }
                    }
                }
                self.cfg.put(&sec, &k, canon);
                self.sanitize_prefs_plugin_edit();
            }
            Act::PlugReset => {
                self.plugins.reset_sets(&page);
                self.cfg.sets.retain(|s| s.0 != page);
                self.sanitize_prefs_plugin_edit();
            }
            Act::Reload => return self.reload(),
            Act::PlugReload => { self.plug_reload(true); return self.draw_pop(); }
            Act::StoreTab(i) => { crate::store::clear_ask(None); if let Some(p) = self.prefs_mut() { (p.shop, p.scroll) = (i, 0.0); } return self.draw_pop(); }
            Act::PlugKind(k) => { if let Some(p) = self.prefs_mut() { (p.plug, p.scroll) = (k, 0.0); } return self.draw_pop(); }
            Act::StoreClear => { crate::store::clear_ask(None); if let Some(p) = self.prefs_mut() { p.query.clear(); p.scroll = 0.0; } return self.draw_pop(); }
            Act::StoreList => { crate::store::clear_ask(None); self.store_list(true, 0); return self.draw_pop(); }
            Act::StoreGet(id) => {
                let own = self.cfg.val(crate::store::PAGE, "url").unwrap_or("").to_string();
                crate::store::install(self.ctl.0 as isize, &id, self.store_src(), &own, self.store_tally());
                return self.draw_pop();
            }
            Act::PlugOld(k) => { crate::catalog::olds::act(self.ctl.0 as isize, k); return self.draw_pop(); }
            // 设置值留着，重新装回来还能用
            Act::PlugDrop(id) => {
                if !crate::store::remove(&id) { return; }
                for p in &self.plugins.list {
                    if p.id==id || p.dir==plugin::user_dir().join(&id) {
                        self.cfg.plugins.retain(|other|other!=&p.id);
                        self.cfg.forget(&p.id);
                    }
                }
                if let Some(p) = self.prefs_mut() {
                    if !p.page.as_deref().is_some_and(|s| crate::store::detail_id(s).is_some()) {
                        (p.scroll, p.page) = (0.0, None);
                    }
                }
                self.plug_reload(false);
            }
            Act::Pick("slot_screen", i) => {
                if i == 0 { self.cfg.slot_screen.clear(); }
                else if let Some(s) = crate::view::displays().get(i as usize - 1) { self.cfg.slot_screen = s.id.clone(); }
            }
            Act::Pick(k, i) => {
                if k == "motion_style" { self.glide.put("motion-demo", 0.0); }
                if k == "palette" { self.cfg.set_pal(i); } else if let Some((v, _)) = self.cfg.pick(k) { *v = i; }
                // 换材质时给一个合适的起始浓度，之后可再细调
                if k == "style" { self.cfg.alpha = material_alpha(i); self.cfg.blur = 1.0; }
                let b = |s: u8| match s { LIQUID => 0.70, CLEAR => 0.45, SOLID => 1.0, _ => 0.80 };
                if k == "panel_style" && i > 0 { self.cfg.panel_alpha = b(i - 1); }
                if k == "apps_view" { if let Some(p) = self.prefs.as_mut().filter(|p| matches!(p.kind, Kind::Apps)) { (p.tab, p.scroll) = (0, 0.0); p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; } }
                if k == "apps_group_view" && i != 0 {
                    if let Some(p) = self.prefs.as_mut().filter(|p| matches!(p.kind, Kind::Apps)) { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; }
                    for v in &mut self.rest { if let Some(p) = v.pop.as_mut().filter(|p| matches!(p.kind, Kind::Apps)) { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; } }
                }
                if k == "apps_style" && i > 0 { self.cfg.apps_alpha = b(i - 1); }
                if k == "switcher_style" && i > 0 { self.cfg.switcher_alpha = b(i - 1); }
                if k == "bar_style" && i > 0 { self.cfg.bar_alpha = material_alpha(i - 1); }
            }
            Act::SwitcherKey(on) => {
                if self.cfg.alt_tab == on { return; }
                self.cfg.alt_tab = on;
            }
            Act::SwitchReset => {
                let d = Opts::default();
                self.cfg.switcher_w = d.switcher_w;
                self.cfg.switcher_cols = d.switcher_cols;
                self.cfg.switcher_rows = d.switcher_rows;
                self.cfg.switcher_gap = d.switcher_gap;
            }
            Act::Ctl(i) => self.cfg.ctl_flip(i),
            Act::CtlMove(i, d) => self.cfg.ctl_shift(i, d),
            Act::Screen(id, dock) => { let all: Vec<String> = crate::view::displays().into_iter().map(|i| i.id).collect(); self.cfg.flip_screen(&id, dock, &all); }
            Act::Home(id) => self.cfg.home = id,
            Act::CtlReset => self.cfg.ctl_reset(),
            Act::Layout(usize::MAX) => if let Some(u) = self.undo.take() { self.cfg = u; self.cfg.win = old.win; },
            Act::Layout(i) => { self.undo_look = None; if self.undo.is_none() { self.undo = Some(old.clone()); } crate::layout::LAYOUTS[i.min(crate::layout::LAYOUTS.len() - 1)].put(&mut self.cfg); }
            Act::IconReset => { self.cfg.icons.clear(); self.cfg.pins.iter_mut().for_each(|p| p.icon.clear()); }
            Act::AppsUnhide => self.cfg.hidden.clear(),
            Act::RemoveApp(path) => self.cfg.custom_apps.retain(|p| p != &path),
            Act::BadgeSource(id) => self.cfg.badge_source = id,
            Act::PickDotColor => {
                let Some(owner) = self.prefs_mut().map(|p| p.surf.hwnd.0 as isize) else { return };
                let ui = self.ctl.0 as isize;
                let c = crate::bar::indicator_color(&self.g, &self.cfg, true, false);
                let rgb = [c.r, c.g, c.b].into_iter().fold(0, |v, x| (v << 8) | (x * 255.0).round() as u32);
                // 不能在绘制线程跑原生对话框的嵌套消息循环。
                std::thread::spawn(move || {
                    let Some(color) = pick_dot_color(owner, rgb) else { return };
                    PICKED.lock().unwrap().push((DOT_PICKER.into(), color.to_string()));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
                return;
            }
            Act::DotColor(c) => self.cfg.dock_dot_color = c,
            Act::Accent(u32::MAX) => self.cfg.accent_auto = true,
            Act::Accent(c) => (self.cfg.accent, self.cfg.accent_auto) = (c, false),
            Act::Slot(i, true) => { let _ = std::fs::write(slot(i), self.cfg.text()); slot_touch(); return self.draw_pop(); }
            Act::Slot(i, false) => {
                let Ok(s) = std::fs::read_to_string(slot(i)) else { return };
                self.undo_look = None;
                if self.undo.is_none() { self.undo = Some(old.clone()); }
                self.cfg = Config::parse(&s);
                // 显示器的安排跟着电脑走，不跟方案走
                self.cfg.slot_screen = old.slot_screen.clone();
                (self.cfg.screens, self.cfg.home) = (old.screens.clone(), old.home.clone());
                // 语言也不跟方案走
                self.cfg.lang = old.lang;
                // 分组是主人自己整理的内容，换方案时留着
                self.cfg.groups = old.groups.clone();
                self.cfg.win = old.win;
            }
            Act::Preset(usize::MAX) => if let Some(u) = self.undo_look.take() { relook(&mut self.cfg.o, &u); },
            Act::Preset(i) => { if self.undo_look.is_none() { self.undo_look = Some(old.o); } PRESETS[i.min(PRESETS.len() - 1)].put(&mut self.cfg.o) }
            Act::ClockFmt(f) => { let (s, l) = (self.cfg.secs(), self.cfg.clock_lunar()); self.cfg.clock = f.into(); self.cfg.set_secs(s); self.cfg.set_clock_lunar(l); }
            Act::AppsKey(k) => {
                self.cfg.hotkeys.retain(|h| h.target != ":apps");
                if !k.is_empty() { self.cfg.hotkeys.push(Hotkey { keys: k.into(), target: ":apps".into(), args: String::new() }); }
            }
            Act::HotkeySet(target, k) => self.cfg.set_hotkey(&target, &k),
            Act::Place(m, z) => {
                let is_slot = self.plugins.list.iter().any(|p| p.is_slot() && config::own(&p.id) == Some(m));
                if is_slot && z == 2 && self.cfg.zone_of(m) != 2 {
                    let tray_id = MODS.iter().position(|x| x.0 == "tray").map(|i| i as u8);
                    let at = tray_id.and_then(|t| self.cfg.zones[2].iter().position(|x| *x == t)).unwrap_or(0);
                    self.cfg.place_at(m, 2, at);
                } else {
                    self.cfg.place(m, z);
                }
            }
            Act::PlugShift(id, d) => {
                let row = self.plugins.row(&id);
                self.cfg.plug_shift(&id, d, &row);
            }
            Act::IsleAllow(id) => { let on = self.cfg.val(&id, plugin::ISLE_ON) != Some("0"); self.cfg.put(&id, plugin::ISLE_ON, if on { "0" } else { "1" }.into()); }
            Act::IsleHush(job, app, name) => {
                let k = if job { plugin::ISLE_NOJOB } else { plugin::ISLE_NOPLAY };
                let v = crate::island::hush_flip(self.cfg.val(plugin::ISLE_PREFS, k).unwrap_or(""), &app, &name);
                self.cfg.put(plugin::ISLE_PREFS, k, v);
                self.apply(&old);
                return self.home(|a| { a.isle_progress(); a.island_update(); a.anim(); });
            }
            Act::IsleShift(id, d) => {
                let mut v: Vec<String> = self.plugins.isle_line().into_iter().map(String::from).collect();
                let Some(a) = v.iter().position(|x| *x == id) else { return };
                let Some(b) = a.checked_add_signed(d as isize).filter(|b| *b < v.len()) else { return };
                v.swap(a, b);
                self.cfg.put(plugin::ISLE_PREFS, plugin::ISLE_ORDER, v.join(","));
            }
            Act::Plug(id) => {
                // 首次从系统页启用时，可能还没进过插件中心。
                if id == plugin::MAC_NAMES && self.plugins.list.is_empty() && !self.load_prefs_plugins() { return self.draw_pop(); }
                // 被撤销的可以停用，不能再启用
                if !self.plugins.list.iter().any(|p| p.id == id && p.on) && crate::store::SHOP.lock().unwrap().banned.iter().any(|b| b.0 == id) { return self.draw_pop(); }
                let mut all: Vec<String> = self.plugins.list.iter().map(|p| p.id.clone()).collect();
                // 与列表里没记过的排法一致
                all.sort();
                self.cfg.plug_flip(&id, &all);
                if self.cfg.plugins.contains(&id) && self.plugins.list.iter().any(|p| p.id == id && p.is_provider() && !p.too_new()) {
                    self.cfg.put(plugin::ISLE_PREFS, plugin::PROVIDER, id);
                }
            }
            _ => return,
        }
        self.apply(&old);
    }
}

fn validate_plug_text_visible(plugins: &[plugin::Plugin], cfg: &Config, id: &str, store_src: usize, k: &str) -> bool {
    if id == crate::store::PAGE { return k == "url" && store_src == 5; }
    plugins.iter().find(|x| x.id == id)
        .and_then(|x| x.fields.iter().find(|f| f.key == k && f.ctl == Ctl::Text).map(|f| x.field_shown(f, |pk| cfg.val(&x.id, pk))))
        .unwrap_or(false)
}
fn validate_plug_focus(plugins: &[plugin::Plugin], cfg: &Config, page: &str, store_src: usize, k: &str) -> bool {
    if k == CLOCK_FORMAT { return page.is_empty(); }
    if k == FIND || k == feedback::FOCUS || crate::dav::mine(k) || cal_target(k).is_some() { return true; }
    if page == crate::store::PAGE { return k == "find" || (k == "url" && store_src == 5); }
    if page.is_empty() || page.starts_with(':') { return false; }
    validate_plug_text_visible(plugins, cfg, page, store_src, k)
}
fn validate_plug_set(plugins: &[plugin::Plugin], cfg: &Config, page: &str, k: &str, v: &str) -> Option<(String, String)> {
    if matches!(k, plugin::ISLE_SMART | plugin::ISLE_VIDEO | plugin::PROVIDER) {
        return Some((plugin::ISLE_PREFS.into(), v.into()));
    }
    if page == crate::store::PAGE {
        return matches!(k, "source" | "sort" | "count").then(|| (page.into(), v.into()));
    }
    if page.is_empty() || page.starts_with(':') { return None; }
    let x = plugins.iter().find(|x| x.id == page)?;
    if k == plugin::NIC && x.nic.is_some() { return Some((page.into(), v.into())); }
    if k==":sound" && x.may("sound") && matches!(v,"0"|"1"){return Some((page.into(),v.into()));}
    if matches!(k, ":bar" | ":dock") && x.ext.dock.is_some() && x.place == plugin::Place::Bar {
        return Some((page.into(), v.into()));
    }
    let f = x.fields.iter().find(|f| f.key == k)?;
    if matches!(f.ctl, Ctl::Slider { .. }) { return None; }
    if f.ctl == Ctl::Text && !x.field_opts.get(k).is_some_and(|o| !o.is_empty()) { return None; }
    if !x.field_shown(f, |pk| cfg.val(&x.id, pk)) { return None; }
    let canon = f.check(v)?;
    Some((page.into(), canon))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn provider_fields_keep_their_full_labels() {
        assert_eq!(field_start(690., 214., 243., true), Some(494.));
        assert_eq!(field_start(400., 142., 243., true), Some(243.));
        assert_eq!(field_start(320., 142., 243., true), None);
        assert_eq!(field_start(690., 214., 155., false), Some(214.));
    }
    #[test]
    fn plugin_toggle_only_hits_the_switch() {
        let row = R::new(18., 50., 500., 56.);
        let knob = R::new(478., 67., 40., 21.);
        let hit = switch_target(&Act::Plug("demo".into()), row, knob);
        assert!(!hit.has(50., 78.) && !hit.has(460., 78.));
        assert!(hit.has(498., 78.));
        assert!(switch_target(&Act::Toggle("game_mode"), row, knob).has(50., 78.));
    }
    #[test]
    fn sidebar_keeps_page_ids_and_fits_small_windows() {
        assert_eq!(SIDEBAR, [0, 1, 2, APPS, SWITCHER, CONTROL, NOTES, PLUG, SYS, ABOUT, SUPPORT]);
        for tab in SIDEBAR {
            assert_eq!(destination(tab), (tab, 0));
        }
        assert_eq!(destination(PANELS), (0, 3));
        assert_eq!(destination(ICONS), (0, 4));
        assert_eq!(destination(KEYS), (SWITCHER, 2));
        assert_eq!(destination(TRAY), (2, 4));
        assert_eq!(destination(BUG), (ABOUT, 1));
        assert_eq!(destination(UPDATE), (SYS, 1));
        assert_eq!(destination(BACKUP), (SYS, 3));
        assert_eq!(destination(STORE_SOURCE), (PLUG, 1));
        for h in [320.0, LEAST.1, 520.0, SIZE.1, 1080.0] {
            let rows = sidebar_layout(h);
            let mut end = M + TOP + 26.0;
            for (id, q) in rows {
                assert!(q.y >= end && q.h >= 13.0 && q.y + q.h <= M + h - 8.0);
                if id != 0 {
                    let gap = if id == ABOUT { 2.0 + SIDEBAR_DIVIDER } else { 2.0 };
                    assert!((q.y - end - gap).abs() < 0.001);
                }
                end = q.y + q.h;
            }
            assert_eq!(rows[0].1.h, rows[1].1.h);
            if h >= SIZE.1 { assert_eq!(rows[0].1.h, 34.0); }
        }
    }

    #[test]
    fn picker_converts_windows_colorref_both_ways() {
        assert_eq!(swap_rgb(0x12AB34), 0x34AB12);
        for n in [0, 0xFFFFFF, 0x00FF00, 0x010203, 0xFF0000] { assert_eq!(swap_rgb(swap_rgb(n)), n); }
    }

    #[test]
    fn finding() {
        crate::lang::set(1);
        let f = |name: &str, more: &str, path: &[&str]| Found { tab: 0, sec: 0, binding: None, name: name.into(), more: more.into(), path: path.iter().map(|s| s.to_string()).collect(), r: R::new(0.0, 0.0, 0.0, 0.0) };
        let s = |f: &Found, q: &str| f.score(&q.split_whitespace().map(|w| w.to_lowercase()).collect::<Vec<_>>());
        let bin = f("回收站", "", &["Dock", "显示内容"]);
        assert_eq!((s(&bin, "回收站"), s(&bin, "dock"), s(&bin, "win")), (Some(0), Some(4), None));
        assert!(s(&bin, "hsz").is_some() && s(&bin, "huishou").is_some());
        // 几个词都要对上；选项里的字也算
        let rad = f("圆角", "", &["顶栏", "外形"]);
        assert!(s(&rad, "顶栏 圆角").is_some() && s(&rad, "dock 圆角").is_none());
        assert_eq!(s(&f("打开应用列表", "关闭 Win 键", &["应用面板"]), "win"), Some(3));
        assert!(s(&bin, "Dock回收站").is_some());
        assert!(s(&rad, "顶栏圆角").is_some() && s(&rad, "Dock圆角").is_none());
        assert_eq!(bin.place(), "Dock › 显示内容");
        assert_eq!(f("a", "", &["图标", "图标", ""]).place(), "图标");
    }
    #[test]
    fn board() {
        let ws = [50.0; 13];
        let z = [vec![0, 1, 2], vec![], vec![3, 4, 5]];
        let b = Board::new(&z, &ws, 400.0, None);
        assert_eq!((b.at.len(), b.rows.iter().filter(|r| r.h == 46.0).count()), (13, 4));
        // 窄到放不下就折行，不超出右边
        let n = Board::new(&z, &ws, 120.0, None);
        assert!(n.h > b.h && n.at.iter().all(|a| a.2.x + a.2.w <= 120.0));
        let at = |m: u8, x: f32, row: usize| Board::drop(&z, &ws, 400.0, m, (x, 23.0 + 46.0 * row as f32));
        // 原地不动；往右越过一个；到空着的中间；到右边最前、最后；隐藏
        assert_eq!((at(0, 0.0, 0), at(0, 40.0, 0), at(0, 200.0, 1)), ((0, 0), (0, 1), (1, 0)));
        assert_eq!((at(0, -5.0, 2), at(0, 390.0, 2), at(0, 0.0, 3).0, at(0, 0.0, 9).0), ((2, 0), (2, 3), 3, 3));
        // 直着往下拖，到换排之前不会先跳到本排末尾
        assert!((0..46).all(|y| Board::drop(&z, &ws, 400.0, 0, (0.0, y as f32)) == (0, 0)));
        // 放下以后同一个位置再算一遍，结果不变
        for w in [120.0, 200.0, 400.0] { for m in 0..13u8 { for y in (0..400).step_by(7) { for x in (0..400).step_by(9) {
            let mut c = Config { zones: z.clone(), ..Config::default() };
            let p = (x as f32, y as f32);
            let a = Board::drop(&c.zones, &ws, w, m, p);
            c.place_at(m, a.0, a.1);
            assert_eq!(Board::drop(&c.zones, &ws, w, m, p), a);
        } } } }
    }
    #[test]
    fn palettes() {
        let mut o = Opts::default();
        o.set_pal(3);
        assert_eq!((o.palette, o.accent), (3, crate::config::PALS[3].accent));
        o.set_pal(0);
        assert_eq!(o, Opts::default());
        // 自己挑过的强调色，回到默认配色时保留
        o.set_pal(4);
        o.accent = 0x123456;
        o.set_pal(0);
        assert_eq!((o.palette, o.accent), (0, 0x123456));
        // 文字与底色要有足够对比
        let lum = |c: u32| { let f = |v: u32| { let v = (v & 255) as f32 / 255.0; if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) } }; 0.2126 * f(c >> 16) + 0.7152 * f(c >> 8) + 0.0722 * f(c) };
        for p in &crate::config::PALS { for (b, t) in [p.dark, p.light] { let (b, t) = (lum(b), lum(t)); let k = (b.max(t) + 0.05) / (b.min(t) + 0.05); assert!(k > 4.4, "{} {k:.1}", p.name); } }
    }
    #[test]
    fn user_place() {
        let mut c = Config::default();
        let left = c.zones[0].clone();
        c.flip_user();
        assert_eq!(c.zones[0][..2], [0, 12]);
        assert_eq!(Config::parse(&c.text()).zones, c.zones);
        c.flip_user();
        assert_eq!(c.zones[0], left);
    }
    #[test]
    fn dock_margin_and_material_reset() {
        assert_eq!(Config::parse("margin=140").margin, 100.0);
        assert_eq!(Config::parse("margin=65").margin, 65.0);
        for (style, expected) in [(FROST, 0.42), (LIQUID, 0.24), (CLEAR, 0.0), (SOLID, 1.0)] {
            let mut o = Opts { style, bar_style: style + 1, ..Opts::default() };
            onboarding::reset(&mut o, "alpha");
            onboarding::reset(&mut o, "bar_alpha");
            assert_eq!((o.alpha, o.bar_alpha), (expected, expected));
        }
    }
    #[test]
    fn presets() {
        for (i, p) in PRESETS.iter().enumerate() {
            // 之前调成悬浮的顶栏，换经典风格后必须回到贴边满宽
            let was = Opts { bar_gap: 9.0, bar_w: 60.0, bar_radius: 12.0, palette: 3, margin: 11.0, ..Default::default() };
            let mut o = was;
            p.put(&mut o);
            if i >= OLD { assert_eq!((o.bar_w, o.palette, o.margin, o.accent), (60.0, 3, 11.0, was.accent), "{}", p.name); }
            else { assert_eq!((o.bar_gap, o.bar_w, o.bar_radius, o.finish), (0.0, 100.0, 0.0, 0), "{}", p.name); }
            assert_eq!(PRESETS.iter().position(|q| q.on(&o)), Some(i));
            // 换来换去再撤销，一项不差
            for q in &PRESETS { q.put(&mut o); }
            relook(&mut o, &was);
            assert_eq!(o, was);
        }
    }
    /// 经典风格写进配置的数值不能变：老用户要能点回原来的样子
    #[test]
    fn classics_frozen() {
        let v: Vec<String> = PRESETS[..OLD].iter().map(|p| format!("{} {} {} {} {} {} {:?} {} {} {} {}", p.name, p.style, p.alpha, p.blur, p.radius, p.margin, p.bar, p.tile as u8, p.look, p.pill, p.pal)).collect();
        assert_eq!(v, [
            "set.liquid 1 0.24 1 0.38 7 (3, 0.0) 1 0 0 0",
            "preset.clear_glass 1 0.06 0.55 0.42 7 (3, 0.0) 1 0 0 0",
            "set.frost 0 0.42 1 0.3 6 (1, 0.35) 1 0 0 0",
            "preset.classic 0 0.62 1 0.07 0 (1, 0.8) 0 0 0 0",
            "set.clear 2 0 0 0.3 6 (3, 0.0) 1 0 0 0",
            "set.solid 3 1 0 0.3 6 (4, 1.0) 1 0 0 0",
            "preset.pill 0 0.5 1 0.5 9 (3, 0.0) 1 0 1 0",
            "preset.tint 1 0.14 1 0.4 7 (3, 0.0) 1 2 0 0",
            "set.mono 0 0.7 1 0.24 6 (1, 0.7) 1 1 0 0",
            "preset.nord 0 0.72 1 0.3 7 (1, 0.72) 1 0 0 1",
            "preset.mocha 3 1 0 0.36 8 (4, 1.0) 1 0 0 2",
            "preset.dracula 3 1 0 0.2 6 (4, 1.0) 1 0 0 3",
            "preset.tokyo 0 0.64 1 0.46 9 (3, 0.0) 1 0 1 5",
            "preset.sakura 1 0.42 1 0.48 8 (1, 0.5) 1 0 0 10",
            "preset.midnight 3 1 0 0.28 5 (4, 1.0) 1 0 0 11",
        ]);
    }
    /// 风格和布局各管各的：谁先谁后结果都一样，也都还认得自己
    #[test]
    fn style_and_layout() {
        use crate::layout::LAYOUTS;
        for (i, p) in PRESETS.iter().enumerate().skip(OLD) {
            for l in &LAYOUTS {
                let (mut a, mut b) = (Config::default(), Config::default());
                l.put(&mut a); p.put(&mut a.o);
                p.put(&mut b.o); l.put(&mut b);
                assert_eq!(a, b, "{} {}", p.name, l.name);
                assert!(p.on(&a.o) && l.on(&a), "{} {}", p.name, l.name);
                // 绕一圈贴边的布局再回来，圆角还在
                LAYOUTS[4].put(&mut a);
                assert_eq!((a.margin, a.radius), (0.0, 0.0));
                LAYOUTS[0].put(&mut a);
                assert_eq!((PRESETS.iter().position(|q| q.on(&a.o)), a.radius), (Some(i), p.radius), "{} {}", p.name, l.name);
            }
        }
        // 自己调过的圆角、悬浮的顶栏，换布局时留着
        let mut c = Config::default();
        (c.radius, c.bar_gap, c.bar_radius) = (0.44, 7.0, 13.0);
        LAYOUTS[1].put(&mut c);
        assert_eq!((c.radius, c.bar_gap, c.bar_radius), (0.44, 7.0, 13.0));
    }

    /// 日历字段的键能认出是哪个来源、哪一项；别的设置不会认错
    #[test]
    fn cal_field_keys() {
        let k = cal_key("abc123", "url");
        assert_eq!(cal_target(&k), Some(("abc123", "url")));
        assert_eq!(cal_target(&cal_key("a:b", "pass")), Some(("a:b", "pass")));
        assert_eq!(cal_target("volume"), None);
        assert_eq!(cal_target("cal:abc:other"), None);
        assert_eq!(cal_target("cal::name"), Some(("", "name")));
    }

    #[test]
    fn plug_set_and_focus_reject_hidden_fields() {
        let mut p = plugin::Plugin::parse_in("zh", "demo", std::path::PathBuf::new(), "\
set=parent | 父项 | text on
set=child | 子项 | switch 0
set=subtext | 子文本 | text hi
set=combo | 下拉 | text a
when=child,subtext,combo:parent=on
".into(), &[]);
        p.field_opts.insert("combo".into(), vec![("A".into(), "a".into()), ("B".into(), "b".into())]);
        let list = [p];
        let mut cfg = Config::default();

        // 父项默认为 on：子开关、子文本与下拉均允许写入/聚焦，纯文本拒绝直接 PlugSet
        assert_eq!(validate_plug_set(&list, &cfg, "demo", "child", "1"), Some(("demo".into(), "1".into())));
        assert_eq!(validate_plug_set(&list, &cfg, "demo", "combo", "b"), Some(("demo".into(), "b".into())));
        assert_eq!(validate_plug_set(&list, &cfg, "demo", "subtext", "x"), None);
        assert!(validate_plug_focus(&list, &cfg, "demo", 0, "subtext"));

        // 编辑父文本框并提交为 off：此前缓存的子开关点击动作、子文本聚焦与打开的下拉菜单写入全部被拒
        cfg.put("demo", "parent", "off".into());
        assert_eq!(validate_plug_set(&list, &cfg, "demo", "child", "1"), None);
        assert_eq!(validate_plug_set(&list, &cfg, "demo", "combo", "b"), None);
        assert!(!validate_plug_focus(&list, &cfg, "demo", 0, "subtext"));
        assert!(!validate_plug_focus(&list, &cfg, "demo", 0, "combo"));

        // 内建配置键（商店、共享灵动岛、搜索框、日历源）不受动态插件字段门禁误拦截
        assert_eq!(validate_plug_set(&list, &cfg, crate::store::PAGE, "sort", "hot"), Some((crate::store::PAGE.into(), "hot".into())));
        assert_eq!(validate_plug_set(&list, &cfg, "demo", plugin::ISLE_SMART, "0"), Some((plugin::ISLE_PREFS.into(), "0".into())));
        assert!(validate_plug_focus(&list, &cfg, "demo", 0, FIND));
        assert!(validate_plug_focus(&list, &cfg, "", 0, &cal_key("abc", "url")));
        assert!(validate_plug_focus(&list, &cfg, crate::store::PAGE, 5, "url"));
        assert!(!validate_plug_focus(&list, &cfg, crate::store::PAGE, 0, "url"));
    }

    #[test]
    fn versions_match_for_news_is_strict() {
        use crate::store::Have;
        // 即使磁盘状态已是 Have::Same，只要内存中本地版本滞后于商店版本，严禁跨源混用更新说明
        assert!(!versions_match_for_news("1.0.0", "2.0.0", Have::Same));
        assert!(!versions_match_for_news("2.0.0", "1.0.0", Have::Same));
        assert!(!versions_match_for_news("1.2.4", "", Have::Same));
        assert!(!versions_match_for_news("", "1.2.5", Have::Same));
        assert!(versions_match_for_news("1.2.5", "1.2.5", Have::Same));
        assert!(versions_match_for_news("1.2.5", "1.2.5", Have::Edited));
        assert!(versions_match_for_news("", "", Have::Same));
        assert!(!versions_match_for_news("", "", Have::Differs));
        // 超过 24 字符展示截断上限或超过 64 字符的非数字构建版本也不产生碰撞
        let k1 = plugin::ver_key("1.2.3+build.20261229.1234");
        let k2 = plugin::ver_key("1.2.3+build.20261229.1235");
        assert_eq!(plugin::ver("1.2.3+build.20261229.1234"), plugin::ver("1.2.3+build.20261229.1235"));
        assert!(!versions_match_for_news(&k1, &k2, Have::Same));
        assert!(versions_match_for_news(&k1, &k1, Have::Same));
        let long_a = format!("1.0.0+{}", "a".repeat(80));
        let long_b = format!("1.0.0+{}b", "a".repeat(79));
        assert_ne!(plugin::ver_key(&long_a), plugin::ver_key(&long_b));
        assert!(!versions_match_for_news(&plugin::ver_key(&long_a), &plugin::ver_key(&long_b), Have::Same));
        // 下划线等非字母数字字符不被删除合并，且原文键与摘要键带不同前缀互不冲突
        assert_ne!(plugin::ver_key("1.2.3+build.20261229.1234_a"), plugin::ver_key("1.2.3+build.20261229.1234a"));
        let hashed = plugin::ver_key(&long_a);
        assert!(hashed.starts_with("h:"));
        assert_ne!(hashed, plugin::ver_key(&hashed[2..]));
        // 更新卡片目标版本文案：商店版本缺失时不回退本地版本；本地版本为空时展示商店目标版本
        assert_eq!(update_ver_label(true, "1.2.3", ""), "");
        assert_eq!(update_ver_label(true, "", "1.2.5"), "1.2.5");
        assert_eq!(update_ver_label(true, "1.2.4", "1.2.5"), "1.2.4 → 1.2.5");
        assert_eq!(update_ver_label(true, "1.2.5", "1.2.5"), "1.2.5");
        assert_eq!(update_ver_label(false, "1.2.4", "1.2.5"), "");
    }
}
