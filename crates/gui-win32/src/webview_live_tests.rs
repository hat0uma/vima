//! Live tests against the installed WebView2 Runtime, a real HWND and a real
//! DirectComposition tree. They use an isolated user data folder and verify
//! that every `msedgewebview2.exe` this process started has exited.
use super::*;
use crate::{
    app::WindowRecord,
    dcomp::{GraphicsContext, WindowSurface},
    window,
};
use gui_core::browser::BrowserHostAction as A;
use std::time::Duration;
use windows::Win32::System::{
    Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
    Diagnostics::ToolHelp::*,
    Threading::GetCurrentProcessId,
};

type Log = Rc<RefCell<Vec<Command>>>;
type Windows = HashMap<WindowId, WindowRecord>;

const PAGE: &str = r#"<html><head><title>TITLE</title></head>
<body style="margin:0;background:#ff0000;height:100vh"><script>
addEventListener('mousedown', e => chrome.webview.postMessage(
  'down ' + Math.round(e.clientX * devicePixelRatio) + ',' + Math.round(e.clientY * devicePixelRatio)));
chrome.webview.postMessage({loaded: document.title});
</script></body></html>"#;

fn runtime_available() -> bool {
    read_string(|v| unsafe { GetAvailableCoreWebView2BrowserVersionString(PCWSTR::null(), v) })
        .is_ok_and(|v| !v.is_empty())
}

/// WebView2 browser processes whose parent is this test process.
fn child_webview_processes() -> usize {
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return 0;
        };
        let pid = GetCurrentProcessId();
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut count = 0;
        let mut ok = Process32FirstW(snapshot, &mut entry).is_ok();
        while ok {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            if entry.th32ParentProcessID == pid && name.eq_ignore_ascii_case("msedgewebview2.exe") {
                count += 1;
            }
            ok = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
        count
    }
}

fn pump(
    host: &mut WebView2Host,
    log: &Log,
    timeout_ms: u64,
    mut done: impl FnMut(&[Command]) -> bool,
) -> bool {
    let start = Instant::now();
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        while window::next_event().is_some() {}
        host.poll();
        if done(&log.borrow()) {
            return true;
        }
        if start.elapsed() > Duration::from_millis(timeout_ms) {
            return false;
        }
        unsafe {
            MsgWaitForMultipleObjectsEx(None, 10, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}
fn settle(host: &mut WebView2Host, log: &Log, ms: u64) {
    pump(host, log, ms, |_| false);
}

fn web_messages(log: &[Command], id: BrowserId) -> Vec<(u64, String)> {
    log.iter()
        .filter_map(|c| match c {
            Command::BrowserHostEvent {
                id: i,
                kind:
                    BrowserEventKind::WebMessage {
                        doc_gen, payload, ..
                    },
            } if *i == id => Some((*doc_gen, payload.clone())),
            _ => None,
        })
        .collect()
}
fn count(log: &[Command], pred: impl Fn(&Command) -> bool) -> usize {
    log.iter().filter(|c| pred(c)).count()
}
fn navigations_completed(log: &[Command], id: BrowserId) -> usize {
    count(
        log,
        |c| matches!(c, Command::BrowserHostEvent { id: i, kind: BrowserEventKind::NavigationCompleted { success: true, .. } } if *i == id),
    )
}
fn attach_failures(log: &[Command]) -> Vec<String> {
    log.iter()
        .filter_map(|c| match c {
            Command::BrowserHostAttachFailed { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

struct Harness {
    host: WebView2Host,
    log: Log,
    windows: Windows,
    ctx: GraphicsContext,
    next_eval: u64,
}
impl Harness {
    fn act(&mut self, action: BrowserHostAction) {
        self.host.handle_action(action, &self.windows, &self.ctx);
    }
    fn doc_gen(&self, id: BrowserId) -> u64 {
        count(
            &self.log.borrow(),
            |c| matches!(c, Command::BrowserHostEvent { id: i, kind: BrowserEventKind::NavigationStarting { .. } } if *i == id),
        ) as u64
    }
    fn eval(&mut self, id: BrowserId, code: &str) -> (bool, Option<String>) {
        self.next_eval += 1;
        let req = self.next_eval;
        let doc_gen = self.doc_gen(id);
        self.act(A::EvalJs {
            id,
            eval_req_id: req,
            doc_gen,
            code: code.into(),
        });
        let mut found = None;
        let done = pump(&mut self.host, &self.log, 15000, |log| {
            found = log.iter().find_map(|c| match c {
                Command::BrowserEvalResult {
                    eval_req_id,
                    doc_gen: d,
                    ok,
                    result,
                    ..
                } if *eval_req_id == req => {
                    assert_eq!(*d, doc_gen, "eval result keeps the request's doc_gen");
                    Some((*ok, result.clone()))
                }
                _ => None,
            });
            found.is_some()
        });
        assert!(done, "eval {code:?} timed out: {:?}", self.log.borrow());
        found.unwrap()
    }
    fn wait(&mut self, what: &str, pred: impl FnMut(&[Command]) -> bool) {
        let ok = pump(&mut self.host, &self.log, 30000, pred);
        assert!(ok, "timed out waiting for {what}: {:#?}", self.log.borrow());
    }
}

/// Reads a client pixel from the screen, or `None` when the desktop cannot
/// be sampled (locked session, no interactive desktop).
fn screen_pixel(hwnd: HWND, x: i32, y: i32) -> Option<(u8, u8, u8)> {
    unsafe {
        let mut p = POINT { x, y };
        let _ = ClientToScreen(hwnd, &mut p);
        let dc = GetDC(None);
        let c = GetPixel(dc, p.x, p.y);
        ReleaseDC(None, dc);
        eprintln!("pixel client ({x}, {y}) -> {:06x}", c.0);
        (c.0 != CLR_INVALID).then_some((c.0 as u8, (c.0 >> 8) as u8, (c.0 >> 16) as u8))
    }
}
fn is_red(px: Option<(u8, u8, u8)>) -> Option<bool> {
    px.map(|(r, g, b)| r > 200 && g < 60 && b < 60)
}
fn raise(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_SHOWWINDOW,
        );
    }
}

#[test]
fn live_webview2_lazy_init_modes_and_teardown() {
    if !runtime_available() {
        eprintln!("skipping: the WebView2 Runtime is not installed");
        return;
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let dir = std::env::temp_dir().join(format!(
        "vima-webview2-test-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    let log: Log = Rc::default();
    let sink = log.clone();
    let host = WebView2Host::new(Rc::new(move |c| sink.borrow_mut().push(c)))
        .with_user_data_dir(dir.clone());

    // 1. Construction is inert: no environment and no WebView2 process.
    assert!(!host.is_initialized());
    assert_eq!(child_webview_processes(), 0);

    window::register().unwrap();
    let hwnd = window::create(
        "vima webview2 test",
        SizeU {
            width: 640,
            height: 400,
        },
        DpiScale::DEFAULT,
    )
    .unwrap();
    raise(hwnd, 40, 40);
    let ctx = GraphicsContext::new().unwrap();
    let surface = WindowSurface::new(&ctx, hwnd, window::client(hwnd).unwrap()).unwrap();
    let windows = HashMap::from([(
        WindowId::MAIN,
        WindowRecord::new(hwnd, surface, 1, (80, 24), 1),
    )]);
    let mut h = Harness {
        host,
        log,
        windows,
        ctx,
        next_eval: 0,
    };
    // Non-create traffic never starts WebView2 either.
    h.act(A::Navigate {
        id: BrowserId(77),
        url: "https://example.com/".into(),
    });
    h.host.poll();
    assert!(!h.host.is_initialized());
    assert_eq!(child_webview_processes(), 0);

    // 2. A pane on the real surface: lazy environment, ready, set_html, eval.
    let id = BrowserId(1);
    let pane = RectF {
        x: 40.,
        y: 30.,
        width: 320.,
        height: 200.,
    };
    h.act(A::Create {
        id,
        options: BrowserOpenOptions {
            url: None,
            html: Some(PAGE.replace("TITLE", "first")),
            base_url: None,
            mode: BrowserMode::Pane {
                grid_id: 2,
                winid: 1000,
            },
            bounds: None,
            title: Some("vima test browser".into()),
            allow_js: true,
            allow_web_message: true,
            allowed_origins: Vec::new(),
        },
    });
    assert!(h.host.is_initialized());
    h.act(A::UpdateBounds { id, bounds: pane });
    h.wait("BrowserHostReady", |log| {
        log.contains(&Command::BrowserHostReady { id })
    });
    assert!(
        child_webview_processes() >= 1,
        "browser process started lazily"
    );
    h.wait("first page", |log| {
        web_messages(log, id)
            .iter()
            .any(|(_, p)| p.contains("first"))
    });
    assert_eq!(
        web_messages(&h.log.borrow(), id)[0],
        (1, r#"{"loaded":"first"}"#.to_string())
    );
    h.act(A::SetHtml {
        id,
        html: PAGE.replace("TITLE", "second"),
        base_url: Some("https://example.com/".into()),
    });
    h.wait("set_html page", |log| {
        web_messages(log, id)
            .iter()
            .any(|(_, p)| p.contains("second"))
    });
    let (gen2, payload) = web_messages(&h.log.borrow(), id).pop().unwrap();
    assert_eq!((gen2, payload.as_str()), (2, r#"{"loaded":"second"}"#));
    // DocumentTitleChanged can arrive after the page's WebMessageReceived.
    h.wait("title_changed", |log| {
        log.iter().any(|c| matches!(c,
            Command::BrowserHostEvent { id: i, kind: BrowserEventKind::TitleChanged { title } } if *i == id && title == "second"))
    });
    assert_eq!(h.eval(id, "1 + 41"), (true, Some("42".into())));
    assert_eq!(
        h.eval(
            id,
            "window.__keep = 99; history.pushState({}, '', '#kept'); 'ok'"
        ),
        (true, Some("\"ok\"".into()))
    );
    // A stale document generation is refused before reaching the page.
    h.act(A::EvalJs {
        id,
        eval_req_id: 500,
        doc_gen: 1,
        code: "1".into(),
    });
    assert!(h.log.borrow().iter().any(|c| matches!(
        c,
        Command::BrowserEvalResult {
            eval_req_id: 500,
            ok: false,
            ..
        }
    )));

    // Pane content renders at the pane rectangle, and mouse input is local.
    settle(&mut h.host, &h.log, 400);
    if let (Some(inside), Some(outside)) = (
        is_red(screen_pixel(hwnd, 50, 40)),
        is_red(screen_pixel(hwnd, 380, 40)),
    ) {
        assert!(inside, "pane content drawn inside its rectangle");
        assert!(!outside, "pane content clipped to its rectangle");
    }
    let press = |action| MouseEvent {
        x: 30.,
        y: 21.,
        action,
        button: MouseButton::Left,
        mods: Modifiers::default(),
    };
    assert!(h.host.forward_mouse(id, press(MouseAction::Press)));
    assert!(h.host.forward_mouse(id, press(MouseAction::Release)));
    h.wait("mousedown in page", |log| {
        web_messages(log, id)
            .iter()
            .any(|(_, p)| p.contains("down"))
    });
    let down = web_messages(&h.log.borrow(), id)
        .into_iter()
        .find(|(_, p)| p.contains("down"))
        .unwrap()
        .1;
    let coords: Vec<f32> = down
        .trim_matches('"')
        .trim_start_matches("down ")
        .split(',')
        .map(|v| v.parse().unwrap())
        .collect();
    assert!(
        (coords[0] - 30.).abs() <= 2. && (coords[1] - 21.).abs() <= 2.,
        "page saw {down} for local (30, 21)"
    );
    assert_eq!(h.host.has_focus(), Some(id), "a click focuses the browser");
    h.host.blur();
    assert_eq!(h.host.has_focus(), None);

    // 3. Detach to a standalone window and attach back as float, then pane:
    //    the same WebView keeps its id, DOM state and history entry.
    h.act(A::Detach { id });
    let standalone = h.host.standalone_hwnd(id).expect("standalone window");
    raise(standalone, 720, 40);
    settle(&mut h.host, &h.log, 600);
    assert_eq!(h.eval(id, "window.__keep"), (true, Some("99".into())));
    if let Some(red) = is_red(screen_pixel(standalone, 30, 30)) {
        assert!(red, "standalone window shows the page");
    }
    let float = RectF {
        x: 200.,
        y: 150.,
        width: 200.,
        height: 150.,
    };
    h.act(A::Attach {
        id,
        mode: BrowserMode::Float {
            anchor_grid: 2,
            rect: RectF {
                x: 1.,
                y: 1.,
                width: 10.,
                height: 5.,
            },
        },
        window_id: WindowId::MAIN,
        bounds: Some(float),
    });
    assert!(h.host.standalone_hwnd(id).is_none());
    settle(&mut h.host, &h.log, 400);
    assert!(
        !unsafe { IsWindow(Some(standalone)) }.as_bool(),
        "standalone window destroyed"
    );
    assert_eq!(h.eval(id, "window.__keep"), (true, Some("99".into())));
    assert_eq!(
        h.eval(id, "location.hash"),
        (true, Some("\"#kept\"".into()))
    );
    if let (Some(at_float), Some(old_pane)) = (
        is_red(screen_pixel(hwnd, 210, 160)),
        is_red(screen_pixel(hwnd, 50, 40)),
    ) {
        assert!(at_float, "float content drawn at its rectangle");
        assert!(!old_pane, "nothing left at the old pane rectangle");
    }
    h.act(A::Attach {
        id,
        mode: BrowserMode::Pane {
            grid_id: 2,
            winid: 1000,
        },
        window_id: WindowId::MAIN,
        bounds: Some(pane),
    });
    settle(&mut h.host, &h.log, 400);
    assert_eq!(h.eval(id, "window.__keep"), (true, Some("99".into())));
    if let Some(red) = is_red(screen_pixel(hwnd, 50, 40)) {
        assert!(red, "pane content back at the pane rectangle");
    }
    // Hide removes the visual without reloading or losing DOM state; re-attach restores it.
    h.act(A::Hide { id });
    settle(&mut h.host, &h.log, 300);
    if let Some(red) = is_red(screen_pixel(hwnd, 50, 40)) {
        assert!(!red, "hidden browser is no longer drawn");
    }
    assert_eq!(h.eval(id, "window.__keep"), (true, Some("99".into())));
    h.act(A::Attach {
        id,
        mode: BrowserMode::Pane {
            grid_id: 2,
            winid: 1000,
        },
        window_id: WindowId::MAIN,
        bounds: Some(pane),
    });
    settle(&mut h.host, &h.log, 400);
    if let Some(red) = is_red(screen_pixel(hwnd, 50, 40)) {
        assert!(red, "re-attached browser is drawn again");
    }
    assert_eq!(attach_failures(&h.log.borrow()), Vec::<String>::new());
    assert_eq!(navigations_completed(&h.log.borrow(), id), 2, "no reloads");

    // 3b. Link hints: collect visible clickable elements and activate one in live WebView2.
    let _ = h.eval(
        id,
        "document.body.innerHTML = '<button id=\"hb\" style=\"position:fixed;left:20px;top:20px;width:80px;height:30px\" onclick=\"window.__hintClicked=true\">Go</button><input id=\"hi\" style=\"position:fixed;left:20px;top:70px;width:80px;height:24px\">';",
    );
    let doc_gen = h.doc_gen(id);
    h.act(A::CollectHints {
        id,
        req_id: 77,
        doc_gen,
    });
    let mut hints_json = None;
    let got_hints = pump(&mut h.host, &h.log, 10000, |log| {
        hints_json = log.iter().find_map(|c| match c {
            Command::BrowserHintsCollected {
                req_id: 77,
                ok: true,
                items_json: Some(json),
                ..
            } => Some(json.clone()),
            _ => None,
        });
        hints_json.is_some()
    });
    assert!(got_hints, "CollectHints timed out");
    let json = hints_json.unwrap();
    assert!(
        json.contains("\"tag\":\"button\"")
            && json.contains("\"tag\":\"input\"")
            && json.contains("\"editable\":true"),
        "unexpected hints json: {json}"
    );
    // Clearing overlay badges before ActivateHint (as Lua does) must not drop collected targets.
    h.act(A::SetHints { id, badges: vec![] });
    h.act(A::ActivateHint {
        id,
        index: 0,
        doc_gen,
    });
    settle(&mut h.host, &h.log, 150);
    assert_eq!(
        h.eval(id, "Boolean(window.__hintClicked)"),
        (true, Some("true".into()))
    );

    // 4. Close emits exactly one `closed` and tears everything down.
    h.act(A::Close { id });
    h.act(A::Close { id });
    h.wait("closed", |log| {
        log.contains(&Command::BrowserHostEvent {
            id,
            kind: BrowserEventKind::Closed,
        })
    });
    settle(&mut h.host, &h.log, 200);
    assert_eq!(
        count(&h.log.borrow(), |c| matches!(
            c,
            Command::BrowserHostEvent {
                kind: BrowserEventKind::Closed,
                ..
            }
        )),
        1
    );
    if let Some(red) = is_red(screen_pixel(hwnd, 50, 40)) {
        assert!(!red, "closed browser no longer drawn");
    }
    let Harness {
        mut host,
        log,
        windows,
        ctx,
        ..
    } = h;
    host.shutdown();
    drop(host);
    for (_, win) in windows {
        unsafe {
            let _ = DestroyWindow(win.hwnd);
        }
    }
    drop(ctx);
    let start = Instant::now();
    while child_webview_processes() != 0 && start.elapsed() < Duration::from_secs(20) {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(child_webview_processes(), 0, "WebView2 processes exited");
    drop(log);
    let start = Instant::now();
    while dir.exists() && start.elapsed() < Duration::from_secs(10) {
        let _ = std::fs::remove_dir_all(&dir);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(!dir.exists(), "user data folder removed");
}
