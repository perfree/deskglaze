//! 自动隐藏的顶栏只观察指针。等到连续停留满指定时间才显示，不占用下层窗口的点击。
use crate::{app::{App, T_BAR_EDGE}, gfx::in_rect, *};
use std::{sync::Mutex, time::Instant};

#[derive(Clone, Copy, PartialEq)]
struct Area { id: isize, rect: RECT }

#[derive(Default)]
struct Edges {
    areas: Vec<Area>,
    // 只有一个系统指针。按下后清空计时，但保留所在区域，直到指针离开。
    inside: Option<isize>,
    since: Option<Instant>,
}

impl Edges {
    /// 只有进入新的边缘才需要通知界面线程，沿边移动不重置倒计时。
    fn sample(&mut self, pt: POINT, pressed: bool, now: Instant) -> bool {
        let id = self.areas.iter().find(|a| in_rect(pt, a.rect)).map(|a| a.id);
        let entered = self.inside != id;
        self.inside = id;
        if pressed || id.is_none() { self.since = None; return false; }
        if entered { self.since = Some(now); }
        entered
    }

    fn remove(&mut self, id: isize) {
        self.areas.retain(|a| a.id != id);
        if self.inside == Some(id) { self.inside = None; self.since = None; }
    }

    fn remaining(&self, now: Instant, delay: u32) -> Option<(isize, u32)> {
        let elapsed = now.saturating_duration_since(self.since?).as_millis();
        Some((self.inside?, (delay as u128).saturating_sub(elapsed) as u32))
    }
}

static EDGES: Mutex<Edges> = Mutex::new(Edges { areas: Vec::new(), inside: None, since: None });

/// 随屏幕的顶栏一起释放。缩放、布局变化和全屏切换都使旧的停留计时失效。
pub(crate) struct Edge(Area);

impl Drop for Edge {
    fn drop(&mut self) {
        let mut edges = EDGES.lock().unwrap();
        edges.remove(self.0.id);
        if edges.areas.is_empty() { crate::fx::bar_edges(false); }
    }
}

pub(super) fn track(slot: &mut Option<Edge>, hwnd: HWND, (x, y, w, h): (i32, i32, i32, i32)) {
    if w <= 0 || h <= 0 { *slot = None; return; }
    let area = Area { id: hwnd.0 as isize, rect: RECT { left: x, top: y, right: x + w, bottom: y + h } };
    if slot.as_ref().is_some_and(|edge| edge.0 == area) { return; }
    *slot = None;
    EDGES.lock().unwrap().areas.push(area);
    *slot = Some(Edge(area));
    crate::fx::bar_edges(true);
}

/// 鼠标线程不等待界面线程，不做窗口查询。漏掉的移动由原有的边缘轮询补检。
pub(crate) fn pointer(pt: POINT, pressed: bool) {
    let Ok(mut edges) = EDGES.try_lock() else { return };
    if !edges.sample(pt, pressed, Instant::now()) { return; }
    drop(edges);
    if let Some(&ui) = APP_CTL.get() {
        unsafe { let _ = PostMessageW(Some(HWND(ui as _)), WM_NOTE, WPARAM(NOTE_BAR_EDGE), LPARAM(0)); }
    }
}

impl App {
    /// 低级鼠标通知可能先于系统光标更新。以进入时刻安排定时器，到期再查真实位置。
    pub(crate) fn arm_bar_edge(&self) {
        let wait = EDGES.lock().unwrap().remaining(Instant::now(), self.cfg.bar_reveal_ms.round() as u32);
        if let Some((_, left)) = wait { self.timer(T_BAR_EDGE, left.max(1)); }
    }

    pub(crate) fn check_bar_edge(&mut self) {
        if crate::display_power::off() || !crate::dock::live_cursor() { return; }
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() { return; }
        let down = [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
            .iter().any(|key| unsafe { GetAsyncKeyState(key.0 as i32) } < 0);
        self.bar_edge_at(pt, down, Instant::now());
    }

    pub(crate) fn bar_edge_at(&mut self, pt: POINT, down: bool, now: Instant) {
        let (id, left) = {
            let mut edges = EDGES.lock().unwrap();
            edges.sample(pt, down, now);
            let Some(wait) = edges.remaining(now, self.cfg.bar_reveal_ms.round() as u32) else { return };
            wait
        };
        if left > 0 { self.timer(T_BAR_EDGE, left); return; }
        // 不盖住同一边缘上的灵动岛、Dock 或已打开的面板。
        if crate::dock::live_cursor() && crate::taskbar::pid_of(unsafe { WindowFromPoint(pt) }) == std::process::id() { return; }
        self.at_view(self.view_of(id), |a| {
            if a.bar.edge.as_ref().is_some_and(|e| e.0.id == id) { a.reveal_bar(); }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screens() -> Edges {
        Edges { areas: vec![
            Area { id: 1, rect: RECT { left: -100, top: 0, right: 0, bottom: 4 } },
            Area { id: 2, rect: RECT { left: 0, top: 0, right: 100, bottom: 4 } },
        ], ..Default::default() }
    }

    #[test]
    fn quick_pass_and_stale_timers_cannot_reveal_the_bar() {
        let mut e = screens();
        let t = Instant::now();
        let at = |ms| t + std::time::Duration::from_millis(ms);
        let p = POINT { x: 3, y: 0 };
        e.sample(p, false, t);
        assert_eq!(e.remaining(at(199), 200), Some((2, 1)));
        e.sample(POINT { x: 3, y: 5 }, false, at(199));
        assert_eq!(e.remaining(at(200), 200), None);
        e.sample(p, false, at(250));
        assert_eq!(e.remaining(at(250), 200), Some((2, 200)));
        assert_eq!(e.remaining(at(450), 200), Some((2, 0)));
        assert_eq!(e.remaining(at(451), 200), Some((2, 0)));
    }

    #[test]
    fn click_cancels_until_the_pointer_leaves() {
        let mut e = screens();
        let t = Instant::now();
        let p = POINT { x: 2, y: 1 };
        assert!(e.sample(p, false, t));
        assert!(!e.sample(p, true, t));
        assert!(!e.sample(p, false, t));
        assert_eq!(e.since, None);
        assert!(!e.sample(POINT { x: 2, y: 4 }, false, t));
        assert!(e.sample(p, false, t));
    }

    #[test]
    fn moving_along_an_edge_preserves_dwell_but_switching_screens_resets_it() {
        let mut e = screens();
        let t = Instant::now();
        let later = t + std::time::Duration::from_millis(100);
        assert!(e.sample(POINT { x: -10, y: 0 }, false, t));
        assert!(!e.sample(POINT { x: -1, y: 2 }, false, later));
        assert_eq!(e.since, Some(t));
        assert!(e.sample(POINT { x: 0, y: 2 }, false, later));
        assert_eq!(e.since, Some(later));
        e.remove(2);
        assert_eq!((e.inside, e.since), (None, None));
    }
}
