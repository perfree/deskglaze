//! 真正的液态玻璃：实时取得屏幕画面，在显卡上按凸透镜折射后显示在玻璃区域。
//! 系统自带的背景模糊只能整块模糊，做不出边缘弯折，所以要自己捕获画面。
//! 玻璃折射的画面里不能有我们自己，但截图、录屏、会议共享屏幕时又必须能看到我们，所以分两路：
//! 系统的屏幕捕获只用来判断哪里变了；真正取景走放大镜接口，它可以只对自己排除指定的窗口。
//! 独立线程；玻璃后面的画面没变就不重画；没有可见的玻璃时停止捕获。
use crate::config::log;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{s, Interface, Result};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::*;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::System::WinRT::Direct3D11::*;
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Magnification::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// 设备与交换链可以跨线程使用；立即上下文只在本模块的线程里用
#[derive(Clone)]
struct Free<T>(T);
unsafe impl<T> Send for Free<T> {}

/// 叫醒取景线程的信号。开关、取景线程、系统的捕获回调各拿一份，最后一个用完才关掉
struct Bell(isize);
impl Bell {
    fn new() -> Result<Bell> { Ok(Bell(unsafe { CreateEventW(None, false, true, None)? }.0 as isize)) }
    fn ring(&self) { unsafe { let _ = SetEvent(self.at()); } }
    fn at(&self) -> HANDLE { HANDLE(self.0 as _) }
}
impl Drop for Bell { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.at()); } } }

struct Core { dev: Free<ID3D11Device>, wake: Arc<Bell>, gen: usize, ui: isize }
/// 一块玻璃：窗口位置（屏幕物理像素）、窗口内的圆角矩形、模糊强度
#[derive(Clone)]
struct Slot { id: usize, x: i32, y: i32, w: i32, h: i32, shapes: Vec<([f32; 4], f32)>, blur: f32, scale: f32, chain: Free<IDXGISwapChain1>, on: bool, dirty: bool, epoch: u64, first_frame: FirstFrame }

/// 只有要求等待首帧的面板才延后切换画刷。尺寸改变时交换链要重新分配。
#[derive(Clone, Copy, Default)]
struct FirstFrame {
    notify: Option<usize>,
    pending: bool,
    /// 只等第一帧。能拖动大小的面板若每次都等，会在模糊与折射之间来回闪
    once: bool,
}

impl FirstFrame {
    fn resize(&mut self) { self.pending = self.notify.is_some(); }

    // 正在取景时布局可能又变了，这次提交不能解除新布局的等待。
    fn presented(&mut self, dirty: bool) -> Option<usize> {
        if dirty || !self.pending { return None; }
        self.pending = false;
        if self.once { self.notify.take() } else { self.notify }
    }
}

static CORE: Mutex<Option<Core>> = Mutex::new(None);
static SLOTS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
static NEXT: AtomicUsize = AtomicUsize::new(1);
/// 自检统计：捕获到的帧数、实际重画的次数
pub static SEEN: AtomicU32 = AtomicU32::new(0);
pub static DREW: AtomicU32 = AtomicU32::new(0);

/// 取景时要略过的窗口（我们自己的）
static KIN: Mutex<Vec<isize>> = Mutex::new(Vec::new());
pub fn hide(h: HWND, on: bool) {
    let mut v = KIN.lock().unwrap();
    v.retain(|x| *x != h.0 as isize);
    if on { v.push(h.0 as isize); }
}

pub fn on() -> bool { CORE.lock().unwrap().is_some() }
/// 我们自己的面板正在淡入淡出、滑动：这一小会儿屏幕上的变化是自己造成的，不必重新取景。
/// 取景要系统把整个画面另外合成一遍，动画途中反复取会让系统掉帧；停稳后会补看一次
static HUSH: Mutex<Option<Instant>> = Mutex::new(None);
/// 最快的那块屏的刷新率
pub static HZ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(60);
/// 两次重画玻璃至少隔多久：比一帧短一点，免得刚好错过
fn least_gap(hz: u32, saver: bool) -> Duration { Duration::from_micros(900_000 / if saver { 60 } else { hz.clamp(60, 240) } as u64) }
pub fn hush() { if on() { *HUSH.lock().unwrap() = Some(Instant::now() + Duration::from_millis(90)); } }
fn hushed() -> bool { HUSH.lock().unwrap().is_some_and(|t| Instant::now() < t) }
/// 折射强度，百分之几；100 是原来的样子
static POWER: AtomicU32 = AtomicU32::new(100);
pub fn power() -> f32 { POWER.load(Relaxed) as f32 / 100.0 }
pub fn set_power(v: f32) {
    let v = (v * 100.0).round() as u32;
    if POWER.swap(v, Relaxed) == v { return; }
    // 窗口后面的画面没变也要重画一遍
    SLOTS.lock().unwrap().iter_mut().for_each(|s| s.dirty = true);
    wake();
}
fn wake() { if let Some(c) = &*CORE.lock().unwrap() { c.wake.ring(); } }

/// 开关；返回是否成功
pub fn set(want: bool, ui: HWND) -> bool {
    if want == on() { return true; }
    if !want {
        // 先清掉再叫醒，而且一直拿着锁：反过来的话线程可能抢先醒来，见还开着又睡下去，
        // 从此没人叫它，线程和显卡设备就一直留着。拿着锁它也来不及先关掉信号
        let mut c = CORE.lock().unwrap();
        if let Some(c) = c.take() { c.wake.ring(); }
        return true;
    }
    let make = || -> Result<Core> {
        let mut dev = None;
        unsafe {
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?;
            let dev = dev.ok_or_else(windows::core::Error::empty)?;
            Ok(Core { dev: Free(dev), wake: Arc::new(Bell::new()?), gen: NEXT.fetch_add(1, Relaxed), ui: ui.0 as isize })
        }
    };
    match make() {
        Ok(c) => {
            let (dev, bell, gen) = (c.dev.clone(), c.wake.clone(), c.gen);
            *CORE.lock().unwrap() = Some(c);
            let ok = std::thread::Builder::new().name("lens".into()).spawn(move || {
                let dev = dev;
                unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
                if !cfg!(feature = "shot") { guard(&mark()); }
                let alive = || CORE.lock().unwrap().as_ref().is_some_and(|c| c.gen == gen);
                let gone = || unsafe { dev.0.GetDeviceRemovedReason() }.is_err();
                let nap = |d: Duration| { let t = Instant::now(); while alive() && t.elapsed() < d { std::thread::sleep(Duration::from_millis(50)); } };
                if let Err(e) = keep(&bell, || run(&dev.0, &bell, gen), alive, gone, nap) {
                    log(&format!("液态玻璃停止: {e}"));
                    let mut c = CORE.lock().unwrap();
                    if c.as_ref().is_some_and(|c| c.gen == gen) {
                        let ui = c.take().unwrap().ui;
                        unsafe { let _ = PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_LENS), LPARAM(0)); }
                    }
                }
                spared();
            }).is_ok();
            if !ok { *CORE.lock().unwrap() = None; }
            ok
        }
        Err(e) => { log(&format!("液态玻璃不可用: {e}")); false }
    }
}

/// 取景出错后隔多久再试。刚登录、正在切换显示器时系统会临时拒绝，过一会儿就好
const AGAIN: [Duration; 6] = [Duration::from_millis(300), Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4), Duration::from_secs(8), Duration::from_secs(15)];
/// 好好跑了这么久才又出错的，算新的一次，重新数
const STEADY: Duration = Duration::from_secs(60);
/// 一直取景，出错就过会儿再来。关掉了返回 Ok；显卡设备没了、试够次数还不行返回最后的错误。
/// 每次都先摇一下铃：上一次出错前已经把信号用掉了，重来时还没开始捕获，桌面和玻璃都不动的话
/// 再没有别的事会叫醒它，玻璃就一直不回来
fn keep(bell: &Bell, mut run: impl FnMut() -> Result<()>, alive: impl Fn() -> bool, gone: impl Fn() -> bool, mut nap: impl FnMut(Duration)) -> Result<()> {
    let mut n = 0;
    loop {
        let t = Instant::now();
        bell.ring();
        let Err(e) = run() else { return Ok(()) };
        if !alive() { return Ok(()); }
        if t.elapsed() > STEADY { n = 0; }
        let Some(d) = AGAIN.get(n).filter(|_| !gone()) else { return Err(e) };
        n += 1;
        // 测试也写同一份日志，别留下假的出错记录
        if !cfg!(test) { log(&format!("液态玻璃取景出错，{} 毫秒后重试: {e}", d.as_millis())); }
        nap(*d);
        if !alive() { return Ok(()); }
    }
}

// ---------- 系统组件崩溃 ----------
// 取景要用系统的放大镜接口，有的电脑上它会在自己内部访问非法地址，把我们一起带走（#116），我们拦不住。
// 能做的是留个记号：下次启动先关掉液态玻璃，不然每次一启动就崩，连设置都打不开。

fn mark() -> std::path::PathBuf { crate::config::dir().join("lens.crash") }
/// 记号文件的路径，提前备好：崩溃途中不能再分配内存
static MARK: std::sync::OnceLock<Vec<u16>> = std::sync::OnceLock::new();
thread_local! {
    /// 是不是取景的线程；刚才有没有留过记号
    static MINE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// 异常一发生就会来这里，这时还不知道有没有人接得住。接住了的由 spared 撤掉记号
unsafe extern "system" fn fault(p: *mut windows::Win32::System::Diagnostics::Debug::EXCEPTION_POINTERS) -> i32 {
    use windows::Win32::Storage::FileSystem::*;
    let bad = !p.is_null() && !(*p).ExceptionRecord.is_null() && matches!((*(*p).ExceptionRecord).ExceptionCode, EXCEPTION_ACCESS_VIOLATION | EXCEPTION_IN_PAGE_ERROR | EXCEPTION_ILLEGAL_INSTRUCTION);
    if bad && MINE.try_with(|m| m.get()).unwrap_or(false) {
        if let Some(f) = MARK.get() {
            if let Ok(h) = CreateFileW(windows::core::PCWSTR(f.as_ptr()), GENERIC_WRITE.0, FILE_SHARE_READ, None, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, None) { let _ = CloseHandle(h); }
            let _ = HIT.try_with(|h| h.set(true));
        }
    }
    // 接着按原来的办法处理
    0
}
/// 看住当前这个线程
fn guard(f: &std::path::Path) {
    use std::os::windows::ffi::OsStrExt;
    let _ = MARK.set(f.as_os_str().encode_wide().chain([0]).collect());
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe { windows::Win32::System::Diagnostics::Debug::AddVectoredExceptionHandler(0, Some(fault)); });
    MINE.set(true);
}
/// 还活着：刚才的异常有人接住了，不算
fn spared() { if HIT.replace(false) { let _ = std::fs::remove_file(mark()); } }

/// 液态玻璃让程序崩溃过，还没处理
pub fn fell() -> bool { mark().exists() }
/// 这次启动时因为崩溃过而关掉了
static OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub fn was_off() -> bool { OFF.load(Relaxed) }
/// 启动时、开玻璃之前：上次是它崩的就关掉。没存下来就留着记号，下次照样先关
pub fn recover(c: &mut crate::config::Config) -> bool {
    if cfg!(feature = "shot") || !fell() { return false; }
    let was = std::mem::replace(&mut c.lens, false);
    if !was || c.save() { let _ = std::fs::remove_file(mark()); }
    if was { log("上次液态玻璃取景时系统组件崩溃，已关闭液态玻璃"); }
    OFF.store(was, Relaxed);
    was
}

/// 界面线程持有的一块玻璃
pub struct Pane { id: usize, pub chain: IDXGISwapChain1 }
impl Pane {
    pub fn new(scale: f32) -> Option<Pane> {
        let dev = CORE.lock().unwrap().as_ref()?.dev.clone().0;
        let chain = unsafe {
            let f: IDXGIFactory2 = dev.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.GetParent().ok()?;
            f.CreateSwapChainForComposition(&dev, &DXGI_SWAP_CHAIN_DESC1 { Width: 8, Height: 8, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2, SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, ..Default::default() }, None)
        };
        let chain = chain.map_err(|e| log(&format!("液态玻璃画布: {e}"))).ok()?;
        let id = NEXT.fetch_add(1, Relaxed);
        SLOTS.lock().unwrap().push(Slot { id, x: 0, y: 0, w: 0, h: 0, shapes: vec![], blur: 1.0, scale, chain: Free(chain.clone()), on: false, dirty: false, epoch: 0, first_frame: FirstFrame::default() });
        Some(Pane { id, chain })
    }
    fn edit(&self, f: impl FnOnce(&mut Slot) -> bool) {
        let hit = SLOTS.lock().unwrap().iter_mut().find(|s| s.id == self.id).is_some_and(|s| { let d = f(s); s.dirty |= d; d });
        if hit { wake(); }
    }
    pub fn place(&self, x: i32, y: i32, w: i32, h: i32) {
        self.edit(|s| {
            let changed = (s.x, s.y, s.w, s.h) != (x, y, w, h);
            if (s.w, s.h) != (w, h) {
                s.first_frame.resize();
                // place 和 shapes 分两次更新。等新裁剪区域到达再按新尺寸取景。
                if s.first_frame.pending { s.shapes.clear(); }
            }
            (s.x, s.y, s.w, s.h) = (x, y, w, h);
            changed
        });
    }
    /// 窗口尺寸变化前登记。消息只负责唤醒，是否可以用画刷由各自的 Slot 决定。
    pub fn notify_on_present(&self, note: usize, once: bool) {
        if let Some(s) = SLOTS.lock().unwrap().iter_mut().find(|s| s.id == self.id) {
            (s.first_frame.notify, s.first_frame.once) = (Some(note), once);
        }
    }
    /// 复用隐藏缓存窗口时强制重新等待当前位置的首帧取景，避免闪烁旧屏幕背景
    pub fn reset_first_frame(&self) {
        self.edit(|s| {
            s.epoch = s.epoch.wrapping_add(1);
            s.first_frame.resize();
            s.shapes.clear();
            true
        });
    }
    /// 圆角矩形用窗口内的物理像素表示；blur 0..1。返回是否可以切到折射画刷。
    pub fn shapes(&self, v: Vec<([f32; 4], f32)>, blur: f32) -> bool {
        let mut ready = false;
        self.edit(|s| {
            ready = !s.first_frame.pending;
            let changed = s.shapes != v || s.blur != blur;
            s.shapes = v;
            s.blur = blur;
            changed
        });
        ready
    }
    pub fn show(&self, on: bool) { self.edit(|s| { let d = s.on != on; s.on = on; d }); }
    /// 自检：读回玻璃的像素（宽, 高, BGRA）
    #[cfg(feature = "shot")]
    pub fn read(&self) -> Option<(u32, u32, Vec<u8>)> {
        let (tx, rx) = std::sync::mpsc::channel();
        *GRAB.lock().unwrap() = Some((self.id, tx));
        self.edit(|_| true);
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }
}
impl Drop for Pane { fn drop(&mut self) { SLOTS.lock().unwrap().retain(|s| s.id != self.id); wake(); } }
#[cfg(feature = "shot")]
#[allow(clippy::type_complexity)]
static GRAB: Mutex<Option<(usize, std::sync::mpsc::Sender<(u32, u32, Vec<u8>)>)>> = Mutex::new(None);

// ---------- 显卡 ----------

/// 边缘一圈按圆弧截面的透镜向内折射，红绿蓝折射率略有不同；光从左上来，亮边随法线变化
const SHADER: &str = r#"
Texture2D t : register(t0); SamplerState s : register(s0);
cbuffer C : register(b0) { float4 box; float2 off; float2 tex; float rad; float band; float push; float lod; };
float4 vs(uint i : SV_VertexID) : SV_Position { return float4(i == 1 ? 3 : -1, i == 2 ? -3 : 1, 0, 1); }
float sd(float2 p) { float2 h = box.zw * .5; float2 q = abs(p - box.xy - h) - h + rad; return length(max(q, 0)) + min(max(q.x, q.y), 0) - rad; }
float3 at(float2 p, float l) { return t.SampleLevel(s, (p + off) / tex, l).rgb; }
float3 soft(float2 p) {
  if (lod < .05) return at(p, 0);
  float r = exp2(lod) * .8; float3 c = at(p, lod) * .16;
  [unroll] for (int i = 0; i < 6; i++) { float a = i * 1.0472; float2 d = float2(cos(a), sin(a)); c += at(p + d * r, lod) * .085 + at(p + float2(-d.y, d.x) * r * 1.9, lod) * .055; }
  return c;
}
float4 ps(float4 v : SV_Position) : SV_Target {
  float2 p = v.xy; float d = -sd(p); float cov = saturate(d + .5);
  if (cov <= 0) discard;
  float e = 1 - saturate(d / band);
  float2 n = float2(sd(p + float2(.5, 0)) - sd(p - float2(.5, 0)), sd(p + float2(0, .5)) - sd(p - float2(0, .5)));
  n /= max(length(n), .001);
  float m = push * (1 - sqrt(saturate(1 - e * e)));
  float3 c = e > .02 ? float3(soft(p - n * m * .9).r, soft(p - n * m).g, soft(p - n * m * 1.1).b) : soft(p);
  float l = dot(c, float3(.2126, .7152, .0722));
  c = l + (c - l) * 1.3;
  float g = dot(n, float2(-.55, -.835));
  c += pow(abs(g), 2.5) * smoothstep(.72, 1, e) * (g > 0 ? .34 : .20);
  c -= smoothstep(.0, .8, e) * (1 - smoothstep(.8, 1, e)) * .05;
  return float4(saturate(c) * cov, cov);
}"#;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Consts { rect: [f32; 4], off: [f32; 2], tex: [f32; 2], rad: f32, band: f32, push: f32, lod: f32 }

/// 比较画面是否变化用的层级：每格代表 16×16 像素
const CELL: u32 = 4;

struct Screen { tex: ID3D11Texture2D, srv: ID3D11ShaderResourceView, small: ID3D11Texture2D, w: u32, h: u32, last: Vec<u8>, diff: Vec<bool>, pitch: usize }
struct Cap { pool: Direct3D11CaptureFramePool, session: GraphicsCaptureSession, size: SizeInt32 }
impl Drop for Cap { fn drop(&mut self) { let _ = self.session.Close(); let _ = self.pool.Close(); } }
/// 取到的一帧，用完就还给捕获池，中途出错也还。从它取出的纹理要先放手
struct Frame(Direct3D11CaptureFrame);
impl Drop for Frame { fn drop(&mut self) { let _ = self.0.Close(); } }

fn compile(entry: windows::core::PCSTR, target: windows::core::PCSTR) -> Result<Vec<u8>> {
    let (mut b, mut err) = (None, None);
    unsafe {
        let r = D3DCompile(SHADER.as_ptr() as _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut b, Some(&mut err));
        if let Some(e) = err.filter(|_| r.is_err()) { log(&format!("着色器: {}", String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer() as *const u8, e.GetBufferSize())))); }
        r?;
        let b = b.ok_or_else(windows::core::Error::empty)?;
        Ok(std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec())
    }
}

/// 编译好的着色器（顶点、像素）。取景出错重来、关了再开都接着用
fn code() -> Result<&'static [Vec<u8>; 2]> {
    static CODE: std::sync::OnceLock<[Vec<u8>; 2]> = std::sync::OnceLock::new();
    if let Some(c) = CODE.get() { return Ok(c); }
    let c = [compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?];
    Ok(CODE.get_or_init(|| c))
}

/// 新的缩略图（每行 cw 格，行距 pitch 字节）和留着的比，哪些格子变了写进 diff，再换成新的。
/// 两块内存都一直用同一份：屏幕在动时每秒要比上百次
fn compare(last: &mut Vec<u8>, diff: &mut Vec<bool>, now: &[u8], pitch: usize, cw: usize, ch: usize) {
    let first = last.len() != cw * ch * 4;
    last.resize(cw * ch * 4, 0);
    diff.clear();
    for (old, new) in last.chunks_exact_mut(cw * 4).zip(now.chunks(pitch)) {
        let new = &new[..cw * 4];
        diff.extend(old.chunks_exact(4).zip(new.chunks_exact(4)).map(|(a, b)| first || a[..3] != b[..3]));
        old.copy_from_slice(new);
    }
}

impl Screen {
    fn new(dev: &ID3D11Device, w: u32, h: u32) -> Result<Screen> { Self::deep(dev, w, h, 6) }
    fn deep(dev: &ID3D11Device, w: u32, h: u32, mips: u32) -> Result<Screen> {
        let none = windows::core::Error::empty;
        unsafe {
            let d = D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: mips, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32, CPUAccessFlags: 0, MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32 };
            let (mut tex, mut srv, mut small) = (None, None, None);
            dev.CreateTexture2D(&d, None, Some(&mut tex))?;
            let tex = tex.ok_or_else(none)?;
            dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC { Width: (w >> CELL).max(1), Height: (h >> CELL).max(1), MipLevels: 1, Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, MiscFlags: 0, ..d }, None, Some(&mut small))?;
            Ok(Screen { tex, srv: srv.ok_or_else(none)?, small: small.ok_or_else(none)?, w, h, last: vec![], diff: vec![], pitch: 0 })
        }
    }
    /// 换上新画面（取 src 里从 (x, y) 起、和自己一样大的一块）；返回缩略图里每一格是否变化
    fn load(&mut self, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D, (x, y): (u32, u32)) -> Result<&[bool]> {
        unsafe {
            ctx.CopySubresourceRegion(&self.tex, 0, 0, 0, 0, src, 0, Some(&D3D11_BOX { left: x, top: y, front: 0, right: x + self.w, bottom: y + self.h, back: 1 }));
            ctx.GenerateMips(&self.srv);
            ctx.CopySubresourceRegion(&self.small, 0, 0, 0, 0, &self.tex, CELL, None);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            ctx.Map(&self.small, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (cw, ch) = ((self.w >> CELL).max(1) as usize, (self.h >> CELL).max(1) as usize);
            // 最后一行后面不一定有补齐的空位
            let pitch = m.RowPitch as usize;
            compare(&mut self.last, &mut self.diff, std::slice::from_raw_parts(m.pData as *const u8, pitch * (ch - 1) + cw * 4), pitch, cw, ch);
            ctx.Unmap(&self.small, 0);
            self.pitch = cw;
            Ok(&self.diff)
        }
    }
}
/// 一个圆角矩形要看的格子范围（左 上 右 下，右下不含）：外扩折射距离。(sx, sy) 是玻璃窗口相对这块屏左上角的位置，整屏共 cw × ch 格
fn cells(r: &[f32; 4], (sx, sy): (i32, i32), (cw, ch): (i32, i32)) -> [i32; 4] {
    let c = 1 << CELL;
    [((sx + r[0] as i32) / c - 1).clamp(0, cw), ((sy + r[1] as i32) / c - 1).clamp(0, ch), ((sx + (r[0] + r[2]) as i32) / c + 2).clamp(0, cw), ((sy + (r[1] + r[3]) as i32) / c + 2).clamp(0, ch)]
}
/// 玻璃后面有没有变化；diff 是整屏的格子，每行 pitch 格；(ox, oy) 是这块屏的左上角
fn touched(diff: &[bool], pitch: usize, s: &Slot, (ox, oy): (i32, i32)) -> bool {
    let (cw, ch) = (pitch as i32, (diff.len() / pitch.max(1)) as i32);
    s.shapes.iter().any(|(r, _)| {
        let [l, t, e, b] = cells(r, (s.x - ox, s.y - oy), (cw, ch));
        (t..b).any(|y| (l..e).any(|x| diff[(y * cw + x) as usize]))
    })
}
/// 一块玻璃要盯着的那一片：把各个圆角矩形的格子范围并起来，再向外取整到 8 格（128 像素）。
/// 取整是为了让 Dock 放大这类尺寸连续变化的动画不至于每帧都换一片
fn watch_of(s: &Slot, (ox, oy): (i32, i32), (cw, ch): (i32, i32)) -> Option<[i32; 4]> {
    let v = s.shapes.iter().map(|(r, _)| cells(r, (s.x - ox, s.y - oy), (cw, ch))).reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])?;
    let v = [v[0] / 8 * 8, v[1] / 8 * 8, ((v[2] + 7) / 8 * 8).min(cw), ((v[3] + 7) / 8 * 8).min(ch)];
    (v[2] > v[0] && v[3] > v[1]).then_some(v)
}

/// 一块屏的捕获：位置、每块玻璃盯着的那一片画面（格子范围和缩略图）、和上一帧相比哪些格子变了。
/// 不留整屏的画面：只用来判断哪里变了，看玻璃附近就够，省下整屏带缩略的显存和每帧的整屏拷贝。
/// screen 只在自检用图片代替屏幕时才有
#[derive(Default)]
struct Eye { r: RECT, cap: Option<Cap>, screen: Option<Screen>, diff: Vec<bool>, pitch: usize, ready: bool, parts: HashMap<usize, ([i32; 4], Screen)> }
/// 玻璃的中心在哪块屏上
fn eye_of(q: &Slot) -> isize { unsafe { MonitorFromPoint(POINT { x: q.x + q.w / 2, y: q.y + q.h / 2 }, MONITOR_DEFAULTTONEAREST) }.0 as isize }
fn area_of(m: isize) -> RECT {
    let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { let _ = GetMonitorInfoW(HMONITOR(m as _), &mut i); }
    i.rcMonitor
}

fn capture(winrt: &IDirect3DDevice, bell: &Arc<Bell>, mon: isize) -> Result<Cap> {
    let f = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    let item: GraphicsCaptureItem = unsafe { f.CreateForMonitor(HMONITOR(mon as _))? };
    let size = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
    let bell = bell.clone();
    pool.FrameArrived(&TypedEventHandler::new(move |_, _| { bell.ring(); Ok(()) }))?;
    let session = pool.CreateCaptureSession(&item)?;
    // 先交给 Cap：后面哪一步出错都会关掉
    let c = Cap { pool, session, size };
    let _ = c.session.SetIsCursorCaptureEnabled(false);
    c.session.SetIsBorderRequired(false)?;
    c.session.StartCapture()?;
    Ok(c)
}

/// 取景器：取屏幕上一块的画面，不含 KIN 里的窗口。每次约等一个显示帧
struct Finder { host: HWND, mag: HWND, kin: Vec<isize>, size: (i32, i32), _lib: Mag }
/// 放大镜接口开着；窗口都关了以后才能收
struct Mag;
impl Mag { fn new() -> Result<Mag> { unsafe { MagInitialize().ok()?; } Ok(Mag) } }
impl Drop for Mag { fn drop(&mut self) { unsafe { let _ = MagUninitialize(); } } }
thread_local! { static VIEW: std::cell::RefCell<(i32, i32, Vec<u8>)> = const { std::cell::RefCell::new((0, 0, vec![])) }; }
unsafe extern "system" fn view(_: HWND, src: *mut core::ffi::c_void, s: MAGIMAGEHEADER, _: *mut core::ffi::c_void, _: MAGIMAGEHEADER, _: RECT, _: RECT, _: windows::Win32::Graphics::Gdi::HRGN) -> windows::core::BOOL {
    if src.is_null() || s.stride < s.width * 4 { return false.into(); }
    VIEW.with(|v| {
        let v = &mut *v.borrow_mut();
        (v.0, v.1) = (s.width as i32, s.height as i32);
        v.2.clear();
        for y in 0..s.height as usize { v.2.extend_from_slice(std::slice::from_raw_parts((src as *const u8).add(s.offset as usize + y * s.stride as usize), s.width as usize * 4)); }
    });
    true.into()
}
impl Finder {
    fn new() -> Result<Finder> {
        unsafe {
            let hi: HINSTANCE = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?.into();
            let lib = Mag::new()?;
            // 从不显示的窗口，只用来承载放大镜控件
            let host = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT, crate::GLASS_CLASS, None, WS_POPUP, 0, 0, 8, 8, None, None, Some(hi), None)?;
            let host = crate::zorder::park_new(host)?;
            let mut f = Finder { host, mag: HWND::default(), kin: vec![0], size: (8, 8), _lib: lib };
            f.mag = CreateWindowExW(Default::default(), WC_MAGNIFIERW, None, WS_CHILD | WS_VISIBLE, 0, 0, 8, 8, Some(host), None, Some(hi), None)?;
            #[allow(deprecated)]
            MagSetImageScalingCallback(f.mag, Some(view)).ok()?;
            Ok(f)
        }
    }
    fn resize(&mut self, w: i32, h: i32) -> Result<()> {
        if self.size == (w, h) { return Ok(()); }
        for q in [self.host, self.mag] {
            unsafe { SetWindowPos(q, None, 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE)?; }
        }
        self.size = (w, h);
        Ok(())
    }
    fn idle(&mut self) -> Result<()> {
        let resized = self.resize(8, 8);
        VIEW.with(|v| *v.borrow_mut() = (0, 0, Vec::new()));
        resized
    }
    /// 结果在 VIEW 里；大小不符（正在切换分辨率）时返回 false
    fn take(&mut self, r: RECT) -> Result<bool> {
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        unsafe {
            let kin = KIN.lock().unwrap().clone();
            if kin != self.kin {
                let mut v: Vec<HWND> = kin.iter().map(|h| HWND(*h as _)).filter(|h| IsWindow(Some(*h)).as_bool()).collect();
                let set = |v: &mut Vec<HWND>| MagSetWindowFilterList(self.mag, MW_FILTERMODE_EXCLUDE, v.len() as i32, v.as_mut_ptr()).ok();
                // 屏多、面板多时名单太长，系统会拒绝；退一步只排除正显示着的，不能让整个液态玻璃停掉
                if set(&mut v).is_err() {
                    v.retain(|h| IsWindowVisible(*h).as_bool());
                    set(&mut v)?;
                    // 名单里没有隐藏的窗口，它们随时可能显示出来，下次重新设
                    self.kin = vec![0];
                } else { self.kin = kin; }
            }
            self.resize(w, h)?;
            VIEW.with(|v| v.borrow_mut().0 = 0);
            MagSetWindowSource(self.mag, r).ok()?;
            Ok(VIEW.with(|v| { let v = v.borrow(); (v.0, v.1) == (w, h) && v.2.len() == (w * h * 4) as usize }))
        }
    }
}
impl Drop for Finder { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.host); } } }

/// 一块玻璃上次取到的景。后面一直没有真的变化（只是我们自己在动，比如音乐条）就逐渐放慢取景
struct Seen { back: Screen, r: RECT, px: Vec<u8>, at: Instant, wait: Duration, due: bool, epoch: u64 }

fn seen_ready_for_first_frame(pending: bool, slot_epoch: u64, seen_epoch: u64, covers: bool) -> bool {
    !pending || (seen_epoch == slot_epoch && covers)
}
/// 突然取到的黑画面，持续这么久才当真
const DOUBT: Duration = Duration::from_millis(400);
/// 画面有一半以上是纯黑。放大镜接口偶尔会把窗口后面的内容取成黑的，直接显示出来就是闪一下
fn black(px: &[u8]) -> bool {
    let (mut n, mut k) = (0usize, 0usize);
    for p in px.chunks_exact(4).step_by(61) { n += 1; k += (p[0] < 4 && p[1] < 4 && p[2] < 4) as usize; }
    n > 0 && k * 2 >= n
}
/// 和上一帧相比，有没有整行或整列突然变成纯黑：只有一条取坏时，玻璃边上会闪一道黑
fn striped(now: &[u8], old: &[u8], w: usize) -> bool {
    if w == 0 || now.len() != old.len() { return false; }
    let h = now.len() / 4 / w;
    let dark = |px: &[u8], x: usize, y: usize| { let p = &px[(y * w + x) * 4..][..3]; p[0] < 4 && p[1] < 4 && p[2] < 4 };
    let row = |px: &[u8], y: usize| (0..w).step_by(7).all(|x| dark(px, x, y));
    let col = |px: &[u8], x: usize| (0..h).step_by(7).all(|y| dark(px, x, y));
    (0..h).filter(|y| row(now, *y) && !row(old, *y)).take(4).count() == 4 || (0..w).filter(|x| col(now, *x) && !col(old, *x)).take(4).count() == 4
}
/// 取景范围：玻璃外扩一圈，给模糊采样留余地；不超出所在的屏 b
fn reach(q: &Slot, b: &RECT) -> RECT {
    let f = |i: usize, far: bool| q.shapes.iter().map(move |(r, _)| if far { r[i] + r[i + 2] } else { r[i] });
    let m = 40.0;
    let lo = |v: f32, o: i32, (a, z): (i32, i32)| (o + (v - m) as i32).clamp(a, z);
    let hi = |v: f32, o: i32, (a, z): (i32, i32)| (o + (v + m) as i32).clamp(a, z);
    let (w, h) = ((b.left, b.right), (b.top, b.bottom));
    RECT { left: lo(f(0, false).fold(f32::MAX, f32::min), q.x, w), top: lo(f(1, false).fold(f32::MAX, f32::min), q.y, h), right: hi(f(0, true).fold(0.0, f32::max), q.x, w), bottom: hi(f(1, true).fold(0.0, f32::max), q.y, h) }
}
fn within(a: &RECT, b: &RECT) -> bool { a.left >= b.left && a.top >= b.top && a.right <= b.right && a.bottom <= b.bottom }

fn run(dev: &ID3D11Device, bell: &Arc<Bell>, gen: usize) -> Result<()> {
    let none = windows::core::Error::empty;
    let alive = || CORE.lock().unwrap().as_ref().is_some_and(|c| c.gen == gen);
    unsafe {
        let ctx = dev.GetImmediateContext()?;
        let winrt: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dev.cast::<IDXGIDevice>()?)?.cast()?;
        let [v, p] = code()?;
        let (mut vs, mut ps, mut sm, mut cb, mut rs) = (None, None, None, None, None);
        dev.CreateVertexShader(v, None, Some(&mut vs))?;
        dev.CreatePixelShader(p, None, Some(&mut ps))?;
        dev.CreateSamplerState(&D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP, MaxLOD: f32::MAX, ..Default::default() }, Some(&mut sm))?;
        dev.CreateBuffer(&D3D11_BUFFER_DESC { ByteWidth: size_of::<Consts>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() }, None, Some(&mut cb))?;
        dev.CreateRasterizerState(&D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, ScissorEnable: true.into(), DepthClipEnable: true.into(), ..Default::default() }, Some(&mut rs))?;
        let cb = cb.ok_or_else(none)?;
        ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        ctx.VSSetShader(vs.as_ref(), None);
        ctx.PSSetShader(ps.as_ref(), None);
        ctx.PSSetSamplers(0, Some(&[sm]));
        ctx.RSSetState(rs.as_ref());
        ctx.PSSetConstantBuffers(0, Some(&[Some(cb.clone())]));

        let mut eyes: HashMap<isize, Eye> = HashMap::new();
        let mut find: Option<Finder> = None;
        let mut seen: HashMap<usize, Seen> = HashMap::new();
        let mut sizes: HashMap<usize, (u32, u32)> = HashMap::new();
        // 正在怀疑取坏了的玻璃：从何时开始
        let mut doubt: HashMap<usize, Instant> = HashMap::new();
        let (mut idle, mut drawn) = (Instant::now(), Instant::now() - Duration::from_secs(1));
        let mut resting = true;
        let mut retry_first_frame = false;
        // 连续多帧的变化都没碰到玻璃（别处在放视频、打字）时，整屏对比放慢到每秒 20 次；
        // 对比的是「上次看的那一帧」和最新一帧，放慢不会漏掉变化，一碰到玻璃就回到全速
        const LAZY: Duration = Duration::from_millis(50);
        let (mut calm, mut loaded, mut held) = (0u32, Instant::now(), false);
        loop {
            // 有推迟的取景就按时醒来；取景器是窗口，消息要及时处理，否则会拖住系统广播
            let nap = seen.values().filter(|s| s.due).map(|s| s.wait.saturating_sub(s.at.elapsed()).as_millis() as u32 + 1).min().unwrap_or(if resting { INFINITE } else { 1000 });
            let nap = if doubt.is_empty() { nap } else { nap.min(16) };
            // 首次取景失败时还没有 Seen 来安排重试。静止桌面可能一直没有新帧。
            let nap = if retry_first_frame { nap.min(120) } else { nap };
            retry_first_frame = false;
            // 有一帧留着没看：到点醒来看
            let nap = if held { nap.min(LAZY.saturating_sub(loaded.elapsed()).as_millis() as u32 + 1) } else { nap };
            held = false;
            MsgWaitForMultipleObjects(Some(&[bell.at()]), false, nap, QS_ALLINPUT);
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() { DispatchMessageW(&m); }
            spared();
            if !alive() { return Ok(()); }
            // 不超过屏幕的刷新率；省电时最多每秒 60 次
            let (gap, least) = (drawn.elapsed(), least_gap(HZ.load(Relaxed), crate::sys::saver()));
            if gap < least { std::thread::sleep(least - gap); }

            let live: Vec<Slot> = {
                let mut v = SLOTS.lock().unwrap();
                let out = v.iter().filter(|s| s.on && s.w > 0 && s.h > 0 && s.shapes.iter().any(|r| r.0[2] > 1.0 && r.0[3] > 1.0)).cloned().collect();
                v.iter_mut().for_each(|s| s.dirty = false);
                sizes.retain(|k, _| v.iter().any(|s| s.id == *k));
                seen.retain(|k, _| v.iter().any(|s| s.id == *k && s.on));
                doubt.retain(|k, _| v.iter().any(|s| s.id == *k && s.on));
                out
            };
            if live.is_empty() {
                // 只收一次。取景器缩小留在底部，免得下一次显示桌面又要插入新窗口。
                if idle.elapsed() > Duration::from_secs(2) && !resting {
                    (eyes, seen) = Default::default();
                    if let Some(f) = &mut find { f.idle()?; }
                    ctx.Flush();
                    crate::gfx::relax(dev);
                    resting = true;
                }
                continue;
            }
            idle = Instant::now();
            resting = false;

            // 只看有玻璃的屏
            let at: Vec<isize> = live.iter().map(eye_of).collect();
            eyes.retain(|m, _| at.contains(m));
            for m in &at { eyes.entry(*m).or_insert_with(|| Eye { r: area_of(*m), ..Default::default() }).diff.clear(); }
            #[cfg(feature = "shot")]
            for e in eyes.values_mut().filter(|e| e.screen.is_none() && std::env::var_os("DESKGLAZE_WALL").is_some()) {
                // 自检用指定的图片代替真实屏幕
                let (w, h) = (e.r.right - e.r.left, e.r.bottom - e.r.top);
                if let Some(px) = crate::wall::picture(w, h) {
                    let mut t = None;
                    dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC { Width: w as u32, Height: h as u32, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default() }, Some(&D3D11_SUBRESOURCE_DATA { pSysMem: px.as_ptr() as _, SysMemPitch: w as u32 * 4, SysMemSlicePitch: 0 }), Some(&mut t))?;
                    let mut sc = Screen::new(dev, w as u32, h as u32)?;
                    e.diff = sc.load(&ctx, &t.ok_or_else(none)?, (0, 0))?.to_vec();
                    e.pitch = sc.pitch;
                    e.screen = Some(sc);
                }
            }
            let fake = cfg!(feature = "shot") && std::env::var_os("DESKGLAZE_WALL").is_some();
            let mut took = false;
            let quiet = hushed();
            for (m, e) in eyes.iter_mut().filter(|_| !fake) {
                if e.cap.is_none() { e.cap = Some(capture(&winrt, bell, *m)?); }
                let c = e.cap.as_mut().unwrap();
                if e.ready && (quiet || calm >= 10 && loaded.elapsed() < LAZY) { held = true; continue; }
                // 只要最新的一帧
                let mut newest = None;
                while let Ok(f) = c.pool.TryGetNextFrame() { newest = Some(Frame(f)); SEEN.fetch_add(1, Relaxed); }
                if let Some(f) = newest {
                    let n = f.0.ContentSize()?;
                    // 写在 f 后面，离开时先放手纹理再还这一帧
                    let src: ID3D11Texture2D = f.0.Surface()?.cast::<IDirect3DDxgiInterfaceAccess>()?.GetInterface()?;
                    if (n.Width, n.Height) != (c.size.Width, c.size.Height) && n.Width > 0 && n.Height > 0 {
                        c.size = n;
                        (e.ready, e.parts) = (false, HashMap::new());
                        drop(src);
                        drop(f);
                        c.pool.Recreate(&winrt, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, n)?;
                        continue;
                    }
                    let (cw, ch) = ((n.Width >> CELL).max(1), (n.Height >> CELL).max(1));
                    e.diff.clear();
                    e.diff.resize((cw * ch) as usize, false);
                    (e.pitch, e.ready) = (cw as usize, true);
                    let mine = || live.iter().zip(&at).filter(|x| x.1 == m).map(|x| x.0);
                    e.parts.retain(|k, _| mine().any(|q| q.id == *k));
                    for q in mine() {
                        // 片区落在画面之外（正在切换分辨率）就先不看
                        let Some(v) = watch_of(q, (e.r.left, e.r.top), (cw, ch)).filter(|v| (v[2] << CELL) <= n.Width && (v[3] << CELL) <= n.Height) else { e.parts.remove(&q.id); continue };
                        // 片区换了位置或大小：重建，这一帧整片都算变了（宁可多取一次景，不能漏）
                        if e.parts.get(&q.id).is_none_or(|p| p.0 != v) { e.parts.insert(q.id, (v, Screen::deep(dev, ((v[2] - v[0]) << CELL) as u32, ((v[3] - v[1]) << CELL) as u32, CELL + 1)?)); }
                        let p = e.parts.get_mut(&q.id).unwrap();
                        let d = p.1.load(&ctx, &src, ((v[0] << CELL) as u32, (v[1] << CELL) as u32))?;
                        let pw = (v[2] - v[0]) as usize;
                        for (i, _) in d.iter().enumerate().filter(|x| *x.1) { e.diff[(v[1] as usize + i / pw) * cw as usize + v[0] as usize + i % pw] = true; }
                    }
                    (loaded, took) = (Instant::now(), true);
                }
            }
            let mut fresh: Vec<usize> = vec![];
            let mut hit = false;
            if !fake {
                if find.is_none() { find = Some(Finder::new()?); }
                let fi = find.as_mut().unwrap();
                for (q, m) in live.iter().zip(&at) {
                    let e = &eyes[m];
                    if !e.ready { continue; }
                    let need = reach(q, &e.r);
                    if need.right <= need.left || need.bottom <= need.top { continue; }
                    let touched = !e.diff.is_empty() && touched(&e.diff, e.pitch, q, (e.r.left, e.r.top));
                    hit |= touched;
                    let old = seen.get_mut(&q.id).filter(|s| s.epoch == q.epoch && within(&need, &s.r));
                    let (r, wait) = match old {
                        Some(s) => {
                            s.due |= touched;
                            if !s.due || quiet || s.at.elapsed() < s.wait { continue; }
                            (s.r, s.wait)
                        }
                        None => (need, Duration::ZERO),
                    };
                    let ok = fi.take(r)?;
                    let bad = |s: Option<&Seen>| VIEW.with(|v| {
                        let v = v.borrow();
                        black(&v.2) && !s.is_some_and(|s| black(&s.px)) || s.is_some_and(|s| s.r == r && striped(&v.2, &s.px, v.0 as usize))
                    });
                    if ok && bad(seen.get(&q.id).filter(|s| s.epoch == q.epoch)) {
                        if doubt.entry(q.id).or_insert_with(Instant::now).elapsed() < DOUBT {
                            // 留着上一帧，马上再取；新面板还没有上一帧，就先不画玻璃
                            if let Some(s) = seen.get_mut(&q.id) { (s.at, s.wait, s.due) = (Instant::now(), Duration::from_millis(16), true); }
                            continue;
                        }
                    }
                    if ok { doubt.remove(&q.id); }
                    if !ok && q.first_frame.pending { retry_first_frame = true; }
                    let same = !ok || VIEW.with(|v| seen.get(&q.id).is_some_and(|s| s.r == r && s.px == v.borrow().2));
                    if same {
                        let wait = (wait * 2).clamp(Duration::from_millis(16), Duration::from_millis(120));
                        if let Some(s) = seen.get_mut(&q.id) {
                            if ok && s.epoch != q.epoch {
                                s.epoch = q.epoch;
                                s.at = Instant::now();
                                s.wait = Duration::ZERO;
                                s.due = false;
                                fresh.push(q.id);
                            } else {
                                (s.at, s.wait, s.due) = (Instant::now(), wait, !ok);
                            }
                        }
                        continue;
                    }
                    // 每块玻璃只存自己附近的一小片，不占整屏的显存
                    let (w, h) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                    let (back, mut px) = match seen.remove(&q.id) { Some(s) if (s.back.w, s.back.h) == (w, h) => (s.back, s.px), _ => (Screen::new(dev, w, h)?, vec![]) };
                    VIEW.with(|v| std::mem::swap(&mut px, &mut v.borrow_mut().2));
                    ctx.UpdateSubresource(&back.tex, 0, None, px.as_ptr() as _, w * 4, 0);
                    ctx.GenerateMips(&back.srv);
                    seen.insert(q.id, Seen { back, r, px, at: Instant::now(), wait: Duration::ZERO, due: false, epoch: q.epoch });
                    fresh.push(q.id);
                }
            }
            if hit || !fresh.is_empty() || !doubt.is_empty() || seen.values().any(|s| s.due) { calm = 0; } else if took { calm += 1; }

            for (q, m) in live.iter().zip(&at) {
                let e = &eyes[m];
                if e.screen.is_none() && !e.ready { continue; }
                let (back, ox, oy) = match (seen.get(&q.id), &e.screen) {
                    (Some(s), _) if seen_ready_for_first_frame(q.first_frame.pending, q.epoch, s.epoch, within(&reach(q, &e.r), &s.r)) => (&s.back, s.r.left, s.r.top),
                    (None, Some(sc)) if fake => (sc, e.r.left, e.r.top),
                    _ => continue,
                };
                if !q.first_frame.pending && !q.dirty && sizes.contains_key(&q.id) && !fresh.contains(&q.id)
                    && !(fake && !e.diff.is_empty() && touched(&e.diff, e.pitch, q, (e.r.left, e.r.top))) {
                    continue;
                }
                let size = (q.w as u32, q.h as u32);
                let chain = &q.chain.0;
                if sizes.get(&q.id) != Some(&size) {
                    ctx.OMSetRenderTargets(None, None);
                    ctx.Flush();
                    chain.ResizeBuffers(0, size.0, size.1, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))?;
                    sizes.insert(q.id, size);
                }
                let buf: ID3D11Texture2D = chain.GetBuffer(0)?;
                let mut rtv = None;
                dev.CreateRenderTargetView(&buf, None, Some(&mut rtv))?;
                let rtv = rtv.ok_or_else(none)?;
                ctx.ClearRenderTargetView(&rtv, &[0.0; 4]);
                ctx.OMSetRenderTargets(Some(&[Some(rtv)]), None);
                ctx.PSSetShaderResources(0, Some(&[Some(back.srv.clone())]));
                ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: size.0 as f32, Height: size.1 as f32, MaxDepth: 1.0, ..Default::default() }]));
                for (r, rad) in &q.shapes {
                    if r[2] <= 1.0 || r[3] <= 1.0 { continue; }
                    let short = r[2].min(r[3]);
                    let band = (short * 0.42).min(26.0 * q.scale).max(2.0);
                    let c = Consts { rect: *r, off: [(q.x - ox) as f32, (q.y - oy) as f32], tex: [back.w as f32, back.h as f32], rad: rad.min(short / 2.0), band, push: band * 1.7 * power(), lod: q.blur * 3.6 };
                    ctx.UpdateSubresource(&cb, 0, None, &c as *const _ as _, 0, 0);
                    ctx.RSSetScissorRects(Some(&[RECT { left: r[0] as i32 - 1, top: r[1] as i32 - 1, right: (r[0] + r[2]) as i32 + 2, bottom: (r[1] + r[3]) as i32 + 2 }]));
                    ctx.Draw(3, 0);
                }
                #[cfg(feature = "shot")]
                grab(dev, &ctx, &buf, q.id);
                ctx.OMSetRenderTargets(None, None);
                chain.Present(0, DXGI_PRESENT(0)).ok()?;
                if q.first_frame.pending {
                    let note = SLOTS.lock().unwrap().iter_mut().find(|s| s.id == q.id && s.on && s.epoch == q.epoch)
                        .and_then(|s| s.first_frame.presented(s.dirty));
                    if let (Some(note), Some(c)) = (note, CORE.lock().unwrap().as_ref().filter(|c| c.gen == gen)) {
                        let _ = PostMessageW(Some(HWND(c.ui as _)), crate::WM_NOTE, WPARAM(note), LPARAM(0));
                    }
                }
                DREW.fetch_add(1, Relaxed);
            }
            drawn = Instant::now();
        }
    }
}

#[cfg(feature = "shot")]
unsafe fn grab(dev: &ID3D11Device, ctx: &ID3D11DeviceContext, src: &ID3D11Texture2D, id: usize) {
    let mut g = GRAB.lock().unwrap();
    if g.as_ref().is_none_or(|x| x.0 != id) { return; }
    let (_, tx) = g.take().unwrap();
    let mut d = D3D11_TEXTURE2D_DESC::default();
    src.GetDesc(&mut d);
    (d.BindFlags, d.MiscFlags, d.Usage, d.CPUAccessFlags) = (0, 0, D3D11_USAGE_STAGING, D3D11_CPU_ACCESS_READ.0 as u32);
    let mut t = None;
    if dev.CreateTexture2D(&d, None, Some(&mut t)).is_err() { return; }
    let Some(t) = t else { return };
    ctx.CopyResource(&t, src);
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    if ctx.Map(&t, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_err() { return; }
    let mut o = vec![];
    for y in 0..d.Height as usize { o.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), d.Width as usize * 4)); }
    ctx.Unmap(&t, 0);
    let _ = tx.send((d.Width, d.Height, o));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finder_stays_parked_across_resize_and_recreation() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let hi = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap().into();
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            let app = CreateWindowExW(WS_EX_NOACTIVATE, windows::core::w!("Static"), None, WS_POPUP, -30000, -30000, 8, 8, None, None, None, None).unwrap();
            for _ in 0..2 {
                let mut finder = Finder::new().unwrap();
                for (w, h) in [(8, 8), (578, 103), (8, 8), (578, 103), (360, 140)] {
                    finder.resize(w, h).unwrap();
                    let ranks = crate::layer::win_z_ranks();
                    assert!(ranks[&(app.0 as isize)] < ranks[&(finder.host.0 as isize)]);
                    assert!(!IsWindowVisible(finder.host).as_bool() && !crate::gfx::on_top(finder.host));
                    assert_eq!(GetParent(finder.mag).unwrap(), finder.host);
                }
                VIEW.with(|v| *v.borrow_mut() = (360, 140, vec![1; 360 * 140 * 4]));
                finder.idle().unwrap();
                assert_eq!(finder.size, (8, 8));
                VIEW.with(|v| assert_eq!(v.borrow().2.capacity(), 0));
            }
            let _ = DestroyWindow(app);
        }
    }
    unsafe extern "system" fn broken(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_USER { std::ptr::read_volatile(std::hint::black_box(16usize) as *const u8); }
        DefWindowProcW(h, m, w, l)
    }
    /// 会崩的那一方，和 #116 一样崩在窗口过程里。只由下面的测试带着环境变量启动
    #[test]
    fn falling_child() {
        let Some(f) = std::env::var_os("DESKGLAZE_TEST_FALL") else { return };
        use windows::Win32::System::Diagnostics::Debug::*;
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
            guard(std::path::Path::new(&f));
            // 别的线程崩了不关玻璃的事
            if std::env::var_os("DESKGLAZE_TEST_OTHER").is_some() { MINE.set(false); }
            let c = windows::core::w!("DeskGlazeFallTest");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(broken), lpszClassName: c, ..Default::default() });
            let h = CreateWindowExW(Default::default(), c, None, WS_POPUP, 0, 0, 8, 8, None, None, None, None).unwrap();
            SendMessageW(h, WM_USER, None, None);
        }
    }
    #[test]
    fn crash_leaves_a_mark() {
        let f = std::env::temp_dir().join(format!("deskglaze-fall-{}", std::process::id()));
        for other in [false, true] {
            let _ = std::fs::remove_file(&f);
            let mut c = std::process::Command::new(std::env::current_exe().unwrap());
            c.args(["--exact", "lens::tests::falling_child"]).env("DESKGLAZE_TEST_FALL", &f);
            if other { c.env("DESKGLAZE_TEST_OTHER", "1"); }
            let code = c.output().unwrap().status.code().unwrap() as u32;
            assert!(crate::taskbar::crashed(code), "{code:x}");
            assert_eq!(f.exists(), !other);
        }
        let _ = std::fs::remove_file(&f);
    }
    /// 用自己的配置文件夹，所以要单独一个进程。只由下面的测试带着环境变量启动
    #[test]
    fn recover_child() {
        if std::env::var_os("DESKGLAZE_TEST_RECOVER").is_none() { return; }
        let mut c = crate::config::Config::load();
        c.lens = true;
        assert!(!recover(&mut c) && c.lens, "没崩过就不动");
        std::fs::write(mark(), "").unwrap();
        assert!(recover(&mut c) && !c.lens && was_off() && !fell());
        assert!(!crate::config::Config::load().lens, "要存下来");
        // 用户又打开了：听用户的
        c.lens = true;
        assert!(!recover(&mut c) && c.lens);
    }
    #[test]
    fn turns_off_after_a_crash() {
        let d = std::env::temp_dir().join(format!("deskglaze-recover-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let o = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "lens::tests::recover_child"]).env("DESKGLAZE_TEST_RECOVER", "1").env("APPDATA", &d).output().unwrap();
        let _ = std::fs::remove_dir_all(&d);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stdout));
    }
    #[test]
    fn retries_after_a_passing_error() {
        let bad = || Err(windows::core::Error::from_hresult(windows::core::HRESULT(0x80070032u32 as i32)));
        let go = |fails: usize, live: usize, gone: bool| {
            let (runs, naps) = (std::cell::Cell::new(0), std::cell::RefCell::new(vec![]));
            let r = keep(&Bell::new().unwrap(), || { runs.set(runs.get() + 1); if runs.get() > fails { Ok(()) } else { bad() } }, || naps.borrow().len() < live, || gone, |d| naps.borrow_mut().push(d));
            (r.is_ok(), runs.get(), naps.into_inner())
        };
        // 临时出错：等一会儿再试就好了
        assert_eq!(go(2, 99, false), (true, 3, AGAIN[..2].to_vec()));
        // 一直不行：试够次数才放弃
        assert_eq!(go(99, 99, false), (false, AGAIN.len() + 1, AGAIN.to_vec()));
        // 等的时候关掉了：不再试，也不算出错
        assert_eq!(go(99, 1, false), (true, 1, AGAIN[..1].to_vec()));
        // 显卡设备没了，再试也没用
        assert_eq!(go(99, 99, true), (false, 1, vec![]));
    }
    /// 出错前信号已经用掉，重来时没有别的事叫醒它，也要能马上再看一次
    #[test]
    fn wakes_up_after_a_retry() {
        let bell = Bell::new().unwrap();
        let rung = || unsafe { WaitForSingleObject(bell.at(), 0) } == WAIT_OBJECT_0;
        let mut heard = vec![];
        let r = keep(&bell, || {
            heard.push((rung(), rung()));
            if heard.len() < 3 { Err(windows::core::Error::from_hresult(E_FAIL)) } else { Ok(()) }
        }, || true, || false, |_| {});
        assert!(r.is_ok());
        assert_eq!(heard, [(true, false); 3], "每次重来都恰好响一次");
    }
    /// 开关先放手、系统的回调还拿着时，信号不能关；都放手了才关
    #[test]
    fn bell_outlives_the_switch() {
        let bell = Arc::new(Bell::new().unwrap());
        let (late, weak) = (bell.clone(), Arc::downgrade(&bell));
        drop(bell);
        late.ring();
        assert_eq!(unsafe { WaitForSingleObject(late.at(), 0) }, WAIT_OBJECT_0);
        drop(late);
        assert!(weak.upgrade().is_none());
    }
    #[test]
    fn shaders_compile_once() {
        let (a, b) = (code().unwrap(), code().unwrap());
        assert!(std::ptr::eq(a, b) && a.iter().all(|c| !c.is_empty()));
    }
    #[test]
    fn compares_in_place() {
        // 2×2 格，每行后面多 4 个补齐的字节，最后一行没有
        let make = |v: [u8; 4], pad: u8| -> Vec<u8> { [&[v[0], 0, 0, 255, v[1], 0, 0, 255][..], &[pad; 4], &[v[2], 0, 0, 255, v[3], 0, 0, 255]].concat() };
        let (mut last, mut diff) = (vec![], vec![]);
        let mut go = |v, pad| { compare(&mut last, &mut diff, &make(v, pad), 12, 2, 2); (diff.clone(), last.as_ptr()) };
        let (d, at) = go([1, 2, 3, 4], 0);
        assert_eq!(d, [true; 4], "第一次整片都算变了");
        assert_eq!(go([1, 2, 3, 4], 9), (vec![false; 4], at), "补齐的字节不算");
        assert_eq!(go([1, 7, 3, 8], 0), (vec![false, true, false, true], at));
        assert_eq!(go([1, 7, 3, 8], 0), (vec![false; 4], at), "要和上一次比，不是和第一次比");
    }
    #[test]
    fn keeps_up_with_the_screen() {
        let ms = |hz, saver| least_gap(hz, saver).as_secs_f32() * 1000.0;
        // 比一帧略短，才赶得上每一帧
        for hz in [60, 120, 144, 165, 240] { let one = 1000.0 / hz as f32; assert!(ms(hz, false) < one && ms(hz, false) > one * 0.8, "{hz}"); }
        assert_eq!((ms(240, true), ms(30, false), ms(500, false)), (15.0, 15.0, 3.75));
    }
    #[test]
    fn first_frame_waits_for_current_layout_and_notifies_once() {
        let mut frame = FirstFrame::default();
        frame.resize();
        assert!(!frame.pending);
        frame.notify = Some(crate::NOTE_INFO);
        frame.resize();
        assert_eq!(frame.presented(true), None);
        assert!(frame.pending);
        assert_eq!(frame.presented(false), Some(crate::NOTE_INFO));
        assert!(!frame.pending);
        assert_eq!(frame.presented(false), None);
        frame.resize();
        assert!(frame.pending);
    }
    #[test]
    fn once_waits_for_the_first_frame_only() {
        let mut frame = FirstFrame { notify: Some(crate::NOTE_GLASS), once: true, ..Default::default() };
        frame.resize();
        assert_eq!(frame.presented(false), Some(crate::NOTE_GLASS));
        frame.resize();
        assert!(!frame.pending);
    }
    #[test]
    fn spots_black_stripes() {
        let (w, h) = (90, 60);
        let make = |f: &dyn Fn(usize, usize) -> u8| -> Vec<u8> { (0..w * h).flat_map(|i| { let c = f(i % w, i / w); [c, c, c, 255] }).collect() };
        let old = make(&|x, y| (40 + x + y) as u8);
        let cut = |f: &dyn Fn(usize, usize) -> bool| make(&|x, y| if f(x, y) { 0 } else { (40 + x + y) as u8 });
        // 上、下、左、右少一条
        for bad in [cut(&|_, y| y < 8), cut(&|_, y| y >= h - 8), cut(&|x, _| x < 8), cut(&|x, _| x >= w - 8)] {
            assert!(striped(&bad, &old, w));
            // 本来就黑的不算；恢复正常也不算
            assert!(!striped(&bad, &bad, w) && !striped(&old, &bad, w));
        }
        // 没变、一根细线、没有贯穿的黑块（普通的黑窗口）、深色但不是纯黑
        assert!(!striped(&old, &old, w) && !striped(&cut(&|_, y| y == 5), &old, w));
        assert!(!striped(&cut(&|x, y| x < 60 && y < 40), &old, w) && !striped(&make(&|_, _| 18), &old, w));
        assert!(!striped(&old[4..], &old, w) && !striped(&[], &[], 0));
    }
    #[test]
    fn spots_black_frames() {
        let fill = |c: u8, n: usize| [c, c, c, 255].repeat(n);
        assert!(black(&fill(0, 20_000)) && !black(&fill(255, 20_000)) && !black(&[]));
        // 深色主题不是纯黑；边上露出一点别的内容仍算黑
        assert!(!black(&fill(18, 20_000)));
        assert!(black(&[fill(240, 5_000), fill(0, 15_000)].concat()) && !black(&[fill(240, 15_000), fill(0, 5_000)].concat()));
    }
    #[test]
    fn first_frame_rejects_previous_epoch_seen_cache() {
        assert!(!seen_ready_for_first_frame(true, 2, 1, true));
        assert!(!seen_ready_for_first_frame(true, 2, 2, false));
        assert!(seen_ready_for_first_frame(true, 2, 2, true));
        assert!(seen_ready_for_first_frame(false, 2, 1, false));
    }
}
