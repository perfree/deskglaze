//! 导出、导入全部设置，重装系统或换电脑时用。备份是一个普通的 zip：
//! config.ini、插件和插件的数据、图标文件夹、语言补充，以及设置里引用到的其他位置的图片。
//! 图标路径里的配置目录写成 HOME，导入时换成那台电脑上的位置。
use crate::config::{dir, Config};
use crate::update::{read_in, Packer};
use std::collections::HashSet;
use std::io::{Error, ErrorKind, Result as Io, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const HOME: &str = "%DESKGLAZE%";
/// 备份里的文件夹；其余的（缓存、日志、下载的临时文件）都能重新生成
const DIRS: [&str; 5] = ["plugins", "plugins-data", "icons", "images", "lang"];
/// 设置方案，见 Act::Slot
const SLOTS: [&str; 3] = ["slot1.ini", "slot2.ini", "slot3.ini"];
const MAX: usize = 512 << 20;
const COUNT: usize = 20000;
/// 备份文件本身最多多大：内容之外另留一点给 zip 的目录
pub const ZIP: usize = MAX + (16 << 20);
/// 没写完的备份，写完才改成正式的名字；存在插件文件夹里时不能把它自己也打进去
const PART: &str = "deskglaze-backup-";

/// 上次导出、导入的结果，显示在设置里
pub static LAST: Mutex<String> = Mutex::new(String::new());
/// PICKED 里用的键
pub const DONE: &str = "#backup-done";
pub const LOADED: &str = "#backup-loaded";

/// 边找边写的备份：还能放多少字节、多少个文件。一超就停，不会先把所有内容读进内存
struct Bag<W> { zip: Packer<W>, left: usize, room: usize, seen: HashSet<String> }
fn big() -> Error { Error::new(ErrorKind::FileTooLarge, t!("backup.err.big")) }
impl<W: Write> Bag<W> {
    fn read(&self, p: &Path) -> Io<Vec<u8>> {
        if self.room == 0 { return Err(big()); }
        read_in(p, self.left).map_err(|e| if e.kind() == ErrorKind::FileTooLarge { big() } else { e })
    }
    fn add(&mut self, n: String, b: &[u8]) -> Io<()> {
        (self.room, self.left) = self.room.checked_sub(1).zip(self.left.checked_sub(b.len())).ok_or_else(big)?;
        self.zip.add(&n, b)?;
        self.seen.insert(n);
        Ok(())
    }
}
/// 收集文件夹里的所有文件，不跟着链接走
fn walk(root: &Path, at: &str, out: &mut Bag<impl Write>) -> Io<()> {
    let d = match std::fs::read_dir(root.join(at)) { Ok(d) => d, Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()), Err(e) => return Err(e) };
    for f in d {
        let f = f?;
        let (name, t) = (f.file_name().to_string_lossy().into_owned(), f.file_type()?);
        let n = format!("{at}/{name}");
        if t.is_dir() { walk(root, &n, out)?; } else if t.is_file() && !(name.starts_with(PART) && name.ends_with(".part")) { let b = out.read(&f.path())?; out.add(n, &b)?; }
    }
    Ok(())
}

/// 图片路径 → 备份里的写法；配置目录以外的图片另外带上
fn port(p: &str, home: &Path, out: &mut Bag<impl Write>) -> Io<String> {
    if let Ok(r) = Path::new(p).strip_prefix(home) { return Ok(format!("{HOME}\\{}", r.to_string_lossy())); }
    let l = p.to_lowercase();
    if !(crate::tasks::is_image(p) || l.ends_with(".ico")) { return Ok(p.into()); }
    // 读不了的留着原来的路径；放不下的要说出来
    let b = match out.read(Path::new(p)) { Ok(b) => b, Err(e) if e.kind() == ErrorKind::FileTooLarge => return Err(e), Err(_) => return Ok(p.into()) };
    let n = format!("{:016x}.{}", { use std::hash::{Hash, Hasher}; let mut h = std::hash::DefaultHasher::new(); b.hash(&mut h); h.finish() }, l.rsplit('.').next().unwrap_or("png"));
    let name = format!("images/{n}");
    if !out.seen.contains(&name) { out.add(name, &b)?; }
    Ok(format!("{HOME}\\images\\{n}"))
}
/// 设置里引用的图片
fn paths(c: &mut Config) -> impl Iterator<Item = &mut String> {
    c.icons.iter_mut().map(|i| &mut i.1).chain(c.pins.iter_mut().map(|p| &mut p.icon)).filter(|p| !p.is_empty())
}

/// 一个文件一个文件地写到 to，内存里只有正在写的那个
fn pack<W: Write>(mut c: Config, home: &Path, to: W, max: usize, count: usize) -> Io<W> {
    let mut v = Bag { zip: Packer::new(to), left: max, room: count, seen: HashSet::new() };
    for d in DIRS { walk(home, d, &mut v)?; }
    for s in SLOTS { match v.read(&home.join(s)) { Ok(b) => v.add(s.into(), &b)?, Err(e) if e.kind() == ErrorKind::FileTooLarge => return Err(e), Err(_) => {} } }
    for p in paths(&mut c) { *p = port(p, home, &mut v)?; }
    // 设置里的图片路径上面才定下来，所以放在最后；读的时候按名字找，不看先后
    v.add("config.ini".into(), c.text().as_bytes())?;
    v.zip.end()
}
fn write_zip(c: Config, home: &Path, file: std::fs::File) -> Io<()> {
    let mut f = pack(c, home, std::io::BufWriter::with_capacity(256 * 1024, file), MAX, COUNT)?;
    f.flush()?;
    f.get_ref().sync_all()
}
/// 打包成文件。写完才换掉同名的旧备份，中途出错旧的还在
fn write(c: Config, home: &Path, to: &Path) -> Io<()> {
    let tmp = to.with_file_name(format!("{PART}{}.part", std::process::id()));
    let put = || {
        write_zip(c, home, std::fs::File::create(&tmp)?)?;
        std::fs::rename(&tmp, to)
    };
    let r = put();
    if r.is_err() { let _ = std::fs::remove_file(&tmp); }
    r
}

// ---------- 导入 ----------
//
// 先全部解到配置目录下的 import-tmp\new，一项不对就整个不要；都对了才一个个换上，换下来的留在 import-tmp\old。
// 中途失败立刻换回来；程序中途没了，old 还在，下次启动时换回来。都换完后 old 改名成 done，从这时起算导入成功。

const STAGE: &str = "import-tmp";
/// 上传时临时放备份的地方
const UPLOAD: &str = "webdav-upload.tmp";
/// 设置文件最多多大，它要整个读进来
const TEXT: usize = 16 << 20;
/// 同时只导入一份
static ONE: Mutex<()> = Mutex::new(());

fn linked(p: &Path) -> bool { use std::os::windows::fs::MetadataExt; std::fs::symlink_metadata(p).is_ok_and(|m| m.file_attributes() & 0x400 != 0) }
fn at(root: &Path, n: &str) -> PathBuf { root.join(n.replace('/', "\\")) }

/// 导入用的临时文件夹，用完就删。换到一半又换不回来的留着 old，下次启动再试
struct Stage(PathBuf);
impl Stage {
    fn new(home: &Path) -> Io<Stage> {
        settle(home)?;
        let p = home.join(STAGE);
        std::fs::create_dir_all(home)?;
        std::fs::create_dir(&p)?;
        Ok(Stage(p))
    }
}
impl Drop for Stage { fn drop(&mut self) { if !self.0.join("old").exists() { let _ = wipe(&self.0); } } }
/// 刚写好的文件可能正被杀毒软件看着，下载超时的话那边也可能刚要放手：多试几次
fn tries(f: impl Fn() -> Io<()>) -> Io<()> {
    for _ in 0..5 { if f().is_ok() { return Ok(()); } std::thread::sleep(std::time::Duration::from_millis(50)); }
    f()
}
fn wipe(p: &Path) -> Io<()> { tries(|| std::fs::remove_dir_all(p)) }
/// 收拾上次剩下的：换到一半的先换回来
fn settle(home: &Path) -> Io<()> {
    let s = home.join(STAGE);
    // 是链接的只去掉链接，不动它指着的地方
    if linked(&s) { return std::fs::remove_dir(&s); }
    if !s.exists() { return Ok(()); }
    fn all(d: &Path, at: &str, v: &mut Vec<String>) -> Io<()> {
        for f in std::fs::read_dir(d)? {
            let f = f?;
            let n = format!("{at}{}", f.file_name().to_string_lossy());
            if f.file_type()?.is_dir() { all(&f.path(), &format!("{n}/"), v)?; } else { v.push(n); }
        }
        Ok(())
    }
    let (old, mut v) = (s.join("old"), vec![]);
    if old.is_dir() { all(&old, "", &mut v)?; }
    for n in &v { back(home, &s, n)?; }
    if !v.is_empty() && !cfg!(test) { crate::config::log("上次导入没有做完，已经换回原来的"); }
    wipe(&s)
}
/// 启动时调用，要在读设置之前
pub fn recover(home: &Path) {
    let _ = std::fs::remove_file(home.join(UPLOAD));
    if let Err(e) = settle(home) { crate::config::log(&format!("上次导入剩下的没有收拾好: {e}")); }
}

/// 把备份解到 stage\new，返回 (设置, 其余文件的名字)。有不认识的文件、有一项坏了就整个不要
fn open(z: &Path, home: &Path, stage: &Path, max: usize, count: usize) -> Io<(Config, Vec<String>)> {
    let bad = || Error::from(ErrorKind::InvalidData);
    let mut f = std::fs::File::open(z)?;
    if f.metadata()?.len() > ZIP as u64 { return Err(big()); }
    let v = crate::update::list(&mut f, max, count).map_err(|e| if e.kind() == ErrorKind::FileTooLarge { big() } else { e })?;
    let mut seen = HashSet::new();
    for m in &v {
        let n = &m.name[..];
        if !(n == "config.ini" || SLOTS.contains(&n) || n.split_once('/').is_some_and(|(d, _)| DIRS.contains(&d))) { return Err(bad()); }
        // Windows 不分大小写，重名的会互相盖掉
        if !seen.insert(n.to_lowercase()) { return Err(bad()); }
    }
    if !seen.contains("config.ini") { return Err(bad()); }
    let new = stage.join("new");
    for m in &v {
        let p = at(&new, &m.name);
        if let Some(d) = p.parent() { std::fs::create_dir_all(d)?; }
        crate::update::extract(&mut f, m, std::fs::File::create_new(p)?)?;
    }
    let mut c = Config::parse(&String::from_utf8(read_in(&new.join("config.ini"), TEXT).map_err(|e| if e.kind() == ErrorKind::FileTooLarge { bad() } else { e })?).map_err(|_| bad())?);
    let h = home.to_string_lossy().into_owned();
    for p in paths(&mut c) { if let Some(r) = p.strip_prefix(HOME) { *p = format!("{h}{r}"); } }
    Ok((c, v.into_iter().map(|m| m.name).filter(|n| n != "config.ini").collect()))
}

/// 复制完整了才出现在 to，不会留下半个
fn snap(from: &Path, to: &Path, stage: &Path) -> Io<()> {
    let tmp = stage.join("tmp");
    std::fs::copy(from, &tmp)?;
    std::fs::rename(tmp, to)
}
/// 能不能改名、删除：别的程序开着文件又没许可时不行
fn free(p: &Path) -> bool { use std::os::windows::fs::OpenOptionsExt; std::fs::File::options().access_mode(0x1_0000).share_mode(7).open(p).is_ok() }
/// 换上一个文件。动它之前先记进 did（原来有没有），没记的就是没动
fn swap(home: &Path, stage: &Path, n: &str, did: &mut Vec<(String, bool)>, made: &mut Vec<PathBuf>) -> Io<()> {
    let (to, new, bak) = (at(home, n), at(&stage.join("new"), n), at(&stage.join("old"), n));
    if to.is_dir() { return Err(ErrorKind::IsADirectory.into()); }
    if let Some(d) = to.parent() {
        made.extend(d.ancestors().take_while(|d| !d.exists()).map(PathBuf::from));
        std::fs::create_dir_all(d)?;
    }
    // 主人自己放的链接照样留着，内容写到它指着的文件里
    let had = to.exists();
    let whole = !linked(&to) && (!had || free(&to));
    if had {
        if !whole { std::fs::File::options().write(true).open(&to)?; }
        if let Some(d) = bak.parent() { std::fs::create_dir_all(d)?; }
        // 多一个名字就行，不用复制；不支持的磁盘才复制
        if !whole || std::fs::hard_link(&to, &bak).is_err() { snap(&to, &bak, stage)?; }
    }
    did.push((n.into(), had));
    if whole {
        if std::fs::rename(&new, &to).is_ok() { return Ok(()); }
        // 插件文件夹其实在别的磁盘上：只能往里写。这会连着改到刚才多出来的名字，所以先真的复制一份
        if had { snap(&to, &bak, stage)?; }
    }
    std::fs::copy(&new, &to).map(|_| ())
}
/// 换回原来的
fn back(home: &Path, stage: &Path, n: &str) -> Io<()> {
    let (to, bak) = (at(home, n), at(&stage.join("old"), n));
    if let Some(d) = to.parent() { std::fs::create_dir_all(d)?; }
    if !linked(&to) && std::fs::rename(&bak, &to).is_ok() { return Ok(()); }
    // 两个名字可能还是同一个文件，不能直接对着抄
    let tmp = stage.join("tmp");
    std::fs::copy(&bak, &tmp)?;
    std::fs::copy(&tmp, &to)?;
    std::fs::remove_file(bak)
}
fn undo(home: &Path, stage: &Path, n: &str, had: bool) -> Io<()> {
    if had { return back(home, stage, n); }
    std::fs::remove_file(at(home, n)).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
}

/// 换上解好的文件。只覆盖备份里有的，多出来的不删
fn put(home: &Path, stage: &Path, c: &Config, v: &[String]) -> Io<()> {
    // 原来的设置留一份，导错了能换回去
    let old = home.join("config.ini");
    if old.is_file() { std::fs::copy(&old, home.join("config.before-import.ini"))?; }
    std::fs::write(stage.join("new\\config.ini"), c.text())?;
    std::fs::create_dir(stage.join("old"))?;
    let (mut did, mut made) = (vec![], vec![]);
    // 设置最后换
    let r = v.iter().map(|n| &n[..]).chain(["config.ini"]).try_for_each(|n| swap(home, stage, n, &mut did, &mut made))
        .and_then(|_| tries(|| std::fs::rename(stage.join("old"), stage.join("done"))));
    if r.is_err() {
        let mut ok = true;
        for (n, had) in did.iter().rev() { if let Err(e) = undo(home, stage, n, *had) { ok = false; crate::config::log(&format!("导入没成功，{n} 也没有换回来: {e}")); } }
        for d in made.iter().rev().chain(&made) { let _ = std::fs::remove_dir(d); }
        if ok { let _ = wipe(&stage.join("old")); }
    }
    r
}
/// get 给出备份文件在哪里，也可以现放一个到给它的文件夹里
fn import(home: &Path, get: impl FnOnce(&Path) -> Io<PathBuf>) -> Io<()> {
    let _one = ONE.lock().unwrap();
    let s = Stage::new(home)?;
    let z = get(&s.0)?;
    let (c, v) = open(&z, home, &s.0, MAX, COUNT)?;
    put(home, &s.0, &c, &v)
}
fn broken(e: &Error) -> bool { e.kind() == ErrorKind::InvalidData }

pub fn told(r: Result<String, String>) -> bool {
    let ok = r.is_ok();
    let s = r.unwrap_or_else(|e| { crate::config::log(&format!("备份: {e}")); e });
    *LAST.lock().unwrap() = s;
    ok
}
/// 全部设置打包成临时文件，交给 f 上传，完了就删
pub fn packed(c: Config, f: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    pack_upload(c, &dir(), f)
}
fn pack_upload(c: Config, home: &Path, f: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    // 这里只供上传，不会覆盖用户导出的文件。使用启动时 recover 能识别的固定名字，
    // 打包中断也不会按进程号留下大份 .part。不要打开或删除别的任务已经建好的文件。
    let p = home.join(UPLOAD);
    let file = std::fs::File::create_new(&p).map_err(|e| e.to_string())?;
    let r = write_zip(c, home, file).map_err(|e| e.to_string()).and_then(|_| f(&p));
    let _ = std::fs::remove_file(&p);
    r
}
/// 让 get 把备份下载到给它的位置，再放回来；内容不对时什么都不动
pub fn put_back(get: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    import(&dir(), |d| { let p = d.join("zip"); get(&p).map_err(Error::other)?; Ok(p) }).map_err(|e| if broken(&e) { t!("backup.err.file").into() } else { e.to_string() })
}
/// 在工作线程调用：问保存到哪里再导出。没选位置返回 false
pub fn save(c: Config) -> bool {
    let Some(f) = crate::helper::ask(&["--pick", "backup-save"]) else { return false };
    told(write(c, &dir(), Path::new(&f)).map(|_| t!("backup.saved", f)).map_err(|e| t!("backup.err", e)));
    true
}
/// 在工作线程调用：选一个备份并放好文件。返回 None 是没选，Some(true) 要重新载入
pub fn load() -> Option<bool> {
    let f = PathBuf::from(crate::helper::ask(&["--pick", "backup-open"])?);
    let r = import(&dir(), |_| Ok(f)).map_err(|e| if broken(&e) { t!("backup.err.file").into() } else { t!("backup.err", e) });
    Some(told(r.map(|_| t!("backup.loaded").to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Pin;

    #[test]
    fn moves_to_another_computer() {
        let root = std::env::temp_dir().join(format!("deskglaze-backup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (a, b, out) = (root.join("甲"), root.join("乙"), root.join("图片"));
        for d in [&a.join("plugins\\weather"), &a.join("icons"), &a.join("store-cache"), &b, &out] { std::fs::create_dir_all(d).unwrap(); }
        std::fs::write(a.join("plugins\\weather\\plugin.ini"), "name=天气").unwrap();
        std::fs::write(a.join("icons\\qq.png"), "inside").unwrap();
        std::fs::write(a.join("store-cache\\x"), "cache").unwrap();
        std::fs::write(out.join("微信.png"), "outside").unwrap();
        std::fs::write(b.join("config.ini"), "icon=30").unwrap();
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let mut c = Config { plugins: vec!["weather".into()], ..Default::default() };
        c.icon = 60.0;
        c.icons = vec![("a".into(), s(a.join("icons\\qq.png"))), ("b".into(), s(out.join("微信.png"))), ("c".into(), "C:\\没有了.png".into())];
        c.pins = vec![Pin { name: "x".into(), target: "C:\\x.exe".into(), icon: s(out.join("微信.png")), ..Default::default() }];
        let f = root.join("备份.zip");
        std::fs::write(&f, "旧的备份").unwrap();
        write(c.clone(), &a, &f).unwrap();
        assert_eq!(std::fs::read_dir(&root).unwrap().flatten().filter(|f| f.path().is_file()).count(), 1, "临时文件不留下");
        let s = Stage::new(&b).unwrap();
        let (n, v) = open(&f, &b, &s.0, MAX, COUNT).unwrap();
        // 同一张图只带一份；缓存不带
        assert_eq!(v.iter().filter(|f| f.starts_with("images/")).count(), 1);
        assert!(v.iter().all(|f| !f.contains("store-cache")));
        put(&b, &s.0, &n, &v).unwrap();
        drop(s);
        assert!(!b.join(STAGE).exists());
        let got = Config::parse(&std::fs::read_to_string(b.join("config.ini")).unwrap());
        assert_eq!((got.icon, &got.plugins, &got.pins[0].target), (60.0, &c.plugins, &c.pins[0].target));
        assert_eq!(std::fs::read_to_string(&got.icons[0].1).unwrap(), "inside");
        assert_eq!(std::fs::read_to_string(&got.icons[1].1).unwrap(), "outside");
        assert_eq!((&got.icons[2].1[..], &got.pins[0].icon), ("C:\\没有了.png", &got.icons[1].1));
        assert_eq!(std::fs::read_to_string(b.join("plugins\\weather\\plugin.ini")).unwrap(), "name=天气");
        assert_eq!(std::fs::read_to_string(b.join("config.before-import.ini")).unwrap(), "icon=30");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stops_when_too_big() {
        let root = std::env::temp_dir().join(format!("deskglaze-backup-big-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        std::fs::create_dir_all(home.join("plugins\\a")).unwrap();
        for i in 0..4 { std::fs::write(home.join(format!("plugins\\a\\{i}")), [7; 1000]).unwrap(); }
        std::fs::write(home.join("plugins\\a\\deskglaze-backup-1.part"), [7; 9000]).unwrap();
        let text = Config::default().text().len();
        let go = |c: Config, max, count| pack(c, &home, vec![], max, count);
        let kind = |r: Io<Vec<u8>>| r.err().map(|e| e.kind());
        let z = root.join("z");
        std::fs::write(&z, go(Config::default(), 4000 + text, 5).unwrap()).unwrap();
        let read = |max, count| { let s = Stage::new(&root).unwrap(); open(&z, &home, &s.0, max, count).map(|x| x.1.len()).map_err(|e| e.kind()) };
        assert_eq!((read(4000 + text, 5), read(3999 + text, 5), read(4000 + text, 4)), (Ok(4), Err(ErrorKind::FileTooLarge), Err(ErrorKind::FileTooLarge)));
        for (max, count) in [(4000 + text - 1, 5), (3999, 5), (4000 + text, 4), (4000 + text, 2)] { assert_eq!(kind(go(Config::default(), max, count)), Some(ErrorKind::FileTooLarge), "{max} {count}"); }
        // 写到一半超了：前面的已经写出去，后面的不再读
        struct Count<'a>(&'a std::cell::Cell<usize>);
        impl Write for Count<'_> { fn write(&mut self, b: &[u8]) -> Io<usize> { self.0.set(self.0.get() + b.len()); Ok(b.len()) } fn flush(&mut self) -> Io<()> { Ok(()) } }
        let n = std::cell::Cell::new(0);
        assert!(pack(Config::default(), &home, Count(&n), 1500, 5).is_err() && (1000..1200).contains(&n.get()));
        // 外面的图片也算；没有的照旧不管
        let out = root.join("x.png");
        std::fs::write(&out, [1; 3000]).unwrap();
        let c = Config { icons: vec![("a".into(), out.to_string_lossy().into_owned()), ("b".into(), "C:\\没有了.png".into())], ..Default::default() };
        assert_eq!(kind(go(c.clone(), 5000, 9)), Some(ErrorKind::FileTooLarge));
        assert!(go(c, 9000 + text, 9).is_ok());
        // 出错时旧的备份还在
        assert_eq!((read_in(&out, 2999).unwrap_err().kind(), read_in(&out, 3000).unwrap().len()), (ErrorKind::FileTooLarge, 3000));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 一个有些设置和插件的配置目录，做完检查就删
    struct T { root: PathBuf, home: PathBuf }
    impl Drop for T { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.root); } }
    impl T {
        fn new(n: &str) -> T {
            let root = std::env::temp_dir().join(format!("deskglaze-import-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let t = T { home: root.join("home"), root };
            t.set("config.ini", "icon=30");
            t.set("plugins/a/main.js", "old");
            t.set("plugins/a/mine.txt", "mine");
            t
        }
        fn set(&self, n: &str, s: &str) { let p = at(&self.home, n); std::fs::create_dir_all(p.parent().unwrap()).unwrap(); std::fs::write(p, s).unwrap(); }
        fn get(&self, n: &str) -> Option<String> { std::fs::read_to_string(at(&self.home, n)).ok() }
        /// 配置目录里的全部文件夹、文件和内容
        fn all(&self) -> Vec<(String, Vec<u8>)> {
            fn go(d: &Path, v: &mut Vec<(String, Vec<u8>)>) { for f in std::fs::read_dir(d).unwrap().flatten() { let p = f.path(); v.push((p.to_string_lossy().into(), std::fs::read(&p).unwrap_or_default())); if p.is_dir() { go(&p, v); } } }
            let mut v = vec![];
            go(&self.home, &mut v);
            v.sort();
            v.retain(|f| !f.0.ends_with("config.before-import.ini"));
            v
        }
        fn load(&self, z: &[u8]) -> Io<()> { let f = self.root.join("in.zip"); std::fs::write(&f, z).unwrap(); import(&self.home, |_| Ok(f)) }
        fn zip(&self, v: &[(&str, &[u8])]) -> Io<()> { self.load(&crate::update::stored(v)) }
    }

    #[test]
    fn upload_uses_one_recoverable_file() {
        let t = T::new("upload");
        let before = t.all();
        for result in [Ok(()), Err("offline".to_string())] {
            let r = pack_upload(Config::default(), &t.home, |p| {
                assert_eq!(p, t.home.join(UPLOAD));
                assert!(std::fs::read(p).unwrap().starts_with(b"PK"));
                assert_eq!(t.all().len(), before.len() + 1);
                result.clone()
            });
            assert_eq!(r, result);
            assert_eq!(t.all(), before);
        }
        t.set(UPLOAD, "unfinished");
        assert!(pack_upload(Config::default(), &t.home, |_| panic!()).is_err());
        assert_eq!(t.get(UPLOAD).as_deref(), Some("unfinished"));
        recover(&t.home);
        assert_eq!(t.all(), before);
    }

    #[test]
    fn refuses_what_is_not_a_backup() {
        let t = T::new("refuse");
        let was = t.all();
        let good: &[(&str, &[u8])] = &[("config.ini", b"icon=50"), ("plugins/a/main.js", b"new")];
        let bad = |z: &[u8], what: &str| { assert_eq!(t.load(z).map_err(|e| e.kind()), Err(ErrorKind::InvalidData), "{what}"); assert!(t.all() == was, "{what}"); };
        bad(&crate::update::stored(&good[1..]), "没有设置");
        for n in ["a.exe", "../plugins/a", "plugins/../../a", "C:/a", "other/a", "plugins", "/plugins/a", "config.ini", "Config.ini", "plugins/A/MAIN.js", "plugins/a\\main.js"] { bad(&crate::update::stored(&[good, &[(n, &b"x"[..])]].concat()), n); }
        bad(b"not a zip", "不是压缩包");
        bad(b"", "空的");
        let z = crate::update::stored(good);
        // 截断在哪里都不行
        for n in 1..z.len() { bad(&z[..n], "截断"); }
        // 内容坏了一个字节，前面的已经解出来了也不算
        let mut w = z.clone();
        let i = w.windows(3).position(|b| b == b"new").unwrap();
        w[i] ^= 1;
        bad(&w, "校验");
        bad(&crate::update::stored(&[("config.ini", b"\xff\xfe")]), "设置不是文字");
        // 一个名字又是文件又是文件夹
        assert!(t.zip(&[good, &[("plugins/b", &b"x"[..]), ("plugins/b/c", b"x")]].concat()).is_err() && t.all() == was);
        t.load(&z).unwrap();
        assert_eq!((t.get("plugins/a/main.js").as_deref(), t.get("plugins/a/mine.txt").as_deref(), t.get("config.before-import.ini").as_deref()), (Some("new"), Some("mine"), Some("icon=30")));
        assert!(!t.home.join(STAGE).exists() && t.get("config.ini").unwrap().contains("icon=50"));
        // 换一台新电脑，什么都还没有
        std::fs::remove_dir_all(&t.home).unwrap();
        t.zip(&[("config.ini", b""), ("plugins/a/plugin.ini", b""), ("slot1.ini", b"")]).unwrap();
        assert_eq!((t.get("slot1.ini").as_deref(), t.home.join("config.before-import.ini").exists()), (Some(""), false));
    }

    /// 换到一半换不下去：前面换上的都换回来，新建的都拿走
    #[test]
    fn fails_without_a_trace() {
        let t = T::new("undo");
        t.set("plugins/z/dir/x", "里面有东西");
        let was = t.all();
        // 备份里是文件，这边是文件夹
        let r = t.zip(&[("config.ini", b"icon=50"), ("plugins/a/main.js", b"new"), ("plugins/new/deep/x", b"x"), ("plugins/z/dir", b"x")]);
        assert!(r.is_err() && t.all() == was);
        // 设置文件换不了，已经换好的插件也要换回来
        std::fs::remove_file(t.home.join("config.ini")).unwrap();
        t.set("config.ini/x", "x");
        let was = t.all();
        assert!(t.zip(&[("config.ini", b""), ("plugins/a/main.js", b"new"), ("lang/en.ini", b"x")]).is_err() && t.all() == was);
    }

    /// 别的程序开着文件、不让改名时，照样能写进去；连写都不让的，全部换回来
    #[test]
    fn files_in_use() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = T::new("busy");
        let hold = |share| std::fs::File::options().read(true).share_mode(share).open(at(&t.home, "plugins/a/main.js")).unwrap();
        let z: &[(&str, &[u8])] = &[("config.ini", b""), ("plugins/a/a.js", b"1"), ("plugins/a/main.js", b"new"), ("plugins/a/mine.txt", b"2")];
        // 只许别人读
        let (f, was) = (hold(1), t.all());
        assert!(t.zip(z).is_err() && t.all() == was);
        drop(f);
        // 许读写，不许删除和改名
        let f = hold(3);
        t.zip(z).unwrap();
        drop(f);
        assert_eq!((t.get("plugins/a/main.js").as_deref(), t.get("plugins/a/mine.txt").as_deref()), (Some("new"), Some("2")));
        assert!(!t.home.join(STAGE).exists());
    }

    /// 导入中途程序没了：下次启动换回来，剩下的都清掉，也不会进备份
    #[test]
    fn picks_up_after_a_crash() {
        let t = T::new("crash");
        let was = t.all();
        let half = |upto: usize| {
            let s = std::mem::ManuallyDrop::new(Stage::new(&t.home).unwrap());
            let f = t.root.join("in.zip");
            std::fs::write(&f, crate::update::stored(&[("config.ini", b"icon=50"), ("plugins/a/main.js", b"new")])).unwrap();
            open(&f, &t.home, &s.0, MAX, COUNT).unwrap();
            std::fs::create_dir(s.0.join("old")).unwrap();
            for n in ["plugins/a/main.js", "config.ini"].iter().take(upto) { let mut d = vec![]; swap(&t.home, &s.0, n, &mut d, &mut vec![]).unwrap(); assert_eq!(d, [(n.to_string(), true)]); }
            s
        };
        for n in 0..3 { half(n); assert_eq!(t.all() == was, false); recover(&t.home); assert!(t.all() == was, "{n}"); }
        // 刚留好原来的、还没换上：两个名字是同一个文件
        let s = half(0);
        std::fs::create_dir_all(s.0.join("old\\plugins\\a")).unwrap();
        std::fs::hard_link(at(&t.home, "plugins/a/main.js"), s.0.join("old\\plugins\\a\\main.js")).unwrap();
        recover(&t.home);
        assert!(t.all() == was);
        // 都换完了、只差清理：不能换回去。直接再导入一次也会先收拾好
        let s = half(2);
        std::fs::rename(s.0.join("old"), s.0.join("done")).unwrap();
        let z = pack(Config::default(), &t.home, vec![], MAX, COUNT).unwrap();
        assert!(!String::from_utf8_lossy(&z).contains(STAGE));
        t.load(&z).unwrap();
        assert_eq!((t.get("plugins/a/main.js").as_deref(), t.home.join(STAGE).exists()), (Some("new"), false));
        std::fs::write(t.home.join(UPLOAD), "x").unwrap();
        recover(&t.home);
        assert!(!t.home.join(UPLOAD).exists());
    }

    /// 比一次读写的块大得多的文件；第一版备份把设置放在最前面，别的软件重新压过的是 deflate
    #[test]
    fn big_and_old_ones() {
        let t = T::new("big");
        let big: Vec<u8> = (0..3_000_001u32).map(|i| (i * 7 >> 3) as u8).collect();
        t.zip(&[("config.ini", b""), ("images/a.png", &big), ("slot2.ini", b"x")]).unwrap();
        assert!(std::fs::read(t.home.join("images\\a.png")).unwrap() == big);
        // 每 32 KB 重复一次，后面的都引用最远能引用到的地方
        let far: Vec<u8> = (0..300_000u32).map(|i| ((i % 32768).wrapping_mul(2654435761) >> 24) as u8).collect();
        let z = |n: usize| crate::update::deflated(&[("config.ini", b"icon=44"), ("plugins/a/main.js", &[b'x'; 200_000]), ("images/a.png", &far[..n])]);
        assert!(z(300_000).len() < 100_000);
        t.load(&z(300_000)).unwrap();
        assert!(t.get("config.ini").unwrap().contains("icon=44") && t.get("plugins/a/main.js").unwrap() == "x".repeat(200_000));
        assert!(std::fs::read(t.home.join("images\\a.png")).unwrap() == far);
    }
}
