//! 歌词文本中的原始逐字时间。统一到歌曲起点的毫秒数和 UTF-8 字节边界。
use std::sync::Arc;

#[derive(Debug, PartialEq)]
pub(crate) struct Word {
    at: u32,
    duration: u32,
    end: usize, // 原文 UTF-8 字节边界
}
pub(crate) type Words = Arc<Vec<Vec<Word>>>;
pub(crate) type Sheet = (Vec<(f64, String)>, Words);

fn number(s: &str) -> Option<u32> {
    if s.len() > 9 {
        return None;
    }
    s.parse().ok()
}

type Row = (u32, String, Vec<Word>);

fn rows(content: &str, parse: impl Fn(u32, &str) -> Option<(String, Vec<Word>)>) -> Option<Sheet> {
    let offset = content
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("[offset:")?
                .strip_suffix(']')?
                .trim()
                .parse::<i32>()
                .ok()
        })
        .unwrap_or(0);
    let adjust = |ms: u32| ms.saturating_add_signed(offset.saturating_neg());
    let mut rows: Vec<Row> = content
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let (head, body) = line.trim().strip_prefix('[')?.split_once(']')?;
            let (at, duration) = head.split_once(',')?;
            let at = number(at.trim())?;
            number(duration.trim())?;
            let (text, mut words) = parse(at, body)?;
            let at = adjust(at);
            for word in &mut words {
                word.at = adjust(word.at);
            }
            (!text.trim().is_empty()).then_some((at, text, words))
        })
        .take(4096)
        .collect();
    if !rows.iter().any(|r| !r.2.is_empty()) {
        return None;
    }
    rows.sort_by_key(|r| r.0);
    let (lines, words) = rows
        .into_iter()
        .map(|(ms, text, words)| ((ms as f64 / 1000., text), words))
        .unzip();
    Some((lines, Arc::new(words)))
}

fn push(words: &mut Vec<Word>, at: u32, duration: u32, end: usize) -> Option<()> {
    if end > 4096 || words.len() >= 512 || words.last().is_some_and(|w| at < w.at) {
        return None;
    }
    if end > words.last().map_or(0, |w| w.end) {
        words.push(Word { at, duration, end });
    }
    Some(())
}

// KRC 的字标签是行内偏移，YRC 则直接给出绝对时间。非时间括号保留。
fn tag_after(s: &str, right: char) -> Option<&str> {
    // 标记仅含 ASCII。限制查找长度，避免异常文件中的连续括号导致重复扫描。
    let end = s
        .as_bytes()
        .iter()
        .take(48)
        .position(|b| *b == right as u8)?;
    s.get(..end)
}

fn prefix(at: u32, body: &str, relative: bool) -> Option<(String, Vec<Word>)> {
    let (left, right) = if relative { ('<', '>') } else { ('(', ')') };
    let mut text = String::new();
    let mut words = vec![];
    let mut stamp = None;
    let mut tail = 0;
    for (i, _) in body.match_indices(left) {
        let Some(tag) = tag_after(&body[i + 1..], right) else {
            continue;
        };
        let mut fields = tag.split(',');
        let (Some(start), Some(duration)) = (
            fields.next().and_then(number),
            fields.next().and_then(number),
        ) else {
            continue;
        };
        if fields.next().is_some_and(|v| v.parse::<i32>().is_err()) || fields.next().is_some() {
            continue;
        }
        text.push_str(&body[tail..i]);
        if let Some((start, duration)) = stamp {
            push(&mut words, start, duration, text.len())?;
        }
        stamp = Some((
            if relative {
                at.checked_add(start)?
            } else {
                start
            },
            duration,
        ));
        tail = i + tag.len() + 2;
    }
    let (start, duration) = stamp?;
    text.push_str(&body[tail..]);
    push(&mut words, start, duration, text.len())?;
    Some((text, words))
}

pub(super) fn krc(content: &str) -> Option<Sheet> {
    rows(content, |at, body| prefix(at, body, true))
}

pub(super) fn yrc(content: &str) -> Option<Sheet> {
    rows(content, |at, body| prefix(at, body, false))
}

// QRC 的时间标签跟在文字之后。普通括号和未带标记的标点属于原文。
pub(crate) fn qrc(body: &str) -> Option<Sheet> {
    rows(body, |_, s| {
        let mut text = String::new();
        let mut words = Vec::new();
        let mut tail = 0;
        for (i, _) in s.match_indices('(') {
            let Some(tag) = tag_after(&s[i + 1..], ')') else {
                continue;
            };
            let Some((a, d)) = tag.split_once(',') else {
                continue;
            };
            let (Some(start), Some(duration)) = (number(a), number(d)) else {
                continue;
            };
            text.push_str(&s[tail..i]);
            push(&mut words, start, duration, text.len())?;
            tail = i + tag.len() + 2;
        }
        text.push_str(&s[tail..]);
        if text.len() > 4096 {
            return None;
        }
        if let Some(last) = words.last_mut() {
            last.end = text.len();
        }
        Some((text, words))
    })
}

pub(super) fn progress(words: &[Word], pos: f64) -> Option<(usize, usize, f32)> {
    let ms = (pos * 1000.) as u32;
    let i = words.partition_point(|w| w.at <= ms).saturating_sub(1);
    let word = words.get(i)?;
    let from = i.checked_sub(1).map_or(0, |p| words[p].end);
    let k = if ms < word.at {
        0.
    } else if word.duration == 0 {
        let gap = words.get(i + 1).map_or(0, |w| w.at - word.at);
        if gap == 0 {
            1.
        } else {
            ((ms - word.at) as f32 / gap as f32).min(1.)
        }
    } else {
        ((ms - word.at) as f32 / word.duration as f32).min(1.)
    };
    Some((from, word.end, k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_word_clock_across_players() {
        for (lines, marks) in [
            qrc("[1000,800]中(1100,200)🙂(1500,300)").unwrap(),
            yrc("[1000,800](1100,200,0)中(1500,300,0)🙂").unwrap(),
            krc("[1000,800]<100,200,0>中<500,300,0>🙂").unwrap(),
        ] {
            assert_eq!(lines[0], (1., "中🙂".into()));
            for (pos, expected) in [
                (1., (0, 3, 0.)),
                (1.2, (0, 3, 0.5)),
                (1.4, (0, 3, 1.)),
                (1.65, (3, 7, 0.5)),
                (1.1, (0, 3, 0.)),
            ] {
                assert_eq!(progress(&marks[0], pos), Some(expected));
            }
        }
    }

    #[test]
    fn offset_moves_line_and_words_together() {
        let (lines, marks) =
            yrc("\u{feff}[ar:test]\n[offset:+300]\n[1200,800](1200,0,0)A(1600,400,0)B").unwrap();
        assert_eq!(lines[0].0, 0.9);
        assert_eq!(progress(&marks[0], 1.1), Some((0, 1, 0.5)));
        assert_eq!(progress(&marks[0], 1.5), Some((1, 2, 0.5)));
    }

    #[test]
    fn literal_parentheses_and_unmarked_lines() {
        let (lines, marks) = qrc("[0,200]Intro\n[400,500](A)(400,200)B(600,300)!").unwrap();
        assert_eq!(lines[1].1, "(A)B!");
        assert_eq!(progress(&marks[0], 0.1), None);
        assert_eq!(progress(&marks[1], 1.), Some((3, 5, 1.)));
        assert!(yrc("[0,500](200,10,0)A(100,20,0)B").is_none());
        assert!(krc("[00:01.000]text").is_none());
        assert!(qrc("[700,100]text").is_none());
    }
}
