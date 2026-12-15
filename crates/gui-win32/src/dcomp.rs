//! Shared UI-thread graphics device and a three-visual tree per HWND.
//!
//! The DirectComposition device is created without a D3D device, so the
//! visual tree (and the WebView2 visuals inside it) outlives the D3D11 device
//! that renders the swap chains: normal mode bootstraps on WARP and later
//! swaps every window's swap chains to a hardware device in place
//! ([`WindowSurface::promote`]).
use gui_core::config::GpuPreference;
use gui_platform::SizeU;
use windows::Win32::{
    Foundation::*,
    Graphics::{
        Direct2D::{Common::*, *},
        Direct3D::*,
        Direct3D11::*,
        DirectComposition::*,
        Dxgi::{Common::*, *},
    },
    System::Threading::WaitForSingleObject,
};
use windows_core::{Error, Interface, Result};

/// A D3D11 device created off the UI thread. Only
/// `D3D11_CREATE_DEVICE_BGRA_SUPPORT` is set (never `SINGLETHREADED`), so the
/// device is free-threaded and may move to the UI thread, which builds the
/// DXGI/DirectComposition/Direct2D objects in [`GraphicsContext::from_d3d11`].
pub struct PreinitD3D11 {
    d3d: ID3D11Device,
    is_warp: bool,
}

// SAFETY: a device created without D3D11_CREATE_DEVICE_SINGLETHREADED is
// thread-safe; ownership moves to one thread and the creator drops it.
unsafe impl Send for PreinitD3D11 {}

/// PCI vendor ID of Intel adapters.
const VENDOR_INTEL: u32 = 0x8086;

impl PreinitD3D11 {
    #[cfg_attr(not(test), allow(dead_code))] // GraphicsContext::is_warp in the app
    pub fn is_warp(&self) -> bool {
        self.is_warp
    }
    /// Whether the device runs on an Intel adapter, whose
    /// `CreateSwapChainForComposition` takes hundreds of milliseconds.
    pub fn is_intel(&self) -> bool {
        (|| -> Result<bool> {
            let adapter = unsafe { self.d3d.cast::<IDXGIDevice>()?.GetAdapter()? };
            Ok(unsafe { adapter.GetDesc()? }.VendorId == VENDOR_INTEL)
        })()
        .unwrap_or(false)
    }
}

/// - `Hardware`: the default hardware adapter only; the caller decides
///   whether a failure falls back to WARP.
/// - `Warp`: WARP only.
/// - `Auto`: the default hardware adapter, falling back to WARP (the Resident
///   Host and tests; normal mode's `--gpu auto` bootstraps on `Warp` and
///   promotes with `Hardware`).
///
/// None of them ever picks another adapter (for example an iGPU) by itself.
pub fn create_d3d11_device(gpu: GpuPreference) -> Result<PreinitD3D11> {
    let create = |driver| unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        device.ok_or_else(|| Error::from(E_FAIL))
    };
    let warp = || create(D3D_DRIVER_TYPE_WARP).map(|d3d| PreinitD3D11 { d3d, is_warp: true });
    let hardware = || {
        create(D3D_DRIVER_TYPE_HARDWARE).map(|d3d| PreinitD3D11 {
            d3d,
            is_warp: false,
        })
    };
    match gpu {
        GpuPreference::Auto => hardware().or_else(|error| {
            log::warn!("Hardware D3D11 device unavailable, using WARP: {error}");
            warp()
        }),
        GpuPreference::Warp => warp(),
        GpuPreference::Hardware => hardware(),
    }
}

/// A DirectComposition device independent of any D3D device, so one visual
/// tree can show swap chains of the WARP and the hardware device alike.
pub fn create_dcomp_device() -> Result<IDCompositionDevice> {
    unsafe { DCompositionCreateDevice2(None) }
}

pub struct GraphicsContext {
    d3d: ID3D11Device,
    dxgi: IDXGIFactory2,
    dcomp: IDCompositionDevice,
    pub factory: ID2D1Factory1,
    pub dc: ID2D1DeviceContext,
    is_warp: bool,
}

impl GraphicsContext {
    #[cfg_attr(not(test), allow(dead_code))] // The WebView2 live tests use it.
    pub fn new() -> Result<Self> {
        Self::from_d3d11(create_d3d11_device(GpuPreference::Auto)?)
    }
    /// Finish setup on the UI thread, which owns every object made here.
    pub fn from_d3d11(pre: PreinitD3D11) -> Result<Self> {
        Self::with_dcomp(pre, create_dcomp_device()?)
    }
    /// Like [`GraphicsContext::from_d3d11`], sharing an existing
    /// DirectComposition device (and so every visual made with it).
    pub fn with_dcomp(pre: PreinitD3D11, dcomp: IDCompositionDevice) -> Result<Self> {
        let PreinitD3D11 { d3d, is_warp } = pre;
        unsafe {
            let device: IDXGIDevice = d3d.cast()?;
            let dxgi = device.GetAdapter()?.GetParent()?;
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dc = factory
                .CreateDevice(&device)?
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            dc.SetDpi(96., 96.); // physical pixels throughout, including DirectWrite em sizes
            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            Ok(Self {
                d3d,
                dxgi,
                dcomp,
                factory,
                dc,
                is_warp,
            })
        }
    }
    pub fn is_warp(&self) -> bool {
        self.is_warp
    }
    pub fn dcomp_device(&self) -> &IDCompositionDevice {
        &self.dcomp
    }
    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp.Commit() }
    }
}

pub struct SwapChainLayer {
    chain: IDXGISwapChain2,
    visual: IDCompositionVisual,
    target: Option<ID2D1Bitmap1>,
    waitable_handle: Option<HANDLE>,
    needs_initial_wait: bool,
    flags: u32,
    width: u32,
    height: u32,
}

impl Drop for SwapChainLayer {
    fn drop(&mut self) {
        if let Some(handle) = self.waitable_handle.take() {
            unsafe {
                let _ = CloseHandle(handle);
            }
        }
    }
}

impl SwapChainLayer {
    fn new(ctx: &GraphicsContext, width: u32, height: u32) -> Result<Self> {
        let visual = unsafe { ctx.dcomp.CreateVisual()? };
        let layer = Self::detached(ctx, visual, width, height)?;
        unsafe {
            layer.visual.SetContent(&layer.chain)?;
        }
        Ok(layer)
    }
    /// A swap chain on `ctx`'s device for `visual`, which keeps showing its
    /// current content until the caller calls `SetContent`.
    fn detached(
        ctx: &GraphicsContext,
        visual: IDCompositionVisual,
        width: u32,
        height: u32,
    ) -> Result<Self> {
        unsafe {
            let mut desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32,
                ..Default::default()
            };
            let create = |desc: &DXGI_SWAP_CHAIN_DESC1| -> Result<IDXGISwapChain2> {
                ctx.dxgi
                    .CreateSwapChainForComposition(&ctx.d3d, desc, None)?
                    .cast()
            };
            let (chain, waitable_handle) = match create(&desc).and_then(|chain| {
                chain.SetMaximumFrameLatency(1)?;
                let handle = chain.GetFrameLatencyWaitableObject();
                if handle.is_invalid() {
                    return Err(E_FAIL.into());
                }
                Ok((chain, Some(handle)))
            }) {
                Ok(pair) => pair,
                Err(error) => {
                    log::warn!("Waitable swapchain unavailable: {error}");
                    desc.Flags = 0;
                    (create(&desc)?, None)
                }
            };
            let mut layer = Self {
                chain,
                visual,
                target: None,
                waitable_handle,
                needs_initial_wait: waitable_handle.is_some(),
                flags: desc.Flags,
                width,
                height,
            };
            layer.bind(ctx)?;
            Ok(layer)
        }
    }
    fn bind(&mut self, ctx: &GraphicsContext) -> Result<()> {
        unsafe {
            let surface: IDXGISurface = self.chain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.,
                dpiY: 96.,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            self.target = Some(ctx.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?);
            Ok(())
        }
    }
    fn resize(&mut self, ctx: &GraphicsContext, width: u32, height: u32) -> Result<()> {
        if width == 0 || height == 0 || (width, height) == (self.width, self.height) {
            return Ok(());
        }
        unsafe {
            ctx.dc.SetTarget(None);
            self.target = None;
            self.chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_UNKNOWN,
                DXGI_SWAP_CHAIN_FLAG(self.flags as i32),
            )?;
        }
        self.width = width;
        self.height = height;
        self.bind(ctx)
    }

    // Both MsgWait and the zero-time modal-loop poll consume the signal.
    // Retain it until Present, including when the other layer is still busy.
    fn pending(&self) -> Option<HANDLE> {
        self.waitable_handle.filter(|_| self.needs_initial_wait)
    }
    fn ready(&mut self) -> Result<bool> {
        self.wait(0)
    }
    fn wait(&mut self, timeout_ms: u32) -> Result<bool> {
        if let Some(h) = self.pending() {
            match unsafe { WaitForSingleObject(h, timeout_ms) } {
                WAIT_OBJECT_0 => self.needs_initial_wait = false,
                WAIT_TIMEOUT => return Ok(false),
                _ => return Err(Error::from_thread()),
            }
        }
        Ok(true)
    }
    /// Draw one frame and present it. Returns after `Present`; the caller
    /// counts presents.
    fn draw(
        &mut self,
        ctx: &GraphicsContext,
        sync_interval: u32,
        clear: D2D1_COLOR_F,
        paint: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        unsafe {
            ctx.dc.SetTarget(self.target.as_ref().ok_or(E_FAIL)?);
            ctx.dc.BeginDraw();
            ctx.dc.Clear(Some(&clear));
            let result = paint();
            let end = ctx.dc.EndDraw(None, None);
            ctx.dc.SetTarget(None);
            result?;
            end?;
            self.chain.Present(sync_interval, DXGI_PRESENT(0)).ok()?;
            self.needs_initial_wait = self.waitable_handle.is_some();
        }
        Ok(())
    }
}

/// The new swap chains of a [`WindowSurface::promote`] before the window's
/// visuals show them.
pub struct StagedLayers<'a> {
    ctx: &'a GraphicsContext,
    base: &'a mut SwapChainLayer,
    overlay: Option<&'a mut SwapChainLayer>,
}

impl StagedLayers<'_> {
    pub fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }
    /// Draw a whole frame of one layer with the new device's context. Not a
    /// window present: [`WindowSurface::present_count`] is unchanged.
    pub fn draw(
        &mut self,
        overlay: bool,
        clear: D2D1_COLOR_F,
        paint: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let layer = if overlay {
            self.overlay.as_deref_mut().ok_or(E_FAIL)?
        } else {
            &mut *self.base
        };
        // A new swap chain's latency object is signaled at once; this only
        // keeps the bookkeeping in step with `WindowSurface::draw`.
        if !layer.wait(100)? {
            log::debug!("New swap chain was not ready within 100 ms");
            layer.needs_initial_wait = false;
        }
        layer.draw(self.ctx, 0, clear, paint)
    }
}

pub struct WindowSurface {
    _target: IDCompositionTarget,
    root_visual: IDCompositionVisual,
    embedded_visual: IDCompositionVisual,
    device: IDCompositionDevice,
    base: SwapChainLayer,
    overlay: Option<SwapChainLayer>,
    pub present_count: u64,
}
impl WindowSurface {
    pub fn new(ctx: &GraphicsContext, hwnd: HWND, size: SizeU) -> Result<Self> {
        unsafe {
            let device = ctx.dcomp_device().clone();
            let target = device.CreateTargetForHwnd(hwnd, true)?;
            let root_visual = device.CreateVisual()?;
            let base = SwapChainLayer::new(ctx, size.width.max(1), size.height.max(1))?;
            let embedded_visual = device.CreateVisual()?;
            root_visual.AddVisual(&base.visual, false, None)?;
            root_visual.AddVisual(&embedded_visual, true, &base.visual)?;
            target.SetRoot(&root_visual)?;
            ctx.commit()?;
            Ok(Self {
                _target: target,
                root_visual,
                embedded_visual,
                device,
                base,
                overlay: None,
                present_count: 0,
            })
        }
    }
    pub fn size(&self) -> SizeU {
        SizeU {
            width: self.base.width,
            height: self.base.height,
        }
    }
    pub fn embedded_visual(&self) -> &IDCompositionVisual {
        &self.embedded_visual
    }
    pub fn embedded_root_visual(&self) -> &IDCompositionVisual {
        self.embedded_visual()
    }
    pub fn dcomp_device(&self) -> &IDCompositionDevice {
        &self.device
    }
    pub fn commit(&self) -> Result<()> {
        unsafe { self.dcomp_device().Commit() }
    }
    pub fn ensure_overlay(&mut self, ctx: &GraphicsContext) -> Result<()> {
        if self.overlay.is_none() {
            let layer = SwapChainLayer::new(ctx, self.base.width, self.base.height)?;
            unsafe {
                self.root_visual
                    .AddVisual(&layer.visual, true, self.embedded_root_visual())?;
            }
            self.overlay = Some(layer);
            self.commit()?;
        }
        Ok(())
    }
    pub fn resize(&mut self, ctx: &GraphicsContext, size: SizeU) -> Result<()> {
        self.base.resize(ctx, size.width, size.height)?;
        if let Some(layer) = &mut self.overlay {
            layer.resize(ctx, size.width, size.height)?;
        }
        Ok(())
    }
    pub fn waitable_handles(&self) -> impl Iterator<Item = HANDLE> + '_ {
        std::iter::once(&self.base)
            .chain(&self.overlay)
            .filter_map(SwapChainLayer::pending)
    }
    pub fn signal(&mut self, handle: HANDLE) {
        for layer in std::iter::once(&mut self.base).chain(&mut self.overlay) {
            if layer.pending() == Some(handle) {
                layer.needs_initial_wait = false;
            }
        }
    }
    pub fn ready(&mut self, base: bool, overlay: bool) -> Result<bool> {
        let base_ready = !base || self.base.ready()?;
        let overlay_ready = !overlay || self.overlay.as_mut().ok_or(E_FAIL)?.ready()?;
        Ok(base_ready && overlay_ready)
    }

    pub fn draw(
        &mut self,
        ctx: &GraphicsContext,
        overlay: bool,
        clear: D2D1_COLOR_F,
        paint: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let layer = if overlay {
            self.overlay.as_mut().ok_or(E_FAIL)?
        } else {
            &mut self.base
        };
        layer.draw(ctx, 1, clear, paint)?;
        self.present_count += 1;
        Ok(())
    }

    /// Move this window's swap chains to `ctx`'s device (WARP -> hardware)
    /// without a blank frame. The DirectComposition target, the visual tree
    /// and the visuals that show the layers stay, so embedded WebView2
    /// visuals are untouched.
    ///
    /// New swap chains of `size` are created for the base layer and, if the
    /// window has one, the overlay. `draw` paints them with
    /// [`StagedLayers::draw`] while DWM still shows the old ones, and
    /// returns whether it drew a frame. Only then do the visuals switch to
    /// the new swap chains, in one commit, and the old ones are released.
    /// Returns what `draw` returned: without a frame the caller should
    /// redraw the window. Never counts as a present.
    pub fn promote(
        &mut self,
        ctx: &GraphicsContext,
        size: SizeU,
        draw: impl FnOnce(&mut StagedLayers) -> Result<bool>,
    ) -> Result<bool> {
        let (width, height) = (size.width.max(1), size.height.max(1));
        let mut base = SwapChainLayer::detached(ctx, self.base.visual.clone(), width, height)?;
        let mut overlay = self
            .overlay
            .as_ref()
            .map(|old| SwapChainLayer::detached(ctx, old.visual.clone(), width, height))
            .transpose()?;
        let drawn = draw(&mut StagedLayers {
            ctx,
            base: &mut base,
            overlay: overlay.as_mut(),
        })?;
        unsafe {
            base.visual.SetContent(&base.chain)?;
            if let Some(layer) = &overlay {
                layer.visual.SetContent(&layer.chain)?;
            }
        }
        self.commit()?;
        // Dropping the old layers releases the old device's swap chains and
        // closes their latency handles.
        self.base = base;
        if overlay.is_some() {
            self.overlay = overlay;
        }
        Ok(drawn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window;
    use gui_platform::DpiScale;
    use std::time::{Duration, Instant};
    use windows::Win32::{
        Graphics::Gdi::{CLR_INVALID, ClientToScreen, GetDC, GetPixel, ReleaseDC},
        UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
        UI::WindowsAndMessaging::{
            DestroyWindow, DispatchMessageW, HWND_TOPMOST, MSG, PM_REMOVE, PeekMessageW,
            SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, TranslateMessage,
        },
    };

    fn color(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r, g, b, a }
    }

    /// Waits for a client pixel on screen to match, or `None` when the
    /// desktop cannot be sampled (locked session, no interactive desktop).
    fn screen_pixel_becomes(hwnd: HWND, want: impl Fn((u8, u8, u8)) -> bool) -> Option<bool> {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let px = unsafe {
                let mut p = POINT { x: 20, y: 20 };
                let _ = ClientToScreen(hwnd, &mut p);
                let dc = GetDC(None);
                let c = GetPixel(dc, p.x, p.y);
                ReleaseDC(None, dc);
                (c.0 != CLR_INVALID).then_some((c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8))
            }?;
            if want(px) {
                return Some(true);
            }
            if Instant::now() >= deadline {
                eprintln!("pixel stayed {px:?}");
                return Some(false);
            }
            // The window has to answer DWM while the test waits.
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn warp_to_hardware_promotion_keeps_the_visual_tree() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }
        window::register().unwrap();
        let hwnd = window::create(
            "vima gpu promotion test",
            SizeU {
                width: 320,
                height: 200,
            },
            DpiScale::DEFAULT,
        )
        .unwrap();
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                60,
                60,
                0,
                0,
                SWP_NOSIZE | SWP_SHOWWINDOW,
            );
        }
        let pre = create_d3d11_device(GpuPreference::Warp).unwrap();
        assert!(pre.is_warp());
        let warp = GraphicsContext::from_d3d11(pre).unwrap();
        assert!(warp.is_warp());
        let mut surface = WindowSurface::new(&warp, hwnd, window::client(hwnd).unwrap()).unwrap();
        surface.ensure_overlay(&warp).unwrap();
        let red = color(1., 0., 0., 1.);
        let green = color(0., 1., 0., 1.);
        let clear = D2D1_COLOR_F::default();
        surface.draw(&warp, false, red, || Ok(())).unwrap();
        surface.draw(&warp, true, clear, || Ok(())).unwrap();
        assert_eq!(surface.present_count, 2);
        let red_shown = screen_pixel_becomes(hwnd, |(r, g, b)| r > 200 && g < 60 && b < 60);
        let embedded = surface.embedded_visual().clone();
        let base_visual = surface.base.visual.clone();
        let overlay_visual = surface.overlay.as_ref().unwrap().visual.clone();

        // The hardware device when this machine has one; WARP otherwise
        // exercises the same swap.
        let pre = create_d3d11_device(GpuPreference::Hardware)
            .or_else(|_| create_d3d11_device(GpuPreference::Warp))
            .unwrap();
        let hw_is_warp = pre.is_warp();
        let hw = GraphicsContext::with_dcomp(pre, warp.dcomp_device().clone()).unwrap();
        assert_eq!(hw.is_warp(), hw_is_warp);
        assert_eq!(hw.dcomp_device(), warp.dcomp_device());

        let size = SizeU {
            width: 300,
            height: 180,
        };
        let mut drew = (false, false);
        let shown = surface
            .promote(&hw, size, |staged| {
                assert!(staged.has_overlay());
                staged.draw(false, green, || {
                    drew.0 = true;
                    Ok(())
                })?;
                staged.draw(true, clear, || {
                    drew.1 = true;
                    Ok(())
                })?;
                Ok(true)
            })
            .unwrap();
        assert!(shown && drew == (true, true));
        assert_eq!(surface.present_count, 2, "a promotion is not a present");
        assert_eq!(surface.size(), size);
        // The visual tree (and anything embedded in it) is untouched ...
        assert_eq!(surface.embedded_visual(), &embedded);
        assert_eq!(surface.base.visual, base_visual);
        assert_eq!(surface.overlay.as_ref().unwrap().visual, overlay_visual);
        // ... while both layers now render with the new device.
        for layer in [&surface.base, surface.overlay.as_ref().unwrap()] {
            let device: ID3D11Device = unsafe { layer.chain.GetDevice() }.unwrap();
            assert_eq!(device, hw.d3d);
            assert_eq!((layer.width, layer.height), (300, 180));
        }
        if let (Some(true), Some(green_shown)) = (
            red_shown,
            screen_pixel_becomes(hwnd, |(r, g, b)| r < 60 && g > 200 && b < 60),
        ) {
            assert!(green_shown, "the promoted frame reaches the screen");
        }
        drop(warp);

        // The promoted surface keeps drawing, resizing and growing layers.
        assert!(surface.ready(true, true).is_ok());
        surface.draw(&hw, false, green, || Ok(())).unwrap();
        assert_eq!(surface.present_count, 3);
        surface
            .resize(
                &hw,
                SizeU {
                    width: 200,
                    height: 100,
                },
            )
            .unwrap();
        surface.draw(&hw, true, clear, || Ok(())).unwrap();

        // A failed frame keeps the current swap chains; no frame means the
        // caller has to redraw.
        let chain = surface.base.chain.clone();
        assert!(surface.promote(&hw, size, |_| Err(E_FAIL.into())).is_err());
        assert_eq!(surface.base.chain, chain);
        assert!(!surface.promote(&hw, size, |_| Ok(false)).unwrap());
        assert_ne!(surface.base.chain, chain);
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }

    #[test]
    fn devices_follow_the_gpu_preference() {
        assert!(create_d3d11_device(GpuPreference::Warp).unwrap().is_warp());
        if let Ok(hw) = create_d3d11_device(GpuPreference::Hardware) {
            assert!(!hw.is_warp());
            assert!(!create_d3d11_device(GpuPreference::Auto).unwrap().is_warp());
        }
        // Device-independent: one DirectComposition device serves contexts
        // on different D3D11 devices.
        let dcomp = create_dcomp_device().unwrap();
        let a = GraphicsContext::with_dcomp(
            create_d3d11_device(GpuPreference::Warp).unwrap(),
            dcomp.clone(),
        )
        .unwrap();
        let b = GraphicsContext::with_dcomp(
            create_d3d11_device(GpuPreference::Auto).unwrap(),
            dcomp.clone(),
        )
        .unwrap();
        assert_eq!(a.dcomp_device(), &dcomp);
        assert_eq!(b.dcomp_device(), &dcomp);
        assert_ne!(a.d3d, b.d3d);
    }
}
