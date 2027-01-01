//! Compaction is per display. Keep the plugin's original line and click handler intact.
use super::{Hit, Piece};
use std::collections::HashMap;

pub(super) struct Options {
    pub priority: u8,
    pub short: f32,
    pub icon: f32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Short,
    Icon,
}

// 右区先布局，中区避开右区，左区再使用剩余空间，与 arrange 的顺序一致。
// 无岛时，左右插件也各自留在对应半边，组内侧的其它模块可以继续使用空位。
fn room(row: &[Piece], z: usize, w: [f32; 3], width: f32, space: Option<[f32; 3]>) -> f32 {
    if let Some(limits) = space {
        return limits[z];
    }
    let right = w[2].min(width * 0.75);
    let other = |p: &&Piece| !matches!(p.hit, Hit::Plug(_));
    match z {
        2 => (width * 0.5 + row.iter().take_while(other).map(|p| p.w).sum::<f32>()).min(width * 0.75),
        1 => width - right,
        _ => {
            let middle = if w[1] > 0. { (width - w[1]) * 0.5 } else {
                width * 0.5 + row.iter().rev().take_while(other).map(|p| p.w).sum::<f32>()
            };
            middle.min(width - right - w[1])
        }
    }
}

pub(super) fn fit(
    zones: &mut [Vec<Piece>; 3],
    width: f32,
    space: Option<[f32; 3]>,
    stowed: impl Fn(usize) -> bool,
    options: impl Fn(usize) -> Options,
    button: impl Fn(usize) -> Piece,
) -> (HashMap<usize, Mode>, [Vec<usize>; 3]) {
    let mut widths: [f32; 3] = std::array::from_fn(|z| zones[z].iter().map(|p| p.w).sum());
    let mut modes = HashMap::new();
    let mut hidden: [Vec<usize>; 3] = Default::default();
    for z in (0..3).rev() {
        let row = &mut zones[z];
        let mut more = None;
        for p in row.iter_mut() {
            if matches!(p.hit, Hit::Plug(i) if stowed(i)) {
                widths[z] -= p.w;
                p.w = 0.;
                if more.is_none() {
                    let entry = button(z);
                    widths[z] += entry.w;
                    more = Some(entry);
                }
            }
        }
        let mut over = widths[z] - room(row, z, widths, width, space);
        if over <= 0. && more.is_none() { continue; }
        let Some(last) = row.iter().rposition(|p| matches!(p.hit, Hit::Plug(_))) else { continue };
        let mut candidates = Vec::new();
        if over > 0. {
            for (j, p) in row.iter().enumerate() {
                if let Hit::Plug(i) = p.hit {
                    if p.w > 0. { candidates.push((j, i, options(i))); }
                }
            }
        }
        // 先收低优先级的，同级从组尾收，保持用户排在前面的项目可见。
        candidates.sort_by_key(|(j, _, opt)| (opt.priority, std::cmp::Reverse(*j)));
        for stage in 0..3 {
            for &(j, i, ref opt) in &candidates {
                if over <= 0. { break; }
                let p = &mut row[j];
                if p.w == 0. { continue; }
                let next = if stage == 0 {
                    if opt.short <= 0. || opt.short >= p.w { continue; }
                    modes.insert(i, Mode::Short);
                    opt.short
                } else if stage == 1 && opt.icon > 0. && opt.icon < p.w && (p.w - opt.icon >= over || opt.priority > 100) {
                    // 边界处只差一点时保留图标，避免把整组文字都挤成图标。
                    modes.insert(i, Mode::Icon);
                    opt.icon
                } else if stage == 1 && opt.priority > 100 {
                    continue;
                } else {
                    if more.is_none() {
                        let entry = button(z);
                        over += entry.w;
                        more = Some(entry);
                    }
                    modes.remove(&i);
                    0.
                };
                over -= p.w - next;
                p.w = next;
            }
        }
        if let Some(entry) = more {
            row.insert(last + 1, entry);
            // 按原顺序生成菜单。短文字和图标仍可点击，不属于收起项。
            row.retain(|p| {
                if let Hit::Plug(i) = p.hit {
                    if p.w == 0. {
                        hidden[z].push(i);
                        return false;
                    }
                }
                true
            });
        }
        widths[z] = row.iter().map(|p| p.w).sum();
    }
    (modes, hidden)
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{arrange_bar, balance, D};

    fn button(z: usize) -> Piece {
        Piece { w: 54., hit: Hit::PluginOverflow(z), d: D::Glyph(0xE712) }
    }

    fn plug(i: usize) -> Piece {
        Piece { w: 90., hit: Hit::Plug(i), d: D::Plug(i) }
    }

    fn plain(_: usize) -> Options {
        Options { priority: 50, short: 0., icon: 0. }
    }

    #[test]
    fn stowed_items_keep_an_entry_on_wide_bars_and_share_it_with_overflow() {
        for (width, expected) in [(1000., vec![1]), (300., vec![1, 2])] {
            let mut rows = [vec![plug(0), plug(1), plug(2)], vec![], vec![]];
            let (_, hidden) = fit(&mut rows, width, None, |i| i == 1, plain, button);
            assert_eq!(hidden[0], expected);
            assert_eq!(rows[0].iter().filter(|p| p.hit == Hit::PluginOverflow(0)).count(), 1);
            assert_eq!(rows[0].last().unwrap().hit, Hit::PluginOverflow(0));
        }
    }

    #[test]
    fn overflow_stays_on_its_own_side_even_when_the_other_side_is_empty() {
        for z in [0, 2] {
            for space in [None, Some([240., 80., 240.])] {
                let mut rows: [Vec<Piece>; 3] = Default::default();
                rows[z] = (0..4).map(plug).collect();
                if let Some(limits) = space {
                    rows[1].push(Piece { w: limits[1], hit: Hit::Gap, d: D::Gap });
                    let [l, _, r] = &mut rows;
                    balance(l, r, limits, |_| false);
                }
                let (_, hidden) = fit(&mut rows, 560., space, |_| false, plain, button);
                assert_eq!(hidden[z], [2, 3]);
                assert_eq!(rows[z].iter().map(|p| &p.hit).collect::<Vec<_>>(),
                    [&Hit::Plug(0), &Hit::Plug(1), &Hit::PluginOverflow(z)]);
                assert!(rows[2-z].is_empty() && hidden[2-z].is_empty());
            }
        }
    }

    #[test]
    fn left_and_right_have_independent_menus_in_configured_order() {
        let mut rows = [vec![plug(3), plug(2), plug(1)], vec![], vec![plug(7), plug(6), plug(5)]];
        let (_, hidden) = fit(&mut rows, 320., None, |_| false, |i| Options {
            priority: if i == 1 { 101 } else { 50 }, ..plain(i)
        }, button);
        assert_eq!(hidden, [vec![3, 2], vec![], vec![6, 5]]);
        assert_eq!(rows[0][0].hit, Hit::Plug(1));
        assert_eq!(rows[2][0].hit, Hit::Plug(7));
        for z in [0, 2] { assert_eq!(rows[z][1].hit, Hit::PluginOverflow(z)); }
    }

    #[test]
    fn keep_left_plugins_clear_of_the_centred_clock() {
        let p = |w, hit| Piece { w, hit, d: D::Gap };
        let mut rows = [
            vec![p(80., Hit::Logo), p(140., Hit::Plug(0))],
            vec![p(60., Hit::Clock)],
            vec![p(60., Hit::Plug(1))],
        ];
        let (m, hidden) = fit(&mut rows, 400., None, |_| false, |_| Options {
            priority: 50, short: 75., icon: 28.,
        }, button);
        assert_eq!(m.get(&0), Some(&Mode::Short));
        assert!(!m.contains_key(&1));
        assert!(hidden.iter().all(Vec::is_empty));
    }

    #[test]
    fn compact_and_icon_items_never_repeat_in_more() {
        for (width, expected, ids) in [
            (540., None, vec![]),
            (480., Some(Mode::Short), vec![]),
            (400., Some(Mode::Short), vec![]),
            (312., Some(Mode::Icon), vec![2]),
            (264., None, vec![1, 2]),
        ] {
            let mut rows = [vec![plug(0), plug(1), plug(2)], vec![], vec![]];
            let (m, hidden) = fit(&mut rows, width, None, |_| false, |i| Options {
                priority: if i == 0 { 101 } else { 50 }, short: 70., icon: 32.,
            }, button);
            assert_eq!(m.get(&1).copied(), expected, "width={width}");
            assert_eq!(hidden[0], ids);
            assert_eq!(rows[0].iter().any(|p| matches!(p.hit, Hit::PluginOverflow(_))), !ids.is_empty());
            for i in 0..3 {
                assert_ne!(ids.contains(&i), rows[0].iter().any(|p| p.hit == Hit::Plug(i)));
            }
        }
    }

    #[test]
    fn plugin_menu_survives_tray_and_fixed_modules_on_either_side() {
        for z in [0, 1, 2] {
            let mut rows: [Vec<Piece>; 3] = Default::default();
            let row = &mut rows[z];
            row.push(plug(7));
            row.insert(if z == 2 { 1 } else { 0 }, Piece { w: 320., hit: Hit::App, d: D::Gap });
            for i in 0..16 {
                rows[2].push(Piece { w: 27., hit: Hit::Tray(1, i), d: D::Tray(i as usize) });
            }
            let (_, hidden) = fit(&mut rows, 400., None, |_| false, plain, button);
            assert_eq!(hidden[z], [7]);
            let pos = arrange_bar(&mut rows, 0., 400., None);
            let (_, a, b) = pos[z];
            assert!(rows[z][a..b].iter().any(|p| p.hit == Hit::PluginOverflow(z)));
            let (_, a, b) = pos[2];
            assert!(rows[2][a..b].iter().any(|p| p.hit == Hit::More));
        }
    }
}
