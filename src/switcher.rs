//! 自研 Alt+Tab 窗口切换器（含 DeskGlaze 设置窗口）。
//! 各视图共享同一份 MRU 候选和会话。快切路径不创建视图。
pub(crate) mod views;
use views::View;
use crate::app::*;
use crate::gfx::*;
use crate::popup::{Act, At, Kind, Popup, M};
use crate::tasks;
pub use crate::wincard::{Card as Item, Entry};
use crate::wincard::{self, Candidate, CardCache, CardVisual, HEAD, PAD};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
use windows::Win32::Graphics::Gdi::{MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

/// 当前开着的切换器窗口句柄，供 surf_proc 决定是否处理 WM_SYSKEYDOWN / WM_SYSKEYUP
pub static HWND_NOW: AtomicIsize = AtomicIsize::new(0);

const OUT: f32 = 12.0;
const FOOT: f32 = 28.0;
const PENDING_POLL_MS: u32 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstStepAction { ShowNow, Delay, CommitNow }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenOutcome {
    #[default]
    Shown,
    Cancelled,
    DeferCommit,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingStepAct { StepAndKeepHidden, StepAndReveal }

/// 待显示/无界面快切会话收到同轮后续 Step 时，决定继续保持隐藏累计步进还是立即亮屏
pub fn pending_step_act(hidden_commit: bool, alt_held: bool) -> PendingStepAct {
    if hidden_commit || !alt_held { PendingStepAct::StepAndKeepHidden } else { PendingStepAct::StepAndReveal }
}

/// 首次按下 Alt+Tab 时的显示决策：离屏截图模式直接显示；Alt 已松开则直接切窗；否则按开关决定延迟或立即显示
pub fn first_step_action(shot_mode: bool, delay_on: bool, alt_held: bool) -> FirstStepAction {
    if shot_mode { FirstStepAction::ShowNow }
    else if !alt_held { FirstStepAction::CommitNow }
    else if delay_on { FirstStepAction::Delay }
    else { FirstStepAction::ShowNow }
}

/// 判断收到的 Alt+Tab 步进事件是否属于新的物理 Alt 周期
pub fn should_start_new_session(cur_sid: u64, incoming_sid: u64, is_new: bool) -> bool {
    incoming_sid != 0 && cur_sid != incoming_sid && (is_new || cur_sid != 0)
}

/// 判断收到的 Alt+Tab 步进事件所属会话是否已终结（已取消、已完成或已由 UI 结束）
pub fn is_stale_session(sid: u64, cancelled: bool, completed: bool, ended_ui: bool) -> bool {
    sid != 0 && (cancelled || completed || ended_ui)
}

/// 延迟显示准备亮屏前判断是否应中止显示（会话已取消或系统原生切换器已在前台）
pub fn should_abort_pending_reveal(cancelled: bool, sys_switcher_fg: bool) -> bool {
    cancelled || sys_switcher_fg
}

/// 延迟会话准备提交前判断是否应中止激活（会话已取消，或普通延迟态下系统原生切换器已接管前台）
pub fn should_abort_pending_commit(cancelled: bool, hidden_commit: bool, sys_switcher_fg: bool) -> bool {
    cancelled || (!hidden_commit && sys_switcher_fg)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseTarget { Pick(Entry), Close(Entry) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MousePress {
    pub button: u8,
    pub target: MouseTarget,
}

/// 在鼠标按下时锁定卡片/关闭按钮对应的真实条目身份，防止列表刷新重定向释放动作
pub fn resolve_mouse_press(b: u8, hit: Option<&Act>, items: &[Item]) -> Option<MousePress> {
    let target = match (b, hit) {
        (0, Some(Act::SwitchPick(i))) => MouseTarget::Pick(items.get(*i)?.entry),
        (0, Some(Act::SwitchClose(i))) => MouseTarget::Close(items.get(*i)?.entry),
        (2, Some(Act::SwitchPick(i) | Act::SwitchClose(i))) => MouseTarget::Close(items.get(*i)?.entry),
        _ => return None,
    };
    Some(MousePress { button: b, target })
}

/// 在鼠标释放时核实当前命中位置仍对应按下时的同一条目与动作类型
pub fn confirm_mouse_release(press: Option<MousePress>, b: u8, hit: Option<&Act>, items: &[Item]) -> Option<(MouseTarget, usize)> {
    let p = press?;
    if p.button != b { return None; }
    let idx = match (b, p.target, hit) {
        (0, MouseTarget::Pick(entry), Some(Act::SwitchPick(i))) if items.get(*i).map(|x| x.entry) == Some(entry) => *i,
        (0, MouseTarget::Close(entry), Some(Act::SwitchClose(i))) if items.get(*i).map(|x| x.entry) == Some(entry) => *i,
        (2, MouseTarget::Close(entry), Some(Act::SwitchPick(i) | Act::SwitchClose(i))) if items.get(*i).map(|x| x.entry) == Some(entry) => *i,
        _ => return None,
    };
    Some((p.target, idx))
}

/// 滚轮整行对齐滚动，防止半行越界覆盖底部标题与命中区
pub fn wheel_scroll_row(cur_scroll: f32, max_scroll: f32, row_step: f32, wheel_delta: i32) -> f32 {
    if max_scroll <= 0.0 || row_step <= 0.0 || wheel_delta == 0 {
        return cur_scroll.clamp(0.0, max_scroll.max(0.0));
    }
    let cur_row = (cur_scroll / row_step).round();
    let max_row = (max_scroll / row_step).ceil().max(0.0);
    let next_row = (cur_row - (wheel_delta / 120) as f32).clamp(0.0, max_row);
    (next_row * row_step).clamp(0.0, max_scroll)
}

/// 同向从待到达的行继续累加，反向只退回眼前刚离开的那一行。
fn wheel_origin(scroll: f32, target: f32, step: f32, rows: i32) -> f32 {
    if step <= 0.0 || (target - scroll) * rows as f32 <= 0.0 { return target; }
    if rows > 0 { (scroll / step).ceil() * step } else { (scroll / step).floor() * step }
}

/// 比较前后卡片列表：若 (Entry, iconic) 结构发生变化返回 None；否则返回标题或应用名发生变化的下标列表
pub fn diff_card_titles(old: &[Item], new: &[Item]) -> Option<Vec<usize>> {
    if old.len() != new.len() { return None; }
    let mut changed = Vec::new();
    for (i, (a, b)) in old.iter().zip(new.iter()).enumerate() {
        if a.entry != b.entry || a.iconic != b.iconic {
            return None;
        }
        if a.title != b.title || a.app != b.app {
            changed.push(i);
        }
    }
    Some(changed)
}

pub fn filter_key(k: u16) -> bool {
    matches!(k, 0x41..=0x5a | 0x31..=0x39) || VIRTUAL_KEY(k) == VK_BACK
}

fn matches_filter(name: &str, q: &str) -> bool {
    if name.to_lowercase().contains(q) { return true; }
    if !name.chars().any(crate::pinyin::han) { return false; }
    let short: String = name.chars().take(128).collect();
    crate::launcher::initials(&short).to_lowercase().contains(q)
        || crate::pinyin::hit(&short, &crate::pinyin::read(&short), q).is_some()
}

fn filtered(cards: &[Item], q: &str) -> Vec<Item> {
    cards.iter().filter(|it| matches_filter(&it.app, q) || matches_filter(&it.title, q)).cloned().collect()
}

fn numbered_title(i: usize, it: &Item) -> std::borrow::Cow<'_, str> {
    if i < 9 { format!("{}  ·  {}", i + 1, it.title).into() } else { it.title.as_str().into() }
}

/// 会话进行中合并刷新后的候选列表：保留既有存活卡片的相对顺序并原地同步最新属性，新窗口追加到末尾
fn preserve_order<T>(old: &[T], fresh: &mut [T], key: impl Fn(&T) -> Entry) {
    if old.iter().map(&key).eq(fresh.iter().map(&key)) { return; }
    let ranks: std::collections::HashMap<_,_> = old.iter().enumerate().map(|(i,x)| (key(x),i)).collect();
    fresh.sort_by_cached_key(|x| ranks.get(&key(x)).copied().unwrap_or(usize::MAX));
}

/// 同步刷新时在保留当前选中项的前提下剔除已消失条目
pub fn sync_selection(items: &[Entry], prev_sel: Option<Entry>) -> usize {
    if items.is_empty() { return 0; }
    prev_sel.and_then(|e| items.iter().position(|x| *x == e)).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub card_w: f32,
    pub card_h: f32,
    pub gap: f32,
    pub max_cols: usize,
    pub max_rows: usize,
}

impl Default for Layout {
    fn default() -> Self {
        Self::from_opts(&crate::config::Opts::default(), 1920.0, 1080.0)
    }
}

impl Layout {
    /// 卡片宽度由配置决定，缩略图高度跟随屏幕宽高比（夹在 4:3..=16:9）自动计算，避免拉伸；
    /// 小屏或高缩放逻辑视口放不下时等比缩小卡片，避免弹窗超出屏幕被裁切。
    pub fn from_opts(o: &crate::config::Opts, sw: f32, sh: f32) -> Self {
        let aspect = if sw > 0.0 && sh > 0.0 {
            (sw / sh).clamp(4.0 / 3.0, 16.0 / 9.0)
        } else {
            16.0 / 10.0
        };
        let (max_card_w, max_thumb_h) = if sw > 0.0 && sh > 0.0 {
            let max_w = (sw - 2.0 * M - 2.0 * OUT - 12.0).max(96.0);
            let max_h = (sh - 2.0 * M - 2.0 * OUT - FOOT - 12.0).max(80.0);
            (max_w, (max_h - HEAD - PAD).max(36.0))
        } else {
            (320.0, f32::INFINITY)
        };
        let mut card_w = o.switcher_w.clamp(140.0, 320.0).min(max_card_w);
        let raw_thumb_h = ((card_w - 2.0 * PAD).max(48.0) / aspect).round().max(36.0);
        let thumb_h = if raw_thumb_h > max_thumb_h {
            let th = max_thumb_h;
            card_w = (th * aspect + 2.0 * PAD).round().clamp(96.0, max_card_w);
            th
        } else {
            raw_thumb_h
        };
        let card_h = HEAD + thumb_h + PAD;
        Self {
            card_w,
            card_h,
            gap: o.switcher_gap.clamp(4.0, 24.0),
            max_cols: (o.switcher_cols.round() as usize).clamp(2, 8),
            max_rows: (o.switcher_rows.round() as usize).clamp(1, 6),
        }
    }
}

#[derive(Debug, Default)]
pub struct State {
    pub items: Vec<Item>,
    /// 还没显示时只存候选身份；绘制中转回隐藏提交时也走同一条路径。
    pending: Vec<Candidate>,
    unfiltered: Vec<Item>,
    filter: String,
    pub sel: usize,
    pub cols: usize,
    pub mouse_origin: Option<(f32, f32)>,
    pub mouse_active: bool,
    pub hover_card: Option<usize>,
    pub hover_close: Option<usize>,
    pub pending_show: bool,
    pub hidden_commit: bool,
    pub pending_view: Option<usize>,
    pub session_id: u64,
    pub cancelled_sessions: RefCell<VecDeque<u64>>,
    pub completed_sessions: RefCell<VecDeque<u64>>,
    /// 当前切换会话内用户点了关闭、但尚未退出（如正在弹保存框）的窗口，关闭切换器时清空
    pub dismissed: Vec<isize>,
    pub mouse_press: Option<MousePress>,
    pub draw_failed: Cell<bool>,
    pub prev_fg: isize,
    pub open_outcome: Cell<OpenOutcome>,
    pub dirty_rects: RefCell<Option<Vec<R>>>,
    pub paint_clip: Cell<Option<R>>,
    pub want_hits: Cell<bool>,
    pub cache: CardCache,
}

impl State {
    fn buffer_commit(&mut self) {
        self.pending = self.items.drain(..).map(|c| (c.entry,c.hwnd,c.iconic)).collect();
        self.clear_bitmaps();
        self.pending_show = true;
        self.hidden_commit = true;
    }

    pub fn clear_bitmaps(&self) {
        self.cache.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub cols: usize,
    pub rows: usize,
    pub vis_rows: usize,
    pub w: f32,
    pub h: f32,
    pub view_h: f32,
    pub max_scroll: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDir { Left, Right, Up, Down, Home, End }

/// 计算网格尺寸与滚动范围（按配置上限并受屏幕尺寸钳制）
pub fn grid_metrics(count: usize, sw: f32, sh: f32, lay: &Layout) -> Grid {
    if count == 0 {
        return Grid { cols: 1, rows: 0, vis_rows: 0, w: 320.0, h: 96.0, view_h: 44.0, max_scroll: 0.0 };
    }
    let avail_w = (sw - 2.0 * M - 2.0 * OUT - 12.0).max(lay.card_w);
    let fit_cols = (((avail_w + lay.gap) / (lay.card_w + lay.gap)).floor() as usize).clamp(1, lay.max_cols);
    let cols = count.min(fit_cols).max(1);
    let rows = count.div_ceil(cols);
    let avail_h = (sh - 2.0 * M - 2.0 * OUT - FOOT - 12.0).max(lay.card_h);
    let fit_rows = (((avail_h + lay.gap) / (lay.card_h + lay.gap)).floor() as usize).clamp(1, lay.max_rows);
    let vis_rows = rows.min(fit_rows).max(1);
    let grid_w = cols as f32 * lay.card_w + (cols - 1) as f32 * lay.gap;
    let total_h = rows as f32 * lay.card_h + (rows - 1) as f32 * lay.gap;
    let view_h = vis_rows as f32 * lay.card_h + (vis_rows - 1) as f32 * lay.gap;
    Grid {
        cols,
        rows,
        vis_rows,
        w: grid_w + 2.0 * OUT,
        h: view_h + 2.0 * OUT + FOOT,
        view_h,
        max_scroll: (total_h - view_h).max(0.0),
    }
}

/// 初始选中项：仅当第 0 项为当前可见前台窗口时正向 Alt+Tab 才跳过它选中第 1 项
pub fn initial_sel(len: usize, first_is_fg: bool, delta: isize) -> usize {
    if len <= 1 { 0 } else if delta >= 0 { usize::from(first_is_fg) } else { len - 1 }
}

/// 关闭某个卡片后重新计算键盘选中项下标（列表为空返回 None）
pub fn close_sel_after(sel: usize, closed: usize, len_before: usize) -> Option<usize> {
    let after = len_before.checked_sub(1)?;
    if after == 0 { return None; }
    let next = if closed < sel { sel - 1 } else { sel };
    Some(next.min(after - 1))
}

/// 二维网格键盘导航
pub fn nav_index(sel: usize, len: usize, cols: usize, dir: NavDir) -> usize {
    if len == 0 { return 0; }
    let cols = cols.max(1);
    let sel = sel.min(len - 1);
    match dir {
        NavDir::Left => (sel + len - 1) % len,
        NavDir::Right => (sel + 1) % len,
        NavDir::Home => 0,
        NavDir::End => len - 1,
        NavDir::Up => {
            if sel >= cols {
                sel - cols
            } else {
                let col = sel % cols;
                let last_row = (len - 1) / cols;
                let cand = last_row * cols + col;
                if cand < len { cand } else if last_row > 0 { (last_row - 1) * cols + col } else { sel }
            }
        }
        NavDir::Down => {
            if sel + cols < len { sel + cols } else { sel % cols }
        }
    }
}

/// 计算切换器鼠标移动后的悬停状态与是否需要重绘（对齐 Windows：永不修改键盘选中项 sel）
pub fn mouse_move_plan(
    origin: Option<(f32, f32)>,
    active: bool,
    m: (f32, f32),
    sel: usize,
    hover_card: Option<usize>,
    hover_close: Option<usize>,
    hit: Option<Act>,
    len: usize,
) -> (Option<(f32, f32)>, bool, Option<usize>, Option<usize>, bool) {
    let origin = origin.or(Some(m));
    let active = active || origin.is_some_and(|(ox, oy)| (m.0 - ox).hypot(m.1 - oy) > 4.0);
    let new_hover_card = if active {
        match hit {
            Some(Act::SwitchPick(i) | Act::SwitchClose(i)) if i < len => Some(i),
            _ => None,
        }
    } else {
        None
    };
    let new_hover_close = match hit {
        Some(Act::SwitchClose(i)) if i < len && (i == sel || Some(i) == new_hover_card) => Some(i),
        _ => None,
    };
    let need_redraw = new_hover_card != hover_card || new_hover_close != hover_close;
    (origin, active, new_hover_card, new_hover_close, need_redraw)
}

pub fn rects_overlap(a: R, b: R) -> bool {
    a.x < b.x + b.w && a.x + a.w > b.x && a.y < b.y + b.h && a.y + a.h > b.y
}

/// 第 idx 张卡片在窗口逻辑坐标中的脏矩形（严格夹在 plate 内侧，不触及圆角描边与阴影）
pub fn card_rect(idx: usize, grid: &Grid, lay: &Layout, scroll: f32) -> Option<R> {
    if grid.cols == 0 || grid.view_h <= 0.0 { return None; }
    let row = idx / grid.cols;
    let col = idx % grid.cols;
    let cx = M + OUT + col as f32 * (lay.card_w + lay.gap);
    let cy = M + OUT + row as f32 * (lay.card_h + lay.gap) - scroll;
    let x0 = (cx - 1.0).max(M + OUT - 1.0);
    let y0 = (cy - 1.0).max(M + OUT - 1.0);
    let x1 = (cx + lay.card_w + 1.0).min(M + grid.w - OUT + 1.0);
    let y1 = (cy + lay.card_h + 1.0).min(M + OUT + grid.view_h + 1.0);
    (x1 > x0 && y1 > y0).then(|| R::new(x0, y0, x1 - x0, y1 - y0))
}

/// 底部标题栏在窗口逻辑坐标中的脏矩形（严格位于 plate 内侧）
pub fn footer_rect(grid: &Grid) -> R {
    let fy = M + OUT + grid.view_h + 6.0;
    R::new(M + OUT - 1.0, fy - 1.0, (grid.w - 2.0 * OUT + 2.0).max(0.0), 22.0)
}

/// 合并相交矩形或同一行的相邻卡片矩形（不把卡片与底部标题栏合并成整窗包围盒）
pub fn merge_dirty(rects: Vec<R>) -> Vec<R> {
    let mut out: Vec<R> = rects.into_iter().filter(|r| r.w > 0.0 && r.h > 0.0).collect();
    let should_merge = |a: R, b: R| -> bool {
        if rects_overlap(a, b) { return true; }
        let same_row = (a.y - b.y).abs() < 2.0 && (a.h - b.h).abs() < 2.0;
        if !same_row { return false; }
        let gap = (a.x - (b.x + b.w)).max(b.x - (a.x + a.w));
        gap <= 32.0
    };
    let union = |a: R, b: R| -> R {
        let x0 = a.x.min(b.x);
        let y0 = a.y.min(b.y);
        let x1 = (a.x + a.w).max(b.x + b.w);
        let y1 = (a.y + a.h).max(b.y + b.h);
        R::new(x0, y0, x1 - x0, y1 - y0)
    };
    loop {
        let mut merged = false;
        let mut i = 0;
        while i < out.len() {
            let mut j = i + 1;
            while j < out.len() {
                if should_merge(out[i], out[j]) {
                    out[i] = union(out[i], out[j]);
                    out.remove(j);
                    merged = true;
                } else {
                    j += 1;
                }
            }
            i += 1;
        }
        if !merged { break; }
    }
    out
}

impl App {
    pub fn switcher_open_view(&mut self) -> Option<Option<usize>> {
        self.home(|a| {
            if matches!(a.pop, Some(Popup { kind: Kind::Switcher, .. })) {
                Some(None)
            } else {
                a.rest.iter().position(|v| matches!(v.pop, Some(Popup { kind: Kind::Switcher, .. }))).map(Some)
            }
        })
    }

    fn switcher_collect(&self, preferred_fg: isize) -> (Vec<Item>, bool, isize) {
        self.collect_win_cards(self.cfg.switcher_here, HWND_NOW.load(SeqCst), preferred_fg, &self.switcher.dismissed)
    }

    fn record_cancelled_session(&self, sid: u64) {
        if sid == 0 { return; }
        let mut q = self.switcher.cancelled_sessions.borrow_mut();
        if !q.contains(&sid) {
            if q.len() >= 16 { q.pop_front(); }
            q.push_back(sid);
        }
    }

    fn record_completed_session(&self, sid: u64) {
        if sid == 0 { return; }
        let mut q = self.switcher.completed_sessions.borrow_mut();
        if !q.contains(&sid) {
            if q.len() >= 16 { q.pop_front(); }
            q.push_back(sid);
        }
    }

    pub(crate) fn switcher_session_cancelled(&self, sid: u64) -> bool {
        sid != 0 && (self.switcher.cancelled_sessions.borrow().contains(&sid) || crate::winkey::is_session_cancelled(sid))
    }

    pub(crate) fn switcher_cancelled_pending(&self) -> bool {
        self.switcher_session_cancelled(self.switcher.session_id)
    }

    pub(crate) fn switcher_up_queued(&self, sid: u64) -> bool {
        crate::winkey::has_queued_up(sid)
    }

    fn switcher_queue_dirty(&self, cards: &[usize], footer: bool, previous: Option<usize>) {
        let len = self.switcher.items.len();
        let Some(p) = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Switcher)) else {
            *self.switcher.dirty_rects.borrow_mut() = None;
            return;
        };
        if len == 0 {
            *self.switcher.dirty_rects.borrow_mut() = None;
            return;
        }
        let (sw, sh) = (
            (self.screen.right - self.screen.left) as f32 / self.scale,
            (self.screen.bottom - self.screen.top) as f32 / self.scale,
        );
        if View::from_id(self.cfg.switcher_view) != View::Grid {
            *self.switcher.dirty_rects.borrow_mut() = if p.go.has("#stage") { None }
                else { self.view_dirty(sw, sh, cards, footer, previous) };
            return;
        }
        let lay = Layout::from_opts(&self.cfg.o, sw, sh);
        let grid = grid_metrics(len, sw, sh, &lay);
        let mut seen = Vec::with_capacity(cards.len());
        let mut rects = Vec::with_capacity(cards.len() + usize::from(footer));
        for &idx in cards {
            if idx < len && !seen.contains(&idx) {
                seen.push(idx);
                if let Some(r) = card_rect(idx, &grid, &lay, p.scroll) {
                    rects.push(r);
                }
            }
        }
        if footer {
            rects.push(footer_rect(&grid));
        }
        let merged = merge_dirty(rects);
        *self.switcher.dirty_rects.borrow_mut() = (!merged.is_empty()).then_some(merged);
    }

    fn switcher_step_in_open(&mut self, delta: isize) {
        let n = self.switcher.items.len();
        if n > 0 {
            let sel = (self.switcher.sel as isize + delta).rem_euclid(n as isize) as usize;
            self.switcher_select(sel);
        }
    }

    fn switcher_select(&mut self, sel: usize) {
        let old = std::mem::replace(&mut self.switcher.sel, sel);
        if old != sel && View::from_id(self.cfg.switcher_view) == View::Stage {
            if let Some(p) = self.pop.as_ref().filter(|p| p.surf.direct() && !p.surf.heavy() && self.fx_ok()) {
                p.go.put("#stage", 0.);
            }
        }
        let hc = self.switcher.hover_card.take();
        let hx = self.switcher.hover_close.take();
        self.switcher.mouse_active = false;
        if self.switcher_ensure_visible() {
            *self.switcher.dirty_rects.borrow_mut() = None;
        } else if sel != old || hc.is_some() || hx.is_some() {
            let changed = [old, sel, hc.unwrap_or(old), hx.unwrap_or(old)];
            self.switcher_queue_dirty(&changed, sel != old, (sel != old).then_some(old));
        } else if !self.pop.as_ref().is_some_and(|p| p.stale) {
            return;
        }
        self.draw_pop();
    }

    pub fn switcher_step_session(&mut self, delta: isize, sid: u64, is_new: bool) {
        if is_stale_session(
            sid,
            self.switcher_session_cancelled(sid),
            self.switcher.completed_sessions.borrow().contains(&sid),
            crate::winkey::is_session_ended(sid),
        ) {
            return;
        }
        let open_view = self.switcher_open_view();
        if open_view.is_some() || self.switcher.pending_show {
            if should_start_new_session(self.switcher.session_id, sid, is_new) {
                let old_sid = self.switcher.session_id;
                if old_sid != 0 && self.switcher_session_cancelled(old_sid) {
                    if self.switcher.pending_show {
                        self.switcher_clear_state();
                    } else if let Some(v) = open_view {
                        self.at_view(v, |a| a.switcher_cancel());
                    }
                } else if self.switcher.pending_show {
                    self.switcher_commit_pending();
                } else if let Some(v) = open_view {
                    self.at_view(v, |a| a.switcher_commit());
                }
            } else if let Some(view) = open_view {
                self.at_view(view, |a| a.switcher_step_in_open(delta));
                return;
            } else {
                if self.switcher_cancelled_pending() {
                    self.switcher_clear_state();
                    return;
                }
                let n = self.switcher.pending.len();
                if n > 0 {
                    self.switcher.sel = (self.switcher.sel as isize + delta).rem_euclid(n as isize) as usize;
                }
                match pending_step_act(self.switcher.hidden_commit, crate::winkey::alt_still_down()) {
                    PendingStepAct::StepAndKeepHidden => {
                        self.switcher.hidden_commit = true;
                        self.untimer(T_SWITCH_SHOW);
                        self.timer(T_SWITCH, PENDING_POLL_MS);
                    }
                    PendingStepAct::StepAndReveal => self.switcher_reveal_pending(),
                }
                return;
            }
        }
        crate::fx::cancel_alt_preview();
        let fg = unsafe { GetForegroundWindow() };
        let to = if !fg.0.is_null() {
            let mon = unsafe { MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST) }.0 as isize;
            self.view_on(mon)
        } else {
            self.mouse_view()
        };
        self.at_view(to, |a| {
            let (pending, first_is_fg, prev_fg) = a.collect_candidates(a.cfg.switcher_here, 0, 0, &[]);
            let len = pending.len();
            let sel = initial_sel(len, first_is_fg, delta);
            let alt_held = crate::winkey::alt_still_down();
            let action = first_step_action(cfg!(feature = "shot"), a.cfg.switcher_delay_on, alt_held);
            if action == FirstStepAction::CommitNow {
                if a.switcher_session_cancelled(sid) { return; }
                if sid == 0 {
                    if let Some(&(entry, ..)) = pending.get(sel) { wincard::activate(a, entry); }
                    return;
                }
            }
            let show = action == FirstStepAction::ShowNow;
            a.switcher = State {
                sel, prev_fg, session_id: sid, pending_show: !show,
                hidden_commit: action == FirstStepAction::CommitNow,
                pending_view: if show { None } else { to },
                cancelled_sessions: std::mem::take(&mut a.switcher.cancelled_sessions),
                completed_sessions: std::mem::take(&mut a.switcher.completed_sessions),
                want_hits: Cell::new(true),
                ..Default::default()
            };
            if show {
                a.switcher.items = a.materialize_cards(&pending);
                a.open(Kind::Switcher, At::Center);
                a.switcher_cleanup_if_aborted();
            } else {
                // 即使 Alt 已松开，也要先消化同一轮已经排队的步进，再由 Up 一次提交。
                a.switcher.pending = pending;
                a.timer(T_SWITCH, PENDING_POLL_MS);
                if action == FirstStepAction::Delay {
                    a.timer(T_SWITCH_SHOW, (a.cfg.switcher_delay.round() as u32).clamp(50, 500));
                }
            }
        });
    }

    pub fn switcher_show_due(&mut self) {
        self.untimer(T_SWITCH_SHOW);
        if !self.switcher.pending_show || self.switcher.hidden_commit { return; }
        if self.switcher_cancelled_pending() {
            self.switcher_clear_state();
            return;
        }
        if !crate::winkey::alt_still_down() {
            self.switcher_commit_pending();
            return;
        }
        self.switcher_reveal_pending();
    }

    /// 离屏绘制完成前发现 Alt 已松开或 Up 已入队：保持隐藏，转入无界面缓冲等待排在 Up 前面的同轮 Step 消费完毕
    pub(crate) fn switcher_defer_commit_hidden(&mut self) {
        if let Some(p) = self.pop.take() {
            self.stash_switcher(p);
        }
        HWND_NOW.store(0, SeqCst);
        self.untimer(T_SWITCH_SHOW);
        self.switcher.buffer_commit();
        self.switcher.pending_view = self.at;
        self.switcher.open_outcome.set(OpenOutcome::Shown);
        self.timer(T_SWITCH, PENDING_POLL_MS);
    }

    pub fn switcher_sync_pending(&mut self) {
        if !self.switcher.pending_show { return; }
        let rest_len = self.home(|a| a.rest.len());
        let to = self.switcher.pending_view.filter(|&i| i < rest_len);
        let prev = self.switcher.pending.get(self.switcher.sel).map(|it| it.0);
        let mut fresh = self.at_view(to, |a| {
            a.collect_candidates(a.cfg.switcher_here, 0, a.switcher.prev_fg, &a.switcher.dismissed).0
        });
        if fresh.is_empty() { self.switcher_clear_state(); return; }
        preserve_order(&self.switcher.pending, &mut fresh, |it| it.0);
        self.switcher.sel = fresh.iter().position(|it| Some(it.0) == prev).unwrap_or(0);
        self.switcher.pending = fresh;
    }

    fn switcher_cleanup_if_aborted(&mut self) {
        if self.switcher_open_view().is_none() && !self.switcher.pending_show && !self.switcher.items.is_empty() {
            if cfg!(feature = "shot") {
                self.switcher_clear_state();
            } else {
                self.switcher_handle_draw_failed();
            }
        }
    }

    fn switcher_reveal_pending(&mut self) {
        self.untimer(T_SWITCH_SHOW);
        if !self.switcher.pending_show { return; }
        let sys_fg = !cfg!(feature = "shot") && crate::winkey::is_system_switcher_fg();
        if should_abort_pending_reveal(self.switcher_cancelled_pending(), sys_fg) {
            self.switcher_clear_state();
            return;
        }
        self.switcher.pending_show = false;
        let rest_len = self.home(|a| a.rest.len());
        let to = self.switcher.pending_view.filter(|&i| i < rest_len);
        self.switcher.pending_view = to;
        self.at_view(to, |a| {
            let mut keys = std::mem::take(&mut a.switcher.pending);
            let prev = keys.get(a.switcher.sel).map(|it| it.0);
            keys.retain(|it| match it.0 {
                Entry::Win(h) => tasks::is_window(h),
                Entry::Prefs => a.prefs.is_some(),
            });
            a.switcher.items = a.materialize_cards(&keys);
            if a.switcher.items.is_empty() { a.switcher_clear_state(); return; }
            a.switcher.sel = a.switcher.items.iter().position(|it| Some(it.entry) == prev).unwrap_or(0);
            a.open(Kind::Switcher, At::Center);
        });
        self.switcher_cleanup_if_aborted();
    }

    fn switcher_commit_pending(&mut self) {
        let sid = self.switcher.session_id;
        let sys_fg = !cfg!(feature = "shot") && !self.switcher.hidden_commit && crate::winkey::is_system_switcher_fg();
        if should_abort_pending_commit(self.switcher_cancelled_pending(), self.switcher.hidden_commit, sys_fg) {
            self.record_cancelled_session(sid);
            self.switcher_clear_state();
            return;
        }
        self.record_completed_session(sid);
        let prefs_alive = self.prefs.is_some();
        let picked = self.switcher.pending.get(self.switcher.sel)
            .map(|it| it.0)
            .filter(|&e| match e {
                Entry::Win(h) => tasks::is_window(h),
                Entry::Prefs => prefs_alive,
            });
        self.switcher_clear_state();
        if let Some(entry) = picked {
            wincard::activate(self, entry);
        }
    }

    pub(crate) fn switcher_handle_draw_failed(&mut self) {
        let prev_fg = self.switcher.prev_fg;
        let old = self.pop.take();
        self.switcher_cache = None;
        drop(old);
        HWND_NOW.store(0, SeqCst);
        self.untimer(T_SWITCH_SHOW);
        if self.switcher_cancelled_pending() {
            self.switcher_clear_state();
            if tasks::is_window(prev_fg) && !cfg!(feature = "shot") {
                unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(tasks::hw(prev_fg)); }
            }
            return;
        }
        if self.switcher.session_id != 0 || crate::winkey::alt_still_down() {
            // 销毁不可信绘制资源后转入无界面累计提交路径，由统一终止逻辑记录完成状态并单次激活
            self.switcher.buffer_commit();
            self.switcher.pending_view = self.switcher.pending_view.or(self.at);
            self.switcher.draw_failed.set(false);
            self.switcher.open_outcome.set(OpenOutcome::Shown);
            self.timer(T_SWITCH, PENDING_POLL_MS);
            return;
        }
        let prefs_alive = self.prefs.is_some();
        let picked = self.switcher.items.get(self.switcher.sel)
            .map(|it| it.entry)
            .filter(|&e| match e {
                Entry::Win(h) => tasks::is_window(h),
                Entry::Prefs => prefs_alive,
            });
        self.switcher_clear_state();
        if let Some(entry) = picked {
            wincard::activate(self, entry);
        } else if tasks::is_window(prev_fg) && !cfg!(feature = "shot") {
            unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(tasks::hw(prev_fg)); }
        }
    }

    pub fn switcher_clear_state(&mut self) {
        let ended_sid = self.switcher.session_id;
        if ended_sid != 0 {
            crate::winkey::mark_session_ended(ended_sid);
        }
        HWND_NOW.store(0, SeqCst);
        self.untimer(T_SWITCH);
        self.untimer(T_SWITCH_SHOW);
        self.switcher.items.clear();
        self.switcher.pending.clear();
        self.switcher.unfiltered.clear();
        self.switcher.filter.clear();
        self.switcher.sel = 0;
        self.switcher.mouse_origin = None;
        self.switcher.mouse_active = false;
        self.switcher.hover_card = None;
        self.switcher.hover_close = None;
        self.switcher.pending_show = false;
        self.switcher.hidden_commit = false;
        self.switcher.pending_view = None;
        self.switcher.session_id = 0;
        self.switcher.dismissed.clear();
        self.switcher.mouse_press = None;
        self.switcher.draw_failed.set(false);
        self.switcher.prev_fg = 0;
        self.switcher.open_outcome.set(OpenOutcome::Shown);
        *self.switcher.dirty_rects.borrow_mut() = None;
        self.switcher.paint_clip.set(None);
        self.switcher.want_hits.set(true);
        self.switcher.clear_bitmaps();
    }

    pub(crate) fn switcher_ensure_visible(&mut self) -> bool {
        let len = self.switcher.items.len();
        if len == 0 { return false; }
        let (sw, sh) = (
            (self.screen.right - self.screen.left) as f32 / self.scale,
            (self.screen.bottom - self.screen.top) as f32 / self.scale,
        );
        if View::from_id(self.cfg.switcher_view) != View::Grid {
            // 其它视图由选中项直接确定可见页，不启动网格滚动动画。
            self.switcher.cols = self.view_columns(sw, sh);
            return false;
        }
        let lay = Layout::from_opts(&self.cfg.o, sw, sh);
        let grid = grid_metrics(len, sw, sh, &lay);
        self.switcher.cols = grid.cols;
        let row = self.switcher.sel.min(len - 1) / grid.cols;
        let row_top = row as f32 * (lay.card_h + lay.gap);
        let row_bot = row_top + lay.card_h;
        if let Some(p) = &mut self.pop {
            if matches!(p.kind, Kind::Switcher) {
                let was = p.scroll;
                if row_top < p.scroll {
                    p.scroll = row_top;
                } else if row_bot > p.scroll + grid.view_h {
                    p.scroll = (row_bot - grid.view_h).min(grid.max_scroll);
                }
                p.scroll = p.scroll.clamp(0.0, grid.max_scroll);
                return (p.scroll - was).abs() > 0.01;
            }
        }
        false
    }

    pub fn switcher_mouse_move(&mut self, m: (f32, f32)) {
        let len = self.switcher.items.len();
        let Some(p) = &mut self.pop else { return };
        p.mouse = m;
        let hit = p.hit_act();
        let old_hc = self.switcher.hover_card;
        let old_hx = self.switcher.hover_close;
        let (origin, active, hover_card, hover_close, redraw) = mouse_move_plan(
            self.switcher.mouse_origin,
            self.switcher.mouse_active,
            m,
            self.switcher.sel,
            old_hc,
            old_hx,
            hit,
            len,
        );
        self.switcher.mouse_origin = origin;
        self.switcher.mouse_active = active;
        self.switcher.hover_card = hover_card;
        self.switcher.hover_close = hover_close;
        if redraw {
            let mut changed = Vec::with_capacity(4);
            for idx in [old_hc, hover_card, old_hx, hover_close].into_iter().flatten() {
                changed.push(idx);
            }
            self.switcher_queue_dirty(&changed, false, None);
            self.draw_pop();
        }
    }

    pub fn switcher_mouse_leave(&mut self) {
        if let Some(p) = &mut self.pop { p.mouse = (-1.0, -1.0); }
        let old_hc = self.switcher.hover_card.take();
        let old_hx = self.switcher.hover_close.take();
        if old_hc.is_some() || old_hx.is_some() {
            let mut changed = Vec::with_capacity(2);
            if let Some(i) = old_hc { changed.push(i); }
            if let Some(i) = old_hx { changed.push(i); }
            self.switcher_queue_dirty(&changed, false, None);
            self.draw_pop();
        }
    }

    // Only the foreground switcher handles these keys. No text goes through the global hook.
    fn switcher_filter(&mut self, k: u16) {
        let state = &mut self.switcher;
        if (0x31..=0x39).contains(&k) {
            let i = (k - 0x31) as usize;
            if i < state.items.len() {
                state.sel = i;
                self.switcher_commit();
            }
            return;
        }
        if VIRTUAL_KEY(k) == VK_BACK {
            if state.filter.pop().is_none() { return; }
        } else {
            if state.filter.len() >= 48 { return; }
            if state.filter.is_empty() { state.unfiltered = std::mem::take(&mut state.items); }
            state.filter.push((k as u8).to_ascii_lowercase() as char);
        }
        state.items = if state.filter.is_empty() { std::mem::take(&mut state.unfiltered) }
            else { filtered(&state.unfiltered, &state.filter) };
        state.sel = 0;
        state.mouse_press = None;
        state.hover_card = None;
        state.hover_close = None;
        state.mouse_active = false;
        state.dirty_rects.get_mut().take();
        if let Some(p) = self.pop.as_mut() {
            p.go.cancel_wheel();
            p.scroll = 0.;
        }
        self.switcher_ensure_visible();
        self.draw_pop();
    }

    pub fn switcher_key(&mut self, k: u16) {
        if filter_key(k) { return self.switcher_filter(k); }
        let vk = VIRTUAL_KEY(k);
        let len = self.switcher.items.len();
        let cols = self.switcher.cols.max(1);
        match vk {
            VK_ESCAPE => self.switcher_cancel(),
            VK_RETURN => self.switcher_commit(),
            VK_DELETE if len > 0 => self.switcher_close_at(self.switcher.sel.min(len - 1)),
            VK_TAB => {
                let shift = unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0;
                self.switcher_step_in_open(if shift { -1 } else { 1 });
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END if len > 0 => {
                let dir = match vk {
                    VK_LEFT => NavDir::Left,
                    VK_RIGHT => NavDir::Right,
                    VK_UP => NavDir::Up,
                    VK_DOWN => NavDir::Down,
                    VK_HOME => NavDir::Home,
                    _ => NavDir::End,
                };
                let next = if View::from_id(self.cfg.switcher_view) == View::Icons {
                    views::icon_nav(&self.switcher.items, self.switcher.sel, dir)
                } else {
                    nav_index(self.switcher.sel, len, cols, dir)
                };
                self.switcher_select(next);
            }
            _ => {}
        }
    }

    pub fn switcher_commit(&mut self) {
        if !matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) { return; }
        self.record_completed_session(self.switcher.session_id);
        let picked = self.switcher.items.get(self.switcher.sel).map(|it| it.entry);
        let empty = picked.is_none();
        self.switcher_clear_state();
        self.close_pop_ex(empty);
        if let Some(entry) = picked {
            wincard::activate(self, entry);
        }
    }

    pub fn switcher_cancel(&mut self) {
        if !matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) { return; }
        self.switcher_clear_state();
        self.close_pop();
    }

    pub fn switcher_wheel(&mut self, d: i32) {
        let len = self.switcher.items.len();
        if len == 0 { return; }
        let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Switcher)) else { return };
        let rows = p.go.wheel_notches(d);
        if rows == 0 { return; }
        if View::from_id(self.cfg.switcher_view) != View::Grid {
            self.switcher_step_in_open(-(rows as isize));
            return;
        }
        let (sw, sh) = (
            (self.screen.right - self.screen.left) as f32 / self.scale,
            (self.screen.bottom - self.screen.top) as f32 / self.scale,
        );
        let lay = Layout::from_opts(&self.cfg.o, sw, sh);
        let grid = grid_metrics(len, sw, sh, &lay);
        let row_step = lay.card_h + lay.gap;
        let target = p.go.wheel.get().unwrap_or(p.scroll);
        let from = wheel_origin(p.scroll, target, row_step, rows);
        let next = wheel_scroll_row(from, grid.max_scroll, row_step, rows * 120);
        if (next - target).abs() > 0.01 {
            p.go.wheel_to(p.scroll, next);
            p.max = grid.max_scroll;
            *self.switcher.dirty_rects.borrow_mut() = None;
            self.pop_soon();
        }
    }

    pub fn switcher_commit_any(&mut self, sid: u64) {
        if sid != 0 {
            if !self.switcher.pending_show && self.switcher_open_view().is_none() { return; }
            if self.switcher.session_id != sid { return; }
            if self.switcher_session_cancelled(sid) || crate::winkey::is_session_ended(sid) {
                self.switcher_cancel_any(sid);
                return;
            }
        } else {
            if crate::winkey::alt_still_down() { return; }
            if self.switcher_cancelled_pending() {
                self.switcher_cancel_any(0);
                return;
            }
        }
        if self.switcher.pending_show {
            self.switcher_commit_pending();
            return;
        }
        if let Some(v) = self.switcher_open_view() {
            self.at_view(v, |a| a.switcher_commit());
        }
    }

    pub fn switcher_cancel_any(&mut self, sid: u64) {
        if sid != 0 {
            self.record_cancelled_session(sid);
            if self.switcher.session_id != sid { return; }
        }
        if self.switcher.pending_show {
            let prev_fg = self.switcher.prev_fg;
            let was_hidden = self.switcher.hidden_commit;
            self.switcher_clear_state();
            if was_hidden && tasks::is_window(prev_fg) && !cfg!(feature = "shot") {
                let fg = unsafe { GetForegroundWindow() };
                if fg.0.is_null() || crate::taskbar::pid_of(fg) == std::process::id() {
                    unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(tasks::hw(prev_fg)); }
                }
            }
            return;
        }
        if let Some(v) = self.switcher_open_view() {
            self.at_view(v, |a| a.switcher_cancel());
        }
    }

    pub fn switcher_poll_any(&mut self) {
        if self.switcher.pending_show || self.switcher_open_view().is_some() {
            if self.switcher_cancelled_pending() {
                self.switcher_cancel_any(0);
                return;
            }
            if !crate::winkey::alt_still_down() {
                self.switcher_commit_any(0);
            }
        } else {
            self.switcher_clear_state();
        }
    }

    pub fn switcher_sync_live(&mut self) {
        if !matches!(self.pop, Some(Popup { kind: Kind::Switcher, .. })) { return; }
        let prev_sel = self.switcher.items.get(self.switcher.sel).map(|it| it.entry);
        let (mut items, _, prev_fg) = self.switcher_collect(self.switcher.prev_fg);
        if self.switcher.filter.is_empty() {
            preserve_order(&self.switcher.items, &mut items, |it| it.entry);
        } else {
            preserve_order(&self.switcher.unfiltered, &mut items, |it| it.entry);
            self.switcher.unfiltered = items;
            items = filtered(&self.switcher.unfiltered, &self.switcher.filter);
        }
        if let Some(title_changed) = diff_card_titles(&self.switcher.items, &items) {
            if title_changed.is_empty() { return; }
            for &i in &title_changed {
                self.switcher.items[i].title = std::mem::take(&mut items[i].title);
                self.switcher.items[i].app = std::mem::take(&mut items[i].app);
            }
            let footer_dirty = title_changed.contains(&self.switcher.sel);
            self.switcher_queue_dirty(&title_changed, footer_dirty, None);
            if self.switcher.dirty_rects.borrow().is_some() {
                self.draw_pop();
            }
            return;
        }
        if items.is_empty() && self.switcher.filter.is_empty() {
            self.switcher_cancel();
            return;
        }
        let entries: Vec<Entry> = items.iter().map(|it| it.entry).collect();
        let sel = sync_selection(&entries, prev_sel);
        self.switcher.items = items;
        self.switcher.sel = sel;
        if self.switcher.prev_fg == 0 { self.switcher.prev_fg = prev_fg; }
        self.switcher.hover_card = None;
        self.switcher.hover_close = None;
        *self.switcher.dirty_rects.borrow_mut() = None;
        let _ = self.switcher_ensure_visible();
        self.draw_pop();
    }

    pub fn switcher_close_at(&mut self, idx: usize) {
        let len_before = self.switcher.items.len();
        if idx >= len_before { return; }
        let entry = self.switcher.items[idx].entry;
        if !wincard::close(self, entry) { return; }
        if let Entry::Win(h) = entry {
            if !self.switcher.dismissed.contains(&h) {
                self.switcher.dismissed.push(h);
            }
        }
        let it = self.switcher.items.remove(idx);
        self.switcher.unfiltered.retain(|x| x.entry != entry);
        self.switcher.cache.remove(it.hwnd);
        let Some(next_sel) = close_sel_after(self.switcher.sel, idx, len_before) else {
            self.switcher_cancel();
            return;
        };
        self.switcher.sel = next_sel;
        self.switcher.hover_card = None;
        self.switcher.hover_close = None;
        *self.switcher.dirty_rects.borrow_mut() = None;
        let _ = self.switcher_ensure_visible();
        self.draw_pop();
    }

    pub fn switcher_content(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, thumbs: &mut Vec<(isize, R, bool)>) -> (f32, f32, f32) {
        let (fg, fg2) = (g.fg(), g.fg2());
        let s = self.scale;
        let (sw, sh) = ((self.screen.right - self.screen.left) as f32 / s, (self.screen.bottom - self.screen.top) as f32 / s);
        let items = &self.switcher.items;
        if View::from_id(self.cfg.switcher_view) != View::Grid {
            return self.draw_view(g, p, sw, sh, hits, thumbs);
        }
        let lay = Layout::from_opts(&self.cfg.o, sw, sh);
        let grid = grid_metrics(items.len(), sw, sh, &lay);
        if g.dry.get() {
            return (grid.w, grid.h, grid.max_scroll);
        }
        if items.is_empty() {
            g.text(&format!("{}  {}", self.switcher.filter, t!("switcher.empty")), R::new(M, M, grid.w, grid.h), 13.5, false, Al::C, fg2);
            return (grid.w, grid.h, 0.0);
        }
        let paint_clip = self.switcher.paint_clip.get();
        let want_hits = self.switcher.want_hits.get();
        let liquid = self.pop_look(&p.kind).0 == crate::config::LIQUID;
        let clip_r = R::new(M + OUT, M + OUT, grid.w - 2.0 * OUT, grid.view_h);
        // 只遍历可能完全露出的行。前后各保留一行的位图，反向滚动无需重新上传。
        let row = (p.scroll / (lay.card_h + lay.gap)).floor() as usize;
        let start = (row * grid.cols).min(items.len());
        let end = (start + (grid.vis_rows + 1) * grid.cols).min(items.len());
        if paint_clip.is_none() {
            let nearby = &items[start.saturating_sub(grid.cols)..end];
            let mut shots = self.switcher.cache.shot_bmps.borrow_mut();
            if !shots.is_empty() { shots.retain(|h,_| nearby.iter().any(|it| it.hwnd == *h && it.iconic)); }
            let mut icons = self.switcher.cache.icon_bmps.borrow_mut();
            if icons.len() > nearby.len() { icons.retain(|h,_| nearby.iter().any(|it| it.hwnd == *h)); }
        }
        g.clip(Some(clip_r));
        for (i, it) in items.iter().enumerate().take(end).skip(start) {
            let row = i / grid.cols;
            let col = i % grid.cols;
            let cx = M + OUT + col as f32 * (lay.card_w + lay.gap);
            let cy = M + OUT + row as f32 * (lay.card_h + lay.gap) - p.scroll;
            if cy < clip_r.y - 1.0 || cy + lay.card_h > clip_r.y + clip_r.h + 1.0 { continue; }
            let r = R::new(cx, cy, lay.card_w, lay.card_h);
            let selected = i == self.switcher.sel;
            let hovered = self.switcher.hover_card == Some(i);
            let show_close = selected || hovered;
            let card_paint = R::new(r.x - 1.0, r.y - 1.0, r.w + 2.0, r.h + 2.0);
            if paint_clip.is_some_and(|dr| !rects_overlap(card_paint, dr)) {
                if want_hits {
                    hits.push((r, Act::SwitchPick(i)));
                    if show_close { hits.push((wincard::card_close_rect(r), Act::SwitchClose(i))); }
                }
                continue;
            }
            let vis = CardVisual {
                selected,
                hovered,
                hover_close: self.switcher.hover_close == Some(i),
                show_close,
                liquid,
            };
            let parts = wincard::draw_card(
                g,
                it,
                &numbered_title(i, it),
                r,
                vis,
                |hwnd| wincard::shot_bitmap(&self.switcher.cache.shot_bmps, g, hwnd),
                || self.switcher.cache.icon(it.hwnd, || wincard::icon_for_card(self, it)),
                paint_clip.is_none(),
                thumbs,
            );
            if want_hits {
                hits.push((parts.card, Act::SwitchPick(i)));
                if let Some(c) = parts.close { hits.push((c, Act::SwitchClose(i))); }
            }
        }
        g.clip(None);
        if grid.max_scroll > 0.0 {
            let track_h = grid.view_h;
            let total_h = grid.view_h + grid.max_scroll;
            let bar_h = (track_h * track_h / total_h).max(24.0);
            let bar_y = clip_r.y + (track_h - bar_h) * (p.scroll / grid.max_scroll);
            let bar_r = R::new(M + grid.w - 6.0, bar_y, 3.0, bar_h);
            if paint_clip.is_none_or(|dr| rects_overlap(bar_r, dr)) {
                g.fill(bar_r, 1.5, if g.dark { rgba(0xFFFFFF, 0.28) } else { rgba(0x000000, 0.22) });
            }
        }
        let fr = footer_rect(&grid);
        if paint_clip.is_none_or(|dr| rects_overlap(fr, dr)) {
            if let Some(it) = items.get(self.switcher.sel) {
                let mut label = wincard::footer_label(it);
                if !self.switcher.filter.is_empty() { label = format!("{}  ·  {}   —   {}", self.switcher.filter, items.len(), label); }
                let fy = M + OUT + grid.view_h + 6.0;
                g.text(&label, R::new(M + OUT, fy, grid.w - 2.0 * OUT, 20.0), 12.5, false, Al::C, fg);
            }
        }
        (grid.w, grid.h, grid.max_scroll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_viewport_scales_down_card_without_clipping() {
        let mut o = crate::config::Opts::default();
        o.switcher_w = 320.0;
        // 800×600 @ 200% 缩放（逻辑视口 400×300）
        for (sw, sh) in [(400.0, 300.0), (320.0, 240.0), (400.0, 700.0)] {
            let lay = Layout::from_opts(&o, sw, sh);
            let grid = grid_metrics(4, sw, sh, &lay);
            assert!(
                grid.w + 2.0 * M <= sw,
                "vp {sw}x{sh}: popup width {} exceeds viewport",
                grid.w + 2.0 * M
            );
            assert!(
                grid.h + 2.0 * M <= sh,
                "vp {sw}x{sh}: popup height {} exceeds viewport",
                grid.h + 2.0 * M
            );
        }
    }

    #[test]
    fn grid_layout_caps_cols_and_rows_with_scroll() {
        let lay = Layout::default();
        let empty = grid_metrics(0, 1920.0, 1080.0, &lay);
        assert_eq!((empty.cols, empty.max_scroll), (1, 0.0));
        let three = grid_metrics(3, 1920.0, 1080.0, &lay);
        assert_eq!((three.cols, three.rows, three.vis_rows, three.max_scroll), (3, 1, 1, 0.0));
        let twenty = grid_metrics(20, 1920.0, 1080.0, &lay);
        assert_eq!((twenty.cols, twenty.rows, twenty.vis_rows), (5, 4, 3));
        assert!(twenty.max_scroll > 0.0);
        // 自定义大卡片与多列配置仍受屏幕尺寸钳制
        let big = Layout { card_w: 300.0, card_h: 200.0, gap: 16.0, max_cols: 8, max_rows: 4 };
        let fitted = grid_metrics(12, 1024.0, 768.0, &big);
        assert!(fitted.cols <= 3 && fitted.vis_rows <= 3);
        assert!(fitted.w <= 1024.0 && fitted.h <= 768.0);
    }

    #[test]
    fn grid_nav_wraps_and_moves_vertically() {
        // 7 项，每行 3 列：[0,1,2] [3,4,5] [6]
        assert_eq!(nav_index(0, 7, 3, NavDir::Left), 6);
        assert_eq!(nav_index(6, 7, 3, NavDir::Right), 0);
        assert_eq!(nav_index(1, 7, 3, NavDir::Down), 4);
        assert_eq!(nav_index(4, 7, 3, NavDir::Down), 1);
        assert_eq!(nav_index(0, 7, 3, NavDir::Up), 6);
        assert_eq!(nav_index(1, 7, 3, NavDir::Up), 4);
        assert_eq!(nav_index(3, 7, 3, NavDir::Home), 0);
        assert_eq!(nav_index(3, 7, 3, NavDir::End), 6);
    }

    #[test]
    fn initial_selection_matches_windows() {
        assert_eq!(initial_sel(0, false, 1), 0);
        assert_eq!(initial_sel(1, true, 1), 0);
        // 前台窗口在列表第 0 项：正向默认选第 1 项，反向选末尾
        assert_eq!(initial_sel(4, true, 1), 1);
        assert_eq!(initial_sel(4, true, -1), 3);
        // 在桌面或所有窗口都最小化：正向默认选第 0 项
        assert_eq!(initial_sel(4, false, 1), 0);
    }

    #[test]
    fn layout_height_follows_clamped_aspect_ratio() {
        let o = crate::config::Opts::default();
        // 16:9 屏幕：192 / (16/9) = 108 -> card_h = 28 + 108 + 8 = 144
        assert_eq!(Layout::from_opts(&o, 1920.0, 1080.0).card_h, 144.0);
        // 16:10 屏幕：192 / 1.6 = 120 -> card_h = 156
        assert_eq!(Layout::from_opts(&o, 1920.0, 1200.0).card_h, 156.0);
        // 3:2 屏幕：192 / 1.5 = 128 -> card_h = 164
        assert_eq!(Layout::from_opts(&o, 1500.0, 1000.0).card_h, 164.0);
        // 超宽屏 21:9 钳制到 16:9
        assert_eq!(Layout::from_opts(&o, 3440.0, 1440.0).card_h, 144.0);
        // 竖屏 9:16 钳制到 4:3：192 / (4/3) = 144 -> card_h = 180
        assert_eq!(Layout::from_opts(&o, 1080.0, 1920.0).card_h, 180.0);
    }

    #[test]
    fn close_card_preserves_selected_window() {
        assert_eq!(close_sel_after(2, 0, 4), Some(1));
        assert_eq!(close_sel_after(2, 2, 4), Some(2));
        assert_eq!(close_sel_after(3, 3, 4), Some(2));
        assert_eq!(close_sel_after(1, 3, 4), Some(1));
        assert_eq!(close_sel_after(0, 0, 1), None);
    }

    #[test]
    fn mouse_hover_never_changes_sel_and_avoids_redundant_redraws() {
        // 首次记录起点不激活悬停、不重绘
        let (o, act, hv, hc, rd) = mouse_move_plan(None, false, (10.0, 10.0), 1, None, None, Some(Act::SwitchPick(2)), 4);
        assert_eq!((o, act, hv, hc, rd), (Some((10.0, 10.0)), false, None, None, false));
        // 微动不超过 4px 不激活悬停、不重绘
        let (_, act, hv, hc, rd) = mouse_move_plan(o, false, (12.0, 12.0), 1, None, None, Some(Act::SwitchPick(2)), 4);
        assert_eq!((act, hv, hc, rd), (false, None, None, false));
        // 超过 4px 移入其他卡片仅更新 hover_card 触发重绘，不改 sel
        let (_, act, hv, hc, rd) = mouse_move_plan(o, false, (20.0, 10.0), 1, None, None, Some(Act::SwitchPick(2)), 4);
        assert_eq!((act, hv, hc, rd), (true, Some(2), None, true));
        // 同卡内继续移动不重绘
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (28.0, 12.0), 1, Some(2), None, Some(Act::SwitchPick(2)), 4);
        assert_eq!((hv, hc, rd), (Some(2), None, false));
        // 滑进卡片缝隙清除 hover_card 并触发重绘，再次停在空白处不重绘
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (35.0, 12.0), 1, Some(2), None, None, 4);
        assert_eq!((hv, hc, rd), (None, None, true));
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (36.0, 12.0), 1, None, None, None, 4);
        assert_eq!((hv, hc, rd), (None, None, false));
        // 移入悬停卡或选中卡的关闭按钮触发重绘，留在按钮上不重绘，移出关闭按钮触发重绘
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (40.0, 12.0), 1, Some(2), None, Some(Act::SwitchClose(2)), 4);
        assert_eq!((hv, hc, rd), (Some(2), Some(2), true));
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (41.0, 12.0), 1, Some(2), Some(2), Some(Act::SwitchClose(2)), 4);
        assert_eq!((hv, hc, rd), (Some(2), Some(2), false));
        let (_, _, hv, hc, rd) = mouse_move_plan(o, true, (50.0, 12.0), 1, Some(2), Some(2), Some(Act::SwitchPick(2)), 4);
        assert_eq!((hv, hc, rd), (Some(2), None, true));
    }

    #[test]
    fn dirty_rects_stay_inside_plate_and_merge_neighbors() {
        let lay = Layout::default();
        let grid = grid_metrics(20, 1920.0, 1080.0, &lay);
        let first = card_rect(0, &grid, &lay, 0.0).unwrap();
        let last_vis = card_rect(grid.cols * grid.vis_rows - 1, &grid, &lay, 0.0).unwrap();
        for r in [first, last_vis] {
            assert!(r.x >= M + 10.0 && r.y >= M + 10.0);
            assert!(r.x + r.w <= M + grid.w - 10.0);
            assert!(r.y + r.h <= M + grid.h - 10.0);
        }
        // 滚出可视区域的行返回 None
        assert!(card_rect(19, &grid, &lay, 0.0).is_none());
        // 底部标题条同样安全位于 plate 内
        let fr = footer_rect(&grid);
        assert!(fr.x >= M + 10.0 && fr.y + fr.h <= M + grid.h - 10.0);
        // 同一行相邻两张卡片合并，但不与底部标题条合并
        let second = card_rect(1, &grid, &lay, 0.0).unwrap();
        let merged = merge_dirty(vec![first, fr, second]);
        assert_eq!(merged.len(), 2);
        assert!(merged.iter().any(|r| (r.w - ((second.x + second.w) - first.x)).abs() < 0.01));
        assert!(merged.iter().any(|r| (r.y - fr.y).abs() < 0.01));
        // 不同行的卡片不合并
        let next_row = card_rect(grid.cols, &grid, &lay, 0.0).unwrap();
        assert_eq!(merge_dirty(vec![first, next_row]).len(), 2);
    }

    #[test]
    fn first_step_commits_immediately_when_alt_already_released() {
        assert_eq!(first_step_action(true, true, false), FirstStepAction::ShowNow);
        assert_eq!(first_step_action(true, false, true), FirstStepAction::ShowNow);
        assert_eq!(first_step_action(false, true, true), FirstStepAction::Delay);
        assert_eq!(first_step_action(false, true, false), FirstStepAction::CommitNow);
        assert_eq!(first_step_action(false, false, true), FirstStepAction::ShowNow);
        assert_eq!(first_step_action(false, false, false), FirstStepAction::CommitNow);
    }

    #[test]
    fn session_switch_detects_new_physical_cycle() {
        assert!(should_start_new_session(100, 102, true));
        assert!(should_start_new_session(100, 102, false));
        assert!(!should_start_new_session(100, 100, false));
        assert!(should_start_new_session(0, 100, true));
        assert!(!should_start_new_session(0, 100, false));
        assert!(!should_start_new_session(100, 0, true));
    }

    #[test]
    fn mouse_press_locks_entry_across_live_reorder() {
        let mk = |entry| Item {
            entry,
            hwnd: match entry { Entry::Win(h) => h, Entry::Prefs => 999 },
            title: String::new(),
            app: String::new(),
            key: String::new(),
            exe: String::new(),
            aumid: String::new(),
            iconic: false,
        };
        let before = vec![mk(Entry::Win(1)), mk(Entry::Win(2)), mk(Entry::Win(3))];
        let reordered = vec![mk(Entry::Win(2)), mk(Entry::Win(3))];
        // 中键按下索引 1（窗口 2），刷新后索引 1 变为窗口 3 -> 必须取消
        let p_mid = resolve_mouse_press(2, Some(&Act::SwitchPick(1)), &before);
        assert_eq!(confirm_mouse_release(p_mid, 2, Some(&Act::SwitchPick(1)), &reordered), None);
        // 索引跟着窗口 2 移到 0 -> 仍可安全关闭窗口 2
        assert_eq!(
            confirm_mouse_release(p_mid, 2, Some(&Act::SwitchPick(0)), &reordered),
            Some((MouseTarget::Close(Entry::Win(2)), 0))
        );
        // 左键卡片按下，滑到关闭按钮或换按钮释放 -> 取消
        let p_pick = resolve_mouse_press(0, Some(&Act::SwitchPick(1)), &before);
        assert_eq!(confirm_mouse_release(p_pick, 0, Some(&Act::SwitchClose(1)), &before), None);
        assert_eq!(confirm_mouse_release(p_pick, 2, Some(&Act::SwitchPick(1)), &before), None);
        assert_eq!(
            confirm_mouse_release(p_pick, 0, Some(&Act::SwitchPick(1)), &before),
            Some((MouseTarget::Pick(Entry::Win(2)), 1))
        );
        // 左键关闭按钮按下与释放匹配
        let p_close = resolve_mouse_press(0, Some(&Act::SwitchClose(2)), &before);
        assert_eq!(
            confirm_mouse_release(p_close, 0, Some(&Act::SwitchClose(2)), &before),
            Some((MouseTarget::Close(Entry::Win(3)), 2))
        );
    }

    #[test]
    fn fg_candidate_lives_in_wincard() {
        assert_eq!(wincard::resolve_fg_candidate(&[500, 200, 100], Some(999), &[100, 200, 300].map(|h| (Entry::Win(h), h, false))), 200);
    }

    #[test]
    fn wheel_scroll_snaps_to_rows_and_sync_preserves_selection() {
        let step = 154.0;
        let max = 308.0;
        assert_eq!(wheel_scroll_row(0.0, max, step, -120), 154.0);
        assert_eq!(wheel_scroll_row(154.0, max, step, -120), 308.0);
        assert_eq!(wheel_scroll_row(308.0, max, step, -120), 308.0);
        assert_eq!(wheel_scroll_row(154.0, max, step, 120), 0.0);
        // 即使原本处于半行偏移，滚轮后也会对齐到整行
        assert_eq!(wheel_scroll_row(80.0, max, step, -120), 308.0);
        assert_eq!(wheel_scroll_row(0.0, max, step, -240), max);
        assert_eq!(wheel_scroll_row(wheel_origin(45.0, max, step, 1), max, step, 120), 0.0);
        assert_eq!(wheel_scroll_row(wheel_origin(180.0, 0.0, step, -1), max, step, -120), max);
        assert_eq!(wheel_origin(45.0, step, step, -1), step);
        assert_eq!(sync_selection(&[Entry::Win(1), Entry::Win(3), Entry::Prefs], Some(Entry::Win(3))), 1);
        assert_eq!(sync_selection(&[Entry::Win(1), Entry::Prefs], Some(Entry::Win(2))), 0);
        assert_eq!(sync_selection(&[], Some(Entry::Win(1))), 0);
    }

    #[test]
    fn pending_step_keeps_hidden_when_committing_or_alt_released() {
        assert_eq!(pending_step_act(true, true), PendingStepAct::StepAndKeepHidden);
        assert_eq!(pending_step_act(true, false), PendingStepAct::StepAndKeepHidden);
        assert_eq!(pending_step_act(false, false), PendingStepAct::StepAndKeepHidden);
        assert_eq!(pending_step_act(false, true), PendingStepAct::StepAndReveal);
    }

    #[test]
    fn aligned_dirty_rect_covers_neighbor_card_border() {
        let mut o = crate::config::Opts::default();
        o.switcher_w = 211.0;
        o.switcher_gap = 4.0;
        let lay = Layout::from_opts(&o, 1920.0, 1080.0);
        let grid = grid_metrics(2, 1920.0, 1080.0, &lay);
        let r0 = R::new(M + OUT, M + OUT, lay.card_w, lay.card_h);
        let r0_paint = R::new(r0.x - 1.0, r0.y - 1.0, r0.w + 2.0, r0.h + 2.0);
        let d1 = card_rect(1, &grid, &lay, 0.0).unwrap();
        let surf_w = (grid.w + 2.0 * M).round() as i32;
        let surf_h = (grid.h + 2.0 * M).round() as i32;
        let aligned = crate::gfx::align_dirty_rect(d1, surf_w, surf_h, 1.0).unwrap();
        assert_eq!(d1.x, 238.0);
        assert_eq!(aligned.x, 232.0);
        assert!(!rects_overlap(r0_paint, d1));
        assert!(rects_overlap(r0_paint, aligned));
    }

    #[test]
    fn failed_draw_keeps_hidden_session_and_selection_without_cards() {
        let mut state = State { session_id: 7, sel: 1, ..Default::default() };
        for (entry, hwnd, iconic) in [(Entry::Prefs, 90, false), (Entry::Win(2), 2, true)] {
            state.items.push(Item { entry, hwnd, iconic, title: "title".into(), app: "app".into(),
                key: String::new(), exe: String::new(), aumid: String::new() });
        }
        state.buffer_commit();
        assert!(state.pending_show && state.hidden_commit && state.items.is_empty());
        assert_eq!(state.session_id, 7);
        assert_eq!(state.pending[state.sel], (Entry::Win(2), 2, true));
    }

    #[test]
    fn diff_card_titles_detects_title_only_vs_structure_changes() {
        let mk = |entry: Entry, title: &str, app: &str, iconic: bool| Item {
            entry,
            hwnd: match entry { Entry::Win(h) => h, Entry::Prefs => 999 },
            title: title.into(),
            app: app.into(),
            key: String::new(),
            exe: String::new(),
            aumid: String::new(),
            iconic,
        };
        let a = vec![mk(Entry::Win(1), "old1", "app1", false), mk(Entry::Win(2), "old2", "app2", false)];
        let same = vec![mk(Entry::Win(1), "old1", "app1", false), mk(Entry::Win(2), "old2", "app2", false)];
        let title_upd = vec![mk(Entry::Win(1), "old1", "app1", false), mk(Entry::Win(2), "new2", "app2", false)];
        let app_upd = vec![mk(Entry::Win(1), "old1", "newapp1", false), mk(Entry::Win(2), "old2", "app2", false)];
        let iconic_chg = vec![mk(Entry::Win(1), "old1", "app1", true), mk(Entry::Win(2), "old2", "app2", false)];
        let reordered = vec![mk(Entry::Win(2), "old2", "app2", false), mk(Entry::Win(1), "old1", "app1", false)];
        let shortened = vec![mk(Entry::Win(1), "old1", "app1", false)];
        assert_eq!(diff_card_titles(&a, &same), Some(vec![]));
        assert_eq!(diff_card_titles(&a, &title_upd), Some(vec![1]));
        assert_eq!(diff_card_titles(&a, &app_upd), Some(vec![0]));
        assert_eq!(diff_card_titles(&a, &iconic_chg), None);
        assert_eq!(diff_card_titles(&a, &reordered), None);
        assert_eq!(diff_card_titles(&a, &shortened), None);
    }

    #[test]
    fn switcher_filter_keys_and_pinyin() {
        assert!(matches_filter("微信", "wx") && matches_filter("微信", "weixin"));
        assert!(matches_filter("DeskGlaze","glaz") && !matches_filter("Firefox","word"));
        assert!(filter_key(0x31) && filter_key(0x5a) && filter_key(VK_BACK.0));
        assert!(!filter_key(VK_F4.0) && !filter_key(VK_MENU.0));
    }

    #[test]
    fn merge_live_cards_keeps_existing_order_updates_fields_and_appends_new() {
        let mk = |entry: Entry, title: &str, app: &str, iconic: bool| Item {
            entry,
            hwnd: match entry { Entry::Win(h) => h, Entry::Prefs => 999 },
            title: title.into(),
            app: app.into(),
            key: String::new(),
            exe: String::new(),
            aumid: String::new(),
            iconic,
        };
        let old = vec![
            mk(Entry::Prefs, "Settings", "DeskGlaze", false),
            mk(Entry::Win(1), "old1", "app1", false),
            mk(Entry::Win(2), "old2", "app2", false),
        ];
        let fresh_reordered = vec![
            mk(Entry::Win(1), "new1", "app1", false),
            mk(Entry::Prefs, "Settings", "DeskGlaze", false),
            mk(Entry::Win(3), "new3", "app3", false),
        ];
        let mut merged = fresh_reordered;
        preserve_order(&old, &mut merged, |it| it.entry);
        assert_eq!(merged.iter().map(|it| it.entry).collect::<Vec<_>>(), vec![Entry::Prefs, Entry::Win(1), Entry::Win(3)]);
        assert_eq!(merged[1].title, "new1");

        let fresh_title_only = vec![
            mk(Entry::Win(1), "new1", "app1", false),
            mk(Entry::Prefs, "Settings", "DeskGlaze", false),
            mk(Entry::Win(2), "old2", "app2", false),
        ];
        let mut merged_title = fresh_title_only;
        preserve_order(&old, &mut merged_title, |it| it.entry);
        assert_eq!(diff_card_titles(&old, &merged_title), Some(vec![1]));
    }

    #[test]
    fn offscreen_card_rect_returns_none_so_dirty_is_empty() {
        let lay = Layout::from_opts(&crate::config::Opts::default(), 1920.0, 1080.0);
        let grid = grid_metrics(30, 1920.0, 1080.0, &lay);
        assert!(grid.max_scroll > 0.0);
        assert!(card_rect(0, &grid, &lay, 0.0).is_some());
        assert!(card_rect(29, &grid, &lay, 0.0).is_none());
    }

    #[test]
    fn stale_session_rejects_ui_ended_in_flight_steps() {
        assert!(!is_stale_session(0, true, true, true));
        assert!(!is_stale_session(77, false, false, false));
        assert!(is_stale_session(77, true, false, false));
        assert!(is_stale_session(77, false, true, false));
        assert!(is_stale_session(77, false, false, true));

        let sid = 0xCAFE_BEEF_0042u64;
        assert!(!is_stale_session(sid, false, false, crate::winkey::is_session_ended(sid)));
        crate::winkey::mark_session_ended(sid);
        assert!(is_stale_session(sid, false, false, crate::winkey::is_session_ended(sid)));
    }

    #[test]
    fn pending_reveal_aborts_when_cancelled_or_system_switcher_is_foreground() {
        assert!(!should_abort_pending_reveal(false, false));
        assert!(should_abort_pending_reveal(true, false));
        assert!(should_abort_pending_reveal(false, true));
        assert!(should_abort_pending_reveal(true, true));
    }

    #[test]
    fn pending_commit_aborts_on_native_switcher_but_preserves_hidden_fast_switch() {
        assert!(!should_abort_pending_commit(false, false, false));
        assert!(should_abort_pending_commit(false, false, true));
        assert!(should_abort_pending_commit(true, false, false));
        assert!(should_abort_pending_commit(true, true, false));
        assert!(!should_abort_pending_commit(false, true, false));
        assert!(!should_abort_pending_commit(false, true, true));
    }
}
