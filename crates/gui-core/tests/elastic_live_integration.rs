//! FR-1 regressions against a real `nvim --embed --clean` with the repository's
//! runtime-lua, checked on the committed `RenderSnapshot` (the same grid cells
//! and `col_x` the renderer draws). `MockFontMetrics`: cell 10 px, `①` 16 px.
//!
//! * Neovim 0.13 ends some `grid_line` calls with a zero-repeat cell; the line
//!   must still apply (it used to blank the global statusline).
//! * 'cursorline' paints every trailing cell; the cursor row must stay elastic.
//! * A wide glyph followed by a blank (gutter sign / fold icon) overhangs the
//!   blank and must not shift the text after it.
//! * `:VimaStrictMono` and `[elastic] strict_mono_filetypes` switch a grid to mono.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gui_core::config::{CliArgs, Config, ConnectionTarget};
use gui_core::session::{
    CoreToUiEvent, GridSnapshot, RenderSnapshot, SessionHandle, UiToCoreCommand,
};
use gui_platform::MockFontMetrics;
use rmpv::Value;

const TIMEOUT: Duration = Duration::from_secs(10);

fn runtime_lua() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime-lua")
}

struct Session {
    handle: SessionHandle,
    last: Option<Arc<RenderSnapshot>>,
}

impl Session {
    fn start(config: Config, nvim_args: &[&str]) -> Self {
        let mut config = config;
        config.connection = ConnectionTarget::Local {
            nvim_bin: "nvim".into(),
            extra_args: vec!["--clean".into(), "-n".into()],
        };
        config.startup.runtime_lua_dir = Some(runtime_lua());
        let cli = CliArgs {
            nvim_args: nvim_args.iter().map(Into::into).collect(),
            ..CliArgs::default()
        };
        let handle = SessionHandle::start(config, cli, Box::new(MockFontMetrics), || {});
        assert!(handle.send(UiToCoreCommand::InitialGridSize { cols: 40, rows: 10 }));
        Self { handle, last: None }
    }

    /// Wait for a committed frame satisfying `f`; panics with the screen text.
    fn frame(&mut self, what: &str, f: impl Fn(&RenderSnapshot) -> bool) -> Arc<RenderSnapshot> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(s) = &self.last
                && s.lua_grid_synced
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
                (0..g.rows).map(move |r| format!("{id}:{r}: {}", text(g, r)))
            })
            .collect()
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

    fn quit(self) {
        let _ = self
            .handle
            .call_nvim("nvim_command", vec!["qa!".into()], TIMEOUT);
        self.handle.shutdown();
    }
}

fn text(g: &GridSnapshot, row: usize) -> String {
    g.row(row)
        .iter()
        .map(|c| c.text.as_str())
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// The (only) editor window grid.
fn editor(s: &RenderSnapshot) -> Option<&GridSnapshot> {
    s.grids
        .values()
        .find(|g| g.id != 1 && g.winid.is_some())
        .map(|g| &**g)
}

fn row_with<'a>(g: &'a GridSnapshot, needle: &str) -> Option<usize> {
    (0..g.rows).find(|&r| text(g, r).contains(needle))
}

#[test]
fn zero_repeat_grid_line_keeps_global_statusline() {
    let mut s = Session::start(Config::default(), &["-c", "set ls=3 stl=HELLO_STATUS"]);
    s.frame("statusline on grid 1", |snap| {
        snap.grids
            .get(&1)
            .is_some_and(|g| (0..g.rows).any(|r| text(g, r) == "HELLO_STATUS"))
    });
    s.quit();
}

#[test]
fn cursor_row_with_cursorline_stays_elastic() {
    let mut s = Session::start(
        Config::default(),
        &[
            "-c",
            "set cursorline",
            "-c",
            "call setline(1, ['A①B', 'A①B'])",
        ],
    );
    // The cursor is on line 1; line 2 is the same text without cursorline.
    let snap = s.frame("both rows elastic", |snap| {
        editor(snap).is_some_and(|g| {
            g.row_layouts.len() > 1 && g.row_layouts[0].is_elastic && g.row_layouts[1].is_elastic
        })
    });
    let g = editor(&snap).unwrap();
    assert_eq!(snap.cursor.map(|c| c.row), Some(0));
    for (row, layout) in g.row_layouts.iter().enumerate().take(2) {
        assert_eq!(&layout.col_x[..4], &[0., 10., 26., 36.], "row {row}");
    }
    s.quit();
}

#[test]
fn wide_sign_overhangs_blank_and_keeps_text_columns() {
    let mut s = Session::start(
        Config::default(),
        &[
            "-c",
            "call setline(1, ['abc', 'abc'])",
            "-c",
            "set signcolumn=yes",
        ],
    );
    s.frame("text drawn", |snap| {
        editor(snap).is_some_and(|g| text(g, 0).ends_with("abc"))
    });
    // A sign is 2 cells: "①" + blank, like a fold/sign icon in the gutter.
    s.lua("vim.fn.sign_define('w', {text='①'}); vim.fn.sign_place(1, '', 'w', 1, {lnum=1})");
    let snap = s.frame("sign drawn", |snap| {
        editor(snap).is_some_and(|g| text(g, 0).starts_with('①'))
    });
    let g = editor(&snap).unwrap();
    let (signed, plain) = (row_with(g, "①").unwrap(), 1);
    assert_eq!(text(g, signed), "① abc");
    // Text "abc" starts at column 2 on both rows, at the mono x.
    assert_eq!(g.row_layouts[signed].col_to_x(2), 20.);
    assert_eq!(g.row_layouts[plain].col_to_x(2), 20.);
    s.quit();
}

#[test]
fn strict_mono_from_config_and_command() {
    // [elastic] strict_mono_filetypes, as in config.toml.
    let mut config = Config::default();
    config.elastic.strict_mono_filetypes = vec!["text".into()];
    let mut s = Session::start(
        config,
        &["-c", "set ft=text", "-c", "call setline(1, 'A①B')"],
    );
    let snap = s.frame("text grid", |snap| {
        editor(snap).is_some_and(|g| text(g, 0) == "A①B")
    });
    assert!(
        !editor(&snap).unwrap().row_layouts[0].is_elastic,
        "filetype from config is mono"
    );
    s.quit();

    // :VimaStrictMono toggles the current grid.
    let mut s = Session::start(Config::default(), &["-c", "call setline(1, 'A①B')"]);
    s.frame("elastic first", |snap| {
        editor(snap).is_some_and(|g| text(g, 0) == "A①B" && g.row_layouts[0].is_elastic)
    });
    s.lua("vim.cmd('VimaStrictMono on')");
    // Settle: the toggle arrives as a Lua notification, then a redraw.
    s.frame("mono after :VimaStrictMono on", |snap| {
        editor(snap).is_some_and(|g| !g.row_layouts[0].is_elastic)
    });
    s.lua("vim.cmd('VimaStrictMono off')");
    s.frame("elastic after :VimaStrictMono off", |snap| {
        editor(snap).is_some_and(|g| g.row_layouts[0].is_elastic)
    });
    s.quit();
}
