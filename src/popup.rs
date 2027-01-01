//! 弹出面板：菜单、控制中心、日历与通知、应用列表、托盘溢出、窗口预览、设置、通知横幅。
//! 立即模式：每次绘制时登记可点击区域，点击后执行对应 Act。
use crate::app::*;
use crate::bar::{clean, vol_glyph, wifi_glyph, Hit};
use crate::config::Pin;
use crate::dock::{flat, launch, K};
use crate::gfx::*;
use crate::jump::Jump;
use crate::input::{Cursor, Edit, Motion};
use crate::notify::Note;
use crate::tasks;
use crate::tray::Who;
use crate::*;
use std::time::{Duration, Instant};

pub const M: f32 = 12.0;
pub const RADIO_WIDTH: f32 = 330.0;
thread_local! { static SPACE_ATE: std::cell::Cell<Option<isize>> = const { std::cell::Cell::new(None) }; }
pub(crate) fn clear_space_ate() { SPACE_ATE.with(|b| b.set(None)); }

/// 控制中心卡片沿用当前弹窗的锚点。有开关或自定义动作时，图标执行它，卡片其余区域打开面板。
fn control_plugin_actions(p: &plugin::Plugin, at: At) -> (Act, Option<Act>) {
    if p.panel != "custom" { return (Act::PlugCtl(p.id.clone()), None); }
    let panel = Act::PlugPanel(p.id.clone(), if p.panel_float { At::Spot } else { at });
    if p.ctl.as_ref().is_some_and(|c| !c.act.is_empty() || c.on.is_some()) {
        (Act::PlugCtl(p.id.clone()), Some(panel))
    } else {
        (panel, None)
    }
}

/// 控制中心里占整行的插件：写了 value 的是滑块，其余是一张可以点的卡片；返回占用高度
fn plug_card(g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, q: &crate::plugin::Plugin, (name, ic, a): (&str, u32, &Act), r: R) -> f32 {
    let e = q.ctl.as_ref();
    if let Some(v) = e.and_then(|e| e.pct()) {
        g.fill(R { h: 62.0, ..r }, g.soft(14.0), g.card());
        g.text(name, R::new(r.x + 14.0, r.y + 6.0, r.w * 0.6, 18.0), 12.0, true, Al::L, g.fg());
        g.text(&e.unwrap().text, R::new(r.x + r.w * 0.5, r.y + 6.0, r.w * 0.5 - 14.0, 18.0), 11.5, false, Al::R, g.fg2());
        slider(g, hits, r.x + 12.0, r.y + 28.0, r.w - 24.0, v / 100.0, ic, Act::CtlSlide(q.id.clone()));
        return 70.0;
    }
    let r = R { h: 52.0, ..r };
    g.fill(r, g.soft(14.0), g.card());
    p.hover(g, r, g.soft(14.0), r.has(p.mouse.0, p.mouse.1));
    let on = e.is_some_and(|e| e.on == Some(true));
    let lit = if g.dry.get() { 1.0 } else { p.go.at(&format!("@plug:{}", q.id), on as u8 as f32) };
    g.circle(r.x + 26.0, r.y + 26.0, 15.0, crate::gfx::blend(g.hover(), g.accent, lit));
    g.glyph(ic, R::new(r.x + 11.0, r.y + 11.0, 30.0, 30.0), 14.0, crate::gfx::blend(g.fg(), rgba(0xFFFFFF, 1.0), lit));
    let (t, sub) = e.map_or((q.bar.text.as_str(), q.sub.as_str()), |e| (&e.text, &e.sub));
    g.text(name, R::new(r.x + 49.0, r.y + 8.0, r.w * 0.55, 18.0), 12.5, true, Al::L, g.fg());
    g.text(sub, R::new(r.x + 49.0, r.y + 26.0, r.w * 0.55, 16.0), 11.0, false, Al::L, g.fg2());
    g.text(t, R::new(r.x + r.w * 0.6, r.y, r.w * 0.4 - 14.0, r.h), 12.5, false, Al::R, g.fg());
    hits.push((r, a.clone()));
    60.0
}
pub fn slider(g: &Gfx, hits: &mut Vec<(R, Act)>, x: f32, y: f32, w: f32, v: f32, icon: u32, a: Act) {
    // 设置页用圆形滑块，其余面板用胶囊。两种样式沿用相同的 26px 拖动热区。
    let lead = if icon == 0 { 0.0 } else { 28.0 };
    if icon != 0 { g.glyph(icon, R::new(x, y, 22.0, 26.0), 14.0, g.fg()); }
    let r = R::new(x + lead, y, w - lead, 26.0);
    let k = (r.w - 26.0) * v.clamp(0.0, 1.0);
    let settings = matches!(a, Act::Slide(_) | Act::PlugSlide(_));
    let radius = if settings { 2.0 } else { 2.5 };
    let t = R::new(r.x, y + 13.0 - radius, r.w, radius * 2.0);
    g.fill(t, radius, g.track());
    // 在最左边时不露出一截
    if k > 0.5 { g.fill(R { w: k + 13.0, ..t }, radius, g.accent); }
    if settings {
        g.knob(R::new(r.x + k + 5.0, y + 5.0, 16.0, 16.0));
    } else {
        g.knob(R::new(r.x + k + 1.0, y + 5.0, 24.0, 16.0));
    }
    hits.push((r, a));
}

#[derive(Clone, Debug)]
pub enum Act {
    /// “更多”里的顶栏插件。保留入口位置，插件重载后按 ID 查找。
    PlugBar(String, R),
    EditLaunch(Box<Pin>), RenamePin(Box<Pin>), LaunchField(launch::Field), LaunchSave, LaunchReset, LaunchCancel,
    LaunchPin(String, String, String),
    Guide(crate::settings::onboarding::Action),
    Donors(crate::settings::DonorAction),
    StartAdmin,
    ResetOption(&'static str),
    DockWake(String, isize, u32),
    None, InputFocus, Launch(String, String), Keys(Vec<VIRTUAL_KEY>), Activate(isize), CloseWin(isize), CloseAll(Vec<isize>), /** 结束任务：(名称, 进程) */ End(String, Vec<crate::end::Proc>), Min(isize), Zoom(isize), MinAll(Vec<isize>),
    Divider(String), Pin(String), Unpin(String), /** 分组里的一个应用 */ Kid(String), /** 解散分组，或把一个移出来 */ Ungroup(String), Cmd(isize, u32), Sub(isize, isize, i32), Confirm(String, Box<Act>), Lock, Sleep, Hibernate, Shut(&'static str), Settings, Quit,
    EmptyBin, Vol, Mute, SoundFold, Mixer, AppVol(String), AppMute(String, bool), Bright, Wifi, Bt, /** 无线局域网面板 */ Wlan(crate::wifi::Do), Bluetooth(crate::bluetooth::Do), Dark, Output(String), Media(u8), /** 预览卡片上的媒体控制：(窗口句柄, 0 上一首 1 播放暂停 2 下一首) */ PreviewMedia(isize, u8), NoteOpen(u32, String, u32), NoteDel(u32), NoteDelMany(Vec<u32>), NoteGroup(String), NoteMute(String), NoteClear, NoteAsk, Month(i32),
    /** 日历里选了哪一天（1970-01-01 起的天数） */ CalDay(i64),
    /** 日历数据源：动作（0 保存、1 同步、2 删除、3 添加 CalDAV、4 添加 ICS、5 开关、6 编辑、7 收起），来源 id */ CalSource(u8, String),
    App(String), PinApp(String, String), AppsTab(u8), Star(String), StarExpand, WindowRule(String), SetWindowRule(String, u8), /** 切换「选择常驻图标」 */ TrayEdit, /** 托盘图标常驻 / 收起，键见 Config::tray_key */ TrayKeep(String, bool), /** 恢复自动 */ TrayAuto, /** 应用面板的分组 */ Group(crate::launcher::Do), AppsJump(f32), AppsFocus, AppsClear, AppsHide(String), AppsUnhide, KindMenu(String), SetKind(String, u8), Toggle(&'static str), Slide(&'static str), Tray(isize, u32),
    Tab(usize), Pick(&'static str, u8), Drop(&'static str, &'static [&'static str]), Accent(u32), DotColor(Option<u32>), PickDotColor, Preset(usize), ClockFmt(&'static str), AppsKey(&'static str), HotkeyDrop(String), HotkeySet(String, String), PlugFieldDrop(String), Place(u8, usize), /** 按住顶栏模块拖动 */ ModGrip(u8),
    Plug(String), PlugRun(String), KeepOnBar(String), /** 插件菜单里交给脚本的动作 */ PlugAct(String, String), /** 插件右键级联子菜单 */ PlugSub(Vec<Mi>), /** 按入口锚点打开插件自定义面板 */ PlugPanel(String, At), /** 复制文字 */ Copy(String), /** 点了控制中心里的插件 */ PlugCtl(String), /** 拖它的滑块 */ CtlSlide(String), PlugReload, /** 清理旧插件：0 不清了，1 先问，2 确认 */ PlugOld(u8), PlugDir, /** 导出（真）/ 导入（假）全部设置，见 backup.rs */ Backup(bool), /** WebDAV：0 上传，1 恢复（先问一次），2 确认恢复，3 不恢复了 */ Dav(u8), PickIcon(String), ClearIcon(String), PickManager, ResetManager, PickPlayer, ResetPlayer, PickFont, AddApps, RemoveApp(String), BadgeMenu, BadgeSource(String), Reload,
    /// 设置窗口：0 关闭 1 最小化 2 最大化；拖边调大小（1 左 2 右 4 上 8 下）；小节；搜索结果
    Win(u8), WinMove, WinSize(u8), Sec(usize), Jump(usize), FindClear, /** 在线更新：0 检查 1 下载 2 安装 */ Update(u8), /** 反馈问题，见 feedback.rs */ Bug(u8),
    /// 打开设置的某一页；控制中心模块开关、排序、恢复；应用面板样式；倒计时等灵动岛操作
    Goto(usize), /** 对齐选中的桌面小组件，见 App::layer_align */ LayerAlign(u8), Ctl(u8), CtlMove(u8, i32), CtlReset, Monitor, /** 方案：(第几个, 是否保存) */ Slot(u8, bool), AppsView(u8), AppsViews, AppsSort(u8), AppsSortMenu, Layout(usize), IconDir, IconReset, Isle(crate::island::Do),
    /** 面板里的动作 */ Ui(String), /** 开关、分段：(动作, 新的值) */ UiSet(String, String), /** 紧凑下拉选项菜单：(动作, 选项, 当前值) */ UiDrop(String, Vec<String>, String), /** 滑块 */ UiSlide(String), /** 画布：(动作, 位置, 倍数) */ UiAt(String, R, f32), /** 点了插件的提醒 */ PlugOpen(String), /** 插件前移 / 后移 */ PlugShift(String, i32), /** 按住拖动，给插件排序 */ PlugGrip(String), /** 允许 / 不许上灵动岛 */ IsleAllow(String), /** 这个应用的播放 / 进度不上灵动岛，再点一次恢复：(是进度, 应用, 显示名) */ IsleHush(bool, String, String), /** 岛上的活动前移 / 后移 */ IsleShift(String, i32), PlugPage(String), PlugSet(String, String), PlugSlide(String), PlugFocus(String), PlugReset, StoreGet(String), StoreList, /** 商店里选分类 */ StoreTab(String), /** 插件页只看哪一类 */ PlugKind(String), StoreClear, PlugDrop(String),
    /** 添加应用或文件夹到 Dock */ DockPick(bool), /** 整理桌面图标或撤销 */ Organize(bool),
    /** 某块屏上的顶栏（假）/ Dock（真） */ Screen(String, bool), /** 托盘、灵动岛、通知放在哪块屏 */ Home(String),
    /** Alt+Tab 窗口切换器 */ SwitchPick(usize), SwitchClose(usize), SwitchReset, SwitcherKey(bool),
}

#[derive(Clone, Debug)]
pub struct Mi { text: String, hint: String, pub(crate) act: Act, check: bool, on: bool, kind: u8, icon: u32, color: Option<u32> }
pub fn mi(t: &str, a: Act) -> Mi { Mi { text: t.into(), hint: String::new(), act: a, check: false, on: true, kind: 0, icon: 0, color: None } }
/// 与文字一起取本次顶栏输出，包含插件动态设置的图标和颜色。
pub(crate) fn bar_plugin_item(p: &plugin::Plugin, r: R) -> Mi {
    let label = if p.bar.text.is_empty() { p.name.clone() } else { format!("{}   {}", p.name, p.bar.text) };
    Mi { icon: p.bar.icon, color: p.bar.color, ..mi(&label, Act::PlugBar(p.id.clone(), r)) }
}

fn menu_indent(items: &[Mi], icon_size: f32) -> f32 {
    if items.iter().any(|i| i.icon != 0) { icon_size + 14. } else { 21. }
}
pub fn sep() -> Mi { Mi { kind: 1, ..mi("", Act::None) } }
fn head(t: &str) -> Mi { Mi { kind: 2, on: false, ..mi(t, Act::None) } }
impl Mi {
    fn height(&self) -> f32 { if self.kind == 1 { 10.0 } else { 25.0 } }
    pub fn hint(mut self, h: &str) -> Mi { self.hint = h.into(); self }
    pub fn check(mut self, c: bool) -> Mi { self.check = c; self }
}

#[derive(Clone, Debug)]
pub enum Kind { Menu(Vec<Mi>), Control, Tray, Clock, Notes, Apps, Settings, LaunchSettings(Box<launch::Draft>), Preview(String), Toast(Note), Monitor, Wifi, Bluetooth(crate::bluetooth::Panel), /** 插件自己的面板 */ Panel(String), /** 从 Dock 上展开的分组、文件夹 */ Fan(crate::fan::Fan), /** 悬停预览文件夹 */ Folder(crate::fan::Folder), /** Alt+Tab 窗口切换器 */ Switcher }
impl Kind {
    /// 只有悬停预览能随光标切换、自动收起，单击展开的分组和文件夹不受影响。
    pub fn hover_key(&self) -> Option<&str> {
        match self { Kind::Preview(k) => Some(k), Kind::Folder(f) => Some(&f.key), _ => None }
    }
    /// 不用打字的面板不抢焦点，见 quiet.rs
    pub fn quiet(&self) -> bool { matches!(self, Kind::Control | Kind::Clock | Kind::Notes | Kind::Monitor) }
    pub fn id(&self) -> u32 {
        match self { Kind::Menu(_) => 1, Kind::Control => 2, Kind::Tray => 3, Kind::Clock => 4, Kind::Apps => 5, Kind::Settings => 6, Kind::Preview(_) => 7, Kind::Toast(_) => 8, Kind::Panel(s) => 100 + s.bytes().fold(7u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32)) % 1_000_000, Kind::Notes => 9, Kind::Monitor => 10, Kind::Wifi => 11, Kind::Fan(_) => 12, Kind::Switcher => 13, Kind::Bluetooth(_) => 14, Kind::LaunchSettings(_) => 15, Kind::Folder(_) => 16 }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum At { Below(f32), BelowRight(f32), /** 以 x 为中心，贴着顶栏 */ Mid(f32), /** 左右两侧的 Dock 旁边：(纵向中心, 离边距离, 右侧) */ Beside(f32, f32, bool), Above(f32, f32), Under(f32, f32), Center, /** 屏幕中上方（Spotlight 式悬浮） */ Spot, /** 通知位置：0 右上 1 中上 2 左上 3 右下 */ Corner(u8), /** 左上角 */ Free(f32, f32), /** 鼠标处，放不下时翻到另一侧 */ Point(f32, f32), /** 级联在父菜单某一行旁边：(父底板左, 父底板右, 该行顶) */ Side(f32, f32, f32) }

/// 浮岛展开会改变入口坐标。再次点击同一个模块仍应收起，右键菜单和 Dock 继续精确匹配位置。
fn same_trigger(kind: &Kind, from: At, to: At, floating: bool) -> bool {
    if from == to { return true; }
    let on_bar = |at| matches!(at, At::Below(_) | At::BelowRight(_) | At::Mid(_));
    floating && on_bar(from) && on_bar(to)
        && matches!(kind, Kind::Clock | Kind::Control | Kind::Tray | Kind::Notes | Kind::Panel(_) | Kind::Monitor)
}

/// 子菜单展开后，鼠标在别的行上停留多久（毫秒）才收起或切换
const MENU_STAY: u32 = 320;

// 菜单两端各留 5 像素内边距，窗口上下还要容纳阴影。sel 从 1 开始，0 表示鼠标操作。
fn menu_view(items: &[Mi], screen_h: f32, scroll: f32, sel: usize) -> (f32, f32, f32) {
    let total = items.iter().map(Mi::height).sum::<f32>() + 10.0;
    let h = total.min((screen_h - 2.0 * M).max(35.0));
    let max = total - h;
    let mut at = scroll.clamp(0.0, max);
    if let Some(i) = sel.checked_sub(1).filter(|&i| i < items.len()) {
        let y = items[..i].iter().map(Mi::height).sum::<f32>();
        at = at.min(y).max(y + items[i].height() - (h - 10.0));
    }
    (h, max, at)
}

pub(crate) fn menu_hit(r: R, bottom: f32) -> Option<R> {
    let y = r.y.max(M + 5.0);
    let h = (r.y + r.h).min(bottom) - y;
    (h > 0.0).then_some(R { y, h, ..r })
}

/// 计算级联二级菜单在屏幕逻辑坐标中的左上角（含阴影边距 M）：优先展开在右侧，空间不足自动翻到左侧，底边不越屏
pub fn cascade_pos(pl: f32, pr: f32, py: f32, w: f32, h: f32, sw: f32, sh: f32) -> (f32, f32) {
    let gap = 4.0;
    let rx = if pr + gap + w <= sw - 6.0 {
        pr + gap - M
    } else if pl - gap - w >= 6.0 {
        pl - gap - w - M
    } else {
        (sw - w - 6.0 - M).max(6.0 - M)
    };
    let ry = (py - 5.0).min((sh - h - 6.0).max(6.0)) - M;
    (rx, ry)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum MenuAct { Keep, Done, Refocus, Close }

/// 溢出面板里右键托盘图标后，跟踪应用菜单的生命周期
#[derive(Clone, Copy, Debug)]
pub struct TrayMenu { pub pid: u32, pub at: Instant, pub seen: bool, pub press: Option<tray::MenuPress> }

/// 根据当前前台窗口与系统菜单状态决定托盘溢出面板该保持、还焦点还是收起
pub fn tray_menu_step(seen: bool, elapsed_ms: u128, in_menu: bool, fg_is_pop: bool, fg_same_pid: bool, fg_visible: bool, fg_popup_menu: bool) -> (bool, MenuAct) {
    if in_menu || (fg_same_pid && fg_popup_menu) {
        return (true, MenuAct::Keep);
    }
    if fg_is_pop {
        return if seen || elapsed_ms >= 500 { (seen, MenuAct::Done) } else { (false, MenuAct::Keep) };
    }
    if fg_same_pid {
        if fg_visible { return (seen, MenuAct::Close); }
        // 自绘菜单可能一直让隐藏的回调窗口做前台。没见过菜单就不能假定它已关闭，
        // 此时抢回焦点会让应用刚显示的菜单立刻消失。
        if seen { return (true, MenuAct::Refocus); }
        return if elapsed_ms < 500 { (false, MenuAct::Keep) } else { (false, MenuAct::Close) };
    }
    (seen, MenuAct::Close)
}

const PREV_OUT: f32 = 5.0;
const PREV_GAP: f32 = 4.0;
const PREV_PAD: f32 = 4.0;
const PREV_HEAD: f32 = 32.0;
const PREV_MEDIA: f32 = 48.0;
const PREV_TH: f32 = 124.0;
const PREV_TW_MIN: f32 = 132.0;
const PREV_TW_MAX: f32 = 224.0;
const PREV_TH_MIN: f32 = 96.0;

/// 标题栏始终给关闭按钮留位，鼠标移入时标题不会跳动。
fn preview_header(card: R, has_icon: bool) -> (R, R, R) {
    let icon = R::new(card.x + 10.0, card.y + (PREV_HEAD - 16.0) / 2.0, 16.0, 16.0);
    let close = R::new(card.x + card.w - 32.0, card.y + (PREV_HEAD - 28.0) / 2.0, 28.0, 28.0);
    let x = if has_icon { icon.x + icon.w + 6.0 } else { icon.x };
    let title = R::new(x, card.y, close.x - x - 4.0, PREV_HEAD);
    (icon, title, close)
}

/// 按窗口宽高比计算单张预览卡缩略图区域尺寸，消除固定宽卡导致的左右/上下大白边
pub fn preview_slot(aspect: Option<f32>) -> (f32, f32) {
    match aspect.filter(|a| a.is_finite() && *a > 0.1 && *a < 10.0) {
        Some(a) => {
            let w = (PREV_TH * a).clamp(PREV_TW_MIN, PREV_TW_MAX);
            let h = if PREV_TH * a > PREV_TW_MAX { (PREV_TW_MAX / a).clamp(PREV_TH_MIN, PREV_TH) } else { PREV_TH };
            (w.round(), h.round())
        }
        None => (184.0, 112.0),
    }
}

fn notes_anchor(position: u8, width: f32, bell: R) -> At {
    if position == 1 || position == 2 && bell.w > 0. && bell.x + bell.w / 2. < width / 2. {
        At::Below(8.)
    } else {
        At::BelowRight(width - 8.)
    }
}

// The Dock plate is in desktop pixels, while the panel is relative to this monitor.
// Use the clamped panel body, excluding its transparent shadow.
fn covers_dock(plate: Option<RECT>, origin: i32, scale: f32, left: f32, width: f32) -> bool {
    let px = |x: f32| origin + (x * scale).round() as i32;
    plate.is_some_and(|r| px(left) < r.right && px(left + width) > r.left)
}

/// 当前媒体会话是否属于这个窗口所在的应用（桌面应用比 exe 名，打包应用比 AUMID）
pub(crate) fn media_win_matches(app: &str, exe: &str, aumid: &str) -> bool {
    crate::island::same_app(app, exe, aumid)
}

/// DWM 缩略图源尺寸是否有效；最小化窗口有时只剩极小标题栏占位，此时退回「已最小化」提示
pub fn valid_thumb_size(cx: i32, cy: i32, iconic: bool) -> bool {
    cx > 0 && cy > 0 && (!iconic || cx > 200 || cy > 48)
}

/// 设置窗口只认在当前页按下的左键，切页或失焦后松手不算点击。
fn accept_up(kind: &Kind, b: u8, pressed: &mut bool, dragging: bool) -> bool {
    if !matches!(kind, Kind::Settings) { return true; }
    if b != 0 { return !dragging; }
    std::mem::take(pressed)
}

/// 点通知切到应用后短暂忽略该程序的任务栏/托盘闪烁（毫秒），避免激活过渡期误弹「有新消息」
const NOTE_OPEN_GRACE_MS: u128 = 3000;
/// 同一应用刚发过真实系统通知后的闪烁去重窗口（100ns FILETIME 单位：15 秒）
const SYS_NOTE_DEDUP_FT: i64 = 15 * 10_000_000;
/// 闪烁代记合并等待时长（毫秒）：给同毫秒到达的系统通知或应用自绘弹窗留出落定时间，消除双弹窗与竞态误弹
const ALERT_DEFER_MS: u128 = 220;

fn is_pwa_aumid(aumid: &str) -> bool { aumid.contains("_crx_") || aumid.contains("-pwa") }

fn recently_opened(log: &[(Who, Instant)], who: &Who, now: Instant) -> bool {
    !who.exe.is_empty() && log.iter().any(|(w, t)| now.saturating_duration_since(*t).as_millis() < NOTE_OPEN_GRACE_MS && who.same(&w.exe, w.pid))
}

fn is_recent_system_note(n: &Note, now_ft: i64) -> bool {
    n.is_system() && n.time > 0 && now_ft.saturating_sub(n.time) <= SYS_NOTE_DEDUP_FT
}

// 接管系统横幅、闪烁提醒和自绘消息预览分别由各自的开关控制。
pub(crate) fn banner_enabled(n: &Note, cfg: &crate::config::Opts) -> bool {
    if n.is_preview() { notify::preview::enabled(cfg, &n.aumid) }
    else if n.is_local() { cfg.tray_notes }
    else { cfg.own_toasts }
}

/// 同应用开着多个窗口时，用窗口标题中除去应用名后的有效片段与通知标题/正文做通用子串匹配（返回最长匹配字符数）
fn title_match_score(win_title: &str, app: &str, note_title: &str, note_body: &str) -> usize {
    let hay = format!("{}\n{}", note_title.to_lowercase(), note_body.to_lowercase());
    if hay.trim().is_empty() { return 0; }
    let app_low = app.trim().to_lowercase();
    let wt_low = win_title.to_lowercase();
    let mut best = 0usize;
    for seg in win_title.split(" - ").flat_map(|s| s.split(" — ")).flat_map(|s| s.split(" | ")) {
        let s = seg.trim().to_lowercase();
        let chars = s.chars().count();
        if chars < 2 || (!app_low.is_empty() && s == app_low) { continue; }
        if hay.contains(&s) { best = best.max(chars); }
    }
    let nt = note_title.trim().to_lowercase();
    if nt.chars().count() >= 2 && (app_low.is_empty() || nt != app_low) && wt_low.contains(&nt) {
        best = best.max(nt.chars().count());
    }
    best
}

/// 为通知选出最合适的已运行窗口：先按精确 AUMID 匹配（UWP/MSIX/PWA/Chrome），
/// 再按桌面程序 exe 匹配；同应用多窗口时优先正在闪烁的，其次标题与通知内容最贴合的，最后按最近使用（MRU）
fn pick_note_window(wins: &[tasks::Win], flash: &std::collections::HashSet<isize>, mru: &[isize], aumid: &str, exe: Option<&str>, note_hint: Option<(&str, &str, &str)>) -> Option<isize> {
    let synthetic = tasks::is_notify_icon_aumid(aumid);
    let mut cand: Vec<isize> = if !aumid.is_empty() && (synthetic || !aumid.contains(":\\")) {
        wins.iter().filter(|w| !w.aumid.is_empty() && w.aumid.eq_ignore_ascii_case(aumid)).map(|w| w.hwnd).collect()
    } else {
        vec![]
    };
    if cand.is_empty() && !is_pwa_aumid(aumid) {
        if let Some(exe) = exe.filter(|e| !e.is_empty()) {
            if !synthetic && !aumid.is_empty() && !aumid.contains(":\\") {
                cand = wins.iter().filter(|w| w.exe.eq_ignore_ascii_case(exe) && (w.aumid.is_empty() || w.aumid.eq_ignore_ascii_case(aumid))).map(|w| w.hwnd).collect();
            } else {
                cand = wins.iter().filter(|w| w.exe.eq_ignore_ascii_case(exe) && !is_pwa_aumid(&w.aumid)).map(|w| w.hwnd).collect();
            }
            if cand.is_empty() && !synthetic {
                cand = wins.iter().filter(|w| w.exe.eq_ignore_ascii_case(exe)).map(|w| w.hwnd).collect();
            }
        }
    }
    if cand.is_empty() { return None; }
    let flashing: Vec<isize> = cand.iter().copied().filter(|h| flash.contains(h)).collect();
    let pool = if !flashing.is_empty() { flashing } else { cand };
    let pool = if pool.len() > 1 {
        if let Some((app, title, body)) = note_hint {
            let scored: Vec<(isize, usize)> = pool.iter().map(|&h| {
                let sc = wins.iter().find(|w| w.hwnd == h).map_or(0, |w| title_match_score(&w.title, app, title, body));
                (h, sc)
            }).collect();
            let top = scored.iter().map(|x| x.1).max().unwrap_or(0);
            if top > 0 { scored.into_iter().filter(|x| x.1 == top).map(|x| x.0).collect() } else { pool }
        } else { pool }
    } else { pool };
    mru.iter().find(|h| pool.contains(h)).copied().or_else(|| pool.first().copied())
}

/// 已分清实例却没有可用目标时，保留未读提醒。不能再按路径开另一份或重新启动程序。
fn note_targets(wins: &[tasks::Win], who: &Who, aumid: &str, pick: impl FnOnce(&[tasks::Win]) -> Option<isize>)
    -> Option<(Option<isize>, Option<(isize, u32)>)>
{
    if let Some(pid) = who.instance_pid() {
        let own: Vec<_> = wins.iter().filter(|w| taskbar::pid_of(tasks::hw(w.hwnd)) == pid).cloned().collect();
        if let Some(h) = pick(&own) { return Some((Some(h), None)); }
        return tray::target_of(who).map(|icon| (None, Some(icon)));
    }
    let tray = if is_pwa_aumid(aumid) { None } else {
        tray::target_for(&who.exe).or_else(|| tray::target_for(aumid))
    };
    Some((pick(wins), tray))
}

/// (x, y) 落在面板四周的留白里（物理像素）。设置窗口的边缘用来调大小，不算
fn ring(p: &Popup, x: i32, y: i32) -> bool {
    let [l, t, r, b] = p.core();
    let (x, y) = (x + p.surf.x, y + p.surf.y);
    !matches!(p.kind, Kind::Settings) && p.surf.w > 0 && (x < l || y < t || x >= r || y >= b)
}
/// 直接上屏的面板现在在哪：(窗口, 左, 上, 右, 下)，不含四周的留白
static CORES: std::sync::Mutex<Vec<(isize, [i32; 4])>> = std::sync::Mutex::new(Vec::new());
/// 鼠标在它的留白里时让给下面的顶栏、Dock
pub fn see_through(h: isize, x: i32, y: i32) -> bool {
    let Some((_, [l, t, r, b])) = CORES.lock().unwrap().iter().find(|c| c.0 == h).copied() else { return false };
    if x >= l && x < r && y >= t && y < b { return false; }
    // 只有盖在自己的顶栏、Dock 上才让：让给别的程序，系统会把这一下点击整个丢掉
    let mut w = unsafe { GetWindow(HWND(h as _), GW_HWNDNEXT) };
    for _ in 0..64 {
        let Ok(n) = w else { return false };
        let mut q = RECT::default();
        unsafe { let _ = GetWindowRect(n, &mut q); }
        if x >= q.left && x < q.right && y >= q.top && y < q.bottom && unsafe { IsWindowVisible(n) }.as_bool() && unsafe { GetWindowLongW(n, GWL_EXSTYLE) } as u32 & WS_EX_TRANSPARENT.0 == 0 {
            if crate::taskbar::pid_of(n) != std::process::id() { return false; }
            // 垫在面板自己下面的玻璃不算
            if tasks::class_of(n) == "DeskGlazeSurface" { return true; }
        }
        w = unsafe { GetWindow(n, GW_HWNDNEXT) };
    }
    false
}
fn clip_control_hits(hits: &mut [(R, Act)], top: f32, bottom: f32) {
    for (r, _) in hits {
        let end = (r.y + r.h).min(bottom);
        r.y = r.y.max(top);
        r.h = (end - r.y).max(0.0);
    }
}

#[derive(Clone, Copy)]
pub enum Grip { Main(f32), Mixer(f32) }

pub struct Popup {
    row_heights: std::cell::RefCell<Vec<f32>>,
    pub note_rects: std::cell::RefCell<Vec<(u32, R)>>,
    pub departures: Vec<crate::center::NoteExit>,
    pub(crate) visible_h: i32,
    hover_only: bool,
    pub kind: Kind,
    pub surf: Surface,
    pub at: At,
    /// 没有抢焦点，由 quiet.rs 看着什么时候该关
    pub quiet: bool,
    pub hits: Vec<(R, Act)>,
    pub mouse: (f32, f32),
    pub scroll: f32,
    pub tab: usize,
    pub category: Option<u8>,
    pub stars_expanded: bool,
    pub control_rail: std::cell::Cell<Option<crate::launcher::Rail>>,
    pub mixer: Option<crate::mixer::Mixer>,
    pub max: f32,
    pub query: String,
    pub month: i32,
    /// 日历里选中的日期（1970-01-01 起的天数）；None 是今天
    pub cal_day: Option<i64>,
    /// 设置页正在编辑的日历数据源
    pub cal_src: String,
    /// 设置页：订阅日历是否展开账户和密码输入框
    pub cal_auth: bool,
    pub prefs_pressed: bool,
    /// 上一次跟着鼠标挪动窗口的时间
    pub moved: Option<std::time::Instant>,
    pub drag: Option<(R, Act)>,
    /// 插件的滑块：现在拖到哪；上次告诉插件的时间和值
    pub slid: Option<f32>, pub sent: Option<(std::time::Instant, String)>,
    /// 设置列表里正在拖动排序，或松手后还没停稳
    pub carry: Option<crate::glide::Carry>,
    /// 应用面板分组拖拽状态
    pub apps_drag: Option<crate::launcher::AppsDrag>,
    pub apps_catalog: Option<Box<crate::launcher::AppsCatalog>>,
    /// Esc 取消拖拽后，吞掉对应的一次左键抬起，避免误触发点击
    pub apps_drag_cancel: bool,
    /// 记住按下的是哪条滚动条和滑块内的偏移，拖出列表后仍跟随原滑块。
    pub grip: Option<Grip>,
    /// Win11 文件夹分组模式下当前展开的分组浮层及其滚动偏移与上限
    pub folder: Option<String>,
    pub folder_scroll: f32,
    pub folder_max: f32,
    /// 应用面板悬停提示气泡状态
    pub tip_key: String,
    pub tip_ready: bool,
    /// 应用面板输入框全选状态（重命名预填 / Ctrl+A）
    pub sel_all: bool,
    pub cursor: Cursor,
    /// 菜单级联展开的二级子菜单及其在父菜单中对应的行矩形
    pub child: Option<Box<Popup>>,
    pub child_at: Option<R>,
    /// 正按原大小看着的窗口；鼠标停着、还没到时间的
    pub(crate) glance: Option<crate::glance::Glance>,
    pub(crate) glancing: isize,
    /// 按住了展开的分组里的一个：(哪个, 从哪里)，拖开就拖回 Dock 上
    pub pull: Option<crate::fan::Pull>,
    thumbs: Vec<crate::preview::Live>,
    pub(crate) switcher_text: std::cell::OnceCell<Box<crate::gfx::SwitcherText>>,
    pub(crate) preview_bitmaps: crate::wincard::ShotBitmaps,
    pub fade: crate::fade::Fade,
    /// 面板里的过渡：滚动、换页、滑动、高亮。设置窗口有自己的一份（App::glide）
    pub go: crate::glide::Glide,
    /// 内容变了，等下一帧画：一帧里变了好几次也只画一次
    pub stale: bool,
    /// 变的只有 glide 里标出来的那一块，不用整个重画（设置窗口）
    pub bit: bool,
    /// 通知中心现在画得多高：下面的卡片还在往上滑时先不收
    pub tall: std::cell::Cell<f32>,
    pub sel: usize,
    /// 以下只有设置窗口使用：插件子页面、正在输入的键、最小化、最大化、拖动起点、最大化前的位置
    pub page: Option<String>,
    /// Wi-Fi 面板：密码显示出来
    pub pick: usize,
    /// 商店、插件页选中的分类，见 Shop::fits
    pub shop: String,
    pub plug: String,
    /// 从商店列表进入插件详情页前记住的滚动位置，返回商店时恢复
    pub store_scroll: f32,
    pub focus: Option<String>,
    /// 插件文本框的草稿。别的插件保存时不能一起写出去。
    pub draft: Option<String>,
    pub min: bool,
    pub zoom: bool,
    pub grab: (i32, i32),
    pub back: At,
    /// 第几小节；搜索词、找到的、是否正在看搜索结果；开始调大小时的位置和大小
    pub sec: usize,
    pub donors: crate::settings::DonorView,
    pub find: String,
    pub found: Vec<crate::settings::Found>,
    pub finding: bool,
    pub guide: Option<Box<crate::settings::onboarding::Guide>>,
    pub new_features: bool,
    pub base: R,
    /// 从设置窗口里打开的：关闭时焦点还给它（App::fg 只记别的应用的窗口）
    from: isize,
    /// 用方向键选行时鼠标在哪；重画后系统会补发移动消息，位置没变的不算
    skip_move: Option<(i32, i32)>,
}
impl Drop for Popup {
    fn drop(&mut self) { if matches!(self.kind, Kind::Wifi) { crate::wifi::stop(); }
        if self.surf.direct() { CORES.lock().unwrap().retain(|c| c.0 != self.surf.hwnd.0 as isize); }
        if !self.min && !matches!(self.kind, Kind::Switcher) { crate::fade::bury(&mut self.surf, &self.thumbs, std::mem::replace(&mut self.fade, crate::fade::Fade::new()), Some(std::mem::discriminant(&self.kind))); }
    }
}
// 跳过末尾空白，按连续的中日韩文字、其他字母数字或标点符号回删。
pub(crate) fn previous_word_start(text: &str) -> usize {
    let text = text.trim_end();
    let Some(last) = text.chars().next_back() else { return 0 };
    let cjk = |c| crate::pinyin::han(c) || matches!(c, 'ぁ'..='ゖ' | 'ァ'..='ヺ' | 'ー' | '가'..='힣');
    let prefix = if cjk(last) {
        text.trim_end_matches(cjk)
    } else if last.is_alphanumeric() {
        text.trim_end_matches(|c: char| c.is_alphanumeric() && !cjk(c))
    } else {
        text.trim_end_matches(|c: char| !c.is_whitespace() && !c.is_alphanumeric())
    };
    prefix.len()
}

fn text_focus(a: &Act) -> bool {
    matches!(a, Act::PlugFocus(_) | Act::LaunchField(_) | Act::AppsFocus | Act::Group(crate::launcher::Do::NameFocus) | Act::InputFocus)
}

impl Popup {
    pub fn radio_link(&self, g: &Gfx, y: &mut f32, hits: &mut Vec<(R, Act)>, t: &str, u: &str) {
        let (x0, cw) = (M + 12.0, RADIO_WIDTH - 24.0);
        let r = R::new(x0, *y, cw, 32.0);
        self.hover(g, r, g.soft(9.0), r.has(self.mouse.0, self.mouse.1));
        g.text(t, R::new(r.x + 8.0, r.y, r.w - 30.0, r.h), 12.5, false, Al::L, g.fg());
        g.glyph(0xE76C, R::new(r.x + r.w - 22.0, r.y, 14.0, r.h), 9.0, g.fg2());
        hits.push((r, Act::Launch(u.into(), String::new())));
        *y += 32.0;
    }

    pub(crate) fn clear_query(&mut self) {
        self.query.clear();
        self.sel_all = false;
        self.cursor = Cursor::default();
    }
    pub fn cancel_selection_drag(&mut self) -> bool {
        if !self.drag.as_ref().is_some_and(|(_, a)| text_focus(a)) { return false; }
        self.drag = None;
        self.prefs_pressed = false;
        true
    }
    fn edit_query(&mut self, action: Edit) {
        if self.sel_all {
            self.cursor.edit(&mut self.query, Edit::SelectAll, usize::MAX);
            self.sel_all = false;
        }
        self.cursor.apply(&mut self.query, action, usize::MAX, matches!(self.kind, Kind::Wifi));
    }
    pub fn prefs_busy(&self) -> bool { self.draft.is_some() || self.focus.is_some() || self.drag.is_some() || self.prefs_pressed }
    pub fn editing_set(&self, id: &str, key: &str) -> bool {
        self.page.as_deref() == Some(id) && (self.draft.is_some() && self.focus.as_deref() == Some(key)
            || matches!(&self.drag, Some((_, Act::PlugSlide(k))) if k == key))
    }
    pub fn new(kind: Kind, surf: Surface, at: At) -> Popup {
        let go = crate::glide::Glide::default();
        go.still.set(!crate::fade::on());
        Popup { row_heights: Default::default(), note_rects: Default::default(), departures: Default::default(), visible_h: 0, hover_only: false, quiet: kind.quiet(), kind, surf, at, go, stale: false, bit: false, tall: Default::default(), hits: vec![], mouse: (-1.0, -1.0), scroll: 0.0, tab: 0, donors: Default::default(), category: None, stars_expanded: false, control_rail: Default::default(), mixer: None, max: 0.0, glance: None, glancing: 0, pull: None, query: String::new(), month: 0, cal_day: None, cal_src: String::new(), cal_auth: false, prefs_pressed: false, moved: None, drag: None, slid: None, sent: None, carry: None, apps_drag: None, apps_drag_cancel: false, apps_catalog: None, grip: None, folder: None, folder_scroll: 0.0, folder_max: 0.0, tip_key: String::new(), tip_ready: false, sel_all: false, cursor: Cursor::default(), child: None, child_at: None, thumbs: vec![], switcher_text: Default::default(), preview_bitmaps: Default::default(), fade: crate::fade::Fade::new(), sel: 0, page: None, pick: 0, shop: String::new(), plug: String::new(), store_scroll: 0.0, focus: None, draft: None, min: false, zoom: false, grab: (0, 0), back: at, sec: 0, find: String::new(), found: vec![], finding: false, guide: None, new_features: false, base: R::new(0.0, 0.0, 0.0, 0.0), from: 0, skip_move: None }
    }
    pub fn hover_amount(&self, g: &Gfx, r: R, hot: bool) -> f32 {
        if g.dry.get() { return 0.0; }
        if self.go.still.get() { return hot as u8 as f32; }
        self.go.lit(&format!("@h{},{},{},{}", r.x as i32, r.y as i32, r.w as i32, r.h as i32), hot)
    }
    pub fn hover(&self, g: &Gfx, r: R, rad: f32, hot: bool) -> f32 {
        let k = self.hover_amount(g, r, hot);
        if k > 0.0 { g.fill(r, rad, crate::gfx::opacity(g.hover(), k)); }
        k
    }
    /// 内容换成了 id 这一页：view 里接下来画的整块淡入。返回进度，小于 1 时画完要 unlayer
    pub fn turn(&self, g: &Gfx, id: &str, view: R) -> f32 {
        if g.dry.get() { return 1.0; }
        let k = self.go.page(id);
        if k < 1.0 { g.sheer(view, k); }
        k
    }
    /// 里面还有东西在动，或等着重画（含级联子菜单）。设置窗口的过渡另算
    pub fn restless(&self) -> bool { self.uneasy() || self.child.as_deref().is_some_and(|c| c.restless()) }
    fn uneasy(&self) -> bool {
        !self.min && (self.stale || !self.departures.is_empty() || !matches!(self.kind, Kind::Settings) && self.go.moving()
            || self.mixer.as_ref().is_some_and(|m| m.list.wheel.get().is_some()))
    }
    fn core(&self) -> [i32; 4] {
        self.surf.screen_rect((M * self.surf.scale) as i32, if self.visible_h > 0 { self.visible_h } else { self.surf.h })
    }
    fn sync_core(&self, register: Option<bool>) {
        if !self.surf.direct() || !matches!(self.kind, Kind::Control | Kind::Notes | Kind::Apps | Kind::Switcher) { return; }
        let hwnd = self.surf.hwnd.0 as isize;
        let mut cores = CORES.lock().unwrap();
        if register == Some(false) { cores.retain(|c| c.0 != hwnd); }
        else if let Some(v) = cores.iter_mut().find(|c| c.0 == hwnd) { v.1 = self.core(); }
        else if register == Some(true) { cores.push((hwnd, self.core())); }
    }
    /// 打开、关闭动画还没走完（含级联子菜单）
    pub fn fading(&self) -> bool { self.fade.moving() || self.glance.as_ref().is_some_and(|v| v.moving()) || self.child.as_deref().is_some_and(|c| c.fading()) }
    pub fn fade_step(&mut self) {
        if let Some(c) = &mut self.child { c.fade_step(); }
        if let Some(v) = &mut self.glance { v.step(); }
        if !self.fade.moving() { return; }
        self.fade.step();
        let a = self.fade.apply(&self.surf);
        self.sync_core(None);
        for t in &mut self.thumbs { t.fade(a); }
        if self.fade.gone() { self.finish_minimize(); }
    }
    fn finish_minimize(&self) {
        if matches!(self.kind, Kind::Settings) { self.surf.minimize_settings(); }
        else { self.surf.show(false); }
    }
    /// 设置窗口最小化：淡出完成后再交给系统。
    pub fn minimize(&mut self) {
        self.min = true;
        if crate::fade::on() { self.fade.leave(); }
        if !crate::fade::on() || self.fade.gone() { self.finish_minimize(); }
    }
    /// 检查窗口句柄是否属于当前菜单或其任意深度的级联子菜单
    pub fn has_hwnd(&self, h: isize) -> bool {
        self.surf.hwnd.0 as isize == h || self.child.as_deref().is_some_and(|c| c.has_hwnd(h))
    }
    /// 检查窗口句柄是否属于当前菜单的任意深度后代级联子菜单
    pub fn has_child_hwnd(&self, h: isize) -> bool {
        self.child.as_deref().is_some_and(|c| c.has_hwnd(h))
    }
    /// 返回整条级联链最深一层子菜单的句柄
    pub fn deepest_hwnd(&self) -> isize {
        let mut cur = self;
        while let Some(c) = cur.child.as_deref() { cur = c; }
        cur.surf.hwnd.0 as isize
    }
    /// 返回最深一层子菜单的直接父菜单句柄（无子菜单时返回 None）
    pub fn deepest_parent_hwnd(&self) -> Option<isize> {
        let mut cur = self;
        let mut parent = None;
        while let Some(c) = cur.child.as_deref() {
            parent = Some(cur.surf.hwnd.0 as isize);
            cur = c;
        }
        parent
    }
    /// 从根菜单沿 child 链剥离到指定后代句柄，返回 (祖先栈, 目标菜单)；未命中时原样保留 root
    pub fn take_descendant(root: &mut Option<Popup>, h: isize) -> Option<(Vec<Popup>, Popup)> {
        let mut cur = root.take()?;
        let mut stack: Vec<Popup> = Vec::new();
        loop {
            let Some(child) = cur.child.take() else {
                while let Some(mut p) = stack.pop() { p.child = Some(Box::new(cur)); cur = p; }
                *root = Some(cur);
                return None;
            };
            stack.push(cur);
            if child.surf.hwnd.0 as isize == h { return Some((stack, *child)); }
            cur = *child;
        }
    }
    /// 把目标菜单装回祖先链，恢复完整级联菜单树
    pub fn restore_chain(mut stack: Vec<Popup>, mut leaf: Popup) -> Popup {
        while let Some(mut p) = stack.pop() {
            p.child = Some(Box::new(leaf));
            leaf = p;
        }
        leaf
    }
    #[cfg(feature = "shot")]
    pub fn apps_at(&self, k: usize) -> (f32, f32) { self.hits.iter().filter(|h| matches!(h.1, Act::App(_))).nth(k).map(|h| (h.0.x + h.0.w / 2.0, h.0.y + h.0.h / 2.0)).unwrap_or((-1.0, -1.0)) }
    #[cfg(feature = "shot")]
    pub fn find(&self, f: &dyn Fn(&Act) -> bool) -> Option<R> { self.hits.iter().find(|h| f(&h.1)).map(|h| h.0) }
    pub fn under_cursor(&self) -> bool {
        let mut p = POINT::default();
        unsafe { let _ = GetCursorPos(&mut p); }
        let s = &self.surf;
        // 向下多留一点，允许从预览移回 Dock
        p.x >= s.x && p.x < s.x + s.w && p.y >= s.y && p.y < s.y + s.h + 12
    }
    pub(crate) fn hit(&self) -> Option<usize> { self.hits.iter().rposition(|h| h.0.has(self.mouse.0, self.mouse.1)) }
    pub(crate) fn menu_rail(&self) -> Option<crate::launcher::Rail> {
        if self.max <= 0.0 || !matches!(self.kind, Kind::Menu(_) | Kind::Folder(_)) { return None; }
        let s = &self.surf;
        Some(crate::launcher::Rail { x: s.w as f32 / s.scale - M - 8.0, top: M + 8.0,
            bot: s.h as f32 / s.scale - M - 5.0, at: self.scroll, max: self.max })
    }
    pub fn unfind(&mut self) { self.find.clear(); self.found.clear(); self.finding = false; self.sel = 0; }
    pub fn hit_act(&self) -> Option<Act> { self.hit().map(|i| self.hits[i].1.clone()) }
    /// 鼠标下面的东西能点，光标要变成小手
    fn hand(&self) -> bool { self.hit().is_some_and(|i| clickable(&self.hits[i])) }
}

/// 应用面板、菜单里登记的这一块是不是能点的东西。空白处和输入框虽然也接点击，但不算
fn clickable((r, a): &(R, Act)) -> bool {
    use crate::launcher::Do;
    match a {
        Act::None | Act::AppsFocus | Act::Group(Do::NameFocus) => false,
        Act::Keys(k) => !k.is_empty(),
        // 展开的分组：右上角的叉算，点外面收起的那一大片不算
        Act::Group(Do::CloseFolder) => r.w.max(r.h) < 60.0,
        _ => true,
    }
}

pub fn edit_menu() -> Vec<Mi> {
    let c = |t: &str, k: VIRTUAL_KEY, h: &str| mi(t, Act::Keys(vec![VK_CONTROL, k])).hint(h);
    vec![
        c(t!("menu.undo"), VK_Z, "Ctrl+Z"), c(t!("menu.redo"), VK_Y, "Ctrl+Y"), sep(), c(t!("menu.cut"), VK_X, "Ctrl+X"), c(t!("menu.copy"), VK_C, "Ctrl+C"), c(t!("menu.paste"), VK_V, "Ctrl+V"),
        c(t!("menu.select_all"), VK_A, "Ctrl+A"), sep(), c(t!("menu.find"), VK_F, "Ctrl+F"), mi(t!("menu.clipboard"), Act::Keys(vec![VK_LWIN, VK_V])).hint("Win+V"),
        mi(t!("menu.emoji"), Act::Keys(vec![VK_LWIN, VK_OEM_PERIOD])).hint("Win+."),
    ]
}

fn l(t: &str) -> Act { Act::Launch(t.into(), String::new()) }
pub fn ime_unavailable_menu() -> Vec<Mi> {
    vec![Mi { kind: 3, on: false, ..mi(t!("ime.unavailable"), Act::None) }, mi(t!("ime.switch"), Act::Keys(vec![VK_LWIN, VK_SPACE]))]
}
pub fn ime_menu() -> Vec<Mi> {
    vec![mi(t!("ime.languages"), l("ms-settings:regionlanguage")), mi(t!("ime.keyboard"), l("ms-settings:typing"))]
}
pub fn radio_label(name: &str, fits: impl Fn(&str) -> bool) -> String {
    let mut s = name.to_owned();
    if fits(&s) { return s; }
    while s.pop().is_some() {
        s.push('…');
        if fits(&s) { return s; }
        s.pop();
    }
    String::new()
}

/// 电脑能休眠时，在「睡眠」后面加上「休眠」
fn with_hibernate(mut v: Vec<Mi>, can: bool) -> Vec<Mi> {
    if let Some(i) = v.iter().position(|m| matches!(m.act, Act::Sleep)).filter(|_| can) { v.insert(i + 1, mi(t!("menu.hibernate"), Act::Hibernate)); }
    v
}

/// 和系统开始按钮的右键菜单（Win+X）一样的内容
fn winx_menu(can_hibernate: bool) -> Vec<Mi> {
    let ask = |t: &str, q: &str, a: &'static str| mi(t, Act::Confirm(q.into(), Box::new(Act::Shut(a))));
    with_hibernate(vec![
        mi(t!("winx.apps"), l("ms-settings:appsfeatures")), mi(t!("winx.power"), l("ms-settings:powersleep")), mi(t!("winx.events"), l("eventvwr.msc")), mi(t!("winx.system"), l("ms-settings:about")),
        mi(t!("winx.devices"), l("devmgmt.msc")), mi(t!("winx.network"), l("ms-settings:network")), mi(t!("winx.disks"), l("diskmgmt.msc")), mi(t!("winx.computer"), l("compmgmt.msc")),
        mi(t!("menu.terminal"), l(tasks::terminal())), mi(t!("menu.terminal.admin"), l(&format!("runas:{}", tasks::terminal()))), sep(),
        mi(t!("monitor.taskmgr"), l(":taskmgr")).hint("Ctrl+Shift+Esc"), mi(t!("winx.settings"), l("ms-settings:")).hint("Win+I"), mi(t!("winx.explorer"), l("explorer.exe")).hint("Win+E"),
        mi(t!("winx.search"), Act::Keys(vec![VK_LWIN, VK_S])).hint("Win+S"), mi(t!("menu.run"), Act::Keys(vec![VK_LWIN, VK_R])).hint("Win+R"), sep(),
        ask(t!("menu.signout"), t!("ask.signout"), "/l"), mi(t!("menu.sleep"), Act::Sleep), ask(t!("menu.shutdown"), t!("ask.shutdown"), "/s"), ask(t!("menu.restart"), t!("ask.restart"), "/r"), sep(),
        mi(t!("winx.desktop"), l(":desktop")).hint("Win+D"),
    ], can_hibernate)
}

fn shorten(s: &str, n: usize) -> String { if s.chars().count() > n { s.chars().take(n - 1).chain(['…']).collect() } else { s.into() } }

impl App {
    /// 控制中心的无线局域网、蓝牙共用标题栏和开关动画。
    pub fn radio_header(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, title: &str, spinning: bool, back: Act, power: (Option<bool>, Act)) {
        let (x0, cw) = (M + 12.0, RADIO_WIDTH - 24.0);
        let (fg, fg2) = (g.fg(), g.fg2());
        let over = |r: R| r.has(p.mouse.0, p.mouse.1);
        // 标题：返回、名称、总开关
        let b = R::new(x0 - 4.0, M + 10.0, 28.0, 28.0);
        p.hover(g, b, 14.0, over(b));
        g.glyph(0xE76B, b, 11.0, fg);
        hits.push((b, back));
        g.text(title, R::new(x0 + 30.0, b.y, 180.0, 28.0), 14.0, true, Al::L, fg);
        let (live, t) = (self.fx_ok(), self.born.elapsed().as_secs_f32());
        if spinning && live {
            self.loading.set(true);
            let (cx, cy) = (x0 + 30.0 + g.width(title, 14.0, true) + 16.0, b.y + 14.0);
            let v: Vec<_> = (0..=24).map(|i| { let a = (t / 0.9).fract() * std::f32::consts::TAU + i as f32 / 24.0 * 4.4; (cx + 5.5 * a.sin(), cy - 5.5 * a.cos()) }).collect();
            g.poly(&v, fg2, 1.6);
        }
        if let Some(on) = power.0 {
            let s = R::new(x0 + cw - 42.0, b.y + 3.5, 40.0, 21.0);
            let k = if g.dry.get() { 1.0 } else { p.go.at("#on", on as u8 as f32).clamp(0.0, 1.0) };
            if k < 1.0 { g.fill(s, 10.5, g.track()); }
            if k > 0.0 { let a = g.accent; g.fill(s, 10.5, C { a: a.a * k, ..a }); }
            g.knob(R::new(s.x + 2.0 + 13.0 * k, s.y + 2.0, 23.0, 17.0));
            hits.push((s.inset(-4.0), power.1));
        }
    }

    pub fn system_menu(&self) -> Vec<Mi> {
        with_hibernate(vec![
            mi(t!("menu.about"), l("ms-settings:about")), sep(), mi(t!("menu.system"), l("ms-settings:")), mi(t!("menu.store"), l("ms-windows-store:")), mi(t!("menu.settings"), Act::Settings), sep(),
            mi(t!("monitor.taskmgr"), l(":taskmgr")).hint("Ctrl+Shift+Esc"), mi(t!("menu.run"), Act::Keys(vec![VK_LWIN, VK_R])).hint("Win+R"), mi(t!("menu.terminal"), l(tasks::terminal())),
            mi(t!("menu.terminal.admin"), l(&format!("runas:{}", tasks::terminal()))), sep(),
            mi(t!("menu.sleep"), Act::Sleep), mi(t!("menu.restart"), Act::Confirm(t!("ask.restart").into(), Box::new(Act::Shut("/r")))), mi(t!("menu.shutdown"), Act::Confirm(t!("ask.shutdown").into(), Box::new(Act::Shut("/s")))), sep(),
            mi(t!("menu.lock"), Act::Lock).hint("Win+L"), mi(t!("menu.signout"), Act::Confirm(t!("ask.signout").into(), Box::new(Act::Shut("/l")))), sep(),
            mi(t!("menu.quit"), Act::Quit),
        ], sys::can_hibernate())
    }
    pub fn user_menu(&self) -> Vec<Mi> {
        with_hibernate(vec![
            head(&crate::user::get().0), mi(t!("menu.account"), l("ms-settings:yourinfo")), mi(t!("menu.signin"), l("ms-settings:signinoptions")), sep(),
            mi(t!("menu.lock"), Act::Lock).hint("Win+L"), mi(t!("menu.sleep"), Act::Sleep), mi(t!("menu.signout"), Act::Confirm(t!("ask.signout").into(), Box::new(Act::Shut("/l")))), sep(),
            mi(t!("menu.restart"), Act::Confirm(t!("ask.restart").into(), Box::new(Act::Shut("/r")))), mi(t!("menu.shutdown"), Act::Confirm(t!("ask.shutdown").into(), Box::new(Act::Shut("/s")))),
        ], sys::can_hibernate())
    }
    /// 左上角标志、开始按钮的菜单：左键是系统菜单，右键是 Win+X 菜单。
    /// 两个菜单在同一个位置，已经开着另一个时直接换过去，不能当成同一个收起来
    pub fn logo_menu(&mut self, right: bool, x: f32) {
        let (m, at) = (if right { winx_menu(sys::can_hibernate()) } else { self.system_menu() }, At::Below(x));
        let other = matches!(&self.pop, Some(Popup { kind: Kind::Menu(v), at: a, .. }) if *a == at && v.first().map(|i| &i.text) != m.first().map(|i| &i.text));
        if other { self.open(Kind::Menu(m), at) } else { self.toggle(Kind::Menu(m), at) }
    }
    pub fn app_menu(&self) -> Vec<Mi> {
        let Some(w) = self.active() else { return vec![mi(t!("menu.explorer"), l("explorer.exe")), mi(t!("menu.display"), l("ms-settings:display")), mi(t!("menu.personalize"), l("ms-settings:personalization"))] };
        let mine: Vec<isize> = self.wins.iter().filter(|x| x.key == w.key).map(|x| x.hwnd).collect();
        let others: Vec<isize> = self.wins.iter().filter(|x| x.key != w.key).map(|x| x.hwnd).collect();
        let n = self.name_of(w);
        let open = flat(&self.dock.items).find(|i| i.key == w.key).map_or_else(|| l(&w.exe), |i| i.launch_act());
        let mut v = vec![mi(t!("menu.window.new"), open)];
        if !w.exe.is_empty() && !w.aumid.contains('!') { v.push(mi(t!("menu.reveal"), Act::Launch("explorer.exe".into(), format!("/select,\"{}\"", w.exe)))); }
        v.extend([sep(), mi(&t!("menu.hide.app", shorten(&n, 20)), Act::MinAll(mine.clone())), mi(t!("menu.hide.others"), Act::MinAll(others)), sep(), mi(&t!("menu.quit.app", shorten(&n, 20)), Act::CloseAll(mine)).hint("Alt+F4")]);
        v
    }

    pub fn window_menu(&self) -> Vec<Mi> {
        let f = self.front();
        let mut v = vec![
            mi(t!("menu.minimize"), Act::Min(f)), mi(t!("menu.zoom"), Act::Zoom(f)), sep(), mi(t!("menu.left"), Act::Keys(vec![VK_LWIN, VK_LEFT])).hint("Win+←"), mi(t!("menu.right"), Act::Keys(vec![VK_LWIN, VK_RIGHT])).hint("Win+→"),
            sep(), mi(t!("menu.taskview"), Act::Keys(vec![VK_LWIN, VK_TAB])).hint("Win+Tab"), mi(t!("menu.desktop"), l(":desktop")).hint("Win+D"),
            mi(t!("menu.desk.new"), Act::Keys(vec![VK_LWIN, VK_CONTROL, VK_D])),
        ];
        // 贴靠布局是 Windows 11 才有的
        if !crate::sys::win10() { v.insert(5, mi(t!("menu.snap"), Act::Keys(vec![VK_LWIN, VK_Z])).hint("Win+Z")); }
        if let Some(w) = self.active() {
            v.push(sep());
            v.push(mi(t!("window.placement"), Act::WindowRule(w.key.clone())).hint("›"));
            for x in self.wins.iter().filter(|x| x.key == w.key).take(12) { v.push(mi(&shorten(&x.title, 36), Act::Activate(x.hwnd)).check(x.hwnd == f)); }
        }
        v
    }

    pub fn dock_menu(&self, i: usize) -> Vec<Mi> {
        let it = &self.dock.items[i];
        let mut m = self.item_menu(it);
        if it.k == K::Plug {
            if !m.is_empty() { m.push(sep()); }
            m.push(mi(t!("menu.icon"), Act::PickIcon(it.key.clone())));
            if self.cfg.image(&it.key).is_some() { m.push(mi(t!("menu.icon.reset"), Act::ClearIcon(it.key.clone()))); }
        }
        if self.cfg.dock_on() && it.pinned && matches!(it.k, K::App | K::Group) &&
            self.dock.items.get(i + 1).is_some_and(|n| n.pinned && matches!(n.k, K::App | K::Group)) {
            m.extend([sep(), mi(t!("menu.divider.add"), Act::Divider(it.key.clone()))]);
        }
        m
    }
    pub fn item_menu(&self, it: &crate::dock::Item) -> Vec<Mi> {
        match it.k {
            K::Group => {
                let mut v = vec![head(&shorten(&it.name, 40))];
                v.extend(it.kids.iter().map(|k| mi(&shorten(&k.name, 38), Act::Kid(k.key.clone())).check(k.wins.contains(&self.fg))));
                v.extend([sep(), mi(t!("menu.ungroup"), Act::Ungroup(it.key.clone())), mi(t!("menu.unpin"), Act::Unpin(it.key.clone()))]);
                if !it.wins.is_empty() { v.extend([sep(), mi(t!("menu.hide"), Act::MinAll(it.wins.clone())), mi(t!("menu.exit"), Act::CloseAll(it.wins.clone()))]); }
                v
            }
            K::Bin => vec![mi(t!("menu.open"), l("shell:RecycleBinFolder")), sep(), Mi { on: self.dock.bin_full, ..mi(t!("menu.bin.empty"), Act::EmptyBin) }],
            K::Apps | K::Sep | K::Prefs | K::Tray => self.dock_self_menu(),
            K::Plug => self.plugins.list.iter().position(|p| p.id == it.target).map(|i| self.plugin_menu(i)).unwrap_or_default(),
            K::App => {
                let mut v = vec![];
                for h in it.wins.iter().take(10) {
                    if let Some(w) = self.wins.iter().find(|w| w.hwnd == *h) { v.push(mi(&shorten(&w.title, 38), Act::Activate(*h)).check(*h == self.fg)); }
                }
                if !v.is_empty() { v.push(sep()); }
                let (exe, id) = if it.exe.is_empty() && it.target.to_lowercase().ends_with(".lnk") { tasks::resolve_link(&it.target).unwrap_or_default() }
                    else if it.exe.is_empty() && !it.target.starts_with("shell:") { (it.target.clone(), String::new()) }
                    else { (it.exe.clone(), if it.aumid.is_empty() { it.target.strip_prefix("shell:AppsFolder\\").unwrap_or("").into() } else { it.aumid.clone() }) };
                let (rec, tk) = jump::lists(&exe, &id);
                let mut push = |t: &str, js: Vec<Jump>| if !js.is_empty() {
                    v.push(head(t));
                    v.extend(js.into_iter().map(|j| mi(&shorten(&j.title, 38), Act::Launch(j.target, j.args))));
                    v.push(sep());
                };
                push(t!("menu.recent"), rec);
                push(t!("menu.tasks"), tk);
                let open = (it.tray && it.use_tray_click()).then(|| tray::target_for(it.tray_key())).flatten().map(|(h, u)| Act::DockWake(it.tray_key().to_owned(), h, u))
                    .unwrap_or_else(|| it.launch_act());
                if it.can_open() {
                    v.push(mi(if it.wins.is_empty() { t!("menu.open") } else { t!("menu.window.new") }, open));
                    v.push(if it.pinned { mi(t!("menu.unpin"), Act::Unpin(it.key.clone())) } else { mi(t!("menu.pin"), Act::Pin(it.key.clone())) });
                    if let Some(pin) = self.cfg.pins.iter().find(|p| it.pinned && it.matches_pin(p)) {
                        v.push(mi(t!("dock.rename"), Act::RenamePin(Box::new(pin.clone()))));
                        if it.can_edit_launch(&exe) {
                            v.push(mi(t!("launch.settings"), Act::EditLaunch(Box::new(pin.clone()))));
                        }
                    }
                }
                if it.target == crate::drop::BIN { v.push(Mi { on: self.dock.bin_full, ..mi(t!("menu.bin.empty"), Act::EmptyBin) }); }
                if !it.key.is_empty() && (!it.wins.is_empty() || exe.to_lowercase().ends_with(".exe") || it.target.starts_with(crate::launcher::PREFIX)) {
                    v.push(mi(t!("window.placement"), Act::WindowRule(it.key.clone())).hint("›"));
                }
                if !it.group.is_empty() { v.push(mi(t!("menu.eject"), Act::Ungroup(it.key.clone()))); }
                v.push(mi(t!("menu.icon"), Act::PickIcon(it.key.clone())));
                if self.icon_own(it) { v.push(mi(t!("menu.icon.reset"), Act::ClearIcon(it.key.clone()))); }
                if !exe.is_empty() && !id.contains('!') { v.push(mi(t!("menu.reveal"), Act::Launch("explorer.exe".into(), format!("/select,\"{exe}\"")))); }
                if !it.wins.is_empty() { v.extend([sep(), mi(t!("menu.hide"), Act::MinAll(it.wins.clone())), mi(t!("menu.exit"), Act::CloseAll(it.wins.clone()))]); }
                let who = crate::end::targets(&it.wins);
                if !who.is_empty() { v.push(mi(t!("menu.end"), Act::Confirm(t!("menu.end.ask", shorten(&it.name, 20)), Box::new(Act::End(it.name.clone(), who))))); }
                v
            }
        }
    }

    /// Dock 自身（空白处、应用程序按钮）的右键菜单
    pub fn dock_self_menu(&self) -> Vec<Mi> { dock_menu_items(&self.cfg, &self.id, !self.rest.is_empty()) }
    /// 顶栏空白处的右键菜单：自动隐藏优先作用于顶栏，并与 Dock 开关明确区分
    pub fn bar_self_menu(&self) -> Vec<Mi> { bar_menu_items(&self.cfg, &self.id, !self.rest.is_empty()) }
    pub fn plugin_menu(&self, i: usize) -> Vec<Mi> {
        self.plugins.list.get(i).map_or_else(Vec::new, |p| {
            let mut m = plugin_menu_for(p);
            if p.place == crate::plugin::Place::Bar {
                m.push(mi(t!("bar.plugin.keep"),Act::KeepOnBar(p.id.clone())).check(self.cfg.bar_keep.contains(&p.id)));
            }
            m
        })
    }
    pub fn layer_plugin_menu(&self, i: usize, x: f32, y: f32) -> Vec<Mi> {
        self.plugins.list.get(i).map_or_else(Vec::new, |p| layer_plugin_menu_for(p, x, y))
    }

    /// 读取传统程序菜单栏中某一项的内容
    pub fn native_popup(&self, i: usize) -> Vec<Mi> {
        let f = self.front();
        let sub = unsafe { GetSubMenu(GetMenu(tasks::hw(f)), i as i32) };
        self.read_menu(f, sub, i as i32)
    }
    fn read_menu(&self, hw: isize, m: HMENU, idx: i32) -> Vec<Mi> {
        let mut v = vec![];
        if m.0.is_null() { return v; }
        unsafe {
            // 让程序先更新勾选 / 可用状态
            SendMessageTimeoutW(tasks::hw(hw), WM_INITMENUPOPUP, WPARAM(m.0 as usize), LPARAM(idx as isize), SMTO_ABORTIFHUNG, 300, None);
            for i in 0..GetMenuItemCount(Some(m)).min(40) {
                let mut b = [0u16; 160];
                let n = GetMenuStringW(m, i as u32, Some(&mut b), MF_BYPOSITION);
                let st = GetMenuState(m, i as u32, MF_BYPOSITION);
                let raw = String::from_utf16_lossy(&b[..n.max(0) as usize]);
                let sm = GetSubMenu(m, i);
                if !sm.0.is_null() {
                    v.push(mi(&clean(&raw), Act::Sub(hw, sm.0 as isize, i)).hint("›"));
                } else if st & MF_SEPARATOR.0 != 0 || raw.is_empty() {
                    if v.last().is_some_and(|l: &Mi| l.kind != 1) { v.push(sep()); }
                } else {
                    let mut x = mi(&clean(&raw), Act::Cmd(hw, GetMenuItemID(m, i))).hint(raw.split('\t').nth(1).unwrap_or("")).check(st & MF_CHECKED.0 != 0);
                    x.on = st & (MF_GRAYED.0 | MF_DISABLED.0) == 0;
                    v.push(x);
                }
            }
        }
        v
    }

    // ---------- 打开 / 关闭 ----------

    pub fn toggle(&mut self, k: Kind, at: At) {
        if let Some(p) = &self.pop {
            if p.kind.id() == k.id() && same_trigger(&k, p.at, at, self.cfg.float_islands) { self.close_pop(); return; }
        }
        if self.closed_at.take().is_some_and(|(i, t)| i == k.id() && t.elapsed() < Duration::from_millis(120)) { return; }
        self.open(k, at);
    }

    pub(crate) fn clear_preview_bitmaps(&self) {
        for p in self.pop.iter().chain(&self.sub) {
            p.preview_bitmaps.borrow_mut().clear();
        }
    }

    /// 所有屏幕里是否还有预览弹窗开着：媒体监听需求以它为准，跨屏切换或横幅失败都不会误停
    fn any_preview_open(&mut self) -> bool {
        self.home(|a| matches!(a.pop, Some(Popup { kind: Kind::Preview(_), .. })) || a.rest.iter().any(|v| matches!(v.pop, Some(Popup { kind: Kind::Preview(_), .. }))))
    }

    pub fn open(&mut self, kind: Kind, at: At) {
        if self.cfg.float_islands { self.bar.dirty = true; }
        self.pop_from.clear();
        self.pop_fx();
        let passive = matches!(kind, Kind::Toast(_)) || kind.hover_key().is_some();
        if !passive {
            self.home(|a| a.close_win_v_clips());
        }
        if matches!(kind, Kind::Settings) { return self.open_prefs(); }
        if !matches!(kind, Kind::Toast(_)) { self.close_others(); }
        // 从一个面板直接换到另一个时，沿用前一个记下的
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        let from = if self.is_prefs(front) { front } else { self.pop.as_ref().map_or(0, |p| p.from) };
        // 顶栏正露在全屏游戏上面：面板不拿焦点的话，前台还是游戏，马上会被当成又进了全屏，连顶栏一起收掉
        let game = if passive || matches!(kind, Kind::Switcher) { 0 } else { self.panel_game() };
        let over = kind.quiet() && game != 0;
        let quiet = kind.quiet() && !over;
        let hooks = if quiet { crate::quiet::prepare() } else { None };
        // 横幅与面板互不影响
        if !matches!(kind, Kind::Toast(_)) {
            self.tray_hover(crate::bar::TrayFrom::Pop, None);
            if matches!(self.pop, Some(Popup { kind: Kind::Apps, .. })) { self.icons.apps_close(); }
            if matches!(self.pop, Some(Popup { kind: Kind::Panel(_), .. })) {
                self.panel_forget();
            }
            if matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) {
                let old = self.pop.take().unwrap();
                self.switcher_clear_state();
                self.stash_switcher(old);
            }
            self.cancel_menu_sub();
            self.hold_chrome(0);
            // 前一个面板一收，焦点就掉回后面的游戏：先接到自己手里
            if over { self.take_front(); }
            self.pop = None;
            self.sub = None;
            // 原地换面板不会经过 close_pop。同步刷新监听，保留其他活跃来源（如 Win+V 灵动岛）
            self.sync_quiet_watch();
        }
        if matches!(&kind, Kind::Menu(v) if v.is_empty()) { crate::media::want_preview(self.any_preview_open(), self.ctl); return; }
        #[cfg(feature = "shot")]
        let start = std::time::Instant::now();
        if matches!(kind, Kind::Apps) {
            self.apps_as = self.apps_next.take();
            self.used.refresh(self.ctl);
            #[cfg(feature = "shot")]
            let usage = start.elapsed();
            self.start_refresh();
            self.icons.apps_open(self.ctl, false, self.launcher_pixels());
            #[cfg(feature = "shot")]
            crate::shot::APP_LAP.set([(start.elapsed() - usage).as_secs_f32(), usage.as_secs_f32(), 0.0, 0.0]);
        }
        let toast = matches!(kind, Kind::Toast(_));
        let switcher = matches!(kind, Kind::Switcher);
        // 每次从任意入口打开日历面板都先读本地缓存、再后台刷新一次
        if matches!(kind, Kind::Clock) {
            crate::caldav::restore();
            crate::caldav::sync(self.ctl.0 as isize);
        }
        let cached = if switcher {
            self.untimer(T_SWITCH_OLD);
            self.switcher_cache.take().filter(|p| p.surf.is_alive() && (p.surf.scale - self.scale).abs() < 0.001)
        } else {
            None
        };
        let p = if let Some(mut p) = cached {
            p.at = at;
            p.back = at;
            p.from = if self.switcher.prev_fg != 0 { self.switcher.prev_fg } else { from };
            p.min = false;
            p.scroll = 0.0;
            p.max = 0.0;
            p.mouse = (-1.0, -1.0);
            p.hits.clear();
            p.thumbs.clear();
            p.fade.snap();
            p.go = Default::default();
            p.go.still.set(self.glide.still.get());
            p.stale = false;
            p.surf.fx.set((1.0, 0, 0));
            p
        } else {
            // 滚动和内容变高时频繁重画，保留在显卡上。安静面板仍不抢焦点。
            let made = match kind {
                Kind::Apps | Kind::Notes => Surface::panel(&self.g, SURF_CLASS, self.scale, matches!(kind, Kind::Apps)),
                Kind::Clock | Kind::Panel(_) | Kind::Monitor | Kind::Wifi | Kind::Tray if self.cfg.float_islands =>
                    Surface::swift(&self.g, SURF_CLASS, !passive && !quiet, self.scale),
                Kind::Control => Surface::swift(&self.g, SURF_CLASS, !quiet, self.scale),
                Kind::Switcher => self.switcher_surface(),
                _ => Surface::new(&self.g, SURF_CLASS, !passive && !quiet, self.scale),
            };
            let Ok(surf) = made else { crate::media::want_preview(self.any_preview_open(), self.ctl); return };
            let h = surf.hwnd;
            if matches!(kind, Kind::Apps) { crate::drop::watch(h, crate::drop::Accept::Groups); }
            if matches!(&kind,Kind::Panel(id) if self.plugins.accepts_files(id)){crate::drop::watch(h,crate::drop::Accept::Files);}
            if matches!(kind, Kind::Preview(_)) { crate::drop::watch(h, crate::drop::Accept::Hover); }
            // 只有应用搜索和启动设置需要输入法
            if !matches!(kind, Kind::Apps | Kind::LaunchSettings(_)) { unsafe { let _ = windows::Win32::UI::Input::Ime::ImmAssociateContextEx(h, Default::default(), 0); } }
            let mut p = Popup::new(kind, surf, at);
            if matches!(p.kind, Kind::Apps) { p.category = self.category_next.take(); }
            if matches!(p.kind, Kind::Control) && self.cfg.mixer_open && self.cfg.ctl_on("sound") {
                p.mixer = Some(crate::mixer::Mixer::open(self.ctl));
            }
            p.quiet = quiet;
            p.from = if switcher && self.switcher.prev_fg != 0 { self.switcher.prev_fg } else { from };
            if switcher { p.fade.snap(); }
            p
        };
        let h = p.surf.hwnd;
        if toast { self.toast = Some(p); self.draw_toast(); return; }
        self.pop = Some(p);
        self.hold_chrome(game);
        crate::media::want_preview(self.any_preview_open(), self.ctl);
        if switcher {
            self.switcher.open_outcome.set(crate::switcher::OpenOutcome::Shown);
            crate::switcher::HWND_NOW.store(h.0 as isize, std::sync::atomic::Ordering::SeqCst);
            self.timer(T_SWITCH, 80);
            let _ = self.switcher_ensure_visible();
        }
        // 新统计若在建窗期间已经到达，首帧就用上。没到也不等。
        if matches!(self.pop, Some(Popup { kind: Kind::Apps, .. })) { self.used.collect(); }
        if let Some(hooks) = hooks { hooks.activate(self.ctl); }
        #[cfg(feature = "shot")]
        let before = start.elapsed();
        self.draw_pop();
        #[cfg(feature = "shot")]
        if matches!(self.pop, Some(Popup { kind: Kind::Apps, .. })) {
            let [scan, usage, ..] = crate::shot::APP_LAP.get();
            crate::shot::APP_LAP.set([scan, usage, (before.as_secs_f32()-scan-usage).max(0.0), (start.elapsed()-before).as_secs_f32()]);
        }
        if switcher && !cfg!(feature = "shot") {
            match self.switcher.open_outcome.get() {
                crate::switcher::OpenOutcome::Shown => {}
                crate::switcher::OpenOutcome::Cancelled => { self.switcher_cancel(); return; }
                crate::switcher::OpenOutcome::DeferCommit => { self.switcher_defer_commit_hidden(); return; }
                crate::switcher::OpenOutcome::Failed => { self.switcher_handle_draw_failed(); return; }
            }
        }
        if !quiet && !passive && !cfg!(feature = "shot") && self.tray_drag.is_none() && self.bar.plugin_drag.is_none() { unsafe { let _ = SetForegroundWindow(h); let _ = SetFocus(Some(h)); } }
        self.apps_focus();
        self.dock.dirty = true;
    }

    pub(crate) fn switcher_surface(&self) -> windows::core::Result<Surface> {
        Surface::swift(&self.g, SURF_CLASS, true, self.scale)
    }

    pub(crate) fn stash_switcher(&mut self, mut p: Popup) {
        crate::preview::Live::cards(&mut p.thumbs, p.surf.hwnd, &[], self.scale, 0);
        p.hits.clear();
        if self.cfg.alt_tab && !cfg!(feature = "shot") && p.surf.is_alive() {
            p.surf.show(false);
            p.min = true;
            p.sync_core(Some(false));
            // 短时间复用同一窗口。高 DPI 或超大网格的双缓冲更早归还。
            let ms = if p.surf.w as i64 * p.surf.h as i64 > 2_000_000 { 3_000 } else { 10_000 };
            self.switcher_cache = Some(p);
            self.timer(T_SWITCH_OLD, ms);
        }
    }

    fn hold_chrome(&mut self, game: isize) {
        let changed = self.dock.panel_game != game;
        if changed {
            self.dock.panel_game = game;
            self.dock.dirty = true;
            self.bar.dirty = true;
        }
        if !self.pop.as_ref().is_some_and(|p| p.quiet) && (changed || (game != 0 && self.pop.is_some())) {
            self.sync_quiet_watch();
        }
    }

    pub fn close_pop(&mut self) { self.close_pop_ex(true); }
    pub(crate) fn close_pop_ex(&mut self, restore_fg: bool) {
        self.tray_hover(crate::bar::TrayFrom::Pop, None);
        if self.cfg.float_islands { self.bar.dirty = true; }
        self.tray_menu = None;
        self.untimer(T_TRAY_MENU);
        self.untimer(T_APPS_TIP);
        self.cancel_menu_sub();
        self.pop_fx();
        let Some(p) = self.pop.take() else { return };
        if self.bar.plugin_drag.as_ref().is_some_and(|d| d.cap == p.surf.hwnd) { self.cancel_plugin_drag(); }
        if self.haul.as_ref().is_some_and(|d| d.owner == p.surf.hwnd.0 as isize) { self.haul_cancel(); }
        self.hold_chrome(0);
        crate::media::want_preview(self.any_preview_open(), self.ctl);
        if matches!(p.kind, Kind::Switcher) { self.switcher_clear_state(); }
        if p.quiet { self.sync_quiet_watch(); }
        if p.apps_drag.is_some() { unsafe { let _ = ReleaseCapture(); } }
        // 面板用过的内存过几秒还给系统（见 T_TRIM）
        self.timer(T_TRIM, 5000);
        if matches!(p.kind, Kind::Control | Kind::Monitor) { crate::monitor::stop(); }
        let (apps, front) = (matches!(p.kind, Kind::Apps), unsafe { GetForegroundWindow() } == p.surf.hwnd);
        let was_menu = matches!(p.kind, Kind::Menu(_));
        if let Kind::Panel(id) = &p.kind { self.plugins.hide(id); self.untimer(T_PANEL); self.panel_forget(); let isle = self.live_pics(); self.icons.drop_pics(self.prefs.is_some(), &isle); }
        // 焦点还给原来的应用
        // 菜单里的操作针对这块屏最前面的窗口，焦点也还给它
        let to = if matches!(p.kind, Kind::Switcher) && tasks::is_window(p.from) && unsafe { IsWindowVisible(tasks::hw(p.from)) }.as_bool() {
            p.from
        } else if matches!(p.kind, Kind::Menu(_)) && self.front() != 0 {
            self.front()
        } else if self.is_prefs(p.from) && unsafe { IsWindowVisible(tasks::hw(p.from)) }.as_bool() {
            p.from
        } else {
            self.fg
        };
        if restore_fg && front && to != 0 && !cfg!(feature = "shot") { unsafe { let _ = SetForegroundWindow(tasks::hw(to)); } }
        // 正在处理右键菜单时 sub 里换进来的是面板，不能动
        if !matches!(p.kind, Kind::Menu(_)) { self.sub = None; self.note_open.clear(); }
        if matches!(p.kind, Kind::Switcher) {
            self.stash_switcher(p);
        } else {
            let preview = matches!(p.kind, Kind::Preview(_));
            drop(p);
            // 预览退出时已解绑系统缩略图，让驱动归还临时画面，保留绘图设备。
            if preview { self.g.relax(); }
        }
        if apps && !matches!(self.sub, Some(Popup { kind: Kind::Apps, .. })) {
            *self.apps_geo.borrow_mut() = Default::default();
            self.icons.apps_close();
            self.seek_close();
            self.sync_dock();
        }
        if !self.bar.cursor_over() { self.bar.mouse = false; }
        if was_menu {
            self.home(|a| a.rearm_island_leave());
        }
        self.bar.dirty = true;
        self.dock.dirty = true;
    }

    pub fn open_control(&mut self, at: At) {
        self.info_async();
        self.toggle(Kind::Control, at);
        // 打开期间占用率每秒更新
        if self.cfg.ctl_on("stats") && matches!(self.pop, Some(Popup { kind: Kind::Control, .. })) { crate::monitor::start(self.ctl, false); }
    }
    pub fn open_by_code(&mut self, k: usize) {
        let w = (self.screen.right - self.screen.left) as f32 / self.scale;
        // 对应模块没显示时靠屏幕右侧弹出
        let rt = |r: R| At::BelowRight(if r.w > 0.0 { r.x + r.w } else { w - 8.0 });
        match k {
            1 => { let a = rt(self.bar.rect(&Hit::Control)); self.open_control(a) }
            2 => {
                let a = rt(self.bar.rect(&Hit::Clock));
                self.toggle(Kind::Clock, a);
            }
            3 => {
                let a = match self.dock.items.iter().position(|i| i.k == K::Apps).filter(|_| self.cfg.dock_on()) { Some(i) => self.above(i), None if self.bar.rect(&Hit::Start).w > 0.0 => self.start_at(), None => At::Above(w / 2.0, self.floor(false) + 6.0) };
                self.toggle(Kind::Apps, a)
            }
            4 => self.toggle(Kind::Settings, At::Center),
            10 => self.open_monitor(At::BelowRight(w - 8.0)),
            5 => self.toggle(Kind::Tray, At::BelowRight(w - 300.0)),
            6 => { let m = self.system_menu(); self.toggle(Kind::Menu(m), At::Below(8.0)) }
            7 | 8 => {
                let Some(i) = self.dock.items.iter().position(|i| i.k == K::App && !i.wins.is_empty()) else { return };
                let a = self.above(i);
                let kind = if k == 7 { Kind::Menu(self.dock_menu(i)) } else { Kind::Preview(self.dock.items[i].key.clone()) };
                self.toggle(kind, a);
            }
            9 => self.open_notes(),
            99 => self.dump(),
            // 开发版测试钩子：锁屏时指定「前台窗口」
            _ if cfg!(debug_assertions) && k > 1000 => { self.fg = k as isize; self.draw_bars(); }
            100 => self.on_pop(|a| if matches!(a.pop, Some(Popup { kind: Kind::Control, .. })) { a.info_async() }),
            _ => {}
        }
    }

    /// 诊断信息（--open dump），只写到本机配置目录
    fn dump(&mut self) {
        let s = self.scale;
        let mut o = format!("fg={} full={} net={:?} allowed={} notes={}\n", self.fg, self.full, self.st.net, notify::allowed(), notify::LIST.lock().unwrap().len());
        for (r, h) in &self.bar.hits { o += &format!("bar {} {} {h:?}\n", ((r.x + r.w / 2.0) * s) as i32, (self.cfg.bar_total() * s / 2.0) as i32); }
        for (i, it) in self.dock.items.iter().enumerate() {
            o += &format!("dock {} {} {} wins={:?} pinned={}\n", self.dock.surf.x + (self.dock.center(i) * s) as i32, self.screen.bottom - (32.0 * s) as i32, it.name, it.wins, it.pinned);
        }
        if let Some(p) = &self.pop { for (r, a) in &p.hits { o += &format!("pop {} {} {a:?}\n", p.surf.x + ((r.x + r.w / 2.0) * s) as i32, p.surf.y + ((r.y + r.h / 2.0) * s) as i32); } }
        o += &format!("tasks {:?}\n", tray::TASKS.lock().unwrap());
        for i in tray::ICONS.lock().unwrap().iter() { o += &format!("tray {} seat={} pid={} hwnd={} uid={} cb={:#x} v={} hidden={} px={}\n", i.exe, i.seat.n, i.seat.pid, i.hwnd, i.uid, i.cbmsg, i.version, i.hidden, i.px.is_some()); }
        self.each(|a| {
            let live: Vec<_> = a.dock.items.iter().filter(|i| !i.wins.is_empty()).map(|i| (i.name.clone(), i.wins.len())).collect();
            o += &format!("screen {} {:?} x{} bar={} dock={} full={} work={:?} wins={live:?}\n", a.id, a.screen, a.scale, a.cfg.bar_on(), a.cfg.dock_on(), a.full, crate::view::work_of(a.mon));
        });
        let _ = std::fs::write(config::dir().join("dump.txt"), o);
    }

    /// 解析通知对应的桌面程序路径：优先直接取路径或 AppsFolder 目标，其次从已匹配窗口/托盘反查（排除 UWP 宿主）
    pub(crate) fn note_exe(&self, aumid: &str) -> Option<String> {
        tasks::aumid_exe(aumid).or_else(|| self.note_exe_from_live(aumid))
    }
    fn note_exe_from_live(&self, aumid: &str) -> Option<String> {
        if aumid.is_empty() { return None; }
        let real_exe = |e: &str| (!e.is_empty() && !e.to_ascii_lowercase().ends_with("\\applicationframehost.exe")).then(|| e.to_string());
        self.wins.iter().find(|w| w.aumid.eq_ignore_ascii_case(aumid)).and_then(|w| real_exe(&w.exe))
            .or_else(|| tray::ICONS.lock().unwrap().iter().find(|i| i.aumid.eq_ignore_ascii_case(aumid)).and_then(|i| real_exe(&i.exe)))
    }
    fn note_matches_exe(&self, n: &Note, exe: &str) -> bool {
        if exe.is_empty() || n.aumid.is_empty() || n.plug().is_some() { return false; }
        if n.aumid.eq_ignore_ascii_case(exe) { return true; }
        if n.is_qq() && n.matches_icon(exe, "") { return true; }
        self.note_exe(&n.aumid).is_some_and(|e| e.eq_ignore_ascii_case(exe))
    }
    fn remember_note_open(&mut self, who: &Who) {
        if who.exe.is_empty() { return; }
        let now = Instant::now();
        self.note_opened.retain(|(w, t)| !who.same(&w.exe, w.pid) && now.saturating_duration_since(*t).as_millis() < NOTE_OPEN_GRACE_MS);
        self.note_opened.push((who.clone(), now));
    }
    /// 主人正用着它。开着几份的要是同一份：用着这个微信时，另一个来了消息照样提醒
    fn is_fg_exe(&self, who: &Who) -> bool {
        let on = |h: isize| self.wins.iter().any(|w| w.hwnd == h && who.same(&w.exe, taskbar::pid_of(tasks::hw(h))));
        if on(self.fg) { return true; }
        if cfg!(feature = "shot") { return false; }
        let f = unsafe { GetForegroundWindow() };
        if f.0.is_null() { return false; }
        if on(f.0 as isize) { return true; }
        let pid = taskbar::pid_of(f);
        pid != 0 && pid != std::process::id() && tasks::exe_of(pid).is_some_and(|e| who.same(&e, pid))
    }
    /// 同一应用正显示着或刚收到过真实系统通知，则不必再用「有新消息」重复提醒
    fn has_recent_sys_note(&self, exe: &str) -> bool {
        if matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if n.is_system() && self.note_matches_exe(n, exe)) {
            return true;
        }
        let fresh: Vec<Note> = notify::FRESH.lock().unwrap().iter().filter(|n| n.is_system()).cloned().collect();
        if fresh.iter().any(|n| self.note_matches_exe(n, exe)) { return true; }
        let now_ft = notify::now_filetime();
        let recent: Vec<Note> = notify::LIST.lock().unwrap().iter().filter(|n| is_recent_system_note(n, now_ft)).cloned().collect();
        recent.iter().any(|n| self.note_matches_exe(n, exe))
    }
    /// 该应用此刻是否在屏幕上挂着自己的贴边浮动消息弹窗（QQ、微信、飞书、Telegram 等自绘通知卡）
    pub fn has_own_popup(&self, who: &Who) -> bool {
        let exclude: Vec<isize> = self.wins.iter().map(|w| w.hwnd).collect();
        tasks::has_floating_popup(who, &exclude)
    }
    /// 真实系统通知到达时，清掉同一应用代记的「有新消息」（含正在显示的通用横幅与待落定队列），避免重复提醒或双卡片
    pub fn dedup_local_notes(&mut self) {
        let fresh_sys: Vec<Note> = notify::FRESH.lock().unwrap().iter().filter(|n| n.is_system()).cloned().collect();
        if fresh_sys.is_empty() { return; }
        let mut seen_aumids: Vec<String> = vec![];
        for n in fresh_sys {
            let aumid = &n.aumid;
            if seen_aumids.iter().any(|a| a.eq_ignore_ascii_case(aumid)) { continue; }
            seen_aumids.push(aumid.clone());
            // 系统通知只说是哪个应用，不说是哪个进程：开着几份的一起清
            let Some(who) = self.note_exe(aumid).or_else(|| {
                if !n.is_qq() { return None; }
                self.wins.iter().find(|w| n.matches_icon(&w.exe, "")).map(|w| w.exe.clone())
                    .or_else(|| tray::ICONS.lock().unwrap().iter().find(|i| n.matches_icon(&i.exe, "")).map(|i| i.exe.clone()))
            }).map(|exe| Who { exe, pid: 0 }) else { continue };
            self.pending_alerts.retain(|(p, _)| !who.same(&p.exe, p.pid));
            notify::seen(&who);
            if matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if n.is_local() && n.aumid.eq_ignore_ascii_case(&who.exe)) {
                self.toast = None;
                self.untimer(T_TOAST);
            }
        }
    }
    /// 点击通知：有协议链接走链接；有 launch 参数交给应用激活器直达对应页面；
    /// 否则优先切到该应用已运行的窗口或唤醒托盘图标，避免后台单实例应用冷启动二次拉起失败触发任务栏闪烁
    fn open_note(&mut self, id: u32, m: String, pid: u32) {
        self.leave = self.sub.is_some();
        if tasks::is_notify_icon_aumid(&m) {
            if notify::prepare_tray_open(id, &m, pid, self.mon) { return; }
            // 监听线程不可用时仍可切到现有窗口，但不能从过期缓存启动程序。
            return self.finish_open_note(id, m, pid, None, None);
        }
        let exe = tasks::aumid_exe(&m);
        self.finish_open_note(id, m, pid, exe, notify::open_action_now(id));
    }

    pub(crate) fn finish_open_note(&mut self, id: u32, m: String, pid: u32, resolved: Option<String>, go: Option<notify::Open>) {
        let note_info = notify::LIST.lock().unwrap().iter().find(|n| n.id == id).map(|n| (n.app.clone(), n.title.clone(), n.body.clone()));
        let pwa = is_pwa_aumid(&m);
        let synthetic = tasks::is_notify_icon_aumid(&m);
        let exe = resolved.clone().or_else(|| self.note_exe_from_live(&m));
        let who = Who { exe: exe.clone().unwrap_or_default(), pid };
        let hint = note_info.as_ref().map(|(a, t, b)| (a.as_str(), t.as_str(), b.as_str()));
        // 先选窗再清 flash，多窗口应用可以优先切到正在闪烁或标题最匹配的那一扇
        let pick = |v: &[tasks::Win]| pick_note_window(v, &self.flash, &self.mru, &m, exe.as_deref(), hint);
        let Some((win_hit, tray_hit)) = note_targets(&self.wins, &who, &m, pick) else { return };
        if synthetic && resolved.is_none() && win_hit.is_none() && tray_hit.is_none()
            && !matches!(go, Some(notify::Open::Protocol(_) | notify::Open::Launch(_))) { return; }
        let exe_cmp = (!pwa).then_some(exe.as_deref()).flatten().map(str::to_string);
        let m_cmp = m.clone();
        let same_app = |n: &Note| {
            if n.aumid.is_empty() || n.plug().is_some() { return false; }
            // 同一个程序另一份的提醒不动
            if n.is_local() && !who.same(&n.aumid, n.pid) { return false; }
            if !m_cmp.is_empty() && n.aumid.eq_ignore_ascii_case(&m_cmp) { return true; }
            if is_pwa_aumid(&n.aumid) { return false; }
            let resolve = if synthetic { tasks::cached_aumid_exe } else { tasks::aumid_exe };
            exe_cmp.as_deref().is_some_and(|e| n.aumid.eq_ignore_ascii_case(e) || resolve(&n.aumid).is_some_and(|ne| ne.eq_ignore_ascii_case(e)))
        };
        // 人已经过去了：这个应用（含系统通知与闪烁代记）排着队的、正显示着的横幅和红点一起收掉
        notify::opened_match(same_app);
        self.remove_notices(same_app);
        if exe.is_some() {
            self.pending_alerts.retain(|(p, _)| !who.same(&p.exe, p.pid));
            if !pwa { notify::seen(&who); }
            self.remember_note_open(&who);
        }
        if matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if same_app(n)) {
            self.toast = None;
            self.untimer(T_TOAST);
        }
        self.flash.retain(|h| {
            !self.wins.iter().any(|w| {
                w.hwnd == *h
                    && ((!m.is_empty() && !m.contains(":\\") && w.aumid.eq_ignore_ascii_case(&m))
                        || (!pwa && exe.is_some() && !is_pwa_aumid(&w.aumid) && who.same(&w.exe, taskbar::pid_of(tasks::hw(*h)))))
            })
        });
        match go {
            Some(notify::Open::Protocol(u)) => {
                notify::dismiss_ui(id);
                return notify::follow(id, u, m, win_hit, tray_hit);
            }
            Some(notify::Open::Launch(args)) if !m.is_empty() => {
                notify::dismiss_ui(id);
                return notify::activate_launch(id, m, args, win_hit, tray_hit);
            }
            Some(notify::Open::Tag(tag)) if !m.is_empty() && (win_hit.is_some() || tray_hit.is_some()) => {
                notify::dismiss_ui(id);
                return notify::activate_tag(id, m, tag, exe, win_hit, tray_hit);
            }
            _ => {}
        }
        // 冷启动只用本次查到的路径，等后台确认文件存在且 Shell 接受了请求后再移除通知。
        if synthetic && win_hit.is_none() && tray_hit.is_none() {
            if let Some(path) = resolved { tasks::launch_tray_exe(&path, id); }
            return;
        }
        notify::send(notify::Cmd::Remove(id));
        if m.is_empty() { return; }
        if let Some(h) = win_hit { return self.win_show(h); }
        match tray_hit {
            Some((h, u)) => self.tray_click(h, u, 0),
            None => tasks::launch(&notify::target(&m), ""),
        }
    }
    /// 应用用闪烁提醒有新消息：短暂合并去抖后落定，给同刻到达的系统通知或应用自绘弹窗留出时间
    pub fn alert(&mut self, who: Who) {
        if !self.cfg.tray_notes || who.exe.is_empty() || self.is_fg_exe(&who) { return; }
        if recently_opened(&self.note_opened, &who, Instant::now()) || self.has_recent_sys_note(&who.exe) { return; }
        if cfg!(feature = "shot") { return self.commit_alert(&who); }
        if !self.pending_alerts.iter().any(|(p, _)| who.same(&p.exe, p.pid)) {
            self.pending_alerts.push((who, Instant::now()));
        }
        notify::poll();
        let wait = self.pending_alerts.iter().map(|(_, t)| ALERT_DEFER_MS.saturating_sub(t.elapsed().as_millis())).min().unwrap_or(ALERT_DEFER_MS);
        self.timer(T_ALERT, (wait as u32).max(16));
    }
    pub fn flush_alerts(&mut self) {
        let now = Instant::now();
        let mut ready = vec![];
        let mut keep = vec![];
        for (who, at) in std::mem::take(&mut self.pending_alerts) {
            if now.saturating_duration_since(at).as_millis() >= ALERT_DEFER_MS { ready.push(who); } else { keep.push((who, at)); }
        }
        self.pending_alerts = keep;
        if let Some(wait) = self.pending_alerts.iter().map(|(_, t)| ALERT_DEFER_MS.saturating_sub(now.saturating_duration_since(*t).as_millis())).min() {
            self.timer(T_ALERT, (wait as u32).max(16));
        } else {
            self.untimer(T_ALERT);
        }
        for who in ready { self.commit_alert(&who); }
    }
    pub fn chat_previews(&mut self) {
        for msg in notify::preview::drain() {
            let who = &msg.who;
            if self.is_fg_exe(who) || self.has_recent_sys_note(&who.exe) || recently_opened(&self.note_opened, who, Instant::now()) { continue; }
            self.pending_alerts.retain(|(p, _)| !who.same(&p.exe, p.pid));
            if matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if n.is_local() && !n.is_preview() && who.same(&n.aumid, n.pid)) {
                self.toast = None;
                self.untimer(T_TOAST);
            }
            let name = self.chat_name(who);
            notify::put_local(&name, who, true, Some((msg.title, msg.body)));
        }
    }
    /// 优先使用本地化名称或带编号的托盘名称。
    fn chat_name(&self, who: &Who) -> String {
        let exe = who.exe.as_str();
        who.notification_label().or_else(|| self.wins.iter().find(|w| w.exe.eq_ignore_ascii_case(exe)).map(|w| self.name_of(w)))
            .or_else(|| tray::ICONS.lock().unwrap().iter().find(|i| i.exe.eq_ignore_ascii_case(exe)).map(|i| i.name()))
            .unwrap_or_else(|| std::path::Path::new(exe).file_stem().unwrap_or_default().to_string_lossy().into())
    }
    fn commit_alert(&mut self, who: &Who) {
        let exe = who.exe.as_str();
        if !self.cfg.tray_notes || exe.is_empty() || self.is_fg_exe(who) { return; }
        if recently_opened(&self.note_opened, who, Instant::now()) || self.has_recent_sys_note(exe) { return; }
        let banner = !self.has_own_popup(who);
        notify::local(&self.chat_name(who), who, banner);
    }

    // ---------- 横幅 ----------

    pub fn next_toast(&mut self) {
        if self.away() { return self.home(|a| a.next_toast()); }
        let queue = self.island_queue();
        if self.toast.is_some() || !queue && self.island.as_ref().is_some_and(|i| i.busy()) && self.feat_note() { return; }
        // 插件的提醒单独排队，与「用 Dock 样式显示通知」无关。勿扰时不弹；全屏时留着，退出后再弹
        if self.cfg.dnd { self.plugins.hush(); }
        while let Some(n) = (!self.full).then(|| self.plugins.say()).flatten() {
            self.show_note(n);
            if !queue || self.toast.is_some() { return; }
        }
        if self.cfg.dnd || self.full { notify::FRESH.lock().unwrap().clear(); return; }
        loop {
            let n = {
                let mut f = notify::FRESH.lock().unwrap();
                f.retain(|n| banner_enabled(n, &self.cfg));
                if f.is_empty() { return; }
                // 同一批的系统通知按新到旧排列，入岛前按到达顺序处理。
                let next = if queue { f.iter().enumerate().min_by_key(|(_,n)|n.time).unwrap().0 } else { 0 };
                f.remove(next)
            };
            if self.cfg.mutes.iter().any(|m| m == crate::center::group_key(&n)) { continue; }
            // 原应用的横幅还在时，只在灵动岛展示已识别的正文，避免在角落再叠一张卡片。
            if n.is_local() && !(n.is_preview() && self.island.is_some() && self.feat_note()) && self.has_own_popup(&n.sender()) { continue; }
            self.show_note(n);
            if !queue || self.toast.is_some() { return; }
        }
    }
    fn show_note(&mut self, n: Note) {
        // 弹过的留给灵动岛的通知页回看，不管是弹在岛上还是横幅
        if self.island.is_some() { notify::remember(&n); }
        let interactive=n.plug().is_some_and(|id|self.plugins.showing_notice(id));
        if !interactive && self.isle_note(&n) { return; }
        self.open(Kind::Toast(n), At::Corner(self.cfg.toast_pos));
        self.timer(T_TOAST, (self.cfg.toast_secs * 1000.0) as u32);
    }
    /// 没有应用图标时画的符号
    pub fn note_icon(&self, n: &Note) -> u32 { n.plug().and_then(|id| self.plugins.list.iter().find(|p| p.id == id)).map(|p| p.say_icon).filter(|c| *c != 0).unwrap_or(if crate::update::own_note(n.id) { 0xE896 } else { 0xEA8F }) }
    pub fn draw_toast(&mut self) {
        if self.away() { return self.home(|a| a.draw_toast()); }
        let Some(mut p) = self.toast.take() else { return };
        p.stale = false;
        self.render(&mut p);
        self.toast = Some(p);
    }
    /// 面板的内容变了：下一帧再画。鼠标一秒能报上千次，每次都画会越拖越落后
    pub fn pop_soon(&mut self) { if let Some(p) = &mut self.pop { (p.stale, p.bit, p.hover_only) = (true, false, false); } }
    /// 拖 Dock 尺寸的滑块：设置窗口里变的只有这一行
    fn row_soon(&mut self, key: &str) {
        let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Settings) && (!p.stale || p.bit)) else { return self.pop_soon() };
        let Some(r) = p.hits.iter().find(|h| matches!(h.1, Act::Slide(k) if k == key)).map(|h| h.0) else { return self.pop_soon() };
        // 左边的名称、右边的数字都在同一行
        self.glide.mark(R::new(0.0, r.y - 12.0, p.surf.w as f32 / p.surf.scale, r.h + 24.0));
        (p.stale, p.bit, p.hover_only) = (true, true, false);
    }
    /// 点下去之前，把等着的那一次先画了：点到的要是眼前的内容
    pub fn pop_now(&mut self) { if self.pop.as_ref().is_some_and(|p| p.stale) { self.draw_pop(); } }
    /// 有东西在动的面板各走一帧
    pub fn pops_frame(&mut self) {
        self.each(|a| {
            if a.pop.as_ref().is_some_and(|p| p.restless()) { a.pop_frame(); }
            if a.sub.as_ref().is_some_and(|p| p.restless()) {
                std::mem::swap(&mut a.pop, &mut a.sub);
                a.pop_frame();
                std::mem::swap(&mut a.pop, &mut a.sub);
            }
        });
    }
    fn pop_frame(&mut self) {
        if self.pop.as_ref().is_some_and(|p| p.uneasy()) {
            let folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
            if let Some(p) = self.pop.as_mut().filter(|p| !matches!(p.kind, Kind::Settings)) {
                if folder { p.folder_scroll = p.go.wheel_step(p.folder_scroll, p.folder_max); } else { p.scroll = p.go.wheel_step(p.scroll, p.max); }
                if let Some(mix) = &p.mixer { mix.step(p.go.still.get()); }
            }
            // 一排一排滚的窗口切换器：整张重画
            if matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) { *self.switcher.dirty_rects.borrow_mut() = None; }
            self.draw_pop();
            // 鼠标换了格子：气泡要按刚画好的位置找。还在动的时候先不找
            if self.pop.as_ref().is_some_and(|p| matches!(p.kind, Kind::Apps) && !p.go.moving()) { self.sync_apps_tip(); }
        }
        // 级联的子菜单
        let Some(c) = self.pop.as_mut().and_then(|p| if p.child.as_deref().is_some_and(|c| c.restless()) { p.child.take() } else { None }) else { return };
        let host = self.pop.replace(*c);
        self.pop_frame();
        let c = self.pop.take();
        self.pop = host;
        if let Some(p) = &mut self.pop { p.child = c.map(Box::new); }
    }
    /// 平滑滚到 to（文件夹开着时滚文件夹里的）
    pub fn pop_roll(&mut self, to: f32) {
        let folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
        let Some(p) = &mut self.pop else { return };
        let (now, max) = if folder { (p.folder_scroll, p.folder_max) } else { (p.scroll, p.max) };
        p.go.wheel_to(now, to.clamp(0.0, max));
        p.stale = true;
    }
    pub fn draw_pop(&mut self) {
        self.seek_watch();
        let Some(mut p) = self.pop.take() else { return };
        p.stale = false;
        self.render(&mut p);
        self.pop = Some(p);
        self.sync_tray_tip(crate::bar::TrayFrom::Pop);
        if let Some(p) = &self.pop { self.ime_follow(p); }
        if self.switcher.draw_failed.take() && matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) {
            self.switcher_handle_draw_failed();
            return;
        }
        self.shimmer_tick();
    }

    pub fn draw_prefs(&mut self) {
        let Some(mut p) = self.prefs.take() else { return };
        p.stale = false;
        self.render(&mut p);
        self.prefs = Some(p);
        if let Some(p) = &self.prefs { self.ime_follow(p); }
        self.shimmer_tick();
    }
    /// 设置页里的图片有变化：正在逐帧重画时并进下一帧，不在一帧里画好几遍；否则也只重画页面那一块
    pub fn prefs_soon(&mut self) {
        let Some(p) = self.prefs.as_mut().filter(|p| !p.min) else { return };
        self.glide.rolls();
        if !p.stale { p.bit = true; }
        p.hover_only = false;
        p.stale = true;
    }
    /// 商店里有图片正在加载或淡入时每秒 30 帧，都好了就停
    fn shimmer_tick(&mut self) { if self.shimmer.take() { self.timer(T_SHOP, 33); } if self.loading.take() { self.timer(T_LOAD, 33); } }
    /// m 不是当前这块屏时，它的整块范围和去掉占位后的范围，换算成当前屏的坐标；屏拔掉了也是 None
    pub(crate) fn other(&self, m: isize) -> Option<(R, R)> {
        if m == 0 || m == self.mon { return None; }
        let (s, l, t) = (self.scale, self.screen.left, self.screen.top);
        let to = |r: RECT| R::new((r.left - l) as f32 / s, (r.top - t) as f32 / s, (r.right - r.left) as f32 / s, (r.bottom - r.top) as f32 / s);
        crate::view::area_of(m).map(|(a, b)| (to(a), to(b)))
    }
    /// 九宫格应用面板的可用逻辑边界 (left, top, right, bottom)，扣除常显的侧边/底部 Dock 与顶栏
    pub(crate) fn apps_bounds(&self) -> (f32, f32, f32, f32) {
        let (sw, sh) = ((self.screen.right - self.screen.left) as f32 / self.scale, (self.screen.bottom - self.screen.top) as f32 / self.scale);
        let gap = 6.0;
        let c = &self.cfg;
        let side = |pos: u8| if c.dock_on() && c.dock_pos == pos && !c.autohide { self.dock.reserve(c) } else { 0.0 };
        let (l, r) = (side(1) + gap, sw - side(2) - gap);
        let t = self.ceiling(true) + gap;
        let b = sh - self.floor(true) - gap;
        (l, t, r, b)
    }
    /// 圆角：没有指定时，液态玻璃更圆；设置是普通窗口
    pub fn pop_rad(&self, k: &Kind) -> f32 {
        let soft = self.pop_look(k).0 == crate::config::LIQUID;
        let own = self.cfg.panel_radius;
        match k {
            Kind::Apps if self.view() == 2 => 0.0,
            Kind::Switcher if crate::switcher::views::View::from_id(self.cfg.switcher_view).full() => 0.0,
            Kind::Apps if self.cfg.apps_radius > 0.0 => self.cfg.apps_radius,
            Kind::Switcher if self.cfg.switcher_radius > 0.0 => self.cfg.switcher_radius,
            Kind::Settings => if soft { 18.0 } else { 11.0 },
            Kind::Menu(_) if own > 0.0 => own.min(14.0),
            Kind::Preview(_) | Kind::Switcher if own > 0.0 => own.min(16.0),
            _ if own > 0.0 => own,
            Kind::Menu(_) => if soft { 13.0 } else { 9.0 },
            Kind::Preview(_) | Kind::Switcher => if soft { 14.0 } else { 11.0 },
            Kind::Notes => if soft { 22.0 } else { 16.0 },
            _ => if soft { 24.0 } else { 16.0 },
        }
    }
    /// 面板材质：(风格, 底色浓度)。应用面板可以单独设置，否则跟随面板，面板再跟随 Dock
    pub fn pop_look(&self, k: &Kind) -> (u8, f32) {
        let c = &self.cfg;
        match k {
            Kind::Apps if c.apps_style > 0 => (c.apps_style - 1, c.apps_alpha),
            Kind::Switcher if c.switcher_style > 0 => (c.switcher_style - 1, c.switcher_alpha),
            // 设置窗口始终使用不透明底色，避免侧栏透出后面的窗口。
            Kind::Settings => (crate::config::SOLID, 1.0),
            _ if c.panel_style > 0 => (c.panel_style - 1, c.panel_alpha),
            _ => self.g.panel(),
        }
    }
    pub fn open_notes(&mut self) {
        notify::send(notify::Cmd::Sync);
        let w = (self.screen.right - self.screen.left) as f32 / self.scale;
        let bell = if self.cfg.bar_on() { self.bar.rect(&Hit::Bell) } else { R::default() };
        self.toggle(Kind::Notes, notes_anchor(self.cfg.notes_pos, w, bell));
    }
    /// 是否点在设置窗口的标题区
    pub fn on_title(&self, x: i32, y: i32) -> bool {
        self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Settings)).is_some_and(|p| { let m = p.surf.to_logical(x, y); p.hits.iter().rfind(|h| h.0.has(m.0, m.1)).is_some_and(|h| matches!(h.1, Act::WinMove)) })
    }

    fn render(&self, p: &mut Popup) {
        if p.min { return; }
        // 消息和定时器仍可更新内容，合并到亮屏后的首帧再画。
        if crate::display_power::off() { p.stale = true; return; }
        p.hover_only = false;
        // 加载中的图标共用一次系统动画检查。
        if matches!(p.kind, Kind::Apps) { self.glide.still.set(!self.fx_ok()); }
        p.go.still.set(self.glide.still.get());
        let mut hits = vec![];
        let mut thumbs = vec![];
        let kind = self.pop_look(&p.kind).0;
        self.g.look.set(kind);
        if matches!(p.kind, Kind::Notes) { p.prepare_notes(&self.g); }
        self.g.dry.set(true);
        #[cfg(feature = "shot")] let lap = std::time::Instant::now();
        if matches!(p.kind, Kind::Apps) { self.prepare_apps(p); }
        if p.drag.is_none() && p.grip.is_none() { if let Some(m) = &mut p.mixer { m.refresh(); } }
        let (w, h, max) = self.content(&self.g, p, &mut hits, &mut thumbs);
        #[cfg(feature = "shot")] crate::shot::lap(0, lap);
        self.g.dry.set(false);
        let s = self.scale;
        let (sw, sh) = ((self.screen.right - self.screen.left) as f32 / s, (self.screen.bottom - self.screen.top) as f32 / s);
        let top = self.ceiling(false);
        // 设置窗口可以拖到别的屏，它的菜单也跟着去：位置和边界都按那块屏算，算完再换回来
        let on = |x: f32, y: f32| self.other(crate::view::mon_at(self.screen.left + (x * s) as i32, self.screen.top + (y * s) as i32));
        let there = match p.at { At::Free(..) => self.other(self.prefs_on), At::Point(x, y) => on(x, y), At::Side(l, r, y) => on((l + r) / 2.0, y), _ => None };
        let (ox, oy, sw, sh, top) = there.map_or((0.0, 0.0, sw, sh, top), |(b, k)| (b.x, b.y, b.w, b.h, k.y - b.y));
        let mut target = h;
        if let Kind::Menu(items) = &p.kind {
            (target, p.max, p.scroll) = menu_view(items, sh, p.scroll, p.sel);
        } else if self.apps_folder_active(p) {
            p.folder_max = max;
            p.folder_scroll = p.folder_scroll.clamp(0.0, max);
        } else {
            p.max = max;
            p.scroll = p.scroll.clamp(0.0, max);
        }
        // 只改变可见轮廓。布局、键盘导航和输入框立即使用新内容。
        let flexible = matches!(p.kind, Kind::Control | Kind::Wifi | Kind::Bluetooth(_) | Kind::Panel(_))
            || matches!(p.kind, Kind::Apps) && self.view() == 6;
        let h = if flexible && !p.surf.heavy() && p.drag.is_none() {
            p.go.panel_height(target)
        } else {
            if p.go.has("#height") { p.go.lose("#height"); }
            target
        };
        let (fw, fh) = (w + 2.0 * M, h + 2.0 * M);
        let at = match p.at { At::Free(x, y) => At::Free(x - ox, y - oy), At::Point(x, y) => At::Point(x - ox, y - oy), At::Side(l, r, y) => At::Side(l - ox, r - ox, y - oy), a => a };
        let clamp_x = |x: f32| x.clamp(-M + 6.0, (sw - fw + M - 6.0).max(-M + 6.0));
        // 顶部横幅和顶栏弹窗都按最终落点避让 Dock。底栏只改变顶栏弹窗的方向。
        let from_top = |x: f32, gap: f32| {
            let y = if self.cfg.dock_on() && self.cfg.dock_pos == 3
                && !covers_dock(self.dock.visible_plate(), self.screen.left, s, clamp_x(x) + M, w) {
                self.cfg.bar_top()
            } else { top };
            (x, y + gap - M)
        };
        let hang = |x: f32, gap: f32| if self.cfg.low() {
            (x, sh - self.cfg.bar_bot() - gap - h - M)
        } else { from_top(x, gap) };
        let switch_view = matches!(p.kind, Kind::Switcher).then(|| crate::switcher::views::View::from_id(self.cfg.switcher_view));
        let full = matches!(p.kind, Kind::Apps) && self.view() == 2
            || switch_view.is_some_and(|v| v.full());
        let spot = matches!(p.kind, Kind::Apps) && self.view() == 6;
        let apps_pos = if matches!(p.kind, Kind::Apps) && !full { self.cfg.apps_pos } else { 0 };
        let apps_box = (apps_pos > 0).then(|| self.apps_bounds());
        let (x, y) = if let Some((l, t, r, b)) = apps_box {
            let idx = apps_pos - 1;
            let vx = match idx % 3 { 0 => l, 1 => (l + r - w) / 2.0, _ => r - w };
            let vy = match idx / 3 { 0 => t, 1 => (t + b - h) / 2.0, _ => b - h };
            (vx - M, vy - M)
        } else {
            match if full { At::Center } else { at } {
                _ if spot => ((sw - fw) / 2.0, sh * 0.20),
                _ if switch_view == Some(crate::switcher::views::View::Sidebar) =>
                    (if self.cfg.switcher_side == 1 { sw - fw } else { 0. }, (sh - fh) / 2.),
                At::Below(x) => hang(x - M, if matches!(p.kind, Kind::Notes) { 6. } else { 4. }),
                At::BelowRight(x) => hang(x - w - M, 6.),
                At::Mid(x) => hang(x - fw / 2.0, 6.),
                At::Beside(y, d, right) => (if right { sw - d - fw + M } else { d - M }, (y - fh / 2.0).min(sh - fh + M - 6.0)),
                At::Corner(0) => from_top(sw - w - 4.0 - M, 6.),
                At::Corner(1) => from_top((sw - fw) / 2.0, 6.),
                At::Corner(2) => from_top(4.0 - M, 6.),
                At::Corner(_) => (sw - w - 4.0 - M, sh - self.floor(true) - fh + M - 4.0),
                At::Under(cx, t) => (cx - fw / 2.0, (t - M).min(sh - fh + M - 6.0)),
                At::Above(cx, b) => (cx - fw / 2.0, sh - b - fh + M),
                // 至少留一截标题栏在屏幕内
                At::Free(x, y) => (x - M, y - M),
                At::Point(x, y) => (if x + w > sw - 6.0 { x - w - M } else { x - M }, if y + h > sh - 6.0 { (y - h - M).max(6.0 - M) } else { y - M }),
                At::Side(pl, pr, py) => cascade_pos(pl, pr, py, w, h, sw, sh),
                At::Center => ((sw - fw) / 2.0, (sh - fh) / 2.0),
                At::Spot => ((sw - fw) / 2.0, (sh * 0.18).round() - M),
            }
        };
        let (x, y) = if let Some((l, t, r, b)) = apps_box {
            (x.clamp(l - M, (r - w - M).max(l - M)), y.clamp(t - M, (b - h - M).max(t - M)))
        } else if matches!(p.at, At::Free(..)) {
            (x.clamp(90.0 - fw, sw - 90.0), y.clamp(top - M, sh - 60.0))
        } else {
            (clamp_x(x), y.max(0.0))
        };
        let y = if matches!(p.kind, Kind::Menu(_)) { y.min((sh - fh).max(0.0)) } else { y };
        let (x, y) = (x + ox, y + oy);
        let was = (p.surf.w, p.surf.h);
        let sw_dirty = if matches!(p.kind, Kind::Switcher) { self.switcher.dirty_rects.borrow_mut().take() } else { None };
        let (dst_x, dst_y, dst_w, dst_h) = (
            self.screen.left + (x * s).round() as i32,
            self.screen.top + (y * s).round() as i32,
            (fw * s).round() as i32,
            (fh * s).round() as i32,
        );
        if !p.surf.shown.get() {
            p.fade.style(&p.kind, p.at, R::new(x, y, fw, fh), &self.cfg.o, full, &p.surf);
            crate::fade::resume(&p.kind, (dst_x, dst_y, dst_w, dst_h), &mut p.fade);
            p.fade.prime();
        }
        // 设置动画期间仍可更新内容，但只有网格上屏，真窗口留在原位等交接。
        if matches!(p.kind, Kind::Settings) && self.prefs_motion.is_some() {
            p.fade.snap();
            p.surf.fx.set((0., 0, 0));
        } else {
            p.surf.fx.set(p.fade.pose(s));
        }
        p.visible_h = dst_h;
        // 展开时只扩容一次，收起时在末帧再缩小，减少位图与交换链重建。
        let dst_h = if h == target { dst_h } else {
            dst_h.max(p.surf.h).max(((target + 2.0 * M) * s).round() as i32)
        };
        let fast_parts = sw_dirty.filter(|v| {
            !v.is_empty()
                && p.surf.shown.get()
                && (p.surf.x, p.surf.y, p.surf.w, p.surf.h) == (dst_x, dst_y, dst_w, dst_h)
        });
        let rad = self.pop_rad(&p.kind);
        let plate = if full { R::new(0.0, 0.0, fw, fh) } else { R::new(M, M, w, h) };
        let mut look = self.pop_look(&p.kind);
        // 铺满时没有边缘，液态玻璃的亮边和折射没有意义。局部重画也要保持相同材质。
        if full && look.0 == crate::config::LIQUID { look.0 = crate::config::FROST; }
        if let Some(parts) = fast_parts {
            hits.clear();
            let all_ok = p.surf.draw_parts(&self.g, &parts, |g, idx, clip| {
                self.switcher.paint_clip.set(Some(clip));
                self.switcher.want_hits.set(idx == 0);
                g.plate(plate, rad, look);
                self.content(g, p, &mut hits, &mut thumbs);
            });
            self.switcher.paint_clip.set(None);
            self.switcher.want_hits.set(true);
            if all_ok {
                self.g.look.set(255);
                p.hits = hits;
                return;
            }
            // 局部重绘任一矩形失败时不发布不完整命中区，直接回落完整重绘路径
            hits.clear();
            thumbs.clear();
        }
        self.switcher.paint_clip.set(None);
        self.switcher.want_hits.set(true);
        p.surf.place(dst_x, dst_y, dst_w, dst_h);
        // 大小变了是一张新的空画布，必须整个画
        let part = self.glide.part.get().filter(|_| matches!(p.kind, Kind::Settings) && was == (p.surf.w, p.surf.h));
        let (blur, op) = (look.0 < crate::config::CLEAR, if look.0 == crate::config::LIQUID { self.g.blur.max(0.75) } else { 1.0 });
        // 通知中心由一张张分离的卡片组成，没有整块底板
        let loose = matches!(p.kind, Kind::Notes);
        let bare = App::fan_loose(&p.kind);
        if !loose { p.surf.glass((blur && !bare).then_some(plate), rad, op); }
        hits.clear();
        thumbs.clear();
        let draw_plate = |g: &Gfx| {
            // 设置是普通窗口，边栏后面不画花样
            let was = g.finish.get();
            if matches!(p.kind, Kind::Settings) { g.finish.set(0); }
            g.plate(plate, rad, look);
            g.finish.set(was);
        };
        let defer_show = matches!(p.kind, Kind::Switcher) && !p.surf.shown.get() && !cfg!(feature = "shot");
        if defer_show {
            let ok = p.surf.draw_hidden(&self.g, 255, |g| {
                if !loose && !bare { draw_plate(g); }
                self.content(g, p, &mut hits, &mut thumbs);
            });
            if !ok {
                if p.surf.direct() {
                    p.sync_core(Some(false));
                    p.surf.layered();
                    return self.render(p);
                }
                self.switcher.open_outcome.set(crate::switcher::OpenOutcome::Failed);
                self.g.look.set(255);
                return;
            }
            if self.switcher_cancelled_pending() {
                self.switcher.open_outcome.set(crate::switcher::OpenOutcome::Cancelled);
                self.g.look.set(255);
                p.hits = hits;
                return;
            }
            if !crate::winkey::alt_still_down() || self.switcher_up_queued(self.switcher.session_id) {
                self.switcher.open_outcome.set(crate::switcher::OpenOutcome::DeferCommit);
                self.g.look.set(255);
                p.hits = hits;
                return;
            }
            p.surf.show(true);
            self.switcher.open_outcome.set(crate::switcher::OpenOutcome::Shown);
        } else if matches!(p.kind, Kind::Switcher) {
            let ok = p.surf.try_draw_in(&self.g, 255, part, |g| {
                #[cfg(feature = "shot")] let lap = std::time::Instant::now();
                if !loose && !bare { draw_plate(g); }
                #[cfg(feature = "shot")] { g.flush(); crate::shot::lap(6, lap); }
                self.content(g, p, &mut hits, &mut thumbs);
            });
            if !ok {
                if p.surf.direct() {
                    p.sync_core(Some(false));
                    p.surf.layered();
                    return self.render(p);
                }
                self.switcher.draw_failed.set(true);
                self.g.look.set(255);
                return;
            }
        } else {
            // 先提交矩阵、卡片玻璃和命中区域，防止首帧先闪现终点再退回起点。
            let first = !p.surf.shown.get() && p.surf.direct();
            let paint = |g: &Gfx| {
                #[cfg(feature = "shot")] let lap = std::time::Instant::now();
                if !loose && !bare { draw_plate(g); }
                #[cfg(feature = "shot")] { g.flush(); crate::shot::lap(6, lap); }
                if h < target { g.clip(Some(plate)); }
                self.content(g, p, &mut hits, &mut thumbs);
                if h < target { g.clip(None); }
            };
            let ok = if first { p.surf.draw_hidden(&self.g, 255, paint) }
                else { p.surf.try_draw_in(&self.g, 255, part, paint) };
            if !ok {
                self.g.look.set(255);
                if p.surf.direct() && !matches!(p.kind, Kind::Settings) {
                    p.sync_core(Some(false));
                    p.surf.layered();
                    p.fade.snap();
                    self.render(p);
                }
                return;
            }
            if h < target {
                hits.retain_mut(|(r, _)| {
                    r.h = r.h.min(M + h - r.y);
                    r.h > 0.0
                });
            }
            p.go.end_panel();
        }
        if loose { let c = self.cards.borrow(); p.surf.glass_cards(if blur { &c } else { &[] }, op); }
        p.fade.presented(&p.surf);
        p.sync_core(Some(!full));
        if !p.surf.shown.get() { p.surf.show(true); }
        self.g.look.set(255);
        p.hits = hits;
        if p.carry.as_ref().is_some_and(|c| c.drawn()) { p.carry = None; self.glide.unmark(); }
        let opacity = (p.surf.fx.get().0 * 255.0) as u8;
        crate::preview::Live::cards(&mut p.thumbs, p.surf.hwnd, &thumbs, s, opacity);
    }

    // ---------- 内容 ----------

    /// 返回 (宽, 高, 最大滚动)
    fn content(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, thumbs: &mut Vec<(isize, R, bool)>) -> (f32, f32, f32) {
        let (mx, my) = p.mouse;
        let (fg, fg2) = (g.fg(), g.fg2());
        let white = rgba(0xFFFFFF, 1.0);
        match &p.kind {
            Kind::Menu(v) => {
                let icon_size = self.cfg.bar_icon;
                let indent = menu_indent(v, icon_size);
                let w = v.iter().map(|i| g.width(&i.text, 13.0, false) + if i.hint.is_empty() { 0.0 } else { g.width(&i.hint, 12.0, false) + 28.0 }).fold(150.0f32, f32::max).min(420.0) + 27.0 + indent;
                if g.dry.get() { return (w, 0.0, 0.0); } // 高度由目标屏幕上的 menu_view 决定
                let h = v.iter().map(Mi::height).sum::<f32>() + 10.0 - p.max;
                let bottom = M + h - 5.0;
                let rail = p.menu_rail();
                if rail.is_some() { g.clip(Some(R::new(M, M + 5.0, w, h - 10.0))); }
                let mut y = M + 5.0 - p.scroll;
                for (k, i) in v.iter().enumerate() {
                    if y >= bottom { break; }
                    let r = R::new(M + 5.0, y, w - if rail.is_some() { 18.0 } else { 10.0 }, i.height());
                    let Some(hit) = menu_hit(r, bottom) else { y += i.height(); continue };
                    if i.kind == 1 {
                        g.fill(R::new(M + 12.0, y + 4.5, w - 24.0, 1.0), 0.0, g.line());
                        y += i.height();
                        continue;
                    }
                    if i.kind == 2 {
                        g.text(&i.text, R::new(r.x + 9.0, y, r.w - 18.0, 25.0), 11.5, true, Al::L, fg2);
                    } else {
                        let on = i.on && (hit.has(mx, my) || p.sel == k + 1 || (p.child.is_some() && p.child_at == Some(hit)));
                        let a = if p.sel > 0 { on as u8 as f32 } else { p.hover_amount(g, r, on) };
                        if a > 0.0 { g.fill(r, g.soft(6.0), crate::gfx::opacity(g.accent, a)); }
                        let c = if i.on || i.kind == 3 { crate::gfx::blend(fg, white, a) } else { rgba(if g.dark { 0xFFFFFF } else { 0 }, 0.30) };
                        if i.icon != 0 {
                            let col = i.color.map_or(c, |k| crate::gfx::blend(rgba(k, 1.), white, a));
                            g.glyph(i.icon, R::new(r.x + 7., y, icon_size, r.h), icon_size - 1., col);
                        } else if i.check { g.glyph(0xE73E, R::new(r.x + 3.0, y, 16.0, 25.0), 11.0, c); }
                        g.text(&i.text, R::new(r.x + indent, y, r.w - indent - 7., 25.0), 13.0, false, Al::L, c);
                        g.text(&i.hint, R::new(r.x + indent, y, r.w - indent - 11., 25.0), 12.0, false, Al::R, crate::gfx::blend(fg2, white, a));
                        if i.on { hits.push((hit, i.act.clone())); }
                    }
                    y += i.height();
                }
                if let Some(line) = self.bar.plugin_drag.as_ref().and_then(|d| d.menu_line()) {
                    g.fill(R::new(M + 7., line - 1., w - 20., 2.), 1., g.accent);
                }
                if let Some(rail) = rail {
                    g.clip(None);
                    rail.draw(g, p, hits, g.fg2());
                }
                (w, h, p.max)
            }
            Kind::Control => self.control(g, p, hits),
            Kind::Clock => self.clock(g, p, hits),
            Kind::Monitor => self.monitor(g, p, hits),
            Kind::Wifi => self.wifi(g, p, hits),
            Kind::Bluetooth(panel) => self.bluetooth(g, p, hits, panel),
            Kind::LaunchSettings(d) => self.launch_settings(g, p, d, hits),
            Kind::Panel(id) => self.panel(g, p, id, hits),
            Kind::Fan(f) => self.fan(g, p, f, hits),
            Kind::Folder(f) => self.dock_folder_preview(g, p, f, hits),
            Kind::Notes => self.notes(g, p, hits),
            Kind::Apps => self.apps(g, p, hits),
            Kind::Settings => self.settings(g, p, hits),
            Kind::Switcher if !g.dry.get() => p.switcher_text.get_or_init(Default::default)
                .paint(g, self.cfg.switcher_view, || self.switcher_content(g, p, hits, thumbs)),
            Kind::Switcher => self.switcher_content(g, p, hits, thumbs),
            Kind::Tray => {
                // 平时只放收起来的图标；编辑时列出全部，点一下切换是否常驻
                let ic = tray::snap(|_| true);
                let (show, rest) = if p.tab == 1 { self.cfg.tray_view(&ic) } else { self.visible_tray(&ic) };
                // 没有顶栏、从 Dock 上打开的：全都列在这里，也就没有常驻不常驻
                let all = self.dock_fill();
                let edit = p.tab == 1 && !all;
                let v: Vec<usize> = if all { [show.clone(), rest].concat() } else if edit { let mut v = [show.clone(), rest].concat(); v.sort(); v } else { rest };
                let drag = (!edit).then(|| self.tray_drag.as_ref().filter(|d| d.on)).flatten();
                let cell = |k: usize| R::new(M + 10.0 + (k % 6) as f32 * 42.0, M + 10.0 + (k / 6) as f32 * 42.0, 40.0, 40.0);
                let mut tip = if edit {
                    t!("tray.pick").to_string()
                } else if let Some(d) = drag {
                    match (d.from, d.drop) {
                        (crate::bar::TrayFrom::Bar, crate::bar::TrayDrop::Pop(_) | crate::bar::TrayDrop::Collapse) => t!("tray.drop.stow"),
                        (crate::bar::TrayFrom::Pop, crate::bar::TrayDrop::Bar(..)) => t!("tray.drop.keep"),
                        (_, crate::bar::TrayDrop::Pop(_) | crate::bar::TrayDrop::Bar(..)) => t!("tray.drop.move"),
                        _ => t!("tray.drop.hint"),
                    }.into()
                } else if v.is_empty() {
                    t!("tray.none").into()
                } else if all {
                    t!("mod.tray").into()
                } else if self.cfg.tray_drag {
                    t!("tray.hint").into()
                } else {
                    t!("tray.title").into()
                };
                // 进出编辑：图标整片淡入
                let grid = R::new(M, M, 6.0 * 42.0 + 20.0, v.len().div_ceil(6) as f32 * 42.0 + 20.0);
                let turn = p.turn(g, if edit { "edit" } else { "" }, grid);
                for (k, &n) in v.iter().enumerate() {
                    let (r, i) = (cell(k), &ic[n]);
                    let on = show.contains(&n);
                    let dim = drag.is_some_and(|d| (d.hwnd, d.uid) == (i.hwnd, i.uid));
                    p.hover(g, r, 9.0, drag.is_none() && r.has(mx, my));
                    if drag.is_none() && r.has(mx, my) { tip = tray::label(i, &ic); }
                    if let Some(b) = self.tray_pic(i) {
                        let n = (self.cfg.bar_icon + 1.0).clamp(16.0, 20.0);
                        g.image(&b, R::new(r.x + (r.w - n) / 2.0, r.y + (r.h - n) / 2.0, n, n), if dim { 0.35 } else if edit { if on { 1.0 } else { 0.45 } } else { self.tray_blink.opacity(i) });
                    }
                    if edit && on { let q = R::new(r.x + 25.0, r.y + 25.0, 13.0, 13.0); g.fill(q, 6.5, g.accent); g.glyph(0xE73E, q, 8.0, rgba(0xFFFFFF, 1.0)); }
                    hits.push((r, if edit { Act::TrayKeep(self.cfg.tray_key(i, &ic), !on) } else { Act::Tray(i.hwnd, i.uid) }));
                }
                if turn < 1.0 { g.unlayer(); }
                // 应用弹菜单、浮窗前会问图标在哪：记下面板里的位置，否则它拿到的是藏起来的系统任务栏，菜单会跑到屏幕另一头
                let s = self.scale;
                *tray::SPOTS.lock().unwrap() = (p.surf.hwnd.0 as isize, if edit { vec![] } else {
                    v.iter().enumerate().map(|(k, &n)| { let r = cell(k); ((ic[n].hwnd, ic[n].uid), RECT { left: (r.x * s) as i32, top: (r.y * s) as i32, right: ((r.x + r.w) * s) as i32, bottom: ((r.y + r.h) * s) as i32 }) }).collect()
                });
                if let Some(d) = drag {
                    if let crate::bar::TrayDrop::Pop(idx) = d.drop {
                        let src = (d.from == crate::bar::TrayFrom::Pop).then(|| v.iter().position(|&n| (ic[n].hwnd, ic[n].uid) == (d.hwnd, d.uid))).flatten();
                        if src != Some(idx) {
                            if v.is_empty() {
                                g.stroke(cell(0).inset(1.0), 9.0, g.accent, 1.6);
                            } else if d.from == crate::bar::TrayFrom::Pop {
                                let c = cell(idx.min(v.len() - 1));
                                let x = if src.is_some_and(|s| idx > s) { c.x + c.w - 1.5 } else { c.x - 1.5 };
                                g.fill(R::new(x, c.y + 5.0, 3.0, 30.0), 1.5, g.accent);
                            } else if idx < v.len() {
                                let c = cell(idx);
                                g.fill(R::new(c.x - 1.5, c.y + 5.0, 3.0, 30.0), 1.5, g.accent);
                            } else {
                                let c = cell(v.len() - 1);
                                g.fill(R::new(c.x + c.w - 1.5, c.y + 5.0, 3.0, 30.0), 1.5, g.accent);
                            }
                        }
                    }
                }
                let h = 14.0 + v.len().max(1).div_ceil(6) as f32 * 42.0;
                let w = 18.0 + 6.0 * 42.0;
                g.text(&tip, R::new(M + 14.0, M + h, w - if all { 28.0 } else { 100.0 }, 26.0), 11.5, false, Al::L, fg2);
                if all { return (w, h + 36.0, 0.0); }
                let b = R::new(M + w - 82.0, M + h, 72.0, 26.0);
                g.fill(b, 13.0, crate::gfx::blend(g.track(), g.hover(), p.hover_amount(g, b, b.has(mx, my))));
                g.text(if edit { t!("tray.done") } else { t!("tray.edit") }, b, 11.5, false, Al::C, g.fg());
                hits.push((b, Act::TrayEdit));
                (w, h + 36.0, 0.0)
            }
            Kind::Preview(key) => {
                let v: Vec<_> = self.wins.iter().filter(|w| w.key == *key && !w.away).take(6).collect();
                let mut cards = Vec::with_capacity(v.len());
                for w in &v {
                    let iconic = unsafe { IsIconic(tasks::hw(w.hwnd)) }.as_bool();
                    let cached = if iconic { tasks::shot_size(w.hwnd) } else { None };
                    let aspect = cached.map(|(pw, ph)| pw as f32 / ph as f32)
                        .or_else(|| tasks::window_aspect(w.hwnd, iconic));
                    let (tw, th) = preview_slot(aspect);
                    cards.push((w, iconic, aspect, tw, th));
                }
                if !g.dry.get() {
                    p.preview_bitmaps.borrow_mut().retain(|h, _| cards.iter().any(|c| c.1 && c.0.hwnd == *h));
                }
                let row_th = if cards.is_empty() { 112.0 } else { cards.iter().map(|c| c.4).fold(PREV_TH_MIN, f32::max) };
                let row_media: Vec<Option<bool>> = cards.iter().map(|c| crate::media::for_win(&c.0.exe, &c.0.aumid)).collect();
                let has_media = row_media.iter().any(Option::is_some);
                let ch = PREV_HEAD + row_th + PREV_PAD + if has_media { PREV_MEDIA } else { 0.0 };
                let liquid = self.pop_look(&p.kind).0 == crate::config::LIQUID;
                let (rad_card, rad_img) = if liquid { (9.0, 6.0) } else { (7.0, 5.0) };
                let edge = if g.dark { rgba(0xFFFFFF, 0.14) } else { rgba(0, 0.10) };
                let app_icon = (!g.dry.get()).then(|| {
                    flat(&self.dock.items).chain(&self.dock.others).find(|i| i.key == *key).and_then(|it| {
                        let target = if it.icon.is_empty() { &it.target } else { &it.icon };
                        self.icons.get(&it.icon_key(), target, it.wins.first().copied().unwrap_or(0), 64)
                    })
                }).flatten();
                let available = (self.screen.right-self.screen.left) as f32 / self.scale - 2. * (M+PREV_OUT);
                let (mut x, mut y, mut widest) = (M + PREV_OUT, M + PREV_OUT, 0.0_f32);
                for (k, (w, iconic, aspect, tw, _)) in cards.into_iter().enumerate() {
                    if k > 0 { x += PREV_GAP; }
                    let cw = tw + 2.0 * PREV_PAD;
                    if k > 0 && x + cw > M + PREV_OUT + available {
                        x = M + PREV_OUT;
                        y += ch + PREV_GAP;
                    }
                    widest = widest.max(x + cw);
                    let r = R::new(x, y, cw, ch);
                    let hv = r.has(mx, my);
                    let shown = p.hover(g, r, rad_card, hv);
                    let (icon, title, c) = preview_header(r, app_icon.is_some());
                    if let Some(ic) = &app_icon { g.image(ic, icon, 1.0); }
                    g.text(&w.title, title, 12.0, false, Al::L, fg);
                    hits.push((r, Act::Activate(w.hwnd)));
                    let hot = p.hover_amount(g, c, c.has(mx, my));
                    if shown > 0.0 {
                        g.fill(c, g.soft(5.0), crate::gfx::opacity(crate::gfx::blend(g.hover(), rgba(0xC42B1C, 1.0), hot), shown));
                        g.glyph(0xE711, c, 11.0, crate::gfx::opacity(crate::gfx::blend(fg, white, hot), shown));
                    }
                    hits.push((c, Act::CloseWin(w.hwnd)));
                    let t = R::new(r.x + PREV_PAD, r.y + PREV_HEAD, tw, row_th);
                    let draw_fallback = |slot: R| {
                        g.fill(slot, rad_img, g.card());
                        g.stroke(slot.inset(0.4), rad_img, edge, 0.8);
                        if let Some(ic) = &app_icon {
                            let sz = 32.0;
                            g.image(ic, R::new(slot.x + (slot.w - sz) / 2.0, slot.y + (slot.h - sz - 20.0) / 2.0, sz, sz), 0.92);
                            g.text(t!("preview.minimized"), R::new(slot.x + 4.0, slot.y + (slot.h + sz - 12.0) / 2.0, slot.w - 8.0, 18.0), 11.5, false, Al::C, fg2);
                        } else {
                            g.text(t!("preview.minimized"), slot, 12.0, false, Al::C, fg2);
                        }
                    };
                    // DWM 始终在最上层。最小化时下方保留已有的动画帧或图标，系统没有画面时仍可辨认。
                    if !g.dry.get() {
                        let slot = aspect.filter(|a| a.is_finite() && *a > 0.1 && *a < 10.0).map(|a| {
                            let ih = (t.w / a).min(t.h);
                            let iw = a * ih;
                            R::new(t.x + (t.w - iw) / 2.0, t.y + (t.h - ih) / 2.0, iw, ih)
                        });
                        if iconic {
                            let img = slot.unwrap_or(t);
                            if let Some(b) = crate::wincard::shot_bitmap(&p.preview_bitmaps, g, w.hwnd) {
                                g.image_round(&b, img, rad_img);
                                g.stroke(img.inset(0.4), rad_img, edge, 0.8);
                            } else {
                                draw_fallback(img);
                            }
                        } else {
                            if let Some(ic) = &app_icon {
                                g.image(ic, R::new(t.x + t.w / 2. - 16., t.y + t.h / 2. - 16., 32., 32.), 0.92);
                            }
                            if let Some(img) = slot { g.stroke(img.inset(-0.5), 1.5, edge, 0.8); }
                        }
                        thumbs.push((w.hwnd, t, iconic));
                    }
                    if let Some(playing) = row_media.get(k).copied().flatten() {
                        // 放在 DWM 缩略图区域之外，否则会被实时画面盖住；按钮上下边距同为 10px（外加卡片底部固定的 PREV_PAD）
                        let bar = R::new(r.x, t.y + row_th, cw, PREV_MEDIA);
                        hits.push((bar, Act::None));
                        for (i, glyph) in [0xE892, if playing { 0xE769 } else { 0xE768 }, 0xE893].into_iter().enumerate() {
                            let b = R::new(r.x + (cw - 116.0) / 2.0 + i as f32 * 42.0, t.y + row_th + 10.0, 32.0, 32.0);
                            let bg = if b.has(mx, my) { if g.dark { rgba(0xFFFFFF, 0.22) } else { rgba(0x000000, 0.15) } } else { g.track() };
                            g.fill(b, g.soft(8.0), bg);
                            g.glyph(glyph, b, 15.0, fg);
                            hits.push((b, Act::PreviewMedia(w.hwnd, i as u8)));
                        }
                    }
                    x += cw;
                }
                let total_w = if v.is_empty() { 184.0 + 2.0 * (PREV_PAD + PREV_OUT) } else { widest - M + PREV_OUT };
                (total_w, y - M + ch + PREV_OUT, 0.0)
            }
            Kind::Toast(n) => {
                let r = R::new(M, M, 340.0, 74.0);
                hits.push((r, n.act()));
                let q = R::new(M + 14.0, M + 17.0, 40.0, 40.0);
                match (self.icons.note(n.id), if n.plug().is_some() { None } else { self.note_pic(n) }) {
                    (Some((b, round)), _) => g.image_round(&b, q, if round { q.w / 2.0 } else { 9.0 }),
                    (_, Some(b)) => g.image(&b, q, 1.0),
                    _ => { g.fill(q, 10.0, g.accent); g.glyph(self.note_icon(n), q, 19.0, white); }
                }
                g.text(&n.app, R::new(M + 66.0, M + 9.0, 230.0, 16.0), 11.0, false, Al::L, fg2);
                g.text(&n.title, R::new(M + 66.0, M + 25.0, 258.0, 20.0), 13.0, true, Al::L, fg);
                g.text(&n.body.replace(['\n', '\r'], " "), R::new(M + 66.0, M + 44.0, 258.0, 20.0), 12.5, false, Al::L, fg);
                let c = R::new(M + 312.0, M + 6.0, 20.0, 20.0);
                if r.has(mx, my) { g.glyph(0xE711, c, 9.0, fg2); hits.push((c, if n.plug().is_some() { Act::None } else { Act::NoteDel(n.id) })); }
                if let Some(id)=n.plug(){
                    let actions=self.plugins.notice_buttons(id);
                    if !actions.is_empty(){
                        let w=318.0/actions.len() as f32;
                        for (i,(label,act)) in actions.iter().enumerate(){
                            let button=R::new(M+14.0+i as f32*w,M+74.0,w-6.0,29.0);
                            g.fill(button,g.soft(9.0),if button.has(mx,my){g.accent}else{g.card()});
                            g.text(label,button,12.0,true,Al::C,if button.has(mx,my){white}else{fg});
                            hits.push((button,Act::PlugAct(id.into(),act.clone())));
                        }
                        return (340.0,115.0,0.0)
                    }
                }
                (340.0, 74.0, 0.0)
            }
        }
    }

    /// 控制中心：按设置里的顺序自上而下排，同形状的相邻模块共用一行
    fn control(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>) -> (f32, f32, f32) {
        let (mx, my) = p.mouse;
        let w = 330.0;
        let (x0, cw) = (M + 12.0, w - 24.0);
        let inf = app::INFO.lock().unwrap().clone().unwrap_or_default();
        let st = |b: Option<bool>| match b { None => t!("state.none"), Some(true) => t!("state.on"), Some(false) => t!("state.off") };
        let oo = |b: bool| st(Some(b)).to_string();
        let net = match self.st.net { sys::Net::Off => t!("state.net.off"), sys::Net::Wifi => t!("state.net.on"), sys::Net::Wired => t!("state.net.wired") };
        let limit = ((self.screen.bottom - self.screen.top) as f32 / self.scale
            - self.ceiling(false) - self.floor(false) - M * 2.0 - 16.0).max(160.0);
        let mut y = M + 12.0 - p.scroll;
        if !g.dry.get() { g.clip(Some(R::new(M, M + 5.0, w, limit - 10.0))); }
        // 当前行：形状、已放几个
        let (mut kind, mut n) = (9u8, 0usize);
        let row = |k: u8| match k { 0 => (2, 60.0), 2 => (5, 60.0), _ => (1, 0.0) };
        let flush = |y: &mut f32, kind: u8, n: usize| { let (per, h) = row(kind); *y += n.div_ceil(per) as f32 * h; };
        if g.dry.get() { p.row_heights.borrow_mut().clear(); }
        let mut row_index = 0;
        let mut mixer_row = None;
        for &c in &self.cfg.control {
            let Some((id, name, ic, k)) = crate::config::ctl(c) else { continue };
            let name = name.as_str();
            // 插件：内容由它自己给，没给就用顶栏上的文字
            let plug = id.strip_prefix('@').and_then(|id| self.plugins.list.iter().find(|p| p.id == id));
            let own = plug.map(|q| {
                let ic = q.ctl.as_ref().map(|c| c.icon).filter(|i| *i != 0).unwrap_or(ic);
                let (action, more) = control_plugin_actions(q, p.at);
                (q, ic, action, more)
            });
            if k != kind { if kind != 9 { flush(&mut y, kind, n); } (kind, n) = (k, 0); }
            match k {
                0 => {
                    let r = R::new(x0 + (n % 2) as f32 * (cw / 2.0 + 4.0), y + (n / 2) as f32 * 60.0, cw / 2.0 - 4.0, 52.0);
                    n += 1;
                    let label_w = r.w - if id == "wifi" { 70.0 } else { 54.0 };
                    let (s, ic, on, a): (String, u32, bool, Act) = if let Some((p, ic, a, _)) = &own { (p.ctl.as_ref().map_or(&p.bar.text, |c| &c.text).clone(), *ic, p.ctl.as_ref().is_some_and(|c| c.on == Some(true)), a.clone()) } else { match id {
                        "wifi" => {
                            let on = inf.wifi == Some(true);
                            let label = inf.ssid.as_deref().unwrap_or_else(|| if on { net } else { st(inf.wifi) });
                            let text = radio_label(label, |v| g.width(v, 11.0, false) <= label_w);
                            (text, if inf.wifi.is_some() { ic } else { wifi_glyph(self.st.net) }, on, Act::Wifi)
                        }
                        "bt" => (st(inf.bt).into(), ic, inf.bt == Some(true), Act::Bt),
                        "dark" => (oo(sys::dark()), ic, sys::dark(), Act::Dark),
                        "dnd" => (oo(self.cfg.dnd), ic, self.cfg.dnd, Act::Toggle("dnd")),
                        "hide" => (oo(self.cfg.autohide), ic, self.cfg.autohide, Act::Toggle("autohide")),
                        "genie" => (oo(self.cfg.genie), ic, self.cfg.genie, Act::Toggle("genie")),
                        _ => (net.into(), ic, false, l("ms-availablenetworks:")),
                    } };
                    // 有列表可看的：点图标是开关，点其他地方打开列表；没有硬件时只剩后者
                    let more = match id { _ if own.is_some() => own.and_then(|o| o.3), "wifi" if inf.wifi.is_some() => Some(Act::Wlan(crate::wifi::Do::Open)), "wifi" => Some(l("ms-availablenetworks:")), "bt" => Some(Act::Bluetooth(crate::bluetooth::Do::Open)), _ => None };
                    let dot = R::new(r.x + 7.0, r.y + 7.0, 38.0, 38.0);
                    let at = more.is_some() && dot.has(mx, my);
                    g.fill(r, g.soft(14.0), g.card());
                    p.hover(g, r, g.soft(14.0), r.has(mx, my) && !at);
                    let hover = p.hover_amount(g, dot, at);
                    if hover > 0.0 { g.circle(r.x + 26.0, r.y + 26.0, 18.5, crate::gfx::opacity(g.hover(), hover)); }
                    if more.is_some() { g.glyph(0xE76C, R::new(r.x + r.w - 18.0, r.y, 12.0, r.h), 8.0, g.fg2()); }
                    // 开关变色：强调色淡入淡出
                    let lit = if g.dry.get() { 1.0 } else { p.go.at(&format!("#on{c}"), on as u8 as f32) };
                    g.circle(r.x + 26.0, r.y + 26.0, 15.0, crate::gfx::blend(g.hover(), g.accent, lit));
                    g.glyph(ic, R::new(r.x + 11.0, r.y + 11.0, 30.0, 30.0), 14.0, crate::gfx::blend(g.fg(), rgba(0xFFFFFF, 1.0), lit));
                    g.text(name, R::new(r.x + 49.0, r.y + 8.0, r.w - 54.0, 18.0), 12.5, true, Al::L, g.fg());
                    g.text(&s, R::new(r.x + 49.0, r.y + 26.0, label_w, 16.0), 11.0, false, Al::L, g.fg2());
                    match more { Some(m) => { hits.push((r, m)); hits.push((dot, a)); } None => hits.push((r, a)) }
                }
                2 => {
                    let bw = (cw - 32.0) / 5.0;
                    let b = R::new(x0 + (n % 5) as f32 * (bw + 8.0), y + (n / 5) as f32 * 60.0, bw, 52.0);
                    n += 1;
                    let win = |k: &[VIRTUAL_KEY]| Act::Keys(std::iter::once(VK_LWIN).chain(k.iter().copied()).collect());
                    let ic = own.as_ref().map_or(ic, |o| o.1);
                    let a = match id {
                        _ if own.is_some() => own.as_ref().unwrap().2.clone(),
                        "shot" => l(":shot"), "record" => l(":record"), "cast" => l(":cast"), "clip" => if self.cfg.win_v { l(":clipboard") } else { win(&[VK_V]) }, "desk" => l(":desktop"), "emoji" => win(&[VK_OEM_PERIOD]),
                        "night" => l("ms-settings:nightlight"), "power" => l("ms-settings:powersleep"), "calc" => l("calc.exe"), "task" => l(":taskmgr"), "term" => l(tasks::terminal()), "files" => l("explorer.exe"),
                        "monitor" => Act::Monitor, "lock" => Act::Lock, "sleep" => Act::Sleep, "shut" => Act::Confirm(t!("ask.shutdown").into(), Box::new(Act::Shut("/s"))), _ => l("ms-settings:"),
                    };
                    g.fill(b, g.soft(13.0), g.card());
                    p.hover(g, b, g.soft(13.0), b.has(mx, my));
                    g.glyph(ic, R::new(b.x, b.y + 5.0, bw, 26.0), 16.0, g.fg());
                    g.text(name, R::new(b.x, b.y + 31.0, bw, 16.0), 10.5, false, Al::C, g.fg2());
                    hits.push((b, a));
                }
                _ => {
                    let r = R::new(x0, y, cw, 0.0);
                    if let Some((q, ic, a, _)) = &own {
                        y += plug_card(g, p, hits, q, (name, *ic, a), r);
                        continue;
                    }
                    // 在测量时保留每个模块的目标高度，绘制时让下面的模块一起移动。
                    if g.dry.get() {
                        let height = self.control_row(g, p, hits, id, &inf, r);
                        if id == "sound" { mixer_row = Some(row_index); }
                        p.row_heights.borrow_mut().push(height);
                        y += height;
                    } else {
                        let target = p.row_heights.borrow().get(row_index).copied().unwrap_or(0.0);
                        let height = if p.go.has("#height") {
                            p.go.row_height(&format!("@height:{c}"), target)
                        } else { target };
                        let from = hits.len();
                        if height < target { g.clip(Some(R { h: height, ..r })); }
                        self.control_row(g, p, hits, id, &inf, R { h: target, ..r });
                        if height < target {
                            g.clip(None);
                            for (q, _) in &mut hits[from..] { q.h = q.h.min(y + height - q.y).max(0.0); }
                            hits.retain(|(q, _)| q.h > 0.0);
                        }
                        y += height;
                    }
                    row_index += 1;
                }
            }
        }
        if kind != 9 { flush(&mut y, kind, n); }
        if self.cfg.control.is_empty() { g.text(t!("control.empty"), R::new(x0, y, cw, 40.0), 12.5, false, Al::C, g.fg2()); y += 44.0; }
        let e = R::new(M + w / 2.0 - 44.0, y - 2.0, 88.0, 24.0);
        p.hover(g, e, 12.0, e.has(mx, my));
        g.text(t!("control.edit"), e, 11.5, false, Al::C, g.fg2());
        hits.push((e, Act::Goto(crate::settings::CONTROL)));
        let mut height = y + p.scroll + 30.0 - M;
        // 声音模块可由用户调换顺序。等下方模块和编辑按钮也量完，再给应用列表分配空间。
        if let (Some(index), Some(mix)) = (mixer_row, &p.mixer) {
            let extra = crate::mixer::list_height(mix.rows.len(), limit - height);
            p.row_heights.borrow_mut()[index] += extra;
            height += extra;
        }
        let max = (height - limit).max(0.0);
        if !g.dry.get() {
            g.clip(None);
            p.control_rail.set(None);
            if max > 0.0 {
                let rail = crate::launcher::Rail { x: M + w - 8.0, top: M + 12.0, bot: M + limit - 6.0, at: p.scroll, max };
                p.control_rail.set(Some(rail));
                rail.draw(g, p, hits, g.fg2());
                clip_control_hits(hits, M + 5.0, M + limit - 5.0);
            }
        }
        (w, height.min(limit), max)
    }

    /// 占整行的模块；返回占用高度，0 表示当前没有内容
    fn control_row(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, id: &str, inf: &app::Info, r: R) -> f32 {
        let (mx, my) = p.mouse;
        let (y, cw) = (r.y, r.w);
        match id {
            "media" => {
                let Some(m) = &inf.media else { return 0.0 };
                let r = R { h: 58.0, ..r };
                g.fill(r, g.soft(14.0), g.card());
                g.text(&m.title, R::new(r.x + 14.0, y + 10.0, cw - 130.0, 20.0), 13.0, true, Al::L, g.fg());
                g.text(&m.artist, R::new(r.x + 14.0, y + 30.0, cw - 130.0, 18.0), 11.5, false, Al::L, g.fg2());
                for (k, c) in [0xE892, if m.playing { 0xE769 } else { 0xE768 }, 0xE893].into_iter().enumerate() {
                    let b = R::new(r.x + cw - 112.0 + k as f32 * 34.0, y + 13.0, 32.0, 32.0);
                    p.hover(g, b, 16.0, b.has(mx, my));
                    g.glyph(c, b, 15.0, g.fg());
                    hits.push((b, Act::Media(k as u8)));
                }
                66.0
            }
            "bright" => {
                let Some(b) = inf.bright else { return 0.0 };
                g.fill(R { h: 62.0, ..r }, g.soft(14.0), g.card());
                g.text(t!("control.display"), R::new(r.x + 14.0, y + 6.0, 200.0, 18.0), 12.0, true, Al::L, g.fg());
                slider(g, hits, r.x + 12.0, y + 28.0, cw - 24.0, b, 0xE706, Act::Bright);
                70.0
            }
            "battery" => {
                let h = self.battery_card(g, r);
                if inf.gear.is_empty() { return h; }
                // 外设各占一行，放在同一张卡片里
                let c = R::new(r.x, y + h, cw, 12.0 + 28.0 * inf.gear.len() as f32);
                g.fill(c, g.soft(14.0), g.card());
                for (i, d) in inf.gear.iter().enumerate() {
                    let t = c.y + 6.0 + i as f32 * 28.0;
                    g.glyph(crate::gear::icon(&d.name), R::new(c.x + 14.0, t, 28.0, 28.0), 15.0, g.fg());
                    g.text(&d.name, R::new(c.x + 54.0, t, cw - 170.0, 28.0), 12.5, false, Al::L, g.fg());
                    let b = R::new(c.x + cw - 104.0, t + 12.0, 44.0, 4.0);
                    g.fill(b, 2.0, g.track());
                    g.fill(R { w: (b.w * d.pct as f32 / 100.0).max(4.0), ..b }, 2.0, if d.pct <= 20 { rgba(0xFF453A, 1.0) } else { rgba(0x30D158, 1.0) });
                    g.text(&format!("{}%", d.pct), R::new(c.x + cw - 58.0, t, 44.0, 28.0), 12.0, false, Al::R, g.fg2());
                }
                h + c.h + 8.0
            }
            "stats" => {
                let (cpu, mem) = crate::monitor::SNAP.lock().unwrap().as_ref().and_then(|s| Some((s.cpu.back()?.round() as u32, s.mem.back()?.round() as u32))).unwrap_or_else(crate::plugin::load);
                let r = R { h: 52.0, ..r };
                g.fill(r, g.soft(14.0), g.card());
                p.hover(g, r, g.soft(14.0), r.has(mx, my));
                g.glyph(0xE76C, R::new(r.x + cw - 26.0, y, 16.0, 52.0), 9.0, g.fg2());
                hits.push((r, Act::Monitor));
                for (i, (t, v)) in [(t!("monitor.cpu"), cpu), (t!("monitor.memory"), mem)].into_iter().enumerate() {
                    let x = r.x + 14.0 + i as f32 * cw / 2.0;
                    let c = if v >= 85 { rgba(0xFF453A, 1.0) } else { g.accent };
                    g.ring(x + 14.0, y + 26.0, 13.0, 4.0, 1.0, g.track());
                    g.ring(x + 14.0, y + 26.0, 13.0, 4.0, v as f32 / 100.0, c);
                    g.text(t, R::new(x + 38.0, y + 8.0, 90.0, 18.0), 12.0, true, Al::L, g.fg());
                    g.text(&format!("{v}%"), R::new(x + 38.0, y + 26.0, 90.0, 16.0), 11.5, false, Al::L, g.fg2());
                }
                60.0
            }
            _ => {
                let expanded = !self.cfg.sound_folded;
                let outs = self.audio.as_ref().filter(|_| expanded).map(|a| a.outputs()).unwrap_or_default();
                let extra = if outs.len() > 1 { outs.len() as f32 * 26.0 + 6.0 } else { 0.0 };
                let sound = if expanded { 62.0 + extra } else { 34.0 };
                if g.dry.get() { return sound + 16.0 + 34.0 + if p.mixer.is_some() { 6.0 } else { 0.0 }; }
                let (v, m) = self.st.vol.unwrap_or((0.0, true));
                // 从右往左按实际翻译宽度留出按钮空间，折叠、静音和系统设置各自响应点击。
                let link = |hits: &mut Vec<(R, Act)>, y: f32, right: f32, label: &str, action| {
                    let width = (g.width(label, 11.5, false).ceil() + 14.0).max(38.0);
                    let q = R::new(right - width, y + 4.0, width, 26.0);
                    p.hover(g, q, 8.0, q.has(mx, my));
                    g.text(label, q, 11.5, false, Al::C, g.accent);
                    hits.push((q, action));
                    q.x - 2.0
                };
                let header = |hits: &mut Vec<(R, Act)>, y, right: f32, title: &str, open, action| {
                    let h = R::new(r.x + 6.0, y + 4.0, right - r.x - 6.0, 26.0);
                    p.hover(g, h, 8.0, h.has(mx, my));
                    g.glyph(if open { 0xE70D } else { 0xE76C }, R::new(h.x, h.y, 23.0, h.h), 10.0, g.fg2());
                    g.text(title, R::new(h.x + 25.0, h.y, h.w - 25.0, h.h), 12.0, true, Al::L, g.fg());
                    hits.push((h, action));
                };
                g.fill(R { h: sound, ..r }, g.soft(14.0), g.card());
                let edge = r.x + cw - 6.0;
                let settings = Act::Launch(r"%SystemRoot%\System32\control.exe".into(), "mmsys.cpl".into());
                let right = link(hits, y, edge, t!("control.more_sound"), settings);
                let right = link(hits, y, right, if m { t!("control.unmute") } else { t!("island.mute") }, Act::Mute);
                header(hits, y, right, t!("control.sound"), expanded, Act::SoundFold);
                if expanded {
                    slider(g, hits, r.x + 12.0, y + 30.0, cw - 24.0, v, vol_glyph(self.st.vol), Act::Vol);
                }
                if extra > 0.0 {
                    for (k, (id, n, on)) in outs.iter().enumerate() {
                        let q = R::new(r.x + 8.0, y + 60.0 + k as f32 * 26.0, cw - 16.0, 25.0);
                        p.hover(g, q, 7.0, q.has(mx, my));
                        if *on { g.glyph(0xE73E, R::new(q.x + 4.0, q.y, 16.0, 25.0), 11.0, g.accent); }
                        g.text(n, R::new(q.x + 24.0, q.y, q.w - 28.0, 25.0), 12.0, false, Al::L, g.fg());
                        hits.push((q, Act::Output(id.clone())));
                    }
                }
                let top = y + sound + 8.0;
                let h = r.h - sound - 16.0;
                g.fill(R { y: top, h, ..r }, g.soft(14.0), g.card());
                let title = t!("control.mixer");
                let counted = p.mixer.as_ref().filter(|m| !m.rows.is_empty()).map(|m| format!("{title} ({})", m.rows.len()));
                let mixer = l(if sys::win10() { "sndvol.exe" } else { "ms-settings:apps-volume" });
                let right = link(hits, top, edge, t!("control.more_volume"), mixer);
                header(hits, top, right, counted.as_deref().unwrap_or(title), p.mixer.is_some(), Act::Mixer);
                if let Some(mix) = &p.mixer {
                    self.mixer_rows(g, p, hits, mix, R::new(r.x, top + 34.0, cw, h - 40.0));
                }
                r.h
            }
        }
    }

    fn mixer_rows(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, mix: &crate::mixer::Mixer, view: R) {
        use crate::mixer::ROW_H;
        let rail = mix.layout(view);
        g.clip(Some(view));
        // 和展开动画、控制中心的外层裁剪取交集，避免滚动或点击到不可见的行。
        let clip = g.clip_bounds().unwrap_or(view);
        mix.list.view.set(Some(clip));
        let from = hits.len();
        let scroll = rail.map_or(0.0, |r| r.at);
        let (x, w) = (view.x, view.w - if rail.is_some() { 12.0 } else { 0.0 });
        if mix.rows.is_empty() { g.text(mix.state, view, 12.0, false, Al::C, g.fg2()); }
        let start = (scroll / ROW_H) as usize;
        for (n, row) in mix.rows.iter().enumerate().skip(start) {
            let y = view.y + n as f32 * ROW_H - scroll;
            if y >= clip.y + clip.h { break; }
            if y + ROW_H <= clip.y { continue; }
            let icon = R::new(x + 12.0, y + 10.0, 26.0, 26.0);
            let bitmap = if row.path.is_empty() { None }
                else { self.icons.get(&format!("mix:{}", row.key), &row.path, 0, (32.0 * self.scale).ceil() as i32) };
            if let Some(b) = bitmap { g.image(&b, icon, 1.0); }
            else { g.glyph(0xE8D6, icon, 18.0, g.fg2()); }
            g.text(&row.name, R::new(x + 48.0, y, w - 146.0, 20.0), 12.0, false, Al::L, g.fg());
            g.text(&format!("{:.0}%", row.level * 100.0), R::new(x + w - 90.0, y, 44.0, 20.0), 11.5, false, Al::R, g.fg2());
            slider(g, hits, x + 46.0, y + 19.0, w - 89.0, row.level, 0, Act::AppVol(row.key.clone()));
            let b = R::new(x + w - 39.0, y + 6.0, 31.0, 31.0);
            p.hover(g, b, 9.0, b.has(p.mouse.0, p.mouse.1));
            g.glyph(vol_glyph(Some((row.level, row.muted))), b, 15.0, if row.muted { g.accent } else { g.fg() });
            hits.push((b, Act::AppMute(row.key.clone(), !row.muted)));
        }
        if let Some(rail) = rail { rail.draw(g, p, hits, g.fg2()); }
        clip_control_hits(&mut hits[from..], clip.y, clip.y + clip.h);
        g.clip(None);
    }

    // ---------- 输入 ----------

    fn is_toast(&self, h: isize) -> bool { self.toast.as_ref().is_some_and(|p| p.surf.hwnd.0 as isize == h) }

    pub fn on_move(&mut self, h: isize, x: i32, y: i32) {
        if self.haul.as_ref().is_some_and(|d| d.owner == h) { return; }
        if self.plugin_drag_move(h, x, y) { return; }
        if !self.away() && self.tray_drag_move(h, x, y) { return; }
        if h == self.dock.surf.hwnd.0 as isize { crate::fx::warm(); return self.dock_move(x, y); }
        if self.is_isle(h) { return self.island_move(x, y); }
        if h == self.dock.sensor.hwnd.0 as isize { self.wake_dock_from_sensor(x, y); return; }
        if h == self.bar.sensor.hwnd.0 as isize { self.wake_bar_from_sensor(); return; }
        if h == self.bar.surf.hwnd.0 as isize {
            if !self.bar.mouse {
                self.bar.mouse = true;
                self.bar.dirty = true;
            }
            if self.bar_drag(x, y) { return; }
            let n = self.bar_hit(x, y);
            self.tray_hover(crate::bar::TrayFrom::Bar, match n { Some(Hit::Tray(hw, u)) => Some((hw, u)), _ => None });
            let bar_key = n.as_ref().and_then(|h| self.bar_item(h)).map(|i| self.dock.items[i].key.as_str());
            let unmuted = crate::dock::should_clear_mute(self.dock.hover_mute.as_ref().map(|(k, pt)| (k.as_str(), *pt)), bar_key, crate::dock::cursor_pt(), true);
            if unmuted { self.dock.hover_mute = None; }
            if n != self.bar.hover || unmuted {
                let changed = n != self.bar.hover;
                self.bar.hover = n.clone();
                let task = matches!(n, Some(Hit::Task(_) | Hit::Win(_)));
                let has_win = n.as_ref().and_then(|h| self.bar_item(h)).is_some_and(|i| !self.dock.items[i].wins.is_empty());
                let muted = self.dock.hover_mute.is_some();
                let dock_armed = self.dock.armed || self.rest.iter().any(|v| v.dock.armed);
                if self.pop.as_ref().is_some_and(|p| p.kind.hover_key().is_some()) {
                    if self.cfg.previews && task && has_win && !muted { self.hover_preview(); } else { if !dock_armed { self.untimer(T_HOVER); } self.timer(T_LEAVE, 220); }
                } else if task && has_win && self.pop.is_none() && !muted {
                    self.timer(T_HOVER, 420);
                } else if !dock_armed {
                    self.untimer(T_HOVER);
                }
                // 菜单阴影覆盖顶栏边缘时会收到离开再移入；只有换到别的标题才切换。
                if changed {
                    if let (Some(hit @ (Hit::Logo | Hit::App | Hit::Edit | Hit::Window | Hit::Native(_))),
                            Some(Popup { kind: Kind::Menu(_), at: At::Below(anchor), .. })) = (&n, &self.pop) {
                        if self.bar.rect(hit).x != *anchor { self.bar_click(0, x, y); }
                    }
                    self.draw_bar();
                }
            }
            return;
        }
        let toast = self.is_toast(h);
        let sel_act = if !toast && self.is_pop(h) && matches!(self.pop, Some(Popup { kind: Kind::Panel(_), .. })) {
            self.panel_sel_act()
        } else {
            None
        };
        let Some(p) = (if toast { self.toast.as_mut() } else if self.is_pop(h) { self.pop.as_mut() } else { None }) else { return };
        let m = p.surf.to_logical(x, y);
        if !toast && matches!(p.kind, Kind::Switcher) { return self.switcher_mouse_move(m); }
        if p.pull.is_some() { p.mouse = m; return self.pull_move(x, y); }
        if let Some(Grip::Mixer(k)) = p.grip.filter(|_| !toast) {
            let Some(mix) = &p.mixer else { return };
            let Some(mut rail) = mix.list.rail.get() else { return };
            p.mouse = (rail.x, m.1);
            rail.at = rail.to(m.1, k);
            mix.list.rail.set(Some(rail));
            return self.pop_soon();
        }
        if let Some(Grip::Main(k)) = p.grip.filter(|_| !toast) {
            if matches!(p.kind, Kind::Settings) {
                // 只记下要滚到哪，下一帧再画：鼠标一秒能报上千次，每次都画会越拖越落后
                let Some(r) = self.glide.rail.get() else { return };
                p.mouse = (r.x, m.1);
                return self.glide.wheel.set(Some(r.to(m.1, k)));
            }
            let rail = match p.kind {
                Kind::Menu(_) | Kind::Folder(_) => p.menu_rail(),
                Kind::Control => p.control_rail.get(),
                _ => self.apps_geo.borrow().rail,
            };
            // 鼠标偏到旁边也当作还在滚动条上，免得经过的应用亮起来
            p.mouse = (rail.map_or(m.0, |r| r.x), m.1);
            let to = rail.map(|r| r.to(m.1, k));
            let folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
            if let (Some(to), Some(p)) = (to, &mut self.pop) { if folder { p.folder_scroll = to.min(p.folder_max); } else { p.scroll = to.min(p.max); } }
            return self.pop_soon();
        }
        if !toast && matches!(p.kind, Kind::Apps) && p.apps_drag.is_some() {
            p.mouse = m;
            let mut active = false;
            if let Some(d) = &mut p.apps_drag {
                d.pos = m;
                if !d.on && (m.0 - d.start.0).hypot(m.1 - d.start.1) >= 6.0 {
                    d.on = true;
                    p.tip_key.clear();
                    p.tip_ready = false;
                }
                active = d.on;
            }
            if active {
                self.untimer(T_APPS_TIP);
                self.lift.borrow_mut().iter_mut().for_each(|l| l.hot = false);
                self.pop_soon();
            }
            return;
        }
        if let Some((r, a)) = p.drag.clone() {
            if matches!(a, Act::WinMove | Act::WinSize(_)) { return self.win_drag_paced(&a); }
            p.mouse = m;
            if text_focus(&a) {
                p.cursor.move_to(Motion::Click(m.0, m.1), true);
                return self.draw_pop();
            }
            let v = ((m.0 - r.x - 13.0) / (r.w - 26.0)).clamp(0.0, 1.0);
            self.slide(&a, v);
            return;
        }
        let was = p.hit();
        let inside = |m: (f32, f32)| m.0 >= M && m.1 >= M;
        let old = p.mouse;
        let is_apps = !toast && matches!(p.kind, Kind::Apps);
        let is_panel = !toast && matches!(p.kind, Kind::Panel(_));
        let is_menu = !toast && matches!(p.kind, Kind::Menu(_));
        if is_panel && p.skip_move.is_some() {
            if p.skip_move == Some(crate::dock::cursor_pt()) { return; }
            p.skip_move = None;
        }
        let was_sel = p.sel;
        p.mouse = m;
        let tray_hit = matches!(p.kind, Kind::Tray).then(|| match p.hit_act() {
            Some(Act::Tray(hw, u)) => Some((hw, u)), _ => None,
        });
        // 用方向键选的结果，鼠标真正移动后再清掉
        if !matches!(p.kind, Kind::Settings) && (!is_apps || (m.0 - old.0).abs() > 0.5 || (m.1 - old.1).abs() > 0.5) { p.sel = 0; }
        let cleared_panel_sel = is_panel && was_sel > 0 && p.sel == 0;
        if matches!(p.kind, Kind::Settings) { crate::settings::edge(h, p.hit_act(), false); }
        else if is_apps || is_menu { crate::settings::edge(h, None, p.hand()); }
        if cleared_panel_sel {
            if let Some(a) = sel_act { self.panel_set(&a, ""); }
            else { self.draw_pop(); }
            self.glance_sync();
            return;
        }
        if p.hit() != was || inside(old) != inside(m) {
            if toast { self.untimer(T_TOAST); self.draw_toast() }
            else {
                if matches!(p.kind, Kind::Settings) && !p.stale {
                    p.hover_only = true;
                    (p.stale, p.bit) = (true, false);
                } else if !p.hover_only {
                    if is_menu { self.sync_menu_child(); }
                    self.pop_soon();
                }
            }
        }
        if let Some(icon) = tray_hit { self.tray_hover(crate::bar::TrayFrom::Pop, icon); }
        if !toast { self.glance_sync(); }
    }
    /// 鼠标换了预览卡片：已经在看完整窗口的直接换，否则停一下才出现。卡片之间的缝隙不算离开
    fn glance_sync(&mut self) {
        let on = self.cfg.glance;
        let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Preview(_))) else { return };
        let want = match p.hit_act() { Some(Act::Activate(h) | Act::CloseWin(h)) if on => h, _ if on && p.mouse.0 >= 0.0 => return, _ => 0 };
        if want == p.glancing { return; }
        p.glancing = want;
        let live = p.glance.is_some();
        if want == 0 { p.glance = None; self.untimer(T_GLANCE); } else if live { self.glance_show(); } else { self.timer(T_GLANCE, crate::glance::WAIT); }
    }
    pub fn glance_show(&mut self) {
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return; }
        // 垫在 Dock、顶栏和预览下面
        let under = if self.cfg.dock_on() { self.dock.surf.hwnd } else { self.bar.surf.hwnd };
        let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Preview(_)) && p.glancing != 0) else { return };
        if p.glance.as_ref().is_some_and(|g| g.win == p.glancing) { return; }
        p.glance = crate::glance::Glance::new(p.glancing, under).ok();
        // 预览要一直在最上面
        unsafe { let _ = SetWindowPos(p.surf.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
    }

    pub fn on_leave(&mut self, h: isize) {
        if self.is_isle(h) { return self.island_leave(); }
        if h == self.dock.surf.hwnd.0 as isize {
            // 撤掉承接条、提顶或跨窗口切换也会产生离开消息。贴边时由 T_LEAVE 继续跟踪。
            let over = self.dock.cursor_over();
            if self.dock.drag.is_none() && !(self.cfg.autohide && over) { self.dock_left(); }
            if !over { self.dock.hover_mute = None; }
            self.dock.dirty = true;
            self.dock.armed = false;
            // 离开的消息可能晚到，别把另一块屏刚开始的计时取消了
            if !self.rest.iter().any(|v| v.dock.armed) { self.untimer(T_HOVER); }
            self.timer(T_LEAVE, 220);
        } else if h == self.bar.surf.hwnd.0 as isize {
            // 拖着的时候鼠标在外面也算
            if self.bar.plugin_drag.is_some() || self.bar.hold.as_ref().is_some_and(|d| d.on) { return; }
            if !self.bar.cursor_over() {
                self.bar.mouse = false;
                self.bar.dirty = true;
            }
            self.bar.hover = None;
            if !self.bar.cursor_over() && !self.dock.cursor_over() { self.dock.hover_mute = None; }
            self.tray_hover(crate::bar::TrayFrom::Bar, None);
            if !self.dock.armed && !self.rest.iter().any(|v| v.dock.armed) { self.untimer(T_HOVER); }
            self.timer(T_LEAVE, 220);
            self.draw_bar();
        } else if self.is_toast(h) {
            if let Some(p) = &mut self.toast { p.mouse = (-1.0, -1.0); }
            self.timer(T_TOAST, 2500);
        } else if self.is_pop(h) {
            self.tray_hover(crate::bar::TrayFrom::Pop, None);
            if matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) {
                self.switcher_mouse_leave();
                return;
            }
            if self.pop.as_ref().is_some_and(|p| p.grip.is_some() || p.apps_drag.as_ref().is_some_and(|d| d.on)) { return; }
            crate::settings::edge(h, None, false);
            self.untimer(T_APPS_TIP);
            if self.menu_sub_hwnd == h { self.cancel_menu_sub(); }
            if let Some(p) = &mut self.pop { p.mouse = (-1.0, -1.0); p.tip_key.clear(); p.tip_ready = false; }
            self.glance_sync();
            self.pop_soon();
            self.timer(T_LEAVE, 220);
        }
    }

    pub fn on_down(&mut self, h: isize, b: u8, x: i32, y: i32) {
        if self.is_pop(h) { self.tray_hover(crate::bar::TrayFrom::Pop, None); }
        if b == 0 && self.haul_begin(h, x, y) { return; }
        if self.is_pop(h) {
            if !self.pop.as_ref().is_some_and(|p| p.hover_only || matches!(p.kind, Kind::Folder(_))) { self.pop_now(); }
            // 直接上屏的面板四周那圈透明的留白也会接到鼠标：当作点在面板外面
            let full = matches!(self.pop.as_ref().map(|p| &p.kind), Some(Kind::Apps)) && self.view() == 2;
            if self.pop.as_ref().is_some_and(|p| p.surf.direct() && !full && ring(p, x, y)) { return self.close_pop(); }
        }
        if h == self.dock.surf.hwnd.0 as isize { return self.dock_down(b, x, y); }
        if h == self.dock.sensor.hwnd.0 as isize { self.home(|a| a.close_win_v_clips()); self.wake_dock_from_sensor(x, y); return; }
        if h == self.bar.surf.hwnd.0 as isize { return self.bar_down(b, x, y, false); }
        if h == self.bar.sensor.hwnd.0 as isize { self.home(|a| a.close_win_v_clips()); self.wake_bar_from_sensor(); return; }
        if self.is_isle(h) { return self.island_down(b, x, y); }
        let mut tray_start = None;
        let mut item_drag = None;
        let mut clear_tip = false;
        let fill = self.dock_fill();
        if let Some(p) = self.pop.as_mut().filter(|p| p.surf.hwnd.0 as isize == h) {
            p.mouse = p.surf.to_logical(x, y);
            if matches!(p.kind, Kind::Switcher) {
                let hit = p.hit_act();
                self.switcher.mouse_press = crate::switcher::resolve_mouse_press(b, hit.as_ref(), &self.switcher.items);
                return;
            }
            if b == 0 { p.apps_drag_cancel = false; }
            if b == 0 && matches!(p.kind, Kind::Folder(_)) {
                p.go.cancel_wheel();
                let hit = p.hit_act();
                if let Kind::Folder(f) = &mut p.kind { f.press(hit); }
            }
            if let Some(r) = p.menu_rail().filter(|r| b == 0 && r.zone().has(p.mouse.0, p.mouse.1)) {
                p.go.cancel_wheel();
                p.grip = Some(Grip::Main(r.grab(p.mouse.1)));
                p.sel = 0;
                p.child = None;
                p.child_at = None;
                unsafe { SetCapture(p.surf.hwnd); }
                self.cancel_menu_sub();
                return self.on_move(h, x, y);
            }
            if b == 0 && matches!(p.kind, Kind::Settings) {
                p.prefs_pressed = true;
                // 与窗口边缘重叠的那一点留给拉边调大小
                let rail = self.glide.rail.get().filter(|r| r.zone().has(p.mouse.0, p.mouse.1) && matches!(p.hit_act(), Some(Act::None)));
                if let Some(r) = rail {
                    p.grip = Some(Grip::Main(r.grab(p.mouse.1)));
                    self.glide.held.set(true);
                    unsafe { SetCapture(p.surf.hwnd); }
                    // 按在滑块外面时滑块直接过来
                    return self.on_move(h, x, y);
                }
            }
            if let (0, Kind::Fan(_), Some(Act::Kid(k))) = (b, &p.kind, p.hit_act()) {
                p.pull = Some(crate::fan::Pull::new(k, p.mouse));
                unsafe { SetCapture(p.surf.hwnd); }
                return;
            }
            if b == 0 && matches!(p.kind, Kind::Control) {
                p.go.cancel_wheel();
                if let Some(mix) = &p.mixer { mix.list.cancel_wheel(); }
                let (mx, my) = p.mouse;
                let inner = p.mixer.as_ref().filter(|m| m.list.view.get().is_some_and(|v| v.has(mx, my)))
                    .and_then(|m| m.list.rail.get()).filter(|r| r.zone().has(mx, my));
                let outer = p.control_rail.get().filter(|r| r.zone().has(mx, my));
                if let Some(grip) = inner.map(|r| Grip::Mixer(r.grab(my))).or_else(|| outer.map(|r| Grip::Main(r.grab(my)))) {
                    p.grip = Some(grip);
                    unsafe { SetCapture(p.surf.hwnd); }
                    return self.on_move(h, x, y);
                }
            }
            if matches!(p.kind, Kind::Apps) {
                clear_tip = true;
                p.tip_key.clear();
                p.tip_ready = false;
                let rail = self.apps_geo.borrow().rail.filter(|r| b == 0 && self.sub.is_none() && r.zone().has(p.mouse.0, p.mouse.1));
                if let Some(r) = rail {
                    p.grip = Some(Grip::Main(r.grab(p.mouse.1)));
                    unsafe { SetCapture(p.surf.hwnd); }
                    self.untimer(T_APPS_TIP);
                    return self.on_move(h, x, y);
                }
            }
            if let Some((r, a)) = p.hit().map(|i| p.hits[i].clone()) {
                if let (1, Act::Tray(hw, u)) = (b, &a) {
                    let pt = p.surf.screen_point(x, y);
                    // 部分 WPF 菜单在按下时就打开并接管鼠标。不要在发出消息后再抢捕获。
                    unsafe { SetCapture(p.surf.hwnd); }
                    self.tray_menu = Some(TrayMenu { pid: taskbar::pid_of(tasks::hw(*hw)), at: Instant::now(), seen: false, press: None });
                    self.timer(T_TRAY_MENU, 80);
                    self.tray_send((*hw, *u), 1, tray::Phase::Down, pt, None);
                    return;
                }
                if let (0, Act::PlugBar(id, _)) = (b, &a) {
                    if let Some(i) = self.bar_menu_plugin(id) { self.start_plugin_drag(i, true, x, y); }
                    return;
                }
                if b == 0 && text_focus(&a) {
                    let m = p.mouse;
                    let extend = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0
                        && !matches!(&a, Act::PlugFocus(k) if p.focus.as_ref() != Some(k));
                    p.sel_all = false;
                    self.run(a.clone());
                    if let Some(p) = self.pop.as_mut().filter(|p| p.surf.hwnd.0 as isize == h) {
                        if !matches!(&a, Act::PlugFocus(k) if p.focus.as_ref() != Some(k)) {
                            p.cursor.move_to(Motion::Click(m.0, m.1), extend);
                            p.drag = Some((r, a));
                            unsafe { SetCapture(p.surf.hwnd); }
                        }
                    }
                    return self.draw_pop();
                }
                if b == 0 && self.cfg.tray_drag && self.at.is_none() && !fill && matches!(p.kind, Kind::Tray) && p.tab == 0 {
                    if let Act::Tray(hw, u) = a {
                        tray_start = Some((hw, u, p.surf.hwnd, p.surf.x + x, p.surf.y + y));
                    }
                } else if b == 0 && matches!(p.kind, Kind::Apps) && !crate::launcher::naming(p) && crate::launcher::picking(p).is_none() && self.sub.is_none() {
                    let blocked = matches!(
                        a,
                        Act::Group(crate::launcher::Do::AddMenu(_) | crate::launcher::Do::ManageMenu(_) | crate::launcher::Do::New(_) | crate::launcher::Do::NameOk | crate::launcher::Do::NameCancel | crate::launcher::Do::NameFocus | crate::launcher::Do::CloseFolder | crate::launcher::Do::SetGroupView(_) | crate::launcher::Do::GroupStyleMenu)
                            | Act::AppsTab(_) | Act::AppsViews | Act::AppsSortMenu | Act::AppsFocus | Act::AppsClear | Act::AppsJump(_)
                    );
                    if !blocked {
                        let m = p.mouse;
                        let geo = self.apps_geo.borrow();
                        if geo.viewport.has(m.0, m.1) {
                            if let Some(cell) = geo.cells.iter().find(|c| c.rect.has(m.0, m.1)) {
                                item_drag = Some((cell.group.clone(), cell.target.clone(), cell.rows, cell.ic, cell.rect, m));
                            } else if self.cfg.groups.len() > 1 {
                                if let Some(sec) = geo.groups.iter().find(|s| !s.sidebar && s.header.w > 0.0 && s.header.has(m.0, m.1)) {
                                    p.apps_drag = Some(crate::launcher::AppsDrag {
                                        kind: crate::launcher::AppsDragKind::Group { name: sec.name.clone() },
                                        start: m, pos: m, grab: (m.0 - sec.header.x, m.1 - sec.header.y), on: false,
                                    });
                                    unsafe { SetCapture(p.surf.hwnd); }
                                }
                            }
                        } else if self.cfg.groups.len() > 1 {
                            if let Some(sec) = geo.groups.iter().find(|s| s.sidebar && s.header.has(m.0, m.1)) {
                                p.apps_drag = Some(crate::launcher::AppsDrag {
                                    kind: crate::launcher::AppsDragKind::Group { name: sec.name.clone() },
                                    start: m, pos: m, grab: (m.0 - sec.header.x, m.1 - sec.header.y), on: false,
                                });
                                unsafe { SetCapture(p.surf.hwnd); }
                            }
                        }
                    }
                } else if b == 0 && matches!(a, Act::Vol | Act::AppVol(_) | Act::Bright | Act::CtlSlide(_) | Act::Slide(_) | Act::PlugSlide(_) | Act::UiSlide(_) | Act::PlugGrip(_) | Act::ModGrip(_) | Act::WinMove | Act::WinSize(_)) {
                    let mut c = POINT::default();
                    unsafe { let _ = GetCursorPos(&mut c); }
                    p.grab = (c.x - p.surf.x, c.y - p.surf.y);
                    if matches!(a, Act::WinSize(_)) { p.grab = (c.x, c.y); }
                    let (k, o) = (self.scale, (self.screen.left, self.screen.top));
                    p.base = R::new((p.surf.x - o.0) as f32 / k + M, (p.surf.y - o.1) as f32 / k + M, p.surf.w as f32 / k - 2.0 * M, p.surf.h as f32 / k - 2.0 * M);
                    if let Act::PlugGrip(id) = &a { p.carry = Some(crate::glide::Carry::new(id, p.mouse)); }
                    if let Act::ModGrip(m) = &a { p.carry = Some(crate::glide::Carry::new(&crate::settings::mod_key(*m), p.mouse)); p.base = R::new(p.mouse.0, p.mouse.1, 0.0, 0.0); }
                    p.drag = Some((r, a));
                    unsafe { SetCapture(p.surf.hwnd); }
                    self.on_move(h, x, y);
                }
            }
        }
        if clear_tip { self.untimer(T_APPS_TIP); }
        if let Some((group, target, rows, ic, rect, m)) = item_drag {
            if let Some(item) = self.apps_all().into_iter().find(|i| i.target == target) {
                if let Some(p) = self.pop.as_mut().filter(|p| p.surf.hwnd.0 as isize == h) {
                    p.apps_drag = Some(crate::launcher::AppsDrag {
                        kind: crate::launcher::AppsDragKind::Item { group, item, rows, ic, size: (rect.w, rect.h) },
                        start: m, pos: m, grab: (m.0 - rect.x, m.1 - rect.y), on: false,
                    });
                    unsafe { SetCapture(p.surf.hwnd); }
                }
            }
        }
        if let Some((hw, u, cap, sx, sy)) = tray_start {
            self.tray_drag_start(hw, u, crate::bar::TrayFrom::Pop, cap, sx, sy);
        }
    }

    pub fn on_up(&mut self, h: isize, b: u8, x: i32, y: i32) {
        if b == 0 && self.haul.as_ref().is_some_and(|d| d.owner == h) { return self.haul_poll(true); }
        if !self.away() && self.tray_drag_up(h, b, x, y) { return; }
        if h == self.dock.surf.hwnd.0 as isize { return self.dock_up(b, x, y); }
        if h == self.bar.surf.hwnd.0 as isize { return self.bar_up(b, x, y); }
        if self.plugin_drag_up(h, b, x, y) { return; }
        if self.is_isle(h) { return self.island_up(b, x, y); }
        let toast = self.is_toast(h);
        let Some(p) = (if toast { self.toast.as_mut() } else if self.is_pop(h) { self.pop.as_mut() } else { None }) else { return };
        if !accept_up(&p.kind, b, &mut p.prefs_pressed, p.drag.is_some()) { return; }
        p.mouse = p.surf.to_logical(x, y);
        if b == 1 && matches!(p.kind, Kind::Tray) {
            unsafe { if GetCapture() == p.surf.hwnd { let _ = ReleaseCapture(); } }
            let Some(menu) = self.tray_menu.as_mut() else { return };
            let Some(press) = menu.press.take() else { return };
            menu.at = Instant::now();
            if let Some(Act::Tray(hw, u)) = p.hit_act() {
                let pt = p.surf.screen_point(x, y);
                self.tray_send((hw, u), 1, tray::Phase::Up, pt, Some(press));
            }
            return;
        }
        if !toast && matches!(p.kind, Kind::Switcher) {
            let hit = p.hit_act();
            let press = self.switcher.mouse_press.take();
            match crate::switcher::confirm_mouse_release(press, b, hit.as_ref(), &self.switcher.items) {
                Some((crate::switcher::MouseTarget::Pick(_), idx)) => {
                    self.switcher.sel = idx;
                    self.switcher_commit();
                }
                Some((crate::switcher::MouseTarget::Close(_), idx)) => self.switcher_close_at(idx),
                None => {}
            }
            return;
        }
        (p.glance, p.glancing) = (None, 0);
        if let Some(q) = p.pull.take() {
            unsafe { let _ = ReleaseCapture(); }
            if q.on { return self.pull_drop(&q.key, x, y); }
            if !matches!(p.hit_act(), Some(Act::Kid(k)) if k == q.key) { return; }
        }
        if !toast && p.grip.is_some() {
            if b == 0 { self.grip_drop(); }
            return;
        }
        if !toast && b == 0 {
            if let Some(d) = p.apps_drag.take() {
                unsafe { let _ = ReleaseCapture(); }
                if d.on { return self.commit_apps_drag(d); }
            }
            if std::mem::take(&mut p.apps_drag_cancel) { return; }
        }
        if let Some((_, a)) = p.drag.take() {
            if let Some(c) = &mut p.carry { c.release(); }
            unsafe { let _ = ReleaseCapture(); }
            if text_focus(&a) {
                p.cursor.move_to(Motion::Click(p.mouse.0, p.mouse.1), true);
                return self.draw_pop();
            }
            if let Act::ModGrip(m) = a { return self.mod_drop(m, x, y); }
            if let Act::UiSlide(k) = a { return self.panel_slid(&k); }
            if let Act::PlugSlide(k) = a { return self.plug_slid(&k); }
            if matches!(a, Act::Slide(_) | Act::PlugGrip(_)) { let c = self.cfg.clone(); self.apply(&c); return; }
            if matches!(a, Act::WinMove | Act::WinSize(_)) { self.win_drop(&a); }
            if matches!(a, Act::WinSize(_)) { self.save_cfg(); }
            // 松手才告诉插件，拖的时候只在这边跟手
            if let Act::CtlSlide(id) = &a {
                let e = self.plugins.list.iter().find(|p| p.id == *id).and_then(|p| p.ctl.clone());
                if let Some(e) = e { self.plugins.act(self.ctl, id, if e.act.is_empty() { "control" } else { &e.act }, &e.value); }
            }
            return self.draw_pop();
        }
        let is_apps = !toast && matches!(p.kind, Kind::Apps);
        let m = p.mouse;
        let a = p.hit().map(|i| p.hits[i].1.clone());
        if let Kind::Folder(f) = &mut p.kind {
            if b != 0 || !f.release(a.as_ref()) { return; }
        }
        // 保存失败时草稿还属于原输入框：这次点击不能继续把焦点切走，否则密码会漏进别的字段
        if matches!(p.kind, Kind::Settings) && p.focus.is_some() && !matches!(&a, Some(Act::PlugFocus(k) | Act::PlugFieldDrop(k)) if Some(k) == p.focus.as_ref()) { if !self.commit() { return self.draw_pop(); } }
        if is_apps && b == 1 {
            if let Some(p) = &mut self.pop { p.tip_key.clear(); p.tip_ready = false; }
            self.untimer(T_APPS_TIP);
            if a.is_none() || matches!(&a, Some(Act::Keys(v)) if v.is_empty()) {
                let own_blank = {
                    let g = self.apps_geo.borrow();
                    g.own_tab && g.viewport.has(m.0, m.1)
                };
                if own_blank { return self.run(Act::Group(crate::launcher::Do::BlankMenu)); }
                return self.open_sub(vec![mi(t!("set.apps.add"), Act::AddApps)], x, y);
            }
        }
        let Some(a) = a else { return };
        if toast {
            let own = matches!(&self.toast, Some(Popup { kind: Kind::Toast(n), .. }) if n.plug().is_some());
            self.toast = None;
            // 应用的通知移除后会接着弹下一条，插件的没有这一步
            if own { self.timer(T_TOAST, 300); } else { self.untimer(T_TOAST); }
        }
        match (b, a) {
            (0, Act::PlugBar(..)) => {} // 仅由对应的左键按下、松开触发，取消拖动后不误点。
            (0, a) => self.run(a),
            (1, a @ Act::PlugBar(..)) => { self.cascade_current(&a, false); }
            (2, Act::SwitchPick(i) | Act::SwitchClose(i)) => self.switcher_close_at(i),
            (1, Act::Kid(k)) => self.kid_menu(&k, x, y),
            (1, Act::Group(crate::launcher::Do::Menu(n) | crate::launcher::Do::AddMenu(n) | crate::launcher::Do::ManageMenu(n) | crate::launcher::Do::Fold(n) | crate::launcher::Do::OpenFolder(n))) => self.run(Act::Group(crate::launcher::Do::Menu(n))),
            (1, Act::Tab(_)) if is_apps => {
                let gname = self.apps_geo.borrow().groups.iter().find(|s| s.sidebar && s.header.has(m.0, m.1)).map(|s| s.name.clone());
                if let Some(n) = gname { self.run(Act::Group(crate::launcher::Do::Menu(n))); }
            }
            (1, Act::App(t)) => {
                let n = self.apps_all().iter().find(|a| a.target == t).map(|a| a.label().to_owned()).unwrap_or_default();
                let star = if self.cfg.stars.contains(&t) { t!("apps.star.remove") } else { t!("apps.star.add") };
                let mut own = vec![mi(star, Act::Star(t.clone())), mi(t!("group.to"), Act::Group(crate::launcher::Do::To(t.clone()))).hint("›")];
                own.extend(self.cfg.groups.iter().filter(|g| g.items.contains(&t)).map(|g| mi(&t!("group.take", shorten(&g.name, 20)), Act::Group(crate::launcher::Do::Take(g.name.clone(), t.clone())))));
                let key = tasks::target_key(&t);
                let pinned = flat(&self.dock.items).any(|i| i.pinned && (i.target == t || i.key == key));
                // 分组里的文件：没有管理员运行、分类这些
                if !t.starts_with(crate::launcher::PREFIX) && self.cfg.groups.iter().any(|g| g.items.contains(&t)) {
                    let mut m = vec![];
                    if !n.is_empty() { m.push(head(&shorten(&n, 36))); }
                    m.push(mi(t!("menu.open"), Act::App(t.clone())));
                    if crate::drop::shell_label(&t).is_none() { m.push(mi(t!("menu.reveal"), Act::Launch("explorer.exe".into(), format!("/select,\"{t}\"")))); }
                    m.push(sep());
                    if pinned { m.push(mi(t!("menu.unpin"), Act::Unpin(key))); } else if !t.starts_with("\\\\") && crate::dock::can_pin(&t) { m.push(mi(t!("menu.pin"), Act::PinApp(n, t.clone()))); }
                    m.push(mi(t!("menu.icon"), Act::PickIcon(t.clone())));
                    if self.cfg.image(&t).is_some() { m.push(mi(t!("menu.icon.reset"), Act::ClearIcon(t.clone()))); }
                    m.push(sep());
                    m.extend(own);
                    return self.open_sub(m, x, y);
                }
                let mut m = vec![];
                if !n.is_empty() { m.push(head(&shorten(&n, 36))); }
                m.extend([
                    mi(t!("menu.open"), Act::App(t.clone())), mi(t!("menu.admin"), Act::Launch(format!("runas:{t}"), String::new())),
                ]);
                if let Some(loc) = tasks::reveal_path(&t) {
                    m.push(mi(t!("menu.open_location"), Act::Launch("explorer.exe".into(), format!("/select,\"{loc}\""))));
                }
                m.extend([
                    sep(),
                    if pinned { mi(t!("menu.unpin"), Act::Unpin(key.clone())) } else { mi(t!("menu.pin"), Act::PinApp(n, t.clone())) },
                    mi(t!("window.placement"), Act::WindowRule(key.clone())).hint("›"),
                    mi(t!("menu.kind"), Act::KindMenu(t.clone())).hint("›"),
                ]);
                m.extend(own);
                m.push(mi(t!("menu.icon"), Act::PickIcon(t.clone())));
                if self.cfg.image(&t).is_some() { m.push(mi(t!("menu.icon.reset"), Act::ClearIcon(t.clone()))); }
                m.extend([sep(), mi(t!("menu.apps.hide"), Act::AppsHide(t))]);
                self.open_sub(m, x, y);
            }
            (1, a @ (Act::NoteOpen(..) | Act::NoteGroup(_))) if !toast => {
                let list = notify::LIST.lock().unwrap().clone();
                let n = match &a { Act::NoteOpen(id, ..) => list.iter().find(|n| n.id == *id), Act::NoteGroup(k) => list.iter().find(|n| crate::center::group_key(n) == k), _ => None };
                let Some(n) = n else { return };
                let key = crate::center::group_key(n).to_string();
                let ids: Vec<u32> = list.iter().filter(|x| crate::center::group_key(x) == key).map(|x| x.id).collect();
                let m = vec![
                    head(&shorten(&n.app, 30)), mi(t!("menu.app.open"), n.act()), mi(t!("menu.note.clear"), Act::NoteDel(n.id)), mi(&t!("menu.note.clear_app", ids.len()), Act::NoteDelMany(ids)), sep(),
                    mi(t!("menu.note.mute"), Act::NoteMute(key.clone())).check(self.cfg.mutes.contains(&key)), mi(t!("menu.note.system"), l("ms-settings:notifications")),
                ];
                self.open_sub(m, x, y);
            }
            (2, Act::Activate(h)) => self.run(Act::CloseWin(h)),
            _ => {}
        }
    }

    fn slide(&mut self, a: &Act, v: f32) {
        match a {
            Act::AppVol(key) => {
                if let Some(m) = self.pop.as_mut().and_then(|p| p.mixer.as_mut()) {
                    m.change(key, crate::mixer::Change::Volume(v));
                }
            }
            Act::Vol => {
                if let Some(x) = &self.audio { x.set(v); }
                self.st.vol = Some((v, false));
            }
            Act::Bright => {
                sys::set_brightness(v);
                if let Some(i) = app::INFO.lock().unwrap().as_mut() { i.bright = Some(v); }
            }
            Act::Slide(k) => {
                let Some((x, lo, hi)) = self.cfg.num(k) else { return };
                let step = if *k == "dock_dot_opacity" { 0.01 } else if *k == "switcher_delay" { 10.0 } else if hi - lo > 3.0 { 1.0 } else { 0.05 };
                let n = ((lo + v * (hi - lo)) / step).round() * step;
                // 值没变就不重绘，拖动更省 CPU
                if (*x - n).abs() < 0.001 { return; }
                *x = (n * 100.0).round() / 100.0;
                (self.g.alpha, self.g.blur) = (self.cfg.alpha, self.cfg.blur);
                // 只改 Dock 的尺寸：顶栏不受影响
                if matches!(*k, "icon" | "gap" | "divider_width" | "dock_visible" | "dock_w" | "dock_h" | "margin" | "radius" | "mag_scale") {
                    self.relay_dock = true;
                    return self.row_soon(k);
                }
                if *k == "speed" {
                    crate::fx::SPEED.store((self.cfg.rate() * 100.0) as u32, std::sync::atomic::Ordering::Relaxed);
                    self.pop_fx();
                    return self.row_soon(k);
                }
                if k.starts_with("switcher_") { return self.row_soon(k); }
                if k.starts_with("group_") || k.starts_with("apps_") {
                    if matches!(self.prefs, Some(Popup { kind: Kind::Apps, .. })) {
                        self.in_prefs(|a| a.pop_soon());
                    }
                    self.each(|a| if matches!(a.pop, Some(Popup { kind: Kind::Apps, .. })) { a.pop_soon(); });
                    return self.row_soon(k);
                }
                self.relay = true;
            }
            Act::PlugSlide(k) => self.plug_slide(k, v),
            Act::CtlSlide(id) => if let Some(e) = self.plugins.list.iter_mut().find(|p| p.id == *id).and_then(|p| p.ctl.as_mut()) { e.value = format!("{:.0}", v * 100.0); },
            Act::UiSlide(k) => self.panel_slide(k, v),
            Act::ModGrip(m) => return self.mod_drag(*m),
            // 这里只排先后，画面等下一帧
            Act::PlugGrip(id) => {
                let Some(p) = &mut self.pop else { return };
                let (m, Some(c)) = (p.mouse, &mut p.carry) else { return };
                c.nudge(m);
                let Some(n) = c.nth() else { return };
                let row = self.plugins.row(id);
                let Some(w) = self.plugins.list.iter().find(|p| p.id == *id).map(|p| p.place) else { return };
                let ids = self.plugins.lineup(&self.cfg.plug_line(), w);
                if ids.len() != row.len() { return; }
                if let Some(to) = ids.get(n.min(ids.len().max(1) - 1)).map(|i| self.plugins.list[*i].id.clone()).filter(|t| t != id) { self.plug_move(id, &to); self.draw_bars(); }
                return;
            }
            _ => {}
        }
        self.pop_soon();
    }

    pub fn pop_wheel(&mut self, d: i32) {
        if d == 0 { return; }
        if matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) {
            return self.switcher_wheel(d);
        }
        let folder_active = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
        let Some(p) = &mut self.pop else { return };
        // 正拖着滚动条时以拖的为准
        if p.grip.is_some() { return; }
        if let Some(mix) = &p.mixer {
            if p.drag.is_some() { return; }
            if mix.wheel(p.mouse, d) {
                p.go.cancel_wheel();
                p.stale = true;
                return;
            }
            mix.list.cancel_wheel();
        }
        if matches!(p.kind, Kind::Clock) {
            let months = p.go.wheel_notches(d);
            if months == 0 { return; }
            p.month -= months;
            p.cal_day = None;
            return self.pop_soon();
        }
        if matches!(p.kind, Kind::Settings) { return self.glide.wheel_input(p.scroll, p.max, d); }
        let (now, max) = if folder_active { (p.folder_scroll, p.folder_max) } else { (p.scroll, p.max) };
        p.go.wheel_input(now, max, d);
        p.stale = true;
        if matches!(p.kind, Kind::Menu(_)) && p.max > 0.0 {
            p.sel = 0;
            p.child = None;
            p.child_at = None;
            self.cancel_menu_sub();
        } else if matches!(p.kind, Kind::Apps) {
            p.tip_key.clear();
            p.tip_ready = false;
            self.untimer(T_APPS_TIP);
        }
    }

    pub fn pop_key(&mut self, k: u16) {
        clear_space_ate();
        let (panel_live, stale, sel_act, esc_act) = (self.panel_input_live().is_some(), self.panel_stale(), self.panel_sel_act(), self.panel_esc_act());
        let opt_sel = sel_act.is_some();
        let has_input = self.panel_input().is_some();
        let Some(p) = &mut self.pop else { return };
        let key = VIRTUAL_KEY(k);
        if let Some(guide) = p.guide.as_deref().filter(|g| !g.paused) {
            if let Some(action) = guide.key(key) { self.setting(Act::Guide(action)); }
            return;
        }
        let multiline = matches!(p.kind, Kind::Settings) && p.focus.as_deref() == Some(crate::feedback::FOCUS);
        let editing = match p.kind {
            Kind::Settings => p.focus.is_some(),
            Kind::LaunchSettings(_) => true,
            Kind::Apps => crate::launcher::naming(p) || p.sel_all || !p.query.is_empty() && p.sel == 0,
            Kind::Panel(_) => has_input,
            Kind::Wifi => p.page.is_some(),
            _ => false,
        };
        if editing && (matches!(key, VK_LEFT | VK_RIGHT | VK_HOME | VK_END) || multiline && matches!(key, VK_UP | VK_DOWN)) {
            if p.sel_all { p.edit_query(Edit::SelectAll); }
            p.cursor.move_to(Motion::Key(key), unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0);
            self.draw_pop();
            return self.apps_focus();
        }
        let erase = if key == VK_DELETE { Edit::Delete } else { Edit::Back(unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0) };
        match (key, &p.kind) {
            (VK_TAB, Kind::LaunchSettings(d)) => { let next = d.focus.next(); self.run(Act::LaunchField(next)); }
            (VK_BACK | VK_DELETE, Kind::LaunchSettings(_)) => self.edit_launch(erase),
            (VK_RETURN, Kind::LaunchSettings(_)) => self.run(Act::LaunchSave),
            (_, Kind::Switcher) => self.switcher_key(k),
            (VK_RETURN, Kind::Settings) if p.focus.as_deref() == Some(crate::settings::FIND) => { if !p.found.is_empty() { let i = p.sel; if self.commit() { self.setting(Act::Jump(i)); } } }
            (VK_ESCAPE, Kind::Settings) if p.focus.as_deref() == Some(crate::settings::FIND) => { p.unfind(); p.scroll = 0.0; self.commit(); }
            (VK_DOWN | VK_UP, Kind::Settings) if p.finding && !p.found.is_empty() => {
                let n = p.found.len();
                p.sel = if k == VK_DOWN.0 { (p.sel + 1).min(n - 1) } else { p.sel.saturating_sub(1) };
                self.find_show();
            }
            (VK_RETURN, Kind::Settings) if multiline => self.edit(Edit::Insert("\n")),
            (VK_BACK | VK_DELETE, Kind::Settings) if editing => self.edit(erase),
            (VK_ESCAPE, Kind::Settings) if !editing && p.page.as_deref().and_then(crate::store::detail_id).is_some() => {
                self.setting(Act::PlugPage(crate::store::PAGE.into()));
            }
            (VK_ESCAPE, Kind::Settings) if p.focus.as_deref() == Some(crate::settings::CLOCK_FORMAT) => {
                p.draft = None;
                self.commit();
            }
            (VK_RETURN | VK_ESCAPE, Kind::Settings) => { self.commit(); }
            // 应用面板方向键导航（非起名输入模式）
            (VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN, Kind::Apps) if !crate::launcher::naming(p) => self.apps_nav_key(k),
            // 正在给分组勾选应用：方向键选中时回车切换该项，否则勾选搜到的第一个，没在搜索就是选完了
            (VK_RETURN, Kind::Apps) if crate::launcher::picking(p).is_some() => {
                if p.sel > 0 {
                    let act = self.apps_geo.borrow().nav.get(p.sel - 1).map(|n| n.act.clone());
                    if let Some(a) = act { return self.run(a); }
                }
                let (n, q) = (crate::launcher::picking(p).unwrap_or("").to_string(), std::mem::take(&mut p.query));
                p.clear_query();
                if q.trim().is_empty() { return self.group_do(crate::launcher::Do::Done); }
                (p.scroll, p.sel) = (0.0, 0);
                match self.pick_first(&q) { Some(t) => self.group_do(crate::launcher::Do::Put(n, t)), None => self.draw_pop() }
            }
            (VK_ESCAPE, Kind::Apps) if crate::launcher::picking(p).is_some() && !p.query.is_empty() => { p.clear_query(); (p.scroll, p.sel) = (0.0, 0); self.draw_pop(); }
            // 正在给分组起名
            (VK_ESCAPE, Kind::Apps) if p.page.is_some() => { p.page = None; p.clear_query(); p.sel = 0; self.draw_pop(); self.apps_focus(); }
            (VK_RETURN, Kind::Apps) if p.page.is_some() => self.group_named(),
            (VK_ESCAPE, Kind::Apps) if p.folder.is_some() => { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; p.sel = 0; self.draw_pop(); }
            (VK_ESCAPE, Kind::Apps) if !p.query.is_empty() => { p.clear_query(); (p.scroll, p.sel) = (0.0, 0); self.draw_pop(); }
            (VK_ESCAPE, Kind::Panel(_)) if panel_live && esc_act.is_some() => {
                if let Some(a) = esc_act { return self.panel_set(&a, ""); }
            }
            (VK_ESCAPE, Kind::Panel(_)) if panel_live && !p.query.is_empty() => {
                p.clear_query();
                let picked = p.sel > 0;
                (p.scroll, p.sel, p.sel_all) = (0.0, 0, false);
                if let Some(a) = sel_act.filter(|_| picked) { self.panel_set_ex(&a, "", false); }
                self.panel_input_send_now();
                self.draw_pop();
                self.apps_focus();
            }
            (VK_BACK | VK_DELETE, Kind::Panel(_)) if has_input => {
                p.edit_query(erase);
                if panel_live {
                    let picked = p.sel > 0;
                    (p.scroll, p.sel) = (0.0, 0);
                    if let Some(a) = sel_act.filter(|_| picked) { self.panel_set_ex(&a, "", false); }
                    self.panel_input_queue();
                }
                self.draw_pop();
                self.apps_focus();
            }
            (VK_DOWN | VK_UP, Kind::Panel(_)) if panel_live => {
                let (next, sel_payload, bounds) = {
                    let nav = self.panel_nav.borrow();
                    let n = nav.len();
                    if n == 0 { return; }
                    let next = crate::panel::step_nav(p.sel, n, k == VK_DOWN.0, opt_sel);
                    let payload = if next == 0 { String::new() } else { match nav[next - 1].preview.as_ref() { Some(Act::Ui(s)) => s.clone(), _ => String::new() } };
                    let bounds = (next > 0).then(|| (nav[next - 1].y_top, nav[next - 1].y_bot));
                    (next, payload, bounds)
                };
                p.sel = next;
                if let Some((yt, yb)) = bounds {
                    p.mouse = (-1.0, -1.0);
                    p.skip_move = Some(crate::dock::cursor_pt());
                    // 自动滚到选中行可见，并夹紧到可滚范围
                    let vh = (p.surf.h as f32 / self.scale - 2.0 * M - 20.0).max(60.0);
                    if yt < p.scroll { p.scroll = yt.max(0.0); }
                    else if yb > p.scroll + vh { p.scroll = (yb - vh).max(0.0); }
                    p.scroll = p.scroll.clamp(0.0, p.max.max(0.0));
                } else {
                    p.scroll = 0.0;
                }
                if let Some(a) = sel_act { self.panel_set(&a, &sel_payload); } else { self.draw_pop(); }
            }
            (VK_SPACE, Kind::Panel(_)) if panel_live && opt_sel && p.sel > 0 => {
                let plain = unsafe { GetKeyState(VK_CONTROL.0 as i32) >= 0 && GetKeyState(VK_MENU.0 as i32) >= 0 && GetKeyState(VK_SHIFT.0 as i32) >= 0 };
                if plain {
                    let prev = self.panel_nav.borrow().get(p.sel - 1).and_then(|n| n.preview.clone());
                    if let Some(a) = prev {
                        let hw = p.surf.hwnd.0 as isize;
                        SPACE_ATE.with(|b| b.set(Some(hw)));
                        return self.run(a);
                    }
                }
            }
            (VK_RETURN, Kind::Panel(_)) => {
                // 要先选行的面板：没选中时回车是提交输入框，不去动看不出选中的首行
                if panel_live && !(opt_sel && p.sel == 0) {
                    if p.sel == 0 && stale {
                        if self.panel_in.is_some() { self.panel_input_send_now(); self.draw_pop(); }
                        return;
                    }
                    let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                    let idx = if p.sel > 0 { p.sel - 1 } else { 0 };
                    let (has_row, picked) = {
                        let nav = self.panel_nav.borrow();
                        (nav.get(idx).is_some(), nav.get(idx).and_then(|n| if shift { n.aux.clone() } else { Some(n.act.clone()) }))
                    };
                    if let Some(a) = picked { return self.run(a); }
                    if shift && has_row { return; }
                    if !p.query.trim().is_empty() { if let Some(a) = self.panel_input() { self.panel_act(&a); } }
                } else if !p.query.trim().is_empty() {
                    if let Some(a) = self.panel_input() { self.panel_act(&a); }
                }
            }
            (VK_ESCAPE, Kind::Wifi) if p.page.is_some() => { p.page = None; p.clear_query(); self.draw_pop(); }
            (VK_BACK | VK_DELETE, Kind::Wifi) if editing => { p.edit_query(erase); self.draw_pop(); }
            (VK_RETURN, Kind::Wifi) => self.wifi_do(&crate::wifi::Do::Join),
            (VK_ESCAPE | VK_LEFT, Kind::Menu(_)) if p.child.is_some() => {
                if p.child.as_deref().is_some_and(|c| c.child.is_none()) {
                    p.child = None;
                    p.child_at = None;
                    self.cancel_menu_sub();
                    self.draw_pop();
                } else if let Some(parent_h) = p.deepest_parent_hwnd() {
                    self.in_pop_child(parent_h, |a| {
                        if let Some(p) = &mut a.pop { p.child = None; p.child_at = None; }
                        a.cancel_menu_sub();
                        a.draw_pop();
                    });
                }
            }
            (VK_DOWN | VK_UP | VK_RIGHT | VK_RETURN, Kind::Menu(_)) if p.child.is_some() => {
                let leaf_h = p.deepest_hwnd();
                self.in_pop_child(leaf_h, |a| a.pop_key(k));
            }
            (VK_RIGHT, Kind::Menu(v)) if p.child.is_none() => {
                if let Some(a) = p.sel.checked_sub(1).and_then(|i| v.get(i)).map(|i| i.act.clone()) {
                    self.cascade_current(&a, true);
                }
            }
            (VK_ESCAPE, _) => self.close_pop(),
            (VK_BACK | VK_DELETE, Kind::Apps) => {
                let is_naming = crate::launcher::naming(p);
                p.edit_query(erase);
                if !is_naming { p.scroll = 0.0; }
                p.sel = 0;
                self.draw_pop();
                self.apps_focus();
            }
            (VK_RETURN, Kind::Apps) => {
                if p.sel > 0 {
                    let act = self.apps_geo.borrow().nav.get(p.sel - 1).map(|n| n.act.clone());
                    if let Some(a) = act { return self.run(a); }
                }
                let in_folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
                if in_folder {
                    let act = self.apps_geo.borrow().nav.first().map(|n| n.act.clone());
                    if let Some(a) = act { self.run(a); }
                    return;
                }
                let q = self.pop.as_ref().map(|p| p.query.clone()).unwrap_or_default();
                if let Some(t) = self.apps_first(&q) { return self.run(Act::App(t)); }
                // 没有应用，只有插件的结果
                let act = self.apps_geo.borrow().nav.first().map(|n| n.act.clone()).filter(|_| !q.trim().is_empty());
                if let Some(a) = act { self.run(a); }
            }
            (VK_DOWN | VK_UP, Kind::Menu(v)) => {
                p.go.cancel_wheel();
                let ok: Vec<usize> = v.iter().enumerate().filter(|i| i.1.kind == 0 && i.1.on).map(|i| i.0 + 1).collect();
                if ok.is_empty() { return; }
                let i = ok.iter().position(|x| *x == p.sel);
                let n = ok.len();
                p.sel = ok[match (i, k == VK_DOWN.0) { (None, true) => 0, (None, false) => n - 1, (Some(i), true) => (i + 1) % n, (Some(i), false) => (i + n - 1) % n }];
                p.mouse = (-1.0, -1.0);
                self.draw_pop();
            }
            (VK_RETURN, Kind::Menu(v)) => if let Some(a) = p.sel.checked_sub(1).and_then(|i| v.get(i)).map(|i| i.act.clone()) { self.run(a) },
            _ => {}
        }
    }
    pub fn pop_char(&mut self, c: u16) {
        if (c < 32 && !matches!(c, 1 | 3 | 6 | 22 | 24 | 25 | 26)) || c == 127 { return; }
        let Some(p) = self.pop.as_ref() else { return };
        if c == 6 {
            if matches!(p.kind, Kind::Settings) { self.setting(Act::PlugFocus(crate::settings::FIND.into())); }
            return;
        }
        let Some(ch) = p.cursor.decode(c) else { return };
        let command = match c {
            1 => Some(Edit::SelectAll), 3 => Some(Edit::Copy), 24 => Some(Edit::Cut),
            25 => Some(Edit::Redo), 26 => Some(Edit::Undo), _ => None,
        };
        if matches!(p.kind, Kind::Settings | Kind::LaunchSettings(_)) {
            let launch = matches!(p.kind, Kind::LaunchSettings(_));
            if !launch && p.focus.is_none() { return; }
            let edit = if launch { Self::edit_launch } else { Self::edit };
            if let Some(action) = command { edit(self, action); }
            else if c == 22 {
                let multiline = p.focus.as_deref() == Some(crate::feedback::FOCUS);
                let mut t = if multiline { tasks::clip_all() } else { tasks::clip_text() };
                t.retain(|c| multiline && c == '\n' || !c.is_control());
                edit(self, Edit::Insert(&t));
            } else if !ch.is_control() { edit(self, Edit::Insert(ch.encode_utf8(&mut [0; 4]))); }
            return;
        }
        if matches!(p.kind, Kind::Wifi) {
            if c == 1 && p.page.is_some() {
                if let Some(p) = &mut self.pop { p.edit_query(Edit::SelectAll); }
                return self.draw_pop();
            }
            return self.wifi_type(c);
        }
        let typing = self.panel_input().is_some();
        let live_panel = typing && self.panel_input_live().is_some();
        let stale = live_panel && self.panel_stale();
        let sel_act = self.panel_sel_act().filter(|_| live_panel);
        let opt_sel = sel_act.is_some();
        if let Some(p) = &mut self.pop {
            if matches!(p.kind, Kind::Apps) {
                if c == 3 { p.edit_query(Edit::Copy); return; }
                if c == 1 {
                    p.sel_all = !p.query.is_empty();
                    self.draw_pop();
                    return;
                }
                let is_naming = crate::launcher::naming(p);
                if let Some(action) = command { p.edit_query(action); }
                else if c == 22 { p.edit_query(Edit::Insert(&tasks::clip_text())); }
                else { p.edit_query(Edit::Insert(ch.encode_utf8(&mut [0; 4]))); }
                if !is_naming {
                    p.scroll = 0.0;
                    if crate::launcher::picking(p).is_none() { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; }
                }
                p.sel = 0;
                self.draw_pop();
                self.apps_focus();
            } else if typing {
                if c == 32 {
                    let hw = p.surf.hwnd.0 as isize;
                    if SPACE_ATE.with(|b| if b.get() == Some(hw) { b.set(None); true } else { false }) { return; }
                }
                if c == 1 {
                    if live_panel { p.sel_all = !p.query.is_empty(); self.draw_pop(); }
                    return;
                }
                if c == 3 {
                    if live_panel {
                        if p.sel_all || p.cursor.selected(&p.query) {
                            p.edit_query(Edit::Copy);
                        } else if p.sel > 0 || !stale && !opt_sel {
                            let idx = if p.sel > 0 { p.sel - 1 } else { 0 };
                            let copy = self.panel_nav.borrow().get(idx).map(|n| n.copy.clone()).unwrap_or_default();
                            if !copy.is_empty() { tasks::copy_text(&copy); }
                        }
                    }
                    return;
                }
                if let Some(action) = command { p.edit_query(action); }
                else if c == 22 { p.edit_query(Edit::Insert(&tasks::clip_text())); }
                else { p.edit_query(Edit::Insert(ch.encode_utf8(&mut [0; 4]))); }
                if live_panel {
                    let picked = p.sel > 0;
                    (p.scroll, p.sel) = (0.0, 0);
                    if let Some(a) = sel_act.filter(|_| picked) { self.panel_set_ex(&a, "", false); }
                    self.panel_input_queue();
                }
                self.draw_pop();
                self.apps_focus();
            }
        }
    }

    pub fn run(&mut self, a: Act) {
        // 留在面板内的操作
        match &a {
            Act::Vol | Act::AppVol(_) | Act::Bright | Act::CtlSlide(_) | Act::Slide(_) | Act::PlugSlide(_) | Act::UiSlide(_) | Act::PlugGrip(_) | Act::ModGrip(_) | Act::WinMove | Act::WinSize(_) | Act::None => return,
            Act::Guide(_) | Act::ResetOption(_) => return self.setting(a),
            Act::Donors(_) => return self.setting(a),
            Act::Bug(k) => { crate::feedback::act(*k, &self.cfg); return self.draw_pop(); }
            Act::Update(k) => return self.update_do(*k, true),
            // 自己的更新横幅，不在系统的通知列表里
            Act::NoteOpen(i, ..) if crate::update::own_note(*i) => return self.update_open(*i),
            Act::PlugPage(_) if !matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) => { self.close_pop(); self.open_prefs(); return self.in_prefs(|s| s.setting(a)); }
            Act::PlugBar(id, r) => {
                let Some(i) = self.bar_menu_plugin(id) else { return self.close_pop() };
                if !self.activate_bar_plugin(i, *r) { self.cascade_current(&a, false); }
                return;
            }
            Act::PlugSub(_) => { self.cascade_current(&a, false); return; }
            Act::PlugPanel(id, at) => {
                if matches!(&self.pop, Some(Popup { kind: Kind::Control, .. })) { self.step_out(); }
                self.close_pop();
                if self.plugins.list.iter().any(|p| p.id == *id && p.on && p.panel == "custom") {
                    self.open_panel(id, *at);
                }
                return;
            }
            Act::Ui(x) => { let x = x.clone(); return self.panel_act(&x); }
            Act::PlugCtl(id) => {
                let id = id.clone();
                let e = self.plugins.list.iter_mut().find(|p| p.id == id).and_then(|p| p.ctl.as_mut());
                // 开关先亮起来，插件随后会给出真正的状态
                let (act, t) = match e { Some(e) => { if let Some(on) = &mut e.on { *on = !*on; } (e.act.clone(), e.on.map_or("", |on| if on { "1" } else { "0" })) } None => (String::new(), "") };
                self.plugins.act(self.ctl, &id, if act.is_empty() { "control" } else { &act }, t);
                return self.draw_pop();
            }
            Act::UiSet(x, v) => {
                let (x, v) = (x.clone(), v.clone());
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) {
                    self.close_pop_ex(false);
                    std::mem::swap(&mut self.pop, &mut self.sub);
                    self.panel_set_ex(&x, &v, false);
                    std::mem::swap(&mut self.pop, &mut self.sub);
                    return;
                }
                return self.panel_set(&x, &v);
            }
            Act::UiDrop(act, opts, cur) => {
                let Some(p) = &self.pop else { return };
                let r = p.hit().map(|i| p.hits[i].0).unwrap_or_default();
                let at = At::Point(
                    (p.surf.x - self.screen.left) as f32 / self.scale + r.x,
                    (p.surf.y - self.screen.top) as f32 / self.scale + r.y + r.h + 4.0,
                );
                let v = opts.iter().map(|opt| mi(opt, Act::UiSet(act.clone(), opt.clone())).check(opt == cur)).collect();
                return self.open_sub_at(v, at);
            }
            Act::UiAt(x, r, k) => {
                let m = self.pop.as_ref().map_or((0.0, 0.0), |p| p.mouse);
                let (x, v) = (x.clone(), format!("{:.0},{:.0}", (m.0 - r.x) / k, (m.1 - r.y) / k));
                return self.panel_set(&x, &v);
            }
            Act::KeepOnBar(id) => {
                if self.cfg.bar_keep.contains(id) { self.cfg.bar_keep.retain(|p| p != id); }
                else { self.cfg.bar_more.retain(|p| p != id); self.cfg.bar_keep.push(id.clone()); }
                self.save_cfg();
                self.close_pop();
                self.each(|a| a.bar.dirty = true);
                return;
            }
            // 没有面板的插件只收起提醒；面板已经开着就不动
            Act::PlugOpen(id) => {
                let id = id.clone();
                if matches!(&self.pop, Some(Popup { kind: Kind::Settings, .. })) {
                    // 设置窗口的事件在 in_prefs 中分发。先换回普通弹窗槽，保留设置窗口。
                    return self.in_prefs(|a| a.run(Act::PlugOpen(id)));
                }
                if self.plugins.list.iter().any(|p| p.id == id && !p.panel.is_empty()) && self.on_pop(|a| a.panel_id()).as_ref() != Some(&id) { self.open_plugin(&id); }
                return;
            }
            Act::SoundFold | Act::Mixer | Act::AppMute(..) => {
                if let Some(p) = &mut self.pop {
                    match &a {
                        Act::SoundFold => self.cfg.sound_folded = !self.cfg.sound_folded,
                        Act::Mixer => {
                            self.cfg.mixer_open = p.mixer.is_none();
                            p.mixer = self.cfg.mixer_open.then(|| crate::mixer::Mixer::open(self.ctl));
                        }
                        Act::AppMute(key, mute) => if let Some(m) = &mut p.mixer { m.change(key, crate::mixer::Change::Mute(*mute)); },
                        _ => {}
                    }
                }
                if !matches!(a, Act::AppMute(..)) { self.save_cfg(); }
                return self.draw_pop();
            }
            Act::Mute => { if let (Some(x), Some((_, m))) = (&self.audio, self.st.vol) { x.mute(!m); } return; }
            Act::Wifi | Act::Bt => {
                let wifi = matches!(a, Act::Wifi);
                let cur = app::INFO.lock().unwrap().as_ref().and_then(|i| if wifi { i.wifi } else { i.bt });
                if let Some(c) = cur { self.bg(move || sys::set_radio(wifi, !c)); }
                return;
            }
            Act::Wlan(d) => { let d = d.clone(); return self.wifi_do(&d); }
            Act::Bluetooth(d) => return self.bluetooth_do(d.clone()),
            Act::Dark => { sys::set_dark(!sys::dark()); return; }
            Act::Output(id) => { sys::set_output(id); return; }
            Act::Media(c) => { let c = *c; if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) { self.close_pop(); } self.bg(move || sys::media_cmd(c)); return; }
            Act::PreviewMedia(h, c) => {
                let (h, c) = (*h, *c);
                if let Some(w) = self.wins.iter().find(|w| w.hwnd == h) { let (exe, aumid) = (w.exe.clone(), w.aumid.clone()); self.bg(move || crate::media::win_cmd(&exe, &aumid, c)); }
                return;
            }
            Act::NoteDel(i) if !matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) => { notify::send(notify::Cmd::Remove(*i)); return; }
            Act::NoteDelMany(v) if !matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) => { notify::send(notify::Cmd::RemoveMany(v.clone())); return; }
            Act::NoteGroup(k) => { if !self.note_open.remove(k) { self.note_open.insert(k.clone()); } return self.draw_pop(); }
            Act::StarExpand => {
                if let Some(p) = &mut self.pop { p.stars_expanded = !p.stars_expanded; }
                return self.draw_pop();
            }
            Act::Star(target) => {
                if self.cfg.stars.contains(target) { self.cfg.stars.retain(|t| t != target); }
                else { self.cfg.stars.push(target.clone()); }
                self.cfg.save();
                self.close_pop();
                return self.draw_pop();
            }
            Act::AppsTab(i) => {
                if let Some(p) = &mut self.pop { p.category = Some(*i); }
                if let Some(p) = &mut self.pop { p.page = None; p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; p.clear_query(); (p.scroll, p.sel) = (0.0, 0); p.tip_key.clear(); p.tip_ready = false; }
                self.untimer(T_APPS_TIP);
                return self.draw_pop();
            }
            Act::TrayEdit => { if let Some(p) = &mut self.pop { p.tab ^= 1; } return self.draw_pop(); }
            Act::TrayKeep(..) | Act::TrayAuto => {
                if let Act::TrayKeep(k, on) = &a { self.cfg.keep_tray(k, *on, &crate::tray::snap(|_| true)); } else { self.cfg.trays.clear(); self.cfg.tray_order.clear(); }
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) { self.close_pop(); }
                self.cfg.save();
                self.draw_bars();
                self.draw_prefs();
                return self.draw_pop();
            }
            Act::Group(d) => {
                let d = d.clone();
                // 从右键菜单里点的：先收起菜单，面板留着（To / SortMenu 是展开下一级）
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) && !matches!(d, crate::launcher::Do::To(_) | crate::launcher::Do::SortMenu(_)) { self.close_pop(); }
                return self.group_do(d);
            }
            Act::AppsJump(y) => return self.pop_roll(*y),
            Act::InputFocus => { self.draw_pop(); return self.apps_focus(); }
            Act::LaunchField(_) | Act::LaunchReset | Act::LaunchSave | Act::LaunchCancel => return self.launch_action(&a),
            Act::AppsFocus => {
                let cancel_inline = self.pop.as_ref().is_some_and(|p| crate::launcher::naming(p) && !self.search_is_naming(p));
                if let Some(p) = &mut self.pop {
                    if cancel_inline { p.page = None; p.clear_query(); }
                    p.sel_all = false;
                    p.sel = 0;
                    unsafe { let _ = SetForegroundWindow(p.surf.hwnd); let _ = SetFocus(Some(p.surf.hwnd)); }
                }
                self.draw_pop();
                return self.apps_focus();
            }
            Act::AppsClear => { if let Some(p) = &mut self.pop { p.clear_query(); (p.scroll, p.sel) = (0.0, 0); } return self.draw_pop(); }
            Act::KindMenu(_) => {
                self.cascade_current(&a, false);
                return;
            }
            Act::AppsViews => {
                let c = self.view();
                let v: Vec<Mi> = std::iter::once(head(t!("menu.view.title"))).chain(crate::launcher::VIEWS.iter().enumerate().map(|(i, n)| mi(crate::lang::tr(n), Act::AppsView(i as u8)).check(c == i as u8))).chain([sep(), mi(t!("menu.view.more"), Act::Goto(crate::settings::APPS))]).collect();
                let m = self.pop.as_ref().map(|p| p.mouse).unwrap_or_default();
                return self.open_sub(v, (m.0 * self.scale) as i32, (m.1 * self.scale) as i32);
            }
            Act::AppsSortMenu => {
                let cur = self.cfg.apps_sort;
                let v = vec![
                    head(t!("apps.sort.title")),
                    mi(t!("apps.sort.name"), Act::AppsSort(0)).check(cur == 0),
                    mi(t!("apps.sort.name_desc"), Act::AppsSort(1)).check(cur == 1),
                    mi(t!("apps.sort.freq"), Act::AppsSort(2)).check(cur == 2),
                    mi(t!("apps.sort.recent"), Act::AppsSort(3)).check(cur == 3),
                ];
                let m = self.pop.as_ref().map(|p| p.mouse).unwrap_or_default();
                return self.open_sub(v, (m.0 * self.scale) as i32, (m.1 * self.scale) as i32);
            }
            Act::AppsSort(i) => {
                self.cfg.apps_sort = (*i).min(3);
                self.cfg.save();
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) { self.close_pop(); }
                for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                    if matches!(p.kind, Kind::Apps) { (p.scroll, p.sel) = (0.0, 0); }
                }
                return self.draw_pop();
            }
            Act::Tab(i) if matches!(self.pop, Some(Popup { kind: Kind::Apps | Kind::Monitor, .. })) => { if let Some(p) = &mut self.pop { (p.tab, p.scroll, p.page) = (*i, 0.0, None); p.clear_query(); } return self.draw_pop(); }
            Act::Goto(i) => { let i = *i; self.sub = None; if !matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) { self.leave = true; self.close_pop(); } self.open_prefs(); return self.in_prefs(|s| s.setting(Act::Tab(i))); }
            Act::Monitor => {
                let w = (self.screen.right - self.screen.left) as f32 / self.scale;
                let at = match &self.pop { Some(Popup { kind: Kind::Control, at, .. }) => *at, _ => At::BelowRight(w - 8.0) };
                self.close_pop();
                return self.open_monitor(at);
            }
            Act::NoteClear => { notify::send(notify::Cmd::Clear); return; }
            Act::Month(d) => { if let Some(p) = &mut self.pop { p.month += d; p.cal_day = None; } return self.draw_pop(); }
            Act::CalDay(day) => { if let Some(p) = &mut self.pop { p.cal_day = Some(*day); } return self.draw_pop(); }
            Act::StartAdmin => {
                if !self.cfg.admin { return self.flip("admin"); }
                if crate::admin::prompt(true) == Some(crate::admin::Prompt::Start) {
                    crate::admin::start(self.ctl);
                    self.draw_pop();
                }
                return;
            }
            Act::Toggle(k) => {
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) { self.close_pop(); }
                return self.flip(k);
            }
            Act::BadgeMenu => {
                let Some(p) = &self.pop else { return };
                let r = p.hit().map(|i| p.hits[i].0).unwrap_or_default();
                let at = At::Point((p.surf.x - self.screen.left) as f32 / self.scale + r.x,
                    (p.surf.y - self.screen.top) as f32 / self.scale + r.y + r.h + 4.);
                let v = crate::caldav::sources().into_iter().filter(|s| s.enabled).map(|s| {
                    let checked = s.id == self.cfg.badge_source;
                    mi(&s.name, Act::BadgeSource(s.id)).check(checked)
                }).collect::<Vec<_>>();
                if v.is_empty() { return; }
                return self.open_sub_at(v, at);
            }
            Act::BadgeSource(_) | Act::RemoveApp(_) => {
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) { self.close_pop(); }
                return self.setting(a);
            }
            Act::Drop(k, opts) => {
                let Some(cur) = self.cfg.pick(k).map(|p| *p.0 as usize) else { return };
                let Some(p) = &self.pop else { return };
                let r = p.hit().map(|i| p.hits[i].0).unwrap_or_default();
                let at = At::Point(
                    (p.surf.x - self.screen.left) as f32 / self.scale + r.x,
                    (p.surf.y - self.screen.top) as f32 / self.scale + r.y + r.h + 4.0,
                );
                let v = opts.iter().enumerate().map(|(i, s)| mi(crate::lang::tr(s), Act::Pick(k, i as u8)).check(cur == i)).collect();
                return self.open_sub_at(v, at);
            }
            Act::HotkeyDrop(target) => {
                let cur = self.cfg.hotkey_of(&target).to_string();
                let Some(p) = &self.pop else { return };
                let r = p.hit().map(|i| p.hits[i].0).unwrap_or_default();
                let at = At::Point(
                    (p.surf.x - self.screen.left) as f32 / self.scale + r.x,
                    (p.surf.y - self.screen.top) as f32 / self.scale + r.y + r.h + 4.0,
                );
                let more: &[(&str, &str)] = if target.starts_with(":apps:") { &[("win", "win"), ("ctrl+`", "ctrl+`")] }
                    else if target == crate::island::CLIPS_KEY { &[("Ctrl+Shift+V", "ctrl+shift+v"), ("Ctrl+Alt+V", "ctrl+alt+v")] } else { &[] };
                let mut v: Vec<Mi> = crate::settings::PLUG_KEYS.iter().chain(more).map(|(label, key)| mi(&crate::settings::hotkey_label(label), Act::HotkeySet(target.clone(), (*key).into())).check(cur.eq_ignore_ascii_case(key))).collect();
                if !cur.is_empty() && !crate::settings::PLUG_KEYS.iter().chain(more).any(|(_, k)| cur.eq_ignore_ascii_case(k)) {
                    v.push(sep());
                    v.push(mi(&cur, Act::HotkeySet(target.clone(), cur.clone())).check(true));
                }
                return self.open_sub_at(v, at);
            }
            Act::PlugFieldDrop(k) => {
                if !matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) { return; }
                let Some(page) = self.prefs_mut().and_then(|p| p.page.clone()) else { return };
                let Some(x) = self.plugins.list.iter().find(|x| x.id == page) else { return };
                let field = x.fields.iter().find(|f| f.key == *k && x.field_shown(f, |pk| self.cfg.val(&page, pk)));
                let opts = match field.map(|f| &f.ctl) {
                    Some(crate::plugin::Ctl::Choice(c)) => c.clone(),
                    Some(crate::plugin::Ctl::Text) if self.plugin_text_visible(&page, k) => x.field_opts.get(k).cloned().unwrap_or_default(),
                    _ => {
                        self.sanitize_prefs_plugin_edit();
                        return self.draw_pop();
                    }
                };
                if opts.is_empty() { return; }
                let cur = self.prefs_mut().and_then(|p| p.draft.clone().filter(|_| p.focus.as_deref() == Some(k.as_str())))
                    .or_else(|| self.cfg.val(&page, k).map(str::to_string))
                    .or_else(|| self.plugins.list.iter().find(|x| x.id == page).and_then(|x| x.fields.iter().find(|f| f.key == *k)).map(|f| f.def.clone()))
                    .unwrap_or_default();
                let mut v: Vec<Mi> = opts.iter().map(|(label, val)| mi(label, Act::PlugSet(k.clone(), val.clone())).check(cur == *val)).collect();
                if !cur.is_empty() && !opts.iter().any(|(_, val)| cur == *val) {
                    v.push(sep());
                    v.push(mi(&cur, Act::PlugSet(k.clone(), cur.clone())).check(true));
                }
                let menu_w = v.iter().map(|i| self.g.width(&i.text, 13.0, false)).fold(150.0f32, f32::max).min(420.0) + 48.0;
                let Some(p) = &self.pop else { return };
                let r = p.hit().map(|i| p.hits[i].0).unwrap_or_default();
                let at = At::Point(
                    (p.surf.x - self.screen.left) as f32 / self.scale + r.x + r.w - menu_w,
                    (p.surf.y - self.screen.top) as f32 / self.scale + r.y + r.h + 4.0,
                );
                return self.open_sub_at(v, at);
            }
            Act::Pick(..) | Act::Plug(_) | Act::IsleAllow(_) | Act::IsleHush(..) | Act::Place(..) | Act::Screen(..) | Act::HotkeySet(..) | Act::PlugSet(..) if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) => { self.close_pop(); return self.setting(a); }
            Act::Ctl(_) | Act::CtlMove(..) | Act::CtlReset | Act::Slot(..) | Act::Layout(_) | Act::IconReset | Act::Tab(_) | Act::Sec(_) | Act::Jump(_) | Act::FindClear | Act::Pick(..) | Act::Accent(_) | Act::DotColor(_) | Act::PickDotColor | Act::Preset(_) | Act::ClockFmt(_) | Act::AppsKey(_) | Act::HotkeySet(..) | Act::Place(..) | Act::Plug(_) | Act::PlugReload | Act::Reload | Act::Win(_) | Act::PlugShift(..) | Act::IsleAllow(_) | Act::IsleHush(..) | Act::IsleShift(..) | Act::PlugPage(_) | Act::PlugSet(..) | Act::PlugFocus(_) | Act::PlugReset | Act::StoreGet(_) | Act::StoreList | Act::StoreTab(_) | Act::PlugKind(_) | Act::StoreClear | Act::PlugDrop(_) | Act::PlugOld(_) | Act::AppsUnhide | Act::Screen(..) | Act::Home(_) | Act::SwitchReset | Act::SwitcherKey(_) | Act::CalSource(..) => return self.setting(a),
            Act::SetWindowRule(key, mode) => {
                self.close_pop();
                self.set_placement(key, *mode);
                return;
            }
            Act::WindowRule(_) | Act::Sub(..) => {
                self.cascade_current(&a, false);
                return;
            }
            Act::Confirm(t, x) => {
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) {
                    self.cascade_current(&a, false);
                    return;
                }
                let v = vec![head(t), mi(t!("menu.ok"), (**x).clone()), mi(t!("island.cancel"), Act::Keys(vec![]))];
                // 面板变成了确认框，资源监视就不用再采样
                if let Some(p) = &mut self.pop { if matches!(p.kind, Kind::Control | Kind::Monitor) { crate::monitor::stop(); p.mixer = None; } p.kind = Kind::Menu(v); p.sel = 0; }
                return self.draw_pop();
            }
            Act::CloseWin(h) => { self.win_close(*h); return; }
            Act::SwitchPick(i) => { self.switcher.sel = *i; self.switcher_commit(); return; }
            Act::SwitchClose(i) => { self.switcher_close_at(*i); return; }
            _ => {}
        }
        if let Act::App(target) = &a {
            let q = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Apps) && !crate::launcher::naming(p)).map_or("", |p| p.query.trim());
            self.used.record(target, q);
        }
        let switch = matches!(&a, Act::Launch(t, _) if !t.starts_with(':')) || matches!(a, Act::LaunchPin(..) | Act::App(_) | Act::Activate(_) | Act::NoteOpen(..));
        // 内置命令（截图、锁屏等）也要先从铺满屏幕的游戏手里接过焦点
        if switch || matches!(a, Act::Launch(..)) { self.step_out(); }
        // 设置是独立窗口，执行其他操作时不关闭；马上要切到或启动目标应用时不把焦点还回旧窗口，保留前台放行权
        if !matches!(self.pop, Some(Popup { kind: Kind::Settings, .. })) { self.close_pop_ex(!switch); }
        match a {
            Act::Launch(t, x) if t.starts_with(':') => self.command(&t, &x),
            Act::Launch(t, x) => { self.leave = self.sub.is_some(); tasks::launch(&t, &x) }
            Act::LaunchPin(t, args, cwd) => { self.leave = self.sub.is_some(); tasks::launch_pin(&t, &args, &cwd); }
            Act::EditLaunch(pin) => self.open(Kind::LaunchSettings(Box::new(launch::Draft::new(*pin))), At::Center),
            Act::RenamePin(pin) => self.open(Kind::LaunchSettings(Box::new(launch::Draft::rename(*pin))), At::Center),
            Act::App(t) => { self.leave = self.sub.is_some(); tasks::launch(&t, "") }
            Act::NoteDel(i) => notify::send(notify::Cmd::Remove(i)),
            Act::NoteDelMany(v) => notify::send(notify::Cmd::RemoveMany(v)),
            Act::NoteMute(k) => {
                if self.cfg.mutes.contains(&k) { self.cfg.mutes.retain(|m| *m != k) } else { self.cfg.mutes.push(k) }
                self.cfg.save();
                self.prune_notices();
            }
            Act::AppsHide(t) => { self.cfg.hidden.push(t); self.cfg.save(); }
            Act::SetKind(t, k) => { self.cfg.kinds.retain(|x| x.0 != t); self.cfg.kinds.push((t, k)); self.cfg.save(); }
            Act::Keys(k) if !k.is_empty() => {
                // 等焦点回到原应用再发送
                std::thread::spawn(move || { std::thread::sleep(Duration::from_millis(90)); tasks::keys(&k); });
            }
            Act::Activate(h) => self.win_show(h),
            Act::LayerAlign(how) => self.layer_align(how),
            Act::End(n, v) => {
                let left = crate::end::kill(&v);
                if left > 0 {
                    crate::config::log(&format!("结束任务：{n} 有 {left} 个进程没能结束"));
                    self.say(0xE783, 0xFF453A, t!("menu.end.fail"), &t!("menu.end.fail.sub", n));
                }
            }
            Act::CloseAll(v) if v.len() == 1 => self.win_close(v[0]),
            Act::CloseAll(v) => for h in v { self.win_close(h); },
            Act::Min(h) => self.win_min(h),
            Act::Zoom(h) => tasks::zoom(h),
            Act::MinAll(v) => for h in v { tasks::minimize(h); },
            Act::Cmd(h, id) => unsafe { let _ = PostMessageW(Some(tasks::hw(h)), WM_COMMAND, WPARAM(id as usize), LPARAM(0)); },
            Act::Divider(k) => self.add_divider(&k),
            Act::Pin(k) => {
                if let Some(i) = self.dock.items.iter_mut().find(|i| i.key == k) { i.pinned = true; }
                self.save_pins();
                self.cfg.save();
                self.sync_dock();
            }
            Act::Unpin(k) => {
                // 整个分组一起取消，或者只取消其中一个
                for i in self.dock.items.iter_mut() {
                    let all = i.key == k;
                    if all { i.pinned = false; }
                    for x in i.kids.iter_mut().filter(|x| all || x.key == k) { x.pinned = false; }
                }
                self.save_pins();
                self.cfg.save();
                self.sync_dock();
            }
            Act::Kid(k) => self.kid_click(&k),
            Act::Ungroup(k) => self.ungroup(&k),
            Act::PinApp(n, t) => { self.cfg.pins.push(Pin { name: n, target: tasks::steady(&t).into_owned(), ..Default::default() }); self.cfg.save(); self.sync_dock(); }
            Act::PlugAct(id, x) => self.plugins.act(self.ctl, &id, &x, ""),
            Act::Copy(t) => { tasks::copy_text(&t); }
            Act::PlugRun(id) => { self.plugins.refresh(&id); self.plug_tick(); }
            Act::AppsView(i) => {
                // 用快捷键指定了样式的，只换这一次，不改设置
                if self.apps_as.is_some() { self.apps_as = Some(i); } else { self.cfg.apps_view = i; self.cfg.save(); }
                self.apps_top();
                self.start_refresh();
                self.draw_prefs();
            }
            Act::Isle(d) => self.isle_do(d),
            Act::IconDir => { let d = pack_dir(); let _ = std::fs::create_dir_all(&d); tasks::launch(&d.to_string_lossy(), ""); }
            Act::PlugDir => {
                let d = crate::plugin::user_dir();
                let _ = std::fs::create_dir_all(&d);
                tasks::launch(&d.to_string_lossy(), "");
            }
            Act::ResetManager | Act::ResetPlayer => {
                if matches!(a, Act::ResetPlayer) { self.cfg.idle_player.clear(); self.dirty_docks(); }
                else { self.cfg.task_manager.clear(); }
                self.save_cfg();
                return self.draw_prefs();
            }
            Act::Organize(undo) => {
                if let Err(key) = crate::desk::organize(undo) {
                    let msg = crate::lang::tr(key);
                    std::thread::spawn(move || unsafe {
                        MessageBoxW(None, &windows::core::HSTRING::from(msg), windows::core::w!("DeskGlaze"), MB_OK | MB_ICONINFORMATION);
                    });
                }
            }
            Act::PickManager | Act::PickPlayer | Act::PickFont | Act::AddApps | Act::DockPick(_) => {
                let (what, key) = match a {
                    Act::PickPlayer => ("idle-player", crate::helper::PLAYER),
                    Act::PickFont => ("font", crate::helper::FONT),
                    Act::AddApps => ("custom-apps", crate::helper::APPS),
                    Act::DockPick(folder) => (if folder { "dock-folders" } else { "dock-apps" }, crate::helper::DOCK),
                    _ => ("task-manager", crate::helper::MANAGER),
                };
                let current = if key == crate::helper::FONT { self.cfg.custom_font.clone() } else { String::new() };
                let ui = self.ctl.0 as isize;
                std::thread::spawn(move || {
                    let Some(path) = crate::helper::ask(&["--pick", what, &current]) else { return };
                    PICKED.lock().unwrap().push((key.into(), path));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
                return;
            }
            Act::PickIcon(k) => {
                let ui = self.ctl.0 as isize;
                std::thread::spawn(move || {
                    let Some(f) = crate::helper::ask_file() else { return };
                    PICKED.lock().unwrap().push((k, f));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
            }
            Act::ClearIcon(k) => self.set_icon(&k, String::new()),
            Act::Backup(save) => {
                let (ui, c) = (self.ctl.0 as isize, self.cfg.clone());
                std::thread::spawn(move || {
                    let key = if save { crate::backup::save(c).then_some(crate::backup::DONE) } else { crate::backup::load().map(|ok| if ok { crate::backup::LOADED } else { crate::backup::DONE }) };
                    let Some(key) = key else { return };
                    PICKED.lock().unwrap().push((key.into(), String::new()));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
                return;
            }
            Act::Dav(k @ (1 | 3)) => { crate::dav::ask(k == 1); return self.draw_prefs(); }
            Act::Dav(k) => {
                let Some(acc) = crate::dav::begin(k == 0) else { return };
                let (ui, c) = (self.ctl.0 as isize, (k == 0).then(|| self.cfg.clone()));
                std::thread::spawn(move || {
                    let key = if crate::dav::run(acc, c) { crate::backup::LOADED } else { crate::backup::DONE };
                    PICKED.lock().unwrap().push((key.into(), String::new()));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
                return self.draw_prefs();
            }
            Act::Lock => sys::lock(),
            Act::Sleep => sys::sleep(),
            Act::Hibernate => sys::hibernate(),
            Act::Shut(x) => sys::shutdown(x),
            Act::Settings => self.open(Kind::Settings, At::Center),
            Act::Quit => unsafe { let _ = PostMessageW(Some(self.ctl), WM_CLOSE, WPARAM(0), LPARAM(0)); },
            Act::EmptyBin => {
                let ui = self.ctl.0 as isize;
                std::thread::spawn(move || unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                    let _ = SHEmptyRecycleBinW(None, None, 0);
                    CoUninitialize();
                    tasks::bin_async(HWND(ui as _));
                });
            }
            Act::NoteOpen(id, m, pid) => self.open_note(id, m, pid),
            Act::NoteAsk => notify::send(notify::Cmd::Ask),
            Act::Tray(h, u) => self.tray_click(h, u, 0),
            Act::DockWake(key, h, u) => self.dock_wake(key, h, u),
            _ => {}
        }
    }

    // ---------- 应用面板的分组、拖拽与提示 ----------

    /// 当前是否处于有效的 Win11 文件夹浮层展开态（统一作为绘制、滚轮、拖拽自动滚动、键盘导航与回车的单一判定源）
    pub fn apps_folder_active(&self, p: &Popup) -> bool {
        if !matches!(p.kind, Kind::Apps) || self.cfg.apps_group_view != 0 || crate::launcher::picking(p).is_some() || crate::launcher::creating(p) {
            return false;
        }
        let Some(fname) = p.folder.as_deref() else { return false };
        if !crate::launcher::naming(p) && !p.query.is_empty() { return false; }
        let in_view = match self.view() {
            3 => p.tab == 0,
            4 | 6 => false,
            _ => p.category.unwrap_or(self.cfg.apps_tab) == 4,
        };
        in_view && self.cfg.groups.iter().any(|g| g.name == fname)
    }

    /// 分栏样式左侧列表中自定义分组的起始下标（取决于是否有「常用」项）
    fn split_group_base(&self) -> usize {
        let all = self.apps_all();
        let has_often = !crate::launcher::sections(&all, "", 0, &self.cfg, &self.used.data, 0).is_empty();
        let has_all = !crate::launcher::sections(&all, "", 1, &self.cfg, &self.used.data, 0).is_empty();
        usize::from(has_often) + usize::from(has_all)
    }

    /// 进入分组命名或勾选态：page 以 + 开头是新建，以 = 开头是原地改名，以 * 开头是勾选应用。
    /// 重命名保留当前滚动位置（仅当目标标题栏被视口上下边缘裁切时做最小补偿），不跳回顶部。
    fn group_ask(&mut self, page: String) {
        let prefill = page.strip_prefix('=').unwrap_or("").to_string();
        let is_pick = page.starts_with('*');
        let is_new = page.starts_with('+');
        let apps_view = self.view();
        let apps_tab = self.pop.as_ref().and_then(|p| p.category).unwrap_or(self.cfg.apps_tab);
        let nudge_y = page.strip_prefix('=').and_then(|old| {
            let geo = self.apps_geo.borrow();
            let sec = geo.groups.iter().find(|s| !s.sidebar && s.header.w > 0.0 && s.name == old)?;
            crate::launcher::rename_scroll_nudge(sec.header, geo.viewport)
        });
        // 从菜单里点的时候，面板暂存在 sub 里
        for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
            if matches!(p.kind, Kind::Apps) {
                p.page = Some(page.clone());
                p.sel = 0;
                if is_new {
                    p.folder = None;
                    p.folder_scroll = 0.0;
                    p.folder_max = 0.0;
                }
                if is_pick {
                    p.scroll = 0.0;
                } else if let Some(dy) = nudge_y {
                    p.scroll = (p.scroll + dy).clamp(0.0, p.max);
                } else if is_new && ((matches!(apps_view, 0 | 1 | 2 | 5) && apps_tab == 4) || (apps_view == 3 && p.tab == 0)) {
                    p.scroll = p.max;
                }
                p.sel_all = !prefill.is_empty();
                p.cursor = Cursor::default();
                p.query = prefill.clone();
                p.tip_key.clear();
                p.tip_ready = false;
            }
        }
        self.untimer(T_APPS_TIP);
    }
    /// 名字输好了
    fn group_named(&mut self) {
        let Some((k, name)) = self.pop.as_ref().and_then(|p| Some((p.page.clone()?, config::group_name(&p.query)))) else { return };
        if name.is_empty() { return; }
        let mut tab = None;
        let mut renamed_from: Option<String> = None;
        if let Some(old) = k.strip_prefix('=') {
            if !self.cfg.group_rename(old, &name) { return; }
            renamed_from = Some(old.to_string());
        } else {
            self.cfg.group_new(&name);
            self.cfg.group_put(&name, &k[1..]);
            if let Some(p) = &mut self.pop { p.category = Some(4); }
            let base = self.split_group_base();
            tab = Some(if self.view() == 4 { base + self.cfg.groups.iter().position(|g| g.name == name).unwrap_or(0) } else { 0 });
        }
        self.cfg.save();
        if let Some(p) = &mut self.pop {
            if let Some(old) = renamed_from.as_deref() {
                if p.folder.as_deref() == Some(old) { p.folder = Some(name.clone()); }
            }
            p.page = None; p.clear_query(); p.sel = 0; p.tab = tab.unwrap_or(p.tab);
        }
        self.draw_pop();
        self.apps_focus();
    }
    fn group_do(&mut self, d: crate::launcher::Do) {
        use crate::launcher::Do;
        let open_menu = |this: &mut Self, m: Vec<Mi>| {
            let at = this.pop.as_ref().map(|p| p.mouse).unwrap_or_default();
            this.open_sub(m, (at.0 * this.scale) as i32, (at.1 * this.scale) as i32);
        };
        let go = |t: &str, d| mi(t, Act::Group(d));
        match d {
            Do::AddMenu(n) => {
                let m = vec![
                    head(&t!("group.add.title", shorten(&n, 18))),
                    go(t!("group.apps"), Do::Apps(n.clone())),
                    go(t!("group.files"), Do::Pick(n.clone(), false)),
                    go(t!("group.folders"), Do::Pick(n.clone(), true)),
                    go(t!("group.paste"), Do::Paste(n)),
                ];
                return open_menu(self, m);
            }
            Do::ManageMenu(n) => {
                let pos = self.cfg.groups.iter().position(|g| g.name == n);
                let len = self.cfg.groups.len();
                let gv = self.cfg.apps_group_view;
                let has_sort = pos.and_then(|i| self.cfg.groups.get(i)).is_some_and(|g| g.items.len() > 1);
                let del = Act::Confirm(t!("group.ask", shorten(&n, 20)), Box::new(Act::Group(Do::Del(n.clone()))));
                let mut m = vec![head(&n), go(t!("group.rename"), Do::Rename(n.clone()))];
                if has_sort { m.push(go(t!("group.sort"), Do::SortMenu(n.clone())).hint("›")); }
                if let Some(i) = pos.filter(|_| len > 1) {
                    let (prev_lbl, next_lbl) = if gv == 0 { (t!("group.move.prev"), t!("group.move.next")) } else { (t!("group.move.up"), t!("group.move.down")) };
                    m.push(Mi { on: i > 0, ..go(prev_lbl, Do::Shift(n.clone(), -1)) });
                    m.push(Mi { on: i + 1 < len, ..go(next_lbl, Do::Shift(n.clone(), 1)) });
                }
                m.extend([
                    sep(),
                    go(t!("group.view.folder"), Do::SetGroupView(0)).check(gv == 0),
                    go(t!("group.view.list"), Do::SetGroupView(1)).check(gv == 1),
                ]);
                if len > 1 {
                    m.extend([go(t!("group.sort.groups.name"), Do::SortGroups(false)), go(t!("group.sort.groups.count"), Do::SortGroups(true))]);
                }
                m.extend([sep(), go(t!("group.new"), Do::New(String::new())), sep(), mi(t!("group.del"), del).hint("›")]);
                return open_menu(self, m);
            }
            Do::Menu(n) => {
                let pos = self.cfg.groups.iter().position(|g| g.name == n);
                let len = self.cfg.groups.len();
                let gv = self.cfg.apps_group_view;
                let has_sort = pos.and_then(|i| self.cfg.groups.get(i)).is_some_and(|g| g.items.len() > 1);
                let del = Act::Confirm(t!("group.ask", shorten(&n, 20)), Box::new(Act::Group(Do::Del(n.clone()))));
                let mut m = vec![head(&n)];
                if gv == 0 && matches!(self.view(), 0 | 1 | 2 | 3 | 5) { m.push(go(t!("group.open"), Do::OpenFolder(n.clone()))); }
                m.extend([
                    go(t!("group.apps"), Do::Apps(n.clone())),
                    go(t!("group.files"), Do::Pick(n.clone(), false)),
                    go(t!("group.folders"), Do::Pick(n.clone(), true)),
                    go(t!("group.paste"), Do::Paste(n.clone())),
                    sep(),
                    go(t!("group.rename"), Do::Rename(n.clone())),
                ]);
                if has_sort { m.push(go(t!("group.sort"), Do::SortMenu(n.clone())).hint("›")); }
                if let Some(i) = pos.filter(|_| len > 1) {
                    let (prev_lbl, next_lbl) = if gv == 0 { (t!("group.move.prev"), t!("group.move.next")) } else { (t!("group.move.up"), t!("group.move.down")) };
                    m.push(Mi { on: i > 0, ..go(prev_lbl, Do::Shift(n.clone(), -1)) });
                    m.push(Mi { on: i + 1 < len, ..go(next_lbl, Do::Shift(n.clone(), 1)) });
                }
                m.extend([
                    sep(),
                    go(t!("group.view.folder"), Do::SetGroupView(0)).check(gv == 0),
                    go(t!("group.view.list"), Do::SetGroupView(1)).check(gv == 1),
                ]);
                if len > 1 {
                    m.extend([go(t!("group.sort.groups.name"), Do::SortGroups(false)), go(t!("group.sort.groups.count"), Do::SortGroups(true))]);
                }
                m.extend([sep(), go(t!("group.new"), Do::New(String::new())), sep(), mi(t!("group.del"), del).hint("›")]);
                return open_menu(self, m);
            }
            Do::BlankMenu | Do::GroupStyleMenu => {
                let gv = self.cfg.apps_group_view;
                let mut m = vec![
                    head(t!("group.view.title")),
                    go(t!("group.view.folder"), Do::SetGroupView(0)).check(gv == 0),
                    go(t!("group.view.list"), Do::SetGroupView(1)).check(gv == 1),
                ];
                if self.cfg.groups.len() > 1 {
                    m.extend([sep(), go(t!("group.sort.groups.name"), Do::SortGroups(false)), go(t!("group.sort.groups.count"), Do::SortGroups(true))]);
                    if gv == 1 {
                        m.push(sep());
                        if self.cfg.groups.iter().any(|g| !g.fold) { m.push(go(t!("group.fold.all"), Do::FoldAll(true))); }
                        if self.cfg.groups.iter().any(|g| g.fold) { m.push(go(t!("group.unfold.all"), Do::FoldAll(false))); }
                    }
                }
                m.extend([sep(), go(t!("group.new"), Do::New(String::new())), mi(t!("set.apps.add"), Act::AddApps)]);
                return open_menu(self, m);
            }
            Do::OpenFolder(n) => {
                if self.cfg.apps_group_view != 0 || !matches!(self.view(), 0 | 1 | 2 | 3 | 5) { return; }
                if !self.cfg.groups.iter().any(|g| g.name == n) { return; }
                for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                    if matches!(p.kind, Kind::Apps) {
                        // 正给别的分组起名就先取消，否则接着输入会改到看不见的那个
                        if p.page.take().is_some() { p.clear_query(); }
                        p.folder = Some(n.clone());
                        p.folder_scroll = 0.0;
                        p.folder_max = 0.0;
                        p.sel = 0;
                        p.tip_key.clear();
                        p.tip_ready = false;
                    }
                }
                self.untimer(T_APPS_TIP);
                self.draw_pop();
                return;
            }
            Do::CloseFolder => {
                for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                    if matches!(p.kind, Kind::Apps) {
                        p.folder = None;
                        p.folder_scroll = 0.0;
                        p.folder_max = 0.0;
                        p.sel = 0;
                        p.tip_key.clear();
                        p.tip_ready = false;
                    }
                }
                self.untimer(T_APPS_TIP);
                self.draw_pop();
                return;
            }
            Do::SetGroupView(v) => {
                let nv = v.min(1);
                self.cfg.apps_group_view = nv;
                if nv == 1 {
                    for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                        if matches!(p.kind, Kind::Apps) { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; p.sel = 0; }
                    }
                }
                for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                    if matches!(p.kind, Kind::Apps) { p.scroll = 0.0; p.sel = 0; }
                }
                self.cfg.save();
                self.draw_prefs();
                self.draw_pop();
                return;
            }
            Do::SortMenu(n) => {
                if matches!(self.pop, Some(Popup { kind: Kind::Menu(_), .. })) {
                    self.cascade_current(&Act::Group(Do::SortMenu(n)), false);
                } else if let Some(m) = self.menu_child_items(&Act::Group(Do::SortMenu(n)), false) {
                    open_menu(self, m);
                }
                return;
            }
            Do::Sort(n, mode) => {
                let all = self.apps_all();
                let ts = crate::launcher::now_ft();
                let Some(g) = self.cfg.groups.iter_mut().find(|g| g.name == n) else { return };
                if !crate::launcher::sort_group_items(&mut g.items, &all, &self.used.data, ts, mode) { return; }
            }
            Do::SortGroups(by_count) => {
                let active = self.active_split_group();
                if !crate::launcher::sort_groups(&mut self.cfg.groups, by_count) { return; }
                self.restore_split_group(active);
            }
            Do::Fold(n) => { if !self.cfg.group_toggle_fold(&n) { return; } }
            Do::FoldAll(f) => { if !self.cfg.group_fold_all(f) { return; } }
            Do::Shift(n, delta) => {
                let active = self.active_split_group();
                if !self.cfg.group_shift(&n, delta) { return; }
                self.restore_split_group(active);
            }
            Do::NameOk => return self.group_named(),
            Do::NameCancel => {
                if let Some(p) = &mut self.pop { p.page = None; p.clear_query(); p.sel = 0; }
                self.draw_pop();
                self.apps_focus();
                return;
            }
            Do::NameFocus => {
                if let Some(p) = &mut self.pop {
                    p.sel_all = false;
                    unsafe { let _ = SetForegroundWindow(p.surf.hwnd); let _ = SetFocus(Some(p.surf.hwnd)); }
                }
                self.draw_pop();
                self.apps_focus();
                return;
            }
            Do::To(t) => {
                self.cascade_current(&Act::Group(Do::To(t)), false);
                return;
            }
            Do::Apps(n) => { self.group_ask(format!("*{n}")); self.draw_pop(); self.apps_focus(); return; }
            Do::Done => if let Some(p) = &mut self.pop { (p.page, p.scroll, p.sel, p.sel_all) = (None, 0.0, 0, false); p.clear_query(); },
            Do::New(t) => { self.group_ask(format!("+{t}")); self.draw_pop(); self.apps_focus(); return; }
            Do::Rename(n) => { self.group_ask(format!("={n}")); self.draw_pop(); self.apps_focus(); return; }
            Do::Put(n, t) => self.cfg.group_put(&n, &t),
            Do::Take(n, t) => self.cfg.group_take(&n, &t),
            Do::Del(n) => {
                self.cfg.groups.retain(|g| g.name != n);
                for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                    if p.folder.as_deref() == Some(n.as_str()) { p.folder = None; p.folder_scroll = 0.0; p.folder_max = 0.0; }
                }
            }
            Do::Paste(n) => for f in tasks::clip_files() { self.cfg.group_put(&n, &f); },
            Do::Pick(n, dir) => {
                self.leave = self.sub.is_some();
                let ui = self.ctl.0 as isize;
                std::thread::spawn(move || {
                    let Some(f) = crate::helper::ask(&["--pick", if dir { "folder" } else { "files" }]) else { return };
                    PICKED.lock().unwrap().push((format!("{}{n}", crate::launcher::PICK), f));
                    unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_PICKED), LPARAM(0)); }
                });
                return;
            }
        }
        self.cfg.save();
        // 菜单收起后面板由 in_sub 重画；直接在面板上点的在这里重画
        self.draw_pop();
    }

    /// 哪些菜单项支持鼠标悬停自动级联展开二级菜单（确认框如删除/关机需点击才展开，防止误扫弹出）
    fn has_hover_submenu(&self, a: &Act) -> bool {
        matches!(a, Act::Group(crate::launcher::Do::SortMenu(_) | crate::launcher::Do::To(_)) | Act::KindMenu(_) | Act::WindowRule(_) | Act::Sub(..) | Act::PlugSub(_))
    }

    fn bar_menu_plugin(&self, id: &str) -> Option<usize> {
        self.plugins.list.iter().position(|p| p.id == id && p.place == plugin::Place::Bar && p.visible())
    }

    /// 构造某菜单项对应的级联二级菜单条目；返回 None 表示不是二级菜单项
    fn menu_child_items(&self, a: &Act, hover: bool) -> Option<Vec<Mi>> {
        use crate::launcher::{Do, Sort};
        match a {
            Act::PlugSub(v) => (!v.is_empty()).then(|| v.clone()),
            Act::PlugBar(id, _) if !hover => self.bar_menu_plugin(id).map(|i| self.plugin_menu(i)),
            Act::WindowRule(key) => {
                let mode = self.cfg.placement.get(key).map_or(0, crate::placement::Rule::mode);
                Some([t!("window.follow"), t!("window.remember"), t!("window.center")].into_iter()
                    .enumerate().map(|(i, label)| mi(label, Act::SetWindowRule(key.clone(), i as u8)).check(mode == i as u8)).collect())
            }
            Act::Group(Do::SortMenu(n)) => Some(vec![
                mi(t!("apps.sort.name"), Act::Group(Do::Sort(n.clone(), Sort::NameAsc))),
                mi(t!("apps.sort.name_desc"), Act::Group(Do::Sort(n.clone(), Sort::NameDesc))),
                mi(t!("apps.sort.freq"), Act::Group(Do::Sort(n.clone(), Sort::Freq))),
                mi(t!("apps.sort.recent"), Act::Group(Do::Sort(n.clone(), Sort::Recent))),
            ]),
            Act::Group(Do::To(t)) => {
                let mut v: Vec<Mi> = self.cfg.groups.iter().map(|g| {
                    let on = g.items.contains(t);
                    mi(&g.name, Act::Group(if on { Do::Take(g.name.clone(), t.clone()) } else { Do::Put(g.name.clone(), t.clone()) })).check(on)
                }).collect();
                if !v.is_empty() { v.push(sep()); }
                v.push(mi(t!("group.new"), Act::Group(Do::New(t.clone()))));
                Some(v)
            }
            Act::KindMenu(t) => {
                let cur = self.cfg.kind_of(t).or_else(|| app::APPS.lock().unwrap().iter().find(|x| x.target == *t).map(|x| x.kind));
                Some(std::iter::once(head(t!("menu.kind.title"))).chain(crate::launcher::KINDS.iter().enumerate().map(|(i, k)| mi(crate::lang::tr(k), Act::SetKind(t.clone(), i as u8)).check(cur == Some(i as u8)))).collect())
            }
            Act::Sub(hw, m, i) => {
                let v = self.read_menu(*hw, HMENU(*m as _), *i);
                (!v.is_empty()).then_some(v)
            }
            Act::Confirm(t, x) if !hover => Some(vec![head(t), mi(t!("menu.ok"), (**x).clone()), mi(t!("island.cancel"), Act::Keys(vec![]))]),
            _ => None,
        }
    }

    fn menu_active_row(p: &Popup) -> Option<R> {
        if let Some(i) = p.hit() { return Some(p.hits[i].0); }
        if p.sel > 0 {
            if let Kind::Menu(v) = &p.kind {
                let item = v.get(p.sel - 1)?;
                let y = M + 5.0 - p.scroll + v[..p.sel - 1].iter().map(Mi::height).sum::<f32>();
                let w = p.hits.first().map(|h| h.0.w).unwrap_or(160.0);
                return Some(R::new(M + 5.0, y, w, item.height()));
            }
        }
        p.hits.first().map(|h| h.0)
    }

    /// 在当前菜单对应行旁边（右侧优先，放不下自动翻到左侧）展开二级菜单
    fn open_menu_child(&mut self, row: R, a: &Act, hover: bool, select_first: bool) -> bool {
        let Some(items) = self.menu_child_items(a, hover) else { return false };
        let Some((pl, pr, py)) = self.pop.as_ref().map(|p| {
            let s = self.scale;
            let pl = (p.surf.x - self.screen.left) as f32 / s + M;
            let pr = (p.surf.x + p.surf.w - self.screen.left) as f32 / s - M;
            let py = (p.surf.y - self.screen.top) as f32 / s + row.y;
            (pl, pr, py)
        }) else { return false };
        self.pop_fx();
        let Ok(surf) = Surface::new(&self.g, SURF_CLASS, false, self.scale) else { return false };
        let first_sel = if select_first { items.iter().position(|i| i.kind == 0 && i.on).map_or(0, |i| i + 1) } else { 0 };
        let mut child = Popup::new(Kind::Menu(items), surf, At::Side(pl, pr, py));
        child.sel = first_sel;
        self.render(&mut child);
        if let Some(p) = &mut self.pop {
            p.child = Some(Box::new(child));
            p.child_at = Some(row);
        }
        self.draw_pop();
        true
    }

    fn cascade_current(&mut self, a: &Act, select_first: bool) -> bool {
        self.cancel_menu_sub();
        let Some(row) = self.pop.as_ref().and_then(Self::menu_active_row) else { return false };
        if self.pop.as_ref().is_some_and(|p| p.child.is_some() && p.child_at == Some(row)) {
            if select_first {
                if let Some(mut c) = self.pop.as_mut().and_then(|p| p.child.take()) {
                    if let Kind::Menu(v) = &c.kind {
                        c.sel = v.iter().position(|i| i.kind == 0 && i.on).map_or(0, |i| i + 1);
                    }
                    self.render(&mut c);
                    if let Some(p) = &mut self.pop { p.child = Some(c); }
                }
            }
            return true;
        }
        self.open_menu_child(row, a, false, select_first)
    }

    /// 鼠标在父菜单里移动时，同步二级菜单的悬停延迟展开与切换/关闭
    fn sync_menu_child(&mut self) {
        let hit = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Menu(_))).and_then(|p| p.hit().map(|i| p.hits[i].clone()));
        let (has_child, child_at) = self.pop.as_ref().map(|p| (p.child.is_some(), p.child_at)).unwrap_or((false, None));
        match hit {
            Some((r, a)) if self.has_hover_submenu(&a) => {
                if has_child && child_at == Some(r) {
                    self.cancel_menu_sub();
                } else {
                    self.arm_menu_sub(if has_child { MENU_STAY } else { 110 });
                }
            }
            // 斜着移向子菜单会路过别的行：停留一会儿才收起
            Some((r, _)) => if has_child && child_at != Some(r) { self.arm_menu_sub(MENU_STAY) } else { self.cancel_menu_sub() },
            None => {
                // 滑过菜单右/左边缘过渡到子菜单时不关闭已展开的子菜单，只取消未触发的计时
                self.cancel_menu_sub();
            }
        }
    }

    /// 悬停二级菜单计时器到点：光标停在有下一级的菜单项上就展开，停在别的项上就收起已展开的
    pub fn menu_sub_fire(&mut self) {
        let cand = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Menu(_))).and_then(|p| {
            let (r, a) = p.hit().map(|i| p.hits[i].clone())?;
            (p.child_at != Some(r) || p.child.is_none()).then_some((r, a))
        });
        if let Some((r, a)) = cand {
            if self.has_hover_submenu(&a) {
                self.open_menu_child(r, &a, true, false);
            } else if let Some(p) = &mut self.pop {
                if p.child.take().is_some() { p.child_at = None; self.draw_pop(); }
            }
        }
    }

    /// 同步应用面板悬停提示计时器：首次悬停延迟 240ms，气泡已显示时在相邻项之间瞬时切换
    pub fn sync_apps_tip(&mut self) {
        let cand = self.apps_geo.borrow().tip.as_ref().map(|x| x.2.clone());
        let Some(p) = &mut self.pop else { return self.untimer(T_APPS_TIP) };
        if !matches!(p.kind, Kind::Apps) || self.sub.is_some() || p.apps_drag.as_ref().is_some_and(|d| d.on) {
            p.tip_key.clear();
            p.tip_ready = false;
            return self.untimer(T_APPS_TIP);
        }
        match cand {
            None => {
                let was = p.tip_ready;
                p.tip_key.clear();
                p.tip_ready = false;
                self.untimer(T_APPS_TIP);
                if was { self.pop_soon(); }
            }
            Some(key) if key != p.tip_key => {
                p.tip_key = key;
                if p.tip_ready {
                    self.pop_soon();
                } else {
                    self.timer(T_APPS_TIP, 240);
                }
            }
            Some(_) => {}
        }
    }

    /// 悬停提示定时器到点：若仍停留在同一项上则画出气泡
    pub fn apps_tip_fire(&mut self) {
        let show = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Apps) && !p.tip_key.is_empty() && p.apps_drag.as_ref().is_none_or(|d| !d.on)).is_some_and(|p| {
            p.tip_ready = true;
            true
        });
        if show && self.sub.is_none() { self.draw_pop(); }
    }

    /// 记录分栏布局当前正在查看的自定义分组名，用于分组重排后保持右侧内容不变
    fn active_split_group(&self) -> Option<String> {
        if self.view() != 4 { return None; }
        let base = self.split_group_base();
        [&self.pop, &self.sub].into_iter().flatten()
            .find(|p| matches!(p.kind, Kind::Apps))
            .and_then(|p| p.tab.checked_sub(base))
            .and_then(|i| self.cfg.groups.get(i))
            .map(|g| g.name.clone())
    }
    fn restore_split_group(&mut self, name: Option<String>) {
        let Some(an) = name else { return };
        let base = self.split_group_base();
        if let Some(ni) = self.cfg.groups.iter().position(|g| g.name == an) {
            for p in [&mut self.pop, &mut self.sub].into_iter().flatten() {
                if matches!(p.kind, Kind::Apps) { p.tab = base + ni; }
            }
        }
    }

    /// 拖拽靠近视口上下边缘时计算自动滚动速度（支持检查任意屏幕的弹出面板）
    fn apps_drag_scroll_dy_for(&self, pop: Option<&Popup>) -> f32 {
        let Some(p) = pop.filter(|p| matches!(p.kind, Kind::Apps)) else { return 0.0 };
        let (scroll, max) = if self.apps_folder_active(p) { (p.folder_scroll, p.folder_max) } else { (p.scroll, p.max) };
        if max <= 0.0 { return 0.0; }
        let Some(d) = p.apps_drag.as_ref().filter(|d| d.on) else { return 0.0 };
        let vp = self.apps_geo.borrow().viewport;
        if vp.h <= 0.0 || d.pos.0 < vp.x || d.pos.0 > vp.x + vp.w { return 0.0; }
        let edge = 36.0;
        if d.pos.1 >= vp.y - 20.0 && d.pos.1 < vp.y + edge && scroll > 0.0 {
            let k = ((vp.y + edge - d.pos.1) / (edge + 20.0)).clamp(0.2, 1.0);
            -9.0 * k
        } else if d.pos.1 > vp.y + vp.h - edge && d.pos.1 <= vp.y + vp.h + 20.0 && scroll < max {
            let k = ((d.pos.1 - (vp.y + vp.h - edge)) / (edge + 20.0)).clamp(0.2, 1.0);
            9.0 * k
        } else {
            0.0
        }
    }
    pub fn apps_drag_scrolling(&self) -> bool {
        self.apps_drag_scroll_dy_for(self.pop.as_ref()) != 0.0
            || self.rest.iter().any(|v| self.apps_drag_scroll_dy_for(v.pop.as_ref()) != 0.0)
    }
    pub fn apps_drag_tick(&mut self) {
        let dy = self.apps_drag_scroll_dy_for(self.pop.as_ref());
        if dy == 0.0 { return; }
        let in_folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
        if let Some(p) = &mut self.pop {
            if in_folder {
                p.folder_scroll = (p.folder_scroll + dy).clamp(0.0, p.folder_max);
            } else {
                p.scroll = (p.scroll + dy).clamp(0.0, p.max);
            }
        }
        self.pop_soon();
    }
    /// 放开滚动条；返回刚才是不是正拖着
    pub fn grip_drop(&mut self) -> bool {
        if self.pop.as_mut().and_then(|p| p.grip.take()).is_none() { return false; }
        // 松手前最后动的那一下可能还没画
        if let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Settings)) {
            p.scroll = self.glide.roll(p.scroll, p.max);
            self.glide.held.set(false);
        }
        unsafe { let _ = ReleaseCapture(); }
        self.draw_pop();
        true
    }
    pub fn apps_drag_cancel(&mut self, suppress_up: bool) -> bool {
        let hit = self.pop.as_mut().is_some_and(|p| {
            let had = p.apps_drag.take().is_some();
            if had && suppress_up { p.apps_drag_cancel = true; }
            had
        });
        if hit {
            unsafe { let _ = ReleaseCapture(); }
            self.draw_pop();
        }
        hit
    }

    /// 松手提交分组拖拽结果（组内重排、跨组移动、分组重排）
    pub fn apps_shell_drop(&mut self, targets: Vec<&str>, x: i32, y: i32) {
        use crate::launcher::{compute_apps_drop, AppsDragKind, AppsDrop, Item};
        let Some(p) = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Apps)) else { return };
        let pos = p.surf.to_logical(x, y);
        let mut changed = false;
        for t in targets.into_iter().rev() {
            if crate::drop::shell_label(t).is_none() { continue; }
            let kind = AppsDragKind::Item { group: String::new(), item: Item::file(t), rows: false, ic: 0.0, size: (0.0, 0.0) };
            let AppsDrop::ItemAt { group, idx, .. } = compute_apps_drop(&kind, pos, &self.apps_geo.borrow(), &self.cfg.groups) else { continue };
            let Some(g) = self.cfg.groups.iter().find(|g| g.name == group) else { continue };
            let peers = g.items.iter().filter(|i| *i != t).cloned().collect::<Vec<_>>();
            self.cfg.group_put(&group, t);
            self.cfg.group_transfer_item(&group, &group, t, &peers, Some(idx));
            changed = true;
        }
        if changed { self.cfg.save(); self.draw_pop(); }
    }

    fn commit_apps_drag(&mut self, d: crate::launcher::AppsDrag) {
        use crate::launcher::{compute_apps_drop, AppsDragKind, AppsDrop};
        let drop = compute_apps_drop(&d.kind, d.pos, &self.apps_geo.borrow(), &self.cfg.groups);
        let changed = match (&d.kind, drop) {
            (AppsDragKind::Item { group: src, item, .. }, AppsDrop::ItemAt { group: dst, idx, .. }) if src.is_empty() && dst.is_empty() => {
                let geo = self.apps_geo.borrow();
                let peers: Vec<_> = geo.cells.iter().filter(|c| c.group.is_empty() && c.target != item.target).collect();
                let stars = &mut self.cfg.stars;
                stars.retain(|t| *t != item.target);
                let to = match peers.get(idx) {
                    Some(next) => stars.iter().position(|t| *t == next.target).unwrap_or(stars.len()),
                    None => peers.last().and_then(|last| stars.iter().position(|t| *t == last.target)).map_or(stars.len(), |i| i + 1),
                };
                stars.insert(to, item.target.clone());
                true
            }
            (AppsDragKind::Item { group: src, item, .. }, AppsDrop::ItemAt { group: dst, idx, .. }) => {
                // 提取目标分组当前可见同伴（不含正在拖拽的 item），确保与隐藏/离线项兼容
                let all = self.apps_all();
                let peers: Vec<String> = self.cfg.groups.iter().find(|g| g.name == dst).map(|g| {
                    g.items.iter().filter(|t| *t != &item.target && all.iter().any(|i| i.target == **t)).cloned().collect()
                }).unwrap_or_default();
                self.cfg.group_transfer_item(src, &dst, &item.target, &peers, Some(idx))
            }
            (AppsDragKind::Group { name }, AppsDrop::GroupAt { idx, .. }) => {
                let active = self.active_split_group();
                let ok = self.cfg.group_move(name, idx);
                if ok { self.restore_split_group(active); }
                ok
            }
            _ => false,
        };
        if changed { self.cfg.save(); }
        self.draw_pop();
    }

    /// 应用面板方向键导航并自动滚入可视区
    fn apps_nav_key(&mut self, k: u16) {
        let in_folder = self.pop.as_ref().is_some_and(|p| self.apps_folder_active(p));
        let Some(p) = &mut self.pop else { return };
        let geo = self.apps_geo.borrow();
        let has_q = !p.query.is_empty();
        let Some(next) = crate::launcher::nav_step(&geo.nav, p.sel, k, has_q) else { return };
        p.sel = next;
        let item = &geo.nav[next - 1];
        let vh = geo.viewport.h;
        if vh > 0.0 {
            let (now, max) = if in_folder { (p.folder_scroll, p.folder_max) } else { (p.scroll, p.max) };
            let at = p.go.wheel.get().unwrap_or(now);
            let to = if item.y_top < at { item.y_top.max(0.0) } else if item.y_bot > at + vh { (item.y_bot - vh).clamp(0.0, max) } else { at };
            if to != at { p.go.wheel_to(now, to); }
        }
        drop(geo);
        self.pop_soon();
    }
    /// 选好了要放进分组的文件（每行一个）：放进去，再打开面板给主人看
    pub fn group_picked(&mut self, n: &str, files: &str) {
        for f in files.lines() { self.cfg.group_put(n, f.trim()); }
        self.cfg.save();
        let open = self.on_pop(|a| { let on = matches!(a.pop, Some(Popup { kind: Kind::Apps, .. })); if on { if let Some(p) = &mut a.pop { p.category = Some(4); } a.draw_pop(); } on });
        if !open { self.category_next = Some(4); unsafe { let _ = PostMessageW(Some(self.ctl), WM_OPEN, WPARAM(3), LPARAM(0)); } }
    }

    /// 右键按住时保持溢出面板，等应用的菜单结束后再归还焦点或收起。
    pub fn tray_menu_tick(&mut self) {
        let Some(pop_hwnd) = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Tray)).map(|p| p.surf.hwnd) else {
            self.tray_menu = None;
            self.untimer(T_TRAY_MENU);
            return;
        };
        let Some(m) = self.tray_menu else {
            self.untimer(T_TRAY_MENU);
            return;
        };
        if m.press.is_some() && unsafe { GetCapture() } == pop_hwnd { return; }
        let fg = unsafe { GetForegroundWindow() };
        let mut gti = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let in_menu = unsafe { GetGUIThreadInfo(0, &mut gti) }.is_ok()
            && (gti.flags.0 & (GUI_INMENUMODE.0 | GUI_POPUPMENUMODE.0) != 0);
        let fg_is_pop = fg == pop_hwnd;
        let fg_same_pid = m.pid != 0 && !fg.0.is_null() && taskbar::pid_of(fg) == m.pid;
        let fg_visible = !fg.0.is_null() && unsafe { IsWindowVisible(fg) }.as_bool();
        // 出现在任务栏里的是应用的正式窗口（不少应用的主窗口也没有标题栏），不能当成菜单，否则面板会一直不收
        let fg_popup_menu = fg_visible && !self.wins.iter().any(|w| w.hwnd == fg.0 as isize) && {
            let (ex, st) = unsafe { (GetWindowLongW(fg, GWL_EXSTYLE) as u32, GetWindowLongW(fg, GWL_STYLE) as u32) };
            ex & WS_EX_TOOLWINDOW.0 != 0 || (st & (WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_THICKFRAME.0) == 0)
        };
        let (seen, act) = tray_menu_step(m.seen, m.at.elapsed().as_millis(), in_menu, fg_is_pop, fg_same_pid, fg_visible, fg_popup_menu);
        if let Some(m) = &mut self.tray_menu { m.seen = seen; }
        match act {
            MenuAct::Keep => {}
            MenuAct::Done => { self.tray_menu = None; self.untimer(T_TRAY_MENU); }
            MenuAct::Refocus => {
                self.tray_menu = None;
                self.untimer(T_TRAY_MENU);
                if !cfg!(feature = "shot") { unsafe { let _ = SetForegroundWindow(pop_hwnd); } }
            }
            MenuAct::Close => self.close_pop(),
        }
    }
}

pub fn days(y: i32, m: i32) -> i32 {
    match m { 2 => if y % 4 == 0 && y % 100 != 0 || y % 400 == 0 { 29 } else { 28 }, 4 | 6 | 9 | 11 => 30, _ => 31 }
}
/// 0 = 周日
pub fn weekday(y: i32, m: i32, d: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[m as usize - 1] + d) % 7
}
pub fn ago(t: i64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let s = now - (t / 10_000_000 - 11_644_473_600);
    match s { i64::MIN..60 => t!("ago.now").into(), 60..3600 => t!("ago.minutes", s / 60), 3600..86400 => t!("ago.hours", s / 3600), _ => t!("ago.days", s / 86400) }
}

pub fn dock_menu_items(cfg: &crate::config::Config, id: &str, multi: bool) -> Vec<Mi> {
    let mut v = vec![
        mi(t!("menu.magnify"), Act::Toggle("magnify")).check(cfg.magnify),
        mi(t!("menu.dock.hide"), Act::Toggle("autohide")).check(cfg.autohide),
        mi(t!("set.dock.lock"), Act::Toggle("dock_lock")).check(cfg.dock_lock),
        mi(t!("menu.dock.running"), Act::Toggle("show_running")).check(cfg.show_running),
        if !multi { mi(t!("menu.bar.show"), Act::Toggle("bar")).check(cfg.bar) } else { mi(t!("menu.bar.here"), Act::Screen(id.into(), false)).check(cfg.bar_on()) },
    ];
    if multi { v.push(mi(t!("menu.dock.here"), Act::Screen(id.into(), true)).check(cfg.dock_on())); }
    v.extend([sep(), mi(t!("set.apps.add"), Act::DockPick(false)), mi(t!("group.folders"), Act::DockPick(true)),
        sep(), mi(t!("desk.organize"), Act::Organize(false))]);
    if crate::desk::can_undo() { v.push(mi(t!("desk.undo"), Act::Organize(true))); }
    v.extend([sep(), mi(t!("menu.settings"), Act::Settings), sep(), mi(t!("menu.quit"), Act::Quit)]);
    v
}

pub fn bar_menu_items(cfg: &crate::config::Config, id: &str, multi: bool) -> Vec<Mi> {
    let mut v = vec![mi(t!("menu.bar.hide"), Act::Toggle("bar_autohide")).check(cfg.bar_autohide)];
    if cfg.dock_on() { v.push(mi(t!("menu.dock.hide"), Act::Toggle("autohide")).check(cfg.autohide)); }
    v.push(if !multi { mi(t!("menu.dock.show"), Act::Toggle("dock")).check(cfg.dock) } else { mi(t!("menu.dock.here"), Act::Screen(id.into(), true)).check(cfg.dock_on()) });
    if multi { v.push(mi(t!("menu.bar.here"), Act::Screen(id.into(), false)).check(cfg.bar_on())); }
    v.extend([sep(), mi(t!("menu.settings"), Act::Settings), sep(), mi(t!("menu.quit"), Act::Quit)]);
    v
}

fn plug_line_mi(id: &str, l: crate::plugin::Line) -> Mi {
    if l.sep { return sep(); }
    let t = shorten(&l.text, 60);
    if !l.sub.is_empty() {
        let kids = l.sub.into_iter().map(|c| plug_line_mi(id, c)).collect();
        return mi(&t, Act::PlugSub(kids)).hint("›").check(l.check);
    }
    let media = [":prev", ":playpause", ":next"].iter().position(|m| *m == l.open);
    if let Some(c) = media { mi(&t, Act::Media(c as u8)).check(l.check) }
    else if !l.open.is_empty() { mi(&t, Act::Launch(l.open, l.args)).check(l.check) }
    else if !l.act.is_empty() { mi(&t, Act::PlugAct(id.into(), l.act)).check(l.check) }
    else if l.refresh { mi(&t, Act::PlugRun(id.into())).check(l.check) }
    else { Mi { kind: 3, on: false, ..mi(&t, Act::None).check(l.check) } }
}

fn plugin_menu_body(p: &crate::plugin::Plugin) -> Vec<Mi> {
    let mut v = vec![head(&p.name)];
    if !p.err.is_empty() { v.push(Mi { kind: 3, on: false, ..mi(&shorten(&p.err, 60), Act::None) }); }
    for (key, title) in p.ext.commands() { v.push(mi(title, Act::PlugAct(p.id.clone(), key.clone()))); }
    for l in p.menu() { v.push(plug_line_mi(&p.id, l)); }
    v
}

fn plugin_menu_for(p: &crate::plugin::Plugin) -> Vec<Mi> {
    let mut v = plugin_menu_body(p);
    v.push(sep());
    if p.has_prefs() { v.push(mi(t!("menu.plugin.settings"), Act::PlugPage(p.id.clone()))); }
    if p.alive() { v.push(mi(t!("menu.plugin.refresh"), Act::PlugRun(p.id.clone()))); }
    v.push(mi(t!("menu.plugin.off"), Act::Plug(p.id.clone())));
    v
}

fn layer_plugin_menu_for(p: &crate::plugin::Plugin, x: f32, y: f32) -> Vec<Mi> {
    let mut v = plugin_menu_body(p);
    if p.panel == "custom" || p.has_prefs() {
        v.push(sep());
        if p.panel == "custom" { v.push(mi(t!("menu.plugin.panel"), Act::PlugPanel(p.id.clone(), At::Point(x, y)))); }
        if p.has_prefs() { v.push(mi(t!("menu.plugin.settings"), Act::PlugPage(p.id.clone()))); }
    }
    v
}

#[allow(dead_code)]
fn _i(_: Instant) {}

#[cfg(test)]
mod tests {
    #[test]
    fn notes_follow_the_local_bell_without_changing_toasts() {
        let left = R::new(110., 0., 30., 30.);
        let right = R::new(950., 0., 30., 30.);
        assert!(matches!(notes_anchor(0, 1000., left), At::BelowRight(992.)));
        assert!(matches!(notes_anchor(1, 1000., right), At::Below(8.)));
        assert!(matches!(notes_anchor(2, 1000., left), At::Below(8.)));
        for b in [right, R::default()] {
            assert!(matches!(notes_anchor(2, 1000., b), At::BelowRight(992.)));
        }
        let c = crate::config::Config::parse("notes_pos=2\ntoast_pos=1");
        assert_eq!((c.notes_pos, c.toast_pos), (2, 1));
    }
    #[test]
    fn floating_module_toggles_after_moving() {
        let (from, to) = (At::BelowRight(520.), At::BelowRight(529.));
        assert!(same_trigger(&Kind::Clock, from, to, true));
        assert!(!same_trigger(&Kind::Clock, from, to, false));
        assert!(!same_trigger(&Kind::Menu(vec![]), from, to, true));
        assert!(same_trigger(&Kind::Panel("ai".into()), At::Mid(150.), At::Mid(141.), true));
        assert!(!same_trigger(&Kind::Panel("ai".into()), At::Above(150., 40.), At::Mid(141.), true));
    }
    #[test]
    fn top_dock_only_displaces_overlapping_panels() {
        let plate = Some(RECT { left: -1500, right: -900, top: 45, bottom: 140 });
        let hit = |x| covers_dock(plate, -2400, 1.5, x, 300.);
        assert!(!hit(300.));
        assert!(hit(301.));
        assert!(hit(999.));
        assert!(!hit(1000.));
        assert!(covers_dock(plate, -2400, 1.5, 500., 600.));
        assert!(!covers_dock(None, -2400, 1.5, 600., 300.));
    }
    #[test]
    fn ime_unavailable_offers_switch() {
        let menu = super::ime_unavailable_menu();
        assert!(!menu[0].on);
        assert!(menu.iter().any(|entry| entry.on && matches!(&entry.act, super::Act::Keys(keys) if keys == &[super::VK_LWIN, super::VK_SPACE])));
    }
    #[test]
    fn ime_system_has_settings() {
        let menu = super::ime_menu();
        for target in ["ms-settings:regionlanguage", "ms-settings:typing"] {
            assert!(menu.iter().any(|entry| entry.on && matches!(&entry.act, super::Act::Launch(uri, _) if uri == target)));
        }
    }
    #[test]
    fn winx_tools_exist() {
        let v = super::winx_menu(true);
        assert!(v.iter().any(|m| matches!(&m.act, super::Act::Launch(t, _) if t == ":taskmgr")));
        let dir = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        let tools: Vec<_> = v.iter().filter_map(|m| if let super::Act::Launch(t, _) = &m.act { t.ends_with(".msc").then_some(t) } else { None }).collect();
        assert_eq!(tools.len(), 4);
        for t in tools { assert!(dir.join(t).exists(), "{t}"); }
        // 睡眠后面跟着休眠；关机、重启、注销都要先确认
        assert!(v.windows(2).any(|w| matches!((&w[0].act, &w[1].act), (super::Act::Sleep, super::Act::Hibernate))));
        assert!(!v.iter().any(|m| matches!(m.act, super::Act::Shut(_))));
        assert_eq!(v.iter().filter(|m| matches!(m.act, super::Act::Confirm(..))).count(), 3);
    }
    #[test]
    fn radio_label_fits() {
        let fits = |s: &str| s.chars().count() <= 4;
        assert_eq!(super::radio_label("Home", fits), "Home");
        assert_eq!(super::radio_label("中文📶-5G", fits), "中文📶…");
    }

    use super::*;
    #[test]
    fn ctrl_backspace_stops_at_word_boundaries() {
        for (text, left) in [
            ("", ""), ("  \t\u{3000}", ""), ("Visual Studio  ", "Visual "),
            ("微信Windows11", "微信"), ("Win11设置", "Win11"),
            ("Code.exe", "Code."), ("搜索 ？！", "搜索 "),
            ("PDFビューアー", "PDF"), ("Office설정", "Office"),
        ] {
            assert_eq!(&text[..previous_word_start(text)], left, "{text:?}");
        }
    }
    #[test]
    fn apps_backspace_deletes_character_word_or_selection() {
        let mut p = Popup::new(Kind::Apps, Surface::bare(windows::core::w!("STATIC"), false, 1.0).unwrap(), At::Center);
        p.query = "Visual Studio  编辑器".into();
        p.edit_query(Edit::Back(false));
        assert_eq!(p.query, "Visual Studio  编辑");
        p.edit_query(Edit::Back(true));
        assert_eq!(p.query, "Visual Studio  ");
        p.edit_query(Edit::Back(true));
        assert_eq!(p.query, "Visual ");
        p.query = "Visual Studio".into();
        p.sel_all = true;
        p.edit_query(Edit::Back(true));
        assert!(p.query.is_empty());
        assert!(!p.sel_all);
    }
    #[test]
    fn hand_only_over_things_to_click() {
        use crate::launcher::Do;
        let (small, wide) = (R::new(0.0, 0.0, 26.0, 26.0), R::new(0.0, 0.0, 900.0, 40.0));
        for (r, a, want) in [
            (small, Act::App("a".into()), true), (small, Act::AppsTab(1), true), (small, Act::Keys(vec![VK_F]), true),
            (small, Act::None, false), (small, Act::AppsFocus, false), (small, Act::Group(Do::NameFocus), false), (wide, Act::Keys(vec![]), false),
            (small, Act::Group(Do::CloseFolder), true), (wide, Act::Group(Do::CloseFolder), false),
        ] {
            let x = (r, a);
            assert_eq!(clickable(&x), want, "{:?}", x.1);
        }
    }
    #[test]
    fn prefs_up_needs_a_matching_press() {
        let mut pressed = false; // 切页或失焦已取消按压
        assert!(!accept_up(&Kind::Settings, 0, &mut pressed, false));
        pressed = true;
        assert!(accept_up(&Kind::Settings, 1, &mut pressed, false));
        assert!(!accept_up(&Kind::Settings, 1, &mut pressed, true));
        assert!(accept_up(&Kind::Settings, 0, &mut pressed, true));
        assert!(!accept_up(&Kind::Settings, 0, &mut pressed, false));
        assert!(accept_up(&Kind::Apps, 0, &mut pressed, false));
    }
    #[test]
    fn prefs_busy_during_input_or_press() {
        let mut p = Popup::new(Kind::Settings, Surface::bare(windows::core::w!("STATIC"), false, 1.0).unwrap(), At::Center);
        assert!(!p.prefs_busy());
        p.focus = Some("text".into());
        assert!(p.prefs_busy());
        p.focus = None;
        p.draft = Some(String::new());
        assert!(p.prefs_busy());
        p.draft = None;
        p.drag = Some((R::default(), Act::PlugSlide("n".into())));
        assert!(p.prefs_busy());
        p.drag = None;
        p.prefs_pressed = true;
        assert!(p.prefs_busy());
        p.prefs_pressed = false;
        assert!(!p.prefs_busy());
    }
    #[test]
    fn prefs_writeback_while_dragging_with_text_focus() {
        let mut p = Popup::new(Kind::Settings, Surface::bare(windows::core::w!("STATIC"), false, 1.0).unwrap(), At::Center);
        p.page = Some("a".into());
        p.focus = Some("text".into());
        assert!(!p.editing_set("a", "text"));
        p.draft = Some("draft".into());
        p.drag = Some((R::default(), Act::PlugSlide("n".into())));
        assert!(p.editing_set("a", "text") && p.editing_set("a", "n"));
        assert!(!p.editing_set("b", "text") && !p.editing_set("b", "n") && !p.editing_set("a", "other"));
        p.draft = None;
        p.drag = None;
        assert!(!p.editing_set("a", "text") && !p.editing_set("a", "n"));
    }
    #[test]
    fn calendar() {
        assert_eq!(weekday(2026, 12, 23), 3);
        assert_eq!(weekday(2024, 2, 29), 4);
        assert_eq!((days(2024, 2), days(2026, 2), days(1900, 2)), (29, 28, 28));
    }
    #[test]
    fn bar_and_dock_self_menus_are_distinct() {
        let mut cfg = crate::config::Config::default();
        cfg.o.bar_autohide = true;
        cfg.o.autohide = false;
        let bar = bar_menu_items(&cfg, "m1", false);
        assert_eq!(bar[0].text, "自动隐藏顶栏");
        assert!(bar[0].check);
        assert!(matches!(bar[0].act, Act::Toggle("bar_autohide")));
        assert_eq!(bar[1].text, "自动隐藏 Dock");
        assert!(!bar[1].check);
        assert!(matches!(bar[1].act, Act::Toggle("autohide")));
        assert!(bar.iter().any(|i| i.text == "显示 Dock" && matches!(i.act, Act::Toggle("dock"))));

        let dock = dock_menu_items(&cfg, "m1", false);
        assert_eq!(dock[1].text, "自动隐藏 Dock");
        assert!(matches!(dock[1].act, Act::Toggle("autohide")));
        assert!(dock.iter().any(|i| matches!(i.act, Act::Toggle("dock_lock"))));
        assert!(dock.iter().any(|i| matches!(i.act, Act::Toggle("show_running"))));
        assert!(dock.iter().any(|i| matches!(i.act, Act::DockPick(false))));
        assert!(dock.iter().any(|i| matches!(i.act, Act::DockPick(true))));
        assert!(dock.iter().any(|i| matches!(i.act, Act::Organize(false))));
        assert!(dock.iter().any(|i| i.text == "显示顶栏" && matches!(i.act, Act::Toggle("bar"))));

        // 关闭 Dock 时，顶栏右键菜单不再显示多余的「自动隐藏 Dock」
        cfg.o.dock = false;
        let bar_no_dock = bar_menu_items(&cfg, "m1", true);
        assert!(!bar_no_dock.iter().any(|i| i.text == "自动隐藏 Dock"));
        assert!(bar_no_dock.iter().any(|i| i.text == "在这块屏幕显示顶栏"));
        assert!(bar_no_dock.iter().any(|i| i.text == "在这块屏幕显示 Dock"));
    }
    #[test]
    fn tray_rclick_menu_lifecycle() {
        // 刚右键还在等应用弹菜单：保持打开
        assert_eq!(tray_menu_step(false, 80, false, true, false, true, false), (false, MenuAct::Keep));
        assert_eq!(tray_menu_step(false, 80, false, false, true, false, false), (false, MenuAct::Keep));
        assert_eq!(tray_menu_step(false, 600, false, false, true, false, false), (false, MenuAct::Close));
        // 系统右键菜单（#32768）弹出中：标记已出现并保持打开
        assert_eq!(tray_menu_step(false, 120, true, false, true, false, false), (true, MenuAct::Keep));
        // 自绘弹出菜单（微信 / QQ 等无标题弹窗）打开中：保持打开
        assert_eq!(tray_menu_step(false, 120, false, false, true, true, true), (true, MenuAct::Keep));
        // 按 Esc 取消菜单后焦点留在应用的隐藏托盘窗：把焦点还给溢出面板
        assert_eq!(tray_menu_step(true, 600, false, false, true, false, false), (true, MenuAct::Refocus));
        // 菜单里点了「显示窗口 / 选项」打开正常窗口或对话框：自动收起面板
        assert_eq!(tray_menu_step(true, 600, false, false, true, true, false), (true, MenuAct::Close));
        // 点到别的程序或桌面：自动收起面板
        assert_eq!(tray_menu_step(true, 600, false, false, false, true, false), (true, MenuAct::Close));
        // 点回溢出面板本身：停止轮询，保持打开
        assert_eq!(tray_menu_step(true, 600, false, true, false, true, false), (true, MenuAct::Done));
        // 应用本身忽略右键、500ms 未弹出菜单：停止轮询且保持打开
        assert_eq!(tray_menu_step(false, 520, false, true, false, true, false), (false, MenuAct::Done));
    }
    #[test]
    fn preview_header_keeps_controls_clear_of_text_and_thumbnail() {
        for width in [PREV_TW_MIN, PREV_TW_MAX] {
            let card = R::new(17.0, 17.0, width + 2.0 * PREV_PAD, PREV_HEAD + PREV_TH);
            let (icon, text, close) = preview_header(card, true);
            let (_, plain, same) = preview_header(card, false);
            assert_eq!(close, same);
            assert_eq!((close.w, close.h), (28.0, 28.0));
            assert!(icon.x + icon.w < text.x && text.w > 0.0 && text.x + text.w < close.x);
            assert_eq!(plain.x, icon.x);
            assert_eq!(plain.x + plain.w, text.x + text.w);
            assert!(close.x + close.w <= card.x + card.w && close.y + close.h <= card.y + PREV_HEAD);
        }
    }
    #[test]
    fn preview_slot_adapts_aspect_and_validates_dwm_size() {
        assert_eq!(preview_slot(Some(1548.0 / 1059.0)), (181.0, 124.0));
        assert_eq!(preview_slot(Some(16.0 / 9.0)), (220.0, 124.0));
        assert_eq!(preview_slot(Some(2560.0 / 1306.0)), (224.0, 114.0));
        assert_eq!(preview_slot(Some(0.6)), (132.0, 124.0));
        assert_eq!(preview_slot(None), (184.0, 112.0));

        assert!(valid_thumb_size(1548, 1059, true));
        assert!(!valid_thumb_size(160, 28, true));
        assert!(!valid_thumb_size(0, 0, false));
        assert!(valid_thumb_size(160, 28, false));
    }
    #[test]
    fn preview_media_buttons_match_only_the_playing_app() {
        assert!(media_win_matches("cloudmusic.exe", r"C:\Apps\cloudmusic.exe", ""));
        assert!(media_win_matches("C:\\Apps\\QQMusic.exe", r"C:\Apps\QQMusic.exe", ""));
        assert!(media_win_matches("Chrome", r"C:\Apps\chrome.exe", ""));
        assert!(media_win_matches("Spotify", r"C:\Apps\Spotify.exe", "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"));
        assert!(!media_win_matches("cloudmusic.exe", r"C:\Apps\msedge.exe", ""));
        assert!(!media_win_matches("Music.exe", r"C:\Apps\cloudmusic.exe", ""));
        assert!(!media_win_matches("", r"C:\Apps\cloudmusic.exe", ""));
    }
    #[test]
    fn menu_scroll_keeps_keyboard_selection_visible() {
        let mut items = vec![mi("选项", Act::None); 30];
        assert_eq!(menu_view(&items, 1080.0, 80.0, 0), (760.0, 0.0, 0.0));
        // 1080p 150% 缩放，末项、首项来回跳转，鼠标滚动不能被旧选中项拉回。
        assert_eq!(menu_view(&items, 720.0, 0.0, 30), (696.0, 64.0, 64.0));
        assert_eq!(menu_view(&items, 720.0, 64.0, 1).2, 0.0);
        assert_eq!(menu_view(&items, 720.0, 32.0, 0).2, 32.0);
        items[0] = head("标题");
        items[1] = sep();
        let (h, max, at) = menu_view(&items, 540.0, 999.0, 3);
        assert_eq!((h, max, at), (516.0, 229.0, 35.0));
        assert_eq!(menu_view(&items, 540.0, 0.0, 30).2, max);
    }
    #[test]
    fn menu_hits_stop_at_viewport_edges() {
        let top = M + 5.0;
        let bottom = top + 150.0;
        let row = |y| R::new(0.0, y, 160.0, 25.0);
        assert_eq!(menu_hit(row(top - 25.0), bottom), None);
        assert_eq!(menu_hit(row(top - 10.0), bottom), Some(R { h: 15.0, ..row(top) }));
        assert_eq!(menu_hit(row(bottom - 10.0), bottom), Some(R { h: 10.0, ..row(bottom - 10.0) }));
        assert_eq!(menu_hit(row(bottom), bottom), None);
    }
    #[test]
    fn menu_cascade_side_and_flip() {
        // 右侧空间充足：展开在父菜单右侧，第一项与父行齐平（含阴影边距 M）
        assert_eq!(cascade_pos(400.0, 580.0, 200.0, 180.0, 120.0, 1920.0, 1080.0), (584.0 - M, 195.0 - M));
        // 靠屏幕右边放不下：自动翻到父菜单左侧
        assert_eq!(cascade_pos(1700.0, 1880.0, 200.0, 180.0, 120.0, 1920.0, 1080.0), (1516.0 - M, 195.0 - M));
        // 靠屏幕底部放不下：自动向上收齐不越屏
        assert_eq!(cascade_pos(400.0, 580.0, 1020.0, 180.0, 140.0, 1920.0, 1080.0), (584.0 - M, 934.0 - M));
    }
    #[test]
    fn note_targets_never_fall_back_to_another_instance() {
        use crate::tray::{tests::ONE, Icon, Seat, ICONS};
        use windows::core::{w, PCWSTR};
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, GetDesktopWindow, WS_POPUP};
        let _one = ONE.lock().unwrap();
        let sender = unsafe { CreateWindowExW(Default::default(), w!("STATIC"), PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, None, None) }.unwrap();
        let other = unsafe { GetDesktopWindow() };
        let exe = r"C:\DeskGlazeTest\Targets\Weixin.exe";
        let who = Who::win(exe, sender.0 as isize);
        assert_ne!(who.pid, taskbar::pid_of(other));
        *ICONS.lock().unwrap() = [sender, other].map(|h| Icon {
            hwnd: h.0 as isize, uid: 1, cbmsg: 1234, rev: 1, exe: exe.into(),
            seat: Seat { pid: taskbar::pid_of(h), ..Default::default() }, ..Default::default()
        }).into();
        let pick = |wins: &[tasks::Win]| note_targets(wins, &who, exe, |v|
            pick_note_window(v, &Default::default(), &[], exe, Some(exe), None));
        let mut wins = vec![tasks::Win { hwnd: other.0 as isize, exe: exe.into(), ..Default::default() }];
        assert_eq!(pick(&wins), Some((None, Some((sender.0 as isize, 1)))));
        // 只收到图标更新，没有点击回调。另一份有窗口或只有托盘图标时都不能误开。
        ICONS.lock().unwrap()[0].cbmsg = 0;
        assert_eq!(pick(&wins), None);
        assert_eq!(pick(&[]), None);
        wins.push(tasks::Win { hwnd: sender.0 as isize, exe: exe.into(), ..Default::default() });
        assert_eq!(pick(&wins), Some((Some(sender.0 as isize), None)));
        ICONS.lock().unwrap().clear();
        unsafe { let _ = DestroyWindow(sender); }
    }

    #[test]
    fn note_window_picker_handles_desktop_uwp_pwa_and_mru() {
        let win = |hwnd, exe: &str, aumid: &str, title: &str| tasks::Win { hwnd, exe: exe.into(), aumid: aumid.into(), title: title.into(), ..Default::default() };
        let wins = vec![
            win(10, "C:\\Apps\\Antigravity.exe", "", "DeskGlaze Capybara 插件优化 - Antigravity"),
            win(11, "C:\\Apps\\Antigravity.exe", "", "OtherRepo - Antigravity"),
            win(20, "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", "Chrome", "GitHub - Google Chrome"),
            win(21, "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", "Chrome._crx_mail", "Mail"),
            win(30, "C:\\Windows\\System32\\ApplicationFrameHost.exe", "Microsoft.Settings_8wekyb3d8bbwe!App", "设置"),
            win(31, "C:\\Windows\\System32\\ApplicationFrameHost.exe", "OpenAI.Codex_2p2nqsd0c76g0!App", "Codex"),
        ];
        let mut flash = std::collections::HashSet::new();
        let mru = vec![20, 11, 10];
        // 桌面 Electron 应用无窗口 AUMID，通过反查的 exe 命中，且无标题提示时按 MRU 选最近用过的
        assert_eq!(pick_note_window(&wins, &flash, &mru, "electron.app.Antigravity", Some("c:\\apps\\antigravity.exe"), None), Some(11));
        // 多窗口且通知正文提到另一窗口的工作区/会话标题时，精准切到匹配的那一扇
        assert_eq!(
            pick_note_window(&wins, &flash, &mru, "electron.app.Antigravity", Some("c:\\apps\\antigravity.exe"), Some(("Antigravity", "Antigravity", "Agent finished: DeskGlaze Capybara 插件优化"))),
            Some(10)
        );
        // 若另一扇窗口正在闪烁，优先切到正在闪烁的那扇
        flash.insert(10);
        assert_eq!(pick_note_window(&wins, &flash, &mru, "electron.app.Antigravity", Some("C:\\Apps\\Antigravity.exe"), None), Some(10));
        // 普通 Chrome 与 PWA 互相隔离；未打开的 PWA 不误切到普通 Chrome
        assert_eq!(pick_note_window(&wins, &flash, &mru, "Chrome", Some("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"), None), Some(20));
        assert_eq!(pick_note_window(&wins, &flash, &mru, "Chrome._crx_mail", Some("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"), None), Some(21));
        assert_eq!(pick_note_window(&wins, &flash, &mru, "Chrome._crx_closed", Some("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"), None), None);
        // UWP / MSIX 按精确 AUMID 匹配，不误命中同为 ApplicationFrameHost 的其他应用
        assert_eq!(pick_note_window(&wins, &flash, &mru, "OpenAI.Codex_2p2nqsd0c76g0!App", None, None), Some(31));
        assert_eq!(pick_note_window(&wins, &flash, &mru, "Other.Uwp_8wekyb3d8bbwe!App", None, None), None);
        // 闪烁代记（路径直接作 aumid）也能按 exe 命中并避开 PWA
        assert_eq!(pick_note_window(&wins, &flash, &mru, "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", Some("C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"), None), Some(20));
        // 合成通知对应浏览器时，回退不得误激活 PWA；有精确 AUMID 窗口时仍优先匹配
        let chrome_exe = "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe";
        let only_pwa = vec![win(21, chrome_exe, "Chrome._crx_mail", "Mail")];
        assert_eq!(pick_note_window(&only_pwa, &flash, &[21], "NotifyIconGeneratedAumid_12345", Some(chrome_exe), None), None);
        assert_eq!(pick_note_window(&wins, &flash, &[21, 20], "NotifyIconGeneratedAumid_12345", Some(chrome_exe), None), Some(20));
        let mut with_exact = wins.clone();
        with_exact.push(win(22, chrome_exe, "NotifyIconGeneratedAumid_12345", "Exact"));
        assert_eq!(pick_note_window(&with_exact, &flash, &[21, 20, 22], "NotifyIconGeneratedAumid_12345", Some(chrome_exe), None), Some(22));
    }
    #[test]
    fn note_local_banner_does_not_require_system_banner_replacement() {
        let mut cfg = crate::config::Opts { own_toasts: false, tray_notes: true, ..Default::default() };
        let sys = Note { pid: 0, id: 2, app: "微信".into(), aumid: "Tencent.Weixin".into(), title: String::new(), body: String::new(), time: 0 };
        let local = Note { id: 0xF000_0001, aumid: r"C:\Apps\Weixin.exe".into(), ..sys.clone() };
        let preview = Note { id: 0xF700_0001, aumid: "Lark.exe".into(), ..sys.clone() };
        let mut queue = vec![sys.clone(), local.clone(), preview.clone()];
        queue.retain(|n| banner_enabled(n, &cfg));
        assert_eq!(queue, [local.clone()]);
        cfg.tray_notes = false;
        cfg.preview_feishu = true;
        assert!(banner_enabled(&preview, &cfg) && !banner_enabled(&local, &cfg));
        cfg.own_toasts = true;
        assert!(banner_enabled(&sys, &cfg) && !banner_enabled(&local, &cfg));
    }
    #[test]
    fn note_open_grace_and_recent_system_dedup() {
        let t0 = Instant::now();
        let who = |exe: &str| Who { exe: exe.into(), pid: 0 };
        let log = vec![(who("c:\\apps\\antigravity.exe"), t0)];
        assert!(recently_opened(&log, &who("C:\\Apps\\Antigravity.exe"), t0 + Duration::from_millis(500)));
        assert!(!recently_opened(&log, &who("C:\\Apps\\Antigravity.exe"), t0 + Duration::from_millis(3500)));
        assert!(!recently_opened(&log, &who("C:\\Apps\\Weixin.exe"), t0 + Duration::from_millis(500)));

        let now = 200_000_000_000i64;
        let sys = Note { pid: 0, id: 100, app: "A".into(), aumid: "electron.app.Antigravity".into(), title: "t".into(), body: "b".into(), time: now - 5 * 10_000_000 };
        let old = Note { time: now - 30 * 10_000_000, ..sys.clone() };
        let loc = Note { id: 0xF000_0001, aumid: "C:\\Apps\\Antigravity.exe".into(), ..sys.clone() };
        assert!(is_recent_system_note(&sys, now));
        assert!(!is_recent_system_note(&old, now));
        assert!(!is_recent_system_note(&loc, now));
    }
    #[test]
    fn overflow_uses_current_bar_icons_and_aligns_mixed_rows() {
        let mut p = crate::plugin::test_plugin("timer", "name=Timer\nicon=E916");
        let anchor = R::new(80., 0., 54., 30.);
        p.bar.icon = 0xE787;
        p.bar.color = Some(0x29A86B);
        let icon = bar_plugin_item(&p, anchor);
        assert_eq!((icon.icon, icon.color), (0xE787, Some(0x29A86B)));
        assert!(matches!(&icon.act, Act::PlugBar(id, r) if id == "timer" && *r == anchor));
        p.bar.icon = 0;
        p.bar.text = "01:30".into();
        let plain = bar_plugin_item(&p, anchor);
        assert_eq!(plain.icon, 0);
        assert_eq!(menu_indent(std::slice::from_ref(&plain), 22.), 21.);
        let rows = [plain, icon];
        assert_eq!(menu_indent(&rows, 15.), 29.);
        assert_eq!(menu_indent(&rows, 22.), 36.);
        assert_eq!(menu_indent(&[mi("item", Act::None).check(true)], 22.), 21.);
    }
    #[test]
    fn control_cards_keep_their_anchor_and_separate_icon_actions() {
        let mut p = plugin::Plugin::test_parse("theme", "js=main.js\npanel=custom\n");
        let at = At::BelowRight(719.5);
        let check = |a| assert!(matches!(a, Act::PlugPanel(id, anchor) if id == "theme" && anchor == at));
        let (card, more) = control_plugin_actions(&p, at);
        check(card);
        assert!(more.is_none());

        for state in ["row Day | check=0", "row Day | act=toggle"] {
            p.ctl = crate::panel::el(state);
            let (icon, card) = control_plugin_actions(&p, at);
            assert!(matches!(icon, Act::PlugCtl(id) if id == "theme"));
            check(card.unwrap());
        }
        p.ctl = None;
        p.panel_float = true;
        assert!(matches!(control_plugin_actions(&p, at), (Act::PlugPanel(_, At::Spot), None)));
        p.panel.clear();
        assert!(matches!(control_plugin_actions(&p, at), (Act::PlugCtl(_), None)));
    }
    #[test]
    fn layer_plugin_menu_omits_refresh_and_disable_and_supports_submenu() {
        let mut p = crate::plugin::Plugin::test_parse("pet", "name=桌面宠物\njs=main.js\npanel=custom\nset=speed | 速度 | slider 1 5 1 2\n");
        let crate::live::What::Out(o) = crate::live::parse(r#"{"t":"out","id":"pet","menu":[{"text":"速度","items":[{"text":"慢","act":"s:1","check":true},{"text":"快","act":"s:2","check":false}]},{"text":"静坐","act":"sit","check":true}]}"#).unwrap().what else { panic!() };
        p.test_put(*o);

        let layer = layer_plugin_menu_for(&p, 320.0, 240.0);
        // 桌面图层右键不包含停用（Act::Plug）与刷新（Act::PlugRun）
        assert!(!layer.iter().any(|m| matches!(m.act, Act::Plug(_) | Act::PlugRun(_))));
        assert!(layer.iter().any(|m| matches!(&m.act, Act::PlugPanel(id, At::Point(320., 240.)) if id == "pet")));
        assert!(layer.iter().any(|m| matches!(&m.act, Act::PlugPage(id) if id == "pet")));
        let sub = layer.iter().find(|m| m.text == "速度").unwrap();
        assert_eq!(sub.hint, "›");
        let Act::PlugSub(kids) = &sub.act else { panic!("expected PlugSub") };
        assert_eq!(kids.len(), 2);
        assert!(kids[0].check && !kids[1].check);
        assert!(layer.iter().any(|m| m.text == "静坐" && m.check));

        // 顶栏/Dock 菜单保留 JS 插件异常恢复用的「立即刷新」与「停用此插件」
        let bar_js = plugin_menu_for(&p);
        assert!(bar_js.iter().any(|m| matches!(&m.act, Act::PlugRun(id) if id == "pet")));
        assert!(bar_js.iter().any(|m| matches!(&m.act, Act::Plug(id) if id == "pet")));

        // 同时带 items 和旧宿主回退 act 时，新宿主优先构造悬停二级子菜单 Act::PlugSub
        let crate::live::What::Out(o_fb) = crate::live::parse(r#"{"t":"out","id":"pet","menu":[{"text":"形态","act":"next_form","check":true,"items":[{"text":"飞机","act":"f:1","check":true}]}]}"#).unwrap().what else { panic!() };
        p.test_put(*o_fb);
        let with_fb = layer_plugin_menu_for(&p, 100.0, 100.0);
        let fb_sub = with_fb.iter().find(|m| m.text == "形态").unwrap();
        assert_eq!(fb_sub.hint, "›");
        assert!(fb_sub.check);
        assert!(matches!(&fb_sub.act, Act::PlugSub(k) if k.len() == 1 && k[0].text == "飞机"));

        // 传统 run= 插件在顶栏菜单仍保留「立即刷新」
        let run_p = crate::plugin::Plugin::test_parse("script", "name=脚本\nrun=echo hi\n");
        let bar_run = plugin_menu_for(&run_p);
        assert!(bar_run.iter().any(|m| matches!(&m.act, Act::PlugRun(id) if id == "script")));
    }
}
