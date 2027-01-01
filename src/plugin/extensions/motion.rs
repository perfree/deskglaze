//! Optional, bounded presentation data. Layers never grant permissions or create hit regions.
use super::{key, ops, shell::rect, Value};
use crate::canvas::Op;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    Linear,
    Smooth,
    Out,
    Spring,
}
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub ms: f32,
    pub curve: Curve,
}
#[derive(Debug, Clone, Copy)]
pub struct Transition {
    pub open: Timing,
    pub close: Timing,
    pub resize: Timing,
    pub page: Timing,
    pub split: f32,
    pub lift: f32,
    pub blend: f32,
}
fn number(v: &Value, default: f32, min: f32, max: f32) -> f32 {
    v.as_f64().map_or(default, |n| (n as f32).clamp(min, max))
}
impl Transition {
    pub(super) fn read(v: &Value) -> Option<Self> {
        v.as_object()?;
        let timing = |name: &str, ms| {
            let t = &v[name];
            Timing {
                ms: number(&t["ms"], ms, 0., 1200.),
                curve: match t["curve"].as_str() {
                    Some("smooth") => Curve::Smooth,
                    Some("linear") => Curve::Linear,
                    Some("spring") => Curve::Spring,
                    _ => Curve::Out,
                },
            }
        };
        Some(Self {
            open: timing("open", 260.),
            close: timing("close", 220.),
            resize: timing("resize", 200.),
            page: timing("page", 160.),
            split: number(&v["split"], 0.4, 0.1, 0.9),
            lift: number(&v["lift"], 0., -96., 96.),
            blend: number(&v["blend"], 0.4, 0.05, 1.),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Resource {
    Canvas,
    Artwork,
    MediaSource,
    Meter,
    Words,
    Volume,
    VolumePercent,
    Notification(usize),
    Clipboard(usize),
}

#[derive(Debug, Clone)]
pub struct Visual {
    pub id: String,
    pub source: Resource,
    pub color: Option<u32>,
    pub rect: [f32; 4],
    pub radius: f32,
    pub follow: bool,
    pub draw: Vec<Op>,
    pub unit: f32,
}

impl Visual {
    pub fn native(source: Resource, rect: [f32; 4]) -> Self {
        Self {
            source,
            color: None,
            rect,
            id: String::new(),
            radius: 0.,
            follow: false,
            draw: vec![],
            unit: 24.,
        }
    }
    fn read(v: &Value) -> Option<Self> {
        let source = match v.get("source").map(Value::as_str) {
            None | Some(Some("canvas")) => Resource::Canvas,
            Some(Some("media.art")) => Resource::Artwork,
            Some(Some("media.source")) => Resource::MediaSource,
            Some(Some("media.meter")) => Resource::Meter,
            Some(Some("media.words")) => Resource::Words,
            Some(Some("audio.volume")) => Resource::Volume,
            Some(Some("audio.percent")) => Resource::VolumePercent,
            Some(Some(s)) if s.starts_with("clipboard.") => Resource::Clipboard(
                s.strip_prefix("clipboard.")?
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n < 6)?,
            ),
            Some(Some(s)) => Resource::Notification(
                s.strip_prefix("notification.")?
                    .parse::<usize>()
                    .ok()
                    .filter(|&n| n < 6)?,
            ),
            _ => return None,
        };
        let mut layer = Self::native(source, rect(v)?);
        if let Some(id) = v.get("id") {
            let id = id.as_str().filter(|s| key(s))?;
            layer.id = id.into();
        }
        layer.color = v["color"].as_str().and_then(crate::plugin::hex);
        layer.radius = number(&v["radius"], 0., 0., 512.);
        layer.follow = v["follow"] == true;
        layer.unit = number(&v["unit"], 24., 1., 1024.);
        layer.draw = ops(&v["draw"]).into_iter().take(16).collect();
        if source == Resource::Canvas && layer.draw.is_empty() {
            return None;
        }
        Some(layer)
    }
    pub(super) fn list(v: &Value, limit: usize) -> Vec<Self> {
        let mut out = Vec::new();
        for layer in v
            .as_array()
            .into_iter()
            .flatten()
            .take(limit)
            .filter_map(Self::read)
        {
            if layer.id.is_empty() || !out.iter().any(|l: &Self| l.id == layer.id) {
                out.push(layer);
            }
        }
        out
    }
}

#[test]
fn bound_untrusted_motion_and_reject_ambiguous_ids() {
    use serde_json::json;
    let t = Transition::read(&json!({"open":{"ms":-1},"close":{"ms":8000},"split":1,"lift":999}))
        .unwrap();
    assert_eq!(
        (t.open.ms, t.close.ms, t.split, t.lift),
        (0., 1200., 0.9, 96.)
    );
    let a = json!({"id":"a","source":"media.art","x":0,"y":2,"w":12,"h":12});
    let mut b = a.clone();
    b["source"] = json!("notification.6");
    b["id"] = json!("b");
    let mut c = b.clone();
    c["source"] = json!("../art.png");
    let mut d = a.clone();
    d["id"] = json!("invalid key");
    assert_eq!(Visual::list(&json!([a, a, b, c, d]), 8).len(), 1);
    let r = json!({"draw":["circle 6 6 5 #FFFFFF"],"x":0,"y":0,"w":12,"h":12});
    assert_eq!(Visual::list(&json!(vec![r; 20]), 8).len(), 8);
}
