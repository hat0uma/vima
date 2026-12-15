//! Live `SessionHandle` tests against a real `nvim --embed --clean` with the
//! repository's runtime-lua on 'runtimepath'.
//!
//! * T3 / FR-3: externalize a split and a float, refuse the last normal
//!   window, and reattach through the OS close request and through Lua.
//! * T10 / FR-2: no browser work until Lua asks, then an immediate ID.
//! * T11-T13 / FR-5: `:restart` reconnects in order on the same session;
//!   E37 and a canceled confirm prompt keep editing; `:qa!` never restarts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gui_core::browser::BrowserHostAction;
use gui_core::config::{CliArgs, Config, ConnectionTarget};
use gui_core::input::SurfaceLayer;
use gui_core::session::{CoreToUiEvent, RenderSnapshot, SessionHandle, UiToCoreCommand};
use gui_platform::{MockFontMetrics, WindowId};
use rmpv::Value;
use std::sync::Arc;

const TIMEOUT: Duration = Duration::from_secs(10);

fn runtime_lua() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("runtime-lua")
}

struct Session {
    handle: SessionHandle,
    log: Vec<CoreToUiEvent>,
}

impl Session {
    fn start(nvim_args: &[&str]) -> Self {
        Self::start_with(nvim_args, Some(runtime_lua()))
    }

    fn start_with(nvim_args: &[&str], runtime: Option<PathBuf>) -> Self {
        let mut config = Config {
            connection: ConnectionTarget::Local {
                nvim_bin: "nvim".into(),
                // No swap files: parallel test servers would race on the shared
                // swap directory (E303) and stop at a hit-enter prompt.
                extra_args: vec!["--clean".into(), "-n".into()],
            },
            ..Config::default()
        };
        config.startup.runtime_lua_dir = runtime;
        let cli = CliArgs {
            nvim_args: nvim_args.iter().map(Into::into).collect(),
            ..CliArgs::default()
        };
        let handle = SessionHandle::start(config, cli, || Ok(Box::new(MockFontMetrics)), || {});
        assert!(handle.send(UiToCoreCommand::InitialGridSize {
            cols: 100,
            rows: 30
        }));
        let mut session = Self {
            handle,
            log: Vec::new(),
        };
        // The API query runs concurrently with the first redraw.
        let (mut attached, mut drawn) = (false, false);
        session.wait_for("attach and first frame", |e| {
            attached |= matches!(e, CoreToUiEvent::Attached { generation: 1, .. });
            drawn |= matches!(e, CoreToUiEvent::RedrawReady { generation: 1, .. });
            (attached && drawn).then_some(())
        });
        session
    }

    /// Wait for an event matching `f`, keeping every event in the log.
    fn wait_for<T>(&mut self, what: &str, mut f: impl FnMut(&CoreToUiEvent) -> Option<T>) -> T {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some(event) = self.handle.wait_event(left) else {
                panic!("timed out waiting for {what}; log: {:#?}", self.summary());
            };
            let found = f(&event);
            self.log.push(event);
            if let Some(found) = found {
                return found;
            }
        }
    }

    fn summary(&self) -> Vec<String> {
        self.log
            .iter()
            .map(|e| match e {
                CoreToUiEvent::RedrawReady { generation, .. } => {
                    format!("RedrawReady({generation})")
                }
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn frame(
        &mut self,
        what: &str,
        mut f: impl FnMut(&RenderSnapshot) -> bool,
    ) -> Arc<RenderSnapshot> {
        self.wait_for(what, |e| match e {
            CoreToUiEvent::RedrawReady { snapshot, .. } if f(snapshot) => Some(snapshot.clone()),
            _ => None,
        })
    }

    fn call(&self, method: &str, params: Vec<Value>) -> Value {
        self.handle
            .call_nvim(method, params, TIMEOUT)
            .unwrap_or_else(|e| panic!("{method}: {e}; screen {:#?}", self.screen()))
    }

    /// Text of the newest committed frame, for failure messages.
    fn screen(&self) -> Vec<String> {
        let mut screen = Vec::new();
        for event in self.log.iter().chain(&self.handle.drain_events()) {
            if let CoreToUiEvent::RedrawReady { snapshot, .. } = event {
                screen.clear();
                for grid in snapshot.grids.values() {
                    for row in 0..grid.rows {
                        let text: String = grid.row(row).iter().map(|c| c.text.as_str()).collect();
                        if !text.trim().is_empty() {
                            screen.push(format!("{}:{row}: {}", grid.id, text.trim_end()));
                        }
                    }
                }
            }
        }
        screen
    }

    fn lua(&self, code: &str, args: Vec<Value>) -> Value {
        self.call("nvim_exec_lua", vec![code.into(), Value::Array(args)])
    }

    fn keys(&self, keys: &str) {
        assert!(
            self.handle
                .send(UiToCoreCommand::KeyInput { text: keys.into() })
        );
    }

    fn lines(&self) -> Vec<String> {
        self.call(
            "nvim_buf_get_lines",
            vec![0.into(), 0.into(), (-1).into(), false.into()],
        )
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
    }

    /// Poll Neovim until the current buffer matches.
    fn wait_lines(&self, expected: &[&str]) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if self
                .handle
                .call_nvim("nvim_get_mode", vec![], TIMEOUT)
                .is_ok()
                && self.lines() == expected
            {
                return;
            }
            assert!(Instant::now() < deadline, "buffer is {:?}", self.lines());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn quit(mut self) {
        let generation = self.handle.generation();
        // The reply may never arrive: Neovim exits while handling it.
        let _ = self
            .handle
            .call_nvim("nvim_command", vec!["qa!".into()], TIMEOUT);
        self.wait_for("exit", |e| {
            matches!(e, CoreToUiEvent::SessionExited { .. }).then_some(())
        });
        assert_eq!(self.handle.generation(), generation, "no restart on :qa!");
        let deadline = Instant::now() + TIMEOUT;
        while !self.handle.is_finished() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        self.handle.shutdown();
    }

    fn browser_actions(&self) -> usize {
        self.log
            .iter()
            .filter(|e| matches!(e, CoreToUiEvent::BrowserAction(_)))
            .count()
    }
}

#[test]
fn t10_browser_is_untouched_until_lua_opens_one() {
    let mut s = Session::start(&[]);
    s.keys("ihello<LT>world<Esc>");
    s.wait_lines(&["hello<world"]);
    // Idle for a moment: still no browser work of any kind.
    std::thread::sleep(Duration::from_millis(200));
    while let Some(e) = s.handle.wait_event(Duration::ZERO) {
        s.log.push(e);
    }
    assert_eq!(s.browser_actions(), 0, "{:#?}", s.summary());

    let started = Instant::now();
    let result = s.lua(
        "local id, err = require('vima.browser').open({ url = 'https://example.com' })
         return { id = id, err = err }",
        vec![],
    );
    let elapsed = started.elapsed();
    let id = result["id"]
        .as_u64()
        .unwrap_or_else(|| panic!("open failed: {result}"));
    assert!(elapsed < Duration::from_secs(2), "open took {elapsed:?}");
    let options = s.wait_for("Create", |e| match e {
        CoreToUiEvent::BrowserAction(BrowserHostAction::Create {
            id: created,
            options,
        }) if created.0 == id => Some(options.clone()),
        _ => None,
    });
    assert_eq!(options.url.as_deref(), Some("https://example.com"));
    // Operations on the pending browser are accepted and queued, and bad
    // requests are refused synchronously without touching the host.
    let result = s.lua(
        "local b = require('vima.browser')
         local ok1, err1 = b.navigate(..., 'https://example.org')
         local ok2, err2 = b.navigate(..., 'javascript:alert(1)')
         local ok3, err3 = b.focus(999)
         return { ok1, ok2, ok3, err2, err3 }",
        vec![id.into()],
    );
    assert_eq!(result[0], Value::from(true), "{result}");
    assert_eq!(result[1], Value::from(false));
    assert_eq!(result[2], Value::from(false));
    assert!(result[4].as_str().unwrap().contains("unknown"));
    assert_eq!(s.browser_actions(), 1);
    s.quit();
}

fn win(v: &Value) -> i64 {
    gui_core::rpc::decode_nvim_ext_id(v).unwrap()
}

#[test]
fn t3_externalize_and_reattach_keep_window_and_unsaved_buffer() {
    let mut s = Session::start(&[]);
    let wins = s.lua(
        "local main = vim.api.nvim_get_current_win()
         vim.cmd('vnew')
         local split = vim.api.nvim_get_current_win()
         vim.api.nvim_buf_set_lines(0, 0, -1, false, { 'unsaved text' })
         local fbuf = vim.api.nvim_create_buf(false, true)
         vim.api.nvim_buf_set_lines(fbuf, 0, -1, false, { 'float' })
         local float = vim.api.nvim_open_win(fbuf, false,
           { relative = 'editor', row = 2, col = 4, width = 20, height = 3 })
         return { main, split, float }",
        vec![],
    );
    let (main, split, float) = (win(&wins[0]), win(&wins[1]), win(&wins[2]));
    s.frame("split placed", |f| {
        f.surfaces
            .iter()
            .any(|g| g.winid == Some(split) && g.layer == SurfaceLayer::Split)
    });

    let res = s.lua(
        "return require('vima.window').externalize(...)",
        vec![split.into()],
    );
    assert_eq!(res["ok"], Value::from(true), "{res}");
    assert_eq!(win(&res["winid"]), split, "winid preserved");
    let (split_window, split_grid) = s.wait_for("split external", |e| match e {
        CoreToUiEvent::ExternalWindowOpen {
            window_id,
            grid_id,
            winid,
            cols,
            rows,
        } if *winid == split => {
            assert!(*cols > 0 && *rows > 0);
            Some((*window_id, *grid_id))
        }
        _ => None,
    });
    assert_ne!(split_window, WindowId::MAIN);
    let frame = s.frame("external surface", |f| {
        f.surfaces
            .iter()
            .any(|g| g.grid_id == split_grid && g.layer == SurfaceLayer::External)
    });
    assert_eq!(frame.window_grids[&split_window], [split_grid]);
    let check_unsaved = |s: &Session| {
        let state = s.lua(
            "local w = ...
             local b = vim.api.nvim_win_get_buf(w)
             return { lines = vim.api.nvim_buf_get_lines(b, 0, -1, false),
                      modified = vim.bo[b].modified }",
            vec![split.into()],
        );
        assert_eq!(state["lines"][0], Value::from("unsaved text"));
        assert_eq!(state["modified"], Value::from(true));
    };
    check_unsaved(&s);

    // A float is externalized through the Lua request path.
    s.lua("require('vima').detach_window(...)", vec![float.into()]);
    let float_window = s.wait_for("float external", |e| match e {
        CoreToUiEvent::ExternalWindowOpen {
            window_id, winid, ..
        } if *winid == float => Some(*window_id),
        _ => None,
    });

    // The last normal window cannot be detached.
    let res = s.lua(
        "return require('vima.window').externalize(...)",
        vec![main.into()],
    );
    assert_eq!(res["ok"], Value::from(false));
    assert!(
        res["error"]
            .as_str()
            .unwrap()
            .contains("last normal window"),
        "{res}"
    );

    // Closing the external OS window reattaches the Neovim window.
    s.handle.send(UiToCoreCommand::WindowCloseRequested {
        window_id: split_window,
    });
    s.wait_for("split OS window closed", |e| {
        matches!(e, CoreToUiEvent::ExternalWindowClose { window_id } if *window_id == split_window)
            .then_some(())
    });
    s.frame("split back in main window", |f| {
        f.surfaces.iter().any(|g| {
            g.winid == Some(split)
                && g.layer == SurfaceLayer::Split
                && g.window_id == WindowId::MAIN
        })
    });
    check_unsaved(&s);

    // Lua-initiated reattach of the float.
    s.lua("require('vima').reattach_window(...)", vec![float.into()]);
    s.wait_for("float OS window closed", |e| {
        matches!(e, CoreToUiEvent::ExternalWindowClose { window_id } if *window_id == float_window)
            .then_some(())
    });
    let cfg = s.call("nvim_win_get_config", vec![float.into()]);
    assert_eq!(cfg["relative"], Value::from("editor"));
    s.quit();
}

/// A file in its own temporary directory, removed even if the test panics.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, contents: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("vima-it-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        Self(path)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

fn wait_generation(s: &mut Session, generation: u64) {
    s.wait_for("reattach", |e| {
        matches!(e, CoreToUiEvent::Attached { generation: g, .. } if *g == generation).then_some(())
    });
    s.wait_for("first frame of the new server", |e| {
        matches!(e, CoreToUiEvent::RedrawReady { generation: g, .. } if *g == generation)
            .then_some(())
    });
    assert_eq!(s.handle.generation(), generation);
    let timings = s.handle.last_restart_timings().expect("restart timings");
    assert!(timings.is_ordered(), "{timings:?}");
}

#[cfg(windows)]
#[test]
fn t11_t13_restart_reconnects_on_the_same_session() {
    // Declared first so it is removed after the session (and Neovim) ends.
    let temp = TempFile::new("t11.txt", "first line\n");
    let file = &temp.0;
    let mut s = Session::start(&[file.to_str().unwrap()]);
    s.wait_lines(&["first line"]);
    let old_pid = s.call(
        "nvim_call_function",
        vec!["getpid".into(), Value::Array(vec![])],
    );

    s.keys(":restart<CR>");
    s.wait_for("restart banner", |e| {
        matches!(e, CoreToUiEvent::StatusBanner(Some(_))).then_some(())
    });
    wait_generation(&mut s, 2);
    let last_banner = s.log.iter().rev().find_map(|e| match e {
        CoreToUiEvent::StatusBanner(b) => Some(b.clone()),
        _ => None,
    });
    assert_eq!(
        last_banner,
        Some(None),
        "banner cleared at the first new frame"
    );
    let new_pid = s.call(
        "nvim_call_function",
        vec!["getpid".into(), Value::Array(vec![])],
    );
    assert_ne!(old_pid, new_pid, "a new server");
    let name = s.call("nvim_eval", vec!["expand('%:t')".into()]);
    assert_eq!(name, Value::from("t11.txt"));
    // The restored channel and the Lua SDK follow the new connection.
    let chan = s.lua(
        "return { require('vima').channel_id(), require('vima').generation() }",
        vec![],
    );
    assert_eq!(chan[1], Value::from(2));
    let info = s.call("nvim_get_chan_info", vec![chan[0].clone()]);
    assert_eq!(info["client"]["name"], Value::from("vima"));

    // Input reaches the new server, once.
    s.keys("ggOnew<LT><Esc>");
    s.wait_lines(&["new<", "first line"]);
    s.keys(":w<CR>");
    let deadline = Instant::now() + TIMEOUT;
    while std::fs::read_to_string(file).unwrap() != "new<\nfirst line\n" {
        assert!(Instant::now() < deadline, "file was not written");
        std::thread::sleep(Duration::from_millis(10));
    }

    // :restart! with a command run once by the new server.
    s.keys(":restart! let g:vima_after = get(g:, 'vima_after', 0) + 42<CR>");
    wait_generation(&mut s, 3);
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let value = s.call("nvim_eval", vec!["get(g:, 'vima_after', 0)".into()]);
        if value == Value::from(42) {
            break;
        }
        assert!(Instant::now() < deadline, "g:vima_after = {value}");
        std::thread::sleep(Duration::from_millis(10));
    }
    s.keys("Gotail<Esc>");
    s.wait_lines(&["new<", "first line", "tail"]);
    assert_eq!(s.browser_actions(), 0, "no WebView2 work across restarts");
    s.quit();
}

#[cfg(windows)]
#[test]
fn t12_e37_keeps_editing_on_the_old_session() {
    let mut s = Session::start(&[]);
    s.keys("ihello<Esc>");
    s.wait_lines(&["hello"]);
    s.keys(":restart<CR>");
    s.wait_for("pending restart", |e| {
        matches!(e, CoreToUiEvent::StatusBanner(Some(_))).then_some(())
    });
    s.wait_for("restart canceled", |e| {
        matches!(e, CoreToUiEvent::StatusBanner(None)).then_some(())
    });
    assert_eq!(s.handle.generation(), 1);
    s.keys("A world<Esc>");
    s.wait_lines(&["hello world"]);
    assert_eq!(s.handle.last_restart_timings(), None);
    s.quit();
}

#[cfg(windows)]
#[test]
fn t12_canceled_confirm_prompt_keeps_editing() {
    let mut s = Session::start(&[]);
    s.call("nvim_command", vec!["set confirm".into()]);
    s.keys("ihello<Esc>");
    s.wait_lines(&["hello"]);
    s.keys(":restart<CR>");
    s.wait_for("pending restart", |e| {
        matches!(e, CoreToUiEvent::StatusBanner(Some(_))).then_some(())
    });
    // The old grid stays interactive: answer the prompt with Cancel.
    s.frame("confirm prompt", |f| {
        f.mode == "cmdline_normal" && f.input_enabled
    });
    s.keys("<Esc>");
    s.wait_for("restart canceled", |e| {
        matches!(e, CoreToUiEvent::StatusBanner(None)).then_some(())
    });
    assert_eq!(s.handle.generation(), 1);
    s.keys("A!<Esc>");
    s.wait_lines(&["hello!"]);
    s.quit();
}

#[test]
fn t12_normal_exit_never_restarts() {
    let mut s = Session::start(&[]);
    s.keys(":qa!<CR>");
    let reason = s.wait_for("exit", |e| match e {
        CoreToUiEvent::SessionExited { reason } => Some(reason.clone()),
        _ => None,
    });
    assert_eq!(reason, None);
    std::thread::sleep(Duration::from_millis(100));
    while let Some(e) = s.handle.wait_event(Duration::ZERO) {
        s.log.push(e);
    }
    assert!(
        !s.log
            .iter()
            .any(|e| matches!(e, CoreToUiEvent::Attached { generation: 2, .. })),
        "{:#?}",
        s.summary()
    );
    assert_eq!(s.handle.generation(), 1);
    assert!(s.handle.is_finished());
    // Commands after exit are harmless.
    s.handle
        .send(UiToCoreCommand::KeyInput { text: "x".into() });
    s.handle.shutdown();
}

#[test]
fn embedded_sdk_is_registered_when_the_server_cannot_read_runtime_lua() {
    // Same path as a trusted WSL/SSH server: runtime-lua is not on the
    // server's 'runtimepath', so the GUI registers package.preload modules.
    let mut s = Session::start_with(&[], None);
    let state = s.lua(
        "local vima = require('vima')
         return { attached = vima.is_attached(), generation = vima.generation(),
                  caps = vima.capabilities(),
                  embedded = debug.getinfo(vima._attach, 'S').source }",
        vec![],
    );
    assert_eq!(state["attached"], Value::from(true), "{state}");
    assert_eq!(state["generation"], Value::from(1));
    assert_eq!(state["caps"]["browser_allowed"], Value::from(true));
    assert_eq!(state["caps"]["platform"], Value::from("windows"));
    assert_eq!(state["embedded"], Value::from("@vima-embedded/vima"));
    // The embedded SDK reports grid metadata like the on-disk one.
    s.lua("vim.cmd('vsplit')", vec![]);
    s.frame("two windows", |f| {
        f.surfaces
            .iter()
            .filter(|g| g.layer == SurfaceLayer::Split)
            .count()
            == 2
    });
    s.quit();
}
