//! 顶栏和“更多”使用各自窗口的逻辑坐标，鼠标捕获始终留在按下的窗口。
//! 只在松开时提交一次，经过其它插件、取消或失去捕获都不修改配置。
use super::*;
use crate::app::T_PLUGIN_DRAG;

#[derive(Clone, Copy, PartialEq)]
enum Target {
    Bar(usize, f32),
    Button,
    Menu(usize, f32),
}

pub(crate) struct PluginDrag {
    pub(crate) cap: HWND,
    id: String,
    zone: usize,
    from_menu: bool,
    opened: bool,
    start: (i32, i32),
    active: bool,
    target: Option<Target>,
    ghost: Option<Surface>,
}

impl PluginDrag {
    pub(super) fn bar_line(&self) -> Option<f32> {
        if let Some(Target::Bar(_, x)) = self.target { Some(x) } else { None }
    }
    pub(crate) fn menu_line(&self) -> Option<f32> {
        if let Some(Target::Menu(_, y)) = self.target { Some(y) } else { None }
    }
    fn moved(&self, (x, y): (i32, i32), scale: f32) -> bool {
        self.active || ((x - self.start.0) as f32).hypot((y - self.start.1) as f32) >= 7. * scale
    }
    fn release(&mut self) {
        unsafe { if GetCapture() == self.cap { let _ = ReleaseCapture(); } }
        self.ghost = None;
    }
}

impl App {
    pub(super) fn plugin_overflow_menu(&self, z: usize, r: R) -> Vec<Mi> {
        self.bar.overflow[z].iter().filter_map(|&i| self.plugins.list.get(i))
            .map(|p| bar_plugin_item(p, r)).collect()
    }

    fn plugin_menu_open(&self, z: usize) -> bool {
        let Some(Popup { kind: Kind::Menu(items), .. }) = &self.pop else { return false };
        matches!(items.first().map(|m| &m.act), Some(Act::PlugBar(id, _))
            if self.bar.plugin_zones[z].iter().any(|&i| self.plugins.list.get(i).is_some_and(|p| p.id == *id)))
    }

    pub(crate) fn start_plugin_drag(&mut self, i: usize, from_menu: bool, x: i32, y: i32) {
        let Some(zone) = self.bar.plugin_zones.iter().position(|ids| ids.contains(&i)) else { return };
        let Some(p) = self.plugins.list.get(i) else { return };
        let surf = if from_menu {
            let Some(pop) = self.pop.as_ref() else { return };
            &pop.surf
        } else { &self.bar.surf };
        let cap = surf.hwnd;
        self.bar.plugin_drag = Some(PluginDrag {
            id: p.id.clone(), zone, from_menu, cap, start: (x + surf.x, y + surf.y),
            target: None, active: false, opened: false, ghost: None,
        });
        unsafe { SetCapture(cap); }
        if !cfg!(feature = "shot") { self.timer(T_PLUGIN_DRAG, 45); }
    }

    /// 顶栏不抢前台焦点。跨窗口时继续跟踪鼠标，也允许在长菜单边缘停留滚动。
    pub(crate) fn poll_plugin_drag(&mut self) {
        let Some(d) = self.bar.plugin_drag.as_ref() else { return };
        let mut pt = POINT::default();
        if unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0 || GetCursorPos(&mut pt).is_err() } {
            return self.cancel_plugin_drag();
        }
        let h = d.cap.0 as isize;
        let Some((ox, oy)) = self.drag_screen(h, 0, 0) else { return self.cancel_plugin_drag() };
        let (x, y) = (pt.x - ox, pt.y - oy);
        if unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) >= 0 } {
            self.plugin_drag_up(h, 0, x, y);
            return;
        }
        if d.menu_line().is_some() {
            if let Some(p) = &mut self.pop {
                let my = p.surf.to_logical(pt.x - p.surf.x, pt.y - p.surf.y).1;
                let delta = if my < M + 18. { -10. } else if my > p.surf.h as f32 / p.surf.scale - M - 18. { 10. } else { 0. };
                let next = (p.scroll + delta).clamp(0., p.max);
                if next != p.scroll {
                    p.go.cancel_wheel();
                    p.scroll = next;
                    self.draw_pop();
                }
            }
        }
        self.plugin_drag_move(h, x, y);
    }

    // 只在同区、同组的可见插件间插入。独立模块可收起，拖回时仍在原模块的位置。
    fn plugin_peers(&self, d: &PluginDrag) -> Vec<(R, usize)> {
        let mut peers = vec![];
        if self.plugins.list.iter().any(|p| p.id == d.id && self.stands(p)) { return peers; }
        for &(r, ref hit) in &self.bar.hits {
            let Hit::Plug(i) = *hit else { continue };
            let Some(p) = self.plugins.list.get(i) else { continue };
            if self.bar.plugin_zones[d.zone].contains(&i) && p.id != d.id && !self.stands(p) {
                peers.push((r, i));
            }
        }
        peers.sort_by(|a, b| a.0.x.total_cmp(&b.0.x));
        peers
    }

    fn plugin_target(&self, d: &PluginDrag, (sx, sy): (i32, i32)) -> Option<Target> {
        let z = d.zone;
        let b = &self.bar;
        let (x, y) = b.surf.to_logical(sx - b.surf.x, sy - b.surf.y);
        let more = b.rect(&Hit::PluginOverflow(z));
        let mut near = false;
        for &(r, ref hit) in &b.hits {
            let ours = match hit {
                Hit::Plug(i) => b.plugin_zones[z].contains(i),
                Hit::PluginOverflow(k) => *k == z,
                _ => continue,
            };
            if !ours && r.has(x, y) { return None; }
            if ours && x >= r.x - 32. && x <= r.x + r.w + 32. { near = true; }
        }
        let h = b.surf.h as f32 / self.scale;
        let area = self.bar_area();
        let mid = (area.left + area.right) / 2 + (b.isle_slot.1 * self.scale) as i32;
        let gap = (b.isle_slot.0 * self.scale / 2.) as i32;
        let same_side = match z {
            0 => sx < mid - gap,
            2 => sx >= mid + gap,
            _ => true,
        };
        if y >= 0. && y <= h && (near || d.from_menu && same_side && (area.left..area.right).contains(&sx)) {
            if !d.from_menu && more.w > 0. && more.has(x, y) { return Some(Target::Button); }
            let peers = self.plugin_peers(d);
            let at = peers.partition_point(|(r, _)| x > r.x + r.w / 2.);
            let line = peers.get(at).map(|(r, _)| r.x)
                .or_else(|| peers.last().map(|(r, _)| r.x + r.w))
                .or_else(|| (d.from_menu && more.w > 0.).then_some(more.x))?;
            return Some(Target::Bar(at, line));
        }
        // 尚未溢出时，也可以朝桌面拖出顶栏，创建第一个“更多”。
        if !d.from_menu && more.w == 0. && near {
            let distance = if self.cfg.low() { -y } else { y - h };
            if (8.0..=100.0).contains(&distance) { return Some(Target::Button); }
        }
        if !self.plugin_menu_open(z) { return None; }
        let p = self.pop.as_ref()?;
        let (mx, my) = p.surf.to_logical(sx - p.surf.x, sy - p.surf.y);
        let mut last = None;
        // hits 只有可见行，按插件 ID 找完整列表中的插入位置，跳过被拖动项自身。
        for (r, act) in &p.hits {
            let Act::PlugBar(id, _) = act else { continue };
            if mx < r.x - 5. || mx > r.x + r.w + 5. || my < M || my > p.surf.h as f32 / p.surf.scale - M { return None; }
            let at = b.overflow[z].iter().filter_map(|&i| self.plugins.list.get(i))
                .filter(|q| q.id != d.id).position(|q| &q.id == id);
            let Some(at) = at else { continue };
            if my < r.y + r.h / 2. { return Some(Target::Menu(at, r.y)); }
            last = Some(Target::Menu(at + 1, r.y + r.h));
        }
        last
    }

    pub(crate) fn plugin_drag_move(&mut self, h: isize, x: i32, y: i32) -> bool {
        let Some(d) = &self.bar.plugin_drag else { return false };
        if h != d.cap.0 as isize { return true; }
        let Some(pt) = self.drag_screen(h, x, y) else { return true };
        if !d.moved(pt, self.scale) { return true; }
        let z = d.zone;
        if !d.active {
            self.untimer(crate::app::T_HOVER);
            self.cancel_menu_sub();
            if self.plugin_menu_open(z) {
                if let Some(p) = &mut self.pop {
                    p.child = None;
                    p.child_at = None;
                    p.sel = 0;
                    p.mouse = (-1., -1.);
                }
            } else if self.pop.is_some() { self.close_pop(); }
        }
        let Some(d) = &self.bar.plugin_drag else { return true };
        let target = self.plugin_target(d, pt);
        let changed = !d.active || d.target != target;
        if changed {
            let d = self.bar.plugin_drag.as_mut().unwrap();
            d.target = target;
            d.active = true;
            self.bar.hover = (target == Some(Target::Button)).then_some(Hit::PluginOverflow(z));
            self.draw_bar();
            if self.plugin_menu_open(z) {
                self.draw_pop();
            } else if target == Some(Target::Button) {
                let r = self.bar.rect(&Hit::PluginOverflow(z));
                if r.w > 0. {
                    if let Some(d) = &mut self.bar.plugin_drag { d.opened = true; }
                    self.open(Kind::Menu(self.plugin_overflow_menu(z, r)), At::Mid(r.x + r.w / 2.));
                }
            }
        }
        self.plugin_ghost(pt, changed);
        true
    }

    fn plugin_ghost(&mut self, (sx, sy): (i32, i32), changed: bool) {
        let Some(d) = self.bar.plugin_drag.as_mut() else { return };
        let s = self.scale;
        let offset = (12. * s) as i32;
        let (w, h) = ((158. * s).round() as i32, (53. * s).round() as i32);
        let gx = (sx + offset).min(self.screen.right - w);
        let gy = if sy + offset + h < self.screen.bottom { sy + offset } else { sy - h - offset };
        if d.ghost.is_none() { d.ghost = Surface::bare(SURF_CLASS, false, s).ok().inspect(|surf| surf.pass()); }
        let Some(ghost) = d.ghost.as_mut() else { return };
        if !changed && ghost.shown.get() { return ghost.shift(gx, gy); }
        let Some(p) = self.plugins.list.iter().find(|p| p.id == d.id) else { return };
        let tag = match (d.from_menu, d.target) {
            (false, Some(Target::Button | Target::Menu(..))) => Some(t!("bar.tray.stow")),
            (true, Some(Target::Bar(..))) => Some(t!("bar.tray.keep")),
            _ => None,
        };
        ghost.place(gx, gy, w, h);
        ghost.draw(&self.g, |g| {
            let tile = R::new(1., 1., 156., 29.);
            let bg = if g.dark { rgba(0x323235, 0.96) } else { rgba(0xFAFAFC, 0.98) };
            g.fill(tile, 8., bg);
            g.stroke(tile, 8., if d.target.is_some() { g.accent } else { g.line() }, 1.4);
            let x = if p.bar.icon == 0 { 10. } else {
                g.glyph(p.bar.icon, R::new(9., 1., 18., 29.), 15., p.bar.color.map_or(g.fg(), |k| rgba(k, 1.)));
                33.
            };
            g.text(&p.name, R::new(x, 1., 148. - x, 29.), 13., false, Al::L, g.fg());
            if let Some(t) = tag {
                let pill = R::new(1., 33., g.width(t, 11., false) + 16., 19.);
                g.fill(pill, 9., g.accent);
                g.text(t, pill, 11., false, Al::C, rgba(0xFFFFFF, 1.));
            }
        });
        ghost.raise();
    }

    pub(crate) fn cancel_plugin_drag(&mut self) {
        let Some(mut d) = self.bar.plugin_drag.take() else { return };
        self.untimer(T_PLUGIN_DRAG);
        d.release();
        self.bar.mouse = self.bar.cursor_over();
        self.bar.hover = None;
        self.bar.dirty = true;
        if d.active {
            self.draw_bar();
            if self.plugin_menu_open(d.zone) {
                if d.opened { self.close_pop(); } else { self.draw_pop(); }
            }
        }
    }

    pub(crate) fn plugin_drag_up(&mut self, h: isize, b: u8, x: i32, y: i32) -> bool {
        let Some(d) = &self.bar.plugin_drag else { return false };
        if b != 0 || h != d.cap.0 as isize { return true; }
        let pt = self.drag_screen(h, x, y);
        let mut d = self.bar.plugin_drag.take().unwrap();
        self.untimer(T_PLUGIN_DRAG);
        d.release();
        self.bar.dirty = true;
        let Some(pt) = pt else { return true };
        let (bx, by) = (pt.0 - self.bar.surf.x, pt.1 - self.bar.surf.y);
        self.bar.mouse = self.bar.cursor_over();
        self.bar.hover = self.bar_hit(bx, by);
        if !d.moved(pt, self.scale) {
            if d.from_menu {
                if let Some(p) = &mut self.pop {
                    p.mouse = p.surf.to_logical(x, y);
                    if let Some(Act::PlugBar(id, r)) = p.hit_act() {
                        if id == d.id { self.run(Act::PlugBar(id, r)); }
                    }
                }
            } else if matches!(self.bar.hover, Some(Hit::Plug(i)) if self.plugins.list.get(i).is_some_and(|p| p.id == d.id)) {
                self.bar_click(0, x, y);
            }
            return true;
        }

        let z = d.zone;
        let open = self.plugin_menu_open(z);
        let valid = self.bar.plugin_zones[z].iter().any(|&i| self.plugins.list.get(i)
            .is_some_and(|p| p.id == d.id && p.visible() && self.bar.overflow[z].contains(&i) == d.from_menu));
        let target = self.plugin_target(&d, pt).filter(|_| valid);
        if open && d.opened { self.close_pop(); }
        match target {
            Some(Target::Bar(at, _)) => {
                let peers: Vec<_> = self.plugin_peers(&d).iter().map(|&(_, i)| self.plugins.list[i].id.clone()).collect();
                self.cfg.bar_insert(&d.id, &peers, at, d.from_menu);
            }
            Some(target) => {
                let peers: Vec<_> = self.bar.overflow[z].iter().filter_map(|&i| self.plugins.list.get(i))
                    .filter(|p| p.id != d.id).map(|p| p.id.clone()).collect();
                let at = if let Target::Menu(at, _) = target { at } else { peers.len() };
                self.cfg.more_insert(&d.id, &peers, at, !d.from_menu);
            }
            None => {
                self.draw_bar();
                if open && !d.opened { self.draw_pop(); }
                return true;
            }
        }
        self.save_cfg();
        self.draw_bars();
        self.home(|a| a.draw_prefs());
        if open && !d.opened {
            let r = self.bar.rect(&Hit::PluginOverflow(z));
            if r.w == 0. || self.bar.overflow[z].is_empty() { self.close_pop(); }
            else {
                let menu = self.plugin_overflow_menu(z, r);
                if let Some(p) = &mut self.pop {
                    p.kind = Kind::Menu(menu);
                    p.at = At::Mid(r.x + r.w / 2.);
                    p.sel = 0;
                    p.child = None;
                    p.child_at = None;
                }
                self.draw_pop();
            }
        }
        true
    }
}
