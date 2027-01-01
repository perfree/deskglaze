//! Interpolate provider coordinates. There are no page names, permissions or actions here.
use super::{
    plugin::{Curve, Frame, Timing, Visual},
    R,
};

type Size = (f32, f32);

pub(super) struct Tween {
    from: Size,
    velocity: Option<Size>,
    timing: Timing,
    spring_strength: f32,
    elapsed: f32,
}

impl Tween {
    pub fn new(from: Size, timing: Timing, velocity: Option<Size>) -> Self {
        Self {
            from,
            velocity,
            timing,
            spring_strength: 7.,
            elapsed: 0.,
        }
    }
    /// Respect the provider's curve selection, including explicitly disabling bounce.
    pub fn with_profile(mut self, profile: crate::motion::Profile) -> Self {
        self.spring_strength = profile.spring_strength;
        if self.timing.ms > 0. {
            self.timing.ms = (self.timing.ms * profile.panel_time).min(1200.);
        }
        self
    }
    /// Return size and logical pixels per second on the animation clock.
    pub fn advance(&mut self, to: Size, dt: f32) -> (Size, Size) {
        self.elapsed += dt * 1000.;
        if self.elapsed >= self.timing.ms {
            return (to, (0., 0.));
        }
        let t = self.elapsed / self.timing.ms;
        let curve = |t| match self.timing.curve {
            Curve::Spring => crate::motion::island_response(t, self.spring_strength),
            other => sample(other, t),
        };
        let (k, slope) = curve(t);
        let initial = curve(0.).1;
        let axis = |x: f32, y: f32, v: Option<f32>| {
            let span = y - x;
            let rate = span / self.timing.ms;
            let (mut pos, mut speed) = (x + span * k, rate * slope);
            if let Some(v) = v {
                // Match the old tangent, then merge into the provider's curve with
                // zero residual displacement and velocity. The correction peaks at
                // 4/27 of dv * duration. Bound it to the breathing room of the canvas.
                let dv = v / 1000. - rate * initial;
                let limit = (2. + span.abs() * 0.08) * 6.75 / dv.abs().max(0.001);
                let duration = (self.timing.ms * 0.3).min(38.).min(limit);
                let u = (1. - self.elapsed / duration).max(0.);
                pos += dv * self.elapsed * u * u;
                speed += dv * u * (3. * u - 2.);
            }
            (pos.max(0.), speed * 1000.)
        };
        let (w, vx) = axis(self.from.0, to.0, self.velocity.map(|v| v.0));
        let (h, vy) = axis(self.from.1, to.1, self.velocity.map(|v| v.1));
        ((w, h), (vx, vy))
    }
}

/// Position and derivative with respect to normalized time.
fn sample(curve: Curve, t: f32) -> (f32, f32) {
    let u = 1. - t;
    match curve {
        Curve::Linear => (t, 1.),
        Curve::Smooth => (smooth(t), 6. * t * u),
        Curve::Out => (1. - u.powi(3), 3. * u * u),
        Curve::Spring => crate::motion::island_response(t, 7.),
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
        0.35 + 0.65 * sample(timing.curve, elapsed / timing.ms).0.clamp(0., 1.)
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
    // Keep the provider's swap point and clock. Fade just around that point
    // so the departing or arriving view stays legible during the rest of travel.
    const WIDTH: f32 = 0.10;
    smooth(((p - split).abs() / WIDTH).min(1.))
}

/// Keep the provider's vertical offset easing over the full expansion. Tying it
/// to the shorter fade would move all the text in just one or two frames.
pub(super) fn lift(p: f32, split: f32) -> f32 {
    1. - smooth(((p - split) / (1. - split)).clamp(0., 1.))
}

/// Match only within a single provider and a single activity. No lookups in other publishers.
pub(super) struct Pair<'a> {
    pub small: &'a Visual,
    large: &'a Visual,
    small_scale: f32,
}
impl<'a> Pair<'a> {
    pub fn iter(
        small: Option<&'a Frame>,
        large: Option<&'a Frame>,
        small_scale: f32,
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
                Some(Self { small: a, large: b, small_scale })
            })
    }
    pub fn contains(&self, v: &Visual) -> bool {
        std::ptr::eq(v, self.small) || std::ptr::eq(v, self.large)
    }
    pub fn at(&self, bounds: R, p: f32) -> (R, f32) {
        let mix = |a: f32, b: f32| {
            let a = a * self.small_scale;
            a + (b - a) * p
        };
        let [x, y, w, h] = std::array::from_fn(|n| mix(self.small.rect[n], self.large.rect[n]));
        (
            R::new(bounds.x + x, bounds.y + y, w, h),
            mix(self.small.radius, self.large.radius),
        )
    }
    // 让展开图层上的角标跟随共享图层的坐标和大小。
    pub fn overlay(&self, bounds: R, p: f32, [x, y, w, h]: [f32; 4]) -> Option<R> {
        let [left, top, width, height] = self.large.rect;
        if width <= 0. || height <= 0. || x < left || y < top || x+w > left+width || y+h > top+height {
            return None;
        }
        let (q, _) = self.at(bounds, p);
        let (sx, sy) = (q.w / width, q.h / height);
        Some(R::new(q.x + (x-left)*sx, q.y + (y-top)*sy, w*sx, h*sy))
    }
    pub fn anchor(&self, r: R, p: f32) -> Option<R> {
        if !self.small.follow {
            return None;
        }
        let [x, y, w, h] = self.small.rect.map(|v| v * self.small_scale);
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
    fn content_fade_stays_near_the_provider_split_in_both_directions() {
        for split in [0.1, 0.28, 0.42, 0.9] {
            assert_eq!(opacity(0., split), 1.);
            assert_eq!(opacity(1., split), 1.);
            assert_eq!(opacity(split, split), 0.);
            for direction in [-1., 1.] {
                let mut last = 0.;
                for n in 0..=12 {
                    let p = (split + direction * n as f32 * 0.01).clamp(0., 1.);
                    let a = opacity(p, split);
                    assert!(a >= last && a <= 1.);
                    if n == 5 {
                        assert!((a - 0.5).abs() < 0.001);
                    }
                    if n >= 10 {
                        assert!((a - 1.).abs() < 0.001);
                    }
                    last = a;
                }
            }
        }
        assert_eq!(lift(0.42, 0.42), 1.);
        assert!(lift(0.55, 0.42) > 0.8 && opacity(0.55, 0.42) == 1.);
        assert_eq!(lift(1., 0.42), 0.);
    }

    #[test]
    fn bounded_curves_retarget_and_finish() {
        for curve in [Curve::Linear, Curve::Smooth, Curve::Out, Curve::Spring] {
            let mut t = Tween::new((64., 32.), Timing { ms: 240., curve }, None);
            let (mid, velocity) = t.advance((500., 160.), 0.06);
            assert!(mid.0 > 64. && mid.0 < 500.);
            let mut reverse = Tween::new(mid, Timing { ms: 150., curve }, Some(velocity));
            let (at, v) = reverse.advance((64., 32.), 0.);
            assert_eq!(at, mid);
            assert!((v.0 - velocity.0).abs() < 0.01 && (v.1 - velocity.1).abs() < 0.01);
            let (returning, _) = reverse.advance((64., 32.), 0.04);
            assert!(returning.0 < mid.0);
            assert_eq!(reverse.advance((64., 32.), 0.2), ((64., 32.), (0., 0.)));
            assert_eq!(t.advance((500., 160.), 0.2), ((500., 160.), (0., 0.)));
        }
    }

    #[test]
    fn shell_moves_on_the_first_frame_with_bounded_overshoot() {
        for hz in [60., 120., 144., 240.] {
            let timing = Timing {
                ms: 270.,
                curve: Curve::Spring,
            };
            let mut t = Tween::new((80., 6.), timing, None);
            let (mut at, _) = t.advance((520., 240.), 1. / hz);
            assert!(
                (8.0..32.0).contains(&at.1),
                "hz {hz}, first height {}",
                at.1
            );
            let mut peak = at.1;
            for _ in 0..(hz as u32) {
                at = t.advance((520., 240.), 1. / hz).0;
                peak = peak.max(at.1);
            }
            assert!((240.0..250.0).contains(&peak));
            assert_eq!(at, (520., 240.));
        }
    }

    #[test]
    fn provider_tweens_follow_motion_style_without_changing_disabled_animations() {
        let advance = |style, ms, curve| {
            let mut t = Tween::new((64., 32.), Timing { ms, curve }, None)
                .with_profile(crate::motion::profile(style));
            t.advance((400., 160.), 0.23).0.0
        };
        assert!(advance(1,270.,Curve::Spring) > 416.);
        assert!(advance(1,270.,Curve::Out) < 400.);
        assert_eq!(advance(2,270.,Curve::Spring),400.);
        assert_eq!(advance(1,0.,Curve::Spring),400.);
    }

    #[test]
    fn instant_provider_response_can_cancel_a_moving_shell() {
        let timing = Timing {
            ms: 0.,
            curve: Curve::Spring,
        };
        let mut t = Tween::new((120., 40.), timing, Some((-300., 125.)));
        assert_eq!(t.advance((80., 6.), 0.), ((80., 6.), (0., 0.)));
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
        let pairs = Pair::iter(Some(&a), Some(&b), 1.);
        assert_eq!(pairs.clone().count(), 2);
        let pair = pairs.into_iter().next().unwrap();
        let (mid, r) = pair.at(bounds, 0.5);
        assert_eq!((mid.x, mid.y, mid.w, r), (59., 28., 40., 8.));
        let badge = pair.overlay(bounds, 0.5, [59., 91., 15., 15.]).unwrap();
        assert_eq!((badge.x, badge.y, badge.w, badge.h), (89., 58., 10., 10.));
        assert!(pair.overlay(bounds, 0.5, [75., 91., 15., 15.]).is_none());
        assert_eq!(pair.anchor(bounds, 0.).unwrap().x, bounds.x);
        for i in 0..=40 {
            let p = i as f32 / 40.;
            assert!((0.0..=1.).contains(&opacity(p, 0.42)));
            assert!((pair.at(bounds, p).0.w - pair.at(bounds, 1. - (1. - p)).0.w).abs() < 0.001);
        }
        let scaled = Pair::iter(Some(&a), Some(&b), 0.9).next().unwrap();
        assert_eq!(scaled.at(bounds, 0.).0.w, 18.);
        assert_eq!(scaled.at(bounds, 1.).0.w, 60.);
        assert_eq!(scaled.anchor(bounds, 0.).unwrap().x, bounds.x);
        b.layers[0].source = Resource::Meter;
        b.layers[1].id.clear();
        assert_eq!(Pair::iter(Some(&a), Some(&b), 1.).count(), 0);
        assert_eq!(Pair::iter(None, Some(&b), 1.).count(), 0);
    }
}
