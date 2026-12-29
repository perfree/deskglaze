//! 绘图层：Direct2D 在显卡上画好，读回内存交给分层窗口；没有显卡时用处理器模拟的那一个，再不行退回旧的软件画布（见 RENDER_*）。
//! 只重画、只提交变了的那一块。
//! 毛玻璃由下方独立窗口的系统合成器完成（DWM 模糊，本进程不参与）。
use std::cell::RefCell;
use std::collections::HashMap;
use windows::core::{implement, w, Interface, Result, HSTRING, PCWSTR};
use windows::System::DispatcherQueueController;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::*;
use windows::Graphics::Effects::*;
use windows::Win32::System::WinRT::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::*;
use windows_numerics::{Matrix3x2, Vector2};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct R { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }
impl R {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> R { R { x, y, w, h } }
    pub fn has(&self, x: f32, y: f32) -> bool { x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h }
    pub fn inset(&self, d: f32) -> R { R::new(self.x + d, self.y + d, self.w - 2.0 * d, self.h - 2.0 * d) }
    fn d2(&self) -> D2D_RECT_F { D2D_RECT_F { left: self.x, top: self.y, right: self.x + self.w, bottom: self.y + self.h } }
}

pub type C = D2D1_COLOR_F;
pub fn blend(a: C, b: C, t: f32) -> C {
    let f = |x, y| x + (y - x) * t;
    C { r: f(a.r, b.r), g: f(a.g, b.g), b: f(a.b, b.b), a: f(a.a, b.a) }
}
pub fn opacity(c: C, k: f32) -> C { C { a: c.a * k, ..c } }
pub const fn rgba(hex: u32, a: f32) -> C {
    C { r: ((hex >> 16) & 255) as f32 / 255.0, g: ((hex >> 8) & 255) as f32 / 255.0, b: (hex & 255) as f32 / 255.0, a }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Al { L, C, R }

#[cfg(feature = "shot")]
pub static CUT: std::sync::Mutex<std::collections::BTreeSet<String>> = std::sync::Mutex::new(std::collections::BTreeSet::new());

/// 常规 UI 字号上限：不超过此字号增强灰度对比度（常规字用 NATURAL 纵向贴像素，粗体用 NATURAL_SYMMETRIC 保持首字母与小写粗细均匀）
const CRISP_MAX: f32 = 18.0;

/// 分层窗口共用绘制和读回画布，不够大就扩容，闲置后缩小（见 slim）。
/// 直接上屏的窗口画进交换链保留的纹理，两张公共画布都不占。
struct Gpu { dev: ID3D11Device, ctx: ID3D11DeviceContext, dc: ID2D1DeviceContext, pad: RefCell<Option<Pad>>, back: RefCell<Option<ID3D11Texture2D>>, room: std::cell::Cell<Room>, back_room: std::cell::Cell<Room>, grew: std::cell::Cell<bool> }
struct Pad { tex: ID3D11Texture2D, bmp: ID2D1Bitmap1 }

/// 公共画布和交换链保留的完整画面都能直接作为 D2D 的绘制目标。
pub(crate) unsafe fn target_bitmap(dc: &ID2D1DeviceContext, tex: &ID3D11Texture2D) -> Result<ID2D1Bitmap1> {
    let q = D2D1_BITMAP_PROPERTIES1 { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0, bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW, colorContext: std::mem::ManuallyDrop::new(None) };
    dc.CreateBitmapFromDxgiSurface(&tex.cast::<IDXGISurface>()?, Some(&q))
}

/// 画布的大小：at 是现在的（刚放掉的话是下次要建的），peak 是上次查看以来用到的最宽、最高
#[derive(Clone, Copy, Default)]
struct Room { at: (u32, u32), peak: (u32, u32) }
/// 查看之后画布怎么办
#[derive(Clone, Copy, PartialEq, Debug)]
enum Slim { /** 本来就小，不用再看 */ Small, /** 还用得着，过会儿再看 */ Keep, /** 放掉，下次按近期用到的大小建 */ Drop }
impl Room {
    /// 不超过这么多像素（8 MB）的画布不值得来回重建：4K 屏上顶栏、Dock 平时重画就要这么大
    const SMALL: u64 = 2 << 20;
    /// 留一点余量免得一点点涨
    fn up((w, h): (u32, u32)) -> (u32, u32) { (w.div_ceil(256) * 256, h.div_ceil(256) * 256) }
    fn area((w, h): (u32, u32)) -> u64 { w as u64 * h as u64 }
    /// 要用 w×h；现在的不够大时返回真，at 换成新的大小
    fn need(&mut self, w: u32, h: u32) -> bool {
        self.peak = (self.peak.0.max(w), self.peak.1.max(h));
        if self.at.0 >= w && self.at.1 >= h { return false; }
        self.at = Self::up((self.at.0.max(w), self.at.1.max(h)));
        true
    }
    /// 隔一阵查看一次。省不下四分之一就不折腾
    fn slim(&mut self) -> Slim {
        let to = Self::up(std::mem::take(&mut self.peak));
        if Self::area(self.at) <= Self::SMALL { return Slim::Small; }
        if Self::area(to) * 4 > Self::area(self.at) * 3 { return Slim::Keep; }
        self.at = to;
        Slim::Drop
    }
}
impl Gpu {
    unsafe fn new(d2d: &ID2D1Factory, warp: bool) -> Result<Gpu> {
        let mut dev = None;
        D3D11CreateDevice(None, if warp { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE }, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED, None, D3D11_SDK_VERSION, Some(&mut dev), None, None)?;
        let dev = dev.ok_or_else(windows::core::Error::empty)?;
        // 没装显卡驱动时系统给的也是处理器模拟的那一个，不算真显卡
        let who = dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?;
        if !warp && (who.VendorId, who.DeviceId) == (0x1414, 0x8C) { return Err(windows::core::Error::empty()); }
        let dc = d2d.cast::<ID2D1Factory1>()?.CreateDevice(&dev.cast::<IDXGIDevice>()?)?.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        Ok(Gpu { ctx: dev.GetImmediateContext()?, dev, dc, pad: Default::default(), back: Default::default(), room: Default::default(), back_room: Default::default(), grew: Default::default() })
    }
    unsafe fn tex(&self, d: D3D11_TEXTURE2D_DESC) -> Result<ID3D11Texture2D> {
        let mut t = None;
        self.dev.CreateTexture2D(&d, None, Some(&mut t))?;
        self.grew.set(true);
        t.ok_or_else(windows::core::Error::empty)
    }
    fn desc((w, h): (u32, u32)) -> D3D11_TEXTURE2D_DESC {
        D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, CPUAccessFlags: 0, MiscFlags: 0 }
    }
    /// 至少 w×h 的画布；不够大才重建
    unsafe fn pad(&self, w: u32, h: u32) -> Result<std::cell::RefMut<'_, Pad>> {
        let mut p = self.pad.borrow_mut();
        let mut room = self.room.get();
        let grow = room.need(w, h);
        self.room.set(room);
        if grow || p.is_none() {
            *p = None;
            let tex = self.tex(Self::desc(room.at))?;
            let bmp = target_bitmap(&self.dc, &tex)?;
            *p = Some(Pad { tex, bmp });
        }
        Ok(std::cell::RefMut::map(p, |p| p.as_mut().unwrap()))
    }
    /// 读回用的，至少 w×h；真要读回时才建
    unsafe fn back(&self, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        let mut b = self.back.borrow_mut();
        let mut room = self.back_room.get();
        let grow = room.need(w, h);
        self.back_room.set(room);
        if grow { *b = None; }
        if let Some(b) = &*b { return Ok(b.clone()); }
        let t = self.tex(D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..Self::desc(room.at) })?;
        *b = Some(t.clone());
        Ok(t)
    }
    /// 近来用不着这么大的就放掉；返回过会儿还要不要再看
    fn slim(&self) -> bool {
        let (mut a, mut b) = (self.room.get(), self.back_room.get());
        let v = [a.slim(), b.slim()];
        self.room.set(a);
        self.back_room.set(b);
        if v[0] == Slim::Drop { *self.pad.borrow_mut() = None; }
        if v[1] == Slim::Drop { *self.back.borrow_mut() = None; }
        // 显卡攒着的指令里还引用着它们，交出去才真的释放
        if v.contains(&Slim::Drop) { unsafe { self.ctx.Flush(); } }
        v.contains(&Slim::Keep)
    }
}

/// 显卡驱动给每个设备都攒着一些用过的内存（实测十来 MB），闲下来时让它退回去；再用时它自己会要回来。
/// 不到两毫秒，但别在动画途中做
pub fn relax(dev: &ID3D11Device) { if let Ok(d) = dev.cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>() { unsafe { d.Trim(); } } }

/// 画法：自动、显卡、处理器模拟的显卡（没有显卡或显卡太弱时）、旧的软件画布（前两种都不行时）
pub const RENDER_GPU: u8 = 1;
pub const RENDER_CPU: u8 = 2;
pub const RENDER_OLD: u8 = 3;

pub struct Gfx {
    dw: IDWriteFactory,
    /// 画到哪里都经过它：有显卡时是显卡上的画布，否则是软件画布
    rt: ID2D1RenderTarget,
    soft: Option<ID2D1DCRenderTarget>,
    gpu: Option<Gpu>,
    d2d: ID2D1Factory,
    /// 实际用的是哪种画法，见 RENDER_*
    pub kind: u8,
    /// 显卡上的画布坏了，等界面线程来重建
    pub lost: std::cell::Cell<bool>,
    fails: std::cell::Cell<u8>,
    brush: ID2D1SolidColorBrush,
    /// ≤18px 用 DEFAULT 让中英文字体各自遵循内嵌规则（微软雅黑纵向贴像素、Segoe UI Variable 对称平滑），常规字略增对比度、粗体克制防发堵；大字和图标保持默认
    p_text: IDWriteRenderingParams,
    p_bold: IDWriteRenderingParams,
    p_smooth: IDWriteRenderingParams,
    rmode: std::cell::Cell<u8>,
    fmts: RefCell<HashMap<(u32, u32, bool, Al), IDWriteTextFormat>>,
    /// 量过的文字宽度，键是 (文字, 字号, 粗细) 的散列
    widths: RefCell<HashMap<u64, f32>>,
    /// 排好版的文字，键再加上对齐和框的大小；整页重画时不必每次重排
    lines: RefCell<HashMap<u64, IDWriteTextLayout>>,
    /// 当前生效的裁剪区，完全落在外面的不画
    clips: RefCell<Vec<R>>,
    comp: Option<Compositor>,
    /// 合成器的玻璃用不了，改用亚克力（Windows 10）
    acrylic: bool,
    /// 每个线程只能建一次，关掉玻璃也要留着，否则再打开会失败
    queue: Option<DispatcherQueueController>,
    pub dark: bool,
    /// 配色方案（PALS 下标）
    pub pal: u8,
    /// 主题插件的配色，盖过 pal
    pub tones: Option<[(u32, u32); 2]>,
    pub accent: C,
    /// 边框、阴影强弱（1 为默认），字体序号
    pub edge: f32,
    pub shadow: f32,
    /// 阴影往哪边偏、偏多远：(1, 0) 往右，(0, 1) 往下，长度 1 是原来的距离
    pub cast: (f32, f32),
    /// 底板的画法，见 config::FINISHES
    pub finish: std::cell::Cell<u8>,
    pub font: u8,
    /// (正文, 图标) 字体；Windows 10 没有 Win11 的新字体，用旧的
    fams: (PCWSTR, PCWSTR),
    old_icons: bool,
    /// 当前材质：风格、底色不透明度、模糊强度
    pub style: u8,
    pub alpha: f32,
    pub blur: f32,
    /// 文字颜色覆盖：0 跟随主题 1 浅色 2 深色
    pub ink: std::cell::Cell<u8>,
    /// 液态玻璃的渐变画刷（表面、边缘），首次使用时创建
    grads: std::cell::OnceCell<Option<(ID2D1LinearGradientBrush, ID2D1LinearGradientBrush)>>,
    /// 当前表面左上角（相对主屏的物理像素）；有值时液态玻璃边缘折射壁纸
    pub origin: std::cell::Cell<Option<(i32, i32, f32)>>,
    /// 边缘折射位图，尺寸位置不变时复用
    lens: RefCell<Option<([i32; 6], ID2D1Bitmap)>>,
    /// 折射里与底板宽度无关的部分，见 wall::Bend
    bend: RefCell<crate::wall::Bend>,
    /// 测量模式：只排版不落笔
    pub dry: std::cell::Cell<bool>,
    /// 正在画的面板的材质；255 表示跟随全局
    pub look: std::cell::Cell<u8>,
    /// 正在画的窗口暂时没有玻璃（见 Surface::lift），底色要不透明
    flat: std::cell::Cell<bool>,
}

impl Gfx {
    /// 按设置挑一种画法，不行就依次往下退：显卡 → 处理器模拟的显卡 → 旧的软件画布
    unsafe fn backend(d2d: &ID2D1Factory, mode: u8) -> Result<(ID2D1RenderTarget, Option<ID2D1DCRenderTarget>, Option<Gpu>, u8)> {
        // 自检和排查问题时用环境变量指定
        let mode = match std::env::var("DESKGLAZE_RENDER").as_deref() { Ok("gpu") => RENDER_GPU, Ok("warp") => RENDER_CPU, Ok("soft") => RENDER_OLD, _ => mode };
        let mode = if crate::taskbar::safe_graphics() { mode.max(RENDER_CPU) } else { mode };
        for k in [RENDER_GPU, RENDER_CPU] {
            if mode > k { continue; }
            match Gpu::new(d2d, k == RENDER_CPU) {
                Ok(g) => return Ok((g.dc.cast()?, None, Some(g), k)),
                Err(e) => crate::config::log(&format!("{}不可用: {e}", if k == RENDER_GPU { "显卡绘制" } else { "处理器绘制" })),
            }
        }
        let s = d2d.CreateDCRenderTarget(&D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: 96.0, dpiY: 96.0,
            ..Default::default()
        })?;
        Ok((s.cast()?, Some(s), None, RENDER_OLD))
    }
    /// mode：设置里选的画法（RENDER_*，0 为自动）
    pub fn new(mode: u8) -> Result<Gfx> {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let (rt, soft, gpu, kind) = Self::backend(&d2d, mode)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let p_smooth = dw.CreateRenderingParams()?;
            let p_text = dw.CreateCustomRenderingParams(1.8, 0.85, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_DEFAULT)?;
            let p_bold = dw.CreateCustomRenderingParams(1.8, 0.55, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_DEFAULT)?;
            rt.SetTextRenderingParams(Some(&p_text));
            let brush = rt.CreateSolidColorBrush(&rgba(0, 1.0), None)?;
            let mut all = None;
            let _ = dw.GetSystemFontCollection(&mut all, false);
            let has = |f: PCWSTR| all.as_ref().is_none_or(|c: &IDWriteFontCollection| { let (mut i, mut ok) = (0, Default::default()); c.FindFamilyName(f, &mut i, &mut ok).is_err() || ok.as_bool() });
            let or = |new: PCWSTR, old: PCWSTR| if has(new) { new } else { old };
            let fams = (or(w!("Segoe UI Variable Text"), w!("Segoe UI")), or(w!("Segoe Fluent Icons"), w!("Segoe MDL2 Assets")));
            Ok(Gfx { fams, old_icons: !has(w!("Segoe Fluent Icons")), dw, rt, soft, gpu, d2d, kind, lost: Default::default(), fails: Default::default(), brush, p_text, p_bold, p_smooth, rmode: std::cell::Cell::new(1), fmts: Default::default(), widths: Default::default(), lines: Default::default(), clips: Default::default(), comp: None, acrylic: false, queue: None, dark: false, pal: 0, tones: None, accent: rgba(0x0A84FF, 1.0), edge: 1.0, shadow: 1.0, cast: (0.0, 1.0), finish: Default::default(), font: 0, style: 0, alpha: 0.55, blur: 1.0, ink: Default::default(), grads: Default::default(), origin: Default::default(), lens: Default::default(), bend: Default::default(), dry: std::cell::Cell::new(false), look: std::cell::Cell::new(255), flat: Default::default() })
        }
    }

    /// 画布坏了（显卡驱动更新、显卡被停用）：照设置重新建一套。画在旧画布上的图片、画刷都不能再用，调用的人要把自己存的图片也丢掉
    pub fn revive(&mut self, mode: u8) -> Result<()> {
        unsafe {
            // 连着坏：这一次不再碰显卡
            let mode = if self.lost.replace(false) && self.kind == RENDER_GPU && self.fails.replace(self.fails.get() + 1) >= 2 { RENDER_CPU } else { mode };
            let (rt, soft, gpu, kind) = Self::backend(&self.d2d, mode)?;
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            rt.SetTextRenderingParams(Some(&self.p_text));
            self.rmode.set(1);
            self.brush = rt.CreateSolidColorBrush(&rgba(0, 1.0), None)?;
            (self.rt, self.soft, self.gpu, self.kind) = (rt, soft, gpu, kind);
            self.grads = Default::default();
            *self.lens.borrow_mut() = None;
            self.clips.borrow_mut().clear();
        }
        Ok(())
    }
    /// 毛玻璃合成器；失败时界面自动退回半透明纯色
    pub fn enable_glass(&mut self, on: bool) {
        if !on || !crate::sys::transparency() { (self.comp, self.acrylic) = (None, false); return; }
        if self.has_glass() { return; }
        let mut mk = || -> Result<_> {
            if self.queue.is_none() {
                self.queue = Some(unsafe {
                    CreateDispatcherQueueController(DispatcherQueueOptions {
                        dwSize: size_of::<DispatcherQueueOptions>() as u32, threadType: DQTYPE_THREAD_CURRENT, apartmentType: DQTAT_COM_NONE,
                    })?
                });
            }
            let c = Compositor::new()?;
            // 合成器能建不等于玻璃能用：先试一块
            unsafe { let g = Surface::make_glass(&c, GetModuleHandleW(None)?.into(), Band::Top, vivid)?; let _ = DestroyWindow(g.hwnd); }
            Ok(c)
        };
        match mk() {
            Ok(c) => self.comp = Some(c),
            // 都不行就退回不透明底色，字才看得清
            Err(e) => match Acrylic::new(Band::Top) {
                Ok(_) => self.acrylic = true,
                Err(a) => crate::config::log(&format!("毛玻璃不可用: {e}；{a}")),
            },
        }
    }
    pub fn has_glass(&self) -> bool { self.comp.is_some() || self.acrylic }

    // 主题色
    pub fn lit(&self) -> bool { match self.ink.get() { 1 => true, 2 => false, _ => self.dark } }
    /// 当前配色的 (底色, 文字)
    fn duo(&self) -> (u32, u32) { if let Some([d, l]) = self.tones { return if self.dark { d } else { l }; } let p = &crate::config::PALS[self.pal as usize]; if self.dark { p.dark } else { p.light } }
    pub fn base(&self, a: f32) -> C { rgba(self.duo().0, a) }
    pub fn fg(&self) -> C { if self.pal > 0 && self.ink.get() == 0 { return rgba(self.duo().1, 0.97); } if self.lit() { rgba(0xFFFFFF, 0.95) } else { rgba(0x101012, 0.92) } }
    pub fn fg2(&self) -> C { if self.pal > 0 && self.ink.get() == 0 { return rgba(self.duo().1, 0.64); } if self.lit() { rgba(0xFFFFFF, 0.60) } else { rgba(0x000000, 0.64) } }
    pub fn tint(&self, style: u8, alpha: f32) -> C {
        use crate::config::*;
        let a = match style {
            // 系统关闭了透明效果时没有模糊，提高不透明度保证可读
            FROST | LIQUID if !self.has_glass() || self.flat.get() => alpha.max(0.96),
            SOLID => alpha.max(0.9),
            _ => alpha,
        };
        if self.pal > 0 { return self.base(a); }
        rgba(match (self.dark, style == SOLID) { (true, false) => 0x1E1E20, (true, true) => 0x242426, (false, false) => 0xF6F6F8, _ => 0xF2F2F4 }, a)
    }
    /// 面板里字多，再通透的风格也要保证能看清
    pub fn panel(&self) -> (u8, f32) {
        use crate::config::*;
        // 只托住最低限度，其余完全跟随设置，才看得出材质的区别
        let low = |d: f32, l: f32| self.alpha.max(if self.dark { d } else { l });
        match self.style { LIQUID => (LIQUID, low(0.26, 0.48)), SOLID => (SOLID, self.alpha), CLEAR => (CLEAR, low(0.42, 0.55)), _ => (FROST, low(0.45, 0.58)) }
    }
    fn now(&self) -> u8 { match self.look.get() { 255 => self.style, k => k } }
    /// 面板里的卡片：液态、透明材质下更薄，让背景透得出来
    pub fn card(&self) -> C {
        let thin = matches!(self.now(), crate::config::LIQUID | crate::config::CLEAR);
        if self.dark { rgba(0xFFFFFF, if thin { 0.12 } else { 0.10 }) } else { rgba(0xFFFFFF, if thin { 0.36 } else { 0.55 }) }
    }
    /// 控件凹槽：滑轨、分段、输入框
    pub fn track(&self) -> C { if self.lit() { rgba(0xFFFFFF, 0.15) } else { rgba(0x000000, 0.085) } }
    /// 白色滑块
    pub fn knob(&self, r: R) {
        let rad = r.h / 2.0;
        for (d, a) in [(1.6, 0.05), (0.7, 0.10)] { self.fill(R::new(r.x - d, r.y - d + 0.8, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, rgba(0, a)); }
        self.fill(r, rad, if self.dark { rgba(0xD6D6DA, 1.0) } else { rgba(0xFFFFFF, 1.0) });
    }
    /// 拿在手里的东西：不透光的底板加一圈影子，盖得住从下面滑过的；k 是拿起来的程度
    pub fn lifted(&self, r: R, rad: f32, k: f32) {
        if k <= 0.0 { return; }
        for (d, a) in [(3.0, 0.05), (1.4, 0.08)] { self.fill(R::new(r.x - d, r.y - d + 1.0, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, rgba(0, a * k)); }
        // 底色跟着上面的文字走
        let c = if self.pal > 0 && self.ink.get() == 0 { self.duo().0 } else if self.lit() { 0x323235 } else { 0xFAFAFC };
        self.fill(r, rad, rgba(c, 0.97 * k));
        self.stroke(r.inset(0.4), rad - 0.4, if self.lit() { rgba(0xFFFFFF, 0.16 * k) } else { rgba(0, 0.08 * k) }, 0.8);
    }
    pub fn on_knob(&self) -> C { rgba(0x1C1C1E, 1.0) }
    /// 液态玻璃的控件更圆
    pub fn soft(&self, r: f32) -> f32 { if self.now() == crate::config::LIQUID { r * 1.45 } else { r } }
    /// 自上而下淡出，让透明顶栏的文字在花哨壁纸上仍清楚
    pub fn fade(&self, r: R, c: C, up: bool) {
        for i in 0..8 { self.fill(R::new(r.x, r.y + r.h * i as f32 / 8.0, r.w, r.h / 8.0), 0.0, C { a: c.a * (if up { i as f32 + 0.5 } else { 7.5 - i as f32 }) / 8.0, ..c }); }
    }
    pub fn hover(&self) -> C { if self.lit() { rgba(0xFFFFFF, 0.14) } else { rgba(0x000000, 0.08) } }
    pub fn line(&self) -> C { if self.lit() { rgba(0xFFFFFF, 0.14) } else { rgba(0x000000, 0.10) } }

    fn br(&self, c: C) -> &ID2D1SolidColorBrush { unsafe { self.brush.SetColor(&c) }; &self.brush }

    pub fn fill(&self, r: R, rad: f32, c: C) {
        if self.dry.get() || r.w <= 0.0 || r.h <= 0.0 || self.out(r, 1.0) { return; }
        unsafe {
            if rad <= 0.0 { self.rt.FillRectangle(&r.d2(), self.br(c)) }
            else { self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, self.br(c)) }
        }
    }
    pub fn stroke(&self, r: R, rad: f32, c: C, w: f32) {
        if self.dry.get() || self.out(r, w) { return; }
        unsafe { self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, self.br(c), w, None) }
    }
    pub fn circle(&self, x: f32, y: f32, r: f32, c: C) {
        if self.dry.get() || self.out(R::new(x - r, y - r, 2.0 * r, 2.0 * r), 1.0) { return; }
        unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: Vector2 { X: x, Y: y }, radiusX: r, radiusY: r }, self.br(c)) }
    }
    pub fn image(&self, b: &ID2D1Bitmap, r: R, op: f32) {
        if self.dry.get() { return; }
        unsafe {
            if let Some(u) = &self.gpu {
                u.dc.DrawBitmap(b, Some(&r.d2()), op, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            } else {
                self.rt.DrawBitmap(b, Some(&r.d2()), op, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
        }
    }
    /// 动作图里的一格画进 r。b 是补成正方形的整张图，按格子的长宽比算出图真正占的那一块；deg 为绕中心顺时针角度
    pub fn sprite(&self, b: &ID2D1Bitmap, r: R, (cols, rows, n): (u32, u32, u32), flip: bool, deg: f32) {
        if self.dry.get() || r.w <= 0.0 || r.h <= 0.0 { return; }
        unsafe {
            let z = b.GetSize().width;
            let (w, h) = (r.w * cols as f32, r.h * rows as f32);
            let k = z / w.max(h);
            let (cw, ch) = (r.w * k, r.h * k);
            let (sx, sy) = ((z - w * k) / 2.0 + (n % cols) as f32 * cw, (z - h * k) / 2.0 + (n / cols) as f32 * ch);
            let src = D2D_RECT_F { left: sx, top: sy, right: sx + cw, bottom: sy + ch };
            let rot = deg.rem_euclid(360.0);
            let xform = flip || rot > 0.01 && rot < 359.99;
            let mut old = Matrix3x2::default();
            if xform {
                self.rt.GetTransform(&mut old);
                let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
                let (rad, s) = (rot.to_radians(), if flip { -1.0 } else { 1.0 });
                let (c, sn) = (rad.cos(), rad.sin());
                let (m11, m12, m21, m22) = (s * c, s * sn, -sn, c);
                let (m31, m32) = (cx - cx * m11 - cy * m21, cy - cx * m12 - cy * m22);
                self.rt.SetTransform(&Matrix3x2 {
                    M11: m11 * old.M11 + m12 * old.M21,
                    M12: m11 * old.M12 + m12 * old.M22,
                    M21: m21 * old.M11 + m22 * old.M21,
                    M22: m21 * old.M12 + m22 * old.M22,
                    M31: m31 * old.M11 + m32 * old.M21 + old.M31,
                    M32: m31 * old.M12 + m32 * old.M22 + old.M32,
                });
            }
            if let Some(u) = &self.gpu {
                u.dc.DrawBitmap(b, Some(&r.d2()), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, Some(&src), None);
            } else {
                self.rt.DrawBitmap(b, Some(&r.d2()), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, Some(&src));
            }
            if xform { self.rt.SetTransform(&old); }
        }
    }
    /// 正方形画布里居中放着的宽图：按宽度铺进 r，上下空白不画
    pub fn image_wide(&self, b: &ID2D1Bitmap, r: R, rad: f32) { self.image_in(b, r, rad, 1.0) }
    pub fn image_in(&self, b: &ID2D1Bitmap, r: R, rad: f32, op: f32) { let n = r.w; self.image_part(b, R::new(r.x, r.y + (r.h - n) / 2.0, n, n), r, rad, op); }
    /// 2:1 的图片铺满 r，再放大 zoom 倍，多出来的裁掉
    pub fn image_fill(&self, b: &ID2D1Bitmap, r: R, rad: f32, op: f32, zoom: f32) { let n = r.w.max(r.h * 2.0) * zoom; self.image_part(b, R::new(r.x + (r.w - n) / 2.0, r.y + (r.h - n) / 2.0, n, n), r, rad, op); }
    /// 加载占位：底色上一道流光，t 为 0..1
    pub fn shine(&self, r: R, rad: f32, t: f32) {
        self.fill(r, rad, self.track());
        if self.dry.get() { return; }
        let (w, c) = (r.w * 0.55, if self.lit() { rgba(0xFFFFFF, 0.13) } else { rgba(0xFFFFFF, 0.95) });
        // 浅色面板上底色要深一点，流光才看得见
        if !self.lit() { self.fill(r, rad, rgba(0x000000, 0.05)); }
        let x = r.x - w + (r.w + 2.0 * w) * t;
        unsafe {
            let s: Vec<_> = [(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)].iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: C { a: c.a * a, ..c } }).collect();
            let p = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: x - w / 2.0, Y: r.y }, endPoint: Vector2 { X: x + w / 2.0, Y: r.y + r.h * 0.35 } };
            if let Ok(b) = self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).and_then(|s| self.rt.CreateLinearGradientBrush(&p, None, &s)) {
                self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, &b);
            }
        }
    }
    /// 圆角图片
    pub fn image_round(&self, b: &ID2D1Bitmap, r: R, rad: f32) { self.image_part(b, r, r, rad, 1.0); }
    /// 图片铺在 r，只露出圆角框 q 里的部分
    pub fn image_part(&self, b: &ID2D1Bitmap, r: R, q: R, rad: f32, opacity: f32) {
        if self.dry.get() { return; }
        unsafe {
            let z = b.GetSize();
            let p = D2D1_BRUSH_PROPERTIES { opacity, transform: Matrix3x2 { M11: r.w / z.width, M12: 0.0, M21: 0.0, M22: r.h / z.height, M31: r.x, M32: r.y } };
            let m = D2D1_BITMAP_BRUSH_PROPERTIES { extendModeX: D2D1_EXTEND_MODE_CLAMP, extendModeY: D2D1_EXTEND_MODE_CLAMP, interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_LINEAR };
            if let Ok(br) = self.rt.CreateBitmapBrush(b, Some(&m), Some(&p)) {
                self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: q.d2(), radiusX: rad, radiusY: rad }, &br);
            }
        }
    }
    /// 贴着上沿的「刘海」：两肩内凹 s，底角外凸 b；open 时只要侧面和底边的轮廓线
    pub fn notch(&self, r: R, s: f32, b: f32, open: bool) -> Option<ID2D1Geometry> {
        if self.dry.get() { return None; }
        let v = |x: f32, y: f32| Vector2 { X: x, Y: y };
        let (l, t, e, d) = (r.x, r.y, r.x + r.w, r.y + r.h);
        // 比圆弧更柔和的连续曲率：控制点离角更近
        let k = 0.36;
        unsafe {
            let p = self.rt.GetFactory().ok()?.CreatePathGeometry().ok()?;
            let o = p.Open().ok()?;
            let c = |a: Vector2, b: Vector2, c: Vector2| o.AddBezier(&D2D1_BEZIER_SEGMENT { point1: a, point2: b, point3: c });
            // 负值为朝内的上圆角，过零后变成向外的肩部。
            let depth = s.abs();
            o.BeginFigure(v(l - s, t), if open { D2D1_FIGURE_BEGIN_HOLLOW } else { D2D1_FIGURE_BEGIN_FILLED });
            c(v(l - s * k, t), v(l, t + depth * k), v(l, t + depth));
            o.AddLine(v(l, d - b));
            c(v(l, d - b * k), v(l + b * k, d), v(l + b, d));
            o.AddLine(v(e - b, d));
            c(v(e - b * k, d), v(e, d - b * k), v(e, d - b));
            o.AddLine(v(e, t + depth));
            c(v(e, t + depth * k), v(e + s * k, t), v(e + s, t));
            o.EndFigure(if open { D2D1_FIGURE_END_OPEN } else { D2D1_FIGURE_END_CLOSED });
            o.Close().ok()?;
            p.cast().ok()
        }
    }
    pub fn round(&self, r: R, rad: f32) -> Option<ID2D1Geometry> {
        if self.dry.get() { return None; }
        unsafe { self.rt.GetFactory().ok()?.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }).ok()?.cast().ok() }
    }
    pub fn path(&self, p: &ID2D1Geometry, c: C) { unsafe { self.rt.FillGeometry(p, self.br(c), None) } }
    pub fn line_path(&self, p: &ID2D1Geometry, c: C, w: f32) { unsafe { self.rt.DrawGeometry(p, self.br(c), w, None) } }
    /// 折线
    pub fn poly(&self, v: &[(f32, f32)], c: C, w: f32) {
        if self.dry.get() || v.len() < 2 { return; }
        let at = |p: &(f32, f32)| Vector2 { X: p.0, Y: p.1 };
        unsafe {
            let Some((p, o)) = self.rt.GetFactory().ok().and_then(|f| f.CreatePathGeometry().ok()).and_then(|p| Some((p.clone(), p.Open().ok()?))) else { return };
            o.BeginFigure(at(&v[0]), D2D1_FIGURE_BEGIN_HOLLOW);
            for q in &v[1..] { o.AddLine(at(q)); }
            o.EndFigure(D2D1_FIGURE_END_OPEN);
            if o.Close().is_ok() { if let Ok(p) = p.cast::<ID2D1Geometry>() { self.line_path(&p, c, w); } }
        }
    }
    /// 圆弧，从正上方顺时针走 v 圈（0..1）；大小不限，边缘平滑
    pub fn arc(&self, at: (f32, f32), rad: f32, v: f32, c: C, w: f32) {
        if v >= 0.999 { return self.stroke(R::new(at.0 - rad, at.1 - rad, 2.0 * rad, 2.0 * rad), rad, c, w); }
        let n = (v * 96.0).ceil().max(1.0);
        let p: Vec<_> = (0..=n as usize).map(|i| { let a = v * i as f32 / n * std::f32::consts::TAU; (at.0 + rad * a.sin(), at.1 - rad * a.cos()) }).collect();
        self.poly(&p, c, w);
        for q in [p[0], p[p.len() - 1]] { self.circle(q.0, q.1, w / 2.0, c); }
    }
    /// 之后的内容按形状裁剪、整体半透明，直到 unlayer
    pub fn layer(&self, r: R, p: &ID2D1Geometry, op: f32) {
        let mut q = D2D1_LAYER_PARAMETERS { contentBounds: r.d2(), geometricMask: std::mem::ManuallyDrop::new(Some(p.clone())), maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, maskTransform: Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 }, opacity: op, opacityBrush: std::mem::ManuallyDrop::new(None), layerOptions: D2D1_LAYER_OPTIONS_NONE };
        unsafe { self.rt.PushLayer(&q, None); std::mem::ManuallyDrop::drop(&mut q.geometricMask); }
    }
    /// f 里画的东西绕 (x, y) 整体放大 k 倍
    pub fn zoom(&self, (x, y): (f32, f32), k: f32, f: impl FnOnce()) {
        if self.dry.get() || (k - 1.0).abs() < 0.0005 { return f(); }
        let mut o = Matrix3x2::default();
        unsafe {
            self.rt.GetTransform(&mut o);
            let (dx, dy) = (x - x * k, y - y * k);
            self.rt.SetTransform(&Matrix3x2 { M11: o.M11 * k, M12: o.M12 * k, M21: o.M21 * k, M22: o.M22 * k, M31: dx * o.M11 + dy * o.M21 + o.M31, M32: dx * o.M12 + dy * o.M22 + o.M32 });
            f();
            self.rt.SetTransform(&o);
        }
    }
    /// 之后画在 r 里的内容整体半透明，直到 unlayer
    pub fn sheer(&self, r: R, op: f32) {
        let q = D2D1_LAYER_PARAMETERS { contentBounds: r.d2(), geometricMask: std::mem::ManuallyDrop::new(None), maskAntialiasMode: D2D1_ANTIALIAS_MODE_ALIASED, maskTransform: Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: 0.0, M32: 0.0 }, opacity: op, opacityBrush: std::mem::ManuallyDrop::new(None), layerOptions: D2D1_LAYER_OPTIONS_NONE };
        unsafe { self.rt.PushLayer(&q, None); }
    }
    /// 自上而下的渐变
    pub fn wash(&self, r: R, rad: f32, c: &[C]) {
        if self.dry.get() || r.w <= 0.0 || r.h <= 0.0 || self.out(r, 1.0) { return; }
        let n = (c.len() - 1).max(1) as f32;
        let s: Vec<_> = c.iter().enumerate().map(|(i, &color)| D2D1_GRADIENT_STOP { position: i as f32 / n, color }).collect();
        let p = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: r.x, Y: r.y }, endPoint: Vector2 { X: r.x, Y: r.y + r.h } };
        unsafe {
            if let Ok(b) = self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).and_then(|s| self.rt.CreateLinearGradientBrush(&p, None, &s)) {
                self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, &b);
            }
        }
    }
    pub fn unlayer(&self) { unsafe { self.rt.PopLayer() } }
    /// 形状里的一团柔光，向外渐隐
    pub fn glow(&self, r: &ID2D1Geometry, (x, y): (f32, f32), size: f32, c: C) {
        if self.dry.get() { return; }
        unsafe {
            let s: Vec<_> = [(0.0, 1.0), (0.35, 0.62), (0.7, 0.2), (1.0, 0.0)].iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: C { a: c.a * a, ..c } }).collect();
            let p = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES { center: Vector2 { X: x, Y: y }, gradientOriginOffset: Vector2::default(), radiusX: size, radiusY: size };
            if let Ok(b) = self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).and_then(|s| self.rt.CreateRadialGradientBrush(&p, None, &s)) {
                self.rt.FillGeometry(r, &b, None);
            }
        }
    }
    /// 环形进度，v 为 0..1，从正上方顺时针
    pub fn ring(&self, x: f32, y: f32, rad: f32, w: f32, v: f32, c: C) {
        if self.dry.get() { return; }
        // 用小圆点连成弧：点距小于线宽，看起来连续，不必创建几何对象
        let n = (v.clamp(0.0, 1.0) * 72.0).round() as i32;
        for i in 0..=n {
            let a = i as f32 / 72.0 * std::f32::consts::TAU;
            self.circle(x + rad * a.sin(), y - rad * a.cos(), w / 2.0, c);
        }
    }
    /// 在裁剪区外，画了也看不见；pad 是笔画、字形可能超出 r 的部分
    /// 显卡上的画布出了问题（驱动更新、显卡被拔掉）
    fn lost(&self, e: &windows::core::Error) { if !self.lost.replace(true) { crate::config::log(&format!("显卡绘制失败，重新建立画布: {e}")); } }
    /// 画布刚建过、换大过：过一阵该看看还用不用得着这么大。问过就清掉
    pub fn grew(&self) -> bool { self.gpu.as_ref().is_some_and(|u| u.grew.take()) }
    /// 近来用不着的大画布放掉；返回过会儿还要不要再看
    pub fn slim(&self) -> bool { self.gpu.as_ref().is_some_and(|u| u.slim()) }
    /// 闲下来了：驱动攒着的内存退回去
    pub fn relax(&self) { if let Some(u) = &self.gpu { unsafe { u.ctx.Flush(); } relax(&u.dev); } }
    /// 自检用：假装显卡坏了
    #[cfg(feature = "shot")]
    pub fn lose(&self) { self.lost.set(true); }
    /// 自检计时用：把攒着的绘制指令马上做完
    #[cfg(feature = "shot")]
    pub fn flush(&self) { unsafe { let _ = self.rt.Flush(None, None); } }
    pub fn out(&self, r: R, pad: f32) -> bool {
        self.clips.borrow().last().is_some_and(|c| r.x - pad > c.x + c.w || r.x + r.w + pad < c.x || r.y - pad > c.y + c.h || r.y + r.h + pad < c.y)
    }
    pub fn clip(&self, r: Option<R>) {
        if self.dry.get() { return; }
        let mut v = self.clips.borrow_mut();
        match r {
            Some(r) => {
                let c = match v.last() { Some(c) => { let (x, y) = (r.x.max(c.x), r.y.max(c.y)); R::new(x, y, ((r.x + r.w).min(c.x + c.w) - x).max(0.0), ((r.y + r.h).min(c.y + c.h) - y).max(0.0)) } None => r };
                v.push(c);
            }
            None => { v.pop(); }
        }
        drop(v);
        unsafe { match r { Some(r) => self.rt.PushAxisAlignedClip(&r.d2(), D2D1_ANTIALIAS_MODE_ALIASED), None => self.rt.PopAxisAlignedClip() } }
    }

    pub fn set_font(&mut self, f: u8) { if self.font != f { self.font = f; self.fmts.borrow_mut().clear(); self.widths.borrow_mut().clear(); self.lines.borrow_mut().clear(); } }
    fn fmt(&self, size: f32, weight: u32, icon: bool, al: Al) -> Option<IDWriteTextFormat> {
        let k = ((size * 4.0) as u32, weight, icon, al);
        if let Some(f) = self.fmts.borrow().get(&k) { return Some(f.clone()); }
        unsafe {
            let fam = if icon { self.fams.1 } else { [self.fams.0, w!("Microsoft YaHei UI"), w!("DengXian"), w!("SimSun"), w!("KaiTi")][self.font as usize % 5] };
            let f = self.dw.CreateTextFormat(fam, None, DWRITE_FONT_WEIGHT(weight as i32), DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("zh-CN")).ok()?;
            let _ = f.SetTextAlignment(match al { Al::L => DWRITE_TEXT_ALIGNMENT_LEADING, Al::C => DWRITE_TEXT_ALIGNMENT_CENTER, Al::R => DWRITE_TEXT_ALIGNMENT_TRAILING });
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if let Ok(sign) = self.dw.CreateEllipsisTrimmingSign(&f) {
                let _ = f.SetTrimming(&DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 }, &sign);
            }
            self.fmts.borrow_mut().insert(k, f.clone());
            Some(f)
        }
    }
    fn set_rmode(&self, m: u8) {
        if self.rmode.replace(m) != m {
            let p = match m { 1 => &self.p_text, 2 => &self.p_bold, _ => &self.p_smooth };
            unsafe { self.rt.SetTextRenderingParams(Some(p)); }
        }
    }
    pub fn text(&self, s: &str, r: R, size: f32, bold: bool, al: Al, c: C) {
        if self.dry.get() || s.is_empty() { return; }
        #[cfg(feature = "shot")]
        { let n = self.width(s, size, bold); if n > r.w + 0.5 { CUT.lock().unwrap().insert(format!("{s} ({n:.0} > {:.0})", r.w)); } }
        if self.out(r, 1.0) { return; }
        use std::hash::{Hash, Hasher};
        let mut k = std::hash::DefaultHasher::new();
        (s, size.to_bits(), bold, al, r.w.to_bits(), r.h.to_bits()).hash(&mut k);
        let k = k.finish();
        let old = self.lines.borrow().get(&k).cloned();
        let l = old.or_else(|| {
            let f = self.fmt(size, if bold { 600 } else { 400 }, false, al)?;
            let u: Vec<u16> = s.encode_utf16().collect();
            let l = unsafe { self.dw.CreateTextLayout(&u, &f, r.w.max(0.0), r.h.max(0.0)) }.ok()?;
            let mut m = self.lines.borrow_mut();
            // 够放下整个插件商店，来回滚不用重新排字；时钟、网速这些一直在变，满了就重来
            if m.len() >= 900 { m.clear(); }
            m.insert(k, l.clone());
            Some(l)
        });
        let Some(l) = l else { return };
        self.set_rmode(if size > CRISP_MAX { 0 } else if bold { 2 } else { 1 });
        unsafe { self.rt.DrawTextLayout(Vector2 { X: r.x, Y: r.y }, &l, self.br(c), D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) }
    }
    /// Segoe Fluent Icons（Win10 为 Segoe MDL2 Assets）字形，居中于 r
    pub fn glyph(&self, code: u32, r: R, size: f32, c: C) {
        // 旧字体里唯一缺的一个：划掉的眼睛，用锁代替
        let code = if code == 0xED1A && self.old_icons { 0xE72E } else { code };
        if self.dry.get() || self.out(r, size) { return; }
        let Some(f) = self.fmt(size, 400, true, Al::C) else { return };
        self.set_rmode(0);
        let mut b = [0u16; 2];
        let u = char::from_u32(code).unwrap_or(' ').encode_utf16(&mut b);
        unsafe { self.rt.DrawText(u, &f, &r.d2(), self.br(c), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL) }
    }
    pub fn width(&self, s: &str, size: f32, bold: bool) -> f32 {
        if s.is_empty() { return 0.0; }
        use std::hash::{Hash, Hasher};
        let mut k = std::hash::DefaultHasher::new();
        (s, size.to_bits(), bold).hash(&mut k);
        let k = k.finish();
        if let Some(w) = self.widths.borrow().get(&k) { return *w; }
        let w = self.measure(s, size, bold);
        let mut m = self.widths.borrow_mut();
        // 时钟、网速这些一直在变
        if m.len() > 1500 { m.clear(); }
        m.insert(k, w);
        w
    }
    fn measure(&self, s: &str, size: f32, bold: bool) -> f32 {
        let Some(f) = self.fmt(size, if bold { 600 } else { 400 }, false, Al::L) else { return 0.0 };
        let u: Vec<u16> = s.encode_utf16().collect();
        unsafe {
            let Ok(l) = self.dw.CreateTextLayout(&u, &f, 4000.0, 100.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = l.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }

    pub fn bitmap(&self, size: u32, px: &[u8]) -> Option<ID2D1Bitmap> {
        let p = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0,
        };
        unsafe { self.rt.CreateBitmap(D2D_SIZE_U { width: size, height: size }, Some(px.as_ptr() as _), size * 4, &p).ok() }
    }
    pub fn bitmap_wh(&self, w: u32, h: u32, px: &[u8]) -> Option<ID2D1Bitmap> {
        if w == 0 || h == 0 || px.len() < (w * h * 4) as usize { return None; }
        let p = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0,
        };
        unsafe { self.rt.CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(px.as_ptr() as _), w * 4, &p).ok() }
    }

    fn grads(&self) -> Option<&(ID2D1LinearGradientBrush, ID2D1LinearGradientBrush)> {
        self.grads.get_or_init(|| unsafe {
            let mk = |s: &[(f32, f32)]| -> Result<ID2D1LinearGradientBrush> {
                let s: Vec<_> = s.iter().map(|&(position, a)| D2D1_GRADIENT_STOP { position, color: rgba(0xFFFFFF, a) }).collect();
                let c = self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)?;
                self.rt.CreateLinearGradientBrush(&D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES::default(), None, &c)
            };
            let body = mk(&[(0.0, 0.20), (0.12, 0.07), (0.5, 0.0), (0.88, 0.02), (1.0, 0.10)]).ok()?;
            let rim = mk(&[(0.0, 0.92), (0.22, 0.42), (0.55, 0.20), (0.82, 0.26), (1.0, 0.62)]).ok()?;
            Some((body, rim))
        }).as_ref()
    }
    /// 液态玻璃的表面光泽：顶部高光、极细的亮边、外侧加深的轮廓
    pub fn liquid(&self, r: R, rad: f32) {
        if self.dry.get() || r.w <= 0.0 || r.h <= 0.0 || self.out(r, 4.0) { return; }
        let Some((body, rim)) = self.grads() else { return };
        let k = if self.dark { 0.62 } else { 1.0 };
        unsafe {
            body.SetStartPoint(Vector2 { X: r.x, Y: r.y });
            body.SetEndPoint(Vector2 { X: r.x, Y: r.y + r.h });
            body.SetOpacity(k);
            self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, body);
            for (d, a) in [(1.5, 0.13), (2.6, 0.06)] { self.stroke(r.inset(d), (rad - d).max(0.0), rgba(0xFFFFFF, a * k * self.edge), 1.2); }
            let q = r.inset(0.5);
            rim.SetStartPoint(Vector2 { X: r.x, Y: r.y });
            rim.SetEndPoint(Vector2 { X: r.x, Y: r.y + r.h });
            rim.SetOpacity((if self.dark { 0.75 } else { 1.0 } * self.edge).min(1.0));
            self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: q.d2(), radiusX: (rad - 0.5).max(0.0), radiusY: (rad - 0.5).max(0.0) }, rim, 1.0, None);
        }
        self.stroke(r.inset(-0.4), rad + 0.4, rgba(0, if self.dark { 0.50 } else { 0.20 }), 0.8);
    }
    /// 玻璃边缘的折射：把壁纸按凸透镜弧度向内弯折，只处理最外一圈
    fn refract(&self, r: R, rad: f32) {
        let (Some((ox, oy, s)), Some(w)) = (self.origin.get(), crate::wall::get()) else { return };
        if self.dry.get() || r.w < 8.0 || r.h < 8.0 { return; }
        let (x0, y0) = ((r.x * s).floor(), (r.y * s).floor());
        let (pw, ph) = ((r.w * s).ceil() as i32 + 1, (r.h * s).ceil() as i32 + 1);
        let key = [x0 as i32 + ox, y0 as i32 + oy, pw, ph, (rad * s) as i32, std::sync::Arc::as_ptr(&w) as usize as i32];
        let mut c = self.lens.borrow_mut();
        if c.as_ref().is_none_or(|c| c.0 != key) {
            let o = self.bend.borrow_mut().draw(&w, [r.x * s, r.y * s, r.w * s, r.h * s], rad * s, s, (ox, oy));
            let p = D2D1_BITMAP_PROPERTIES { pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED }, dpiX: 96.0, dpiY: 96.0 };
            *c = unsafe { self.rt.CreateBitmap(D2D_SIZE_U { width: pw as u32, height: ph as u32 }, Some(o.as_ptr() as _), pw as u32 * 4, &p) }.ok().map(|b| (key, b));
        }
        if let Some((_, b)) = &*c { self.image(b, R::new(x0 / s, y0 / s, pw as f32 / s, ph as f32 / s), 1.0); }
    }

    /// 从左到右的强调色渐变，叠在底色上
    fn blend(&self, r: R, rad: f32) {
        if self.dry.get() || r.w <= 0.0 || r.h <= 0.0 || self.out(r, 1.0) { return; }
        let a = self.accent;
        // 面板里有强调色的字和按钮，大块的淡一些才看得清
        let k = if r.w.min(r.h) > 120.0 { 0.45 } else { 1.0 };
        // 色相转过去一截，单一强调色也能过渡出两种颜色
        let b = C { r: (a.r + a.b) / 2.0, g: (a.g + a.r) / 2.0 * 0.6, b: (a.b + a.g) / 2.0, a: 1.0 };
        let s = [(0.0, C { a: 0.50 * k, ..a }), (0.5, C { a: 0.26 * k, ..b }), (1.0, C { a: 0.50 * k, ..b })].map(|(position, color)| D2D1_GRADIENT_STOP { position, color });
        let p = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: Vector2 { X: r.x, Y: r.y }, endPoint: Vector2 { X: r.x + r.w, Y: r.y + r.h } };
        unsafe {
            if let Ok(b) = self.rt.CreateGradientStopCollection(&s, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP).and_then(|s| self.rt.CreateLinearGradientBrush(&p, None, &s)) {
                self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: r.d2(), radiusX: rad, radiusY: rad }, &b);
            }
        }
    }
    /// 浅色下这几种画法的底板垫一层强调色：图标多半是白底的，放在白板上看不清。面板里字多，不动
    pub fn wear(&self, r: R, t: C) -> C {
        use crate::config::*;
        if self.dark || r.w.min(r.h) > 120.0 || !matches!(self.finish.get(), BOLD | NEON | FLAT | TILES) { return t; }
        let (a, k) = (self.accent, 0.30);
        C { r: t.r + (a.r - t.r) * k, g: t.g + (a.g - t.g) * k, b: t.b + (a.b - t.b) * k, a: t.a }
    }
    /// 贴边满宽的顶栏没有整圈边框，只在朝里的一侧收个边。a 是底色浓度
    pub fn trim(&self, r: R, low: bool, a: f32) {
        use crate::config::*;
        let k = self.finish.get();
        if k == BLEND { self.blend(r, 0.0); }
        let (h, c) = match k {
            BOLD => (2.0, C { a: 1.0, ..self.fg() }),
            NEON => (1.6, self.accent),
            WIRE => (1.2, C { a: 0.7, ..self.fg() }),
            FLAT => (2.0, self.accent),
            _ => (0.6, self.line()),
        };
        if k == NEON { self.fade(R::new(r.x, if low { r.y } else { r.y + r.h - 9.0 }, r.w, 9.0), C { a: 0.22 * a.max(0.4), ..self.accent }, !low); }
        self.fill(R::new(r.x, if low { r.y } else { r.y + r.h - h }, r.w, h), 0.0, c);
    }
    /// 底板：画法由 finish 决定，0 是一直以来的玻璃板
    pub fn plate(&self, r: R, rad: f32, (style, alpha): (u8, f32)) {
        use crate::config::*;
        let t = self.wear(r, self.tint(style, alpha));
        let halo = |n: usize, step: f32, dy: f32, c: C| for i in 0..n {
            let (d, k) = (i as f32 * step + 0.6, 1.0 - i as f32 / n as f32);
            let (x, y, more) = lean(self.cast, i as f32 / (n - 1) as f32);
            self.stroke(R::new(r.x - d + dy * x, r.y - d + dy * y, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, C { a: (c.a * k * k * self.shadow).min(1.0), ..c }, step + 0.15 + dy * more / (n - 1) as f32);
        };
        match self.finish.get() {
            BOLD => {
                let ink = C { a: 1.0, ..self.fg() };
                // 底色透的时候影子会从里面透出来，干脆不画
                if t.a > 0.85 && self.shadow > 0.0 { self.fill(R::new(r.x + 3.0, r.y + 3.0, r.w, r.h), rad, if self.dark { self.accent } else { ink }); }
                self.fill(r, rad, t);
                self.stroke(r.inset(1.0), (rad - 1.0).max(0.0), ink, 2.0);
            }
            NEON => {
                halo(8, 1.35, 0.0, C { a: 0.34, ..self.accent });
                self.fill(r, rad, t);
                self.stroke(r.inset(2.2), (rad - 2.2).max(0.0), C { a: 0.22, ..self.accent }, 2.0);
                self.stroke(r.inset(0.75), (rad - 0.75).max(0.0), self.accent, 1.5);
            }
            BLEND => {
                halo(8, 1.35, 1.2, rgba(0, 0.075));
                self.fill(r, rad, t);
                self.blend(r, rad);
                self.stroke(r.inset(0.5), (rad - 0.5).max(0.0), rgba(0xFFFFFF, (0.30 * self.edge).min(1.0)), 1.0);
            }
            WIRE => {
                self.fill(r, rad, t);
                self.stroke(r.inset(0.6), (rad - 0.6).max(0.0), C { a: (0.75 * self.edge).min(1.0), ..self.fg() }, 1.2);
            }
            LIFT => {
                halo(9, 1.3, 2.0, rgba(0, 0.17));
                self.fill(r, rad, t);
            }
            FLAT => {
                self.fill(r, rad, t);
                // 圆角的面板接不上直线，改成一圈淡边；竖着的 Dock 由它自己画在朝里的一侧
                if rad > 0.0 { self.stroke(r.inset(0.5), (rad - 0.5).max(0.0), self.line(), 1.0); }
                else if r.w >= r.h { self.fill(R::new(r.x, r.y, r.w, 2.0), 0.0, self.accent); }
            }
            _ => self.glass_plate(r, rad, (style, alpha)),
        }
    }
    /// 玻璃板：阴影、底色、描边
    pub(crate) fn glass_plate(&self, r: R, rad: f32, (style, alpha): (u8, f32)) {
        if style == crate::config::CLEAR {
            self.fill(r, rad, self.tint(style, alpha));
            return;
        }
        // 柔和的投影：越往外越淡
        for i in 0..8 {
            let d = i as f32 * 1.35 + 0.6;
            let k = 1.0 - i as f32 / 8.0;
            let (x, y, more) = lean(self.cast, i as f32 / 7.0);
            self.stroke(R::new(r.x - d + 1.2 * x, r.y - d + 1.2 * y, r.w + 2.0 * d, r.h + 2.0 * d), rad + d, rgba(0, 0.075 * k * k * self.shadow), 1.5 + 1.2 * more / 7.0);
        }
        self.fill(r, rad, self.wear(r, self.tint(style, alpha)));
        if style == crate::config::LIQUID { self.refract(r, rad); return self.liquid(r, rad); }
        self.stroke(r.inset(0.5), rad - 0.5, rgba(0xFFFFFF, (if self.dark { 0.20 } else { 0.65 } * self.edge).min(1.0)), 1.0);
        self.stroke(r.inset(-0.4), rad + 0.4, rgba(0, (if self.dark { 0.45 } else { 0.14 } * self.edge).min(1.0)), 0.8);
    }
}

/// 阴影的偏移：dist 是距离的倍数，deg 是方向，0 朝右、90 朝下。正好朝着四边时不留零头
pub fn cast(dist: f32, deg: f32) -> (f32, f32) {
    let (s, c) = deg.to_radians().sin_cos();
    let f = |v: f32| if v.abs() < 1e-5 { 0.0 } else if v.abs() > 1.0 - 1e-5 { v.signum() } else { v };
    (dist * f(c), dist * f(s))
}

/// 阴影一圈圈往外画，t 从里圈 0 到外圈 1。距离比原来远时只有外圈多偏一些，里圈还贴着底板，中间不会露出缝。
/// 返回 (横, 竖, 多出来的距离)
fn lean(c: (f32, f32), t: f32) -> (f32, f32, f32) {
    let len = c.0.hypot(c.1);
    if len <= 1.0 { return (c.0, c.1, 0.0); }
    let k = (1.0 + (len - 1.0) * t) / len;
    (c.0 * k, c.1 * k, len - 1.0)
}

/// 提高模糊背景的饱和度：macOS 毛玻璃鲜亮通透的关键。由系统合成器在显卡上完成
#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Vivid(IGraphicsEffectSource);
impl IGraphicsEffect_Impl for Vivid_Impl {
    fn Name(&self) -> Result<HSTRING> { Ok(HSTRING::new()) }
    fn SetName(&self, _: &HSTRING) -> Result<()> { Ok(()) }
}
impl IGraphicsEffectSource_Impl for Vivid_Impl {}
impl IGraphicsEffectD2D1Interop_Impl for Vivid_Impl {
    fn GetEffectId(&self) -> Result<windows::core::GUID> { Ok(CLSID_D2D1Saturation) }
    fn GetNamedPropertyMapping(&self, _: &PCWSTR, _: *mut u32, _: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING) -> Result<()> { Err(E_INVALIDARG.into()) }
    fn GetPropertyCount(&self) -> Result<u32> { Ok(1) }
    fn GetProperty(&self, _: u32) -> Result<windows::Foundation::IPropertyValue> { windows::Foundation::PropertyValue::CreateSingle(1.7)?.cast() }
    fn GetSource(&self, _: u32) -> Result<IGraphicsEffectSource> { Ok(self.0.clone()) }
    fn GetSourceCount(&self) -> Result<u32> { Ok(1) }
}
type GlassBrush = fn(&Compositor) -> Result<CompositionBrush>;
fn vivid(c: &Compositor) -> Result<CompositionBrush> {
    let back = c.CreateHostBackdropBrush()?;
    let mk = || -> Result<CompositionBrush> {
        let n = HSTRING::from("b");
        let e: IGraphicsEffect = Vivid(CompositionEffectSourceParameter::Create(&n)?.cast()?).into();
        let b = c.CreateEffectFactory(&e)?.CreateBrush()?;
        b.SetSourceParameter(&n, &back)?;
        b.cast()
    };
    match mk() { Ok(b) => Ok(b), Err(e) => { crate::config::log(&format!("增强饱和度不可用: {e}")); back.cast() } }
}

/// Windows 10 的毛玻璃。那里没有 RectangleClip，系统背景画刷画出来也可能是纯黑，
/// 所以改用系统的亚克力模糊（未公开的 SetWindowCompositionAttribute，1803 起），圆角靠窗口区域裁
struct Acrylic { hwnd: HWND, /** 上次的形状 [左, 上, 右, 下, 圆角直径] 与不透明度 */ last: RefCell<(Vec<[i32; 5]>, u8)>, /** 窗口正被拖着走，先不要模糊，见 Surface::lift */ lifted: std::cell::Cell<bool> }
impl Acrylic {
    fn new(band: Band) -> Result<Acrylic> {
        use windows::Win32::System::LibraryLoader::GetProcAddress;
        #[repr(C)]
        struct Accent { state: u32, flags: u32, color: u32, anim: u32 }
        #[repr(C)]
        struct Data { attr: u32, data: *mut Accent, size: usize }
        const WCA_ACCENT_POLICY: u32 = 19;
        const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
        // 没有它，模糊会铺满整个窗口矩形，不理会窗口区域
        const ACCENT_USE_WINDOW_REGION: u32 = 0x10;
        unsafe {
            let f = GetProcAddress(GetModuleHandleW(w!("user32.dll"))?, windows::core::s!("SetWindowCompositionAttribute")).ok_or_else(windows::core::Error::from_thread)?;
            let f: unsafe extern "system" fn(HWND, *mut Data) -> windows::core::BOOL = std::mem::transmute(f);
            let hwnd = glass_window(GetModuleHandleW(None)?.into(), band)?;
            // 底色由内容窗口画，这里只要模糊；完全透明会让系统关掉模糊，留 1/255
            let mut a = Accent { state: ACCENT_ENABLE_ACRYLICBLURBEHIND, flags: ACCENT_USE_WINDOW_REGION, color: 0x0100_0000, anim: 0 };
            if let Err(e) = f(hwnd, &mut Data { attr: WCA_ACCENT_POLICY, data: &mut a, size: size_of::<Accent>() }).ok() { let _ = DestroyWindow(hwnd); return Err(e); }
            let g = Acrylic { hwnd, last: RefCell::new((vec![[0; 5]], 255)), lifted: Default::default() };
            g.set(&[], 1.0, 1.0);
            Ok(g)
        }
    }
    /// 只在这些圆角矩形（逻辑坐标）里模糊；op 小于 1 时与清晰的背景混合
    fn set(&self, v: &[(R, f32)], op: f32, s: f32) {
        let v: Vec<[i32; 5]> = v.iter().map(|(r, k)| [r.x * s, r.y * s, (r.x + r.w) * s, (r.y + r.h) * s, k * s * 2.0].map(|n| n.round() as i32)).collect();
        self.cut(v, (op.clamp(0.0, 1.0) * 255.0) as u8);
    }
    fn cut(&self, v: Vec<[i32; 5]>, a: u8) {
        let mut l = self.last.borrow_mut();
        unsafe {
            if l.1 != a { let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), a, LWA_ALPHA); }
            if l.0 != v {
                let all = CreateRectRgn(0, 0, 0, 0);
                for &[x, y, r, b, d] in &v {
                    let one = CreateRoundRectRgn(x, y, r + 1, b + 1, d, d);
                    CombineRgn(Some(all), Some(all), Some(one), RGN_OR);
                    let _ = DeleteObject(one.into());
                }
                // 成功后区域归系统所有
                if SetWindowRgn(self.hwnd, Some(all), true) == 0 { let _ = DeleteObject(all.into()); }
            }
        }
        *l = (v, a);
    }
}
impl Acrylic {
    /// 一块模糊都没有，窗口停在哪里都看不出来
    fn blank(&self) -> bool { self.last.borrow().0.is_empty() }
    /// 去掉所有模糊
    fn clear(&self) { let a = self.last.borrow().1; self.cut(vec![], a); }
    /// 形状不变，只改不透明度
    fn fade(&self, op: f32) {
        let a = (op.clamp(0.0, 1.0) * 255.0) as u8;
        let mut l = self.last.borrow_mut();
        if l.1 != a { l.1 = a; unsafe { let _ = SetLayeredWindowAttributes(self.hwnd, COLORREF(0), a, LWA_ALPHA); } }
    }
}
impl Drop for Acrylic { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.hwnd); } } }

/// 内容、玻璃和淡出替身从创建起就在同一层。换层时由调用方重建。
#[derive(Clone, Copy, PartialEq)]
enum Band { Top, Normal, Desktop }
impl Band {
    unsafe fn window(self, hi: HINSTANCE, class: PCWSTR, name: PCWSTR, mut ex: WINDOW_EX_STYLE) -> Result<HWND> {
        if self == Band::Top { ex |= WS_EX_TOPMOST; }
        let h = CreateWindowExW(ex, class, name, WS_POPUP, 0, 0, 0, 0, None, None, Some(hi), None)?;
        if self == Band::Top { Ok(h) } else { crate::zorder::park_new(h) }
    }
}

/// 垫在内容下面的玻璃窗口
unsafe fn glass_window(hi: HINSTANCE, band: Band) -> Result<HWND> {
    let ex = WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
    let hwnd = band.window(hi, crate::GLASS_CLASS, PCWSTR::null(), ex)?;
    let on: i32 = 1;
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as _, 4);
    let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
    Ok(hwnd)
}

struct Glass { hwnd: HWND, _target: DesktopWindowTarget, clip: RectangleClip, visual: SpriteVisual, opacity: std::cell::Cell<f32>, brush: CompositionBrush, /** 多张分离的玻璃卡片 */ cards: RefCell<Vec<(SpriteVisual, RectangleClip)>> }

// 伴生窗 -> 应紧跟的前驱。用伴生窗作键，换预览时旧窗析构不会撤销新窗的登记。
static COMPANIONS: std::sync::LazyLock<std::sync::Mutex<HashMap<isize, isize>>> = std::sync::LazyLock::new(Default::default);

pub(crate) fn set_companion(back: HWND, front: Option<HWND>) {
    let mut links = COMPANIONS.lock().unwrap();
    let key = back.0 as isize;
    if let Some(h) = front { links.insert(key, h.0 as isize); } else { links.remove(&key); }
}

fn followed_by_companion(front: HWND) -> bool {
    let Ok(back) = (unsafe { GetWindow(front, GW_HWNDNEXT) }) else { return false };
    COMPANIONS.lock().unwrap().get(&(back.0 as isize)) == Some(&(front.0 as isize))
}

/// 一块屏幕表面 = 内容分层窗口 + 可选的毛玻璃窗口
pub struct Surface {
    pub hwnd: HWND,
    /// 有值时内容直接上屏，不经过下面的位图，见 swap.rs
    swap: RefCell<Option<crate::swap::Swap>>,
    dc: HDC,
    bmp: HBITMAP,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
    glass: Option<Glass>,
    /// Windows 10 上代替 glass
    acrylic: Option<Acrylic>,
    band: Band,
    #[cfg(feature = "shot")]
    last: std::cell::Cell<(R, f32, f32)>,
    #[cfg(feature = "shot")]
    kin: RefCell<Vec<(R, f32)>>,
    pub shown: std::cell::Cell<bool>,
    /// 打开、关闭动画：(不透明度, 横向偏移, 纵向偏移)，见 fade.rs
    pub fx: std::cell::Cell<(f32, i32, i32)>,
    /// 玻璃自己的不透明度，再乘上动画的
    base: std::cell::Cell<f32>,
}

/// 本该落在整像素上、只差浮点误差的，对齐过去
pub fn snap(v: f32) -> f32 { let n = v.round(); if (v - n).abs() < 0.01 { n } else { v } }

pub fn in_rect(c: POINT, r: RECT) -> bool { c.x >= r.left && c.x < r.right && c.y >= r.top && c.y < r.bottom }

pub fn transient(class: &str) -> bool {
    crate::view::is_shell(class) || matches!(class, "#32768" | "IME" | "MSCTFIME UI" | "Xaml_WindowedPopupClass")
}

/// 桌面不能否决常驻栏、岛和插件的恢复；是否实际遮挡由调用方按窗口身份判断。
fn recovery_transient(class: &str) -> bool {
    !crate::view::desktop_class(class) && (transient(class) || matches!(class, "MultitaskingViewFrame" | "TaskSwitcherWnd"))
}

/// 仅对顶栏和 Dock，桌面是需要修复的遮挡。菜单、输入法及任务切换界面仍须让行。
fn chrome_transient(class: &str, desktop: &mut bool) -> bool {
    *desktop |= crate::view::desktop_class(class);
    recovery_transient(class)
}

fn chrome_repair(coverage: Coverage, desktop: bool, topmost: bool) -> Option<&'static str> {
    match coverage {
        Coverage::SkipRaise => None,
        _ if desktop => Some("桌面遮挡"),
        _ if !topmost => Some("置顶标记丢失"),
        Coverage::Covered => Some("普通窗口遮挡"),
        Coverage::Clear => None,
    }
}

/// 带着置顶标记
pub(crate) fn on_top(h: HWND) -> bool { unsafe { GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 } }
pub(crate) fn visible_top(h: HWND) -> bool {
    unsafe { on_top(h) && IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() && crate::tasks::cloaked(h) == 0 }
}
/// 从上往下第一个没置顶的窗口，和它前后各三个的类名，写日志用
pub(crate) fn band_edge() -> String {
    let (mut v, mut edge, mut h) = (Vec::new(), None, unsafe { GetTopWindow(None) }.ok());
    for _ in 0..1000 {
        let Some(w) = h else { break };
        if edge.is_none() && !on_top(w) { edge = Some(v.len()); }
        let me = crate::taskbar::pid_of(w) == std::process::id();
        v.push(format!("{}{}{}{}", if me { "*" } else { "" }, crate::tasks::class_of(w), if on_top(w) { "^" } else { "" }, if unsafe { IsWindowVisible(w) }.as_bool() { "" } else { "-" }));
        if edge.is_some_and(|e| v.len() > e + 3) { break; }
        h = unsafe { GetWindow(w, GW_HWNDNEXT) }.ok();
    }
    v[edge.unwrap_or(v.len()).saturating_sub(3)..].join(" | ")
}

pub(crate) fn overlaps(a: RECT, b: RECT) -> bool {
    a.left.max(b.left) < a.right.min(b.right) && a.top.max(b.top) < a.bottom.min(b.bottom)
}

fn intercepts(area: RECT, r: RECT, ex: u32) -> bool {
    ex & WS_EX_TRANSPARENT.0 == 0 && overlaps(area, r)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Coverage { Clear, Covered, SkipRaise }

/// 无关窗口不占用遮挡判断的预算。窗口链在遍历中可能改变，另设硬上限。
fn scan_above<T: Copy>(mut windows: impl Iterator<Item = Result<T>>, relevant: impl Fn(T) -> Option<RECT>,
    mut temporary: impl FnMut(T) -> bool, mut counts: impl FnMut(T, RECT) -> bool) -> Coverage {
    let mut checked = 0;
    let mut covered = false;
    for _ in 0..1024 {
        let window = match windows.next() {
            Some(Ok(h)) => h,
            Some(Err(e)) if e.code() != S_OK => return Coverage::SkipRaise,
            _ => return if covered { Coverage::Covered } else { Coverage::Clear },
        };
        let Some(r) = relevant(window) else { continue };
        // 只有指定的遮挡能触发恢复，但所有相交的临时窗口都要避让。
        if checked == 48 || temporary(window) { return Coverage::SkipRaise; }
        covered |= counts(window, r);
        checked += 1;
    }
    Coverage::SkipRaise
}

/// 只画一块时从哪个像素开始：往前挪到 8 个逻辑像素的整倍数。
/// 文字落在半个像素上时往哪边取整，与画布的起点有关；起点随便取的话，过渡时文字和图标会上下跳一个像素
fn grid(v: i32, s: f32) -> i32 { let n = 8.0 * s; if n >= 1.0 && n.fract() == 0.0 { v - v % n as i32 } else { v } }

fn align_part_rect(part: R, surf_w: i32, surf_h: i32, scale: f32) -> Option<(RECT, R)> {
    if surf_w <= 0 || surf_h <= 0 || scale <= 0.0 { return None; }
    let px = RECT {
        left: ((part.x * scale).floor() as i32).max(0),
        top: ((part.y * scale).floor() as i32).max(0),
        right: (((part.x + part.w) * scale).ceil() as i32).min(surf_w),
        bottom: (((part.y + part.h) * scale).ceil() as i32).min(surf_h),
    };
    let px = RECT { left: grid(px.left, scale), top: grid(px.top, scale), ..px };
    if px.left >= px.right || px.top >= px.bottom { return None; }
    let logical = R::new(
        px.left as f32 / scale,
        px.top as f32 / scale,
        (px.right - px.left) as f32 / scale,
        (px.bottom - px.top) as f32 / scale,
    );
    Some((px, logical))
}

/// 返回局部重绘经过 Surface 像素网格对齐后的实际清除逻辑矩形（与绘制共用同一公式）
pub fn align_dirty_rect(part: R, surf_w: i32, surf_h: i32, scale: f32) -> Option<R> {
    align_part_rect(part, surf_w, surf_h, scale).map(|(_, r)| r)
}

/// 从已提交的分层窗口位图截取消失的区域。只在删除时上传一次，
/// 不再访问旧应用，也不再为旧内容注册点击区域。
#[derive(Default)]
pub struct Departures(Vec<(String, R, ID2D1Bitmap)>);

impl Departures {
    pub fn take(&mut self, surf: &Surface, g: &Gfx, go: &crate::glide::Glide, id: String, r: R) {
        if go.still.get() || !surf.shown.get() || surf.direct() || self.0.len() >= 24 { return; }
        let s = surf.scale;
        surf.bits(|px, (w, h)| {
            let x = (r.x * s).round().max(0.0) as i32;
            let y = (r.y * s).round().max(0.0) as i32;
            let right = (((r.x + r.w) * s).round() as i32).min(w);
            let bottom = (((r.y + r.h) * s).round() as i32).min(h);
            if right <= x || bottom <= y { return; }
            let mut part = Vec::with_capacity(((right - x) * (bottom - y) * 4) as usize);
            for row in y..bottom {
                part.extend_from_slice(&px[((row * w + x) * 4) as usize..((row * w + right) * 4) as usize]);
            }
            if let Some(image) = g.bitmap_wh((right - x) as u32, (bottom - y) as u32, &part) {
                self.0.retain(|e| e.0 != id);
                go.put(&id, 1.0);
                go.at_len(&id, 0.0, crate::glide::QUICK);
                self.0.push((id, R::new(x as f32 / s, y as f32 / s, (right-x) as f32 / s, (bottom-y) as f32 / s), image));
            }
        });
    }
    pub fn draw(&mut self, g: &Gfx, go: &crate::glide::Glide) {
        self.0.retain(|(id, r, image)| {
            let k = go.at_len(id, 0.0, crate::glide::QUICK);
            if k <= 0.0 { go.lose(id); return false; }
            g.image(image, *r, k);
            true
        });
    }
}

impl Surface {
    /// 玻璃窗口，两种实现至多有一个
    fn under(&self) -> Option<HWND> { self.glass.as_ref().map(|g| g.hwnd).or(self.acrylic.as_ref().map(|a| a.hwnd)) }
    pub(crate) fn under_hwnd(&self) -> Option<HWND> { self.under() }
    pub(crate) fn contains_hwnd(&self, h: HWND) -> bool { self.hwnd == h || self.under() == Some(h) }
    /// 测试不依赖系统的透明效果开关，给离屏内容窗配一块穿透的底窗。
    #[cfg(test)]
    pub(crate) fn test_under(&mut self) -> HWND { self.test_under_class(w!("Static")) }
    #[cfg(test)]
    fn test_under_class(&mut self, class: PCWSTR) -> HWND {
        if let Some(h) = self.under() { return h; }
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        let hwnd = unsafe { self.band.window(GetModuleHandleW(None).unwrap().into(), class, PCWSTR::null(), ex).unwrap() };
        self.acrylic = Some(Acrylic { hwnd, last: RefCell::new((vec![], 255)), lifted: Default::default() });
        set_companion(hwnd, Some(self.hwnd));
        hwnd
    }
    /// 本应置顶却在 Win+D 等系统操作中被摘掉 WS_EX_TOPMOST
    pub fn lost_topmost(&self) -> bool {
        self.band == Band::Top && self.shown.get() && (!on_top(self.hwnd) || self.under().is_some_and(|g| !on_top(g)))
    }
    pub fn new(g: &Gfx, class: PCWSTR, activate: bool, scale: f32) -> Result<Surface> { Self::make(Some(g), class, activate, scale, Band::Top, false, vivid) }
    /// 应用列表和通知卡片只用系统背景模糊，避免旧画面参与合成时反复增强饱和度。
    pub fn panel(g: &Gfx, class: PCWSTR, scale: f32, apps: bool) -> Result<Surface> {
        Self::make(Some(g), class, apps, scale, Band::Top, apps, |c| c.CreateHostBackdropBrush()?.cast())
    }
    /// 直接上屏的置顶表面，用于交换链生命周期测试。
    #[cfg(test)]
    pub fn swift(g: &Gfx, class: PCWSTR, activate: bool, scale: f32) -> Result<Surface> { Self::make(Some(g), class, activate, scale, Band::Top, true, vivid) }
    pub fn direct(&self) -> bool { self.swap.borrow().is_some() }
    /// 设置窗口和它的玻璃从创建起就在普通层。
    pub fn plain(g: &Gfx, class: PCWSTR, scale: f32) -> Result<Surface> { Self::make(Some(g), class, true, scale, Band::Normal, true, vivid) }
    /// 不带毛玻璃的表面
    pub fn bare(class: PCWSTR, activate: bool, scale: f32) -> Result<Surface> { Self::make(None, class, activate, scale, Band::Top, false, vivid) }
    /// 桌面图层有无玻璃都从底部开始。
    pub fn desktop(g: Option<&Gfx>, class: PCWSTR, scale: f32) -> Result<Surface> { Self::make(g, class, false, scale, Band::Desktop, false, vivid) }
    /// 鼠标穿透（只用于装饰性叠加层）
    pub fn pass(&self) { unsafe { SetWindowLongW(self.hwnd, GWL_EXSTYLE, GetWindowLongW(self.hwnd, GWL_EXSTYLE) | WS_EX_TRANSPARENT.0 as i32); } }
    /// 从桌面往前看，遇到自己的内容窗就已经就位，不用每拍重排所有桌面组件。
    pub fn follow(&self) {
        if self.band != Band::Desktop || !self.shown.get() { return; }
        if let Some(d) = crate::zorder::desktop() {
            self.follow_desktop(d, |p| crate::taskbar::pid_of(p) != std::process::id() && !crate::app::is_desktop_window(p));
        } else if on_top(self.hwnd) || self.under().is_some_and(on_top) { self.raise(); }
    }
    fn follow_desktop(&self, d: HWND, external: impl Fn(HWND) -> bool) -> bool {
        unsafe {
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            if (on_top(self.hwnd) || self.under().is_some_and(on_top)) && !self.raise_checked() { return false; }
            if !IsWindowVisible(d).as_bool() || on_top(d) { return false; }
            let mut cur = d;
            for _ in 0..2048 {
                let Some(after) = follow_after(prev_window_checked(cur), on_top) else { return false };
                if after == self.hwnd {
                    if self.under().is_none_or(|g| g == cur) { return false; }
                    return self.pair();
                }
                if after != HWND_TOP {
                    if after == cur || after == d { return false; }
                    cur = after;
                    if !IsWindowVisible(cur).as_bool() || IsIconic(cur).as_bool() || !external(cur) || crate::tasks::cloaked(cur) != 0 { continue; }
                    // 正在还原的窗口下一拍再看，不能先把组件藏进壁纸后。
                    if !crate::zorder::safe_anchor(cur, false) { return false; }
                }
                // 已在目标区间的情况上面已返回。无权插到普通窗后面时，不能改用 HWND_TOP 越过去。
                if SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, f).is_err() || !self.pair() {
                    self.raise();
                    return false;
                }
                return true;
            }
            false
        }
    }
    fn pair(&self) -> bool {
        let top = on_top(self.hwnd);
        let expected = self.band == Band::Top;
        // 掉层后即使前驱拒绝定位，也要把还在置顶层的玻璃收回到内容后面。
        if top && !expected { return false; }
        let Some(g) = self.under() else { return top == expected };
        let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        unsafe {
            let put = |z| SetWindowPos(g, Some(z), 0, 0, 0, 0, f).is_ok();
            if put(self.hwnd) && on_top(g) == top { return top == expected; }
            if top && !on_top(g) && on_top(self.hwnd) && !crate::zorder::desktop_busy() && put(HWND_TOPMOST) {
                if put(self.hwnd) && on_top(g) { return true; }
                put(HWND_NOTOPMOST);
            }
            false
        }
    }
    /// 系统截图等临时界面退出时，可能只把玻璃提到内容前面。
    /// 两者都有置顶样式，普通遮挡检查会漏掉。只下移自己的玻璃，不提顶、不激活内容。
    pub(crate) fn repair_under(&self) -> bool {
        if !self.shown.get() { return false; }
        let Some(back) = self.under() else { return false; };
        unsafe {
            if GetWindow(self.hwnd, GW_HWNDNEXT).ok() == Some(back) { return false; }
            if !IsWindowVisible(self.hwnd).as_bool() || !IsWindowVisible(back).as_bool() { return false; }
            let mut cur = self.hwnd;
            for _ in 0..128 {
                let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else { break };
                if prev == back {
                    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
                    return SetWindowPos(back, Some(self.hwnd), 0, 0, 0, 0, flags).is_ok();
                }
                if prev == self.hwnd || prev == cur { break; }
                cur = prev;
            }
        }
        false
    }
    /// 提到同层最前，玻璃紧跟在内容后面
    pub fn raise(&self) {
        let _ = self.raise_checked();
    }
    /// 提到同层最前并返回 SetWindowPos 是否成功
    pub fn raise_checked(&self) -> bool {
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return false; }
        let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        unsafe {
            let after = match self.band {
                Band::Top if !on_top(self.hwnd) && crate::zorder::desktop_busy() => return false,
                Band::Top => HWND_TOPMOST,
                Band::Desktop => HWND_BOTTOM,
                Band::Normal if on_top(self.hwnd) => HWND_NOTOPMOST,
                Band::Normal => HWND_TOP,
            };
            SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, f | SWP_NOOWNERZORDER).is_ok() && self.pair()
        }
    }
    /// 先试相对定位，免得前驱权限较高时把原本掉层的窗口留在全局最前。
    pub fn raise_behind(&self, anchor: HWND) -> bool {
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return false; }
        if self.band != Band::Top || self.contains_hwnd(anchor) { return false; }
        // 在实际落锚前检查相邻关系，即使玻璃刚掉出置顶层也不能插到它前面。
        if followed_by_companion(anchor) { return false; }
        let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
        unsafe {
            let put = |z| SetWindowPos(self.hwnd, Some(z), 0, 0, 0, 0, f).is_ok();
            let lost = !on_top(self.hwnd);
            if lost && crate::zorder::desktop_busy() || !crate::zorder::safe_anchor(anchor, true) || !put(anchor) {
                self.pair();
                return false;
            }
            // 插在最后一个置顶窗之后可能仍在普通层。只有相对定位成功才补标记，失败立即退回。
            let ok = on_top(self.hwnd) || lost && on_top(anchor) && put(HWND_TOPMOST) && on_top(anchor) && put(anchor);
            if ok && on_top(anchor) && self.pair() { return true; }
            if lost && on_top(self.hwnd) { put(HWND_NOTOPMOST); }
            self.pair();
            false
        }
    }
    pub fn bounds(&self) -> RECT {
        let POINT { x, y } = self.pos();
        RECT { left: x, top: y, right: x + self.w, bottom: y + self.h }
    }
    /// 几何不变时不重画。只有首次显示才会改变 Z 序，调用方据此恢复弹层。
    pub fn show_sensor(&mut self, g: &Gfx, q: (i32, i32, i32, i32)) -> bool {
        let shown = self.shown.get();
        if q.2 <= 0 || q.3 <= 0 {
            if shown { self.show(false); }
            return false;
        }
        if shown && (self.x, self.y, self.w, self.h) == q { return false; }
        self.place(q.0, q.1, q.2, q.3);
        let r = R::new(0.0, 0.0, q.2 as f32 / self.scale, q.3 as f32 / self.scale);
        self.draw(g, |g| g.fill(r, 0.0, rgba(0, 0.02)));
        !shown && self.shown.get()
    }
    pub(crate) fn coverage(&self, area: RECT, counts: impl FnMut(HWND, RECT) -> bool) -> Coverage {
        self.coverage_including(area, |_| false, counts)
    }
    /// 玻璃底窗虽穿透鼠标，也能遮住插件。只给指定窗口放宽穿透检查。
    pub(crate) fn coverage_including(&self, area: RECT, include: impl Fn(HWND) -> bool, counts: impl FnMut(HWND, RECT) -> bool) -> Coverage {
        self.coverage_with(area, include, |_, class| recovery_transient(class), counts)
    }
    pub(crate) fn chrome_repair_reason(&self) -> Option<&'static str> {
        if self.band != Band::Top || !self.shown.get() || self.w <= 0 || self.h <= 0 { return None; }
        let mut desktop = false;
        let coverage = self.coverage_with(self.bounds(), |_| false, |h, class| {
            // 第三方也能注册同名宿主。只有系统桌面才可以越过置顶标记触发修复。
            let mut candidate = false;
            let temporary = chrome_transient(class, &mut candidate);
            desktop |= candidate && crate::app::is_desktop_window(h);
            temporary
        }, |h, _| !on_top(h));
        chrome_repair(coverage, desktop, !self.lost_topmost())
    }
    fn coverage_with(&self, area: RECT, include: impl Fn(HWND) -> bool, mut temporary: impl FnMut(HWND, &str) -> bool,
        counts: impl FnMut(HWND, RECT) -> bool) -> Coverage {
        if !self.shown.get() { return Coverage::SkipRaise; }
        if area.left >= area.right || area.top >= area.bottom { return Coverage::Clear; }
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return Coverage::SkipRaise; }
        let mut cur = self.hwnd;
        let windows = std::iter::from_fn(|| unsafe {
            // GetWindow 返回 NULL 时，只有错误码仍为零才是正常到顶。
            SetLastError(WIN32_ERROR(0));
            match GetWindow(cur, GW_HWNDPREV) {
                Ok(h) if !h.0.is_null() => { cur = h; Some(Ok(h)) }
                Ok(_) => None,
                Err(e) => Some(Err(e)),
            }
        });
        scan_above(windows, |p| unsafe {
            let mut r = RECT::default();
            (IsWindowVisible(p).as_bool() && GetWindowRect(p, &mut r).is_ok()
                && (intercepts(area, r, GetWindowLongW(p, GWL_EXSTYLE) as u32) || overlaps(area, r) && include(p))
                && crate::tasks::cloaked(p) == 0).then_some(r)
        }, |p| temporary(p, &crate::tasks::class_of(p)), counts)
    }
    /// 只检查需要接收输入的区域，不把透明的标签留白算成遮挡。
    pub fn covered_by(&self, area: RECT, ignore: impl Fn(HWND) -> bool) -> bool {
        self.coverage(area, |h, _| !ignore(h)) == Coverage::Covered
    }
    /// 目标当前范围上方存在临时系统界面或无法确认安全时，应避让本次提顶。
    pub fn blocked_by_transient(&self) -> bool {
        self.coverage(self.bounds(), |_, _| true) == Coverage::SkipRaise
    }
    /// 每个恢复目标独立避让系统菜单和输入法，按含动画偏移的实际窗口范围判断。
    pub fn raise_unless_transient(&self) -> bool {
        !self.blocked_by_transient() && self.raise_checked()
    }
    /// 底层玻璃窗口已经在位就不重复移动；按它的真实位置判断，睡眠、插拔显示器后被系统挪走也能归位
    fn place_under(&self, x: i32, y: i32, w: i32, h: i32) {
        // 挪动亚克力窗口很贵（Windows 10 1903 起，鼠标回报率越高越卡）：看不见时不跟着挪，要显示时 frost 会先归位
        if self.acrylic.as_ref().is_some_and(|a| a.blank()) { return; }
        self.put_under(x, y, w, h);
    }
    fn put_under(&self, x: i32, y: i32, w: i32, h: i32) {
        let Some(h0) = self.under() else { return };
        let mut r = RECT::default();
        unsafe {
            if GetWindowRect(h0, &mut r).is_ok() && (r.left, r.top, r.right - r.left, r.bottom - r.top) == (x, y, w, h) { return; }
            let _ = SetWindowPos(h0, None, x, y, w, h, SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
    /// 底下垫的是亚克力（Windows 10），不适合跟着窗口移动
    pub fn heavy(&self) -> bool { self.acrylic.is_some() }
    /// 开始、结束拖动。拖动时去掉亚克力，换成不透明的底色，只剩一个普通窗口在动。
    /// 返回真表示要重画一次；玻璃等画好了才换，不会闪
    pub fn lift(&self, on: bool) -> bool { self.acrylic.as_ref().is_some_and(|a| a.lifted.replace(on) != on) }
    pub fn lifted(&self) -> bool { self.acrylic.as_ref().is_some_and(|a| a.lifted.get()) }
    fn frost(&self, a: &Acrylic, v: &[(R, f32)], op: f32) {
        self.base.set(op);
        // 旧的模糊留到新画面交出去之后再撤，见 draw_then_ex
        if a.lifted.get() { return; }
        if a.blank() && !v.is_empty() { let POINT { x, y } = self.pos(); self.put_under(x, y, self.w, self.h); }
        a.set(v, op * self.fx.get().0, self.scale);
    }
    /// 只移动，不重绘
    pub fn shift(&mut self, x: i32, y: i32) {
        (self.x, self.y) = (x, y);
        let POINT { x, y } = self.pos();
        self.place_under(x, y, self.w, self.h);
        unsafe {
            // 分层窗口只交新位置，比 SetWindowPos 省一半；桌宠跑动时一秒要挪几十次
            if self.swap.borrow().is_none() && UpdateLayeredWindow(self.hwnd, None, Some(&POINT { x, y }), None, None, None, COLORREF(0), None, UPDATE_LAYERED_WINDOW_FLAGS(0)).is_ok() { return; }
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER);
        }
    }
    /// 现在这一帧的像素；直接上屏的窗口手里没有
    pub fn pixels(&self) -> Option<Vec<u8>> { let mut v = None; self.bits(|px, _| v = Some(px.to_vec())); v }
    fn make(g: Option<&Gfx>, class: PCWSTR, activate: bool, scale: f32, band: Band, direct: bool, brush: GlassBrush) -> Result<Surface> {
        unsafe {
            let hi: HINSTANCE = GetModuleHandleW(None)?.into();
            let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | if activate { WINDOW_EX_STYLE(0) } else { WS_EX_NOACTIVATE };
            let glass = g.and_then(|g| g.comp.as_ref()).and_then(|c| Self::make_glass(c, hi, band, brush).map_err(|e| crate::config::log(&format!("glass: {e}"))).ok());
            let acrylic = g.filter(|g| g.acrylic).and_then(|_| Acrylic::new(band).map_err(|e| crate::config::log(&format!("acrylic: {e}"))).ok());
            // 有显卡才值得直接上屏；建不成就照旧用分层窗口
            let direct = g.filter(|g| direct && g.kind == RENDER_GPU).and_then(|g| g.gpu.as_ref()).and_then(|u| {
                let h = band.window(hi, class, w!("DeskGlaze"), ex & !WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP).ok()?;
                match crate::swap::Swap::new(h, &u.dev) {
                    Ok(s) => Some((h, s)),
                    Err(e) => { crate::config::log(&format!("直接上屏不可用: {e}")); let _ = DestroyWindow(h); None }
                }
            });
            let (own, swap) = direct.map_or((None, None), |(h, s)| (Some(h), Some(s)));
            let hwnd = match own.map_or_else(|| band.window(hi, class, w!("DeskGlaze"), ex), Ok) {
                Ok(h) => h,
                // 玻璃窗口已经建好：一起收掉
                Err(e) => { if let Some(g) = &glass { let _ = DestroyWindow(g.hwnd); } return Err(e); }
            };
            let on: i32 = 1;
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, &on as *const _ as _, 4);
            // Win+D / Aero Peek 时不隐藏
            let _ = DwmSetWindowAttribute(hwnd, DWMWA_EXCLUDED_FROM_PEEK, &on as *const _ as _, 4);
            let s = Surface { hwnd, swap: RefCell::new(swap), dc: CreateCompatibleDC(None), bmp: HBITMAP::default(), x: 0, y: 0, w: 0, h: 0, scale, glass, acrylic, band, #[cfg(feature = "shot")] last: Default::default(), #[cfg(feature = "shot")] kin: Default::default(), shown: std::cell::Cell::new(false), fx: std::cell::Cell::new((1.0, 0, 0)), base: std::cell::Cell::new(1.0) };
            if let Some(back) = s.under() { set_companion(back, Some(hwnd)); }
            Ok(s)
        }
    }

    unsafe fn make_glass(c: &Compositor, hi: HINSTANCE, band: Band, brush: GlassBrush) -> Result<Glass> {
        let hwnd = glass_window(hi, band)?;
        // 半路失败时窗口要收掉，不然每次重试都多留一个
        Self::fill_glass(c, hwnd, brush).inspect_err(|_| { let _ = DestroyWindow(hwnd); })
    }
    unsafe fn fill_glass(c: &Compositor, hwnd: HWND, brush: GlassBrush) -> Result<Glass> {
        let on: i32 = 1;
        DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &on as *const _ as _, 4)?;
        let target = c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd, false)?;
        let s = c.CreateSpriteVisual()?;
        s.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let brush = brush(c)?;
        s.SetBrush(&brush)?;
        let clip = c.CreateRectangleClip()?;
        s.SetClip(&clip)?;
        target.SetRoot(&s)?;
        Ok(Glass { hwnd, _target: target, clip, visual: s, opacity: std::cell::Cell::new(1.0), brush, cards: Default::default() })
    }

    /// 物理像素位置与大小；尺寸变化才重建位图
    pub fn place(&mut self, x: i32, y: i32, w: i32, h: i32) {
        unsafe {
            // 直接上屏的窗口用不着位图；自检要从里面取画面
            let direct = cfg!(not(feature = "shot")) && self.swap.borrow().is_some();
            if !direct && ((w, h) != (self.w, self.h) || self.bmp.is_invalid()) {
                let bi = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                if let Ok(b) = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                    SelectObject(self.dc, b.into());
                    if !self.bmp.is_invalid() { let _ = DeleteObject(self.bmp.into()); }
                    self.bmp = b;
                }
            }
            (self.x, self.y, self.w, self.h) = (x, y, w, h);
            let POINT { x, y } = self.pos();
            self.place_under(x, y, w, h);
        }
    }

    /// 玻璃区域（逻辑坐标）；None 表示无玻璃
    /// op 是模糊强度：小于 1 时与清晰的背景混合，看起来更通透
    pub fn glass(&self, r: Option<R>, rad: f32, op: f32) {
        #[cfg(feature = "shot")]
        self.last.set((r.unwrap_or_default(), rad, op));
        if let Some(a) = &self.acrylic { return self.frost(a, r.map(|r| (r, rad)).as_slice(), op); }
        let Some(gl) = &self.glass else { return };
        let s = self.scale;
        self.base.set(op);
        self.dim(gl);
        let r = r.unwrap_or_default();
        let v = Vector2 { X: rad * s, Y: rad * s };
        let c = &gl.clip;
        let _ = c.SetLeft(snap(r.x * s));
        let _ = c.SetTop(snap(r.y * s));
        let _ = c.SetRight(snap((r.x + r.w) * s));
        let _ = c.SetBottom(snap((r.y + r.h) * s));
        let _ = c.SetTopLeftRadius(v);
        let _ = c.SetTopRightRadius(v);
        let _ = c.SetBottomLeftRadius(v);
        let _ = c.SetBottomRightRadius(v);
    }

    /// 校验主窗口及伴生玻璃窗口句柄仍然有效
    pub fn is_alive(&self) -> bool {
        unsafe {
            IsWindow(Some(self.hwnd)).as_bool()
                && self.under().is_none_or(|u| IsWindow(Some(u)).as_bool())
        }
    }

    /// 多块互相分离的玻璃：底层透明，每块是一个带圆角裁剪的子图层
    pub fn glass_cards(&self, v: &[(R, f32)], op: f32) {
        #[cfg(feature = "shot")]
        { *self.kin.borrow_mut() = v.to_vec(); self.last.set((R::default(), 0.0, op)); }
        if let Some(a) = &self.acrylic { return self.frost(a, v, op); }
        let Some(gl) = &self.glass else { return };
        let s = self.scale;
        let clip = |k: &RectangleClip, r: R, rad: f32| -> Result<()> {
            k.SetLeft(r.x * s)?;
            k.SetTop(r.y * s)?;
            k.SetRight((r.x + r.w) * s)?;
            k.SetBottom((r.y + r.h) * s)?;
            let q = Vector2 { X: rad * s, Y: rad * s };
            k.SetTopLeftRadius(q)?;
            k.SetTopRightRadius(q)?;
            k.SetBottomLeftRadius(q)?;
            k.SetBottomRightRadius(q)
        };
        let set = || -> Result<()> {
            gl.visual.SetBrush(None)?;
            clip(&gl.clip, R::new(0.0, 0.0, self.w as f32 / s, self.h as f32 / s), 0.0)?;
            let kids = gl.visual.Children()?;
            let mut c = gl.cards.borrow_mut();
            while c.len() > v.len() { if let Some(x) = c.pop() { kids.Remove(&x.0)?; } }
            while c.len() < v.len() {
                let m = gl.visual.Compositor()?;
                let (x, k) = (m.CreateSpriteVisual()?, m.CreateRectangleClip()?);
                x.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
                x.SetBrush(&gl.brush)?;
                x.SetClip(&k)?;
                kids.InsertAtTop(&x)?;
                c.push((x, k));
            }
            for ((x, k), (r, rad)) in c.iter().zip(v) { x.SetOpacity(op)?; clip(k, *r, *rad)?; }
            Ok(())
        };
        if let Err(e) = set() { crate::config::log(&format!("卡片玻璃: {e}")); }
        // 每张卡片各有自己的强度，外层只管动画
        self.base.set(1.0);
        self.dim(gl);
    }
    fn dim(&self, gl: &Glass) {
        let op = self.base.get() * self.fx.get().0;
        if gl.opacity.replace(op) != op { let _ = gl.visual.SetOpacity(op); }
    }
    /// 现在实际所在的位置
    fn pos(&self) -> POINT { let (_, dx, dy) = self.fx.get(); POINT { x: self.x + dx, y: self.y + dy } }
    fn blend(&self, alpha: u8) -> BLENDFUNCTION { BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (alpha as f32 * self.fx.get().0).round() as u8, AlphaFormat: AC_SRC_ALPHA as u8 } }
    /// 直接上屏的窗口：位置、大小和不透明度跟上；不是这种窗口返回假
    fn follow_swap(&self, alpha: u8) -> bool {
        let mut s = self.swap.borrow_mut();
        let Some(s) = s.as_mut() else { return false };
        s.alpha(alpha as f32 / 255.0 * self.fx.get().0);
        let (at, mut r) = (self.pos(), RECT::default());
        unsafe {
            if GetWindowRect(self.hwnd, &mut r).is_err() || (r.left, r.top, r.right - r.left, r.bottom - r.top) != (at.x, at.y, self.w, self.h) {
                let _ = SetWindowPos(self.hwnd, None, at.x, at.y, self.w, self.h, SWP_NOACTIVATE | SWP_NOZORDER);
            }
        }
        true
    }
    /// 动画的一帧：整个表面（连同玻璃）变淡、挪开一点，内容不重画
    pub fn pose(&self, a: f32, dx: i32, dy: i32) {
        let was = self.fx.replace((a, dx, dy));
        if was == (a, dx, dy) || self.w <= 0 || self.h <= 0 { return; }
        let at = self.pos();
        unsafe {
            if (was.1, was.2) != (dx, dy) {
                self.place_under(at.x, at.y, self.w, self.h);
            }
            if let Some(g) = &self.glass { self.dim(g); }
            if let Some(g) = &self.acrylic { g.fade(self.base.get() * a); }
            if self.follow_swap(255) { return; }
            // 像素没变，只报一个点，免得每帧把整张图再交一遍
            let (b, size, from, dirty) = (self.blend(255), SIZE { cx: self.w, cy: self.h }, POINT::default(), RECT { left: 0, top: 0, right: 1, bottom: 1 });
            let u = UPDATELAYEREDWINDOWINFO { cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32, pptDst: &at, psize: &size, hdcSrc: self.dc, pptSrc: &from, pblend: &b, dwFlags: ULW_ALPHA, prcDirty: &dirty, ..Default::default() };
            #[cfg(feature = "shot")] let lap = std::time::Instant::now();
            let _ = UpdateLayeredWindowIndirect(self.hwnd, &u);
            #[cfg(feature = "shot")] crate::shot::lap(5, lap);
        }
    }
    /// 窗口马上要销毁：把画面和玻璃移到一个鼠标穿透、不抢焦点的新窗口上，自己只剩空壳
    pub fn ghost(&mut self) -> Option<Surface> {
        let direct = self.swap.borrow().is_some();
        if self.w <= 0 || self.h <= 0 || !direct && self.bmp.is_invalid() { return None; }
        unsafe {
            // 要带分层标记，鼠标才能穿过去点到别的程序
            if self.band == Band::Desktop || !crate::zorder::safe_anchor(self.hwnd, self.band == Band::Top) { return None; }
            let ex = if direct { WS_EX_NOREDIRECTIONBITMAP } else { WINDOW_EX_STYLE(0) } | WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
            let hwnd = self.band.window(GetModuleHandleW(None).ok()?.into(), crate::GLASS_CLASS, w!("DeskGlaze"), ex).ok()?;
            let on: i32 = 1;
            for k in [DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_EXCLUDED_FROM_PEEK] { let _ = DwmSetWindowAttribute(hwnd, k, &on as *const _ as _, 4); }
            if direct { let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA); }
            let mut swap = self.swap.take();
            if swap.as_mut().is_some_and(|s| s.onto(hwnd).is_err()) { let _ = DestroyWindow(hwnd); return None; }
            let g = Surface {
                hwnd, swap: RefCell::new(swap), dc: std::mem::take(&mut self.dc), bmp: std::mem::take(&mut self.bmp), x: self.x, y: self.y, w: self.w, h: self.h, scale: self.scale,
                glass: self.glass.take(), acrylic: self.acrylic.take(), band: self.band,
                #[cfg(feature = "shot")] last: Default::default(), #[cfg(feature = "shot")] kin: Default::default(),
                shown: std::cell::Cell::new(true), fx: self.fx.clone(), base: self.base.clone(),
            };
            if let Some(back) = g.under() { set_companion(back, Some(hwnd)); }
            if !g.follow_swap(255) { let _ = UpdateLayeredWindow(hwnd, None, Some(&g.pos()), Some(&SIZE { cx: g.w, cy: g.h }), Some(g.dc), Some(&POINT::default()), COLORREF(0), Some(&g.blend(255)), ULW_ALPHA); }
            #[cfg(feature = "shot")]
            if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return Some(g); }
            // 紧贴在原窗口下面出现，设置窗口的玻璃也留在普通层。
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            SetWindowPos(hwnd, Some(self.hwnd), 0, 0, 0, 0, f | SWP_SHOWWINDOW).ok()?;
            if on_top(hwnd) != (self.band == Band::Top) { return None; }
            if !g.pair() { return None; }
            Some(g)
        }
    }

    pub fn draw(&self, g: &Gfx, f: impl FnOnce(&Gfx)) {
        self.draw_a(g, 255, f)
    }

    pub fn draw_a(&self, g: &Gfx, alpha: u8, f: impl FnOnce(&Gfx)) { self.draw_in(g, alpha, None, f) }
    /// part 有值时只重画这一块，其余留着上一帧的；窗口软件绘制，耗时与面积成正比
    pub fn draw_in(&self, g: &Gfx, alpha: u8, part: Option<R>, f: impl FnOnce(&Gfx)) { self.draw_then(g, alpha, part, f, |_, _, _| {}) }
    /// 与 draw_in 相同，但返回是否成功完成绘制与屏幕提交
    pub fn try_draw_in(&self, g: &Gfx, alpha: u8, part: Option<R>, f: impl FnOnce(&Gfx)) -> bool { self.draw_then_ex(g, alpha, part, true, f, |_, _, _| {}) }
    /// 绘制离屏内容并更新位图，但不主动显示窗口（供亮屏前二次确认使用）；返回是否全部成功提交
    pub fn draw_hidden(&self, g: &Gfx, alpha: u8, f: impl FnOnce(&Gfx)) -> bool { self.draw_then_ex(g, alpha, None, false, f, |_, _, _| {}) }
    /// f 画完、交给系统之前，由 then 再直接改一遍像素；f 返回的东西转交给 then，见 bits
    pub fn draw_then<T>(&self, g: &Gfx, alpha: u8, part: Option<R>, f: impl FnOnce(&Gfx) -> T, then: impl FnOnce(T, &mut [u8], (i32, i32))) {
        let _ = self.draw_then_ex(g, alpha, part, true, f, then);
    }
    /// 返回给定脏矩形经过像素网格对齐后的实际清除范围（逻辑坐标）
    pub fn aligned_part(&self, part: R) -> Option<R> {
        align_dirty_rect(part, self.w, self.h, self.scale)
    }
    fn draw_then_ex<T>(&self, g: &Gfx, alpha: u8, part: Option<R>, reveal: bool, f: impl FnOnce(&Gfx) -> T, then: impl FnOnce(T, &mut [u8], (i32, i32))) -> bool {
        if self.w <= 0 || self.h <= 0 { return false; }
        unsafe {
            // 对齐到整像素，边上才不会留下半透明的缝
            let s = self.scale;
            let all = RECT { left: 0, top: 0, right: self.w, bottom: self.h };
            // 直接上屏的窗口手里没有上一帧（刚建好、换了大小或显卡）：整个画
            let part = part.filter(|_| self.swap.borrow().as_ref().is_none_or(|s| g.gpu.as_ref().is_some_and(|u| s.ready(&u.dev, self.w, self.h))));
            // 局部重画对齐到像素边界，直接上屏时原地裁剪，其他窗口只读回这一块。
            let (px, part) = match part {
                Some(r) => {
                    let Some((px, aligned)) = align_part_rect(r, self.w, self.h, s) else { return false };
                    (px, Some(aligned))
                }
                None => {
                    let px = RECT { left: grid(all.left, s), top: grid(all.top, s), ..all };
                    if px.left >= px.right || px.top >= px.bottom { return false; }
                    (px, None)
                }
            };
            #[cfg(feature = "shot")] let lap = std::time::Instant::now();
            let (pw, ph) = ((px.right - px.left) as u32, (px.bottom - px.top) as u32);
            // 直接上屏已有完整画面，在原处裁剪重画。分层窗口才借公共画布，从左上角读回。
            let pad = if let Some(u) = &g.gpu {
                if let Some(s) = self.swap.borrow_mut().as_mut() {
                    if let Err(e) = s.bind(&u.dev, &u.dc, self.w, self.h) { g.lost(&e); return false; }
                    None
                } else {
                    let Ok(p) = u.pad(pw, ph) else { return false };
                    u.dc.SetTarget(&p.bmp);
                    Some(p)
                }
            } else {
                let Some(d) = &g.soft else { return false };
                if d.BindDC(self.dc, &px).is_err() { return false; }
                None
            };
            g.rt.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            g.rt.BeginDraw();
            let (dx, dy) = if g.gpu.is_some() && pad.is_none() { (0.0, 0.0) } else { (-px.left as f32 / s, -px.top as f32 / s) };
            g.rt.SetTransform(&Matrix3x2 { M11: 1.0, M12: 0.0, M21: 0.0, M22: 1.0, M31: dx, M32: dy });
            // 显卡上的画布比窗口大，整窗重画时也要圈住
            let ring = part.or(g.gpu.is_some().then(|| R::new(0.0, 0.0, self.w as f32 / s, self.h as f32 / s)));
            if ring.is_some() { g.clip(ring); }
            g.rt.Clear(Some(&rgba(0, 0.0)));
            #[cfg(feature = "shot")] let lap = { g.flush(); crate::shot::lap(7, lap) };
            g.flat.set(self.lifted());
            let t = f(g);
            g.flat.set(false);
            if ring.is_some() { g.clip(None); }
            #[cfg(feature = "shot")] let lap = { g.flush(); crate::shot::lap(1, lap) };
            let done = g.rt.EndDraw(None, None);
            if let Some(u) = &g.gpu {
                u.dc.SetTarget(None);
                if let Err(e) = &done { g.lost(e); return false; }
                let Some(p) = pad else {
                    let r = self.swap.borrow().as_ref().ok_or_else(windows::core::Error::empty).and_then(|s| s.present(&u.ctx));
                    if let Err(e) = &r { g.lost(e); return false; }
                    self.follow_swap(alpha);
                    if let Some(a) = self.acrylic.as_ref().filter(|a| a.lifted.get()) { a.clear(); }
                    #[cfg(feature = "shot")] { crate::shot::lap(3, lap); crate::shot::count(4); }
                    if reveal && !self.shown.get() { self.show(true); }
                    return true;
                };
                // 读回这一块，写进窗口的位图
                let back = match u.back(pw, ph) { Ok(b) => b, Err(e) => { g.lost(&e); return false; } };
                u.ctx.CopySubresourceRegion(&back, 0, 0, 0, 0, &p.tex, 0, Some(&D3D11_BOX { left: 0, top: 0, front: 0, right: pw, bottom: ph, back: 1 }));
                let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                if let Err(e) = u.ctx.Map(&back, 0, D3D11_MAP_READ, 0, Some(&mut m)) { g.lost(&e); return false; }
                let (x0, y0, w, n) = (px.left as usize, px.top as usize, self.w as usize, pw as usize * 4);
                let ok = self.bits(|to, _| for y in 0..ph as usize { to[((y0 + y) * w + x0) * 4..][..n].copy_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), n)); });
                u.ctx.Unmap(&back, 0);
                if !ok { return false; }
            } else if let Err(e) = &done {
                g.lost(e);
                return false;
            }
            #[cfg(feature = "shot")] let lap = crate::shot::lap(8, lap);
            if !self.bits(|px, size| then(t, px, size)) { return false; }
            #[cfg(feature = "shot")] let lap = crate::shot::lap(2, lap);
            // 也只把这一块交给系统
            let (b, at, size, from) = (self.blend(alpha), self.pos(), SIZE { cx: self.w, cy: self.h }, POINT::default());
            let u = UPDATELAYEREDWINDOWINFO { cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32, pptDst: &at, psize: &size, hdcSrc: self.dc, pptSrc: &from, pblend: &b, dwFlags: ULW_ALPHA, prcDirty: if part.is_some() { &px } else { std::ptr::null() }, ..Default::default() };
            if !UpdateLayeredWindowIndirect(self.hwnd, &u).as_bool() { return false; }
            if let Some(a) = self.acrylic.as_ref().filter(|a| a.lifted.get()) { a.clear(); }
            #[cfg(feature = "shot")] { crate::shot::lap(3, lap); crate::shot::count(4); }
        }
        if reveal && !self.shown.get() { self.show(true); }
        true
    }

    /// 直接读写像素（预乘 BGRA）和窗口的宽高；没有位图，或者换大小时新的没建成、手里还是旧的，返回假
    fn bits(&self, f: impl FnOnce(&mut [u8], (i32, i32))) -> bool {
        let mut bm = BITMAP::default();
        unsafe {
            if self.w <= 0 || self.h <= 0 || GetObjectW(self.bmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 || bm.bmBits.is_null() || (bm.bmWidth, bm.bmHeight) != (self.w, self.h) { return false; }
            let _ = GdiFlush();
            f(std::slice::from_raw_parts_mut(bm.bmBits as *mut u8, (self.w * self.h * 4) as usize), (self.w, self.h));
        }
        true
    }
    /// 只改一小块（物理像素），其余留着上一帧的，也只把这一块交给系统
    pub fn patch(&self, r: RECT, f: impl FnOnce(&mut [u8], (i32, i32))) {
        let r = RECT { left: r.left.max(0), top: r.top.max(0), right: r.right.min(self.w), bottom: r.bottom.min(self.h) };
        if r.left >= r.right || r.top >= r.bottom || !self.bits(f) { return; }
        let b = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let (size, from) = (SIZE { cx: self.w, cy: self.h }, POINT::default());
        let u = UPDATELAYEREDWINDOWINFO { cbSize: size_of::<UPDATELAYEREDWINDOWINFO>() as u32, psize: &size, hdcSrc: self.dc, pptSrc: &from, pblend: &b, dwFlags: ULW_ALPHA, prcDirty: &r, ..Default::default() };
        unsafe { let _ = UpdateLayeredWindowIndirect(self.hwnd, &u); }
    }

    /// 很小又每帧都变的图层：直接写像素（预乘 BGRA），不经过显卡再读回来，快几十倍
    pub fn poke(&self, f: impl FnOnce(&mut [u8], i32, i32)) {
        if self.upload_pixels(f) && !self.shown.get() { self.show(true); }
    }
    fn upload_pixels(&self, f: impl FnOnce(&mut [u8], i32, i32)) -> bool {
        if !self.bits(|px, (w, h)| { px.fill(0); f(px, w, h); }) { return false; }
        unsafe {
            let b = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
            UpdateLayeredWindow(self.hwnd, None, Some(&POINT { x: self.x, y: self.y }), Some(&SIZE { cx: self.w, cy: self.h }), Some(self.dc), Some(&POINT::default()), COLORREF(0), Some(&b), ULW_ALPHA).is_ok()
        }
    }
    /// 无玻璃的音柱先参与遮挡检查和整组定位，排好才在原位显示。后续帧只更新像素。
    pub(crate) fn poke_ordered(&self, f: impl FnOnce(&mut [u8], i32, i32), order: impl FnOnce() -> bool) -> bool {
        debug_assert!(self.under().is_none());
        if !self.upload_pixels(f) { return false; }
        if self.shown.replace(true) { return true; }
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return true; }
        let visible = order() && self.show_content();
        self.shown.set(visible);
        visible
    }
    fn show_content(&self) -> bool {
        unsafe {
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER | SWP_SHOWWINDOW;
            SetWindowPos(self.hwnd, None, 0, 0, 0, 0, f).is_ok()
        }
    }

    pub fn show(&self, on: bool) {
        self.shown.set(on);
        #[cfg(feature = "shot")]
        if !crate::shot::SHOW.load(std::sync::atomic::Ordering::Relaxed) { return; }
        unsafe {
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            if !on {
                let bottom = self.band != Band::Top;
                let hide = f | SWP_HIDEWINDOW | if bottom { SET_WINDOW_POS_FLAGS(0) } else { SWP_NOZORDER };
                for h in self.under().into_iter().chain([self.hwnd]) {
                    let _ = SetWindowPos(h, bottom.then_some(HWND_BOTTOM), 0, 0, 0, 0, hide);
                }
                return;
            }
            // 内容先在原层级显示，玻璃在同一次定位中紧跟内容并显示，首帧就不会采到面板本身。
            self.show_content();
            if let Some(g) = self.under() {
                let _ = SetWindowPos(g, Some(self.hwnd), 0, 0, 0, 0, f | SWP_SHOWWINDOW);
            }
            if self.band == Band::Normal {
                self.raise();
            } else if self.band == Band::Desktop {
                self.pair();
                self.follow();
            } else if !self.raise_unless_transient() && on_top(self.hwnd) {
                self.pair();
            }
        }
    }

    /// 自检用：存为带透明度的 BMP，玻璃参数写在旁边的 txt，由脚本合成到壁纸上
    #[cfg(feature = "shot")]
    pub fn save(&self, path: &std::path::Path) {
        if let Some(s) = self.swap.borrow().as_ref() { self.bits(|px, _| s.read(px)); }
        let mut bm = BITMAP::default();
        let n = (self.w * self.h * 4) as usize;
        let px = unsafe {
            if GetObjectW(self.bmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 || bm.bmBits.is_null() { return; }
            std::slice::from_raw_parts(bm.bmBits as *const u8, n)
        };
        let mut o = Vec::with_capacity(n + 54);
        o.extend_from_slice(b"BM");
        for v in [n as u32 + 54, 0, 54, 40, self.w as u32, -self.h as u32, 1 | 32 << 16, 0, n as u32, 0, 0, 0, 0] { o.extend_from_slice(&v.to_le_bytes()); }
        for (i, p) in px.chunks_exact(4).enumerate() {
            let _ = i;
            o.extend_from_slice(p);
        }
        let _ = std::fs::write(path, o);
        let (r, rad, op) = self.last.get();
        let s = self.scale;
        let _ = std::fs::write(path.with_extension("txt"), format!("{} {} {} {} {} {} {} {} {}", self.x, self.y, r.x * s, r.y * s, r.w * s, r.h * s, rad * s, op, self.shown.get() as u8) + &self.kin.borrow().iter().map(|(r, k)| format!("\n{} {} {} {} {}", r.x * s, r.y * s, r.w * s, r.h * s, k * s)).collect::<String>());
    }

    /// 自检用：本窗口所在区域的屏幕像素，只在内存里比较
    #[cfg(feature = "shot")]
    pub fn peek(&self) -> Vec<u8> { Self::peek_at((self.x, self.y, self.w, self.h)) }
    #[cfg(feature = "shot")]
    pub fn peek_at((x, y, w, h): (i32, i32, i32, i32)) -> Vec<u8> {
        unsafe {
            let (sd, md) = (GetDC(None), CreateCompatibleDC(None));
            let b = CreateCompatibleBitmap(sd, w, h);
            let old = SelectObject(md, b.into());
            let _ = BitBlt(md, 0, 0, w, h, Some(sd), x, y, SRCCOPY | CAPTUREBLT);
            SelectObject(md, old);
            let v = dib_bits(b).map(|x| x.2.to_vec()).unwrap_or_default();
            let _ = DeleteObject(b.into());
            let _ = DeleteDC(md);
            ReleaseDC(None, sd);
            v
        }
    }

    /// 自检用：截取屏幕上本窗口所在的区域
    #[cfg(feature = "shot")]
    pub fn save_screen(&self, path: &std::path::Path) {
        unsafe {
            let (sd, md) = (GetDC(None), CreateCompatibleDC(None));
            let b = CreateCompatibleBitmap(sd, self.w, self.h);
            let old = SelectObject(md, b.into());
            let _ = BitBlt(md, 0, 0, self.w, self.h, Some(sd), self.x, self.y, SRCCOPY | CAPTUREBLT);
            SelectObject(md, old);
            if let Some((w, h, px)) = dib_any(b, 8192) {
                let mut o = b"BM".to_vec();
                for v in [px.len() as u32 + 54, 0, 54, 40, w as u32, -h as u32, 1 | 32 << 16, 0, px.len() as u32, 0, 0, 0, 0] { o.extend_from_slice(&v.to_le_bytes()); }
                o.extend_from_slice(&px);
                let _ = std::fs::write(path, o);
            }
            let _ = DeleteObject(b.into());
            let _ = DeleteDC(md);
            ReleaseDC(None, sd);
        }
    }

    /// 供 DWM 缩略图使用的窗口（在内容之下）
    pub fn to_logical(&self, x: i32, y: i32) -> (f32, f32) { (x as f32 / self.scale, y as f32 / self.scale) }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(back) = self.under() { set_companion(back, None); }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if let Some(g) = &self.glass { let _ = DestroyWindow(g.hwnd); }
            let _ = DeleteDC(self.dc);
            if !self.bmp.is_invalid() { let _ = DeleteObject(self.bmp.into()); }
        }
    }
}

// ---------- 图标 → 预乘 BGRA 像素 ----------

pub unsafe fn dib_bits(hb: HBITMAP) -> Option<(i32, i32, Vec<u8>)> { dib_any(hb, 1024) }
pub unsafe fn dib_any(hb: HBITMAP, max: i32) -> Option<(i32, i32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    if GetObjectW(hb.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as _)) == 0 { return None; }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if w <= 0 || h <= 0 || w > max || h > max { return None; }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
        ..Default::default()
    };
    let mut v = vec![0u8; (w * h * 4) as usize];
    let dc = GetDC(None);
    let n = GetDIBits(dc, hb, 0, h as u32, Some(v.as_mut_ptr() as _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (n > 0).then_some((w, h, v))
}

/// 预乘 alpha（BGRA）
fn premultiply(v: &mut [u8]) {
    for p in v.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] { *c = (*c as u32 * a / 255) as u8; }
    }
}
fn premultiply_if_straight(v: &mut [u8]) {
    if v.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]) {
        premultiply(v);
    }
}

/// Shell 图标位图（部分来源为非预乘 BGRA，按需预乘）转为正方形像素
pub fn hbitmap_pixels(hb: HBITMAP) -> Option<(u32, Vec<u8>)> {
    let (w, h, mut v) = unsafe { dib_bits(hb) }?;
    premultiply_if_straight(&mut v);
    Some(square(w, h, v))
}

pub fn square(w: i32, h: i32, v: Vec<u8>) -> (u32, Vec<u8>) {
    if w == h { return (w as u32, v); }
    let n = w.max(h);
    let mut o = vec![0u8; (n * n * 4) as usize];
    let (dx, dy) = ((n - w) / 2, (n - h) / 2);
    for y in 0..h {
        let s = (y * w * 4) as usize;
        let d = (((y + dy) * n + dx) * 4) as usize;
        o[d..d + (w * 4) as usize].copy_from_slice(&v[s..s + (w * 4) as usize]);
    }
    (n as u32, o)
}

pub fn hicon_pixels(hi: HICON) -> Option<(u32, Vec<u8>)> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(hi, &mut ii).ok()?;
        let r = (|| {
            let (w, h, mut v) = dib_bits(ii.hbmColor)?;
            let opaque = v.chunks_exact(4).all(|p| p[3] == 0);
            if opaque {
                // 老图标没有 alpha，用掩码生成
                let m = dib_bits(ii.hbmMask).map(|m| m.2);
                for (i, p) in v.chunks_exact_mut(4).enumerate() {
                    let on = m.as_ref().is_none_or(|m| m.get(i * 4).copied().unwrap_or(0) == 0);
                    if on { p[3] = 255 } else { p.fill(0) }
                }
            } else {
                premultiply(&mut v);
            }
            Some(square(w, h, v))
        })();
        let _ = DeleteObject(ii.hbmColor.into());
        let _ = DeleteObject(ii.hbmMask.into());
        r
    }
}

/// 把边长 size 的方图缩放成边长 n，叠到 (x, y)；两边都是预乘的 BGRA，(w, h) 是 px 的宽高。
/// 给动画用：不必每帧新建位图、再画一遍它下面的东西
pub fn lay(px: &mut [u8], (w, h): (i32, i32), (x, y, n): (i32, i32, i32), size: u32, src: &[u8]) {
    let (n0, k) = (size as usize, size as f32 / n.max(1) as f32);
    if n <= 0 || n0 == 0 || src.len() < n0 * n0 * 4 { return; }
    // 每个目标像素从第几个源像素取起、各占多少：放大时按远近混合相邻两个，缩小时盖到的都算上
    let wide = k.max(1.0);
    let taps: Vec<(usize, Vec<f32>)> = (0..n).map(|i| {
        let c = (i as f32 + 0.5) * k - 0.5;
        let (a, b) = ((c - wide).ceil().max(0.0) as usize, ((c + wide).floor() as usize).min(n0 - 1));
        let v: Vec<f32> = (a..=b).map(|j| (1.0 - (j as f32 - c).abs() / wide).max(0.0)).collect();
        let sum = v.iter().sum::<f32>().max(1e-6);
        (a, v.iter().map(|t| t / sum).collect())
    }).collect();
    // 先横着缩放每一行，再竖着合成
    let rows: Vec<[f32; 4]> = (0..n0).flat_map(|j| taps.iter().map(move |(a, v)| std::array::from_fn(|c| v.iter().enumerate().map(|(i, t)| src[(j * n0 + a + i) * 4 + c] as f32 * t).sum()))).collect();
    for (j, (a, v)) in taps.iter().enumerate().filter(|(j, _)| (0..h).contains(&(y + *j as i32))) {
        for i in (0..n).filter(|i| (0..w).contains(&(x + i))) {
            let c: [f32; 4] = std::array::from_fn(|c| v.iter().enumerate().map(|(k, t)| rows[(a + k) * n as usize + i as usize][c] * t).sum());
            let p = &mut px[(((y + j as i32) * w + x + i) * 4) as usize..][..4];
            for (p, q) in p.iter_mut().zip(c) { *p = (q + *p as f32 * (1.0 - c[3] / 255.0) + 0.5).min(255.0) as u8; }
        }
    }
}

#[allow(dead_code)]
pub fn h(s: &str) -> HSTRING { HSTRING::from(s) }

/// 区分「正常到顶（无前驱）」与「Win32 查询失败（如桌面窗口正在重建或句柄失效）」
pub(crate) unsafe fn prev_window_checked(h: HWND) -> Result<Option<HWND>> {
    SetLastError(WIN32_ERROR(0));
    match GetWindow(h, GW_HWNDPREV) {
        Ok(p) if !p.0.is_null() => Ok(Some(p)),
        Ok(_) => Ok(None),
        Err(e) if e.code().0 == 0 => Ok(None),
        Err(e) => Err(e),
    }
}

/// 根据桌面窗口 `d` 的前驱查询结果决定桌面层插件的插入位置：
/// - 查询成功且前驱非置顶：插在该前驱之后
/// - 查询成功且前驱置顶，或确认正常到顶：允许放到普通层 `HWND_TOP`
/// - 查询异常：保持原处，下次重查
fn follow_after(prev: Result<Option<HWND>>, is_top: impl Fn(HWND) -> bool) -> Option<HWND> {
    match prev {
        Ok(Some(p)) if !is_top(p) => Some(p),
        Ok(Some(_)) | Ok(None) => Some(HWND_TOP),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 上游实窗测试在同一个句柄上切换到普通层。生产窗口的 Band 仍在创建时确定。
    impl Surface {
        fn normal(&mut self) {
            self.band = Band::Normal;
            assert!(self.raise_checked());
            assert!(!on_top(self.hwnd));
        }
    }
    /// 单独运行，区分画布扩容、首次 Present、销毁交换链和驱动设备的成本。
    /// cargo test gpu_panel_lifetime -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "需要硬件显卡和窗口站，创建隐藏窗口"]
    fn gpu_panel_lifetime() {
        let _lock = crate::fx::z_test_lock();
        use windows::Win32::System::{ProcessStatus::*, Threading::*};
        unsafe {
            let sample = |phase: &str| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
                let mut n = 0;
                GetProcessMemoryInfo(GetCurrentProcess(), &mut m as *mut _ as _, size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32).unwrap();
                GetProcessHandleCount(GetCurrentProcess(), &mut n).unwrap();
                println!("{phase} handles={n} private={:.2} MiB", m.PrivateUsage as f64 / 1048576.0);
            };
            let g = Gfx::new(RENDER_GPU).unwrap();
            assert_eq!(g.kind, RENDER_GPU);
            let u = g.gpu.as_ref().unwrap();
            drop(u.pad(2560, 64).unwrap());
            sample("bar");
            let (w, h) = (1600, 1100);
            for i in 1..=10 {
                let mut s = Surface::swift(&g, w!("STATIC"), true, 1.25).unwrap();
                assert!(s.direct());
                s.place(0, 0, w, h);
                if i == 1 { sample("composition"); }
                let full = R::new(0.0, 0.0, 1280.0, 880.0);
                assert!(s.draw_hidden(&g, 255, |g| g.fill(full, 0.0, rgba(0xff0000, 1.0))));
                if i == 1 { sample("present"); }
                let patch = R::new(40.0, 80.0, 20.0, 40.0);
                assert!(s.draw_then_ex(&g, 255, Some(patch), false, |g| g.fill(full, 0.0, rgba(0x00ff00, 1.0)), |_, _, _| {}));
                if i == 10 {
                    let mut pixels = vec![0; (w*h*4) as usize];
                    s.swap.borrow().as_ref().unwrap().read(&mut pixels);
                    let at = |x: i32, y: i32| &pixels[((y*w+x)*4) as usize..][..4];
                    assert_eq!(at(51,101), [0,255,0,255]);
                    assert_eq!(at(49,101), [0,0,255,255]);
                    assert_eq!(at(74,150), [0,0,255,255]);
                    // 改大小后的第一帧即使只请求了局部重画，也必须把新纹理填满。
                    s.place(0, 0, 800, 550);
                    assert!(s.draw_then_ex(&g, 255, Some(patch), false, |g| g.fill(full, 0.0, rgba(0x0000ff, 1.0)), |_, _, _| {}));
                    let mut resized = vec![0; 800*550*4];
                    s.swap.borrow().as_ref().unwrap().read(&mut resized);
                    assert_eq!(resized[resized.len()-4..], [255,0,0,255]);
                }
                drop(s);
                u.ctx.Flush();
                if matches!(i, 1 | 2 | 5 | 10) { sample(&format!("closed-{i}")); }
            }
            assert_eq!(u.room.get().at, (2560, 256), "直接上屏不能撑大公共画布");
            u.slim();
            drop(u.pad(2560, 64).unwrap());
            u.slim();
            relax(&u.dev);
            sample("slim");
            drop(g);
            sample("device-dropped");
        }
    }
    #[test]
    fn canvas_slims_to_recent_size() {
        let mut r = Room::default();
        // 先宽后高：各取最大，取整到 256
        assert!(r.need(3840, 100) && r.at == (3840, 256));
        assert!(r.need(400, 2160) && r.at == (3840, 2304));
        assert!(!r.need(3840, 2160));
        // 这一阵还在用：留着，也不重建
        assert_eq!(r.slim(), Slim::Keep);
        // 每一帧都用到这么大时，怎么看都不缩
        for _ in 0..5 { assert!(!r.need(3000, 2100)); assert_eq!(r.slim(), Slim::Keep); }
        // 之后只画小的：缩到近期用到的大小，下次就按它建，不用一点点涨
        assert!(!r.need(1200, 60) && !r.need(420, 700));
        assert_eq!((r.slim(), r.at), (Slim::Drop, (1280, 768)));
        assert!(!r.need(1200, 700));
        assert_eq!(r.slim(), Slim::Small);
        // 又要大的照样换大
        assert!(r.need(2560, 1600) && r.at == (2560, 1792));
        // 一次都没用到：全放掉
        assert_eq!((r.slim(), r.slim(), r.at), (Slim::Keep, Slim::Drop, (0, 0)));
    }
    /// 用处理器模拟的显卡，不碰桌面
    #[test]
    fn canvas_builds_readback_on_demand() {
        unsafe {
            let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).unwrap();
            let u = Gpu::new(&d2d, true).unwrap();
            drop(u.pad(2000, 1200).unwrap());
            assert!(u.grew.take() && u.back.borrow().is_none());
            let size = |t: &ID3D11Texture2D| { let mut d = D3D11_TEXTURE2D_DESC::default(); t.GetDesc(&mut d); (d.Width, d.Height) };
            // 读回的只有实际读的那么大
            assert_eq!((size(&u.back(300, 200).unwrap()), size(&u.pad(300, 200).unwrap().tex)), ((512, 256), (2048, 1280)));
            assert!(u.slim());
            drop(u.pad(300, 200).unwrap());
            assert!(!u.slim() && u.pad.borrow().is_none() && u.back.borrow().is_some());
            assert_eq!(size(&u.pad(100, 100).unwrap().tex), (512, 256));
        }
    }
    #[test]
    fn shadow_default_is_straight_down() {
        // 默认值必须和加这两个选项之前一模一样
        let o = crate::config::Opts::default();
        assert_eq!(cast(o.shadow_dist, o.shadow_angle), (0.0, 1.0));
        assert_eq!((cast(2.0, 0.0), cast(1.0, 180.0), cast(1.0, 270.0), cast(0.0, 45.0)), ((2.0, 0.0), (-1.0, 0.0), (0.0, -1.0), (0.0, 0.0)));
        assert_eq!((lean((0.0, 1.0), 0.0), lean((0.0, 1.0), 1.0), lean((0.3, 0.0), 1.0)), ((0.0, 1.0, 0.0), (0.0, 1.0, 0.0), (0.3, 0.0, 0.0)));
        assert_eq!((lean((3.0, 0.0), 0.0), lean((3.0, 0.0), 1.0)), ((1.0, 0.0, 2.0), (3.0, 0.0, 2.0)));
        assert_eq!(o.lens_power, 1.0);
        assert!(!o.desk_ink && !o.isle_multi && !o.dock_tray);
    }

    fn scan<T: Copy>(windows: impl Iterator<Item = T>, relevant: impl Fn(T) -> bool, temporary: impl Fn(T) -> bool) -> Coverage {
        scan_above(windows.map(Ok), |h| relevant(h).then(RECT::default), temporary, |_, _| true)
    }

    #[test]
    fn interrupted_walk_vetoes_even_an_already_covered_target() {
        let walk = |code| {
            let end = Err(windows::core::Error::from_hresult(code));
            scan_above([Ok(1), end].into_iter(), |_| Some(RECT::default()), |_| false, |_, _| true)
        };
        assert_eq!(walk(S_OK), Coverage::Covered);
        assert_eq!(walk(ERROR_INVALID_WINDOW_HANDLE.to_hresult()), Coverage::SkipRaise);
    }

    #[test]
    fn only_selected_windows_count_but_any_transient_vetoes() {
        let check = |source, menu| scan_above([Ok(1), Ok(2)].into_iter(), |_| Some(RECT::default()),
            |h| h == menu, |h, _| h == source);
        assert_eq!(check(3, 0), Coverage::Clear);
        assert_eq!(check(1, 0), Coverage::Covered);
        assert_eq!(check(1, 2), Coverage::SkipRaise);
    }

    #[test]
    fn remote_overlay_and_adjacent_windows_do_not_block_sensor() {
        let screen = RECT { left: -1920, top: -80, right: 0, bottom: 1000 };
        let edge = RECT { left: -1200, top: 992, right: -720, bottom: 1000 };
        assert!(!intercepts(edge, screen, WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0));
        assert!(intercepts(edge, screen, WS_EX_TOPMOST.0));
        assert!(!intercepts(edge, RECT { bottom: 992, ..screen }, 0));
        assert!(!intercepts(edge, RECT { left: -720, ..screen }, 0));
        assert!(intercepts(edge, RECT { bottom: 993, ..screen }, 0));
    }

    #[test]
    fn unrelated_windows_do_not_use_the_coverage_budget() {
        assert_eq!(scan(0..200, |_| false, |_| unreachable!()), Coverage::Clear);
        assert_eq!(scan(0..200, |i| i == 150, |_| false), Coverage::Covered);
        // 第 48 个真正相交的窗口是菜单，不能在看到普通遮挡后提前提顶。
        assert_eq!(scan(0..192, |i| i % 4 == 3, |i| i == 191), Coverage::SkipRaise);
    }

    #[test]
    fn transient_priority_is_checked_per_target() {
        let left = RECT { left: -800, top: 0, right: 0, bottom: 6 };
        let right = RECT { left: 0, top: 0, right: 800, bottom: 6 };
        let toolbar = RECT { left: -100, top: 0, right: 100, bottom: 40 };
        let menu = RECT { left: 60, top: 0, right: 350, bottom: 300 };
        let above = [(toolbar, "RemoteToolbar"), (menu, "#32768")];
        let check = |area| scan(above.into_iter(), |(r, _)| intercepts(area, r, 0), |(_, class)| transient(class));
        assert_eq!(check(left), Coverage::Covered);
        assert_eq!(check(right), Coverage::SkipRaise);
        // Win+D 升起的桌面壳层不能阻断置顶栏/Dock/插件图层恢复
        assert!(crate::view::desktop_class("Progman") && crate::view::desktop_class(crate::view::WORKER_CLASS));
        assert!(!recovery_transient("Progman") && !recovery_transient(crate::view::WORKER_CLASS));
    }

    #[test]
    fn coverage_walk_is_bounded_even_if_window_order_cycles() {
        let mut raw = 0;
        let windows = std::iter::repeat(()).inspect(|_| raw += 1);
        assert_eq!(scan(windows, |_| false, |_| unreachable!()), Coverage::SkipRaise);
        assert_eq!(raw, 1024);
        let checked = std::cell::Cell::new(0);
        assert_eq!(scan(0..100, |_| true, |_| { checked.set(checked.get() + 1); false }), Coverage::SkipRaise);
        assert_eq!(checked.get(), 48);
    }

    #[test]
    fn laying() {
        // 大小一样就是原样；透明的地方不动，半透明的和底下混合
        let src = [[0u8, 0, 0, 0], [10, 20, 30, 255], [64, 0, 0, 128], [0, 0, 200, 255]].concat();
        let back = [100u8, 100, 100, 255];
        let mut px = back.repeat(4 * 3);
        lay(&mut px, (4, 3), (1, 0, 2), 2, &src);
        let at = |px: &[u8], x: usize, y: usize| <[u8; 4]>::try_from(&px[(y * 4 + x) * 4..][..4]).unwrap();
        assert_eq!((at(&px, 1, 0), at(&px, 2, 0), at(&px, 2, 1)), (back, [10, 20, 30, 255], [0, 0, 200, 255]));
        assert_eq!(at(&px, 1, 1), [114, 50, 50, 255]);
        assert_eq!((at(&px, 0, 0), at(&px, 3, 1), at(&px, 1, 2)), (back, back, back));
        // 纯色怎么缩放都还是纯色，边上不发虚，也不写到外面
        for (size, n) in [(16, 21), (32, 20), (48, 13), (7, 64), (1, 5)] {
            let mut px = vec![0u8; 80 * 80 * 4];
            lay(&mut px, (80, 80), (3, 5, n), size, &[9, 90, 200, 255].repeat((size * size) as usize));
            for (i, p) in px.chunks_exact(4).enumerate() {
                let (x, y) = (i as i32 % 80, i as i32 / 80);
                assert_eq!(p, if (3..3 + n).contains(&x) && (5..5 + n).contains(&y) { [9, 90, 200, 255] } else { [0; 4] }, "{size}→{n} ({x},{y})");
            }
        }
        // 伸出窗口的部分不画
        lay(&mut px, (4, 3), (-3, -3, 5), 2, &src);
        lay(&mut px, (4, 3), (3, 2, 9), 2, &src);
        lay(&mut px, (4, 3), (9, 9, 4), 2, &src);
        lay(&mut px, (4, 3), (0, 0, 0), 2, &src);
    }

    /// 换大小时新位图没建成，手里还是旧的：照新的大小读写就越界了
    #[test]
    fn stale_bitmap() {
        let _lock = crate::fx::z_test_lock();
        let mut s = Surface::bare(w!("STATIC"), false, 1.0).unwrap();
        let got = |s: &Surface| { let mut n = None; assert_eq!(s.bits(|px, size| n = Some((px.len(), size))), n.is_some()); n };
        assert_eq!(got(&s), None);
        s.place(0, 0, 8, 4);
        assert_eq!(got(&s), Some((8 * 4 * 4, (8, 4))));
        for wrong in [(16, 4), (8, 40), (4, 4)] {
            (s.w, s.h) = wrong;
            assert_eq!(got(&s), None, "{wrong:?}");
        }
        s.place(0, 0, 16, 40);
        assert_eq!(got(&s), Some((16 * 40 * 4, (16, 40))));
    }

    /// 在底窗第一次可见时就检查顺序，不能等 show 返回后再看，后续提顶可能已经修正了它。
    #[test]
    fn first_visible_glass_frame_is_behind_visible_content() {
        let _lock = crate::fx::z_test_lock();
        thread_local! { static FIRST: std::cell::Cell<Option<HWND>> = const { std::cell::Cell::new(None) }; }
        unsafe extern "system" fn observe(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            if m == WM_WINDOWPOSCHANGED && FIRST.get().is_none() && IsWindowVisible(h).as_bool() {
                let prev = GetWindow(h, GW_HWNDPREV).ok().filter(|p| IsWindowVisible(*p).as_bool());
                FIRST.set(Some(prev.unwrap_or_default()));
            }
            DefWindowProcW(h, m, w, l)
        }
        unsafe {
            let name = HSTRING::from(module_path!());
            let class = PCWSTR(name.as_ptr());
            let hi = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(observe), hInstance: hi, lpszClassName: class, ..Default::default() });
            for band in [Band::Top, Band::Normal, Band::Desktop] {
                let mut s = Surface::make(None, w!("Static"), false, 1.0, band, false, vivid).unwrap();
                let glass = s.test_under_class(class);
                for h in [s.hwnd, glass] {
                    SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                    SetWindowPos(h, None, -27000, -27000, 16, 16, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                }
                for _ in 0..2 {
                    FIRST.set(None);
                    s.show(true);
                    assert_eq!(FIRST.get(), Some(s.hwnd));
                    s.show(false);
                }
            }
        }
    }

    /// 在固定色块上反复打开应用面板和通知卡片，检查前景图案是否污染背景。
    #[test]
    #[ignore = "需要开着透明效果的交互桌面，短暂显示测试色块"]
    fn live_panel_backdrop_stays_stable() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class = crate::GLASS_CLASS;
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: class, ..Default::default() });
            let mut g = Gfx::new(0).unwrap();
            g.enable_glass(true);
            assert!(g.comp.is_some());
            let mut bg = Surface::bare(class, false, 1.0).unwrap();
            let (x, y) = (GetSystemMetrics(SM_CXSCREEN) * 3 / 4, GetSystemMetrics(SM_CYSCREEN) * 2 / 3);
            bg.place(x - 120, y - 100, 240, 200);
            bg.draw(&g, |g| g.fill(R::new(0., 0., 240., 200.), 0., rgba(0xB59971, 1.)));
            if !IsWindowVisible(bg.hwnd).as_bool() { bg.show(true); }
            crate::zorder::pin_for_test(bg.hwnd);
            for apps in [true, false, true, false] {
                let mut panel = Surface::panel(&g, class, 1., apps).unwrap();
                panel.place(x - 80, y - 60, 160, 120);
                assert!(panel.glass.as_ref().unwrap().brush.cast::<windows::UI::Composition::CompositionBackdropBrush>().is_ok());
                let r = R::new(0., 0., 160., 120.);
                if apps { panel.glass(Some(r), 12., 1.); } else { panel.glass_cards(&[(r, 12.)], 1.); }
                let mut samples = vec![];
                for tick in 0..50 {
                    panel.draw(&g, |g| g.fill(R::new(28., 40., 40., 40.), 8., rgba(0x00FF00, 1.)));
                    let start = std::time::Instant::now();
                    while start.elapsed().as_millis() < 90 {
                        let mut msg = MSG::default();
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    DwmFlush().unwrap();
                    if tick < 2 { continue; }
                    // 前景标记被其它窗口遮住时不采样。必须重新取得连续两秒的有效帧。
                    let mark = POINT { x: x - 35, y };
                    if WindowFromPoint(mark) != panel.hwnd {
                        samples.clear();
                        continue;
                    }
                    let dc = GetDC(None);
                    let read = |x| GetPixel(dc, x, y).0;
                    let (dot, color) = (read(mark.x), read(x - 2));
                    ReleaseDC(None, dc);
                    let next = GetWindow(panel.hwnd, GW_HWNDNEXT).ok();
                    assert_eq!(next, panel.under(), "内容和玻璃的窗口顺序错误");
                    assert_eq!(dot, 0x00FF00, "前景被遮挡 apps={apps} tick={tick} 背景={color:06x} 前景={dot:06x}");
                    assert!(!matches!(color, 0 | u32::MAX), "背景未正确呈现");
                    samples.push(color);
                    if samples.len() == 20 { break; }
                }
                assert_eq!(samples.len(), 20, "测试色块被其他窗口遮挡");
                println!("apps={apps} 首尾背景色 {:06x} {:06x}", samples[0], samples.last().unwrap());
                for shift in [0, 8, 16] {
                    let channel = |v: &u32| (v >> shift) & 255u32;
                    let values = samples.iter().map(channel);
                    assert!(values.clone().max().unwrap() - values.min().unwrap() <= 8);
                }
            }
        }
    }

    // 模拟截图后底板压住内容。只修复一次，隐藏后也不重排。
    fn check_glass_repair(s: &Surface) {
        s.show(true);
        let back = s.under().unwrap();
        assert!(!s.repair_under());
        crate::zorder::pin_for_test(back);
        assert!(s.repair_under());
        assert_eq!(unsafe { GetWindow(s.hwnd, GW_HWNDNEXT) }.unwrap(), back);
        assert!(!s.repair_under());
        s.show(false);
        assert!(!s.repair_under());
    }

    #[test]
    fn glass_follows_the_fade_window_until_it_is_dropped() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            let mut s = Surface::bare(w!("Static"), false, 1.0).unwrap();
            let back = s.test_under();
            s.place(-28500, -28500, 24, 24);
            for h in [back, s.hwnd] {
                SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                SetWindowPos(h, None, s.x, s.y, s.w, s.h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
                crate::zorder::pin_for_test(h);
            }
            s.shown.set(true);
            assert!(followed_by_companion(s.hwnd));
            let ghost = s.ghost().unwrap();
            drop(s);
            assert!(followed_by_companion(ghost.hwnd));
            drop(ghost);
            assert!(!COMPANIONS.lock().unwrap().contains_key(&(back.0 as isize)));
        }
    }

    #[test]
    fn repairs_glass_above_content_after_screenshot() {
        let _lock = crate::fx::z_test_lock();
        let mut s = Surface::bare(w!("Static"), false, 1.0).unwrap();
        unsafe {
            for h in [s.hwnd, s.test_under()] {
                SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                SetWindowPos(h, None, -27000, -27000, 16, 16, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            }
        }
        check_glass_repair(&s);
    }

    /// 要有桌面、开着透明效果，只手动运行：cargo test live_glass -- --ignored
    #[test]
    #[ignore]
    fn live_glass() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            let mut g = Gfx::new(0).unwrap();
            g.enable_glass(true);
            assert!(g.has_glass());
            // Windows 11 用合成器的玻璃，Windows 10 用亚克力，字体也跟着系统走
            println!("合成器={} 亚克力={} 正文={} 图标={}", g.comp.is_some(), g.acrylic, g.fams.0.to_string().unwrap(), g.fams.1.to_string().unwrap());
            assert_ne!(g.comp.is_some(), g.acrylic);
            assert_eq!(g.comp.is_some(), !g.old_icons);
            assert!(Acrylic::new(Band::Top).is_ok());
            {
                let mut s = Surface::new(&g, w!("STATIC"), false, 1.0).unwrap();
                s.place(-30000, -30000, 80, 40);
                check_glass_repair(&s);
            }
            // 亚克力：拖动时留在原地不动，松手后先归位再显示
            if g.acrylic {
                let mut s = Surface::new(&g, crate::GLASS_CLASS, false, 1.0).unwrap();
                let at = |s: &Surface| { let mut r = RECT::default(); GetWindowRect(s.under().unwrap(), &mut r).unwrap(); (r.left, r.top) };
                let paint = |s: &Surface| { s.glass(Some(R::new(0.0, 0.0, 60.0, 40.0)), 8.0, 1.0); s.draw_hidden(&g, 255, |_| {}); };
                let blank = |s: &Surface| s.acrylic.as_ref().unwrap().blank();
                s.place(10, 20, 60, 40);
                paint(&s);
                assert!(at(&s) == (10, 20) && !blank(&s));
                assert!(s.lift(true) && !s.lift(true));
                paint(&s);
                assert!(blank(&s));
                s.shift(200, 100);
                assert_eq!(at(&s), (10, 20));
                assert!(s.lift(false) && !s.lift(false));
                paint(&s);
                assert!(at(&s) == (200, 100) && !blank(&s));
            }
        }
    }

    #[test]
    fn shifts_layered_windows() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let hi: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            unsafe extern "system" fn p(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let class = w!("DeskGlazeShiftTest");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(p), hInstance: hi, lpszClassName: class, ..Default::default() });
            let mut s = Surface::bare(class, false, 1.0).unwrap();
            let rect = |s: &Surface| { let mut r = RECT::default(); GetWindowRect(s.hwnd, &mut r).unwrap(); (r.left, r.top, r.right - r.left, r.bottom - r.top) };
            // 还没画过、没显示时也要挪得动
            s.place(-900, -900, 30, 20);
            s.shift(-910, -905);
            assert_eq!((rect(&s).0, rect(&s).1), (-910, -905));
            s.poke(|px, _, _| px.fill(9));
            assert_eq!(rect(&s), (-910, -905, 30, 20));
            s.shift(-950, -930);
            assert_eq!(rect(&s), (-950, -930, 30, 20));
            assert_eq!(s.pixels(), Some(vec![9; 30 * 20 * 4]));
        }
    }

    #[test]
    fn text_rendering_params_and_width() {
        let g = Gfx::new(0).expect("gfx");
        assert_eq!(g.width("", 12.5, false), 0.0);
        let w_base = g.width("Google Chrome 设置", 12.5, false);
        let w_space = g.width("Google Chrome 设置 ", 12.5, false);
        assert!(w_base > 0.0);
        assert!(w_space > w_base, "尾随空格宽度应计入，保证输入框光标对齐");
        assert!(g.width("24px 大字标题", 24.0, true) > 0.0);
    }

    #[test]
    fn light_liquid_panel_and_secondary_contrast() {
        let mut g = Gfx::new(0).expect("gfx");
        g.dark = false;
        g.style = crate::config::LIQUID;
        g.alpha = 0.24;
        assert!(g.panel().1 >= 0.48 - 1e-6);
        assert!(g.fg2().a >= 0.64 - 1e-6);
        g.dark = true;
        assert!(g.panel().1 >= 0.26 - 1e-6);
    }

    #[test]
    fn premultiply_alpha() {
        // 非预乘像素（B=255 > A=64）：应被预乘
        let mut straight = [255, 128, 64, 64, 10, 20, 30, 255, 0, 0, 0, 0];
        premultiply_if_straight(&mut straight);
        assert!(straight.chunks_exact(4).all(|p| p[..3].iter().all(|c| *c <= p[3])));
        assert_eq!(&straight[..4], &[64, 32, 16, 64]);
        assert_eq!(&straight[4..], &[10, 20, 30, 255, 0, 0, 0, 0]);
        // 已预乘像素：不应二次预乘
        let mut pm = [64, 32, 16, 128, 255, 255, 255, 255];
        let orig = pm;
        premultiply_if_straight(&mut pm);
        assert_eq!(pm, orig);
    }

    #[test]
    fn desktop_repair_only_affects_covered_chrome_and_yields_to_menus() {
        let screen = RECT { left: -1920, top: 0, right: 0, bottom: 1080 };
        let main = RECT { left: 0, top: 0, right: 2880, bottom: 1920 };
        let check = |area: RECT, windows: &[(RECT, &str)], topmost| {
            let mut desktop = false;
            let coverage = scan_above(windows.iter().copied().map(Ok),
                |(r, _)| intercepts(area, r, 0).then_some(r),
                |(_, class)| chrome_transient(class, &mut desktop), |_, _| false);
            chrome_repair(coverage, desktop, topmost)
        };
        for area in [RECT { bottom: 40, ..screen }, RECT { top: 995, ..screen }] {
            for cls in ["Progman", "WorkerW", "SHELLDLL_DefView", "#32769"] {
                assert!(transient(cls)); // 普通弹层仍保留原来的避让规则
                assert!(check(area, &[(screen, cls)], true).is_some());
                assert!(check(area, &[(main, cls)], true).is_none());
                for menu in ["#32768", "IME", "MSCTFIME UI", "Windows.UI.Core.CoreWindow", "TaskSwitcherWnd"] {
                    assert!(check(area, &[(screen, cls), (screen, menu)], false).is_none());
                    assert!(check(area, &[(screen, cls), (main, menu)], true).is_some());
                }
            }
        }
        assert!(chrome_repair(Coverage::Clear, false, true).is_none());
        assert!(chrome_repair(Coverage::Covered, false, true).is_some());
        assert!(chrome_repair(Coverage::SkipRaise, true, false).is_none());
    }

    #[test]
    #[cfg(not(feature = "shot"))]
    fn chrome_restores_lost_topmost_on_its_own_window() {
        let _lock = crate::fx::z_test_lock();
        let mut bar = Surface::bare(w!("STATIC"), false, 1.25).unwrap();
        bar.place(-24000, -24000, 80, 16);
        assert!(bar.chrome_repair_reason().is_none());
        bar.show(true);
        unsafe { SetWindowPos(bar.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap(); }
        assert!(!on_top(bar.hwnd) && bar.chrome_repair_reason().is_some());
        bar.raise();
        assert!(on_top(bar.hwnd) && bar.chrome_repair_reason().is_none());
        bar.normal();
        assert!(bar.chrome_repair_reason().is_none());
    }

    #[test]
    #[cfg(not(feature = "shot"))]
    fn chrome_ignores_non_shell_host_but_repairs_its_own_glass_behind_it() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let name = HSTRING::from(crate::view::WORKER_CLASS);
            let class = PCWSTR(name.as_ptr());
            let hi = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: class, ..Default::default() });
            let mut bar = Surface::bare(w!("Static"), false, 1.0).unwrap();
            let glass = bar.test_under();
            let mut host = Surface::bare(class, false, 1.0).unwrap();
            for s in [&mut bar, &mut host] {
                s.place(-27500, -27500, 80, 16);
                for h in s.under().into_iter().chain([s.hwnd]) {
                    SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                    SetWindowPos(h, None, s.x, s.y, s.w, s.h, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
                }
                s.show(true);
                crate::zorder::pin_for_test(s.hwnd);
            }
            assert_eq!(crate::tasks::class_of(host.hwnd), crate::view::WORKER_CLASS);
            assert!(!crate::app::is_desktop_window(host.hwnd));
            assert_eq!(bar.coverage(bar.bounds(), |h, _| h == host.hwnd), Coverage::Covered);
            assert_eq!(bar.chrome_repair_reason(), None);
            SetWindowPos(glass, Some(HWND_NOTOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).unwrap();
            assert!(on_top(bar.hwnd) && !on_top(glass));
            assert_eq!(bar.chrome_repair_reason(), Some("置顶标记丢失"));
            // 只模拟外部进程的归属，窗口身份、遮挡扫描和相对定位都走真实路径。
            assert!(crate::app::raise_residents_with(&[&bar], |h| h == host.hwnd, crate::app::is_desktop_window));
            assert_eq!(bar.chrome_repair_reason(), None);
            let ranks = crate::layer::win_z_ranks();
            let rank = |h: HWND| ranks[&(h.0 as isize)];
            assert!(rank(host.hwnd) < rank(bar.hwnd) && rank(bar.hwnd) < rank(glass));
        }
    }

    #[test]
    fn deep_surface_follow_demotes_accidental_topmost() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: crate::GLASS_CLASS, ..Default::default() });
            let g = Gfx::new(0).expect("gfx");
            let mut s = Surface::desktop(Some(&g), crate::GLASS_CLASS, 1.0).expect("surface");
            s.test_under();
            s.place(-24000, -24000, 16, 16);
            assert!(!on_top(s.hwnd) && !on_top(s.under().unwrap()));
            s.show(true);
            let under = s.under().expect("伴随玻璃层窗口应存在");
            let is_top = |w: HWND| GetWindowLongW(w, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            // 人为模拟竞态把内容层和玻璃层都带进了置顶层
            crate::zorder::pin_for_test(s.hwnd);
            crate::zorder::pin_for_test(under);
            assert!(is_top(s.hwnd) && is_top(under), "模拟置顶失败，内容={} 玻璃={}", is_top(s.hwnd), is_top(under));
            s.follow();
            assert!(!is_top(s.hwnd), "deep 内容层 follow() 后仍残留 WS_EX_TOPMOST");
            assert!(!is_top(under), "deep 玻璃层 follow() 后仍残留 WS_EX_TOPMOST");
            s.show(false);
        }
    }

    #[test]
    fn normal_surface_shows_above_desktop_and_parks_both_windows_on_hide() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let desk = CreateWindowExW(WS_EX_NOACTIVATE, w!("Static"), None, WS_POPUP,
                -27000, -27000, 16, 16, None, None, None, None).unwrap();
            // 新建的隐藏窗可能排在真实前台窗口之前。先让模拟桌面可见、停底。
            SetWindowPos(desk, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW).unwrap();
            let mut s = Surface::make(None, w!("Static"), true, 1.0, Band::Normal, false, vivid).unwrap();
            let glass = s.test_under();
            for h in [s.hwnd, glass] {
                SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                SetWindowPos(h, None, -27000, -27000, 16, 16, SWP_NOZORDER | SWP_NOACTIVATE).unwrap();
            }
            for step in 0..4 {
                let show = step % 2 == 1;
                if step != 0 { s.show(show); }
                let ranks = crate::layer::win_z_ranks();
                let rank = |h: HWND| ranks[&(h.0 as isize)];
                for h in [s.hwnd, glass] {
                    assert!(!on_top(h));
                    assert_eq!(IsWindowVisible(h).as_bool(), show);
                    assert_eq!(rank(h) < rank(desk), show, "第 {step} 步，窗口 {}，桌面 {}", rank(h), rank(desk));
                }
                if show { assert!(rank(s.hwnd) < rank(glass)); }
            }
            let _ = DestroyWindow(desk);
        }
    }

    #[test]
    fn desktop_components_follow_show_desktop_and_return_below_apps() {
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let make = || CreateWindowExW(WS_EX_NOACTIVATE, w!("Static"), None, WS_POPUP,
                -27000, -27000, 16, 16, None, None, None, None).unwrap();
            let (desk, app, hidden) = (make(), make(), make());
            // 只在离屏测试窗里模拟图标视图，不能改变真实桌面的图标开关。
            unsafe extern "system" fn plain(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT { DefWindowProcW(h, m, w, l) }
            let hi: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class = w!("SHELLDLL_DefView");
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(plain), hInstance: hi, lpszClassName: class, ..Default::default() });
            let view = CreateWindowExW(Default::default(), class, None, WS_CHILD | WS_VISIBLE,
                0, 0, 16, 16, Some(desk), None, Some(hi), None).unwrap();
            let f = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            let put = |h, z| SetWindowPos(h, Some(z), 0, 0, 0, 0, f | SWP_SHOWWINDOW).unwrap();
            let component = || {
                let mut s = Surface::desktop(None, w!("Static"), 1.0).unwrap();
                for h in [s.test_under(), s.hwnd] {
                    SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA).unwrap();
                    SetWindowPos(h, Some(HWND_BOTTOM), -27000, -27000, 16, 16, SWP_SHOWWINDOW | SWP_NOACTIVATE).unwrap();
                }
                s.shown.set(true);
                s
            };
            let (a, b) = (component(), component());
            let follow = |s: &Surface| {
                let (host, _) = crate::layer::desktop_host(desk, std::process::id()).unwrap();
                s.follow_desktop(host, |p| p == app)
            };
            let verify = |behind_app| {
                for s in [&a, &b] { assert!(follow(s)); }
                let ranks = crate::layer::win_z_ranks();
                let rank = |h: HWND| ranks[&(h.0 as isize)];
                for s in [&a, &b] {
                    let g = s.under().unwrap();
                    assert!(rank(s.hwnd) < rank(g) && rank(g) < rank(desk));
                    if behind_app { assert!(rank(app) < rank(s.hwnd)); }
                    for h in [s.hwnd, g] { assert!(IsWindowVisible(h).as_bool() && !on_top(h)); }
                    assert!(!follow(s), "已就位的两块组件不能反复重排");
                }
            };
            // 空桌面，桌面前面只有隐藏的输入法。
            SetWindowPos(hidden, Some(HWND_TOP), 0, 0, 0, 0, f).unwrap();
            put(desk, hidden);
            verify(false);
            assert!(IsWindowVisible(view).as_bool());
            let _ = ShowWindow(view, SW_HIDE);
            assert!(!IsWindowVisible(view).as_bool());
            assert!(crate::layer::desktop_host(desk, 0).is_none());
            assert!(!follow(&a) && !follow(&b));
            // 普通窗落在组件与壁纸之间，再切回显示桌面。
            put(app, hidden);
            put(desk, app);
            verify(true);
            put(desk, HWND_TOP);
            put(app, desk);
            verify(false);
            put(app, a.under().unwrap());
            put(desk, app);
            verify(true);
            for h in [desk, app, hidden] { let _ = DestroyWindow(h); }
        }
    }

    #[test]
    fn follow_after_distinguishes_top_from_query_error() {
        let (normal, top_w) = (HWND(101 as _), HWND(202 as _));
        let is_top = |w: HWND| w == top_w;
        assert_eq!(follow_after(Ok(Some(normal)), is_top), Some(normal));
        assert_eq!(follow_after(Ok(Some(top_w)), is_top), Some(HWND_TOP));
        assert_eq!(follow_after(Ok(None), is_top), Some(HWND_TOP));
        assert_eq!(follow_after(Err(windows::core::Error::from(ERROR_INVALID_WINDOW_HANDLE)), is_top), None);
        // 真实已销毁句柄：prev_window_checked 必须返回 Err，不能误判成「已到顶」
        let _lock = crate::fx::z_test_lock();
        unsafe {
            let dead = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("Static"), PCWSTR::null(), WS_POPUP, -30000, -30000, 4, 4, None, None, None, None).unwrap();
            let _ = DestroyWindow(dead);
            assert!(prev_window_checked(dead).is_err());
        }
    }
}
