//! Opt-in, local clipboard bitmap offers. No file is written before explicit interaction.
use crate::{
    app::App,
    gfx::{rgba, Al, Gfx, Surface, R},
    island::{Do, Flash},
    popup::Act,
    tasks, SURF_CLASS,
};
use std::{
    io::Write,
    sync::mpsc::{Receiver, TryRecvError},
    time::{Duration, Instant},
};
#[cfg(any(test, feature = "shot"))]
use windows::Win32::Graphics::Imaging::*;
#[cfg(any(test, feature = "shot"))]
use windows::Win32::System::Com::StructuredStorage::*;
use windows::Win32::{
    Foundation::*,
    System::{
        Com::*,
        DataExchange::*,
        Ole::{CF_BITMAP, CF_DIB, CF_DIBV5},
    },
    UI::{Shell::*, WindowsAndMessaging::GetCursorPos},
};

pub const TIMER: usize = 110;
#[cfg(any(test, feature = "shot"))]
const LIMIT: usize = 64 * 1024 * 1024;
pub fn picture(f: &Flash) -> bool {
    matches!(f, Flash::Msg(_, _, _, _, Some(Act::Isle(Do::Shot))))
}

#[cfg(any(test, feature = "shot"))]
struct Bitmap {
    w: u32,
    h: u32,
    px: Vec<u8>,
}
#[cfg(any(test, feature = "shot"))]
impl Bitmap {
    // Uncompressed, little-endian CF_DIB. Rows are padded to a DWORD.
    #[cfg(test)]
    fn decode(mut bytes: Vec<u8>) -> Option<Self> {
        let get = |i: usize| Some(i32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?));
        let (hdr, w, h) = (get(0)?, get(4)?, get(8)?);
        if ![40, 52, 56, 108, 124].contains(&hdr)
            || !(1..=16384).contains(&w)
            || !(1..=16384).contains(&h.unsigned_abs())
            || get(32)? != 0
            || bytes.get(12..14)? != [1, 0]
        {
            return None;
        }
        let bpp = match bytes.get(14..16)? {
            [24, 0] => 3,
            [32, 0] => 4,
            _ => return None,
        };
        let offset = match get(16)? {
            0 => hdr as usize,
            // BI_BITFIELDS stores the three channel masks after BITMAPINFOHEADER
            // or inside a larger V4/V5 header. Only accept standard BGRA order.
            3 if bpp == 4 && [get(40)?, get(44)?, get(48)?] == [0xff0000, 0xff00, 0xff] => {
                (hdr as usize).max(52)
            }
            _ => return None,
        };
        let (width, height) = (w as usize, h.unsigned_abs() as usize);
        let stride = (width * bpp + 3) & !3;
        let n = width * height * 4;
        if n > LIMIT {
            return None;
        }
        // The clipboard copy already belongs to this worker. Reuse it for BGRA
        // instead of holding a second full-resolution bitmap during conversion.
        let end = offset.checked_add(stride * height)?;
        if end > bytes.len() {
            return None;
        }
        // A 24-bit source can grow by up to one third. Avoid doubling its
        // allocation (and exceeding the decoded image limit) on expansion.
        if n > bytes.len() {
            bytes.try_reserve_exact(n - bytes.len()).ok()?;
        }
        bytes.copy_within(offset..end, 0);
        bytes.resize(n, 0);
        if bpp == 4 {
            for p in bytes.chunks_exact_mut(4) {
                p[3] = 255;
            }
        } else {
            // Padded BGR rows never exceed the BGRA stride. Expand backwards
            // so writing a wider pixel cannot overwrite an unread source pixel.
            for y in (0..height).rev() {
                for x in (0..width).rev() {
                    let src = y * stride + x * 3;
                    let dst = (y * width + x) * 4;
                    let pixel = [bytes[src], bytes[src + 1], bytes[src + 2], 255];
                    bytes[dst..dst + 4].copy_from_slice(&pixel);
                }
            }
        }
        if h > 0 {
            let row = width * 4;
            for y in 0..height / 2 {
                let (top, bottom) = bytes.split_at_mut((height - 1 - y) * row);
                top[y * row..][..row].swap_with_slice(&mut bottom[..row]);
            }
        }
        Some(Self {
            w: w as u32,
            h: h.unsigned_abs(),
            px: bytes,
        })
    }
    #[cfg(test)]
    fn thumb(&self) -> Self {
        let k = self.w.max(self.h).div_ceil(256);
        let (w, h) = (self.w.div_ceil(k), self.h.div_ceil(k));
        let mut px = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * self.w + x) * k * 4) as usize;
                px.extend_from_slice(&self.px[i..i + 4]);
            }
        }
        Self { w, h, px }
    }
    unsafe fn png(&self) -> windows::core::Result<Vec<u8>> {
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), true)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
        let frame = frame.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
        frame.Initialize(None)?;
        frame.SetSize(self.w, self.h)?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt)?;
        if fmt != GUID_WICPixelFormat32bppBGRA {
            return Err(E_FAIL.into());
        }
        frame.WritePixels(self.h, self.w * 4, &self.px)?;
        frame.Commit()?;
        enc.Commit()?;
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        if stat.cbSize > (LIMIT + 1024 * 1024) as u64 {
            return Err(E_FAIL.into());
        }
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut bytes = vec![0; stat.cbSize as usize];
        let mut n = 0;
        stream
            .Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut n))
            .ok()?;
        if n as usize != bytes.len() {
            return Err(E_FAIL.into());
        }
        Ok(bytes)
    }
}
struct Picture {
    thumb_w: u32,
    thumb_h: u32,
    thumb_px: std::sync::Arc<Vec<u8>>,
    png: std::sync::Arc<Vec<u8>>,
    label: String,
}
impl Picture {
    fn from_clip_img(img: tasks::ClipImg) -> Self {
        Self {
            thumb_w: img.thumb_w,
            thumb_h: img.thumb_h,
            thumb_px: img.thumb_px,
            png: img.png,
            label: format!("{} × {}", img.w, img.h),
        }
    }
    fn draw_thumb(&self, g: &Gfx, r: R) {
        let k = (r.w / self.thumb_w as f32).min(r.h / self.thumb_h as f32);
        let (w, h) = (self.thumb_w as f32 * k, self.thumb_h as f32 * k);
        if let Some(img) = g.bitmap_wh(self.thumb_w, self.thumb_h, &self.thumb_px) {
            g.image_round(
                &img,
                R::new(r.x + (r.w - w) / 2., r.y + (r.h - h) / 2., w, h),
                4.,
            );
        }
    }
}
// Use the clipboard result, never register or intercept WeChat/Windows hotkeys.
// PNG can be much smaller than the DIB, and keeps the original alpha channel.
fn image_formats() -> [u32; 4] {
    static FORMATS: std::sync::OnceLock<[u32; 4]> = std::sync::OnceLock::new();
    *FORMATS.get_or_init(|| unsafe {
        [
            RegisterClipboardFormatW(windows::core::w!("PNG")),
            RegisterClipboardFormatW(windows::core::w!("image/png")),
            CF_DIB.0 as u32,
            CF_DIBV5.0 as u32,
        ]
    })
}
fn available(id: u32) -> bool {
    id != 0 && unsafe { IsClipboardFormatAvailable(id) }.is_ok()
}

// GlobalSize reports allocated bytes and can include padding beyond IEND.
#[cfg(any(test, feature = "shot"))]
fn png_length(bytes: &[u8]) -> Option<usize> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut offset = 8usize;
    loop {
        let chunk = bytes.get(offset..)?;
        let size = u32::from_be_bytes(chunk.get(..4)?.try_into().ok()?) as usize;
        offset = offset.checked_add(12)?.checked_add(size)?;
        if offset > bytes.len() {
            return None;
        }
        if chunk.get(4..8)? == b"IEND" {
            return (size == 0).then_some(offset);
        }
    }
}
#[cfg(any(test, feature = "shot"))]
fn from_png(mut bytes: Vec<u8>) -> Option<Picture> {
    bytes.truncate(png_length(&bytes)?);
    let (thumb, label) = png_thumbnail(&bytes)?;
    Some(Picture {
        thumb_w: thumb.w,
        thumb_h: thumb.h,
        thumb_px: thumb.px.into(),
        png: bytes.into(),
        label,
    })
}

#[cfg(any(test, feature = "shot"))]
fn png_thumbnail(bytes: &[u8]) -> Option<(Bitmap, String)> {
    unsafe {
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        // WIC borrows the PNG buffer until the frame and stream leave this scope.
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = f
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0
            || height == 0
            || width.max(height) > 16384
            || width as u64 * height as u64 * 4 > LIMIT as u64
        {
            return None;
        }
        let scale = width.max(height).div_ceil(256);
        let (w, h) = (width.div_ceil(scale), height.div_ceil(scale));
        let scaler = f.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&frame, w, h, WICBitmapInterpolationModeFant)
            .ok()?;
        let converter = f.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let mut px = vec![0; (w * h * 4) as usize];
        converter
            .CopyPixels(std::ptr::null(), w * 4, &mut px)
            .ok()?;
        Some((Bitmap { w, h, px }, format!("{width} × {height}")))
    }
}
#[cfg(test)]
fn first_image(mut fetch: impl FnMut(u32) -> Option<Vec<u8>>) -> Option<Picture> {
    for (idx, id) in image_formats().into_iter().enumerate() {
        let Some(bytes) = fetch(id) else { continue };
        if idx < 2 {
            if let Some(pic) = from_png(bytes) {
                return Some(pic);
            }
            continue;
        }
        let Some(bitmap) = Bitmap::decode(bytes) else {
            continue;
        };
        if let Ok(png) = unsafe { bitmap.png() } {
            let thumb = bitmap.thumb();
            return Some(Picture {
                thumb_w: thumb.w,
                thumb_h: thumb.h,
                thumb_px: thumb.px.into(),
                png: png.into(),
                label: format!("{} × {}", bitmap.w, bitmap.h),
            });
        }
    }
    None
}
static OFFER_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub fn cancel_pending_reads() {
    OFFER_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

fn read_if(seq: u32, still_valid: impl Fn() -> bool) -> Option<Picture> {
    tasks::shared_clip_image_for_seq_if(seq, still_valid).map(Picture::from_clip_img)
}
fn save(bytes: &[u8]) -> Option<String> {
    let dir = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_Pictures, KF_FLAG_DEFAULT, None).ok()?;
        let path = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        std::path::PathBuf::from(path.ok()?).join("DeskGlaze")
    };
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_millis();
    let path = dir.join(format!("DeskGlaze-{stamp}.png"));
    let mut file = std::fs::File::create_new(&path).ok()?;
    if file.write_all(bytes).is_err() {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return None;
    }
    Some(path.to_string_lossy().into())
}
#[derive(Default)]
pub struct Offer {
    queued: Option<(u32, Instant)>,
    pending: Option<(u32, Receiver<Option<Picture>>)>,
    current: Option<Picture>,
    flight: Option<(Surface, POINT, Instant)>,
    until: Option<Instant>,
}
impl Offer {
    pub fn paint(&self, g: &Gfx, r: R) {
        if let Some(pic) = &self.current {
            pic.draw_thumb(g, R::new(r.x + 14., r.y + 5., 62., r.h - 10.));
            g.text(
                t!("island.shot"),
                R::new(r.x + 84., r.y + 3., r.w - 94., r.h * 0.52),
                12.,
                true,
                Al::L,
                rgba(0xFFFFFF, 1.),
            );
            g.text(
                &pic.label,
                R::new(r.x + 84., r.y + r.h * 0.50, r.w - 94., r.h * 0.43),
                11.,
                false,
                Al::L,
                rgba(0xFFFFFF, 0.72),
            );
        }
    }
}
impl App {
    /// Offscreen QA uses generated pixels. Do not read or overwrite the user's clipboard.
    #[cfg(feature = "shot")]
    pub fn offer_fixture(&mut self) {
        let mut px = vec![0; 320 * 180 * 4];
        for (n, pixel) in px.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&[180, (n / 320) as u8, (n % 320 * 255 / 320) as u8, 255]);
        }
        let bitmap = Bitmap { w: 320, h: 180, px };
        let pic = from_png(unsafe { bitmap.png().unwrap() }).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(Some(pic)).unwrap();
        self.offer.pending = Some((unsafe { GetClipboardSequenceNumber() }, rx));
        self.offer_tick();
    }

    pub fn offer_begin(&mut self) {
        if self.cfg.isle_shot_secs == 0 || self.island.is_none() || self.cfg.dnd {
            return;
        }
        let seq = unsafe { GetClipboardSequenceNumber() };
        if tasks::is_self_clip_seq(seq) {
            return;
        }
        if self.offer.pending.as_ref().is_some_and(|p| p.0 == seq) {
            return;
        }
        self.offer.queued = None;
        if !image_formats().into_iter().any(available) && !available(CF_BITMAP.0 as u32) {
            return;
        }
        // Capture overlays can still be fullscreen at WM_CLIPBOARDUPDATE. Keep only
        // the sequence number while waiting, coalesce multiple writes from one snip.
        self.offer.queued = Some((seq, Instant::now() + Duration::from_millis(2300)));
        self.timer(TIMER, 60);
    }
    fn offer_read(&mut self, seq: u32) {
        let my_gen = OFFER_GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("island image".into())
            .spawn(move || {
                let _ = tx.send(read_if(seq, || {
                    OFFER_GEN.load(std::sync::atomic::Ordering::SeqCst) == my_gen
                        && tasks::clip_seq() == seq
                }));
            })
            .is_ok()
        {
            self.offer.pending = Some((seq, rx));
            self.timer(TIMER, 25);
        }
    }
    pub fn offer_tick(&mut self) {
        let queued = self.offer.queued.take().filter(|(seq, expires)| {
            Instant::now() < *expires && *seq == unsafe { GetClipboardSequenceNumber() }
        });
        let defer = self.defer_clip_img_capture();
        if defer || self.cfg.dnd || self.island.is_none() || self.cfg.isle_shot_secs == 0 {
            cancel_pending_reads();
            self.offer = Default::default();
            if !self.hist_img_on() {
                tasks::clear_shared_clip_image_cache();
            }
            if defer && !self.cfg.dnd && self.island.is_some() && self.cfg.isle_shot_secs > 0 {
                self.offer.queued = queued;
            }
            if self.island.as_ref().is_some_and(|i| i.offering()) {
                self.untimer(crate::app::T_FLASH);
                self.isle_flash_end();
            }
            if self.offer.queued.is_some() {
                self.timer(TIMER, 80);
            } else {
                self.untimer(TIMER);
            }
            return;
        }
        if let Some((seq, deadline)) = queued {
            if self.offer.pending.is_none() && !self.island.as_ref().unwrap().busy_for_offer() {
                self.offer_read(seq);
            } else {
                self.offer.queued = Some((seq, deadline));
            }
        }
        if let Some((seq, rx)) = self.offer.pending.take() {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.offer.pending = Some((seq, rx));
                }
                _ if seq != unsafe { GetClipboardSequenceNumber() } => self.offer_begin(),
                Ok(Some(pic)) => {
                    let i = self.island.as_ref().unwrap();
                    if i.busy_for_offer() {
                        if !self.hist_img_on() {
                            tasks::clear_shared_clip_image_cache();
                        } else {
                            tasks::evict_expired_shared_clip_image(Duration::from_secs(5));
                        }
                        self.timer(TIMER, 100);
                        return;
                    }
                    self.offer.flight = None;
                    if self.fx_ok() {
                        let mut pt = POINT::default();
                        if let Ok(mut s) = Surface::bare(SURF_CLASS, false, self.scale) {
                            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                                s.pass();
                                s.place(
                                    pt.x,
                                    pt.y,
                                    (100. * self.scale) as i32,
                                    (70. * self.scale) as i32,
                                );
                                s.draw(&self.g, |g| pic.draw_thumb(g, R::new(1., 1., 98., 68.)));
                                s.show(true);
                                self.offer.flight = Some((s, pt, Instant::now()));
                            }
                        }
                    }
                    self.offer.current = Some(pic);
                    self.offer.until = Some(Instant::now() + Duration::from_secs(self.cfg.isle_shot_secs.into()));
                    self.island_flash(Flash::Msg(
                        0xE722,
                        0x579EFF,
                        t!("island.shot").into(),
                        String::new(),
                        Some(Act::Isle(Do::Shot)),
                    ));
                }
                _ => {
                    if self.offer.current.is_none() && self.offer.queued.is_none() && !self.hist_img_on() {
                        tasks::clear_shared_clip_image_cache();
                    }
                }
            }
        }
        if let Some((s, from, at)) = &mut self.offer.flight {
            let t = (at.elapsed().as_secs_f32() * self.cfg.rate() / 0.32).min(1.);
            let k = crate::motion::ease(t);
            let x = (self.screen.left + self.screen.right - s.w) / 2;
            let y = self.island.as_ref().map_or(self.screen.top, |i| i.surf.y);
            s.shift(
                from.x + ((x - from.x) as f32 * k) as i32,
                from.y + ((y - from.y) as f32 * k) as i32,
            );
            if t < 1. {
                self.timer(TIMER, 15);
                return;
            }
            self.offer.flight = None;
        }
        if let Some(until) = self.offer.until {
            if Instant::now() < until {
                self.timer(TIMER, 100);
                return;
            }
            self.offer.current = None;
            self.offer.until = None;
            if self.offer.pending.is_none() {
                cancel_pending_reads();
            }
            if !self.hist_img_on() && self.offer.pending.is_none() && self.offer.queued.is_none() {
                tasks::clear_shared_clip_image_cache();
            } else {
                tasks::evict_expired_shared_clip_image(Duration::from_secs(5));
            }
            if self.island.as_ref().is_some_and(|i| i.offering()) {
                self.untimer(crate::app::T_FLASH);
                self.isle_flash_end();
            }
        }
        if self.offer.pending.is_none() && self.offer.queued.is_none() {
            if self.offer.current.is_none() && !self.hist_img_on() {
                tasks::clear_shared_clip_image_cache();
            }
            self.untimer(TIMER);
        }
    }
    pub fn offer_save(&mut self, drag: bool) {
        let Some(pic) = self.offer.current.take() else {
            return;
        };
        if self.offer.pending.is_none() {
            cancel_pending_reads();
        }
        if !self.hist_img_on() && self.offer.pending.is_none() && self.offer.queued.is_none() {
            tasks::clear_shared_clip_image_cache();
        } else {
            tasks::evict_expired_shared_clip_image(Duration::from_secs(5));
        }
        self.offer.flight = None;
        self.offer.until = None;
        if self.offer.pending.is_none() && self.offer.queued.is_none() {
            self.untimer(TIMER);
        }
        self.untimer(crate::app::T_FLASH);
        self.isle_flash_end();
        let Some(path) = save(&pic.png) else {
            return self.say(0xE783, 0xFF7040, t!("island.shot.fail"), "");
        };
        if drag {
            let hwnd = self.island.as_ref().map_or(0, |i| i.surf.hwnd.0 as isize);
            crate::drop::MINE.store(hwnd, std::sync::atomic::Ordering::Relaxed);
            tasks::drag_paths(std::slice::from_ref(&path), true);
            crate::drop::MINE.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        self.isle_drop(vec![path]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// One 4K clipboard bitmap via the real production decode pipeline, without touching the real clipboard or saving a file.
    #[test]
    #[ignore = "4K bitmap resource profile, run in a separate process"]
    fn dib_offer_profile() {
        use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let peak = || unsafe {
            let mut m = PROCESS_MEMORY_COUNTERS::default();
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut m,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
            .unwrap();
            m.PeakWorkingSetSize / 1024
        };
        let (w, h) = (3840i32, 2160i32);
        let mut dib = vec![0; 40 + (w * h * 4) as usize];
        dib[0] = 40;
        dib[4..8].copy_from_slice(&w.to_le_bytes());
        dib[8..12].copy_from_slice(&h.to_le_bytes());
        dib[12] = 1;
        dib[14] = 32;
        for (i, p) in dib[40..].chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[(i / 3840) as u8, (i / 8) as u8, i as u8, 0]);
        }
        let start = peak();
        let now = Instant::now();
        let pic = tasks::decode_raw_dib_for_profile(dib).map(Picture::from_clip_img).unwrap();
        let elapsed = now.elapsed();
        assert_eq!((pic.thumb_w, pic.thumb_h), (256, 144));
        println!(
            "PROFILE 4k_dib elapsed_us={} extra_peak_KiB={}",
            elapsed.as_micros(),
            peak().saturating_sub(start)
        );
        unsafe { CoUninitialize() };
    }
    /// One ~10 MiB 4K PNG via the real production zero-copy decode pipeline.
    #[test]
    #[ignore = "4K PNG resource profile, run in a separate process"]
    fn png_offer_profile() {
        use windows::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap() };
        let peak = || unsafe {
            let mut m = PROCESS_MEMORY_COUNTERS::default();
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                &mut m,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
            .unwrap();
            m.PeakWorkingSetSize / 1024
        };
        let png = if let Ok(path) = std::env::var("DESKGLAZE_PROFILE_PNG") {
            std::fs::read(&path).expect("read DESKGLAZE_PROFILE_PNG")
        } else {
            let (w, h) = (3840u32, 2160u32);
            let mut noisy = vec![0xFFu8; (w as usize) * (h as usize) * 4];
            let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
            for chunk in noisy[..((w as usize) * 700 * 4)].as_chunks_mut::<8>().0 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let mut b = state.to_le_bytes();
                b[3] = 0xFF;
                b[7] = 0xFF;
                chunk.copy_from_slice(&b);
            }
            let png = tasks::encode_png_from_bgra(w, h, &noisy).expect("10 MiB 4K png");
            drop(noisy);
            if let Ok(out) = std::env::var("DESKGLAZE_PROFILE_PNG_OUT") {
                std::fs::write(&out, &png).expect("write DESKGLAZE_PROFILE_PNG_OUT");
                unsafe { CoUninitialize() };
                return;
            }
            png
        };
        let png_len = png.len();
        let png_ptr = png.as_ptr();
        let start = peak();
        let now = Instant::now();
        let pic = tasks::decode_raw_png_for_profile(png).map(Picture::from_clip_img).unwrap();
        let elapsed = now.elapsed();
        assert_eq!((pic.thumb_w, pic.thumb_h), (256, 144));
        assert_eq!(pic.png.as_ptr(), png_ptr);
        println!(
            "PROFILE 4k_png png_bytes={} elapsed_us={} extra_peak_KiB={}",
            png_len,
            elapsed.as_micros(),
            peak().saturating_sub(start)
        );
        unsafe { CoUninitialize() };
    }
    #[test]
    fn clipboard_png_dibv5_and_invalid_png_fallback() {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
        }
        let image = Bitmap {
            w: 2,
            h: 1,
            px: vec![18, 50, 127, 255, 24, 120, 155, 255],
        };
        let png = unsafe { image.png().unwrap() };
        let formats = image_formats();
        for kind in &formats[..2] {
            let mut padded = png.clone();
            padded.extend_from_slice(&[0; 25]);
            let got = first_image(|id| (id == *kind).then(|| padded.clone())).unwrap();
            assert_eq!(got.png.as_ref(), png.as_slice());
            assert_eq!(got.thumb_px.as_ref(), image.px.as_slice());
        }
        assert!(png_length(&png[..png.len() - 1]).is_none());
        for kind in &formats[2..] {
            let header = if *kind == CF_DIBV5.0 as u32 { 124 } else { 40 };
            let mut dib = vec![0; header + 8];
            dib[0] = header as u8;
            dib[4] = 2;
            dib[8] = 1;
            dib[12] = 1;
            dib[14] = 32;
            dib[header..].copy_from_slice(&image.px);
            let got = first_image(|id| {
                if id == formats[0] {
                    Some(vec![0; 40])
                } else {
                    (id == *kind).then(|| dib.clone())
                }
            })
            .unwrap();
            assert_eq!(got.thumb_px.as_ref(), image.px.as_slice());
        }
        unsafe {
            CoUninitialize();
        }
    }
    #[test]
    fn dib_conversion_preserves_padding_orientation_and_reuses_bgra() {
        for w in (1..=9usize).chain([63, 64, 65]) {
            for h in [-5i32, 4, 5] {
                for bpp in [3usize, 4] {
                    let rows = h.unsigned_abs() as usize;
                    let stride = (w * bpp).next_multiple_of(4);
                    let mut data = vec![0; 40 + stride * rows];
                    data[0] = 40;
                    data[4] = w as u8;
                    data[8..12].copy_from_slice(&h.to_le_bytes());
                    data[12] = 1;
                    data[14] = (bpp * 8) as u8;
                    let mut expected = Vec::new();
                    for y in 0..rows {
                        for x in 0..w {
                            let row = if h > 0 { rows - 1 - y } else { y };
                            let p = 40 + row * stride + x * bpp;
                            data[p..p + 3].copy_from_slice(&[x as u8, y as u8, 17]);
                            expected.extend_from_slice(&[x as u8, y as u8, 17, 255]);
                        }
                    }
                    let ptr = data.as_ptr();
                    let (rw, rh, px, opaque) = tasks::decode_dib_inplace(data).expect("production decode_dib_inplace");
                    assert_eq!((rw as usize, rh as usize), (w, rows));
                    assert!(opaque);
                    assert_eq!(px, expected);
                    if bpp == 4 {
                        assert_eq!(px.as_ptr(), ptr);
                    }
                }
            }
        }
    }

    #[test]
    fn top_down_bgra_bitfields() {
        let mut data = vec![0; 56];
        for (i, v) in [
            (0, 40_i32),
            (4, 1),
            (8, -1),
            (12, 1 | (32 << 16)),
            (16, 3),
            (40, 0xff0000),
            (44, 0xff00),
            (48, 0xff),
        ] {
            data[i..i + 4].copy_from_slice(&v.to_le_bytes());
        }
        // 3 掩码 BI_BITFIELDS 无 Alpha 掩码，高字节垃圾值必须规整为 255
        data[52..].copy_from_slice(&[11, 33, 44, 0x12]);
        let (_, _, px, opaque) = tasks::decode_dib_inplace(data.clone()).expect("production 3-mask bitfields");
        assert_eq!(px, [11, 33, 44, 255]);
        assert!(opaque);
        data[48] = 0;
        assert!(tasks::decode_dib_inplace(data).is_err());

        // 32bpp BI_RGB 无显式 Alpha 通道，混合高字节同样规整为 255
        let mut rgb = vec![0; 48];
        rgb[0] = 40; rgb[4] = 2; rgb[8] = 1; rgb[12] = 1; rgb[14] = 32;
        rgb[40..48].copy_from_slice(&[1, 2, 3, 0x00, 4, 5, 6, 0x55]);
        let (_, _, rgb_px, rgb_opaque) = tasks::decode_dib_inplace(rgb).expect("production 32bpp BI_RGB");
        assert_eq!(rgb_px, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(rgb_opaque);

        // DIBV5 显式声明 Alpha 掩码 0xFF000000 且像素全透明时必须保留 0 Alpha
        let mut v5 = vec![0; 124 + 8];
        v5[0..4].copy_from_slice(&124u32.to_le_bytes());
        v5[4..8].copy_from_slice(&2i32.to_le_bytes());
        v5[8..12].copy_from_slice(&(-1i32).to_le_bytes());
        v5[12..14].copy_from_slice(&1u16.to_le_bytes());
        v5[14..16].copy_from_slice(&32u16.to_le_bytes());
        v5[16..20].copy_from_slice(&3u32.to_le_bytes());
        v5[40..44].copy_from_slice(&0x00ff_0000u32.to_le_bytes());
        v5[44..48].copy_from_slice(&0x0000_ff00u32.to_le_bytes());
        v5[48..52].copy_from_slice(&0x0000_00ffu32.to_le_bytes());
        v5[52..56].copy_from_slice(&0xff00_0000u32.to_le_bytes());
        v5[124..132].copy_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);
        let (_, _, v5_px, v5_opaque) = tasks::decode_dib_inplace(v5).expect("production DIBV5 explicit alpha");
        assert_eq!(v5_px, [10, 20, 30, 0, 40, 50, 60, 0]);
        assert!(!v5_opaque);
    }

    #[test]
    fn bitmap_bounds_orientation_and_png() {
        let mut data = vec![0; 48];
        data[0] = 40;
        data[4] = 1;
        data[8] = 2;
        data[12] = 1;
        data[14] = 24;
        data[40] = 255;
        data[46] = 255;
        let b = Bitmap::decode(data.clone()).unwrap();
        assert_eq!(b.px, [0, 0, 255, 255, 255, 0, 0, 255]);
        assert!(Bitmap::decode(data[..47].to_vec()).is_none());
        data[16] = 1;
        assert!(Bitmap::decode(data.clone()).is_none());
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().unwrap();
            let png = b.png();
            CoUninitialize();
            assert!(png.unwrap().starts_with(b"\x89PNG"));
        }
    }
}
