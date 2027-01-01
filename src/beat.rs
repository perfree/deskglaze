//! 音乐律动：回环采集系统播放的声音。仅在获得 waveform 权限且请求波形时提供降采样的波形点。
//! 三级动态按需档位：
//! - 档位 0：没有任何订阅方时不启动线程，退出即释放 WASAPI 会话；
//! - 档位 1：仅灵动岛 / 顶栏 5 柱或旧版 5 段 `onSpectrum(fn)` 订阅时，只运行轻量 5 段 biquad 滤波器；
//! - 档位 2：有可见 JS 插件订阅精细频谱 `onSpectrum(opts, fn)` 时，按需运行 4096 点 Hann 窗 Radix-2 FFT（零新依赖），
//!           并按活跃订阅的 max(bands) / max(fps) / any(wave) 动态推送；连续静音约 2 秒后发归零帧并停推。
use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetWaitableTimer, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

pub const N: usize = 5;
pub const FFT_N: usize = 4096;
pub const WAVE_N: usize = 128;
pub const WAVE_WIN: usize = 2048;
pub const MIN_BANDS: u16 = 8;
pub const MAX_BANDS: u16 = 256;
pub const MIN_FPS: u8 = 1;
pub const MAX_FPS: u8 = 60;
const SILENCE_HOLD: Duration = Duration::from_millis(2000);
const SILENCE_RMS: f32 = 0.00025;
const WAKE_RMS: f32 = 0.0004;

/// JS 插件对精细频谱的汇总需求
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpecReq {
    pub bands: u16,
    pub fps: u8,
    pub wave: bool,
}
impl SpecReq {
    pub fn clamped(self) -> SpecReq {
        SpecReq {
            bands: self.bands.clamp(MIN_BANDS, MAX_BANDS),
            fps: self.fps.clamp(MIN_FPS, MAX_FPS),
            wave: self.wave,
        }
    }
}

/// 一帧实时频谱与可选波形快照
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Spectrum {
    pub seq: u64,
    pub bands: Vec<f32>,
    pub wave: Vec<f32>,
    pub bass: f32,
    pub mid: f32,
    pub high: f32,
    pub peak: f32,
    pub silent: bool,
}

static ON: AtomicBool = AtomicBool::new(false);
static FFT_ON: AtomicBool = AtomicBool::new(false);
static THROTTLE: AtomicBool = AtomicBool::new(false);
static RUN: AtomicBool = AtomicBool::new(false);
static UI: AtomicIsize = AtomicIsize::new(0);
static REQ_PACK: AtomicU32 = AtomicU32::new(0);
static SEQ: AtomicU64 = AtomicU64::new(0);
/// 听不到（独占模式、没有声卡）时由界面退回到总音量
static DEAF: AtomicBool = AtomicBool::new(false);
static OUT: [AtomicU32; N] = [const { AtomicU32::new(0) }; N];
static SPEC: Mutex<Option<Spectrum>> = Mutex::new(None);
static SPEC_POOL: Mutex<Option<Spectrum>> = Mutex::new(None);

fn pack_req(r: SpecReq) -> u32 {
    let r = r.clamped();
    (r.bands as u32 & 0x3FF) | ((r.fps as u32 & 0x7F) << 10) | ((r.wave as u32) << 17)
}
fn unpack_req_bits(v: u32) -> Option<SpecReq> {
    if v == 0 { return None; }
    Some(SpecReq {
        bands: (v & 0x3FF) as u16,
        fps: ((v >> 10) & 0x7F) as u8,
        wave: ((v >> 17) & 1) != 0,
    }.clamped())
}
fn unpack_req() -> Option<SpecReq> {
    if !FFT_ON.load(SeqCst) { return None; }
    unpack_req_bits(REQ_PACK.load(Relaxed))
}
fn need() -> bool { ON.load(SeqCst) || FFT_ON.load(SeqCst) }

/// 开始或停止 5 段旁听（灵动岛 / 顶栏 5 柱 / 旧版 onSpectrum(fn)）
pub fn want(on: bool, game: bool) {
    THROTTLE.store(game, Relaxed);
    ON.store(on, SeqCst);
    if on { ensure_listener(); }
}

/// 动态更新精细 FFT 频谱需求；传 None 表示无可见订阅，立即降档或退出线程
pub fn want_fft(req: Option<SpecReq>, ui: isize) {
    if ui != 0 { UI.store(ui, Relaxed); }
    match req {
        Some(r) => {
            REQ_PACK.store(pack_req(r), Relaxed);
            FFT_ON.store(true, SeqCst);
            ensure_listener();
        }
        None => {
            if FFT_ON.swap(false, SeqCst) {
                REQ_PACK.store(0, Relaxed);
                *SPEC.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
        }
    }
}

/// 进程退出时停止所有音频监听需求
pub fn stop_all() {
    ON.store(false, SeqCst);
    FFT_ON.store(false, SeqCst);
    REQ_PACK.store(0, Relaxed);
    *SPEC.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 取出最新一帧频谱快照（供 NOTE_AUDIO 消费）
pub fn take_spectrum() -> Option<Spectrum> { SPEC.lock().unwrap_or_else(|e| e.into_inner()).take() }

/// 归还已消费的频谱快照缓冲，供下一帧复用实现零堆分配
pub fn recycle_spectrum(s: Spectrum) {
    *SPEC_POOL.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
}

fn take_spec_buf(nb: usize, wave_len: usize) -> Spectrum {
    let mut s = SPEC_POOL.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
    s.bands.clear();
    s.bands.reserve(nb);
    s.wave.clear();
    s.wave.reserve(wave_len);
    s
}

fn post_spectrum(s: Spectrum) {
    let old = SPEC.lock().unwrap_or_else(|e| e.into_inner()).replace(s);
    // 还没被消费的帧已有唤醒消息，慢帧期间只替换数据。
    if let Some(prev) = old { recycle_spectrum(prev); return; }
    let ui = UI.load(Relaxed);
    if ui == 0 || unsafe { PostMessageW(Some(HWND(ui as _)), crate::WM_NOTE, WPARAM(crate::NOTE_AUDIO), LPARAM(0)).is_err() } {
        if let Some(s) = take_spectrum() { recycle_spectrum(s); }
    }
}

struct HrTimer(HANDLE);
impl Drop for HrTimer {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0.0.is_null() {
            unsafe { let _ = CloseHandle(self.0); }
        }
    }
}
impl HrTimer {
    fn new() -> Option<HrTimer> {
        unsafe {
            CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
                .ok()
                .map(HrTimer)
        }
    }
    fn sleep_ms(&self, ms: u32) {
        let due = -((ms as i64) * 10_000);
        unsafe {
            if SetWaitableTimer(self.0, &due, 0, None, None, false).is_ok() {
                let _ = WaitForSingleObject(self.0, ms.saturating_add(50));
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(ms as u64));
    }
}

fn ensure_listener() {
    if !RUN.swap(true, SeqCst) {
        let ok = std::thread::Builder::new().name("beat".into()).stack_size(256 * 1024).spawn(|| {
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            while need() {
                let r = unsafe { listen() };
                DEAF.store(r.is_err(), Relaxed);
                put([0.0; N]);
                // 输出设备换了马上重来；出错则隔一会儿再试
                if r.is_err() {
                    for _ in 0..20 {
                        if !need() { break; }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            unsafe { CoUninitialize(); }
            // 快速收起再展开可能恰好撞上旧线程退出。交还所有权后再检查一次，避免漏掉重新订阅。
            RUN.store(false, SeqCst);
            if need() { ensure_listener(); }
        }).is_ok();
        if !ok { RUN.store(false, Relaxed); DEAF.store(true, Relaxed); }
    }
}
fn put(v: [f32; N]) { for (o, x) in OUT.iter().zip(v) { o.store(x.to_bits(), Relaxed); } }
/// 各段此刻的强弱 0..1；听不到时返回 None
pub fn bands() -> Option<[f32; N]> { (!DEAF.load(Relaxed)).then(|| std::array::from_fn(|i| f32::from_bits(OUT[i].load(Relaxed)))) }

/// 带通滤波器（峰值增益为 1）
struct Band { b: f32, a1: f32, a2: f32, x1: f32, x2: f32, y1: f32, y2: f32 }
impl Band {
    fn new(f: f32, rate: f32) -> Band {
        let w = TAU * (f / rate).min(0.45);
        let k = w.sin() / (2.0 * 0.9);
        let a0 = 1.0 + k;
        Band { b: k / a0, a1: -2.0 * w.cos() / a0, a2: (1.0 - k) / a0, x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 }
    }
    fn step(&mut self, x: f32) -> f32 {
        let y = self.b * (x - self.x2) - self.a1 * self.y1 - self.a2 * self.y2;
        (self.x2, self.x1, self.y2, self.y1) = (self.x1, x, self.y1, y);
        y
    }
}

/// 把声音变成五段强弱。每段按自己最近几秒的最大值归一，所以小音量时一样有起伏
pub struct Meter { bands: [Band; N], top: [f32; N], sum: [f32; N], n: u32, chunk: u32 }
impl Meter {
    pub fn new(rate: f32) -> Meter { Meter { bands: [70.0, 230.0, 750.0, 2400.0, 7000.0].map(|f| Band::new(f, rate)), top: [0.0; N], sum: [0.0; N], n: 0, chunk: (rate * 0.012) as u32 } }
    pub fn push(&mut self, x: f32) -> Option<[f32; N]> {
        for (b, s) in self.bands.iter_mut().zip(&mut self.sum) { let y = b.step(x); *s += y * y; }
        self.n += 1;
        if self.n < self.chunk { return None; }
        let mut o = [0.0; N];
        for i in 0..N {
            let e = (self.sum[i] / self.n as f32).sqrt();
            // 约 4 秒降到一半
            self.top[i] = (self.top[i] * 0.998).max(e).max(0.0006);
            // 平方拉开强弱差别：鼓点明显，底噪不动
            let v = (e / self.top[i]).clamp(0.0, 1.0);
            o[i] = v * v * (3.0 - 2.0 * v);
            self.sum[i] = 0.0;
        }
        self.n = 0;
        Some(o)
    }
}

/// 预计算的 FFT 旋转因子、位反转交换表与频段映射（仅在采样率或段数变化时重建）
struct FftPlan {
    bitrev: Vec<(usize, usize)>,
    twiddle: Vec<(f32, f32)>,
}
impl FftPlan {
    fn new(n: usize) -> FftPlan {
        let mut bitrev = Vec::new();
        let mut j = 0usize;
        for i in 1..n {
            let mut bit = n >> 1;
            while j & bit != 0 { j ^= bit; bit >>= 1; }
            j ^= bit;
            if i < j { bitrev.push((i, j)); }
        }
        let mut twiddle = Vec::with_capacity(n / 2);
        let mut len = 2usize;
        while len <= n {
            let half = len >> 1;
            let step = -TAU / len as f32;
            for k in 0..half {
                let a = step * k as f32;
                twiddle.push((a.cos(), a.sin()));
            }
            len <<= 1;
        }
        FftPlan { bitrev, twiddle }
    }
    fn run(&self, re: &mut [f32], im: &mut [f32]) {
        let n = re.len();
        debug_assert!(n.is_power_of_two() && im.len() == n);
        for &(i, j) in &self.bitrev {
            re.swap(i, j);
            im.swap(i, j);
        }
        let mut len = 2usize;
        let mut base = 0usize;
        while len <= n {
            let half = len >> 1;
            let tw = &self.twiddle[base..base + half];
            let mut start = 0usize;
            while start < n {
                for k in 0..half {
                    let (wr, wi) = tw[k];
                    let (u, v) = (start + k, start + k + half);
                    let (tr, ti) = (wr * re[v] - wi * im[v], wr * im[v] + wi * re[v]);
                    (re[v], im[v]) = (re[u] - tr, im[u] - ti);
                    (re[u], im[u]) = (re[u] + tr, im[u] + ti);
                }
                start += len;
            }
            base += half;
            len <<= 1;
        }
    }
}

/// 预计算的实数 FFT（RFFT）：以 N/2 点复数 FFT + 共轭拆解完成 N 点实数频谱，计算量与表体积减半
struct RfftPlan {
    n: usize,
    half_plan: FftPlan,
    unpack_tw: Vec<(f32, f32)>,
}
impl RfftPlan {
    fn new(n: usize) -> RfftPlan {
        debug_assert!(n.is_power_of_two() && n >= 4);
        let q = n / 4;
        let mut unpack_tw = Vec::with_capacity(q);
        for k in 1..=q {
            let a = -TAU * k as f32 / n as f32;
            unpack_tw.push((a.cos(), a.sin()));
        }
        RfftPlan { n, half_plan: FftPlan::new(n / 2), unpack_tw }
    }
    /// 输入 re[i] = x[2i], im[i] = x[2i+1]（长度 n/2）；只计算并输出 mag[0..=max_k]
    fn run_mag(&self, re: &mut [f32], im: &mut [f32], mag: &mut [f32], max_k: usize, scale: f32) {
        let m = self.n / 2;
        let max_k = max_k.min(m - 1);
        self.half_plan.run(re, im);
        mag[0] = (re[0] + im[0]).abs() * scale;
        let q = m / 2;
        for k in 1..q {
            let j = m - k;
            if k > max_k && j > max_k { continue; }
            let (rk, ik, rj, ij) = (re[k], im[k], re[j], im[j]);
            let (er, ei) = (0.5 * (rk + rj), 0.5 * (ik - ij));
            let (or, oi) = (0.5 * (ik + ij), -0.5 * (rk - rj));
            let (wr, wi) = self.unpack_tw[k - 1];
            let (tr, ti) = (wr * or - wi * oi, wr * oi + wi * or);
            if k <= max_k {
                let (xr, xi) = (er + tr, ei + ti);
                mag[k] = (xr * xr + xi * xi).sqrt() * scale;
            }
            if j <= max_k {
                let (xr, xi) = (er - tr, -ei + ti);
                mag[j] = (xr * xr + xi * xi).sqrt() * scale;
            }
        }
        if q <= max_k {
            let (xr, xi) = (re[q], -im[q]);
            mag[q] = (xr * xr + xi * xi).sqrt() * scale;
        }
    }
}

#[derive(Clone, Copy)]
enum BandMap {
    Interp { k: usize, frac: f32 },
    Range { k0: usize, k1: usize },
}
#[derive(Clone, Copy)]
struct BandSlot { map: BandMap, tilt: f32, zone: u8 }
struct BandPlan { nb: usize, max_k: usize, slots: Vec<BandSlot> }
impl BandPlan {
    fn new(rate: f32, nb: usize) -> BandPlan {
        let half = FFT_N / 2;
        let f_lo = 20.0f32;
        let f_hi = 18_000.0f32.min(rate * 0.45).max(f_lo * 2.0);
        let ratio = f_hi / f_lo;
        let hz_per_bin = rate / FFT_N as f32;
        let mut slots = Vec::with_capacity(nb);
        let mut max_k = 0usize;
        for i in 0..nb {
            let a = f_lo * ratio.powf(i as f32 / nb as f32);
            let b = f_lo * ratio.powf((i + 1) as f32 / nb as f32);
            let center = (a * b).sqrt();
            let b0 = (a / hz_per_bin).clamp(0.5, (half - 1) as f32);
            let b1 = (b / hz_per_bin).clamp(b0, (half - 1) as f32);
            let map = if b1 - b0 < 1.0 {
                let p = (b0 + b1) * 0.5;
                let k = (p.floor() as usize).min(half - 2);
                max_k = max_k.max(k + 1);
                BandMap::Interp { k, frac: p - k as f32 }
            } else {
                let k0 = (b0.floor() as usize).min(half - 1);
                let k1 = (b1.ceil() as usize).min(half - 1);
                max_k = max_k.max(k1);
                BandMap::Range { k0, k1 }
            };
            let tilt = (center / 250.0).powf(0.28).clamp(0.75, 2.8);
            let zone = if center < 250.0 { 0 } else if center < 4000.0 { 1 } else { 2 };
            slots.push(BandSlot { map, tilt, zone });
        }
        BandPlan { nb, max_k: max_k.min(half - 1), slots }
    }
}

/// 4096 点 Hann 窗实数对数频谱分析器（镜像连续缓冲 + RFFT + 缓冲池零分配）
pub struct FftMeter {
    rate: f32,
    ring: Box<[f32; FFT_N * 2]>,
    win: Box<[f32; FFT_N]>,
    re: Box<[f32; FFT_N / 2]>,
    im: Box<[f32; FFT_N / 2]>,
    mag: Box<[f32; FFT_N / 2]>,
    plan: RfftPlan,
    band_plan: Option<BandPlan>,
    raw_buf: Vec<f32>,
    pos: usize,
    top: f32,
    last_rms: f32,
    last_active: Instant,
    emitted_silent: bool,
}

impl FftMeter {
    pub fn new(rate: f32) -> Box<FftMeter> {
        let rate = rate.max(8000.0);
        let mut win = Box::new([0.0f32; FFT_N]);
        let denom = (FFT_N - 1) as f32;
        for (i, w) in win.iter_mut().enumerate() {
            *w = 0.5 * (1.0 - (TAU * i as f32 / denom).cos());
        }
        Box::new(FftMeter {
            rate,
            ring: Box::new([0.0; FFT_N * 2]),
            win,
            re: Box::new([0.0; FFT_N / 2]),
            im: Box::new([0.0; FFT_N / 2]),
            mag: Box::new([0.0; FFT_N / 2]),
            plan: RfftPlan::new(FFT_N),
            band_plan: None,
            raw_buf: Vec::with_capacity(MAX_BANDS as usize),
            pos: 0,
            top: 0.04,
            last_rms: 0.0,
            last_active: Instant::now(),
            emitted_silent: false,
        })
    }

    pub fn push(&mut self, x: f32) {
        self.ring[self.pos] = x;
        self.ring[self.pos + FFT_N] = x;
        self.pos = (self.pos + 1) & (FFT_N - 1);
    }

    pub fn compute(&mut self, req: SpecReq, silent: bool, seq: u64) -> Spectrum {
        let req = req.clamped();
        let nb = req.bands as usize;
        let mut out_spec = take_spec_buf(nb, if req.wave { WAVE_N } else { 0 });
        out_spec.seq = seq;
        if silent {
            self.top = 0.04;
            out_spec.bands.resize(nb, 0.0);
            if req.wave { out_spec.wave.resize(WAVE_N, 0.0); }
            out_spec.bass = 0.0;
            out_spec.mid = 0.0;
            out_spec.high = 0.0;
            out_spec.peak = 0.0;
            out_spec.silent = true;
            return out_spec;
        }
        if self.band_plan.as_ref().is_none_or(|p| p.nb != nb) {
            self.band_plan = Some(BandPlan::new(self.rate, nb));
        }
        let max_k = self.band_plan.as_ref().unwrap().max_k;
        let scale = 4.0 / FFT_N as f32;
        let half = FFT_N / 2;
        let src = &self.ring[self.pos..self.pos + FFT_N];
        let mut sum_sq = 0.0f32;
        for i in 0..half {
            let s0 = src[i * 2];
            let s1 = src[i * 2 + 1];
            sum_sq += s0 * s0 + s1 * s1;
            self.re[i] = s0 * self.win[i * 2];
            self.im[i] = s1 * self.win[i * 2 + 1];
        }
        self.last_rms = (sum_sq / FFT_N as f32).sqrt();
        self.plan.run_mag(&mut *self.re, &mut *self.im, &mut *self.mag, max_k, scale);

        let bp = self.band_plan.as_ref().unwrap();
        self.raw_buf.clear();
        let mut frame_max = 0.0f32;

        for slot in &bp.slots {
            let e = match slot.map {
                BandMap::Interp { k, frac } => self.mag[k] * (1.0 - frac) + self.mag[k + 1] * frac,
                BandMap::Range { k0, k1 } => {
                    let (mut sum, mut mx) = (0.0f32, 0.0f32);
                    for k in k0..=k1 {
                        let m = self.mag[k];
                        sum += m;
                        mx = mx.max(m);
                    }
                    let avg = sum / (k1 - k0 + 1) as f32;
                    mx * 0.65 + avg * 0.35
                }
            };
            let v = e * slot.tilt;
            frame_max = frame_max.max(v);
            self.raw_buf.push(v);
        }

        let decay = (-1.0 / (req.fps as f32 * 3.2)).exp();
        self.top = (self.top * decay).max(frame_max).max(0.015);
        let floor_db = -48.0f32;
        let inv_span = 1.0 / -floor_db;
        // 20 * log10(v / top) == (log2(v) - log2(top)) * (20 / log2(10))
        let top_log2 = self.top.log2();
        let floor_v = self.top * 1e-6;
        const LOG2_TO_DB: f32 = 6.0205999;
        let (mut bass, mut mid, mut high, mut peak) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        let (mut bn, mut mn, mut hn) = (0u32, 0u32, 0u32);

        for (&v, slot) in self.raw_buf.iter().zip(&bp.slots) {
            let db = (v.max(floor_v).log2() - top_log2) * LOG2_TO_DB;
            let t = ((db - floor_db) * inv_span).clamp(0.0, 1.0);
            let out = t * t * (3.0 - 2.0 * t);
            let out = if out < 0.01 { 0.0 } else { out };
            out_spec.bands.push(out);
            peak = peak.max(out);
            match slot.zone {
                0 => { bass += out; bn += 1; }
                1 => { mid += out; mn += 1; }
                _ => { high += out; hn += 1; }
            }
        }
        let avg_or = |s: f32, n: u32| if n > 0 { (s / n as f32).clamp(0.0, 1.0) } else { 0.0 };

        if req.wave {
            let step = WAVE_WIN / WAVE_N;
            let start = self.pos + FFT_N - WAVE_WIN;
            let gain = (0.35 / self.last_rms.max(0.04)).clamp(1.0, 4.0);
            let wsrc = &self.ring[start..start + WAVE_WIN];
            for i in 0..WAVE_N {
                out_spec.wave.push((wsrc[i * step] * gain).clamp(-1.0, 1.0));
            }
        }

        out_spec.bass = avg_or(bass, bn);
        out_spec.mid = avg_or(mid, mn);
        out_spec.high = avg_or(high, hn);
        out_spec.peak = peak;
        out_spec.silent = false;
        out_spec
    }

    fn recent_rms(&self) -> f32 {
        let check = 512usize;
        let slice = &self.ring[self.pos + FFT_N - check..self.pos + FFT_N];
        let sum: f32 = slice.iter().map(|&s| s * s).sum();
        (sum / check as f32).sqrt()
    }

    fn step_emit(&mut self, req: SpecReq, quiet_flag: bool) -> Option<Spectrum> {
        // 回环暂停可能没有静音包来覆盖上一帧。归零后再恢复播放也不能混入旧采样。
        if quiet_flag && !self.emitted_silent {
            self.ring.fill(0.0);
        }
        let rms = if quiet_flag { 0.0 } else { self.recent_rms() };
        if rms >= WAKE_RMS || (!self.emitted_silent && rms >= SILENCE_RMS) {
            self.last_active = Instant::now();
            self.emitted_silent = false;
        }
        let is_silent = self.last_active.elapsed() >= SILENCE_HOLD;
        if is_silent {
            if self.emitted_silent { return None; }
            self.emitted_silent = true;
            let seq = SEQ.fetch_add(1, Relaxed) + 1;
            return Some(self.compute(req, true, seq));
        }
        let seq = SEQ.fetch_add(1, Relaxed) + 1;
        let mut frame = self.compute(req, quiet_flag, seq);
        frame.silent = false; // 仅在达到 SILENCE_HOLD 时发一次终止帧
        Some(frame)
    }
}

unsafe fn listen() -> Result<()> {
    let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
    let id = |d: &IMMDevice| d.GetId().map(|p| { let s = p.to_string().unwrap_or_default(); CoTaskMemFree(Some(p.0 as _)); s });
    let dev = en.GetDefaultAudioEndpoint(eRender, eConsole)?;
    let me = id(&dev)?;
    let c: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
    let f = c.GetMixFormat()?;
    let (ch, bits, rate) = ((*f).nChannels as usize, (*f).wBitsPerSample, (*f).nSamplesPerSec);
    let r = c.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 1_000_000, 0, f, None);
    CoTaskMemFree(Some(f as _));
    r?;
    let cap: IAudioCaptureClient = c.GetService()?;
    c.Start()?;
    let mut m = Meter::new(rate as f32);
    let mut fft: Option<Box<FftMeter>> = None;
    let hr = HrTimer::new();
    let mut last_emit = Instant::now() - Duration::from_secs(1);
    let mut heard = Instant::now();
    let mut check = Instant::now();

    while need() {
        let req = unpack_req();
        if req.is_some() && fft.is_none() {
            fft = Some(FftMeter::new(rate as f32));
            last_emit = Instant::now() - Duration::from_secs(1);
        } else if req.is_none() && fft.is_some() {
            fft = None;
        }
        let fft_silent = fft.as_ref().is_some_and(|f| f.emitted_silent);
        let wait_ms = if THROTTLE.load(Relaxed) { 40 } else if req.is_some() && !fft_silent { 6 } else if req.is_some() && !ON.load(Relaxed) { 35 } else { 9 };
        if let Some(t) = hr.as_ref().filter(|_| wait_ms <= 16) { t.sleep_ms(wait_ms); }
        else { std::thread::sleep(Duration::from_millis(wait_ms as u64)); }
        while cap.GetNextPacketSize()? > 0 {
            let (mut p, mut n, mut fl) = (std::ptr::null_mut(), 0u32, 0u32);
            cap.GetBuffer(&mut p, &mut n, &mut fl, None, None)?;
            let quiet = fl & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
            let want_b = ON.load(Relaxed);
            if ch > 0 && !p.is_null() {
                if quiet {
                    if want_b {
                        for _ in 0..n as usize {
                            if let Some(v) = m.push(0.0) { put(v); }
                        }
                    }
                    if let Some(fm) = fft.as_mut() {
                        for _ in 0..n as usize { fm.push(0.0); }
                    }
                } else if ch == 2 && bits == 32 {
                    let s = p as *const f32;
                    for i in 0..n as usize {
                        let l = s.add(i * 2).read_unaligned();
                        let r = s.add(i * 2 + 1).read_unaligned();
                        let x = (l + r) * 0.5;
                        let x = if x.is_finite() { x } else { 0.0 };
                        if want_b {
                            if let Some(v) = m.push(x) { put(v); }
                        }
                        if let Some(fm) = fft.as_mut() { fm.push(x); }
                    }
                } else {
                    for i in 0..n as usize {
                        let x = if bits == 32 { (0..ch).map(|k| (p as *const f32).add(i * ch + k).read_unaligned()).sum::<f32>() / ch as f32 } else if bits == 16 { (0..ch).map(|k| (p as *const i16).add(i * ch + k).read_unaligned() as f32 / 32768.0).sum::<f32>() / ch as f32 } else { 0.0 };
                        let x = if x.is_finite() { x } else { 0.0 };
                        if want_b {
                            if let Some(v) = m.push(x) { put(v); }
                        }
                        if let Some(fm) = fft.as_mut() { fm.push(x); }
                    }
                }
            }
            cap.ReleaseBuffer(n)?;
            if !quiet { heard = Instant::now(); }
        }
        // WASAPI 回环在所有播放流暂停后会直接停止吐包（不再发静音包），须直接按无声时长判定静音
        let no_audio = heard.elapsed() > Duration::from_millis(120);
        if no_audio { put([0.0; N]); }
        if let (Some(req), Some(fm)) = (req, fft.as_mut()) {
            let gap = Duration::from_secs_f32(1.0 / req.fps.max(1) as f32);
            let now = Instant::now();
            if now.saturating_duration_since(last_emit) >= gap {
                if let Some(spec) = fm.step_emit(req, no_audio) {
                    post_spectrum(spec);
                }
                last_emit = if now.saturating_duration_since(last_emit) > gap.saturating_mul(2) { now } else { last_emit + gap };
            }
        }
        if check.elapsed() > Duration::from_secs(2) {
            check = Instant::now();
            // 换了默认输出设备：回到外层重新打开
            if id(&en.GetDefaultAudioEndpoint(eRender, eConsole)?)? != me { break; }
        }
    }
    let _ = c.Stop();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn feed(m: &mut Meter, f: f32, amp: f32, n: usize) -> [f32; N] {
        let mut o = [0.0; N];
        for i in 0..n { if let Some(v) = m.push(amp * (i as f32 * f * TAU / 48000.0).sin()) { o = v; } }
        o
    }
    #[test]
    fn bands_follow_pitch() {
        for (f, i) in [(70.0, 0), (7000.0, 4)] {
            let mut m = Meter::new(48000.0);
            for f in [70.0, 230.0, 750.0, 2400.0, 7000.0] { feed(&mut m, f, 0.3, 9600); }
            let v = feed(&mut m, f, 0.3, 9600);
            assert!(v[i] > 0.8 && v.iter().enumerate().all(|(k, x)| k == i || *x < 0.5), "{f}: {v:?}");
            assert!(feed(&mut m, f, 0.0, 9600).iter().all(|x| *x < 0.02));
        }
    }
    #[test]
    fn fft_hits_expected_pitch_bands() {
        for (freq, lo, hi) in [(60.0f32, 0usize, 14usize), (1000.0, 30, 42), (8000.0, 50, 60)] {
            let mut fm = FftMeter::new(48000.0);
            for i in 0..FFT_N * 2 { fm.push(0.35 * (i as f32 * freq * TAU / 48000.0).sin()); }
            let s = fm.compute(SpecReq { bands: 64, fps: 60, wave: true }, false, 1);
            let (pk_i, pk_v) = s.bands.iter().copied().enumerate().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
            assert!((lo..=hi).contains(&pk_i) && pk_v > 0.9, "freq={freq} pk_i={pk_i} pk_v={pk_v}");
            assert_eq!(s.wave.len(), WAVE_N);
            assert!(s.wave.iter().all(|w| w.is_finite() && (-1.0..=1.0).contains(w)));
            if freq < 200.0 { assert!(s.bass > s.mid && s.bass > s.high, "{s:?}"); }
            else if freq < 2000.0 { assert!(s.mid > s.bass && s.mid > s.high, "{s:?}"); }
            else { assert!(s.high > s.bass && s.high > s.mid, "{s:?}"); }
        }
    }
    #[test]
    fn fft_interpolates_low_bands_without_dead_bars() {
        let mut fm = FftMeter::new(48000.0);
        for i in 0..FFT_N {
            let t = i as f32 / 48000.0;
            fm.push(0.25 * (t * 45.0 * TAU).sin() + 0.25 * (t * 85.0 * TAU).sin());
        }
        let s = fm.compute(SpecReq { bands: 64, fps: 60, wave: false }, false, 2);
        assert!(s.wave.is_empty());
        assert!(s.bands[5..20].iter().filter(|&&v| v > 0.4).count() >= 5, "{:?}", &s.bands[0..24]);
    }
    #[test]
    fn stopped_loopback_does_not_repeat_the_last_packet() {
        let mut fm = FftMeter::new(48000.0);
        let req = SpecReq { bands: 64, fps: 60, wave: true };
        for i in 0..FFT_N { fm.push(0.4 * (i as f32 * 440.0 * TAU / 48000.0).sin()); }
        assert!(fm.step_emit(req, false).unwrap().peak > 0.5);
        let frame = fm.step_emit(req, true).unwrap();
        assert!(!frame.silent && frame.peak == 0.0);
        assert!(frame.wave.iter().all(|&x| x == 0.0));
        assert_eq!(fm.recent_rms(), 0.0);
    }
    #[test]
    fn fft_scales_band_counts_and_silence_handoff() {
        let mut fm = FftMeter::new(48000.0);
        for nb in [8u16, 16, 32, 64, 128, 256] {
            let s = fm.compute(SpecReq { bands: nb, fps: 30, wave: false }, false, 3);
            assert_eq!(s.bands.len(), nb as usize);
        }
        let req = SpecReq { bands: 256, fps: 60, wave: true };
        assert_eq!(unpack_req_bits(pack_req(req)), Some(req));
        fm.last_active = Instant::now() - Duration::from_secs(3);
        let first = fm.step_emit(SpecReq { bands: 32, fps: 30, wave: true }, true).expect("first silent frame");
        assert!(first.silent && first.peak == 0.0 && first.bands.iter().all(|&v| v == 0.0) && first.wave.iter().all(|&v| v == 0.0));
        assert!(fm.step_emit(SpecReq { bands: 32, fps: 30, wave: true }, true).is_none());
        for i in 0..512 { fm.push(0.3 * (i as f32 * 440.0 * TAU / 48000.0).sin()); }
        let back = fm.step_emit(SpecReq { bands: 32, fps: 30, wave: false }, false).expect("wake frame");
        assert!(!back.silent && back.peak > 0.5);
    }
    #[test]
    fn fft_plan_matches_direct_dft_bins() {
        let plan = FftPlan::new(64);
        let mut re = [0.0f32; 64];
        let mut im = [0.0f32; 64];
        for (i, x) in re.iter_mut().enumerate() {
            *x = 0.6 * (TAU * 5.0 * i as f32 / 64.0).sin() + 0.3 * (TAU * 17.0 * i as f32 / 64.0).cos();
        }
        let orig = re;
        plan.run(&mut re, &mut im);
        for k in 0..32 {
            let (mut dr, mut di) = (0.0f32, 0.0f32);
            for (n, &x) in orig.iter().enumerate() {
                let a = -TAU * k as f32 * n as f32 / 64.0;
                dr += x * a.cos();
                di += x * a.sin();
            }
            assert!((re[k] - dr).abs() < 1e-3 && (im[k] - di).abs() < 1e-3, "bin {k}: ({},{}) vs ({dr},{di})", re[k], im[k]);
        }
    }
    #[test]
    fn rfft_matches_direct_dft_magnitude() {
        let rplan = RfftPlan::new(64);
        let mut x = [0.0f32; 64];
        for (i, v) in x.iter_mut().enumerate() {
            *v = 0.55 * (TAU * 3.0 * i as f32 / 64.0).sin()
                + 0.35 * (TAU * 13.0 * i as f32 / 64.0).cos()
                + 0.15 * (TAU * 29.0 * i as f32 / 64.0).sin();
        }
        let mut re = [0.0f32; 32];
        let mut im = [0.0f32; 32];
        let mut mag = [0.0f32; 32];
        for i in 0..32 { re[i] = x[i * 2]; im[i] = x[i * 2 + 1]; }
        rplan.run_mag(&mut re, &mut im, &mut mag, 31, 1.0);
        for k in 0..32 {
            let (mut dr, mut di) = (0.0f32, 0.0f32);
            for (n, &v) in x.iter().enumerate() {
                let a = -TAU * k as f32 * n as f32 / 64.0;
                dr += v * a.cos();
                di += v * a.sin();
            }
            let dmag = (dr * dr + di * di).sqrt();
            assert!((mag[k] - dmag).abs() < 1e-3, "bin {k}: {} vs {dmag}", mag[k]);
        }
    }
}
