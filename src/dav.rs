//! 把全部设置的备份（见 backup.rs）上传到 WebDAV，或从那里恢复，换电脑时不用自己拷文件。
//! 只在主人点按钮时进行，不自动同步。地址、账号、密码存在单独的 webdav.ini，不进 config.ini，也就不会被打进备份；
//! 密码由 Windows 加密，换一台电脑或换一个用户都解不开。
use crate::config::{dir, Config};
use crate::net::{is_https, Body, Reply, Req};
use std::path::Path;
use std::sync::Mutex;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::*;

/// 设置里三个输入框的焦点名
pub const URL: &str = "#dav-url";
pub const USER: &str = "#dav-user";
pub const PASS: &str = "#dav-pass";
/// 云端的文件夹和文件；先传成临时名再改名，传到一半断网不会弄坏上一份
const FOLDER: &str = "DeskGlaze/";
const FILE: &str = "deskglaze-backup.zip";
const PART: &str = "deskglaze-backup.part";
const MAX: usize = crate::backup::ZIP;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Account { pub url: String, pub user: String, pub pass: String }
#[derive(Clone, Default)]
pub struct State { pub acc: Account, /** 点了恢复，等主人再确认一次 */ pub ask: bool, /** 正在做什么，空的是没在忙 */ pub busy: &'static str }
static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T { f(STATE.lock().unwrap().get_or_insert_with(|| State { acc: read(), ..Default::default() })) }
pub fn state() -> State { with(|s| s.clone()) }
pub fn mine(k: &str) -> bool { matches!(k, URL | USER | PASS) }
pub fn edit(k: &str, f: impl FnOnce(&mut String)) {
    with(|s| {
        let v = match k { URL => &mut s.acc.url, USER => &mut s.acc.user, _ => &mut s.acc.pass };
        f(v);
        *v = v.chars().filter(|c| !c.is_control()).take(300).collect();
        s.ask = false;
    })
}
pub fn ask(on: bool) { with(|s| s.ask = on) }

// ---------- 存放 ----------

fn file() -> std::path::PathBuf { dir().join("webdav.ini") }
/// 输入结束时保存
pub fn save() {
    let a = state().acc;
    if a == read() { return; }
    if let Err(e) = std::fs::write(file(), text(&a)) { crate::config::log(&format!("WebDAV 账号没有存下来: {e}")); }
}
fn read() -> Account { std::fs::read_to_string(file()).map(|s| parse(&s)).unwrap_or_default() }
fn text(a: &Account) -> String {
    let hex: String = if a.pass.is_empty() { String::new() } else { crypt(a.pass.as_bytes(), true).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect() };
    format!("url={}\nuser={}\npass={hex}\n", a.url.trim(), a.user.trim())
}
fn parse(s: &str) -> Account {
    let get = |k: &str| s.lines().find_map(|l| l.split_once('=').filter(|p| p.0 == k)).map(|p| p.1.trim().to_string()).unwrap_or_default();
    let h = get("pass");
    let raw: Option<Vec<u8>> = (h.is_ascii() && h.len() % 2 == 0).then(|| (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect()).flatten();
    let pass = raw.filter(|b| !b.is_empty()).and_then(|b| crypt(&b, false)).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    Account { url: get("url"), user: get("user"), pass }
}
/// 用当前 Windows 用户的密钥加密或解密
fn crypt(b: &[u8], lock: bool) -> Option<Vec<u8>> {
    unsafe {
        let from = CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as _ };
        let mut to = CRYPT_INTEGER_BLOB::default();
        if lock { CryptProtectData(&from, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut to) } else { CryptUnprotectData(&from, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut to) }.ok()?;
        let v = std::slice::from_raw_parts(to.pbData, to.cbData as usize).to_vec();
        let _ = LocalFree(Some(HLOCAL(to.pbData as _)));
        Some(v)
    }
}

// ---------- 传输 ----------

/// 账号密码随请求明文带着：公网必须 https，自己家里的 NAS 可以用 http
fn allowed(u: &str) -> bool {
    if is_https(u) { return u.len() > 8; }
    if !u.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) { return false; }
    let host = u[7..].split(['/', '?', '#']).next().unwrap_or("");
    // 带 @ 的会让人看错主机
    if host.contains('@') { return false; }
    let name = host.split(':').next().unwrap_or("");
    name.eq_ignore_ascii_case("localhost") || name.parse::<std::net::Ipv4Addr>().is_ok_and(|a| a.is_private() || a.is_loopback())
}
/// 填的地址 → 备份文件夹的地址。中文、空格转成 %XX
fn folder(url: &str) -> Result<String, String> {
    let u = url.trim();
    if !allowed(u) || u.contains(['?', '#']) { return Err(t!("dav.err.url").into()); }
    let u: String = u.trim_end_matches('/').bytes().map(|b| if b > b' ' && b < 0x7f { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    Ok(format!("{u}/{FOLDER}"))
}
fn b64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    b.chunks(3).flat_map(|c| { let n = c.iter().fold(0u32, |n, x| n << 8 | *x as u32) << (8 * (3 - c.len())); (0..4).map(move |i| if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' }) }).collect()
}
/// body 是要传上去的文件，to 是下载到哪里
fn call(a: &Account, method: &str, url: &str, body: Option<&Path>, to: Option<&Path>, more: &[(&str, &str)]) -> Result<Reply, String> {
    let auth = format!("Basic {}", b64(format!("{}:{}", a.user.trim(), a.pass).as_bytes()));
    let mut h = vec![("Authorization", auth.as_str())];
    h.extend_from_slice(more);
    // 传得慢也等得起；不跟跳转，免得把密码带到别处
    let secs = if body.is_some() || to.is_some() { 900 } else { 30 };
    let r = Req { method, url, headers: &h, body: body.map(Body::File), max: if to.is_some() { MAX } else { 1 << 20 }, connect_ms: 8000, secs, redirects: 0 };
    match to { Some(f) => crate::net::save(&r, f, &|_| false), None => crate::net::send(&r, &|_| false) }
}
fn good(r: &Reply) -> bool { (200..300).contains(&r.status) }
fn why(r: &Reply) -> String {
    match r.status {
        401 | 403 => t!("dav.err.auth").into(),
        404 | 409 => t!("dav.err.path").into(),
        413 | 507 => t!("dav.err.full").into(),
        n => t!("dav.err.code", n),
    }
}
fn upload(a: &Account, z: &Path) -> Result<(), String> {
    let at = folder(&a.url)?;
    // 已经有这个文件夹时返回 405；别的结果先不管，传不上去时再说原因
    let r = call(a, "MKCOL", &at, None, None, &[])?;
    if matches!(r.status, 401 | 403 | 404 | 409) { return Err(why(&r)); }
    let (part, file) = (format!("{at}{PART}"), format!("{at}{FILE}"));
    let kind = [("Content-Type", "application/zip")];
    let r = call(a, "PUT", &part, Some(z), None, &kind)?;
    if !good(&r) { return Err(why(&r)); }
    if call(a, "MOVE", &part, None, None, &[("Destination", &file), ("Overwrite", "T")]).is_ok_and(|r| good(&r)) { return Ok(()); }
    // 有的服务器不支持改名：直接传
    let r = call(a, "PUT", &file, Some(z), None, &kind)?;
    if !good(&r) { return Err(why(&r)); }
    let _ = call(a, "DELETE", &part, None, None, &[]);
    Ok(())
}
fn download(a: &Account, to: &Path) -> Result<(), String> {
    let r = call(a, "GET", &format!("{}{FILE}", folder(&a.url)?), None, Some(to), &[])?;
    if r.status == 404 { return Err(t!("dav.err.none").into()); }
    if good(&r) { Ok(()) } else { Err(why(&r)) }
}

/// 占住：已经在传时返回 None，免得连点两次
pub fn begin(up: bool) -> Option<Account> {
    with(|s| {
        if !s.busy.is_empty() { return None; }
        (s.ask, s.busy) = (false, if up { "dav.up" } else { "dav.down" });
        Some(s.acc.clone())
    })
}
/// 在工作线程调用，先 begin()。返回要不要重新载入设置
pub fn run(a: Account, up: Option<Config>) -> bool {
    let load = up.is_none();
    let r = match up {
        Some(c) => crate::backup::packed(c, |z| upload(&a, z)).map(|_| t!("dav.saved").to_string()),
        None => crate::backup::put_back(|to| download(&a, to)).map(|_| t!("backup.loaded").to_string()),
    };
    with(|s| s.busy = "");
    crate::backup::told(r.map_err(|e| t!("backup.err", e))) && load
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{Read, Write};

    #[test]
    fn urls() {
        assert!(allowed("https://dav.jianguoyun.com/dav/") && allowed("http://192.168.1.5:5005/dav") && allowed("http://localhost/x") && allowed("http://10.0.0.2"));
        for u in ["http://example.com/dav", "http://192.168.1.5@evil.com/", "http://192.168.1.5.evil.com/", "ftp://192.168.1.5/", "https://", "", "http://8.8.8.8/"] { assert!(!allowed(u), "{u}"); }
        assert_eq!(folder(" https://a.com/dav/我 的/ ").unwrap(), "https://a.com/dav/%E6%88%91%20%E7%9A%84/DeskGlaze/");
        assert!(folder("https://a.com/?x=1").is_err());
        assert_eq!((b64(b"a:b"), b64(b"ab"), b64(b"a")), ("YTpi".into(), "YWI=".into(), "YQ==".into()));
    }
    #[test]
    fn password_is_sealed() {
        let a = Account { url: "https://a.com/dav".into(), user: "我".into(), pass: "p=密 码".into() };
        let t = text(&a);
        assert!(!t.contains("p=密") && !t.contains("密 码"));
        assert_eq!(parse(&t), a);
        // 别的电脑上解不开，只是要重新填
        assert_eq!(parse("url=x\nuser=y\npass=00ff").pass, "");
        assert_eq!(parse("pass=é1"), Account::default());
    }

    /// 一个小 WebDAV：每个连接处理一个请求。mv 为假时不支持改名
    fn server(mv: bool, n: usize) -> (String, std::thread::JoinHandle<(HashMap<String, Vec<u8>>, Vec<String>)>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        (base, std::thread::spawn(move || {
            let (mut files, mut log) = (HashMap::<String, Vec<u8>>::new(), vec![]);
            for _ in 0..n {
                let (mut s, _) = l.accept().unwrap();
                s.set_read_timeout(Some(std::time::Duration::from_secs(10))).unwrap();
                let (mut b, mut k) = (vec![], vec![0u8; 65536]);
                let end = loop {
                    if let Some(i) = b.windows(4).position(|w| w == b"\r\n\r\n") { break i + 4; }
                    let n = s.read(&mut k).unwrap();
                    assert!(n > 0);
                    b.extend_from_slice(&k[..n]);
                };
                let head = String::from_utf8_lossy(&b[..end]).into_owned();
                let field = |n: &str| head.lines().find_map(|l| l.split_once(": ").filter(|p| p.0.eq_ignore_ascii_case(n)).map(|p| p.1.to_string()));
                let len: usize = field("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                let mut body = b[end..].to_vec();
                while body.len() < len { let n = s.read(&mut k).unwrap(); assert!(n > 0); body.extend_from_slice(&k[..n]); }
                let mut w = head.split(' ');
                let (m, p) = (w.next().unwrap().to_string(), w.next().unwrap().to_string());
                log.push(format!("{m} {p}"));
                let (code, out) = if field("authorization").as_deref() != Some("Basic dTpw") { (401, vec![]) } else {
                    match m.as_str() {
                        "MKCOL" => (405, vec![]),
                        "PUT" => { files.insert(p, body); (201, vec![]) }
                        "MOVE" if mv => {
                            let to = field("destination").unwrap();
                            let f = files.remove(&p).unwrap();
                            files.insert(to[to.find("/dav").unwrap()..].into(), f);
                            (204, vec![])
                        }
                        "MOVE" => (501, vec![]),
                        "DELETE" => { files.remove(&p); (204, vec![]) }
                        _ => files.get(&p).map_or((404, vec![]), |f| (200, f.clone())),
                    }
                };
                s.write_all(format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", if code == 204 { 0 } else { out.len() }).as_bytes()).unwrap();
                s.write_all(&out).unwrap();
            }
            (files, log)
        }))
    }
    #[test]
    fn there_and_back() {
        // 大过一次发送的块，确认分块上传一个字节不差
        let z: Vec<u8> = (0..3_000_001u32).map(|i| (i * 7 >> 3) as u8).collect();
        let (up, down) = ["up", "down"].map(|n| std::env::temp_dir().join(format!("deskglaze-dav-{n}-{}", std::process::id()))).into();
        struct Files<'a>([&'a std::path::Path; 2]);
        impl Drop for Files<'_> {
            fn drop(&mut self) { for p in self.0 { let _ = std::fs::remove_file(p); } }
        }
        let _cleanup = Files([&up, &down]);
        for mv in [true, false] {
            // 另一轮用小的：和请求头一起发出去
            let z = if mv { &z[..] } else { &z[..500] };
            std::fs::write(&up, z).unwrap();
            let (base, h) = server(mv, if mv { 5 } else { 7 });
            let a = Account { url: format!("{base}/dav"), user: "u".into(), pass: "p".into() };
            let _ = std::fs::remove_file(&down);
            assert_eq!(download(&a, &down), Err(t!("dav.err.none").to_string()));
            assert!(!down.exists(), "出错的回答不能当成备份");
            upload(&a, &up).unwrap();
            download(&a, &down).unwrap();
            assert!(std::fs::read(&down).unwrap() == z);
            let (files, log) = h.join().unwrap();
            // 临时文件不留下
            assert_eq!(files.keys().collect::<Vec<_>>(), ["/dav/DeskGlaze/deskglaze-backup.zip"], "{log:?}");
        }
        let (base, h) = server(true, 1);
        let bad = Account { url: format!("{base}/dav"), user: "u".into(), pass: "x".into() };
        assert_eq!(upload(&bad, &up), Err(t!("dav.err.auth").to_string()));
        h.join().unwrap();
        for f in [&up, &down] { std::fs::remove_file(f).unwrap(); }
    }
}
