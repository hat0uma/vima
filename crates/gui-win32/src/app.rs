//! UI thread: windows, rendering and input for one or more sessions.
//!
//! Normal mode runs one [`SessionState`] and creates the GPU device on a
//! worker thread while the window, fonts and Neovim come up; the session
//! accepts input and sizes Neovim before the first frame can be drawn. With
//! `--gpu auto` that first device is WARP, which is quick to create; once the
//! first frame is up a low-priority worker creates the hardware device and
//! every window's swap chains move to it in place. The Resident Host
//! (`--daemon`) creates the GPU device and system fonts once and runs a fresh
//! [`SessionState`] for each client launch.
use crate::{
    daemon::{self, DaemonRequest, DaemonResponse, DaemonServer, DaemonStatus, LaunchOutcome},
    dcomp::{self, GraphicsContext, PreinitD3D11, WindowSurface},
    dwrite::{DirectWriteMetrics, DirectWriteShaper, SharedDirectWrite},
    grid_cache,
    ime::{self, ImeState},
    input::{self, MouseEvent},
    renderer::{Damage, Frame, OverlayInfo, Renderer, View},
    startup_boost::StartupBoost,
    webview::WebView2Host,
    window::{self, Event},
};
use gui_core::{
    browser::{BrowserHintBadge, BrowserHostAction},
    config::{CliArgs, Config, GpuPreference, StartupConfig, default_cache_dir},
    grid::GridCursor,
    input::{HitTarget, ImeDirective, SurfaceLayer, hit_test},
    protocol::ModeInfo,
    session::{
        BannerAction, CoreToUiEvent as Core, InitialAttachHint, RenderSnapshot, SessionHandle,
        StatusBanner, UiToCoreCommand as Command, process_start,
    },
};
use gui_platform::*;
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsString,
    io::Write,
    path::PathBuf,
    rc::Rc,
    sync::{
        Arc, Once,
        atomic::{AtomicIsize, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    Graphics::Gdi::{ScreenToClient, ValidateRect},
    System::{
        Com::*,
        Threading::{GetCurrentThread, INFINITE, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL},
    },
    UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
use windows_core::{Error, HSTRING, Result};

pub trait BrowserHostBridge {
    fn handle_action(
        &mut self,
        action: BrowserHostAction,
        windows: &HashMap<WindowId, WindowRecord>,
        ctx: &GraphicsContext,
    );
    /// Embedded browsers follow `snapshot.browsers`, scaled from core pixels
    /// to each window's physical pixels (`WindowRecord::scale`).
    fn on_snapshot_updated(
        &mut self,
        _snapshot: &RenderSnapshot,
        _windows: &HashMap<WindowId, WindowRecord>,
        _ctx: &GraphicsContext,
    ) {
    }
    fn on_window_resized(&mut self, _id: WindowId, _ctx: &GraphicsContext) {}
    fn on_window_closed(&mut self, _id: WindowId) {}
    fn on_dpi_changed(&mut self, _id: WindowId, _dpi: DpiScale) {}
    /// `mouse` is in physical pixels relative to the browser's top-left.
    fn forward_mouse(&mut self, _id: BrowserId, _mouse: MouseEvent) -> bool {
        false
    }
    fn mouse_outside(&mut self) {}
    fn forward_pointer(
        &mut self,
        _id: BrowserId,
        _msg: u32,
        _w: WPARAM,
        _l: LPARAM,
        _local: PointF,
    ) -> bool {
        false
    }
    fn has_focus(&self) -> Option<BrowserId> {
        None
    }
    /// Keyboard focus returns to Neovim.
    fn blur(&mut self) {}
    fn cursor(&self, _id: BrowserId) -> Option<HCURSOR> {
        None
    }
    /// Applies results that WebView2 callbacks queued.
    fn poll(&mut self) {}
    /// Host-reserved shortcuts pressed inside an embedded browser, with the
    /// Neovim window that hosts it.
    fn take_reserved_keys(&mut self) -> Vec<(HWND, VIRTUAL_KEY)> {
        Vec::new()
    }
    fn shutdown(&mut self) {}
    fn is_initialized(&self) -> bool {
        false
    }
}

/// A window's swap chains. Absent while the GPU device is still being
/// created; browsers only run once it exists, so they may deref freely.
pub struct Surface(Option<WindowSurface>);

impl Surface {
    fn get(&self) -> Option<&WindowSurface> {
        self.0.as_ref()
    }
    fn get_mut(&mut self) -> Option<&mut WindowSurface> {
        self.0.as_mut()
    }
}

impl std::ops::Deref for Surface {
    type Target = WindowSurface;
    fn deref(&self) -> &WindowSurface {
        self.0
            .as_ref()
            .expect("browser work is deferred until the GPU is ready")
    }
}

pub struct WindowRecord {
    pub hwnd: HWND,
    pub surface: Surface,
    pub dpi: DpiScale,
    /// Physical pixels per core pixel, kept in sync with the window's `View`.
    pub scale: (f32, f32),
    grid: u64,
    requested: (u32, u32),
    dirty: Damage,
    minimized: bool,
    ime: ImeState,
    chars: input::CharInput,
    overlay: OverlayInfo,
    button_down: bool,
}
impl WindowRecord {
    pub(crate) fn new(
        hwnd: HWND,
        surface: WindowSurface,
        grid: u64,
        requested: (u32, u32),
        generation: u64,
    ) -> Self {
        Self::with_surface(hwnd, Some(surface), grid, requested, generation)
    }
    /// A window shown before the GPU device exists.
    fn pending(hwnd: HWND, grid: u64, requested: (u32, u32), generation: u64) -> Self {
        Self::with_surface(hwnd, None, grid, requested, generation)
    }
    fn with_surface(
        hwnd: HWND,
        surface: Option<WindowSurface>,
        grid: u64,
        requested: (u32, u32),
        generation: u64,
    ) -> Self {
        Self {
            hwnd,
            surface: Surface(surface),
            dpi: window::dpi(hwnd),
            scale: (1., 1.),
            grid,
            requested,
            dirty: Damage::ALL,
            minimized: false,
            ime: ImeState {
                generation,
                ..Default::default()
            },
            chars: Default::default(),
            overlay: Default::default(),
            button_down: false,
        }
    }
    /// The drawable size, or the client size before the surface exists.
    fn size(&self) -> SizeU {
        self.surface.get().map_or_else(
            || window::client(self.hwnd).unwrap_or_default(),
            WindowSurface::size,
        )
    }
    fn invalidate(&mut self) {
        self.dirty = Damage::ALL;
    }
    fn cancel(&mut self) {
        window::set_target(self.hwnd, None);
        if self.ime.in_composition {
            self.ime.clear();
            self.dirty.overlay = true;
            ime::cancel_composition(self.hwnd);
        }
    }
}

/// Fonts for layout before the GPU is ready; the renderer owns them after.
struct Gfx {
    renderer: Option<Renderer>,
    shaper: Option<DirectWriteShaper>,
}

impl Gfx {
    fn pending(shaper: DirectWriteShaper) -> Self {
        Self {
            renderer: None,
            shaper: Some(shaper),
        }
    }
    fn fonts(&mut self) -> &mut DirectWriteShaper {
        match &mut self.renderer {
            Some(renderer) => &mut renderer.fonts,
            None => self
                .shaper
                .as_mut()
                .expect("shaper until the renderer exists"),
        }
    }
    fn upgrade(&mut self, ctx: &GraphicsContext) -> Result<()> {
        if let Some(shaper) = self.shaper.take() {
            self.renderer = Some(Renderer::new(ctx, shaper)?);
        }
        Ok(())
    }
    /// Draw with another GPU device's context, keeping the fonts.
    fn rebind(&mut self, ctx: &GraphicsContext) -> Result<()> {
        match &mut self.renderer {
            Some(renderer) => renderer.rebind(ctx),
            None => self.upgrade(ctx),
        }
    }
}

#[derive(Default)]
struct CursorBlink {
    hidden: bool,
    deadline: Option<Instant>,
    reset: bool,
}

impl CursorBlink {
    /// Returns true only when a new frame is needed for the blink transition.
    fn update(&mut self, now: Instant, style: Option<&ModeInfo>) -> bool {
        let previous = self.hidden;
        let reset = std::mem::take(&mut self.reset);
        if let Some(mode) = style.filter(|m| m.blinks()) {
            if reset || self.deadline.is_none() {
                self.hidden = false;
                self.deadline = Some(now + Duration::from_millis(mode.blinkwait.into()));
            } else if self.deadline.is_some_and(|due| due <= now) {
                self.hidden = !self.hidden;
                let ms = if self.hidden {
                    mode.blinkoff
                } else {
                    mode.blinkon
                };
                self.deadline = Some(now + Duration::from_millis(ms.into()));
            }
        } else {
            self.hidden = false;
            self.deadline = None;
        }
        previous != self.hidden
    }

    fn remaining(&self) -> u32 {
        self.deadline.map_or(INFINITE, |due| {
            // Round up so the message loop does not spin before a transition.
            due.saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .min(u128::from(INFINITE - 1)) as u32
        })
    }
}

/// One Neovim session's windows and drawing state.
struct SessionState {
    session: Arc<SessionHandle>,
    /// Timing origin: process start, or when the Resident Host got the request.
    origin: Instant,
    /// `None` until the GPU device is ready (normal mode only).
    ctx: Option<Rc<GraphicsContext>>,
    windows: HashMap<WindowId, WindowRecord>,
    browser: Box<dyn BrowserHostBridge>,
    gfx: Gfx,
    /// Window and browser work that needs the GPU, in arrival order.
    deferred: Vec<Core>,
    snapshot: Arc<RenderSnapshot>,
    banner: Option<StatusBanner>,
    ime_generation: u64,
    startup: StartupConfig,
    first_drawn: bool,
    first_drawn_at: Option<Instant>,
    idle_settled: bool,
    idle_presents: u64,
    /// `--bench-keys` with `--bench-auto-exit-ms`.
    key_probe: Option<KeyProbe>,
    /// The browser that received a button press keeps the drag until release.
    browser_capture: Option<BrowserId>,
    /// Last observed focused browser id, so focus transitions mark the overlay dirty.
    last_focused_browser: Option<BrowserId>,
    blink: CursorBlink,
    /// Active link-hint badges rendered on the overlay layer per browser.
    browser_hints: HashMap<BrowserId, Vec<BrowserHintBadge>>,
    quit: bool,
    exit_reason: Option<String>,
    error: Option<Error>,
    /// Normal mode prints timings; the Resident Host reports them instead.
    print_timings: bool,
    /// A `--wait` client waiting for this session to end.
    reply: Option<SyncSender<DaemonResponse>>,
}

/// `--bench-keys`: press `j` at the first frame and again once Neovim is
/// idle, timing each press until a frame shows the cursor moved.
#[derive(Default)]
struct KeyProbe {
    presses: u8,
    /// The press being timed, where the cursor was then and whether the
    /// window was in the foreground (Windows delays background frames).
    pending: Option<(Instant, Option<GridCursor>, bool)>,
}

/// When the idle press goes out, after the first frame.
const IDLE_KEY_DELAY: Duration = Duration::from_millis(1000);

fn dimensions(size: SizeU, cell: CellMetrics) -> (u32, u32) {
    (
        (size.width as f32 / cell.cell_width).floor().max(1.) as u32,
        (size.height as f32 / cell.line_height).floor().max(1.) as u32,
    )
}
fn print_timings(json: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{json}");
    let _ = out.flush();
}
fn post(target: isize, message: u32) {
    if target != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(target as _)), message, WPARAM(0), LPARAM(0));
        }
    }
}

impl SessionState {
    /// Size Neovim's grid for the shown main window and start tracking it.
    /// With `ctx`, the window gets its surfaces at once. `session_dpi` is the
    /// DPI the session was started with (its attach hint's, or the default).
    #[allow(clippy::too_many_arguments)]
    fn open(
        session: Arc<SessionHandle>,
        origin: Instant,
        startup: StartupConfig,
        hwnd: HWND,
        mut shaper: DirectWriteShaper,
        ctx: Option<Rc<GraphicsContext>>,
        print_timings: bool,
        session_dpi: DpiScale,
    ) -> Result<Self> {
        let dpi = window::dpi(hwnd);
        let size = window::client(hwnd)?;
        let (cols, rows) = dimensions(size, shaper.primary_cell_metrics(FontRole::Editor, dpi));
        if dpi != session_dpi {
            session.send(Command::DpiChanged { dpi });
        }
        session.send(Command::InitialGridSize { cols, rows });
        window::set_default_target(hwnd, Some((WindowId::MAIN, 1, 1)));
        // Inert until the first browser request: no WebView2 work at startup.
        let sink = session.clone();
        let key_probe =
            (startup.bench_keys && startup.bench_auto_exit_ms.is_some()).then(KeyProbe::default);
        let mut state = Self {
            session,
            origin,
            ctx: None,
            windows: HashMap::from([(
                WindowId::MAIN,
                WindowRecord::pending(hwnd, 1, (cols, rows), 1),
            )]),
            browser: Box::new(WebView2Host::new(Rc::new(move |c| {
                sink.send(c);
            }))),
            gfx: Gfx::pending(shaper),
            deferred: Vec::new(),
            snapshot: Arc::default(),
            banner: None,
            ime_generation: 1,
            startup,
            first_drawn: false,
            first_drawn_at: None,
            idle_settled: false,
            idle_presents: 0,
            key_probe,
            browser_capture: None,
            last_focused_browser: None,
            blink: CursorBlink::default(),
            browser_hints: HashMap::new(),
            quit: false,
            exit_reason: None,
            error: None,
            print_timings,
            reply: None,
        };
        if let Some(ctx) = ctx {
            state.on_gpu_ready(ctx)?;
        }
        Ok(state)
    }

    /// Create surfaces and the renderer, then replay deferred GPU work.
    fn on_gpu_ready(&mut self, ctx: Rc<GraphicsContext>) -> Result<()> {
        for win in self.windows.values_mut() {
            let size = window::client(win.hwnd)?;
            win.surface = Surface(Some(WindowSurface::new(&ctx, win.hwnd, size)?));
            win.invalidate();
        }
        self.gfx.upgrade(&ctx)?;
        self.ctx = Some(ctx);
        self.session.record_gpu_ready();
        for event in std::mem::take(&mut self.deferred) {
            self.core_event(event)?;
        }
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            self.resize(id, false)?;
        }
        self.sync_browsers();
        Ok(())
    }

    /// Move every window to the hardware device `ctx`, which shares the
    /// current context's DirectComposition device. Each window shows a
    /// complete frame drawn on the new device before its visuals switch, so
    /// nothing flickers, and none of it counts as a present (NFR-4
    /// `idle_presents`). If a window cannot move, the windows already moved
    /// go back to the current device and this returns `false`.
    fn on_gpu_promoted(&mut self, ctx: Rc<GraphicsContext>) -> Result<bool> {
        let Some(old) = self.ctx.clone() else {
            self.on_gpu_ready(ctx)?;
            return Ok(true);
        };
        self.gfx.rebind(&ctx)?;
        let ids: Vec<_> = self.windows.keys().copied().collect();
        let mut resized = Vec::new();
        for (i, &id) in ids.iter().enumerate() {
            match self.promote_window(id, &ctx) {
                Ok(true) => resized.push(id),
                Ok(false) => {}
                Err(e) => {
                    log::info!("Staying on WARP: moving window {id:?} failed: {e}");
                    self.gfx.rebind(&old)?;
                    for &done in &ids[..i] {
                        self.promote_window(done, &old)?;
                    }
                    return Ok(false);
                }
            }
        }
        self.ctx = Some(ctx.clone());
        for id in resized {
            self.browser.on_window_resized(id, &ctx);
            self.resize(id, false)?;
        }
        self.session.record_hw_gpu_ready();
        Ok(true)
    }

    /// One window's part of [`SessionState::on_gpu_promoted`]. Returns
    /// whether the drawable size changed (the window was resized but had not
    /// handled it yet).
    fn promote_window(&mut self, id: WindowId, ctx: &GraphicsContext) -> Result<bool> {
        let focused_browser = self.focused_browser_rect(id);
        let browser_hints: Vec<(RectF, &[BrowserHintBadge])> = self
            .snapshot
            .browsers
            .iter()
            .filter(|b| b.window_id == id)
            .filter_map(|b| {
                let badges = self.browser_hints.get(&b.browser_id)?;
                (!badges.is_empty()).then_some((b.rect, badges.as_slice()))
            })
            .collect();
        let has_content = self.snapshot.generation != 0 || self.banner.is_some();
        let renderer = self.gfx.renderer.as_mut().ok_or(Error::from(E_FAIL))?;
        let win = self.windows.get_mut(&id).unwrap();
        let Some(surface) = win.surface.get_mut() else {
            return Ok(false);
        };
        let old_size = surface.size();
        let client = window::client(win.hwnd).unwrap_or_default();
        let minimized =
            client.width == 0 || client.height == 0 || unsafe { IsIconic(win.hwnd) }.as_bool();
        // A minimized window keeps its size for when it is restored.
        let size = if minimized { old_size } else { client };
        let cell = renderer
            .fonts
            .primary_cell_metrics(FontRole::Editor, win.dpi);
        let frame = Frame {
            snapshot: &self.snapshot,
            cursors_visible: !self.blink.hidden,
            view: View::new(id, size, cell, self.snapshot.cell_metrics),
            preedit: &win.ime.last_preedit,
            banner: self.banner.as_ref().filter(|_| id == WindowId::MAIN),
            focused_browser,
            browser_hints,
        };
        let info = &mut win.overlay;
        let drawn = surface.promote(ctx, size, |staged| {
            if has_content {
                renderer.render_staged(staged, &frame, info)?;
            }
            Ok(has_content)
        })?;
        if !drawn {
            win.invalidate();
        }
        Ok(size != old_size)
    }

    fn id(&self, hwnd: HWND) -> Option<WindowId> {
        self.windows
            .iter()
            .find_map(|(id, win)| (win.hwnd == hwnd).then_some(*id))
    }
    fn view(&mut self, id: WindowId) -> View {
        let win = &self.windows[&id];
        let cell = self
            .gfx
            .fonts()
            .primary_cell_metrics(FontRole::Editor, win.dpi);
        View::new(id, win.size(), cell, self.snapshot.cell_metrics)
    }
    fn focused_browser_rect(&self, id: WindowId) -> Option<RectF> {
        let focused = self.browser.has_focus()?;
        self.snapshot
            .browsers
            .iter()
            .find(|b| b.browser_id == focused && b.window_id == id)
            .map(|b| b.rect)
    }

    /// Refreshes every window's core-to-physical scale and lets embedded
    /// browsers follow the committed layout.
    fn sync_browsers(&mut self) {
        for id in self.windows.keys().copied().collect::<Vec<_>>() {
            let scale = self.view(id).scale();
            self.windows.get_mut(&id).unwrap().scale = scale;
        }
        if let Some(ctx) = &self.ctx {
            self.browser
                .on_snapshot_updated(&self.snapshot, &self.windows, ctx);
        }
    }
    fn resize(&mut self, id: WindowId, force: bool) -> Result<()> {
        let win = self.windows.get_mut(&id).unwrap();
        let size = window::client(win.hwnd)?;
        win.minimized =
            size.width == 0 || size.height == 0 || unsafe { IsIconic(win.hwnd) }.as_bool();
        if win.minimized {
            return Ok(());
        }
        if let (Some(ctx), Some(surface)) = (&self.ctx, win.surface.get_mut())
            && (force || size != surface.size())
        {
            surface.resize(ctx, size)?;
            win.invalidate();
            self.browser.on_window_resized(id, ctx);
        }
        let cell = self
            .gfx
            .fonts()
            .primary_cell_metrics(FontRole::Editor, win.dpi);
        let (cols, rows) = dimensions(size, cell);
        if force || win.requested != (cols, rows) {
            self.session.send(Command::ResizeGrid {
                grid_id: win.grid,
                cols,
                rows,
            });
            win.requested = (cols, rows);
        }
        Ok(())
    }

    fn directive(&mut self, d: ImeDirective) {
        match d {
            ImeDirective::SetOpenStatus(open) => {
                let hwnd = unsafe { GetFocus() };
                if self.browser.has_focus().is_none() && self.id(hwnd).is_some() {
                    ime::set_open_status(hwnd, open);
                }
            }
            ImeDirective::CompleteComposition { window, generation } => {
                if let Some(win) = self.windows.get(&window)
                    && win.ime.in_composition
                    && win.ime.last_preedit.generation == generation
                {
                    ime::complete_composition(win.hwnd);
                    self.events();
                }
            }
            ImeDirective::CancelComposition { window } => {
                if let Some(win) = self.windows.get_mut(&window) {
                    win.cancel();
                }
            }
            ImeDirective::SetGeneration(generation) => {
                self.ime_generation = generation;
                for (&id, win) in &mut self.windows {
                    if win.ime.generation != generation {
                        win.cancel();
                        win.ime.generation = generation;
                    }
                    window::set_default_target(win.hwnd, Some((id, win.grid, generation)));
                }
            }
        }
    }

    fn drain_core(&mut self) -> Result<()> {
        for event in self.session.drain_events() {
            self.core_event(event)?;
        }
        Ok(())
    }

    fn core_event(&mut self, event: Core) -> Result<()> {
        match event {
            // Windows and browsers need surfaces: keep them, in order, for
            // when the GPU is ready.
            event @ (Core::ExternalWindowOpen { .. }
            | Core::ExternalWindowClose { .. }
            | Core::BrowserAction(_))
                if self.ctx.is_none() =>
            {
                self.deferred.push(event);
            }
            Core::Attached { generation, .. } => {
                log::debug!("Attached to Neovim generation {generation}")
            }
            Core::RedrawReady { snapshot, .. } => {
                // `guifont` often restates the configured font at startup;
                // only a real change needs a relayout and a new frame.
                let mut font_changed = false;
                let fonts = self.gfx.fonts();
                for (role, spec) in &snapshot.font_changes {
                    if fonts.font_spec(*role) != Some(spec) {
                        fonts.set_font_spec(*role, spec.clone());
                        font_changed = true;
                    }
                }
                self.banner = snapshot.banner.clone();
                let browser_overlay_changed = (self.browser.has_focus().is_some()
                    || !self.browser_hints.is_empty())
                    && self.snapshot.browsers != snapshot.browsers;
                for (&id, win) in &mut self.windows {
                    win.dirty.base |= font_changed || changed(&self.snapshot, &snapshot, id, false);
                    win.dirty.overlay |= font_changed
                        || browser_overlay_changed
                        || changed(&self.snapshot, &snapshot, id, true)
                        || (win.ime.in_composition && win.dirty.base);
                }
                self.blink.reset |= self.snapshot.cursor != snapshot.cursor
                    || self.snapshot.mode_idx != snapshot.mode_idx
                    || self.snapshot.cursor_style() != snapshot.cursor_style()
                    || self.snapshot.generation != snapshot.generation
                    || !Arc::ptr_eq(&self.snapshot.multicursors, &snapshot.multicursors);
                self.snapshot = snapshot;
                if font_changed {
                    // The core re-measured this flush; only a change in
                    // cols/rows needs a resize request.
                    for id in self.windows.keys().copied().collect::<Vec<_>>() {
                        self.resize(id, false)?;
                    }
                }
                if self.first_drawn
                    && !self.idle_settled
                    && self.snapshot.lua_settled
                    && !self.windows.values().any(|w| w.dirty.any())
                {
                    self.idle_settled = true;
                }
                self.sync_browsers();
            }
            Core::ExternalWindowOpen {
                window_id,
                grid_id,
                winid,
                cols,
                rows,
            } => {
                let ctx = self.ctx.clone().expect("deferred until the GPU is ready");
                let dpi = self.windows[&WindowId::MAIN].dpi;
                let cell = self.gfx.fonts().primary_cell_metrics(FontRole::Editor, dpi);
                let size = SizeU {
                    width: (cols as f32 * cell.cell_width) as u32,
                    height: (rows as f32 * cell.line_height) as u32,
                };
                let hwnd = window::create(&format!("vima — {winid}"), size, dpi)?;
                let surface = WindowSurface::new(&ctx, hwnd, window::client(hwnd)?)?;
                window::set_default_target(hwnd, Some((window_id, grid_id, self.ime_generation)));
                self.windows.insert(
                    window_id,
                    WindowRecord::new(hwnd, surface, grid_id, (cols, rows), self.ime_generation),
                );
                self.sync_browsers();
            }
            Core::ExternalWindowClose { window_id } => {
                if let Some(mut win) = self.windows.remove(&window_id) {
                    win.cancel();
                    self.browser.on_window_closed(window_id);
                    unsafe {
                        DestroyWindow(win.hwnd)?;
                    }
                }
            }
            Core::ImeDirective(d) => self.directive(d),
            Core::BrowserAction(action) => {
                if matches!(action, BrowserHostAction::Blur) {
                    self.browser_capture = None;
                }
                let mut hints_changed = false;
                match &action {
                    BrowserHostAction::SetHints { id, badges } => {
                        if badges.is_empty() {
                            hints_changed = self.browser_hints.remove(id).is_some();
                        } else {
                            self.browser_hints.insert(*id, badges.clone());
                            hints_changed = true;
                        }
                    }
                    BrowserHostAction::Close { id }
                    | BrowserHostAction::Hide { id }
                    | BrowserHostAction::Detach { id }
                    | BrowserHostAction::Navigate { id, .. }
                    | BrowserHostAction::Reload { id }
                    | BrowserHostAction::GoBack { id }
                    | BrowserHostAction::GoForward { id }
                    | BrowserHostAction::Scroll { id, .. }
                    | BrowserHostAction::ScrollTo { id, .. }
                    | BrowserHostAction::ActivateHint { id, .. } => {
                        hints_changed = self.browser_hints.remove(id).is_some();
                    }
                    _ => {}
                }
                if hints_changed {
                    for win in self.windows.values_mut() {
                        win.dirty.overlay = true;
                    }
                }
                if let BrowserHostAction::Hide { id } | BrowserHostAction::Close { id } = action
                    && self.browser_capture == Some(id)
                {
                    self.browser_capture = None;
                }
                if matches!(action, BrowserHostAction::Focus { .. }) {
                    let active_hwnds: Vec<HWND> = self
                        .windows
                        .values()
                        .filter(|w| w.ime.in_composition)
                        .map(|w| w.hwnd)
                        .collect();
                    if !active_hwnds.is_empty() {
                        for hwnd in active_hwnds {
                            ime::complete_composition(hwnd);
                        }
                        self.events();
                    }
                }
                let ctx = self
                    .ctx
                    .as_deref()
                    .expect("deferred until the GPU is ready");
                self.browser.handle_action(action, &self.windows, ctx);
            }
            Core::StatusBanner(banner) => {
                self.banner = banner;
                self.windows.get_mut(&WindowId::MAIN).unwrap().dirty.overlay = true;
            }
            Core::TitleChanged(title) => unsafe {
                let title = if title.is_empty() { "vima" } else { &title };
                SetWindowTextW(self.windows[&WindowId::MAIN].hwnd, &HSTRING::from(title))?;
            },
            Core::SessionExited { reason } => {
                if let Some(reason) = &reason {
                    eprintln!("vima: {reason}");
                }
                self.exit_reason = reason;
                self.quit = true;
            }
        }
        Ok(())
    }

    fn paint(&mut self) -> Result<()> {
        let (Some(ctx), Some(renderer)) = (&self.ctx, self.gfx.renderer.as_mut()) else {
            return Ok(()); // Nothing can be drawn before the GPU is ready.
        };
        let focused_id = self.browser.has_focus();
        let mut presented = false;
        for (&id, win) in &mut self.windows {
            if !win.dirty.any()
                || win.minimized
                || (self.snapshot.generation == 0 && self.banner.is_none())
            {
                continue;
            }
            let Some(surface) = win.surface.get_mut() else {
                continue;
            };
            let focused_browser = focused_id.and_then(|fid| {
                self.snapshot
                    .browsers
                    .iter()
                    .find(|b| b.browser_id == fid && b.window_id == id)
                    .map(|b| b.rect)
            });
            let browser_hints: Vec<(RectF, &[BrowserHintBadge])> = self
                .snapshot
                .browsers
                .iter()
                .filter(|b| b.window_id == id)
                .filter_map(|b| {
                    let badges = self.browser_hints.get(&b.browser_id)?;
                    (!badges.is_empty()).then_some((b.rect, badges.as_slice()))
                })
                .collect();
            let cell = renderer
                .fonts
                .primary_cell_metrics(FontRole::Editor, win.dpi);
            let frame = Frame {
                snapshot: &self.snapshot,
                cursors_visible: !self.blink.hidden,
                view: View::new(id, surface.size(), cell, self.snapshot.cell_metrics),
                preedit: &win.ime.last_preedit,
                banner: self.banner.as_ref().filter(|_| id == WindowId::MAIN),
                focused_browser,
                browser_hints,
            };
            let before = surface.present_count;
            if renderer.render(ctx, surface, &frame, win.dirty, &mut win.overlay)? {
                let count = surface.present_count - before;
                if self.idle_settled {
                    self.idle_presents += count;
                }
                presented |= id == WindowId::MAIN && count != 0 && self.snapshot.generation > 0;
                win.dirty = Damage::default();
                unsafe {
                    let _ = ValidateRect(Some(win.hwnd), None);
                }
                if let Some(rect) = win.overlay.candidate {
                    ime::set_candidate_window(win.hwnd, rect);
                }
            }
        }
        if presented && !self.first_drawn {
            self.first_drawn = true;
            self.first_drawn_at = Some(Instant::now());
            self.session.record_first_present();
            if self.print_timings
                && self.startup.log_startup_timings
                && self.startup.bench_auto_exit_ms.is_none()
            {
                print_timings(&self.session.startup_timings().to_json_line());
            }
        }
        self.probe_keys(presented);
        // A frame still waiting for its swap chain is startup output, not an
        // idle present (the Resident Host draws before Neovim settles).
        let pending = self.windows.values().any(|w| w.dirty.any() && !w.minimized);
        if self.first_drawn
            && !self.idle_settled
            && !pending
            && (self.snapshot.lua_settled
                || self
                    .first_drawn_at
                    .is_some_and(|t| t.elapsed() >= Duration::from_millis(250)))
        {
            self.idle_settled = true;
        }
        Ok(())
    }

    fn probe_keys(&mut self, presented: bool) {
        let idle_due = self.idle_key_due().is_some_and(|left| left.is_zero());
        let Some(probe) = &mut self.key_probe else {
            return;
        };
        let cursor = self.snapshot.cursor;
        if let Some((sent, before, foreground)) = probe.pending {
            if presented && cursor != before {
                self.session
                    .record_key_shown(probe.presses == 2, sent, foreground);
                probe.pending = None;
            }
            return;
        }
        let due = match probe.presses {
            0 => self.first_drawn,
            1 => idle_due,
            _ => false,
        };
        if due {
            let hwnd = self.windows[&WindowId::MAIN].hwnd;
            // Through the window's message queue, like a typed key.
            let foreground = unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CHAR, WPARAM('j' as usize), LPARAM(1));
                GetForegroundWindow() == hwnd
            };
            probe.presses += 1;
            probe.pending = Some((Instant::now(), cursor, foreground));
        }
    }

    /// Time left until the idle key press, once it is the next one.
    fn idle_key_due(&self) -> Option<Duration> {
        let probe = self.key_probe.as_ref()?;
        let drawn = self.first_drawn_at?;
        (probe.presses == 1 && probe.pending.is_none())
            .then(|| IDLE_KEY_DELAY.saturating_sub(drawn.elapsed()))
    }

    fn mouse(&mut self, id: WindowId, mut mouse: MouseEvent) {
        let win = self.windows.get_mut(&id).unwrap();
        if mouse.action == MouseAction::Press {
            unsafe {
                let _ = SetCapture(win.hwnd);
            }
            if let Some(&(action, _)) = win
                .overlay
                .buttons
                .iter()
                .find(|(_, r)| r.contains(mouse.x, mouse.y))
            {
                win.button_down = true;
                match action {
                    BannerAction::Retry => {
                        self.session.send(Command::RetryRestart);
                    }
                    BannerAction::Exit => self.quit = true,
                }
                return;
            }
            if win.ime.in_composition {
                ime::complete_composition(win.hwnd);
                self.events();
            }
        } else if mouse.action == MouseAction::Release {
            unsafe {
                let _ = ReleaseCapture();
            }
            if std::mem::take(&mut win.button_down) {
                return;
            }
        }
        let view = self.view(id);
        let (x, y) = view.to_core(mouse.x, mouse.y);
        let (sx, sy) = view.scale();
        // A browser that took the press keeps the drag until release.
        let captured = self.browser_capture.and_then(|browser_id| {
            let rect = self
                .snapshot
                .browsers
                .iter()
                .find(|b| b.browser_id == browser_id && b.window_id == id)?
                .rect;
            Some((browser_id, x - rect.x, y - rect.y))
        });
        let target = captured.or_else(|| match hit_test(&self.snapshot, id, x, y) {
            Some(HitTarget::Browser {
                browser_id,
                local_x,
                local_y,
            }) => Some((browser_id, local_x, local_y)),
            _ => None,
        });
        if mouse.action == MouseAction::Release {
            self.browser_capture = None;
        }
        if let Some((browser_id, local_x, local_y)) = target {
            let mut local = mouse;
            local.x = local_x * sx;
            local.y = local_y * sy;
            if self.browser.forward_mouse(browser_id, local) {
                if mouse.action == MouseAction::Press {
                    self.browser_capture = Some(browser_id);
                }
                return;
            }
        } else {
            self.browser.mouse_outside();
            if mouse.action == MouseAction::Press && self.browser.has_focus().is_some() {
                // Clicking Neovim takes keyboard and IME back from WebView2.
                self.browser.blur();
                unsafe {
                    let _ = SetFocus(Some(self.windows[&id].hwnd));
                }
            }
        }
        if mouse.action != MouseAction::Move {
            mouse.x = x;
            mouse.y = y;
            self.session.send(mouse.command(id));
        }
    }

    fn on_event(&mut self, hwnd: HWND, event: Event) -> Result<()> {
        let Some(id) = self.id(hwnd) else {
            return Ok(());
        };
        let win = self.windows.get_mut(&id).unwrap();
        match event {
            Event::Size => self.resize(id, false)?,
            Event::Dpi(dpi) => {
                win.dpi = dpi;
                if id == WindowId::MAIN {
                    self.session.send(Command::DpiChanged { dpi });
                }
                self.browser.on_dpi_changed(id, dpi);
                self.resize(id, true)?;
                self.sync_browsers();
            }
            Event::Move => {
                if let Some(rect) = win.overlay.candidate {
                    ime::set_candidate_window(hwnd, rect);
                }
            }
            Event::Paint => win.invalidate(),
            Event::Focus => {
                self.session.send(Command::WindowFocused { window_id: id });
            }
            Event::Blur(next) => {
                win.chars = Default::default();
                if win.ime.in_composition {
                    if self.id(next).is_some() {
                        ime::complete_composition(hwnd);
                    } else {
                        self.windows.get_mut(&id).unwrap().cancel();
                        self.session.send(Command::ImeKillFocus);
                    }
                }
            }
            Event::Close => {
                if win.ime.in_composition {
                    ime::complete_composition(hwnd);
                    self.events();
                }
                self.session
                    .send(Command::WindowCloseRequested { window_id: id });
            }
            Event::Char(unit, count) => {
                if self.browser.has_focus().is_none()
                    && !win.ime.in_composition
                    && let Some(text) = win.chars.push(unit)
                {
                    self.session.send(Command::KeyInput {
                        text: text.repeat(count.into()),
                    });
                }
            }
            Event::Mouse(mouse) => self.mouse(id, mouse),
            Event::ImeStart => {
                if self.browser.has_focus().is_some() {
                    return Ok(());
                }
                let grid = self
                    .snapshot
                    .cursor
                    .filter(|c| {
                        self.snapshot
                            .window_grids
                            .get(&id)
                            .is_some_and(|v| v.contains(&c.grid))
                    })
                    .map_or(win.grid, |c| c.grid);
                let generation = win.ime.generation;
                window::set_target(hwnd, Some((id, grid, generation)));
                win.ime.in_composition = true;
                win.ime.last_preedit = PreeditState {
                    active: true,
                    target_window: id,
                    target_grid: grid,
                    generation,
                    ..Default::default()
                };
                self.session
                    .send(Command::ImePreedit(win.ime.last_preedit.clone()));
                win.dirty.overlay = true;
            }
            Event::ImeUpdate(result, generation) => {
                if win.ime.generation != generation {
                    return Ok(());
                }
                if let Some(text) = result.result_text
                    && self.browser.has_focus().is_none()
                {
                    self.session.send(Command::ImeCommit { text, generation });
                }
                if win.ime.in_composition
                    && let Some(state) = result.preedit
                {
                    win.ime.last_preedit = state;
                    self.session
                        .send(Command::ImePreedit(win.ime.last_preedit.clone()));
                    win.dirty.overlay = true;
                }
            }
            Event::ImeEnd => {
                window::set_target(hwnd, None);
                if win.ime.in_composition {
                    win.ime.clear();
                    self.session
                        .send(Command::ImePreedit(win.ime.last_preedit.clone()));
                    win.dirty.overlay = true;
                }
            }
        }
        Ok(())
    }
    /// Handle queued window events for this session's windows only.
    fn events(&mut self) {
        while let Some((hwnd, event)) = window::next_event_where(|h| self.id(h).is_some()) {
            if let Err(e) = self.on_event(hwnd, event) {
                self.error = Some(e);
                self.quit = true;
                break;
            }
        }
    }
    fn key(&mut self, msg: &MSG) -> bool {
        let Some(id) = self.id(msg.hwnd) else {
            return false;
        };
        self.blink.reset = true;
        let vk = VIRTUAL_KEY(msg.wParam.0 as u16);
        let mods = input::modifiers();
        if input::is_host_reserved_shortcut(vk, mods)
            || (self.browser.has_focus().is_some() && input::is_browser_focus_escape(vk, mods))
        {
            self.reserved_shortcut(id, vk);
            return true;
        }
        // While WebView2 has focus it owns keys and IME (FR-4).
        if self.browser.has_focus().is_some() || vk == VK_PROCESSKEY {
            return false;
        }
        let composing = self.windows[&id].ime.in_composition;
        if let Some(text) = input::key_chord(vk, mods, composing) {
            self.session.send(Command::KeyInput {
                text: text.repeat((msg.lParam.0 as u16).max(1).into()),
            });
            true
        } else {
            false
        }
    }

    /// Alt+F4 closes the OS window; Ctrl+\ returns focus from an embedded
    /// browser back to Neovim; Ctrl+Shift+D detaches the current Neovim
    /// window or re-attaches a detached one. Also used for shortcuts that
    /// WebView2 reported through `AcceleratorKeyPressed`.
    fn reserved_shortcut(&mut self, id: WindowId, vk: VIRTUAL_KEY) {
        let hwnd = self.windows[&id].hwnd;
        if vk == VK_F4 {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        if matches!(vk, VK_OEM_5 | VK_OEM_102) {
            self.browser_capture = None;
            self.browser.blur();
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            return;
        }
        if self.browser.has_focus().is_some() {
            self.browser_capture = None;
            self.browser.blur();
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
        if self.windows[&id].ime.in_composition {
            ime::complete_composition(hwnd);
            self.events();
        }
        if id == WindowId::MAIN {
            self.session.send(Command::KeyInput {
                text: "<C-\\><C-N>:VimaDetachWindow<CR>".into(),
            });
        } else {
            self.session
                .send(Command::WindowCloseRequested { window_id: id });
        }
    }

    fn update_blink(&mut self) {
        let snap = &self.snapshot;
        let style = snap.cursor_style().filter(|_| snap.cursor.is_some());
        // Avoid querying Win32 focus on every tick when blinking is disabled.
        let style = style.filter(|m| {
            if !m.blinks() {
                return false;
            }
            let focus = unsafe { GetFocus() };
            self.windows
                .values()
                .any(|win| win.hwnd == focus && !win.minimized && !win.ime.in_composition)
                && self.browser.has_focus().is_none()
        });
        if self.blink.update(Instant::now(), style) {
            for surface in &snap.surfaces {
                if (snap.cursor.is_some_and(|c| c.grid == surface.grid_id)
                    || snap.multicursor(surface.winid).is_some())
                    && let Some(win) = self.windows.get_mut(&surface.window_id)
                {
                    if surface.layer == SurfaceLayer::Float {
                        win.dirty.overlay = true;
                    } else {
                        win.dirty.base = true;
                    }
                }
            }
        }
    }

    /// Everything after core events and window input in a tick.
    fn tick_after_input(&mut self) -> Result<()> {
        self.browser.poll();
        for (hwnd, vk) in self.browser.take_reserved_keys() {
            if let Some(id) = self.id(hwnd) {
                self.reserved_shortcut(id, vk);
            }
        }
        let focused = self.browser.has_focus();
        if focused != self.last_focused_browser {
            self.last_focused_browser = focused;
            for win in self.windows.values_mut() {
                win.dirty.overlay = true;
            }
        }
        self.update_blink();
        self.paint()?;
        if self.remaining() == 0 {
            self.quit = true;
        }
        Ok(())
    }
    fn remaining(&self) -> u32 {
        let wake = |left: Duration| left.as_millis().min(u128::from(INFINITE - 1)) as u32;
        let exit = self.startup.bench_auto_exit_ms.map_or(INFINITE, |ms| {
            wake(Duration::from_millis(ms).saturating_sub(self.origin.elapsed()))
        });
        self.idle_key_due()
            .map_or(exit, |left| exit.min(wake(left)))
    }
    fn waiting(&self) -> impl Iterator<Item = HANDLE> + '_ {
        self.windows
            .values()
            .filter(|w| {
                w.dirty.any()
                    && !w.minimized
                    && (self.snapshot.generation != 0 || self.banner.is_some())
            })
            .filter_map(|w| w.surface.get())
            .flat_map(WindowSurface::waitable_handles)
    }

    /// Tear down windows, browsers and the session thread. Returns the
    /// startup timings line when the launch asked for one.
    fn close(self) -> (Option<String>, Option<String>, Option<Error>) {
        let Self {
            session,
            mut windows,
            mut browser,
            startup,
            idle_presents,
            key_probe,
            exit_reason,
            error,
            print_timings: print,
            reply,
            ..
        } = self;
        // Key presses draw frames, so idle frames are only counted without them.
        if startup.bench_auto_exit_ms.is_some() && key_probe.is_none() {
            session.record_idle_presents(idle_presents);
        }
        let timings = (startup.bench_auto_exit_ms.is_some() || startup.log_startup_timings)
            .then(|| session.startup_timings().to_json_line());
        if print && startup.bench_auto_exit_ms.is_some() {
            print_timings(timings.as_deref().unwrap_or_default());
        }
        log::info!(
            "WebView2 initialized during this session: {}",
            browser.is_initialized()
        );
        // Close browsers first so embedded ones are not detached into new windows.
        browser.shutdown();
        for (id, win) in windows.drain() {
            browser.on_window_closed(id);
            unsafe {
                let _ = DestroyWindow(win.hwnd);
            }
        }
        // The browser's command sink holds the other session reference.
        drop(browser);
        if let Some(session) = Arc::into_inner(session) {
            session.shutdown();
        }
        let reason = exit_reason.or_else(|| error.as_ref().map(ToString::to_string));
        if let Some(reply) = reply {
            let _ = reply.send(DaemonResponse::Exited {
                timings: timings.clone(),
                reason: reason.clone(),
            });
        }
        (timings, reason, error)
    }
}

// Compare committed snapshots, ignoring RPC flushes which only repeat state.
// A moved/removed surface invalidates its old HWND as well as its new one.
fn changed(old: &RenderSnapshot, new: &RenderSnapshot, id: WindowId, overlay: bool) -> bool {
    let on_window = |s: &&gui_core::input::GridSurface| {
        s.window_id == id && (s.layer == SurfaceLayer::Float) == overlay
    };
    let cursor = |snap: &RenderSnapshot| {
        snap.cursor.filter(|c| {
            snap.surfaces
                .iter()
                .filter(on_window)
                .any(|s| s.grid_id == c.grid)
        })
    };
    let popup = |snap: &RenderSnapshot| snap.popupmenu.as_ref().is_some_and(|p| p.window_id == id);
    old.generation != new.generation
        || old.cell_metrics != new.cell_metrics
        || old.default_colors != new.default_colors
        || cursor(old) != cursor(new)
        || (!Arc::ptr_eq(&old.multicursors, &new.multicursors)
            && new
                .surfaces
                .iter()
                .filter(on_window)
                .any(|s| old.multicursor(s.winid) != new.multicursor(s.winid)))
        || (old.cursor_style() != new.cursor_style()
            && (cursor(new).is_some()
                || new
                    .surfaces
                    .iter()
                    .filter(on_window)
                    .any(|s| new.multicursor(s.winid).is_some())))
        || (overlay && id == WindowId::MAIN && old.banner != new.banner)
        || (overlay
            && (popup(old) || popup(new))
            && (old.popupmenu != new.popupmenu
                || old.popupmenu_items != new.popupmenu_items
                || old.hl_table.groups != new.hl_table.groups))
        || old
            .surfaces
            .iter()
            .filter(on_window)
            .ne(new.surfaces.iter().filter(on_window))
        || new.surfaces.iter().filter(on_window).any(|s| {
            let lookup = |snap: &RenderSnapshot| snap.grids.get(&s.grid_id).map(|g| g.version);
            lookup(old) != lookup(new)
        })
}

/// The Resident Host's IPC and shared resources.
struct Resident {
    server: DaemonServer,
    dwrite: SharedDirectWrite,
    msg_hwnd: HWND,
    started: Instant,
}

/// Every session on the UI thread plus what they share.
struct Host {
    /// Shared by all sessions; `None` while the worker creates the device.
    ctx: Option<Rc<GraphicsContext>>,
    gpu: Option<Receiver<Result<PreinitD3D11>>>,
    /// The hardware device that replaces the WARP bootstrap device.
    promote_gpu: Option<Receiver<Result<PreinitD3D11>>>,
    promote_started: bool,
    /// Where the promotion worker posts [`window::WM_APP_GPU_PROMOTE`].
    promote_target: Arc<AtomicIsize>,
    /// `--gpu auto` in normal mode: move from WARP to hardware once the
    /// first frame is up.
    want_promote: bool,
    sessions: Vec<SessionState>,
    resident: Option<Resident>,
    single: Option<DaemonServer>,
    /// Normal mode's temporary priority boost, released at the first frame
    /// (or dropped with the host on an early exit). Never in `--daemon`.
    startup_boost: Option<StartupBoost>,
    quit: bool,
    error: Option<Error>,
}

impl Host {
    fn session_for(&mut self, hwnd: HWND) -> Option<&mut SessionState> {
        self.sessions.iter_mut().find(|s| s.id(hwnd).is_some())
    }

    /// Finish GPU setup once the worker's device arrives. Polled every tick,
    /// so a `WM_APP_GPU_READY` posted before the window existed is not needed.
    fn poll_gpu_ready(&mut self) -> Result<()> {
        let Some(rx) = &self.gpu else {
            return Ok(());
        };
        let pre = match rx.try_recv() {
            Ok(pre) => pre?,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => return Err(Error::from(E_FAIL)),
        };
        self.gpu = None;
        let ctx = Rc::new(GraphicsContext::from_d3d11(pre)?);
        for state in &mut self.sessions {
            state.on_gpu_ready(ctx.clone())?;
        }
        self.ctx = Some(ctx);
        Ok(())
    }

    /// Start creating the hardware device once a session has shown its
    /// first frame on WARP. The worker runs below normal priority so it does
    /// not compete with the UI and Neovim threads.
    fn maybe_start_promotion(&mut self) {
        if !self.want_promote
            || self.promote_started
            || !self.ctx.as_ref().is_some_and(|c| c.is_warp())
            || !self.sessions.iter().any(|s| s.first_drawn)
        {
            return;
        }
        self.promote_started = true;
        let (tx, rx) = mpsc::channel();
        let target = self.promote_target.clone();
        let spawned = std::thread::Builder::new()
            .name("vima-gpu-promote".into())
            .spawn(move || {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
                let result = dcomp::create_d3d11_device(GpuPreference::Hardware).and_then(|pre| {
                    // Never auto-select an Intel adapter: its composition
                    // swap chains take hundreds of milliseconds on the UI
                    // thread. `--gpu hardware` still uses it.
                    if pre.is_intel() {
                        Err(Error::new(E_ABORT, "the default adapter is an Intel GPU"))
                    } else {
                        Ok(pre)
                    }
                });
                let _ = tx.send(result);
                post(target.load(Ordering::Acquire), window::WM_APP_GPU_PROMOTE);
            });
        match spawned {
            Ok(_) => self.promote_gpu = Some(rx),
            Err(e) => log::info!("Staying on WARP: no GPU promotion worker: {e}"),
        }
    }

    /// Swap every session to the hardware device once the worker has it.
    /// Any failure keeps the sessions running on WARP.
    fn poll_gpu_promote(&mut self) -> Result<()> {
        let Some(rx) = &self.promote_gpu else {
            return Ok(());
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Ok(()),
            Err(TryRecvError::Disconnected) => Err(Error::from(E_FAIL)),
        };
        self.promote_gpu = None;
        let Some(old) = self.ctx.clone() else {
            return Ok(());
        };
        let started = Instant::now();
        let ctx = match result
            .and_then(|pre| GraphicsContext::with_dcomp(pre, old.dcomp_device().clone()))
        {
            Ok(ctx) => Rc::new(ctx),
            Err(e) => {
                log::info!("Staying on WARP: hardware D3D11 device unavailable: {e}");
                return Ok(());
            }
        };
        let mut promoted = false;
        for state in &mut self.sessions {
            match state.on_gpu_promoted(ctx.clone()) {
                Ok(done) => promoted |= done,
                Err(e) => {
                    state.error = Some(e);
                    state.quit = true;
                }
            }
        }
        if promoted {
            log::info!(
                "Promoted rendering from WARP to the hardware D3D11 device in {:.1} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            self.ctx = Some(ctx);
        }
        Ok(())
    }

    fn poll_single(&self) {
        let Some(server) = &self.single else { return };
        // A second launch can arrive while the first is still attaching.
        let Some(state) = self.sessions.first().filter(|s| s.first_drawn && !s.quit) else {
            return;
        };
        let Some(win) = state.windows.get(&WindowId::MAIN) else {
            return;
        };
        while let Some(request) = server.try_recv() {
            let (paths, reply) = match request {
                DaemonRequest::Open { paths, reply } => (paths, reply),
                DaemonRequest::Launch { reply, .. }
                | DaemonRequest::Status { reply }
                | DaemonRequest::Stop { reply } => {
                    let _ = reply.send(DaemonResponse::Error("not a Resident Host".into()));
                    continue;
                }
            };
            unsafe {
                if IsIconic(win.hwnd).as_bool() {
                    let _ = ShowWindow(win.hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(win.hwnd);
            }
            if paths.is_empty() {
                let _ = reply.send(DaemonResponse::Launched);
                continue;
            }
            // Never wait for Neovim on the window thread. Pass filenames as
            // RPC data, including spaces, quotes and Ex metacharacters.
            let session = state.session.clone();
            std::thread::spawn(move || {
                let lua = r#"
                    local paths = ...
                    local first
                    for _, path in ipairs(paths) do
                        local buf = vim.fn.bufadd(path)
                        assert(buf > 0, 'Could not add ' .. path)
                        vim.bo[buf].buflisted = true
                        first = first or buf
                    end
                    vim.api.nvim_cmd({cmd='buffer', args={tostring(first)}, mods={hide=true}}, {})
                "#;
                let files = rmpv::Value::Array(paths.into_iter().map(Into::into).collect());
                let result = session.call_nvim(
                    "nvim_exec_lua",
                    vec![lua.into(), rmpv::Value::Array(vec![files])],
                    Duration::from_secs(10),
                );
                let _ = reply.send(match result {
                    Ok(_) => DaemonResponse::Launched,
                    Err(e) => DaemonResponse::Error(e),
                });
            });
        }
    }

    fn poll_daemon(&mut self) {
        let Some(resident) = &self.resident else {
            return;
        };
        let requests: Vec<_> = std::iter::from_fn(|| resident.server.try_recv()).collect();
        for request in requests {
            match request {
                DaemonRequest::Open { reply, .. } => {
                    let _ =
                        reply.send(DaemonResponse::Error("not a single-instance window".into()));
                }
                DaemonRequest::Launch {
                    received_at,
                    cwd,
                    args,
                    wait,
                    launcher_ipc_ms,
                    reply,
                } => {
                    if self.quit {
                        let _ = reply.send(DaemonResponse::Error(
                            "the Resident Host is stopping".into(),
                        ));
                        continue;
                    }
                    match self.launch(received_at, cwd, args, launcher_ipc_ms) {
                        Ok(mut state) => {
                            let _ = reply.send(DaemonResponse::Launched);
                            if wait {
                                state.reply = Some(reply);
                            }
                            self.sessions.push(state);
                        }
                        Err(e) => {
                            log::warn!("Resident Host launch failed: {e}");
                            let _ = reply.send(DaemonResponse::Error(e));
                        }
                    }
                }
                DaemonRequest::Status { reply } => {
                    let started = self.resident.as_ref().map(|r| r.started);
                    let _ = reply.send(DaemonResponse::Status(DaemonStatus {
                        pid: std::process::id(),
                        sessions: self.sessions.len() as u64,
                        webview2_sessions: self
                            .sessions
                            .iter()
                            .filter(|s| s.browser.is_initialized())
                            .count() as u64,
                        uptime_ms: started.map_or(0., |t| t.elapsed().as_secs_f64() * 1000.0),
                    }));
                }
                DaemonRequest::Stop { reply } => {
                    let _ = reply.send(DaemonResponse::Stopping);
                    self.quit = true;
                }
            }
        }
    }

    /// Start a session for a client's arguments, timed from `received_at`.
    fn launch(
        &mut self,
        received_at: Instant,
        cwd: PathBuf,
        args: Vec<String>,
        launcher_ipc_ms: Option<f64>,
    ) -> std::result::Result<SessionState, String> {
        let resident = self.resident.as_ref().expect("Resident Host");
        let mut cli = CliArgs::parse(args.into_iter().map(OsString::from))?;
        // Paths on the client's command line are relative to its directory.
        for path in [&mut cli.config_path, &mut cli.runtime_lua_dir]
            .into_iter()
            .flatten()
        {
            if path.is_relative() {
                *path = cwd.join(&*path);
            }
        }
        cli.cwd = Some(match cli.cwd {
            Some(dir) => cwd.join(dir),
            None => cwd,
        });
        cli.cache_dir = default_cache_dir();
        let mut config = cli.load_config()?;
        if config.startup.runtime_lua_dir.is_none() {
            config.startup.runtime_lua_dir = runtime_dir();
        }
        let startup = config.startup.clone();
        let font = config.font.clone();
        let shared = resident.dwrite.clone();
        let session_font = font.clone();
        let target = resident.msg_hwnd.0 as isize;
        // The warm system fonts measure the grid before the window exists,
        // so Neovim is attached as soon as it is spawned.
        let mut shaper = DirectWriteShaper::from_shared(resident.dwrite.clone(), font);
        let hint = attach_hint(&startup, &mut shaper);
        let session = Arc::new(SessionHandle::start_with_hint(
            received_at,
            config,
            cli,
            move || {
                let fonts = DirectWriteShaper::from_shared(shared.clone(), session_font.clone());
                Ok(Box::new(fonts) as Box<dyn FontMetrics + Send>)
            },
            move || post(target, window::WM_APP_REDRAW),
            Some(hint),
        ));
        if let Some(ms) = launcher_ipc_ms {
            session.set_launcher_ipc_ms(ms);
        }
        let hwnd = create_main_window(&startup).map_err(|e| e.to_string())?;
        // The client allowed this process to take the foreground for it.
        unsafe {
            let _ = SetForegroundWindow(hwnd);
        }
        session.record_hwnd_shown();
        SessionState::open(
            session,
            received_at,
            startup,
            hwnd,
            shaper,
            self.ctx.clone(),
            false,
            hint.dpi,
        )
        .map_err(|e| {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            e.to_string()
        })
    }

    fn events(&mut self) {
        while let Some((hwnd, event)) = window::next_event() {
            if let Some(state) = self.session_for(hwnd)
                && let Err(e) = state.on_event(hwnd, event)
            {
                state.error = Some(e);
                state.quit = true;
            }
        }
    }

    fn tick(&mut self, in_modal: bool) -> Result<()> {
        self.poll_gpu_ready()?;
        self.poll_gpu_promote()?;
        self.poll_daemon();
        for state in &mut self.sessions {
            if let Err(e) = state.drain_core() {
                state.error = Some(e);
                state.quit = true;
            }
        }
        self.events();
        for state in &mut self.sessions {
            if let Err(e) = state.tick_after_input() {
                state.error = Some(e);
                state.quit = true;
            }
        }
        self.poll_single();
        // First frame up: back to the original priority before the
        // below-normal GPU promotion worker starts.
        if self.startup_boost.is_some()
            && self.sessions.iter().any(|s| s.first_drawn)
            && let Some(boost) = self.startup_boost.take()
        {
            boost.release();
        }
        self.maybe_start_promotion();
        if self.resident.is_none() {
            // Normal mode ends with its session; `finish` cleans up.
            self.quit |= self.sessions.iter().any(|s| s.quit);
        } else if !in_modal {
            // Never destroy a window from inside its own modal loop.
            self.reap();
        }
        Ok(())
    }

    /// Resident Host: close finished sessions and keep running.
    fn reap(&mut self) {
        let (done, running) = std::mem::take(&mut self.sessions)
            .into_iter()
            .partition(|s| s.quit);
        self.sessions = running;
        for state in done {
            let (_, reason, error) = state.close();
            if let Some(error) = error {
                log::warn!("Resident Host session failed: {error}");
            } else if let Some(reason) = reason {
                log::info!("Resident Host session ended: {reason}");
            }
        }
    }

    fn key(&mut self, msg: &MSG) -> bool {
        self.session_for(msg.hwnd).is_some_and(|s| s.key(msg))
    }
    fn waiting(&self) -> Vec<HANDLE> {
        self.sessions
            .iter()
            .flat_map(SessionState::waiting)
            .take(63)
            .collect()
    }
    fn signal(&mut self, handle: HANDLE) {
        for state in &mut self.sessions {
            for win in state.windows.values_mut() {
                if let Some(surface) = win.surface.get_mut() {
                    surface.signal(handle);
                }
            }
        }
    }
    fn remaining(&self) -> u32 {
        self.sessions
            .iter()
            .map(|s| s.remaining().min(s.blink.remaining()))
            .min()
            .unwrap_or(INFINITE)
    }

    /// Close every session; the first session error becomes the result.
    fn finish(mut self, reason: Option<&str>) -> Result<()> {
        let mut first = self.error.take();
        for mut state in std::mem::take(&mut self.sessions) {
            if state.exit_reason.is_none()
                && let Some(reason) = reason
            {
                state.exit_reason = Some(reason.to_owned());
            }
            let (_, _, error) = state.close();
            first = first.or(error);
        }
        first.map_or(Ok(()), Err)
    }
}

thread_local! {
    static HOST:RefCell<Option<Host>>=const{RefCell::new(None)};
}

pub fn drain_input() {
    HOST.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(host) = guard.as_mut()
        {
            host.events();
        }
    });
}
pub fn modal_tick(hwnd: HWND) {
    HOST.with(|slot| {
        if let Ok(mut guard) = slot.try_borrow_mut()
            && let Some(host) = guard.as_mut()
        {
            if let Err(e) = host.tick(true) {
                host.error = Some(e);
                host.quit = true;
            }
            let ending = host.quit || host.session_for(hwnd).is_some_and(|s| s.quit);
            if ending {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CANCELMODE, WPARAM(0), LPARAM(0));
                }
            }
        }
    });
}
pub fn pointer(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> bool {
    HOST.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(app) = guard.as_mut().and_then(|h| h.session_for(hwnd)) else {
            return false;
        };
        let Some(id) = app.id(hwnd) else {
            return false;
        };
        let p = input::point(hwnd, l, true);
        let view = app.view(id);
        let (sx, sy) = view.scale();
        let (x, y) = view.to_core(p.x as f32, p.y as f32);
        if let Some(HitTarget::Browser {
            browser_id,
            local_x,
            local_y,
        }) = hit_test(&app.snapshot, id, x, y)
        {
            return app.browser.forward_pointer(
                browser_id,
                msg,
                w,
                l,
                PointF {
                    x: local_x * sx,
                    y: local_y * sy,
                },
            );
        }
        false
    })
}
/// Shows WebView2's cursor while the mouse is over an embedded browser.
pub fn browser_cursor(hwnd: HWND) -> bool {
    HOST.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            return false;
        };
        let Some(app) = guard.as_mut().and_then(|h| h.session_for(hwnd)) else {
            return false;
        };
        let Some(id) = app.id(hwnd) else {
            return false;
        };
        let mut p = POINT::default();
        unsafe {
            if GetCursorPos(&mut p).is_err() || !ScreenToClient(hwnd, &mut p).as_bool() {
                return false;
            }
        }
        let (x, y) = app.view(id).to_core(p.x as f32, p.y as f32);
        let browser_id = match app.browser_capture {
            Some(b) => b,
            None => match hit_test(&app.snapshot, id, x, y) {
                Some(HitTarget::Browser { browser_id, .. }) => browser_id,
                _ => return false,
            },
        };
        match app.browser.cursor(browser_id) {
            Some(cursor) => {
                unsafe {
                    SetCursor(Some(cursor));
                }
                true
            }
            None => false,
        }
    })
}
fn with_host<T>(f: impl FnOnce(&mut Host) -> T) -> T {
    HOST.with_borrow_mut(|slot| f(slot.as_mut().expect("installed during message loop")))
}

fn message_loop() -> Result<()> {
    loop {
        with_host(|h| h.tick(false))?;
        if with_host(|h| h.quit) {
            break;
        }
        let handles = with_host(|h| h.waiting());
        let timeout = with_host(|h| h.remaining());
        // Never hold a RefCell borrow across a blocking or dispatching Win32 call.
        let result = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles), timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if result == WAIT_FAILED {
            return Err(Error::from_thread());
        }
        if let Some(&handle) = handles.get(result.0 as usize) {
            with_host(|h| h.signal(handle));
        }
        let mut msg = MSG::default();
        for _ in 0..128 {
            if !unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                break;
            }
            if msg.message == WM_QUIT {
                return Ok(());
            }
            if matches!(msg.message, WM_KEYDOWN | WM_SYSKEYDOWN) && with_host(|h| h.key(&msg)) {
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drain_input();
        }
    }
    with_host(|h| h.error.take().map_or(Ok(()), Err))
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}

fn runtime_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join("runtime-lua"),
        dir.join("../runtime-lua"),
        dir.join("../../runtime-lua"),
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../runtime-lua"),
    ]
    .into_iter()
    .find(|p| p.is_dir())
}

/// Per-monitor DPI awareness, once per process: before the system DPI is
/// read and before any window exists.
fn ensure_dpi_aware() {
    static DPI_AWARE: Once = Once::new();
    DPI_AWARE.call_once(|| unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            log::warn!("SetProcessDpiAwarenessContext failed: {e}");
        }
    });
}

fn system_dpi() -> DpiScale {
    ensure_dpi_aware();
    DpiScale::from_dpi(unsafe { GetDpiForSystem() })
}

/// The main grid a window of the configured size gets at the system DPI,
/// measured with `shaper` (the Resident Host's warm fonts).
fn attach_hint(startup: &StartupConfig, shaper: &mut DirectWriteShaper) -> InitialAttachHint {
    let dpi = system_dpi();
    let size = SizeU {
        width: startup.width,
        height: startup.height,
    };
    let (cols, rows) = dimensions(size, shaper.primary_cell_metrics(FontRole::Editor, dpi));
    InitialAttachHint { cols, rows, dpi }
}

/// Per-monitor DPI, the STA and the window class, before any window exists.
fn init_ui_thread() -> Result<Apartment> {
    ensure_dpi_aware();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let apartment = Apartment;
    window::register()?;
    Ok(apartment)
}

fn create_main_window(startup: &StartupConfig) -> Result<HWND> {
    window::create(
        "vima",
        SizeU {
            width: startup.width,
            height: startup.height,
        },
        system_dpi(),
    )
}

pub fn run() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let cli = CliArgs::parse_env()?;
    let mut config = cli.load_config()?;
    if config.startup.runtime_lua_dir.is_none() {
        config.startup.runtime_lua_dir = runtime_dir();
    }
    let reuse = config.startup.single_instance
        && cli.cwd.is_none()
        && !cli.use_daemon
        && !cli.wait
        && !cli.daemon
        && !cli.daemon_status
        && !cli.daemon_stop
        && !config.startup.log_startup_timings
        && config.startup.bench_auto_exit_ms.is_none()
        && matches!(
            config.connection,
            gui_core::config::ConnectionTarget::Local { .. }
        )
        && cli.nvim_args.iter().all(|arg| {
            arg.to_str()
                .is_some_and(|s| !s.is_empty() && !s.starts_with(['-', '+']))
        });
    if reuse {
        let pipe = format!(
            "{}-single",
            daemon::pipe_path(config.startup.daemon_pipe.as_deref())?
        );
        return run_normal(cli, config, Some(pipe));
    }
    if cli.daemon || cli.daemon_status || cli.daemon_stop || config.startup.use_daemon {
        let pipe = daemon::pipe_path(config.startup.daemon_pipe.as_deref())?;
        if cli.daemon_status {
            return daemon_status(&pipe);
        }
        if cli.daemon_stop {
            return daemon_stop(&pipe);
        }
        if cli.daemon {
            return run_daemon(&pipe, config.startup.gpu);
        }
        let wait = cli.wait
            || config.startup.bench_auto_exit_ms.is_some()
            || config.startup.log_startup_timings;
        let cwd = std::env::current_dir()?;
        let ipc_ms = process_start().elapsed().as_secs_f64() * 1000.0;
        match daemon::try_launch(&pipe, &cwd, &cli.raw_args, wait, Some(ipc_ms))? {
            Some(LaunchOutcome::Launched) => return Ok(()),
            Some(LaunchOutcome::Exited { timings, reason }) => {
                if let Some(timings) = timings {
                    print_timings(&timings);
                }
                return reason.map_or(Ok(()), |reason| Err(reason.into()));
            }
            None => log::debug!("No Resident Host on {pipe}; starting normally"),
        }
    }
    run_normal(cli, config, None)
}

fn daemon_status(pipe: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
    match daemon::request_status(pipe)? {
        Some(status) => {
            print_timings(&status.to_json_line(pipe));
            Ok(())
        }
        None => Err(format!("no Resident Host is running on {pipe}").into()),
    }
}

fn daemon_stop(pipe: &str) -> std::result::Result<(), Box<dyn std::error::Error>> {
    if !daemon::request_stop(pipe)? {
        return Err(format!("no Resident Host is running on {pipe}").into());
    }
    // Return once the host has closed its sessions and released the pipe.
    let deadline = Instant::now() + Duration::from_secs(10);
    while daemon::pipe_exists(pipe) {
        if Instant::now() >= deadline {
            return Err(format!("the Resident Host on {pipe} did not exit").into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

/// Normal mode: Neovim, the D3D11 device and the window start in parallel.
fn run_normal(
    mut cli: CliArgs,
    config: Config,
    pipe: Option<String>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let main = Arc::new(AtomicIsize::new(0));
    let mut single = None;
    if let Some(pipe) = pipe {
        // Exclusive creation also elects one owner on simultaneous launches.
        for _ in 0..2 {
            let target = main.clone();
            match DaemonServer::bind(&pipe, move || {
                post(target.load(Ordering::Acquire), window::WM_APP_DAEMON_WAKE)
            }) {
                Ok(server) => {
                    single = Some(server);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
                    let paths = cli
                        .nvim_args
                        .iter()
                        .map(|arg| {
                            std::path::absolute(arg)?
                                .into_os_string()
                                .into_string()
                                .map_err(|_| std::io::Error::other("invalid Unicode path"))
                        })
                        .collect::<std::io::Result<Vec<_>>>()?;
                    if daemon::try_open(&pipe, paths)? {
                        return Ok(());
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        if single.is_none() {
            return Err("single-instance owner unavailable".into());
        }
    }
    cli.cache_dir = default_cache_dir();
    let origin = process_start();
    // Before any worker thread: P-cores and no EcoQoS until the first frame.
    let startup_boost = StartupBoost::acquire();
    let startup = config.startup.clone();
    let fonts = config.font.clone();
    // 0. Guess the grid from the last launch with the same window size, DPI
    //    and font, so Neovim is attached the moment it is spawned.
    let dpi = system_dpi();
    let cache_key = grid_cache::Key {
        width: startup.width,
        height: startup.height,
        dpi: dpi.dpi,
        family: fonts.editor.family.clone(),
        size_bits: fonts.editor.size_pt.to_bits(),
    };
    let (cols, rows) = grid_cache::lookup(&cache_key).unwrap_or((startup.cols, startup.rows));
    let hint = InitialAttachHint { cols, rows, dpi };
    // 1. Neovim first: the session thread spawns it before measuring fonts.
    let wake = main.clone();
    let session_fonts = fonts.clone();
    let session = Arc::new(SessionHandle::start_with_hint(
        origin,
        config,
        cli,
        move || match DirectWriteMetrics::new(session_fonts.clone()) {
            Ok(metrics) => Ok(Box::new(metrics) as Box<dyn FontMetrics + Send>),
            Err(e) => Err(format!("DirectWrite: {e}")),
        },
        move || post(wake.load(Ordering::Acquire), window::WM_APP_REDRAW),
        Some(hint),
    ));
    // 2. The D3D11 device on a worker; the UI thread finishes the GPU setup.
    //    `--gpu auto` starts on WARP, which is ready sooner, and moves to the
    //    hardware device after the first frame.
    let (initial_gpu, want_promote) = match startup.gpu {
        GpuPreference::Auto => (GpuPreference::Warp, true),
        GpuPreference::Warp => (GpuPreference::Warp, false),
        GpuPreference::Hardware => (GpuPreference::Auto, false),
    };
    let (gpu_tx, gpu_rx) = mpsc::channel();
    let gpu_target = main.clone();
    let delay = startup.delay_gpu_init_ms;
    std::thread::Builder::new()
        .name("vima-gpu-init".into())
        .spawn(move || {
            if delay > 0 {
                std::thread::sleep(Duration::from_millis(delay));
            }
            let _ = gpu_tx.send(dcomp::create_d3d11_device(initial_gpu));
            post(gpu_target.load(Ordering::Acquire), window::WM_APP_GPU_READY);
        })?;
    // 3. The window, fonts and the grid size, without waiting for the GPU.
    let _apartment = init_ui_thread()?;
    let hwnd = create_main_window(&startup)?;
    main.store(hwnd.0 as isize, Ordering::Release);
    session.record_hwnd_shown();
    let shaper = DirectWriteShaper::from_shared(SharedDirectWrite::new()?, fonts);
    let state = SessionState::open(session, origin, startup, hwnd, shaper, None, true, dpi)?;
    let measured = state.windows[&WindowId::MAIN].requested;
    if measured != (cols, rows) {
        grid_cache::store(&cache_key, measured);
    }
    let host = Host {
        ctx: None,
        gpu: Some(gpu_rx),
        promote_gpu: None,
        promote_started: false,
        promote_target: main.clone(),
        want_promote,
        sessions: vec![state],
        resident: None,
        single,
        startup_boost: Some(startup_boost),
        quit: false,
        error: None,
    };
    HOST.with_borrow_mut(|slot| *slot = Some(host));
    let result = message_loop();
    main.store(0, Ordering::Release);
    let host = HOST.with_borrow_mut(Option::take).unwrap();
    let finished = host.finish(None);
    result?;
    finished?;
    Ok(())
}

/// `--daemon`: keep the GPU device and system fonts warm and open a session
/// per client request. WebView2 stays uninitialized until a session asks.
fn run_daemon(
    pipe: &str,
    gpu: GpuPreference,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let _apartment = init_ui_thread()?;
    let msg_hwnd = window::create_message_only()?;
    let target = msg_hwnd.0 as isize;
    // Bind first: a second host on the same pipe fails before any GPU work.
    let server = match DaemonServer::bind(pipe, move || post(target, window::WM_APP_DAEMON_WAKE)) {
        Ok(server) => server,
        Err(e) => {
            unsafe {
                let _ = DestroyWindow(msg_hwnd);
            }
            return Err(e.into());
        }
    };
    // Up front, never promoted: `auto` and `hardware` are both the hardware
    // device with a WARP fallback here.
    let gpu = match gpu {
        GpuPreference::Hardware => GpuPreference::Auto,
        gpu => gpu,
    };
    let ctx = Rc::new(GraphicsContext::from_d3d11(dcomp::create_d3d11_device(
        gpu,
    )?)?);
    let host = Host {
        ctx: Some(ctx),
        gpu: None,
        promote_gpu: None,
        promote_started: false,
        promote_target: Arc::new(AtomicIsize::new(0)),
        // The Resident Host creates its device up front (`Auto` is hardware
        // with a WARP fallback) and never promotes.
        want_promote: false,
        sessions: Vec::new(),
        single: None,
        resident: Some(Resident {
            server,
            dwrite: SharedDirectWrite::new()?,
            msg_hwnd,
            started: Instant::now(),
        }),
        startup_boost: None,
        quit: false,
        error: None,
    };
    log::info!("Resident Host listening on {pipe}");
    HOST.with_borrow_mut(|slot| *slot = Some(host));
    let result = message_loop();
    let mut host = HOST.with_borrow_mut(Option::take).unwrap();
    let resident = host.resident.take().expect("Resident Host");
    let finished = host.finish(Some("the Resident Host stopped"));
    resident.server.shutdown();
    unsafe {
        let _ = DestroyWindow(resident.msg_hwnd);
    }
    result?;
    if let Err(e) = finished {
        log::warn!("Resident Host session failed during shutdown: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gui_core::input::GridSurface;
    #[test]
    fn blink_uses_mode_timing_and_restarts_visible() {
        let mut blink = CursorBlink::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mode = ModeInfo {
            blinkwait: 301,
            blinkon: 207,
            blinkoff: 103,
            ..Default::default()
        };
        let timing = Some(&mode);
        assert!(!blink.update(start, timing));
        assert_eq!(blink.deadline, Some(at(301)));
        assert!(!blink.update(at(300), timing));
        assert!(blink.update(at(301), timing) && blink.hidden);
        assert_eq!(blink.deadline, Some(at(404)));
        assert!(blink.update(at(404), timing) && !blink.hidden);
        assert_eq!(blink.deadline, Some(at(611)));
        assert!(blink.update(at(611), timing));
        blink.reset = true;
        assert!(blink.update(at(612), timing) && !blink.hidden);
        assert_eq!(blink.deadline, Some(at(913)));
    }

    #[test]
    fn zero_or_missing_blink_time_cancels_wakeup() {
        let mode = |blinkwait, blinkon, blinkoff| ModeInfo {
            blinkwait,
            blinkon,
            blinkoff,
            ..Default::default()
        };
        for disabled in [
            None,
            Some(&mode(0, 2, 3)),
            Some(&mode(1, 0, 3)),
            Some(&mode(1, 2, 0)),
        ] {
            let now = Instant::now();
            let mut blink = CursorBlink {
                hidden: true,
                deadline: Some(now),
                reset: false,
            };
            assert!(blink.update(now, disabled));
            assert!(!blink.hidden);
            assert_eq!(blink.remaining(), INFINITE);
            assert!(!blink.update(now, disabled));
        }
    }

    #[test]
    fn idle_and_overlay_only_changes_do_not_redraw_the_base() {
        let main = WindowId::MAIN;
        let ext = WindowId(2);
        let old = RenderSnapshot::default();
        let mut new = old.clone();
        assert!(!changed(&old, &new, main, false));
        assert!(!changed(&old, &new, main, true));
        new.surfaces.push(GridSurface {
            grid_id: 3,
            window_id: ext,
            winid: Some(80),
            layer: SurfaceLayer::Float,
            rect: RectF::default(),
            zindex: 50,
            compindex: 1,
            mouse_enabled: true,
        });
        assert!(!changed(&old, &new, main, true));
        assert!(!changed(&old, &new, ext, false));
        assert!(changed(&old, &new, ext, true));
        assert!(changed(&new, &old, ext, true));
    }
}
