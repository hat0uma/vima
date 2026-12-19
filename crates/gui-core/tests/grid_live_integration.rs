//! Grid content against a real `nvim --embed --clean -n` with the repository's
//! runtime-lua, checked on the committed `RenderSnapshot` the renderer draws.
//! Neovim is `$VIMA_TEST_NVIM` when set (for example the fork that reports
//! `has('term_ignore_cellwidths')`), otherwise `nvim` from PATH.
//!
//! * Neovim 0.13 ends some `grid_line` calls with a zero-repeat cell; the line
//!   must still apply (it used to blank the global statusline).
//! * Automatic cell widths: a Neovim with terminal width isolation gives the
//!   characters the editor font draws wide (`MockFontMetrics`: `①`, `※`, `│`)
//!   two cells, below the user's own `setcellwidths()` entries and never a
//!   character of 'fillchars'; its terminal buffers keep one cell. A stock
//!   Neovim gets no widths at all.
//! * A new 'guifont' is measured and applied again; a warm start reads the
//!   cache instead of measuring.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gui_core::config::{CliArgs, Config, ConnectionTarget};
use gui_core::session::{
    CoreToUiEvent, GridSnapshot, RenderSnapshot, SessionHandle, UiToCoreCommand,
};
use gui_platform::{CellMetrics, DpiScale, FontMetrics, FontRole, FontSpec, MockFontMetrics};
use rmpv::Value;

const TIMEOUT: Duration = Duration::from_secs(10);

fn runtime_lua() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime-lua")
}

fn nvim() -> String {
    std::env::var("VIMA_TEST_NVIM").unwrap_or_else(|_| "nvim".into())
}

/// `MockFontMetrics`, except that the editor font "Narrow" draws every
/// character in one cell.
#[derive(Default)]
struct Fonts {
    narrow: bool,
}

impl FontMetrics for Fonts {
    fn primary_cell_metrics(&mut self, role: FontRole, dpi: DpiScale) -> CellMetrics {
        MockFontMetrics.primary_cell_metrics(role, dpi)
    }
    fn advance_in_cells(&mut self, role: FontRole, ch: char) -> f32 {
        if self.narrow {
            1.0
        } else {
            MockFontMetrics.advance_in_cells(role, ch)
        }
    }
    fn set_font_spec(&mut self, role: FontRole, spec: FontSpec) {
        if role == FontRole::Editor {
            self.narrow = spec.family == "Narrow";
        }
    }
}

struct Session {
    handle: SessionHandle,
    last: Option<Arc<RenderSnapshot>>,
    /// Font metrics built: one for the session, one per measurement.
    fonts_built: Arc<AtomicUsize>,
}

impl Session {
    fn start(nvim_args: &[&str]) -> Self {
        Self::start_with(None, nvim_args)
    }

    fn start_with(cache_dir: Option<&Path>, nvim_args: &[&str]) -> Self {
        let mut config = Config {
            connection: ConnectionTarget::Local {
                nvim_bin: nvim(),
                extra_args: vec!["--clean".into(), "-n".into()],
            },
            ..Config::default()
        };
        config.startup.runtime_lua_dir = Some(runtime_lua());
        let cli = CliArgs {
            nvim_args: nvim_args.iter().map(Into::into).collect(),
            cache_dir: cache_dir.map(Path::to_owned),
            ..CliArgs::default()
        };
        let fonts_built = Arc::new(AtomicUsize::new(0));
        let built = fonts_built.clone();
        let handle = SessionHandle::start(
            config,
            cli,
            move || {
                built.fetch_add(1, Ordering::SeqCst);
                Ok(Box::new(Fonts::default()))
            },
            || {},
        );
        assert!(handle.send(UiToCoreCommand::InitialGridSize { cols: 40, rows: 10 }));
        Self {
            handle,
            last: None,
            fonts_built,
        }
    }

    /// Wait for a frame after Lua's attach work satisfying `f`; panics with
    /// the screen text.
    fn frame(&mut self, what: &str, f: impl Fn(&RenderSnapshot) -> bool) -> Arc<RenderSnapshot> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(s) = &self.last
                && s.lua_settled
                && f(s)
            {
                return s.clone();
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match self.handle.wait_event(left) {
                Some(CoreToUiEvent::RedrawReady { snapshot, .. }) => self.last = Some(snapshot),
                Some(_) => {}
                None => panic!("timed out waiting for {what}; screen: {:#?}", self.screen()),
            }
        }
    }

    fn screen(&self) -> Vec<String> {
        let Some(s) = &self.last else { return vec![] };
        let mut ids: Vec<_> = s.grids.keys().copied().collect();
        ids.sort();
        ids.iter()
            .flat_map(|id| {
                let g = &s.grids[id];
                (0..g.rows).map(move |r| format!("{id}:{r}: {:?}", cells(g, r)))
            })
            .collect()
    }

    fn call(&self, function: &str, args: Vec<Value>) -> Value {
        self.handle
            .call_nvim(
                "nvim_call_function",
                vec![function.into(), Value::Array(args)],
                TIMEOUT,
            )
            .unwrap_or_else(|e| panic!("{function}: {e}"))
    }

    fn lua(&self, code: &str) {
        self.handle
            .call_nvim(
                "nvim_exec_lua",
                vec![code.into(), Value::Array(vec![])],
                TIMEOUT,
            )
            .unwrap_or_else(|e| panic!("lua: {e}"));
    }

    fn supports_cell_widths(&self) -> bool {
        self.call("has", vec!["term_ignore_cellwidths".into()]) == Value::from(1)
    }

    /// `getcellwidths()` as `(first, last, width)`.
    fn cell_widths(&self) -> Vec<(u64, u64, u64)> {
        self.call("getcellwidths", vec![])
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let n = |i: usize| e[i].as_u64().unwrap();
                (n(0), n(1), n(2))
            })
            .collect()
    }

    fn quit(self) {
        let _ = self
            .handle
            .call_nvim("nvim_command", vec!["qa!".into()], TIMEOUT);
        self.handle.shutdown();
    }
}

/// A row's cells; `""` is the right half of a double-width character.
fn cells(g: &GridSnapshot, row: usize) -> Vec<&str> {
    let mut cells: Vec<&str> = g.row(row).iter().map(|c| c.text.as_str()).collect();
    while cells.last() == Some(&" ") {
        cells.pop();
    }
    cells
}

fn text(g: &GridSnapshot, row: usize) -> String {
    cells(g, row).concat()
}

/// The first window grid drawn with `role`.
fn window_grid(s: &RenderSnapshot, role: FontRole) -> Option<&GridSnapshot> {
    s.grids
        .values()
        .find(|g| g.id != 1 && g.winid.is_some() && g.font_role == role)
        .map(|g| &**g)
}

fn first_row(s: &RenderSnapshot, role: FontRole) -> Vec<&str> {
    window_grid(s, role).map_or_else(Vec::new, |g| cells(g, 0))
}

#[test]
fn zero_repeat_grid_line_keeps_global_statusline() {
    let mut s = Session::start(&["-c", "set ls=3 stl=HELLO_STATUS"]);
    s.frame("statusline on grid 1", |snap| {
        snap.grids
            .get(&1)
            .is_some_and(|g| (0..g.rows).any(|r| text(g, r) == "HELLO_STATUS"))
    });
    s.quit();
}

#[test]
fn cell_widths_only_where_terminals_keep_their_own() {
    // The user's ※ entry wins over the font; the explicit 'fillchars' keeps
    // │ one cell (setcellwidths() would fail with E835).
    let mut s = Session::start(&[
        "-c",
        "call setcellwidths([[0x203B, 0x203B, 1]])",
        "-c",
        "set fillchars=vert:│",
        "-c",
        "call setline(1, 'A①B※C')",
    ]);
    // Settled: the widths, if any, are applied and drawn in this frame.
    let snap = s.frame("text drawn", |snap| {
        window_grid(snap, FontRole::Editor).is_some_and(|g| text(g, 0) == "A①B※C")
    });
    if !s.supports_cell_widths() {
        // Stock Neovim: nothing measured, nothing applied, now or later.
        assert_eq!(
            first_row(&snap, FontRole::Editor),
            ["A", "①", "B", "※", "C"]
        );
        for _ in 0..5 {
            assert_eq!(s.cell_widths(), [(0x203B, 0x203B, 1)]);
            std::thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(s.fonts_built.load(Ordering::SeqCst), 1, "no measurement");
        s.quit();
        return;
    }
    assert_eq!(
        first_row(&snap, FontRole::Editor),
        ["A", "①", "", "B", "※", "C"]
    );
    assert_eq!(
        s.cell_widths(),
        [(0x203B, 0x203B, 1), (0x2460, 0x2460, 2)],
        "user entry kept, │ excluded, ① added"
    );
    assert_eq!(s.call("strdisplaywidth", vec!["①".into()]), Value::from(2));
    // A terminal buffer keeps Neovim's own widths: ① is one cell there.
    s.lua(
        "local b = vim.api.nvim_create_buf(false, true)
         local chan = vim.api.nvim_open_term(b, {})
         vim.cmd('botright split')
         vim.api.nvim_win_set_buf(0, b)
         vim.api.nvim_chan_send(chan, 'T①X')",
    );
    s.frame("terminal row", |snap| {
        first_row(snap, FontRole::Terminal) == ["T", "①", "X"]
            && first_row(snap, FontRole::Editor) == ["A", "①", "", "B", "※", "C"]
    });
    s.quit();
}

#[test]
fn guifont_changes_are_measured_and_warm_starts_read_the_cache() {
    let cache = std::env::temp_dir().join(format!("vima-cellwidths-live-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache);
    let mut s = Session::start_with(Some(&cache), &["-c", "call setline(1, 'A①B')"]);
    s.frame("text drawn", |snap| {
        window_grid(snap, FontRole::Editor).is_some_and(|g| text(g, 0) == "A①B")
    });
    if !s.supports_cell_widths() {
        eprintln!("skipped: {} lacks has('term_ignore_cellwidths')", nvim());
        s.quit();
        return;
    }
    let wide = |snap: &RenderSnapshot| first_row(snap, FontRole::Editor) == ["A", "①", "", "B"];
    let narrow = |snap: &RenderSnapshot| first_row(snap, FontRole::Editor) == ["A", "①", "B"];
    s.frame("① two cells", wide);
    assert_eq!(
        s.fonts_built.load(Ordering::SeqCst),
        2,
        "session + measurement"
    );
    s.lua("vim.g.test_guifont = vim.o.guifont; vim.o.guifont = 'Narrow:h12'");
    s.frame("① one cell with Narrow", narrow);
    assert_eq!(s.cell_widths(), []);
    assert_eq!(s.fonts_built.load(Ordering::SeqCst), 3, "Narrow measured");
    // Back to the first font: already known, not measured again.
    s.lua("vim.o.guifont = vim.g.test_guifont");
    s.frame("① two cells again", wide);
    assert_eq!(s.fonts_built.load(Ordering::SeqCst), 3);
    s.quit();

    let mut warm = Session::start_with(Some(&cache), &["-c", "call setline(1, 'A①B')"]);
    warm.frame("① two cells from the cache", wide);
    assert_eq!(
        warm.fonts_built.load(Ordering::SeqCst),
        1,
        "only the session's own fonts"
    );
    warm.quit();
    std::fs::remove_dir_all(&cache).unwrap();
}

#[test]
fn builtin_multicursor_tracks_insert_scroll_and_clear() {
    let mut s = Session::start(&[
        "-c",
        "call setline(1, repeat(['abc'], 40))",
        "-c",
        "set cursorline guicursor=n:block,i:ver25,a:blinkwait100-blinkoff450-blinkon450-Cursor/lCursor",
        "-c",
        "hi CursorLine guibg=#123457 | hi Cursor guibg=#ff1234 | hi MCursor guifg=#abcdef guibg=#123456",
    ]);
    s.frame("ready", |_| true);
    if s.call("has", vec!["nvim-0.13".into()]) != Value::from(1) {
        s.quit();
        return;
    }
    let background = |snap: &RenderSnapshot| {
        let g = window_grid(snap, FontRole::Editor).unwrap();
        snap.hl_table.resolve(g.row(0)[0].hl_id).bg
    };
    s.lua("vim.api.nvim_win_set_cursor(0, {2,0})");
    let plain = background(&s.frame("primary on second line", |snap| {
        snap.cursor.is_some_and(|c| c.row == 1)
    }));
    // Match a mapping that leaves the tracking mark on the previous line.
    s.lua(
        "local ns = vim.api.nvim_create_namespace('nvim.multicursor')
         vim.api.nvim_buf_set_extmark(0, ns, 0, 0, {})
         vim.bo.follow = true",
    );
    let normal = s.frame(
        "secondary block without a baked-in MCursor background",
        |snap| {
            snap.multicursors
                .first()
                .is_some_and(|w| w.points == [(0, 0)] && w.total == 1)
                && background(snap) == plain
        },
    );
    assert_eq!(normal.multicursors[0].accent, Some(0x123456));
    assert_eq!(normal.multicursors[0].cursor_text, Some(0xabcdef));
    s.lua("vim.api.nvim_input('i')");
    s.frame("transparent secondary caret", |snap| {
        snap.mode == "insert" && background(snap) == plain
    });
    s.lua("vim.api.nvim_input('z')");
    s.frame("caret follows typing", |snap| {
        snap.multicursors
            .first()
            .is_some_and(|w| w.points == [(0, 1)])
    });
    s.lua("vim.api.nvim_input('<Esc>')");
    s.frame("restored block", |snap| {
        snap.mode == "normal" && background(snap) == background(&normal)
    });
    s.lua("vim.api.nvim_input('G')");
    s.frame("above viewport", |snap| {
        snap.multicursors
            .first()
            .is_some_and(|w| w.above == 1 && w.points.is_empty())
    });
    s.lua("vim.api.nvim_input('<C-l>')");
    s.frame("cleared", |snap| snap.multicursors.is_empty());
    s.lua(
        "assert(vim.api.nvim_get_hl_ns({winid=0}) <= 0)
         assert(vim.api.nvim_get_hl(0,{name='MCursor'}).bg == 0x123456)",
    );

    // The next Q must wake the provider again without replacing plugin colors.
    s.lua(
        "local ns = vim.api.nvim_create_namespace('test.cursor.plugin')
         vim.api.nvim_win_set_hl_ns(0, ns)
         vim.api.nvim_input('Qk')",
    );
    s.frame("restarted on the last line", |snap| {
        snap.multicursors
            .first()
            .is_some_and(|w| w.total == 1 && !w.points.is_empty())
    });
    s.lua("assert(vim.api.nvim_get_hl_ns({winid=0}) == vim.api.nvim_get_namespaces()['test.cursor.plugin'])");
    s.quit();
}
