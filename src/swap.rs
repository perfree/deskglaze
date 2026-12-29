//! 直接上屏：画好的内容留在显卡里交给系统合成器，不读回内存。
//! 分层窗口每帧要等显卡画完、读回、再整块交出去，高刷新率屏幕上这一趟就用掉大半帧；重画多、面积大的设置窗口走这里。
use windows::core::{Interface, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap1, ID2D1DeviceContext};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;

pub struct Swap {
    comp: IDCompositionDevice,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
    fade: IDCompositionEffectGroup,
    alpha: f32,
    face: Option<Face>,
}
/// 画面。keep 是完整的一份：交换链的几张缓冲轮流用，只画一块时别处要靠它补齐
struct Face { dev: ID3D11Device, chain: IDXGISwapChain1, keep: ID3D11Texture2D, target: ID2D1Bitmap1, w: u32, h: u32 }

fn none() -> windows::core::Error { windows::core::Error::empty() }

impl Swap {
    /// 窗口要带 WS_EX_NOREDIRECTIONBITMAP
    pub fn new(hwnd: HWND, dev: &ID3D11Device) -> Result<Swap> {
        unsafe {
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dev.cast::<IDXGIDevice>()?)?;
            let (target, visual, fade) = (comp.CreateTargetForHwnd(hwnd, true)?, comp.CreateVisual()?, comp.CreateEffectGroup()?);
            fade.SetOpacity2(1.0)?;
            visual.SetEffect(&fade)?;
            target.SetRoot(&visual)?;
            comp.Commit()?;
            Ok(Swap { comp, target, visual, fade, alpha: 1.0, face: None })
        }
    }
    /// 手里有没有这么大的完整画面；没有就不能只画一块
    pub fn ready(&self, dev: &ID3D11Device, w: i32, h: i32) -> bool { self.face.as_ref().is_some_and(|f| f.dev == *dev && (f.w, f.h) == (w as u32, h as u32)) }
    pub fn bind(&mut self, dev: &ID3D11Device, dc: &ID2D1DeviceContext, w: i32, h: i32) -> Result<()> {
        if !self.ready(dev, w, h) {
            let (w, h) = (w as u32, h as u32);
            unsafe {
                let mut keep = None;
                dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC { Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, CPUAccessFlags: 0, MiscFlags: 0 }, None, Some(&mut keep))?;
                let keep = keep.ok_or_else(none)?;
                let target = crate::gfx::target_bitmap(dc, &keep)?;
                let chain = match self.face.take() {
                    Some(f) if f.dev == *dev => { f.chain.ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?; f.chain }
                    _ => {
                        let f: IDXGIFactory2 = dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                        let c = f.CreateSwapChainForComposition(dev, &DXGI_SWAP_CHAIN_DESC1 { Width: w, Height: h, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 3, SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, ..Default::default() }, None)?;
                        self.visual.SetContent(&c)?;
                        self.comp.Commit()?;
                        c
                    }
                };
                self.face = Some(Face { dev: dev.clone(), chain, keep, target, w, h });
            }
        }
        unsafe { dc.SetTarget(&self.face.as_ref().ok_or_else(none)?.target); }
        Ok(())
    }
    /// 保留完整画面供下一次局部重画，交换链只负责上屏。
    pub fn present(&self, ctx: &ID3D11DeviceContext) -> Result<()> {
        let f = self.face.as_ref().ok_or_else(none)?;
        unsafe {
            ctx.CopyResource(&f.chain.GetBuffer::<ID3D11Texture2D>(0)?, &f.keep);
            f.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
    pub fn alpha(&mut self, a: f32) {
        if std::mem::replace(&mut self.alpha, a) == a { return; }
        unsafe { let _ = self.fade.SetOpacity2(a); let _ = self.comp.Commit(); }
    }
    /// 画面搬到另一个窗口上
    pub fn onto(&mut self, hwnd: HWND) -> Result<()> {
        unsafe {
            let t = self.comp.CreateTargetForHwnd(hwnd, true)?;
            self.target.SetRoot(None::<&IDCompositionVisual>)?;
            t.SetRoot(&self.visual)?;
            self.comp.Commit()?;
            self.target = t;
        }
        Ok(())
    }
    /// 自检用：读回完整画面
    #[cfg(any(test, feature = "shot"))]
    pub fn read(&self, to: &mut [u8]) {
        let Some(f) = &self.face else { return };
        unsafe {
            let Ok(ctx) = f.dev.GetImmediateContext() else { return };
            let mut d = D3D11_TEXTURE2D_DESC::default();
            f.keep.GetDesc(&mut d);
            let mut back = None;
            let _ = f.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..d }, None, Some(&mut back));
            let Some(back) = back else { return };
            ctx.CopyResource(&back, &f.keep);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx.Map(&back, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_err() { return; }
            let n = f.w as usize * 4;
            for (y, row) in to.chunks_exact_mut(n).enumerate().take(f.h as usize) { row.copy_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), n)); }
            ctx.Unmap(&back, 0);
        }
    }
}
