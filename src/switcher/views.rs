//! 只在切换器实际显示后排版。索引始终指向原始 MRU 列表，布局不改变快切顺序。
use super::*;
use std::collections::HashMap;

pub(crate) const NAMES: [&str; 7] = [
    "switcher.grid", "switcher.icons", "switcher.list", "switcher.sidebar",
    "switcher.stage", "switcher.overview", "switcher.activities",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum View { Grid, Icons, List, Sidebar, Stage, Overview, Activities }

impl View {
    pub(crate) fn from_id(id: u8) -> Self {
        match id {
            1 => Self::Icons,
            2 => Self::List,
            3 => Self::Sidebar,
            4 => Self::Stage,
            5 => Self::Overview,
            6 => Self::Activities,
            _ => Self::Grid,
        }
    }

    pub(crate) fn full(self) -> bool {
        matches!(self, Self::Stage | Self::Overview | Self::Activities)
    }
}

// 按任务键分组。无键的窗口各自独立，选中应用的图标指向当前窗口。
#[derive(Default)]
struct Groups {
    apps: Vec<(usize, usize)>, // 代表窗口、窗口数
    active: usize,
    members: Vec<usize>,
}

impl Groups {
    fn collect<'a>(n: usize, sel: usize, key: impl Fn(usize) -> &'a str) -> Self {
        let mut groups = Self::default();
        let mut by_key = HashMap::new();
        for i in 0..n {
            let k = key(i);
            let next = groups.apps.len();
            let group = if k.is_empty() { next } else { *by_key.entry(k).or_insert(next) };
            if group == next { groups.apps.push((i, 0)); }
            groups.apps[group].1 += 1;
            if i == sel {
                groups.active = group;
                groups.apps[group].0 = sel;
            }
            if i == sel || (!k.is_empty() && k == key(sel)) { groups.members.push(i); }
        }
        groups
    }
}

pub(super) fn icon_nav(cards: &[Item], sel: usize, dir: NavDir) -> usize {
    let n = cards.len();
    if n == 0 { return 0; }
    let sel = sel.min(n - 1);
    let g = Groups::collect(n, sel, |i| &cards[i].key);
    match dir {
        NavDir::Left | NavDir::Right if g.apps.len() > 1 =>
            g.apps[nav_index(g.active, g.apps.len(), 1, dir)].0,
        NavDir::Up | NavDir::Down if g.members.len() > 1 => {
            let cur = g.members.iter().position(|i| *i == sel).unwrap_or_default();
            g.members[nav_index(cur, g.members.len(), 1, dir)]
        }
        _ => nav_index(sel, n, 1, dir),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Face { Card, Focus, Line, Icon(usize), Dock(usize) }

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tile { i: usize, r: R, face: Face }

/// 每次只为当前页生成命中区和缩略图。大屏也不随窗口总数扩充纹理。
struct Plan {
    w: f32,
    h: f32,
    cols: usize,
    tiles: Vec<Tile>,
    footer: R,
    dock: Option<R>,
    search: Option<R>,
}

fn page(len: usize, sel: usize, cap: usize) -> std::ops::Range<usize> {
    let start = (sel / cap * cap).min(len.saturating_sub(cap));
    start..(start + cap).min(len)
}

impl Plan {
    fn layout<'a>(view: View, sw: f32, sh: f32, n: usize, sel: usize, key: impl Fn(usize) -> &'a str) -> Self {
        let max_w = (sw - 2. * M).max(160.);
        let max_h = (sh - 2. * M).max(120.);
        let mut plan = Self {
            w: max_w, h: max_h, cols: 1, tiles: vec![], footer: R::default(),
            dock: None, search: None,
        };
        if n == 0 {
            if !view.full() { plan.w = max_w.min(340.); plan.h = 90.; }
            return plan;
        }
        let sel = sel.min(n - 1);
        let pad = if view.full() { (max_w.min(max_h) * 0.035).clamp(10., 46.) } else { OUT };
        let x = M + pad;
        let y = M + pad;
        let width = max_w - 2. * pad;
        let height = max_h - 2. * pad - FOOT;
        match view {
            View::List | View::Sidebar => {
                let side = view == View::Sidebar;
                let step = (if side { 134.0_f32 } else { 40. }).min(height);
                let cap = ((height / step) as usize).clamp(1, if side { 8 } else { 14 });
                let range = page(n, sel, cap);
                plan.w = max_w.min(if side { 236. } else { 462. });
                plan.h = range.len() as f32 * step + 2. * pad + FOOT;
                for (j, i) in range.enumerate() {
                    let r = R::new(x, y + j as f32 * step, plan.w - 2. * pad, step - 4.);
                    plan.tiles.push(Tile { i, r, face: if side { Face::Card } else { Face::Line } });
                }
            }
            View::Icons => {
                let groups = Groups::collect(n, sel, key);
                let side = 88.0_f32.min(height);
                let cap = ((width / side) as usize).clamp(1, 12);
                let apps = page(groups.apps.len(), groups.active, cap);
                let row_w = apps.len() as f32 * side;
                plan.w = (row_w + 2. * pad).max(300.).min(max_w);
                let members = groups.members.len() > 1 && height >= side + 40.;
                plan.h = 2. * pad + side + FOOT + if members { 40. } else { 0. };
                let left = M + (plan.w - row_w) / 2.;
                for (j, a) in apps.enumerate() {
                    let (i, count) = groups.apps[a];
                    let r = R::new(left + j as f32 * side, y, side, side).inset(2.);
                    plan.tiles.push(Tile { i, r, face: Face::Icon(count) });
                }
                if members {
                    let active = groups.members.iter().position(|&i| i == sel).unwrap_or_default();
                    let cap = ((plan.w - 2. * pad) / 162.) as usize;
                    let range = page(groups.members.len(), active, cap.clamp(1, 5));
                    let step = (plan.w - 2. * pad) / range.len() as f32;
                    for (j, m) in range.enumerate() {
                        let r = R::new(x + j as f32 * step, y + side + 4., step - 3., 34.);
                        plan.tiles.push(Tile { i: groups.members[m], r, face: Face::Line });
                    }
                }
            }
            View::Stage => {
                let rail = if n > 1 && width >= 316. { (width * 0.18).clamp(126., 254.) } else { 0. };
                let gap = (width * 0.025).clamp(10., 48.);
                let offset = if rail > 0. { rail + gap } else { 0. };
                let area = width - offset;
                let w = (area * 0.96).min(height * 1.8).max(area.min(140.));
                let h = (w * 0.625 + HEAD).min(height);
                let r = R::new(x + offset + (area - w) / 2., y + (height - h) / 2., w, h);
                plan.tiles.push(Tile { i: sel, r, face: Face::Focus });
                if rail > 0. {
                    let step = (rail * 0.56 + HEAD + PAD + 12.).min(height);
                    let count = ((height / step) as usize).clamp(1, 6).min(n - 1);
                    let top = y + (height - count as f32 * step) / 2.;
                    for j in 0..count {
                        let i = (sel + 1 + j) % n;
                        let r = R::new(x, top + j as f32 * step, rail, step - 8.);
                        plan.tiles.push(Tile { i, r, face: Face::Card });
                    }
                }
            }
            View::Overview | View::Activities => {
                let activities = view == View::Activities;
                let mut top = y;
                let mut available = height;
                if activities && height >= 168. {
                    let groups = Groups::collect(n, sel, key);
                    let cap = ((width - 12.) / 54.) as usize;
                    let apps = page(groups.apps.len(), groups.active, cap.clamp(1, 14));
                    let w = 12. + apps.len() as f32 * 54.;
                    let dock = R::new(x + (width - w) / 2., y + height - 60., w, 60.);
                    plan.dock = Some(dock);
                    for (j, a) in apps.enumerate() {
                        let (i, count) = groups.apps[a];
                        let r = R::new(dock.x + 8. + j as f32 * 54., dock.y + 5., 50., 50.);
                        plan.tiles.push(Tile { i, r, face: Face::Dock(count) });
                    }
                    available -= 76.;
                    if available >= 206. {
                        let w = width.min(420.);
                        plan.search = Some(R::new(x + (width - w) / 2., top, w, 38.));
                        top += 58.;
                        available -= 58.;
                    }
                }
                // 选择让等比例预览面积最大的行列组合，末行居中，最多 24 个实时缩略图。
                let gap = (width.min(available) * 0.024).clamp(8., 26.);
                let max_cols = (((width + gap) / (160. + gap)) as usize).clamp(1, 8);
                let max_rows = (((available + gap) / (112. + gap)) as usize).clamp(1, 6);
                let visible = n.min(max_cols * max_rows).min(24);
                let mut best = 0.;
                let mut size = (0., 0.);
                for cols in 1..=max_cols.min(visible) {
                    let rows = visible.div_ceil(cols);
                    if rows > max_rows { continue; }
                    let w = (width + gap) / cols as f32 - gap;
                    let h = (available + gap) / rows as f32 - gap;
                    let score = (w - 2. * PAD).min((h - HEAD - PAD) * 1.6);
                    if score > best {
                        best = score;
                        plan.cols = cols;
                        size = (w.min(score + 2. * PAD + 24.), h.min(score / 1.6 + HEAD + PAD + 16.));
                    }
                }
                let (w, h) = size;
                // 翻页从完整行开始，跨页的上下键仍然落在同一列。
                let cap = if n > visible { visible / plan.cols * plan.cols } else { visible };
                let start = sel / cap * cap;
                let visible = cap.min(n - start);
                let rows = visible.div_ceil(plan.cols);
                let top = top + (available + gap - rows as f32 * (h + gap)) / 2.;
                for (j, i) in (start..start + visible).enumerate() {
                    let row = j / plan.cols;
                    let col = j % plan.cols;
                    let count = plan.cols.min(visible - row * plan.cols);
                    let left = x + (width + gap - count as f32 * (w + gap)) / 2.;
                    let r = R::new(left + col as f32 * (w + gap), top + row as f32 * (h + gap), w, h);
                    plan.tiles.push(Tile { i, r, face: Face::Card });
                }
            }
            View::Grid => unreachable!("classic grid uses its original scrolling layout"),
        }
        plan.footer = R::new(x, M + plan.h - pad - FOOT + 4., plan.w - 2. * pad, 22.);
        plan
    }
}

/// 翻页后总量不超过前后两页各自所需数量的较大值，额外保留至多半页。
fn spare_shots(previous: usize, visible: usize) -> usize {
    if visible == 0 { 0 } else { previous.saturating_sub(visible).min(12) }
}

impl Tile {
    fn preview(self) -> bool { matches!(self.face, Face::Card | Face::Focus) }

    fn close(self) -> R {
        let mut c = wincard::card_close_rect(self.r);
        if self.face == Face::Line { c.y = self.r.y + (self.r.h - c.h) / 2.; }
        c
    }
}

/// 设置页缩略图不读取窗口列表、图标或截图。
pub(crate) fn sample(g: &Gfx, view: View, b: R, right: bool) {
    let (sw, sh) = (1024., 640.);
    let k = (b.w / sw).min(b.h / sh);
    let ox = b.x + (b.w - sw * k) / 2.;
    let oy = b.y + (b.h - sh * k) / 2.;
    let map = |r: R| R::new(ox + k * r.x, oy + k * r.y, k * r.w, k * r.h);
    g.wash(b, 6., &[0x49559D, 0x7894E0, 0x93C9DC, 0x70A9AD].map(|c| rgba(c, 1.)));
    let shell = |r: R| g.fill(map(r), 3., rgba(0x162044, 0.68));
    let color = |i: usize| rgba([0xF7B780, 0xDCF2FF, 0x92D8C3, 0xC4B9FF, 0xF7CBD3, 0x8EC5FF][i % 6], 1.);
    if view == View::Grid {
        shell(R::new(108., 120., 808., 400.));
        for i in 0..6 {
            let r = map(R::new(136. + (i % 3) as f32 * 256., 150. + (i / 3) as f32 * 174., 238., 154.));
            g.fill(r, 1.5, color(i));
        }
        return;
    }
    let n = if view == View::Sidebar { 4 } else { 6 };
    let p = Plan::layout(view, sw, sh, n, 1, |_| "");
    let x = if view == View::Sidebar { if right { sw - p.w - M } else { M } } else { (sw - p.w) / 2. };
    let y = (sh - p.h) / 2.;
    let local = |r: R| R::new(x + r.x - M, y + r.y - M, r.w, r.h);
    shell(R::new(x, y, p.w, p.h));
    if let Some(d) = p.dock { shell(local(d)); }
    if let Some(s) = p.search { g.fill(map(local(s)), 2., rgba(0xFFFFFF, 0.8)); }
    for t in p.tiles {
        let r = map(local(t.r));
        match t.face {
            Face::Line => {
                g.fill(R::new(r.x, r.y, r.h, r.h), 1., color(t.i));
                g.fill(R::new(r.x + r.h * 1.5, r.y + r.h * 0.25, r.w * 0.68, r.h * 0.5), 1., color(1));
            }
            Face::Icon(_) | Face::Dock(_) => g.fill(r.inset(0.5), r.w * 0.24, color(t.i)),
            _ => g.fill(r.inset(0.4), 1.5, color(t.i)),
        }
    }
}

impl App {
    fn switch_plan(&self, sw: f32, sh: f32, sel: usize) -> Plan {
        let items = &self.switcher.items;
        Plan::layout(View::from_id(self.cfg.switcher_view), sw, sh, items.len(), sel, |i| &items[i].key)
    }

    pub(super) fn view_columns(&self, sw: f32, sh: f32) -> usize {
        match View::from_id(self.cfg.switcher_view) {
            View::Overview | View::Activities => self.switch_plan(sw, sh, self.switcher.sel).cols,
            _ => 1,
        }
    }

    // 局部重绘不会重新提交 DWM。换页、舞台换位或应用切组时必须走整帧。
    pub(super) fn view_dirty(&self, sw: f32, sh: f32, changed: &[usize], footer: bool, previous: Option<usize>) -> Option<Vec<R>> {
        let sel = self.switcher.sel;
        let plan = self.switch_plan(sw, sh, sel);
        if let Some(old) = previous {
            if self.switch_plan(sw, sh, old).tiles != plan.tiles { return None; }
        }
        let mut rects: Vec<_> = plan.tiles.iter().filter(|t| changed.contains(&t.i))
            .map(|t| t.r.inset(-2.)).collect();
        if footer { rects.push(plan.footer.inset(-1.)); }
        (!rects.is_empty()).then(|| merge_dirty(rects))
    }

    pub(super) fn draw_view(&self, g: &Gfx, p: &Popup, sw: f32, sh: f32, hits: &mut Vec<(R, Act)>,
        thumbs: &mut Vec<(isize, R, bool)>) -> (f32, f32, f32) {
        let state = &self.switcher;
        let view = View::from_id(self.cfg.switcher_view);
        let mut plan = self.switch_plan(sw, sh, state.sel);
        let dimensions = (plan.w, plan.h, 0.);
        if g.dry.get() { return dimensions; }
        // 仅移动预览目标矩形，不抓取新帧。隐藏、取消和失焦都不等待动画。
        if view == View::Stage && p.go.has("#stage") {
            let remain = 1. - p.go.at_len("#stage", 1., crate::glide::QUICK);
            if remain <= 0. { p.go.lose("#stage"); }
            for tile in &mut plan.tiles {
                if tile.face == Face::Focus {
                    let inset = (tile.r.w.min(tile.r.h) * 0.035).min(24.) * remain;
                    tile.r = tile.r.inset(inset);
                    tile.r.x -= inset;
                } else {
                    tile.r.x -= 8. * remain;
                }
            }
        }
        let clip = state.paint_clip.get();
        let paint = |r: R| clip.is_none_or(|dr| rects_overlap(r.inset(-2.), dr));
        let paged = matches!(view, View::Overview | View::Activities) && g.kind == crate::gfx::RENDER_GPU;
        #[cfg(all(test, not(feature = "shot")))]
        let paged = paged && !*crate::gfx::switcher_handles::OLD_UPLOAD;
        if clip.is_none() {
            let mut shots = state.cache.shot_bmps.borrow_mut();
            if !shots.is_empty() {
                let visible = |t: &Tile| t.preview() && state.items[t.i].iconic;
                let count = plan.tiles.iter().filter(|t| visible(t)).count();
                // 优先留足本页空间，余量可复用上一页。搜索、无截图和关闭时不保留邻页。
                let mut spare = if paged && state.filter.is_empty() { spare_shots(shots.len(), count) } else { 0 };
                shots.retain(|h, shot| {
                    if plan.tiles.iter().any(|t| visible(t) && state.items[t.i].hwnd == *h) { return true; }
                    if spare == 0 || !shot.as_ref().is_some_and(|(px, _)| px.strong_count() > 0) { return false; }
                    spare -= 1;
                    true
                });
            }
            state.cache.icon_bmps.borrow_mut().retain(|h, _|
                plan.tiles.iter().any(|t| state.items[t.i].hwnd == *h));
        }
        if view.full() {
            g.fill(R::new(0., 0., sw, sh), 0., if g.dark { rgba(0, 0.24) } else { rgba(0x172441, 0.09) });
        }
        let Some(current) = state.items.get(state.sel) else {
            let msg = format!("{}  {}", state.filter, t!("switcher.empty"));
            g.text(&msg, R::new(M, M, plan.w, plan.h), 14., false, Al::C, g.fg());
            return dimensions;
        };
        if let Some(bar) = plan.search.filter(|&r| paint(r)) {
            g.fill(bar, 19., g.card());
            g.stroke(bar.inset(0.5), 19., g.line(), 1.);
            g.glyph(0xE721, R::new(bar.x + 12., bar.y, 24., bar.h), 14., g.fg2());
            let hint = state.filter.is_empty();
            g.text(if hint { t!("switcher.search") } else { &state.filter },
                R::new(bar.x + 44., bar.y, bar.w - 60., bar.h), 13., false, Al::L,
                if hint { g.fg2() } else { g.fg() });
        }
        if let Some(dock) = plan.dock.filter(|&r| paint(r)) {
            g.fill(dock, 20., g.card());
            g.stroke(dock.inset(0.5), 20., g.line(), 1.);
        }
        let liquid = self.pop_look(&Kind::Switcher).0 == crate::config::LIQUID;
        let mut uploads = 0;
        for &tile in &plan.tiles {
            let Tile { i, r, face } = tile;
            let selected = state.sel == i;
            let hovered = state.hover_card == Some(i);
            let show_close = (selected || hovered) && !matches!(face, Face::Dock(_));
            if state.want_hits.get() {
                hits.push((r, Act::SwitchPick(i)));
                if show_close { hits.push((tile.close(), Act::SwitchClose(i))); }
            }
            if !paint(r) { continue; }
            let it = &state.items[i];
            let vis = CardVisual { selected, hovered, hover_close: state.hover_close == Some(i), show_close, liquid };
            if tile.preview() {
                g.fill(r, 10., opacity(g.card(), if face == Face::Focus { 0.92 } else { 0.62 }));
                let shots = &state.cache.shot_bmps;
                wincard::draw_card(g, it, &numbered_title(i, it), r, vis,
                    |hwnd| if paged { wincard::page_shot(shots, g, hwnd, &mut uploads) }
                        else { wincard::shot_bitmap(shots, g, hwnd) },
                    || state.cache.icon(it.hwnd, || wincard::icon_for_card(self, it)), clip.is_none(), thumbs);
            } else {
                self.draw_compact(g, tile, it, vis);
            }
        }
        if paint(plan.footer) {
            let f = plan.footer;
            let total = state.items.len();
            let count = format!("{} / {}", state.sel + 1, total);
            let mut label = wincard::footer_label(current);
            if !state.filter.is_empty() && plan.search.is_none() {
                label = format!("{}   ·   {}", state.filter, label);
            }
            let counter = (g.width(&count, 11.5, false) + 12.).min(f.w * 0.45);
            let centered = f.w > 400.;
            let pad = if centered { counter } else { 0. };
            g.text(&label, R::new(f.x + pad, f.y, f.w - pad - counter, f.h), 12.5, false,
                if centered { Al::C } else { Al::L }, g.fg());
            g.text(&count, R::new(f.x + f.w - counter, f.y, counter, f.h), 11.5, false, Al::R, g.fg2());
        }
        dimensions
    }

    fn draw_compact(&self, g: &Gfx, tile: Tile, it: &Item, vis: CardVisual) {
        let Tile { i, r, face } = tile;
        let row = face == Face::Line;
        let rad = if row { 8. } else { 14. };
        if vis.selected {
            g.fill(r, rad, opacity(g.accent, if g.dark { 0.28 } else { 0.14 }));
            g.stroke(r.inset(1.), rad - 1., g.accent, 1.6);
        } else if vis.hovered { g.fill(r, rad, g.hover()); }
        let icon = if row {
            let num = R::new(r.x + 5., r.y, 21., r.h);
            if i < 9 { g.text(&(i + 1).to_string(), num, 11., true, Al::C, g.fg2()); }
            else if it.iconic { g.glyph(0xE921, num, 10., g.fg2()); }
            g.text(&it.title, R::new(r.x + 58., r.y, (r.w - 88.).max(1.), r.h), 13., vis.selected, Al::L, g.fg());
            R::new(r.x + 29., r.y + (r.h - 21.) / 2., 21., 21.)
        } else {
            r.inset(if matches!(face, Face::Dock(_)) { 8. } else { 14. })
        };
        if it.entry == Entry::Prefs {
            crate::dock::prefs_icon(g, icon);
        } else if let Some(b) = self.switcher.cache.icon(it.hwnd, || wincard::icon_for_card(self, it)) {
            g.image(&b, icon, if it.iconic { 0.74 } else { 1. });
        } else {
            g.glyph(0xE737, icon, icon.w * 0.75, g.fg2());
        }
        if let Face::Icon(count) | Face::Dock(count) = face {
            if count > 1 {
                let badge = R::new(r.x + r.w - 23., r.y + r.h - 20., 22., 18.);
                g.fill(badge, 9., g.accent);
                g.text(&count.to_string(), badge, 10., true, Al::C, rgba(0xFFFFFF, 1.));
            }
        }
        if vis.show_close {
            let c = tile.close();
            g.circle(c.x + 10., c.y + 10., 9., if vis.hover_close { rgba(0xD63933, 1.) } else { g.card() });
            g.glyph(0xE711, c, 8., if vis.hover_close { rgba(0xFFFFFF, 1.) } else { g.fg() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_reuse_never_increases_the_peak_or_keeps_empty_pages() {
        assert_eq!(spare_shots(16, 4), 12);
        for previous in 0..=24 {
            for visible in 0..=24 {
                let spare = spare_shots(previous, visible);
                assert!(spare <= 12 && visible + spare <= previous.max(visible));
                if visible == 0 { assert_eq!(spare, 0); }
            }
        }
    }

    #[test]
    fn visible_page_is_bounded_and_keeps_selection_on_screen() {
        for id in 1..=6 {
            let view = View::from_id(id);
            for (w, h) in [(320., 216.), (540., 900.), (1024., 576.), (2048., 1280.), (3840., 2160.)] {
                for n in [0_usize, 1, 2, 5, 9, 23, 25, 100, 1000] {
                    for sel in [0, n / 2, n.saturating_sub(1)] {
                        let p = Plan::layout(view, w, h, n, sel, |_| "");
                        assert!(p.w + 2. * M <= w && p.h + 2. * M <= h, "{view:?} {w} {h}");
                        assert!(p.tiles.iter().filter(|t| t.preview()).count() <= 24);
                        if n == 0 { assert!(p.tiles.is_empty()); continue; }
                        assert!(p.tiles.iter().any(|t| t.i == sel && !matches!(t.face, Face::Dock(_))));
                        let mut live = std::collections::HashSet::new();
                        for (j, tile) in p.tiles.iter().enumerate() {
                            let r = tile.r;
                            assert!(tile.i < n && r.x >= M && r.y >= M && r.w > 0. && r.h > 0.);
                            assert!(r.x + r.w <= M + p.w + 0.01 && r.y + r.h <= M + p.h + 0.01);
                            assert!(!rects_overlap(r, p.footer));
                            assert!(p.tiles[..j].iter().all(|t| !rects_overlap(t.r, r)), "{view:?} {w} {h} {tile:?}");
                            if tile.preview() {
                                assert!(r.h >= HEAD + PAD + 36.);
                                assert!(live.insert(tile.i));
                            }
                        }
                        if matches!(view, View::Icons | View::List) { assert!(live.is_empty()); }
                        if view == View::Stage { assert_eq!(p.tiles[0].i, sel); }
                    }
                }
            }
        }
    }

    #[test]
    fn icons_keep_the_real_selected_window_in_each_group() {
        let items: Vec<_> = ["a", "b", "a", "", "", "a"].into_iter().enumerate().map(|(i, key)| Item {
            entry: Entry::Win(i as isize), hwnd: i as isize, title: i.to_string(), app: key.into(),
            key: key.into(), exe: String::new(), aumid: String::new(), iconic: false,
        }).collect();
        let g = Groups::collect(items.len(), 2, |i| &items[i].key);
        assert_eq!(g.apps, [(2, 3), (1, 1), (3, 1), (4, 1)]);
        assert_eq!(g.members, [0, 2, 5]);
        assert_eq!(icon_nav(&items, 2, NavDir::Left), 4);
        assert_eq!(icon_nav(&items, 2, NavDir::Right), 1);
        assert_eq!(icon_nav(&items, 2, NavDir::Up), 0);
        assert_eq!(icon_nav(&items, 2, NavDir::Down), 5);
        assert_eq!(icon_nav(&items, 5, NavDir::Down), 0);
        for v in [View::Activities, View::Icons] {
            let p = Plan::layout(v, 1080., 720., items.len(), 2, |i| &items[i].key);
            assert!(p.tiles.iter().any(|t| t.i == 2 && matches!(t.face, Face::Icon(3) | Face::Dock(3))));
        }
    }
}
