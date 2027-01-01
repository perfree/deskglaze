//! plugins-old 里换下来的旧插件：算一算占了多少，主人确认后清掉用不着的。
//! 装了新的以后每个插件只留最近两份，更早的自动清掉。
//! 只清和发布时一字不差、随时能重新下载的；还能换回去的、改过的、说不清的都留着。
use super::{jobs, linked, meta, receipt, Job, Receipt, StoreDoc};
use crate::{dist, store};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 发布时的样子：文件名 → 校验值
type Shape = BTreeMap<String, String>;

fn old(root: &Path) -> PathBuf { root.join("plugins-old") }
/// 换下来的那个当时的收据，凭它才知道有没有改过
fn note_of(root: &Path, name: &str) -> PathBuf { meta(root).join("aside").join(format!("{name}.json")) }
/// 移到 plugins-old 时把它的收据也记下来；没有收据的就不记，以后只能和商店目录比
pub fn note(root: &Path, name: &str, r: Option<Receipt>) {
    if let Some(b) = r.and_then(|r| serde_json::to_vec(&r).ok()) { let _ = dist::write(&note_of(root, name), &b); }
    STATE.lock().unwrap().stale = true;
}
/// 同上，收据还在原处没动过
pub fn note_id(root: &Path, id: &str, name: &str) { note(root, name, receipt(root, id)); }

/// 文件夹名里的插件名：「插件-时间」或「插件-back-时间」。不是这样起名的不是我们放的
fn ids(name: &str) -> Vec<&str> {
    let Some((id, _)) = name.rsplit_once('-').filter(|(_, t)| (10..=20).contains(&t.len()) && t.bytes().all(|c| c.is_ascii_digit())) else { return vec![] };
    [Some(id), id.strip_suffix("-back")].into_iter().flatten().filter(|i| store::plain(i)).collect()
}

/// 不能动的：文件夹名、整个插件名；看不清楚时全都不能动
#[derive(Default)]
struct Held { names: HashSet<String>, ids: HashSet<String>, all: bool }
impl Held {
    /// 先看没做完的，再看收据：安装时先写好收据才去掉记录，这样两头不会都漏掉
    fn read(root: &Path) -> Held {
        let mut h = Held::default();
        for (d, job) in [(jobs(root), true), (meta(root).join("installed"), false)] {
            let l = match std::fs::read_dir(d) { Ok(l) => l, Err(e) => { h.all |= e.kind() != std::io::ErrorKind::NotFound; continue } };
            for f in l {
                let Ok(f) = f else { h.all = true; continue };
                let (p, id) = (f.path(), f.path().file_stem().unwrap_or_default().to_string_lossy().into_owned());
                let b = std::fs::read(&p).unwrap_or_default();
                if job {
                    if let Ok(j) = serde_json::from_slice::<Job>(&b) { h.names.extend([Some(j.stage), j.receipt.backup].into_iter().flatten()); }
                    h.ids.insert(id);
                } else {
                    match serde_json::from_slice::<Receipt>(&b) { Ok(r) => h.names.extend(r.backup), Err(_) => { h.ids.insert(id); } }
                }
            }
        }
        h
    }
    fn has(&self, name: &str) -> bool { self.all || self.names.contains(name) || ids(name).iter().any(|i| self.ids.contains(*i)) }
}

/// 和发布时完全一样：一个文件不多、一个不少，内容都对得上。里面有文件夹或链接的都不算
fn same(d: &Path, want: &Shape) -> bool {
    let Ok(l) = std::fs::read_dir(d) else { return false };
    let mut n = 0;
    for f in l {
        let Ok(f) = f else { return false };
        if linked(&f.path()) || !f.file_type().is_ok_and(|t| t.is_file()) || !want.contains_key(&*f.file_name().to_string_lossy()) { return false; }
        n += 1;
    }
    n > 0 && n == want.len() && want.iter().all(|(n, s)| store::fits(&d.join(n), s))
}
/// 商店目录里这个插件的各个版本
fn releases(doc: &StoreDoc, id: &str) -> Vec<Shape> { doc.plugins.iter().filter(|p| p.id == id).flat_map(|p| &p.releases).map(|r| r.files.iter().map(|f| { let f = f.file(); (f.name, f.sha) }).collect()).collect() }
/// 能清的话，返回它发布时的样子
fn free(root: &Path, name: &str, held: &Held, doc: Option<&StoreDoc>) -> Option<Shape> {
    let (d, who) = (old(root).join(name), ids(name));
    if who.is_empty() || held.has(name) || linked(&d) || !d.is_dir() { return None; }
    let noted = std::fs::read(note_of(root, name)).ok().and_then(|b| serde_json::from_slice::<Receipt>(&b).ok()).filter(|r| who.contains(&r.id.as_str())).map(|r| r.files);
    noted.into_iter().chain(doc.into_iter().flat_map(|g| who.iter().flat_map(|i| releases(g, i)))).filter(|w| w.keys().all(|n| store::plain(n))).find(|w| same(&d, w))
}
/// 占多少，不跟着链接走
fn size(p: &Path) -> u64 {
    if linked(p) { return 0; }
    let Ok(m) = std::fs::symlink_metadata(p) else { return 0 };
    if m.is_file() { m.len() } else { std::fs::read_dir(p).into_iter().flatten().flatten().map(|f| size(&f.path())).sum() }
}
fn names(root: &Path) -> Vec<String> {
    if linked(&old(root)) { return vec![]; }
    std::fs::read_dir(old(root)).into_iter().flatten().flatten().filter_map(|f| f.file_name().into_string().ok()).collect()
}

/// 一共几份、多大；其中能清的几份、多大
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Olds { pub all: usize, pub bytes: u64, pub free: usize, pub free_bytes: u64 }
fn count(root: &Path, doc: Option<&StoreDoc>) -> Olds {
    let (mut o, held) = (Olds::default(), Held::read(root));
    for n in names(root) {
        let b = size(&old(root).join(&n));
        o.all += 1;
        o.bytes += b;
        if free(root, &n, &held, doc).is_some() { o.free += 1; o.free_bytes += b; }
    }
    o
}
/// 清掉能清的，返回清了几份、多大。只删核对过的那几个文件，再删空文件夹：中途多出来的东西不会一起没了
fn clean(root: &Path, doc: Option<&StoreDoc>) -> (usize, u64) {
    let mut done = (0, 0);
    for n in names(root) {
        // 每一份都重新看：清的时候可能正好在装别的
        if let Some(b) = wipe(root, &n, doc) { done = (done.0 + 1, done.1 + b); }
    }
    forget(root);
    done
}
/// 清掉这一份，返回多大；不能清、没清干净就是 None
fn wipe(root: &Path, name: &str, doc: Option<&StoreDoc>) -> Option<u64> {
    let w = free(root, name, &Held::read(root), doc)?;
    let d = old(root).join(name);
    let b = size(&d);
    (w.keys().all(|f| std::fs::remove_file(d.join(f)).is_ok()) && std::fs::remove_dir(&d).is_ok()).then_some(b)
}
/// 旧插件已经不在了的记录也不用留
fn forget(root: &Path) {
    for f in std::fs::read_dir(meta(root).join("aside")).into_iter().flatten().flatten() {
        if f.path().file_stem().is_some_and(|n| !old(root).join(n).exists()) { let _ = std::fs::remove_file(f.path()); }
    }
}

/// 每个插件自动留最近几份
const KEEP: usize = 2;
/// 什么时候换下来的。名字里的时间有秒、毫秒、纳秒三种，都换成纳秒
fn when(name: &str) -> u128 {
    let t = name.rsplit('-').next().unwrap_or("");
    let unit = match t.len() { ..=11 => 1_000_000_000, 12..=14 => 1_000_000, 15..=17 => 1_000, _ => 1 };
    t.parse::<u128>().unwrap_or(0) * unit
}
/// 比最近几份更早的里面，把能清的清掉。留着的几份不管能不能清都占名额
fn prune(root: &Path, doc: Option<&StoreDoc>) -> usize {
    let mut by: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for n in names(root) { if let Some(id) = ids(&n).last() { by.entry(id.to_string()).or_default().push(n); } }
    let mut done = 0;
    for mut v in by.into_values() {
        v.sort_by_key(|n| std::cmp::Reverse(when(n)));
        done += v.iter().skip(KEEP).filter(|n| wipe(root, n, doc).is_some()).count();
    }
    if done > 0 { forget(root); }
    done
}
/// 刚装好一个插件：在安装的后台线程里顺手清一遍
pub fn tidy() {
    if cfg!(test) { return; }
    let g = dist::cached::<StoreDoc>();
    let n = prune(&crate::config::dir(), g.as_ref().map(|g| &g.doc));
    if n > 0 {
        STATE.lock().unwrap().stale = true;
        crate::config::log(&format!("清掉 {n} 份更早的旧插件"));
    }
}

// ---------- 设置里的那几行 ----------

#[derive(Clone, Copy)]
pub struct State { /** 有变化，要重新算 */ stale: bool, pub busy: bool, /** 正在问要不要清 */ pub ask: bool, pub now: Option<Olds>, /** 刚清掉的 */ pub done: Option<(usize, u64)> }
static STATE: Mutex<State> = Mutex::new(State { stale: true, busy: false, ask: false, now: None, done: None });
/// 要读每个文件，在后台做，好了重画设置窗口
fn work(ui: isize, wipe: bool) {
    let ok = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        let (root, g) = (crate::config::dir(), dist::cached::<StoreDoc>());
        let doc = g.as_ref().map(|g| &g.doc);
        let done = wipe.then(|| clean(&root, doc));
        let now = count(&root, doc);
        { let mut s = STATE.lock().unwrap(); (s.busy, s.now) = (false, Some(now)); if done.is_some() { s.done = done; } }
        store::tell(ui, crate::NOTE_PICS);
    }).is_ok();
    if !ok { STATE.lock().unwrap().busy = false; }
}
/// 现在的情况；还没算过、有变化时顺便去算
pub fn state(ui: isize) -> State {
    let mut s = STATE.lock().unwrap();
    if s.stale && !s.busy && !cfg!(test) {
        (s.stale, s.busy) = (false, true);
        work(ui, false);
    }
    *s
}
/// 0 不清了，1 先问，2 确认清
pub fn act(ui: isize, k: u8) {
    let mut s = STATE.lock().unwrap();
    let go = k == 2 && s.ask && !s.busy;
    s.ask = k == 1;
    if k == 1 { s.done = None; }
    if go { (s.stale, s.busy) = (false, true); work(ui, true); }
}
pub fn mb(n: u64) -> String { format!("{:.1} MB", n as f64 / 1048576.0) }

#[cfg(test)]
mod tests {
    use super::*;
    fn room(n: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("deskglaze-olds-{n}-{}", std::process::id())); let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d }
    fn slip(id: &str, files: &[(&str, &str)], backup: Option<&str>) -> Receipt { Receipt { id: id.into(), files: files.iter().map(|(n, b)| (n.to_string(), store::sha(b.as_bytes()))).collect(), backup: backup.map(Into::into), ..Default::default() } }
    /// 放一份旧插件，连同当时的收据
    fn aside(root: &Path, name: &str, id: &str, files: &[(&str, &str)]) -> PathBuf {
        let d = old(root).join(name);
        std::fs::create_dir_all(&d).unwrap();
        for (n, b) in files { std::fs::write(d.join(n), b).unwrap(); }
        note(root, name, Some(slip(id, files, None)));
        d
    }
    const F: [(&str, &str); 2] = [("plugin.ini", "name=a"), ("main.js", "1")];

    #[test]
    fn keeps_what_may_be_needed() {
        let root = room("rules");
        let at = |n: &str| format!("{n}-1700000000000");
        for n in ["gone", "back", "job", "edited", "extra", "less", "deep", "bare", "stuck", "broken"] { aside(&root, &at(n), n, &F); }
        aside(&root, "gone-back-1700000000", "gone", &F);
        aside(&root, "mine", "mine", &F);
        let p = |n: &str| old(&root).join(at(n));
        // 还能换回去的、没装完的、收据坏了看不出来的
        dist::write(&meta(&root).join("installed").join("back.json"), &serde_json::to_vec(&slip("back", &F, Some(&at("back")))).unwrap()).unwrap();
        dist::write(&meta(&root).join("installed").join("broken.json"), b"{").unwrap();
        dist::write(&jobs(&root).join("job.json"), &serde_json::to_vec(&Job { stage: at("job"), receipt: slip("job", &F, Some(&at("job"))) }).unwrap()).unwrap();
        dist::write(&jobs(&root).join("stuck.json"), b"xx").unwrap();
        // 改过、多了、少了、里面有文件夹、没有当时的收据
        std::fs::write(p("edited").join("main.js"), "2").unwrap();
        std::fs::write(p("extra").join("我的.txt"), "x").unwrap();
        std::fs::remove_file(p("less").join("main.js")).unwrap();
        std::fs::create_dir(p("deep").join("d")).unwrap();
        std::fs::remove_file(note_of(&root, &at("bare"))).unwrap();
        std::fs::write(old(&root).join("说明.txt"), "x").unwrap();
        let o = count(&root, None);
        assert_eq!((o.all, o.free, o.free_bytes), (13, 2, 14));
        assert_eq!(clean(&root, None), (2, 14));
        assert!(!p("gone").exists() && !old(&root).join("gone-back-1700000000").exists() && !note_of(&root, &at("gone")).exists());
        for n in ["back", "job", "edited", "extra", "less", "deep", "bare", "stuck", "broken"] { assert!(p(n).is_dir(), "{n}"); }
        assert!(old(&root).join("mine").join("main.js").is_file() && note_of(&root, &at("edited")).is_file());
        let o = count(&root, None);
        assert_eq!((o.all, o.free), (11, 0));
        std::fs::remove_dir_all(root).unwrap();
    }
    /// 每个插件留最近两份；更早的也只清原封不动的
    #[test]
    fn keeps_the_latest_two() {
        let root = room("prune");
        // 秒、毫秒、纳秒混着，从旧到新
        let a = ["a-1700000001000", "a-1700000002000", "a-back-1700000003", "a-1700000004000000000", "a-1700000005000"];
        for n in a { aside(&root, n, "a", &F); }
        for n in ["b-1700000001000", "b-1700000002000"] { aside(&root, n, "b", &F); }
        std::fs::write(old(&root).join(a[1]).join("main.js"), "改过").unwrap();
        assert_eq!(prune(&root, None), 2);
        let has = |n: &str| old(&root).join(n).is_dir();
        assert_eq!(a.map(has), [false, true, false, true, true]);
        assert!(has("b-1700000001000") && has("b-1700000002000") && !note_of(&root, a[0]).exists() && note_of(&root, a[1]).exists());
        // 还能换回去的那份再旧也留着
        for n in ["b-1700000003000", "b-1700000004000"] { aside(&root, n, "b", &F); }
        dist::write(&meta(&root).join("installed").join("b.json"), &serde_json::to_vec(&slip("b", &F, Some("b-1700000001000"))).unwrap()).unwrap();
        assert_eq!((prune(&root, None), has("b-1700000001000"), has("b-1700000002000")), (1, true, false));
        std::fs::remove_dir_all(root).unwrap();
    }
    /// 指向别处的一律不动，外面的文件都还在
    #[test]
    fn leaves_links_alone() {
        let root = room("links");
        let out = root.join("外面");
        std::fs::create_dir_all(&out).unwrap();
        for (n, b) in F { std::fs::write(out.join(n), b).unwrap(); }
        let join = |at: &Path, to: &Path| assert!(crate::sys::test_command("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).stdout(std::process::Stdio::null()).status().unwrap().success());
        let real = aside(&root, "a-1700000000000", "a", &F);
        let l = old(&root).join("b-1700000000000");
        join(&l, &out);
        note(&root, "b-1700000000000", Some(slip("b", &F, None)));
        join(&real.join("sub"), &out);
        let o = count(&root, None);
        assert_eq!((o.all, o.free, o.bytes), (2, 0, 7));
        assert_eq!(clean(&root, None), (0, 0));
        assert!(out.join("main.js").is_file() && real.join("main.js").is_file());
        // 整个 plugins-old 都是链接：当作没有
        std::fs::remove_dir(real.join("sub")).unwrap();
        let moved = root.join("moved");
        std::fs::rename(old(&root), &moved).unwrap();
        join(&old(&root), &moved);
        assert_eq!((count(&root, None), clean(&root, None)), (Olds::default(), (0, 0)));
        assert!(moved.join("a-1700000000000").join("main.js").is_file());
        for d in [old(&root), moved.join("b-1700000000000")] { std::fs::remove_dir(d).unwrap(); }
        std::fs::remove_dir_all(root).unwrap();
    }
    /// 以前换下来的没有记收据：和商店目录里的某一版一字不差也行
    #[test]
    fn known_releases_count() {
        let root = room("known");
        let mut v = crate::dist::tests::vectors()["store"]["payload"].clone();
        for (f, (n, b)) in v["plugins"][0]["releases"][0]["files"].as_array_mut().unwrap().iter_mut().zip(F) { *f = serde_json::json!({ "name": n, "size": b.len(), "sha256": store::sha(b.as_bytes()) }); }
        let doc: StoreDoc = serde_json::from_value(v).unwrap();
        for n in ["js-clock-1700000000000", "other-1700000000000"] { aside(&root, n, "x", &F); }
        assert_eq!((count(&root, None).free, count(&root, Some(&doc)).free), (0, 1));
        assert_eq!(clean(&root, Some(&doc)), (1, 7));
        assert!(old(&root).join("other-1700000000000").exists());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn folder_names() {
        assert_eq!(ids("js-clock-1700000000000"), ["js-clock"]);
        assert_eq!(ids("js-clock-back-1700000000"), ["js-clock-back", "js-clock"]);
        for n in ["js-clock", "a-2024", "-1700000000000", "插件-1700000000000", "1700000000000", ".x-1700000000000"] { assert!(ids(n).is_empty(), "{n}"); }
    }
}
