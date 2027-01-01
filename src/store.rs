//! 插件商店。
//!
//! 插件在单独的仓库里，合并后自动生成清单 index.txt，记着提交号和每个文件的 SHA-256。
//! 配好了签名清单（release.conf）时改用 catalog.rs 的新目录，下面这种只用来离线浏览。
//! 清单只从 GitHub 或 jsDelivr 取；文件可以走任意加速源，但校验值对不上就丢弃，所以加速源不需要被信任。
use crate::catalog::{self, Pick, StoreDoc};
use crate::dist::{self, Role};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 设置窗口里这一页的标识；下载源的选择也以它为名存在配置里
pub const PAGE: &str = ":store";
/// 商店插件详情子页前缀（如 ":store:paper-plane"）
pub const DETAIL: &str = ":store:";
pub fn detail_page(id: &str) -> String { format!("{DETAIL}{id}") }
pub fn detail_id(page: &str) -> Option<&str> { page.strip_prefix(DETAIL).filter(|s| !s.is_empty()) }
pub fn in_store(page: Option<&str>) -> bool { page.is_some_and(|s| s == PAGE || detail_id(s).is_some()) }
/// 下载源：自动、GitHub、jsDelivr、加速 1、加速 2、自定义
pub const SOURCES: [&str; 6] = ["source.auto", "GitHub", "jsDelivr", "source.mirror1", "source.mirror2", "source.custom"];
pub const REPO: &str = "perfree/deskglaze-plugins";
pub const HOME: &str = "https://github.com/perfree/deskglaze-plugins";
const FAST: [&str; 2] = ["https://gh-proxy.com/", "https://ghproxy.net/"];
/// 有哪些分类由清单决定（开头的 tag= 行，以及插件自己写的）。这里只是旧清单、离线时的先后和译名，新增分类不用改
const NAMES: [&str; 7] = ["store.kind.system", "store.kind.music", "store.kind.time", "store.kind.work", "store.kind.life", "store.kind.theme", "store.kind.other"];
const KINDS: [&str; 7] = ["系统", "音乐", "时间", "效率", "生活", "主题", "其他"];
/// 没写分类的归到这里，始终排在最后
const OTHER: &str = "其他";
/// 筛选条里不是分类的那一项：商店里是已安装，插件页是已启用
pub const HAVE: &str = ":have";
/// 已安装的插件里，有新版本的那一类
pub const UP: &str = ":up";
/// 商店里的精选
pub const BEST: &str = ":best";
/// 插件写的分类；没写的是「其他」
pub fn kind(s: &str) -> String {
    let s: String = s.trim().trim_start_matches(':').chars().filter(|c| !c.is_control()).take(12).collect();
    if s.is_empty() { OTHER.into() } else { s }
}
/// 清单开头列出的一个分类：插件里写的名字，以及各语言的译名（语言, 名称）
#[derive(Clone, Debug, PartialEq)]
pub struct Kind { key: String, names: Vec<(String, String)> }
impl Kind { pub fn new(k: &str, en: &str) -> Kind { Kind { key: kind(k), names: vec![("en".into(), en.chars().take(24).collect())] } } }
/// 一次下载最大多少，也是一个插件所有文件加起来的上限；单个文件不另外限制。
/// 旧清单 index.txt 里仍不能放超过 1 MB 的：0.2.2 及更早的版本遇到了，整个商店都打不开
const BIG: usize = 20 << 20;
/// 商店里的图片：滚动时就会下载，不能太大
const PIC: usize = 4 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Have { No, Same, Differs, /** 装着的比目录里的新 */ Newer, /** 主人改过，或者不知道是哪来的 */ Edited }
#[derive(Clone, Debug, PartialEq)]
pub struct File { pub name: String, pub sha: String, pub size: usize }
#[derive(Clone, Debug, PartialEq)]
pub struct Entry { pub id: String, pub name: String, pub desc: String, pub about: Vec<String>, pub notes: Vec<String>, pub news: Vec<String>, pub by: String, /** 分类，照清单里写的 */ pub kind: String, pub run: bool, pub version: String, /** 严格比对用版本键，不因 24 字符截断碰撞 */ pub version_key: String, /** 至少需要的能力版本 */ pub api: u32, /** 声明的权限 */ pub perms: Vec<String>, pub files: Vec<File>, pub icon: Option<File>, pub preview: Option<File>, pub have: Have, /** 签名目录里选中的版本；旧清单没有 */ pub pick: Option<Pick>, /** 要更新的程序才能用 */ pub old: bool, /** 精选里排第几 */ pub best: Option<usize>, /** 装过多少次，没有数据是 0 */ pub installs: u64, /** 从商店装好以后，主人改过 */ pub touched: bool }
#[derive(Clone, Default)]
pub struct Shop { pub list: Arc<Vec<Entry>>, pub loading: bool, pub err: String, pub late: bool, /** 已经下载好的图片（校验值） */ pub pics: Arc<Vec<String>>, /** 没下载到的（下载源 + 校验值，什么时候），过一会儿、刷新或换源后再试 */ fail: Arc<Vec<(String, Instant)>>, pub busy: Option<String>, tag: String, kinds: Arc<Vec<Kind>>, /** 清单开头 top= 指定的推荐插件 */ pub top: String, when: Option<Instant>, /** 只能看：目录过期了，或者只有旧清单 */ pub look: bool, /** 装着的里面被撤销的 (插件, 原因) */ pub banned: Arc<Vec<(String, String)>>, /** 等主人再点一次确认的，见 catalog::key */ pub ask: String, /** 上次安装、更新失败的原因及归属插件 ID */ pub oops: String, pub oops_id: String, /** 当前目录身份（用于语言热切换时防止跨版本覆盖） */ doc_id: String }
pub static SHOP: LazyLock<Mutex<Shop>> = LazyLock::new(|| Mutex::new(Shop::default()));

/// 当前是否正等待指定插件的二次风险确认
fn has_ask_for_in(s: &Shop, id: &str) -> bool {
    !s.ask.is_empty() && s.ask.starts_with(id) && s.ask.as_bytes().get(id.len()) == Some(&b' ')
}
pub fn has_ask_for(id: &str) -> bool {
    has_ask_for_in(&SHOP.lock().unwrap(), id)
}
/// 清理商店二次风险确认态；若传入 keep_id 且当前正等待该插件确认则保留
fn clear_ask_in(s: &mut Shop, keep_id: Option<&str>) {
    if s.ask.is_empty() { return; }
    if !keep_id.is_some_and(|id| has_ask_for_in(s, id)) { s.ask.clear(); }
}
pub fn clear_ask(keep_id: Option<&str>) {
    clear_ask_in(&mut SHOP.lock().unwrap(), keep_id);
}

fn old_dir() -> PathBuf { crate::config::dir().join("plugins-old") }
fn old_pics() -> PathBuf { crate::config::dir().join("store-cache") }
/// 新目录的图片单独放：旧版本的缓存原样留着，换回旧版本还能用
fn pic_dir() -> PathBuf { if dist::on(Role::Store) { crate::config::dir().join("store-images-v2") } else { old_pics() } }
/// 图片在本地的缓存文件，以校验值命名
pub fn pic(f: &File) -> PathBuf { pic_dir().join(format!("{}{}", f.sha, &f.name[f.name.len() - 4..])) }
/// 是不是商店的图片：只有设置窗口会显示它们
pub fn is_pic(file: &str) -> bool { let f = Path::new(file); f.parent().is_some_and(|d| d == pic_dir()) }
fn tmp_dir() -> PathBuf { crate::config::dir().join("plugins-tmp") }
/// 文件夹名、文件名都只允许这些字符：既不会跑出插件目录，也不会影响命令行
pub fn plain(s: &str) -> bool { !s.is_empty() && s.len() <= 64 && !s.starts_with('.') && !s.ends_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) }

impl Entry {
    /// 这个程序太旧，装了也用不了
    pub fn too_new(&self) -> bool { self.old || crate::plugin::above(self.api) }
    /// 有没有新版本，mine 是装着的版本。插件页、商店和更新提醒都以它为准。
    /// 对不上的先比版本号；比不出来时，主人改过的不算，不催着盖掉改动，其余的当作旧版
    pub fn newer(&self, mine: &str) -> bool {
        let v = crate::update::ver;
        // A compatibility feed may temporarily expose only a pre-versioned
        // manifest. Never offer that as an update to a versioned installation.
        if self.version.is_empty() && v(mine).is_some() && self.have == Have::Edited { return false; }
        !self.too_new() && match self.have { Have::Differs => true, Have::Edited => match (v(&self.version), v(mine)) { (Some(a), Some(b)) if a != b => a > b, _ => !self.touched }, _ => false }
    }
    /// 源代码在哪个仓库
    pub fn repo(&self) -> &str { self.pick.as_ref().map_or(REPO, |p| p.repo()) }
    /// 源代码的网页；老插件都在插件仓库里，各有一个文件夹
    pub fn page(&self) -> String { let r = self.repo(); if r == REPO { format!("https://github.com/{r}/tree/main/plugins/{}", self.id) } else { format!("https://github.com/{r}") } }
}
impl Shop {
    /// 侧栏只读已有清单，计入未启用但已安装的插件，使用与更新按钮相同的版本判定。
    pub fn available_updates(&self, installed: &[crate::plugin::Plugin]) -> usize {
        if self.look || installed.is_empty() { return 0; }
        self.list.iter().filter(|e| matches!(e.have, Have::Differs | Have::Edited)
            && installed.iter().any(|p| p.id == e.id && e.newer(&p.version))).count()
    }
    /// 分类显示的名称：清单里的译名，其次是程序自带的，都没有就照原样
    pub fn label(&self, key: &str) -> String { self.label_in(crate::lang::code(), key) }
    fn label_in(&self, code: &str, key: &str) -> String {
        if let Some(n) = self.kinds.iter().find(|k| k.key == key).and_then(|k| k.names.iter().find(|n| n.0 == code)) { return n.1.clone(); }
        KINDS.iter().position(|k| *k == key).map_or(key, |i| crate::lang::tr(NAMES[i])).into()
    }
    /// 已安装的插件归在哪一类：商店里有的听商店的，分类改过后不用等插件更新；没有的看它自己写的
    pub fn kind_of(&self, id: &str, tag: &str) -> String { self.list.iter().find(|e| e.id == id).map_or_else(|| kind(tag), |e| e.kind.clone()) }
    /// 所有分类 (分类, 显示的名称, 几个插件)。先照清单的顺序，再是自带的，最后是只有插件写了的；「其他」总在末尾
    pub fn kinds(&self, used: &[&str]) -> Vec<(String, String, usize)> {
        let mut v: Vec<&str> = vec![];
        for k in self.kinds.iter().map(|k| k.key.as_str()).chain(KINDS).chain(used.iter().copied()).filter(|k| *k != OTHER) { if !v.contains(&k) { v.push(k); } }
        v.push(OTHER);
        v.into_iter().map(|k| (k.into(), self.label(k), used.iter().filter(|u| **u == k).count())).collect()
    }
    /// 名称、说明、简介、备注、作者、分类里包含每一个搜索词；pick：空是全部，HAVE 是已安装，其他是分类
    pub fn fits(&self, e: &Entry, pick: &str, find: &str) -> bool {
        let ok_tab = match pick { "" => true, HAVE => e.have != Have::No, BEST => e.best.is_some(), k => e.kind == k };
        if !ok_tab { return false; }
        let q = find.trim();
        if q.is_empty() { return true; }
        let all = format!("{} {} {} {} {} {} {} {}", e.name, e.desc, e.about.join(" "), e.notes.join(" "), e.by, e.id, e.kind, self.label(&e.kind)).to_lowercase();
        q.to_lowercase().split_whitespace().all(|w| all.contains(w))
    }
}

struct Index { tag: String, time: u64, top: String, kinds: Vec<Kind>, list: Vec<Entry> }
fn parse(s: &str) -> Option<Index> { parse_in(crate::lang::code(), s) }
fn parse_in(code: &str, s: &str) -> Option<Index> {
    let (mut tag, mut time, mut top, mut kinds, mut v) = (String::new(), 0, String::new(), Vec::<Kind>::new(), Vec::<Entry>::new());
    // 旧版清单可按任意顺序给出各语言。每种文案独立选语言，多行简介要整组替换。
    let mut ranks = [0; 6];
    for l in s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(id) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if !plain(id) { return None; }
            ranks.fill(0);
            v.push(Entry { id: id.into(), name: id.into(), desc: String::new(), about: vec![], notes: vec![], news: vec![], by: String::new(), kind: OTHER.into(), run: false, version: String::new(), version_key: String::new(), api: 0, perms: vec![], files: vec![], icon: None, preview: None, have: Have::No, pick: None, old: false, best: None, installs: 0, touched: false });
            continue;
        }
        let (k, x) = l.split_once('=')?;
        // 开头的 tag= 列出有哪些分类，跟着的 tag.en= 是它的译名；以前的版本会跳过
        if v.is_empty() {
            if k == "tag" && kinds.len() < 32 { kinds.push(Kind { key: kind(x), names: vec![] }); }
            if let (Some(c), Some(k)) = (k.strip_prefix("tag."), kinds.last_mut()) { k.names.push((c.into(), x.trim().chars().take(24).collect())); }
        }
        let (k, rank) = match k.split_once('.') {
            Some((k, c)) if c == code => (k, 3),
            Some((k, "en")) if crate::lang::fallback_en(code) && matches!(k, "name" | "desc" | "author" | "about" | "note" | "news") => (k, 2),
            Some(_) => continue,
            None => (k, 1),
        };
        let mut prefer = |i: usize| {
            if rank < ranks[i] || x.trim().is_empty() { return false; }
            ranks[i] = rank;
            true
        };
        let push_prose = |dst: &mut Vec<String>, prev: &mut u8, max_lines: usize, max_chars: usize| {
            let line: String = x.chars().filter(|c| !c.is_control()).take(max_chars).collect();
            let line = line.trim();
            if line.is_empty() || rank < *prev { return; }
            if rank > *prev { dst.clear(); *prev = rank; }
            if dst.len() < max_lines { dst.push(line.to_string()); }
        };
        match (k, v.last_mut()) {
            ("ref", None) => tag = x.into(),
            ("time", None) => time = x.parse().ok()?,
            ("top", None) => top = x.into(),
            ("author", Some(e)) if prefer(0) => e.by = x.chars().take(24).collect(),
            ("name", Some(e)) if prefer(1) => e.name = x.chars().take(24).collect(),
            ("desc", Some(e)) if prefer(2) => e.desc = x.chars().filter(|c| !c.is_control()).take(400).collect(),
            ("about", Some(e)) => push_prose(&mut e.about, &mut ranks[3], 8, 400),
            ("note", Some(e)) => push_prose(&mut e.notes, &mut ranks[4], 6, 320),
            ("news", Some(e)) => push_prose(&mut e.news, &mut ranks[5], 6, 320),
            ("tag", Some(e)) => e.kind = kind(x),
            ("run", Some(e)) => e.run = x == "1",
            ("version", Some(e)) => { e.version = crate::plugin::ver(x); e.version_key = crate::plugin::ver_key(x); }
            ("api", Some(e)) => e.api = x.parse().unwrap_or(0),
            ("permissions", Some(e)) => e.perms = crate::plugin::perms(x),
            // 图片只在商店里显示，不随插件安装
            (k @ ("file" | "icon" | "preview"), Some(e)) => {
                let p: Vec<_> = x.split('|').collect();
                let [name, sha, size] = p[..] else { return None };
                let size = size.parse().ok()?;
                if !plain(name) || sha.len() != 64 { return None; }
                if !sha.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) { return None; }
                let f = File { name: name.into(), sha: sha.into(), size };
                match k {
                    "file" => e.files.push(f),
                    _ if ![".png", ".jpg"].iter().any(|x| name.ends_with(x)) => return None,
                    "icon" => e.icon = Some(f),
                    _ => e.preview = Some(f),
                }
            }
            // 以后新增的键，旧版本跳过
            _ => {}
        }
    }
    let ok = |e: &Entry| (1..=20).contains(&e.files.len()) && e.files.iter().any(|f| f.name == "plugin.ini");
    if !plain(&tag) || !v.iter().all(ok) { return None; }
    // 总共太大的只跳过那一个插件，图片太大就不显示，其他的照常
    let fits = |f: &File| f.size <= PIC;
    v.retain(|e| e.files.iter().try_fold(0usize, |a, f| a.checked_add(f.size)).is_some_and(|n| n <= BIG));
    for e in &mut v { e.icon = e.icon.take().filter(fits); e.preview = e.preview.take().filter(fits); }
    Some(Index { tag, time, top, kinds, list: v })
}

pub fn sha(b: &[u8]) -> String {
    use windows::Win32::Security::Cryptography::*;
    let mut o = [0u8; 32];
    if unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut o) }.is_err() { return String::new(); }
    o.iter().map(|b| format!("{b:02x}")).collect()
}

/// 文件的内容对不对。只是换行写成了 Windows 的样子也算对：内容一样，不必更新
pub fn fits(f: &Path, want: &str) -> bool {
    let Ok(b) = std::fs::read(f) else { return false };
    sha(&b) == want || b.windows(2).any(|w| w == b"\r\n") && {
        let v: Vec<u8> = b.iter().enumerate().filter(|(i, c)| **c != b'\r' || b.get(i + 1) != Some(&b'\n')).map(|x| *x.1).collect();
        sha(&v) == want
    }
}
/// 已装的与清单是否一致
fn check(e: &mut Entry) -> Have {
    if e.pick.is_some() { return catalog::compare(&crate::config::dir(), e); }
    let d = crate::plugin::user_dir().join(&e.id);
    if !d.join("plugin.ini").is_file() { return Have::No; }
    if e.files.iter().all(|f| fits(&d.join(&f.name), &f.sha)) { Have::Same } else { Have::Differs }
}
/// 装着的比目录里的新但已被撤销时，特判为 Differs 以便安装较旧的可用版本
fn apply_banned_have(have: Have, id: &str, banned: &[(String, String)]) -> Have {
    if have == Have::Newer && banned.iter().any(|b| b.0 == id) { Have::Differs } else { have }
}
/// 异步核对/安装写回时的包身份精确匹配（兼顾旧清单 files 与签名目录 pack.sha）
fn same_entry_pkg(a: &Entry, ver: &str, files: &[File], pack_sha: Option<&str>) -> bool {
    a.version == ver && a.files == files && a.pick.as_ref().map(|p| p.pack.sha.as_str()) == pack_sha
}
/// 第几次核对；装好、卸载了插件也加一，还没做完的那次就作废
static TURN: AtomicU32 = AtomicU32::new(0);
/// 实际发生安装/卸载导致本地磁盘插件变化时的代次，防止后台清单刷新覆盖最新已装状态
static DISK_TURN: AtomicU32 = AtomicU32::new(0);
/// 界面语言切换代次，防止慢速旧语言后台任务覆盖新语言目录
static LANG_TURN: AtomicU64 = AtomicU64::new(0);
/// 目录版本提交代次，防止 relocalize 覆盖并发完成的在线新目录
static CAT_TURN: AtomicU64 = AtomicU64::new(0);
/// 在后台重新核对已装的插件，好了重画设置窗口。要把每个文件读一遍，插件多时得一两秒，不能在界面线程上做；
/// 核对时也不占着 SHOP，界面随时要用。商店还没打开过时，先用上次存下的清单，不联网
pub fn scan(ui: isize) {
    static ONE: Mutex<()> = Mutex::new(());
    let n = TURN.fetch_add(1, SeqCst) + 1;
    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        let _one = ONE.lock().unwrap();
        // 连着点了几下，只做最后一次
        if TURN.load(SeqCst) != n { return; }
        let (list, banned) = {
            let s = SHOP.lock().unwrap();
            ((*s.list).clone(), (*s.banned).clone())
        };
        if list.is_empty() { warm(); return tell(ui, crate::NOTE_PICS); }
        let mut checked = Vec::with_capacity(list.len());
        for mut e in list {
            let (orig_ver, orig_files, orig_sha) = (e.version.clone(), e.files.clone(), e.pick.as_ref().map(|p| p.pack.sha.clone()));
            let raw_have = check(&mut e);
            e.have = apply_banned_have(raw_have, &e.id, &banned);
            checked.push((orig_ver, orig_files, orig_sha, raw_have, e));
        }
        {
            let mut s = SHOP.lock().unwrap();
            if TURN.load(SeqCst) != n { return; }
            let cur_banned = Arc::clone(&s.banned);
            let list = Arc::make_mut(&mut s.list);
            for (orig_ver, orig_files, orig_sha, raw_have, e) in checked {
                let have = apply_banned_have(raw_have, &e.id, &cur_banned);
                if let Some(x) = list.iter_mut().find(|x| x.id == e.id && same_entry_pkg(x, &orig_ver, &orig_files, orig_sha.as_deref())) {
                    (x.have, x.pick, x.touched) = (have, e.pick, e.touched);
                }
            }
        }
        tell(ui, crate::NOTE_PICS);
    });
}

/// 自己填的加速地址：必须是 https，不含会影响命令行的字符
pub fn custom(s: &str) -> Option<String> {
    let s = s.trim();
    let ok = s.len() > 12 && s.starts_with("https://") && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '-' | '_'));
    ok.then(|| format!("{}/", s.trim_end_matches('/')))
}
fn raw(tag: &str, p: &str) -> String { format!("https://raw.githubusercontent.com/{REPO}/{tag}/{p}") }
fn cdn(tag: &str, p: &str) -> String { format!("https://cdn.jsdelivr.net/gh/{REPO}@{tag}/{p}") }
/// 依次尝试的地址：选中的在最前，不通时退回官方源；「自动」最后才用加速站
pub fn urls(src: usize, own: &str, tag: &str, p: &str) -> Vec<String> {
    let (g, j) = (raw(tag, p), cdn(tag, p));
    match src {
        1 => vec![g, j],
        2 => vec![j, g],
        3 | 4 => vec![format!("{}{g}", FAST[src - 3]), j, g],
        5 => custom(own).map(|c| format!("{c}{g}")).into_iter().chain([j, g]).collect(),
        _ => vec![j, g.clone(), format!("{}{g}", FAST[0]), format!("{}{g}", FAST[1])],
    }
}
/// 可以拼在 GitHub 文件地址前面的加速站，选中的在最前；选了 GitHub 就不用。给主程序的更新用
pub fn mirrors(src: usize, own: &str) -> Vec<String> {
    match src {
        1 => vec![],
        3 | 4 => vec![FAST[src - 3].into(), FAST[4 - src].into()],
        5 => custom(own).into_iter().collect(),
        _ => FAST.map(String::from).to_vec(),
    }
}
/// 返回内容和它来自第几个地址
fn fetch(v: &[String], dir: &Path, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> { load(v, dir, 0, good) }
/// size 是文件多大：大的多给些时间，按每秒 32 KB 算；连不上、卡住不动的仍然很快换下一个地址
fn load(v: &[String], dir: &Path, size: usize, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> { grab(v, dir, BIG, 7 + (size >> 15) as u32, "application/vnd.github.raw", good) }
/// max 是大小上限，secs 是每个地址最多用的秒数，kind 是想要的内容类型
pub fn grab(v: &[String], _dir: &Path, max: usize, secs: u32, kind: &str, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> {
    let mut bad = false;
    for (i, u) in v.iter().enumerate() {
        // 自检：模拟连不上某些地址
        #[cfg(feature = "shot")]
        if dist::fixtures().is_some() || std::env::var("DESKGLAZE_BLOCK").is_ok_and(|b| u.contains(&b)) { continue; }
        if !crate::net::is_https(u) { continue; }
        let r = crate::net::send(
            &crate::net::Req { method: "GET", url: u, headers: &[("Accept", kind)], body: None, max, connect_ms: 4000, secs, redirects: 5 },
            &|s| crate::net::is_https(s),
        );
        if let Ok(r) = r {
            if (200..300).contains(&r.status) {
                if good(&r.body) { return Ok((r.body, i)); }
                bad = true;
            }
        }
    }
    Err(if bad { t!("store.err.sha") } else { t!("store.err.net") }.into())
}

pub(crate) fn tell(ui: isize, what: usize) { unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(what), LPARAM(0)); } }
fn go(ui: isize, f: impl FnOnce() + Send + 'static) -> bool { std::thread::Builder::new().stack_size(256 * 1024).spawn(move || { f(); tell(ui, crate::NOTE_STORE); }).is_ok() }

/// 图片没下载到，隔多久再试：网络只是断了一下的，不用等到重新打开
const AGAIN: Duration = Duration::from_secs(20);
/// 一张要显示的图片
struct Want { file: File, urls: Vec<String>, src: usize, /** 新目录的，见 dist::take */ own: Option<String> }
/// 等着下载的和正在下载的
struct Line { q: Vec<Want>, now: Vec<String>, running: usize }
static LINE: Mutex<Line> = Mutex::new(Line { q: vec![], now: vec![], running: 0 });

/// 卡片滚动到眼前才调用：排队下载图片。返回是否还在加载（false 表示没有下载到）
pub fn want(s: &Shop, ui: isize, id: &str, f: &File, src: usize, own: &str) -> bool {
    let key = format!("{src}{}", f.sha);
    if s.fail.iter().any(|x| x.0 == key && x.1.elapsed() < AGAIN) { return false; }
    let mut l = LINE.lock().unwrap();
    if l.now.contains(&f.sha) || l.q.iter().any(|w| w.file.sha == f.sha) { return true; }
    let p = s.list.iter().find(|e| e.id == id).and_then(|e| e.pick.as_ref());
    l.q.push(Want { file: f.clone(), urls: p.map_or_else(|| urls(src, own, &s.tag, &format!("plugins/{id}/{}", f.name)), |p| p.links(id, &f.name, src, own)), src, own: p.map(|_| own.into()) });
    // 最多三路同时下载，先好的先显示
    if l.running < 3 {
        let ok = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || loop {
            let part = {
                let mut l = LINE.lock().unwrap();
                // 最后滚到的最先下载
                let n = l.q.len().saturating_sub(2);
                let v = l.q.split_off(n);
                if v.is_empty() { l.running -= 1; return; }
                l.now.extend(v.iter().map(|w| w.file.sha.clone()));
                v
            };
            let mine: Vec<String> = part.iter().map(|w| w.file.sha.clone()).collect();
            pics(part);
            LINE.lock().unwrap().now.retain(|s| !mine.contains(s));
            tell(ui, crate::NOTE_PICS);
        }).is_ok();
        if ok { l.running += 1; }
    }
    true
}
/// 并行下载几张图片（进程内 WinHTTP），核对后才放进缓存
fn pics(mut left: Vec<Want>) {
    let d = pic_dir();
    let _ = std::fs::create_dir_all(&d);
    let mark = |v: &mut Vec<Want>| v.retain(|w| {
        let ok = std::fs::read(pic(&w.file)).is_ok_and(|b| sha(&b) == w.file.sha);
        if ok { touch(&pic(&w.file)); Arc::make_mut(&mut SHOP.lock().unwrap().pics).push(w.file.sha.clone()); }
        !ok
    });
    // 旧缓存里有同一张就不用下载
    if d != old_pics() { for w in &left { let p = pic(&w.file); if let Some(b) = p.file_name().and_then(|n| std::fs::read(old_pics().join(n)).ok()).filter(|b| sha(b) == w.file.sha) { let _ = dist::write(&p, &b); } } }
    mark(&mut left);
    // 新目录的地址里有作者写的内容，不能拼成命令行
    for w in &left { if let Some(own) = &w.own { if let Ok(b) = dist::take(&w.urls, w.file.size, 12, own, |b| b.len() == w.file.size && sha(b) == w.file.sha) { let _ = dist::write(&pic(&w.file), &b); } } }
    mark(&mut left);
    for k in 0..6 {
        let v: Vec<(String, &File)> = left.iter().filter(|w| w.own.is_none()).filter_map(|w| Some((w.urls.get(k)?.clone(), &w.file))).collect();
        if v.is_empty() { break; }
        #[cfg(feature = "shot")]
        if let Ok(b) = std::env::var("DESKGLAZE_BLOCK") { if v.iter().any(|x| x.0.contains(&b)) { std::thread::sleep(Duration::from_millis(400)); continue; } }
        let got: Vec<Option<Vec<u8>>> = std::thread::scope(|s| {
            let hs: Vec<_> = v.iter().map(|(u, _)| s.spawn(move || crate::net::send(&crate::net::Req { method: "GET", url: u, headers: &[], body: None, max: PIC, connect_ms: 4000, secs: 12, redirects: 5 }, &|s| crate::net::is_https(s)).ok().filter(|r| (200..300).contains(&r.status)).map(|r| r.body))).collect();
            hs.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        for ((_, f), b) in v.iter().zip(got) {
            if let Some(b) = b.filter(|b| b.len() == f.size && sha(b) == f.sha) { let _ = dist::write(&pic(f), &b); }
        }
        mark(&mut left);
    }
    let mut s = SHOP.lock().unwrap();
    let fail = Arc::make_mut(&mut s.fail);
    fail.retain(|x| x.1.elapsed() < AGAIN);
    fail.extend(left.iter().map(|w| (format!("{}{}", w.src, w.file.sha), Instant::now())));
}
/// 删掉清单里已经没有的图片
fn tidy(list: &[Entry]) {
    let keep: Vec<PathBuf> = list.iter().flat_map(|e| [&e.icon, &e.preview]).flatten().map(pic).collect();
    for f in std::fs::read_dir(pic_dir()).into_iter().flatten().flatten() { if f.file_name() != INDEX && !f.path().extension().is_some_and(|e| e == "part") && !keep.contains(&f.path()) { let _ = std::fs::remove_file(f.path()); } }
    // 图片越来越多时只留最近看过的，再看到时重新下载
    let gone = thin(&pic_dir(), PICS_MAX, is_sum);
    Arc::make_mut(&mut SHOP.lock().unwrap().pics).retain(|s| !gone.iter().any(|g| g.starts_with(s.as_str())));
    if pic_dir() != old_pics() { drop_old(&old_pics(), &pic_dir(), &keep.iter().filter_map(|p| p.file_name()?.to_str()).collect::<Vec<_>>()); }
}
/// 商店图片一共最多占多少
const PICS_MAX: u64 = 64 << 20;
/// 是不是按校验值命名的图片
fn is_sum(n: &str) -> bool { n.len() == 68 && n.as_bytes()[64] == b'.' && n.bytes().take(64).all(|c| c.is_ascii_hexdigit()) }
/// 旧版商店的图片缓存：现在的清单里没有的、新缓存里已经有了的都用不着了。清单和还没搬过来的留着
fn drop_old(old: &Path, new: &Path, list: &[&str]) {
    if linked(old) { return; }
    for f in std::fs::read_dir(old).into_iter().flatten().flatten() {
        let Ok(n) = f.file_name().into_string() else { continue };
        if is_sum(&n) && f.file_type().is_ok_and(|t| t.is_file()) && (!list.contains(&n.as_str()) || new.join(&n).is_file()) { let _ = std::fs::remove_file(f.path()); }
    }
}
/// 指向别处的文件夹、文件
pub(crate) fn linked(p: &Path) -> bool { use std::os::windows::fs::MetadataExt; std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & 0x400 != 0) }
/// 缓存又用到了：记下时间，淘汰时排在后面。一天记一次就够
pub(crate) fn touch(p: &Path) {
    let now = std::time::SystemTime::now();
    if std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| now.duration_since(t).is_ok_and(|d| d.as_secs() > 86400)) { let _ = std::fs::File::options().write(true).open(p).and_then(|f| f.set_modified(now)); }
}
/// 自动下载的缓存超过 max 字节时，从最久没用的删起，删到四分之三；返回删掉的文件名。
/// mine 认不出的、链接、整个文件夹是链接的都不动，也不算在内
pub(crate) fn thin(d: &Path, max: u64, mine: impl Fn(&str) -> bool) -> Vec<String> {
    if linked(d) { return vec![]; }
    let mut v: Vec<_> = std::fs::read_dir(d).into_iter().flatten().flatten().filter_map(|f| {
        let (n, m) = (f.file_name().into_string().ok()?, f.metadata().ok()?);
        (mine(&n) && m.is_file() && !linked(&f.path())).then_some((m.modified().ok()?, n, m.len()))
    }).collect();
    let mut sum: u64 = v.iter().map(|x| x.2).sum();
    if sum <= max { return vec![]; }
    v.sort();
    let mut gone = vec![];
    for (_, n, b) in v {
        if sum <= max / 4 * 3 { break; }
        if std::fs::remove_file(d.join(&n)).is_ok() { sum -= b; gone.push(n); }
    }
    gone
}

const INDEX: &str = "index.txt";
/// first：只在还没有清单时放上去，不盖掉刚取回来的；磁盘状态或语言在核对期间变化时自动重检重译
fn show_raw(text: &str, first: bool) -> Option<Index> {
    if first && !SHOP.lock().unwrap().list.is_empty() { return None; }
    let doc_id = format!("l:{}", sha(text.as_bytes()));
    for _ in 0..8 {
        let dt = DISK_TURN.load(SeqCst);
        let lt = LANG_TURN.load(SeqCst);
        let code = crate::lang::code();
        let mut x = parse_in(code, text)?;
        x.list.retain(|e| crate::plugin::listed(&e.id));
        for e in &mut x.list { e.have = check(e); }
        let mut s = SHOP.lock().unwrap();
        if first && !s.list.is_empty() { return Some(x); }
        if DISK_TURN.load(SeqCst) != dt || LANG_TURN.load(SeqCst) != lt { continue; }
        CAT_TURN.fetch_add(1, SeqCst);
        (s.tag, s.top, s.kinds, s.list, s.doc_id) = (x.tag.clone(), x.top.clone(), Arc::new(x.kinds.clone()), Arc::new(x.list.clone()), doc_id);
        // 有了签名目录，旧清单就只能看
        s.look = dist::on(Role::Store);
        return Some(x);
    }
    None
}
fn show_signed(g: &dist::Good<StoreDoc>, first: bool) -> bool {
    if first && !SHOP.lock().unwrap().list.is_empty() { return true; }
    let root = crate::config::dir();
    let doc_id = format!("s:{}:{}", g.serial, g.sha);
    for _ in 0..8 {
        let dt = DISK_TURN.load(SeqCst);
        let lt = LANG_TURN.load(SeqCst);
        let code = crate::lang::code();
        let (mut list, banned) = (g.doc.list(code), g.doc.banned(&root));
        list.retain(|e| crate::plugin::listed(&e.id));
        for e in &mut list {
            e.have = apply_banned_have(check(e), &e.id, &banned);
            if !g.late { catalog::claim(&root, e); }
        }
        let mut s = SHOP.lock().unwrap();
        if first && !s.list.is_empty() { return true; }
        if DISK_TURN.load(SeqCst) != dt || LANG_TURN.load(SeqCst) != lt { continue; }
        CAT_TURN.fetch_add(1, SeqCst);
        (s.tag, s.top, s.kinds, s.list, s.banned, s.look, s.doc_id) = (String::new(), g.doc.top(), Arc::new(g.doc.kinds()), Arc::new(list), Arc::new(banned), g.late, doc_id);
        return true;
    }
    false
}
fn kept_old_raw() -> Option<String> { std::fs::read_to_string(old_pics().join(INDEX)).ok() }
/// 取签名目录。取不到就继续用上次的
fn refresh_signed(ui: isize, src: usize, own: &str, asked: bool) {
    let kept = dist::cached::<StoreDoc>();
    match &kept { Some(g) => { let _ = show_signed(g, false); } None => if let Some(t) = kept_old_raw() { let _ = show_raw(&t, false); } }
    tell(ui, crate::NOTE_STORE);
    let r = dist::latest::<StoreDoc>(src, own, asked);
    let shown = r.as_ref().is_ok_and(|g| show_signed(g, false));
    let mut s = SHOP.lock().unwrap();
    s.loading = false;
    match r {
        Ok(_) => {
            if shown {
                s.when = Some(Instant::now());
                let list = Arc::clone(&s.list);
                drop(s);
                tidy(&list);
            }
        }
        Err(dist::Bad::Net) => s.err = if s.list.is_empty() { t!("store.err.list") } else { t!("store.err.old") }.into(),
        Err(e) => s.err = e.text().into(),
    }
}
/// 插件页也要用分类和还有几个没装
fn warm() {
    if dist::on(Role::Store) { if let Some(g) = dist::cached::<StoreDoc>() { let _ = show_signed(&g, true); return; } }
    if let Some(t) = kept_old_raw() { let _ = show_raw(&t, true); }
}
/// 仅在语言代次、目录提交代次与目录身份完全一致时，原地刷新当前目录中同版本条目的本地化展示字段，绝不覆盖结构与状态字段
fn apply_relocalize_in(s: &mut Shop, turns: (&AtomicU64, u64, &AtomicU64, u64), doc_id: &str, kinds: Vec<Kind>, fresh: &[Entry]) -> bool {
    let (lang_turn, lt, cat_turn, ct) = turns;
    if lang_turn.load(SeqCst) != lt || cat_turn.load(SeqCst) != ct || s.doc_id.is_empty() || s.doc_id != doc_id {
        return false;
    }
    s.kinds = Arc::new(kinds);
    for e in Arc::make_mut(&mut s.list) {
        if let Some(f) = fresh.iter().find(|f| f.id == e.id && f.version_key == e.version_key) {
            e.name = f.name.clone();
            e.desc = f.desc.clone();
            e.by = f.by.clone();
            e.about = f.about.clone();
            e.notes = f.notes.clone();
            e.news = f.news.clone();
        }
    }
    true
}
/// 切换界面语言后，直接用本地已缓存的清单原地重算各条目的本地化展示文案，无竞态且无需联网
pub fn relocalize(ui: isize) {
    // 即使当前目录尚未加载完成也先推进语言代次，确保在途首次加载写回前重按新语言生成
    let lt = LANG_TURN.fetch_add(1, SeqCst) + 1;
    let (ct, want_doc) = {
        let s = SHOP.lock().unwrap();
        if s.list.is_empty() || s.doc_id.is_empty() { return; }
        (CAT_TURN.load(SeqCst), s.doc_id.clone())
    };
    let _ = go(ui, move || {
        if LANG_TURN.load(SeqCst) != lt || CAT_TURN.load(SeqCst) != ct { return; }
        let code = crate::lang::code();
        let loaded = if want_doc.starts_with("s:") {
            dist::cached::<StoreDoc>().map(|g| (format!("s:{}:{}", g.serial, g.sha), g.doc.kinds(), g.doc.list(code)))
        } else if want_doc.starts_with("l:") {
            kept_old_raw().and_then(|t| {
                let id = format!("l:{}", sha(t.as_bytes()));
                let x = parse_in(code, &t)?;
                Some((id, x.kinds, x.list))
            })
        } else {
            None
        };
        let Some((doc_id, kinds, fresh)) = loaded else { return };
        let mut s = SHOP.lock().unwrap();
        apply_relocalize_in(&mut s, (&LANG_TURN, lt, &CAT_TURN, ct), &doc_id, kinds, &fresh);
    });
}
/// 最新的清单 (内容, 是否可能过时)。都来自 GitHub 或 jsDelivr
fn latest() -> Option<(String, bool)> {
    let d = tmp_dir();
    let _ = std::fs::create_dir_all(&d);
    let text = |b: &[u8]| std::str::from_utf8(b).ok().map(String::from);
    let good = |b: &[u8]| text(b).is_some_and(|t| parse(&t).is_some());
    let get = |u: String| fetch(&[u], &d, good).ok().and_then(|(b, _)| text(&b));
    if let Some(t) = get(raw("main", INDEX)) { return Some((t, false)); }
    // 文件域名不通时，向 github.com 问最新提交号，再从 jsDelivr 取那个提交的内容：固定到提交的地址不会有旧缓存
    let head = |b: &[u8]| { let t = String::from_utf8_lossy(b); let i = t.find(" refs/heads/main")?; let h = t.get(i.checked_sub(40)?..i)?; h.bytes().all(|c| c.is_ascii_hexdigit()).then(|| h.to_string()) };
    let sha = fetch(&[format!("https://github.com/{REPO}.git/info/refs?service=git-upload-pack")], &d, |b| head(b).is_some()).ok().and_then(|(b, _)| head(&b));
    if let Some(t) = sha.and_then(|h| get(cdn(&h, INDEX))) { return Some((t, false)); }
    if let Some(t) = get(format!("https://api.github.com/repos/{REPO}/contents/{INDEX}?ref=main")) { return Some((t, false)); }
    // jsDelivr 对分支有长达 12 小时的缓存，最后才用
    get(cdn("main", INDEX)).map(|t| (t, true))
}

/// 取清单；gap 秒内取过就不再取。force 是主人自己点的刷新
pub fn refresh(ui: isize, force: bool, gap: u64, src: usize, own: &str) {
    {
        let mut s = SHOP.lock().unwrap();
        if s.loading || s.busy.is_some() || !force && s.when.is_some_and(|t| t.elapsed() < Duration::from_secs(gap)) { return; }
        (s.loading, s.err) = (true, String::new());
        s.ask.clear();
        Arc::make_mut(&mut s.fail).clear();
    }
    let own = own.to_string();
    let ok = go(ui, move || {
        if dist::on(Role::Store) { return refresh_signed(ui, src, &own, force); }
        // 先显示上次的，再去取新的
        let kept = std::fs::read_to_string(pic_dir().join(INDEX)).ok().and_then(|t| Some((parse(&t)?, t)));
        if let Some((_, t)) = &kept { let _ = show_raw(t, false); tell(ui, crate::NOTE_STORE); }
        let new = latest();
        let (net, late) = match &new { Some((_, late)) => (true, *late), None => (false, false) };
        // 取到的可能是旧缓存：只有更新的才换上
        let best = match (new.and_then(|(t, _)| Some((parse(&t)?, t))), kept) {
            (Some((n, _)), Some((k, kt))) if n.time < k.time => Some((k, kt)),
            (Some((n, t)), _) => { let _ = std::fs::create_dir_all(pic_dir()); let _ = std::fs::write(pic_dir().join(INDEX), &t); Some((n, t)) }
            (None, k) => k,
        };
        let shown = best.as_ref().and_then(|(_, t)| show_raw(t, false));
        {
            let mut s = SHOP.lock().unwrap();
            (s.loading, s.late) = (false, late);
            if net {
                if shown.is_some() { s.when = Some(Instant::now()); }
            } else {
                s.err = if best.is_some() { t!("store.err.old") } else { t!("store.err.list") }.into();
            }
        }
        if let Some(x) = shown.filter(|_| net) { tidy(&x.list); }
    });
    if !ok { SHOP.lock().unwrap().loading = false; }
}

/// 商店里的先后：hot 时按安装次数，否则精选在前；一样的照清单原来的顺序
pub fn sort(v: &mut [&Entry], hot: bool) { if hot { v.sort_by_key(|e| std::cmp::Reverse(e.installs)); } else { v.sort_by_key(|e| e.best.unwrap_or(usize::MAX)); } }
pub fn times(n: u64) -> String { times_in(n, crate::lang::code()) }
fn times_in(n: u64, lang: &str) -> String {
    let (unit, name) = match lang {
        "zh" => (10_000, " 万"), "zh-TW" => (10_000, " 萬"),
        "ja" => (10_000, "万"), "ko" => (10_000, "만"),
        _ => (1_000, "K"),
    };
    if n < unit { return n.to_string(); }
    let t = n / (unit / 10);
    let sep = if matches!(lang, "fr" | "de" | "es") { ',' } else { '.' };
    if t < 1000 && t % 10 > 0 { format!("{}{sep}{}{name}", t / 10, t % 10) } else { format!("{}{name}", t / 10) }
}
/// 第一次装好一个插件：把计数用的小文件下载一次，GitHub 会数下载了几次。不带任何别的内容。
/// 与插件从哪里下载无关；同一台电脑上每个插件只算一次。没连上的先记着（前面加 ?），下次打开插件页再试。id 是刚装好的，空的只补记
pub fn count(id: &str) {
    #[cfg(feature = "shot")]
    if std::env::var("DESKGLAZE_COUNT").is_err() { return; }
    let id = id.to_string();
    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap();
        let f = crate::config::dir().join("store-meta").join("counted.txt");
        let (mut v, new) = tally(&std::fs::read_to_string(&f).unwrap_or_default(), &id);
        if new && dist::write(&f, v.join("\n").as_bytes()).is_err() { return; }
        let d = tmp_dir().join("count");
        let _ = std::fs::create_dir_all(&d);
        for l in &mut v {
            let Some(id) = l.strip_prefix('?').map(String::from) else { continue };
            // 一个连不上，别的也不用试了
            if grab(&[format!("https://github.com/{REPO}/releases/download/installs-v1/{id}.txt")], &d, 4096, 10, "*/*", |b| b == id.as_bytes()).is_err() { break; }
            *l = id;
        }
        let _ = dist::write(&f, v.join("\n").as_bytes());
        let _ = std::fs::remove_dir_all(&d);
    });
}
/// 有没有还没记上的
pub fn owed() -> bool { std::fs::read_to_string(crate::config::dir().join("store-meta").join("counted.txt")).is_ok_and(|s| s.contains('?')) }
/// 记下的插件，和 id 是不是新加进去的
fn tally(s: &str, id: &str) -> (Vec<String>, bool) {
    let mut v: Vec<String> = s.lines().map(str::trim).filter(|l| plain(l.trim_start_matches('?'))).map(String::from).collect();
    let new = plain(id) && !v.iter().any(|l| l.trim_start_matches('?') == id);
    if new { v.push(format!("?{id}")); }
    (v, new)
}

/// 安装或更新一个插件。src 是下载源序号，own 是自定义加速地址；tally：第一次装好后计一次数
pub fn install(ui: isize, id: &str, src: usize, own: &str, tally: bool) {
    let (e, tag) = {
        let mut s = SHOP.lock().unwrap();
        if s.busy.is_some() { return; }
        let Some(e) = s.list.iter().find(|e| e.id == id && !e.too_new()).cloned() else { return };
        if s.look { return; }
        // 有风险的要点两次；第二次点的必须还是同一份
        if catalog::doubt(&e) && s.ask != catalog::key(&e) { s.ask = catalog::key(&e); return; }
        s.ask.clear();
        (s.busy, s.oops, s.oops_id) = (Some(id.into()), String::new(), String::new());
        (e, s.tag.clone())
    };
    let own = own.to_string();
    let mut e = e;
    let first = tally && e.have == Have::No;
    let ok = go(ui, move || {
        let r = if e.pick.is_some() { catalog::install(&e, src, &own) } else { put(&e, |f| load(&urls(src, &own, &tag, &format!("plugins/{}/{}", e.id, f.name)), &tmp_dir(), f.size, |b| b.len() == f.size && sha(b) == f.sha).map(|x| x.0)) };
        if first && r.is_ok() { count(&e.id); }
        let (orig_ver, orig_files, orig_sha) = (e.version.clone(), e.files.clone(), e.pick.as_ref().map(|p| p.pack.sha.clone()));
        let raw_have = check(&mut e);
        let matched = {
            let mut s = SHOP.lock().unwrap();
            s.busy = None;
            if let Err(x) = r { s.oops = t!("store.err.install", e.name, x); s.oops_id = e.id.clone(); }
            if raw_have == Have::Same { Arc::make_mut(&mut s.banned).retain(|b| b.0 != e.id); }
            let h = apply_banned_have(raw_have, &e.id, &s.banned);
            DISK_TURN.fetch_add(1, SeqCst);
            TURN.fetch_add(1, SeqCst);
            if let Some(x) = Arc::make_mut(&mut s.list).iter_mut().find(|x| x.id == e.id && same_entry_pkg(x, &orig_ver, &orig_files, orig_sha.as_deref())) {
                (x.have, x.pick, x.touched) = (h, e.pick, e.touched);
                true
            } else { false }
        };
        if !matched { scan(ui); }
    });
    if !ok { SHOP.lock().unwrap().busy = None; }
}
/// 全部文件齐了才换上；原来的移到 plugins-old
fn put(e: &Entry, get: impl Fn(&File) -> Result<Vec<u8>, String>) -> Result<(), String> {
    let new = tmp_dir().join(&e.id);
    let io = |x: std::io::Error| t!("store.err.write", x);
    let _ = std::fs::remove_dir_all(&new);
    std::fs::create_dir_all(&new).map_err(io)?;
    for f in &e.files { std::fs::write(new.join(&f.name), get(f)?).map_err(io)?; }
    let dst = crate::plugin::user_dir().join(&e.id);
    std::fs::create_dir_all(crate::plugin::user_dir()).map_err(io)?;
    let old = if dst.exists() { Some(aside(&e.id).map_err(io)?) } else { None };
    if let Err(x) = std::fs::rename(&new, &dst) {
        if let Some(o) = old { let _ = std::fs::rename(o, &dst); }
        return Err(io(x));
    }
    Ok(())
}
/// 移到 plugins-old，不直接删除：里面可能有主人自己改过的东西
fn aside(id: &str) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(old_dir())?;
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let to = old_dir().join(format!("{id}-{t}"));
    std::fs::rename(crate::plugin::user_dir().join(id), &to)?;
    catalog::olds::note_id(&crate::config::dir(), id, &to.file_name().unwrap_or_default().to_string_lossy());
    Ok(to)
}
fn remove_with(shop: &Mutex<Shop>, disk_turn: &AtomicU32, turn: &AtomicU32, id: &str, do_aside: impl FnOnce(&str) -> bool, do_forget: impl FnOnce(&str)) -> bool {
    if id.is_empty() || id.contains(['/', '\\', ':']) || id == ".." || id == "." { return false; }
    {
        let mut s = shop.lock().unwrap();
        if s.busy.is_some() { return false; }
        s.busy = Some(id.into());
    }
    let ok = do_aside(id);
    if ok { do_forget(id); }
    let mut s = shop.lock().unwrap();
    s.busy = None;
    if ok {
        disk_turn.fetch_add(1, SeqCst);
        turn.fetch_add(1, SeqCst);
        Arc::make_mut(&mut s.banned).retain(|b| b.0 != id);
        if s.oops_id == id { s.oops.clear(); s.oops_id.clear(); }
        if let Some(e) = Arc::make_mut(&mut s.list).iter_mut().find(|e| e.id == id) { e.have = Have::No; }
    }
    ok
}
pub fn remove(id: &str) -> bool {
    remove_with(&SHOP, &DISK_TURN, &TURN, id, |id| aside(id).is_ok(), catalog::forget)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caches_are_bounded() {
        let d = std::env::temp_dir().join(format!("deskglaze-thin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let day = |n: u64| std::time::SystemTime::now() - Duration::from_secs(n * 86400);
        let put = |n: &str, old: u64| { std::fs::write(d.join(n), [0; 100]).unwrap(); std::fs::File::options().write(true).open(d.join(n)).unwrap().set_modified(day(old)).unwrap(); };
        for (n, o) in [("a.lrc", 5), ("b.lrc", 9), ("c.lrc", 1), ("d.lrc", 7), ("主人的.txt", 99)] { put(n, o); }
        let mine = |n: &str| n.ends_with(".lrc");
        assert!(thin(&d, 400, mine).is_empty(), "没超就不动");
        // 又用到的排到后面
        touch(&d.join("b.lrc"));
        assert_eq!(thin(&d, 399, mine), ["d.lrc", "a.lrc"]);
        assert!(["b.lrc", "c.lrc", "主人的.txt"].iter().all(|n| d.join(n).is_file()));
        // 旧版商店的图片：清单里没有的、已经搬过来的删掉，其余的不动
        let (old, new) = (d.join("old"), d.join("new"));
        for p in [&old, &new] { std::fs::create_dir_all(p).unwrap(); }
        let pic = |c: &str| format!("{}.png", c.repeat(64));
        for n in [pic("a"), pic("b"), pic("c"), INDEX.into(), "x.png".into()] { std::fs::write(old.join(n), "x").unwrap(); }
        std::fs::write(new.join(pic("b")), "x").unwrap();
        drop_old(&old, &new, &[&pic("b"), &pic("c")]);
        assert_eq!([pic("a"), pic("b"), pic("c"), INDEX.into(), "x.png".into()].map(|n| old.join(n).is_file()), [false, false, true, true, true]);
        std::fs::remove_dir_all(d).unwrap();
    }
    #[test]
    fn order_and_times() {
        let one = |id: &str| format!("[{id}]\nfile=plugin.ini|{}|1\n", "a".repeat(64));
        let mut l = parse(&format!("ref=v1\n{}{}{}{}", one("aa"), one("bb"), one("cc"), one("dd"))).unwrap().list;
        (l[1].installs, l[3].installs, l[3].best, l[2].best) = (5, 90, Some(0), Some(1));
        let ids = |hot| { let mut v: Vec<&Entry> = l.iter().collect(); sort(&mut v, hot); v.iter().map(|e| e.id.as_str()).collect::<Vec<_>>().join(" ") };
        assert_eq!((ids(false).as_str(), ids(true).as_str()), ("dd cc aa bb", "dd bb aa cc"));
        assert_eq!([9999, 10_000, 12_345, 1_234_567].map(|n| times_in(n, "zh")), ["9999", "1 万", "1.2 万", "123 万"]);
        assert_eq!([999, 1500].map(|n| times_in(n, "en")), ["999", "1.5K"]);
        assert_eq!(["zh-TW", "ja", "ko", "fr", "de", "es"].map(|c| times_in(12_345, c)), ["1.2 萬", "1.2万", "1.2만", "12,3K", "12,3K", "12,3K"]);
    }
    #[test]
    fn line_endings() {
        let f = std::env::temp_dir().join(format!("deskglaze-eol-{}", std::process::id()));
        let ok = |b: &[u8], want: &[u8]| { std::fs::write(&f, b).unwrap(); fits(&f, &sha(want)) };
        assert!(ok(b"a\r\nb\r\n", b"a\nb\n") && ok(b"a\nb", b"a\nb") && ok(b"a\r\n", b"a\r\n"));
        assert!(!ok(b"a\r\nc", b"a\nb") && !ok(b"a\rb", b"ab") && !ok(b"a\nb", b"a\r\nb"));
        let _ = std::fs::remove_file(&f);
        assert!(!fits(&f, &sha(b"")));
    }
    #[test]
    fn counting() {
        let v = |s: &str, id: &str| { let (v, new) = tally(s, id); (v.join(" "), new) };
        assert_eq!((v("", "aa"), v("aa\n?bb", "aa"), v("aa\n?bb\n", "bb"), v("aa", "")), (("?aa".into(), true), ("aa ?bb".into(), false), ("aa ?bb".into(), false), ("aa".into(), false)));
        assert_eq!(v("a/b\n\n?..", "x\"y"), (String::new(), false));
    }
    #[test]
    fn sidebar_updates_only_count_installed_compatible_versions() {
        let s = format!("ref=v1\n[ab]\nversion=1.2.0\nfile=plugin.ini|{}|1\n", "a".repeat(64));
        let mut e = parse(&s).unwrap().list.remove(0);
        e.have = Have::Differs;
        let mut shop = Shop { list: Arc::new(vec![e]), ..Default::default() };
        let plugins = [crate::plugin::Plugin::test_parse("ab", "version=1.1.0")];
        assert_eq!(shop.available_updates(&[]), 0);
        assert_eq!(shop.available_updates(&plugins), 1);
        shop.look = true;
        assert_eq!(shop.available_updates(&plugins), 0);
        shop.look = false;
        Arc::make_mut(&mut shop.list)[0].old = true;
        assert_eq!(shop.available_updates(&plugins), 0);
    }
    #[test]
    fn newer_and_page() {
        let s = format!("ref=v1\n[ab]\nversion=1.2.0\nfile=plugin.ini|{}|1\n", "a".repeat(64));
        let mut e = parse(&s).unwrap().list.remove(0);
        let mut is = |h: Have, mine: &str| { e.have = h; e.newer(mine) };
        assert!(is(Have::Differs, "") && is(Have::Edited, "1.1.9"));
        assert!(is(Have::Edited, "1.2.0") && is(Have::Edited, "") && !is(Have::Edited, "1.3.0") && !is(Have::Same, "1.0.0") && !is(Have::Newer, "1.0.0") && !is(Have::No, ""));
        // 主人改过的：版本号更高才算
        (e.have, e.touched) = (Have::Edited, true);
        assert!(e.newer("1.1.0") && !e.newer("1.2.0") && !e.newer(""));
        e.have = Have::Differs;
        let mut legacy = e.clone();
        legacy.version.clear();
        legacy.have = Have::Edited;
        legacy.touched = false;
        assert!(!legacy.newer("1.1.0"));
        assert!(legacy.newer(""));
        e.old = true;
        assert!(!e.newer("1.0.0"));
        assert_eq!(e.page(), format!("https://github.com/{REPO}/tree/main/plugins/ab"));
    }
    #[test]
    fn find() {
        let h = "a".repeat(64);
        let x = parse(&format!("ref=v\n[todo]\nname=待办清单\ndesc=记事\ntag=效率\nfile=plugin.ini|{h}|5\n[b]\nname=B\ntag=没见过\nfile=plugin.ini|{h}|5\n")).unwrap().list;
        let s = Shop::default();
        let ids = |p: &str, f: &str| x.iter().filter(|e| s.fits(e, p, f)).map(|e| e.id.as_str()).collect::<Vec<_>>();
        assert_eq!((ids("", ""), ids(HAVE, ""), ids("效率", ""), ids("没见过", "")), (vec!["todo", "b"], vec![], vec!["todo"], vec!["b"]));
        assert_eq!((ids("", " TODO 记事 "), ids("", "效率"), ids("", "待办 没有")), (vec!["todo"], vec!["todo"], vec![]));
    }
    #[test]
    fn kinds() {
        let f = format!("file=plugin.ini|{}|5\n", "a".repeat(64));
        // 清单开头列出的分类：先后、译名都听它的
        let x = parse(&format!("ref=v\ntag=游戏\ntag.en=Games\ntag=其他\ntag=系统\ntag.en=PC\n\n[a]\ntag=游戏\n{f}[b]\ntag=新的\n{f}[c]\n{f}")).unwrap();
        let s = Shop { kinds: x.kinds.into(), ..Default::default() };
        let used: Vec<&str> = x.list.iter().map(|e| e.kind.as_str()).collect();
        let v = s.kinds(&used);
        assert_eq!(v.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["游戏", "系统", "音乐", "时间", "效率", "生活", "主题", "新的", "其他"]);
        assert_eq!(v.iter().filter(|k| k.2 > 0).map(|k| (k.0.as_str(), k.2)).collect::<Vec<_>>(), [("游戏", 1), ("新的", 1), ("其他", 1)]);
        assert_eq!((s.label_in("en", "游戏"), s.label_in("en", "系统"), s.label_in("zh", "游戏"), s.label_in("en", "新的")), ("Games".into(), "PC".into(), "游戏".into(), "新的".into()));
        // 旧清单没有列：用自带的先后，插件写的新分类照样有
        let t = Shop { list: x.list.clone().into(), ..Default::default() };
        assert_eq!((t.kind_of("a", "系统"), t.kind_of("没有", "系统"), t.kind_of("没有", "")), (x.list[0].kind.clone(), "系统".into(), OTHER.into()));
        let v = Shop::default().kinds(&["新的", "音乐"]);
        assert_eq!(v.iter().filter(|k| k.2 > 0).map(|k| k.0.as_str()).collect::<Vec<_>>(), ["音乐", "新的"]);
        assert_eq!((kind(" :have "), kind(""), kind("一二三四五六七八九十一二三四")), ("have".into(), "其他".into(), "一二三四五六七八九十一二".into()));
    }
    #[test]
    fn top() {
        let p = |s: &str| parse(&format!("ref=v\n{s}[a]\nname=甲\ntop=a\nfile=plugin.ini|{}|5\n", "a".repeat(64))).map(|x| x.top);
        // 只认清单开头那一行：插件自己写的不算
        assert_eq!((p("top=a\n"), p("")), (Some("a".into()), Some(String::new())));
    }
    #[test]
    fn meta() {
        let p = |s: &str| parse(&format!("ref=v\n[a]\n{s}file=plugin.ini|{}|5\n", "a".repeat(64))).unwrap().list.remove(0);
        let (a, b) = (p("version=1.2\napi=9999\npermissions=net,run,x\n"), p(""));
        assert_eq!((a.version.as_str(), a.too_new(), a.perms.join(",")), ("1.2", true, "net,run".into()));
        assert!(b.version.is_empty() && !b.too_new() && b.perms.is_empty());
    }
    #[test]
    fn large() {
        let h = "a".repeat(64);
        let v = parse(&format!("ref=v\n[a]\nfile=plugin.ini|{h}|5\nfile=b.png|{h}|15000000\n[b]\nfile=plugin.ini|{h}|5\nfile=b.png|{h}|99000000\n[c]\nicon=icon.png|{h}|99000000\nfile=plugin.ini|{h}|5\n")).unwrap().list;
        assert_eq!(v.iter().map(|e| (e.id.as_str(), e.icon.is_some())).collect::<Vec<_>>(), [("a", false), ("c", false)]);
    }
    #[test]
    fn hostile() {
        let h = "a".repeat(64);
        let one = |id: &str, f: &str| parse(&format!("ref=v1\ntime=7\n[{id}]\nnew=x\nfile={f}|{h}|5\n"));
        assert_eq!(one("ok", "plugin.ini").map(|x| (x.time, x.list[0].files[0].size)), Some((7, 5)));
        assert!(one("..", "plugin.ini").is_none() && one("a/b", "plugin.ini").is_none() && one("ok", "..\\plugin.ini").is_none() && one("ok", "a.ps1").is_none());
        assert!(parse("<html>404</html>").is_none() && parse("").is_none());
        assert!(custom("http://a.example.com").is_none() && custom("https://a.com/\" -o x").is_none() && custom("").is_none());
        assert_eq!(custom(" https://a.example.com/gh ").as_deref(), Some("https://a.example.com/gh/"));
        assert!(!remove("..") && !remove("") && !remove("a/b") && !remove("c:"));
    }
    #[test]
    fn detail_routing() {
        assert_eq!(detail_page("paper-plane"), ":store:paper-plane");
        assert_eq!(detail_id(":store:paper-plane"), Some("paper-plane"));
        assert_eq!(detail_id(":store:"), None);
        assert_eq!(detail_id(":store"), None);
        assert_eq!(detail_id("paper-plane"), None);
        assert!(in_store(Some(PAGE)));
        assert!(in_store(Some(":store:paper-plane")));
        assert!(!in_store(Some("paper-plane")));
        assert!(!in_store(None));
        // 在完全局部的 Shop 与代次原子变量上验证卸载互斥、空闲态非法 ID 拦截及 clear_ask_in，零全局状态/磁盘副作用
        let shop = Mutex::new(Shop::default());
        let (local_dt, local_turn) = (AtomicU32::new(0), AtomicU32::new(0));
        let mut demo = parse(&format!("ref=v1\ntime=7\n[demo]\nfile=plugin.ini|{}|5\n", "a".repeat(64))).unwrap().list.pop().unwrap();
        demo.have = Have::Same;
        {
            let mut s = shop.lock().unwrap();
            Arc::make_mut(&mut s.list).push(demo);
            s.oops = "err".into();
            s.oops_id = "demo".into();
            Arc::make_mut(&mut s.banned).push(("demo".into(), "why".into()));
        }
        let (mut aside_calls, mut forget_calls) = (0usize, 0usize);
        // 空闲态单独验证非法 ID 校验（不被 busy 掩盖）
        for bad in ["../evil", "", "a/b", "c:", ".", ".."] {
            assert!(!remove_with(&shop, &local_dt, &local_turn, bad, |_| { aside_calls += 1; true }, |_| { forget_calls += 1; }));
        }
        assert_eq!((aside_calls, forget_calls), (0, 0));
        // 忙碌态互斥阻止卸载，回调必须为 0
        shop.lock().unwrap().busy = Some("other".into());
        assert!(!remove_with(&shop, &local_dt, &local_turn, "demo", |_| { aside_calls += 1; true }, |_| { forget_calls += 1; }));
        assert_eq!((aside_calls, forget_calls), (0, 0));
        // 空闲态正常卸载更新局部状态与局部代次
        shop.lock().unwrap().busy = None;
        assert!(remove_with(&shop, &local_dt, &local_turn, "demo", |_| { aside_calls += 1; true }, |_| { forget_calls += 1; }));
        assert_eq!((aside_calls, forget_calls), (1, 1));
        assert_eq!((local_dt.load(SeqCst), local_turn.load(SeqCst)), (1, 1));
        {
            let mut s = shop.lock().unwrap();
            assert!(s.busy.is_none());
            assert_eq!(s.list[0].have, Have::No);
            assert!(s.oops.is_empty() && s.oops_id.is_empty() && s.banned.is_empty());
            // 在局部 Shop 上验证 has_ask_for_in 与 clear_ask_in 生命周期
            s.ask = "demo sha []".into();
            assert!(has_ask_for_in(&s, "demo"));
            assert!(!has_ask_for_in(&s, "dem"));
            assert!(!has_ask_for_in(&s, "demo2"));
            clear_ask_in(&mut s, Some("demo"));
            assert!(!s.ask.is_empty());
            clear_ask_in(&mut s, Some("other"));
            assert!(s.ask.is_empty());
            assert!(!has_ask_for_in(&s, "demo"));
        }
        // 验证撤销版本特判在 scan/install 路径中保留，且同版本不同 pack.sha 不会被旧扫描结果覆盖
        let banned = vec![("revoked".into(), "bad".into())];
        assert_eq!(apply_banned_have(Have::Newer, "revoked", &banned), Have::Differs);
        assert_eq!(apply_banned_have(Have::Newer, "other", &banned), Have::Newer);
        let entry = parse(&format!("ref=v1\ntime=7\n[demo]\nfile=plugin.ini|{}|5\n", "a".repeat(64))).unwrap().list.pop().unwrap();
        assert!(same_entry_pkg(&entry, &entry.version, &entry.files, None));
        assert!(!same_entry_pkg(&entry, &entry.version, &entry.files, Some("different_sha")));
    }
    #[test]
    fn sources() {
        assert_eq!(sha(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        for i in 0..SOURCES.len() { let v = urls(i, "", "v1", "a/plugin.ini"); assert!(v.len() >= 2 && v.iter().all(|u| u.starts_with("https://") && u.ends_with("a/plugin.ini")), "{i}"); }
        assert_eq!(urls(3, "", "v1", "p")[0], format!("https://gh-proxy.com/https://raw.githubusercontent.com/{REPO}/v1/p"));
        assert_eq!(urls(5, "https://x.example.org", "v1", "p")[0], format!("https://x.example.org/https://raw.githubusercontent.com/{REPO}/v1/p"));
    }

    #[test]
    fn languages() {
        let s = &format!("ref=v\n[a]\nauthor=示例团队\nauthor.en=Example Team\nname=待办\nname.en=To-do\nname.fr=x\ndesc=记事\nabout=详细第一段\nabout=详细第二段\nabout.en=Detail one\nnote=仅存本机\nnews=修复闪退\nnews.en=Fixed crash\ntag=效率\nfile=plugin.ini|{}|5\n", "0".repeat(64));
        let zh = parse_in("zh", s).unwrap().list.remove(0);
        let en = parse_in("en", s).unwrap().list.remove(0);
        let fr = parse_in("fr", s).unwrap().list.remove(0);
        assert_eq!((fr.name.as_str(), fr.by.as_str(), &fr.about), ("x", "Example Team", &en.about));
        assert_eq!(parse_in("zh-TW", s).unwrap().list[0].name, zh.name);
        assert_eq!((zh.name.as_str(), zh.desc.as_str(), zh.kind.as_str()), ("待办", "记事", "效率"));
        assert_eq!((en.name.as_str(), en.desc.as_str(), en.kind.as_str()), ("To-do", "记事", "效率"));
        assert_eq!(zh.about, vec!["详细第一段", "详细第二段"]);
        assert_eq!(en.about, vec!["Detail one"]);
        assert_eq!(en.notes, vec!["仅存本机"]);
        assert_eq!((&zh.news, &en.news), (&vec!["修复闪退".to_string()], &vec!["Fixed crash".to_string()]));
        let shop = Shop::default();
        assert!(shop.fits(&zh, "", "第二段"));
        assert!(shop.fits(&zh, "", "仅存本机"));
        assert!(!shop.fits(&zh, "", "不存在词"));
        // 旧清单 desc 同样过滤控制字符并限制到 400 字，防止异常超长描述阻塞 UI 排版
        let long_desc = format!("甲\x07{}", "测".repeat(450));
        let capped = parse_in("zh", &s.replace("desc=记事", &format!("desc={long_desc}"))).unwrap().list.remove(0);
        assert_eq!(capped.desc.chars().count(), 400);
        assert!(!capped.desc.chars().any(char::is_control));
        // relocalize 代次与目录身份守卫：过期语言/新目录并发写入均被拒绝，命中时仅原地刷新文案并保留状态字段
        let mut s_box = Shop::default();
        let mut e_zh = zh.clone();
        e_zh.have = Have::Same;
        s_box.list = Arc::new(vec![e_zh]);
        s_box.banned = Arc::new(vec![("rev".into(), "why".into())]);
        s_box.look = true;
        s_box.ask = "a sha []".into();
        s_box.doc_id = "s:2:deadbeef".into();
        let (lt, ct) = (AtomicU64::new(3), AtomicU64::new(5));
        assert!(!apply_relocalize_in(&mut s_box, (&lt, 2, &ct, 5), "s:2:deadbeef", vec![], std::slice::from_ref(&en)));
        assert!(!apply_relocalize_in(&mut s_box, (&lt, 3, &ct, 4), "s:2:deadbeef", vec![], std::slice::from_ref(&en)));
        assert!(!apply_relocalize_in(&mut s_box, (&lt, 3, &ct, 5), "s:1:old", vec![], std::slice::from_ref(&en)));
        assert_eq!(s_box.list[0].name, "待办");
        assert!(apply_relocalize_in(&mut s_box, (&lt, 3, &ct, 5), "s:2:deadbeef", vec![Kind::new("效率", "Work")], std::slice::from_ref(&en)));
        assert_eq!(s_box.list[0].name, "To-do");
        assert_eq!(s_box.list[0].by, "Example Team");
        assert_eq!(s_box.list[0].about, vec!["Detail one"]);
        assert_eq!(s_box.list[0].news, vec!["Fixed crash"]);
        assert_eq!(s_box.list[0].have, Have::Same);
        assert_eq!(s_box.banned.as_slice(), &[("rev".to_string(), "why".to_string())]);
        assert!(s_box.look && s_box.ask == "a sha []");
        // 没见过的分类照原样留着，没写的归到「其他」
        let k = |t: &str| parse(&s.replace("tag=效率", t)).unwrap().list.remove(0).kind;
        assert_eq!((k("tag=主题"), k("tag=没有"), k("tag=")), ("主题".into(), "没有".into(), "其他".into()));
    }
}
