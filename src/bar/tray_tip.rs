//! 顶栏和“更多”共用一个悬停计时器。提示窗不激活、不拦截鼠标。
use super::*;
use crate::app::T_TIP;

type Key = (isize, u32);

pub(super) struct Hover {
    from: TrayFrom,
    key: Key,
    ready: bool,
    bubble: Option<(String, RECT, Surface)>,
}

fn icon(key: Key) -> Option<tray::Icon> {
    tray::ICONS.lock().unwrap().iter().find(|i| (i.hwnd, i.uid) == key).cloned()
}

fn tell(key: Key, what: tray::Hover) {
    if let Some(i) = icon(key) {
        let (x, y) = crate::dock::cursor_pt();
        tray::hover(&i, what, x, y);
    }
}

fn position(screen: RECT, anchor: RECT, w: i32, h: i32, gap: i32, above: bool) -> (i32, i32) {
    let mid = anchor.left + (anchor.right - anchor.left) / 2;
    let (up, down) = (anchor.top - h - gap, anchor.bottom + gap);
    let y = if (above || down + h > screen.bottom) && up >= screen.top { up } else { down };
    ((mid - w / 2).clamp(screen.left, (screen.right - w).max(screen.left)),
        y.clamp(screen.top, (screen.bottom - h).max(screen.top)))
}

impl App {
    #[cfg(feature = "shot")]
    pub fn tray_tip_surface(&self) -> Option<&Surface> {
        self.bar.on_tray.as_ref()?.bubble.as_ref().map(|b| &b.2)
    }

    pub fn tray_hover(&mut self, from: TrayFrom, now: Option<Key>) {
        let now = now.filter(|_| self.tray_drag.is_none() && self.bar.hold.is_none() && self.bar.plugin_drag.is_none() && self.tray_menu.is_none());
        let old = self.bar.on_tray.as_ref().map(|h| (h.from, h.key));
        // 窗口切换时，原窗口的离开消息可能比新窗口的移入更晚。
        if now.is_none() && old.is_none_or(|(src, _)| src != from) { return; }
        if old != now.map(|key| (from, key)) {
            self.untimer(T_TIP);
            if let Some(h) = self.bar.on_tray.take() { tell(h.key, tray::Hover::Leave); }
            if let Some(key) = now {
                self.bar.on_tray = Some(Hover { from, key, ready: false, bubble: None });
                self.timer(T_TIP, 400);
            }
        }
        if let Some(key) = now { tell(key, tray::Hover::Move); }
    }

    pub fn tray_stay(&mut self) {
        let Some(hover) = self.bar.on_tray.as_mut().filter(|h| !h.ready) else { return };
        hover.ready = true;
        let from = hover.from;
        self.sync_tray_tip(from);
        if let Some(h) = &self.bar.on_tray { tell(h.key, tray::Hover::Stay); }
    }

    fn tray_anchor(&self, from: TrayFrom, (hw, u): Key) -> Option<RECT> {
        let (surf, r) = match from {
            TrayFrom::Bar => (&self.bar.surf, self.bar.rect(&Hit::Tray(hw, u))),
            TrayFrom::Pop => {
                let p = self.pop.as_ref().filter(|p| matches!(p.kind, Kind::Tray))?;
                let (r, _) = p.hits.iter().find(|(_, a)| matches!(a, Act::Tray(w, id) if (*w, *id) == (hw, u)))?;
                (&p.surf, *r)
            }
        };
        if r.w <= 0.0 { return None; }
        if crate::dock::live_cursor() {
            let (x, y) = crate::dock::cursor_pt();
            let (x, y) = surf.to_logical(x - surf.x, y - surf.y);
            if !surf.shown.get() || !r.has(x, y) { return None; }
        }
        let x = |v: f32| surf.x + (v * surf.scale).round() as i32;
        let y = |v: f32| surf.y + (v * surf.scale).round() as i32;
        Some(RECT { left: x(r.x), top: y(r.y), right: x(r.x + r.w), bottom: y(r.y + r.h) })
    }

    /// 图标可能在鼠标不动时消失、换位或更新文字。
    pub fn sync_tray_tip(&mut self, from: TrayFrom) {
        let Some(h) = self.bar.on_tray.as_ref().filter(|h| h.from == from) else { return };
        let Some(anchor) = self.tray_anchor(from, h.key) else { return self.tray_hover(from, None) };
        if !h.ready { return; }
        let text = {
            let icons = tray::ICONS.lock().unwrap();
            let text = icons.iter().find(|i| (i.hwnd, i.uid) == h.key).and_then(tray::Icon::tooltip);
            if h.bubble.as_ref().is_some_and(|(old, r, _)| Some(old.as_str()) == text && *r == anchor) { return; }
            text.map(str::to_owned)
        };
        let h = self.bar.on_tray.as_mut().unwrap();
        let Some(text) = text else { h.bubble = None; return };

        let (g, s) = (&self.g, self.scale);
        let width = ((self.screen.right - self.screen.left) as f32 / s - 24.0).clamp(32.0, 340.0);
        let lines: Vec<_> = text.lines().flat_map(|l| crate::panel::wrap(g, l, 12.5, width, 8)).take(8).collect();
        let tw = lines.iter().map(|l| g.width(l, 12.5, false)).fold(0.0_f32, f32::max).ceil().min(width);
        let (w, height) = (((tw + 22.0) * s).ceil() as i32, ((lines.len() as f32 * 18.0 + 12.0) * s).ceil() as i32);
        let (x, y) = position(self.screen, anchor, w, height, (5.0 * s).round() as i32, self.cfg.low());
        let mut surf = match h.bubble.take() {
            Some((_, _, surf)) => surf,
            None => {
                let Ok(surf) = Surface::bare(SURF_CLASS, false, s) else { return };
                surf.pass();
                surf
            }
        };
        surf.place(x, y, w, height);
        surf.draw(g, |g| {
            let b = R::new(0.0, 0.0, w as f32 / s, height as f32 / s).inset(1.0);
            g.fill(b, 8.0, rgba(if g.dark { 0x29292C } else { 0xFAFAFC }, 0.98));
            g.stroke(b.inset(0.5), 7.5, g.line(), 1.0);
            for (n, line) in lines.iter().enumerate() {
                g.text(line, R::new(11.0, 6.0 + n as f32 * 18.0, tw, 18.0), 12.5, false, Al::L, g.fg());
            }
        });
        surf.raise();
        h.bubble = Some((text, anchor, surf));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tray_tip_stays_on_its_screen() {
        let screen = RECT { left: -1920, top: -100, right: 0, bottom: 980 };
        let top = RECT { left: -1920, top: -100, right: -1880, bottom: -60 };
        let bottom = RECT { left: -40, top: 940, right: 0, bottom: 980 };
        for above in [false, true] {
            assert_eq!(position(screen, top, 240, 48, 5, above), (-1920, -55));
            assert_eq!(position(screen, bottom, 240, 48, 5, above), (-240, 887));
        }
    }
}
