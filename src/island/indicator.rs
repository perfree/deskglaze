//! 全屏会暂停插件。细线的尺寸、颜色和命中区域由宿主统一计算。
use super::*;

pub(super) struct Indicator {
    pub width: f32,
    pub stroke: f32,
    pub opacity: Option<f32>,
    pub color: Option<C>,
}

fn number(s: &str, min: f32, max: f32) -> Option<f32> {
    s.trim().parse::<f32>().ok().filter(|n| n.is_finite()).map(|n| n.clamp(min, max))
}

impl Indicator {
    fn read<'a>(option: impl Fn(&str) -> &'a str, accent: C, tone: impl FnOnce() -> Option<u32>) -> Self {
        let color = match option("line_style") {
            "black" => Some(rgba(0, 1.)),
            "gray" => Some(rgba(0xBDC3CE, 1.)),
            "glass" => Some(rgba(0x16161A, 0.55)),
            "accent" => Some(accent),
            "cover" => Some(tone().filter(|t| *t != 0).map_or(accent, |t| rgba(t, 1.))),
            _ => None,
        };
        Self {
            width: number(option("line_width"), 32., 480.).unwrap_or(100.),
            stroke: number(option("line_height"), 1., 12.).unwrap_or(2.4),
            opacity: number(option("line_alpha").trim().trim_end_matches('%'), 0., 100.).map(|n| n / 100.),
            color,
        }
    }

    pub fn size(&self) -> (f32, f32) { (self.width + 20., (self.stroke + 3.).max(6.)) }

    pub fn ink(&self, fallback: C) -> C {
        let c = self.color.unwrap_or(fallback);
        C { a: self.opacity.unwrap_or(c.a), ..c }
    }
}

impl App {
    pub(super) fn indicator(&self) -> Indicator {
        Indicator::read(|key| self.isle_option(key), self.accent_fg(), || {
            self.plugins.isle().filter(|p| p.may("media"))?;
            media::get(|n| n.tone)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_transparency_are_bounded_even_in_edited_manifests() {
        let accent = rgba(0x336699, 1.);
        let default = Indicator::read(|_| "", accent, || panic!());
        assert_eq!(default.size(), (120., 6.));
        assert_eq!(default.ink(accent), accent);
        let gray = Indicator::read(|k| if k == "line_style" { "gray" } else { "" }, accent, || panic!());
        assert_eq!(gray.ink(accent), rgba(0xBDC3CE, 1.));
        let bar = Indicator::read(|k| match k {
            "line_width" => "9999", "line_height" => "12", "line_style" => "black",
            "line_alpha" => "35", _ => ""
        }, accent, || panic!());
        assert_eq!(bar.size(), (500., 15.));
        assert_eq!(bar.ink(accent), rgba(0, 0.35));
        let glass = Indicator::read(|k| if k == "line_style" { "glass" } else { "NaN" }, accent, || panic!());
        assert_eq!(glass.ink(accent).a, 0.55);
        assert_eq!(glass.size(), default.size());
        let cover = |tone| Indicator::read(|k| if k == "line_style" { "cover" } else { "" }, accent, || tone);
        assert_eq!(cover(None).ink(accent), accent);
        assert_eq!(cover(Some(0x345678)).ink(accent), rgba(0x345678, 1.));
    }
}
