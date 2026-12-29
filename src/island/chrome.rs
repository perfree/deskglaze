//! Translate between public presentation slots and host-owned activities.
use super::*;
use serde_json::{json, Value};

impl A {
    pub(super) fn kind(self) -> &'static str {
        match self {
            A::Tools => "home",
            A::Timer => "timer",
            A::Watch => "watch",
            A::Music(_) => "media",
            A::Job(_) | A::Past => "jobs",
            A::Sound => "audio",
            A::Clips => "clipboard",
            A::Shelf => "files",
            A::Drop => "drop",
            A::Privacy => "devices",
            A::Notes => "notifications",
            A::Plug(_) => "activity",
        }
    }
}

impl App {
    fn slot(&self, owner: &plugin::Plugin, a: A, w: f32, h: f32) -> Value {
        let s = &self.isle;
        let mut v = match a {
            A::Plug(k) | A::Music(k) if matches!(a, A::Plug(_)) || owner.may("media") => {
                let p = &self.plugins.list[k];
                let b = p.isle_bar();
                json!({"id":p.id,"text":b.text,"icon":format!("{:X}",b.icon),"color":b.color.map(|c|format!("#{c:06X}")),
                    "value":b.value,"canvas":!p.isle_draw().is_empty(),"cover":p.cover,"meter":p.anim})
            }
            A::Timer => {
                json!({"left":s.left().unwrap_or_default().ceil(),"total":s.timer.map(|t|t.1)})
            }
            A::Watch => json!({"elapsed":s.passed().unwrap_or_default().floor()}),
            A::Job(k) if owner.may("window") => {
                let j = &s.jobs[k];
                json!({"text":j.name,"progress":j.pct,"state":j.state})
            }
            A::Shelf if owner.may("files") => json!({"count":s.shelf.len()}),
            A::Privacy if owner.may("devices") => {
                json!({"text":s.cam.as_ref().or(s.mic.as_ref()),"camera":s.cam.is_some()})
            }
            _ => json!({}),
        };
        if matches!(a, A::Music(_)) && owner.may("media") {
            media::get(|n| {
                v["title"] = json!(n.title.chars().take(120).collect::<String>());
                v["lyric"] = json!(n
                    .lyric()
                    .0
                    .map(|text| text.chars().take(120).collect::<String>()));
            });
        }
        v["kind"] = json!(a.kind());
        v["w"] = json!(w);
        v["h"] = json!(h);
        v
    }

    pub(super) fn project_shell(&self, v: &mut Value, owner: &plugin::Plugin, a: A, open: bool) {
        if !open && self.isle_line() {
            v["sensor"] = json!({"w":LINE_BOX.0,"h":LINE_BOX.1});
        }
        v["chrome"] = json!(1);
        v["kept"] = json!(self.isle.keep);
        if let Some(i) = &self.island {
            if let Some((f, _)) = if open { &i.tip } else { &i.flash } {
                // Alert strings, launch targets and identity stay native.
                let (kind, level, sub) = match f {
                    Flash::Msg(_, _, _, s, _) => ("message", None, !s.is_empty()),
                    Flash::Volume(n, m) if owner.may("audio") => {
                        ("volume", Some(if *m { 0. } else { *n }), false)
                    }
                    Flash::Power(n, _) => ("power", Some(*n as f32 / 100.), false),
                    _ => ("message", None, false),
                };
                v["alert"] = json!({"kind":kind,"level":level,"sub":sub,"tip":open,"h":TIP-8.});
            }
        }
        if open {
            let pages=self.pages().into_iter().enumerate().map(|(index,item)|{
                let mut b=json!({"index":index,"kind":item.kind(),"selected":item==a,
                    "active":self.act_key(item).is_some() && (item!=A::Shelf || !self.isle.shelf.is_empty())});
                if let A::Plug(k)=item {
                    let p=&self.plugins.list[k];
                    b["id"]=json!(p.id);
                    b["name"]=json!(p.name);
                    b["icon"]=json!(format!("{:X}",p.isle_bar().icon));
                    b["panel"]=json!(!p.panel.is_empty() && p.isle_bare());
                }
                b
            }).collect::<Vec<_>>();
            v["pages"] = json!(pages);
        } else {
            let side = self.isle_side();
            let h = self.isle_h();
            let parts = if side.is_empty() {
                vec![self.slot(owner, a, self.isle_item_w(a), h)]
            } else {
                side.iter()
                    .map(|&(a, w)| self.slot(owner, a, w, h))
                    .collect()
            };
            v["parts"] = Value::Array(parts);
            v["dots"] = Value::Array(
                self.isle_dots(&side)
                    .into_iter()
                    .map(|a| self.slot(owner, a, 24., 24.))
                    .collect(),
            );
        }
    }

    pub(super) fn browse_island(&mut self) {
        let frame = self
            .plugins
            .island_frame()
            .filter(|f| f.rev == self.plugins.island_rev);
        let current = self.stage().0;
        let m = self
            .pages()
            .into_iter()
            .enumerate()
            .map(|(n, a)| {
                let label = match a {
                    A::Plug(k) => self.plugins.list[k].name.as_str(),
                    _ => frame
                        .and_then(|f| f.shell.labels.get(n))
                        .map(String::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or(a.kind()),
                };
                popup::mi(label, Act::Isle(Do::Page(a))).check(a == current)
            })
            .collect();
        self.island_popup(m);
    }
    pub(super) fn island_popup(&mut self, m: Vec<popup::Mi>) {
        let x = (self.screen.right - self.screen.left) as f32 / self.scale / 2. - 100.;
        let at = if self.cfg.low() {
            popup::At::Point(x, 44.)
        } else {
            popup::At::Below(x)
        };
        self.toggle(popup::Kind::Menu(m), at);
    }

    fn hush_target(&self, a: A) -> Option<Act> {
        match a {
            A::Music(_) => media::get(|n| n.app.clone())
                .filter(|a| !a.is_empty())
                .map(|app| {
                    let name: String = self
                        .wins
                        .iter()
                        .find(|w| same_app(&app, &w.exe, &w.aumid))
                        .map(|w| self.name_of(w))
                        .unwrap_or_else(|| {
                            app.split(['!', '_'])
                                .next()
                                .unwrap_or("")
                                .trim_end_matches(".exe")
                                .into()
                        });
                    Act::IsleHush(false, app, name)
                }),
            A::Job(k) => self.isle.jobs.get(k).and_then(|j| {
                self.wins.iter().find(|w| w.hwnd == j.win).map(|w| {
                    let app = w.exe.rsplit(['\\', '/']).next().unwrap_or("").to_string();
                    Act::IsleHush(true, app, j.name.clone())
                })
            }),
            _ => None,
        }
    }
    pub fn isle_menu(&self, a: A) -> Option<Vec<popup::Mi>> {
        let owner = self.plugins.isle()?;
        let k = self.plugins.list.iter().position(|p| p.id == owner.id)?;
        let publisher = match a {
            A::Plug(i) => Some(i),
            _ => None,
        };
        let mut m = vec![];
        let (mut sep, mut included, mut provider) = (false, false, false);
        let frame = self
            .plugins
            .island_frame()
            .filter(|f| f.rev == self.plugins.island_rev);
        for e in frame.into_iter().flat_map(|f| &f.shell.context) {
            match e.when.as_str() {
                "" | "any" => {}
                "publisher" if publisher.is_some() => {}
                "system" if publisher.is_none() => {}
                kind if kind == a.kind() => {}
                _ => continue,
            }
            let mut items = match e.bind.as_str() {
                "sep" => {
                    sep = true;
                    continue;
                }
                "provider" if !provider => {
                    provider = true;
                    self.plugin_menu(k)
                }
                "publisher" if !included && publisher.is_some() => {
                    included = true;
                    self.plugin_menu(publisher?)
                }
                _ if e.text.is_empty() => continue,
                bind => {
                    let mut check = false;
                    let action = match bind {
                        "" => Act::PlugAct(owner.id.clone(), e.act.clone()),
                        "prefs" => Act::Isle(Do::Prefs),
                        "keep" => {
                            check = self.isle.keep;
                            Act::Isle(Do::Keep)
                        }
                        "pages" => Act::Isle(Do::Browse),
                        "lead" if self.act_key(a).is_some() => {
                            check = self.isle.lead == self.act_key(a);
                            Act::Isle(Do::Lead(a))
                        }
                        "leave" if publisher.is_some() => {
                            let p = self.plugins.list.get(publisher?)?;
                            if p.place == plugin::Place::Island {
                                continue;
                            }
                            Act::IsleAllow(p.id.clone())
                        }
                        "hush"
                            if matches!(a,A::Music(_) if owner.may("media"))
                                || matches!(a,A::Job(_) if owner.may("window")) =>
                        {
                            let Some(action) = self.hush_target(a) else {
                                continue;
                            };
                            action
                        }
                        _ => continue,
                    };
                    vec![popup::mi(&e.text, action).check(check)]
                }
            };
            if sep && !m.is_empty() && !items.is_empty() {
                m.push(popup::sep())
            }
            sep = false;
            m.append(&mut items);
        }
        if let Some(i) = publisher.filter(|_| !included) {
            if !m.is_empty() {
                m.push(popup::sep())
            }
            m.extend(self.plugin_menu(i));
        }
        if m.is_empty() {
            m = self.plugin_menu(k)
        }
        Some(m)
    }
}

pub(super) fn region(r: R, [x, y, w, h]: [f32; 4], k: f32) -> Option<R> {
    let (w, h) = ((w * k).min(r.w - x * k), (h * k).min(r.h - y * k));
    (w > 0. && h > 0.).then(|| R::new(r.x + x * k, r.y + y * k, w, h))
}

pub(super) struct Logo {
    image: Option<(ID2D1Bitmap, f32)>,
    icon: u32,
}
impl App {
    pub(super) fn island_logo(&self, n: &notify::Note) -> Logo {
        // Identify the originating app even when a chat supplies an avatar.
        let image = self.note_pic(n).map(|b| (b, 0.)).or_else(|| {
            self.icons
                .note(n.id)
                .map(|(b, round)| (b, if round { 0.5 } else { 0.23 }))
        });
        Logo {
            image,
            icon: self.note_icon(n),
        }
    }
    pub(super) fn alert_logo(&self) -> Option<Logo> {
        let i = self.island.as_ref()?;
        let Flash::Msg(_, _, _, _, Some(Act::NoteOpen(id, app))) =
            &i.flash.as_ref().or(i.tip.as_ref())?.0
        else {
            return None;
        };
        Some(self.island_logo(&notify::Note {
            id: *id,
            aumid: app.clone(),
            app: notify::shown_app(*id),
            title: String::new(),
            body: String::new(),
            time: 0,
        }))
    }
}
impl Logo {
    pub(super) fn draw(&self, g: &Gfx, q: R) {
        match &self.image {
            Some((b, r)) if *r > 0. => g.image_round(b, q, q.w * r),
            Some((b, _)) => g.image(b, q, 1.),
            None => glyph(g, q, self.icon, 0x317EEA),
        }
    }
}
fn glyph(g: &Gfx, q: R, icon: u32, c: u32) {
    g.fill(q, q.w * 0.27, rgba(c, 0.82));
    g.glyph(icon, q, q.w.min(q.h) * 0.54, rgba(0xffffff, 1.));
}

impl Flash {
    pub(super) fn paint(
        &self,
        g: &Gfx,
        r: R,
        s: f32,
        layout: Option<&plugin::Alert>,
        logo: Option<&Logo>,
    ) -> bool {
        let (ic, c, t, sub, go) = match self {
            Self::Msg(ic, c, t, sub, go) => (
                *ic,
                *c,
                std::borrow::Cow::Borrowed(t.as_str()),
                sub.as_str(),
                go.is_some(),
            ),
            Self::Power(n, ac) => (
                if *ac { 0xE945 } else { 0xE83F },
                GREEN,
                format!("{n}%").into(),
                "",
                false,
            ),
            Self::Volume(v, m) => (
                bar::vol_glyph(Some((*v, *m))),
                0x3983CE,
                if *m {
                    t!("island.mute").into()
                } else {
                    format!("{:.0}%", v * 100.).into()
                },
                "",
                false,
            ),
        };
        let size = (r.h - 6.).clamp(16., 30.);
        let icon = layout
            .and_then(|l| region(r, l.icon, 1.))
            .unwrap_or_else(|| R::new(r.x + 8., r.y + (r.h - size) / 2., size, size));
        if let Some(l) = layout {
            crate::canvas::draw(g, r, 1., s, &l.draw, |_, _| None);
        }
        if let Some(b) = logo {
            b.draw(g, icon)
        } else {
            glyph(g, icon, ic, c)
        }
        let title = layout
            .and_then(|l| region(r, l.title, 1.))
            .unwrap_or_else(|| R::new(r.x + 44., r.y, r.w - 54., r.h));
        g.text(&t, title, 12.5, true, Al::L, rgba(0xffffff, 1.));
        if let Some(q) = layout.and_then(|l| l.sub).and_then(|q| region(r, q, 1.)) {
            g.text(sub, q, 11.5, false, Al::L, rgba(0xffffff, 0.7));
        }
        go
    }
}

pub(super) fn nav_action(bind: &str, pages: &[A], panel: Option<usize>) -> Option<Do> {
    Some(match bind {
        "keep" => Do::Keep,
        "prefs" => Do::Prefs,
        "panel" => Do::Panel(panel?),
        "pages" => Do::Browse,
        b => Do::Page(*pages.get(b.strip_prefix("page.")?.parse::<usize>().ok()?)?),
    })
}

#[test]
fn only_available_pages_and_panels() {
    let pages = [A::Tools, A::Plug(17)];
    assert_eq!(
        nav_action("page.1", &pages, None),
        Some(Do::Page(A::Plug(17)))
    );
    assert_eq!(nav_action("page.17", &pages, None), None);
    assert_eq!(nav_action("panel", &pages, None), None);
    assert_eq!(nav_action("panel", &pages, Some(17)), Some(Do::Panel(17)));
    assert_eq!(nav_action("file.0", &pages, None), None);
}

/// Native resources stay on the host. The same checks apply to static and shared layers.
#[derive(Default)]
pub(super) struct Resources {
    bitmap: Option<(u64, Option<ID2D1Bitmap>)>,
}

impl Resources {
    pub fn refresh(
        &mut self,
        g: &Gfx,
        owner: Option<&plugin::Plugin>,
        frame: Option<&plugin::Frame>,
    ) {
        let allow = owner.is_some_and(|p| p.may("media"))
            && frame.is_some_and(|f| {
                f.layers
                    .iter()
                    .chain(
                        f.shell
                            .parts
                            .iter()
                            .chain(&f.shell.dots)
                            .flat_map(|p| &p.layers),
                    )
                    .any(|v| v.source == plugin::Resource::Artwork)
            });
        if !allow
            || media::get(|n| {
                if self.bitmap.as_ref().map(|c| c.0) != Some(n.rev) {
                    self.bitmap =
                        Some((n.rev, n.cover.as_ref().and_then(|(k, px)| g.bitmap(*k, px))));
                }
            })
            .is_none()
        {
            self.bitmap = None;
        }
    }

    pub fn paint(
        &self,
        g: &Gfx,
        owner: &plugin::Plugin,
        a: A,
        visual: &plugin::Visual,
        q: R,
        radius: f32,
        scale: f32,
        logos: &[Logo],
        beats: impl Fn(&Gfx, R),
        pic: impl FnMut(&str, i32) -> Option<ID2D1Bitmap>,
    ) {
        use plugin::Resource::*;
        let radius = radius.min(q.w.min(q.h) / 2.);
        match visual.source {
            Artwork if matches!(a, A::Music(_)) && owner.may("media") => {
                if let Some(b) = self.bitmap.as_ref().and_then(|b| b.1.as_ref()) {
                    g.image_round(b, q, radius);
                    return;
                }
            }
            Words if matches!(a, A::Music(_)) && owner.may("media") => {
                media::get(|n| {
                    let Some((text, from, to, ratio)) = n.word_progress() else { return };
                    let width = |s: &str| g.width(s, 14., true);
                    let w = width(text);
                    let start = width(&text[..from]);
                    let end = width(&text[..to]);
                    let sung = start + (end - start) * ratio;
                    // 长句自动平移，让当前字保留在可见区内。
                    let x = if w <= q.w { (q.w - w) / 2. }
                        else { -(sung - q.w * 0.6).clamp(0., w - q.w) };
                    let line = R::new(q.x + x, q.y, w + 2., q.h);
                    g.clip(Some(q));
                    g.text(text, line, 14., true, Al::L, rgba(0xFFFFFF, 0.52));
                    if sung > 0. {
                        g.clip(Some(R::new(line.x, line.y, sung + if sung >= w { 2. } else { 0. }, q.h)));
                        g.text(text, line, 14., true, Al::L, rgba(0xFFFFFF, 1.));
                        g.clip(None);
                    }
                    g.clip(None);
                });
                return;
            }
            Meter if matches!(a, A::Music(_)) && owner.may("media") => return beats(g, q),
            Notification(n) if a == A::Notes && owner.may("notifications") => {
                if let Some(logo) = logos.get(n) {
                    return logo.draw(g, q);
                }
            }
            Canvas => (),
            _ => return,
        }
        if visual.draw.is_empty() {
            return;
        }
        let k = q.w.min(q.h) / visual.unit;
        // Fixed decode scale keeps the image cache stable throughout a resize.
        crate::canvas::draw(g, q, k, scale / k, &visual.draw, pic);
    }
}
