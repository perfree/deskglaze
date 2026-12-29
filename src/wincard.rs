//! 公共窗口列表、MRU 排序、缩略图/图标缓存与单卡片绘制模块。
//! 不依赖任何具体消费方（如 Alt+Tab 切换器）的内部状态，供切换器及后续功能复用。
use crate::app::App;
use crate::dock::flat;
use crate::gfx::{rgba, Al, Gfx, C, R};
use crate::{fx, tasks};
use std::cell::RefCell;
use std::collections::HashMap;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetWindow, IsIconic, GA_ROOT, GA_ROOTOWNER, GW_OWNER};

pub const HEAD: f32 = 28.0;
pub const PAD: f32 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    Win(isize),
    Prefs,
}

#[derive(Clone, Debug)]
pub struct Card {
    pub entry: Entry,
    pub hwnd: isize,
    pub title: String,
    pub app: String,
    pub key: String,
    pub exe: String,
    pub aumid: String,
    pub iconic: bool,
}

#[derive(Clone, Debug)]
pub struct PrefsWin {
    pub hwnd: isize,
    pub mon: isize,
    pub iconic: bool,
    pub title: String,
}

#[derive(Clone, Copy, Debug)]
pub struct Scope<'a> {
    pub view_mon: isize,
    pub only_this_mon: bool,
    pub exclude: &'a [isize],
}

#[derive(Clone, Copy, Debug)]
pub struct CardVisual {
    pub selected: bool,
    pub hovered: bool,
    pub hover_close: bool,
    pub show_close: bool,
    pub liquid: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct CardParts {
    pub card: R,
    pub close: Option<R>,
}

#[derive(Debug, Default)]
pub struct CardCache {
    pub shot_bmps: RefCell<HashMap<isize, Option<ID2D1Bitmap>>>,
    pub icon_bmps: RefCell<HashMap<isize, ID2D1Bitmap>>,
}

impl CardCache {
    pub fn clear(&self) {
        self.shot_bmps.borrow_mut().clear();
        self.icon_bmps.borrow_mut().clear();
    }

    pub fn remove(&self, hwnd: isize) {
        self.shot_bmps.borrow_mut().remove(&hwnd);
        self.icon_bmps.borrow_mut().remove(&hwnd);
    }
}

/// 窗口归属过滤（不依赖 Dock 是否在该屏启用或列出任务图标）
pub fn lists_win(away: bool, win_mon: isize, view_mon: isize, only_this_mon: bool) -> bool {
    !away && (!only_this_mon || win_mon == view_mon)
}

/// 设置窗口归属过滤
pub fn lists_prefs(prefs_mon: isize, view_mon: isize, only_this_mon: bool) -> bool {
    !only_this_mon || prefs_mon == view_mon
}

/// 从路径提取不含扩展名的程序名
pub fn exe_stem(path: &str) -> String {
    let base = path.rsplit(['\\', '/']).next().unwrap_or(path);
    base.strip_suffix(".exe").or_else(|| base.strip_suffix(".EXE")).unwrap_or(base).to_string()
}

/// 计算单张卡片右上角关闭按钮区域
pub fn card_close_rect(r: R) -> R {
    R::new(r.x + r.w - 24.0, r.y + 4.0, 20.0, 20.0)
}

/// 沿前台窗口及其 owner 链查找第一个候选窗口身份（设置窗口或候选列表项）
pub fn resolve_fg_candidate(chain: &[isize], prefs_hwnd: Option<isize>, candidates: &[isize]) -> isize {
    for &h in chain {
        if h == 0 { continue; }
        if prefs_hwnd == Some(h) || candidates.contains(&h) {
            return h;
        }
    }
    0
}

/// 当真实前台无效或被忽略时，确定兜底的前台候选句柄：
/// 1. 会话内已锁定的 preferred_fg 优先；
/// 2. 否则若 MRU 首位是未最小化的设置窗口，优先保留它，避免过期外部 app_fg 将其挤到第 2 位；
/// 3. 否则回退到外部 app_fg。
pub fn choose_fallback_fg(preferred_fg: isize, mru: &[isize], live_prefs_hwnd: Option<isize>, app_fg: isize) -> isize {
    if preferred_fg != 0 {
        preferred_fg
    } else if let Some(ph) = live_prefs_hwnd {
        if mru.first().copied() == Some(ph) { ph } else { app_fg }
    } else {
        app_fg
    }
}

pub fn fg_owner_chain(live_raw: HWND) -> Vec<isize> {
    let mut chain = Vec::with_capacity(6);
    if live_raw.0.is_null() { return chain; }
    let push = |v: &mut Vec<isize>, h: HWND| {
        let id = h.0 as isize;
        if id != 0 && !v.contains(&id) { v.push(id); }
    };
    push(&mut chain, live_raw);
    let root = unsafe { GetAncestor(live_raw, GA_ROOT) };
    push(&mut chain, root);
    let mut cur = if !root.0.is_null() { root } else { live_raw };
    for _ in 0..8 {
        let owner = unsafe { GetWindow(cur, GW_OWNER) }.unwrap_or_default();
        if owner.0.is_null() || owner == cur { break; }
        push(&mut chain, owner);
        let owner_root = unsafe { GetAncestor(owner, GA_ROOT) };
        push(&mut chain, owner_root);
        cur = if !owner_root.0.is_null() { owner_root } else { owner };
    }
    push(&mut chain, unsafe { GetAncestor(live_raw, GA_ROOTOWNER) });
    chain
}

/// 排序条目：非最小化在前，最小化在后；组内按 (mru_rank, z_rank) 排；实际前台强置第 0 项。
pub fn order_entries(items: &mut Vec<(Entry, isize, bool)>, fg_id: Option<isize>, mru: &[isize], z_order: &[isize]) {
    let rank = |list: &[isize], h: isize| list.iter().position(|x| *x == h).unwrap_or(usize::MAX);
    items.sort_by_key(|x| (x.2, rank(mru, x.1), rank(z_order, x.1)));
    if let Some(fid) = fg_id {
        if let Some(pos) = items.iter().position(|x| x.1 == fid) {
            let it = items.remove(pos);
            items.insert(0, it);
        }
    }
}

/// 仅移除已不在当前窗口列表且非设置窗口的失效句柄，保持存活窗口原有 MRU 顺位不变
pub fn prune_mru(mru: &mut Vec<isize>, wins: &[tasks::Win], prefs_hwnd: Option<isize>) {
    mru.retain(|h| prefs_hwnd == Some(*h) || wins.iter().any(|w| w.hwnd == *h));
}

/// 按范围筛选并按 MRU/Z 序收集窗口卡片（返回卡片列表、首项是否为当前可见前台、以及呼出前的前台句柄）
#[allow(clippy::too_many_arguments)]
pub fn collect_cards(
    wins: &[tasks::Win],
    app_name: impl Fn(&tasks::Win) -> String,
    prefs: Option<PrefsWin>,
    scope: Scope<'_>,
    mru: &[isize],
    z_order: &[isize],
    live_raw: HWND,
    fallback_fg: isize,
    ignore_fg: isize,
) -> (Vec<Card>, bool, isize) {
    let mut raw = Vec::new();
    let mut keys = Vec::new();
    for w in wins {
        if !lists_win(w.away, w.mon, scope.view_mon, scope.only_this_mon) { continue; }
        if scope.exclude.contains(&w.hwnd) { continue; }
        let iconic = unsafe { IsIconic(tasks::hw(w.hwnd)) }.as_bool();
        keys.push((Entry::Win(w.hwnd), w.hwnd, iconic));
        raw.push(Card {
            entry: Entry::Win(w.hwnd),
            hwnd: w.hwnd,
            title: w.title.clone(),
            app: app_name(w),
            key: w.key.clone(),
            exe: w.exe.clone(),
            aumid: w.aumid.clone(),
            iconic,
        });
    }
    let prefs_hwnd = prefs.as_ref().map(|p| p.hwnd);
    if let Some(p) = prefs {
        if lists_prefs(p.mon, scope.view_mon, scope.only_this_mon) && !scope.exclude.contains(&p.hwnd) {
            keys.push((Entry::Prefs, p.hwnd, p.iconic));
            raw.push(Card {
                entry: Entry::Prefs,
                hwnd: p.hwnd,
                title: p.title,
                app: "DeskGlaze".to_string(),
                key: "deskglaze:settings".to_string(),
                exe: String::new(),
                aumid: String::new(),
                iconic: p.iconic,
            });
        }
    }
    let chain = fg_owner_chain(live_raw);
    let raw_hwnds: Vec<isize> = raw.iter().map(|it| it.hwnd).collect();
    let live_fg = resolve_fg_candidate(&chain, prefs_hwnd, &raw_hwnds);
    let fg_id = if live_fg != 0 {
        Some(live_fg)
    } else if fallback_fg != 0 {
        Some(fallback_fg)
    } else {
        None
    };
    let prev_fg = if !live_raw.0.is_null() && live_raw.0 as isize != ignore_fg {
        live_raw.0 as isize
    } else {
        fallback_fg
    };
    order_entries(&mut keys, fg_id, mru, z_order);
    let items: Vec<Card> = keys
        .into_iter()
        .filter_map(|(entry, _, _)| raw.iter().find(|it| it.entry == entry).cloned())
        .collect();
    let first_is_fg = items.first().is_some_and(|it| !it.iconic && live_fg != 0 && it.hwnd == live_fg);
    (items, first_is_fg, prev_fg)
}

/// 格式化卡片底部说明文字：「标题 · 应用名 · 已最小化」
pub fn footer_label(card: &Card) -> String {
    let mut label = if card.entry == Entry::Prefs {
        format!("DeskGlaze · {}", card.title)
    } else if card.app.is_empty() || card.app == card.title {
        card.title.clone()
    } else {
        format!("{} · {}", card.title, card.app)
    };
    if card.iconic {
        label.push_str(&format!(" · {}", t!("preview.minimized")));
    }
    label
}

/// 加载卡片对应的应用图标（优先复用 Dock 中配置的自定义图标）
pub fn icon_for_card(app: &App, card: &Card) -> Option<ID2D1Bitmap> {
    if card.entry == Entry::Prefs { return None; }
    flat(&app.dock.items)
        .chain(&app.dock.others)
        .find(|x| x.key == card.key)
        .and_then(|d| {
            let target = if d.icon.is_empty() { &d.target } else { &d.icon };
            app.icons.get(&d.icon_key(), target, card.hwnd, 64)
        })
        .or_else(|| {
            let target = if card.exe.is_empty() { &card.aumid } else { &card.exe };
            app.icons.get(&card.key, target, card.hwnd, 64)
        })
}

/// 绘制单张窗口预览卡片并返回卡片矩形与可选关闭按钮矩形
#[allow(clippy::too_many_arguments)]
pub fn draw_card(
    g: &Gfx,
    card: &Card,
    r: R,
    vis: CardVisual,
    cache: &CardCache,
    load_icon: impl FnOnce() -> Option<ID2D1Bitmap>,
    want_thumb: bool,
    thumbs: &mut Vec<(isize, R, bool)>,
) -> CardParts {
    let (fg, fg2) = (g.fg(), g.fg2());
    let white = rgba(0xFFFFFF, 1.0);
    let (rad_card, rad_img) = if vis.liquid { (10.0, 6.0) } else { (8.0, 5.0) };
    let edge = if g.dark { rgba(0xFFFFFF, 0.14) } else { rgba(0x000000, 0.10) };
    let soft_hover = C { a: g.hover().a * 0.72, ..g.hover() };
    let thumb_h = (r.h - HEAD - PAD).max(36.0);
    let c = card_close_rect(r);

    if vis.selected {
        g.fill(r, rad_card, g.hover());
        g.stroke(r.inset(1.0), (rad_card - 1.0).max(2.0), g.accent, 2.0);
    } else if vis.hovered {
        g.fill(r, rad_card, soft_hover);
        g.stroke(r.inset(0.5), (rad_card - 0.5).max(2.0), edge, 1.0);
    }

    let ir = R::new(r.x + PAD, r.y + (HEAD - 16.0) / 2.0, 16.0, 16.0);
    let app_icon = if card.entry == Entry::Prefs {
        crate::dock::prefs_icon(g, ir);
        None
    } else {
        let cached = cache.icon_bmps.borrow().get(&card.hwnd).cloned();
        let ic = cached.or_else(|| {
            let loaded = load_icon();
            if let Some(b) = &loaded {
                cache.icon_bmps.borrow_mut().insert(card.hwnd, b.clone());
            }
            loaded
        });
        if let Some(b) = &ic { g.image(b, ir, 1.0); }
        ic
    };

    let title_w = r.w - PAD * 2.0 - 22.0 - if vis.show_close { 22.0 } else { 0.0 };
    g.text(&card.title, R::new(r.x + PAD + 22.0, r.y + 3.0, title_w, 22.0), 12.0, vis.selected, Al::L, fg);

    if vis.show_close {
        g.circle(c.x + 10.0, c.y + 10.0, 8.5, if vis.hover_close { rgba(0xFF5F57, 1.0) } else { g.hover() });
        g.glyph(0xE711, c, 8.0, if vis.hover_close { white } else { fg });
    }

    let t = R::new(r.x + PAD, r.y + HEAD, r.w - 2.0 * PAD, thumb_h);
    let draw_fallback = |slot: R, show_min: bool| {
        g.fill(slot, rad_img, g.card());
        g.stroke(slot.inset(0.4), rad_img, edge, 0.8);
        let sz = 32.0f32.min((slot.w - 8.0).max(16.0)).min((slot.h - if show_min { 22.0 } else { 8.0 }).max(16.0));
        let ir_big = R::new(slot.x + (slot.w - sz) / 2.0, slot.y + (slot.h - sz - if show_min { 20.0 } else { 0.0 }) / 2.0, sz, sz);
        if card.entry == Entry::Prefs {
            crate::dock::prefs_icon(g, ir_big);
        } else if let Some(ic) = &app_icon {
            g.image(ic, ir_big, 0.92);
        }
        if show_min {
            g.text(t!("preview.minimized"), R::new(slot.x + 4.0, slot.y + (slot.h + sz - 12.0) / 2.0, slot.w - 8.0, 18.0), 11.5, false, Al::C, fg2);
        }
    };

    match card.entry {
        Entry::Prefs => {
            if card.iconic {
                draw_fallback(t, true);
            } else {
                // 设置窗口自身是半透明玻璃底，先垫 card() 背景避免穿透杂乱
                g.fill(t, rad_img, g.card());
                g.stroke(t.inset(0.4), rad_img, edge, 0.8);
                if want_thumb { thumbs.push((card.hwnd, t, false)); }
            }
        }
        Entry::Win(hwnd) => {
            if !card.iconic {
                if want_thumb { thumbs.push((hwnd, t, false)); }
            } else {
                let cached = cache.shot_bmps.borrow().get(&hwnd).cloned();
                let shot_bmp = match cached {
                    Some(b) => b,
                    None => {
                        let loaded = tasks::shot(hwnd, |pw, ph, px| g.bitmap_wh(pw, ph, px)).flatten();
                        cache.shot_bmps.borrow_mut().insert(hwnd, loaded.clone());
                        loaded
                    }
                };
                if let Some(b) = shot_bmp {
                    let sz = unsafe { b.GetPixelSize() };
                    let (pw, ph) = (sz.width as f32, sz.height as f32);
                    if pw > 0.0 && ph > 0.0 {
                        let k = (t.w / pw).min(t.h / ph);
                        let (iw, ih) = (pw * k, ph * k);
                        let img = R::new(t.x + (t.w - iw) / 2.0, t.y + (t.h - ih) / 2.0, iw, ih);
                        g.image_round(&b, img, rad_img);
                        g.stroke(img.inset(0.4), rad_img, edge, 0.8);
                    } else {
                        draw_fallback(t, true);
                    }
                } else {
                    draw_fallback(t, true);
                    if want_thumb { thumbs.push((hwnd, t, true)); }
                }
            }
        }
    }

    CardParts {
        card: r,
        close: vis.show_close.then_some(c),
    }
}

/// 激活卡片对应的窗口（仅在同步确认取得前台时更新 MRU）
pub fn activate(app: &mut App, entry: Entry) {
    match entry {
        Entry::Prefs => app.home(|a| a.open_prefs()),
        Entry::Win(h) => app.home(|a| {
            if !tasks::is_window(h) { return; }
            a.win_show(h);
            if tasks::is_fg_for(h) {
                a.touch_mru(h);
            }
        }),
    }
}

/// 关闭卡片对应的窗口。普通窗口不提前删除 MRU，等 App::refresh 确认窗口确实退出后再清理，
/// 这样用户在保存提示里点击取消时仍能保留原来的最近使用顺序。
pub fn close(app: &mut App, entry: Entry) -> bool {
    match entry {
        Entry::Prefs => {
            app.home(|a| {
                if let Some(p) = a.prefs.take() {
                    let h = p.surf.hwnd.0 as isize;
                    a.mru.retain(|x| *x != h);
                    a.timer(crate::app::T_TRIM, 5000);
                }
                a.sync_dock();
            });
            true
        }
        Entry::Win(h) => {
            if !tasks::is_window(h) {
                app.home(|a| a.mru.retain(|x| *x != h));
                return true;
            }
            let use_fx = !unsafe { IsIconic(tasks::hw(h)) }.as_bool() && app.cfg.genie_close && app.genie_ok() && tasks::can_direct_close(h);
            if use_fx && fx::send(fx::Cmd::Close(h, app.spot_here(h))).is_ok() {
                return true;
            }
            tasks::close(h);
            true
        }
    }
}

impl App {
    /// 按给定显示器范围收集并排序当前所有候选窗口卡片
    pub fn collect_win_cards(&self, only_this_mon: bool, ignore_fg: isize, preferred_fg: isize, exclude: &[isize]) -> (Vec<Card>, bool, isize) {
        let prefs = self.prefs.as_ref().map(|p| {
            let mon = if p.surf.shown.get() && !p.min {
                unsafe { MonitorFromWindow(p.surf.hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize
            } else if p.surf.w > 0 && p.surf.h > 0 {
                let pt = POINT { x: p.surf.x + p.surf.w / 2, y: p.surf.y + p.surf.h / 2 };
                unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) }.0 as isize
            } else {
                // at_view 切到副屏时，swap 会把主位的 mon 暂存在 self.rest[i].mon
                self.at.and_then(|i| self.rest.get(i).map(|v| v.mon)).unwrap_or(self.mon)
            };
            PrefsWin {
                hwnd: p.surf.hwnd.0 as isize,
                mon,
                iconic: p.min || !p.surf.shown.get(),
                title: t!("dock.settings").to_string(),
            }
        });
        let live_raw = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let scope = Scope { view_mon: self.mon, only_this_mon, exclude };
        let live_prefs_hwnd = prefs.as_ref().filter(|p| !p.iconic).map(|p| p.hwnd);
        let fallback_fg = choose_fallback_fg(preferred_fg, &self.mru, live_prefs_hwnd, self.fg);
        collect_cards(
            &self.wins,
            |w| {
                flat(&self.dock.items)
                    .chain(&self.dock.others)
                    .find(|i| i.key == w.key && !i.name.is_empty())
                    .map(|i| i.name.clone())
                    .unwrap_or_else(|| exe_stem(&w.exe))
            },
            prefs,
            scope,
            &self.mru,
            &self.tasks.z_order,
            live_raw,
            fallback_fg,
            ignore_fg,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_win(hwnd: isize) -> tasks::Win {
        tasks::Win { hwnd, ..Default::default() }
    }

    #[test]
    fn ordering_puts_live_before_iconic_and_fg_first() {
        let mut items = vec![
            (Entry::Win(10), 10, true),
            (Entry::Win(20), 20, false),
            (Entry::Prefs, 99, false),
            (Entry::Win(30), 30, false),
            (Entry::Win(40), 40, true),
        ];
        order_entries(&mut items, Some(30), &[20, 40], &[30, 99, 20, 10]);
        let ids: Vec<isize> = items.iter().map(|x| x.1).collect();
        // 30 是前台强置第 0；接着非最小化里 20 在 MRU 中，99 在 z_order 中；最小化里 40 在 MRU 中，10 在 z_order 中
        assert_eq!(ids, vec![30, 20, 99, 40, 10]);
    }

    #[test]
    fn lists_win_and_prefs_respect_monitor_scope() {
        assert!(lists_win(false, 2, 2, true));
        assert!(!lists_win(false, 1, 2, true));
        assert!(lists_win(false, 1, 2, false));
        assert!(!lists_win(true, 2, 2, true));
        assert!(!lists_win(true, 2, 2, false));
        assert!(lists_prefs(1, 2, false));
        assert!(lists_prefs(2, 2, true));
        assert!(!lists_prefs(1, 2, true));
    }

    #[test]
    fn fg_owner_chain_matches_prefs_or_candidate() {
        // 模态对话框 500 由主窗口 200 拥有，candidates 中仅含 [100, 200, 300]
        assert_eq!(resolve_fg_candidate(&[500, 200, 100], Some(999), &[100, 200, 300]), 200);
        // 前台为设置窗口的子弹窗，owner 链命中 prefs_hwnd
        assert_eq!(resolve_fg_candidate(&[700, 999], Some(999), &[100, 200]), 999);
        // 无 owner 的桌面/外壳窗口不匹配任何候选
        assert_eq!(resolve_fg_candidate(&[800, 801], Some(999), &[100, 200]), 0);
    }

    #[test]
    fn prune_mru_preserves_order_and_drops_dead_only() {
        let mut mru = vec![10, 20, 99, 30, 40];
        // 保存提示被用户点取消：窗口 20 仍存活在 wins 中，原顺位完全不变
        let wins_alive = vec![mk_win(10), mk_win(20), mk_win(30), mk_win(40)];
        prune_mru(&mut mru, &wins_alive, Some(99));
        assert_eq!(mru, vec![10, 20, 99, 30, 40]);
        // 窗口 20 真正退出后被清理，设置窗口 99 仍保留
        let wins_after = vec![mk_win(10), mk_win(30), mk_win(40)];
        prune_mru(&mut mru, &wins_after, Some(99));
        assert_eq!(mru, vec![10, 99, 30, 40]);
        // 设置窗口关闭后也被清理
        prune_mru(&mut mru, &wins_after, None);
        assert_eq!(mru, vec![10, 30, 40]);
    }

    #[test]
    fn choose_fallback_fg_prefers_session_or_mru_prefs_over_stale_app_fg() {
        let prefs = 99isize;
        let w1 = 10isize;
        assert_eq!(choose_fallback_fg(200, &[prefs, w1], Some(prefs), w1), 200);
        assert_eq!(choose_fallback_fg(0, &[prefs, w1], Some(prefs), w1), prefs);
        assert_eq!(choose_fallback_fg(0, &[prefs, w1], None, w1), w1);
        assert_eq!(choose_fallback_fg(0, &[w1, prefs], Some(prefs), w1), w1);
    }

    #[test]
    fn collect_cards_keeps_prefs_first_when_switcher_takes_foreground() {
        let prefs_hwnd = 99isize;
        let w1 = 10isize;
        let switcher_hwnd = 0x9999isize;
        let wins = vec![tasks::Win { hwnd: w1, mon: 1, title: "W1".into(), ..Default::default() }];
        let prefs = PrefsWin { hwnd: prefs_hwnd, mon: 1, iconic: false, title: "Settings".into() };
        let mru = [prefs_hwnd, w1];
        let z_order = [w1, prefs_hwnd];
        let scope = Scope { view_mon: 1, only_this_mon: false, exclude: &[] };

        let (cards_session, _, _) = collect_cards(
            &wins,
            |_| "App".into(),
            Some(prefs.clone()),
            scope,
            &mru,
            &z_order,
            HWND(switcher_hwnd as _),
            choose_fallback_fg(prefs_hwnd, &mru, Some(prefs_hwnd), w1),
            switcher_hwnd,
        );
        assert_eq!(cards_session.first().map(|c| c.entry), Some(Entry::Prefs));

        let (cards_mru, _, _) = collect_cards(
            &wins,
            |_| "App".into(),
            Some(prefs),
            scope,
            &mru,
            &z_order,
            HWND(switcher_hwnd as _),
            choose_fallback_fg(0, &mru, Some(prefs_hwnd), w1),
            switcher_hwnd,
        );
        assert_eq!(cards_mru.first().map(|c| c.entry), Some(Entry::Prefs));
    }
}
