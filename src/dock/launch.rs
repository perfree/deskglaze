//! 固定应用的启动设置。编辑期间只修改草稿，不触碰原快捷方式。
use super::{Item, K};
use crate::app::App;
use crate::config::{Config, Pin};
use crate::gfx::{rgba, Al, Gfx, R};
use crate::input::{Cursor, Edit};
use crate::popup::{Act, Kind, Popup, M};
use crate::tasks;

impl Item {
    pub fn matches_pin(&self, p: &Pin) -> bool {
        self.target == p.target && self.args == p.args && self.cwd == p.cwd
    }

    pub fn can_edit_launch(&self, exe: &str) -> bool {
        if self.k != K::App || !self.pinned || self.folder() { return false; }
        let target = self.target.strip_prefix("runas:").unwrap_or(&self.target);
        if let Some(id) = target.strip_prefix(crate::launcher::PREFIX) {
            // 应用面板里固定的桌面应用以 AppsFolder 标识保存，归组键是程序路径。
            return !id.contains('!') && self.key.to_ascii_lowercase().ends_with(".exe");
        }
        let path = target.to_ascii_lowercase();
        !path.contains("://") && (path.ends_with(".exe") || path.ends_with(".lnk") && exe.to_ascii_lowercase().ends_with(".exe"))
    }

    pub fn launch_act(&self) -> Act {
        if self.args.is_empty() && self.cwd.is_empty() { Act::Launch(self.target.clone(), String::new()) }
        else { Act::LaunchPin(self.target.clone(), self.args.clone(), self.cwd.clone()) }
    }

    pub(super) fn with_file(&self, file: &str) -> String {
        if self.args.is_empty() { format!("\"{file}\"") } else { format!("{} \"{file}\"", self.args) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field { Args, Directory, Name }

impl Field {
    pub fn next(self) -> Self { match self { Self::Args => Self::Directory, Self::Directory => Self::Args, Self::Name => Self::Name } }
}

#[derive(Clone, Debug)]
pub struct Draft {
    original: Pin,
    alias: String,
    args: String,
    cwd: String,
    pub focus: Field,
    error: Option<&'static str>,
}

impl Draft {
    pub fn new(pin: Pin) -> Self {
        Self { args: pin.args.clone(), cwd: pin.cwd.clone(), alias: pin.alias.clone(), original: pin, focus: Field::Args, error: None }
    }

    pub fn rename(pin: Pin) -> Self {
        Self { focus: Field::Name, ..Self::new(pin) }
    }

    fn edit(&mut self, cursor: &Cursor, action: Edit) {
        self.error = None;
        let value = match self.focus { Field::Args => &mut self.args, Field::Directory => &mut self.cwd, Field::Name => &mut self.alias };
        cursor.edit(value, action, if self.focus == Field::Name { 64 } else { 32767 });
    }

    fn save(&self, cfg: &mut Config, write: impl FnOnce(&Config) -> bool) -> Result<(), &'static str> {
        let dir = self.cwd.trim();
        let dir = dir.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(dir);
        if self.focus != Field::Name && !dir.is_empty() {
            let path = tasks::env_path(dir);
            if !std::path::Path::new(&path).is_absolute() || path.contains(['|', '"', '<', '>', '*', '\n', '\r']) {
                return Err(t!("launch.invalid"));
            }
        }
        // 面板打开时可能切换了布局。用原固定项核对，避免覆盖另一个应用的设置。
        let Some(index) = cfg.pins.iter().position(|p| p == &self.original) else { return Err(t!("launch.changed")); };
        let pin = &mut cfg.pins[index];
        if self.focus == Field::Name {
            pin.alias = self.alias.replace(['\n', '\r'], " ").trim().to_owned();
            if pin.alias == pin.name { pin.alias.clear(); }
        } else {
            pin.args = self.args.trim().to_owned();
            pin.cwd = dir.into();
        }
        if *pin != self.original && !write(cfg) {
            cfg.pins[index] = self.original.clone();
            return Err(t!("launch.failed"));
        }
        Ok(())
    }
}

impl App {
    pub fn edit_launch(&mut self, action: Edit) {
        let Some(Popup { kind: Kind::LaunchSettings(d), cursor, .. }) = &mut self.pop else { return };
        d.edit(cursor, action);
        self.draw_pop();
        self.apps_focus();
    }

    pub fn launch_action(&mut self, act: &Act) {
        let Some(Popup { kind: Kind::LaunchSettings(d), cursor, .. }) = &mut self.pop else { return };
        match act {
            Act::LaunchCancel => return self.close_pop(),
            Act::LaunchSave => match d.save(&mut self.cfg, Config::save) {
                Ok(()) => { self.close_pop(); self.sync_dock(); return; }
                Err(error) => d.error = Some(error),
            },
            Act::LaunchReset => {
                if d.focus == Field::Name {
                    d.alias.clear();
                } else {
                    d.args.clear();
                    d.cwd.clear();
                    d.focus = Field::Args;
                }
                d.error = None;
                *cursor = Cursor::default();
            }
            Act::LaunchField(field) if *field != d.focus => {
                d.focus = *field;
                *cursor = Cursor::default();
            }
            _ => return,
        }
        self.draw_pop();
        self.apps_focus();
    }

    pub fn launch_settings(&self, g: &Gfx, p: &Popup, d: &Draft, hits: &mut Vec<(R, Act)>) -> (f32, f32, f32) {
        let w = 480.0;
        let (x, width) = (M + 20.0, w - 40.0);
        let rename = d.focus == Field::Name;
        let title = if rename { t!("dock.rename") } else { t!("launch.title") };
        g.text(title, R::new(x, M + 14.0, width, 25.0), 16.0, true, Al::L, g.fg());
        g.text(&d.original.name, R::new(x, M + 39.0, width, 20.0), 12.5, false, Al::L, g.fg2());
        let target = &d.original.target;
        let link = target.to_ascii_lowercase().ends_with(".lnk") || target.starts_with(crate::launcher::PREFIX);
        let args = if link { t!("launch.extra") } else { t!("launch.args") };
        let fields = [(Field::Name, t!("dock.alias"), &d.alias, 70.0), (Field::Args, args, &d.args, 70.0), (Field::Directory, t!("launch.dir"), &d.cwd, 139.0)];
        for (field, label, text, y) in fields {
            if (field == Field::Name) != rename { continue; }
            let on = field == d.focus;
            g.text(label, R::new(x, M + y, width, 20.0), 12.5, true, Al::L, g.fg());
            let r = R::new(x, M + y + 24.0, width, 32.0);
            g.fill(r, 7.0, g.track());
            if on { g.stroke(r.inset(0.5), 6.5, g.accent, 1.6); }
            let area = R::new(x + 10.0, r.y, width - 20.0, r.h);
            if !on && field == Field::Directory && text.is_empty() {
                g.text(t!("launch.auto"), area, 12.5, false, Al::L, g.fg2());
            } else if !g.dry.get() {
                let cx = p.cursor.draw(g, text, area, 13.0, false, on);
                if on { self.caret.set((cx, r.y + 6.0)); }
            }
            hits.push((r, Act::LaunchField(field)));
        }
        let offset = if rename { 69.0 } else { 0.0 };
        let note = d.error.unwrap_or_else(|| if rename { t!("dock.rename.note") } else { t!("launch.note") });
        let color = if d.error.is_some() { rgba(0xe25448, 1.0) } else { g.fg2() };
        g.text(note, R::new(x, M + 201.0 - offset, width, 22.0), 11.5, false, Al::L, color);
        for (label, act, left, span) in [
            (if rename { t!("dock.rename.reset") } else { t!("set.reset") }, Act::LaunchReset, x, 124.0),
            (t!("island.cancel"), Act::LaunchCancel, x + width - 178.0, 84.0),
            (t!("set.slot.save"), Act::LaunchSave, x + width - 84.0, 84.0),
        ] {
            let r = R::new(left, M + 237.0 - offset, span, 32.0);
            let primary = matches!(act, Act::LaunchSave);
            if primary { g.fill(r, 8.0, g.accent); }
            else if matches!(act, Act::LaunchCancel) { g.fill(r, 8.0, g.track()); }
            p.hover(g, r, 8.0, r.has(p.mouse.0, p.mouse.1));
            g.text(label, r, 12.5, primary, Al::C, if primary { rgba(0xffffff, 1.0) } else { g.fg() });
            hits.push((r, act));
        }
        (w, 287.0 - offset, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::groups::app;

    #[test]
    fn launch_settings_only_for_pinned_desktop_apps() {
        let mut it = app("editor", "");
        assert!(it.can_edit_launch(""));
        it.pinned = false;
        assert!(!it.can_edit_launch(""));
        it.pinned = true;
        for target in [r"C:\Link.lnk", "site.url", "https://example.com/example.exe", r"shell:AppsFolder\Store!App", "shell:RecycleBinFolder"] {
            it.target = target.into();
            assert!(!it.can_edit_launch(""), "{target}");
        }
        it.target = r"shell:AppsFolder\Editor".into();
        it.key = r"c:\app\editor.exe".into();
        assert!(it.can_edit_launch(""));
        it.target = "Editor.LNK".into();
        assert!(it.can_edit_launch("editor.EXE"));
        assert!(matches!(it.launch_act(), Act::Launch(..)));
        it.cwd = r"C:\Work".into();
        assert!(matches!(it.launch_act(), Act::LaunchPin(_, a, d) if a.is_empty() && d == it.cwd));
        it.args = "--profile dev".into();
        assert_eq!(it.with_file(r"C:\My files\test.rs"), r#"--profile dev "C:\My files\test.rs""#);
    }

    #[test]
    fn rename_preserves_launch_identity_and_original_name() {
        let mut cfg = Config::parse("pin=Editor|a.exe||icon.ico|1|C:\\app|--filter=a|b\npin=Other|b.exe");
        let original = cfg.pins.clone();
        let mut d = Draft::rename(original[0].clone());
        d.edit(&Cursor::default(), Edit::Insert(" 编辑器 | 1 "));
        assert!(d.save(&mut cfg, |_| false).is_err());
        assert_eq!(cfg.pins, original);
        d.save(&mut cfg, |_| true).unwrap();
        let mut cfg = Config::parse(&cfg.text());
        assert_eq!(cfg.pins[0].alias, "编辑器 | 1");
        let mut reset = Draft::rename(cfg.pins[0].clone());
        reset.alias.clear();
        reset.save(&mut cfg, |_| true).unwrap();
        assert_eq!(cfg.pins, original);
    }

    #[test]
    fn launch_settings_round_trip_and_reset() {
        let mut cfg = Config::parse("pin=A|a.exe|-x|i.ico|1\npin=B|a.exe|-y||1\n");
        let mut draft = Draft::new(cfg.pins[1].clone());
        let cursor = Cursor::default();
        let args = r#"--plugin "D:\插件 目录" --filter="a|b""#;
        draft.edit(&cursor, Edit::SelectAll);
        draft.edit(&cursor, Edit::Insert(args));
        draft.cwd = r#""%TEMP%\My Files""#.into();
        assert_eq!(cfg.pins[1].args, "-y");
        draft.save(&mut cfg, |_| true).unwrap();
        assert_eq!(cfg.pins[0].args, "-x");
        let pin = &cfg.pins[1];
        assert_eq!((&*pin.args, &*pin.cwd, &*pin.group), (args, r"%TEMP%\My Files", "1"));
        assert_eq!(Config::parse(&cfg.text()).pins, cfg.pins);
        let mut reset = Draft::new(pin.clone());
        reset.args.clear();
        reset.cwd.clear();
        reset.save(&mut cfg, |_| true).unwrap();
        assert!(cfg.text().contains("pin=B|a.exe|||1\n"));
        assert_eq!(Config::parse(&cfg.text()).pins, cfg.pins);
    }

    #[test]
    fn launch_settings_reject_invalid_directory_and_stale_pin_and_roll_back_on_error() {
        let mut cfg = Config::parse("pin=A|a.exe\n");
        let old = cfg.pins.clone();
        let mut draft = Draft::new(cfg.pins[0].clone());
        draft.args = "--flag".into();
        for invalid in ["relative", r"D:\bad|folder", r#""C:\work"#] {
            draft.cwd = invalid.into();
            assert!(draft.save(&mut cfg, |_| panic!()).is_err());
        }
        draft.cwd = r"D:\project".into();
        assert!(draft.save(&mut cfg, |_| false).is_err());
        assert_eq!(cfg.pins, old);
        cfg.pins[0].target = "b.exe".into();
        assert!(draft.save(&mut cfg, |_| panic!()).is_err());
        assert!(cfg.pins[0].args.is_empty());
    }
}
