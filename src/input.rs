//! 自绘输入框。位置按字符计数，密码的圆点和原文共用位置，编辑时再换成 UTF-8 字节下标。
use crate::gfx::{Al, Gfx, R, rgba};
use std::cell::Cell;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy)]
pub enum Edit<'a> {
    Insert(&'a str),
    Back(bool),
    Delete,
    #[cfg(feature = "shot")]
    Replace(&'a str),
}

#[derive(Clone, Copy)]
pub enum Motion { Key(VIRTUAL_KEY), Click(f32, f32) }

#[derive(Default)]
pub struct Cursor {
    // None 跟随末尾，新框和外部预填的文字默认从末尾开始。
    at: Cell<Option<usize>>,
    pub motion: Cell<Option<Motion>>,
    offset: Cell<f32>,
    // 软换行两边对应同一个字符位置，记住点击或按 End 时选的是行尾。
    line_end: Cell<bool>,
    high: Cell<Option<u16>>,
}

fn byte(s: &str, n: usize) -> usize {
    s.char_indices().nth(n).map_or(s.len(), |(i, _)| i)
}

/// 找到离点击处最近的字符边界，保留尾部空格宽度。
fn nearest(s: &str, x: f32, width: impl Fn(&str) -> f32) -> usize {
    let (mut lo, mut hi) = (0, s.chars().count());
    while lo < hi {
        let mid = (lo + hi) / 2;
        let center = (width(&s[..byte(s, mid)]) + width(&s[..byte(s, mid + 1)])) * 0.5;
        if x < center { hi = mid; } else { lo = mid + 1; }
    }
    lo
}

impl Cursor {
    pub fn decode(&self, unit: u16) -> Option<char> {
        let high = self.high.take();
        match unit {
            0xd800..=0xdbff => { self.high.set(Some(unit)); None }
            0xdc00..=0xdfff => char::decode_utf16([high?, unit]).next()?.ok(),
            _ => char::from_u32(unit as u32),
        }
    }

    fn set(&self, pos: usize, len: usize) { self.at.set((pos < len).then_some(pos)); }
    fn pos(&self, len: usize) -> usize { self.at.get().unwrap_or(len).min(len) }

    pub fn edit(&self, s: &mut String, action: Edit, limit: usize) {
        self.line_end.set(false);
        let len = s.chars().count();
        let pos = self.pos(len);
        let i = byte(s, pos);
        match action {
            Edit::Insert(t) => {
                // 只截断插入内容，不挤掉光标后面原来的文字。
                let t = &t[..byte(t, limit.saturating_sub(len))];
                s.insert_str(i, t);
                let n = t.chars().count();
                self.set(pos + n, len + n);
            }
            Edit::Back(word) if i > 0 => {
                let start = if word { crate::popup::previous_word_start(&s[..i]) } else { byte(s, pos - 1) };
                s.replace_range(start..i, "");
                self.set(s[..start].chars().count(), s.chars().count());
            }
            Edit::Delete if i < s.len() => { s.remove(i); self.set(pos, len - 1); }
            #[cfg(feature = "shot")]
            Edit::Replace(t) => { *s = t.into(); self.at.set(None); }
            _ => {}
        }
    }

    fn horizontal(&self, k: VIRTUAL_KEY, len: usize) {
        let pos = self.pos(len);
        self.set(match k {
            VK_LEFT => pos.saturating_sub(1),
            VK_RIGHT => pos + 1,
            VK_HOME => 0,
            VK_END => len,
            _ => pos,
        }, len);
    }

    /// 单行输入框，文字跟随光标水平滚动。返回输入法候选窗的横坐标。
    pub fn draw(&self, g: &Gfx, s: &str, r: R, size: f32, all: bool, active: bool) -> f32 {
        let width = |t: &str| g.width(t, size, false);
        let len = s.chars().count();
        let w = width(s);
        let room = (r.w - 3.0).max(0.0);
        let max = (w - room).max(0.0);
        if !active {
            g.clip(Some(r));
            g.text(s, R::new(r.x - max, r.y, w + 6.0, r.h), size, false, Al::L, g.fg());
            g.clip(None);
            return r.x;
        }
        let mut offset = if self.at.get().is_none() { max } else { self.offset.get().min(max) };
        match self.motion.take() {
            Some(Motion::Click(x, _)) => self.set(nearest(s, x - r.x + offset, width), len),
            Some(Motion::Key(k)) => self.horizontal(k, len),
            None => {}
        }
        let before = width(&s[..byte(s, self.pos(len))]);
        offset = offset.max(before - room).min(before);
        self.offset.set(offset);
        let x = r.x - offset;
        let cx = x + before + 1.0;
        g.clip(Some(r));
        if all && len > 0 {
            g.fill(R::new(x, r.y + r.h * 0.5 - size * 0.75, w, size * 1.5), 3.0, rgba(0x0A84FF, 0.30));
        }
        g.text(s, R::new(x, r.y, w + 6.0, r.h), size, false, Al::L, g.fg());
        if !all || len == 0 {
            g.fill(R::new(cx, r.y + r.h * 0.5 - size * 0.64, 1.5, size * 1.28), 0.0, g.accent);
        }
        g.clip(None);
        cx
    }

    /// 反馈框保留空行和尾随空格，按视觉行处理上下移动与点击。
    pub fn multiline(&self, g: &Gfx, text: &str, lines: &[(usize, &str)], r: R, step: f32, active: bool) {
        let width = |s: &str| g.width(s, 13.0, false);
        let len = text.chars().count();
        let count = (r.h / step).round() as usize;
        let mut pos = if active { self.pos(len) } else { len };
        let end = |j: usize| lines[j].0 + lines[j].1.chars().count();
        let row = |n| {
            let i = lines.partition_point(|(start, _)| *start <= n).saturating_sub(1);
            if active && self.line_end.get() && i > 0 && end(i - 1) == n { i - 1 } else { i }
        };
        let column = |i: usize, n| width(&lines[i].1[..byte(lines[i].1, n - lines[i].0)]);
        let i = row(pos);
        let first = if !active || self.at.get().is_none() { lines.len().saturating_sub(count) }
            else { (self.offset.get() as usize).min(lines.len().saturating_sub(count)) };
        let pick = |j: usize, x| {
            let n = lines[j].0 + nearest(lines[j].1, x, width);
            self.line_end.set(n == end(j));
            n
        };
        if active {
            match self.motion.take() {
                Some(Motion::Click(x, y)) => {
                    let j = (first + ((y - r.y) / step) as usize).min(lines.len() - 1);
                    pos = pick(j, x - r.x);
                }
                Some(Motion::Key(VK_HOME)) => { pos = lines[i].0; self.line_end.set(false); }
                Some(Motion::Key(VK_END)) => { pos = end(i); self.line_end.set(true); }
                Some(Motion::Key(VK_UP)) if i > 0 => pos = pick(i - 1, column(i, pos)),
                Some(Motion::Key(VK_DOWN)) if i + 1 < lines.len() => pos = pick(i + 1, column(i, pos)),
                Some(Motion::Key(k)) => { self.line_end.set(false); self.horizontal(k, len); pos = self.pos(len); }
                None => {}
            }
            self.set(pos, len);
        }
        let i = row(pos);
        let first = first.min(i).max((i + 1).saturating_sub(count));
        if active { self.offset.set(first as f32); }
        for (n, (_, line)) in lines.iter().skip(first).take(count).enumerate() {
            g.text(line, R::new(r.x, r.y + n as f32 * step, r.w + 4.0, step), 13.0, false, Al::L, g.fg());
        }
        if active {
            g.fill(R::new(r.x + column(i, pos) + 1.0, r.y + (i - first) as f32 * step + 1.5, 1.5, 16.0), 0.0, g.accent);
        }
    }
}

/// 每行起点是原文中的字符下标，软换行不占字符。
pub fn lines(s: &str, room: f32, width: impl Fn(&str) -> f32) -> Vec<(usize, &str)> {
    let (mut start, mut at) = (0, 0);
    let mut rows = Vec::new();
    for (n, (i, c)) in s.char_indices().enumerate() {
        if c == '\n' || i > start && width(&s[start..i + c.len_utf8()]) > room {
            rows.push((at, &s[start..i]));
            let skip = usize::from(c == '\n');
            (start, at) = (i + skip, n + skip);
        }
    }
    rows.push((at, &s[start..]));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_in_the_middle_keeps_the_suffix_and_unicode_boundaries() {
        let c = Cursor::default();
        let mut s = String::from("前😀后");
        c.horizontal(VK_LEFT, 3);
        c.edit(&mut s, Edit::Insert("中文字"), 5);
        assert_eq!(s, "前😀中文后");
        c.edit(&mut s, Edit::Back(false), 5);
        c.edit(&mut s, Edit::Delete, 5);
        assert_eq!(s, "前😀中");
        c.horizontal(VK_HOME, 3);
        c.edit(&mut s, Edit::Back(false), 5);
        c.horizontal(VK_RIGHT, 3);
        c.edit(&mut s, Edit::Delete, 5);
        assert_eq!(s, "前中");
        c.horizontal(VK_END, 2);
        c.edit(&mut s, Edit::Insert("!"), 5);
        assert_eq!(s, "前中!");
        assert_eq!(c.decode(0xd83d), None);
        assert_eq!(c.decode(0xde00), Some('😀'));
    }

    #[test]
    fn mouse_and_wrapping_preserve_spaces_and_empty_lines() {
        let width = |s: &str| s.chars().map(|c| if c.is_ascii() { 5.0 } else { 10.0 }).sum();
        assert_eq!(nearest("A汉 ", -1.0, width), 0);
        assert_eq!(nearest("A汉 ", 9.0, width), 1);
        assert_eq!(nearest("A汉 ", 11.0, width), 2);
        assert_eq!(nearest("A汉 ", 24.0, width), 3);
        assert_eq!(lines("A汉 B\n\n😀\n", 15.0, width), [(0, "A汉"), (2, " B"), (5, ""), (6, "😀"), (8, "")]);
    }

    #[test]
    fn click_and_vertical_moves_edit_the_visible_line() {
        let g = Gfx::new(0).unwrap();
        g.dry.set(true);
        let c = Cursor::default();
        let mut s = String::from("one\n汉字\nabc");
        let area = R::new(10.0, 20.0, 100.0, 95.0);
        for motion in [Motion::Click(10.0, 65.0), Motion::Key(VK_UP), Motion::Key(VK_RIGHT)] {
            c.motion.set(Some(motion));
            c.multiline(&g, &s, &lines(&s, area.w, |t| g.width(t, 13.0, false)), area, 19.0, true);
        }
        c.edit(&mut s, Edit::Insert("!"), 100);
        assert_eq!(s, "one\n汉!字\nabc");
        c.motion.set(Some(Motion::Click(10.0 + g.width("••", 12.5, false), 20.0)));
        c.draw(&g, "••••", area, 12.5, false, true);
        let mut password = String::from("英a文b");
        c.edit(&mut password, Edit::Insert("X"), 10);
        assert_eq!(password, "英aX文b");
    }
}
