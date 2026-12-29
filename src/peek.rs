//! 抓窗口画面的子进程（deskglaze.exe --shots）。抓的时候要等那个窗口自己画，它没响应就一直等下去，
//! 在自己进程里没法中断；放到子进程里，等太久就把子进程结束掉，别的窗口接着抓。
//! 协议（管道，小端）：子进程先发 HELLO；父 → 子每次 16 字节：记号、第几次、窗口；
//! 子 → 父：记号、第几次、宽、高，后面是缩好的像素，没抓到时宽高都是 0。画面只走管道，不落盘。
use crate::tasks::{SHOT_H, SHOT_W};
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub type Shot = (u32, u32, Vec<u8>);
const HELLO: &[u8; 8] = b"DGSHOT1\n";
const MARK: u32 = 0x5348_4744;
/// 子进程闲这么久就自己退出
const IDLE: Duration = Duration::from_secs(8);
/// 启动、抓一帧最多各等多久，到了就结束子进程
const LIMIT: Duration = Duration::from_secs(2);
/// 接连这么多次刚启动就断了，先不用子进程，过一阵再试
const BAD: u32 = 3;
const REST: Duration = Duration::from_secs(600);

fn num(i: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0; 4];
    i.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}
fn put_ask(o: &mut impl Write, n: u32, h: isize) -> std::io::Result<()> {
    let mut b = [0; 16];
    b[..4].copy_from_slice(&MARK.to_le_bytes());
    b[4..8].copy_from_slice(&n.to_le_bytes());
    b[8..].copy_from_slice(&(h as i64).to_le_bytes());
    o.write_all(&b)?;
    o.flush()
}
fn get_ask(i: &mut impl Read) -> std::io::Result<(u32, isize)> {
    let mut b = [0; 16];
    i.read_exact(&mut b)?;
    if b[..4] != MARK.to_le_bytes() { return Err(std::io::ErrorKind::InvalidData.into()); }
    Ok((u32::from_le_bytes(b[4..8].try_into().unwrap()), i64::from_le_bytes(b[8..].try_into().unwrap()) as isize))
}
fn put_shot(o: &mut impl Write, n: u32, s: &Option<Shot>) -> std::io::Result<()> {
    let (w, h, px) = s.as_ref().map_or((0, 0, &[][..]), |s| (s.0, s.1, &s.2[..]));
    for x in [MARK, n, w, h] { o.write_all(&x.to_le_bytes())?; }
    o.write_all(px)?;
    o.flush()
}
/// 大小不对的不读：先核对宽高，再按它们算出要读多少
fn get_shot(i: &mut impl Read) -> std::io::Result<(u32, Option<Shot>)> {
    let (mark, n, w, h) = (num(i)?, num(i)?, num(i)?, num(i)?);
    let none = (w, h) == (0, 0);
    if mark != MARK || !none && !((1..=SHOT_W).contains(&w) && (1..=SHOT_H).contains(&h)) { return Err(std::io::ErrorKind::InvalidData.into()); }
    if none { return Ok((n, None)); }
    let mut px = vec![0; (w * h * 4) as usize];
    i.read_exact(&mut px)?;
    Ok((n, Some((w, h, px))))
}

/// 子进程入口。闲够了、主程序退出（管道断开）就结束
pub fn child() {
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThreadId, TerminateProcess};
    use windows::Win32::UI::WindowsAndMessaging::*;
    // 另一个线程可能正卡在那个窗口上，不做清理直接走
    let quit = || unsafe { let _ = TerminateProcess(GetCurrentProcess(), 0); };
    // 系统见新启动的程序还没开始收消息，会把鼠标变成忙碌的样子；收过一条就好了
    unsafe {
        let mut m = MSG::default();
        // 先看一眼，线程才有消息队列
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        if PostThreadMessageW(GetCurrentThreadId(), WM_NULL, Default::default(), Default::default()).is_ok() { let _ = GetMessageW(&mut m, None, 0, 0); }
    }
    let mut o = std::io::stdout().lock();
    if o.write_all(HELLO).and_then(|_| o.flush()).is_err() { return; }
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let mut i = std::io::stdin().lock();
        while let Ok(a) = get_ask(&mut i) { if tx.send(a).is_err() { break; } }
        quit();
    });
    while let Ok((n, h)) = rx.recv_timeout(IDLE) {
        if put_shot(&mut o, n, &crate::tasks::snapshot(h)).is_err() { break; }
    }
    quit();
}

/// 一个子进程。丢掉就结束它
struct Kid { id: u32, c: Child, to: ChildStdin, rx: Receiver<(u32, Option<Shot>)>, gone: Arc<AtomicBool> }
// 不等它真的退出：卡在系统里时可能要一会儿
impl Drop for Kid { fn drop(&mut self) { let _ = self.c.kill(); } }

/// 闲着的子进程和启动它们的办法。同时最多几个由 tasks::Shooter 的线程数决定
pub struct Pool { cmd: Box<dyn Fn() -> std::io::Result<Command> + Send + Sync>, idle: Arc<Mutex<Vec<Kid>>>, active: Mutex<usize>, ready: std::sync::Condvar, next: AtomicU32, /** 接连几次没启动成、从何时起先不用 */ bad: Mutex<(u32, Option<Instant>)>, limit: Duration }
/// Off：用不了子进程
#[derive(Debug, PartialEq)]
enum Got { Shot(Option<Shot>), Late, Off }
impl Pool {
    fn new(limit: Duration, cmd: impl Fn() -> std::io::Result<Command> + Send + Sync + 'static) -> Pool { Pool { cmd: Box::new(cmd), idle: Default::default(), active: Default::default(), ready: Default::default(), next: AtomicU32::new(1), bad: Default::default(), limit } }
    fn open(&self) -> Option<Kid> {
        use std::os::windows::process::CommandExt;
        // 0x0800_0000：不要控制台窗口
        let mut c = (self.cmd)().and_then(|mut c| c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).creation_flags(0x0800_0000).spawn()).ok()?;
        let (to, mut from) = (c.stdin.take()?, c.stdout.take()?);
        let (id, gone, idle) = (self.next.fetch_add(1, SeqCst), Arc::new(AtomicBool::new(false)), self.idle.clone());
        let (hi, ready) = channel();
        let (tx, rx) = channel();
        let kid = Kid { id, c, to, rx, gone: gone.clone() };
        std::thread::Builder::new().stack_size(128 * 1024).spawn(move || {
            let mut b = [0; 1];
            let mut head = Vec::new();
            while !head.ends_with(HELLO) && head.len() < 1024 && from.read_exact(&mut b).is_ok() { head.push(b[0]); }
            if head.ends_with(HELLO) && hi.send(()).is_ok() { while let Ok(s) = get_shot(&mut from) { if tx.send(s).is_err() { break; } } }
            drop(tx);
            // 闲够了自己退的：从闲着的里面拿掉
            let mut v = idle.lock().unwrap();
            gone.store(true, SeqCst);
            v.retain(|k| k.id != id);
        }).ok()?;
        ready.recv_timeout(self.limit).ok().map(|_| kid)
    }
    fn fail(&self) {
        let mut b = self.bad.lock().unwrap();
        b.0 += 1;
        if b.0 >= BAD { if !cfg!(test) { crate::config::log("抓预览的子进程一直起不来，先在主程序里抓"); } *b = (0, Some(Instant::now())); }
    }
    fn resting(&self) -> bool { self.bad.lock().unwrap().1.is_some_and(|t| t.elapsed() < REST) }
    /// 抓一帧，以及那个窗口用了多久（不算启动子进程的时间）
    fn ask(&self, h: isize) -> (Got, Duration) {
        // 两个抓图线程常同时醒来。给快窗口一帧时间归还进程，避免两张大位图同时驻留。
        // 只等一次，慢窗口或无响应窗口仍然可由独立进程并行处理。
        let mut count = self.active.lock().unwrap();
        if *count != 0 {
            count = self.ready.wait_timeout(count, Duration::from_millis(16)).unwrap().0;
        }
        *count += 1;
        drop(count);
        let result = self.capture(h);
        *self.active.lock().unwrap() -= 1;
        self.ready.notify_one();
        result
    }
    fn capture(&self, h: isize) -> (Got, Duration) {
        loop {
            if self.resting() { return (Got::Off, Duration::ZERO); }
            let old = self.idle.lock().unwrap().pop();
            let fresh = old.is_none();
            let Some(mut k) = old.or_else(|| self.open()) else { self.fail(); return (Got::Off, Duration::ZERO) };
            let (n, t) = (self.next.fetch_add(1, SeqCst), Instant::now());
            let r = put_ask(&mut k.to, n, h).map_err(|_| RecvTimeoutError::Disconnected).and_then(|_| k.rx.recv_timeout(self.limit));
            match r {
                Ok((m, s)) if m == n => {
                    *self.bad.lock().unwrap() = (0, None);
                    let mut v = self.idle.lock().unwrap();
                    // 第二个助手只为慢窗口并行解围，空闲时仅保留一个热进程。
                    v.retain(|kid| !kid.gone.load(SeqCst));
                    if v.is_empty() && !k.gone.load(SeqCst) { v.push(k); }
                    return (Got::Shot(s), t.elapsed());
                }
                Err(RecvTimeoutError::Timeout) => return (Got::Late, t.elapsed()),
                // 留着的那个刚好闲够了退出：换个新的再来。刚启动的就断了，多半是这个窗口的事，这次不抓
                _ if !fresh => {}
                _ => { self.fail(); return (Got::Shot(None), t.elapsed()); }
            }
        }
    }
}

static POOL: std::sync::LazyLock<Pool> = std::sync::LazyLock::new(|| Pool::new(LIMIT, || { let mut c = Command::new(std::env::current_exe()?); c.arg("--shots"); Ok(c) }));
/// 抓一帧，以及那个窗口用了多久。子进程起不来时在这里直接抓
pub fn take(h: isize) -> (Option<Shot>, Duration) {
    let here = || { let t = Instant::now(); let s = crate::tasks::snapshot(h); (s, t.elapsed()) };
    // 测试程序不认识 --shots
    if cfg!(test) { return here(); }
    match POOL.ask(h) { (Got::Shot(s), d) => (s, d), (Got::Late, d) => (None, d), (Got::Off, _) => here() }
}
/// 预览关了，闲着的都不留
pub fn close() { let v = std::mem::take(&mut *POOL.idle.lock().unwrap()); drop(v); }

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    #[test]
    fn protocol() {
        let mut b = vec![];
        put_ask(&mut b, 7, -5).unwrap();
        assert_eq!((b.len(), get_ask(&mut &b[..]).unwrap()), (16, (7, -5)));
        b[0] ^= 1;
        assert!(get_ask(&mut &b[..]).is_err());
        let s = Some((3, 2, vec![9u8; 24]));
        let mut b = vec![];
        put_shot(&mut b, 1, &s).unwrap();
        put_shot(&mut b, 2, &None).unwrap();
        let mut r = &b[..];
        assert_eq!((get_shot(&mut r).unwrap(), get_shot(&mut r).unwrap()), ((1, s), (2, None)));
        assert!(get_shot(&mut r).is_err() && get_shot(&mut &b[..30]).is_err());
        // 记号不对、宽高过大或只有一个是 0：不分配内存就拒绝
        for (at, v) in [(0, 1), (8, SHOT_W + 1), (12, SHOT_H + 1), (8, u32::MAX), (12, 0)] {
            let mut c = b.clone();
            c[at..at + 4].copy_from_slice(&v.to_le_bytes());
            assert_eq!(get_shot(&mut &c[..]).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        }
    }

    const ENV: &str = "DESKGLAZE_TEST_SHOTS";
    /// 不是测试：下面的测试把测试程序自己当子进程启动，从这里进去
    #[test]
    fn child_entry() {
        match std::env::var(ENV).as_deref() { Ok("real") => child(), Ok("dies") => std::process::exit(3), _ => {} }
    }
    fn pool(kind: &'static str, limit: u64) -> (Arc<Pool>, Arc<AtomicU32>) {
        let n = Arc::new(AtomicU32::new(0));
        let m = n.clone();
        (Arc::new(Pool::new(Duration::from_millis(limit), move || {
            m.fetch_add(1, SeqCst);
            let mut c = Command::new(std::env::current_exe()?);
            c.args(["--exact", "peek::tests::child_entry", "--nocapture"]).env(ENV, kind);
            Ok(c)
        })), n)
    }
    /// 自己的窗口，在自己的线程上；stuck 的不处理消息
    fn window(stuck: bool) -> (isize, std::sync::mpsc::Sender<()>, std::thread::JoinHandle<()>) {
        let (tx, rx) = channel();
        let (end, over) = channel::<()>();
        let t = std::thread::spawn(move || unsafe {
            unsafe extern "system" fn proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let class = w!("DeskGlazePeekFixture");
            let _ = RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(proc), lpszClassName: class, hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as _), ..Default::default() });
            let h = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, class, w!("deskglaze peek fixture"), WS_OVERLAPPEDWINDOW, 80, 80, 640, 480, None, None, None, None).unwrap();
            let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(h);
            tx.send(h.0 as isize).unwrap();
            while over.try_recv().is_err() {
                let mut m = MSG::default();
                if !stuck { while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); } }
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = DestroyWindow(h);
        });
        (rx.recv().unwrap(), end, t)
    }
    fn idle(p: &Pool) -> usize { p.idle.lock().unwrap().len() }

    /// 真的子进程、自己的窗口：两个同时卡住，各自到时结束，别的窗口接着抓
    #[test]
    fn stuck_windows_do_not_stop_the_others() {
        let _lock = crate::fx::z_test_lock();
        let (p, n) = pool("real", 1500);
        let (ok, ok_end, ok_t) = window(false);
        let (a, a_end, a_t) = window(true);
        let (b, b_end, b_t) = window(true);
        let good = |g: &Got| matches!(g, Got::Shot(Some((w, h, px))) if *w > 16 && *h > 16 && px.len() == (w * h * 4) as usize);
        let (g, _) = p.ask(ok);
        assert!(good(&g), "{:?}", matches!(g, Got::Off));
        // 用过的接着用
        assert!(good(&p.ask(ok).0) && n.load(SeqCst) == 1 && idle(&p) == 1);
        let two: Vec<_> = [a, b].into_iter().map(|h| { let p = p.clone(); std::thread::spawn(move || p.ask(h)) }).collect();
        for t in two {
            let (g, d) = t.join().unwrap();
            assert!(g == Got::Late && d >= p.limit && d < p.limit * 3, "{d:?}");
        }
        assert_eq!((idle(&p), n.load(SeqCst)), (0, 2));
        // 卡住的已经结束，换新的照样抓
        assert!(good(&p.ask(ok).0) && n.load(SeqCst) == 3 && !p.resting());
        // 留着的自己没了：先从闲着的里面拿掉，下次再启动一个
        let _ = p.idle.lock().unwrap()[0].c.kill();
        let t = Instant::now();
        while idle(&p) > 0 { assert!(t.elapsed().as_secs() < 5); std::thread::sleep(Duration::from_millis(5)); }
        assert!(good(&p.ask(ok).0) && n.load(SeqCst) == 4);
        for e in [a_end, b_end, ok_end] { let _ = e.send(()); }
        for t in [a_t, b_t, ok_t] { t.join().unwrap(); }
    }
    /// 管道断了（主程序没了），正卡着的子进程也退出
    #[test]
    fn child_leaves_with_its_parent() {
        let _lock = crate::fx::z_test_lock();
        let (p, _) = pool("real", 5000);
        let (a, end, t) = window(true);
        let mut k = p.open().unwrap();
        put_ask(&mut k.to, 1, a).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(k.c.try_wait().unwrap().is_none());
        let (nul, s) = (Command::new("cmd").args(["/c", "exit"]).stdin(Stdio::piped()).creation(), Instant::now());
        drop(std::mem::replace(&mut k.to, nul));
        while k.c.try_wait().unwrap().is_none() { assert!(s.elapsed().as_secs() < 5, "没有退出"); std::thread::sleep(Duration::from_millis(5)); }
        let _ = end.send(());
        t.join().unwrap();
    }
    trait Stdin { fn creation(&mut self) -> ChildStdin; }
    impl Stdin for Command { fn creation(&mut self) -> ChildStdin { use std::os::windows::process::CommandExt; self.creation_flags(0x0800_0000).spawn().unwrap().stdin.take().unwrap() } }

    #[test]
    fn gives_up_when_it_cannot_start() {
        let p = Pool::new(Duration::from_millis(500), || Err(std::io::ErrorKind::NotFound.into()));
        for _ in 0..BAD { assert!(!p.resting() && p.ask(1).0 == Got::Off); }
        assert!(p.resting());
        // 启动了马上就断的也一样，而且歇着时不再启动
        let (p, n) = pool("dies", 5000);
        for _ in 0..BAD + 5 { assert_eq!(p.ask(1).0, Got::Off); }
        assert_eq!(n.load(SeqCst), BAD);
        // 歇够了再试
        p.bad.lock().unwrap().1 = Instant::now().checked_sub(REST);
        assert!(!p.resting());
    }
}
