//! 独立固定音乐与歌词浮窗：手动打开/关闭，完全不影响顶部灵动岛。
//! 支持：专辑封面（点击唤起播放器）、歌曲名/歌手、实时音柱、上/播停/下/静音、拖动进度条、5行同步滚动歌词、
//! 置顶悬浮 / 贴在桌面层切换、多屏自由拖动并记忆位置（music.state）、滚轮调透明度、右键菜单、按屏全屏自动隐藏。
use crate::app::*;
use crate::gfx::*;
use crate::popup::*;
use crate::{config, media, sys, SURF_CLASS};
use std::path::PathBuf;
use std::time::Instant;
use windows::Win32::Graphics::Direct2D::ID2D1Bitmap;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE};

const MW: f32 = 476.0;
const MH: f32 = 176.0;
const RAD: f32 = 22.0;
const LINE_H: f32 = 25.0;

#[derive(Clone, Copy, PartialEq, Debug)]
enum MHit {
    Player,
    Prev,
    PlayPause,
    Next,
    Mute,
    Seek,
    PinTop,
    Close,
    Drag,
}

pub struct MusicWin {
    pub surf: Surface,
    pub at: (f32, f32),
    pub top: bool,
    pub alpha: f32,
    pub mouse: (f32, f32),
    pub drag: Option<((f32, f32), (f32, f32))>,
    pub seek: Option<f32>,
    pub cover: Option<(u64, Option<ID2D1Bitmap>)>,
    hits: Vec<(R, MHit)>,
    last_draw: Instant,
}

fn state_path() -> PathBuf {
    config::dir().join("music.state")
}

fn load_state(default_at: (f32, f32)) -> ((f32, f32), bool, f32) {
    let Ok(text) = std::fs::read_to_string(state_path()) else {
        return (default_at, true, 0.72);
    };
    let parts: Vec<&str> = text.trim().split('|').collect();
    if parts.len() >= 4 {
        if let (Ok(x), Ok(y), Ok(t), Ok(a)) = (
            parts[0].parse::<f32>(),
            parts[1].parse::<f32>(),
            parts[2].parse::<u8>(),
            parts[3].parse::<f32>(),
        ) {
            if x.is_finite() && y.is_finite() && a.is_finite() {
                return ((x, y), t != 0, a.clamp(0.15, 0.95));
            }
        }
    }
    (default_at, true, 0.72)
}

fn save_state(at: (f32, f32), top: bool, alpha: f32) {
    let s = format!("{:.1}|{:.1}|{}|{:.2}\n", at.0, at.1, top as u8, alpha);
    let _ = std::fs::write(state_path(), s);
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

impl MusicWin {
    fn new(g: &Gfx, scale: f32, at: (f32, f32), top: bool, alpha: f32) -> windows::core::Result<Self> {
        let surf = Surface::new(g, SURF_CLASS, false, scale)?;
        if top {
            unsafe {
                let _ = SetWindowPos(surf.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        } else {
            surf.sink();
        }
        Ok(Self {
            surf,
            at,
            top,
            alpha,
            mouse: (-1.0, -1.0),
            drag: None,
            seek: None,
            cover: None,
            hits: vec![],
            last_draw: Instant::now(),
        })
    }

    fn hit_at(&self, x: f32, y: f32) -> Option<MHit> {
        self.hits.iter().rev().find(|(r, _)| r.has(x, y)).map(|(_, k)| *k)
    }
}

impl App {
    pub fn music_toggle(&mut self) {
        if self.away() { return self.home(|a| a.music_toggle()); }
        if self.music_win.is_some() {
            self.music_close();
        } else {
            self.music_open();
        }
    }

    pub fn music_open(&mut self) {
        if self.away() { return self.home(|a| a.music_open()); }
        if self.music_win.is_some() {
            self.music_draw();
            return;
        }
        let sw = (self.screen.right - self.screen.left) as f32 / self.scale;
        let default_at = ((sw - MW - 36.0).max(24.0), 92.0);
        let (at, top, alpha) = load_state(default_at);
        let clamped = crate::shelf::clamp_to_displays(self.screen, self.scale, at.0, at.1, MW, MH);
        let Ok(w) = MusicWin::new(&self.g, self.scale, clamped, top, alpha) else { return };
        self.music_win = Some(w);
        // 确保媒体与歌词监听处于开启状态
        let (_, lyrics, online) = self.plugins.media_needs();
        media::want(true, lyrics || true, online, self.ctl);
        self.music_draw();
    }

    pub fn music_close(&mut self) {
        if self.away() { return self.home(|a| a.music_close()); }
        if let Some(w) = self.music_win.take() {
            save_state(w.at, w.top, w.alpha);
        }
    }

    pub fn music_set_top(&mut self, top: bool) {
        if self.away() { return self.home(|a| a.music_set_top(top)); }
        let Some(old) = self.music_win.take() else { return };
        let at = old.at;
        let alpha = old.alpha;
        drop(old);
        save_state(at, top, alpha);
        if let Ok(w) = MusicWin::new(&self.g, self.scale, at, top, alpha) {
            self.music_win = Some(w);
            self.music_draw();
        }
    }

    pub fn music_set_alpha(&mut self, alpha: f32) {
        if self.away() { return self.home(|a| a.music_set_alpha(alpha)); }
        let Some(w) = &mut self.music_win else { return };
        w.alpha = alpha.clamp(0.15, 0.95);
        save_state(w.at, w.top, w.alpha);
        self.music_draw();
    }

    pub fn music_rebuild(&mut self) {
        if self.away() { return; }
        let Some(old) = self.music_win.take() else { return };
        let (at, top, alpha) = (old.at, old.top, old.alpha);
        drop(old);
        let clamped = crate::shelf::clamp_to_displays(self.screen, self.scale, at.0, at.1, MW, MH);
        if let Ok(w) = MusicWin::new(&self.g, self.scale, clamped, top, alpha) {
            self.music_win = Some(w);
            self.music_draw();
        }
    }

    pub fn music_follow(&mut self) {
        if self.away() { return; }
        let Some(w) = &self.music_win else { return };
        let cx = self.screen.left + ((w.at.0 + MW * 0.5) * self.scale).round() as i32;
        let cy = self.screen.top + ((w.at.1 + MH * 0.5) * self.scale).round() as i32;
        if self.point_screen_full(cx, cy) {
            if w.surf.shown.get() { w.surf.show(false); }
        } else if !w.surf.shown.get() {
            self.music_draw();
        } else if !w.top {
            w.surf.follow();
        }
    }

    pub fn music_moving(&self) -> bool {
        self.music_win.as_ref().is_some_and(|w| w.surf.shown.get() && (media::playing() || w.seek.is_some()))
    }

    pub fn music_tick(&mut self) {
        if self.away() { return; }
        let should = self.music_win.as_ref().is_some_and(|w| {
            w.surf.shown.get() && (w.seek.is_some() || (media::playing() && w.last_draw.elapsed().as_millis() >= 33))
        });
        if should { self.music_draw(); }
    }

    pub fn music_draw(&mut self) {
        if self.away() { return self.home(|a| a.music_draw()); }
        let Some(mut w) = self.music_win.take() else { return };
        let (s, q) = (self.scale, self.screen);
        let cx = q.left + ((w.at.0 + MW * 0.5) * s).round() as i32;
        let cy = q.top + ((w.at.1 + MH * 0.5) * s).round() as i32;
        if self.point_screen_full(cx, cy) {
            if w.surf.shown.get() { w.surf.show(false); }
            self.music_win = Some(w);
            return;
        }
        let (pw, ph) = ((MW * s).round() as i32, (MH * s).round() as i32);
        let px = q.left + (w.at.0 * s).round() as i32;
        let py = q.top + (w.at.1 * s).round() as i32;
        let sp = (24.0 * s).round() as i32;
        w.surf.place(px - sp, py - sp, pw + sp * 2, ph + sp * 2);
        let plate = R::new(24.0, 24.0, MW, MH);
        let look = (self.cfg.style, w.alpha);
        w.surf.liquid.set(look.0 == config::LIQUID);
        w.surf.glass((look.0 < config::CLEAR).then_some(plate), RAD, self.cfg.blur);

        // 同步专辑封面位图
        if media::get(|n| {
            if w.cover.as_ref().map(|c| c.0) != Some(n.rev) {
                w.cover = Some((n.rev, n.cover.as_ref().and_then(|(k, px)| self.g.bitmap(*k, px))));
            }
        }).is_none() {
            w.cover = None;
        }

        let (mx, my) = w.mouse;
        let over = |r: R| r.has(mx, my);
        let muted = self.st.vol.is_some_and(|v| v.1);
        let level = self.level;
        let accent = self.accent_fg();
        let seek_drag = w.seek;
        let is_top = w.top;
        let desk_ink = self.desktop_ink(w.alpha, w.surf.live_lum());
        let cover_ref = w.cover.as_ref().and_then(|c| c.1.as_ref());
        let mut hits: Vec<(R, MHit)> = vec![];

        w.surf.draw(&self.g, |g| {
            g.desktop_ink.set(Some(desk_ink));
            g.plate(plate, RAD, look);
            let (fg, fg2) = (g.fg(), g.fg2());
            let track = C { a: 0.18, ..fg };
            let hover = C { a: 0.14, ..fg };

            hits.push((R::new(0.0, 0.0, MW, MH), MHit::Drag));
            g.shifted(24.0, 24.0, || {

            // 右上角：置顶切换 + 关闭按钮
            let close_r = R::new(MW - 32.0, 10.0, 22.0, 22.0);
            if over(close_r) { g.fill(close_r, 11.0, rgba(0xFF453A, 0.82)); }
            g.glyph(0xE711, close_r, 9.5, if over(close_r) { rgba(0xFFFFFF, 1.0) } else { fg2 });
            hits.push((close_r, MHit::Close));

            let pin_r = R::new(close_r.x - 26.0, 10.0, 22.0, 22.0);
            if over(pin_r) || is_top { g.fill(pin_r, 11.0, if is_top { C { a: 0.24, ..accent } } else { hover }); }
            g.glyph(if is_top { 0xE77A } else { 0xE718 }, pin_r, 10.5, if is_top { accent } else { fg2 });
            hits.push((pin_r, MHit::PinTop));

            // 左侧（播放控制）与右侧（5行同步歌词）分界细线
            let split_x = 244.0;
            g.fill(R::new(split_x, 18.0, 0.8, MH - 36.0), 0.0, C { a: 0.14, ..fg });

            let has_media = media::get(|n| {
                // 封面
                let art_r = R::new(16.0, 18.0, 72.0, 72.0);
                if let Some(bm) = cover_ref {
                    g.image_round(bm, art_r, 14.0);
                } else {
                    g.fill(art_r, 14.0, C { a: 0.16, ..fg });
                    g.glyph(0xE8D6, art_r, 28.0, fg2);
                }
                if over(art_r) {
                    g.fill(art_r, 14.0, rgba(0, 0.40));
                    g.glyph(0xE8A7, art_r, 18.0, rgba(0xFFFFFF, 0.95));
                }
                hits.push((art_r, MHit::Player));

                // 歌名 + 歌手 + 音柱
                let ix = 98.0;
                let iw = split_x - ix - 10.0;
                g.text(&n.title, R::new(ix, 20.0, iw - 24.0, 22.0), 14.0, true, Al::L, fg);
                g.text(&n.artist, R::new(ix, 42.0, iw - 24.0, 18.0), 11.5, false, Al::L, fg2);
                if n.playing {
                    crate::island::bars(g, R::new(split_x - 32.0, 24.0, 20.0, 16.0), &level, accent);
                }

                // 播放控制按钮
                let btns = [
                    (0xE892, MHit::Prev, 14.0, false),
                    (if n.playing { 0xE769 } else { 0xE768 }, MHit::PlayPause, 18.0, true),
                    (0xE893, MHit::Next, 14.0, false),
                    (if muted { 0xE74F } else { 0xE767 }, MHit::Mute, 13.0, false),
                ];
                for (i, (ic, k, sz, big_btn)) in btns.into_iter().enumerate() {
                    let q = R::new(ix - 4.0 + i as f32 * 34.0, 62.0, 30.0, 30.0);
                    if over(q) { g.fill(q, 15.0, hover); }
                    g.glyph(ic, q, sz, if big_btn { fg } else if i == 3 { fg2 } else { fg });
                    hits.push((q, k));
                }

                // 进度条 + 时间
                let pos = seek_drag.map(|k| k as f64 * n.dur).unwrap_or(n.position());
                let py_bar = 118.0;
                let bar_r = R::new(16.0, py_bar, split_x - 32.0, 5.0);
                let fat = n.seek && (seek_drag.is_some() || over(bar_r.inset(-7.0)));
                let bar_draw = if fat { R::new(bar_r.x, bar_r.y - 1.0, bar_r.w, 7.0) } else { bar_r };
                g.fill(bar_draw, bar_draw.h / 2.0, track);
                if n.dur > 0.0 {
                    let frac = (pos / n.dur).clamp(0.0, 1.0) as f32;
                    g.fill(R::new(bar_draw.x, bar_draw.y, (bar_draw.w * frac).max(bar_draw.h), bar_draw.h), bar_draw.h / 2.0, accent);
                    if fat {
                        let kx = bar_draw.x + bar_draw.w * frac;
                        g.fill(R::new(kx - 5.5, bar_draw.y + bar_draw.h / 2.0 - 5.5, 11.0, 11.0), 5.5, fg);
                    }
                    g.text(&media::mmss(pos), R::new(16.0, py_bar + 12.0, 46.0, 16.0), 10.5, false, Al::L, fg2);
                    g.text(&media::mmss(n.dur), R::new(split_x - 62.0, py_bar + 12.0, 46.0, 16.0), 10.5, false, Al::R, fg2);
                    if n.seek {
                        hits.push((R::new(bar_r.x, bar_r.y - 8.0, bar_r.w, bar_r.h + 16.0), MHit::Seek));
                    }
                } else {
                    g.text("实时播放中", R::new(16.0, py_bar + 12.0, 120.0, 16.0), 10.5, false, Al::L, fg2);
                }

                // 右侧：5 行同步滚动歌词
                let lx = split_x + 12.0;
                let lw = MW - lx - 14.0;
                let l_area = R::new(lx, 36.0, lw, 5.0 * LINE_H);
                let (v, cur) = n.lines_at(pos);
                if v.is_empty() {
                    g.text("暂无歌词", l_area, 12.5, false, Al::C, fg2);
                } else {
                    let cur = cur.map(|c| c as i32).unwrap_or(-1);
                    let e = if cur >= 0 { ease(((pos + 0.15 - v[cur as usize].0) / crate::island::SLIDE) as f32) } else { 1.0 };
                    g.clip(Some(l_area));
                    for j in -3..=3i32 {
                        let Some(l) = usize::try_from(cur + j).ok().and_then(|idx| v.get(idx)) else { continue };
                        let row_r = R::new(l_area.x, l_area.y + ((j + 2) as f32 + 1.0 - e) * LINE_H, l_area.w, LINE_H);
                        let far = (0.56 - 0.16 * (j.abs() - 1).max(0) as f32).max(0.14);
                        let col = if j == 0 {
                            C { a: 0.55 + 0.45 * e, ..accent }
                        } else {
                            C { a: far, ..fg }
                        };
                        g.text(&l.1, row_r, if j == 0 { 13.5 } else { 11.5 }, j == 0, Al::C, col);
                    }
                    g.clip(None);
                }
            }).is_some();

            if !has_media {
                g.glyph(0xE8D6, R::new(16.0, 48.0, 44.0, 44.0), 28.0, fg2);
                g.text("当前未在播放音乐", R::new(66.0, 52.0, 170.0, 22.0), 13.5, true, Al::L, fg);
                g.text("打开播放器开始播放后自动同步", R::new(66.0, 76.0, 174.0, 18.0), 11.0, false, Al::L, fg2);
                g.text("等待歌词同步...", R::new(split_x + 12.0, 36.0, MW - split_x - 26.0, 120.0), 12.0, false, Al::C, fg2);
            }
            });
            g.desktop_ink.set(None);
        });

        w.hits = hits;
        w.last_draw = Instant::now();
        if !w.surf.shown.get() { w.surf.show(true); }
        self.music_win = Some(w);
    }

    pub fn music_wheel(&mut self, h: isize, d: i32) -> bool {
        let Some(w) = &mut self.music_win else { return false };
        if w.surf.hwnd.0 as isize != h { return false; }
        let delta = if d > 0 { 0.05 } else { -0.05 };
        w.alpha = (((w.alpha + delta) * 100.0).round() / 100.0).clamp(0.15, 0.95);
        save_state(w.at, w.top, w.alpha);
        self.music_draw();
        true
    }

    pub fn music_mouse(&mut self, h: isize, what: &str, b: u8, x: i32, y: i32) -> bool {
        if self.music_win.as_ref().is_none_or(|w| w.surf.hwnd.0 as isize != h) { return false; }
        let s = self.scale;
        let (lx, ly) = (x as f32 / s - 24.0, y as f32 / s - 24.0);
        let (sx, sy) = self.cursor_logical();

        match what {
            "move" => {
                let mut need_draw = false;
                if let Some(w) = &mut self.music_win {
                    w.mouse = (lx, ly);
                    if let Some((start_cur, start_at)) = w.drag {
                        let nx = start_at.0 + (sx - start_cur.0);
                        let ny = start_at.1 + (sy - start_cur.1);
                        let (cx, cy) = crate::shelf::clamp_to_displays(self.screen, s, nx, ny, MW, MH);
                        w.at = (cx, cy);
                        let px = self.screen.left + (cx * s).round() as i32;
                        let py = self.screen.top + (cy * s).round() as i32;
                        let sp = (24.0 * s).round() as i32;
                        w.surf.shift(px - sp, py - sp);
                        return true;
                    }
                    if w.seek.is_some() {
                        if let Some((r, _)) = w.hits.iter().find(|(_, k)| *k == MHit::Seek) {
                            w.seek = Some(((lx - r.x) / r.w).clamp(0.0, 1.0));
                            need_draw = true;
                        }
                    } else {
                        need_draw = true;
                    }
                }
                if need_draw { self.music_draw(); }
                true
            }
            "leave" => {
                if let Some(w) = &mut self.music_win {
                    if w.drag.is_none() && w.seek.is_none() {
                        w.mouse = (-1.0, -1.0);
                    }
                }
                self.music_draw();
                true
            }
            "down" => {
                if b == 0 {
                    let hit = self.music_win.as_ref().and_then(|w| w.hit_at(lx, ly));
                    if let Some(w) = &mut self.music_win {
                        w.mouse = (lx, ly);
                        match hit {
                            Some(MHit::Seek) => {
                                if let Some((r, _)) = w.hits.iter().find(|(_, k)| *k == MHit::Seek) {
                                    w.seek = Some(((lx - r.x) / r.w).clamp(0.0, 1.0));
                                    unsafe { SetCapture(w.surf.hwnd); }
                                }
                            }
                            Some(MHit::Drag) => {
                                w.drag = Some(((sx, sy), w.at));
                                unsafe { SetCapture(w.surf.hwnd); }
                            }
                            _ => {}
                        }
                    }
                    self.music_draw();
                }
                true
            }
            "cancel" => {
                if let Some(w) = &mut self.music_win {
                    if w.drag.take().is_some() || w.seek.take().is_some() {
                        unsafe { let _ = ReleaseCapture(); }
                    }
                }
                self.music_draw();
                true
            }
            "up" => {
                let mut was_drag = false;
                let mut seek_done = None;
                if let Some(w) = &mut self.music_win {
                    if w.drag.take().is_some() {
                        unsafe { let _ = ReleaseCapture(); }
                        save_state(w.at, w.top, w.alpha);
                        was_drag = true;
                    }
                    if let Some(frac) = w.seek.take() {
                        unsafe { let _ = ReleaseCapture(); }
                        seek_done = Some(frac);
                    }
                }
                if let Some(frac) = seek_done {
                    if let Some(dur) = media::get(|n| n.dur).filter(|d| *d > 0.0) {
                        media::seek(frac as f64 * dur);
                    }
                    self.music_draw();
                    return true;
                }
                if was_drag {
                    return true;
                }
                if b == 0 {
                    let hit = self.music_win.as_ref().and_then(|w| w.hit_at(lx, ly));
                    match hit {
                        Some(MHit::Player) => self.isle_player(),
                        Some(MHit::Prev) => self.bg(|| sys::media_cmd(0)),
                        Some(MHit::PlayPause) => self.bg(|| sys::media_cmd(1)),
                        Some(MHit::Next) => self.bg(|| sys::media_cmd(2)),
                        Some(MHit::Mute) => self.run(Act::Mute),
                        Some(MHit::PinTop) => {
                            let cur = self.music_win.as_ref().is_some_and(|w| w.top);
                            self.music_set_top(!cur);
                        }
                        Some(MHit::Close) => self.music_close(),
                        _ => {}
                    }
                } else if b == 1 {
                    let (top, alpha) = self.music_win.as_ref().map(|w| (w.top, w.alpha)).unwrap_or((true, 0.72));
                    let menu = vec![
                        mi(if top { "切到桌面层（不遮挡窗口）" } else { "置顶悬浮（总在最前）" }, Act::MusicTop(!top)),
                        mi("唤起当前播放器窗口", Act::MusicPlayer),
                        sep(),
                        mi("透明度 35% (轻透)", Act::MusicAlpha(0.35)).check((alpha - 0.35).abs() < 0.05),
                        mi("透明度 55% (通透)", Act::MusicAlpha(0.55)).check((alpha - 0.55).abs() < 0.05),
                        mi("透明度 75% (磨砂)", Act::MusicAlpha(0.75)).check((alpha - 0.75).abs() < 0.05),
                        mi("透明度 90% (深邃)", Act::MusicAlpha(0.90)).check((alpha - 0.90).abs() < 0.05),
                        sep(),
                        mi("关闭独立音乐浮窗", Act::MusicClose),
                    ];
                    self.open_menu_at_cursor(menu);
                }
                true
            }
            _ => false,
        }
    }
}
