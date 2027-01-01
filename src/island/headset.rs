use super::*;
use crate::bluetooth::headsets::{Headset, Monitor};

fn is_headset(f: &Flash) -> bool {
    matches!(f, Flash::Msg(_, _, _, _, Some(Act::Isle(Do::Headset))))
}

pub(super) fn alert(h: &Headset) -> Flash {
    let b = h.battery;
    let mut parts = Vec::new();
    for (name, part) in [
        (t!("island.bud.left"), b.left),
        (t!("island.bud.right"), b.right),
        (t!("island.bud.case"), b.case),
        (t!("island.headset"), b.single),
    ] {
        if let Some(c) = part {
            parts.push(format!("{name} {}%{}", c.level, if c.charging { "⚡" } else { "" }));
        }
    }
    let detail = if parts.is_empty() { t!("island.headset").into() } else { parts.join("   ") };
    Flash::Msg(0xE7F6, 0x3486CB, h.name.clone(), detail, Some(Act::Isle(Do::Headset)))
}

impl App {
    pub(super) fn sync_headsets(&mut self) {
        let wanted = self.island.is_some()
            && self.module_on("show_audio") && self.feat("headset")
            && self.plugins.isle().is_some_and(|p| p.may("devices") && p.may("audio") && p.may("island"));
        if !wanted {
            self.isle.headsets = None;
            self.isle.headset = None;
            self.isle.headset_ready = false;
            if let Some(i) = &mut self.island {
                i.wait.retain(|(f, _, _)| !is_headset(f));
                if i.flash.as_ref().or(i.tip.as_ref()).is_some_and(|(f, _)| is_headset(f)) {
                    i.flash = None;
                    i.tip = None;
                    self.untimer(T_FLASH);
                    self.isle_next();
                }
            }
        } else if self.isle.headsets.is_none() {
            self.isle.headsets = Monitor::start();
        }
    }

    pub(crate) fn refresh_headsets(&self) {
        if let Some(watch) = &self.isle.headsets {
            watch.refresh();
        }
    }

    pub(super) fn headset_tick(&mut self) {
        let Some(new) = self.isle.headsets.as_ref().and_then(Monitor::snapshot) else { return };
        let ready = std::mem::replace(&mut self.isle.headset_ready, true);
        if new == self.isle.headset {
            return;
        }
        let old = std::mem::replace(&mut self.isle.headset, new);
        let h = self.isle.headset.as_ref();
        let connected = h.is_some_and(|h| old.as_ref().is_none_or(|o| (o.id, &o.name) != (h.id, &h.name)));
        let announce = ready && connected && self.feat("device") && !self.cfg.dnd;
        let Some(i) = &mut self.island else { return };
        // 断开时立即撤回排队的设备提示。等待期间电量也可能已更新。
        i.wait.retain_mut(|(f, _, _)| {
            if !is_headset(f) {
                return true;
            }
            if connected || h.is_none() {
                return false;
            }
            if let Some(h) = h {
                *f = alert(h);
            }
            true
        });
        let current = i.flash.as_mut().or(i.tip.as_mut());
        if let Some((f, _)) = current.filter(|(f, _)| is_headset(f)) {
            // 广播晚于连接事件时原位更新，不重新开始计时。
            let Some(h) = h else {
                self.untimer(T_FLASH);
                return self.isle_flash_end();
            };
            *f = alert(h);
            self.island_update();
        } else if announce {
            if let Some(h) = h {
                self.island_flash(alert(h));
            }
        } else if i.open && self.stage().0 == A::Sound {
            self.island_update();
        }
    }
}
