//! Presentation returned by the selected provider. No native handles or file paths.
use super::{controls, key, ops, text, Region, Resource, Value, Visual};
use crate::canvas::Op;

#[derive(Clone, Debug, Default)]
pub struct Shell {
    pub sensor: Vec<Op>,
    pub nav: Vec<Op>,
    pub hits: Vec<Region>,
    pub labels: Vec<String>,
    pub context: Vec<Entry>,
    pub parts: Vec<Part>,
    pub dots: Vec<Part>,
    pub logos: Vec<(usize, [f32; 4])>,
    pub alert: Option<Alert>,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub when: String,
    pub text: String,
    pub bind: String,
    pub act: String,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub draw: Vec<Op>,
    pub layers: Vec<Visual>,
}

#[derive(Clone, Debug)]
pub struct Alert {
    pub draw: Vec<Op>,
    pub icon: [f32; 4],
    pub title: [f32; 4],
    pub sub: Option<[f32; 4]>,
}

pub(super) fn rect(b: &Value) -> Option<[f32; 4]> {
    let val = |k: &str| b[k].as_f64().map(|f| f.clamp(0., 1024.) as f32);
    let (w, h) = (val("w")?, val("h")?);
    if w <= 0. || h <= 0. {
        return None;
    }
    Some([val("x")?, val("y")?, w, h])
}
fn parts(v: &Value, n: usize) -> Vec<Part> {
    v.as_array()
        .into_iter()
        .flatten()
        .take(n)
        .map(|p| Part {
            draw: ops(&p["draw"]).into_iter().take(32).collect(),
            layers: if p.get("layers").is_some() {
                Visual::list(&p["layers"], 4)
            } else {
                // Chrome v1 shorthand is normalized once at the protocol boundary.
                let mut layers = Vec::new();
                if let Some(q) = rect(&p["cover"]) {
                    let mut l = Visual::native(Resource::Artwork, q);
                    l.radius = q[2] / 4.;
                    layers.push(l);
                }
                if let Some(q) = rect(&p["meter"]) {
                    layers.push(Visual::native(Resource::Meter, q));
                }
                layers
            },
        })
        .collect()
}
impl Shell {
    pub(super) fn read(v: &Value) -> Self {
        let alert = &v["alert"];
        Self {
            sensor: ops(&v["sensor"]).into_iter().take(16).collect(),
            nav: ops(&v["nav"]),
            hits: controls(&v["navHits"]),
            labels: v["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .take(128)
                .map(text)
                .collect(),
            parts: parts(&v["parts"], 4),
            dots: parts(&v["dots"], 2),
            logos: v["logos"]
                .as_array()
                .into_iter()
                .flatten()
                .take(6)
                .filter_map(|l| {
                    let i = l["index"].as_u64().filter(|i| *i < 6)?;
                    Some((i as usize, rect(l)?))
                })
                .collect(),
            alert: rect(&alert["icon"])
                .zip(rect(&alert["title"]))
                .map(|(icon, title)| Alert {
                    draw: ops(&alert["draw"]),
                    icon,
                    title,
                    sub: rect(&alert["sub"]),
                }),
            context: v["context"]
                .as_array()
                .into_iter()
                .flatten()
                .take(32)
                .filter_map(|e| {
                    let (bind, act) = (text(&e["bind"]), text(&e["act"]));
                    if !(key(&bind) && act.is_empty() || key(&act) && bind.is_empty()) {
                        return None;
                    }
                    Some(Entry {
                        bind,
                        act,
                        text: text(&e["text"]),
                        when: text(&e["when"]),
                    })
                })
                .collect(),
        }
    }
}

#[test]
fn bounds_and_invalid_targets() {
    let r = serde_json::json!({"x":0,"y":2,"w":34,"h":34,"index":5,"bind":"page.0"});
    let s = Shell::read(&serde_json::json!({
        "navHits":[r,{"x":0,"y":2,"w":34,"h":34,"bind":"keep","act":"click"}],
        "context":[{"bind":"publisher"},{"act":"../bad"},{"bind":"provider","act":"bad"}],
        "logos":[r,{"x":0,"y":2,"w":34,"h":34,"index":6}],
        "parts":vec![r.clone();10],"dots":vec![r.clone();10]
    }));
    assert_eq!(
        (
            s.hits.len(),
            s.context.len(),
            s.logos.len(),
            s.parts.len(),
            s.dots.len()
        ),
        (1, 1, 1, 4, 2)
    );
}
