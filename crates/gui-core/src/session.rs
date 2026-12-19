//! Top-level session controller and thread orchestration (section 4.3/4.5).
//!
//! [`SessionHandle::start`] spawns the RPC/state thread immediately. That
//! thread launches Neovim at once, builds its font metrics while Neovim
//! starts, waits for the UI thread's initial grid size, and writes
//! `nvim_ui_attach` without waiting for the GPU. It then
//! applies redraw batches, answers Lua requests from in-memory state (never
//! blocking on the UI thread or re-entering Neovim), and drives the FR-5
//! `:restart` state machine. The UI thread receives [`CoreToUiEvent`]s and is
//! woken through the callback passed to `start`.
//!
//! Blocking RPC calls never run on this thread once Lua may call back into
//! the GUI: input, ordered notifications and Lua helpers go through a
//! per-connection worker, and one-off checks use short-lived threads.

use std::collections::{HashMap, VecDeque};
use std::sync::{
    Arc, Condvar, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc::{self, Receiver, RecvTimeoutError, Sender},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use gui_platform::{
    BrowserEventKind, BrowserId, CellMetrics, DpiScale, FontMetrics, FontRole, FontSpec, Modifiers,
    MouseAction, MouseButton, PointF, PreeditState, RectF, WindowId,
};
use rmpv::Value;

use crate::browser::{BrowserHostAction, BrowserManager, SequencedBrowserEvent};
use crate::cellwidths::{self, AutoWidths, Ranges};
use crate::config::{CliArgs, Config, parse_guifont};
use crate::detach::{ExternalPlacement, FocusSyncState, WindowDetachManager};
use crate::grid::{
    DefaultColors, GridCell, GridCursor, GridManager, GridPlacement, HlTable, Popupmenu, col_at_x,
};
use crate::input::{
    BrowserSurface, GridSurface, HitTarget, ImeCoordinator, ImeDirective, InputQueue, InputTarget,
    PopupmenuSurface, SurfaceLayer, hit_test,
};
use crate::protocol::lua_bridge::{self, LuaMessage};
use crate::protocol::{FloatAnchor, ModeInfo, RedrawEvent, parse_redraw_params};
use crate::restart::{RestartController, RestartStage, RestartTimings};
use crate::rpc::{RpcClient, RpcIncoming, RpcStream, TransportInfo, connect, connect_named_pipe};

const CALL_TIMEOUT: Duration = Duration::from_secs(5);
const PIPE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a host-initiated focus change waits for the old target's
/// composition to be committed before switching Neovim's window.
const COMPLETION_GRACE: Duration = Duration::from_millis(150);

static PROCESS_START: OnceLock<Instant> = OnceLock::new();

/// The reference instant for startup timings. Call it first thing in `main`.
pub fn process_start() -> Instant {
    *PROCESS_START.get_or_init(Instant::now)
}

fn ms_since(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// NFR-4 checkpoints, cumulative from process start (or, for a session the
/// Resident Host launches, from receipt of the client's request).
#[derive(Clone, Debug, PartialEq)]
pub struct StartupTimings {
    pub process_start: Instant,
    pub nvim_spawned_ms: Option<f64>,
    pub hwnd_shown_ms: Option<f64>,
    pub attach_sent_ms: Option<f64>,
    pub gpu_ready_ms: Option<f64>,
    pub first_flush_ms: Option<f64>,
    /// The first Present of a frame with Neovim content.
    pub first_present_ms: Option<f64>,
    pub idle_presents: Option<u64>,
    /// `--use-daemon`: time from client start until the Resident Host
    /// received the launch request.
    pub launcher_ipc_ms: Option<f64>,
    /// `--gpu auto` (normal mode): the hardware device replaced the WARP
    /// bootstrap device and every window shows a hardware frame.
    pub hw_gpu_ready_ms: Option<f64>,
    /// `--bench-keys`: `j` pressed at the first frame shows its cursor move.
    pub first_key_shown_ms: Option<f64>,
    /// `--bench-keys`: from pressing `j` once Neovim is idle until a frame
    /// shows the cursor move (a duration, not from process start).
    pub idle_key_latency_ms: Option<f64>,
    /// `--bench-keys`: every timed press went to the foreground window.
    pub keys_foreground: Option<bool>,
}

impl StartupTimings {
    pub fn new(process_start: Instant) -> Self {
        Self {
            process_start,
            nvim_spawned_ms: None,
            hwnd_shown_ms: None,
            attach_sent_ms: None,
            gpu_ready_ms: None,
            first_flush_ms: None,
            first_present_ms: None,
            idle_presents: None,
            launcher_ipc_ms: None,
            hw_gpu_ready_ms: None,
            first_key_shown_ms: None,
            idle_key_latency_ms: None,
            keys_foreground: None,
        }
    }

    pub fn elapsed_ms(&self) -> f64 {
        ms_since(self.process_start)
    }

    /// One JSON object per line, with the keys `tools/bench_startup.ps1`
    /// parses (`hwnd_shown_ms`, `attach_sent_ms`, `first_flush_ms`,
    /// `idle_presents`) plus `gpu_ready_ms`, `nvim_spawned_ms`,
    /// `first_present_ms` and, only when recorded, `launcher_ipc_ms`
    /// (`--use-daemon` launches), `hw_gpu_ready_ms` (WARP -> hardware
    /// promotion), `first_key_shown_ms`, `idle_key_latency_ms` and
    /// `keys_foreground` (`--bench-keys`).
    pub fn to_json_line(&self) -> String {
        let ms = |v: Option<f64>| v.map_or_else(|| "null".to_owned(), |v| format!("{v:.3}"));
        let optional =
            |key: &str, v: Option<f64>| v.map(|v| format!(",\"{key}\":{v:.3}")).unwrap_or_default();
        let launcher = optional("launcher_ipc_ms", self.launcher_ipc_ms);
        let hw_gpu = optional("hw_gpu_ready_ms", self.hw_gpu_ready_ms);
        let keys = optional("first_key_shown_ms", self.first_key_shown_ms)
            + &optional("idle_key_latency_ms", self.idle_key_latency_ms)
            + &self
                .keys_foreground
                .map(|v| format!(",\"keys_foreground\":{v}"))
                .unwrap_or_default();
        format!(
            "{{\"hwnd_shown_ms\":{},\"attach_sent_ms\":{},\"first_flush_ms\":{},\"idle_presents\":{},\"gpu_ready_ms\":{},\"nvim_spawned_ms\":{},\"first_present_ms\":{}{launcher}{hw_gpu}{keys}}}",
            ms(self.hwnd_shown_ms),
            ms(self.attach_sent_ms),
            ms(self.first_flush_ms),
            self.idle_presents
                .map_or_else(|| "null".to_owned(), |n| n.to_string()),
            ms(self.gpu_ready_ms),
            ms(self.nvim_spawned_ms),
            ms(self.first_present_ms),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BannerKind {
    Info,
    Warning,
    Error,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BannerAction {
    /// Send [`UiToCoreCommand::RetryRestart`].
    Retry,
    /// Close the GUI.
    Exit,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StatusBanner {
    pub kind: BannerKind,
    pub message: String,
    pub actions: Vec<BannerAction>,
}

impl StatusBanner {
    fn new(kind: BannerKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            actions: Vec::new(),
        }
    }
}

/// Immutable copy of one grid's committed cells. Column `c` spans
/// `[c * cell_width, (c + 1) * cell_width)`.
#[derive(Clone, Debug, PartialEq)]
pub struct GridSnapshot {
    pub id: u64,
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<GridCell>,
    pub winid: Option<i64>,
    pub font_role: FontRole,
    /// Changes whenever the cells or the font role change.
    pub version: u64,
}

impl GridSnapshot {
    pub fn row(&self, row: usize) -> &[GridCell] {
        if row >= self.rows {
            return &[];
        }
        &self.cells[row * self.cols..(row + 1) * self.cols]
    }

    /// The cell under `(x, y)` pixels from the grid's origin, clamped to the
    /// grid; the right half of a double-width character maps to its head.
    pub fn cell_at(&self, x: f32, y: f32, cell: CellMetrics) -> Option<(usize, usize)> {
        let last_row = self.rows.checked_sub(1)?;
        let row = ((y / cell.line_height.max(1.0)) as usize).min(last_row);
        Some((row, col_at_x(self.row(row), x, cell.cell_width)))
    }
}

/// Everything the renderer needs for a frame, without locks. Grids that did
/// not change share their `Arc` with the previous snapshot.
#[derive(Clone, Debug, Default)]
pub struct RenderSnapshot {
    pub generation: u64,
    pub default_colors: DefaultColors,
    pub hl_table: Arc<HlTable>,
    pub cell_metrics: CellMetrics,
    pub grids: HashMap<u64, Arc<GridSnapshot>>,
    pub surfaces: Vec<GridSurface>,
    pub cursor: Option<GridCursor>,
    pub mode: String,
    pub mode_idx: usize,
    /// Shared until Lua reports a change to the visible windows or their marks.
    pub multicursors: Arc<[lua_bridge::MulticursorWindow]>,
    pub cursor_style_enabled: bool,
    pub mode_info: Arc<Vec<ModeInfo>>,
    pub popupmenu: Option<PopupmenuSurface>,
    pub popupmenu_items: Option<Arc<Popupmenu>>,
    /// Grids per OS window in drawing order (back to front).
    pub window_grids: HashMap<WindowId, Vec<u64>>,
    pub browsers: Vec<BrowserSurface>,
    pub banner: Option<StatusBanner>,
    /// Font changes from `guifont` since the previous snapshot.
    pub font_changes: Vec<(FontRole, FontSpec)>,
    /// Rows changed since the previous snapshot the UI consumed.
    pub dirty_rows: HashMap<u64, Vec<usize>>,
    pub input_enabled: bool,
    /// What the runtime-lua SDK does once per connection is in this frame:
    /// every window's font is known and the automatic cell widths are
    /// applied (or not wanted). Until then a redraw is still startup work.
    pub lua_settled: bool,
}

impl RenderSnapshot {
    pub fn cursor_style(&self) -> Option<&ModeInfo> {
        self.mode_info
            .get(self.mode_idx)
            .filter(|_| self.cursor_style_enabled)
    }

    pub fn multicursor(&self, winid: Option<i64>) -> Option<&lua_bridge::MulticursorWindow> {
        let win = winid?;
        self.multicursors.iter().find(|w| w.win == win)
    }
}

// win_extmark is incremental and has no removal event. Wake Lua once, then
// rely on complete snapshots until the last cursor disappears.
#[derive(Default)]
struct MulticursorState {
    namespaces: Option<[u64; 2]>,
    watching: bool,
    windows: Arc<[lua_bridge::MulticursorWindow]>,
}

impl MulticursorState {
    fn start_if_needed(&mut self, namespace: u64, conn: &Connection) {
        if self.watching || !self.namespaces.is_some_and(|ids| ids.contains(&namespace)) {
            return;
        }
        self.watching = true;
        conn.notify(
            "nvim_exec_lua",
            lua_bridge::multicursor_start_call(conn.generation),
        );
    }

    fn update(&mut self, windows: Vec<lua_bridge::MulticursorWindow>) {
        self.watching = !windows.is_empty();
        self.windows = windows.into();
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UiToCoreCommand {
    /// The first grid size computed from the monitor DPI and base font.
    /// Triggers `nvim_ui_attach` before the GPU is ready.
    InitialGridSize {
        cols: u32,
        rows: u32,
    },
    ResizeGrid {
        grid_id: u64,
        cols: u32,
        rows: u32,
    },
    /// Keys already in `nvim_input` notation (see
    /// [`crate::input::format_key_chord`] and
    /// [`crate::input::escape_nvim_input`]).
    KeyInput {
        text: String,
    },
    /// Raw committed IME text stamped with the composition's generation.
    ImeCommit {
        text: String,
        generation: u64,
    },
    ImePreedit(PreeditState),
    /// Focus was lost unexpectedly during a composition.
    ImeKillFocus,
    MouseInput {
        window_id: WindowId,
        button: MouseButton,
        action: MouseAction,
        mods: Modifiers,
        x: f32,
        y: f32,
    },
    WindowFocused {
        window_id: WindowId,
    },
    WindowCloseRequested {
        window_id: WindowId,
    },
    DpiChanged {
        dpi: DpiScale,
    },
    BrowserHostReady {
        id: BrowserId,
    },
    BrowserHostInitFailed {
        id: BrowserId,
        reason: String,
    },
    BrowserHostAttachFailed {
        id: BrowserId,
        reason: String,
    },
    BrowserHostEvent {
        id: BrowserId,
        kind: BrowserEventKind,
    },
    BrowserEvalResult {
        id: BrowserId,
        eval_req_id: u64,
        doc_gen: u64,
        ok: bool,
        result: Option<String>,
        error: Option<String>,
    },
    BrowserHintsCollected {
        id: BrowserId,
        req_id: u64,
        doc_gen: u64,
        ok: bool,
        items_json: Option<String>,
        error: Option<String>,
    },
    RetryRestart,
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum CoreToUiEvent {
    /// The channel is known and the Lua SDK attach is queued. Initial redraws
    /// may arrive before this event while the API query is in flight.
    Attached {
        generation: u64,
        chan_id: u64,
        attach_sent_ms: f64,
    },
    /// The latest committed frame. Unconsumed frames are coalesced.
    RedrawReady {
        generation: u64,
        snapshot: Arc<RenderSnapshot>,
    },
    ExternalWindowOpen {
        window_id: WindowId,
        grid_id: u64,
        winid: i64,
        cols: u32,
        rows: u32,
    },
    ExternalWindowClose {
        window_id: WindowId,
    },
    ImeDirective(ImeDirective),
    BrowserAction(BrowserHostAction),
    StatusBanner(Option<StatusBanner>),
    TitleChanged(String),
    SessionExited {
        reason: Option<String>,
    },
}

struct Shared {
    events: Mutex<VecDeque<CoreToUiEvent>>,
    ready: Condvar,
    client: Mutex<Option<Arc<RpcClient>>>,
    generation: AtomicU64,
    timings: Mutex<StartupTimings>,
    restart_timings: Mutex<Option<RestartTimings>>,
    finished: AtomicBool,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn push(&self, event: CoreToUiEvent) {
        {
            let mut events = self.events.lock().unwrap();
            let event = match event {
                CoreToUiEvent::RedrawReady {
                    generation,
                    snapshot,
                } => {
                    // Keep only the newest frame, but never lose which rows
                    // the dropped frames changed.
                    let mut snapshot = snapshot;
                    if let Some(i) = events
                        .iter()
                        .position(|e| matches!(e, CoreToUiEvent::RedrawReady { .. }))
                        && let Some(CoreToUiEvent::RedrawReady { snapshot: old, .. }) =
                            events.remove(i)
                    {
                        let merged = Arc::make_mut(&mut snapshot);
                        let mut fonts = old.font_changes.clone();
                        fonts.append(&mut merged.font_changes);
                        merged.font_changes = fonts;
                        for (grid, rows) in &old.dirty_rows {
                            let entry = merged.dirty_rows.entry(*grid).or_default();
                            entry.extend(rows);
                            entry.sort_unstable();
                            entry.dedup();
                        }
                    }
                    CoreToUiEvent::RedrawReady {
                        generation,
                        snapshot,
                    }
                }
                event => event,
            };
            events.push_back(event);
        }
        self.ready.notify_all();
        (self.wake)();
    }
}

enum Msg {
    Rpc(RpcIncoming),
    Ui(UiToCoreCommand),
    Async(AsyncResult),
}

enum AsyncResult {
    ApiInfo {
        generation: u64,
        result: Result<Value, String>,
    },
    ExitReason {
        generation: u64,
        token: u64,
        result: Result<Value, String>,
    },
    Reattach {
        generation: u64,
        window_id: WindowId,
        result: Result<(), String>,
    },
    Externalize {
        generation: u64,
        result: Result<(), String>,
    },
    SetCurrentWin {
        generation: u64,
        focus_generation: u64,
        ok: bool,
    },
    CellWidthsMeasured {
        key: cellwidths::Key,
        result: Result<Ranges, String>,
    },
}

type Done = Box<dyn FnOnce(Result<Value, String>) + Send>;

/// Ordered work for one connection. Input and order-sensitive requests share
/// the queue, so a commit typed before a window switch reaches the old window.
enum Job {
    Input(String),
    Notify(String, Vec<Value>),
    Call {
        method: String,
        params: Vec<Value>,
        done: Done,
    },
}

fn run_worker(client: Arc<RpcClient>, jobs: Receiver<Job>) {
    let generation = client.generation;
    let mut queue = InputQueue::new(generation);
    let mut held = None;
    loop {
        let job = match held.take() {
            Some(job) => job,
            None => match jobs.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
        };
        match job {
            Job::Input(text) => {
                queue.push(text, generation);
                while let Ok(next) = jobs.try_recv() {
                    match next {
                        Job::Input(text) => {
                            queue.push(text, generation);
                        }
                        other => {
                            held = Some(other);
                            break;
                        }
                    }
                }
                let mut stalls = 0u64;
                while let Some(batch) = queue.take_batch() {
                    match client.call("nvim_input", vec![batch.into()], CALL_TIMEOUT) {
                        Ok(written) => {
                            let written = written.as_u64().unwrap_or(0) as usize;
                            if queue.on_written(written) > 0 && written == 0 {
                                // Neovim's input buffer is full. Retry the same
                                // bytes in order after it drains.
                                stalls += 1;
                                thread::sleep(Duration::from_millis(stalls.min(10)));
                            } else {
                                stalls = 0;
                            }
                        }
                        Err(error) => {
                            log::debug!("nvim_input failed: {error}");
                            queue.on_failed();
                        }
                    }
                }
            }
            Job::Notify(method, params) => {
                if let Err(error) = client.notify(&method, params) {
                    log::debug!("{method} failed: {error}");
                }
            }
            Job::Call {
                method,
                params,
                done,
            } => done(client.call(&method, params, CALL_TIMEOUT)),
        }
    }
}

struct Connection {
    client: Arc<RpcClient>,
    worker: Sender<Job>,
    generation: u64,
    chan_id: u64,
    attach_sent_ms: Option<f64>,
    info: TransportInfo,
}

impl Connection {
    fn job(&self, job: Job) {
        let _ = self.worker.send(job);
    }

    fn notify(&self, method: &str, params: Vec<Value>) {
        self.job(Job::Notify(method.into(), params));
    }
}

/// Owner handle for the RPC/state thread.
pub struct SessionHandle {
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// Builds font metrics for the editor fonts of the session's config: once on
/// the session thread after Neovim is spawned, and once more on a worker for
/// each cell-width measurement.
pub type FontsFactory = Arc<dyn Fn() -> Result<Box<dyn FontMetrics + Send>, String> + Send + Sync>;

/// The UI's best guess of the main grid size before its window and fonts
/// exist (for example from a cache keyed by window size, DPI and font). The
/// session sends `nvim_ui_attach` with it as soon as Neovim is spawned; a
/// different [`UiToCoreCommand::InitialGridSize`] later only resizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InitialAttachHint {
    pub cols: u32,
    pub rows: u32,
    pub dpi: DpiScale,
}

impl SessionHandle {
    /// Spawn the RPC/state thread, which launches or connects to Neovim at
    /// once. `fonts` builds the font metrics (see [`FontsFactory`]); `wake`
    /// is called whenever new events are queued (for example
    /// `PostMessageW(hwnd, WM_APP_REDRAW, ...)`).
    pub fn start<F>(
        config: Config,
        cli: CliArgs,
        fonts: F,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self
    where
        F: Fn() -> Result<Box<dyn FontMetrics + Send>, String> + Send + Sync + 'static,
    {
        Self::start_with_factory(process_start(), config, cli, fonts, wake)
    }

    /// Like [`SessionHandle::start`], with timings measured from `origin`.
    /// The session thread spawns Neovim first and only then calls
    /// `fonts_factory`, so font setup overlaps Neovim's own startup.
    pub fn start_with_factory<F>(
        origin: Instant,
        config: Config,
        cli: CliArgs,
        fonts_factory: F,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self
    where
        F: Fn() -> Result<Box<dyn FontMetrics + Send>, String> + Send + Sync + 'static,
    {
        Self::start_with_hint(origin, config, cli, fonts_factory, wake, None)
    }

    /// Like [`SessionHandle::start_with_factory`]; with `hint`, the UI attach
    /// is sent right after Neovim is spawned instead of waiting for the
    /// window's measured [`UiToCoreCommand::InitialGridSize`].
    pub fn start_with_hint<F>(
        origin: Instant,
        config: Config,
        cli: CliArgs,
        fonts_factory: F,
        wake: impl Fn() + Send + Sync + 'static,
        hint: Option<InitialAttachHint>,
    ) -> Self
    where
        F: Fn() -> Result<Box<dyn FontMetrics + Send>, String> + Send + Sync + 'static,
    {
        let start = origin;
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            events: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            client: Mutex::new(None),
            generation: AtomicU64::new(0),
            timings: Mutex::new(StartupTimings::new(start)),
            restart_timings: Mutex::new(None),
            finished: AtomicBool::new(false),
            wake: Box::new(wake),
        });
        let session = Session::new(
            config,
            cli,
            Arc::new(fonts_factory),
            shared.clone(),
            tx.clone(),
            hint,
        );
        let thread = thread::Builder::new()
            .name("vima-rpc".into())
            .spawn(move || session.run(rx))
            .expect("spawning the RPC thread");
        Self {
            tx,
            shared,
            thread: Some(thread),
        }
    }

    pub fn send(&self, command: UiToCoreCommand) -> bool {
        self.tx.send(Msg::Ui(command)).is_ok()
    }

    pub fn drain_events(&self) -> Vec<CoreToUiEvent> {
        self.shared.events.lock().unwrap().drain(..).collect()
    }

    /// Pop the oldest event, waiting up to `timeout`.
    pub fn wait_event(&self, timeout: Duration) -> Option<CoreToUiEvent> {
        let deadline = Instant::now() + timeout;
        let mut events = self.shared.events.lock().unwrap();
        loop {
            if let Some(event) = events.pop_front() {
                return Some(event);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            events = self.shared.ready.wait_timeout(events, left).unwrap().0;
        }
    }

    /// The current connection generation (1 at startup, +1 per restart).
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// Call Neovim on the current connection from the caller's thread. The
    /// session thread stays free to answer requests Lua makes meanwhile.
    pub fn call_nvim(
        &self,
        method: &str,
        params: Vec<Value>,
        timeout: Duration,
    ) -> Result<Value, String> {
        let client = self
            .shared
            .client
            .lock()
            .unwrap()
            .clone()
            .ok_or("not connected")?;
        client.call(method, params, timeout)
    }

    pub fn startup_timings(&self) -> StartupTimings {
        self.shared.timings.lock().unwrap().clone()
    }

    pub fn record_hwnd_shown(&self) {
        let mut t = self.shared.timings.lock().unwrap();
        let ms = ms_since(t.process_start);
        t.hwnd_shown_ms.get_or_insert(ms);
    }

    pub fn record_gpu_ready(&self) {
        let mut t = self.shared.timings.lock().unwrap();
        let ms = ms_since(t.process_start);
        t.gpu_ready_ms.get_or_insert(ms);
    }

    /// The hardware device took over from the WARP bootstrap device.
    pub fn record_hw_gpu_ready(&self) {
        let mut t = self.shared.timings.lock().unwrap();
        let ms = ms_since(t.process_start);
        t.hw_gpu_ready_ms.get_or_insert(ms);
    }

    /// The first Present showing Neovim content.
    pub fn record_first_present(&self) {
        let mut t = self.shared.timings.lock().unwrap();
        let ms = ms_since(t.process_start);
        t.first_present_ms.get_or_insert(ms);
    }

    /// `--bench-keys`: a frame shows the key pressed at `pressed`.
    pub fn record_key_shown(&self, idle: bool, pressed: Instant, foreground: bool) {
        let mut t = self.shared.timings.lock().unwrap();
        t.keys_foreground = Some(t.keys_foreground.unwrap_or(true) && foreground);
        if idle {
            t.idle_key_latency_ms = Some(ms_since(pressed));
        } else {
            t.first_key_shown_ms = Some(ms_since(t.process_start));
        }
    }

    /// Client-to-Resident-Host handoff time for `--use-daemon` launches.
    pub fn set_launcher_ipc_ms(&self, ms: f64) {
        self.shared.timings.lock().unwrap().launcher_ipc_ms = Some(ms);
    }

    pub fn record_idle_presents(&self, presents: u64) {
        self.shared.timings.lock().unwrap().idle_presents = Some(presents);
    }

    pub fn last_restart_timings(&self) -> Option<RestartTimings> {
        *self.shared.restart_timings.lock().unwrap()
    }

    /// True once the session thread has exited.
    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.tx.send(Msg::Ui(UiToCoreCommand::Shutdown));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for SessionHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ui_options() -> Vec<(Value, Value)> {
    ["ext_linegrid", "ext_multigrid", "ext_popupmenu", "rgb"]
        .map(|key| (key.into(), true.into()))
        .into()
}

fn client_info_params() -> Vec<Value> {
    let version = Value::Map(vec![
        ("major".into(), 0.into()),
        ("minor".into(), 1.into()),
        ("patch".into(), 0.into()),
    ]);
    vec![
        "vima".into(),
        version,
        "ui".into(),
        Value::Map(Vec::new()),
        Value::Map(vec![("license".into(), "MIT".into())]),
    ]
}

/// `g:vima`, so user config can detect the GUI from the start.
fn vima_var_params() -> Vec<Value> {
    vec!["vima".into(), true.into()]
}

fn api_channel_id(api: &Value) -> Result<u64, String> {
    api[0]
        .as_u64()
        .ok_or_else(|| "nvim_get_api_info: missing channel".into())
}

fn set_title(params: &[Value]) -> Option<String> {
    params.iter().rev().find_map(|group| {
        let group = group.as_array()?;
        (group.first()?.as_str()? == "set_title")
            .then(|| {
                group
                    .last()?
                    .as_array()?
                    .first()?
                    .as_str()
                    .map(str::to_owned)
            })
            .flatten()
    })
}

fn mouse_button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Middle => "middle",
        MouseButton::Right => "right",
        MouseButton::X1 => "x1",
        MouseButton::X2 => "x2",
    }
}

fn mouse_modifiers(mods: Modifiers) -> String {
    let mut s = String::new();
    for (on, prefix) in [
        (mods.shift, "S-"),
        (mods.ctrl, "C-"),
        (mods.alt, "A-"),
        (mods.meta, "D-"),
    ] {
        if on {
            s.push_str(prefix);
        }
    }
    s
}

struct Session {
    config: Config,
    cli: CliArgs,
    fonts: Box<dyn FontMetrics + Send>,
    /// Builds the real `fonts` once Neovim is spawning, and every measurer.
    fonts_factory: FontsFactory,
    shared: Arc<Shared>,
    tx: Sender<Msg>,
    conn: Option<Connection>,
    last_generation: u64,
    grid: GridManager,
    restart: RestartController,
    detach: WindowDetachManager,
    focus: FocusSyncState,
    browser: BrowserManager,
    ime: ImeCoordinator,
    dpi: DpiScale,
    cell: CellMetrics,
    size: Option<(u32, u32)>,
    /// Attach with this size before the UI has measured its window.
    initial_hint: Option<(u32, u32)>,
    grid_cache: HashMap<u64, Arc<GridSnapshot>>,
    multicursor: MulticursorState,
    grid_version: u64,
    latest: Arc<RenderSnapshot>,
    font_changes: Vec<(FontRole, FontSpec)>,
    restart_banner: Option<StatusBanner>,
    notice_banner: Option<StatusBanner>,
    shown_banner: Option<StatusBanner>,
    lua_grid_synced: bool,
    widths: AutoWidths,
    mouse_grab: Option<u64>,
    pending_focus: Option<(i64, u64, Instant)>,
    last_main_winid: Option<i64>,
    exit_check_needed: bool,
}

impl Session {
    fn new(
        config: Config,
        cli: CliArgs,
        fonts_factory: FontsFactory,
        shared: Arc<Shared>,
        tx: Sender<Msg>,
        hint: Option<InitialAttachHint>,
    ) -> Self {
        let dpi = hint.map_or(DpiScale::DEFAULT, |h| h.dpi);
        // Placeholders until `load_fonts`, which runs right after Neovim is
        // spawned and before any message is handled.
        let fonts: Box<dyn FontMetrics + Send> = Box::new(gui_platform::MockFontMetrics);
        let cell = CellMetrics {
            dpi,
            ..CellMetrics::default()
        };
        Self {
            fonts_factory,
            grid: GridManager::default(),
            browser: BrowserManager::new(config.browser.clone(), 0, false),
            widths: AutoWidths::new(
                &config.cellwidths,
                config.font.editor.clone(),
                cli.cache_dir.as_deref(),
            ),
            config,
            cli,
            fonts,
            shared,
            tx,
            conn: None,
            last_generation: 0,
            restart: RestartController::new(),
            detach: WindowDetachManager::new(),
            focus: FocusSyncState::default(),
            ime: ImeCoordinator::new(),
            dpi,
            cell,
            size: None,
            initial_hint: hint.map(|h| (h.cols, h.rows)),
            grid_cache: HashMap::new(),
            multicursor: MulticursorState::default(),
            grid_version: 0,
            latest: Arc::default(),
            font_changes: Vec::new(),
            restart_banner: None,
            notice_banner: None,
            shown_banner: None,
            lua_grid_synced: false,
            mouse_grab: None,
            pending_focus: None,
            last_main_winid: None,
            exit_check_needed: false,
        }
    }

    fn emit(&self, event: CoreToUiEvent) {
        self.shared.push(event);
    }

    fn load_fonts(&mut self) {
        match (self.fonts_factory)() {
            Ok(fonts) => self.fonts = fonts,
            // The UI's own font setup reports the failure and exits.
            Err(e) => log::error!("fonts: {e}"),
        }
        self.cell = self.fonts.primary_cell_metrics(FontRole::Editor, self.dpi);
    }

    fn run(mut self, rx: Receiver<Msg>) {
        if let Err(reason) = self.connect_initial() {
            log::error!("{reason}");
            self.finish(Some(reason));
            return;
        }
        loop {
            let msg = match self.pending_focus {
                Some((_, _, deadline)) => {
                    rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                }
                None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            let keep_going = match msg {
                Ok(Msg::Rpc(incoming)) => self.on_rpc(incoming),
                Ok(Msg::Ui(command)) => self.on_ui(command),
                Ok(Msg::Async(result)) => {
                    if let Err(reason) = self.on_async(result) {
                        log::error!("{reason}");
                        self.finish(Some(reason));
                        return;
                    }
                    true
                }
                Err(RecvTimeoutError::Timeout) => {
                    self.ime.finish_completion();
                    self.flush_pending_focus();
                    true
                }
                Err(RecvTimeoutError::Disconnected) => false,
            };
            if !keep_going {
                break;
            }
        }
        self.drop_connection();
        self.shared.finished.store(true, Ordering::Release);
    }

    fn finish(&mut self, reason: Option<String>) {
        self.drop_connection();
        self.emit(CoreToUiEvent::SessionExited { reason });
        self.shared.finished.store(true, Ordering::Release);
    }

    fn drop_connection(&mut self) {
        if let Some(conn) = self.conn.take() {
            conn.client.shutdown();
        }
        *self.shared.client.lock().unwrap() = None;
    }

    fn open_connection(&mut self, stream: RpcStream) -> Arc<RpcClient> {
        self.last_generation += 1;
        let generation = self.last_generation;
        let info = stream.info.clone();
        let (rpc_tx, rpc_rx) = mpsc::channel();
        let client = Arc::new(RpcClient::new(stream, generation, rpc_tx));
        let forward = self.tx.clone();
        thread::spawn(move || {
            for incoming in rpc_rx {
                if forward.send(Msg::Rpc(incoming)).is_err() {
                    break;
                }
            }
        });
        let (job_tx, job_rx) = mpsc::channel();
        let worker_client = client.clone();
        thread::spawn(move || run_worker(worker_client, job_rx));
        self.conn = Some(Connection {
            client: client.clone(),
            worker: job_tx,
            generation,
            chan_id: 0,
            attach_sent_ms: None,
            info,
        });
        client
    }

    fn publish_connection(&self) {
        let conn = self.conn.as_ref().expect("connected");
        *self.shared.client.lock().unwrap() = Some(conn.client.clone());
        self.shared
            .generation
            .store(conn.generation, Ordering::Release);
    }

    /// Spawn (or dial) Neovim before anything else, then build the fonts
    /// while it starts up.
    fn connect_initial(&mut self) -> Result<(), String> {
        let target = self.config.connection.clone();
        let stream = connect(
            &target,
            self.cli.nvim_launch(&target),
            self.config.startup.runtime_lua_dir.as_deref(),
            self.cli.cwd.as_deref(),
        )?;
        {
            let mut t = self.shared.timings.lock().unwrap();
            t.nvim_spawned_ms = Some(ms_since(t.process_start));
        }
        let client = self.open_connection(stream);
        let info = client.info.clone();
        self.browser = BrowserManager::new(
            self.config.browser.clone(),
            client.generation,
            BrowserManager::is_connection_authorized(&info, &self.config.browser),
        );
        self.publish_connection();
        client.notify("nvim_set_client_info", client_info_params())?;
        client.notify("nvim_set_var", vima_var_params())?;
        // Speculative attach: Neovim starts its first redraw while the fonts
        // load here and the UI measures its window. Redraws are only handled
        // by the message loop, after `load_fonts`.
        if let Some((cols, rows)) = self.initial_hint {
            self.size = Some((cols.max(1), rows.max(1)));
            self.attach_initial()?;
        }
        self.load_fonts();
        Ok(())
    }

    fn attach_initial(&mut self) -> Result<(), String> {
        // Let Neovim start drawing before we need its channel ID. The session
        // thread stays available for redraws and Lua requests during the call.
        self.send_ui_attach()?;
        let conn = self.conn.as_ref().expect("connected");
        let generation = conn.generation;
        let tx = self.tx.clone();
        conn.job(Job::Call {
            method: "nvim_get_api_info".into(),
            params: vec![],
            done: Box::new(move |result| {
                let _ = tx.send(Msg::Async(AsyncResult::ApiInfo { generation, result }));
            }),
        });
        Ok(())
    }

    fn send_ui_attach(&mut self) -> Result<(), String> {
        let (cols, rows) = self.size.ok_or("no grid size")?;
        let conn = self.conn.as_mut().ok_or("not connected")?;
        conn.client.send_ui_attach(cols, rows, ui_options())?;
        let mut t = self.shared.timings.lock().unwrap();
        let ms = ms_since(t.process_start);
        conn.attach_sent_ms = Some(*t.attach_sent_ms.get_or_insert(ms));
        Ok(())
    }

    fn complete_attach(&mut self, chan_id: u64) {
        let conn = self.conn.as_mut().expect("connected");
        conn.chan_id = chan_id;
        let generation = conn.generation;
        let attach_sent_ms = conn.attach_sent_ms.expect("UI attach sent");
        // Queue the SDK attach before announcing the connection, so anything
        // sent on this channel after `Attached` finds the Lua side ready.
        self.lua_attach();
        self.emit(CoreToUiEvent::Attached {
            generation,
            chan_id,
            attach_sent_ms,
        });
    }

    fn lua_attach(&self) {
        let Some(conn) = &self.conn else { return };
        let authorized = self.browser.is_authorized();
        let runtime_on_disk = self
            .config
            .startup
            .runtime_lua_dir
            .as_deref()
            .is_some_and(|dir| dir.is_dir());
        // Trusted connections whose server cannot read runtime-lua get the
        // SDK through package.preload, only if require('vima') fails there.
        let bootstrap = if conn.info.is_local {
            !runtime_on_disk
        } else {
            authorized
        };
        let caps = lua_bridge::attach_caps(authorized, !conn.info.is_local);
        let params = lua_bridge::attach_args(conn.chan_id, conn.generation, caps, bootstrap);
        if let Err(error) = conn.client.notify("nvim_exec_lua", params) {
            log::warn!("vima._attach: {error}");
        }
    }

    fn input_enabled(&self) -> bool {
        self.conn.is_some() && !self.restart.is_reconnecting() && !self.restart.is_failed()
    }

    fn current_conn(&self, generation: u64) -> Option<&Connection> {
        self.conn.as_ref().filter(|c| c.generation == generation)
    }

    // ---- RPC ------------------------------------------------------------

    fn on_rpc(&mut self, incoming: RpcIncoming) -> bool {
        match incoming {
            RpcIncoming::Notification {
                generation,
                method,
                params,
            } => {
                if self.current_conn(generation).is_none() {
                    return true;
                }
                match method.as_str() {
                    "redraw" => self.on_redraw(&params),
                    "nvim_error_event" => {
                        log::debug!("nvim error event: {params:?}");
                        // E37 aborts :restart without closing the channel.
                        self.exit_check_needed |= self.restart.is_pending();
                    }
                    _ => match lua_bridge::decode_lua_notification(&method, &params) {
                        Some(message) => self.on_lua(generation, message),
                        None => log::debug!("ignoring notification {method}"),
                    },
                }
                self.check_exit_reason();
                true
            }
            RpcIncoming::Request {
                generation,
                msgid,
                method,
                params,
            } => {
                self.on_request(generation, msgid, &method, &params);
                true
            }
            RpcIncoming::Closed { generation, error } => {
                if self.current_conn(generation).is_none() {
                    return true;
                }
                self.on_closed(error)
            }
        }
    }

    /// Lua requests are answered here, immediately, from in-memory state.
    fn on_request(&mut self, generation: u64, msgid: u32, method: &str, params: &[Value]) {
        let Some(client) = self.current_conn(generation).map(|c| c.client.clone()) else {
            return;
        };
        let response = match lua_bridge::decode_lua_request(method, params) {
            Some(LuaMessage::BrowserCmd {
                generation: lua_generation,
                op,
                id,
                opts,
            }) => {
                let (response, actions) =
                    self.browser
                        .handle_lua_command(lua_generation, &op, id, &opts);
                self.emit_browser_actions(actions);
                Ok(response)
            }
            _ => Err(Value::from(format!("vima: unknown request '{method}'"))),
        };
        let result = match response {
            Ok(value) => client.respond(msgid, Value::Nil, value),
            Err(error) => client.respond(msgid, error, Value::Nil),
        };
        if let Err(error) = result {
            log::debug!("responding to {method}: {error}");
        }
    }

    fn on_lua(&mut self, generation: u64, message: LuaMessage) {
        if message.generation() != Some(generation) {
            return;
        }
        match message {
            LuaMessage::Grid { method, payload } => {
                if self
                    .grid
                    .apply_lua_notification(generation, &method, &payload)
                {
                    self.lua_grid_synced |= method == "vima_grid_snapshot";
                    self.publish_lua_changes();
                }
            }
            LuaMessage::CellWidths { supported, .. } => {
                let action = self.widths.on_support(supported);
                self.run_widths(action);
                self.publish_lua_changes();
            }
            LuaMessage::CellWidthsApplied { seq, error, .. } => {
                if let Some(error) = error {
                    log::warn!("setcellwidths: {error}");
                }
                if self.widths.on_applied(seq) {
                    self.publish_lua_changes();
                }
            }
            LuaMessage::MulticursorInit {
                tracking, visual, ..
            } => {
                self.multicursor.namespaces = Some([tracking, visual]);
            }
            LuaMessage::Multicursor { windows, .. } => {
                self.multicursor.update(windows);
                if self.latest.generation == generation && !self.grid.has_pending_redraw() {
                    let snapshot = self.build_snapshot();
                    self.publish_snapshot(snapshot);
                }
            }
            LuaMessage::ModeChanged { new_mode, .. } => self.on_mode(&new_mode),
            LuaMessage::WindowDetach {
                winid,
                width,
                height,
                ..
            } => self.lua_window_call(
                lua_bridge::window_externalize_call(winid, width, height),
                move |generation, result| AsyncResult::Externalize { generation, result },
            ),
            LuaMessage::WindowReattach { winid, .. } => {
                let window_id = self.detach.window_for_winid(winid);
                self.lua_window_call(
                    lua_bridge::window_reattach_call(winid),
                    move |generation, result| match window_id {
                        Some(window_id) => AsyncResult::Reattach {
                            generation,
                            window_id,
                            result,
                        },
                        None => AsyncResult::Externalize { generation, result },
                    },
                );
            }
            LuaMessage::BrowserCmd { .. } => {}
        }
    }

    /// Present what Lua changed (a grid's font, settling) without waiting
    /// for Neovim's next flush, unless a redraw batch is only partly staged.
    fn publish_lua_changes(&mut self) {
        if self.latest.generation == 0 || self.grid.has_pending_redraw() {
            return;
        }
        let roles_changed = self.grid.classify();
        if roles_changed {
            self.grid.take_dirty_rows();
        }
        if roles_changed || self.lua_settled() != self.latest.lua_settled {
            let snapshot = self.build_snapshot();
            self.publish_snapshot(snapshot);
        } else {
            self.emit_browser_snapshot();
        }
    }

    fn lua_settled(&self) -> bool {
        self.lua_grid_synced && self.widths.settled()
    }

    /// Carry out the next step of the automatic cell widths.
    fn run_widths(&mut self, action: cellwidths::Action) {
        match action {
            cellwidths::Action::Nothing => {}
            cellwidths::Action::Apply { seq, wide } => {
                if let Some(conn) = &self.conn {
                    let params = lua_bridge::cellwidths_apply_call(conn.generation, seq, &wide);
                    conn.notify("nvim_exec_lua", params);
                }
            }
            cellwidths::Action::Measure { key, font } => {
                // Off the session thread: redraws and input keep flowing while
                // a font is measured for the first time.
                let factory = self.fonts_factory.clone();
                let candidates = self.widths.candidates();
                let tx = self.tx.clone();
                let spawned =
                    thread::Builder::new()
                        .name("vima-cellwidths".into())
                        .spawn(move || {
                            let result = factory().map(|mut fonts| {
                                fonts.set_font_spec(FontRole::Editor, font);
                                cellwidths::measure(&mut *fonts, &candidates)
                            });
                            let _ = tx
                                .send(Msg::Async(AsyncResult::CellWidthsMeasured { key, result }));
                        });
                if let Err(e) = spawned {
                    log::warn!("cell widths not measured: {e}");
                }
            }
        }
    }

    fn lua_window_call(
        &self,
        params: Vec<Value>,
        wrap: impl FnOnce(u64, Result<(), String>) -> AsyncResult + Send + 'static,
    ) {
        let Some(conn) = &self.conn else { return };
        let generation = conn.generation;
        let tx = self.tx.clone();
        conn.job(Job::Call {
            method: "nvim_exec_lua".into(),
            params,
            done: Box::new(move |result| {
                let result = result.and_then(|v| lua_bridge::lua_result(&v));
                let _ = tx.send(Msg::Async(wrap(generation, result)));
            }),
        });
    }

    fn on_mode(&mut self, mode: &str) {
        if let Some(directive) = self.ime.on_mode_changed(mode) {
            self.emit(CoreToUiEvent::ImeDirective(directive));
        }
        // Leaving a confirm prompt without exiting cancels a pending restart.
        self.exit_check_needed |= self.restart.is_pending();
    }

    /// Ask for `v:exitreason` without blocking: `""` means the pending
    /// restart was canceled and the old server keeps running.
    fn check_exit_reason(&mut self) {
        if !std::mem::take(&mut self.exit_check_needed) {
            return;
        }
        let (Some(token), Some(conn)) = (self.restart.pending_token(), &self.conn) else {
            return;
        };
        let client = conn.client.clone();
        let generation = conn.generation;
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = client.call("nvim_get_vvar", vec!["exitreason".into()], CALL_TIMEOUT);
            let _ = tx.send(Msg::Async(AsyncResult::ExitReason {
                generation,
                token,
                result,
            }));
        });
    }

    fn on_redraw(&mut self, params: &[Value]) {
        if let Some(title) = set_title(params) {
            self.emit(CoreToUiEvent::TitleChanged(title));
        }
        for event in parse_redraw_params(params) {
            match event {
                RedrawEvent::Restart {
                    listen_addr,
                    chan_config,
                } => self.on_restart_event(listen_addr, chan_config),
                RedrawEvent::WinExtmark { namespace } => {
                    if let Some(conn) = &self.conn {
                        self.multicursor.start_if_needed(namespace, conn);
                    }
                }
                RedrawEvent::ModeChange { ref mode, .. } => {
                    let mode = mode.clone();
                    self.on_mode(&mode);
                    self.apply(event);
                }
                RedrawEvent::OptionSet {
                    ref name,
                    ref value,
                } => {
                    if name == "guifont"
                        && let Some(font) = value.as_str().and_then(parse_guifont)
                    {
                        let base = &self.config.font.editor;
                        // 'guifont' list entries first, then the configured ones.
                        let mut fallbacks = font.fallbacks;
                        for f in &base.fallbacks {
                            if !fallbacks.contains(f) {
                                fallbacks.push(f.clone());
                            }
                        }
                        let spec = FontSpec {
                            family: font.family,
                            size_pt: font.size_pt.unwrap_or(base.size_pt),
                            fallbacks,
                        };
                        self.fonts.set_font_spec(FontRole::Editor, spec.clone());
                        self.font_changes.push((FontRole::Editor, spec.clone()));
                        self.cell = self.fonts.primary_cell_metrics(FontRole::Editor, self.dpi);
                        let action = self.widths.on_font(spec);
                        self.run_widths(action);
                    }
                    self.apply(event);
                }
                RedrawEvent::Flush => {
                    self.apply(event);
                    self.on_flush();
                }
                event => {
                    self.apply(event);
                }
            }
        }
    }

    fn apply(&mut self, event: RedrawEvent) -> bool {
        self.grid.apply_event(event)
    }

    fn on_restart_event(&mut self, listen_addr: String, chan_config: Value) {
        let supports = self.conn.as_ref().is_some_and(|c| c.info.supports_restart);
        match self
            .restart
            .on_restart_event(listen_addr, chan_config, supports)
        {
            Ok(()) => {
                // Input stays enabled: a confirm prompt may need an answer.
                self.restart_banner = Some(StatusBanner::new(
                    BannerKind::Info,
                    "Restarting Neovim (waiting for the current session to exit)",
                ));
                self.exit_check_needed = true;
            }
            Err(reason) if self.restart.is_failed() => {
                self.restart_banner = Some(StatusBanner {
                    kind: BannerKind::Error,
                    message: format!("Restart failed: {reason}"),
                    actions: vec![BannerAction::Exit],
                });
                self.exit_check_needed = true;
            }
            Err(reason) => log::info!("{reason}"),
        }
        self.sync_banner();
    }

    fn on_flush(&mut self) {
        {
            let mut t = self.shared.timings.lock().unwrap();
            if t.first_flush_ms.is_none() {
                t.first_flush_ms = Some(ms_since(t.process_start));
            }
        }
        // The first screen is up: drop the spawned Neovim's startup boost so
        // its `:terminal` jobs and LSP servers run at normal priority. Every
        // flush, not only the process's first, so a restarted Neovim is
        // restored too; after the first call this is one uncontended lock.
        if let Some(conn) = &self.conn {
            conn.client.restore_normal_priority();
        }
        if self.restart.is_reconnecting()
            && let Some(timings) = self.restart.on_first_flush()
        {
            log::info!("restart timings {}", timings.to_json_line());
            *self.shared.restart_timings.lock().unwrap() = Some(timings);
            self.restart_banner = None;
            self.sync_banner();
        }

        let externals: Vec<ExternalPlacement> = self
            .grid
            .grids
            .values()
            .filter_map(|g| match &g.position {
                GridPlacement::External(e) => Some(ExternalPlacement {
                    grid_id: g.id,
                    winid: e.win,
                    cols: g.cols as u32,
                    rows: g.rows as u32,
                }),
                _ => None,
            })
            .collect();
        let changes = self.detach.reconcile(&externals);
        for window_id in changes.closed {
            self.emit(CoreToUiEvent::ExternalWindowClose { window_id });
        }
        for e in changes.opened {
            self.emit(CoreToUiEvent::ExternalWindowOpen {
                window_id: e.window_id,
                grid_id: e.grid_id,
                winid: e.winid,
                cols: e.last_cols,
                rows: e.last_rows,
            });
        }

        // Track Neovim's current window from the committed cursor grid. This
        // never raises an OS window.
        if let Some(winid) = self
            .grid
            .cursor
            .and_then(|c| self.grid.grids.get(&c.grid))
            .and_then(|g| g.winid)
        {
            self.focus.on_nvim_win_enter(winid);
            if self.detach.window_for_winid(winid).is_none() {
                self.last_main_winid = Some(winid);
            }
        }

        let snapshot = self.build_snapshot();
        self.publish_snapshot(snapshot);
    }

    fn publish_snapshot(&mut self, mut snapshot: RenderSnapshot) {
        let actions = {
            let surfaces = &snapshot.surfaces;
            let grid = &self.grid;
            let cell = self.cell;
            self.browser
                .update_anchors(&|mode| resolve_browser_anchor(mode, surfaces, cell, grid))
        };
        for action in actions {
            self.emit(CoreToUiEvent::BrowserAction(action));
        }
        snapshot.browsers = self.browser.surfaces();
        let snapshot = Arc::new(snapshot);
        self.latest = snapshot.clone();
        self.emit(CoreToUiEvent::RedrawReady {
            generation: snapshot.generation,
            snapshot,
        });
    }

    fn emit_browser_actions(&mut self, mut actions: Vec<BrowserHostAction>) {
        if self.latest.generation > 0 {
            let surfaces = &self.latest.surfaces;
            let grid = &self.grid;
            let cell = self.cell;
            self.browser.resolve_action_anchors(&mut actions, &|mode| {
                resolve_browser_anchor(mode, surfaces, cell, grid)
            });
        }
        for action in actions {
            self.emit(CoreToUiEvent::BrowserAction(action));
        }
        self.emit_browser_snapshot();
    }

    fn emit_browser_snapshot(&mut self) {
        if self.latest.generation == 0 {
            return;
        }
        let actions = {
            let surfaces = &self.latest.surfaces;
            let grid = &self.grid;
            let cell = self.cell;
            self.browser
                .update_anchors(&|mode| resolve_browser_anchor(mode, surfaces, cell, grid))
        };
        for action in actions {
            self.emit(CoreToUiEvent::BrowserAction(action));
        }
        let surfaces = self.browser.surfaces();
        if surfaces != self.latest.browsers {
            let mut snapshot = (*self.latest).clone();
            snapshot.dirty_rows.clear();
            snapshot.font_changes.clear();
            snapshot.browsers = surfaces;
            let snapshot = Arc::new(snapshot);
            self.latest = snapshot.clone();
            self.emit(CoreToUiEvent::RedrawReady {
                generation: snapshot.generation,
                snapshot,
            });
        }
    }

    fn clear_notice(&mut self) {
        if self.notice_banner.take().is_some() {
            self.sync_banner();
        }
    }

    fn banner(&self) -> Option<StatusBanner> {
        self.restart_banner
            .clone()
            .or_else(|| self.notice_banner.clone())
    }

    fn sync_banner(&mut self) {
        let banner = self.banner();
        if banner != self.shown_banner {
            self.shown_banner = banner.clone();
            self.emit(CoreToUiEvent::StatusBanner(banner));
        }
    }

    fn build_snapshot(&mut self) -> RenderSnapshot {
        let changed = std::mem::take(&mut self.grid.changed_rows);
        self.grid_cache
            .retain(|id, _| self.grid.grids.contains_key(id));
        let mut grids = HashMap::new();
        for (id, g) in &self.grid.grids {
            let cached = self.grid_cache.get(id).filter(|s| {
                !changed.contains_key(id)
                    && s.cols == g.cols
                    && s.rows == g.rows
                    && s.winid == g.winid
                    && s.font_role == self.grid.font_role_for_grid(*id)
            });
            let snapshot = match cached {
                Some(s) => s.clone(),
                None => {
                    self.grid_version += 1;
                    let s = Arc::new(GridSnapshot {
                        id: *id,
                        cols: g.cols,
                        rows: g.rows,
                        cells: g.cells.clone(),
                        winid: g.winid,
                        font_role: self.grid.font_role_for_grid(*id),
                        version: self.grid_version,
                    });
                    self.grid_cache.insert(*id, s.clone());
                    s
                }
            };
            grids.insert(*id, snapshot);
        }
        let surfaces = compute_surfaces(&self.grid, &self.detach, self.cell);
        let mut window_grids: HashMap<WindowId, Vec<u64>> = HashMap::new();
        let mut ordered: Vec<&GridSurface> = surfaces.iter().collect();
        ordered.sort_by_key(|s| (s.layer, s.zindex, s.compindex));
        for s in ordered {
            window_grids.entry(s.window_id).or_default().push(s.grid_id);
        }
        let popupmenu = self
            .grid
            .popupmenu
            .as_ref()
            .and_then(|p| popupmenu_surface(p, &surfaces, self.cell));
        RenderSnapshot {
            generation: self.conn.as_ref().map_or(0, |c| c.generation),
            default_colors: self.grid.hl_table.defaults,
            hl_table: Arc::new(self.grid.hl_table.clone()),
            cell_metrics: self.cell,
            grids,
            surfaces,
            cursor: self.grid.cursor,
            mode: self.grid.mode.clone(),
            mode_idx: self.grid.mode_idx,
            multicursors: self.multicursor.windows.clone(),
            cursor_style_enabled: self.grid.cursor_style_enabled,
            mode_info: Arc::new(self.grid.styles.clone()),
            popupmenu,
            popupmenu_items: self.grid.popupmenu.clone().map(Arc::new),
            window_grids,
            browsers: self.browser.surfaces(),
            banner: self.banner(),
            font_changes: std::mem::take(&mut self.font_changes),
            dirty_rows: changed,
            input_enabled: self.input_enabled(),
            lua_settled: self.lua_settled(),
        }
    }

    // ---- Disconnect and restart ----------------------------------------

    fn on_closed(&mut self, error: Option<String>) -> bool {
        self.drop_connection();
        if let Some((listen_addr, chan_config, _)) = self.restart.on_old_channel_closed() {
            let directive = self.ime.on_restart_or_disconnect();
            self.emit(CoreToUiEvent::ImeDirective(directive));
            self.restart_banner = Some(StatusBanner::new(
                BannerKind::Info,
                "Reconnecting to the restarted Neovim",
            ));
            self.sync_banner();
            self.reconnect(listen_addr, chan_config);
            return true;
        }
        if let Some(stage) = self.restart.reconnecting_stage() {
            let reason = error.unwrap_or_else(|| "restarted Neovim closed unexpectedly".into());
            log::warn!("restart failed while {stage}: {reason}");
            self.restart.on_reconnect_failure(stage, reason.clone());
            self.restart_banner = Some(StatusBanner {
                kind: BannerKind::Error,
                message: format!("Restart failed while {stage}: {reason}"),
                actions: vec![BannerAction::Retry, BannerAction::Exit],
            });
            self.sync_banner();
            return true;
        }
        if self.restart.is_failed() {
            // Keep the GUI and the failure banner; the user chooses Exit.
            return true;
        }
        self.emit(CoreToUiEvent::SessionExited { reason: error });
        false
    }

    fn reconnect(&mut self, listen_addr: String, chan_config: Value) {
        match self.try_reconnect(&listen_addr, chan_config) {
            Ok(()) => {}
            Err((stage, reason)) => {
                log::warn!("restart failed while {stage}: {reason}");
                self.drop_connection();
                self.restart.on_reconnect_failure(stage, reason.clone());
                self.restart_banner = Some(StatusBanner {
                    kind: BannerKind::Error,
                    message: format!("Restart failed while {stage}: {reason}"),
                    actions: vec![BannerAction::Retry, BannerAction::Exit],
                });
                self.sync_banner();
            }
        }
    }

    fn try_reconnect(
        &mut self,
        listen_addr: &str,
        chan_config: Value,
    ) -> Result<(), (RestartStage, String)> {
        use RestartStage::*;
        let stream = connect_named_pipe(listen_addr, PIPE_TIMEOUT)
            .map_err(|e| (ConnectingPipe, format!("{listen_addr}: {e}")))?;
        let client = self.open_connection(stream);
        self.restart.on_stage(RestoringChannel);
        // Restore the channel exactly as the old server described it, before
        // attaching (detach = false must hold for the new channel).
        client
            .call("nvim_chan_set", vec![0.into(), chan_config], CALL_TIMEOUT)
            .map_err(|e| (RestoringChannel, format!("nvim_chan_set: {e}")))?;
        self.restart.on_stage(AttachingUi);
        let api = client
            .call("nvim_get_api_info", vec![], CALL_TIMEOUT)
            .map_err(|e| (AttachingUi, format!("nvim_get_api_info: {e}")))?;
        let chan_id = api_channel_id(&api).map_err(|e| (AttachingUi, e))?;
        client
            .notify("nvim_set_client_info", client_info_params())
            .map_err(|e| (AttachingUi, e))?;
        client
            .notify("nvim_set_var", vima_var_params())
            .map_err(|e| (AttachingUi, e))?;
        let info = client.info.clone();
        let generation = client.generation;

        // Rebuild every association for the new server before it draws.
        self.grid = GridManager::default();
        self.grid_cache.clear();
        self.multicursor = MulticursorState::default();
        self.lua_grid_synced = false;
        self.widths.on_connection();
        self.notice_banner = None;
        self.mouse_grab = None;
        self.pending_focus = None;
        self.last_main_winid = None;
        self.focus.reset();
        for window_id in self.detach.on_restart() {
            self.emit(CoreToUiEvent::ExternalWindowClose { window_id });
        }
        let authorized = BrowserManager::is_connection_authorized(&info, &self.config.browser);
        for action in self.browser.on_restart(generation, authorized) {
            self.emit(CoreToUiEvent::BrowserAction(action));
        }
        self.publish_connection();
        self.send_ui_attach().map_err(|e| (AttachingUi, e))?;
        self.complete_attach(chan_id);
        self.restart.on_stage(RebuildingSession);
        Ok(())
    }

    fn retry_restart(&mut self) {
        if let Some((listen_addr, chan_config)) = self.restart.request_manual_retry() {
            self.restart_banner = Some(StatusBanner::new(
                BannerKind::Info,
                "Reconnecting to the restarted Neovim",
            ));
            self.sync_banner();
            self.reconnect(listen_addr, chan_config);
        }
    }

    // ---- UI commands ------------------------------------------------------

    fn on_ui(&mut self, command: UiToCoreCommand) -> bool {
        use UiToCoreCommand as C;
        match command {
            C::InitialGridSize { cols, rows } => {
                let size = (cols.max(1), rows.max(1));
                match self.conn.as_ref() {
                    Some(conn) if conn.attach_sent_ms.is_none() => {
                        self.size = Some(size);
                        if let Err(reason) = self.attach_initial() {
                            self.emit(CoreToUiEvent::SessionExited {
                                reason: Some(reason),
                            });
                            return false;
                        }
                    }
                    // Attached with the hint: only a wrong guess costs a resize.
                    Some(conn) => {
                        if self.size != Some(size) {
                            conn.notify("nvim_ui_try_resize", vec![size.0.into(), size.1.into()]);
                            self.size = Some(size);
                        }
                    }
                    None => self.size = Some(size),
                }
            }
            C::ResizeGrid {
                grid_id,
                cols,
                rows,
            } => {
                let (cols, rows) = (cols.max(1), rows.max(1));
                if grid_id == 1 {
                    self.size = Some((cols, rows));
                }
                if let Some(conn) = self.conn.as_ref().filter(|c| c.attach_sent_ms.is_some()) {
                    if grid_id == 1 {
                        conn.notify("nvim_ui_try_resize", vec![cols.into(), rows.into()]);
                    } else {
                        conn.notify(
                            "nvim_ui_try_resize_grid",
                            vec![grid_id.into(), cols.into(), rows.into()],
                        );
                    }
                }
            }
            C::KeyInput { text } => {
                self.clear_notice();
                self.send_input(text);
            }
            C::ImeCommit { text, generation } => {
                let completing = self.ime.is_completing();
                if let Some(text) = self.ime.on_commit_text(&text, generation) {
                    self.clear_notice();
                    self.send_input(text);
                }
                if completing && !self.ime.is_completing() {
                    self.flush_pending_focus();
                }
            }
            C::ImePreedit(state) => {
                self.ime.on_preedit(state);
            }
            C::ImeKillFocus => {
                for directive in self.ime.on_unexpected_kill_focus() {
                    self.emit(CoreToUiEvent::ImeDirective(directive));
                }
            }
            C::MouseInput {
                window_id,
                button,
                action,
                mods,
                x,
                y,
            } => {
                if action == MouseAction::Press {
                    self.clear_notice();
                }
                self.on_mouse(window_id, button, action, mods, x, y);
            }
            C::WindowFocused { window_id } => self.on_window_focused(window_id),
            C::WindowCloseRequested { window_id } => {
                return self.on_window_close(window_id);
            }
            C::DpiChanged { dpi } => {
                self.dpi = dpi;
                self.cell = self.fonts.primary_cell_metrics(FontRole::Editor, dpi);
            }
            C::BrowserHostReady { id } => {
                let (actions, events) = self.browser.on_host_ready(id);
                self.emit_browser_actions(actions);
                self.send_browser_events(events);
            }
            C::BrowserHostInitFailed { id, reason } => {
                let events = self.browser.on_host_init_failed(id, &reason);
                self.emit_browser_snapshot();
                self.send_browser_events(events);
            }
            C::BrowserHostAttachFailed { id, reason } => {
                let events = self.browser.on_host_attach_failed(id, &reason);
                self.emit_browser_snapshot();
                self.send_browser_events(events);
            }
            C::BrowserHostEvent { id, kind } => {
                if let BrowserEventKind::FocusChanged { focused: true } = kind {
                    for directive in self.ime.on_host_focus_switch(InputTarget::Browser(id)) {
                        self.emit(CoreToUiEvent::ImeDirective(directive));
                    }
                }
                let event = self.browser.on_host_event(id, kind);
                self.emit_browser_snapshot();
                self.send_browser_events(event.into_iter().collect());
            }
            C::BrowserEvalResult {
                id,
                eval_req_id,
                doc_gen,
                ok,
                result,
                error,
            } => {
                if let Some(result) =
                    self.browser
                        .on_host_eval_result(id, eval_req_id, doc_gen, ok, result, error)
                    && let Some(conn) = &self.conn
                {
                    conn.notify(
                        "nvim_exec_lua",
                        lua_bridge::browser_eval_result_call(result.to_lua_payload()),
                    );
                }
            }
            C::BrowserHintsCollected {
                id,
                req_id,
                doc_gen,
                ok,
                items_json,
                error,
            } => {
                if let Some(result) = self
                    .browser
                    .on_host_hints_collected(id, req_id, doc_gen, ok, items_json, error)
                    && let Some(conn) = &self.conn
                {
                    conn.notify(
                        "nvim_exec_lua",
                        lua_bridge::browser_hints_collected_call(result.to_lua_payload()),
                    );
                }
            }
            C::RetryRestart => self.retry_restart(),
            C::Shutdown => return false,
        }
        true
    }

    fn send_input(&mut self, text: String) {
        if !self.input_enabled() || text.is_empty() {
            return;
        }
        if let Some(conn) = &self.conn {
            conn.job(Job::Input(text));
        }
    }

    fn send_browser_events(&self, events: Vec<SequencedBrowserEvent>) {
        let Some(conn) = &self.conn else { return };
        for event in events {
            if event.generation == conn.generation {
                conn.notify(
                    "nvim_exec_lua",
                    lua_bridge::browser_event_call(event.to_lua_payload()),
                );
            }
        }
    }

    fn on_window_focused(&mut self, window_id: WindowId) {
        let grid = self.detach.grid_for_window(window_id).unwrap_or_else(|| {
            self.grid
                .cursor
                .filter(|c| self.detach.window_for_grid(c.grid).is_none())
                .map_or(1, |c| c.grid)
        });
        for directive in self.ime.on_host_focus_switch(InputTarget::Neovim {
            window: window_id,
            grid,
        }) {
            self.emit(CoreToUiEvent::ImeDirective(directive));
        }
        let target = self
            .detach
            .winid_for_window(window_id)
            .or(if window_id == WindowId::MAIN {
                self.last_main_winid
            } else {
                None
            });
        if let Some((winid, focus_generation)) = self.focus.on_os_focus(window_id, target) {
            let deadline = Instant::now() + COMPLETION_GRACE;
            self.pending_focus = Some((winid, focus_generation, deadline));
            if !self.ime.is_completing() {
                self.flush_pending_focus();
            }
        }
    }

    /// Send a deferred `nvim_set_current_win` once the old target's
    /// composition was committed (or the grace period passed).
    fn flush_pending_focus(&mut self) {
        let Some((winid, focus_generation, _)) = self.pending_focus.take() else {
            return;
        };
        let Some(conn) = &self.conn else { return };
        let generation = conn.generation;
        let tx = self.tx.clone();
        conn.job(Job::Call {
            method: "nvim_set_current_win".into(),
            params: vec![crate::rpc::encode_win_handle(winid)],
            done: Box::new(move |result| {
                let _ = tx.send(Msg::Async(AsyncResult::SetCurrentWin {
                    generation,
                    focus_generation,
                    ok: result.is_ok(),
                }));
            }),
        });
    }

    fn on_window_close(&mut self, window_id: WindowId) -> bool {
        if window_id == WindowId::MAIN {
            match &self.conn {
                Some(conn) if conn.attach_sent_ms.is_some() && !self.restart.is_reconnecting() => {
                    conn.notify("nvim_command", vec!["confirm qall".into()]);
                    true
                }
                _ => {
                    self.emit(CoreToUiEvent::SessionExited { reason: None });
                    false
                }
            }
        } else {
            if let Some(winid) = self.detach.on_os_window_close_requested(window_id) {
                self.lua_window_call(
                    lua_bridge::window_reattach_call(winid),
                    move |generation, result| AsyncResult::Reattach {
                        generation,
                        window_id,
                        result,
                    },
                );
            }
            true
        }
    }

    fn on_mouse(
        &mut self,
        window_id: WindowId,
        button: MouseButton,
        action: MouseAction,
        mods: Modifiers,
        x: f32,
        y: f32,
    ) {
        if !self.input_enabled() {
            return;
        }
        let hit = hit_test(&self.latest, window_id, x, y);
        let (button_name, action_name) = match action {
            MouseAction::Press => (mouse_button_name(button), "press"),
            MouseAction::Release => (mouse_button_name(button), "release"),
            MouseAction::Drag => (mouse_button_name(button), "drag"),
            MouseAction::Move => ("move", ""),
            MouseAction::WheelVertical(d) => ("wheel", if d > 0.0 { "up" } else { "down" }),
            MouseAction::WheelHorizontal(d) => ("wheel", if d > 0.0 { "right" } else { "left" }),
        };
        let target = match (action, hit) {
            (MouseAction::Press, Some(HitTarget::Popupmenu { index })) => {
                if let Some(conn) = &self.conn {
                    conn.job(Job::Notify(
                        "nvim_select_popupmenu_item".into(),
                        vec![
                            (index as i64).into(),
                            true.into(),
                            false.into(),
                            Value::Map(Vec::new()),
                        ],
                    ));
                }
                return;
            }
            (MouseAction::Drag | MouseAction::Release, _) if self.mouse_grab.is_some() => {
                let grid = self.mouse_grab.expect("checked");
                if matches!(action, MouseAction::Release) {
                    self.mouse_grab = None;
                }
                self.grid_cell_at(window_id, grid, x, y)
            }
            (_, Some(HitTarget::Grid { grid_id, row, col })) => {
                if matches!(action, MouseAction::Press) {
                    self.mouse_grab = Some(grid_id);
                }
                Some((grid_id, row, col))
            }
            _ => None,
        };
        let (Some((grid_id, row, col)), Some(conn)) = (target, &self.conn) else {
            return;
        };
        conn.job(Job::Notify(
            "nvim_input_mouse".into(),
            vec![
                button_name.into(),
                action_name.into(),
                mouse_modifiers(mods).into(),
                grid_id.into(),
                (row as i64).into(),
                (col as i64).into(),
            ],
        ));
    }

    /// Clamp a drag position to the grabbed grid.
    fn grid_cell_at(
        &self,
        window_id: WindowId,
        grid_id: u64,
        x: f32,
        y: f32,
    ) -> Option<(u64, usize, usize)> {
        let surface = self
            .latest
            .surfaces
            .iter()
            .find(|s| s.grid_id == grid_id && s.window_id == window_id)?;
        let grid = self.latest.grids.get(&grid_id)?;
        let (row, col) = grid.cell_at(
            x - surface.rect.x,
            y - surface.rect.y,
            self.latest.cell_metrics,
        )?;
        Some((grid_id, row, col))
    }

    // ---- Asynchronous results ---------------------------------------------

    fn on_async(&mut self, result: AsyncResult) -> Result<(), String> {
        let current = self.conn.as_ref().map(|c| c.generation);
        match result {
            AsyncResult::ApiInfo { generation, result } => {
                if Some(generation) == current {
                    self.complete_attach(api_channel_id(&result?)?);
                }
            }
            AsyncResult::ExitReason {
                generation,
                token,
                result,
            } => {
                if Some(generation) == current
                    && let Ok(value) = result
                    && self
                        .restart
                        .on_exit_reason(token, value.as_str().unwrap_or_default())
                {
                    log::info!("restart canceled; continuing the current session");
                    self.restart_banner = None;
                    self.sync_banner();
                }
            }
            AsyncResult::Reattach {
                generation,
                window_id,
                result,
            } => {
                if Some(generation) != current {
                    return Ok(());
                }
                if let Err(reason) = result {
                    // The external window stays, with its buffer and jobs.
                    self.detach.on_reattach_failed(window_id);
                    self.notice(
                        BannerKind::Error,
                        format!("Could not reattach the window: {reason}"),
                    );
                }
            }
            AsyncResult::Externalize { generation, result } => {
                if Some(generation) == current
                    && let Err(reason) = result
                {
                    self.notice(
                        BannerKind::Warning,
                        format!("Window not detached: {reason}"),
                    );
                }
            }
            AsyncResult::SetCurrentWin {
                generation,
                focus_generation,
                ok,
            } => {
                if Some(generation) == current {
                    self.focus.on_set_current_win_result(focus_generation, ok);
                }
            }
            AsyncResult::CellWidthsMeasured { key, result } => match result {
                Ok(wide) => {
                    let action = self.widths.on_measured(key, wide);
                    self.run_widths(action);
                    self.publish_lua_changes();
                }
                Err(e) => {
                    log::warn!("cell widths not measured: {e}");
                    self.widths.on_measure_failed(&key);
                    self.publish_lua_changes();
                }
            },
        }
        Ok(())
    }

    fn notice(&mut self, kind: BannerKind, message: String) {
        log::warn!("{message}");
        self.notice_banner = Some(StatusBanner::new(kind, message));
        self.sync_banner();
    }
}

/// Pixel origin of a grid in its OS window.
fn grid_origin(
    grid: &GridManager,
    detach: &WindowDetachManager,
    cell: CellMetrics,
    id: u64,
    depth: u32,
) -> Option<(WindowId, PointF)> {
    let g = grid.grids.get(&id)?;
    let (cw, lh) = (cell.cell_width, cell.line_height);
    let point = |col: f32, row: f32| PointF {
        x: col * cw,
        y: row * lh,
    };
    Some(match &g.position {
        GridPlacement::Root => (WindowId::MAIN, PointF::default()),
        GridPlacement::Split(p) => (
            WindowId::MAIN,
            point(p.start_col as f32, p.start_row as f32),
        ),
        GridPlacement::External(_) => (detach.window_for_grid(id)?, PointF::default()),
        GridPlacement::Message(m) => (WindowId::MAIN, point(0.0, m.row as f32)),
        GridPlacement::Hidden => return None,
        GridPlacement::Float(f) => {
            if depth > 8 {
                return None;
            }
            let (window, anchor) = grid_origin(grid, detach, cell, f.anchor_grid, depth + 1)?;
            if window == WindowId::MAIN && f.screen_row >= 0 && f.screen_col >= 0 {
                (window, point(f.screen_col as f32, f.screen_row as f32))
            } else {
                let (w, h) = (g.cols as f32 * cw, g.rows as f32 * lh);
                let mut x = anchor.x + f.anchor_col as f32 * cw;
                let mut y = anchor.y + f.anchor_row as f32 * lh;
                if matches!(f.anchor, FloatAnchor::NE | FloatAnchor::SE) {
                    x -= w;
                }
                if matches!(f.anchor, FloatAnchor::SW | FloatAnchor::SE) {
                    y -= h;
                }
                (window, PointF { x, y })
            }
        }
    })
}

fn compute_surfaces(
    grid: &GridManager,
    detach: &WindowDetachManager,
    cell: CellMetrics,
) -> Vec<GridSurface> {
    let mut surfaces: Vec<GridSurface> = grid
        .grids
        .values()
        .filter(|g| g.rows > 0 && g.cols > 0)
        .filter_map(|g| {
            let (window_id, origin) = grid_origin(grid, detach, cell, g.id, 0)?;
            let (layer, zindex, compindex, mouse_enabled) = match &g.position {
                GridPlacement::Root => (SurfaceLayer::Root, 0, 0, true),
                GridPlacement::Split(_) => (SurfaceLayer::Split, 0, 0, true),
                GridPlacement::External(_) => (SurfaceLayer::External, 0, 0, true),
                GridPlacement::Message(m) => (SurfaceLayer::Message, m.zindex, m.compindex, true),
                GridPlacement::Float(f) => {
                    (SurfaceLayer::Float, f.zindex, f.compindex, f.mouse_enabled)
                }
                GridPlacement::Hidden => return None,
            };
            Some(GridSurface {
                grid_id: g.id,
                window_id,
                winid: g.winid,
                layer,
                rect: RectF {
                    x: origin.x,
                    y: origin.y,
                    width: g.cols as f32 * cell.cell_width,
                    height: g.rows as f32 * cell.line_height,
                },
                zindex,
                compindex,
                mouse_enabled,
            })
        })
        .collect();
    surfaces.sort_by_key(|s| s.grid_id);
    surfaces
}

fn popupmenu_surface(
    pum: &Popupmenu,
    surfaces: &[GridSurface],
    cell: CellMetrics,
) -> Option<PopupmenuSurface> {
    const MAX_ROWS: usize = 15;
    if pum.items.is_empty() {
        return None;
    }
    let anchor_grid = if pum.grid == u64::MAX { 1 } else { pum.grid };
    let anchor = surfaces.iter().find(|s| s.grid_id == anchor_grid)?;
    let window_height = surfaces
        .iter()
        .filter(|s| s.window_id == anchor.window_id)
        .map(|s| s.rect.bottom())
        .fold(0.0, f32::max);
    let width_cells = pum
        .items
        .iter()
        .map(|i| {
            [&i.word, &i.kind, &i.menu]
                .iter()
                .filter(|s| !s.is_empty())
                .map(|s| s.chars().count() + 1)
                .sum::<usize>()
        })
        .max()
        .unwrap_or(0)
        + 1;
    let visible = pum.items.len().min(MAX_ROWS);
    let (cw, lh) = (cell.cell_width, cell.line_height);
    let height = visible as f32 * lh;
    let x = anchor.rect.x + pum.col.max(0) as f32 * cw;
    let row_y = anchor.rect.y + pum.row.max(0) as f32 * lh;
    let mut y = row_y + lh;
    if y + height > window_height && row_y - height >= 0.0 {
        y = row_y - height;
    }
    let first_item = if pum.selected >= visible as i64 {
        pum.selected as usize + 1 - visible
    } else {
        0
    };
    Some(PopupmenuSurface {
        window_id: anchor.window_id,
        rect: RectF {
            x,
            y,
            width: width_cells as f32 * cw,
            height,
        },
        item_height: lh,
        first_item,
        item_count: visible,
    })
}

fn resolve_browser_anchor(
    mode: &gui_platform::BrowserMode,
    surfaces: &[GridSurface],
    cell: CellMetrics,
    grid: &GridManager,
) -> Option<(WindowId, RectF)> {
    use gui_platform::BrowserMode;
    match *mode {
        BrowserMode::Window | BrowserMode::Hidden => None,
        BrowserMode::Pane { grid_id, winid } => {
            let surface = surfaces.iter().find(|s| {
                (winid != 0 && s.winid == Some(winid))
                    || (winid == 0 && grid_id != 0 && s.grid_id == grid_id)
            })?;
            let mut rect = surface.rect;
            if surface.winid.is_some_and(|w| grid.has_winbar(w)) && rect.height > cell.line_height {
                rect.y += cell.line_height;
                rect.height -= cell.line_height;
            }
            Some((surface.window_id, rect))
        }
        BrowserMode::Float { anchor_grid, rect } => {
            let anchor = surfaces.iter().find(|s| s.grid_id == anchor_grid)?;
            Some((
                anchor.window_id,
                RectF {
                    x: anchor.rect.x + rect.x * cell.cell_width,
                    y: anchor.rect.y + rect.y * cell.line_height,
                    width: rect.width * cell.cell_width,
                    height: rect.height * cell.line_height,
                },
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ConnectionTarget;
    use crate::rpc::{RpcMessage, read_message, write_message};
    use std::net::{TcpListener, TcpStream};

    fn mock_fonts() -> Result<Box<dyn FontMetrics + Send>, String> {
        Ok(Box::new(gui_platform::MockFontMetrics))
    }

    fn notification(peer: &mut TcpStream) -> (String, Vec<Value>) {
        let Some(RpcMessage::Notification { method, params }) = read_message(peer).unwrap() else {
            panic!("expected a notification");
        };
        (method, params)
    }

    /// Hold the API reply until the test has observed the pipelined attach.
    fn pending_api_info() -> (SessionHandle, TcpStream, u32) {
        pending_api_info_with(false)
    }

    fn pending_api_info_with(allow_browser: bool) -> (SessionHandle, TcpStream, u32) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let mut config = Config {
            connection: ConnectionTarget::Address(addr.clone()),
            ..Config::default()
        };
        if allow_browser {
            config.browser.allowed_remote_targets = vec![addr];
        }
        let handle = SessionHandle::start(config, CliArgs::default(), mock_fonts, || {});
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(CALL_TIMEOUT)).unwrap();
        assert_eq!(notification(&mut peer).0, "nvim_set_client_info");
        assert_eq!(
            notification(&mut peer),
            ("nvim_set_var".into(), vec!["vima".into(), true.into()])
        );
        assert!(handle.send(UiToCoreCommand::ResizeGrid {
            grid_id: 1,
            cols: 60,
            rows: 10
        }));
        assert!(handle.send(UiToCoreCommand::InitialGridSize { cols: 80, rows: 24 }));
        let (method, params) = notification(&mut peer);
        assert_eq!(method, "nvim_ui_attach");
        assert_eq!(params[..2], [Value::from(80), Value::from(24)]);
        let Some(RpcMessage::Request { msgid, method, .. }) = read_message(&mut peer).unwrap()
        else {
            panic!("expected an API request");
        };
        assert_eq!(method, "nvim_get_api_info");
        (handle, peer, msgid)
    }

    #[test]
    fn initial_redraw_does_not_wait_for_api_info() {
        let (handle, mut peer, msgid) = pending_api_info();
        let sent = handle.startup_timings().attach_sent_ms.unwrap();
        assert!(handle.send(UiToCoreCommand::ResizeGrid {
            grid_id: 1,
            cols: 90,
            rows: 30
        }));
        write_message(
            &mut peer,
            &RpcMessage::Notification {
                method: "vima_mode_changed".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    ("new_mode".into(), "normal".into()),
                ])],
            },
        )
        .unwrap();
        write_message(
            &mut peer,
            &RpcMessage::Notification {
                method: "redraw".into(),
                params: vec![Value::Array(vec!["flush".into(), Value::Array(vec![])])],
            },
        )
        .unwrap();
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::ImeDirective(ImeDirective::SetOpenStatus(
                false
            )))
        ));
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::RedrawReady { generation: 1, .. })
        ));
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid,
                error: Value::Nil,
                result: Value::Array(vec![42.into(), Value::Map(vec![])]),
            },
        )
        .unwrap();
        assert!(
            matches!(handle.wait_event(CALL_TIMEOUT), Some(CoreToUiEvent::Attached { generation: 1, chan_id: 42, attach_sent_ms }) if attach_sent_ms == sent)
        );
        // The worker may send the queued resize before or after the SDK attach.
        let calls = HashMap::from([notification(&mut peer), notification(&mut peer)]);
        assert_eq!(
            calls["nvim_ui_try_resize"],
            [Value::from(90), Value::from(30)]
        );
        assert_eq!(calls["nvim_exec_lua"][1][0], Value::from(42));
    }

    #[test]
    fn api_failure_exits_the_session() {
        let (handle, mut peer, msgid) = pending_api_info();
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid,
                error: "API unavailable".into(),
                result: Value::Nil,
            },
        )
        .unwrap();
        assert!(
            matches!(handle.wait_event(CALL_TIMEOUT), Some(CoreToUiEvent::SessionExited { reason: Some(reason) }) if reason == "API unavailable")
        );
    }

    #[test]
    fn startup_timings_json_matches_bench_keys() {
        let mut t = StartupTimings::new(Instant::now());
        assert_eq!(
            t.to_json_line(),
            "{\"hwnd_shown_ms\":null,\"attach_sent_ms\":null,\"first_flush_ms\":null,\"idle_presents\":null,\"gpu_ready_ms\":null,\"nvim_spawned_ms\":null,\"first_present_ms\":null}"
        );
        t.hwnd_shown_ms = Some(12.5);
        t.attach_sent_ms = Some(20.0);
        t.first_flush_ms = Some(80.25);
        t.idle_presents = Some(0);
        t.gpu_ready_ms = Some(40.0);
        t.nvim_spawned_ms = Some(3.0);
        t.first_present_ms = Some(81.5);
        let line = t.to_json_line();
        for part in [
            "\"hwnd_shown_ms\":12.500",
            "\"attach_sent_ms\":20.000",
            "\"first_flush_ms\":80.250",
            "\"idle_presents\":0",
            "\"gpu_ready_ms\":40.000",
            "\"nvim_spawned_ms\":3.000",
            "\"first_present_ms\":81.500",
        ] {
            assert!(line.contains(part), "{line}");
        }
        assert!(!line.contains("launcher_ipc_ms"), "{line}");
        assert!(line.starts_with('{') && line.ends_with('}'));
        t.launcher_ipc_ms = Some(1.25);
        let line = t.to_json_line();
        assert!(
            line.ends_with(",\"first_present_ms\":81.500,\"launcher_ipc_ms\":1.250}"),
            "{line}"
        );
        assert!(!line.contains("hw_gpu_ready_ms"), "{line}");
        t.hw_gpu_ready_ms = Some(250.5);
        let line = t.to_json_line();
        assert!(
            line.ends_with(",\"launcher_ipc_ms\":1.250,\"hw_gpu_ready_ms\":250.500}"),
            "{line}"
        );
        t.launcher_ipc_ms = None;
        assert!(
            t.to_json_line()
                .ends_with(",\"first_present_ms\":81.500,\"hw_gpu_ready_ms\":250.500}")
        );
        t.first_key_shown_ms = Some(130.0);
        t.idle_key_latency_ms = Some(4.5);
        t.keys_foreground = Some(false);
        assert!(t.to_json_line().ends_with(
            ",\"hw_gpu_ready_ms\":250.500,\"first_key_shown_ms\":130.000,\"idle_key_latency_ms\":4.500,\"keys_foreground\":false}"
        ));
    }

    /// A session started with an [`InitialAttachHint`] attaches before the
    /// UI reports its measured size.
    fn hinted_attach(cols: u32, rows: u32) -> (SessionHandle, TcpStream, u32) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let config = Config {
            connection: ConnectionTarget::Address(addr),
            ..Config::default()
        };
        let handle = SessionHandle::start_with_hint(
            Instant::now(),
            config,
            CliArgs::default(),
            mock_fonts,
            || {},
            Some(InitialAttachHint {
                cols,
                rows,
                dpi: DpiScale::from_dpi(144),
            }),
        );
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(CALL_TIMEOUT)).unwrap();
        assert_eq!(notification(&mut peer).0, "nvim_set_client_info");
        assert_eq!(notification(&mut peer).0, "nvim_set_var");
        // No InitialGridSize yet: the attach uses the hint.
        let (method, params) = notification(&mut peer);
        assert_eq!(method, "nvim_ui_attach");
        assert_eq!(params[..2], [Value::from(cols), Value::from(rows)]);
        let Some(RpcMessage::Request { msgid, method, .. }) = read_message(&mut peer).unwrap()
        else {
            panic!("expected an API request");
        };
        assert_eq!(method, "nvim_get_api_info");
        (handle, peer, msgid)
    }

    /// Answer the API request, then return the next `count` notifications'
    /// `nvim_ui_try_resize` sizes in order, checking the SDK attach is among
    /// them (the worker sends queued notifications after the API call).
    fn resizes_after_api_info(peer: &mut TcpStream, msgid: u32, count: usize) -> Vec<Vec<Value>> {
        write_message(
            peer,
            &RpcMessage::Response {
                msgid,
                error: Value::Nil,
                result: Value::Array(vec![7.into(), Value::Map(vec![])]),
            },
        )
        .unwrap();
        let calls: Vec<_> = (0..count).map(|_| notification(peer)).collect();
        assert!(calls.iter().any(|(m, _)| m == "nvim_exec_lua"), "{calls:?}");
        calls
            .into_iter()
            .filter(|(m, _)| m == "nvim_ui_try_resize")
            .map(|(_, params)| params)
            .collect()
    }

    #[test]
    fn initial_attach_hint_hit_sends_no_resize() {
        let (handle, mut peer, msgid) = hinted_attach(80, 24);
        assert!(handle.send(UiToCoreCommand::InitialGridSize { cols: 80, rows: 24 }));
        // Only this later resize reaches Neovim, none for the measured size.
        assert!(handle.send(UiToCoreCommand::ResizeGrid {
            grid_id: 1,
            cols: 70,
            rows: 20
        }));
        assert_eq!(
            resizes_after_api_info(&mut peer, msgid, 2),
            [vec![Value::from(70), Value::from(20)]]
        );
    }

    #[test]
    fn initial_attach_hint_mismatch_resizes_once() {
        let (handle, mut peer, msgid) = hinted_attach(80, 24);
        assert!(handle.send(UiToCoreCommand::InitialGridSize {
            cols: 100,
            rows: 30
        }));
        // Repeating the measured size is not another resize.
        assert!(handle.send(UiToCoreCommand::InitialGridSize {
            cols: 100,
            rows: 30
        }));
        assert!(handle.send(UiToCoreCommand::ResizeGrid {
            grid_id: 1,
            cols: 50,
            rows: 0
        }));
        assert_eq!(
            resizes_after_api_info(&mut peer, msgid, 3),
            [
                vec![Value::from(100), Value::from(30)],
                vec![Value::from(50), Value::from(1)]
            ]
        );
    }

    #[test]
    fn redraw_frames_coalesce_and_keep_dirty_rows() {
        let shared = Shared {
            events: Mutex::default(),
            ready: Condvar::new(),
            client: Mutex::default(),
            generation: AtomicU64::new(0),
            timings: Mutex::new(StartupTimings::new(Instant::now())),
            restart_timings: Mutex::default(),
            finished: AtomicBool::new(false),
            wake: Box::new(|| {}),
        };
        let frame = |rows: Vec<usize>, version: u64| {
            let mut s = RenderSnapshot::default();
            s.dirty_rows.insert(1, rows);
            s.generation = version;
            CoreToUiEvent::RedrawReady {
                generation: 1,
                snapshot: Arc::new(s),
            }
        };
        shared.push(frame(vec![0, 2], 1));
        shared.push(CoreToUiEvent::TitleChanged("t".into()));
        shared.push(frame(vec![2, 5], 2));
        let events: Vec<_> = shared.events.lock().unwrap().drain(..).collect();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], CoreToUiEvent::TitleChanged(_)));
        let CoreToUiEvent::RedrawReady { snapshot, .. } = &events[1] else {
            panic!("expected a frame")
        };
        assert_eq!(snapshot.generation, 2, "newest state wins");
        assert_eq!(snapshot.dirty_rows[&1], [0, 2, 5]);
    }

    #[test]
    fn title_and_mouse_helpers() {
        let params = vec![Value::Array(vec![
            "set_title".into(),
            Value::Array(vec!["a.txt - NVIM".into()]),
        ])];
        assert_eq!(set_title(&params).as_deref(), Some("a.txt - NVIM"));
        assert_eq!(set_title(&[]), None);
        assert_eq!(
            mouse_modifiers(Modifiers {
                shift: true,
                ctrl: true,
                alt: false,
                meta: false
            }),
            "S-C-"
        );
        assert_eq!(mouse_button_name(MouseButton::X2), "x2");
    }

    #[test]
    fn surfaces_follow_placements() {
        let mut gm = GridManager::default();
        let events = parse_redraw_params(&[
            Value::Array(vec![
                "grid_resize".into(),
                Value::Array(vec![1.into(), 20.into(), 10.into()]),
                Value::Array(vec![2.into(), 10.into(), 5.into()]),
                Value::Array(vec![3.into(), 4.into(), 2.into()]),
                Value::Array(vec![4.into(), 6.into(), 3.into()]),
            ]),
            Value::Array(vec![
                "win_pos".into(),
                Value::Array(vec![
                    2.into(),
                    1000.into(),
                    1.into(),
                    2.into(),
                    10.into(),
                    5.into(),
                ]),
            ]),
            Value::Array(vec![
                "win_float_pos".into(),
                Value::Array(vec![
                    3.into(),
                    1001.into(),
                    "SE".into(),
                    2.into(),
                    4.into(),
                    8.into(),
                    true.into(),
                    50.into(),
                    1.into(),
                    (-1).into(),
                    (-1).into(),
                ]),
            ]),
            Value::Array(vec![
                "win_external_pos".into(),
                Value::Array(vec![4.into(), 1002.into()]),
            ]),
            Value::Array(vec!["flush".into(), Value::Array(vec![])]),
        ]);
        for e in events {
            gm.apply_event(e);
        }
        let mut detach = WindowDetachManager::new();
        detach.on_win_external_pos(4, 1002, 6, 3);
        let cell = CellMetrics {
            cell_width: 10.0,
            line_height: 20.0,
            ..CellMetrics::default()
        };
        let s = compute_surfaces(&gm, &detach, cell);
        let by_id = |id| s.iter().find(|s| s.grid_id == id).unwrap();
        assert_eq!(by_id(1).layer, SurfaceLayer::Root);
        assert_eq!((by_id(2).rect.x, by_id(2).rect.y), (20.0, 20.0));
        // SE anchor at (row 4, col 8) of grid 2: bottom-right corner there.
        assert_eq!(
            (by_id(3).rect.x, by_id(3).rect.y),
            (20.0 + 80.0 - 40.0, 20.0 + 80.0 - 40.0)
        );
        assert_eq!(by_id(3).layer, SurfaceLayer::Float);
        assert_ne!(by_id(4).window_id, WindowId::MAIN);
        assert_eq!((by_id(4).rect.x, by_id(4).rect.y), (0.0, 0.0));
    }

    #[test]
    fn browser_commands_and_lua_grid_refresh_snapshot_immediately() {
        let (handle, mut peer, msgid) = pending_api_info_with(true);
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid,
                error: Value::Nil,
                result: Value::Array(vec![1.into(), Value::Map(vec![])]),
            },
        )
        .unwrap();
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::Attached { .. })
        ));
        // Drain initial lua_attach notification from peer.
        let _ = notification(&mut peer);

        // Initial redraw commits grid 2 at split (col=2, row=1, 10x5) before vima_grid_snapshot.
        write_message(
            &mut peer,
            &RpcMessage::Notification {
                method: "redraw".into(),
                params: vec![
                    Value::Array(vec![
                        "grid_resize".into(),
                        Value::Array(vec![1.into(), 40.into(), 20.into()]),
                        Value::Array(vec![2.into(), 10.into(), 5.into()]),
                    ]),
                    Value::Array(vec![
                        "win_pos".into(),
                        Value::Array(vec![
                            2.into(),
                            1000.into(),
                            1.into(),
                            2.into(),
                            10.into(),
                            5.into(),
                        ]),
                    ]),
                    Value::Array(vec![
                        "grid_line".into(),
                        Value::Array(vec![
                            2.into(),
                            0.into(),
                            0.into(),
                            Value::Array(vec![
                                Value::Array(vec!["A".into()]),
                                Value::Array(vec!["①".into()]),
                            ]),
                            false.into(),
                        ]),
                    ]),
                    Value::Array(vec!["flush".into(), Value::Array(vec![])]),
                ],
            },
        )
        .unwrap();
        let Some(CoreToUiEvent::RedrawReady { snapshot, .. }) = handle.wait_event(CALL_TIMEOUT)
        else {
            panic!("expected initial RedrawReady");
        };
        assert!(!snapshot.lua_settled);
        assert_eq!(snapshot.grids[&2].font_role, FontRole::Editor);

        // A Neovim without terminal width isolation takes no cell widths:
        // nothing to wait for there. Nothing is published yet either.
        write_message(
            &mut peer,
            &RpcMessage::Notification {
                method: "vima_cellwidths".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    ("supported".into(), false.into()),
                ])],
            },
        )
        .unwrap();
        // The window classification redraws at once with the terminal font
        // and completes what Lua does on attach.
        write_message(
            &mut peer,
            &RpcMessage::Notification {
                method: "vima_grid_snapshot".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    (
                        "windows".into(),
                        Value::Array(vec![Value::Map(vec![
                            ("winid".into(), 1000.into()),
                            ("buftype".into(), "terminal".into()),
                        ])]),
                    ),
                ])],
            },
        )
        .unwrap();
        let Some(CoreToUiEvent::RedrawReady { snapshot, .. }) = handle.wait_event(CALL_TIMEOUT)
        else {
            panic!("expected Lua-triggered RedrawReady");
        };
        assert!(snapshot.lua_settled);
        assert_eq!(snapshot.grids[&2].font_role, FontRole::Terminal);

        // Open browser in pane mode -> Create + UpdateBounds emitted right away.
        write_message(
            &mut peer,
            &RpcMessage::Request {
                msgid: 77,
                method: "vima_browser_cmd".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    ("op".into(), "open".into()),
                    (
                        "opts".into(),
                        Value::Map(vec![
                            ("mode".into(), "pane".into()),
                            ("winid".into(), 1000.into()),
                            ("url".into(), "https://example.com".into()),
                        ]),
                    ),
                ])],
            },
        )
        .unwrap();
        let Some(RpcMessage::Response {
            msgid: 77, result, ..
        }) = read_message(&mut peer).unwrap()
        else {
            panic!("expected browser open response");
        };
        let bid = BrowserId(result["id"].as_u64().unwrap());
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::BrowserAction(BrowserHostAction::Create { id, .. })) if id == bid
        ));
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::BrowserAction(BrowserHostAction::UpdateBounds { id, bounds }))
                if id == bid && bounds.width > 0.0
        ));

        // BrowserHostReady -> RedrawReady immediately populates snapshot.browsers.
        assert!(handle.send(UiToCoreCommand::BrowserHostReady { id: bid }));
        let Some(CoreToUiEvent::RedrawReady { snapshot, .. }) = handle.wait_event(CALL_TIMEOUT)
        else {
            panic!("expected RedrawReady after BrowserHostReady");
        };
        assert_eq!(snapshot.browsers.len(), 1);
        assert_eq!(snapshot.browsers[0].browser_id, bid);

        // Detach -> Detach action + immediate RedrawReady removes stale BrowserSurface.
        write_message(
            &mut peer,
            &RpcMessage::Request {
                msgid: 78,
                method: "vima_browser_cmd".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    ("op".into(), "detach".into()),
                    ("id".into(), bid.0.into()),
                ])],
            },
        )
        .unwrap();
        let _ = read_message(&mut peer).unwrap();
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::BrowserAction(BrowserHostAction::Detach { id })) if id == bid
        ));
        let Some(CoreToUiEvent::RedrawReady { snapshot, .. }) = handle.wait_event(CALL_TIMEOUT)
        else {
            panic!("expected RedrawReady after detach");
        };
        assert!(snapshot.browsers.is_empty());

        // Attach back to pane -> Attach action already has bounds: Some(...) + snapshot refreshed.
        write_message(
            &mut peer,
            &RpcMessage::Request {
                msgid: 79,
                method: "vima_browser_cmd".into(),
                params: vec![Value::Map(vec![
                    ("generation".into(), 1.into()),
                    ("op".into(), "attach".into()),
                    ("id".into(), bid.0.into()),
                    (
                        "opts".into(),
                        Value::Map(vec![
                            ("mode".into(), "pane".into()),
                            ("winid".into(), 1000.into()),
                        ]),
                    ),
                ])],
            },
        )
        .unwrap();
        let _ = read_message(&mut peer).unwrap();
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::BrowserAction(BrowserHostAction::Attach {
                id,
                bounds: Some(b),
                ..
            })) if id == bid && b.width > 0.0
        ));
        let Some(CoreToUiEvent::RedrawReady { snapshot, .. }) = handle.wait_event(CALL_TIMEOUT)
        else {
            panic!("expected RedrawReady after attach");
        };
        assert_eq!(snapshot.browsers.len(), 1);
    }

    #[test]
    fn supported_neovim_gets_measured_widths_again_for_each_font() {
        let (handle, mut peer, msgid) = pending_api_info();
        write_message(
            &mut peer,
            &RpcMessage::Response {
                msgid,
                error: Value::Nil,
                result: Value::Array(vec![1.into(), Value::Map(vec![])]),
            },
        )
        .unwrap();
        assert!(matches!(
            handle.wait_event(CALL_TIMEOUT),
            Some(CoreToUiEvent::Attached { .. })
        ));
        assert_eq!(notification(&mut peer).0, "nvim_exec_lua", "vima._attach");
        let send = |peer: &mut TcpStream, method: &str, params: Vec<Value>| {
            write_message(
                peer,
                &RpcMessage::Notification {
                    method: method.into(),
                    params,
                },
            )
            .unwrap();
        };
        let lua = |entries: Vec<(&str, Value)>| {
            vec![Value::Map(
                entries.into_iter().map(|(k, v)| (k.into(), v)).collect(),
            )]
        };
        let frame = |handle: &SessionHandle| loop {
            match handle.wait_event(CALL_TIMEOUT) {
                Some(CoreToUiEvent::RedrawReady { snapshot, .. }) => break snapshot,
                Some(_) => {}
                None => panic!("no frame"),
            }
        };
        let flush = Value::Array(vec!["flush".into(), Value::Array(vec![])]);
        send(&mut peer, "redraw", vec![flush.clone()]);
        assert!(!frame(&handle).lua_settled);
        send(
            &mut peer,
            "vima_grid_snapshot",
            lua(vec![
                ("generation", 1.into()),
                ("windows", Value::Array(vec![])),
            ]),
        );
        send(
            &mut peer,
            "vima_cellwidths",
            lua(vec![("generation", 1.into()), ("supported", true.into())]),
        );
        // MockFontMetrics draws ※, ① and │ wider than 1.5 cells.
        let applied = |seq: u64| {
            Value::Array(vec![
                1.into(),
                seq.into(),
                Value::Array(
                    [0x203B, 0x2460, 0x2502]
                        .map(|cp: u32| Value::Array(vec![cp.into(), cp.into()]))
                        .into(),
                ),
            ])
        };
        let (method, params) = notification(&mut peer);
        assert_eq!(method, "nvim_exec_lua");
        assert!(params[0].as_str().unwrap().contains("vima.cellwidths"));
        assert_eq!(params[1], applied(1));
        // Not settled while the widths are on their way: the redraw they cause
        // is still startup work.
        assert!(!handle.drain_events().iter().any(|e| matches!(
            e,
            CoreToUiEvent::RedrawReady { snapshot, .. } if snapshot.lua_settled
        )));
        // Settled once Neovim reports the widths in place.
        send(
            &mut peer,
            "vima_cellwidths_applied",
            lua(vec![("generation", 1.into()), ("seq", 1.into())]),
        );
        assert!(frame(&handle).lua_settled);
        // A new 'guifont' is measured and applied again.
        send(
            &mut peer,
            "redraw",
            vec![
                Value::Array(vec![
                    "option_set".into(),
                    Value::Array(vec!["guifont".into(), "Other Mono:h13".into()]),
                ]),
                flush,
            ],
        );
        let snapshot = frame(&handle);
        assert_eq!(snapshot.font_changes[0].1.family, "Other Mono");
        let (method, params) = notification(&mut peer);
        assert_eq!(method, "nvim_exec_lua");
        assert_eq!(params[1], applied(2));
    }

    #[test]
    fn notice_banner_survives_flush_and_eof_during_rebuilding_shows_retry() {
        let shared = Arc::new(Shared {
            events: Mutex::default(),
            ready: Condvar::new(),
            client: Mutex::default(),
            generation: AtomicU64::new(0),
            timings: Mutex::new(StartupTimings::new(Instant::now())),
            restart_timings: Mutex::default(),
            finished: AtomicBool::new(false),
            wake: Box::new(|| {}),
        });
        let (tx, _rx) = mpsc::channel();
        let mut s = Session::new(
            Config::default(),
            CliArgs::default(),
            Arc::new(mock_fonts),
            shared.clone(),
            tx,
            None,
        );
        s.load_fonts();

        // Detach refusal notice must survive subsequent flushes and clear on explicit KeyInput.
        s.notice(
            BannerKind::Warning,
            "Window not detached: last window".into(),
        );
        s.on_flush();
        let events: Vec<_> = shared.events.lock().unwrap().drain(..).collect();
        assert!(matches!(
            events.first(),
            Some(CoreToUiEvent::StatusBanner(Some(b))) if b.message.contains("last window")
        ));
        assert_eq!(
            s.latest.banner.as_ref().map(|b| b.message.as_str()),
            Some("Window not detached: last window")
        );
        s.on_ui(UiToCoreCommand::KeyInput { text: "j".into() });
        let events: Vec<_> = shared.events.lock().unwrap().drain(..).collect();
        assert!(matches!(
            events.as_slice(),
            [CoreToUiEvent::StatusBanner(None)]
        ));

        // EOF during RestartStage::RebuildingSession keeps GUI alive with Retry/Exit banner.
        s.restart
            .on_restart_event(
                "//./pipe/nvim.9999.0".into(),
                Value::Map(vec![("detach".into(), false.into())]),
                true,
            )
            .unwrap();
        s.restart.on_old_channel_closed().unwrap();
        s.restart.on_stage(RestartStage::RestoringChannel);
        s.restart.on_stage(RestartStage::AttachingUi);
        s.restart.on_stage(RestartStage::RebuildingSession);
        let keep_going = s.on_closed(Some("EOF".into()));
        assert!(keep_going);
        let events: Vec<_> = shared.events.lock().unwrap().drain(..).collect();
        assert!(matches!(
            events.last(),
            Some(CoreToUiEvent::StatusBanner(Some(b)))
                if b.kind == BannerKind::Error
                    && b.actions == [BannerAction::Retry, BannerAction::Exit]
        ));
    }
}
