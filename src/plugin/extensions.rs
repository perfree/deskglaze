//! Public declarations shared by INI, external scripts and QuickJS.
use super::{Host, Line, Place, Plugin, hex};
use serde_json::Value;
use std::sync::Arc;
pub const PROVIDER: &str = ":provider";
pub fn key(s: &str) -> bool {
    !s.is_empty() && s.len() <= 48 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub shell: Shell,
    pub layers: Vec<Visual>,
    pub transition: Option<Transition>,
    pub opacity: Option<f32>,
    pub blend: bool,
    pub body_height: Option<f32>,
    pub status: String,
    pub body: Vec<crate::canvas::Op>,
    pub controls: Vec<Region>,
    pub rev: u64,
    pub bg: Option<u32>,
    pub radius: Option<f32>,
    pub draw: Vec<crate::canvas::Op>,
    pub compact: Vec<crate::canvas::Op>,
    pub header: Vec<crate::canvas::Op>,
    pub buttons: Vec<([f32;4],String)>,
}
mod motion;
pub use motion::*;
mod shell;
pub use shell::*;

/// Body hit regions are resolved by the host only for the active page.
/// Plugins cannot target another plugin or inject a window handle or a path.
#[derive(Clone, Debug)]
pub struct Region {
    pub rect: [f32;4],
    pub bind: String,
    pub act: String,
}

fn controls(v: &Value) -> Vec<Region> {
    v.as_array().into_iter().flatten().take(64).filter_map(|b| {
        let rect=shell::rect(b)?;
        let bind=text(&b["bind"]);
        let act=text(&b["act"]);
        if key(&bind)==key(&act) || (!bind.is_empty() && !act.is_empty()) {return None;}
        Some(Region{rect,bind,act})
    }).collect()
}
fn ops(v: &Value) -> Vec<crate::canvas::Op> {
    let Some(a) = v.as_array() else {return vec![]};
    crate::canvas::parse(&a.iter().take(128).filter_map(Value::as_str).collect::<Vec<_>>().join(";"))
}
fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(80).collect()
}
impl Frame {
    fn read(v: &Value) -> Option<Self> {
        Some(Self {
            rev: v.get("rev")?.as_u64()?,
            shell: Shell::read(v),
            layers: Visual::list(&v["layers"],8),
            transition: Transition::read(&v["transition"]),
            opacity: v["opacity"].as_f64().map(|x| x.clamp(0.,1.) as f32),
            blend: v["blend"]==true,
            bg: hex(&text(&v["bg"])),
            radius: v["radius"].as_f64().map(|r| r.clamp(2., 48.) as f32),
            draw: ops(&v["draw"]),
            body: ops(&v["body"]),
            status: text(&v["status"]).chars().take(12).collect(),
            body_height: v["bodyHeight"].as_f64().map(|h| h.clamp(36.,420.) as f32),
            controls: controls(&v["controls"]),
            compact: ops(&v["compact"]),
            header: ops(&v["header"]),
            buttons: v["buttons"].as_array().into_iter().flatten().take(16).filter_map(|b| {
                let val=|k:&str|b[k].as_f64().map(|f|f.clamp(0.,1024.) as f32);
                let act=b["act"].as_str().filter(|a|key(a))?;
                Some(([val("x")?,val("y")?,val("w")?,val("h")?],act.into()))
            }).collect(),
        })
    }
}

/// Only a provider needs drawing state and the native island's options.
#[derive(Clone, Debug, Default)]
pub struct IslandProvider {
    features: Vec<String>,
    options: Vec<(String, String)>,
    pub frame: Option<Arc<Frame>>,
}
impl IslandProvider {
    pub fn enabled(&self, key: &str) -> bool {
        self.features.iter().any(|s| s == key)
    }
    pub fn option(&self, key: &str) -> Option<&str> {
        self.options.iter().find(|o| o.0 == key).map(|o| o.1.as_str())
    }
    pub fn legacy() -> Box<Self> {
        Box::new(Self { features: vec!["volume".into(), "power".into(), "hist".into()], ..Self::default() })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Extensions {
    pub island: Option<Box<IslandProvider>>,
    pub background: bool,
    pub commands: Vec<(String,String)>,
    dynamic: Vec<(String,String)>,
    pub isolated: bool,
    pub stats: String,
    budget: Option<(std::time::Instant, usize)>,
    pub dock: Option<String>,
    pub hide_bar:bool,
    pub hide_dock:bool,
    surfaces:Vec<(String,String)>,
    pub dock_line: Option<Line>,
    pub dock_sub: String,
    pub diagnostics: Vec<String>,
    pub instances: Vec<String>,
}
impl Extensions {
    pub fn allow_request(&mut self)->bool {
        let now=std::time::Instant::now();
        let (start,n)=self.budget.get_or_insert((now,0));
        if start.elapsed().as_secs()>=1 { *start=now; *n=0; }
        *n+=1;
        *n<=64
    }
    pub fn surface(&self,kind:&str)->bool {self.surfaces.iter().any(|s|s.0==kind)}
    pub fn read(&mut self,k: &str,v: &str) -> bool {
        match k {
            "flash_" | "opt_" => (),
            _ if k.starts_with("flash_") => {
                if let Some(island) = &mut self.island {
                    island.features.retain(|s| s != &k[6..]);
                    if v == "1" { island.features.push(k[6..].into()); }
                }
            }
            _ if k.starts_with("opt_") => {
                if let Some(island) = &mut self.island { island.options.push((k[4..].into(), v.into())); }
            }
            "background" => self.background = v == "1",
            "isolate" => self.isolated = v=="1",
            "command" => {
                if let Some((id,title)) = v.split_once('|').map(|(a,b)|(a.trim(),b.trim())) {
                    if key(id) && !title.is_empty() && self.commands.len()<32 && !self.commands.iter().any(|x| x.0==id) {
                        self.commands.push((id.into(),title.chars().take(60).collect()));
                        return true;
                    }
                }
                self.diagnostics.push(format!("command: {v}"));
            }
            "instance" if key(v) && self.instances.len()<16 && !self.instances.iter().any(|x|x==v) => self.instances.push(v.into()),
            "contribute" => match v.split_once(':') {
                Some((kind @ ("bar"|"control"|"island"|"layer"|"dock"),id)) if key(id) && !self.surface(kind) => {
                    self.surfaces.push((kind.into(),id.into()));
                    if kind=="dock" {self.dock=Some(id.into());}
                }
                _ => self.diagnostics.push(format!("contribute: {v}")),
            },
            _ => return false
        }
        true
    }
    pub fn commands(&self) -> impl Iterator<Item=&(String,String)> {
        self.commands.iter().chain(self.dynamic.iter().filter(|x|!self.commands.iter().any(|d|d.0==x.0)))
    }
    pub fn clear_frame(&mut self) {
        if let Some(island) = &mut self.island { island.frame = None; }
    }
    pub fn frame(&self) -> Option<&Arc<Frame>> { self.island.as_ref()?.frame.as_ref() }
    pub fn clear_live(&mut self) {
        self.dynamic.clear(); self.stats.clear();
        self.clear_frame();
        self.dock_line = None;
        self.dock_sub.clear();
    }
    pub fn keep(&mut self, old: &mut Self) {
        self.dynamic=std::mem::take(&mut old.dynamic); self.stats=std::mem::take(&mut old.stats);
        if let (Some(next), Some(prev)) = (&mut self.island, &mut old.island) {
            next.frame = prev.frame.take();
        }
        if self.dock == old.dock {
            self.dock_line = old.dock_line.take();
            self.dock_sub = std::mem::take(&mut old.dock_sub);
        }
    }
    pub fn apply(&mut self,extra: Option<Value>) {
        let Some(v) = extra else {return};
        if let Some(commands)=v["commands"].as_object() {
            self.dynamic=commands.iter().filter(|(k,_)|key(k)).take(32).map(|(k,t)|(k.clone(),text(t))).filter(|(_,t)|!t.is_empty()).collect();
        }
        if let (Some(island),Some(frame)) = (&mut self.island,v.get("frame")) { island.frame = Frame::read(frame).map(Arc::new); }
        if let Some(k) = &self.dock {
            let d = &v["dock"][k.as_str()];
            self.dock_sub = text(&d["sub"]);
            self.dock_line = d.as_object().map(|_| Line {
                text:text(&d["text"]), icon:hex(&text(&d["icon"])).unwrap_or(0),
                color:hex(&text(&d["color"])), value:d["value"].as_u64().map(|n| n.min(100) as u8),
                act:text(&d["act"]), ..Default::default()
            });
        }
    }
}

impl Host {
    pub fn replacement(&self,c:&crate::config::Config,m:&str) -> Option<usize> {
        c.plugins.iter().find_map(|id| self.list.iter().position(|p|
            p.id == *id && p.place==Place::Bar && !p.too_new() && !c.alone(id) && p.visible()
            && p.replaces.iter().find(|r| c.in_zones(r)).is_some_and(|r|r==m)))
    }
}
impl Plugin {
    pub fn is_provider(&self) -> bool { self.ext.island.is_some() }
    pub fn active_for(&self, provider: Option<&str>) -> bool {
        self.on && (!self.is_provider() || provider == Some(self.id.as_str()))
    }
    pub fn has_dock(&self) -> bool {
        self.place == Place::Dock || self.ext.dock.is_some() && !self.ext.hide_dock && !self.too_new() && !self.is_slot()
    }
}
