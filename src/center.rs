//! 通知中心与日历。通知中心没有整块底板：每条通知是一张独立的玻璃卡片，浮在屏幕右侧，同一应用的叠在一起。
use crate::app::*;
use crate::bar::WEEK;
use crate::lang::tr;
pub const WEEK_SHORT: [&str; 7] = ["week.short.0", "week.short.1", "week.short.2", "week.short.3", "week.short.4", "week.short.5", "week.short.6"];
pub const MONTHS: [&str; 12] = ["month.1", "month.2", "month.3", "month.4", "month.5", "month.6", "month.7", "month.8", "month.9", "month.10", "month.11", "month.12"];
use crate::gfx::*;
use crate::notify::Note;
use crate::popup::*;
use crate::*;

const W: f32 = 364.0;
const GAP: f32 = 10.0;

pub struct NoteExit {
    id: u32,
    rect: R,
    image: windows::Win32::Graphics::Direct2D::ID2D1Bitmap,
    start: std::time::Instant,
    index: usize,
    progress: f32,
}

// 只给可见卡片错开起步时间，长列表也在 320 毫秒内退完。
fn exit_progress(elapsed: f32, index: usize) -> f32 {
    ((elapsed - index.min(4) as f32 * 0.025) / 0.22).clamp(0.0, 1.0)
}

fn exit_pose(mut r: R, t: f32, left: bool) -> (R, f32) {
    let distance = (r.w + M) * t * t * (3.0 - 2.0 * t);
    r.x += if left { -distance } else { distance };
    (r, 1.0 - t * t)
}

impl Popup {
    /// 在窗口缩小或重画之前截取被移除的卡片，测量和绘制共用本帧的进度。
    pub fn prepare_notes(&mut self, g: &Gfx) {
        let old = self.note_rects.get_mut();
        let now = std::time::Instant::now();
        let speed = crate::glide::speed();
        let list = notify::LIST.lock().unwrap();
        let gone = |id| !list.iter().any(|n| n.id == id);
        old.retain(|(id, _)| gone(*id));
        let animate = !self.go.still.get() && self.surf.shown.get();
        self.departures.retain_mut(|d| {
            d.progress = exit_progress((now - d.start).as_secs_f32() * speed, d.index);
            animate && d.progress < 1.0 && gone(d.id)
        });
        drop(list);
        for (index, (id, rect)) in old.drain(..).enumerate() {
            self.go.lose(&format!("n{id}"));
            if animate && self.departures.len() < 24 {
                if let Some((rect, image)) = self.surf.snapshot_rect(g, rect) {
                    self.departures.push(NoteExit { id, rect, image, start: now, index, progress: 0.0 });
                }
            }
        }
    }
}

fn day_num(y: i32, m: i32, d: i32) -> i64 {
    let y = y - i32::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era as i64 * 146097 + doe as i64 - 719468
}
/// 事件覆盖的本地日：首日与末日。空或不合法的时间区间按单日处理。
fn event_days(e: &crate::caldav::Event) -> (i64, i64) {
    // 全天事件按日期序数直接算（解析时已经归一成 UTC 零点），不能再套时区偏移，
    // 否则西半球会把它算到前一天、把一天的事件标成两天。
    if e.all_day {
        let start = e.start.div_euclid(86400);
        return (start, (e.end.div_euclid(86400) - 1).max(start));
    }
    let offset = crate::caldav::offset_at(e.start);
    let start = crate::caldav::day_of_at(e.start, offset);
    // 结束时刻可能跨过夏令时切换，要用它自己的偏移
    let end = crate::caldav::day_of_at(e.end - 1, crate::caldav::offset_at(e.end - 1)).max(start);
    (start, end)
}
// 只接受所选订阅里有明确标记的全天事件。个人日程、普通周末、模糊标题仍只画日程点。
fn holiday_badge(e: &crate::caldav::Event, source: &str) -> Option<&'static str> {
    if source.is_empty() || e.source_id != source || !e.all_day { return None; }
    let title = e.title.trim();
    let tag = title.split_whitespace().next_back()?;
    match tag {
        "假期" | "放假" | "休息日" | "调休休息" | "休" => Some("休"),
        "补班" | "调休上班" | "班" => Some("班"),
        _ if title.starts_with("【休】") || title.starts_with("[休]") => Some("休"),
        _ if title.starts_with("【班】") || title.starts_with("[班]") => Some("班"),
        _ => None,
    }
}

fn prev_month(y: i32, m: i32) -> (i32, i32) { if m == 1 { (y - 1, 12) } else { (y, m - 1) } }
fn next_month(y: i32, m: i32) -> (i32, i32) { if m == 12 { (y + 1, 1) } else { (y, m + 1) } }
fn prev_days(y: i32, m: i32) -> i32 { let (py, pm) = prev_month(y, m); days(py, pm) }
fn local_datetime(ts: i64, offset: i64) -> (i32, i32) { let local = ts + offset; ((local.div_euclid(3600) % 24) as i32, (local.div_euclid(60) % 60) as i32) }
pub fn wrap_title(s: &str, max: usize) -> String { let mut it = s.chars(); let v: String = it.by_ref().take(max).collect(); if it.next().is_some() { format!("{v}…") } else { v } }

/// 归组键：没有标识的老程序按名称归组
pub fn group_key(n: &Note) -> &str { if n.aumid.is_empty() { &n.app } else { &n.aumid } }

/// 按应用归组，最近有动静的应用在前。同一个程序开着几份时（如两个微信），代记的提醒每份一条、名字带着编号，
/// 分开放：点一下就能打开，不用先展开再找
fn groups(v: &[Note]) -> Vec<Vec<&Note>> {
    let same = |a: &Note, b: &Note| group_key(a) == group_key(b) && (!a.is_local() || a.app == b.app);
    let mut o: Vec<Vec<&Note>> = vec![];
    for n in v {
        match o.iter_mut().find(|g| same(g[0], n)) { Some(g) => g.push(n), None => o.push(vec![n]) }
    }
    o
}

/// 按宽度折行，最多 max 行，放不下时最后一行交给绘图层加省略号
pub(crate) fn wrap(s: &str, max: usize, w: f32, width: impl Fn(&str) -> f32) -> Vec<String> {
    let mut o = vec![];
    for para in s.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let mut rest: Vec<char> = para.chars().take(600).collect();
        while !rest.is_empty() {
            if o.len() + 1 == max { o.push(rest.iter().collect()); return o; }
            // 二分找这一行能放下多少字
            let (mut lo, mut hi) = (1, rest.len());
            while lo < hi { let m = (lo + hi).div_ceil(2); if width(&rest[..m].iter().collect::<String>()) <= w { lo = m } else { hi = m - 1 } }
            // 英文尽量在空格处断开
            let cut = if lo < rest.len() { rest[..lo].iter().rposition(|c| *c == ' ').filter(|p| *p > lo / 2).map(|p| p + 1).unwrap_or(lo) } else { lo };
            o.push(rest.drain(..cut).collect::<String>().trim().to_string());
        }
    }
    o
}

impl App {
    fn lines(&self, g: &Gfx, n: &Note, max: usize, w: f32) -> Vec<String> {
        if let Some(v) = self.wraps.borrow().get(&(n.id, max)) { return v.clone(); }
        let v = wrap(&n.body, max, w, |s| g.width(s, 12.5, false));
        self.wraps.borrow_mut().insert((n.id, max), v.clone());
        v
    }

    pub fn notes(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>) -> (f32, f32, f32) {
        let (mx, my) = p.mouse;
        let dry = g.dry.get();
        let look = self.pop_look(&p.kind);
        let rad = self.pop_rad(&p.kind);
        self.cards.borrow_mut().clear();
        let sh = (self.screen.bottom - self.screen.top) as f32 / self.scale;
        let room = sh - self.cfg.bar_top() - self.floor(true) - 18.0;
        // 玻璃只铺到可视区内
        let card = |r: R, rad: f32, lo: f32, hi: f32| {
            if dry { return; }
            g.plate(r, rad, look);
            let (t, b) = (r.y.max(lo), (r.y + r.h).min(hi));
            if b > t { self.cards.borrow_mut().push((R::new(r.x, t, r.w, b - t), rad.min((b - t) / 2.0))); }
        };
        let list = notify::LIST.lock().unwrap();

        // 标题条
        let head = R::new(M, M, W, 46.0);
        card(head, rad.min(23.0), 0.0, sh);
        g.text(t!("notes.title"), R::new(M + 18.0, M, 120.0, 46.0), 14.5, true, Al::L, g.fg());
        if !list.is_empty() { g.text(&t!("notes.count", list.len()), R::new(M + 22.0 + g.width(t!("notes.title"), 14.5, true), M + 1.0, 80.0, 46.0), 11.5, false, Al::L, g.fg2()); }
        let mut bx = M + W - 42.0;
        let mut btn = |ic: u32, tip: &str, on: bool, a: Act| {
            let r = R::new(bx, M + 7.0, 32.0, 32.0);
            if on { g.fill(r, 16.0, g.accent); } else { p.hover(g, r, 16.0, r.has(mx, my)); }
            g.glyph(ic, r, 14.0, if on { rgba(0xFFFFFF, 1.0) } else { g.fg() });
            if r.has(mx, my) { g.text(tip, R::new(M + 130.0, M, 104.0, 46.0), 11.0, false, Al::R, g.fg2()); }
            hits.push((r, a));
            bx -= 36.0;
        };
        btn(0xE713, t!("notes.settings"), false, Act::Launch("ms-settings:notifications".into(), String::new()));
        btn(0xE7ED, if self.cfg.dnd { t!("notes.dnd.off") } else { t!("notes.dnd") }, self.cfg.dnd, Act::Toggle("dnd"));
        if !list.is_empty() { btn(0xE74D, t!("notes.clear_all"), false, Act::NoteClear); }

        let top = M + 46.0 + GAP;
        let bot = M + room;
        let mut y = top - p.scroll;
        let x = M;
        // 投影要画到卡片外面，左右不裁
        g.clip(Some(R::new(0.0, top - 4.0, W + 2.0 * M, bot - top + 4.0)));
        let vis = |r: R| { let (t, b) = (r.y.max(top), (r.y + r.h).min(bot)); (b > t).then(|| R::new(r.x, t, r.w, b - t)) };
        let over = |r: R| vis(r).is_some_and(|r| r.has(mx, my));
        if !notify::allowed() && !notify::faked() {
            let r = R::new(x, y, W, 116.0);
            card(r, rad, top, bot);
            g.text(t!("notes.ask.title"), R::new(x + 18.0, y + 14.0, W - 36.0, 20.0), 13.5, true, Al::L, g.fg());
            g.text(t!("notes.ask.why"), R::new(x + 18.0, y + 36.0, W - 36.0, 18.0), 12.0, false, Al::L, g.fg2());
            g.text(t!("notes.ask.private"), R::new(x + 18.0, y + 53.0, W - 36.0, 18.0), 12.0, false, Al::L, g.fg2());
            let b = R::new(x + 18.0, y + 78.0, 96.0, 28.0);
            g.fill(b, 14.0, g.accent);
            g.text(t!("notes.ask.go"), b, 12.5, true, Al::C, rgba(0xFFFFFF, 1.0));
            hits.push((b, Act::NoteAsk));
            y += 116.0 + GAP;
        } else if list.is_empty() {
            let last = p.departures.iter().map(|d| d.progress).fold(1.0, f32::min);
            let reveal = crate::motion::ease((last - 0.55) / 0.45);
            if !dry && reveal > 0.0 {
                let r = R::new(x, y, W, 84.0);
                if reveal < 1.0 { g.sheer(r.inset(-M), reveal); }
                card(r, rad, top, bot);
                g.glyph(0xEA8F, R::new(x, y + 12.0, W, 30.0), 20.0, g.fg2());
                g.text(t!("notes.empty"), R::new(x, y + 46.0, W, 20.0), 12.5, false, Al::C, g.fg2());
                if reveal < 1.0 { g.unlayer(); }
            }
            y += 84.0 + GAP;
        }
        // 每张卡片现在画在哪：别的卡片删掉、收起后滑过去补位。y 不含滚动
        let hold = p.departures.iter().any(|d| d.progress < 0.5);
        let slide = |k: String, y: f32, from: f32| {
            let (key, to) = (k, y + p.scroll);
            // 旧卡片先滑开一半，避免上下两条文字重叠。
            if hold { return p.go.at(&key, p.go.target(&key).unwrap_or(to)) - p.scroll; }
            // 展开一组时，新露出来的从这一组的位置散开
            if !p.go.has(&key) && p.tall.get() > 0.0 && from != y { p.go.put(&key, from + p.scroll); }
            p.go.at(&key, to) - p.scroll
        };
        for v in groups(&list) {
            let first = y;
            let key = group_key(v[0]).to_string();
            let open = v.len() > 1 && self.note_open.contains(&key);
            if open {
                let real = y;
                y = slide(format!("g{key}"), y, y);
                g.text(&v[0].app, R::new(x + 14.0, y, W - 150.0, 28.0), 13.0, true, Al::L, g.fg());
                for (k, (t, a)) in [(t!("notes.clear"), Act::NoteDelMany(v.iter().map(|n| n.id).collect())), (t!("notes.collapse"), Act::NoteGroup(key.clone()))].into_iter().enumerate() {
                    let r = R::new(x + W - 60.0 - k as f32 * 62.0, y + 1.0, 56.0, 26.0);
                    card(r, 13.0, top, bot);
                    p.hover(g, r, 13.0, over(r));
                    g.text(t, r, 12.0, false, Al::C, g.fg());
                    if let Some(q) = vis(r) { hits.push((q, a)); }
                }
                y = real + 28.0 + 8.0;
            }
            let mut down = y;
            for (k, n) in v.iter().enumerate() {
                if k > 0 && !open { break; }
                let y = down;
                let more = if open { 0 } else { v.len() - 1 };
                let body = self.lines(g, n, if more > 0 { 2 } else { 4 }, W - 82.0);
                let h = 48.0 + body.len() as f32 * 17.0 + if more > 0 { 20.0 } else { 0.0 } + if body.is_empty() { 8.0 } else { 6.0 };
                let real = y;
                let y = slide(format!("n{}", n.id), real, first);
                let r = R::new(x, y, W, h);
                let under = more.min(2) as f32;
                if y + h + 16.0 > top && y < bot {
                    // 叠在后面的卡片只露出下缘
                    for i in (1..=more.min(2)).rev() {
                        let (d, i) = (i as f32 * 12.0, i as f32);
                        let q = R::new(x + d, y + h - 24.0 + i * 7.0, W - 2.0 * d, 24.0);
                        g.clip(Some(R::new(0.0, y + h + (i - 1.0) * 7.0, W + 2.0 * M, 9.0)));
                        card(q, rad.min(12.0), top.max(y + h - 1.0), bot);
                        g.clip(None);
                    }
                    card(r, rad, top, bot);
                    if !dry {
                        if let Some(q) = vis(R { h: h + under * 7.0, ..r }) { p.note_rects.borrow_mut().push((n.id, q)); }
                    }
                    let hv = over(r);
                    p.hover(g, r, rad, hv);
                    // 应用图标
                    let q = R::new(x + 14.0, y + 13.0, 38.0, 38.0);
                    if !dry {
                        match (self.icons.note(n.id), self.note_pic(n)) {
                            (Some((b, round)), _) => g.image_round(&b, q, if round { q.w / 2.0 } else { 9.0 }),
                            (_, Some(b)) => g.image(&b, q, 1.0),
                            _ if crate::update::own_note(n.id) => { g.fill(q, 9.0, g.accent); g.glyph(self.note_icon(n), q, 17.0, rgba(0xFFFFFF, 1.0)); }
                            _ => { g.fill(q, 9.0, g.track()); g.glyph(0xEA8F, q, 17.0, g.fg2()); }
                        }
                    }
                    let (tx, tw) = (x + 64.0, W - 82.0);
                    if let Some(q) = vis(r) { hits.push((q, if more > 0 { Act::NoteGroup(key.clone()) } else { n.act() })); }
                    g.text(&n.app, R::new(tx, y + 9.0, tw - 84.0, 16.0), 11.0, false, Al::L, g.fg2());
                    if hv {
                        let c = R::new(x + W - 34.0, y + 7.0, 22.0, 22.0);
                        g.fill(c, 11.0, if c.has(mx, my) { rgba(0xFF453A, 1.0) } else { g.track() });
                        g.glyph(0xE711, c, 8.5, if c.has(mx, my) { rgba(0xFFFFFF, 1.0) } else { g.fg() });
                        if let Some(q) = vis(c) { hits.push((q, if more > 0 { Act::NoteDelMany(v.iter().map(|n| n.id).collect()) } else { Act::NoteDel(n.id) })); }
                    } else { g.text(&ago(n.time), R::new(x + W - 100.0, y + 9.0, 84.0, 16.0), 11.0, false, Al::R, g.fg2()); }
                    g.text(&n.title, R::new(tx, y + 26.0, tw, 19.0), 13.0, true, Al::L, g.fg());
                    for (i, l) in body.iter().enumerate() { g.text(l, R::new(tx, y + 45.0 + i as f32 * 17.0, tw, 18.0), 12.5, false, Al::L, g.fg()); }
                    if more > 0 { g.text(&t!("notes.more", more), R::new(tx, y + h - 24.0, tw, 18.0), 11.0, false, Al::L, g.fg2()); }
                }
                down = real + h + under * 7.0 + GAP;
            }
            y = down;
        }
        if !dry {
            for d in &p.departures {
                let (r, opacity) = exit_pose(d.rect, d.progress, matches!(p.at, At::Below(_)));
                self.cards.borrow_mut().push((r, rad.min(r.h / 2.0)));
                g.image(&d.image, r, opacity);
            }
        }
        g.clip(None);
        let used = y + p.scroll - GAP;
        let max = (used - bot).max(0.0);
        if max > 0.0 {
            let vh = bot - top;
            let k = vh / (vh + max);
            g.fill(R::new(M + W + 4.0, top + vh * (1.0 - k) * p.scroll / max, 4.0, vh * k), 2.0, g.fg2());
        }
        // 卡片还在往上滑时先不缩短，免得下面的被切掉；停稳后一次收到位
        let mut tall = used.min(bot) - M;
        if !p.departures.is_empty() || p.go.sliding() { tall = tall.max(p.tall.get()); }
        p.tall.set(tall);
        (W, tall, max)
    }

    pub fn clock(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>) -> (f32, f32, f32) {
        let (mx, my) = p.mouse;
        let w = 360.0;
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        let k = t.wYear as i32 * 12 + t.wMonth as i32 - 1 + p.month;
        let (yr, mo) = (k.div_euclid(12), k.rem_euclid(12) + 1);
        let x0 = M + 14.0;
        let mut y = M + 16.0;
        let show_badges = self.cfg.cal_badges && !self.cfg.badge_source.is_empty();
        let ev = if self.cfg.cal_show || show_badges { crate::caldav::events() } else { vec![] };
        let today = day_num(t.wYear as i32, t.wMonth as i32, t.wDay as i32);
        let spans: Vec<(i64, i64)> = ev.iter().map(event_days).collect();
        let mut badges = Vec::new();
        if show_badges {
            for (e, &span) in ev.iter().zip(&spans) {
                if let Some(tag) = holiday_badge(e, &self.cfg.badge_source) { badges.push((span, tag)); }
            }
        }
        // 选中的日期：只要还在当前网格里（含前后月份补位的格子）就保留；
        // 翻月后选中的日期不在网格里，就回到今天或本月 1 号。
        let in_grid = |d: i64| {
            let first = day_num(yr, mo, 1) - week_col(weekday(yr, mo, 1), week_start(self.cfg.week_sun)) as i64;
            d >= first && d < first + 42
        };
        let selected = p.cal_day.filter(|d| in_grid(*d))
            .unwrap_or_else(|| if yr == t.wYear as i32 && mo == t.wMonth as i32 { today } else { day_num(yr, mo, 1) });
        let (sy, sm, sd) = { let (y, m, d) = crate::caldav::civil_day(selected); (y as i32, m, d) };
        let lunar = self.cfg.lunar;
        let lunar_text = if lunar { crate::lunar::of(sy, sm as i32, sd as i32).map(|l| l.text()).unwrap_or_default() } else { String::new() };
        let sel_t = |y: i32, m: u32, d: u32| windows::Win32::Foundation::SYSTEMTIME { wYear: y as u16, wMonth: m as u16, wDay: d as u16, wDayOfWeek: weekday(y, m as i32, d as i32) as u16, ..t };
        let title_t = if selected == today { t } else { sel_t(sy, sm, sd) };
        let title = crate::config::fmt_time(t!("date.day"), &title_t);
        g.text(&title, R::new(x0, y, 210.0, 30.0), 22.0, true, Al::L, g.fg());
        let sub = if lunar { format!(" · {lunar_text}") } else { String::new() };
        g.text(&(t!("date.year", sy, tr(WEEK[weekday(sy, sm as i32, sd as i32) as usize % 7])) + &sub), R::new(x0, y + 30.0, 220.0, 18.0), 12.0, false, Al::L, g.fg2());
        g.text(&crate::config::fmt_time("HH:mm", &t), R::new(M + w - 112.0, y, 98.0, 30.0), 22.0, false, Al::R, g.fg2());
        y += 58.0;
        g.fill(R::new(x0, y, w - 36.0, 1.0), 0.0, g.line());
        y += 10.0;
        g.text(&t!("date.month", yr, mo, tr(MONTHS[(mo as usize + 11) % 12])), R::new(x0, y, 160.0, 24.0), 14.0, true, Al::L, g.fg());
        for (i, (c, d)) in [(0xE76B, -1), (0xE76C, 1)].into_iter().enumerate() {
            let b = R::new(M + w - 74.0 + i as f32 * 30.0, y, 26.0, 24.0);
            p.hover(g, b, 7.0, b.has(mx, my));
            g.glyph(c, b, 11.0, g.fg());
            hits.push((b, Act::Month(d)));
        }
        if p.month != 0 {
            let b = R::new(M + w - 122.0, y, 44.0, 24.0);
            p.hover(g, b, 7.0, b.has(mx, my));
            g.text(t!("date.today"), b, 12.0, false, Al::C, g.accent);
            hits.push((b, Act::Month(-p.month)));
        }
        y += 32.0;
        let cw = (w - 36.0) / 7.0;
        let ws = week_start(self.cfg.week_sun);
        for i in 0..7 { g.text(tr(WEEK_SHORT[(i + ws) % 7]), R::new(x0 + i as f32 * cw, y, cw, 20.0), 11.0, true, Al::C, g.fg2()); }
        y += 22.0;
        let first = week_col(weekday(yr, mo, 1), ws);
        let n = days(yr, mo);
        let prev = { let k = k - 1; days(k.div_euclid(12), k.rem_euclid(12) + 1) };
        let rh = if lunar { 46.0 } else { 36.0 };
        // 翻月：新的一页从翻的方向滑过来，同时淡入
        let view = R::new(x0 - 6.0, y - 2.0, w - 24.0, 6.0 * rh + 4.0);
        let (turn, dx) = if g.dry.get() { (1.0, 0.0) } else {
            let to = p.month as f32 * 36.0;
            (p.go.page(&p.month.to_string()), (to - p.go.at("#month", to)).clamp(-36.0, 36.0))
        };
        if turn < 1.0 { g.sheer(view, turn); }
        g.clip(Some(view));
        for c in 0..42 {
            let d = c - first + 1;
            let r = R::new(x0 + (c % 7) as f32 * cw + dx, y + (c / 7) as f32 * rh, cw, rh - 2.0);
            let (dy, dm, dd) = if d < 1 { let (y, m) = prev_month(yr, mo); (y, m, prev_days(yr, mo) + d) } else if d > n { let (y, m) = next_month(yr, mo); (y, m, d - n) } else { (yr, mo, d) };
            let day = day_num(dy, dm, dd);
            let is_today = day == today;
            let is_selected = day == selected;
            let (cx, cy, cr) = if lunar { (r.x + cw / 2.0, r.y + 20.0, 20.0) } else { (r.x + cw / 2.0, r.y + 15.0, 15.5) };
            if is_selected { g.circle(cx, cy, cr, rgba(0xFF3B30, 0.92)); }
            hits.push((r, Act::CalDay(day)));
            if !is_selected && r.has(mx, my) { g.circle(cx, cy, cr, g.hover()); }
            let (s, col) = if d < 1 { (prev + d, C { a: 0.25, ..g.fg() }) } else if d > n { (d - n, C { a: 0.25, ..g.fg() }) }
                else { (d, if is_selected { rgba(0xFFFFFF, 1.0) } else if is_today { rgba(0xFF3B30, 1.0) } else if matches!((c as usize + ws) % 7, 0 | 6) { g.fg2() } else { g.fg() }) };
            let has_event = self.cfg.cal_show && spans.iter().any(|(from, to)| *from <= day && day <= *to);
            g.text(&s.to_string(), R::new(r.x, r.y + 2.0, r.w, 18.0), 13.0, is_selected || is_today, Al::C, col);
            if lunar {
                let k = k + if d < 1 { -1 } else if d > n { 1 } else { 0 };
                let (lt, fest) = crate::lunar::cell(k.div_euclid(12), k.rem_euclid(12) + 1, s);
                let lc = if is_selected { rgba(0xFFFFFF, 0.7) } else if fest { C { a: col.a, ..g.accent } } else { C { a: col.a * 0.55, ..col } };
                g.text(&lt, R::new(r.x, r.y + 25.0, r.w, 12.0), 9.5, false, Al::C, lc);
            }
            let mut marks = badges.iter().filter(|((from,to),_)| *from <= day && day <= *to).map(|x| x.1);
            if let Some(tag) = marks.next().filter(|t| marks.all(|other| other == *t)) {
                let color = if tag == "班" { 0x006DD9 } else { 0xD72B26 };
                let badge = R::new(r.x + r.w - 13., r.y, 13., 13.);
                g.fill(badge, 4., rgba(color, 1.));
                g.text(tag, badge, 9., true, Al::C, rgba(0xFFFFFF, 1.));
            }
            if has_event { g.circle(cx, r.y + if lunar { 23.0 } else { rh - 6.0 }, if lunar { 1.7 } else { 2.0 }, if is_selected { rgba(0xFFFFFF, 0.9) } else { rgba(0xFF453A, 0.9) }); }
        }
        g.clip(None);
        if turn < 1.0 { g.unlayer(); }
        let mut bottom = y + 6.0 * rh + 4.0;
        if self.cfg.cal_show && !ev.is_empty() {
            let day_events: Vec<_> = ev.iter().zip(spans.iter()).filter(|(_, (from, to))| *from <= selected && selected <= *to).map(|(e, _)| e).collect();
            g.fill(R::new(x0, bottom - 2.0, w - 36.0, 1.0), 0.0, g.line());
            bottom += 7.0;
            let heading = crate::config::fmt_time(t!("date.day"), &sel_t(sy, sm, sd));
            let mut hy = bottom;
            g.text(&heading, R::new(x0, hy, w - 36.0, 22.0), 12.0, true, Al::L, g.fg2());
            hy += 23.0;
            let sh = (self.screen.bottom - self.screen.top) as f32 / self.scale;
            let room = (sh - self.cfg.bar_top() - self.floor(true) - 18.0 - hy - 24.0).max(0.0);
            let fit = ((room / 27.0).floor() as usize).clamp(0, 5);
            let total = day_events.len();
            if day_events.is_empty() {
                g.text(t!("cal.noevents"), R::new(x0, hy, w - 36.0, 22.0), 11.5, false, Al::L, g.fg2());
                hy += 25.0;
            }
            let show = fit;
            for e in day_events.into_iter().take(show) {
                let when = if e.all_day { t!("cal.allday").to_string() } else { let local = local_datetime(e.start, crate::caldav::offset_at(e.start)); format!("{:02}:{:02}", local.0, local.1) };
                g.text(&when, R::new(x0, hy, 42.0, 24.0), 11.0, false, Al::L, g.fg2());
                g.fill(R::new(x0 + 45.0, hy + 4.0, 3.0, 16.0), 1.5, g.accent);
                let title_w = w - 36.0 - 88.0 - 55.0;
                let title = crate::center::wrap_title(&e.title, 24);
                g.text(&title, R::new(x0 + 55.0, hy, title_w, 24.0), 12.0, true, Al::L, g.fg());
                if !e.calendar.is_empty() { g.text(&e.calendar, R::new(x0 + w - 36.0 - 86.0, hy, 86.0, 24.0), 10.5, false, Al::R, g.fg2()); }
                hy += 27.0;
            }
            if total > show {
                g.text(&t!("cal.more", total - show), R::new(x0, hy, w - 36.0, 22.0), 11.0, false, Al::L, g.fg2());
                hy += 22.0;
            }
            bottom = hy;
        }
        (w, bottom + 4.0 - M, 0.0)
    }
}

/// 日历第一列是星期几（0 = 周日）
pub fn week_start(sun: bool) -> usize { if sun { 0 } else { 1 } }
/// 星期 d（0 = 周日）排在第几列
pub fn week_col(d: i32, start: usize) -> i32 { (d + 7 - start as i32) % 7 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notifications_slide_towards_the_nearest_edge() {
        let r = R::new(M, 68.0, W, 80.0);
        for left in [false, true] {
            assert_eq!(exit_pose(r, 0.0, left), (r, 1.0));
            let (mid, opacity) = exit_pose(r, 0.5, left);
            assert_eq!(mid.x < r.x, left);
            assert_eq!((mid.y, mid.w, mid.h), (r.y, r.w, r.h));
            assert!(opacity > 0.0 && opacity < 1.0);
            let (end, opacity) = exit_pose(r, 1.0, left);
            assert!(if left { end.x + end.w <= 0.0 } else { end.x >= W + 2.0 * M });
            assert_eq!(opacity, 0.0);
        }
    }
    #[test]
    fn clear_all_staggers_visible_cards_with_bounded_delay() {
        assert!(exit_progress(0.02, 0) > 0.0);
        assert_eq!(exit_progress(0.02, 1), 0.0);
        assert!(exit_progress(0.15, 1) > exit_progress(0.15, 2));
        assert_eq!(exit_progress(0.22, 0), 1.0);
        assert_eq!(exit_progress(0.321, 23), 1.0);
    }
    fn ev(start: i64, end: i64) -> crate::caldav::Event {
        crate::caldav::Event { title: String::new(), calendar: String::new(), start, end, all_day: false, uid: String::new(), tz: 0, zone: String::new(), calendar_id: String::new(), source_id: String::new() }
    }
    #[test]
    fn holiday_badges_only_use_explicit_all_day_events_from_the_selected_source() {
        let mut e = ev(4 * 86400, 13 * 86400);
        e.title = "春节 假期".into();
        e.source_id = "cn".into();
        assert_eq!(holiday_badge(&e, "cn"), None);
        e.all_day = true;
        assert_eq!(event_days(&e), (4, 12));
        assert_eq!(holiday_badge(&e, "personal"), None);
        assert_eq!(holiday_badge(&e, "cn"), Some("休"));
        e.title = "春节 补班".into();
        assert_eq!(holiday_badge(&e, "cn"), Some("班"));
        for title in ["周末加班", "请假", "春节", "调休", "补班提醒"] {
            e.title = title.into();
            assert_eq!(holiday_badge(&e, "cn"), None);
        }
    }
    #[test]
    fn event_end_day_uses_the_offset_at_the_end_instant() {
        // 事件跨过本地夏令时切换：结束时刻必须用它自己的偏移换算，不能沿用开始时刻的
        // 本机时区若没有夏令时就用显式带偏移的时间戳验证 day_of_at 的行为
        let e = ev(1_000_000, 1_000_000 + 3 * 86400);
        let (a, b) = event_days(&e);
        assert_eq!(a, crate::caldav::day_of_at(e.start, crate::caldav::offset_at(e.start)));
        assert_eq!(b, crate::caldav::day_of_at(e.end - 1, crate::caldav::offset_at(e.end - 1)));
        assert!(b >= a);
        // 跨越日界（本地午夜）的时段必须算到两天里
        let e = ev(1_000_000, 1_000_000 + 86400);
        let (a, b) = event_days(&e);
        assert!(b > a, "跨午夜的事件应覆盖两天");
    }
    #[test]
    fn week_columns() {
        // 2026-12-27 是周日：周一开头时在最后一列，周日开头时在第一列
        let d = weekday(2026, 12, 27);
        assert_eq!((week_col(d, week_start(false)), week_col(d, week_start(true))), (6, 0));
        // 周一开头和原来的算法一致
        for d in 0..7 { assert_eq!((week_col(d, 1), week_col(d, 0)), ((d + 6) % 7, d)); }
    }
    fn n(id: u32, app: &str, aumid: &str) -> Note { Note { pid: 0, id, app: app.into(), aumid: aumid.into(), title: String::new(), body: String::new(), time: -(id as i64) } }
    #[test]
    fn grouping() {
        let v = [n(1, "微信", "wx"), n(2, "邮件", "mail"), n(3, "微信", "wx"), n(4, "老程序", ""), n(5, "另一个", "")];
        let ids: Vec<Vec<u32>> = groups(&v).iter().map(|g| g.iter().map(|n| n.id).collect()).collect();
        assert_eq!(ids, [vec![1, 3], vec![2], vec![4], vec![5]]);
        // 代记的：两个微信各放各的，点一下就能打开
        let v = [n(0xF000_0001, "微信（1）", "C:\\wx.exe"), n(0xF000_0002, "微信（2）", "C:\\wx.exe"), n(0xF000_0003, "微信（1）", "C:\\wx.exe")];
        assert_eq!(groups(&v).iter().map(|g| g.len()).collect::<Vec<_>>(), [2, 1]);
    }
    #[test]
    fn wrapping() {
        let w = |s: &str, max, n: usize| wrap(s, max, n as f32, |s| s.chars().count() as f32);
        assert_eq!(w("一二三四五", 4, 2), ["一二", "三四", "五"]);
        // 最后一行保留全部剩余文字
        assert_eq!(w("一二三四五", 2, 2), ["一二", "三四五"]);
        assert_eq!(w("hello big world", 4, 11), ["hello big", "world"]);
        assert_eq!(w("甲\n\n乙", 4, 9), ["甲", "乙"]);
        assert!(w("", 4, 9).is_empty());
        // 宽度小于一个字也不会死循环
        assert_eq!(w("一二", 4, 0), ["一", "二"]);
    }
}
