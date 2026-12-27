//! 桌面大垃圾桶：贴在桌面层的原生毛玻璃 3D 液态玻璃回收站组件。
//! 支持：
//! - 自定义生成的高清半透明 3D 玻璃空/满回收站图标（<data>/assets/bin_empty.png / bin_full.png）
//! - 144Hz 临界阻尼弹簧悬停缩放与上浮、拖拽文件悬停摇晃与发光圆环、投放文件吞咽脉冲与涟漪扩散动画
//! - 滚轮直接调透明度（±5%）、Ctrl+滚轮调大小（±12px）并显示 HUD 胶囊
//! - 拖动自由摆放并记忆位置（bin.state），右键原生毛玻璃菜单（打开/清空/透明度与大小预设/隐藏）
use crate::app::*;
use crate::gfx::*;
use crate::popup::*;
use crate::{config, tasks, SURF_CLASS};
use std::path::PathBuf;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, ReleaseCapture, SetCapture, VK_CONTROL};
use windows::Win32::UI::Shell::{DragAcceptFiles, SIID_RECYCLER, SIID_RECYCLERFULL};
use windows::Win32::UI::WindowsAndMessaging::{ChangeWindowMessageFilterEx, MSGFLT_ALLOW, WM_DROPFILES};

const DEFAULT_X: f32 = 2320.0;
const DEFAULT_Y: f32 = 960.0;
const BURST_SECS: f32 = 0.55;
const HUD_SECS: f32 = 1.3;

pub struct DeskBin {
    pub surf: Surface,
    pub at: (f32, f32),
    bmp_empty: Option<ID2D1Bitmap>,
    bmp_full: Option<ID2D1Bitmap>,
    pub hover: bool,
    pub pressed: bool,
    pub drag_over: bool,
    dragging: bool,
    moved: bool,
    grab: (f32, f32),
    pub full: bool,
    scale_cur: f32,
    scale_vel: f32,
    lift_cur: f32,
    hover_t: f32,
    wiggle_t: f32,
    wiggle_amp: f32,
    burst: Option<Instant>,
    hud: Option<(String, Instant)>,
    last: Instant,
    pub dirty: bool,
}

fn state_file() -> PathBuf { config::dir().join("bin.state") }
fn asset_file(name: &str) -> PathBuf { config::dir().join("assets").join(name) }

fn load_pos() -> Option<(f32, f32)> {
    let text = std::fs::read_to_string(state_file()).ok()?;
    let (x_s, y_s) = text.trim().split_once('|')?;
    let (x, y) = (x_s.trim().parse::<f32>().ok()?, y_s.trim().parse::<f32>().ok()?);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn save_pos(at: (f32, f32)) {
    let _ = std::fs::write(state_file(), format!("{:.1}|{:.1}\n", at.0, at.1));
}

fn win_dim(icon_sz: f32) -> f32 { (icon_sz * 1.38 + 32.0).ceil() }

fn load_icon(g: &Gfx, file: &str, full: bool) -> Option<ID2D1Bitmap> {
    let p = asset_file(file);
    if p.is_file() {
        if let Some((n, px)) = tasks::image_icon(&p.to_string_lossy(), 256) {
            if let Some(b) = g.bitmap(n, &px) { return Some(b); }
        }
    }
    let siid = if full { SIID_RECYCLERFULL } else { SIID_RECYCLER };
    tasks::stock_icon(siid).and_then(|(n, px)| g.bitmap(n, &px))
}

impl DeskBin {
    fn new(g: &Gfx, at: (f32, f32), full: bool, scale: f32) -> windows::core::Result<DeskBin> {
        let surf = Surface::new(g, SURF_CLASS, false, scale)?;
        surf.sink();
        crate::drop::watch(surf.hwnd, true);
        unsafe {
            DragAcceptFiles(surf.hwnd, true);
            for m in [WM_DROPFILES, 0x49] {
                let _ = ChangeWindowMessageFilterEx(surf.hwnd, m, MSGFLT_ALLOW, None);
            }
        }
        Ok(DeskBin {
            surf,
            at,
            bmp_empty: load_icon(g, "bin_empty.png", false),
            bmp_full: load_icon(g, "bin_full.png", true),
            hover: false,
            pressed: false,
            drag_over: false,
            dragging: false,
            moved: false,
            grab: (0.0, 0.0),
            full,
            scale_cur: 1.0,
            scale_vel: 0.0,
            lift_cur: 0.0,
            hover_t: 0.0,
            wiggle_t: 0.0,
            wiggle_amp: 0.0,
            burst: None,
            hud: None,
            last: Instant::now(),
            dirty: true,
        })
    }

    fn target_scale(&self) -> f32 {
        if self.drag_over { 1.22 }
        else if self.pressed { 0.92 }
        else if self.hover { 1.14 }
        else { 1.0 }
    }

    fn target_lift(&self) -> f32 {
        if self.drag_over { -10.0 }
        else if self.hover { -6.0 }
        else { 0.0 }
    }

    fn moving(&self) -> bool {
        let burst_on = self.burst.is_some_and(|t| t.elapsed().as_secs_f32() < BURST_SECS);
        let hud_on = self.hud.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs_f32() < HUD_SECS);
        let want_h = if self.hover || self.drag_over { 1.0 } else { 0.0 };
        self.dirty
            || self.drag_over
            || burst_on
            || hud_on
            || (self.scale_cur - self.target_scale()).abs() > 0.002
            || self.scale_vel.abs() > 0.004
            || (self.lift_cur - self.target_lift()).abs() > 0.05
            || (self.hover_t - want_h).abs() > 0.005
            || self.wiggle_amp > 0.01
    }
}

impl App {
    fn bin_full_hidden(&self, b: &DeskBin) -> bool {
        let s = self.scale;
        let dim = win_dim(self.cfg.bin_size);
        let cx = self.screen.left + ((b.at.0 + dim * 0.5) * s).round() as i32;
        let cy = self.screen.top + ((b.at.1 + dim * 0.5) * s).round() as i32;
        self.point_screen_full(cx, cy)
    }

    pub fn bin_sync(&mut self) {
        if self.away() { return; }
        if !self.cfg.desk_bin {
            self.desk_bin = None;
            return;
        }
        let full = tasks::bin_cached();
        let dim = win_dim(self.cfg.bin_size);
        let need_new = self.desk_bin.as_ref().is_none_or(|b| b.surf.scale != self.scale);
        if need_new {
            let pos = self
                .desk_bin
                .as_ref()
                .map(|b| b.at)
                .or_else(load_pos)
                .unwrap_or((DEFAULT_X, DEFAULT_Y));
            let clamped = crate::shelf::clamp_to_displays(self.screen, self.scale, pos.0, pos.1, dim, dim);
            if let Ok(b) = DeskBin::new(&self.g, clamped, full, self.scale) {
                self.desk_bin = Some(b);
            }
        } else if let Some(b) = &mut self.desk_bin {
            b.at = crate::shelf::clamp_to_displays(self.screen, self.scale, b.at.0, b.at.1, dim, dim);
            b.full = full;
            b.dirty = true;
        }
        self.bin_draw();
    }

    pub fn bin_rebuild(&mut self) {
        if self.away() { return; }
        let kept = self.desk_bin.take().map(|b| (b.at, b.full));
        if !self.cfg.desk_bin { return; }
        let (at, full) = kept.unwrap_or_else(|| (load_pos().unwrap_or((DEFAULT_X, DEFAULT_Y)), tasks::bin_cached()));
        if let Ok(b) = DeskBin::new(&self.g, at, full, self.scale) {
            self.desk_bin = Some(b);
            self.bin_draw();
        }
    }

    pub fn bin_redraw(&mut self) {
        if self.away() { return; }
        if let Some(b) = &mut self.desk_bin { b.dirty = true; }
        self.bin_draw();
    }

    pub fn bin_state_changed(&mut self, full: bool) {
        if self.away() { return; }
        if let Some(b) = &mut self.desk_bin {
            if b.full != full {
                b.full = full;
                b.burst = Some(Instant::now());
                b.last = Instant::now();
                b.dirty = true;
            }
        }
    }

    pub fn bin_follow(&mut self) {
        if self.away() { return; }
        let Some(hidden) = self.desk_bin.as_ref().map(|b| !self.cfg.desk_bin || self.bin_full_hidden(b)) else { return };
        let Some(b) = &mut self.desk_bin else { return };
        if hidden {
            if b.surf.shown.get() { b.surf.show(false); }
            return;
        }
        if !b.surf.shown.get() {
            b.dirty = true;
            self.bin_draw();
        } else {
            b.surf.follow();
        }
    }

    pub fn bin_moving(&self) -> bool {
        !self.away() && self.cfg.desk_bin && self.desk_bin.as_ref().is_some_and(|b| !self.bin_full_hidden(b) && b.moving())
    }

    pub fn bin_tick(&mut self) {
        if self.away() || !self.cfg.desk_bin { return; }
        if self.desk_bin.as_ref().is_none_or(|b| self.bin_full_hidden(b)) { return; }
        let Some(b) = &mut self.desk_bin else { return };
        if !b.moving() { return; }
        let dt = match b.last.elapsed().as_secs_f32() {
            e if e > 0.1 => 0.008,
            e => e.min(0.034),
        };
        b.last = Instant::now();

        // 临界阻尼弹簧：缩放
        let target_s = b.target_scale();
        let acc = (target_s - b.scale_cur) * 240.0 - b.scale_vel * 19.0;
        b.scale_vel += acc * dt;
        b.scale_cur += b.scale_vel * dt;
        if (target_s - b.scale_cur).abs() < 0.001 && b.scale_vel.abs() < 0.002 {
            b.scale_cur = target_s;
            b.scale_vel = 0.0;
        }

        // 平滑上浮、悬停显隐与拖拽摇晃
        let ease = 1.0 - (-dt / 0.06).exp();
        let target_l = b.target_lift();
        b.lift_cur += (target_l - b.lift_cur) * ease;
        if (target_l - b.lift_cur).abs() < 0.03 { b.lift_cur = target_l; }

        let target_h = if b.hover || b.drag_over { 1.0 } else { 0.0 };
        b.hover_t += (target_h - b.hover_t) * ease;
        if (target_h - b.hover_t).abs() < 0.003 { b.hover_t = target_h; }

        let target_w = if b.drag_over { 1.0 } else { 0.0 };
        b.wiggle_amp += (target_w - b.wiggle_amp) * (1.0 - (-dt / 0.09).exp());
        if b.wiggle_amp < 0.008 && !b.drag_over { b.wiggle_amp = 0.0; }
        if b.wiggle_amp > 0.0 { b.wiggle_t += dt * 11.5; }

        // 清理过期的 burst / hud
        if b.burst.is_some_and(|t| t.elapsed().as_secs_f32() >= BURST_SECS) { b.burst = None; }
        if b.hud.as_ref().is_some_and(|(_, t)| t.elapsed().as_secs_f32() >= HUD_SECS) { b.hud = None; }

        b.dirty = true;
        self.bin_draw();
    }

    pub fn bin_draw(&mut self) {
        if self.away() { return; }
        let Some(mut b) = self.desk_bin.take() else { return };
        if !self.cfg.desk_bin || self.bin_full_hidden(&b) {
            if b.surf.shown.get() { b.surf.show(false); }
            b.dirty = false;
            self.desk_bin = Some(b);
            return;
        }
        let s = self.scale;
        let q = self.screen;
        let icon_sz = self.cfg.bin_size;
        let dim = win_dim(icon_sz);
        let (pw, ph) = ((dim * s).round() as i32, (dim * s).round() as i32);
        let px = q.left + (b.at.0 * s).round() as i32;
        let py = q.top + (b.at.1 * s).round() as i32;
        b.surf.place(px, py, pw, ph);

        let burst_p = b.burst.map(|t| (t.elapsed().as_secs_f32() / BURST_SECS).clamp(0.0, 1.0));
        let burst_pulse = burst_p.map(|t| (t * std::f32::consts::PI).sin() * (1.0 - t) * 0.16).unwrap_or(0.0);
        let cur_scale = b.scale_cur + burst_pulse;
        let card_sz = icon_sz * 0.94 * cur_scale;
        let cx = dim / 2.0;
        let cy = dim / 2.0 - 8.0 + b.lift_cur;
        let card_r = R::new(cx - card_sz / 2.0, cy - card_sz / 2.0, card_sz, card_sz);
        let rad = card_sz * 0.28;
        let plate_alpha = (self.cfg.bin_alpha + b.hover_t * 0.08).clamp(0.04, 0.98);
        let look = (self.cfg.style, plate_alpha);
        b.surf.liquid.set(look.0 == config::LIQUID);
        b.surf.glass((look.0 < config::CLEAR).then_some(card_r), rad, self.cfg.blur);

        let deg = if b.wiggle_amp > 0.0 {
            (b.wiggle_t).sin() * 8.5 * b.wiggle_amp
        } else {
            0.0
        };
        let icon_op = (0.76 + self.cfg.bin_alpha * 0.24 + b.hover_t * 0.14).clamp(0.74, 1.0);
        let bmp = if b.full { b.bmp_full.as_ref().or(b.bmp_empty.as_ref()) } else { b.bmp_empty.as_ref() }.cloned();
        let drag_over = b.drag_over;
        let hover_t = b.hover_t;
        let label = match &b.hud {
            Some((txt, _)) => Some((txt.clone(), 1.0)),
            None if hover_t > 0.02 => Some((
                if b.full { "回收站 · 有文件".to_string() } else { "回收站".to_string() },
                hover_t,
            )),
            None => None,
        };

        b.surf.draw(&self.g, |g| {
            // 毛玻璃圆角底座
            g.plate(card_r, rad, look);

            // 拖拽悬停时的柔光强调边
            if drag_over {
                let mut ac = g.accent;
                ac.a = 0.85;
                g.stroke(card_r.inset(-2.0), rad + 2.0, ac, 2.2);
            }

            // 投放/点击/清空时的扩散涟漪圆环
            if let Some(t) = burst_p {
                let ease_out = 1.0 - (1.0 - t).powi(3);
                let rr = card_sz * (0.45 + ease_out * 0.27);
                let mut ring = g.accent;
                ring.a = (1.0 - t) * 0.85;
                g.stroke(R::new(cx - rr, cy - rr, rr * 2.0, rr * 2.0), rr, ring, 2.4 * (1.0 - t * 0.5));
            }

            // 半透明 3D 液态玻璃垃圾桶图标（支持拖拽摇晃旋转）
            let icon_r = card_r.inset(card_sz * 0.06);
            if let Some(bm) = &bmp {
                g.image_rot(bm, icon_r, icon_op, deg);
            } else {
                g.glyph(0xE74D, icon_r, icon_r.h * 0.48, g.fg());
            }

            // 底部悬停/调节标签胶囊
            if let Some((txt, a)) = label {
                let tw = g.width(&txt, 11.5, true).max(46.0) + 18.0;
                let pill = R::new(cx - tw / 2.0, card_r.y + card_r.h + 7.0, tw, 22.0);
                let mut bg = if g.dark { rgba(0x28282C, 0.72 * a) } else { rgba(0xFFFFFF, 0.78 * a) };
                bg.a = bg.a.clamp(0.0, 1.0);
                g.fill(pill, 11.0, bg);
                g.stroke(pill.inset(0.4), 10.6, rgba(if g.dark { 0xFFFFFF } else { 0x000000 }, 0.14 * a), 0.7);
                let mut fg = g.fg();
                fg.a *= a;
                g.text(&txt, pill, 11.5, true, Al::C, fg);
            }
        });
        b.dirty = false;
        self.desk_bin = Some(b);
    }

    pub fn bin_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(b) = &mut self.desk_bin else { return false };
        if b.surf.hwnd.0 as isize != h { return false; }
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
        if ctrl {
            let delta = if d > 0 { 12.0 } else { -12.0 };
            let next = (self.cfg.bin_size + delta).clamp(88.0, 220.0);
            self.cfg.bin_size = next;
            b.hud = Some((format!("{next:.0} px"), Instant::now()));
        } else {
            let delta = if d > 0 { 0.05 } else { -0.05 };
            let next = ((self.cfg.bin_alpha + delta) * 100.0).round() / 100.0;
            self.cfg.bin_alpha = next.clamp(0.05, 0.95);
            b.hud = Some((format!("透明 {}%", (self.cfg.bin_alpha * 100.0).round() as u32), Instant::now()));
        }
        b.last = Instant::now();
        b.dirty = true;
        self.cfg.save();
        self.bin_draw();
        self.draw_prefs();
        true
    }

    pub fn bin_drag_over(&mut self, h: isize) -> bool {
        let Some(b) = &mut self.desk_bin else { return false };
        if b.surf.hwnd.0 as isize != h { return false; }
        if !b.drag_over {
            b.drag_over = true;
            b.last = Instant::now();
            b.dirty = true;
        }
        true
    }

    pub fn bin_drag_out(&mut self, h: isize) -> bool {
        let Some(b) = &mut self.desk_bin else { return false };
        if b.surf.hwnd.0 as isize != h { return false; }
        if b.drag_over {
            b.drag_over = false;
            b.last = Instant::now();
            b.dirty = true;
        }
        true
    }

    pub fn bin_drop(&mut self, h: isize, files: Vec<String>) -> bool {
        let Some(b) = &mut self.desk_bin else { return false };
        if b.surf.hwnd.0 as isize != h { return false; }
        b.drag_over = false;
        b.burst = Some(Instant::now());
        b.last = Instant::now();
        if !files.is_empty() {
            b.full = true;
            tasks::recycle(&files, self.ctl);
        }
        b.dirty = true;
        self.bin_draw();
        true
    }

    pub fn bin_mouse(&mut self, h: isize, what: &str, btn: u8, _x: i32, _y: i32) -> bool {
        if self.desk_bin.as_ref().is_none_or(|b| b.surf.hwnd.0 as isize != h) { return false; }
        let s = self.scale;
        let dim = win_dim(self.cfg.bin_size);
        let (sx, sy) = self.cursor_logical();
        let origin = self.screen;
        let Some(b) = &mut self.desk_bin else { return false };

        match what {
            "move" => {
                if b.dragging {
                    let (nx, ny) = crate::shelf::clamp_to_displays(origin, s, sx - b.grab.0, sy - b.grab.1, dim, dim);
                    if !b.moved && ((nx - b.at.0).abs() + (ny - b.at.1).abs()) > 4.0 {
                        b.moved = true;
                        b.pressed = false;
                    }
                    if b.moved {
                        b.at = (nx, ny);
                        let px = origin.left + (nx * s).round() as i32;
                        let py = origin.top + (ny * s).round() as i32;
                        b.surf.shift(px, py);
                        return true;
                    }
                }
                if !b.hover {
                    b.hover = true;
                    b.last = Instant::now();
                    b.dirty = true;
                }
                true
            }
            "leave" => {
                if b.dragging { return true; }
                if b.hover {
                    b.hover = false;
                    b.pressed = false;
                    b.last = Instant::now();
                    b.dirty = true;
                }
                true
            }
            "down" => {
                if btn == 0 {
                    b.pressed = true;
                    b.dragging = true;
                    b.moved = false;
                    b.grab = (sx - b.at.0, sy - b.at.1);
                    b.last = Instant::now();
                    b.dirty = true;
                    unsafe { SetCapture(b.surf.hwnd); }
                }
                true
            }
            "cancel" => {
                if b.dragging || b.pressed {
                    b.dragging = false;
                    b.pressed = false;
                    b.moved = false;
                    b.dirty = true;
                    unsafe { let _ = ReleaseCapture(); }
                }
                true
            }
            "up" => {
                let was_dragging = b.dragging;
                let was_moved = b.moved;
                let full = b.full;
                b.dragging = false;
                b.pressed = false;
                b.moved = false;
                b.last = Instant::now();
                b.dirty = true;
                if was_dragging {
                    unsafe { let _ = ReleaseCapture(); }
                    if was_moved {
                        save_pos(b.at);
                        return true;
                    }
                }
                if btn == 0 {
                    b.burst = Some(Instant::now());
                    tasks::launch("shell:RecycleBinFolder", "");
                } else if btn == 1 {
                    let menu = vec![
                        mi("打开回收站", Act::Launch("shell:RecycleBinFolder".into(), String::new())),
                        mi("清空回收站", Act::EmptyBin).enabled(full),
                        sep(),
                        mi("透明度 15% (极透)", Act::SetNum("bin_alpha", 0.15)).check((self.cfg.bin_alpha - 0.15).abs() < 0.04),
                        mi("透明度 30% (轻透)", Act::SetNum("bin_alpha", 0.30)).check((self.cfg.bin_alpha - 0.30).abs() < 0.04),
                        mi("透明度 50% (标准)", Act::SetNum("bin_alpha", 0.50)).check((self.cfg.bin_alpha - 0.50).abs() < 0.04),
                        mi("透明度 75% (磨砂)", Act::SetNum("bin_alpha", 0.75)).check((self.cfg.bin_alpha - 0.75).abs() < 0.04),
                        sep(),
                        mi("大小 100 px", Act::SetNum("bin_size", 100.0)).check((self.cfg.bin_size - 100.0).abs() < 10.0),
                        mi("大小 136 px", Act::SetNum("bin_size", 136.0)).check((self.cfg.bin_size - 136.0).abs() < 10.0),
                        mi("大小 168 px", Act::SetNum("bin_size", 168.0)).check((self.cfg.bin_size - 168.0).abs() < 10.0),
                        mi("大小 200 px", Act::SetNum("bin_size", 200.0)).check((self.cfg.bin_size - 200.0).abs() < 10.0),
                        sep(),
                        mi("打开外观与透明度设置", Act::Goto(0)),
                        mi("隐藏桌面大垃圾桶", Act::Toggle("desk_bin")),
                    ];
                    self.open_menu_at_cursor(menu);
                }
                true
            }
            _ => false,
        }
    }
}
