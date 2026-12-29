//! 原生任务栏插件共用一个 Shell_TrayWnd。始终只移动这一个宿主，
//! 其余顶栏由 DWM 镜像子窗口所在的矩形，不复制插件或截取桌面。
use crate::{app::App, bar::Bar, fade::Thumb, tray};
use windows::Win32::{Foundation::{HWND, RECT}, Graphics::Dwm::*};

pub fn crop(rects: &[RECT], height: i32) -> Option<RECT> {
    let left = rects.iter().map(|r| r.left).min()?;
    let right = rects.iter().map(|r| r.right).max()?;
    (right > left && height > 0).then_some(RECT { left, top: 0, right, bottom: height })
}

fn destination(host: tray::SlotHost, origin: (i32, i32), width: f32) -> Option<RECT> {
    let right = host.slot_right - origin.0;
    let left = right - (width * host.scale).round() as i32;
    let top = host.bar.top - origin.1;
    let bottom = host.bar.bottom - origin.1;
    (left < right && top < bottom).then_some(RECT { left, top, right, bottom })
}

#[derive(Default)]
pub struct Slot {
    pub host: Option<tray::SlotHost>,
    mirror: Option<(HWND, Thumb)>,
}

impl Slot {
    fn render(&mut self, bar: HWND, origin: (i32, i32), src: HWND, state: &tray::SlotState) {
        let dest = self.host.and_then(|s| destination(s, origin, state.total_w));
        let (Some(rc), Some(from)) = (dest, state.crop) else { self.mirror = None; return };
        if src.0.is_null() { self.mirror = None; return; }
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: rc, rcSource: from, fVisible: true.into(), opacity: 255, ..Default::default()
        };
        if let Some((dest, thumb)) = &mut self.mirror {
            if *dest == bar && thumb.src() == src && thumb.update(props) { return; }
        }
        self.mirror = None;
        if let Ok(id) = unsafe { DwmRegisterThumbnail(bar, src) } {
            let mut thumb = Thumb::new(id, src, Default::default());
            if thumb.update(props) { self.mirror = Some((bar, thumb)); }
        }
    }
}

fn included(target: &str, id: &str, home: bool, present: bool) -> bool {
    target.is_empty() || target == id || !present && home
}

impl App {
    pub fn slot_here(&self) -> bool {
        self.slot_on(&self.id, !self.away())
    }

    pub(crate) fn slot_on(&self, id: &str, home: bool) -> bool {
        let target = self.cfg.slot_screen.as_str();
        included(target, id, home, target.is_empty() || self.id == target || self.rest.iter().any(|v| v.id == target))
    }

    pub fn place_slot(&mut self, host: Option<tray::SlotHost>) {
        if host.is_none() && self.bar.slot.host.is_none() && self.bar.slot.mirror.is_none()
            && !self.plugins.has_slots() { return; }
        self.bar.slot.host = host;
        // each() 会把正在绘制的屏与主位交换，选宿主前必须恢复稳定的视图顺序。
        self.home(|a| a.sync_slot_bars());
    }

    pub fn sync_slot_bars(&mut self) {
        let enabled = self.cfg.tray_host && self.plugins.has_slots();
        let target = &self.cfg.slot_screen;
        let present = target.is_empty() || self.id == *target || self.rest.iter().any(|v| v.id == *target);
        let bars = std::iter::once((&self.id, &self.bar, self.full))
            .chain(self.rest.iter().map(|v| (&v.id, &v.bar, v.full)));
        let owner = bars.enumerate().find_map(|(i, (id, bar, full))| {
            let host = bar.slot.host?;
            (enabled && host.visible && !full && bar.surf.shown.get() && included(target, id, i == 0, present))
                .then_some((&bar.surf, host))
        });
        tray::set_slot_host(owner);
        let owner = owner.map(|(s, _)| s.hwnd);
        if owner.is_some() { tray::raise_slot_owner(); }
        let source = tray::own();
        let state = tray::slot_snap();
        let update = |bar: &mut Bar| {
            let s = &bar.surf;
            if !target.is_empty() || !s.shown.get() || !state.shown || owner.is_none_or(|h| h == s.hwnd) {
                bar.slot.mirror = None;
            } else {
                bar.slot.render(s.hwnd, (s.x, s.y), source, &state);
            }
        };
        update(&mut self.bar);
        for v in &mut self.rest { update(&mut v.bar); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_or_one_with_unplug_fallback() {
        assert!(included("", "left", false, true));
        assert!(included("right", "right", false, true));
        assert!(!included("right", "left", true, true));
        assert!(included("right", "left", true, false));
        assert!(!included("right", "other", false, false));
    }
    #[test]
    #[ignore = "requires a Windows desktop with DWM"]
    fn live_slot_mirror_lifecycle() {
        use windows::{core::w, Win32::UI::WindowsAndMessaging::*};
        unsafe {
            let window = |ex| CreateWindowExW(ex, w!("STATIC"), w!(""), WS_POPUP | WS_CLIPCHILDREN,
                0, 0, 640, 48, None, None, None, None).unwrap();
            let src = window(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
            let dst = window(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED);
            let mut slot = Slot { host: Some(tray::SlotHost { bar: RECT { left: 0, right: 640, top: 0, bottom: 48 },
                visible: true, scale: 1.5, slot_right: 480 }), ..Default::default() };
            let mut st = tray::SlotState { total_w: 80.0, shown: true,
                crop: Some(RECT { left: 200, right: 320, top: 0, bottom: 48 }), ..Default::default() };
            slot.render(dst, (0, 0), src, &st);
            let registered = slot.mirror.is_some();
            st.crop = None;
            slot.render(dst, (0, 0), src, &st);
            let released = slot.mirror.is_none();
            let _ = DestroyWindow(dst);
            let _ = DestroyWindow(src);
            assert!(registered && released);
        }
    }
    #[test]
    fn crop_does_not_include_the_rest_of_the_proxy() {
        assert_eq!(crop(&[], 30), None);
        let rects = [RECT { left: 790, right: 820, top: 3, bottom: 23 },
            RECT { left: 660, right: 780, top: 1, bottom: 28 }];
        assert_eq!(crop(&rects, 30), Some(RECT { left: 660, right: 820, top: 0, bottom: 30 }));
    }
    #[test]
    fn destination_uses_target_dpi_and_local_coordinates() {
        let host = tray::SlotHost { bar: RECT { left: -2500, top: -80, right: -60, bottom: -24 },
            slot_right: -300, visible: true, scale: 1.75 };
        assert_eq!(destination(host, (-2560, -90), 100.0),
            Some(RECT { left: 2085, top: 10, right: 2260, bottom: 66 }));
        assert!(destination(host, (0, 0), 0.0).is_none());
    }
}
