//! Optional detail surface for island providers. The host owns native handles,
//! gestures and permissions. Only the selected page is projected into JS.
use super::*;
use plugin::Plugin;
use serde_json::{json, Value};

fn short(s: &str) -> String {
    s.chars().take(160).collect()
}

impl App {
    pub(super) fn provider_surface(&self, a: A, open: bool) -> Option<Value> {
        let p = self.plugins.isle()?;
        if self.isle_option("scene") != "1" || !p.may("island") || p.js.is_empty() {
            return None;
        }
        let s = &self.isle;
        let page = a.kind();
        let c = self.accent_fg();
        let rgb = |x: f32| (x * 255.0).round() as u8;
        let accent = format!("#{:02X}{:02X}{:02X}", rgb(c.r), rgb(c.g), rgb(c.b));
        let mut v = json!({"page":page,"top":HEAD,"idle":s.rest,"typography":true,"accent":accent});
        self.project_shell(&mut v, p, a, open);
        if self.isle_opt("context") == 1 {
            let ctx = &s.context;
            v["context"] = json!({
                "preview": self.island.as_ref().is_some_and(|i| i.peek),
                "maximized": ctx.maximized, "covered": ctx.covered,
                "app": p.may("window").then_some(&ctx.app),
                "passing": self.island.as_ref().is_some_and(|i| i.passing)
            });
        }
        v["motion"] = json!(1);
        v["header"] = json!(self.isle_opt("header").min(96));
        if matches!(a, A::Music(_)) && p.may("media") {
            if let Some(tone) = media::get(|n| n.tone).filter(|t| *t != 0) {
                v["tone"] = json!(format!("#{tone:06X}"));
            }
        }
        if !open {
            return Some(v);
        }
        if let Some((level, charging)) = self.st.battery {
            v["battery"] = json!({"level":level,"charging":charging});
        }
        let data=match a {
            A::Tools=>{
                let n=unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
                json!({"clock":crate::config::fmt_time("HH:mm",&n),"date":crate::config::fmt_time(t!("date.weekday"),&n),
                    "calendar":{"year":n.wYear,"month":n.wMonth,"day":n.wDay,"weekday":n.wDayOfWeek,"sundayFirst":self.cfg.week_sun},
                    "timers":self.cfg.isle_timers,"dnd":self.cfg.dnd,"dark":self.g.dark,
                    "muted":self.st.vol.filter(|_|p.may("audio")).map(|v|v.1),"minutes":if s.mins==0 {15}else{s.mins}})
            }
            A::Timer=>json!({"left":s.left().unwrap_or_default().ceil(),"total":s.timer.map(|t|t.1),
                "running":s.timer.is_some_and(|t|t.2.is_none()),"pending":s.ask}),
            A::Watch=>json!({"elapsed":s.passed().unwrap_or_default().floor(),"running":s.watch.is_some_and(|w|w.1.is_some())}),
            A::Music(_) if p.may("media")=>media::get(|n|{
                let (lines,i)=n.lines();
                let rows=self.isle_opt("lines").min(5) as usize;
                let start=i.unwrap_or_default().saturating_sub(rows/2);
                json!({"title":short(&n.title),"artist":short(&n.artist),"playing":n.playing,"seek":n.seek,"transport":n.controls,
                    "duration":n.dur,"position":n.position().floor(),"line":i.map(|j|j-start),
                    "wordLine":rows>0 && n.word_progress().is_some(),
                    "lyricsPending":if rows>0 && !n.video { Some(n.lyrics_pending) } else { None },
                    "lyrics":lines.iter().skip(start).take(rows).map(|l|short(&l.1)).collect::<Vec<_>>()})
            }).unwrap_or_default(),
            A::Job(_)|A::Past if p.may("window")=>{
                let (range,at,total)=smart::leaf(s.jobs.len()+s.past.len(),JOB_PAGE,s.leaf);
                let items=range.map(|k|if let Some(j)=s.jobs.get(k) {
                    json!({"index":k,"name":short(&j.name),"value":j.pct,"state":j.state})
                } else {
                    let j=&s.past[k-s.jobs.len()];
                    json!({"index":k-s.jobs.len(),"name":short(&j.0),"completed":true,"failed":j.3})
                }).collect::<Vec<_>>();
                json!({"items":items,"at":at,"total":total})
            }
            A::Sound if p.may("audio")=>json!({"volume":self.st.vol.map(|v|v.0),"muted":self.st.vol.map(|v|v.1),
                "items":s.outs.iter().take(6).map(|o|json!({"name":short(&o.1),"on":o.2})).collect::<Vec<_>>()}),
            A::Privacy if p.may("devices")=>json!({"mic":s.mic,"camera":s.cam,"muted":s.hush}),
            A::Clips if p.may("clipboard")=>{
                let (range,at,total)=smart::leaf(s.clips.len(),CLIP_PAGE,s.leaf);
                let smart=self.cfg.val(plugin::ISLE_PREFS,plugin::ISLE_SMART)!=Some("0");
                let items=range.filter_map(|k|s.clips.get(k).map(|c|json!({
                    "index":k,"text":short(&c.text),"pinned":c.pin,"transform":smart && c.kind!=Kind::Text
                }))).collect::<Vec<_>>();
                json!({"items":items,"at":at,"total":total})
            }
            A::Shelf if p.may("files")=>{
                let (range,at,total)=smart::leaf(s.shelf.len(),SHELF_PAGE,s.leaf);
                let items=range.filter_map(|i|s.shelf.len().checked_sub(i+1)).map(|k|{
                    let file=&s.shelf[k];
                    json!({"index":k,"name":short(&base_name(file)),"selected":s.pick.contains(file),"missing":s.gone.contains(file)})
                }).collect::<Vec<_>>();
                json!({"items":items,"at":at,"total":total,"undo":!s.undo.is_empty(),"count":self.isle_picked().len()})
            }
            A::Drop if p.may("files")=>json!({}),
            A::Notes if p.may("notifications")=>json!({"allowed":notify::allowed(),
                "items":s.notes.1.iter().take(6).map(|(n,b)| json!({"app":short(&n.app),"title":short(&n.title),
                    "lines":b.iter().map(|l|short(l)).collect::<Vec<_>>()})).collect::<Vec<_>>()}),
            _=>Value::Null
        };
        // Only the overview gets summaries. Never export names of files, clipboard
        // text, notification bodies or the native handles for other pages.
        if a == A::Tools && self.isle_opt("overview") == 1 {
            let (cpu, memory) = plugin::load();
            let mut overview = json!({"cpu":cpu,"memory":memory});
            if p.may("files") { overview["files"] = json!(s.shelf.len()); }
            if p.may("clipboard") && self.feat("hist") { overview["clipboard"] = json!(s.clips.len()); }
            if p.may("audio") { overview["volume"] = json!(self.st.vol.map(|(v,m)| if m {0.0} else {v})); }
            if p.may("window") { overview["jobs"] = json!(s.jobs.len()); }
            if p.may("media") && self.isle_hears() {
                overview["media"] = json!(media::get(|m| short(&m.title)));
            }
            if let Some(left) = s.left() { overview["timer"] = json!(left.ceil()); }
            if let Some(elapsed) = s.passed() { overview["watch"] = json!(elapsed.floor()); }
            v["overview"] = overview;
        }
        v["data"] = data;
        Some(v)
    }
}

impl Isle {
    /// A binding can only be invoked from a physical hit region, on its own
    /// page. References are indices into the host projection, never paths.
    pub(super) fn bind(
        &self,
        p: &Plugin,
        a: A,
        b: &str,
        acts: &mut Vec<(String, Act)>,
    ) -> Option<Do> {
        if !p.may("island")
            || p.js.is_empty()
            || p.ext.island.as_ref()?.option("scene") != Some("1")
        {
            return None;
        }
        let (key, k) = match b.split_once('.') {
            Some((key, id)) => (key, id.parse::<usize>().ok()?),
            None => (b, 0),
        };
        let s = self;
        Some(match (a, key) {
            (A::Tools, "quick")
                if k < 6 && (k != 1 || p.may("audio")) && (k < 3 || p.may("window")) =>
            {
                Do::Quick(k as u8)
            }
            (A::Tools, "timer") if (1..=86400).contains(&k) => Do::Timer(k as u32),
            (A::Tools, "minutes") if k < 2 => Do::Mins(k == 1),
            (A::Tools | A::Watch, "watch") => Do::Watch,
            (A::Watch, "stop") => Do::WatchStop,
            (A::Timer, "pause") => Do::Pause,
            (A::Timer, "stop") => Do::Stop,
            (A::Timer, "swap") => Do::Swap,
            (A::Timer, "keep") => Do::Nah,
            (A::Timer, "add") if (1..=86400).contains(&k) => Do::Add(k as u32),
            (A::Music(_), "player") if p.may("media") => Do::Player,
            (A::Music(_), "media") if k < 3 && p.may("media") => Do::Media(k as u8),
            (A::Music(_), "seek") if p.may("media") => Do::Seek,
            (A::Music(_) | A::Sound, "mute") if p.may("audio") => Do::Mute,
            (A::Sound, "volume") if p.may("audio") => Do::Vol,
            (A::Sound, "output") if p.may("audio") && k < s.outs.len() => Do::Out(k),
            (A::Job(_) | A::Past, "job") if p.may("window") => Do::Focus(s.jobs.get(k)?.win),
            (A::Job(_) | A::Past, "past") if p.may("window") && k < s.past.len() => Do::Past(k),
            (A::Shelf | A::Clips | A::Job(_) | A::Past, "leaf") if k < 2 => Do::Leaf(k == 1),
            (A::Shelf, "clear") if p.may("files") => Do::ClearFiles,
            (A::Shelf, "undo") if p.may("files") => Do::Unclear,
            (A::Shelf, "copy") if p.may("files") && p.may("clipboard") => Do::CopyFiles,
            (A::Shelf, _) if p.may("files") && k < s.shelf.len() => match key {
                "mark" => Do::Mark(k),
                "remove" => Do::Unfile(k),
                "file" => Do::File(k),
                _ => return None,
            },
            (A::Drop, "drop") if k < 2 && p.may("files") && (k == 0 || p.may("clipboard")) => {
                Do::Put(k == 1)
            }
            (A::Clips, "clear") if p.may("clipboard") => Do::ClearClips,
            (A::Clips, _) if p.may("clipboard") && k < s.clips.len() => match key {
                "copy" => Do::Clip(k),
                "pin" => Do::ClipPin(k),
                "remove" => Do::ClipDel(k),
                "transform" => Do::ClipDo(k),
                _ => return None,
            },
            (A::Notes, _) if p.may("notifications") => {
                let action = match key {
                    "ask" => Act::NoteAsk,
                    "note" => s.notes.1.get(k)?.0.act(),
                    _ => return None,
                };
                acts.push((String::new(), action));
                Do::El(acts.len() - 1)
            }
            (A::Privacy, "who") if k < 2 && p.may("devices") => Do::Who(k == 1),
            (A::Privacy, "mic") if p.may("devices") => Do::MicMute,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_are_page_and_permission_scoped() {
        let s = Isle::default();
        let mut acts = vec![];
        let plug = |perms: &str| {
            plugin::test_plugin(
                "host",
                &format!(
                    "api=10\nprovides=island-host\njs=main.js\nopt_scene=1\npermissions={perms}"
                ),
            )
        };
        let p = plug("island");
        assert_eq!(
            s.bind(&p, A::Tools, "timer.300", &mut acts),
            Some(Do::Timer(300))
        );
        assert!(s.bind(&p, A::Tools, "timer.86401", &mut acts).is_none());
        assert!(s.bind(&p, A::Sound, "timer.300", &mut acts).is_none());
        assert!(s.bind(&p, A::Sound, "volume", &mut acts).is_none());
        let p = plug("audio,island,files");
        assert_eq!(s.bind(&p, A::Sound, "volume", &mut acts), Some(Do::Vol));
        assert!(s.bind(&p, A::Shelf, "file.0", &mut acts).is_none());
        assert!(s.bind(&p, A::Shelf, "copy", &mut acts).is_none());
        assert!(s.bind(&p, A::Shelf, "file.C:\\test", &mut acts).is_none());
        assert!(acts.is_empty());
    }
}

/// Cache at most one immutable provider canvas for the duration of a transition.
/// Covers, pointer feedback, seek bars and all hit tests stay live.
pub(super) struct MotionLayer {
    key: (u64, usize, usize, u32, u32, u32, u32),
    image: Option<ID2D1Bitmap>,
}

impl MotionLayer {
    pub(super) fn prepare<'a>(
        cache: &'a mut Option<Self>,
        g: &Gfx,
        frame: Option<&plugin::Frame>,
        width: f32,
        height: f32,
        header: f32,
        scale: f32,
    ) -> Option<&'a ID2D1Bitmap> {
        let Some(f) = frame.filter(|f| f.body.len() + f.shell.nav.len() >= 12 && height > 0.)
        else {
            *cache = None;
            return None;
        };
        let key = (
            f.rev,
            f.body.as_ptr() as usize,
            f.shell.nav.as_ptr() as usize,
            header.to_bits(),
            width.to_bits(),
            height.to_bits(),
            scale.to_bits(),
        );
        if cache.as_ref().is_none_or(|c| c.key != key) {
            let external = f.body.iter().chain(&f.shell.nav).any(|op| {
                matches!(
                    op,
                    crate::canvas::Op::Img(..) | crate::canvas::Op::Sprite(..)
                )
            });
            let image = if external {
                None
            } else {
                g.raster((width, height + HEAD + header), scale, |g| {
                    crate::canvas::draw(
                        g,
                        R::new(0., 0., width, HEAD),
                        1.,
                        scale,
                        &f.shell.nav,
                        |_, _| None,
                    );
                    crate::canvas::draw(
                        g,
                        R::new(0., HEAD + header, width, height),
                        1.,
                        scale,
                        &f.body,
                        |_, _| None,
                    );
                })
            };
            *cache = Some(Self { key, image });
        }
        cache.as_ref()?.image.as_ref()
    }
}
