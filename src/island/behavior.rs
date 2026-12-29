//! Optional provider policies. Keep native hit testing in sync with the visible surface.
use super::*;

pub(super) fn cursor() -> POINT {
    #[cfg(feature = "shot")]
    if let Some((x, y)) = *crate::shot::CURSOR.lock().unwrap() {
        return POINT { x, y };
    }
    let mut p = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    p
}

#[derive(Default, PartialEq, Debug)]
pub(super) struct Context {
    pub maximized: bool,
    pub covered: bool,
    pub app: String,
    pub pass: bool,
}

fn passes(mode: u32, blocked: bool, shift: bool) -> bool {
    mode == 2 && blocked && !shift
}

fn matches_app(names: &str, app: &str) -> bool {
    !app.is_empty()
        && names
            .split([',', '，', ';'])
            .any(|n| n.trim().eq_ignore_ascii_case(app))
}

impl App {
    pub(super) fn island_context(&self) -> Context {
        let mut ctx = Context::default();
        let mode = self.isle_opt("avoid");
        let rules = self.isle_option("avoid_apps");
        if mode == 0 && rules.is_empty() && self.isle_opt("context") != 1 {
            return ctx;
        }
        let Some(w) = self.active().filter(|w| w.mon == self.mon && !w.away) else {
            return ctx;
        };
        let h = tasks::hw(w.hwnd);
        if unsafe { IsIconic(h).as_bool() || !IsWindowVisible(h).as_bool() } {
            return ctx;
        }
        ctx.maximized = unsafe { IsZoomed(h).as_bool() };
        let mid = self.screen.left + (self.screen.right - self.screen.left) / 2;
        let half = (LINE_BOX.0 * self.scale * 0.5) as i32;
        let bottom = self.screen.top + (self.isle_h() * self.scale).ceil() as i32;
        ctx.covered = crate::app::visible_rect(h).is_some_and(|r| {
            r.left < mid + half
                && r.right > mid - half
                && r.bottom > self.screen.top
                && r.top < bottom
        });
        if self.plugins.isle().is_some_and(|p| p.may("window")) {
            ctx.app = std::path::Path::new(&w.exe)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
        }
        let blocked = ctx.maximized || ctx.covered || matches_app(rules, &ctx.app);
        ctx.pass = passes(
            mode,
            blocked,
            unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) } < 0,
        );
        ctx
    }

    pub(super) fn avoid_window(&self) -> bool {
        let ctx = &self.isle.context;
        (matches!(self.isle_opt("avoid"), 1 | 2) && (ctx.maximized || ctx.covered))
            || matches_app(self.isle_option("avoid_apps"), &ctx.app)
    }

    pub(super) fn update_input(&mut self) {
        let Some(i) = &mut self.island else { return };
        let pass =
            self.isle.context.pass && !i.open && i.over.is_none() && !i.peek && i.flash.is_none();
        if i.passing == pass {
            return;
        }
        let hwnd = i.surf.hwnd;
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            let mask = WS_EX_TRANSPARENT.0 as i32;
            SetWindowLongW(
                hwnd,
                GWL_EXSTYLE,
                if pass { style | mask } else { style & !mask },
            );
        }
        i.passing = pass;
        if pass {
            i.mouse = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pass_through_requires_opt_in_and_has_an_escape() {
        assert!(passes(2, true, false));
        assert!(!passes(2, true, true));
        assert!(!passes(2, false, false));
        assert!(!passes(1, true, false));
        assert!(!passes(0, true, false));
        assert!(matches_app("Code.exe， chrome.exe", "CHROME.EXE"));
        assert!(!matches_app("vscode.exe", "code.exe"));
        assert!(!matches_app("", ""));
    }
}
