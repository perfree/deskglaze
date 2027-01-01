//! 配置：%APPDATA%\DeskGlaze\config.ini，简单的 key=value。
//! 标量设置集中在 Opts（Copy），动画每帧复制它不产生堆分配。
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pin {
    pub name: String,
    /// Dock 上的自定义显示名，不改变启动参数或应用身份。
    pub alias: String,
    pub target: String,
    pub args: String,
    /// 工作目录，空时沿用快捷方式或程序的默认目录
    pub cwd: String,
    /// 自定义图标文件（png / jpg / ico / exe），空则用应用自带图标
    pub icon: String,
    /// Dock 上的分组编号，相同的叠成一个；空的单独显示
    pub group: String,
}

/// 应用面板里的分组：名称、包含项以及是否折叠
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group { pub name: String, pub items: Vec<String>, pub fold: bool }
/// 分组名去掉配置文件里有特殊含义的字符，过长的截短
pub fn group_name(s: &str) -> String { s.replace(['|', '\n', '\r'], " ").trim().chars().take(24).collect::<String>().trim().into() }
#[derive(Clone, Debug, PartialEq)]
pub struct Hotkey { pub keys: String, pub target: String, pub args: String }

/// 顶栏模块：(标识, 显示名)
pub const MODS: [(&str, &str); 13] = [
    ("logo", "mod.logo"), ("app", "mod.app"), ("menu", "mod.menu"), ("plugins", "mod.plugins"), ("tray", "mod.tray"),
    ("desks", "mod.desks"), ("ime", "mod.ime"), ("status", "mod.status"), ("notif", "mod.notif"), ("clock", "mod.clock"),
    ("start", "mod.start"), ("tasks", "mod.tasks"), ("user", "mod.user"),
];

/// 控制中心的模块：(标识, 显示名, 图标, 形状)。形状：0 方块（一行两个）1 整行 2 小按钮（一行五个）
const CTLS: &[(&str, &str, u32, u8)] = &[
    ("wifi", "ctl.wifi", 0xE701, 0), ("bt", "ctl.bt", 0xE702, 0), ("dark", "ctl.dark", 0xE708, 0), ("net", "ctl.net", 0xE968, 0),
    ("dnd", "ctl.dnd", 0xE7ED, 0), ("hide", "ctl.hide", 0xE90E, 0), ("genie", "ctl.genie", 0xE81E, 0),
    ("media", "ctl.media", 0xE8D6, 1), ("bright", "ctl.bright", 0xE706, 1), ("sound", "ctl.sound", 0xE767, 1), ("stats", "ctl.stats", 0xE9D9, 1),
    ("shot", "ctl.shot", 0xE7C5, 2), ("cast", "ctl.cast", 0xEBC6, 2), ("night", "ctl.night", 0xF08C, 2), ("power", "ctl.power", 0xE945, 2), ("sys", "ctl.sys", 0xE713, 2),
    ("lock", "ctl.lock", 0xE72E, 2), ("sleep", "ctl.sleep", 0xE708, 2), ("record", "ctl.record", 0xE714, 2), ("clip", "ctl.clip", 0xE77F, 2), ("calc", "ctl.calc", 0xE8EF, 2),
    ("task", "ctl.task", 0xE9F5, 2), ("desk", "ctl.desk", 0xE7F4, 2), ("term", "ctl.term", 0xE756, 2), ("files", "ctl.files", 0xE8B7, 2), ("emoji", "ctl.emoji", 0xE76E, 2), ("shut", "ctl.shut", 0xE7E8, 2),
    ("battery", "ctl.battery", 0xE83F, 1), ("monitor", "ctl.monitor", 0xE9D9, 2),
];
/// 插件也能当模块用，写成「@插件标识」；下标从 OWN 开始，按第一次见到的先后分配，只在这次运行里有效
pub const OWN: u8 = 64;
struct Own { id: &'static str, name: String, icon: u32, /** 在控制中心里的形状，没有或没启用是 None */ shape: Option<u8> }
static OWNS: std::sync::Mutex<Vec<Own>> = std::sync::Mutex::new(Vec::new());
pub fn own(id: &str) -> Option<u8> {
    if id.is_empty() || id.contains([',', '|', '=']) || id.chars().any(char::is_control) { return None; }
    let mut v = OWNS.lock().unwrap();
    let i = v.iter().position(|o| &o.id[1..] == id).or_else(|| (v.len() < 190).then(|| {
        v.push(Own { id: Box::leak(format!("@{id}").into_boxed_str()), name: id.into(), icon: 0, shape: None });
        v.len() - 1
    }))?;
    Some(OWN + i as u8)
}
/// 登记插件的名称、图标、在控制中心里的形状
pub fn own_as(id: &str, name: &str, icon: u32, shape: Option<u8>) {
    let Some(i) = own(id) else { return };
    let o = &mut OWNS.lock().unwrap()[(i - OWN) as usize];
    (o.name, o.icon, o.shape) = (name.into(), icon, shape);
}
fn owned<T>(i: u8, f: impl FnOnce(&Own) -> T) -> Option<T> { OWNS.lock().unwrap().get(i.checked_sub(OWN)? as usize).map(f) }
/// 一共有多少个下标，给按下标排的表用
pub fn mods_len() -> usize { OWN as usize + OWNS.lock().unwrap().len() }
/// 顶栏模块的标识、显示名
pub fn mod_id(i: u8) -> &'static str { MODS.get(i as usize).map(|m| m.0).or_else(|| owned(i, |o| o.id)).unwrap_or("") }
pub fn mod_name(i: u8) -> String { MODS.get(i as usize).map(|m| crate::lang::tr(m.1).to_string()).or_else(|| owned(i, |o| o.name.clone())).unwrap_or_default() }
/// 控制中心的模块：(标识, 显示名, 图标, 形状)；插件没启用时是 None
pub fn ctl(i: u8) -> Option<(&'static str, String, u32, u8)> {
    if let Some(c) = CTLS.get(i as usize) { return Some((c.0, crate::lang::tr(c.1).to_string(), c.2, c.3)); }
    owned(i, |o| o.shape.map(|s| (o.id, o.name.clone(), if o.icon == 0 { 0xEA86 } else { o.icon }, s)))?
}
fn shape(i: u8) -> Option<u8> { CTLS.get(i as usize).map(|c| c.3).or_else(|| owned(i, |o| o.shape)?) }
fn ctl_id(i: u8) -> &'static str { CTLS.get(i as usize).map(|c| c.0).or_else(|| owned(i, |o| o.id)).unwrap_or("") }
fn find(s: &str, base: impl Fn(&str) -> Option<usize>) -> Option<u8> { let s = s.trim(); match s.strip_prefix('@') { Some(id) => own(id), None => base(s).map(|i| i as u8) } }

/// 主题插件能改的外观选项（清单里写 look_名称=值）。只有长相，碰不到系统行为和隐私相关的开关
const LOOKS: [&str; 59] = [
    "style", "alpha", "blur", "bar_style", "bar_alpha", "panel_style", "panel_alpha", "panel_radius", "apps_style", "apps_alpha", "apps_radius", "apps_icon", "edge", "shadow", "speed", "motion_style",
    "icon", "mag_scale", "magnify", "gap", "radius", "margin", "align", "dock_w", "dock_h", "dot_style", "dot_accent", "icon_look", "tile", "labels", "hover_box", "dim",
    "bar_h", "bar_w", "bar_gap", "bar_radius", "bar_font", "bar_icon", "bar_pill", "float_islands", "bar_ink", "bar_bold", "font", "logo", "theme", "palette", "accent", "accent_auto", "bounce", "genie", "genie_min", "genie_open", "genie_close", "genie_tray", "wobble", "apps_view", "apps_fx", "middle", "finish",
];
/// 主人自己改过的外观项记在这个设置里：那几项不再听主题的
const LOOK_OWN: &str = "#look";
/// 主题里的 (底色, 文字)：「1E1E2E,CDD6F4」
pub fn duo(s: &str) -> Option<(u32, u32)> { let h = |x: &str| { let x = x.trim().trim_start_matches('#'); (x.len() == 6).then(|| u32::from_str_radix(x, 16).ok())? }; let (a, b) = s.split_once(',')?; Some((h(a)?, h(b)?)) }
/// 一项外观：(来自哪个插件, 选项, 值)
pub type Look = (String, String, String);
pub fn look_ok(k: &str, v: &str) -> bool { match k { "dark" | "light" => duo(v).is_some(), k => LOOKS.contains(&k) && Opts::default().put_str(k, v) } }

const CONTROL: &str = "wifi,bt,dark,net,battery,media,bright,sound,stats,shot,cast,night,power,sys";
fn ctls(v: &str) -> Vec<u8> {
    let mut o: Vec<u8> = vec![];
    for s in v.split(',') { if let Some(i) = find(s, |s| CTLS.iter().position(|m| m.0 == s)) { if !o.contains(&i) { o.push(i); } } }
    o
}

pub const FROST: u8 = 0;
pub const LIQUID: u8 = 1;
pub const CLEAR: u8 = 2;
pub const SOLID: u8 = 3;

/// 底板的画法（finish），与材质无关。编号存在配置和主题里，只能往后加；0 是一直以来的样子
pub const BOLD: u8 = 1;
pub const NEON: u8 = 2;
pub const BLEND: u8 = 3;
pub const WIRE: u8 = 4;
pub const LIFT: u8 = 5;
/// Dock 没有整块底板，每个图标一块
pub const TILES: u8 = 6;
/// Dock 的底板只有下半截，图标立在上面
pub const STAND: u8 = 7;
pub const FLAT: u8 = 8;
pub const FINISHES: [&str; 9] = ["finish.none", "finish.bold", "finish.neon", "finish.blend", "finish.wire", "finish.lift", "finish.tiles", "finish.shelf", "finish.flat"];

macro_rules! opts {
    (flag { $($b:ident = $bd:expr,)* } num { $($n:ident = $nd:expr, $lo:expr, $hi:expr;)* } pick { $($p:ident = $pd:expr, $pm:expr;)* }) => {
        #[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        #[serde(default)]
        pub struct Opts { $(pub $b: bool,)* $(pub $n: f32,)* $(pub $p: u8,)* pub accent: u32,
            /// None 沿用主题、底板与强调色规则。自定义颜色只覆盖 Dock。
            pub dock_dot_color: Option<u32>,
            /** 正在处理的这块屏不显示顶栏 / Dock，不存盘（见 view.rs） */ pub no_bar: bool, pub no_dock: bool, /** 这块屏底边留着的系统任务栏有多高，不存盘（见 view.rs） */ pub under: f32 }
        impl Default for Opts {
            fn default() -> Opts { Opts { $($b: $bd,)* $($n: $nd,)* $($p: $pd,)* accent: 0x0A84FF, dock_dot_color: None, no_bar: false, no_dock: false, under: 0.0 } }
        }
        impl Opts {
            pub fn flag(&mut self, k: &str) -> Option<&mut bool> { match k { $(stringify!($b) => Some(&mut self.$b),)* _ => None } }
            /// (值, 最小, 最大)
            pub fn num(&mut self, k: &str) -> Option<(&mut f32, f32, f32)> { match k { $(stringify!($n) => Some((&mut self.$n, $lo, $hi)),)* _ => None } }
            /// (值, 选项个数)
            pub fn pick(&mut self, k: &str) -> Option<(&mut u8, u8)> { match k { $(stringify!($p) => Some((&mut self.$p, $pm)),)* _ => None } }
            fn write(&self, s: &mut String) {
                $(*s += &format!("{}={}\n", stringify!($b), self.$b as u8);)*
                $(*s += &format!("{}={}\n", stringify!($n), self.$n);)*
                $(*s += &format!("{}={}\n", stringify!($p), self.$p);)*
                *s += &format!("accent={:06X}\n", self.accent);
                if let Some(c) = self.dock_dot_color { *s += &format!("dock_dot_color={c:06X}\n"); }
            }
        }
    };
}

opts! {
    flag {
        preview_feishu = false, preview_dingtalk = false, notify_bounce = true,
        sound_folded = false, mixer_open = false, stack_hover = true,
        recording_mode = false,
        tile = true, magnify = true, autohide = false, hide_taskbar = true, tray_host = true, own_toasts = true, previews = true, glance = true, update = true,
        apps_button = true, show_bin = true, apps_names = true, apps_tools = false, apps_junk = false, show_running = true, desk_here = false, labels = true, bounce = true, genie = true, genie_min = true, genie_open = true, genie_close = true, genie_tray = true, game_mode = true, panel_fx = true, wobble = false, click_min = true, wheel = false,
        bar = true, st_battery = true, st_percent = false, st_net = true, st_volume = true, st_control = true, dnd = false, admin = true,
        dock = true, task_names = false, dot_accent = false, accent_auto = false, bar_bold = false, float_islands = false, pinyin_icon = false, dim = false, hover_box = false, apps_end = false, dock_lock = false, stack = true, wins_here = true, wins_jump = false, tray_notes = true, tray_blink = false, tray_drag = false, bar_autohide = false, bar_sliver = false, lunar = true, cal_show = true, cal_badges = false, badges = false,
        slide_fx = true, dock_float = false, text_follow = false, week_sun = false, bar_max_any = false, dot_many = true, dock_numbers = false, win_v = false, win_v_paste = true, alt_tab = false, alt_tab_skip_full = false, switcher_delay_on = true, switcher_here = false,
        desk_ink = false, desk_dbl = false, desk_remember = false, isle_multi = false, isle_fullscreen = false, isle_motion = true, isle_lyric_progress = false, isle_timers = true, dock_tray = false,
    }
    num {
        dock_dot_opacity = 1.0, 0.0, 1.0;
        icon = 48.0, 28.0, 80.0; mag_scale = 1.6, 1.1, 2.2; gap = 6.0, 0.0, 24.0; radius = 0.30, 0.0, 0.5;
        divider_width = 13.0, 4.0, 64.0; dock_visible = 100.0, 30.0, 100.0;
        bar_reveal_ms = 200.0, 0.0, 1000.0;
        hide_wait = 0.4, 0.0, 3.0; click_gap = 0.5, 0.0, 1.0; dock_w = 0.0, 0.0, 100.0; dock_h = 0.0, 0.0, 40.0; margin = 6.0, 0.0, 100.0;
        alpha = 0.55, 0.0, 1.0; blur = 1.0, 0.0, 1.0; bar_alpha = 0.55, 0.0, 1.0;
        bar_h = 30.0, 24.0, 48.0; bar_w = 100.0, 40.0, 100.0; bar_gap = 0.0, 0.0, 20.0; bar_radius = 0.0, 0.0, 24.0;
        bar_font = 13.0, 11.0, 18.0; bar_icon = 15.0, 12.0, 22.0; tray_max = 8.0, 0.0, 16.0; toast_secs = 5.0, 2.0, 20.0;
        panel_alpha = 0.80, 0.0, 1.0; panel_radius = 0.0, 0.0, 32.0;
        apps_alpha = 0.80, 0.0, 1.0; apps_radius = 0.0, 0.0, 40.0; apps_w = 760.0, 480.0, 1600.0; apps_h = 540.0, 360.0, 1200.0; apps_icon = 52.0, 32.0, 80.0;
        group_icon = 48.0, 32.0, 80.0; group_gap = 12.0, 0.0, 36.0; group_radius = 0.45, 0.0, 1.0; group_alpha = 0.82, 0.0, 1.0;
        switcher_w = 208.0, 140.0, 320.0; switcher_cols = 5.0, 2.0, 8.0; switcher_rows = 3.0, 1.0, 6.0; switcher_gap = 10.0, 4.0, 24.0; switcher_alpha = 0.80, 0.0, 1.0; switcher_radius = 0.0, 0.0, 32.0; switcher_delay = 180.0, 50.0, 500.0;
        edge = 1.0, 0.0, 1.6; shadow = 1.0, 0.0, 2.0; shadow_dist = 1.0, 0.0, 3.0; shadow_angle = 90.0, 0.0, 360.0; lens_power = 1.0, 0.0, 2.0; speed = 1.0, 0.5, 2.0; ui_scale = 1.0, 0.75, 1.5;
    }
    pick {
        style = FROST, 4; bar_style = 0, 5; theme = 0, 4; bar_ink = 0, 3; bar_max = 0, 4; align = 1, 3; middle = 0, 3; logo = 0, 6; toast_pos = 0, 4; notes_pos = 0, 3;
        st_percent_pos = 0, 2;
        panel_style = 0, 5; apps_style = 0, 5; apps_view = 0, 7; apps_files = 0, 4; apps_pos = 0, 10; apps_fx = 0, 4; apps_tab = 1, 6; apps_sort = 0, 4; apps_group_view = 0, 2; start_pins = 0, 2;
        switcher_style = 0, 5; switcher_view = 0, 7; switcher_side = 0, 2;
        bar_pos = 0, 2; dock_pos = 0, 4; hide_when = 0, 3; bar_hide_when = 0, 3; dot_style = 0, 6; icon_look = 0, 4; bar_pill = 0, 3; motion_style = 0, 3; font = 0, 6;
        lang = 0, crate::lang::OPTIONS.len() as u8; palette = 0, 12; bar_user = 0, 3; bar_wheel = 0, 3; bar_dbl = 0, 5;
        hot_a = 0, 9; hot_b = 0, 9; hot_c = 0, 9; hot_d = 0, 9;
        render = 0, 4; remote_mode = 0, 3; finish = 0, 9; win_btn = 0, 2; isle_dark_scope = 0, 3; isle_shot_secs = 0, 6;
    }
}

/// 一套配色：深色、浅色模式各自的 (底色, 文字)，以及强调色
pub struct Pal { pub name: &'static str, pub dark: (u32, u32), pub light: (u32, u32), pub accent: u32 }
const fn pal(name: &'static str, dark: (u32, u32), light: (u32, u32), accent: u32) -> Pal { Pal { name, dark, light, accent } }
pub const PALS: [Pal; 12] = [
    pal("pal.default", (0x1E1E20, 0xFFFFFF), (0xF6F6F8, 0x101012), 0x0A84FF),
    pal("Nord", (0x2E3440, 0xECEFF4), (0xECEFF4, 0x2E3440), 0x5E81AC),
    pal("Catppuccin", (0x1E1E2E, 0xCDD6F4), (0xEFF1F5, 0x4C4F69), 0x8839EF),
    pal("Dracula", (0x282A36, 0xF8F8F2), (0xF8F8F2, 0x282A36), 0xBD93F9),
    pal("Gruvbox", (0x282828, 0xEBDBB2), (0xFBF1C7, 0x3C3836), 0xD65D0E),
    pal("Tokyo Night", (0x1A1B26, 0xC0CAF5), (0xE1E2E7, 0x343B58), 0x7AA2F7),
    pal("Rosé Pine", (0x191724, 0xE0DEF4), (0xFAF4ED, 0x575279), 0xEB6F92),
    pal("Everforest", (0x2D353B, 0xD3C6AA), (0xFDF6E3, 0x5C6A72), 0x8DA101),
    pal("Solarized", (0x002B36, 0xEEE8D5), (0xFDF6E3, 0x586E75), 0x268BD2),
    pal("One Dark", (0x282C34, 0xD7DAE0), (0xFAFAFA, 0x383A42), 0x4078F2),
    pal("pal.sakura", (0x3A2A33, 0xFBE9F0), (0xFFF0F5, 0x5A3A48), 0xF472A0),
    pal("pal.midnight", (0x000000, 0xF2F2F7), (0xFFFFFF, 0x101012), 0x5E5CE6),
];

impl Opts {
    /// 一个选项的值写成文字
    fn text_of(&mut self, k: &str) -> Option<String> {
        if k == "accent" { return Some(format!("{:06X}", self.accent)); }
        if let Some(b) = self.flag(k) { return Some((*b as u8).to_string()); }
        if let Some(n) = self.num(k) { return Some(n.0.to_string()); }
        self.pick(k).map(|p| p.0.to_string())
    }
    /// 反过来；超出范围的夹回去，不像样的不改，返回 false
    fn put_str(&mut self, k: &str, v: &str) -> bool {
        let v = v.trim();
        if k == "accent" { let Some(x) = u32::from_str_radix(v.trim_start_matches('#'), 16).ok().filter(|x| *x <= 0xFFFFFF) else { return false }; self.accent = x; return true; }
        if let Some(b) = self.flag(k) { if !matches!(v, "0" | "1") { return false; } *b = v == "1"; return true; }
        if let Some((x, lo, hi)) = self.num(k) { let Some(n) = v.parse::<f32>().ok().filter(|n| n.is_finite()) else { return false }; *x = n.clamp(lo, hi); return true; }
        if let Some((x, n)) = self.pick(k) { let Some(i) = v.parse::<u8>().ok().filter(|i| *i < n) else { return false }; *x = i; return true; }
        false
    }
    /// 换配色，强调色一起换；回到默认时，主人自己挑过的强调色保留
    pub fn set_pal(&mut self, i: u8) {
        let old = &PALS[self.palette as usize];
        if i > 0 { (self.accent, self.accent_auto) = (PALS[i as usize].accent, false); } else if self.accent == old.accent { self.accent = PALS[0].accent; }
        self.palette = i;
    }
    /// 按主题设置决定是否深色
    pub fn dark(&self) -> bool {
        match self.theme {
            1 => false,
            2 => true,
            3 => { let h = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wHour; !(7..19).contains(&h) }
            _ => crate::sys::dark(),
        }
    }
    /// Dock 上默认的运行指示跟着底板的画法走；主人指定过的听主人的
    pub fn dot(&self) -> u8 { match (self.dot_style, self.finish) { (0, BOLD) => 4, (0, NEON) => 2, (0, FLAT) => 3, (0, _) => 1, (k, _) => k } }
    /// 顶栏实际材质：(风格, 不透明度)
    pub fn bar_look(&self) -> (u8, f32) { if self.bar_style == 0 { (self.style, self.alpha) } else { (self.bar_style - 1, self.bar_alpha) } }
    /// 是否有任何地方用到系统模糊；都不用时不创建合成器，最省内存
    pub fn needs_glass(&self) -> bool { self.style != SOLID || self.bar_look().0 < CLEAR || [self.panel_style, self.apps_style, self.switcher_style].iter().any(|s| (1..=2).contains(s)) }
    /// 有没有任何地方用液态玻璃
    pub fn any_liquid(&self) -> bool { self.style == LIQUID || self.bar_look().0 == LIQUID || [self.panel_style, self.apps_style, self.switcher_style].contains(&(LIQUID + 1)) }
    /// 正在处理的这块屏上有没有顶栏 / Dock
    pub fn bar_on(&self) -> bool { self.bar && !self.no_bar }
    pub fn dock_on(&self) -> bool { self.dock && !self.no_dock }
    /// Dock 要向系统预留位置；自动隐藏和悬浮时不留，窗口最大化能占满屏幕
    pub fn dock_room(&self) -> bool { self.dock_on() && !self.autohide && !self.dock_float }
    /// 顶栏占用的总高度
    pub fn bar_total(&self) -> f32 { if self.bar_on() { self.bar_h + 2.0 * self.bar_gap } else { 0.0 } }
    /// 自动隐藏只在被窗口挡住时发生
    pub fn dodge(&self) -> bool { self.dock_on() && self.autohide && self.hide_when > 0 }
    /// 底边的 Dock 会把壁纸折射进玻璃边缘
    pub fn dock_bends(&self) -> bool { self.dock_on() && self.dock_pos == 0 && self.style == LIQUID }
    /// 顶栏自动隐藏只在被窗口挡住或最大化时发生
    pub fn bar_dodge(&self) -> bool { self.bar_on() && self.bar_autohide && self.bar_hide_when > 0 }
    /// 任务栏按窗口显示带标题的按钮
    pub fn listing(&self) -> bool { self.task_names }
    /// 顶栏放在屏幕底边（任务栏样式）
    pub fn low(&self) -> bool { self.bar_on() && self.bar_pos == 1 }
    /// 屏幕顶边 / 底边被顶栏占用的高度
    pub fn bar_top(&self) -> f32 { if self.low() { 0.0 } else { self.bar_total() } }
    /// 没隐藏系统任务栏时，Dock 和面板都叠在它上面
    pub fn bar_bot(&self) -> f32 { if self.low() { self.bar_total() } else { self.under } }
    /// 顶部占位是否随最大化或全屏状态变化。
    pub fn dynamic_top(&self) -> bool { self.bar_on() && !self.low() && self.bar_autohide && self.bar_hide_when == 1 }
    /// 最大化时才收起的顶栏，平时给桌面图标留位。临时唤出不挤压最大化窗口。
    pub fn top_reserve(&self, blocked: bool) -> f32 {
        if !self.bar_autohide || (self.dynamic_top() && !blocked) { self.bar_top() } else { 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub o: Opts,
    /// 时间格式，见 fmt_time
    pub clock: String,
    /// 顶栏左 / 中 / 右各放哪些模块（MODS 下标），没列出的隐藏
    pub zones: [Vec<u8>; 3],
    pub hotkeys: Vec<Hotkey>,
    /// 已启用的插件
    pub plugins: Vec<String>,
    /// 设置列表里插件的先后，没启用的也在内：开关时不换位置。启用的以 plugins 为准，见 line
    pub plug_order: Vec<String>,
    pub bar_keep: Vec<String>,
    /// 手动收进“更多”的插件。自动溢出的插件只记排序，不强制隐藏。
    pub bar_more: Vec<String>,
    pub bar_more_order: Vec<String>,
    /// 插件设置：(插件, 键, 值)，只存改过的
    pub sets: Vec<(String, String, String)>,
    pub pins: Vec<Pin>,
    /// 应用面板里不显示的应用、改过的分类
    pub hidden: Vec<String>,
    pub stars: Vec<String>,
    pub placement: std::collections::BTreeMap<String, crate::placement::Rule>,
    pub kinds: Vec<(String, u8)>,
    /// 应用面板里自己建的分组
    pub groups: Vec<Group>,
    /// 不弹横幅的应用
    pub mutes: Vec<String>,
    /// 托盘图标：(程序，或「程序:第几个」单独指定其中一个, 常驻显示 / 收进「更多」)
    pub trays: Vec<(String, bool)>,
    /// 托盘图标自定义顺序（键见 Config::tray_key）
    pub tray_order: Vec<String>,
    /// 控制中心显示哪些模块、什么顺序（CTLS 下标）
    pub control: Vec<u8>,
    /// 设置列表里这些模块的先后，没显示的也在内
    pub ctl_order: Vec<u8>,
    /// 自定义图标：(应用标识或 #开头的内置图标, 图片文件)
    pub icons: Vec<(String, String)>,
    /// 各显示器：(标识, 显示顶栏, 显示 Dock)，只记关掉过的；以及托盘、灵动岛、通知放在哪块屏，空是跟随系统主屏
    pub screens: Vec<(String, bool, bool)>,
    pub home: String,
    /// 任务管理器替代程序。空值沿用系统的 taskmgr.exe 入口。
    pub task_manager: String,
    /// 专辑封面在没有播放时打开的本地程序。由用户选择，不接受插件脚本指定的路径。
    pub idle_player: String,
    pub custom_font: String,
    pub custom_apps: Vec<String>,
    pub badge_source: String,
    /// 原生托盘插槽所在的显示器设备路径。空串表示在所有可见顶栏上显示。
    pub slot_screen: String,
    /// 主题插件盖住的选项：(插件, 选项, 主人自己的值, 主题的值)。不存盘，存盘时写主人自己的
    pub over: Vec<(String, String, String, String)>,
    /// 主题插件的配色：深色、浅色各自的 (底色, 文字)
    pub tones: Option<[(u32, u32); 2]>,
    /// 设置窗口的大小，没调过是 0
    pub win: (f32, f32),
    pub first_run: bool,
}
impl Opts {
    pub fn remember_icons(&self) -> bool { self.desk_dbl && self.desk_remember }
    pub fn genie_enabled(&self) -> bool { self.genie && (self.genie_min || self.genie_open || self.genie_close || self.genie_tray) }
    /// 录屏选区消失后也要保持暂停，直到用户手动关闭。全屏与窗口动画沿用同一套多屏判断。
    pub fn pause_capture(&self, game: bool, any_full: bool) -> bool { self.recording_mode || game || any_full }
}
impl std::ops::Deref for Config { type Target = Opts; fn deref(&self) -> &Opts { &self.o } }
impl std::ops::DerefMut for Config { fn deref_mut(&mut self) -> &mut Opts { &mut self.o } }

/// 配置目录。只在第一次调用时建目录：几乎所有读写状态文件的地方都先经过这里
pub fn dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let p = PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("DeskGlaze");
        let _ = std::fs::create_dir_all(&p);
        p
    }).clone()
}

const LOG_BYTES: u64 = 256 * 1024;

pub fn log(s: &str) {
    // 测试里的模拟更新、回滚等消息交给测试框架捕获，避免混入安装版的故障记录。
    if cfg!(test) { eprintln!("{s}"); return; }
    // 同一进程的多个工作线程不能同时判断轮转、改名和追加。
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let _ = append_log(&dir(), s);
}

fn append_log(home: &std::path::Path, s: &str) -> std::io::Result<()> {
    use std::io::Write;
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let mut line = format!("{:02}-{:02} {:02}:{:02}:{:02} ", t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let room = LOG_BYTES as usize - line.len() - 1;
    if s.len() > room {
        line.push_str(&s[..s.floor_char_boundary(room - "…".len())]);
        line.push('…');
    } else { line.push_str(s); }
    line.push('\n');
    let p = home.join("log.txt");
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
    // 旧日志被占用时跳过本次写入，下次再试，避免轮转失败后无限追加。
    if f.metadata()?.len() > LOG_BYTES - line.len() as u64 {
        drop(f);
        std::fs::rename(&p, home.join("log.old.txt"))?;
        f = std::fs::OpenOptions::new().create(true).append(true).open(p)?;
    }
    f.write_all(line.as_bytes())
}



pub fn zone(v: &str) -> Vec<u8> { v.split(',').filter_map(|s| find(s, |s| MODS.iter().position(|m| m.0 == s))).collect() }

/// 列表里的先后：记着的顺序在前，没记过的启用项、其余的依次接上；启用的之间总是照 on 的先后
fn line<T: Clone + PartialEq>(order: &[T], on: &[T], all: &[T]) -> Vec<T> {
    let mut v: Vec<T> = vec![];
    for x in order.iter().chain(on).chain(all) { if !v.contains(x) { v.push(x.clone()); } }
    let mut next = on.iter();
    for x in &mut v { if on.contains(x) { if let Some(n) = next.next() { *x = n.clone(); } } }
    v
}

impl Default for Config {
    fn default() -> Config {
        Config {
            o: Opts { lunar: crate::lang::zh(), ..Opts::default() }, clock: t!("clock.1").into(), zones: [zone("logo,app,menu"), vec![], zone("plugins,tray,desks,ime,status,notif,clock")],
            hotkeys: vec![], plugins: vec![], plug_order: vec![], bar_keep: vec![], bar_more: vec![], bar_more_order: vec![], sets: vec![], pins: vec![], hidden: vec![], stars: vec![], placement: Default::default(), kinds: vec![], groups: vec![], mutes: vec![], trays: vec![], tray_order: vec![], control: ctls(CONTROL), ctl_order: vec![], icons: vec![], screens: vec![], home: String::new(), task_manager: String::new(), idle_player: String::new(), custom_font: String::new(), custom_apps: vec![], badge_source: String::new(), slot_screen: String::new(), over: vec![], tones: None, win: (0.0, 0.0), first_run: true,
        }
    }
}

pub fn valid_font(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(char::is_control) && name.encode_utf16().count() < 32
}

pub fn local_exe_path(path: &str) -> bool { local_program(path, &["exe"]) }

fn local_program(path: &str, extensions: &[&str]) -> bool {
    let p = std::path::Path::new(path);
    matches!(p.components().next(), Some(std::path::Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_)))
        && p.is_absolute() && p.extension().is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)))
        && !path.contains(['"', '\n', '\r', '\0'])
}

impl Config {
    pub fn add_custom_app(&mut self, path: &str) {
        if local_program(path, &["exe", "lnk"]) && !self.custom_apps.iter().any(|t| t.eq_ignore_ascii_case(path)) {
            self.custom_apps.push(path.into());
        }
    }
    pub fn bin_visible(&self) -> bool { self.show_bin || self.pins.iter().any(|p| p.target == crate::drop::BIN) }

    pub fn task_manager_target(&self) -> &str {
        if local_exe_path(&self.task_manager) && std::path::Path::new(&self.task_manager).is_file() {
            &self.task_manager
        } else { "taskmgr.exe" }
    }

    pub fn view_bar_opts(&self, id: &str) -> Opts {
        Opts { no_bar: !self.on_screen(id).0, ..self.o }
    }
    pub fn load() -> Self {
        // 先定语言：没写在文件里的默认值（时间格式、农历）跟着语言走
        let s = std::fs::read_to_string(dir().join("config.ini"));
        crate::lang::set(s.as_deref().map_or(0, Self::lang_in));
        // 无法读取旧文件不等于初次使用，不能在启动时用新用户配置覆盖它。
        let mut c = match s {
            Ok(s) => Self::parse(&s),
            Err(e) => Config { first_run: e.kind() == std::io::ErrorKind::NotFound, ..Default::default() },
        };
        c.settle();
        c
    }
    /// 固定项和自定义图标里写着 Scoop 版本文件夹的，换成更新后不变的路径（见 tasks::steady）
    pub fn settle(&mut self) {
        use crate::tasks::steady;
        let mut moved = false;
        for p in &mut self.pins { let t = steady(&p.target).into_owned(); if t != p.target { (p.target, moved) = (t, true); } }
        // 更新后重新固定过的，换完就成了两份
        if moved { let mut v: Vec<Pin> = vec![]; for p in self.pins.drain(..) { if !v.iter().any(|q| q.target.eq_ignore_ascii_case(&p.target) && q.args == p.args && q.cwd == p.cwd) { v.push(p); } } self.pins = v; }
        for i in &mut self.icons { let k = steady(&i.0).into_owned(); if k != i.0 { i.0 = if i.0 == i.0.to_lowercase() { k.to_lowercase() } else { k }; } }
    }
    fn lang_in(s: &str) -> u8 { s.lines().find_map(|l| l.trim().strip_prefix("lang=")).and_then(|v| v.trim().parse().ok()).filter(|n| (*n as usize) < crate::lang::OPTIONS.len()).unwrap_or(0) }
    /// 只取语言设置，给用完就退出的子进程用
    pub fn pick_lang() -> u8 { std::fs::read_to_string(dir().join("config.ini")).map_or(0, |s| Self::lang_in(&s)) }
    /// 时间格式若是别的语言的预设，换成当前语言对应的那个
    pub fn localize(&mut self) {
        let base = self.clock.replace(":ss", "").replace(" {lunar}", "");
        let Some(f) = crate::lang::clock(&base) else { return };
        let (s, l) = (self.secs(), self.clock_lunar());
        self.clock = f.into();
        self.set_secs(s);
        self.set_clock_lunar(l);
    }

    pub fn parse(s: &str) -> Self {
        let mut c = Config { first_run: false, ..Default::default() };
        let (mut secs, mut solid, mut styled, mut clock, mut bar_hide_when) = (false, false, false, false, false);
        let mut percent_pos = false;
        for l in s.trim_start_matches('\u{feff}').lines() {
            let Some((k, raw_v)) = l.split_once('=') else { continue };
            let (k, v) = (k.trim(), raw_v.trim());
            if let Some(b) = c.flag(k) { *b = v == "1"; continue; }
            if let Some((x, lo, hi)) = c.num(k) {
                if let Some(n) = v.parse::<f32>().ok().filter(|n| n.is_finite()) { *x = n.clamp(lo, hi); }
                continue;
            }
            if let Some((x, n)) = c.pick(k) {
                styled |= k == "style";
                bar_hide_when |= k == "bar_hide_when";
                percent_pos |= k == "st_percent_pos";
                if let Some(i) = v.parse::<u8>().ok().filter(|i| *i < n) { *x = i; }
                continue;
            }
            match k {
                "isle_shots" => c.isle_shot_secs = if v == "1" { 5 } else { 0 },
                "dock_dot_color" => {
                    let rgb = v.strip_prefix('#').unwrap_or(v);
                    if rgb.len() == 6 && rgb.bytes().all(|b| b.is_ascii_hexdigit()) {
                        c.dock_dot_color = u32::from_str_radix(rgb, 16).ok();
                    }
                }
                "accent" => if let Ok(x) = u32::from_str_radix(v.trim_start_matches('#'), 16) { c.accent = x & 0xFFFFFF; },
                "clock" if !v.is_empty() => { clock = true; c.clock = v.into(); }
                "bar_left" => c.zones[0] = zone(v),
                "bar_center" => c.zones[1] = zone(v),
                "bar_right" => c.zones[2] = zone(v),
                // 旧版本的两个开关
                "seconds" => secs = v == "1",
                "glass" => solid = v == "0",
                "plugin" => if !c.plugins.iter().any(|p| p == v) { c.plugins.push(v.into()) },
                "bar_keep" => if !v.is_empty() && !c.bar_keep.iter().any(|p| p == v) { c.bar_keep.push(v.into()) },
                "bar_more" => if !v.is_empty() && !c.bar_more.iter().any(|p| p == v) { c.bar_more.push(v.into()) },
                "bar_more_order" => if !v.is_empty() && !c.bar_more_order.iter().any(|p| p == v) { c.bar_more_order.push(v.into()) },
                "plugin_order" => if !v.is_empty() && !c.plug_order.iter().any(|p| p == v) { c.plug_order.push(v.into()) },
                "set" => {
                    let mut p = raw_v.trim_start().splitn(3, '|');
                    if let (Some(a), Some(b), Some(x)) = (p.next(), p.next(), p.next()) { c.put(crate::plugin::settings_owner(a.trim(), b.trim()), b.trim(), x.into()); }
                }
                "hotkey" => {
                    let mut p = v.splitn(3, '|').map(|s| s.trim().to_string());
                    if let (Some(keys), Some(target)) = (p.next(), p.next()) { c.hotkeys.push(Hotkey { keys, target, args: p.next().unwrap_or_default() }); }
                }
                "hide" => c.hidden.push(v.into()),
                "placement" => if let Some((key, rule)) = crate::placement::Rule::parse(v) { c.placement.insert(key.into(), rule); },
                "star" if !v.is_empty() && !c.stars.iter().any(|x| x == v) => c.stars.push(v.into()),
                "group" => { c.group_new(v); }
                "group_fold" => { c.group_new(v); c.group_fold(v, true); }
                "group_item" => if let Some((g, t)) = v.split_once('|') { c.group_put(g, t.trim()); },
                "mute" => c.mutes.push(v.into()),
                "tray" => if let Some((k, on)) = v.rsplit_once('|') { c.trays.push((k.into(), on.trim() == "1")); },
                "tray_order" => if !v.is_empty() && !c.tray_order.iter().any(|x| x == v) { c.tray_order.push(v.into()); },
                // 旧版本保存的清单里没有电池和资源占用，补上；之后按新键原样读
                "control" => {
                    c.control = ctls(v);
                    let row = |i: &u8| CTLS.get(*i as usize).is_some_and(|c| c.3 == 1);
                    let id = |n: &str| ctls(n)[0];
                    let a = c.control.iter().position(row).unwrap_or(c.control.len());
                    c.control.insert(a, id("battery"));
                    if !c.control.contains(&id("stats")) { let b = c.control.iter().rposition(row).unwrap_or(a) + 1; c.control.insert(b, id("stats")); }
                }
                "control2" => c.control = ctls(v),
                "control_order" => c.ctl_order = ctls(v),
                "image" => if let Some((k, f)) = v.rsplit_once('|') { if !k.is_empty() && !f.is_empty() { c.set_image(k, f); } },
                "screen" => { let mut p = v.rsplitn(3, '|'); if let (Some(d), Some(b), Some(id)) = (p.next(), p.next(), p.next()) { c.screens.push((id.into(), b.trim() == "1", d.trim() == "1")); } }
                "home" => c.home = v.into(),
                "task_manager" if local_exe_path(v) => c.task_manager = v.into(),
                "custom_font" if valid_font(v) => c.custom_font = v.into(),
                "custom_app" => { c.add_custom_app(v); }
                "badge_source" if !v.chars().any(char::is_control) => c.badge_source = v.into(),
                "idle_player" if local_exe_path(v) => c.idle_player = v.into(),
                "slot_screen" => c.slot_screen = v.into(),
                "prefs_size" => if let Some((w, h)) = v.split_once('x') { if let (Ok(w), Ok(h)) = (w.trim().parse::<u16>(), h.trim().parse::<u16>()) { c.win = (w as f32, h as f32); } },
                "kind" => if let Some((t, k)) = v.rsplit_once('|') { if let Ok(k) = k.parse() { c.kinds.push((t.into(), k)); } },
                "pin" => {
                    // 前五段沿用旧格式。参数本身含 | 时放到最后一段，不再切分。
                    let mut p = v.splitn(7, '|').map(|s| s.to_string());
                    if let (Some(name), Some(target)) = (p.next(), p.next()) {
                        let args = p.next().unwrap_or_default();
                        let icon = p.next().unwrap_or_default();
                        let group = p.next().unwrap_or_default().trim().into();
                        let cwd = p.next().unwrap_or_default();
                        c.pins.push(Pin { name, alias: String::new(), target, args: p.next().unwrap_or(args), icon, group, cwd });
                    }
                }
                "pin_alias" => if let Some(pin) = c.pins.last_mut() { pin.alias = v.chars().take(64).collect(); },
                _ => {}
            }
        }
        if secs && !clock { c.set_secs(true); }
        // 旧版本的自动隐藏顶栏只在窗口最大化时收起，升级后保持原行为
        if c.bar_autohide && !bar_hide_when { c.bar_hide_when = 1; }
        // 原来已显示百分比的用户保留外置数字，首次开启时默认在图标内。
        if c.st_percent && !percent_pos { c.st_percent_pos = 1; }
        c.localize();
        if solid && !styled { c.style = SOLID; c.alpha = 0.96; }
        // 同一模块只留第一次出现
        let mut seen = [false; 256];
        for z in &mut c.zones { z.retain(|m| !std::mem::replace(&mut seen[*m as usize], true)); }
        c
    }

    pub fn text(&self) -> String {
        let mut s = String::new();
        // 主题盖住的写主人自己的值：停用主题、卸载程序都能恢复原样
        let mut o = self.o;
        for (_, k, mine, theirs) in &self.over { if o.text_of(k).as_ref() == Some(theirs) { o.put_str(k, mine); } }
        o.write(&mut s);
        let z = |v: &[u8]| v.iter().map(|i| mod_id(*i)).collect::<Vec<_>>().join(",");
        s += &format!("clock={}\nbar_left={}\nbar_center={}\nbar_right={}\n", self.clock, z(&self.zones[0]), z(&self.zones[1]), z(&self.zones[2]));
        for h in &self.hotkeys { s += &format!("hotkey={}|{}|{}\n", h.keys, h.target, h.args); }
        for p in &self.plugins { s += &format!("plugin={p}\n"); }
        for p in &self.bar_keep { s += &format!("bar_keep={p}\n"); }
        for p in &self.bar_more { s += &format!("bar_more={p}\n"); }
        for p in &self.bar_more_order { s += &format!("bar_more_order={p}\n"); }
        for p in &self.plug_order { s += &format!("plugin_order={p}\n"); }
        for (a, b, v) in &self.sets { s += &format!("set={a}|{b}|{v}\n"); }
        for (key, rule) in &self.placement { s += &format!("placement={}|{key}\n", rule.encode()); }
        for t in &self.stars { s += &format!("star={t}\n"); }
        for t in &self.hidden { s += &format!("hide={t}\n"); }
        for (t, k) in &self.kinds { s += &format!("kind={t}|{k}\n"); }
        for g in &self.groups {
            s += &format!("group={}\n", g.name);
            if g.fold { s += &format!("group_fold={}\n", g.name); }
            for t in &g.items { s += &format!("group_item={}|{t}\n", g.name); }
        }
        for t in &self.mutes { s += &format!("mute={t}\n"); }
        for (k, on) in &self.trays { s += &format!("tray={k}|{}\n", *on as u8); }
        for k in &self.tray_order { s += &format!("tray_order={k}\n"); }
        let ids = |v: &[u8]| v.iter().map(|i| ctl_id(*i)).collect::<Vec<_>>().join(",");
        s += &format!("control2={}\n", ids(&self.control));
        if !self.ctl_order.is_empty() { s += &format!("control_order={}\n", ids(&self.ctl_order)); }
        for (k, f) in &self.icons { s += &format!("image={k}|{f}\n"); }
        for (id, b, d) in &self.screens { s += &format!("screen={id}|{}|{}\n", *b as u8, *d as u8); }
        if !self.home.is_empty() { s += &format!("home={}\n", self.home); }
        if !self.task_manager.is_empty() { s += &format!("task_manager={}\n", self.task_manager); }
        if !self.custom_font.is_empty() { s += &format!("custom_font={}\n", self.custom_font); }
        if !self.badge_source.is_empty() { s += &format!("badge_source={}\n", self.badge_source); }
        for path in &self.custom_apps { s += &format!("custom_app={path}\n"); }
        if !self.idle_player.is_empty() { s += &format!("idle_player={}\n", self.idle_player); }
        if !self.slot_screen.is_empty() { s += &format!("slot_screen={}\n", self.slot_screen); }
        if self.win.0 > 0.0 { s += &format!("prefs_size={:.0}x{:.0}\n", self.win.0, self.win.1); }
        for p in &self.pins {
            let f = |s: &str| s.replace(['|', '\n', '\r'], " ");
            s += &format!("pin={}|{}", f(&p.name), p.target);
            let tail = p.args.contains('|');
            let dir = tail || !p.cwd.is_empty();
            if dir || !p.args.is_empty() || !p.icon.is_empty() || !p.group.is_empty() {
                s += &format!("|{}|{}", if tail { String::new() } else { f(&p.args) }, p.icon);
            }
            if dir || !p.group.is_empty() { s += &format!("|{}", f(&p.group)); }
            if dir { s += &format!("|{}", f(&p.cwd)); }
            if tail { s += &format!("|{}", p.args.replace(['\n', '\r'], " ")); }
            s.push('\n');
            // 独立一行，兼容旧版参数中可包含任意数量的竖线。
            if !p.alias.is_empty() { s += &format!("pin_alias={}\n", p.alias.replace(['\n', '\r'], " ")); }
        }
        s
    }

    pub fn save(&self) -> bool {
        // 先写临时文件再替换，断电也不会丢配置
        let (tmp, dst) = (dir().join("config.tmp"), dir().join("config.ini"));
        // 运行途中目录被删掉了：重建再写
        if std::fs::write(&tmp, self.text()).is_err() {
            let _ = std::fs::create_dir_all(dir());
            if std::fs::write(&tmp, self.text()).is_err() { return false; }
        }
        std::fs::rename(tmp, dst).is_ok()
    }

    pub fn val(&self, id: &str, k: &str) -> Option<&str> { self.sets.iter().find(|s| s.0 == id && s.1 == k).map(|s| s.2.as_str()) }
    pub fn put(&mut self, id: &str, k: &str, v: String) {
        match self.sets.iter_mut().find(|s| s.0 == id && s.1 == k) { Some(s) => s.2 = v, None => self.sets.push((id.into(), k.into(), v)) }
    }
    pub fn has(&self, m: &str) -> bool { self.bar_on() && self.in_zones(m) }
    pub fn in_zones(&self, m: &str) -> bool { self.zones.iter().flatten().any(|i| mod_id(*i) == m) }
    /// 单独放在顶栏某处的插件，不再跟着「插件」模块
    pub fn alone(&self, id: &str) -> bool { self.zones.iter().flatten().any(|i| *i >= OWN && mod_id(*i).strip_prefix('@') == Some(id)) }
    /// 卸载的插件从顶栏、控制中心拿掉
    pub fn forget(&mut self, id: &str) {
        let Some(i) = own(id) else { return };
        for z in self.zones.iter_mut().chain([&mut self.control, &mut self.ctl_order]) { z.retain(|x| *x != i); }
    }
    /// 第一次见到的控制中心插件直接显示，排在同形状的最后；主人关掉过的（在 ctl_order 里）不动
    pub fn adopt(&mut self, ids: &[String]) {
        // 先挑出来再加：加的时候会把现有的全部记进 ctl_order，边挑边加后面的就成了「关掉过的」
        let new: Vec<u8> = ids.iter().filter_map(|id| own(id)).filter(|i| shape(*i).is_some() && !self.control.contains(i) && !self.ctl_order.contains(i)).collect();
        for i in new { self.ctl_flip(i); }
        if !ids.is_empty() { self.ctl_keep(); }
    }
    /// 换上主题插件的外观，v 是现在启用的全部（同一项以先写的为准）；先恢复原样再换，可以反复调用
    pub fn dress(&mut self, v: Vec<Look>) {
        for (id, k, mine, theirs) in std::mem::take(&mut self.over) {
            if self.o.text_of(&k) == Some(theirs) { self.o.put_str(&k, &mine); }
            // 主人在设置里改了这一项：以后听主人的
            else if v.iter().any(|x| x.0 == id) {
                let old = self.val(&id, LOOK_OWN).unwrap_or("").to_string();
                if !old.split(',').any(|x| x == k) { self.put(&id, LOOK_OWN, if old.is_empty() { k } else { format!("{old},{k}") }); }
            }
        }
        // 停用以后忘掉，再启用时又是完整的主题
        self.sets.retain(|s| s.1 != LOOK_OWN || v.iter().any(|x| x.0 == s.0));
        self.tones = None;
        let mut tones = [PALS[0].dark, PALS[0].light];
        for (id, k, t) in v {
            if self.val(&id, LOOK_OWN).is_some_and(|o| o.split(',').any(|x| x == k || x == "palette" && matches!(k.as_str(), "dark" | "light"))) { continue; }
            if let ("dark" | "light", Some(d)) = (k.as_str(), duo(&t)) { tones[(k == "light") as usize] = d; self.tones = Some(tones); continue; }
            if self.over.iter().any(|x| x.1 == k) { continue; }
            let Some(mine) = self.o.text_of(&k) else { continue };
            if !self.o.put_str(&k, &t) { continue; }
            let theirs = self.o.text_of(&k).unwrap_or_default();
            self.over.push((id, k, mine, theirs));
        }
    }
    /// 有没有主题插件正盖着外观
    pub fn dressed(&self) -> bool { !self.over.is_empty() || self.tones.is_some() }
    /// 模块所在区域：0 左 1 中 2 右 3 隐藏
    pub fn zone_of(&self, m: u8) -> usize { self.zones.iter().position(|z| z.contains(&m)).unwrap_or(3) }
    pub fn place(&mut self, m: u8, to: usize) {
        if self.zone_of(m) == to { return; }
        for z in &mut self.zones { z.retain(|x| *x != m); }
        if let Some(z) = self.zones.get_mut(to) { z.push(m); }
    }
    /// 左上角的当前用户：打开时放在系统菜单后面
    pub fn flip_user(&mut self) {
        let id = |k: &str| MODS.iter().position(|m| m.0 == k).unwrap() as u8;
        let (u, logo) = (id("user"), id("logo"));
        if self.zone_of(u) < 3 { self.place(u, 3); } else { let at = self.zones[0].iter().position(|m| *m == logo).map(|i| i + 1).unwrap_or(0); self.zones[0].insert(at, u); }
    }
    /// 拖到 to 区的第 at 个（不算它自己）；3 是隐藏
    pub fn place_at(&mut self, m: u8, to: usize, at: usize) {
        for z in &mut self.zones { z.retain(|x| *x != m); }
        if let Some(z) = self.zones.get_mut(to) { z.insert(at.min(z.len()), m); }
    }
    /// 设置列表里插件的先后；没记过的由 Host::lineup 按标识排在后面
    pub fn plug_line(&self) -> Vec<String> { line(&self.plug_order, &self.plugins, &[]) }
    /// 开关一个插件，它在列表里的位置不变；all 是装着的全部插件
    pub fn plug_flip(&mut self, id: &str, all: &[String]) {
        self.plug_order = line(&self.plug_order, &self.plugins, all);
        let on = self.plugins.iter().any(|p| p == id);
        if !self.plug_order.iter().any(|p| p == id) { self.plug_order.push(id.into()); }
        let v = self.plug_order.iter().filter(|p| if *p == id { !on } else { self.plugins.contains(p) }).cloned().collect();
        self.plugins = v;
    }
    /// 插件在 row 里前移 / 后移一位；row 是同在一处的插件（含没启用的），中间隔着的别处插件不动
    pub fn plug_shift(&mut self, id: &str, d: i32, row: &[String]) {
        let v: Vec<String> = line(&self.plug_order, &self.plugins, row).into_iter().filter(|p| row.contains(p)).collect();
        let to = v.iter().position(|p| p == id).and_then(|k| usize::try_from(k as i32 + d).ok()).and_then(|j| v.get(j));
        if let Some(to) = to { self.plug_move(id, to, row); }
    }
    /// 插件排到 to 的位置，中间的依次让开；row 同上
    pub fn plug_move(&mut self, id: &str, to: &str, row: &[String]) {
        let mut l = line(&self.plug_order, &self.plugins, row);
        let v: Vec<usize> = (0..l.len()).filter(|i| row.contains(&l[*i])).collect();
        let at = |x: &str| v.iter().position(|i| l[*i] == x);
        let (Some(mut a), Some(b)) = (at(id), at(to)) else { return };
        while a != b { let n = if b > a { a + 1 } else { a - 1 }; l.swap(v[a], v[n]); a = n; }
        self.plugins = l.iter().filter(|p| self.plugins.contains(p)).cloned().collect();
        self.plug_order = l;
    }
    /// 只调换目标组里启用的插件，保留其它组、未启用项和独立模块的位置。
    pub fn bar_insert(&mut self, id: &str, peers: &[String], at: usize, from_more: bool) {
        if from_more {
            self.bar_more.retain(|s| s != id);
            self.bar_keep.retain(|s| s != id);
            self.bar_keep.push(id.into());
        }
        let row: Vec<_> = self.plugins.iter().filter(|s| *s == id || peers.contains(s)).cloned().collect();
        if let Some(to) = row.get(at.min(row.len().saturating_sub(1))).filter(|to| *to != id) {
            self.plug_move(id, to, &row);
        }
    }
    /// 列表内部排序不改变常驻偏好，也不影响宽屏上的顶栏先后。
    pub fn more_insert(&mut self, id: &str, peers: &[String], at: usize, from_bar: bool) {
        if from_bar {
            self.bar_keep.retain(|s| s != id);
            if !self.bar_more.iter().any(|s| s == id) { self.bar_more.push(id.into()); }
        }
        let mut order = peers.to_vec();
        order.insert(at.min(peers.len()), id.into());
        self.bar_more_order.retain(|s| !order.contains(s));
        self.bar_more_order.extend(order);
    }
    /// 自定义图标；file 为空则恢复默认
    pub fn image(&self, k: &str) -> Option<&str> { self.icons.iter().find(|i| i.0 == k).map(|i| i.1.as_str()) }
    pub fn set_image(&mut self, k: &str, file: &str) {
        self.icons.retain(|i| i.0 != k);
        if !file.is_empty() { self.icons.push((k.into(), file.into())); }
    }
    /// 控制中心里形状为 kind 的模块在设置列表里的先后，没显示的也在内
    pub fn ctl_line(&self, kind: u8) -> Vec<u8> {
        let of = |v: &[u8]| v.iter().copied().filter(|i| shape(*i) == Some(kind)).collect::<Vec<_>>();
        line(&of(&self.ctl_order), &of(&self.control), &of(&(0..CTLS.len() as u8).chain(OWN..mods_len() as u8).collect::<Vec<_>>()))
    }
    fn ctl_keep(&mut self) { self.ctl_order = (0..3).flat_map(|k| self.ctl_line(k)).collect(); }
    /// 开关一个模块，它在列表里的位置不变
    pub fn ctl_flip(&mut self, i: u8) {
        self.ctl_keep();
        if self.control.contains(&i) { return self.control.retain(|x| *x != i); }
        // 挨着列表里前面那个已显示的，没有就在后面那个之前：同形状的总在一起，版面整齐
        let Some(k) = shape(i) else { return };
        let l = self.ctl_line(k);
        let k = l.iter().position(|x| *x == i).unwrap_or(l.len());
        let at = |x: &u8| self.control.iter().position(|y| y == x);
        let to = l[..k].iter().rev().find_map(at).map(|p| p + 1).or_else(|| l[k..].iter().find_map(at)).unwrap_or(self.control.len());
        self.control.insert(to, i);
    }
    /// 在同形状的里面前移 / 后移一位
    pub fn ctl_shift(&mut self, i: u8, d: i32) {
        self.ctl_keep();
        let Some(k) = shape(i) else { return };
        let mut l = self.ctl_line(k);
        let Some(k) = l.iter().position(|x| *x == i) else { return };
        let Some(j) = usize::try_from(k as i32 + d).ok().filter(|j| *j < l.len()) else { return };
        let other = l[j];
        l.swap(k, j);
        let at = |c: &Config, x: u8| c.control.iter().position(|y| *y == x);
        if let (Some(a), Some(b)) = (at(self, i), at(self, other)) { self.control.swap(a, b); }
        let (a, b) = (self.ctl_order.iter().position(|x| *x == i), self.ctl_order.iter().position(|x| *x == other));
        if let (Some(a), Some(b)) = (a, b) { self.ctl_order.swap(a, b); }
    }
    pub fn ctl_on(&self, id: &str) -> bool { self.control.iter().any(|i| ctl_id(*i) == id) }
    pub fn ctl_reset(&mut self) { self.control = ctls(CONTROL); self.ctl_order.clear(); }
    /// 时间里带不带农历：跟在日期后面（两个空格之前），没有日期就放最后
    pub fn clock_lunar(&self) -> bool { self.clock.contains("{lunar}") }
    pub fn set_clock_lunar(&mut self, on: bool) {
        self.clock = self.clock.replace(" {lunar}", "").replace("{lunar}", "");
        if !on { return; }
        self.clock = if self.clock.contains("  ") { self.clock.replacen("  ", " {lunar}  ", 1) } else { format!("{} {{lunar}}", self.clock) };
    }
    pub fn secs(&self) -> bool { self.clock.contains('s') }
    pub fn set_secs(&mut self, on: bool) {
        self.clock = self.clock.replace(":ss", "");
        if on { self.clock = self.clock.replacen("mm", "mm:ss", 1); }
    }
    /// 建一个分组；已有同名的就用原来那个
    pub fn group_new(&mut self, name: &str) {
        let n = group_name(name);
        if !n.is_empty() && !self.groups.iter().any(|g| g.name == n) { self.groups.push(Group { name: n, items: vec![], fold: false }); }
    }
    /// 设置或切换分组折叠状态
    pub fn group_fold(&mut self, name: &str, fold: bool) {
        let n = group_name(name);
        if let Some(g) = self.groups.iter_mut().find(|g| g.name == n) { g.fold = fold; }
    }
    pub fn group_toggle_fold(&mut self, name: &str) -> bool {
        let Some(g) = self.groups.iter_mut().find(|g| g.name == name) else { return false };
        g.fold = !g.fold;
        true
    }
    pub fn group_fold_all(&mut self, fold: bool) -> bool {
        let mut changed = false;
        for g in &mut self.groups { if g.fold != fold { g.fold = fold; changed = true; } }
        changed
    }
    /// 将分组移动到第 to_idx 位（0-based）
    pub fn group_move(&mut self, name: &str, to_idx: usize) -> bool {
        let Some(from) = self.groups.iter().position(|g| g.name == name) else { return false };
        let to = to_idx.min(self.groups.len().saturating_sub(1));
        if from == to { return false; }
        let g = self.groups.remove(from);
        self.groups.insert(to, g);
        true
    }
    /// 分组上下移动一格
    pub fn group_shift(&mut self, name: &str, delta: i32) -> bool {
        let Some(from) = self.groups.iter().position(|g| g.name == name) else { return false };
        let to = (from as isize + delta as isize).clamp(0, self.groups.len().saturating_sub(1) as isize) as usize;
        self.group_move(name, to)
    }
    /// 将 target 按可见同伴顺序 peers（不含 target）排到目标分组的第 to_idx 位；允许跨分组移动并保留隐藏/离线项相对位置
    pub fn group_transfer_item(&mut self, from: &str, to: &str, target: &str, peers: &[String], to_idx: Option<usize>) -> bool {
        if target.is_empty() { return false; }
        let Some(fi) = self.groups.iter().position(|g| g.name == from) else { return false };
        let Some(ti) = self.groups.iter().position(|g| g.name == to) else { return false };
        if !self.groups[fi].items.iter().any(|x| x == target) { return false; }
        let old = self.groups.clone();
        self.groups[fi].items.retain(|x| x != target);
        if fi != ti { self.groups[ti].items.retain(|x| x != target); }
        let dst = &mut self.groups[ti].items;
        let at = match to_idx {
            None => dst.len(),
            Some(idx) => match idx.min(peers.len()).checked_sub(1) {
                None => peers.first().and_then(|p| dst.iter().position(|x| x == p)).unwrap_or(0),
                Some(prev) => peers.get(prev).and_then(|p| dst.iter().position(|x| x == p)).map(|i| i + 1).unwrap_or(dst.len()),
            },
        };
        dst.insert(at, target.into());
        self.groups != old
    }
    /// 改名；名字空着或与别的分组重复时不改
    pub fn group_rename(&mut self, old: &str, name: &str) -> bool {
        let n = group_name(name);
        if n.is_empty() || n != old && self.groups.iter().any(|g| g.name == n) { return false; }
        if let Some(g) = self.groups.iter_mut().find(|g| g.name == old) { g.name = n; }
        true
    }
    /// 放进分组。只记路径，不移动文件
    pub fn group_put(&mut self, name: &str, t: &str) {
        if t.is_empty() { return; }
        self.group_new(name);
        let n = group_name(name);
        if let Some(g) = self.groups.iter_mut().find(|g| g.name == n) { if !g.items.iter().any(|x| x == t) { g.items.push(t.into()); } }
    }
    pub fn group_take(&mut self, name: &str, t: &str) { if let Some(g) = self.groups.iter_mut().find(|g| g.name == name) { g.items.retain(|x| x != t); } }
    pub fn kind_of(&self, t: &str) -> Option<u8> { self.kinds.iter().find(|k| k.0 == t).map(|k| k.1) }
    pub fn apps_key(&self) -> &str { self.hotkey_of(":apps") }
    pub fn hotkey_of(&self, target: &str) -> &str { self.hotkeys.iter().find(|h| h.target == target).map(|h| h.keys.as_str()).unwrap_or("") }
    pub fn set_hotkey(&mut self, target: &str, keys: &str) {
        self.hotkeys.retain(|h| h.target != target);
        let k = keys.trim();
        if !k.is_empty() { self.hotkeys.push(Hotkey { keys: k.into(), target: target.into(), args: String::new() }); }
    }
    /// 记下某个托盘图标常驻或收起
    pub fn set_tray_keep(&mut self, k: &str, on: bool) {
        self.trays.retain(|t| t.0 != k);
        self.trays.push((k.into(), on));
    }
    /// 把 key 排到同组同伴（不含 key 的当前视觉顺序）的第 idx 个位置，保留未运行程序的相对顺序
    pub fn move_tray(&mut self, key: &str, peers: &[String], idx: usize) {
        self.tray_order.retain(|k| k != key);
        for p in peers {
            if self.tray_order.iter().any(|k| k == p) { continue; }
            // 多开图标插在旧程序名之前，之后再开新实例才不会插到前面
            if let Some(at) = p.split_once(':').and_then(|(b, _)| self.tray_order.iter().position(|k| k == b)) {
                self.tray_order.insert(at, p.clone());
            } else {
                self.tray_order.push(p.clone());
            }
        }
        let idx = idx.min(peers.len());
        let at = if idx == 0 {
            peers.first().and_then(|p| self.tray_order.iter().position(|k| k == p)).unwrap_or(self.tray_order.len())
        } else {
            peers.get(idx - 1).and_then(|p| self.tray_order.iter().position(|k| k == p)).map(|i| i + 1).unwrap_or(self.tray_order.len())
        };
        self.tray_order.insert(at, key.into());
    }
}

/// yyyy yy MMM(月份名) MM M dd d ddd(周几) HH H hh h mm ss tt(上午/下午) {lunar}(农历)，其余字符原样输出
pub fn fmt_time(f: &str, t: &windows::Win32::Foundation::SYSTEMTIME) -> String {
    let mut o = String::new();
    let mut it = f.chars().peekable();
    while let Some(c) = it.next() {
        if !"yMdHhmst".contains(c) { o.push(c); continue; }
        let mut n = 1;
        while it.peek() == Some(&c) && n < 4 { it.next(); n += 1; }
        let h12 = (t.wHour + 11) % 12 + 1;
        let v = match c {
            'y' if n >= 4 => t.wYear, 'y' => t.wYear % 100, 'H' => t.wHour, 'h' => h12, 'm' => t.wMinute, 's' => t.wSecond,
            'M' if n >= 3 => { o += crate::lang::tr(crate::center::MONTHS[(t.wMonth as usize + 11) % 12]); continue; }
            'd' if n >= 3 => { o += crate::lang::tr(crate::bar::WEEK[t.wDayOfWeek as usize % 7]); continue; }
            'M' => t.wMonth, 'd' => t.wDay,
            _ => { o += if t.wHour < 12 { t!("time.am") } else { t!("time.pm") }; continue; }
        };
        if n >= 2 { o += &format!("{v:02}"); } else { o += &v.to_string(); }
    }
    if o.contains("{lunar}") { o = o.replace("{lunar}", &crate::lunar::of(t.wYear as i32, t.wMonth as i32, t.wDay as i32).map(|l| l.text()).unwrap_or_default()); }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_percent_position_survives_upgrade_and_toggle() {
        assert_eq!(Config::parse("st_percent=0").st_percent_pos, 0);
        let mut c = Config::parse("st_percent=1");
        assert_eq!(c.st_percent_pos, 1);
        c.st_percent = false;
        let mut c = Config::parse(&c.text());
        assert!(!c.st_percent && c.st_percent_pos == 1);
        c.st_percent_pos = 0;
        c.st_percent = true;
        let c = Config::parse(&c.text());
        assert!(c.st_percent && c.st_percent_pos == 0);
    }
    #[test]
    fn language_setting_round_trips() {
        for i in 0..crate::lang::OPTIONS.len() as u8 {
            let c = Config::parse(&format!("lang={i}\n"));
            assert_eq!(c.lang, i);
            assert_eq!(Config::lang_in(&c.text()), i);
            assert_eq!(Config::parse(&c.text()).lang, i);
        }
        for s in ["lang=255", "lang=-1", "lang=bad", ""] {
            assert_eq!(Config::lang_in(s), 0);
            assert_eq!(Config::parse(s).lang, 0);
        }
    }
    #[test]
    fn retired_lens_does_not_change_material_or_neighboring_controls() {
        let c = Config::parse("lens=1\nstyle=1\nlens_power=0.8\ncontrol2=genie,lens,media\ncontrol_order=lens,media,genie\n");
        assert_eq!(c.style, LIQUID);
        assert_eq!(c.lens_power, 0.8);
        let text = c.text();
        assert!(!text.lines().any(|l| l.starts_with("lens=")));
        assert!(text.contains("control2=genie,media\n"));
        assert!(text.contains("control_order=media,genie\n"));
    }
    #[test]
    fn message_bounce_is_independent_of_launch_bounce() {
        let mut c = Config::parse("bounce=0");
        assert!(c.notify_bounce && !c.bounce);
        c.notify_bounce = false;
        c.bounce = true;
        let saved = Config::parse(&c.text());
        assert!(!saved.notify_bounce && saved.bounce);
    }
    #[test]
    fn chat_preview_is_opt_in_per_app() {
        let mut c = Config::parse("");
        assert!(!c.preview_feishu && !c.preview_dingtalk);
        c.preview_feishu = true;
        let saved = Config::parse(&c.text());
        assert!(saved.preview_feishu && !saved.preview_dingtalk);
        assert!(!look_ok("preview_feishu", "1") && !look_ok("preview_dingtalk", "1"));
    }
    #[test]
    fn custom_apps_font_and_calendar_round_trip() {
        let c = Config::parse("custom_app=C:\\Games\\App.exe\ncustom_app=c:\\games\\app.EXE\ncustom_app=D:\\工具.lnk\ncustom_app=C:\\x.bat\ncustom_app=relative.exe\nfont=5\ncustom_font=Test 字体\ncal_badges=1\nbadge_source=holidays");
        let saved = Config::parse(&c.text());
        assert_eq!(saved.custom_apps, [r"C:\Games\App.exe", r"D:\工具.lnk"]);
        assert_eq!(saved.font, 5);
        assert_eq!(saved.custom_font, "Test 字体");
        assert!(saved.cal_badges && !Config::default().cal_badges);
        assert_eq!(saved.badge_source, "holidays");
    }
    #[test]
    fn genie_and_tray_options_round_trip() {
        let mut c = Config::parse("genie=1");
        assert!(c.genie_enabled() && c.genie_min && c.genie_open && c.genie_close && c.genie_tray && !c.tray_blink);
        c.genie_open = false;
        c.genie_close = false;
        c.genie_tray = false;
        c.tray_blink = true;
        let mut saved = Config::parse(&c.text());
        assert!(saved.genie_enabled() && saved.genie_min && !saved.genie_open && !saved.genie_close && !saved.genie_tray && saved.tray_blink);
        saved.genie_min = false;
        assert!(!saved.genie_enabled());
        saved.genie_close = true;
        saved.genie = false;
        assert!(!saved.genie_enabled());
    }
    #[test]
    fn interaction_preferences_round_trip() {
        let old = Config::parse("");
        assert!(!old.float_islands && old.isle_shot_secs == 0 && old.bar_keep.is_empty());
        assert_eq!(old.motion_style, 0);
        let c = Config::parse("isle_shots=1\nfloat_islands=1\nmotion_style=2\nbar_keep=a\nbar_keep=a\nbar_keep=b");
        let saved = Config::parse(&c.text());
        assert!(saved.float_islands && saved.isle_shot_secs == 5);
        for secs in 0..=5 {
            let c = Config::parse(&format!("isle_shot_secs={secs}"));
            assert_eq!(Config::parse(&c.text()).isle_shot_secs, secs);
        }
        assert_eq!(saved.motion_style, 2);
        assert_eq!(saved.bar_keep, ["a", "b"]);
    }

    #[test]
    fn remember_icons_requires_desktop_double_click() {
        assert!(!Config::parse("desk_dbl=1").desk_remember);
        assert!(!Config::parse("desk_remember=1").remember_icons());
        let mut c = Config::parse("desk_dbl=1\ndesk_remember=1");
        assert!(Config::parse(&c.text()).remember_icons());
        *c.flag("desk_remember").unwrap() = false;
        assert!(c.desk_dbl && !Config::parse(&c.text()).remember_icons());
    }

    #[test]
    fn desktop_and_island_shortcuts_round_trip() {
        let old = Config::parse("bar_dbl=3");
        assert!(!old.isle_lyric_progress);
        assert!(!old.desk_dbl && old.isle_timers && !old.isle_fullscreen && old.isle_motion && old.bar_dbl == 3);
        assert_eq!(old.isle_dark_scope, 0);
        for scope in 0..3 {
            let config = Config::parse(&format!("isle_dark_scope={scope}"));
            assert_eq!(Config::parse(&config.text()).isle_dark_scope, scope);
        }
        assert_eq!(Config::parse("isle_dark_scope=3").isle_dark_scope, 0);
        let c = Config::parse("desk_dbl=1\nisle_timers=0\nisle_fullscreen=1\nisle_motion=0\nisle_lyric_progress=1\nbar_dbl=4");
        let saved = Config::parse(&c.text());
        assert!(saved.isle_lyric_progress);
        assert!(saved.desk_dbl && !saved.isle_timers && saved.isle_fullscreen && !saved.isle_motion && saved.bar_dbl == 4);
        assert_eq!(Config::parse("bar_dbl=5").bar_dbl, 0);
    }
    #[test]
    fn compatibility_and_slot_screen_round_trip() {
        let mut c = Config::default();
        assert!(c.game_mode && c.slot_screen.is_empty() && !c.recording_mode);
        assert!(!c.pause_capture(false, false));
        assert!(c.pause_capture(false, true) && c.pause_capture(true, false));
        assert_eq!(c.remote_mode, 0);
        c.remote_mode = 1;
        c.recording_mode = true;
        c.game_mode = false;
        c.slot_screen = r"\\?\DISPLAY#ABC#2".into();
        let saved = Config::parse(&c.text());
        assert!(!saved.game_mode && saved.recording_mode && saved.pause_capture(false, false));
        assert_eq!(saved.remote_mode, 1);
        assert_eq!(saved.slot_screen, c.slot_screen);
    }
    #[test]
    fn log_rotation_limits_utf8_and_retries_after_failure() {
        let d = std::env::temp_dir().join(format!("deskglaze-log-{}", std::process::id()));
        std::fs::create_dir(&d).unwrap();
        let (now, old) = (d.join("log.txt"), d.join("log.old.txt"));
        append_log(&d, &"中".repeat(LOG_BYTES as usize)).unwrap();
        let before = std::fs::read_to_string(&now).unwrap();
        assert!(before.len() <= LOG_BYTES as usize && before.ends_with("…\n"));
        std::fs::create_dir(&old).unwrap();
        assert!(append_log(&d, "blocked").is_err());
        assert_eq!(std::fs::read_to_string(&now).unwrap(), before);
        std::fs::remove_dir(&old).unwrap();
        append_log(&d, "next").unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), before);
        assert!(std::fs::read_to_string(&now).unwrap().ends_with("next\n"));
        append_log(&d, &"x".repeat(LOG_BYTES as usize)).unwrap();
        assert_eq!(std::fs::metadata(&now).unwrap().len(), LOG_BYTES);
        assert!(std::fs::read_to_string(&old).unwrap().ends_with("next\n"));
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn dock_lock_and_idle_player_round_trip() {
        let path = r"C:\Program Files\音乐\Player.EXE";
        let cfg = Config::parse(&format!("dock_lock=1\nidle_player={path}"));
        let saved = Config::parse(&cfg.text());
        assert!(saved.dock_lock);
        assert_eq!(saved.idle_player, path);
        for bad in ["", "Player.exe", r"\\host\share\Player.exe", r"C:\Player.exe --play", r"C:\Player.cmd"] {
            let cfg = Config::parse(&format!("idle_player={bad}"));
            assert!(!cfg.dock_lock && cfg.idle_player.is_empty());
        }
    }
    #[test]
    fn task_manager_round_trip() {
        let path = r"C:\Program Files\任务管理器\Argus.EXE";
        let c = Config::parse(&format!("task_manager={path}"));
        assert_eq!(Config::parse(&c.text()).task_manager, path);
        assert_eq!(c.task_manager_target(), "taskmgr.exe");
        let local = std::env::current_exe().unwrap();
        let c = Config::parse(&format!("task_manager={}", local.display()));
        assert_eq!(c.task_manager_target(), local.to_str().unwrap());
        for bad in ["Argus.exe", "runas:Argus.exe", r"\\host\dir\App.exe", r"C:\a.cmd", r"C:\a.exe --flag"] {
            let c = Config::parse(&format!("task_manager={bad}"));
            assert!(c.task_manager.is_empty());
            assert_eq!(c.task_manager_target(), "taskmgr.exe");
        }
    }
    #[test]
    fn number_keys_and_file_search_are_opt_in() {
        let d = Config::default();
        assert!(!d.dock_numbers && d.apps_files == 0);
        for mode in 1..=3 {
            let c = Config::parse(&format!("dock_numbers=1\napps_files={mode}"));
            let reloaded = Config::parse(&c.text());
            assert!(reloaded.dock_numbers);
            assert_eq!(reloaded.apps_files, mode);
        }
        assert!(!look_ok("dock_numbers", "1") && !look_ok("apps_files", "1"));
    }
    #[test]
    fn win_v_settings_round_trip_and_not_look() {
        let d = Config::default();
        assert!(!d.win_v && d.win_v_paste);
        let c = Config::parse("win_v=1\nwin_v_paste=0\n");
        let reloaded = Config::parse(&c.text());
        assert!(reloaded.win_v && !reloaded.win_v_paste);
        assert!(!look_ok("win_v", "1") && !look_ok("win_v_paste", "0"));
    }
    #[test]
    fn alt_tab_defaults() {
        let d = Config::default();
        assert!(!d.alt_tab);
        assert!(!d.alt_tab_skip_full);
        assert!(d.switcher_delay_on);
        assert!(!d.switcher_here);
        assert_eq!(d.switcher_delay, 180.0);
        assert!(Config::parse("alt_tab=1").alt_tab);
        assert!(Config::parse("alt_tab_skip_full=1").alt_tab_skip_full);
        assert!(Config::parse("switcher_here=1").switcher_here);
        assert!(!look_ok("alt_tab", "1"));
        assert!(!look_ok("alt_tab_skip_full", "1"));
        assert!(!look_ok("switcher_delay_on", "0"));
        assert!(!look_ok("switcher_delay", "250"));
        assert!(!look_ok("switcher_here", "1"));
        assert_eq!((d.switcher_w, d.switcher_cols, d.switcher_rows, d.switcher_gap), (208.0, 5.0, 3.0, 10.0));
        assert_eq!((d.switcher_style, d.switcher_alpha, d.switcher_radius), (0, 0.80, 0.0));
        assert_eq!((d.switcher_view, d.switcher_side), (0, 0));
        for i in 0..7 {
            let cfg = Config::parse(&format!("switcher_view={i}\nswitcher_side=1\nswitcher_style=2\n"));
            let cfg = Config::parse(&cfg.text());
            assert_eq!((cfg.switcher_view, cfg.switcher_side, cfg.switcher_style), (i, 1, 2));
        }
        let invalid = Config::parse("switcher_view=7\nswitcher_side=2");
        assert_eq!((invalid.switcher_view, invalid.switcher_side), (0, 0));
        // 旧配置中残留的 switcher_h 会被自动忽略，不影响解析
        let c = Config::parse("alt_tab=1\nalt_tab_skip_full=1\nswitcher_delay_on=0\nswitcher_delay=240\nswitcher_here=1\nswitcher_w=260\nswitcher_h=180\nswitcher_cols=6\nswitcher_rows=4\nswitcher_gap=14\nswitcher_style=2\nswitcher_alpha=0.65\nswitcher_radius=18\n");
        let rt = Config::parse(&c.text());
        assert!(rt.alt_tab_skip_full);
        assert!(!rt.switcher_delay_on);
        assert!(rt.switcher_here);
        assert_eq!(rt.switcher_delay, 240.0);
        assert_eq!(rt.switcher_w, 260.0);
        assert_eq!(rt.switcher_cols, 6.0);
        assert_eq!(rt.switcher_rows, 4.0);
        assert_eq!(rt.switcher_gap, 14.0);
        assert_eq!((rt.switcher_style, rt.switcher_alpha, rt.switcher_radius), (2, 0.65, 18.0));
        assert!(rt.any_liquid() && rt.needs_glass());
        let clamped = Config::parse("switcher_w=999\nswitcher_cols=1\nswitcher_rows=99\nswitcher_gap=0\nswitcher_delay=10\n");
        assert_eq!((clamped.switcher_w, clamped.switcher_cols, clamped.switcher_rows, clamped.switcher_gap, clamped.switcher_delay), (320.0, 2.0, 6.0, 4.0, 50.0));
        assert_eq!(Config::parse("switcher_delay=999").switcher_delay, 500.0);
    }
    #[test]
    fn old_config() {
        let c = Config::parse("icon=28\nmagnify=1\nglass=1\nseconds=1\npin=文件资源管理器|C:\\Windows\\explorer.exe\n");
        assert_eq!((c.icon, c.style, c.clock.as_str()), (28.0, FROST, "M月d日 ddd  HH:mm:ss"));
        assert_eq!(c.pins[0].target, "C:\\Windows\\explorer.exe");
        assert_eq!(Config::parse("glass=0").style, SOLID);
    }
    #[test]
    fn dock_indicator_settings_are_optional_and_round_trip() {
        let old = Config::parse("dot_style=4\ndot_accent=1\ndot_many=0");
        assert_eq!((old.dock_dot_color, old.dock_dot_opacity), (None, 1.0));
        assert!(!old.text().contains("dock_dot_color="));
        let mut c = Config::parse(&format!("{}dock_dot_color=#0b02aF\ndock_dot_opacity=0.37", old.text()));
        assert_eq!((c.dock_dot_color, c.dock_dot_opacity), (Some(0x0B02AF), 0.37));
        assert_eq!(Config::parse(&c.text()), c);
        c.dock_dot_color = None;
        c.dock_dot_opacity = 1.0;
        assert_eq!(c, old);
        for (rgb, expected) in [("000000", Some(0)), ("FFFFFF", Some(0xFFFFFF)), ("123", None), ("-00001", None), ("1234567", None)] {
            assert_eq!(Config::parse(&format!("dock_dot_color={rgb}")).dock_dot_color, expected);
        }
        for (value, expected) in [("-1", 0.0), ("0", 0.0), ("2", 1.0), ("NaN", 1.0)] {
            assert_eq!(Config::parse(&format!("dock_dot_opacity={value}")).dock_dot_opacity, expected);
        }
    }

    #[test]
    fn set_keeps_spaces() {
        let mut c = Config::parse("set= a | label |  文字 | x  \r\n");
        assert_eq!(c.val("a", "label"), Some("  文字 | x  "));
        c.put("a", "blank", "   ".into());
        assert_eq!(Config::parse(&c.text()).sets, c.sets);
    }
    #[test]
    fn roundtrip() {
        let mut c = Config::parse("style=1\naccent=#FF0000\nicon=nan\nbar_right=tray\nbar_center=clock,nope,clock\nplugin=a\nplugin=a\nhide=x!y\nkind=x!y|3\nmute=m\ntray=a|b.exe|1\ntray=c.exe:2|0\ntray=bad\ntray_drag=1\ntray_order=c.exe:2\ntray_order=a|b.exe\ntray_order=c.exe:2\nhotkey=alt+space|:apps\npin=a|b|--x|c.png\ntheme=9");
        assert_eq!((c.icon, c.theme, c.accent, c.plugins.len(), c.tray_drag), (48.0, 0, 0xFF0000, 1, true));
        assert_eq!((c.zone_of(9), c.zone_of(4), c.zone_of(5)), (1, 2, 3));
        assert_eq!(c.trays, [("a|b.exe".to_string(), true), ("c.exe:2".to_string(), false)]);
        assert_eq!(c.tray_order, ["c.exe:2".to_string(), "a|b.exe".to_string()]);
        assert_eq!(Config::parse(&c.text()).trays, c.trays);
        assert_eq!(Config::parse(&c.text()).tray_order, c.tray_order);
        assert_eq!((c.kind_of("x!y"), c.hidden[0].as_str(), c.mutes[0].as_str()), (Some(3), "x!y", "m"));
        assert_eq!(Config::parse(&c.text()), c);
        let mut k = c.clone();
        k.ctl_flip(4);
        assert_eq!(k.control[4], 4);
        k.control.swap(3, 4);
        k.set_image("#bin", "C:\\a|b.png");
        k.set_image("x!y", "D:\\图.png");
        k.icons.remove(0);
        assert_eq!((k.control[3], k.image("x!y"), Config::parse(&k.text()) == k), (4, Some("D:\\图.png"), true));
        c.place(9, 0);
        c.place_at(9, 0, 2);
        assert_eq!(c.zones[0], [0, 1, 9, 2]);
        c.place_at(9, 1, 7);
        assert_eq!((c.zone_of(9), &c.zones[0][..]), (1, &[0, 1, 2][..]));
        c.place(9, 3);
        assert!(!c.has("clock"));
        c.set_secs(true);
        assert!(c.secs());
        c.set_secs(false);
        assert_eq!(c.clock, t!("clock.1"));
        c.set_clock_lunar(true);
        c.set_secs(true);
        assert_eq!(c.clock, "M月d日 ddd {lunar}  HH:mm:ss");
        c.set_secs(false);
        c.set_clock_lunar(false);
        assert_eq!(c.clock, t!("clock.1"));
    }
    #[test]
    fn plugin_drag_preserves_manual_choices_and_other_groups() {
        let mut c = Config::parse("plugin=a\nplugin=isle\nplugin=b\nplugin=c\nbar_keep=b\nbar_more_order=other");
        c.more_insert("b", &["c".into()], 1, true);
        assert!(c.bar_keep.is_empty());
        let mut c = Config::parse(&c.text());
        assert_eq!(c.bar_more, ["b"]);
        assert_eq!(c.bar_more_order, ["other", "c", "b"]);
        c.more_insert("c", &["b".into()], 1, false);
        assert_eq!(c.bar_more_order, ["other", "b", "c"]);
        assert_eq!(c.bar_more, ["b"]);
        assert_eq!(c.plugins, ["a", "isle", "b", "c"]);
        c.bar_insert("b", &["a".into()], 0, true);
        assert_eq!(c.plugins, ["b", "isle", "a", "c"]);
        assert!(c.bar_more.is_empty());
        assert_eq!(c.bar_keep, ["b"]);
        c.bar_insert("b", &["a".into()], 1, false);
        assert_eq!(c.plugins, ["a", "isle", "b", "c"]);
        assert_eq!(c.bar_keep, ["b"]);
    }
    #[test]
    fn plugin_order() {
        let mut c = Config::parse("plugin=a\nplugin=isle\nplugin=b\nplugin=c");
        let row = ["a".to_string(), "b".into(), "c".into()];
        c.plug_shift("b", -1, &row);
        assert_eq!(c.plugins, ["b", "isle", "a", "c"]);
        c.plug_shift("b", -1, &row);
        c.plug_shift("c", 1, &row);
        c.plug_shift("off", 1, &row);
        assert_eq!(c.plugins, ["b", "isle", "a", "c"]);
        assert_eq!(Config::parse(&c.text()).plugins, c.plugins);
        // 拖动：一次越过几个，别处的 isle 不动
        c.plug_move("c", "b", &row);
        assert_eq!(c.plugins, ["c", "isle", "b", "a"]);
        c.plug_move("c", "a", &row);
        assert_eq!(c.plugins, ["b", "isle", "a", "c"]);
        for (a, b) in [("a", "a"), ("a", "isle"), ("off", "a")] { c.plug_move(a, b, &row); }
        assert_eq!(c.plugins, ["b", "isle", "a", "c"]);
    }
    /// 开关时列表里的位置不变，没启用的也能排
    #[test]
    fn stay() {
        let mut c = Config::parse("plugin=b\nplugin=isle\nplugin=a");
        let all = ["a", "b", "c", "d", "isle"].map(String::from);
        let row = ["a", "b", "c", "d"].map(String::from);
        c.plug_flip("d", &all);
        assert_eq!((c.plug_line().join(","), c.plugins.join(",")), ("b,isle,a,c,d".into(), "b,isle,a,d".into()));
        c.plug_flip("b", &all);
        assert_eq!((c.plug_line().join(","), c.plugins.join(",")), ("b,isle,a,c,d".into(), "isle,a,d".into()));
        c.plug_flip("b", &all);
        assert_eq!(c.plugins, ["b", "isle", "a", "d"]);
        // 没启用的 c 拖到最前；d 前移越过 a
        c.plug_move("c", "b", &row);
        c.plug_shift("d", -1, &row);
        assert_eq!((c.plug_line().join(","), c.plugins.join(",")), ("c,isle,b,d,a".into(), "isle,b,d,a".into()));
        assert_eq!(Config::parse(&c.text()), c);
        // 手改过配置文件：启用的以 plugin= 的先后为准，没启用的留在原处
        c.plugins = ["a", "b", "isle"].map(String::from).to_vec();
        assert_eq!(c.plug_line().join(","), "c,a,b,d,isle");
        // 控制中心
        let mut c = Config::parse("");
        let (was, on) = (c.ctl_line(2), c.control.clone());
        let last = *was.last().unwrap();
        c.ctl_flip(last);
        c.ctl_flip(was[1]);
        assert_eq!(c.ctl_line(2), was);
        c.ctl_flip(was[1]);
        c.ctl_flip(last);
        assert_eq!((c.ctl_line(2), &c.control), (was.clone(), &on));
        c.ctl_shift(was[1], -1);
        assert_eq!((c.ctl_line(2)[..2].to_vec(), Config::parse(&c.text()) == c), (vec![was[1], was[0]], true));
        // 整类都关掉再打开，也回到原处
        let tiles = c.ctl_line(0);
        for i in &tiles { if c.control.contains(i) { c.ctl_flip(*i); } }
        c.ctl_flip(tiles[2]);
        c.ctl_flip(tiles[0]);
        assert_eq!(c.ctl_line(0), tiles);
    }
    #[test]
    fn control_upgrade() {
        let ids = |c: &Config| c.control.iter().map(|i| ctl_id(*i)).collect::<Vec<_>>().join(",");
        let c = Config::parse("control=wifi,sound,shot");
        assert_eq!(ids(&c), "wifi,battery,sound,stats,shot");
        // 升级后主人去掉电池，再次读取不会又加回来
        let mut c = c;
        c.ctl_flip(c.control[1]);
        assert_eq!(ids(&Config::parse(&c.text())), "wifi,sound,stats,shot");
    }
    #[test]
    fn groups() {
        let mut c = Config::parse("group=空的\ngroup_fold=空的\ngroup_item=工作|D:\\a b.docx\ngroup_item=工作|D:\\a b.docx\ngroup_item=工作|shell:AppsFolder\\x!App\n");
        assert_eq!(c.groups.iter().map(|g| (&g.name[..], g.items.len(), g.fold)).collect::<Vec<_>>(), [("空的", 0, true), ("工作", 2, false)]);
        assert_eq!(Config::parse(&c.text()).groups, c.groups);
        assert!(!c.group_rename("空的", "工作") && !c.group_rename("空的", " | ") && c.group_rename("空的", "a|b"));
        c.group_take("工作", "D:\\a b.docx");
        assert_eq!((&c.groups[0].name[..], c.groups[1].items.len()), ("a b", 1));
        assert_eq!(Config::parse(&c.text()).groups, c.groups);

        // 分组折叠与排序
        assert!(c.group_toggle_fold("a b") && !c.groups[0].fold);
        assert!(c.group_fold_all(true) && c.groups.iter().all(|g| g.fold));
        assert!(c.group_move("工作", 0));
        assert_eq!(c.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["工作", "a b"]);
        assert!(!c.group_shift("工作", -1) && c.group_shift("工作", 1));
        assert_eq!(c.groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["a b", "工作"]);

        // 组内排序（保留隐藏/离线项相对位置）与跨组移动去重
        c.group_put("工作", "hidden_missing");
        c.group_put("工作", "b");
        c.group_put("工作", "c");
        // 当前工作组：[x!App, hidden_missing, b, c]，可见项（不含 x!App）为 [b, c]
        assert!(c.group_transfer_item("工作", "工作", "shell:AppsFolder\\x!App", &["b".into(), "c".into()], Some(1)));
        assert_eq!(c.groups[1].items, ["hidden_missing", "b", "shell:AppsFolder\\x!App", "c"]);
        // 移到「a b」开头（已有重复项也会去重）
        c.group_put("a b", "d");
        c.group_put("a b", "c");
        assert!(c.group_transfer_item("工作", "a b", "c", &["d".into()], Some(0)));
        assert_eq!(c.groups[0].items, ["c", "d"]);
        assert_eq!(c.groups[1].items, ["hidden_missing", "b", "shell:AppsFolder\\x!App"]);
        // 两分组仅含同一目标项时（排除自身后 peers 为空、to_idx > 0），截断后不得下溢
        c.groups = vec![
            Group { name: "G1".into(), items: vec!["only".into()], fold: false },
            Group { name: "G2".into(), items: vec!["only".into()], fold: false },
        ];
        assert!(c.group_transfer_item("G1", "G2", "only", &[], Some(1)));
        assert!(c.groups[0].items.is_empty());
        assert_eq!(c.groups[1].items, ["only"]);
        assert_eq!(Config::parse(&c.text()).groups, c.groups);

        // 分组显示样式与文件夹外观参数往返
        assert_eq!(c.apps_group_view, 0);
        c.apps_group_view = 1;
        c.group_icon = 56.0;
        c.group_gap = 16.0;
        c.group_radius = 0.6;
        c.group_alpha = 0.5;
        let parsed = Config::parse(&c.text());
        assert_eq!((parsed.apps_group_view, parsed.group_icon, parsed.group_gap, parsed.group_radius, parsed.group_alpha), (1, 56.0, 16.0, 0.6, 0.5));
        assert_eq!(Config::parse("apps_group_view=9").apps_group_view, 0);
    }

    #[test]
    fn plugin_mods() {
        // 插件放在顶栏里能存能读，内置的不受影响
        let c = Config::parse("bar_left=logo,@测试一,app\nbar_right=clock,@测试一,没有的\ncontrol2=wifi,@测试二,media\n");
        assert_eq!((c.zones[0].len(), c.zones[2].len(), c.alone("测试一"), c.alone("测试二")), (3, 1, true, false));
        let t = c.text();
        assert!(t.contains("bar_left=logo,@测试一,app\n") && t.contains("control2=wifi,@测试二,media\n"));
        assert_eq!(Config::parse(&t).zones, c.zones);
        assert!(own("a,b").is_none() && own("").is_none() && own("a=b").is_none());
    }
    #[test]
    fn plugin_ctl() {
        let mut c = Config::parse("control2=wifi,media\n");
        own_as("测试三", "三", 0, Some(0));
        let i = own("测试三").unwrap();
        // 第一次见到就显示，排在同形状后面；关掉以后不再自己出来
        // 一次来几个也都要出现
        own_as("测试四", "四", 0, Some(2));
        own_as("测试五", "五", 0, Some(1));
        let mut d = c.clone();
        d.adopt(&["测试三".into(), "测试四".into(), "测试五".into()]);
        assert_eq!(d.control.iter().map(|i| ctl_id(*i)).collect::<Vec<_>>(), ["wifi", "@测试三", "media", "@测试五", "@测试四"]);
        own_as("测试四", "四", 0, None);
        own_as("测试五", "五", 0, None);
        c.adopt(&["测试三".into()]);
        assert_eq!(c.control.iter().map(|i| ctl_id(*i)).collect::<Vec<_>>(), ["wifi", "@测试三", "media"]);
        c.ctl_flip(i);
        c.adopt(&["测试三".into()]);
        assert!(!c.control.contains(&i) && !Config::parse(&c.text()).control.contains(&i));
        c.ctl_flip(i);
        c.forget("测试三");
        assert!(!c.control.contains(&i));
    }
    #[test]
    fn dressing() {
        let v = |x: &[(&str, &str)]| x.iter().map(|(k, t)| ("主题".to_string(), k.to_string(), t.to_string())).collect::<Vec<_>>();
        let mut c = Config::default();
        c.bar_h = 32.0;
        let plain = c.text();
        let t = v(&[("bar_h", "40"), ("style", "3"), ("accent", "#FF0000"), ("dark", "102030,FFFFFF"), ("palette", "0")]);
        c.dress(t.clone());
        assert_eq!((c.bar_h, c.style, c.accent, c.tones.unwrap()[0]), (40.0, 3, 0xFF0000, (0x102030, 0xFFFFFF)));
        // 存盘的还是主人自己的；反复换不会把主题的当成主人的
        c.dress(t.clone());
        assert_eq!(c.text(), plain);
        // 主人改了其中一项：听主人的，其余照旧
        c.bar_h = 26.0;
        c.dress(t.clone());
        c.dress(t.clone());
        assert_eq!((c.bar_h, c.style), (26.0, 3));
        assert!(c.text().contains("bar_h=26\n"));
        // 停用后恢复，再启用又是完整的主题
        c.dress(vec![]);
        assert!(!c.dressed() && (c.style, c.accent, c.bar_h) == (0, 0x0A84FF, 26.0) && c.sets.is_empty());
        c.dress(t);
        assert_eq!(c.bar_h, 40.0);
        // 只有外观能改
        assert!(LOOKS.iter().all(|k| Opts::default().text_of(k).is_some()));
        assert!(!look_ok("admin", "1") && !look_ok("hide_taskbar", "0") && !look_ok("style", "9") && !look_ok("dark", "red,blue") && look_ok("light", "#FFFFFF, #000000"));
    }
    #[test]
    fn custom_clock_round_trip() {
        let mut c = Config::parse("");
        c.clock = "yyyy/MM/dd ddd {lunar}  H:mm:s".into();
        let saved = Config::parse(&c.text());
        assert_eq!(saved.clock, c.clock);
        assert!(saved.secs() && saved.clock_lunar());
        assert!(!Config::parse("clock=yyyy年MM月dd日").secs());
    }
    #[test]
    fn time() {
        let t = windows::Win32::Foundation::SYSTEMTIME { wYear: 2026, wMonth: 12, wDay: 5, wDayOfWeek: 6, wHour: 0, wMinute: 7, wSecond: 9, wMilliseconds: 0 };
        assert_eq!(fmt_time("yyyy-MM-dd ddd HH:mm:ss", &t), "2026-12-05 周六 00:07:09");
        assert_eq!(fmt_time("M月d日 tth:mm", &t), "12月5日 上午12:07");
        assert_eq!(fmt_time("ddd {lunar}  HH:mm", &t), "周六 十月廿七  00:07");
    }

    #[test]
    fn top_reserve_follows_maximized_windows() {
        // 旧配置没有隐藏时机，默认在窗口最大化时收起。顶栏透明也要避开图标。
        let mut c = Config::parse("bar_autohide=1\nbar_alpha=0\nbar_h=30");
        assert_eq!(c.top_reserve(false), 30.0);
        assert_eq!(c.top_reserve(true), 0.0);
        c.bar_gap = 2.0;
        assert_eq!(c.top_reserve(false), 34.0);
        c.no_bar = true;
        assert_eq!(c.top_reserve(false), 0.0);
        c.no_bar = false;
        c.bar_pos = 1;
        assert_eq!(c.top_reserve(false), 0.0);
    }

    #[test]
    fn dynamic_top_follows_each_screen_when_reenabled() {
        let mut c = Config::parse("bar=1\nbar_autohide=1\nbar_hide_when=1");
        let screens = ["a".to_string(), "b".to_string()];
        c.flip_screen("b", false, &screens);
        assert!(c.view_bar_opts("a").dynamic_top());
        assert!(!c.view_bar_opts("b").dynamic_top());
        c.no_bar = true; // 当前屏的标志不能代替另一块屏的开关。
        c.flip_screen("b", false, &screens);
        assert!(c.view_bar_opts("b").dynamic_top());
        c.bar = false;
        assert!(!c.view_bar_opts("b").dynamic_top());
        c.bar = true;
        assert!(c.view_bar_opts("b").dynamic_top());
        c.bar_pos = 1;
        assert!(!c.view_bar_opts("b").dynamic_top());
    }

    #[test]
    fn other_top_bar_modes_keep_their_reservation() {
        let mut c = Config::default();
        for blocked in [false, true] {
            c.bar_autohide = false;
            assert!(!c.dynamic_top());
            assert_eq!(c.top_reserve(blocked), c.bar_total());
            c.bar_autohide = true;
            for mode in [0, 2] {
                c.bar_hide_when = mode;
                assert!(!c.dynamic_top());
                assert_eq!(c.top_reserve(blocked), 0.0);
            }
        }
    }

    #[test]
    fn bar_reveal_delay_is_independent_of_dock_hide_wait() {
        let mut c = Config::parse("bar_autohide=1\nhide_wait=0.8");
        assert_eq!((c.bar_reveal_ms, c.hide_wait), (200.0, 0.8));
        for delay in [0.0, 350.0, 1000.0] {
            c.bar_reveal_ms = delay;
            assert_eq!(Config::parse(&c.text()).bar_reveal_ms, delay);
        }
        assert_eq!(Config::parse("bar_reveal_ms=-1").bar_reveal_ms, 0.0);
        assert_eq!(Config::parse("bar_reveal_ms=8000").bar_reveal_ms, 1000.0);
    }

    #[test]
    fn bar_hide_when_and_dodge() {
        let mut c = Config::default();
        assert_eq!(c.bar_hide_when, 0);
        assert!(!c.bar_dodge());
        c.bar_autohide = true;
        assert!(!c.bar_dodge());
        c.bar_hide_when = 1;
        assert!(c.bar_dodge());
        assert_eq!(Config::parse(&c.text()).bar_hide_when, 1);
        c.bar_hide_when = 2;
        assert!(c.bar_dodge());
        assert_eq!(Config::parse(&c.text()).bar_hide_when, 2);
        c.no_bar = true;
        assert!(!c.bar_dodge());
        c.no_bar = false;
        c.bar = false;
        assert!(!c.bar_dodge());

        // Legacy configs with bar_autohide=1 and no bar_hide_when preserve maximize-only hiding
        let legacy = Config::parse("bar_autohide=1");
        assert!(legacy.bar_autohide && legacy.bar_hide_when == 1 && legacy.bar_dodge());
        let explicit = Config::parse("bar_autohide=1\nbar_hide_when=0");
        assert!(explicit.bar_autohide && explicit.bar_hide_when == 0 && !explicit.bar_dodge());
    }
}

#[cfg(test)]
mod group_tests {
    use super::*;
    #[test]
    fn dock_room() {
        let mut c = Config::default();
        assert!(c.dock_room() && c.slide_fx && !c.text_follow && c.ui_scale == 1.0);
        c.dock_float = true;
        assert!(!c.dock_room() && c.dock_on());
        // 自动隐藏优先，本来就不占位置
        (c.autohide, c.dock_float) = (true, false);
        assert!(!c.dock_room());
        (c.slide_fx, c.dock_float, c.text_follow, c.ui_scale) = (false, true, true, 1.25);
        let d = Config::parse(&c.text());
        assert!(!d.slide_fx && d.dock_float && d.text_follow && d.ui_scale == 1.25);
        assert_eq!(Config::parse("ui_scale=9").ui_scale, 1.5);
    }
    #[test]
    fn pin_groups_round_trip() {
        let old = "pin=甲|C:\\a.exe\npin=乙|C:\\b.exe|-x|C:\\i.png\n";
        let c = Config::parse(old);
        // 旧配置原样读写，不多出东西
        assert!(c.pins.iter().all(|p| p.group.is_empty()) && c.text().contains(old));
        let c = Config::parse("pin=甲|C:\\a.exe|||1\npin=乙|C:\\b.exe|-x|C:\\i.png|1\n");
        assert_eq!(c.pins.iter().map(|p| p.group.as_str()).collect::<Vec<_>>(), ["1", "1"]);
        assert!(c.pins[0].args.is_empty() && c.pins[0].icon.is_empty() && c.pins[1].icon == "C:\\i.png");
        assert_eq!(Config::parse(&c.text()).pins, c.pins);
    }
}
