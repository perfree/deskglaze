//! Plan the independent backgrounds from the same widths and positions used for hits.
use super::{App, Hit, Kind, Piece, D, R};

impl App {
    pub(super) fn expand_module(&self, zones: &mut [Vec<Piece>; 3], width: f32, space: Option<[f32; 3]>) {
        let active = self.pop.as_ref().and_then(|p| match &p.kind {
            Kind::Clock => Some(Hit::Clock),
            Kind::Tray => Some(Hit::More),
            Kind::Control | Kind::Wifi | Kind::Bluetooth(_) => Some(Hit::Control),
            Kind::Notes => Some(Hit::Bell),
            Kind::Panel(id) => self
                .plugins
                .list
                .iter()
                .position(|p| &p.id == id)
                .map(Hit::Plug),
            Kind::Monitor => self
                .plugins
                .list
                .iter()
                .position(|p| p.panel == "monitor")
                .map(Hit::Plug),
            _ => None,
        });
        let mut widths: [f32; 3] = std::array::from_fn(|i| zones[i].iter().map(|p| p.w).sum());
        for (z, row) in zones.iter_mut().enumerate() {
            for p in row {
                if !matches!(
                    p.hit,
                    Hit::Clock | Hit::More | Hit::Control | Hit::Bell | Hit::Plug(_)
                ) {
                    continue;
                }
                let k = self.bar.go.lit(
                    &format!("expanded{:?}", p.hit),
                    active.as_ref() == Some(&p.hit),
                );
                if k <= 0. {
                    continue;
                }
                let room = if let Some(limits) = space {
                    limits[z] - widths[z]
                } else {
                    let free = width - widths.iter().sum::<f32>();
                    match z {
                        0 if widths[1] > 0. => free.min((width - widths[1]) * 0.5 - widths[0]),
                        1 => free.min(width - 2. * widths[0] - widths[1]),
                        2 => free.min(width * 0.75 - widths[2]),
                        _ => free,
                    }
                };
                let extra = (18. * k * self.cfg.motion().travel).min((room - 1.).max(0.));
                widths[z] += extra;
                p.w += extra;
            }
        }
    }
}

pub(super) fn plates(
    zones: &[Vec<Piece>; 3],
    pos: &[(f32, usize, usize); 3],
    bar: R,
) -> Vec<(R, f32)> {
    let group = |p: &Piece| match p.d {
        D::Task(_) | D::Win(..) => 1,
        D::Tray(_) | D::TraySpace => 2,
        _ => 0,
    };
    let mut cards = vec![];
    for (z, &(mut x, mut i, end)) in pos.iter().enumerate() {
        let row = &zones[z];
        while i < end {
            let p = &row[i];
            let mut w = p.w;
            i += 1;
            while i < end && group(p) != 0 && group(&row[i]) == group(p) {
                w += row[i].w;
                i += 1;
            }
            if w > 4. && !matches!(p.d, D::Line | D::Gap | D::Slot) {
                let r = R::new(x + 1.5, bar.y + 2., w - 3., bar.h - 4.);
                cards.push((r, r.h.min(r.w) * 0.5));
            }
            x += w;
        }
    }
    cards
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grouped_tray_and_clear_island_gap() {
        let p = |w, d| Piece {
            w,
            d,
            hit: Hit::Gap,
        };
        let z = [
            vec![p(40., D::Logo)],
            vec![p(180., D::Gap)],
            vec![p(24., D::Tray(0)), p(24., D::Tray(1)), p(42., D::Status { outside: None })],
        ];
        let v = plates(
            &z,
            &[(0., 0, 1), (60., 0, 1), (260., 0, 3)],
            R::new(0., 0., 350., 38.),
        );
        assert_eq!(v.len(), 3);
        assert_eq!(v[1].0, R::new(261.5, 2., 45., 34.));
        assert!(v[1].0.x + v[1].0.w < v[2].0.x);
    }
}
