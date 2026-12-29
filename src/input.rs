//! 自绘输入框。位置按字符计数，密码的圆点和原文共用位置，编辑时再换成 UTF-8 字节下标。
use crate::gfx::{Al, Gfx, R, rgba};
use std::cell::{Cell, RefCell};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Copy)]
pub enum Edit<'a> {
    Insert(&'a str),
    Back(bool),
    Delete,
    SelectAll,
    Copy,
    Cut,
    Undo,
    Redo,
    #[cfg(feature = "shot")]
    Replace(&'a str),
}

#[derive(Clone, Copy)]
pub enum Motion { Key(VIRTUAL_KEY), Click(f32, f32) }

struct Snapshot {
    text: String,
    at: Option<usize>,
    anchor: Option<usize>,
}

#[derive(Default)]
struct History {
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

#[derive(Default)]
pub struct Cursor {
    // None 跟随末尾，新框和外部预填的文字默认从末尾开始。
    at: Cell<Option<usize>>,
    anchor: Cell<Option<usize>>,
    extend: Cell<bool>,
    history: RefCell<History>,
    motion: Cell<Option<Motion>>,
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

    fn selection(&self, len: usize) -> std::ops::Range<usize> {
        let pos = self.pos(len);
        let start = self.anchor.get().unwrap_or(pos).min(len);
        start.min(pos)..start.max(pos)
    }

    pub fn selected(&self, s: &str) -> bool { !self.selection(s.chars().count()).is_empty() }

    pub fn move_to(&self, motion: Motion, extend: bool) {
        self.motion.set(Some(motion));
        self.extend.set(extend);
    }

    fn movement(&self, len: usize) -> Option<Motion> {
        let motion = self.motion.take()?;
        if self.extend.take() {
            if self.anchor.get().is_none() { self.anchor.set(Some(self.pos(len))); }
        } else {
            let range = self.selection(len);
            self.anchor.set(None);
            if !range.is_empty() && matches!(motion, Motion::Key(VK_LEFT | VK_RIGHT)) {
                self.set(if matches!(motion, Motion::Key(VK_LEFT)) { range.start } else { range.end }, len);
                self.line_end.set(false);
                return None;
            }
        }
        Some(motion)
    }

    pub fn edit(&self, s: &mut String, action: Edit, limit: usize) {
        self.apply(s, action, limit, false);
    }

    pub fn apply(&self, s: &mut String, action: Edit, limit: usize, secret: bool) {
        let len = s.chars().count();
        let mut range = self.selection(len);
        let snapshot = || Snapshot { text: s.clone(), at: self.at.get(), anchor: self.anchor.get() };
        let mut history = self.history.borrow_mut();
        if secret { *history = History::default(); }
        let insert = match action {
            Edit::SelectAll => {
                self.anchor.set(Some(0));
                self.at.set(None);
                self.line_end.set(false);
                return;
            }
            Edit::Copy | Edit::Cut => {
                if secret || range.is_empty() { return; }
                let text = &s[byte(s, range.start)..byte(s, range.end)];
                if !crate::tasks::copy_text(&text.replace('\n', "\r\n")) || matches!(action, Edit::Copy) { return; }
                ""
            }
            Edit::Undo | Edit::Redo => {
                let History { undo, redo } = &mut *history;
                let (from, to) = if matches!(action, Edit::Undo) { (undo, redo) } else { (redo, undo) };
                if let Some(old) = from.pop() {
                    to.push(snapshot());
                    *s = old.text;
                    self.at.set(old.at);
                    self.anchor.set(old.anchor);
                    self.line_end.set(false);
                }
                return;
            }
            Edit::Insert(t) => {
                let room = limit.saturating_sub(len - range.len());
                if t.is_empty() || room == 0 { return; }
                &t[..byte(t, room)]
            }
            Edit::Back(word) => {
                if range.is_empty() {
                    if range.start == 0 { return; }
                    let prefix = &s[..byte(s, range.start)];
                    range.start = if word { prefix[..crate::popup::previous_word_start(prefix)].chars().count() } else { range.start - 1 };
                }
                ""
            }
            Edit::Delete => {
                if range.is_empty() {
                    if range.end == len { return; }
                    range.end += 1;
                }
                ""
            }
            #[cfg(feature = "shot")]
            Edit::Replace(t) => { range = 0..len; t }
        };
        if !secret {
            history.redo.clear();
            if history.undo.len() == 64 { history.undo.remove(0); }
            history.undo.push(snapshot());
        }
        s.replace_range(byte(s, range.start)..byte(s, range.end), insert);
        let n = insert.chars().count();
        self.set(range.start + n, len - range.len() + n);
        self.anchor.set(None);
        self.line_end.set(false);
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
        match self.movement(len) {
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
        let range = if all { 0..len } else { self.selection(len) };
        if !range.is_empty() {
            let left = width(&s[..byte(s, range.start)]);
            let right = width(&s[..byte(s, range.end)]);
            g.fill(R::new(x + left, r.y + r.h * 0.5 - size * 0.75, right - left, size * 1.5), 3.0, rgba(0x0A84FF, 0.30));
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
            let motion = self.movement(len);
            pos = self.pos(len);
            match motion {
                Some(Motion::Click(x, y)) => {
                    let j = first.saturating_add_signed(((y - r.y) / step).floor() as isize).min(lines.len() - 1);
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
        let range = if active { self.selection(len) } else { 0..0 };
        for (n, &(start, line)) in lines.iter().skip(first).take(count).enumerate() {
            let j = first + n;
            let stop = end(j);
            if !range.is_empty() && range.start <= stop && range.end > start {
                let left = column(j, range.start.max(start));
                let right = column(j, range.end.min(stop));
                let newline = range.end > stop && lines.get(j + 1).is_some_and(|l| l.0 > stop);
                let w = right - left + if newline { 5.0 } else { 0.0 };
                if w > 0.0 { g.fill(R::new(r.x + left, r.y + n as f32 * step, w, step), 2.0, rgba(0x0A84FF, 0.30)); }
            }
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
    fn reverse_selection_limits_and_undo_keep_unicode_and_suffix() {
        let c = Cursor::default();
        let mut s = String::from("甲😀\n乙");
        c.set(3, 4);
        for _ in 0..2 {
            c.move_to(Motion::Key(VK_LEFT), true);
            if let Some(Motion::Key(k)) = c.movement(4) { c.horizontal(k, 4); }
        }
        assert_eq!(c.selection(4), 1..3);
        c.edit(&mut s, Edit::Insert("中英文"), 4);
        assert_eq!(s, "甲中英乙");
        c.edit(&mut s, Edit::Undo, 4);
        assert_eq!(s, "甲😀\n乙");
        assert_eq!(c.selection(4), 1..3);
        c.edit(&mut s, Edit::Redo, 4);
        assert_eq!(s, "甲中英乙");
        c.edit(&mut s, Edit::Undo, 4);
        c.edit(&mut s, Edit::Back(true), 4);
        c.edit(&mut s, Edit::Redo, 4);
        assert_eq!(s, "甲乙");
        c.edit(&mut s, Edit::SelectAll, 4);
        c.edit(&mut s, Edit::Insert(""), 4);
        assert_eq!(s, "甲乙");
        c.edit(&mut s, Edit::Delete, 4);
        assert!(s.is_empty());
    }

    #[test]
    fn secrets_cannot_be_cut_or_recovered() {
        let c = Cursor::default();
        let mut s = String::from("abc");
        for action in [Edit::SelectAll, Edit::Cut, Edit::Copy] { c.apply(&mut s, action, 64, true); }
        assert_eq!(s, "abc");
        c.apply(&mut s, Edit::Insert("x"), 64, true);
        c.apply(&mut s, Edit::Undo, 64, true);
        assert_eq!(s, "x");
        assert!(c.history.borrow().undo.is_empty());
    }

    #[test]
    fn drag_across_empty_line_and_collapse_with_arrows() {
        let g = Gfx::new(0).unwrap();
        g.dry.set(true);
        let c = Cursor::default();
        let s = "abc\n\n汉字";
        let lines = lines(s, 100.0, |t| g.width(t, 13.0, false));
        let go = |motion, extend| {
            c.move_to(motion, extend);
            c.multiline(&g, s, &lines, R::new(10.0, 20.0, 100.0, 95.0), 19.0, true);
        };
        go(Motion::Click(10.0, 62.0), false);
        go(Motion::Click(120.0, 22.0), true);
        assert_eq!(c.selection(7), 3..5);
        go(Motion::Key(VK_RIGHT), false);
        assert_eq!(c.selection(7), 5..5);
        go(Motion::Key(VK_UP), true);
        assert_eq!(c.selection(7), 4..5);
        go(Motion::Key(VK_LEFT), false);
        assert_eq!(c.selection(7), 4..4);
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
