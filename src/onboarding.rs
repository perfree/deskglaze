//! 首次启动和帮助共用设置的原生窗口、滚动、缩放和键盘处理。
//! 首次预选项和用户选择都留在引导草稿里，在最后一步合入当时的配置。
use super::*;
use crate::layout::LAYOUTS;
use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_RETURN};

pub(super) const INTRO: [&str; TABS.len()] = [
    "intro.style", "intro.dock", "intro.bar", "intro.apps", "intro.switch", "intro.panels", "intro.icons",
    "intro.control", "intro.notes", "intro.keys", "intro.system", "intro.plugins", "intro.about", "intro.support",
];

const STEPS: [&str; 7] = ["guide.welcome", "tab.layout", "tab.style", "guide.tour", "guide.options", "tab.plugins", "guide.finish"];
const LAST: usize = STEPS.len() - 1;
const NEWS: usize = STEPS.len();
const SYSTEM: usize = LAYOUTS.len() - 1;
const FEATURE_VERSION: &str = env!("CARGO_PKG_VERSION");
const PRESELECTED: [&str; 3] = ["autostart", "admin", "own_toasts"];

pub fn prepare(c: &mut Config) {
    // 关掉引导也能直接用 Dock。保留 Windows 原有的任务栏和通知。
    LAYOUTS[SYSTEM].put(c);
    c.admin = false;
    c.own_toasts = false;
}

fn seen_path() -> std::path::PathBuf { dir().join("guide-version.txt") }
fn mark_read() {
    if !cfg!(feature = "shot") { let _ = std::fs::write(seen_path(), FEATURE_VERSION); }
}
pub(super) fn init(p: &mut Popup, first: bool) {
    if first {
        p.guide = Some(Box::new(Guide::first_run()));
        mark_read();
    } else {
        p.new_features = std::fs::read_to_string(seen_path()).ok().as_deref() != Some(FEATURE_VERSION);
    }
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    Start, News, Resume, Skip, Step(usize), Finish(bool), More, Layout(usize), Style(usize),
    Theme(u8), Size(f32), Tint(f32), Toggle(&'static str), Spot(usize), Demo, Try(usize), Settings(usize), Store,
}

#[derive(Default)]
pub struct Guide {
    pub(super) step: usize,
    pub paused: bool,
    first: bool,
    more: bool,
    spot: usize,
    layout: Option<usize>,
    style: Option<usize>,
    theme: Option<u8>,
    size: Option<f32>,
    tint: Option<f32>,
    flags: Vec<(&'static str, bool)>,
}

impl Guide {
    fn first_run() -> Self {
        Self {
            first: true,
            layout: Some(0),
            flags: PRESELECTED.into_iter().map(|k| (k, true)).collect(),
            ..Self::default()
        }
    }
    /// 完整设置里的修改立即生效，引导不应在最后一步覆盖它。
    pub(super) fn follow_live(&mut self, key: &str) {
        if PRESELECTED.contains(&key) {
            self.flags.retain(|&(k, _)| k != key);
        }
    }
    fn next(&self) -> Action {
        match self.step {
            NEWS => Action::Skip,
            LAST => Action::Finish(false),
            n => Action::Step(n + 1),
        }
    }
    pub fn key(&self, key: VIRTUAL_KEY) -> Option<Action> {
        match key {
            VK_ESCAPE => Some(Action::Skip),
            VK_LEFT if (1..=LAST).contains(&self.step) => Some(Action::Step(self.step - 1)),
            VK_RIGHT if self.step < LAST => Some(self.next()),
            VK_RETURN => Some(self.next()),
            _ => None,
        }
    }
    fn chosen(&self, k: &str) -> Option<bool> { self.flags.iter().find(|x| x.0 == k).map(|x| x.1) }
    fn flag(&self, k: &str, current: bool) -> bool { self.chosen(k).unwrap_or(current) }
    fn preview(&self, cfg: &Config) -> Opts {
        let mut o = match self.layout {
            None => cfg.o,
            Some(i) => {
                let mut c = Config { o: cfg.o, ..Config::default() };
                LAYOUTS[i].put(&mut c);
                c.o
            }
        };
        self.customize(&mut o);
        o
    }
    fn customize(&self, o: &mut Opts) {
        if let Some(i) = self.style { PRESETS[i].put(o); }
        if let Some(x) = self.theme { o.theme = x; }
        if let Some(x) = self.size { o.icon = x; }
        if let Some(x) = self.tint { o.alpha = x; }
        for &(k, v) in &self.flags {
            if let Some(x) = o.flag(k) { *x = v; }
        }
    }
    fn apply_to(&self, c: &mut Config) {
        if let Some(i) = self.layout { LAYOUTS[i].put(c); }
        self.customize(&mut c.o);
        if let Some(win) = self.chosen("win") {
            if win || c.apps_key() == "win" { c.set_hotkey(":apps", if win { "win" } else { "" }); }
        }
    }
    fn toggle(&mut self, k: &'static str, cfg: &Config) {
        if let Some(index) = self.flags.iter().position(|v| v.0 == k) {
            // 预选值可能和系统当前值相同，取消时必须明确记录关闭。
            if self.first && PRESELECTED.contains(&k) {
                self.flags[index].1 ^= true;
            } else {
                self.flags.remove(index);
            }
            return;
        }
        let current = match k {
            "win" => cfg.apps_key() == "win",
            "autostart" => crate::autostart::on(),
            _ => match self.preview(cfg).flag(k) { Some(v) => *v, None => return },
        };
        self.flags.push((k, !current));
    }
}

impl App {
    pub(super) fn guide_action(&mut self, action: Action) {
        use Action::*;
        if matches!(action, Demo) {
            self.glide.put("demo", 0.0);
            return self.draw_pop();
        }
        let Some(p) = self.pop.as_mut().filter(|p| matches!(p.kind, Kind::Settings)) else { return };
        if matches!(action, Start | News) && p.guide.as_ref().is_some_and(|d| d.paused) {
            return self.guide_action(Resume);
        }
        if matches!(action, Start | News) {
            if matches!(action, News) { p.new_features = false; mark_read(); }
            p.guide = Some(Box::new(Guide { step: if matches!(action, News) { NEWS } else { 0 }, ..Guide::default() }));
            p.scroll = 0.0;
            p.unfind();
            return self.draw_pop();
        }
        let Some(d) = p.guide.as_deref_mut() else { return };
        match action {
            Resume => { d.paused = false; p.page = None; p.scroll = 0.0; p.unfind(); }
            Skip => {
                let first = d.first;
                p.guide = None;
                p.scroll = 0.0;
                if first { return self.win(0); }
            }
            Finish(settings) if d.step == LAST => {
                let draft = p.guide.take().unwrap();
                p.scroll = 0.0;
                let old = self.cfg.clone();
                draft.apply_to(&mut self.cfg);
                if let Some(on) = draft.chosen("autostart") {
                    if !cfg!(feature = "shot") && on != crate::autostart::on() { crate::autostart::set(on); }
                }
                if self.cfg != old { self.apply(&old); }
                if draft.chosen("own_toasts") == Some(true) && !notify::allowed() && !cfg!(feature = "shot") {
                    notify::send(notify::Cmd::Ask);
                }
                return if settings { self.setting(Act::Tab(0)) } else { self.win(0) };
            }
            Step(i) if i <= LAST => { d.step = i; p.scroll = 0.0; }
            Layout(i) if i < LAYOUTS.len() && d.layout != Some(i) => {
                d.layout = Some(i);
                d.flags.retain(|v| !matches!(v.0, "hide_taskbar" | "autohide" | "magnify"));
                d.size = None;
            }
            Style(i) if i < PRESETS.len() && d.style != Some(i) => { d.style = Some(i); d.tint = None; }
            Theme(i) => d.theme = Some(i),
            Size(x) => d.size = Some(x),
            Tint(x) => d.tint = Some(x),
            Toggle(k) => d.toggle(k, &self.cfg),
            More => d.more = !d.more,
            Spot(i) if i < SPOTS.len() => d.spot = i,
            Try(i) => unsafe {
                // 等 in_prefs 把设置窗口换回去，再打开真正的面板。
                let _ = PostMessageW(Some(self.ctl), WM_OPEN, WPARAM(i), LPARAM(0));
            }
            Settings(tab) => {
                if d.step == NEWS { p.guide = None; }
                return self.setting(Act::Tab(tab));
            }
            Store => return self.setting(Act::PlugPage(crate::store::PAGE.into())),
            _ => return,
        }
        if matches!(action, Toggle("genie" | "autohide" | "magnify") | Size(_) | Theme(_) | Tint(_)) {
            self.glide.put("demo", 0.0);
        }
        self.draw_pop();
    }

    pub(super) fn guide_link(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>) {
        let (label, action) = if p.guide.is_some() { (t!("guide.resume"), Action::Resume) }
            else if p.new_features { (t!("guide.news"), Action::News) }
            else { (t!("guide.short"), Action::Start) };
        let q = R::new(M + 88.0, M + 11.0, SIDE - 97.0, 26.0);
        g.fill(q, 9.0, if q.has(p.mouse.0, p.mouse.1) { g.hover() } else { C { a: 0.12, ..g.accent } });
        g.text(label, q, 11.5, true, Al::C, g.fg());
        hits.push((q, Act::Guide(action)));
    }
}

impl Guide {
    pub(super) fn chrome(&self, g: &Gfx, p: &Popup, hits: &mut Vec<(R, Act)>, cx: f32, w: f32, h: f32) {
        let news = self.step == NEWS;
        let hover = |q: R| q.has(p.mouse.0, p.mouse.1);
        let white = rgba(0xFFFFFF, 1.0);
        let title = if news { t!("guide.news") } else { tr(STEPS[self.step]) };
        g.text(title, R::new(cx + 22.0, M + 9.0, w - 178.0, 34.0), PAGE_TITLE, true, Al::L, g.fg());
        let side = R::new(M + 12.0, M + TOP, SIDE - 24.0, 34.0);
        let caption = if news { format!("DeskGlaze  {FEATURE_VERSION}") } else { format!("{}    {} / {}", t!("guide.short"), self.step + 1, STEPS.len()) };
        g.text(&caption, side, LABEL_SIZE, true, Al::C, g.fg());
        if !news {
            let dy = ((h - 98.0) / STEPS.len() as f32).min(48.0);
            for (i, label) in STEPS.iter().enumerate() {
                let q = R::new(side.x, side.y + 38.0 + i as f32 * dy, side.w, dy - 3.0);
                let on = self.step == i;
                if on || hover(q) { g.fill(q, 10.0, if on { g.accent } else { g.hover() }); }
                let cy = q.y + q.h / 2.0;
                g.circle(q.x + 20.0, cy, 10.0, if on { white } else { g.track() });
                g.text(&(i + 1).to_string(), R::new(q.x + 9.0, cy - 11.0, 22.0, 22.0), 12.0, true, Al::C, if on { g.accent } else { g.fg2() });
                g.text(tr(label), R::new(q.x + 40.0, q.y, q.w - 43.0, q.h), LABEL_SIZE, on, Al::L, if on { white } else { g.fg() });
                hits.push((q, Act::Guide(Action::Step(i))));
            }
        } else {
            g.glyph(0xE734, R::new(side.x, side.y + 50.0, side.w, 84.0), 56.0, g.accent);
        }
        let y = M + h - 48.0;
        g.fill(R::new(CX, y - 14.0, (cx - CX) * 2.0 + w, 0.8), 0.0, g.line());
        let mut button = |x: f32, width: f32, t: &str, primary: bool, a| {
            let q = R::new(x, y, width, 34.0);
            if primary { g.fill(q, 10.0, g.accent); } else { plate(g, q, 10.0); }
            if hover(q) { g.fill(q, 10.0, g.hover()); }
            g.text(t, q, CONTROL_SIZE, primary, Al::C, if primary { white } else { g.fg() });
            hits.push((q, Act::Guide(a)));
        };
        let end = cx + w - 18.0;
        if news {
            button(cx + 18.0, 140.0, t!("guide.replay"), false, Action::Start);
            button(end - 125.0, 125.0, t!("guide.back"), true, Action::Skip);
            return;
        }
        button(cx + 18.0, 84.0, t!("guide.skip"), false, Action::Skip);
        if self.step > 0 { button(cx + 110.0, 82.0, t!("guide.prev"), false, Action::Step(self.step - 1)); }
        if self.step == LAST { button(end - 290.0, 134.0, t!("guide.full"), false, Action::Finish(true)); }
        let next = match self.step { 0 => t!("guide.start"), LAST => t!("guide.apply"), _ => t!("guide.next") };
        button(end - 146.0, 146.0, next, true, self.next());
    }
}

const SPOTS: [(&str, &str, usize, usize); 7] = [
    ("tab.bar", "guide.bar", 202, 0), ("guide.tray", "guide.tray.tip", 402, 5),
    ("tab.control", "guide.control", CONTROL, 1), ("tab.notes", "guide.notes", NOTES, 9),
    ("set.apps", "guide.apps", APPS, 3), ("Dock", "guide.dock", 1, 0),
    ("guide.preview", "guide.preview.tip", 101, 0),
];

impl Rows<'_> {
    fn guide_text(&mut self, text: &str) {
        self.end();
        for line in crate::panel::wrap_kept(self.g, text, LABEL_SIZE, self.w - 48.0, usize::MAX).iter() {
            self.g.text(line, R::new(self.cx + 24.0, self.y, self.w - 48.0, 21.0), LABEL_SIZE, false, Al::L, self.g.fg2());
            self.y += 21.0;
        }
        self.y += 12.0;
    }
    fn guide_switch(&mut self, key: &'static str, name: &str, tip: &str, on: bool) {
        self.switch(name, tip, on, Act::Guide(Action::Toggle(key)));
    }
}

impl App {
    pub(super) fn guide_page(&self, r: &mut Rows, d: &Guide) {
        let g = r.g;
        let o = d.preview(&self.cfg);
        match d.step {
            0 => {
                self.guide_desktop(r, None, o);
                r.head(t!("guide.hello"));
                r.guide_text(t!("guide.intro"));
                r.dropdown(t!("set.lang"), "lang", &crate::lang::OPTIONS);
                r.end();
                r.guide_text(t!("guide.skip.tip"));
            }
            1 => {
                r.guide_text(t!("guide.layouts"));
                let (n, w) = r.cells(178.0, 2, 3);
                let mut ids = vec![0, 1, 2, 4, SYSTEM];
                if d.more { ids.extend((3..SYSTEM).filter(|&i| i != 4)); }
                for (j, &i) in ids.iter().enumerate() {
                    let l = &LAYOUTS[i];
                    self.card(r, (j, n, w), (tr(l.name), tr(l.note)), d.layout == Some(i) || d.layout.is_none() && l.on(&self.cfg), Act::Guide(Action::Layout(i)), |b, k| {
                        let back = self.backdrop(g, b, k);
                        l.sample(g, b, k, &back, &self.card_icons(o.icon_look, o.tile));
                    });
                }
                r.y += ids.len().div_ceil(n) as f32 * CARD_STEP + 6.0;
                r.btns(vec![(if d.more { t!("guide.less") } else { t!("guide.more") }, g.accent, Act::Guide(Action::More))]);
                r.guide_text(t!("guide.layout.tip"));
            }
            2 => {
                r.guide_text(t!("guide.styles"));
                let (n, w) = r.cells(178.0, 2, 3);
                let choices = [0, 16, 17, 15, 19, 22];
                for (j, i) in choices.into_iter().enumerate() {
                    let s = &PRESETS[i];
                    self.card(r, (j, n, w), (tr(s.name), tr(s.note)), d.style == Some(i) || d.style.is_none() && s.on(&o), Act::Guide(Action::Style(i)), |b,k| self.sample(g,b,s,k));
                }
                r.y += choices.len().div_ceil(n) as f32 * CARD_STEP + 4.0;
                r.seg(t!("set.mode"), r.l(), &[t!("set.mode.auto"), t!("set.light"), t!("set.dark")], Some(o.theme as usize), |i| Act::Guide(Action::Theme(i as u8)));
                if o.dock {
                    let sizes = [36.0, 48.0, 64.0];
                    r.seg(t!("set.icon.size"), r.l(), &["36", "48", "64"], sizes.iter().position(|&x| o.icon == x), |i| Act::Guide(Action::Size(sizes[i])));
                    let tints = [0.25, 0.55, 0.85];
                    r.seg(t!("set.tint"), r.l(), &["25%", "55%", "85%"], tints.iter().position(|&x| o.alpha == x), |i| Act::Guide(Action::Tint(tints[i])));
                    r.guide_switch("magnify", t!("set.magnify"), "", o.magnify);
                    r.end();
                    self.guide_demo(r, o);
                }
            }
            3 => {
                r.guide_text(t!("guide.tour.tip"));
                self.guide_desktop(r, Some(d.spot), o);
                let (name, tip, tab, code) = SPOTS[d.spot];
                r.head(tr(name));
                r.guide_text(tr(tip));
                let mut buttons = vec![(t!("guide.configure"), g.fg(), Act::Guide(Action::Settings(tab)))];
                if code != 0 { buttons.push((t!("guide.try"), g.accent, Act::Guide(Action::Try(code)))); }
                r.btns(buttons);
                r.guide_text(t!("guide.return"));
            }
            4 => {
                r.guide_text(t!("guide.defer"));
                r.guide_switch("autostart", t!("set.autostart"), t!("help.login"), d.flag("autostart", crate::autostart::on()));
                r.guide_switch("hide_taskbar", t!("set.taskbar"), t!("help.taskbar"), o.hide_taskbar);
                if o.dock {
                    r.guide_switch("autohide", t!("set.dock.hide"), t!("set.dock.hide.note"), o.autohide);
                }
                if o.dock || o.bar {
                    r.guide_switch("previews", t!("set.previews"), t!("help.previews"), o.previews);
                }
                r.guide_switch("win", t!("guide.win"), t!("guide.win.tip"), d.flag("win", self.cfg.apps_key() == "win"));
                r.guide_switch("genie", t!("set.genie"), t!("guide.genie"), o.genie);
                r.guide_switch("admin", t!("set.admin"), t!("guide.admin"), o.admin);
                r.guide_switch("own_toasts", t!("set.toasts"), t!("help.notifications"), o.own_toasts);
                r.end();
                self.guide_demo(r, o);
            }
            5 => self.guide_plugins(r),
            LAST => {
                r.guide_text(t!("guide.confirm"));
                r.info(t!("tab.layout"), d.layout.map_or(t!("guide.keep"), |i| tr(LAYOUTS[i].name)), None);
                r.info(t!("tab.style"), d.style.map_or(t!("guide.keep"), |i| tr(PRESETS[i].name)), None);
                r.info(t!("set.taskbar"), if o.hide_taskbar { t!("guide.hidden") } else { t!("guide.visible") }, None);
                for (key, label, current) in [
                    ("autostart", t!("set.autostart"), crate::autostart::on()),
                    ("admin", t!("set.admin"), o.admin),
                    ("own_toasts", t!("set.toasts"), o.own_toasts),
                ] {
                    r.info(label, if d.flag(key, current) { t!("guide.on") } else { t!("set.off") }, None);
                }
                r.end();
                if d.chosen("admin") == Some(true) || d.chosen("own_toasts") == Some(true) { r.guide_text(t!("guide.permission")); }
                for (name, tip) in [("dock.settings","guide.open"), ("set.find","guide.find"), ("menu.quit","guide.restore")] {
                    r.head(tr(name));
                    r.guide_text(tr(tip));
                }
            }
            NEWS => {
                r.guide_text(t!("guide.news.tip"));
                for (name, tip, tab) in [("guide.short","guide.news.start",ABOUT), ("tab.layout","guide.news.layout",100), ("tab.switcher","guide.news.switch",SWITCHER), ("guide.backup","guide.news.backup",BACKUP)] {
                    r.info(tr(name), t!("guide.configure"), Some(Act::Guide(Action::Settings(tab))));
                    r.guide_text(tr(tip));
                }
                r.btns(vec![(t!("set.update"), g.accent, Act::Guide(Action::Settings(UPDATE)))]);
            }
            _ => {}
        }
    }

    /// 示例桌面始终展示完整的默认布局，当前没有启用的模块也能了解。
    fn guide_desktop(&self, r: &mut Rows, spot: Option<usize>, o: Opts) {
        let g = r.g;
        let b = R::new(r.cx + 18.0, r.y + 4.0, r.w - 36.0, (r.w * 0.44).clamp(236.0, 310.0));
        r.y += b.h + 16.0;
        if g.dry.get() || g.out(b, 0.0) { return; }
        let Some(mask) = g.round(b, 16.0) else { return };
        g.layer(b, &mask, 1.0);
        if !self.glide.has("welcome") { self.glide.put("welcome", 0.0); }
        let k = self.glide.slow_in("welcome", 1.0, 0.54, b);
        let back = self.backdrop(g, b, k);
        let cap = R::new(b.x, b.y, b.w, 34.0);
        let white = rgba(0xFFFFFF, 1.0);
        back.frost(g, cap, 0.0, 1.0);
        g.fill(cap, 0.0, rgba(0x0B1733, 0.55));
        crate::bar::logo(g, o.logo, b.x + 20.0, b.y + 17.0, white, 0.8);
        g.text("DeskGlaze", R::new(b.x + 38.0, b.y, 130.0, 34.0), 13.0, true, Al::L, white);
        let right = b.x + b.w;
        for (i, icon) in [0xE70E, 0xE9D9, 0xE767, 0xE713, 0xEA8F].iter().enumerate() {
            g.glyph(*icon, R::new(right - 202.0 + 28.0 * i as f32, b.y, 24.0, 34.0), 14.0, white);
        }
        g.text("09:41", R::new(right - 60.0, b.y, 48.0, 34.0), 13.0, true, Al::C, white);
        let mid = b.x + b.w / 2.0;
        let y = b.y + b.h - 72.0;
        let dock = R::new(mid - 159.0, y, 318.0, 58.0);
        back.frost(g, dock, 19.0, 1.0);
        g.fill(dock, 19.0, rgba(0xFFFFFF, 0.38));
        g.stroke(dock.inset(0.6), 18.4, rgba(0xFFFFFF, 0.55), 1.2);
        let pics = self.card_icons(o.icon_look, o.tile);
        for i in 0..6 {
            let x = dock.x + 13.0 + i as f32 * 50.0;
            let up = 11.0 * hop(k, i);
            let q = R::new(x, y + 8.0 - up, 42.0, 42.0);
            if i <= pics.len()+1 { card_icon(g, &pics, i, q, 1.0); }
            else { g.fill(q, 10.0, rgba(0x366BCC, 1.0)); g.glyph([0xE721,0xE8B7,0xE714,0xE8A5,0xE8D6,0xE74D][i], q, 23.0, white); }
        }
        if spot.is_none() {
            let title = R::new(b.x, b.y + (b.h - 102.0) / 2.0, b.w, 62.0);
            g.fill(R::new(mid - 136.0, title.y, 272.0, title.h), 22.0, rgba(0x0B1733, 0.48));
            g.text("DeskGlaze", title, 34.0, true, Al::C, white);
        } else {
            let upper = [b.x + 76.0, right - 284.0, right - 172.0, right - 64.0];
            let lower = [mid - 144.0, mid, mid + 144.0];
            for (i, &(label, ..)) in SPOTS.iter().enumerate() {
                let top = i < 4;
                let (x, cy) = if top { (upper[i], b.y + 67.0) } else { (lower[i-4], y - 31.0) };
                let q = R::new(x - 52.0, cy - 15.0, 104.0, 30.0);
                let selected = spot == Some(i);
                let c = if selected || r.over(q) { g.accent } else { rgba(0x111A2D, 0.89) };
                let line = if top { b.y + 31.0 } else { cy + 15.0 };
                g.fill(R::new(x - 1.0, line, 2.0, 20.0), 1.0, white);
                g.circle(x, if top { line } else { line + 20.0 }, 4.0, white);
                g.fill(q, 14.0, c);
                g.stroke(q, 14.0, rgba(0xFFFFFF, if selected { 1.0 } else { 0.36 }), 1.0);
                g.text(tr(label), q, 12.0, true, Al::C, white);
                r.hit(q, Act::Guide(Action::Spot(i)));
            }
        }
        g.unlayer();
    }

    /// 单次演示，沿用设置动画的省电及减少动态效果策略，不启用常驻定时器。
    pub(super) fn guide_demo(&self, r: &mut Rows, o: Opts) {
        r.end();
        let g = r.g;
        let q = R::new(r.cx + 18.0, r.y, r.w - 36.0, 88.0);
        r.y += q.h + 8.0;
        if g.dry.get() || g.out(q, 0.0) { return; }
        if !self.glide.has("demo") { self.glide.put("demo", 0.0); }
        let k = self.glide.slow_in("demo", 1.0, 0.58, q);
        let phase = (k * std::f32::consts::PI).sin().max(0.0);
        let dark = match o.theme { 1 => false, 2 => true, _ => g.dark };
        g.wash(q, 12.0, &if dark { [rgba(0x162440, 1.0),rgba(0x37466A, 1.0)] } else { [rgba(0x77BAE6, 1.0),rgba(0xB6DADF, 1.0)] });
        let mid = q.x + q.w * 0.5 - 36.0;
        let up = if o.genie { phase } else { 0.0 };
        let pane = R::new(mid - 93.0 + 82.0 * up, q.y + 7.0 + 43.0 * up, 186.0 - 164.0 * up, 38.0 - 20.0 * up);
        g.fill(pane, 6.0, rgba(0xFFFFFF, 0.92));
        g.fill(R::new(pane.x + 5.0, pane.y + 6.0, (pane.w - 10.0)*0.45, 4.0), 2.0, g.accent);
        let s = o.icon * 0.44;
        let base = R::new(mid - 98.0, q.y + 68.0 - s/2.0 + if o.autohide { (1.0-phase)*(s/2.0+13.0) } else { 0.0 }, 196.0, s + 6.0);
        g.clip(Some(q));
        g.fill(base, 10.0, rgba(if dark { 0x0A1020 } else { 0xFFFFFF }, o.alpha));
        let pics = self.card_icons(o.icon_look, o.tile);
        for i in 0..5 {
            let a = if o.magnify { s * (1.0 + hop(k, i)*0.5) } else { s };
            card_icon(g, &pics, i, R::new(mid + (i as f32 - 2.0)*38.0 - a/2.0, base.y + s + 3.0 - a, a, a), 1.0);
        }
        g.clip(None);
        r.btn(R::new(q.x + q.w - 114.0, q.y + 29.0, 98.0, 30.0), t!("guide.demo"), g.fg(), Act::Guide(Action::Demo));
    }

    fn guide_plugins(&self, r: &mut Rows) {
        r.guide_text(t!("guide.plugins.tip"));
        let items = [
            ("guide.island","guide.island.tip",0xEC4F,0x232A47), ("guide.widgets","guide.widgets.tip",0xECA5,0x5269C8),
            ("guide.music","guide.music.tip",0xE8D6,0xC83A6A), ("guide.weather","guide.weather.tip",0xE706,0x187AA3),
            ("guide.stats","guide.stats.tip",0xE9D9,0x12806E), ("guide.todo","guide.todo.tip",0xE73A,0x9954AF),
        ];
        let g = r.g;
        let w = (r.w - 48.0) * 0.5;
        for (i,(title,tip,icon,color)) in items.into_iter().enumerate() {
            let q = R::new(r.cx + 18.0 + (i%2) as f32*(w+12.0), r.y + (i/2) as f32*106.0, w, 94.0);
            plate(g,q,13.0);
            let pic = R::new(q.x+12.0,q.y+16.0,48.0,62.0);
            g.fill(pic,12.0,rgba(color,1.0));
            g.glyph(icon,pic,25.0,rgba(0xFFFFFF,1.0));
            g.text(tr(title),R::new(q.x+72.0,q.y+14.0,w-82.0,22.0),GROUP_TITLE,true,Al::L,g.fg());
            for (j,line) in crate::panel::wrap_kept(g,tr(tip),12.0,w-82.0,2).iter().enumerate() {
                g.text(line,R::new(q.x+72.0,q.y+40.0+j as f32*18.0,w-82.0,18.0),12.0,false,Al::L,g.fg2());
            }
        }
        r.y += 318.0;
        r.btns(vec![(t!("set.store"),g.accent,Act::Guide(Action::Store))]);
        r.guide_text(t!("guide.plugins.safe"));
    }
}

pub(super) fn reset(o: &mut Opts, key: &'static str) {
    match key {
        "alpha" => { o.alpha = super::material_alpha(o.style); return; }
        "bar_alpha" if o.bar_style != 0 => { o.bar_alpha = super::material_alpha(o.bar_style - 1); return; }
        _ => {}
    }
    let mut defaults = Opts::default();
    if let (Some(v), Some(d)) = (o.flag(key), defaults.flag(key)) { *v = *d; }
    if let (Some((v,..)), Some((d,..))) = (o.num(key), defaults.num(key)) { *v = *d; }
    if let (Some((v,_)), Some((d,_))) = (o.pick(key), defaults.pick(key)) { *v = *d; }
}

impl Rows<'_> {
    pub(super) fn reset_button(&mut self, key: &'static str, x: f32, y: f32) {
        if self.log.is_some() || self.g.dry.get() { return; }
        // 权限、系统接管和其他有额外副作用的选项只能通过其原控件显式切换。
        if matches!(key, "admin" | "own_toasts" | "hide_taskbar" | "tray_host" | "lunar" | "bar" | "dock" | "alt_tab" | "lens" | "style" | "bar_style" | "panel_style" | "apps_style" | "switcher_style" | "palette") { return; }
        let mut o = self.o;
        reset(&mut o, key);
        if o == self.o { return; }
        let b = R::new(x, y - 12.0, 24.0, 24.0);
        if self.over(b) { self.g.fill(b, 8.0, self.g.hover()); }
        self.g.glyph(0xE777, b, 12.0, self.g.fg2());
        self.hit(b, Act::ResetOption(key));
    }
}

pub(super) fn help(k: &str) -> &'static str {
    match k {
        "hide_taskbar" => t!("help.taskbar"), "tray_host" => t!("help.tray"), "own_toasts" => t!("help.notifications"),
        "dock" => t!("help.dock"), "bar" => t!("help.bar"), "autohide" => t!("set.dock.hide.note"),
        "magnify" => t!("help.zoom"), "previews" => t!("help.previews"), "wheel" => t!("help.wheel"),
        "click_min" => t!("help.min"), "show_running" => t!("help.running"), "apps_button" => t!("guide.apps"),
        "bar_autohide" => t!("help.bar.hide"), "task_names" => t!("help.names"), "dim" => t!("help.dim"),
        "tile" => t!("help.tile"), "dot_accent" => t!("help.dot"), "hover_box" => t!("help.hover"),
        "st_control" => t!("guide.control"), "bounce" => t!("help.bounce"), "labels" => t!("help.labels"),
        "apps_names" => t!("help.apps.names"), "show_bin" => t!("help.bin"),
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_run_preselects_login_admin_and_notifications_only_in_the_draft() {
        let mut c = Config::default();
        prepare(&mut c);
        let d = Guide::first_run();
        let preview = d.preview(&c);
        assert!(preview.admin && preview.own_toasts && d.flag("autostart", false));
        assert_eq!(d.chosen("own_toasts"), Some(true));
        assert!(!c.admin && !c.own_toasts);
        d.apply_to(&mut c);
        assert!(c.admin && c.own_toasts);
        assert_eq!(d.chosen("autostart"), Some(true));
        let replay = Guide::default();
        assert_eq!(replay.chosen("admin"), None);
        assert_eq!(replay.chosen("autostart"), None);
        assert_eq!(replay.chosen("own_toasts"), None);
        assert!(!replay.flag("autostart", false));
    }

    #[test]
    fn notification_opt_out_and_live_changes_survive_the_guide() {
        let mut c = Config::default();
        prepare(&mut c);
        let mut d = Guide::first_run();
        d.toggle("own_toasts", &c);
        assert_eq!(d.chosen("own_toasts"), Some(false));
        assert!(!d.preview(&c).own_toasts && d.preview(&c).admin && d.flag("autostart", false));
        d.apply_to(&mut c);
        assert!(!c.own_toasts && !Guide::default().preview(&c).own_toasts);
        d.toggle("own_toasts", &c);
        assert!(d.preview(&c).own_toasts);
        d.follow_live("own_toasts");
        assert_eq!(d.chosen("own_toasts"), None);
        d.apply_to(&mut c);
        assert!(!c.own_toasts);
    }

    #[test]
    fn first_run_switches_can_be_declined_independently() {
        let mut c = Config::default();
        prepare(&mut c);
        let mut d = Guide::first_run();
        d.toggle("autostart", &c);
        assert!(!d.flag("autostart", true) && d.preview(&c).admin);
        d.toggle("admin", &c);
        assert!(!d.preview(&c).admin);
        d.toggle("autostart", &c);
        assert!(d.flag("autostart", false));
        d.apply_to(&mut c);
        assert!(!c.admin);
        d.toggle("admin", &c);
        assert!(d.preview(&c).admin);
        d.follow_live("admin");
        d.follow_live("autostart");
        assert!(!d.preview(&c).admin && !d.flag("autostart", false));
    }

    #[test]
    fn skip_preserves_windows_and_never_requests_permission() {
        let mut c = Config::default();
        prepare(&mut c);
        assert!(c.first_run && c.dock && !c.bar && !c.hide_taskbar);
        let saved = Config::parse(&c.text());
        assert!(!saved.first_run && !saved.admin && !saved.own_toasts);
        assert!(!saved.hide_taskbar && saved.dock);
    }

    #[test]
    fn preview_matches_apply_without_touching_live_settings() {
        let mut c = Config::parse("pin=Editor|editor.exe\nplugin=test\nhotkey=ctrl+g|:apps\n");
        prepare(&mut c);
        let old = c.clone();
        for i in 0..LAYOUTS.len() {
            let mut d = Guide { layout: Some(i), style: Some(15), theme: Some(2), size: Some(64.0), ..Guide::default() };
            d.toggle("genie", &c);
            let preview = d.preview(&c);
            assert_eq!(old, c);
            let mut live = c.clone();
            live.sets.push(("test".into(), "title".into(), "changed".into()));
            d.apply_to(&mut live);
            assert_eq!(preview, live.o);
            assert_eq!(live.hide_taskbar, i != SYSTEM);
            assert_eq!(live.pins, c.pins);
            assert_eq!(live.sets.len(), 1);
            assert_eq!(live.apps_key(), "ctrl+g");
            assert!(!live.admin && !live.own_toasts);
        }
    }

    #[test]
    fn replay_and_reverted_toggles_are_no_ops() {
        let c = Config::parse("bar=0\nhide_taskbar=0\nadmin=0\nhotkey=alt+space|:apps\n");
        let mut d = Guide::default();
        for k in ["win", "admin", "hide_taskbar"] { d.toggle(k, &c); d.toggle(k, &c); }
        let mut live = c.clone();
        d.apply_to(&mut live);
        assert_eq!(live, c);
        d.toggle("win", &live);
        d.apply_to(&mut live);
        assert_eq!(live.apps_key(), "win");
    }

    #[test]
    fn reset_changes_one_preference() {
        let mut o = Opts { icon: 68.0, magnify: false, theme: 2, ..Opts::default() };
        reset(&mut o, "icon");
        assert_eq!(o.icon, Opts::default().icon);
        assert!(!o.magnify && o.theme == 2);
        reset(&mut o, "theme");
        reset(&mut o, "magnify");
        assert_eq!(o, Opts::default());
    }

    #[test]
    fn keyboard_navigation_stops_before_applying() {
        let d = Guide { step: LAST, ..Guide::default() };
        assert!(d.key(VK_RIGHT).is_none());
        assert!(matches!(d.key(VK_ESCAPE), Some(Action::Skip)));
        assert!(matches!(d.key(VK_RETURN), Some(Action::Finish(false))));
    }
}
