//! 插件商店。
//!
//! 插件在单独的仓库里，合并后自动生成清单 index.txt，记着提交号和每个文件的 SHA-256。
//! 清单只从 GitHub 或 jsDelivr 取；文件可以走任意加速源，但校验值对不上就丢弃，所以加速源不需要被信任。
use std::borrow::Cow;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// 设置窗口里这一页的标识；下载源的选择也以它为名存在配置里
pub const PAGE: &str = ":store";
/// 下载源：自动、GitHub、jsDelivr、加速 1、加速 2、自定义
pub const SOURCES: [&str; 6] = ["source.auto", "GitHub", "jsDelivr", "source.mirror1", "source.mirror2", "source.custom"];
const REPO: &str = "perfree/deskglaze-plugins";
pub const HOME: &str = "https://github.com/perfree/deskglaze-plugins";
const FAST: [&str; 2] = ["https://gh-proxy.com/", "https://ghproxy.net/"];
/// 有哪些分类由清单决定（开头的 tag= 行，以及插件自己写的）。这里只是旧清单、离线时的先后和译名，新增分类不用改
const NAMES: [&str; 7] = ["store.kind.system", "store.kind.music", "store.kind.time", "store.kind.work", "store.kind.life", "store.kind.theme", "store.kind.other"];
const KINDS: [&str; 7] = ["系统", "音乐", "时间", "效率", "生活", "主题", "其他"];
/// 没写分类的归到这里，始终排在最后
const OTHER: &str = "其他";
/// 筛选条里不是分类的那一项：商店里是已安装，插件页是已启用
pub const HAVE: &str = ":have";
/// 插件写的分类；没写的是「其他」
pub fn kind(s: &str) -> String {
    let s: String = s.trim().trim_start_matches(':').chars().filter(|c| !c.is_control()).take(12).collect();
    if s.is_empty() { OTHER.into() } else { s }
}
/// 清单开头列出的一个分类：插件里写的名字，以及各语言的译名（语言, 名称）
#[derive(Clone, Debug, PartialEq)]
pub struct Kind { key: String, names: Vec<(String, String)> }
/// 单个文件最大多少。插件仓库只收到 1 MB：0.2.2 及更早的版本遇到更大的，整个商店都打不开
const BIG: usize = 4 << 20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Have { No, Same, Differs }
#[derive(Clone, Debug, PartialEq)]
pub struct File { pub name: String, pub sha: String, pub size: usize }
#[derive(Clone, Debug, PartialEq)]
pub struct Entry { pub id: String, pub name: String, pub desc: String, pub by: String, /** 分类，照清单里写的 */ pub kind: String, pub run: bool, pub version: String, /** 至少需要的能力版本 */ pub api: u32, /** 声明的权限 */ pub perms: Vec<String>, pub files: Vec<File>, pub icon: Option<File>, pub preview: Option<File>, pub have: Have }
#[derive(Default)]
pub struct Shop { pub list: Vec<Entry>, pub loading: bool, pub err: String, pub late: bool, /** 已经下载好的图片（校验值） */ pub pics: Vec<String>, fail: Vec<PicFailure>, pub busy: Option<String>, tag: String, kinds: Vec<Kind>, /** 清单开头 top= 指定的推荐插件 */ pub top: String, when: Option<Instant> }
pub static SHOP: Mutex<Shop> = Mutex::new(Shop { list: vec![], loading: false, err: String::new(), late: false, pics: vec![], fail: vec![], busy: None, tag: String::new(), kinds: vec![], top: String::new(), when: None });

fn old_dir() -> PathBuf { crate::config::dir().join("plugins-old") }
fn pic_dir() -> PathBuf { crate::config::dir().join("store-cache") }
/// 图片在本地的缓存文件，以校验值命名
pub fn pic(f: &File) -> PathBuf { pic_dir().join(format!("{}{}", f.sha, &f.name[f.name.len() - 4..])) }
fn tmp_dir() -> PathBuf { crate::config::dir().join("plugins-tmp") }
/// 文件夹名、文件名都只允许这些字符：既不会跑出插件目录，也不会影响命令行
fn plain(s: &str) -> bool { !s.is_empty() && s.len() <= 64 && !s.starts_with('.') && !s.ends_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) }

impl Entry {
    /// 这个程序太旧，装了也用不了
    pub fn too_new(&self) -> bool { crate::plugin::above(self.api) }
}
impl Shop {
    /// 分类显示的名称：清单里的译名，其次是程序自带的，都没有就照原样
    pub fn label(&self, key: &str) -> String { self.label_in(crate::lang::code(), key) }
    fn label_in(&self, code: &str, key: &str) -> String {
        if let Some(n) = self.kinds.iter().find(|k| k.key == key).and_then(|k| k.names.iter().find(|n| n.0 == code)) { return n.1.clone(); }
        KINDS.iter().position(|k| *k == key).map_or(key, |i| crate::lang::tr(NAMES[i])).into()
    }
    /// 所有分类 (分类, 显示的名称, 几个插件)。先照清单的顺序，再是自带的，最后是只有插件写了的；「其他」总在末尾
    pub fn kinds(&self, used: &[&str]) -> Vec<(String, String, usize)> {
        let mut v: Vec<&str> = vec![];
        for k in self.kinds.iter().map(|k| k.key.as_str()).chain(KINDS).chain(used.iter().copied()).filter(|k| *k != OTHER) { if !v.contains(&k) { v.push(k); } }
        v.push(OTHER);
        v.into_iter().map(|k| (k.into(), self.label(k), used.iter().filter(|u| **u == k).count())).collect()
    }
    /// 名称、说明、作者、分类里包含每一个搜索词；pick：空是全部，HAVE 是已安装，其他是分类
    pub fn fits(&self, e: &Entry, pick: &str, find: &str) -> bool {
        let all = format!("{} {} {} {} {} {}", e.name, e.desc, e.by, e.id, e.kind, self.label(&e.kind)).to_lowercase();
        (match pick { "" => true, HAVE => e.have != Have::No, k => e.kind == k }) && find.to_lowercase().split_whitespace().all(|w| all.contains(w))
    }
}

struct Index { tag: String, time: u64, top: String, kinds: Vec<Kind>, list: Vec<Entry> }
fn parse(s: &str) -> Option<Index> { parse_in(crate::lang::code(), s) }
fn parse_in(code: &str, s: &str) -> Option<Index> {
    let (mut tag, mut time, mut top, mut kinds, mut v) = (String::new(), 0, String::new(), Vec::<Kind>::new(), Vec::<Entry>::new());
    for l in s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(id) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            if !plain(id) { return None; }
            v.push(Entry { id: id.into(), name: id.into(), desc: String::new(), by: String::new(), kind: OTHER.into(), run: false, version: String::new(), api: 0, perms: vec![], files: vec![], icon: None, preview: None, have: Have::No });
            continue;
        }
        let (k, x) = l.split_once('=')?;
        // 开头的 tag= 列出有哪些分类，跟着的 tag.en= 是它的译名；以前的版本会跳过
        if v.is_empty() {
            if k == "tag" && kinds.len() < 32 { kinds.push(Kind { key: kind(x), names: vec![] }); }
            if let (Some(c), Some(k)) = (k.strip_prefix("tag."), kinds.last_mut()) { k.names.push((c.into(), x.trim().chars().take(24).collect())); }
        }
        // name.en= 这样的行只在对应语言下使用；清单里排在原文后面，直接盖掉
        let k = match k.split_once('.') { Some((k, c)) if c == code => k, Some(_) => continue, None => k };
        match (k, v.last_mut()) {
            ("ref", None) => tag = x.into(),
            ("time", None) => time = x.parse().ok()?,
            ("top", None) => top = x.into(),
            ("author", Some(e)) => e.by = x.chars().take(24).collect(),
            ("name", Some(e)) => e.name = x.chars().take(24).collect(),
            ("desc", Some(e)) => e.desc = x.into(),
            ("tag", Some(e)) => e.kind = kind(x),
            ("run", Some(e)) => e.run = x == "1",
            ("version", Some(e)) => e.version = crate::plugin::ver(x),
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
    // 文件太大的只跳过那一个插件，图片太大就不显示，其他的照常
    let fits = |f: &File| f.size <= BIG;
    v.retain(|e| e.files.iter().all(fits));
    for e in &mut v { e.icon = e.icon.take().filter(fits); e.preview = e.preview.take().filter(fits); }
    Some(Index { tag, time, top, kinds, list: v })
}

pub fn sha(b: &[u8]) -> String {
    use windows::Win32::Security::Cryptography::*;
    let mut o = [0u8; 32];
    if unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, b, &mut o) }.is_err() { return String::new(); }
    o.iter().map(|b| format!("{b:02x}")).collect()
}

/// 已装的与清单是否一致
fn check(e: &Entry) -> Have {
    let d = crate::plugin::user_dir().join(&e.id);
    if !d.join("plugin.ini").is_file() { return Have::No; }
    if e.files.iter().all(|f| std::fs::read(d.join(&f.name)).is_ok_and(|b| sha(&b) == f.sha)) { Have::Same } else { Have::Differs }
}
/// 本地插件有变化后重新核对
pub fn scan() { for e in &mut SHOP.lock().unwrap().list { e.have = check(e); } }

/// 自己填的加速地址：必须是 https，不含会影响命令行的字符
fn custom(s: &str) -> Option<String> {
    let s = s.trim();
    let ok = s.len() > 12 && s.starts_with("https://") && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, ':' | '/' | '.' | '-' | '_'));
    ok.then(|| format!("{}/", s.trim_end_matches('/')))
}
fn raw(tag: &str, p: &str) -> String { format!("https://raw.githubusercontent.com/{REPO}/{tag}/{p}") }
fn cdn(tag: &str, p: &str) -> String { format!("https://cdn.jsdelivr.net/gh/{REPO}@{tag}/{p}") }
/// 依次尝试的地址：选中的在最前，不通时退回官方源；「自动」最后才用加速站
fn urls(src: usize, own: &str, tag: &str, p: &str) -> Vec<String> {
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
// 只给更新和商店的 curl 指定代理，不修改进程环境或插件的网络请求。
#[derive(Clone, PartialEq)]
enum Proxy { Environment, System, Direct, Custom(String) }
static PROXY: Mutex<(Proxy, u64)> = Mutex::new((Proxy::System, 0));

pub(crate) fn configure_proxy(cfg: &crate::config::Config) {
    let next = match cfg.val(PAGE, "proxy") {
        Some("1") => Proxy::Direct,
        Some("2") => Proxy::Custom(cfg.val(PAGE, "proxy_url").unwrap_or_default().trim().into()),
        // 所有下载都使用 HTTPS。已有代理时让 curl 自己解释地址、凭据和 NO_PROXY。
        _ if ["HTTPS_PROXY", "ALL_PROXY"].iter().any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty())) => Proxy::Environment,
        _ => Proxy::System,
    };
    let mut p = PROXY.lock().unwrap();
    if p.0 != next { *p = (next, p.1.wrapping_add(1)); }
}

// 地址要拼进命令行，拒绝凭据、路径、引号和其他额外参数。
pub(crate) fn valid_proxy(url: &str) -> bool {
    let Some(addr) = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")) else { return false };
    let Some((host, port)) = addr.trim_end_matches('/').rsplit_once(':') else { return false };
    port.parse::<u16>().is_ok_and(|p| p != 0) && !host.is_empty() &&
        (host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) ||
        host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).is_some_and(|h| h.parse::<std::net::Ipv6Addr>().is_ok()))
}

fn ascii_host(host: &str) -> Option<String> {
    if host.is_ascii() { return Some(host.into()); }
    let wide: Vec<_> = host.encode_utf16().collect();
    let mut buf = [0u16; 256];
    let n = unsafe { windows::Win32::Globalization::IdnToAscii(0, &wide, Some(&mut buf)) };
    if n == 0 { return None; }
    String::from_utf16(&buf[..n as usize]).ok()
}

// Windows 根据目标 URL 处理 PAC 和绕过规则。仅在下载线程等待，不阻塞界面。
fn system_proxy(url: &str, deadline: Instant) -> windows::core::Result<Option<String>> {
    use windows::{Foundation::Uri, Networking::Connectivity::NetworkInformation};
    let until = deadline.min(Instant::now() + Duration::from_secs(4));
    let uri = Uri::CreateUri(&url.into())?;
    let op = NetworkInformation::GetProxyConfigurationAsync(&uri)?;
    let (tx, rx) = std::sync::mpsc::channel();
    op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = tx.send(());
        Ok(())
    }))?;
    if rx.recv_timeout(until.saturating_duration_since(Instant::now())).is_err() {
        let _ = op.Cancel();
        return Err(windows::core::Error::from_hresult(ERROR_TIMEOUT.to_hresult()));
    }
    let config = op.GetResults()?;
    for proxy in config.ProxyUris()? {
        let Some(host) = ascii_host(&proxy.Host()?.to_string()) else { continue };
        let addr = format!("{}://{host}:{}", proxy.SchemeName()?, proxy.Port()?);
        if valid_proxy(&addr) { return Ok(Some(addr)); }
    }
    if config.CanConnectDirectly()? { Ok(None) } else { Err(windows::core::Error::from_hresult(ERROR_INVALID_DATA.to_hresult())) }
}

impl Proxy {
    fn args(&self, url: &str, deadline: Instant) -> Option<Cow<'static, str>> {
        if Instant::now() >= deadline { return None; }
        let via = |addr: &str| Cow::Owned(format!(" --noproxy \"\" --proxy \"{addr}\""));
        match self {
            Self::Environment => Some(Cow::Borrowed("")),
            Self::Direct => Some(Cow::Borrowed(" --noproxy *")),
            Self::Custom(addr) => valid_proxy(addr).then(|| via(addr)),
            Self::System => match system_proxy(url, deadline).ok()? {
                Some(addr) => Some(via(&addr)),
                None => Some(Cow::Borrowed("")),
            },
        }
    }
}

// 版本元数据只信任 GitHub API 本身。其他下载可以跳转，但每一跳都重新匹配 PAC。
fn redirect(from: &str, to: &str) -> bool {
    to.starts_with("https://") && to.len() <= 8192 && !to.contains(['"', '\\', '{', '}']) &&
        !to.chars().any(|c| c.is_control() || c.is_whitespace()) &&
        (!from.starts_with("https://api.github.com/") || to.starts_with("https://api.github.com/"))
}

struct Transfer<'a> { target: Option<Cow<'a, str>>, out: &'a str, ok: bool }
impl<'a> Transfer<'a> {
    fn new(url: impl Into<Cow<'a, str>>, out: &'a str) -> Self {
        Self { target: Some(url.into()), out, ok: false }
    }
}

// 并发下载的完成顺序不固定，按 -w 中的序号匹配结果，只重发需要跳转的项。
fn finish_transfers(files: &mut [Transfer], status: &str) {
    for (i, f) in files.iter_mut().enumerate() {
        let Some(url) = f.target.take() else { continue };
        let Some((_, result)) = status.lines().filter_map(|l| l.split_once(' ')).find(|(id, _)| id.parse::<usize>() == Ok(i)) else { continue };
        let Some(result) = result.strip_prefix("0 ") else { continue };
        match result.trim().split_once(' ') {
            Some(("301" | "302" | "303" | "307" | "308", next)) if redirect(&url, next) => f.target = Some(next.to_owned().into()),
            _ => f.ok = result.trim() == "200",
        }
    }
}

// 并行 curl 的总退出码可能只反映其中一张图。只接收各自传输成功的状态行，
// 已下载的图片仍由 pics 逐个核对大小和 SHA-256。单文件沿用原来的非零退出处理。
fn run_transfers(files: &mut [Transfer], cmd: &str, dir: &Path, secs: u32) -> bool {
    let Ok((code, status)) = crate::plugin::exec_output(cmd, dir, secs, 96, &[]) else { return false };
    if files.len() == 1 && code != 0 { return false; }
    finish_transfers(files, &status);
    files.iter().any(|f| f.target.is_some())
}

fn download(proxy: &Proxy, dir: &Path, files: &mut [Transfer], max: usize, secs: u32, kind: &str) {
    let deadline = Instant::now() + Duration::from_secs(secs.into());
    for _ in 0..=8 {
        let mut cmd = String::from("curl.exe -q");
        if files.len() > 1 { cmd.push_str(" -Z --parallel-max 6"); }
        let exit = if files.len() > 1 { "%{exitcode}" } else { "0" };
        let mut first = true;
        for (i, f) in files.iter_mut().enumerate() {
            let Some(url) = f.target.as_deref() else { continue };
            let Some(route) = proxy.args(url, deadline) else { f.target = None; continue };
            // --next 隔开每张图的代理、输出文件和超时设置，共用同一个 curl 进程。
            if !first { cmd.push_str(" --next"); }
            first = false;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.as_millis() == 0 { return; }
            let _ = write!(cmd, " -gsf{route} --proto =https --connect-timeout 4 --max-time {}.{:03} --speed-limit 4096 --speed-time 12 --max-filesize {max} -H \"Accept: {kind}\" -o {} -w \"{i} {exit} %{{http_code}} %{{redirect_url}}\\n\" \"{url}\"", left.as_secs(), left.subsec_millis(), f.out);
        }
        if first { return; }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() { return; }
        if !run_transfers(files, &cmd, dir, left.as_millis().div_ceil(1000) as u32) { return; }
    }
}

/// 返回内容和它来自第几个地址
fn fetch(v: &[String], dir: &Path, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> { load(v, dir, 0, good) }
/// size 是文件多大：大的多给些时间，按每秒 32 KB 算；连不上、卡住不动的仍然很快换下一个地址
fn load(v: &[String], dir: &Path, size: usize, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> { grab(v, dir, BIG, 7 + (size >> 15) as u32, "application/vnd.github.raw", good) }
/// max 是大小上限，secs 是每个地址最多用的秒数，kind 是想要的内容类型
pub fn grab(v: &[String], dir: &Path, max: usize, secs: u32, kind: &str, good: impl Fn(&[u8]) -> bool) -> Result<(Vec<u8>, usize), String> {
    let proxy = PROXY.lock().unwrap().0.clone();
    if matches!(&proxy, Proxy::Custom(addr) if !valid_proxy(addr)) { return Err(t!("set.proxy.invalid").into()); }
    let mut bad = false;
    for (i, u) in v.iter().enumerate() {
        // 自检：模拟连不上某些地址
        #[cfg(feature = "shot")]
        if std::env::var("DESKGLAZE_BLOCK").is_ok_and(|b| u.contains(&b)) { continue; }
        let _ = std::fs::remove_file(dir.join("download"));
        let mut file = Transfer::new(u.as_str(), "download");
        download(&proxy, dir, std::slice::from_mut(&mut file), max, secs, kind);
        if !file.ok { continue; }
        match std::fs::read(dir.join("download")) { Ok(b) if good(&b) => { let _ = std::fs::remove_file(dir.join("download")); return Ok((b, i)); } _ => bad = true }
    }
    Err(if bad { t!("store.err.sha") } else { t!("store.err.net") }.into())
}

fn tell(ui: isize, what: usize) { unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(what), LPARAM(0)); } }
fn go(ui: isize, f: impl FnOnce() + Send + 'static) -> bool { std::thread::Builder::new().stack_size(256 * 1024).spawn(move || { f(); tell(ui, crate::NOTE_STORE); }).is_ok() }

/// 图片没下载到，隔多久再试：网络只是断了一下的，不用等到重新打开
const AGAIN: Duration = Duration::from_secs(20);
// 按任务开始时的代理配置记失败，换代理前发出的请求即使晚到也不会阻挡新请求。
struct PicFailure { generation: u64, src: usize, sha: String, at: Instant }
impl PicFailure {
    fn blocks(&self, generation: u64, src: usize, sha: &str) -> bool {
        self.generation == generation && self.src == src && self.sha == sha && self.at.elapsed() < AGAIN
    }
}
/// 一张要显示的图片
struct Want { id: String, file: File, tag: String, src: usize, own: String }
/// 等着下载的和正在下载的
struct Line { q: Vec<Want>, now: Vec<String>, running: usize }
static LINE: Mutex<Line> = Mutex::new(Line { q: vec![], now: vec![], running: 0 });

/// 卡片滚动到眼前才调用：排队下载图片。返回是否还在加载（false 表示没有下载到）
pub fn want(s: &Shop, ui: isize, id: &str, f: &File, src: usize, own: &str) -> bool {
    if !s.fail.is_empty() {
        let generation = PROXY.lock().unwrap().1;
        if s.fail.iter().any(|x| x.blocks(generation, src, &f.sha)) { return false; }
    }
    let mut l = LINE.lock().unwrap();
    if l.now.contains(&f.sha) || l.q.iter().any(|w| w.file.sha == f.sha) { return true; }
    l.q.push(Want { id: id.into(), file: f.clone(), tag: s.tag.clone(), src, own: own.into() });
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
            pics(&part);
            LINE.lock().unwrap().now.retain(|s| !part.iter().any(|w| w.file.sha == *s));
            tell(ui, crate::NOTE_PICS);
        }).is_ok();
        if ok { l.running += 1; }
    }
    true
}
/// 一个 curl 并行下载几张图片，核对后才放进缓存
fn pics(part: &[Want]) {
    let d = pic_dir();
    let _ = std::fs::create_dir_all(&d);
    let (proxy, generation) = PROXY.lock().unwrap().clone();
    let mut left: Vec<_> = part.iter().filter_map(|w| {
        if std::fs::read(pic(&w.file)).is_ok_and(|b| sha(&b) == w.file.sha) {
            SHOP.lock().unwrap().pics.push(w.file.sha.clone());
            return None;
        }
        let path = format!("plugins/{}/{}", w.id, w.file.name);
        Some((w, urls(w.src, &w.own, &w.tag, &path).into_iter(), format!("{}.part", w.file.sha)))
    }).collect();
    while !left.is_empty() {
        let mut batch: Vec<_> = left.iter_mut().filter_map(|(_, urls, out)| {
            #[cfg(feature = "shot")]
            let mut urls = urls.filter(|u| !std::env::var("DESKGLAZE_BLOCK").is_ok_and(|b| u.contains(&b)));
            urls.next().map(|u| Transfer::new(u, out))
        }).collect();
        if batch.is_empty() { break; }
        download(&proxy, &d, &mut batch, BIG, 12, "*/*");
        // 某一路失败时 curl 整体也可能报错，仍逐个验收已完成的图片。
        left.retain(|(w, _, out)| {
            let f = &w.file;
            let tmp = d.join(out);
            if std::fs::read(&tmp).is_ok_and(|b| b.len() == f.size && sha(&b) == f.sha) && std::fs::rename(&tmp, pic(f)).is_ok() {
                SHOP.lock().unwrap().pics.push(f.sha.clone());
                return false;
            }
            let _ = std::fs::remove_file(&tmp);
            true
        });
    }
    let mut s = SHOP.lock().unwrap();
    s.fail.retain(|x| x.at.elapsed() < AGAIN);
    s.fail.extend(left.into_iter().map(|(w, _, _)| PicFailure { generation, src: w.src, sha: w.file.sha.clone(), at: Instant::now() }));
}
/// 删掉清单里已经没有的图片
fn tidy(list: &[Entry]) {
    let keep: Vec<PathBuf> = list.iter().flat_map(|e| [&e.icon, &e.preview]).flatten().map(pic).collect();
    for f in std::fs::read_dir(pic_dir()).into_iter().flatten().flatten() { if f.file_name() != INDEX && !f.path().extension().is_some_and(|e| e == "part") && !keep.contains(&f.path()) { let _ = std::fs::remove_file(f.path()); } }
}

const INDEX: &str = "index.txt";
fn show(x: &Index) {
    let mut s = SHOP.lock().unwrap();
    (s.tag, s.top, s.kinds, s.list) = (x.tag.clone(), x.top.clone(), x.kinds.clone(), x.list.clone());
    for e in &mut s.list { e.have = check(e); }
}
/// 插件页也要用分类和还有几个没装：商店还没打开过时，先用上次存下的清单，不联网
pub fn warm() {
    if !SHOP.lock().unwrap().list.is_empty() { return scan(); }
    if let Some(x) = std::fs::read_to_string(pic_dir().join(INDEX)).ok().and_then(|t| parse(&t)) { show(&x); }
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

/// 取清单；一分钟内取过就不再取
pub fn refresh(ui: isize, force: bool) {
    {
        let mut s = SHOP.lock().unwrap();
        if s.loading || s.busy.is_some() || !force && s.when.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) { return; }
        (s.loading, s.err) = (true, String::new());
        s.fail.clear();
    }
    let ok = go(ui, move || {
        // 先显示上次的，再去取新的
        let kept = std::fs::read_to_string(pic_dir().join(INDEX)).ok().and_then(|t| parse(&t));
        if let Some(k) = &kept { show(k); tell(ui, crate::NOTE_STORE); }
        let new = latest();
        let (net, late) = match &new { Some((_, late)) => (true, *late), None => (false, false) };
        // 取到的可能是旧缓存：只有更新的才换上
        let best = match (new.and_then(|(t, _)| Some((parse(&t)?, t))), kept) {
            (Some((n, _)), Some(k)) if n.time < k.time => Some(k),
            (Some((n, t)), _) => { let _ = std::fs::create_dir_all(pic_dir()); let _ = std::fs::write(pic_dir().join(INDEX), t); Some(n) }
            (None, k) => k,
        };
        if let Some(x) = &best { show(x); }
        {
            let mut s = SHOP.lock().unwrap();
            (s.loading, s.late) = (false, late);
            if net { s.when = Some(Instant::now()); } else { s.err = if best.is_some() { t!("store.err.old") } else { t!("store.err.list") }.into(); }
        }
        if let Some(x) = best.filter(|_| net) { tidy(&x.list); }
    });
    if !ok { SHOP.lock().unwrap().loading = false; }
}

/// 安装或更新一个插件。src 是下载源序号，own 是自定义加速地址
pub fn install(ui: isize, id: &str, src: usize, own: &str) {
    let (e, tag) = {
        let mut s = SHOP.lock().unwrap();
        if s.busy.is_some() { return; }
        let Some(e) = s.list.iter().find(|e| e.id == id && !e.too_new()).cloned() else { return };
        (s.busy, s.err) = (Some(id.into()), String::new());
        (e, s.tag.clone())
    };
    let own = own.to_string();
    let ok = go(ui, move || {
        let r = put(&e, |f| load(&urls(src, &own, &tag, &format!("plugins/{}/{}", e.id, f.name)), &tmp_dir(), f.size, |b| b.len() == f.size && sha(b) == f.sha).map(|x| x.0));
        let mut s = SHOP.lock().unwrap();
        s.busy = None;
        if let Err(x) = r { s.err = t!("store.err.install", e.name, x); }
        let h = check(&e);
        if let Some(x) = s.list.iter_mut().find(|x| x.id == e.id) { x.have = h; }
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
    Ok(to)
}
pub fn remove(id: &str) -> bool { !id.is_empty() && !id.contains(['/', '\\', ':']) && id != ".." && id != "." && aside(id).is_ok() }

#[cfg(test)]
mod tests {
    use super::*;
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
        let s = Shop { kinds: x.kinds, ..Default::default() };
        let used: Vec<&str> = x.list.iter().map(|e| e.kind.as_str()).collect();
        let v = s.kinds(&used);
        assert_eq!(v.iter().map(|k| k.0.as_str()).collect::<Vec<_>>(), ["游戏", "系统", "音乐", "时间", "效率", "生活", "主题", "新的", "其他"]);
        assert_eq!(v.iter().filter(|k| k.2 > 0).map(|k| (k.0.as_str(), k.2)).collect::<Vec<_>>(), [("游戏", 1), ("新的", 1), ("其他", 1)]);
        assert_eq!((s.label_in("en", "游戏"), s.label_in("en", "系统"), s.label_in("zh", "游戏"), s.label_in("en", "新的")), ("Games".into(), "PC".into(), "游戏".into(), "新的".into()));
        // 旧清单没有列：用自带的先后，插件写的新分类照样有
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
        let v = parse(&format!("ref=v\n[a]\nfile=plugin.ini|{h}|5\nfile=b.png|{h}|3000000\n[b]\nfile=plugin.ini|{h}|5\nfile=b.png|{h}|99000000\n[c]\nicon=icon.png|{h}|99000000\nfile=plugin.ini|{h}|5\n")).unwrap().list;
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
    fn picture_retry_after_proxy_change() {
        let failed = PicFailure { generation: 1, src: 3, sha: "icon".into(), at: Instant::now() };
        assert!(failed.blocks(1, 3, "icon"));
        assert!(!failed.blocks(2, 3, "icon"));
        assert!(!failed.blocks(1, 4, "icon"));
        assert!(!failed.blocks(1, 3, "preview"));
    }
    #[test]
    fn parallel_redirect_keeps_completed_picture() {
        let mut batch = [Transfer::new("https://example.org/a", "a.part"), Transfer::new("https://example.org/b", "b.part")];
        finish_transfers(&mut batch, "1 0 302 https://cdn.example.org/b\r\n0 0 200 \r\n");
        assert!(batch[0].ok && batch[0].target.is_none());
        assert_eq!(batch[1].target.as_deref(), Some("https://cdn.example.org/b"));
        finish_transfers(&mut batch, "1 0 301 http://example.org/b\n");
        assert!(batch[0].ok && !batch[1].ok && batch[1].target.is_none());
    }
    #[test]
    fn failed_picture_does_not_discard_sibling_redirect() {
        // 复现 curl -Z：同批一项连接失败，进程返回 7，另一项已经收到了合法的跳转。
        let mut batch = [Transfer::new("https://example.org/a", "a.part"), Transfer::new("https://example.org/b", "b.part")];
        let cmd = "cmd /d /c \"echo 1 7 000&echo 0 0 302 https://cdn.example.org/a&exit /b 7\"";
        assert!(run_transfers(&mut batch, cmd, &std::env::temp_dir(), 10));
        assert_eq!(batch[0].target.as_deref(), Some("https://cdn.example.org/a"));
        assert!(batch[1].target.is_none() && !batch[1].ok);
        finish_transfers(&mut batch, "0 0 200\n");
        assert!(batch[0].ok && !batch[1].ok);
    }
    #[test]
    fn download_redirect() {
        let api = "https://api.github.com/repos/perfree/deskglaze/releases/latest";
        assert!(!redirect(api, "https://api.github.com.example/metadata"));
        assert!(redirect(api, "https://api.github.com/repositories/1/releases/latest"));
        assert!(redirect("https://github.com/asset", "https://release-assets.githubusercontent.com/file?x=1&y=2"));
        assert!(!redirect("https://github.com/asset", "http://example.com/file"));
        assert!(!redirect("https://github.com/asset", "https://example.com/\" -k"));
    }
    #[test]
    fn download_proxy() {
        assert_eq!(ascii_host("中国.example").as_deref(), Some("xn--fiqs8s.example"));
        let url = "https://example.org/index.txt";
        let until = Instant::now() + Duration::from_secs(4);
        assert_eq!(Proxy::Environment.args(url, until).unwrap(), "");
        assert_eq!(Proxy::Direct.args(url, until).unwrap(), " --noproxy *");
        assert!(Proxy::System.args(url, Instant::now()).is_none());
        for addr in ["http://localhost:3128", "https://10.1.2.3:8443", "http://[::1]:8080"] {
            assert_eq!(Proxy::Custom(addr.into()).args(url, until).unwrap(), format!(" --noproxy \"\" --proxy \"{addr}\""));
        }
        for addr in ["", "http://:80", "http://user:pass@localhost:80", "http://host:0", "http://host:65536", "http://host:80/path", "http://host:80\" -k \"x:80", "file:///a:80"] {
            assert!(Proxy::Custom(addr.into()).args(url, until).is_none());
        }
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
        let s = &format!("ref=v\n[a]\nname=待办\nname.en=To-do\nname.fr=x\ndesc=记事\ntag=效率\nfile=plugin.ini|{}|5\n", "0".repeat(64));
        let p = |c: &str| { let x = parse_in(c, s).unwrap().list.remove(0); (x.name, x.desc, x.kind) };
        assert_eq!((p("zh"), p("en")), (("待办".into(), "记事".into(), "效率".into()), ("To-do".into(), "记事".into(), "效率".into())));
        // 没见过的分类照原样留着，没写的归到「其他」
        let k = |t: &str| parse(&s.replace("tag=效率", t)).unwrap().list.remove(0).kind;
        assert_eq!((k("tag=主题"), k("tag=没有"), k("tag=")), ("主题".into(), "没有".into(), "其他".into()));
    }
}
