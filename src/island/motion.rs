//! Interpolate provider coordinates. There are no page names, permissions or actions here.
use super::{
    plugin::{Curve, Frame, Timing, Visual},
    R,
};

pub(super) struct Tween {
    from: (f32, f32),
    timing: Timing,
    elapsed: f32,
}

impl Tween {
    pub fn new(from: (f32, f32), timing: Timing) -> Self {
        Self {
            from,
            timing,
            elapsed: 0.,
        }
    }
    pub fn advance(&mut self, to: (f32, f32), dt: f32) -> (f32, f32) {
        self.elapsed += dt * 1000.;
        if self.elapsed >= self.timing.ms {
            return to;
        }
        let t = self.elapsed / self.timing.ms;
        let k = sample(self.timing.curve, t);
        let f = |x: f32, y: f32| (x + (y - x) * k).max(0.);
        (f(self.from.0, to.0), f(self.from.1, to.1))
    }
}

fn sample(curve: Curve, t: f32) -> f32 {
    let u = 1. - t;
    match curve {
        Curve::Linear => t,
        Curve::Smooth => smooth(t),
        Curve::Out => 1. - u.powi(3),
        Curve::Spring => 1. + u * u * (0.9 - 1.9 * u),
    }
}

pub(super) struct Fade<T> {
    key: Option<T>,
    start: Option<std::time::Instant>,
}
impl<T: PartialEq> Fade<T> {
    pub fn new() -> Self {
        Self {
            key: None,
            start: None,
        }
    }
    pub fn active(&self) -> bool {
        self.start.is_some()
    }
    pub fn update(&mut self, key: T, timing: Timing, still: bool) -> f32 {
        if self.key.as_ref() != Some(&key) {
            self.start = self.key.replace(key).map(|_| std::time::Instant::now());
        }
        let Some(start) = self.start else { return 1. };
        let elapsed = start.elapsed().as_secs_f32() * 1000. * crate::glide::speed();
        if still || elapsed >= timing.ms {
            self.start = None;
            return 1.;
        }
        0.35 + 0.65 * sample(timing.curve, elapsed / timing.ms).clamp(0., 1.)
    }
}

fn smooth(t: f32) -> f32 {
    t * t * (3. - 2. * t)
}

/// Resizing an open panel must never cross the threshold that swaps in the capsule.
pub(super) fn expansion(height: f32, compact: f32, full: f32, resizing_page: bool) -> f32 {
    if resizing_page {
        1.
    } else if full > compact {
        ((height - compact) / (full - compact)).clamp(0., 1.)
    } else {
        0.
    }
}

pub(super) fn opacity(p: f32, split: f32) -> f32 {
    smooth(if p < split {
        1. - p / split
    } else {
        (p - split) / (1. - split)
    })
}

/// Match only within a single provider and a single activity. No lookups in other publishers.
pub(super) struct Pair<'a> {
    pub small: &'a Visual,
    large: &'a Visual,
}
impl<'a> Pair<'a> {
    pub fn iter(
        small: Option<&'a Frame>,
        large: Option<&'a Frame>,
    ) -> impl Iterator<Item = Self> + Clone {
        small
            .into_iter()
            .flat_map(|f| f.layers.iter())
            .filter_map(move |a| {
                if a.id.is_empty() {
                    return None;
                }
                let b = large?
                    .layers
                    .iter()
                    .find(|b| a.id == b.id && a.source == b.source)?;
                Some(Self { small: a, large: b })
            })
    }
    pub fn contains(&self, v: &Visual) -> bool {
        std::ptr::eq(v, self.small) || std::ptr::eq(v, self.large)
    }
    pub fn at(&self, bounds: R, p: f32) -> (R, f32) {
        let mix = |a: f32, b: f32| a + (b - a) * p;
        let [x, y, w, h] = std::array::from_fn(|n| mix(self.small.rect[n], self.large.rect[n]));
        (
            R::new(bounds.x + x, bounds.y + y, w, h),
            mix(self.small.radius, self.large.radius),
        )
    }
    pub fn anchor(&self, r: R, p: f32) -> Option<R> {
        if !self.small.follow {
            return None;
        }
        let [x, y, w, h] = self.small.rect;
        let (q, _) = self.at(r, p);
        Some(R::new(
            q.x + q.w - (x + w),
            q.y + q.h * 0.5 - (y + h * 0.5),
            r.w,
            r.h,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::Resource;
    #[test]
    fn short_to_tall_page_stays_expanded_and_opaque() {
        for h in [96., 110., 160., 215., 252., 260.] {
            let p = expansion(h, 28., 252., true);
            assert_eq!(p, 1.);
            assert_eq!(opacity(p, 0.42), 1.);
        }
        assert_eq!(expansion(28., 28., 252., false), 0.);
        assert_eq!(expansion(140., 28., 252., false), 0.5);
        assert_eq!(expansion(6., 28., 28., false), 0.);
    }

    #[test]
    fn bounded_curves_retarget_and_finish() {
        for curve in [Curve::Linear, Curve::Smooth, Curve::Out, Curve::Spring] {
            let mut t = Tween::new((64., 32.), Timing { ms: 240., curve });
            let mid = t.advance((500., 160.), 0.06);
            assert!(mid.0 > 64. && mid.0 < 500.);
            let mut reverse = Tween::new(mid, Timing { ms: 150., curve });
            assert!((reverse.advance((64., 32.), 0.).0 - mid.0).abs() < 0.001);
            assert_eq!(reverse.advance((64., 32.), 0.2), (64., 32.));
            assert_eq!(t.advance((500., 160.), 0.2), (500., 160.));
        }
    }
    #[test]
    fn two_independent_visuals_reverse_without_hit_regions() {
        let mut a = Frame::default();
        for id in ["badge", "badge2"] {
            let mut layer = Visual::native(Resource::Canvas, [4., 6., 20., 20.]);
            layer.id = id.into();
            layer.follow = true;
            a.layers.push(layer);
        }
        let mut b = a.clone();
        b.layers[0].rect = [14., 46., 60., 60.];
        b.layers[0].radius = 16.;
        let bounds = R::new(50., 2., 400., 200.);
        let pairs = Pair::iter(Some(&a), Some(&b));
        assert_eq!(pairs.clone().count(), 2);
        let pair = pairs.into_iter().next().unwrap();
        let (mid, r) = pair.at(bounds, 0.5);
        assert_eq!((mid.x, mid.y, mid.w, r), (59., 28., 40., 8.));
        assert_eq!(pair.anchor(bounds, 0.).unwrap().x, bounds.x);
        for i in 0..=40 {
            let p = i as f32 / 40.;
            assert!((0.0..=1.).contains(&opacity(p, 0.42)));
            assert!((pair.at(bounds, p).0.w - pair.at(bounds, 1. - (1. - p)).0.w).abs() < 0.001);
        }
        b.layers[0].source = Resource::Meter;
        b.layers[1].id.clear();
        assert_eq!(Pair::iter(Some(&a), Some(&b)).count(), 0);
        assert_eq!(Pair::iter(None, Some(&b)).count(), 0);
    }
}
