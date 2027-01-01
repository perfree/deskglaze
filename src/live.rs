//! JS 插件：清单里写 js=main.js。每个启用的 JS 插件各有自己的子进程（deskglaze.exe --plugin-host，见 jshost.rs），
//! 界面进程不加载脚本引擎；没有启用 JS 插件时没有这个子进程。双方每行一个 JSON，写法见 jshost.rs 开头。
//! 子进程是按不可信的对方来读的：长度有上限，字段逐个校验，没有权限的操作在这边再拦一次。
use crate::panel::{self, El};
use crate::plugin::Line;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, Stdio};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::HSTRING;
use windows::Data::Json::*;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub(crate) mod render;
/// 一行最长多少字节：200 个元素的面板约 20 KB
const LINE: u64 = 1 << 20;
/// 十分钟内子进程最多重启几次
const TRIES: usize = 3;
/// 没处理的消息最多攒多少条，疯狂输出的插件不会占满内存
pub(crate) const QUEUE: usize = 256;
/// 发给子进程、还没写进管道的消息最多攒多少条、多少字节。只留最新的那些不会越攒越多，能攒满说明子进程早就不动了
const LINES: usize = 2048;
const BYTES: usize = 8 << 20;

/// 从一段以 JSON 字符串开头的文字里取出这个字符串（原样，连引号），和后面剩下的
fn quoted(s: &str) -> Option<(&str, &str)> {
    let mut skip = !s.starts_with('"');
    if skip { return None; }
    for (i, b) in s.bytes().enumerate().skip(1) {
        if std::mem::take(&mut skip) { continue; }
        match b { b'\\' => skip = true, b'"' => return Some(s.split_at(i + 1)), _ => {} }
    }
    None
}
/// 一行消息是给哪个插件的；后来的能盖掉前面的，再给出「哪一种」。只认 Link 自己写出来的格式，认不出就当作不能丢。
/// 能盖掉的都是「现在是什么样」：布局、窗口、媒体、主题、全部设置、输入框和搜索词、鼠标在哪。点击、滚轮、进出、开关面板一条都不能少
fn sort(l: &str) -> (&str, Option<String>) {
    let Some((id, rest)) = l.split_once(",\"id\":").and_then(|(_, r)| quoted(r)) else { return ("", None) };
    let key = || {
        let (name, data) = quoted(rest.strip_prefix(",\"name\":")?)?;
        // 名字里的引号都转义过，不会和后面的字段混起来
        let which = match name.trim_matches('"') {
            "volume" | "power" | "notifications" | "desktop" | "network" | "outputs" | "islandState" | "space" | "theme" | "media" | "window" | "set" | "search" | "spectrum.detail" | "media.progress" | "@cover" => "",
            "@layers" | "@layout" | "@redraw" => "",
            "input" => data.split_once(",\"text\":")?.0,
            "layer" => {
                let (layer, what) = data.split_once(",\"type\":")?;
                if !["\"move\"", "\"near\"", "\"far\""].contains(&quoted(what)?.0) { return None; }
                return Some(format!("{name}{layer}{}", what.starts_with("\"move")));
            }
            _ => return None,
        };
        Some(format!("{name}{which}"))
    };
    (id, l.starts_with("{\"t\":\"event\"").then(key).flatten())
}

struct Row { id: String, key: Option<String>, text: String }
#[derive(Default)]
struct Rows { v: VecDeque<Row>, bytes: usize, shut: bool }
/// 一条管道一头的队列，条数和字节都有上限。主程序写、子进程读各用一个
pub(crate) struct Feed { q: Mutex<Rows>, bell: Condvar, lines: usize, bytes: usize }
#[derive(Debug, PartialEq)]
pub(crate) enum Fed { New, /** 盖掉了还没处理的旧的 */ Over, /** 放不下 */ Full, /** 已经关了 */ Shut }
impl Feed {
    pub(crate) fn new(lines: usize, bytes: usize) -> Feed { Feed { q: Default::default(), bell: Condvar::new(), lines, bytes } }
    fn put(&self, q: &mut Rows, text: &str) -> Fed {
        if q.shut { return Fed::Shut; }
        let (id, key) = sort(text);
        // 越过点击、重新载入这些去改前面的，先后就乱了
        if let Some(old) = key.as_ref().and_then(|_| q.v.iter_mut().rev().filter(|r| r.id == id).take_while(|r| r.key.is_some()).find(|r| r.key == key)) {
            q.bytes = q.bytes - old.text.len() + text.len();
            old.text = text.into();
            return Fed::Over;
        }
        // 空着的时候再长也收，不然它永远过不去
        if !q.v.is_empty() && (q.v.len() >= self.lines || q.bytes + text.len() > self.bytes) { return Fed::Full; }
        q.bytes += text.len();
        q.v.push_back(Row { id: id.into(), key, text: text.into() });
        self.bell.notify_all();
        Fed::New
    }
    /// 不等：放不下就说放不下
    pub(crate) fn send(&self, text: &str) -> Fed { self.put(&mut self.q.lock().unwrap(), text) }
    /// 放不下就等到有空位
    pub(crate) fn wait(&self, text: &str) -> Fed {
        let mut q = self.q.lock().unwrap();
        loop {
            match self.put(&mut q, text) { Fed::Full => q = self.bell.wait(q).unwrap(), r => return r }
        }
    }
    pub(crate) fn next(&self) -> Option<String> {
        let mut q = self.q.lock().unwrap();
        let r = q.v.pop_front()?;
        q.bytes -= r.text.len();
        self.bell.notify_all();
        Some(r.text)
    }
    /// 等下一条；关了而且取完了才是空
    fn pull(&self) -> Option<String> {
        loop {
            if let Some(s) = self.next() { return Some(s); }
            let q = self.q.lock().unwrap();
            if !q.v.is_empty() { continue; }
            if q.shut { return None; }
            drop(self.bell.wait(q));
        }
    }
    /// 不再收新的；drop 为真时没处理的也不要了
    fn shut(&self, drop: bool) {
        let mut q = self.q.lock().unwrap();
        q.shut = true;
        if drop { (q.v, q.bytes) = Default::default(); }
        self.bell.notify_all();
    }
}
/// 发送端：没了就把剩下的写完、关掉管道，子进程随之退出
struct Wire {
    feed: Arc<Feed>, child: Arc<Mutex<Option<Child>>>,
    render: Option<Arc<render::Channel>>,
}
impl Wire {
    fn paint_queue(&self) -> &Arc<Feed> {
        self.render.as_ref().map_or(&self.feed,|r|&r.feed)
    }
}
impl Drop for Wire {
    fn drop(&mut self) {
        if let Some(r) = &self.render { r.feed.shut(true); }
        self.feed.shut(false);
    }
}

/// 只有写了的部分才变
#[derive(Debug, Default, PartialEq)]
pub struct Out { pub revision: Option<u32>, pub patch:std::collections::BTreeMap<usize,El>, pub extra: Option<serde_json::Value>, pub bar: Option<Line>, pub sub: Option<String>, pub menu: Option<Vec<Line>>, pub ui: Option<Vec<El>>, pub isle: Option<Option<El>>, /** 控制中心里的内容 */ pub ctl: Option<Option<El>> }
impl Out {
    pub fn only_island_frame(&self) -> bool {
        let Some(extra) = self.extra.as_ref().and_then(|v| v.as_object()) else { return false };
        self.patch.is_empty() && self.bar.is_none() && self.sub.is_none() && self.menu.is_none()
            && self.ui.is_none() && self.isle.is_none() && self.ctl.is_none()
            && extra.contains_key("frame") && extra.iter().all(|(k, v)| {
                k == "frame" || matches!(k.as_str(), "dock" | "commands") && v.as_object().is_some_and(|m| m.is_empty())
            })
    }
}
#[derive(Debug, PartialEq)]
pub enum What { Pixels(crate::raster::Frame), Desktop(crate::layer::Notice), Peer(String, String, bool), Rpc(u32,serde_json::Value), Stats(String), Out(Box<Out>), Note(String, String, u32), Open(String, String), /** 脚本回写自己的设置：(版本, 键, 值) */ Set(u32, String, String), /** 文本设置项的下拉建议：(版本, 键, [(显示名, 值)]) */ Hints(u32, String, Vec<(String, String)>), Log(String, String), Err(String), /** 搜索结果：第几次问的 */ Found(u32, Vec<crate::seek::Found>), /** 改一块图层 */ Layer(crate::layer::Put), /** 拨一下 Dock 图标：(编号, 往哪边拨多远, 哪块屏的) */ Poke(u32, Option<(f32, f32)>, String), /** 子进程没了 */ Dead }
#[derive(Debug, PartialEq)]
pub struct Msg { pub id: String, pub what: What }
/// 同一个子进程中也会重载、重置单个插件。版本和待收消息在同一把锁下更新。
#[derive(Default)]
struct Inbox {
    queue: Vec<(u32, Msg)>,
    rev: u32,
    fields: std::collections::HashMap<String, (u32, Vec<crate::plugin::Field>)>,
}
impl Inbox {
    fn register(&mut self, id: &str, fields: &[crate::plugin::Field]) -> u32 {
        self.forget(id);
        self.queue.retain(|(_,m)|m.id!=id || !matches!(m.what,What::Out(..)));
        self.rev = self.rev.wrapping_add(1);
        self.fields.insert(id.into(), (self.rev, fields.to_vec()));
        self.rev
    }
    // 改设置不换版本，已排队的回写也要按新字段校验。
    fn set_fields(&mut self, id: &str, fields: &[crate::plugin::Field]) {
        let Some((_, cached)) = self.fields.get_mut(id) else { return };
        fields.clone_into(cached);
        self.queue.retain(|(_, m)| match &m.what {
            What::Set(_, k, v) if m.id == id => crate::plugin::check_write(fields, k, v).is_some(),
            What::Hints(_, k, _) if m.id == id => fields.iter().any(|f| f.key == *k && f.ctl == crate::plugin::Ctl::Text),
            _ => true,
        });
    }
    fn forget(&mut self, id: &str) {
        self.fields.remove(id);
        self.queue.retain(|(_, m)| m.id != id || !matches!(m.what, What::Set(..) | What::Hints(..) | What::Rpc(..)));
    }
    fn receive(&mut self, gen: u32, m: Msg) -> bool {
        // A frame from the other pipe can arrive after the script exited.
        if self.queue.last().is_some_and(|(g,m)| *g == gen && m.what == What::Dead) { return false; }
        match &m.what {
            What::Out(o) if o.revision.is_some() => if self.fields.get(&m.id).map(|x|x.0)!=o.revision {return false;},
            What::Rpc(rev,_) => if !self.fields.get(&m.id).is_some_and(|x| x.0==*rev) {return false;},
            What::Set(rev, k, v) => {
                let Some((current, fields)) = self.fields.get(&m.id) else { return false };
                // 先校验再合并，否则一个坏值会挤掉前一个合法值。
                if rev != current || crate::plugin::check_write(fields, k, v).is_none() { return false; }
            }
            What::Hints(rev, k, _) => {
                let Some((current, fields)) = self.fields.get(&m.id) else { return false };
                if rev != current || !fields.iter().any(|f| f.key == *k && f.ctl == crate::plugin::Ctl::Text) { return false; }
            }
            _ => {}
        }
        push(&mut self.queue, gen, m)
    }
}

/// 字符串写成 JSON
pub fn quote(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o += "\\\"",
            '\\' => o += "\\\\",
            c if (c as u32) < 0x20 || matches!(c, '\u{2028}' | '\u{2029}') => o += &format!("\\u{:04x}", c as u32),
            c => o.push(c),
        }
    }
    o + "\""
}
/// 一组字符串键值写成 JSON 对象
pub fn object<'a>(v: impl IntoIterator<Item = (&'a str, &'a str)>) -> String { format!("{{{}}}", v.into_iter().map(|(k, v)| format!("{}:{}", quote(k), quote(v))).collect::<Vec<_>>().join(",")) }

fn get(o: &JsonObject, k: &str) -> Option<IJsonValue> { o.GetNamedValue(&HSTRING::from(k)).ok()?.cast().ok() }
use windows::core::Interface;
/// 文字、数字、真假都写成文字，和 plugin.ini 里的写法一致；数组用逗号隔开
fn text(v: &IJsonValue) -> Option<String> {
    Some(match v.ValueType().ok()? {
        JsonValueType::String => v.GetString().ok()?.to_string(),
        JsonValueType::Number => v.GetNumber().ok()?.to_string(),
        JsonValueType::Boolean => (v.GetBoolean().ok()? as u8).to_string(),
        JsonValueType::Array => {
            let a = v.GetArray().ok()?;
            let one = |i| a.GetStringAt(i).map(|s| s.to_string().replace(',', "，")).or_else(|_| a.GetNumberAt(i).map(|n| n.to_string())).ok();
            (0..a.Size().ok()?.min(60)).filter_map(one).collect::<Vec<_>>().join(",")
        }
        _ => return None,
    })
}
fn word(o: &JsonObject, k: &str) -> String { get(o, k).and_then(|v| text(&v)).unwrap_or_default() }
fn list(v: &IJsonValue, max: usize) -> Vec<JsonObject> { v.GetArray().map(|a| (0..a.Size().unwrap_or(0)).filter_map(|i| a.GetObjectAt(i).ok()).take(max).collect()).unwrap_or_default() }

const KEYS: [&str; 37] = ["right", "sub", "value", "icon", "color", "open", "args", "act", "check", "dim", "bold", "fit", "size", "cols", "data", "labels", "level", "refresh", "min", "max", "step", "options", "w", "draw", "bare", "live", "aux_icon", "aux_act", "aux_open", "aux_args", "copy", "drop", "preview_act", "sel_act", "esc_act", "indent", "panel_only"];
/// 画布的指令：一整段，或一条一个的数组。数组里的分号换成全角，一条不会变成两条
fn ops(v: &IJsonValue) -> Option<String> {
    let Ok(a) = v.GetArray() else { return text(v) };
    Some((0..a.Size().ok()?.min(crate::canvas::MAX as u32)).filter_map(|i| Some(a.GetStringAt(i).ok()?.to_string().replace(';', "；"))).collect::<Vec<_>>().join(";"))
}
/// 面板内容。{tag:'columns', items:[[…],[…]]} 摊平成和文字写法一样的 columns … col … end
fn els(v: &IJsonValue) -> Vec<El> {
    let one = |o: &JsonObject| Some(el(o, panel::tag(&word(o, "tag"))?));
    let mut out = vec![];
    for o in list(v, panel::MAX) {
        out.extend(one(&o));
        let Some(a) = get(&o, "items").filter(|_| word(&o, "tag") == "columns").and_then(|v| v.GetArray().ok()) else { continue };
        for i in 0..a.Size().unwrap_or(0).min(panel::MAX as u32) {
            let Ok(c) = a.GetArrayAt(i) else { continue };
            if i > 0 { out.push(panel::blank(panel::Tag::Col, "")); }
            for j in 0..c.Size().unwrap_or(0).min(panel::MAX as u32) { if let Ok(o) = c.GetObjectAt(j) { out.extend(one(&o).filter(|e| !matches!(e.tag, panel::Tag::Columns | panel::Tag::Col | panel::Tag::End))); } }
            if out.len() > panel::MAX { break; }
        }
        out.push(panel::blank(panel::Tag::End, ""));
        if out.len() > panel::MAX { break; }
    }
    out.truncate(panel::MAX);
    panel::tidy(out)
}
/// 元素的选项和 plugin.ini 里同名同义，由 panel.rs 逐个校验；不认识的键略过，旧版本也能显示新插件
fn el(o: &JsonObject, tag: panel::Tag) -> El {
    let mut e = panel::blank(tag, &word(o, "text"));
    for k in KEYS {
        let Some(v) = get(o, k).and_then(|v| if k == "draw" { ops(&v) } else { text(&v) }) else { continue };
        // 开关类的写 false 等于没写
        if matches!(k, "dim" | "bold" | "fit" | "refresh" | "bare" | "live" | "drop" | "indent" | "panel_only") && v != "1" { continue; }
        panel::opt(&mut e, k, &v);
    }
    e
}
/// 放在哪块屏：见 view::tag；写 null 是主位
fn screen(o: &JsonObject) -> String { word(o, "screen").chars().take(40).collect() }
/// 图层：没写的不动，v 是 null 就拿掉
fn layer(m: &JsonObject) -> crate::layer::Put {
    let name = word(m, "name").chars().take(40).collect();
    let Some(o) = get(m, "v").and_then(|v| v.GetObject().ok()) else { return crate::layer::Put { name, gone: true, ..Default::default() } };
    let n = |k: &str| word(&o, k).parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(-20000.0, 20000.0));
    // 外层 None 是没写，Some(None) 是撤销覆盖，重新跟随主程序。
    let material = get(&o, "material").and_then(|v| {
        use crate::config::{FROST, LIQUID, CLEAR, SOLID};
        if v.ValueType().ok()? == JsonValueType::Null { return Some(None); }
        Some(match v.GetString().ok()?.to_string().as_str() {
            "follow" => None, "frost" => Some(FROST), "liquid" => Some(LIQUID),
            "clear" => Some(CLEAR), "solid" => Some(SOLID), _ => return None,
        })
    });
    let unit = |key: &str| {
        let v = get(&o, key)?;
        if v.ValueType().ok()? == JsonValueType::Null { return Some(None); }
        let n = v.GetNumber().ok()?;
        n.is_finite().then(|| Some(n.clamp(0.0, 1.0) as f32))
    };
    let coord = |k: &str| get(m, k)?.GetNumber().ok().map(|v| v as f32).filter(|v| v.is_finite());
    crate::layer::Put { name, motion: coord("mx").zip(coord("my")), material, opacity:n("opacity"),scale:n("scale"),rotate:n("rotate"),
        files:get(&o,"acceptDrop").map(|v|v.GetArray().ok().is_some_and(|a|(0..a.Size().unwrap_or(0).min(8)).any(|i|a.GetStringAt(i).is_ok_and(|v|v=="files")))),
        alpha: unit("alpha"), blur: unit("blur"), x: n("x"), y: n("y"), w: n("w"), h: n("h"), draw: get(&o, "draw").and_then(|v| ops(&v)).map(|s| crate::canvas::parse(&s)), hit: get(&o, "hit").and_then(|v| text(&v)).map(|t| t == "1"), deep: get(&o, "level").and_then(|v| text(&v)).map(|t| t == "desktop"), glass: get(&o, "glass").map(|_| n("glass").unwrap_or(-1.0)), near: get(&o, "near").map(|_| n("near").unwrap_or(0.0)), screen: get(&o, "screen").map(|_| screen(&o)), gone: false }
}
/// 一条搜索结果；没有文字的不要
fn found(o: &JsonObject) -> Option<crate::seek::Found> {
    let clean = |k: &str, n: usize| word(o, k).chars().filter(|c| !c.is_control()).take(n).collect::<String>();
    // 复制的内容可以有换行
    let copy = word(o, "copy").chars().take(10_000).collect();
    Some(crate::seek::Found { text: clean("text", 200), sub: clean("sub", 200), icon: crate::plugin::hex(&word(o, "icon")).unwrap_or(0), open: clean("open", 1000), args: clean("args", 1000), act: clean("act", 100), copy }).filter(|f| !f.text.is_empty())
}
/// 顶栏文字、菜单项
fn line(o: &JsonObject) -> Line { line_in(o, 0) }
fn line_in(o: &JsonObject, depth: u8) -> Line {
    let clean = |k: &str, n: usize| word(o, k).chars().filter(|c| !c.is_control()).take(n).collect::<String>();
    let value = word(o, "value").parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0) as u8);
    let box_w = get(o, "box").and_then(|v| match v.ValueType().ok()? {
        JsonValueType::Boolean => Some(if v.GetBoolean().ok()? { 160.0 } else { 0.0 }),
        JsonValueType::Number => { let n = v.GetNumber().ok()? as f32; Some(if n.is_finite() && n > 0.0 { n.clamp(60.0, 320.0) } else { 0.0 }) }
        JsonValueType::String => { let s = v.GetString().ok()?.to_string(); Some(if s == "1" || s.eq_ignore_ascii_case("true") { 160.0 } else { s.parse::<f32>().ok().filter(|n| n.is_finite() && *n > 0.0).map_or(0.0, |n| n.clamp(60.0, 320.0)) }) }
        _ => None,
    }).unwrap_or(0.0);
    let chk = word(o, "check");
    let check = chk == "1" || chk.eq_ignore_ascii_case("true");
    let sub = if depth == 0 {
        get(o, "items").map(|v| list(&v, crate::plugin::MENU).iter().map(|c| line_in(c, 1)).collect()).unwrap_or_default()
    } else { vec![] };
    Line { text: clean("text", 80), compact: clean("compactText", 40), priority: word(o,"priority").parse::<u8>().ok().map(|n|n.min(100)), icon: crate::plugin::hex(&word(o, "icon")).unwrap_or(0), color: crate::plugin::hex(&word(o, "color")), value, open: clean("open", 1000), args: clean("args", 1000), act: clean("act", 100), sep: word(o, "sep") == "1", check, sub, refresh: false, box_w }
}
/// 图层的画布指令一帧有几百条，逐条向系统取太慢：先单独取出来，剩下的字段照旧解析。
/// 写法不常见的返回 None，整条走原来的路
fn split_draw(s: &str) -> Option<(String, Vec<crate::canvas::Op>)> {
    use serde_json::value::RawValue;
    use std::{borrow::Cow, collections::BTreeMap};
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Whole<'a> {
        t: &'a str,
        #[serde(borrow)] id: Option<&'a RawValue>,
        #[serde(borrow)] name: &'a RawValue,
        #[serde(borrow)] mx: Option<&'a RawValue>,
        #[serde(borrow)] my: Option<&'a RawValue>,
        #[serde(borrow)] v: BTreeMap<Cow<'a, str>, &'a RawValue>,
    }
    #[derive(serde::Deserialize)]
    struct Text<'a>(#[serde(borrow)] Cow<'a, str>);
    let mut m: Whole = serde_json::from_str(s).ok()?;
    if m.t != "layer" { return None; }
    let draw: Vec<Text> = serde_json::from_str(m.v.remove("draw")?.get()).ok()?;
    let ops = draw.iter().take(crate::canvas::MAX).filter_map(|d| if d.0.contains(';') { crate::canvas::op(&d.0.replace(';', "；")) } else { crate::canvas::op(&d.0) }).collect();
    let mut rest = format!("{{\"t\":\"layer\",\"name\":{}", m.name.get());
    for (k, v) in [("id", m.id), ("mx", m.mx), ("my", m.my)] { if let Some(v) = v { rest += &format!(",\"{k}\":{}", v.get()); } }
    let v: Vec<_> = m.v.iter().map(|(k, v)| format!("{}:{}", quote(k), v.get())).collect();
    Some((rest + ",\"v\":{" + &v.join(",") + "}}", ops))
}
pub fn parse(s: &str) -> Option<Msg> {
    if s.starts_with(r#"{"t":"layer","#) {
        if let Some((rest, ops)) = split_draw(s) {
            let mut m = parse_all(&rest)?;
            if let What::Layer(p) = &mut m.what { p.draw = Some(ops); }
            return Some(m);
        }
    }
    parse_all(s)
}
fn parse_all(s: &str) -> Option<Msg> {
    if s.starts_with(r#"{"t":"desktop","#) {
        #[derive(serde::Deserialize)]
        struct Report { id: String, data: crate::layer::Notice }
        let r: Report = serde_json::from_str(s).ok()?;
        if let crate::layer::Notice::Windows(v) = &r.data {
            if v.len() > 16 || v.iter().any(|w| w.name.chars().count() > 40 || w.screen.len() > 160
                || !(0.1..=16.).contains(&w.scale) || w.size.0 < 0. || w.size.1 < 0.
                || w.size.0 > 20000. || w.size.1 > 20000. || w.at.0.abs() > 50000. || w.at.1.abs() > 50000.) { return None; }
        }
        return Some(Msg { id: r.id, what: What::Desktop(r.data) });
    }
    let o = JsonObject::Parse(&HSTRING::from(s)).ok()?;
    let short = |k: &str, n: usize| word(&o, k).chars().take(n).collect::<String>();
    let what = match word(&o, "t").as_str() {
        "out" => What::Out(Box::new(Out {
            revision: word(&o,"rev").parse().ok(),
            patch: get(&o,"patch").into_iter().flat_map(|v|list(&v,panel::MAX)).filter_map(|item| {
                let idx=word(&item,"index").parse::<usize>().ok().filter(|i| *i<panel::MAX)?;
                let row=get(&item,"row")?.GetObject().ok()?;
                let tag=panel::tag(&word(&row,"tag"))?;
                Some((idx,el(&row,tag)))
            }).collect(),
            extra: get(&o, "extra").and_then(|v| serde_json::from_str(&v.Stringify().ok()?.to_string()).ok()),
            // null 是清空
            bar: get(&o, "bar").map(|v| v.GetObject().map(|o| line(&o)).unwrap_or_default()),
            sub: get(&o, "sub").map(|_| short("sub", 80)),
            menu: get(&o, "menu").map(|v| list(&v, crate::plugin::MENU).iter().map(line).collect()),
            ui: get(&o, "ui").map(|v| els(&v)),
            isle: get(&o, "island").map(|v| v.GetObject().ok().map(|o| el(&o, panel::Tag::Isle))),
            ctl: get(&o, "control").map(|v| v.GetObject().ok().map(|o| el(&o, panel::Tag::Isle))),
        })),
        "peer" => {
            let body = get(&o, "body")?.GetString().ok()?.to_string();
            if body.len() > 16 << 10 || serde_json::from_str::<serde_json::Value>(&body).is_err() { return None; }
            What::Peer(short("to", 40), body, word(&o, "reply") == "1")
        }
        "stats" => What::Stats(short("text",512)),
        "rpc" => {
            let body=word(&o,"body");
            if body.len()>16384 {return None;}
            What::Rpc(word(&o,"rev").parse().ok()?,serde_json::from_str(&body).ok()?)
        },
        "notify" => What::Note(short("title", 80), short("sub", 300), crate::plugin::hex(&word(&o, "icon")).unwrap_or(0)),
        "open" => What::Open(short("target", 2000), short("args", 2000)),
        "set" => {
            let id = get(&o, "id")?.GetString().ok()?.to_string();
            let rev = get(&o, "rev")?.GetNumber().ok()?;
            let k = get(&o, "k")?.GetString().ok()?.to_string();
            if id.is_empty() || rev != rev as u32 as f64 || !crate::plugin::write_key(&k) { return None; }
            let v = get(&o, "v")?.GetString().ok()?.to_string();
            return Some(Msg { id, what: What::Set(rev as u32, k, v.chars().take(2048).collect()) });
        }
        "log" => What::Log(short("level", 8), short("text", 500)),
        "hints" => {
            let id = get(&o, "id")?.GetString().ok()?.to_string();
            let rev = get(&o, "rev")?.GetNumber().ok()?;
            let k = get(&o, "k")?.GetString().ok()?.to_string();
            if id.is_empty() || rev != rev as u32 as f64 || !crate::plugin::write_key(&k) { return None; }
            let arr = get(&o, "list")?.GetArray().ok()?;
            let clean = |s: String, n: usize| s.chars().filter(|c| !c.is_control()).take(n).collect::<String>();
            let mut items = Vec::new();
            for i in 0..arr.Size().unwrap_or(0).min(128) {
                if items.len() >= 16 { break; }
                let Ok(it) = arr.GetObjectAt(i) else { continue };
                let Some(lv) = get(&it, "label").filter(|v| v.ValueType().ok() == Some(JsonValueType::String)) else { continue };
                let Some(vv) = get(&it, "value").filter(|v| v.ValueType().ok() == Some(JsonValueType::String)) else { continue };
                let (Ok(ls), Ok(vs)) = (lv.GetString(), vv.GetString()) else { continue };
                let label = clean(ls.to_string(), 48).trim().to_string();
                if label.is_empty() { continue; }
                let value = clean(vs.to_string(), 300);
                items.push((label, value));
            }
            return Some(Msg { id, what: What::Hints(rev as u32, k, items) });
        }
        "layer" => What::Layer(layer(&o)),
        "poke" => {
            let n = |k: &str| word(&o, k).parse::<f32>().ok().filter(|v| v.is_finite()).map(|v| v.clamp(-1000.0, 1000.0));
            What::Poke(word(&o, "n").parse().ok()?, n("x").zip(n("y")), screen(&o))
        }
        "error" => What::Err(short("text", 500)),
        "results" => What::Found(word(&o, "n").parse().ok()?, get(&o, "list").map(|v| list(&v, crate::seek::MOST).iter().filter_map(found).collect()).unwrap_or_default()),
        _ => return None,
    };
    Some(Msg { id: word(&o, "id"), what })
}

/// 不用 run 权限就能打开的：网页，和「:settings」这类主程序自己的命令
pub fn may_open(perms: &[String], t: &str) -> bool {
    let t = t.trim();
    t.is_empty() || t.starts_with("https://") || t.starts_with("http://") || t.starts_with(':') || perms.iter().any(|p| p == "run")
}

/// 收进队列，返回是不是要叫醒界面。同一个插件连着改界面时合并成一条
fn push(v: &mut Vec<(u32, Msg)>, gen: u32, m: Msg) -> bool {
    let Msg { id, what } = m;
    let what = match what {
        What::Out(n) => {
            if *n == Out::default() { return false; }
            let old = v.iter_mut().rev().find_map(|x| match &mut x.1.what { What::Out(o) if x.0 == gen && x.1.id == id => Some(o), _ => None });
            if let Some(o) = old {
                macro_rules! over { ($($k:ident)*) => { $(if n.$k.is_some() { o.$k = n.$k; })* } }
                if n.ui.is_some() {o.patch.clear();}
                o.patch.extend(n.patch);
                over!(bar sub menu ui isle ctl extra revision);
                return false;
            }
            What::Out(n)
        }
        What::Desktop(n @ crate::layer::Notice::Windows(_)) => {
            if let Some((g, last)) = v.last_mut() {
                if *g == gen && last.id == id && matches!(last.what, What::Desktop(crate::layer::Notice::Windows(_))) {
                    last.what = What::Desktop(n);
                    return false;
                }
            }
            What::Desktop(n)
        }
        // 一秒几十次的挪动，界面忙的时候只留最后的样子
        What::Layer(mut n) => {
            let old = v.iter_mut().rev().find_map(|x| match &mut x.1.what { What::Layer(o) if x.0 == gen && x.1.id == id && o.name == n.name => Some(o), _ => None });
            if old.is_some_and(|o| o.join(&mut n)) { return false; }
            What::Layer(n)
        }
        What::Set(rev, k, val) => {
            let old = v.iter_mut().rev().find_map(|x| match &mut x.1.what { What::Set(r, ok, ov) if x.0 == gen && x.1.id == id && *r == rev && *ok == k => Some(ov), _ => None });
            if let Some(ov) = old { *ov = val; return false; }
            What::Set(rev, k, val)
        }
        What::Hints(rev, k, items) => {
            let old = v.iter_mut().rev().find_map(|x| match &mut x.1.what { What::Hints(r, ok, ov) if x.0 == gen && x.1.id == id && *r == rev && *ok == k => Some(ov), _ => None });
            if let Some(ov) = old { *ov = items; return false; }
            What::Hints(rev, k, items)
        }
        w => w,
    };
    if v.len() >= QUEUE && what != What::Dead { return false; }
    if matches!(what, What::Pixels(..)) && v.iter().filter(|(_,m)| matches!(m.what, What::Pixels(..))).count() >= 8 { return false; }
    v.push((gen, Msg { id, what }));
    v.len() == 1
}

/// 每个脚本自己的管道和重启记录。进程启动、读写、等待退出都不占用界面线程。
#[derive(Default)]
struct Worker {
    tx: Option<Wire>,
    gen: u32,
    inbox: Arc<Mutex<Inbox>>,
    born: Vec<Instant>,
    layers: Option<Vec<PeerLayer>>,
    private_render: bool,
}

#[derive(Default)]
pub struct Link {
    workers: std::collections::BTreeMap<String, Worker>,
    layout: Option<(crate::layer::Layout, String)>,
    pub dark: bool,
    wake: Arc<std::sync::atomic::AtomicBool>,
    ui: isize,
}

fn wake(ui: isize, posted: &std::sync::atomic::AtomicBool) {
    use std::sync::atomic::Ordering::Relaxed;
    if ui == 0 || posted.swap(true, Relaxed) { return; }
    unsafe {
        if PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_PLUGIN), LPARAM(0)).is_err() {
            posted.store(false, Relaxed);
        }
    }
}

// 鼠标捕获时的调度由拥有窗口的绘制线程处理。

fn read_frame(header: &[u8], r: &mut impl Read) -> Option<crate::raster::Frame> {
    let mut it = std::str::from_utf8(header).ok()?.split_ascii_whitespace();
    let ticket = it.next()?.parse().ok()?;
    let w = it.next()?.parse().ok()?;
    let h = it.next()?.parse().ok()?;
    if it.next().is_some() { return None; }
    let mut pixels = vec![0; crate::raster::bytes(w,h)?];
    r.read_exact(&mut pixels).ok()?;
    Some(crate::raster::Frame { ticket,w,h,pixels })
}

// 和 run= 一样限制单个插件的 CPU 占用。宿主启动的外部程序另有自己的调度策略。
fn cpu_job(c: &Child) -> Option<windows::Win32::Foundation::HANDLE> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::System::JobObjects::*;
    unsafe {
        let job = CreateJobObjectW(None, None).ok()?;
        let mut lim = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        lim.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        let mut rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION { ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP, ..Default::default() };
        rate.Anonymous.CpuRate = 2500;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, &lim as *const _ as _, size_of_val(&lim) as u32).is_ok()
            && SetInformationJobObject(job, JobObjectCpuRateControlInformation, &rate as *const _ as _, size_of_val(&rate) as u32).is_ok()
            && AssignProcessToJobObject(job, HANDLE(c.as_raw_handle())).is_ok() {
            Some(job)
        } else { let _ = CloseHandle(job); None }
    }
}

impl Worker {
    fn send(&self, s: String) {
        let Some(t) = &self.tx else { return };
        if t.feed.send(&s) != Fed::Full { return; }
        #[cfg(not(test))]
        crate::config::log("插件进程一直不处理消息，重新启动它");
        t.feed.shut(true);
        if let Ok(mut slot) = t.child.try_lock() {
            if let Some(c) = slot.as_mut() { let _ = c.kill(); }
        }
    }
    fn start(&mut self, ui: isize, posted: Arc<std::sync::atomic::AtomicBool>, id: String, render: Option<Arc<render::Channel>>) -> Result<(), String> {
        if self.tx.is_some() { return Ok(()); }
        self.born.retain(|t| t.elapsed() < Duration::from_secs(600));
        if self.born.len() > TRIES { return Err(t!("plugin.js.crash").into()); }
        use std::os::windows::process::CommandExt;
        let e = |e: std::io::Error| t!("plugin.js.start", e);
        #[cfg(not(test))]
        let exe = std::env::current_exe().map_err(e)?;
        #[cfg(test)]
        let exe = std::env::var_os("DESKGLAZE_TEST_HOST").ok_or("missing DESKGLAZE_TEST_HOST")?;
        self.gen = self.gen.wrapping_add(1);
        let gen = self.gen;
        let inbox = self.inbox.clone();
        let (feed, child) = (Arc::new(Feed::new(LINES, BYTES)), Arc::new(Mutex::new(None)));
        let wire = Wire { feed: feed.clone(), child: child.clone(), render: render.clone() };
        let small = || std::thread::Builder::new().stack_size(256 * 1024);
        small().spawn(move || {
            let tell = move |m| if inbox.lock().unwrap().receive(gen, m) { wake(ui, &posted); };
            let run = || -> std::io::Result<()> {
                let mut c = Command::new(&exe).arg("--plugin-host").env("DESKGLAZE_HOST_PID", std::process::id().to_string())
                    .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0x0800_4000).spawn()?;
                let mut w = c.stdin.take().unwrap();
                let mut r = BufReader::new(c.stdout.take().unwrap());
                let job = cpu_job(&c);
                *child.lock().unwrap() = Some(c);
                if let Some(r) = &render {
                    if let Err(e) = r.start(exe.as_os_str().to_owned(),id.clone(),feed.clone(),child.clone(),tell.clone()) {
                        r.fail();
                        crate::config::log(&format!("插件绘制服务启动失败: {e}"));
                        if let Some(c) = child.lock().unwrap().as_mut() { let _ = c.kill(); }
                    }
                }
                let writer = small().spawn(move || {
                    while let Some(s) = feed.pull() {
                        if w.write_all(s.as_bytes()).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush()).is_err() { break; }
                    }
                });
                if writer.is_ok() {
                    let mut b = vec![];
                    loop {
                        b.clear();
                        match (&mut r).take(LINE).read_until(b'\n', &mut b) { Ok(n) if n > 0 && b.ends_with(b"\n") => {} _ => break }
                        if let Some(draw) = &render {
                            let Ok(s) = std::str::from_utf8(&b) else { continue };
                            if s.starts_with(r#"{"t":"layer","#) {
                                // Only layer updates cross from the script into its own drawing pipe.
                                if matches!(draw.feed.send(s.trim_end()),Fed::Shut|Fed::Full) { break; }
                            } else if let Some(m) = parse(s).filter(|m|m.id==id && !matches!(m.what,What::Layer(_)|What::Desktop(_))) {
                                tell(m);
                            }
                        } else if let Some(header) = b.strip_prefix(b"DGPIX ") {
                            let Some(frame) = read_frame(header, &mut r) else { break };
                            tell(Msg { id: id.clone(), what: What::Pixels(frame) });
                        } else if let Some(m) = std::str::from_utf8(&b).ok().and_then(parse).filter(|m| m.id == id) { tell(m); }
                    }
                }
                if let Some(mut c) = child.lock().unwrap().take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                if let Some(job) = job { unsafe { let _ = CloseHandle(job); } }
                writer.map(|_| ())
            };
            if let Err(err) = run() { crate::config::log(&format!("插件 {id} 启动失败: {err}")); }
            tell(Msg { id: id.clone(), what: What::Dead });
        }).map_err(e)?;
        self.tx = Some(wire);
        Ok(())
    }
    fn event(&self, id: &str, name: &str, data: &str) {
        let msg = format!("{{\"t\":\"event\",\"id\":{},\"name\":{},\"data\":{data}}}", quote(id), quote(name));
        if name.starts_with('@') && name != "@reply" {
            if let Some(r) = self.tx.as_ref().and_then(|t|t.render.as_ref()) {
                r.feed.send(&msg);
                if name != "@layers" { return; }
            }
        }
        self.send(msg);
    }
}

#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PeerLayer {
    pub name: String, pub x: f32, pub y: f32, pub w: f32, pub h: f32, pub hit: bool, #[serde(default)] pub deep: bool, pub screen: String,
}
fn merge_layers(list: &mut Vec<PeerLayer>, p: &crate::layer::Put) -> bool {
    let at = list.iter().position(|l| l.name == p.name);
    if p.gone {
        if let Some(k) = at { list.remove(k); return true; }
        return false;
    }
    let i = match at {
        Some(k) => k,
        None if list.len() < 16 => {
            list.push(PeerLayer { name: p.name.clone(), hit: true, ..Default::default() });
            list.len() - 1
        }
        _ => return false,
    };
    let l = &mut list[i];
    let mut changed = at.is_none();
    macro_rules! set { ($($key:ident)*) => { $(if let Some(v) = &p.$key {
        if *v != l.$key { l.$key.clone_from(v); changed = true; }
    })* } }
    set!(x y w h hit deep screen);
    changed
}

impl Link {
    pub(crate) fn layout(&mut self, layout: crate::layer::Layout) {
        if self.layout.as_ref().is_some_and(|(last,_)| last == &layout) { return; }
        crate::raster::reset();
        let json = serde_json::to_string(&layout).unwrap();
        for (id,w) in &self.workers { w.event(id, "@layout", &json); }
        self.layout = Some((layout, json));
    }
    pub fn owns(&self, id: &str, hwnd: isize) -> bool {
        let Some(t) = self.workers.get(id).and_then(|w| w.tx.as_ref()) else { return false };
        if let Some(r) = &t.render { return r.owns(hwnd); }
        let Ok(c) = t.child.try_lock() else { return false };
        let mut pid = 0;
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid)); }
        c.as_ref().is_some_and(|p| p.id() == pid)
    }
    pub fn launch(&mut self, share_layers: bool, ui: isize, id: &str, rest: &str, fields: &[crate::plugin::Field]) -> Result<(), String> {
        self.ui = ui;
        self.clear_layers(id);
        let w = self.workers.entry(id.into()).or_default();
        // 重载时窗口、图片、合成器和旧队列一起退场。不等旧进程退出。
        if w.tx.is_some() {
            w.send(format!(r#"{{"t":"unload","id":{}}}"#, quote(id)));
            w.tx = None;
            w.inbox = Default::default();
        }
        let draw = self.layout.as_ref().filter(|_| !w.private_render)
            .map(|(_,layout)| render::Channel::new(id,layout,rest)).transpose().map_err(|e|e.to_string())?;
        w.start(ui, self.wake.clone(), id.into(), draw)?;
        w.layers = share_layers.then(Vec::new);
        let rev = w.inbox.lock().unwrap().register(id, fields);
        // 在脚本首次执行前送入当前快照，desk.peers() 在顶层也能用。
        let w = &self.workers[id];
        if share_layers {
            for (from, src) in &self.workers {
                if let Some(list) = src.layers.as_ref().filter(|l| !l.is_empty()) {
                    w.event(from, "@layers", &serde_json::to_string(list).unwrap());
                }
            }
        }
        if let Some(t) = &w.tx {
            if self.layout.is_some() { crate::raster::attach(id, t.paint_queue()); }
        }
        let layout = self.layout.as_ref().filter(|_|w.private_render).map_or("null", |(_,s)| s.as_str());
        w.send(format!("{{\"t\":\"load\",\"id\":{},\"bridge\":true,\"layout\":{layout},\"rev\":{rev},\"dark\":{},{rest}}}", quote(id), self.dark));
        Ok(())
    }
    pub fn reset(&mut self, id: &str, fields: &[crate::plugin::Field]) {
        if let Some(w) = self.workers.get(id).filter(|w| w.tx.is_some()) {
            let rev = w.inbox.lock().unwrap().register(id, fields);
            w.send(format!("{{\"t\":\"reset\",\"id\":{},\"rev\":{rev}}}", quote(id)));
        }
    }
    pub fn set_fields(&mut self, id: &str, fields: &[crate::plugin::Field]) {
        if let Some(w) = self.workers.get(id) { w.inbox.lock().unwrap().set_fields(id, fields); }
    }
    pub fn forget_sets(&mut self, id: &str) {
        if let Some(w) = self.workers.get(id) { w.inbox.lock().unwrap().forget(id); }
    }
    pub fn keep(&mut self, keep: &[&str]) {
        let gone: Vec<_> = self.workers.keys().filter(|id| !keep.contains(&id.as_str())).cloned().collect();
        for id in gone {
            self.clear_layers(&id);
            crate::raster::detach(&id);
            if let Some(w) = self.workers.remove(&id) { w.send(format!("{{\"t\":\"unload\",\"id\":{}}}", quote(&id))); }
        }
    }
    pub fn event(&self, id: &str, name: &str, data: &str) {
        if let Some(w) = self.workers.get(id) { w.event(id, name, data); }
    }
    pub fn has(&self, id: &str) -> bool { self.workers.get(id).is_some_and(|w| w.tx.is_some()) }
    // 图层变更只分发几何数据。
    fn publish(&self, from: &str, list: &[PeerLayer]) {
        let mut json = None;
        for (id, w) in &self.workers {
            if id != from && w.layers.is_some() {
                w.event(from, "@layers", json.get_or_insert_with(|| serde_json::to_string(list).unwrap()));
            }
        }
    }
    fn clear_layers(&mut self, id: &str) {
        if self.workers.get_mut(id).and_then(|w| w.layers.take()).is_some_and(|l| !l.is_empty()) {
            self.publish(id, &[]);
        }
    }
    fn relay(&self, from: &str, to: &str, body: &str, reply: bool) {
        let data = format!("{{\"from\":{},\"data\":{body}}}", quote(from));
        for (id, w) in &self.workers {
            if id != from && w.layers.is_some() && (to == "*" || to == id) {
                w.event(id, if reply { "@reply" } else { "peer" }, &data);
            }
        }
    }
    /// 每轮给每个进程固定份额，积压的下一轮再处理。退出时丢掉这一代尚未显示的内容。
    pub fn take(&mut self) -> Vec<Msg> {
        self.wake.store(false, std::sync::atomic::Ordering::Relaxed);
        let mut out = vec![];
        let mut updates = vec![];
        let mut peers = vec![];
        let mut more = false;
        for (id, w) in &mut self.workers {
            if w.tx.is_none() { continue; }
            let Ok(mut inbox) = w.inbox.try_lock() else { more = true; continue };
            if inbox.queue.last().is_some_and(|(gen,m)| *gen == w.gen && m.what == What::Dead) {
                w.private_render |= w.tx.as_ref().and_then(|t|t.render.as_ref()).is_some_and(|r|r.failed());
                w.tx = None;
                crate::raster::detach(id);
                w.born.push(Instant::now());
                inbox.queue.clear();
                inbox.fields.clear();
                if w.layers.take().is_some_and(|l| !l.is_empty()) { updates.push(id.clone()); }
                out.push(Msg { id: id.clone(), what: What::Dead });
                continue;
            }
            let n = inbox.queue.len().min(16);
            more |= n < inbox.queue.len();
            let mut moved = false;
            for (gen, m) in inbox.queue.drain(..n) {
                if gen != w.gen || &m.id != id { continue; }
                match m.what {
                    What::Peer(to, data, reply) => {
                        if w.layers.is_some() { peers.push((id.clone(), to, data, reply)); }
                        continue;
                    }
                    What::Desktop(crate::layer::Notice::Windows(ref items)) => if let Some(list) = &mut w.layers {
                        let next = items.iter().map(|l| PeerLayer {
                            name:l.name.clone(), screen:l.screen.clone(), hit:l.hit, deep:l.deep,
                            x:l.at.0, y:l.at.1, w:l.size.0, h:l.size.1,
                        }).collect::<Vec<_>>();
                        if next != *list { *list = next; moved = true; }
                    },
                    What::Layer(ref p) => if let Some(list) = &mut w.layers { moved |= merge_layers(list, p); },
                    _ => {}
                }
                out.push(m);
            }
            if moved { updates.push(id.clone()); }
        }
        for id in updates { self.publish(&id, self.workers[&id].layers.as_deref().unwrap_or_default()); }
        for (id, to, data, reply) in peers { self.relay(&id, &to, &data, reply); }
        if more { wake(self.ui, &self.wake); }
        out
    }
}

#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::Tag;
    fn mock() -> Worker {
        Worker { tx: Some(Wire { feed: Arc::new(Feed::new(64, 65536)), child: Default::default(), render: None }), ..Default::default() }
    }
    /// 单独取画布指令的快路，和整条解析的结果必须一样
    #[test]
    fn layer_drawings_parse_the_same_both_ways() {
        let many = format!("[{}]", vec![r##""rect 1 2 3 4 0 #ff0000""##; crate::canvas::MAX + 5].join(","));
        let mixed = format!("[\"nope\",{}]", vec![r##""circle 1 2 3 #ff000080""##; crate::canvas::MAX].join(","));
        let draws = ["[]", r#"["rect 1 2 3 4 0 fg"]"#, r#"["text 0 0 90 20 12 l fg a;b; c","rect 1 2 3 4 0 #12345678"]"#, r#"["text 0 0 90 20 12 l fg \u4f60\"\\\ud83d\ude00 x","","  ","bad","rect 1 2"]"#,
            r#""rect 1 2 3 4 0 fg;circle 1 1 1 fg""#, "null", "5", r#"["rect 1 2 3 4 0 fg",5,null,"circle 1 1 1 fg"]"#, r#"[["rect 1 2 3 4 0 fg"]]"#, r#"["text 0 0 90 20 12 l fg \ud83d"]"#, &many, &mixed];
        let rests = ["", r#""x":-5,"y":1e9,"w":"30","h":null,"opacity":.5,"#, r#""x":-5,"y":1e9,"w":"30","h":null,"opacity":0.5,"scale":2,"rotate":9,"#, r#""material":null,"alpha":2,"blur":null,"glass":null,"hit":true,"level":"desktop","near":8,"screen":"a\"b","acceptDrop":["files"],"#, r#""x":1,"x":2,"draw":["circle 9 9 9 fg"],"#];
        let mut quick = 0;
        for d in draws { for r in rests { for head in [r#""id":"a","name":"p""#, r#""name":"p\"\n","mx":3,"my":-4.5"#, r#""id":null,"name":7,"mx":null,"my":"1""#, r#""name":"p","other":1"#] { for end in ["}}", "}}x", "}"] {
            let s = format!(r#"{{"t":"layer",{head},"v":{{{r}"draw":{d}{end}"#);
            quick += split_draw(&s).is_some() as u32;
            assert_eq!(parse(&s), parse_all(&s), "{}", &s[..s.len().min(400)]);
        } } } }
        assert!(quick > 60, "{quick}");
    }
    #[test]
    fn independent_queues_and_restart_budgets() {
        let mut l = Link::default();
        let mut a = mock();
        let b = mock();
        let log = |id: &str| Msg { id: id.into(), what: What::Log("info".into(), "test".into()) };
        for _ in 0..60 { a.inbox.lock().unwrap().receive(0, log("a")); }
        b.inbox.lock().unwrap().receive(0, log("spoofed"));
        b.inbox.lock().unwrap().receive(0, log("b"));
        a.born = vec![Instant::now(); TRIES];
        l.workers.insert("a".into(), a);
        l.workers.insert("b".into(), b);
        let batch = l.take();
        assert_eq!(batch.len(), 17);
        assert_eq!(batch.last().unwrap().id, "b");
        l.workers["a"].inbox.lock().unwrap().receive(0, Msg { id: "a".into(), what: What::Dead });
        assert_eq!(l.take(), [Msg { id: "a".into(), what: What::Dead }]);
        assert!(!l.has("a") && l.has("b"));
        assert!(l.launch(false, 0, "a", "", &[]).is_err());
        assert!(l.workers["b"].born.is_empty());
        l.keep(&["b"]);
        assert_eq!(l.workers.len(), 1);
    }
    #[test]
    fn relay_is_permission_scoped_and_coalesces_per_source() {
        let mut l = Link::default();
        for id in ["a", "b", "c", "private"] {
            let mut w = mock();
            w.layers = (id != "private").then(Vec::new);
            l.workers.insert(id.to_string(), w);
        }
        let mut p = crate::layer::Put { name: "pet".into(), x: Some(12.), y: Some(7.), ..Default::default() };
        let mut list = vec![];
        assert!(merge_layers(&mut list, &p));
        assert!(!merge_layers(&mut list, &p));
        l.publish("a", &list);
        p.x = Some(22.);
        p.y = None;
        assert!(merge_layers(&mut list, &p));
        l.publish("a", &list);
        l.publish("b", &list);
        l.relay("a", "*", "42", false);
        let feed = |id: &str| l.workers[id].tx.as_ref().unwrap().feed.clone();
        assert!(feed("private").next().is_none());
        assert!(feed("a").next().unwrap().contains(r#""id":"b""#));
        assert!(feed("a").next().is_none());
        let v: serde_json::Value = serde_json::from_str(&feed("c").next().unwrap()).unwrap();
        assert_eq!(v["id"], "a");
        assert_eq!(v["data"][0]["x"], 22.);
        assert_eq!(v["data"][0]["y"], 7.);
        assert!(feed("c").next().unwrap().contains(r#""id":"b""#));
        assert!(feed("c").next().unwrap().contains(r#""from":"a""#));
        assert!(feed("c").next().is_none());
        p.gone = true;
        assert!(merge_layers(&mut list, &p));
        assert!(list.is_empty());
    }
    #[test]
    #[ignore = "set DESKGLAZE_TEST_HOST to the production executable"]
    fn real_worker_crash_and_recovery() {
        use std::fs;
        fn wait(l: &mut Link, wanted: impl Fn(&Msg) -> bool) {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(10) {
                for m in l.take() {
                    eprintln!("{m:?}");
                    if wanted(&m) { return; }
                    assert!(!matches!(m.what, What::Err(..) | What::Dead));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("plugin response timed out");
        }
        fn sub(m: &Msg, id: &str, text: &str) -> bool {
            m.id == id && matches!(&m.what, What::Out(o) if o.sub.as_deref() == Some(text))
        }
        let root = std::env::temp_dir().join(format!("deskglaze-process-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.js"), r#"
            desk.on('layer', e => desk.layer('pet', {x:e.x-9,y:e.y-4,w:72,h:72}));
            desk.on('act', () => desk.send('b',{t:'ping'}));
            desk.on('peer', e => desk.sub(e.from + ':' + e.data.t));
            desk.sub('started');
        "#).unwrap();
        fs::write(root.join("b.js"), r#"
            let count = 0;
            desk.on('peer', e => desk.send(e.from,{t:'pong'}));
            desk.on('act', () => desk.sub((++count) + ':' + desk.peers('a').length));
            desk.sub('layers:' + desk.peers('a').length);
        "#).unwrap();
        let mut l = Link::default();
        let launch = |l: &mut Link, id: &str| {
            let dir = quote(&root.to_string_lossy());
            let rest = format!(r#""dir":{dir},"file":"{id}.js","data":{dir},"perms":["layer"],"sets":{{}},"lang":"en","api":11,"level":11"#);
            l.launch(true, 0, id, &rest, &[]).unwrap();
        };
        let child = |l: &Link, id: &str| l.workers[id].tx.as_ref().unwrap().child.clone();
        let pid = |l: &Link, id: &str| child(l, id).lock().unwrap().as_ref().unwrap().id();
        launch(&mut l, "a");
        wait(&mut l, |m| sub(m, "a", "started"));
        l.event("a", "layer", r#"{"name":"pet","type":"move","x":70,"y":80,"button":0}"#);
        wait(&mut l, |m| matches!(&m.what, What::Layer(p) if p.motion == Some((70.,80.)) && p.x == Some(61.)));
        launch(&mut l, "b");
        wait(&mut l, |m| sub(m, "b", "layers:1"));
        let survivor = pid(&l, "b");
        assert_ne!(pid(&l, "a"), survivor);
        l.event("a", "act", "{}");
        wait(&mut l, |m| sub(m, "a", "b:pong"));
        l.event("b", "act", "{}");
        wait(&mut l, |m| sub(m, "b", "1:1"));
        child(&l, "a").lock().unwrap().as_mut().unwrap().kill().unwrap();
        wait(&mut l, |m| m.id == "a" && m.what == What::Dead);
        l.event("b", "act", "{}");
        wait(&mut l, |m| sub(m, "b", "2:0"));
        launch(&mut l, "a");
        wait(&mut l, |m| sub(m, "a", "started"));
        assert_eq!(pid(&l, "b"), survivor);
        assert_eq!(l.workers["a"].born.len(), 1);
        assert!(l.workers["b"].born.is_empty());
        l.event("a", "act", "{}");
        wait(&mut l, |m| sub(m, "a", "b:pong"));
        l.keep(&[]);
        for id in ["a", "b"] { fs::remove_file(root.join(format!("{id}.js"))).unwrap(); }
        let _ = fs::remove_dir(&root);
    }
    #[test]
    fn pixel_frames_are_bounded_and_do_not_consume_the_next_line() {
        let mut input = &b"\x00\x12\x56\x78json"[..];
        let f = read_frame(b"12 1 1\n", &mut input).unwrap();
        assert_eq!(f.pixels, [0,0x12,0x56,0x78]);
        assert_eq!(input,b"json");
        for header in ["12 0 1","12 1 -1","12 4294967295 2","12 4096 4096","1 2 2 extra","1 2"] {
            assert!(read_frame(header.as_bytes(), &mut input).is_none());
            assert_eq!(input,b"json");
        }
        assert!(read_frame(b"1 8 8",&mut input).is_none());
    }
    #[test]
    #[ignore = "requires a Windows desktop and DESKGLAZE_TEST_HOST, creates off-screen fixtures"]
    fn separate_render_windows_and_frames() {
        use crate::layer::Notice;
        use std::fs;
        fn wait(l:&mut Link, id:&str, want:impl Fn(&What)->bool) -> Msg {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(12) {
                for m in l.take() {
                    if id==m.id && want(&m.what) { return m; }
                    assert!(!matches!(m.what, What::Err(..)|What::Dead|What::Layer(..)), "{m:?}");
                }
                std::thread::sleep(Duration::from_millis(4));
            }
            panic!("no response from {id}");
        }
        fn window(l:&mut Link, id:&str, x:f32) -> isize {
            let m = wait(l,id,|what| matches!(what,What::Desktop(Notice::Windows(v)) if v.len()==1 && v[0].shown && v[0].at.0==x));
            let What::Desktop(Notice::Windows(v)) = m.what else {unreachable!()};
            let hwnd = v[0].hwnd;
            assert!(l.owns(id,hwnd));
            eprintln!("plugin {id}, hwnd {hwnd}, x {x}");
            hwnd
        }
        let root = std::env::temp_dir().join(format!("deskglaze-render-test-{}",std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("main.js"), r#"
            desk.layer('canvas',{x:12,y:10,w:88,h:64,hit:false,draw:['rect 0 0 88 64 0 #f08060']});
            desk.on('act', e=>desk.layer('canvas',{x:e.x}));
        "#).unwrap();
        let mut l=Link::default();
        l.layout(crate::layer::test_layout());
        let dir=quote(&root.to_string_lossy());
        let rest=format!(r#""dir":{dir},"file":"main.js","data":{dir},"perms":["layer"],"sets":{{}},"level":11,"lang":"en","api":11"#);
        l.launch(true,0,"a",&rest,&[]).unwrap();
        let a=window(&mut l,"a",12.);
        l.launch(true,0,"b",&rest,&[]).unwrap();
        let b=window(&mut l,"b",12.);
        assert_ne!(a,b);
        assert!(!l.owns("a",b) && !l.owns("b",a));
        let service = |id:&str| l.workers[id].tx.as_ref().unwrap().render.as_ref().unwrap().pid.load(std::sync::atomic::Ordering::Acquire);
        assert_ne!(service("a"),0);
        assert_eq!(service("a"),service("b"));
        let pixels = |l:&mut Link, ticket| {
            let req = crate::raster::Request {ticket, size:[64.,32.], zoom:1., scale:1., ink:0,
                ops:crate::canvas::parse("rect 0 0 64 32 0 #ff0000")};
            let data = serde_json::to_string(&req).unwrap();
            l.workers["b"].tx.as_ref().unwrap().paint_queue().send(&format!(r#"{{"t":"paint","id":"b","data":{data}}}"#));
            let m = wait(l,"b", |what| matches!(what,What::Pixels(f) if f.ticket==ticket));
            let What::Pixels(f)=m.what else {unreachable!()};
            assert_eq!((f.w,f.h),(64,32));
            assert_eq!(&f.pixels[4*65..4*66], &[0,0,255,255]);
        };
        pixels(&mut l, 1);
        l.workers["a"].tx.as_ref().unwrap().child.lock().unwrap().as_mut().unwrap().kill().unwrap();
        wait(&mut l,"a", |what| *what==What::Dead);
        // Window destruction on A's STA is asynchronous. B must keep painting during cleanup.
        l.event("b","act",r#"{"x":36}"#);
        assert_eq!(window(&mut l,"b",36.),b);
        pixels(&mut l, 2);
        let deadline = Instant::now() + Duration::from_secs(3);
        while unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(HWND(a as _))) }.as_bool() {
            assert!(Instant::now()<deadline, "stale plugin window");
            std::thread::sleep(Duration::from_millis(5));
        }
        l.launch(true,0,"a",&rest,&[]).unwrap();
        window(&mut l,"a",12.);
        assert!(l.owns("b",b));
        l.keep(&[]);
        fs::remove_file(root.join("main.js")).unwrap();
        let _ = fs::remove_dir(root);
    }
    #[test]
    fn isolate_only_provider_frames() {
        let mut o = Out { extra: Some(serde_json::json!({"frame":{"rev":5},"commands":{},"dock":{}})), ..Default::default() };
        assert!(o.only_island_frame());
        o.isle = Some(None);
        assert!(!o.only_island_frame());
        o.isle = None;
        o.extra.as_mut().unwrap()["commands"]["jump"] = "open".into();
        assert!(!o.only_island_frame());
    }
    fn out(s: &str) -> Out { match parse(s).unwrap().what { What::Out(o) => *o, x => panic!("{x:?}") } }
    /// 分栏摊平成文字写法的顺序，画布指令可以一条一个
    #[test]
    fn widgets() {
        let ui = |s: &str| match parse(&format!(r#"{{"t":"out","id":"a","ui":{s}}}"#)).unwrap().what { What::Out(o) => o.ui.unwrap(), _ => unreachable!() };
        let v = ui(r#"[{"tag":"columns","items":[[{"tag":"switch","text":"a","check":true}],[{"tag":"columns","items":[[{"tag":"row","text":"b"}]]}]]},{"tag":"slider","min":5,"max":"60","value":7}]"#);
        use crate::panel::Tag::*;
        assert_eq!(v.iter().map(|e| e.tag).collect::<Vec<_>>(), [Columns, Switch, Col, End, Slider]);
        assert_eq!((v[1].on, v[4].lo, v[4].hi, v[4].value.as_str()), (Some(true), 5.0, 60.0, "7"));
        let v = ui(r#"[{"tag":"canvas","draw":["circle 1 1 1 fg","text 0 0 9 9 9 l fg a;circle 1 1 1 fg",5]},{"tag":"canvas","draw":"circle 1 1 1 fg;circle 1 1 1 fg"},{"tag":"select","options":["天","周"]}]"#);
        assert_eq!((v[0].draw.len(), v[1].draw.len(), v[2].labels.len()), (2, 2, 2));
        let i = out(r#"{"t":"out","id":"a","island":{"w":180,"draw":["img 10 4 18 18 4 a.png","ring 50 13 6 2 0.7 accent"]}}"#).isle.unwrap().unwrap();
        assert_eq!((i.w, i.draw.len(), i.bare), (180.0, 2, false));
        let bare = |v: &str| out(&format!(r#"{{"t":"out","id":"a","island":{{"text":"a","bare":{v}}}}}"#)).isle.unwrap().unwrap().bare;
        assert!(bare("true") && !bare("false"));
        let v = ui(r#"[{"tag":"canvas","draw":["circle 1 1 1 fg"]},{"tag":"button","panel_only":true,"act":"new"},{"tag":"canvas","panel_only":1,"act":"pick"},{"tag":"row","panel_only":false},{"tag":"input"}]"#);
        assert_eq!(v.len(), 5);
        assert_eq!(v.iter().filter(|e| e.on_island(true)).map(|e| e.tag).collect::<Vec<_>>(), [Canvas, Row]);
        assert_eq!(v.iter().filter(|e| e.on_island(false)).map(|e| e.tag).collect::<Vec<_>>(), [Row]);
        assert!(crate::panel::el("button edit | panel_only=1").unwrap().panel_only);
    }
    #[test]
    fn pokes() {
        let p = |s: &str| parse(&format!(r#"{{"t":"poke","id":"a",{s}}}"#)).map(|m| match m.what { What::Poke(n, by, on) => { assert_eq!(on, if s.contains("screen") { "ab" } else { "" }); (n, by) } x => panic!("{x:?}") });
        assert_eq!((p(r#""n":3,"x":5,"y":-9999"#), p(r#""n":3,"x":null,"y":null"#)), (Some((3, Some((5.0, -1000.0)))), Some((3, None))));
        assert_eq!(p(r#""n":3,"x":1,"y":2,"screen":"ab""#), Some((3, Some((1.0, 2.0)))));
        assert!(p(r#""n":-1,"x":1,"y":1"#).is_none() && p(r#""x":1,"y":1"#).is_none());
    }
    #[test]
    fn layers() {
        let l = |s: &str| match parse(&format!(r#"{{"t":"layer","id":"a","name":"p","v":{s}}}"#)).unwrap().what { What::Layer(l) => l, x => panic!("{x:?}") };
        let a = l(r#"{"x":5,"draw":["circle 1 1 1 fg","circle 2 2 2 fg"],"hit":false}"#);
        assert_eq!((a.x, a.y, a.draw.as_ref().unwrap().len(), a.hit, a.gone), (Some(5.0), None, 2, Some(false), false));
        assert!(l("null").gone);
        assert_eq!((a.screen, l(r#"{"screen":"ab"}"#).screen, l(r#"{"screen":null}"#).screen), (None, Some("ab".into()), Some(String::new())));
        let g = l(r#"{"level":"desktop","glass":18}"#);
        assert_eq!((g.near, l(r#"{"near":160}"#).near), (None, Some(160.0)));
        assert_eq!(l(r#"{"near":4000}"#).near, Some(4000.0));
        for bad in [r#"{"near":"NaN"}"#, r#"{"near":"-inf"}"#, r#"{"near":null}"#] {
            assert_eq!(l(bad).near, Some(0.0));
        }
        assert_eq!((g.deep, g.glass, l(r#"{"level":"top","glass":null}"#).glass, a.deep, a.glass), (Some(true), Some(18.0), Some(-1.0), None, None));
        let mut p = l(r#"{"material":"liquid","alpha":0.25,"blur":1.5}"#);
        assert_eq!((p.material, p.alpha, p.blur), (Some(Some(crate::config::LIQUID)), Some(Some(0.25)), Some(Some(1.0))));
        assert!(p.join(&mut l(r#"{"x":4,"material":"bad","alpha":"NaN","blur":false}"#)));
        assert_eq!((p.material, p.alpha, p.blur), (Some(Some(crate::config::LIQUID)), Some(Some(0.25)), Some(Some(1.0))));
        assert!(p.join(&mut l(r#"{"material":"follow","alpha":null,"blur":null}"#)));
        assert_eq!((p.material, p.alpha, p.blur), (Some(None), Some(None), Some(None)));
        assert_eq!(l(r#"{"material":null}"#).material, Some(None));
        assert_eq!(l(r#"{"alpha":-1}"#).alpha, Some(Some(0.0)));
        for (name, style) in [("frost", 0), ("liquid", 1), ("clear", 2), ("solid", 3)] {
            assert_eq!(l(&format!(r#"{{"material":"{name}"}}"#)).material, Some(Some(style)));
        }
        // 没来得及处理的合并成一条；拿掉之后又放上来的不合并
        let mut v = vec![];
        let m = |x: crate::layer::Put| Msg { id: "a".into(), what: What::Layer(x) };
        for s in [r#"{"x":5}"#, r#"{"x":6,"y":7}"#, "null", r#"{"x":8}"#, r#"{"y":9}"#] { push(&mut v, 1, m(l(s))); }
        let got: Vec<_> = v.iter().map(|x| match &x.1.what { What::Layer(l) => (l.x, l.y, l.gone), _ => unreachable!() }).collect();
        assert_eq!(got, [(Some(6.0), Some(7.0), false), (None, None, true), (Some(8.0), Some(9.0), false)]);
    }
    #[test]
    fn reading() {
        let o = out(r##"{"t":"out","id":"a","bar":{"text":"3 项","icon":"E9D5","color":"#FF0000","value":140},"ui":[{"tag":"row","text":"买菜 | open=calc.exe","check":true,"act":"t:1","dim":false},{"tag":"以后才有"},{"tag":"chart","data":[1,-2.5,3],"labels":["a,b","c"]},{"tag":"cell","value":40,"icon":"w63n"}]}"##);
        let b = o.bar.unwrap();
        assert_eq!((b.text.as_str(), b.icon, b.color, b.value), ("3 项", 0xE9D5, Some(0xFF0000), Some(100)));
        let u = o.ui.unwrap();
        // 文字里的竖线不会变成选项，不认识的元素跳过
        assert_eq!((u.len(), u[0].text.as_str(), u[0].open.as_str(), u[0].on, u[0].act.as_str(), u[0].dim), (3, "买菜 | open=calc.exe", "", Some(true), "t:1", false));
        assert_eq!((u[1].data.clone(), u[1].labels.clone(), u[2].wx, u[2].pct()), (vec![1.0, -2.5, 3.0], vec!["a，b".to_string(), "c".into()], Some((63, false)), Some(40.0)));
        // 没写的不动，null 是清空
        assert!(o.menu.is_none() && o.isle.is_none() && o.sub.is_none());
        let o = out(r#"{"t":"out","id":"a","bar":null,"island":null,"menu":[{"text":"甲","act":"x"},{"sep":true}]}"#);
        assert!(o.bar == Some(Line::default()) && o.isle == Some(None) && o.menu.as_ref().is_some_and(|m| m[0].act == "x" && m[1].sep));
        let e = out(r#"{"t":"out","id":"a","island":{"text":"专注","level":"urgent","value":5}}"#).isle.unwrap().unwrap();
        assert_eq!((e.tag, e.level, e.pct()), (Tag::Isle, crate::plugin::Level::Urgent, Some(5.0)));
        for s in ["", "[]", "{", r#"{"t":"没有","id":"a"}"#, r#"{"id":"a"}"#] { assert!(parse(s).is_none(), "{s}"); }
    }
    #[test]
    fn results() {
        let What::Found(n, l) = parse(r#"{"t":"results","id":"a","n":7,"list":[{"text":"42","sub":"6*7","icon":"E8EF","copy":"4\n2"},{"sub":"没有文字"},{"text":3,"open":":lock"}]}"#).unwrap().what else { panic!() };
        assert_eq!((n, l.len(), l[0].icon, l[0].copy.as_str(), l[1].text.as_str(), l[1].open.as_str()), (7, 2, 0xE8EF, "4\n2", "3", ":lock"));
        let many = format!(r#"{{"t":"results","id":"a","n":1,"list":[{}]}}"#, vec![r#"{"text":"x"}"#; 50].join(","));
        assert!(matches!(parse(&many).unwrap().what, What::Found(1, l) if l.len() == crate::seek::MOST));
        assert!(matches!(parse(r#"{"t":"results","id":"a","n":1,"list":"坏"}"#).unwrap().what, What::Found(1, l) if l.is_empty()) && parse(r#"{"t":"results","id":"a"}"#).is_none());
    }
    #[test]
    fn quoting() {
        let s = "a\"b\\c\n\u{2028}\u{1}中😀";
        let o = JsonObject::Parse(&HSTRING::from(object([("k", s)]))).unwrap();
        assert_eq!(word(&o, "k"), s);
        assert!(!quote(s).contains('\n'));
    }
    #[test]
    fn feed_keeps_the_newest_state() {
        let q = |s: &str| quote(s);
        let ev = |id: &str, name: &str, data: &str| format!("{{\"t\":\"event\",\"id\":{},\"name\":{},\"data\":{data}}}", q(id), q(name));
        let at = |id: &str, l: &str, what: &str, x: i32| ev(id, "layer", &format!("{{\"name\":{},\"type\":\"{what}\",\"x\":{x}}}", q(l)));
        let all = |f: &Feed| std::iter::from_fn(|| f.next()).collect::<Vec<_>>();
        let f = Feed::new(99, 1 << 20);
        let odd = "a\",\"type\":\"down";
        // 只留最新的位置；别的插件、别的图层各算各的，名字里有引号也分得清
        for x in 0..50 { f.send(&at("a", odd, "move", x)); f.send(&at("b", "p", "move", x)); f.send(&at("a", "p", "move", x)); }
        assert_eq!(all(&f), [at("a", odd, "move", 49), at("b", "p", "move", 49), at("a", "p", "move", 49)]);
        // 点击一下都不少，也不会跑到位置前面去
        let v = [at("a", "p", "move", 1), at("a", "p", "down", 1), at("a", "p", "move", 2), at("a", "p", "up", 2), at("a", "p", "up", 2)];
        for s in &v { assert_eq!(f.send(s), Fed::New); }
        assert_eq!((f.send(&at("a", "p", "move", 3)), f.send(&at("a", "p", "move", 4))), (Fed::New, Fed::Over));
        let got = all(&f);
        assert!(got[..5] == v && got[5..] == [at("a", "p", "move", 4)]);
        // 重新载入也是界线；靠近、离开只看最后一次，不和移动混在一起
        let load = "{\"t\":\"load\",\"id\":\"a\",\"rev\":1}";
        for s in [&ev("a", "space", "{\"w\":1}"), load, &ev("a", "space", "{\"w\":2}"), &at("a", "p", "near", 1), &at("a", "p", "move", 1), &at("a", "p", "far", 2)] { f.send(s); }
        assert_eq!(all(&f), [ev("a", "space", "{\"w\":1}"), load.into(), ev("a", "space", "{\"w\":2}"), at("a", "p", "far", 2), at("a", "p", "move", 1)]);
        // 输入框各记各的
        let put = |act: &str, t: &str| ev("a", "input", &object([("act", act), ("text", t)]));
        for s in [put("x", "1"), put("y", "1"), put("x", "12")] { f.send(&s); }
        assert_eq!(all(&f), [put("x", "12"), put("y", "1")]);
        for name in ["act", "show", "hide", "以后才有"] { for _ in 0..2 { assert_eq!(f.send(&ev("a", name, "{}")), Fed::New); } }
        for t in ["place", "wheel", "enter", "leave"] { for _ in 0..2 { assert_eq!(f.send(&at("a", "p", t, 1)), Fed::New); } }
        for s in ["", "坏的", "{\"t\":\"event\",\"id\":\"a", "{\"t\":\"event\",\"id\":\"a\\\""] { assert!(sort(s).1.is_none()); }
    }
    #[test]
    fn feed_is_bounded() {
        let act = "{\"t\":\"event\",\"id\":\"a\",\"name\":\"act\",\"data\":{}}";
        let f = Feed::new(3, 1 << 20);
        for _ in 0..3 { assert_eq!(f.send(act), Fed::New); }
        assert_eq!(f.send(act), Fed::Full);
        let f = Arc::new(Feed::new(99, act.len() * 2));
        // 比上限还长的一条，空着时也过得去
        assert_eq!(f.send(&"长".repeat(200)), Fed::New);
        assert_eq!((f.send(act), f.next().map(|s| s.len()), f.send(act), f.send(act), f.send(act)), (Fed::Full, Some(600), Fed::New, Fed::New, Fed::Full));
        // 等的一方在有空位后继续；关掉以后取完剩下的才结束
        let (g, s) = (f.clone(), act.to_string());
        let t = std::thread::spawn(move || g.wait(&s));
        assert_eq!(f.pull().as_deref(), Some(act));
        assert_eq!(t.join().unwrap(), Fed::New);
        f.shut(false);
        assert_eq!((f.send(act), f.pull().is_some(), f.pull().is_some(), f.pull()), (Fed::Shut, true, true, None));
        assert_eq!(f.q.lock().unwrap().bytes, 0);
    }
    /// 子进程不收消息：界面这边不等，攒满后结束它，读的一方报告它没了
    #[test]
    fn stuck_process_is_ended() {
        use std::os::windows::process::CommandExt;
        // 不读标准输入、自己也不退出
        let c = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdin(Stdio::piped()).stdout(Stdio::null()).creation_flags(0x0800_0000).spawn().unwrap();
        let (feed, child) = (Arc::new(Feed::new(4, 1 << 20)), Arc::new(Mutex::new(Some(c))));
        let l = Worker { tx: Some(Wire { feed: feed.clone(), child: child.clone(), render: None }), ..Default::default() };
        for _ in 0..4 { l.event("a", "act", "{}"); }
        assert!(child.lock().unwrap().as_mut().unwrap().try_wait().unwrap().is_none());
        for _ in 0..100 { l.event("a", "act", "{}"); }
        assert!(!child.lock().unwrap().as_mut().unwrap().wait().unwrap().success());
        assert!(feed.next().is_none() && feed.send("x") == Fed::Shut);
    }
    #[test]
    fn incremental_ui_is_merged_by_row_and_scoped_to_load() {
        let mut inbox=Inbox::default();
        let rev=inbox.register("a",&[]);
        let full=parse(r#"{"t":"out","id":"a","ui":[{"tag":"text","text":"old"}]}"#).unwrap();
        assert!(inbox.receive(1,full));
        let patch=|text:&str|parse(&serde_json::json!({"t":"out","id":"a","rev":rev,"patch":[{"index":0,"row":{"tag":"text","text":text}}]}).to_string()).unwrap();
        assert!(!inbox.receive(1,patch("first")));
        assert!(!inbox.receive(1,patch("second")));
        let What::Out(o)=&inbox.queue[0].1.what else {panic!()};
        assert_eq!(o.patch[&0].text,"second");
        inbox.register("a",&[]);
        assert!(!inbox.receive(1,patch("late")));
        assert!(inbox.queue.is_empty());
    }
    #[test]
    fn merging() {
        let (mut v, m) = (vec![], |s: &str| parse(s).unwrap());
        assert!(push(&mut v, 1, m(r#"{"t":"out","id":"a","bar":{"text":"1"},"sub":"x"}"#)));
        assert!(!push(&mut v, 1, m(r#"{"t":"out","id":"a","bar":{"text":"2"}}"#)) && !push(&mut v, 1, m(r#"{"t":"out","id":"b"}"#)));
        assert!(v.len() == 1 && matches!(&v[0].1.what, What::Out(o) if o.bar.as_ref().unwrap().text == "2" && o.sub.as_deref() == Some("x")));
        assert!(!push(&mut v, 1, m(r#"{"t":"set","id":"a","rev":1,"k":"pin","v":"bar"}"#)));
        assert!(!push(&mut v, 1, m(r#"{"t":"set","id":"a","rev":1,"k":"pin","v":"floor"}"#)));
        assert!(v.len() == 2 && matches!(&v[1].1.what, What::Set(1, k, val) if k == "pin" && val == "floor"));
        assert!(parse(r#"{"t":"set","id":"a","rev":1,"k":"","v":"1"}"#).is_none());
        for _ in 0..QUEUE * 2 { push(&mut v, 1, m(r#"{"t":"log","id":"a","text":"x"}"#)); }
        assert_eq!(v.len(), QUEUE);
        // 再满也收得到退出
        push(&mut v, 1, Msg { id: String::new(), what: What::Dead });
        assert_eq!(v.len(), QUEUE + 1);
    }
    #[test]
    fn writeback_rejects_malformed_and_stale_messages() {
        let fields = [crate::plugin::field("pin | 位置 | choice 顶栏:bar; 底部:floor").unwrap()];
        let mut inbox = Inbox::default();
        let write = |rev, v: &str| Msg { id: "a".into(), what: What::Set(rev, "pin".into(), v.into()) };
        let first = inbox.register("a", &fields);
        assert!(inbox.receive(1, write(first, "bar")));
        assert!(!inbox.receive(1, write(first, "floor")));
        assert!(!inbox.receive(1, write(first, "invalid")));
        assert_eq!(inbox.queue, [(1, write(first, "floor"))]);
        let next = inbox.register("a", &fields);
        assert!(inbox.queue.is_empty());
        assert!(!inbox.receive(1, write(first, "bar")));
        assert!(inbox.receive(1, write(next, "bar")));
        inbox.forget("a");
        assert!(!inbox.receive(1, write(next, "floor")));
        assert!(inbox.queue.is_empty());
        for bad in [r#""k":"pin""#, r#""k":"pin","v":{}"#, r#""k":["pin"],"v":"bar""#, r#""k":":isle","v":"1""#] {
            assert!(parse(&format!(r#"{{"t":"set","id":"a","rev":1,{bad}}}"#)).is_none());
        }
        assert!(parse(&format!(r#"{{"t":"set","id":"a","rev":1,"k":"{}","v":"bar"}}"#, "x".repeat(65))).is_none());
        assert!(parse(r#"{"t":"set","id":["a"],"rev":1,"k":"pin","v":"bar"}"#).is_none());
        assert!(parse(r#"{"t":"set","id":"a","rev":1.5,"k":"pin","v":"bar"}"#).is_none());
        // 带换行的长文本应先剥离控制字符再按 300 字限长，不丢失有效字符。
        let txt_fields = [crate::plugin::field("txt | 文 | text").unwrap()];
        let msg = parse(&format!(r#"{{"t":"set","id":"a","rev":1,"k":"txt","v":"{}"}}"#, "a\\n".repeat(200))).unwrap();
        let What::Set(1, k, v) = msg.what else { panic!() };
        assert_eq!(crate::plugin::check_write(&txt_fields, &k, &v).as_deref(), Some("a".repeat(200).as_str()));
    }
    #[test]
    fn writeback_tracks_run_permission() {
        let src = "js=main.js\nset=mode | 权限 | text net\npermissions={@mode}\nset=label | 标题 | text A\nmenu={@label}\nset=sw | 开关 | switch 0";
        let mut h = crate::plugin::Host::default();
        h.list.push(crate::plugin::test_plugin("a", src));
        let worker = h.live.workers.entry("a".into()).or_default();
        worker.tx = Some(Wire { feed: Arc::new(Feed::new(4, 4096)), child: Default::default(), render: None });
        let inbox = worker.inbox.clone();
        let a = inbox.lock().unwrap().register("a", &h.list[0].fields);
        let write = |id: &str, rev, k: &str| Msg { id: id.into(), what: What::Set(rev, k.into(), "1".into()) };
        assert!(!inbox.lock().unwrap().receive(1, write("a", a, "label")));
        h.set(&[("a".into(), "mode".into(), "run".into())]);
        let mut i = inbox.lock().unwrap();
        let b = i.register("b", &h.list[0].fields);
        assert!(i.receive(1, write("a", a, "label")));
        i.receive(1, write("a", a, "sw"));
        i.receive(1, write("b", b, "label"));
        drop(i);
        let pending = |id: &str, k: &str| (id.into(), k.into(), "1".into());
        h.sets_out = vec![pending("a", "label"), pending("a", "sw"), pending("b", "label")];
        h.set(&[]);
        assert_eq!(h.sets_out, [pending("a", "sw"), pending("b", "label")]);
        let mut i = inbox.lock().unwrap();
        assert_eq!(i.queue, [(1, write("a", a, "sw")), (1, write("b", b, "label"))]);
        i.queue.clear();
        assert!(!i.receive(1, write("a", a, "label")));
        assert!(i.receive(1, write("a", a, "sw")));
    }
    #[test]
    fn hints() {
        let m = parse(r#"{"t":"hints","id":"a","rev":1,"k":"cmd","list":[{"label":"Auto\n","value":""},{"label":"Tool","value":"tool\t1"},{"label":"   ","value":"ws"},{"label":123,"value":"num"},{"label":"","value":"skip"},{"label":"Bad","value":{}}]}"#).unwrap();
        let What::Hints(1, k, list) = m.what else { panic!() };
        assert_eq!(k, "cmd");
        assert_eq!(list, [("Auto".into(), String::new()), ("Tool".into(), "tool1".into())]);
        for bad in [
            r#"{"t":"hints","id":"a","rev":1,"k":"","list":[]}"#,
            r#"{"t":"hints","id":"a","rev":1,"k":":bad","list":[]}"#,
            r#"{"t":"hints","id":"a","rev":1.5,"k":"cmd","list":[]}"#,
            r#"{"t":"hints","id":"a","rev":1,"k":"cmd","list":"bad"}"#,
            r#"{"t":"hints","id":"a","rev":1,"k":"cmd"}"#,
        ] {
            assert!(parse(bad).is_none(), "{bad}");
        }
        let many = format!(r#"{{"t":"hints","id":"a","rev":1,"k":"cmd","list":[{}]}}"#, vec![format!(r#"{{"label":"{}","value":"{}"}}"#, "L".repeat(60), "V".repeat(350)); 20].join(","));
        let What::Hints(1, _, list) = parse(&many).unwrap().what else { panic!() };
        assert_eq!((list.len(), list[0].0.len(), list[0].1.len()), (16, 48, 300));
        let mut q = vec![];
        assert!(push(&mut q, 1, parse(r#"{"t":"hints","id":"a","rev":1,"k":"cmd","list":[{"label":"One","value":"1"}]}"#).unwrap()));
        assert!(!push(&mut q, 1, parse(r#"{"t":"hints","id":"a","rev":1,"k":"cmd","list":[{"label":"Two","value":"2"}]}"#).unwrap()));
        assert_eq!(q.len(), 1);
        assert!(matches!(&q[0].1.what, What::Hints(1, k, v) if k == "cmd" && v == &[("Two".into(), "2".into())]));
        let fields = [crate::plugin::field("cmd | 命令 | text").unwrap(), crate::plugin::field("sw | 开关 | switch 0").unwrap()];
        let mut inbox = Inbox::default();
        let rev = inbox.register("a", &fields);
        let hint = |r, k: &str| Msg { id: "a".into(), what: What::Hints(r, k.into(), vec![("X".into(), "x".into())]) };
        assert!(!inbox.receive(1, hint(rev, "sw")));
        assert!(!inbox.receive(1, hint(rev + 1, "cmd")));
        assert!(inbox.receive(1, hint(rev, "cmd")));
        inbox.forget("a");
        assert!(inbox.queue.is_empty());
    }
    #[test]
    fn opening() {
        let run = ["run".to_string()];
        for t in ["https://a.com", ":settings", ""] { assert!(may_open(&[], t)); }
        for t in ["calc.exe", "file:///c:/x.exe", "runas:cmd", "C:\\a.lnk", "ms-settings:x"] { assert!(!may_open(&[], t) && may_open(&run, t), "{t}"); }
    }
    #[test]
    fn menu_check_submenu_and_ui_indent() {
        let o = out(r#"{"t":"out","id":"a","menu":[{"text":"速度","check":true,"items":[{"text":"慢","act":"s:1","check":"true"},{"sep":true},{"text":"深层","act":"s:2","check":"1","items":[{"text":"应截断","act":"s:3"}]}]},{"text":"静音","act":"mute","check":false}],"ui":[{"tag":"switch","text":"父项","check":true},{"tag":"slider","text":"子项","indent":true,"min":0,"max":10,"value":5},{"tag":"row","text":"平级","indent":false}]}"#);
        let m = o.menu.unwrap();
        assert_eq!(m.len(), 2);
        assert!(m[0].check && !m[1].check);
        assert_eq!(m[0].sub.len(), 3);
        assert_eq!((m[0].sub[0].text.as_str(), m[0].sub[0].act.as_str(), m[0].sub[0].check), ("慢", "s:1", true));
        assert!(m[0].sub[1].sep);
        // 子菜单嵌套深度严格限 1 层
        assert!(m[0].sub[2].check && m[0].sub[2].sub.is_empty());
        let u = o.ui.unwrap();
        assert_eq!((u[0].indent, u[1].indent, u[2].indent), (false, true, false));
    }
}
