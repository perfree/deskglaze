//! Public island v1. Providers receive a read-only projection. Native actions,
//! per-plugin canvases, overflow pages, focus and urgent alerts stay with the host.
use super::{Host, Level, ISLE_MUSIC};
use serde_json::{json, Value};

impl Host {
    pub fn activities(&self, expanded: bool) -> Vec<Value> {
        self.isle_line().into_iter().filter(|id| *id != ISLE_MUSIC).filter_map(|id| {
            let p = self.list.iter().find(|p|p.id==id && !p.too_new())?;
            let level = match p.island_level(expanded)? {
                Level::Passive=>"passive",Level::Active=>"active",Level::Urgent=>"urgent"
            };
            let line = p.isle_bar();
            Some(json!({"id":id,"level":level,"text":line.text,"sub":p.isle.as_ref().map(|s|&s.sub),
                "icon":format!("{:X}",line.icon),"color":line.color.map(|c|format!("#{c:06X}")),
                "value":line.value,"canvas":!p.isle_draw().is_empty()}))
        }).collect()
    }
    // Keep the last rendered revision while the same view refreshes. Native
    // hit regions stay disabled until the provider catches up.
    pub fn island_frame(&self) -> Option<&std::sync::Arc<super::Frame>> {
        self.isle()?
            .ext
            .frame()
            .filter(|f| f.rev == self.island_rev || Some(f.rev) == self.island_pending)
    }
    fn next_view(&mut self, view: (String, String, bool, u32, u32)) {
        // Several state changes may arrive before a single render completes.
        // Never advance the fallback to a revision that was only requested.
        self.island_pending = if !self.island_snapshot.is_empty() && self.island_view == view {
            self.island_frame().map(|f| f.rev)
        } else { None };
        self.island_view = view;
        self.island_rev = self.island_rev.wrapping_add(1);
    }

    pub fn publish_island(
        &mut self,
        focus: &str,
        open: bool,
        size: (f32, f32),
        surface: Option<Value>,
    ) {
        let Some(p) = self
            .isle()
            .filter(|p| p.may("island") && !p.js.is_empty() && self.live.has(&p.id))
        else {
            self.island_snapshot.clear();
            return;
        };
        let id = p.id.clone();
        let mut state = json!({"version":1,"provider":id,"activities":self.activities(open),"focus":focus,
            "expanded":open,"width":size.0.round(),"height":size.1.round()});
        if let Some(surface) = surface {
            state["surface"] = surface;
        }
        let mut payload = state.to_string();
        if self.island_snapshot == payload {
            return;
        }
        let surface=&state["surface"];
        let mut page = surface["page"].as_str().unwrap_or_default().to_string();
        if !open {
            // A neighbouring slot can change identity without changing focus or width.
            for item in ["parts","dots"].iter().flat_map(|key|surface[*key].as_array().into_iter().flatten()) {
                page.push_str(&format!("/{}:{}",item["kind"],item["id"]));
            }
            if let Some(kind)=surface["alert"]["kind"].as_str(){page.push_str(kind)}
        }
        self.next_view((
            focus.into(),
            page,
            open,
            size.0.round() as u32,
            size.1.round() as u32,
        ));
        self.island_snapshot = payload.clone();
        payload.pop();
        payload.push_str(&format!(",\"rev\":{}}}", self.island_rev));
        self.live.event(&id, "islandState", &payload);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin::{
        test_plugin as plug, Place, ISLE_ORDER, ISLE_PREFS, LEGACY_ISLE as ISLE, PROVIDER,
    };
    #[test]
    fn only_layer_peers_can_exchange_geometry() {
        assert!(!plug("isle", "api=11\npermissions=layer\nprovides=island-host").share_layers());
        assert!(!plug("separate", "api=11\npermissions=layer\nisolate=1").share_layers());
        assert!(!plug("other", "api=11").share_layers());
        assert!(plug("pet", "api=11\npermissions=layer").share_layers());
    }
    #[test]
    fn island_settings_after_the_legacy_limit_are_bounded() {
        let fields = (1..=65).map(|i| format!("set=k{i} | Slot {i} | switch 1\n")).collect::<String>();
        let p = plug("custom", &format!("api=10\nprovides=island-host\n{fields}flash_hist={{@k49}}"));
        assert_eq!(p.fields.len(), 64);
        assert!(p.ext.island.unwrap().enabled("hist"));
        assert_eq!(plug("other", &fields).fields.len(), 32);
    }

    #[test]
    fn island_options_and_preferences_are_independent() {
        let ini = "api=10\nopt_shape=1\nprovides=island-host\nflash_idle=1";
        for id in ["island", "custom"] {
            let p = plug(id, ini);
            let opts = p.ext.island.as_ref().unwrap();
            assert_eq!(opts.option("shape"), Some("1"));
            assert!(opts.enabled("idle") && !opts.enabled("hist"));
            assert!(!p.joins());
        }
        let c = crate::config::Config::parse(
            "set=island|:order|timer,old\nset=island|shape|1\nset=island|:provider|custom",
        );
        assert_eq!(c.val(ISLE_PREFS, ISLE_ORDER), Some("timer,old"));
        assert_eq!(c.val(ISLE_PREFS, PROVIDER), Some("custom"));
        assert_eq!(c.val(ISLE, "shape"), Some("1"));
        assert!(plug("other", "text=clock\nflash_hist=1")
            .ext
            .island
            .is_none());
    }

    #[test]
    fn idle_display_is_opt_in_and_frames_are_bounded() {
        for ini in [
            include_str!("../../examples/plugins/island-minimal/plugin.ini"),
            include_str!("../../examples/plugins/island-custom/plugin.ini"),
        ] {
            let mut p = plug("sample", ini);
            assert!(!p.ext.island.as_ref().unwrap().enabled("idle"));
            p.ext
                .apply(Some(json!({"frame":{"rev":2,"bodyHeight":9999,"controls":[
                    {"x":2,"y":0,"w":32,"h":20,"bind":"timer.60"},
                    {"x":2,"y":0,"w":32,"h":20,"bind":"timer.60","act":"double"},
                    {"x":2,"y":0,"w":-1,"h":20,"act":"bad"}
                ]}})));
            p.ext.apply(Some(json!({"commands":{}})));
            let f = p.ext.frame().unwrap();
            assert_eq!(f.body_height, Some(420.));
            assert_eq!(f.controls.len(), 1);
            assert_eq!(f.controls[0].bind, "timer.60");
        }
    }

    #[test]
    fn upgrade_prompt_only_for_official_manifest_only_installations() {
        for ini in ["place=island", "api=10\nprovides=island-host"] {
            assert!(plug("island",ini).needs_island_update());
            assert!(!plug("third-party",ini).needs_island_update());
        }
        assert!(!plug("island","api=10\nprovides=island-host\njs=main.js\npermissions=island").needs_island_update());
    }

    #[test]
    fn localized_defaults_never_override_explicit_idle_preference() {
        let ini = "api=10\nprovides=island-host\nset=idle | 显示 | switch 1\nset.en=idle | Visible | switch 1\nflash_idle={@idle}";
        for lang in ["en", "zh"] {
            for active in [false, true] {
                let saved = if active {
                    vec![("sample".into(), "idle".into(), "1".into())]
                } else {
                    vec![]
                };
                let p = crate::plugin::Plugin::parse_in(
                    lang,
                    "sample",
                    Default::default(),
                    ini.into(),
                    &saved,
                );
                assert_eq!(p.fields[0].def, "0");
                assert_eq!(p.ext.island.as_ref().unwrap().enabled("idle"), active);
            }
        }
    }

    #[test]
    fn pending_layout_never_leaks_to_another_page() {
        let mut h = Host::default();
        let view = |page: &str| (":tools".to_string(), page.to_string(), true, 480, 160);
        h.list.push(plug(ISLE, "api=10\nprovides=island-host"));
        h.next_view(view("timer"));
        h.island_snapshot = "first".into();
        h.list[0].ext.apply(Some(json!({"frame":{"rev":1,"bodyHeight":120}})));
        for _ in 0..3 {
            h.next_view(view("timer"));
            assert_eq!(h.island_frame().unwrap().rev, 1);
            assert_ne!(h.island_rev, 1);
        }
        h.list[0].ext.apply(Some(json!({"frame":{"rev":4,"bodyHeight":100}})));
        h.next_view(view("timer"));
        assert_eq!(h.island_frame().unwrap().rev, 4);
        h.next_view(view("home"));
        h.next_view(view("home"));
        assert!(h.island_frame().is_none());
    }

    #[test]
    fn only_selected_provider_receives_media_and_animation_updates() {
        let mut h = Host::default();
        h.list = vec![
            plug("a", "api=10\nprovides=island-host\nlyrics=online"),
            plug("b", "api=10\nprovides=island-host"),
        ];
        h.sets
            .push((ISLE_PREFS.into(), PROVIDER.into(), "b".into()));
        h.tick(Default::default(), false, false, false);
        assert_eq!(h.media_needs(), (true, true, false));
        assert_eq!(h.at(Place::Island).count(), 1);
        h.media_changed();
        assert!(h.list[0].next.is_none() && h.list[1].next.is_some());
        h.list[1].on = false;
        h.tick(Default::default(), false, false, false);
        assert_eq!(h.media_needs(), (true, true, true));
    }

    #[test]
    fn changing_provider_preserves_activity_state_and_order() {
        let mut h = Host::default();
        h.list = vec![
            plug(ISLE, "place=island"),
            plug(
                "other",
                include_str!("../../examples/plugins/island-custom/plugin.ini"),
            ),
            plug("old", "place=island"),
            plug("tool", "api=10\ncontribute=island:focus"),
            plug("off", "island=1"),
        ];
        h.list[2].bar.text = "old entry".into();
        h.list[3].put_isle(crate::panel::isle("focus | level=urgent value=70"), true, 0);
        h.list[4].put_isle(crate::panel::isle("private"), true, 0);
        h.list[4].isle_ok = false;
        h.sets.push((
            ISLE_PREFS.into(),
            ISLE_ORDER.into(),
            "tool,:music,old".into(),
        ));
        assert_eq!(h.isle().unwrap().id, ISLE);
        let before = h.activities(false);
        assert_eq!(before.len(), 2);
        assert_eq!(before[0]["level"], "urgent");
        assert_eq!(before[0]["value"], 70);
        assert_eq!(before[1]["level"], "passive");
        h.sets
            .push((ISLE_PREFS.into(), PROVIDER.into(), "other".into()));
        assert_eq!(h.isle().unwrap().id, "other");
        assert_eq!(h.activities(false), before);
        h.list[1].api = 999;
        assert_eq!(h.isle().unwrap().id, ISLE);
        h.list[0].on = false;
        assert!(h.isle().is_none());
        h.list[1].api = 10;
        assert_eq!(h.activities(true), before);
        h.list[3].put_isle(None, true, 0);
        assert_eq!(h.activities(true).len(), 1);
    }

    #[test]
    fn expanded_only_never_promotes_a_page_to_a_capsule_dot_or_alert() {
        let mut h = Host::default();
        h.list.push(plug("lesson", "api=10\nisland_expanded=1\npanel=custom"));
        h.list.push(plug("normal", "island=1"));
        h.list[1].put_isle(crate::panel::isle("normal | level=passive"), true, 0);
        for level in ["passive", "active", "urgent"] {
            let entry = crate::panel::isle(&format!("lesson | level={level} bare=1"));
            assert!(!h.list[0].put_isle(entry, true, 0));
            assert_eq!(h.list[0].island_level(false), None);
            assert_eq!(h.activities(false).len(), 1);
            assert_eq!(h.activities(false)[0]["id"], "normal");
            assert_eq!(h.activities(true).len(), 2);
            assert_eq!(h.activities(true)[0]["id"], "lesson");
            assert_eq!(h.activities(true)[0]["level"], level);
        }
        h.list[0].isle_ok = false;
        assert_eq!(h.activities(true).len(), 1);
        assert!(!plug("disabled", "island_expanded=0").joins());
    }

    #[test]
    fn one_runtime_multiple_surfaces() {
        let mut p = plug(
            "monitor",
            include_str!("../../examples/plugins/workbench/plugin.ini"),
        );
        assert!(p.has_dock() && p.joins() && p.shape.is_some() && p.place == Place::Bar);
        let Some(crate::live::Msg {
            what: crate::live::What::Out(out),
            ..
        }) = crate::live::parse(
            r#"{"t":"out","id":"monitor","bar":{"text":"CPU"},"extra":{"dock":{"memory":{"text":"RAM","value":122}}},"island":{"text":"task","draw":["circle 8 8 4 accent"]}}"#,
        )
        else {
            panic!()
        };
        p.put(*out, true);
        assert_eq!(p.bar.text, "CPU");
        let dock = p.ext.dock_line.as_ref().unwrap();
        assert_eq!(dock.text, "RAM");
        assert_eq!(dock.value, Some(100));
        assert!(!p.isle_draw().is_empty());
        assert_eq!(p.ext.commands().count(), 1);
    }

    #[test]
    fn dock_fill_skips_plugins_with_their_own_dock_item() {
        let mut p = plug("desktop", "api=10\ncontribute=bar:desktop\ncontribute=dock:desktop");
        p.on = true;
        p.bar.icon = 0xE7F4;
        assert!(p.visible() && p.has_dock());
        assert!(!p.fill_dock());
        p.ext.hide_dock = true;
        assert!(p.fill_dock());
        p.ext.hide_bar = true;
        assert!(!p.fill_dock());
    }

    #[test]
    fn two_surfaces_have_independent_order_and_visibility() {
        let mut h = Host::default();
        let m = "api=10\ncontribute=dock:d\ncontribute=bar:b";
        h.list = vec![plug("alpha", m), plug("beta", m)];
        let enabled = ["alpha".to_string(), "beta".to_string()];
        h.set(&[(":dock".into(), ":order".into(), "beta,alpha".into())]);
        assert_eq!(h.dock_order(&enabled), [1, 0]);
        assert_eq!(h.lineup(&enabled, Place::Bar), [0, 1]);
        h.set(&[("beta".into(), ":dock".into(), "0".into())]);
        assert_eq!(h.dock_order(&enabled), [0]);
        assert_eq!(h.lineup(&enabled, Place::Bar), [0, 1]);
    }
    #[test]
    fn newer_runs_invalidate_old_tasks() {
        let mut p = plug("generation-test", "run=sample");
        p.reset();
        let old = p.task("refresh", "");
        p.reset();
        assert_ne!(p.generation, old.generation);
        assert!(!p.busy);
    }
    #[test]
    fn replacement_uses_user_order_and_falls_back() {
        let mut h = Host::default();
        h.list = vec![plug("a", "replaces=clock"), plug("z", "replaces=clock")];
        for p in &mut h.list {
            p.bar.text = "clock".into();
        }
        let mut c = crate::config::Config::default();
        c.plugins = vec!["z".into(), "a".into()];
        assert_eq!(h.replacement(&c, "clock"), Some(1));
        h.list[1].bar.text.clear();
        assert_eq!(h.replacement(&c, "clock"), Some(0));
    }
}
