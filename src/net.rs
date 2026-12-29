//! 进程内 WinHTTP：内置联网不拉外部 curl，避免被进程防护当成「下载器拉子进程」拦截，也没有外部 exe 搜索顺序问题。
//! 只管传输、超时、大小上限和跳转；跳转目标允不允许访问由调用方的 ok_redirect 决定。

use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Networking::WinHttp::*;

pub struct Req<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub body: Option<Body<'a>>,
    pub max: usize,
    pub connect_ms: u32,
    pub secs: u32,
    pub redirects: u32,
}

/// 请求内容；大的放在文件里，边读边发，不进内存
#[derive(Clone, Copy)]
pub enum Body<'a> { Bytes(&'a [u8]), File(&'a std::path::Path) }
enum Own { Bytes(Vec<u8>), File(std::path::PathBuf) }

/// 超过这么大的请求内容分块发送
const CHUNK: usize = 64 << 10;

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

pub fn is_https(u: &str) -> bool { u.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) }

/// 只取 2xx 的文本；不跟跳转，与原来不带 -L 的 curl 行为一致
pub fn text(url: &str, max: usize, secs: u32, headers: &[(&str, &str)]) -> Option<String> {
    if !is_https(url) { return None; }
    let r = send(&Req { method: "GET", url, headers, body: None, max, connect_ms: 4000, secs, redirects: 0 }, &|u| is_https(u)).ok()?;
    ((200..300).contains(&r.status)).then(|| String::from_utf8_lossy(&r.body).into_owned())
}

/// ok_redirect 只约束跳转后的地址；初始地址由调用方先按自己的规则校验
pub fn send(req: &Req<'_>, ok_redirect: &dyn Fn(&str) -> bool) -> Result<Reply, String> { go(req, None, ok_redirect) }
/// 和 send 一样，但 2xx 的内容直接写到文件 to，Reply 里是空的；没成功时 to 里可能有一半
pub fn save(req: &Req<'_>, to: &std::path::Path, ok_redirect: &dyn Fn(&str) -> bool) -> Result<Reply, String> { go(req, Some(to), ok_redirect) }
fn go(req: &Req<'_>, to: Option<&std::path::Path>, ok_redirect: &dyn Fn(&str) -> bool) -> Result<Reply, String> {
    if req.method.is_empty() || !req.method.bytes().all(|b| b.is_ascii_uppercase() || b == b'-') {
        return Err("请求方法不合法".into());
    }
    for (k, v) in req.headers {
        if k.is_empty() || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') || v.chars().any(char::is_control) || v.len() > 8192 {
            return Err(format!("请求头不合法：{k}"));
        }
    }
    let origin0 = crack(req.url)?.origin().to_ascii_lowercase();
    let deadline = Instant::now() + Duration::from_secs(req.secs.max(1) as u64);
    let (mut url, mut method, mut body, mut hops) = (req.url.to_string(), req.method, req.body, req.redirects);
    let (mut headers, mut origin) = (req.headers.to_vec(), origin0);
    loop {
        let r = once_timed(&url, method, body, to, &headers, req.max, req.connect_ms, deadline)?;
        if matches!(r.0, 301 | 302 | 303 | 307 | 308) && req.redirects > 0 {
            if hops == 0 { return Err("跳转太多".into()); }
            let loc = r.2.as_deref().ok_or("跳转缺少地址")?;
            let next = resolve(&url, loc).ok_or("跳转地址不合法")?;
            if !ok_redirect(&next) { return Err("跳转地址不被允许".into()); }
            let next_origin = crack(&next)?.origin().to_ascii_lowercase();
            // 跨源（协议、主机或端口变化）不带凭据头，和 curl 不带 --location-trusted 一致；剥掉后后续跳转也不恢复
            if next_origin != origin {
                headers.retain(|(k, _)| !matches!(k.to_ascii_lowercase().as_str(), "authorization" | "proxy-authorization" | "cookie"));
            }
            origin = next_origin;
            if (matches!(r.0, 301 | 302) && method == "POST") || (r.0 == 303 && method != "HEAD") { method = "GET"; body = None; }
            url = next;
            hops -= 1;
            continue;
        }
        return Ok(Reply { status: r.0, body: r.1 });
    }
}

fn werr(e: windows::core::Error) -> String { format!("{}（0x{:08X}）", e.message().trim(), e.code().0 as u32) }
fn os_err() -> String { werr(windows::core::Error::from_thread()) }
fn werr_at(step: &str, e: windows::core::Error) -> String { format!("{step}: {}", werr(e)) }

/// 距总截止时间的剩余毫秒数；耗尽即报错。WinHTTP 里超时传 0 表示无限等，最小只能给 1
fn left_ms(deadline: Instant) -> Result<u32, String> {
    let ms = deadline.saturating_duration_since(Instant::now()).as_millis();
    if ms == 0 { Err("超时".into()) } else { Ok(ms.min(i32::MAX as u128) as u32) }
}
fn stage_cap(cap_ms: u32, left: u32) -> i32 { cap_ms.min(left).max(1) as i32 }

/// 请求句柄由调用线程和工作线程共享；原子换 0 保证超时取消和正常收尾只会关一次，不会出现双重关闭或用到已释放的旧句柄值
#[derive(Default)]
struct SharedHandle(std::sync::atomic::AtomicUsize);
impl SharedHandle {
    fn get(&self) -> *mut core::ffi::c_void { self.0.load(std::sync::atomic::Ordering::SeqCst) as *mut core::ffi::c_void }
    fn close(&self) {
        let h = self.0.swap(0, std::sync::atomic::Ordering::SeqCst);
        if h != 0 { unsafe { let _ = WinHttpCloseHandle(h as *mut core::ffi::c_void); } }
    }
}
impl Drop for SharedHandle { fn drop(&mut self) { self.close(); } }

struct Handle(*mut core::ffi::c_void);
impl Drop for Handle {
    fn drop(&mut self) { unsafe { let _ = WinHttpCloseHandle(self.0); } }
}

struct Parts { secure: bool, scheme: &'static str, host: String, host_disp: String, port: u16, path_only: String, target: String }

impl Parts {
    fn origin(&self) -> String {
        let def = (self.secure && self.port == 443) || (!self.secure && self.port == 80);
        format!("{}://{}{}", self.scheme, self.host_disp, if def { String::new() } else { format!(":{}", self.port) })
    }
}

fn crack(url: &str) -> Result<Parts, String> {
    let buf: Vec<u16> = url.encode_utf16().collect();
    if buf.is_empty() || buf.contains(&0) { return Err("地址不合法".into()); }
    // WinHttpCrackUrl 在调用方不预分配字段缓冲区时只填端口和 scheme，字符串留空；这里各给足整条 URL 长度的空间
    let cap = buf.len() + 1;
    let (mut scheme, mut host, mut user, mut pass, mut path, mut extra) = (vec![0u16; cap], vec![0u16; cap], vec![0u16; cap], vec![0u16; cap], vec![0u16; cap], vec![0u16; cap]);
    let mut u = URL_COMPONENTS {
        dwStructSize: size_of::<URL_COMPONENTS>() as u32,
        lpszScheme: PWSTR(scheme.as_mut_ptr()), dwSchemeLength: cap as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()), dwHostNameLength: cap as u32,
        lpszUserName: PWSTR(user.as_mut_ptr()), dwUserNameLength: cap as u32,
        lpszPassword: PWSTR(pass.as_mut_ptr()), dwPasswordLength: cap as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()), dwUrlPathLength: cap as u32,
        lpszExtraInfo: PWSTR(extra.as_mut_ptr()), dwExtraInfoLength: cap as u32,
        ..Default::default()
    };
    unsafe { WinHttpCrackUrl(&buf, 0, &mut u).map_err(werr)? };
    if u.dwUserNameLength > 0 || u.dwPasswordLength > 0 { return Err("地址不允许带账号密码".into()); }
    let (secure, scheme_s) = if u.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS { (true, "https") } else if u.nScheme == WINHTTP_INTERNET_SCHEME_HTTP { (false, "http") } else { return Err("只支持 http/https 地址".into()) };
    let host = String::from_utf16_lossy(&host[..(u.dwHostNameLength as usize).min(cap)]);
    if host.is_empty() { return Err("地址缺少主机名".into()); }
    let host_disp = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.clone() };
    let path_only = String::from_utf16_lossy(&path[..(u.dwUrlPathLength as usize).min(cap)]);
    let extra = String::from_utf16_lossy(&extra[..(u.dwExtraInfoLength as usize).min(cap)]);
    let extra = extra.split('#').next().unwrap_or("");
    let path_only = if path_only.is_empty() { "/".to_string() } else { path_only.split('#').next().unwrap_or("").to_string() };
    let target = format!("{path_only}{extra}");
    Ok(Parts { secure, scheme: scheme_s, host, host_disp, port: u.nPort, path_only, target })
}

/// 单跳放进工作线程执行；系统 WinHTTP 的同步阻塞在某些系统上不受各阶段超时约束，这里用总剩余时间 recv_timeout 加关闭请求句柄硬截止
fn once_timed(url: &str, method: &str, body: Option<Body>, to: Option<&std::path::Path>, headers: &[(&str, &str)], max: usize, connect_ms: u32, deadline: Instant) -> Result<(u16, Vec<u8>, Option<String>), String> {
    use std::sync::{mpsc, Arc};
    let left = left_ms(deadline)?;
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(SharedHandle::default());
    let (url, method) = (url.to_string(), method.to_string());
    let body = body.map(|b| match b { Body::Bytes(b) => Own::Bytes(b.to_vec()), Body::File(p) => Own::File(p.into()) });
    let to = to.map(|p| p.to_path_buf());
    let headers: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let sh = shared.clone();
    std::thread::Builder::new().stack_size(256 * 1024).spawn(move || {
        let r = once(&url, &method, body, to, &headers, max, connect_ms, deadline, &sh);
        sh.close();
        let _ = tx.send(r);
    }).map_err(|e| e.to_string())?;
    match rx.recv_timeout(Duration::from_millis(left as u64)) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => { shared.close(); Err("超时".into()) }
        Err(mpsc::RecvTimeoutError::Disconnected) => { shared.close(); Err("请求线程异常退出".into()) }
    }
}

fn once(url: &str, method: &str, body: Option<Own>, to: Option<std::path::PathBuf>, headers: &[(String, String)], max: usize, connect_ms: u32, deadline: Instant, shared: &SharedHandle) -> Result<(u16, Vec<u8>, Option<String>), String> {
    let p = crack(url)?;
    let left = left_ms(deadline)?;
    let ferr = |e: std::io::Error| e.to_string();
    // 长度，和从哪里读
    let mut body: Option<(u32, Box<dyn std::io::Read>)> = match body.filter(|_| method != "HEAD") {
        Some(Own::Bytes(b)) => Some((b.len() as u32, Box::new(std::io::Cursor::new(b)) as Box<dyn std::io::Read>)),
        Some(Own::File(p)) => { let f = std::fs::File::open(p).map_err(ferr)?; Some((u32::try_from(f.metadata().map_err(ferr)?.len()).map_err(|_| "文件太大")?, Box::new(f) as Box<dyn std::io::Read>)) }
        None => None,
    }.filter(|b| b.0 > 0);
    let local = p.host.eq_ignore_ascii_case("localhost") || p.host == "127.0.0.1" || p.host == "::1";
    let access = if local { WINHTTP_ACCESS_TYPE_NO_PROXY } else { WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY };
    unsafe {
        let hs = Handle(WinHttpOpen(w!("DeskGlaze"), access, PCWSTR::null(), PCWSTR::null(), 0));
        if hs.0.is_null() { return Err(os_err()); }
        let host_w = HSTRING::from(&p.host);
        let hc = Handle(WinHttpConnect(hs.0, PCWSTR(host_w.as_ptr()), p.port, 0));
        if hc.0.is_null() { return Err(os_err()); }
        let verb_w = HSTRING::from(method);
        let obj_w = HSTRING::from(&p.target);
        let refer_w: HSTRING = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("Referer")).map(|(_, v)| HSTRING::from(v.as_str())).unwrap_or_default();
        let refer_pcw = if refer_w.is_empty() { PCWSTR::null() } else { PCWSTR(refer_w.as_ptr()) };
        // 不带 ESCAPE_PERCENT：调用方已编码的 %XX 原样发送，未编码字符由 WinHTTP 按默认规则处理
        let flags = if p.secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let raw_hr = WinHttpOpenRequest(hc.0, PCWSTR(verb_w.as_ptr()), PCWSTR(obj_w.as_ptr()), PCWSTR::null(), refer_pcw, std::ptr::null(), flags);
        if raw_hr.is_null() { return Err(os_err()); }
        shared.0.store(raw_hr as usize, std::sync::atomic::Ordering::SeqCst);

        let no_redir = WINHTTP_DISABLE_REDIRECTS.to_ne_bytes();
        WinHttpSetOption(Some(shared.get()), WINHTTP_OPTION_DISABLE_FEATURE, Some(&no_redir)).map_err(|e| werr_at("set redirect", e))?;
        WinHttpSetTimeouts(shared.get(), stage_cap(5000, left), stage_cap(connect_ms, left), stage_cap(15000, left), stage_cap(if body.as_ref().is_some_and(|b| b.0 as usize > CHUNK) { 120_000 } else { 12000 }, left)).map_err(|e| werr_at("set timeout", e))?;

        let mut hstr = String::new();
        for (k, v) in headers {
            if !k.eq_ignore_ascii_case("Referer") { hstr.push_str(&format!("{k}: {v}\r\n")); }
        }
        let hw: Vec<u16> = hstr.encode_utf16().collect();
        // 大的内容分块发：发送超时按每次调用算，一次全交出去的话，网慢时传不完就被掐断
        let total = body.as_ref().map_or(0, |b| b.0);
        let mut part = vec![0u8; (total as usize).min(CHUNK)];
        let small = total > 0 && total as usize <= CHUNK;
        if let Some((_, r)) = body.as_mut().filter(|_| small) { r.read_exact(&mut part).map_err(ferr)?; }
        let (optr, olen) = if small { (Some(part.as_ptr() as *const core::ffi::c_void), total) } else { (None, 0) };
        WinHttpSendRequest(shared.get(), if hw.is_empty() { None } else { Some(&hw) }, optr, olen, total, 0).map_err(|e| werr_at("send", e))?;
        let mut rest = if small { 0 } else { total as usize };
        while rest > 0 {
            part.truncate(rest);
            // 说好了多长就要发多长，文件变短了只能算失败
            if let Some((_, r)) = &mut body { r.read_exact(&mut part).map_err(ferr)?; }
            rest -= part.len();
            let mut at = 0;
            while at < part.len() {
                left_ms(deadline)?;
                let mut n = 0u32;
                WinHttpWriteData(shared.get(), Some(part[at..].as_ptr() as *const _), (part.len() - at) as u32, &mut n).map_err(|e| werr_at("write", e))?;
                if n == 0 { return Err("发送中断".into()); }
                at += n as usize;
            }
        }
        left_ms(deadline)?;
        WinHttpReceiveResponse(shared.get(), std::ptr::null_mut()).map_err(|e| werr_at("recv", e))?;

        let (mut code, mut clen) = (0u32, size_of::<u32>() as u32);
        WinHttpQueryHeaders(shared.get(), WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(), Some(&mut code as *mut u32 as *mut _), &mut clen, std::ptr::null_mut()).map_err(|e| werr_at("status", e))?;

        let mut loc = None;
        if matches!(code, 301 | 302 | 303 | 307 | 308) {
            let mut buf = vec![0u16; 16384];
            let mut blen = (buf.len() * 2) as u32;
            if WinHttpQueryHeaders(shared.get(), WINHTTP_QUERY_LOCATION, PCWSTR::null(), Some(buf.as_mut_ptr() as *mut _), &mut blen, std::ptr::null_mut()).is_ok() {
                let n = (blen as usize / 2).min(buf.len());
                let nul = buf[..n].iter().position(|&c| c == 0).unwrap_or(n);
                let s = String::from_utf16_lossy(&buf[..nul]).trim().to_string();
                if !s.is_empty() { loc = Some(s); }
            }
        }

        let mut out = Vec::new();
        let mut file = match to.filter(|_| (200..300).contains(&code)) { Some(p) => Some(std::fs::File::create(p).map_err(ferr)?), None => None };
        let mut got = 0usize;
        if method != "HEAD" && !matches!(code, 301 | 302 | 303 | 307 | 308) {
            let mut chunk = vec![0u8; 16384];
            loop {
                left_ms(deadline)?;
                let mut n = 0u32;
                WinHttpReadData(shared.get(), chunk.as_mut_ptr() as *mut _, chunk.len() as u32, &mut n).map_err(|e| werr_at("read", e))?;
                if n == 0 { break; }
                got = got.saturating_add(n as usize);
                if got > max { return Err("返回内容过大".into()); }
                let b = &chunk[..n as usize];
                match &mut file { Some(f) => std::io::Write::write_all(f, b).map_err(ferr)?, None => out.extend_from_slice(b) }
            }
        }
        Ok((code as u16, out, loc))
    }
}

/// 把 Location 解析成绝对地址：拒绝控制字符、反斜杠和非 http(s) scheme
pub fn resolve(base: &str, loc: &str) -> Option<String> {
    let l = loc.trim();
    if l.is_empty() || l.contains('\\') || l.chars().any(|c| c.is_control() || c.is_whitespace()) { return None; }
    if is_https(l) || l.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        return (crack(l).is_ok()).then(|| l.to_string());
    }
    let b = crack(base).ok()?;
    if l.starts_with("//") {
        let u = format!("{}:{l}", b.scheme);
        return (crack(&u).is_ok()).then_some(u);
    }
    if !l.starts_with('/') {
        let first = l.split(['/', '?', '#']).next().unwrap_or("");
        if first.contains(':') { return None; }
    }
    if l.starts_with('/') {
        let u = format!("{}{l}", b.origin());
        return (crack(&u).is_ok()).then_some(u);
    }
    let no_frag = l.split('#').next().unwrap_or("");
    let (lp, q) = no_frag.split_once('?').map(|(p, q)| (p, format!("?{q}"))).unwrap_or((no_frag, String::new()));
    // 只有查询或片段时保留原完整路径（含文件名）
    if lp.is_empty() {
        let tail = if q.is_empty() { b.target.clone() } else { format!("{}{q}", b.path_only) };
        let u = format!("{}{tail}", b.origin());
        return (crack(&u).is_ok()).then_some(u);
    }
    let dir = b.path_only.rsplit_once('/').map(|(d, _)| format!("{d}/")).unwrap_or_else(|| "/".into());
    let joined = format!("{dir}{lp}");
    // 只去点段；空段保留，连续斜杠不被折叠
    let mut segs: Vec<&str> = Vec::new();
    for (i, seg) in joined.split('/').enumerate() {
        if i == 0 { continue; }
        match seg {
            "." => {}
            ".." => { if !segs.is_empty() { segs.pop(); } }
            s => segs.push(s),
        }
    }
    let mut path = format!("/{}", segs.join("/"));
    if !path.ends_with('/') && (lp == "." || lp == ".." || lp.ends_with("/.") || lp.ends_with("/..")) { path.push('/'); }
    let u = format!("{}{path}{q}", b.origin());
    (crack(&u).is_ok()).then_some(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(resolve("https://a.com/x/y?q=1", "?q=2").as_deref(), Some("https://a.com/x/y?q=2"));
        assert_eq!(resolve("https://a.com/x/y?q=1", "#top").as_deref(), Some("https://a.com/x/y?q=1"));
        assert_eq!(resolve("https://a.example/d/file?view=1", "#top?view=2").as_deref(), Some("https://a.example/d/file?view=1"));
        assert_eq!(resolve("https://h/a/b", "x/.").as_deref(), Some("https://h/a/x/"));
        assert_eq!(resolve("https://h/a/b", "x/..").as_deref(), Some("https://h/a/"));
        assert_eq!(resolve("https://h/a/b", ".").as_deref(), Some("https://h/a/"));
        assert_eq!(resolve("https://h/a", "..").as_deref(), Some("https://h/"));
        assert_eq!(resolve("https://a.com/d/e", "x//y").as_deref(), Some("https://a.com/d/x//y"));
        assert_eq!(resolve("https://a.com/d/e", "x//").as_deref(), Some("https://a.com/d/x//"));
        assert_eq!(resolve("https://a.com/d/e", "x/./y").as_deref(), Some("https://a.com/d/x/y"));
        assert_eq!(resolve("https://a.com/x/y?q=1", "/z").as_deref(), Some("https://a.com/z"));
        assert_eq!(resolve("https://a.com/x/y", "../z").as_deref(), Some("https://a.com/z"));
        assert_eq!(resolve("https://a.com/x/", "z?q=2").as_deref(), Some("https://a.com/x/z?q=2"));
        assert_eq!(resolve("https://a.com:8443/x", "//cdn.example.com/p").as_deref(), Some("https://cdn.example.com/p"));
        assert_eq!(resolve("https://a.com/x/y", "HTTPS://b.com:443/z").as_deref(), Some("HTTPS://b.com:443/z"));
        assert!(resolve("https://a.com/x", "javascript:alert(1)").is_none());
        assert!(resolve("https://a.com/x", "ftp://a.com/z").is_none());
        assert!(resolve("https://a.com/x", "https://a@evil.com/").is_none());
        assert!(resolve("https://a.com/x", "https://a.com/\r\nx").is_none());
        assert!(crack("https://user:pw@a.com/x").is_err());
        assert!(crack("ftp://a.com/x").is_err());
    }

    #[test]
    fn http_get_redirect_and_cap() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let lines = [
                ("HTTP/1.1 302 Found\r\nLocation: /to\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", "GET /from?a=1 "),
                ("HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello", "GET /to HTTP/"),
                ("HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789", "GET /big "),
                ("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok", "GET /enc?q=%E5%8C%97 HTTP/"),
            ];
            for (resp, first) in lines {
                let (mut s, _) = l.accept().unwrap();
                s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let (mut b, mut k) = (Vec::new(), [0u8; 1024]);
                while !b.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut k).unwrap_or(0);
                    if n == 0 { break; }
                    b.extend_from_slice(&k[..n]);
                }
                assert!(String::from_utf8_lossy(&b).starts_with(first), "{}", String::from_utf8_lossy(&b));
                s.write_all(resp.as_bytes()).unwrap();
            }
        });
        let base = format!("http://127.0.0.1:{port}");
        let r = send(&Req { method: "GET", url: &format!("{base}/from?a=1"), headers: &[], body: None, max: 1024, connect_ms: 3000, secs: 10, redirects: 5 }, &|_| true).unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"hello".as_slice()));
        let over = send(&Req { method: "GET", url: &format!("{base}/big"), headers: &[], body: None, max: 5, connect_ms: 3000, secs: 10, redirects: 0 }, &|_| true);
        assert!(over.is_err());
        let enc = send(&Req { method: "GET", url: &format!("{base}/enc?q=%E5%8C%97"), headers: &[], body: None, max: 1024, connect_ms: 3000, secs: 10, redirects: 0 }, &|_| true).unwrap();
        assert_eq!(enc.body, b"ok");
        srv.join().unwrap();
    }

    #[test]
    fn redirect_headers_by_origin() {
        use std::io::{Read, Write};
        fn one(l: &std::net::TcpListener, resp: &str) -> String {
            let (mut s, _) = l.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let (mut b, mut k) = (Vec::new(), [0u8; 1024]);
            while !b.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut k).unwrap_or(0);
                if n == 0 { break; }
                b.extend_from_slice(&k[..n]);
            }
            s.write_all(resp.as_bytes()).unwrap();
            String::from_utf8_lossy(&b).into_owned()
        }
        let lb = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port_b = lb.local_addr().unwrap().port();
        let hb = std::thread::spawn(move || one(&lb, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").to_ascii_lowercase());

        let la = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port_a = la.local_addr().unwrap().port();
        let resp_redir_b = format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{port_b}/landed-cross\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        let ha = std::thread::spawn(move || {
            let r1 = one(&la, "HTTP/1.1 302 Found\r\nLocation: /landed-same\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            let r2 = one(&la, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let r3 = one(&la, &resp_redir_b);
            [r1.to_ascii_lowercase(), r2.to_ascii_lowercase(), r3.to_ascii_lowercase()]
        });

        let headers = [("Authorization", "Bearer secret"), ("Cookie", "a=b"), ("Proxy-Authorization", "px"), ("X-Keep", "yes")];
        let base = format!("http://127.0.0.1:{port_a}");
        let same = send(&Req { method: "GET", url: &format!("{base}/from-same"), headers: &headers, body: None, max: 1024, connect_ms: 3000, secs: 10, redirects: 5 }, &|_| true).unwrap();
        assert_eq!(same.body, b"ok");
        let cross = send(&Req { method: "GET", url: &format!("{base}/from-cross"), headers: &headers, body: None, max: 1024, connect_ms: 3000, secs: 10, redirects: 5 }, &|_| true).unwrap();
        assert_eq!(cross.body, b"ok");

        let a = ha.join().unwrap();
        let b = hb.join().unwrap();
        for first in [&a[0], &a[2]] { assert!(first.contains("authorization: bearer secret") && first.contains("cookie: a=b"), "{first}"); }
        assert!(a[1].contains("authorization: bearer secret") && a[1].contains("cookie: a=b"), "同源应保留: {}", a[1]);
        for bad in ["authorization:", "cookie:", "proxy-authorization:"] { assert!(!b.contains(bad), "跨源不应带 {bad}: {b}"); }
        assert!(b.contains("x-keep: yes"), "{b}");
    }

    #[test]
    fn head_303_stays_head() {
        use std::io::{Read, Write};
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let srv = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for resp in [
                "HTTP/1.1 303 See Other\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                "HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\nConnection: close\r\n\r\n",
            ] {
                let (mut s, _) = l.accept().unwrap();
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let (mut b, mut k) = (Vec::new(), [0u8; 1024]);
                while !b.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut k).unwrap_or(0);
                    if n == 0 { break; }
                    b.extend_from_slice(&k[..n]);
                }
                lines.push(String::from_utf8_lossy(&b).lines().next().unwrap_or("").to_string());
                s.write_all(resp.as_bytes()).unwrap();
            }
            lines
        });
        let r = send(&Req { method: "HEAD", url: &format!("http://127.0.0.1:{port}/first"), headers: &[], body: None, max: 16, connect_ms: 2000, secs: 10, redirects: 5 }, &|_| true).unwrap();
        let lines = srv.join().unwrap();
        assert_eq!(r.status, 200);
        assert!(lines[0].starts_with("HEAD /first ") && lines[1].starts_with("HEAD /next "), "{lines:?}");
    }

    #[test]
    fn deadline_covers_headers_and_body() {
        use std::io::{Read, Write};
        let read_head = |s: &mut std::net::TcpStream| {
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let (mut b, mut k) = (Vec::new(), [0u8; 1024]);
            while !b.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut k).unwrap_or(0);
                if n == 0 { break; }
                b.extend_from_slice(&k[..n]);
            }
        };
        let lh = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let ph = lh.local_addr().unwrap().port();
        let hh = std::thread::spawn(move || {
            let (mut s, _) = lh.accept().unwrap();
            read_head(&mut s);
            std::thread::sleep(Duration::from_millis(1600));
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let t = Instant::now();
        let r = send(&Req { method: "GET", url: &format!("http://127.0.0.1:{ph}/slow-head"), headers: &[], body: None, max: 1024, connect_ms: 2000, secs: 1, redirects: 0 }, &|_| true);
        assert!(r.is_err() && t.elapsed() < Duration::from_millis(1450), "延迟响应头不应突破总时限: {:?} {:?}", r.err(), t.elapsed());
        hh.join().unwrap();

        let lb = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let pb = lb.local_addr().unwrap().port();
        let hb = std::thread::spawn(move || {
            let (mut s, _) = lb.accept().unwrap();
            read_head(&mut s);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n01234");
            std::thread::sleep(Duration::from_millis(1600));
            let _ = s.write_all(b"56789");
        });
        let t = Instant::now();
        let r = send(&Req { method: "GET", url: &format!("http://127.0.0.1:{pb}/slow-body"), headers: &[], body: None, max: 1024, connect_ms: 2000, secs: 1, redirects: 0 }, &|_| true);
        assert!(r.is_err() && t.elapsed() < Duration::from_millis(1450), "延迟正文不应突破总时限: {:?} {:?}", r.err(), t.elapsed());
        hb.join().unwrap();
    }
}
