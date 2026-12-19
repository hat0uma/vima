//! WebView2 browser host (FR-2) built on `ICoreWebView2CompositionController`.
//!
//! * Nothing touches WebView2 until the first `Create` action (NFR-4 / T10):
//!   [`WebView2Host::new`] only stores the sink, and the environment (and its
//!   `msedgewebview2.exe` processes) is started asynchronously from there.
//! * Every browser owns one DirectComposition visual that is the WebView's
//!   `RootVisualTarget`. Window, pane and float only change where that visual
//!   lives: the root of a standalone `VimaBrowserWindow`, or a child of a
//!   Neovim window's embedded layer (panes behind floats, both below Neovim's
//!   overlay). Moving between them reparents the controller without
//!   recreating it, so the page, its DOM and its history survive.
//! * Placement follows the measured WebView2 visual-hosting semantics: the
//!   visual offset positions the content, `Bounds` carries the same physical
//!   rectangle so screen coordinates (popups, `screenX`) stay correct, and
//!   `SendMouseInput` / `SendPointerInput` take points relative to the bounds'
//!   top-left corner.
//! * WebView2 callbacks and the standalone window procedure never borrow the
//!   host. They emit core commands directly or queue a [`Note`] that
//!   [`WebView2Host::poll`] applies from the message loop, so no callback can
//!   re-enter the host or block the STA pump.
use crate::{
    app::{BrowserHostBridge, WindowRecord},
    dcomp::GraphicsContext,
    input::{self, MouseEvent},
};
use gui_core::{
    browser::{BrowserHostAction, ScrollTarget},
    session::{RenderSnapshot, UiToCoreCommand as Command},
};
use gui_platform::*;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    path::PathBuf,
    rc::{Rc, Weak},
    time::Instant,
};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::Win32::{
    Foundation::*,
    Graphics::{DirectComposition::*, Gdi::*},
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        HiDpi::*,
        Input::{KeyboardAndMouse::*, Pointer::*},
        WindowsAndMessaging::*,
    },
};
use windows_core::{Error, HSTRING, Interface, PCWSTR, PWSTR, Result, w};

/// Where host events go: the session in the app, a recorder in tests.
pub type Sink = Rc<dyn Fn(Command)>;
type Notes = Rc<RefCell<VecDeque<Note>>>;
type StackEntry = (BrowserId, bool, IDCompositionVisual);

pub const USER_DATA_DIR_ENV: &str = "VIMA_WEBVIEW2_USER_DATA_DIR";
const CLASS: PCWSTR = w!("VimaBrowserWindow");
// Defined in Win32_UI_Controls, which this crate does not otherwise need.
const WM_MOUSELEAVE: u32 = 0x02A3;

/// Work that callbacks hand back to the host.
enum Note {
    Environment(std::result::Result<ICoreWebView2Environment, String>),
    Controller(
        BrowserId,
        std::result::Result<ICoreWebView2CompositionController, String>,
    ),
    Focus(BrowserId, bool),
    Reserved(BrowserId, VIRTUAL_KEY),
    CloseRequested(BrowserId),
}

/// State shared between the host, WebView2 callbacks and the standalone
/// window procedure. Callbacks hold it weakly so no COM cycle keeps it alive.
struct Shared {
    id: BrowserId,
    sink: Sink,
    notes: Notes,
    doc_gen: Cell<u64>,
    last_url: RefCell<String>,
    standalone: Cell<HWND>,
    composition: RefCell<Option<ICoreWebView2CompositionController>>,
    env: RefCell<Option<ICoreWebView2Environment3>>,
    tracking_leave: Cell<bool>,
}
impl Shared {
    fn emit(&self, kind: BrowserEventKind) {
        (self.sink)(Command::BrowserHostEvent { id: self.id, kind });
    }
    fn note(&self, note: Note) {
        self.notes.borrow_mut().push_back(note);
    }
    fn composition(&self) -> Option<ICoreWebView2CompositionController> {
        self.composition.borrow().clone()
    }
    fn controller(&self) -> Option<ICoreWebView2Controller> {
        self.composition().and_then(|c| c.cast().ok())
    }
}

#[derive(Default)]
struct Tokens {
    navigation_starting: i64,
    navigation_completed: i64,
    new_window_requested: i64,
    source_changed: i64,
    history_changed: i64,
    title_changed: i64,
    web_message: i64,
    got_focus: i64,
    lost_focus: i64,
    accelerator: i64,
}

struct Live {
    composition: ICoreWebView2CompositionController,
    controller: ICoreWebView2Controller,
    webview: ICoreWebView2,
    tokens: Tokens,
}
impl Live {
    fn teardown(&self) {
        unsafe {
            let t = &self.tokens;
            let w = &self.webview;
            let _ = w.remove_NavigationStarting(t.navigation_starting);
            let _ = w.remove_NavigationCompleted(t.navigation_completed);
            let _ = w.remove_NewWindowRequested(t.new_window_requested);
            let _ = w.remove_SourceChanged(t.source_changed);
            let _ = w.remove_HistoryChanged(t.history_changed);
            let _ = w.remove_DocumentTitleChanged(t.title_changed);
            let _ = w.remove_WebMessageReceived(t.web_message);
            let c = &self.controller;
            let _ = c.remove_GotFocus(t.got_focus);
            let _ = c.remove_LostFocus(t.lost_focus);
            let _ = c.remove_AcceleratorKeyPressed(t.accelerator);
            let _ = self.composition.SetRootVisualTarget(None);
            let _ = c.Close();
        }
    }
}

#[derive(Clone)]
enum Placement {
    Embedded {
        window: WindowId,
        hwnd: HWND,
        parent: IDCompositionVisual,
        float: bool,
    },
    Standalone {
        hwnd: HWND,
        target: IDCompositionTarget,
    },
}
impl Placement {
    fn hwnd(&self) -> HWND {
        match self {
            Self::Embedded { hwnd, .. } | Self::Standalone { hwnd, .. } => *hwnd,
        }
    }
    fn standalone(&self) -> Option<HWND> {
        match self {
            Self::Standalone { hwnd, .. } => Some(*hwnd),
            Self::Embedded { .. } => None,
        }
    }
}

struct Browser {
    shared: Rc<Shared>,
    visual: IDCompositionVisual,
    placement: Placement,
    /// Embedded bounds in core pixels and the physical rectangle last derived
    /// from them in the parent window's client area.
    core_rect: Option<RectF>,
    rect: Option<RECT>,
    hidden: bool,
    live: Option<Live>,
    options: BrowserOpenOptions,
    queued: Vec<BrowserHostAction>,
    /// Standalone windows left while the controller was still being created.
    retired: Vec<HWND>,
    last_press: Option<(Instant, MouseButton, f32, f32)>,
}

enum Environment {
    Idle,
    Pending,
    Ready(ICoreWebView2Environment3),
}

pub struct WebView2Host {
    sink: Sink,
    notes: Notes,
    user_data_dir: Option<PathBuf>,
    env: Environment,
    dcomp: Option<IDCompositionDevice>,
    browsers: HashMap<BrowserId, Browser>,
    /// Embedded visuals per Neovim window, back to front.
    stacks: HashMap<WindowId, Vec<StackEntry>>,
    focused: Option<BrowserId>,
    hovered: Option<BrowserId>,
    reserved: Vec<(HWND, VIRTUAL_KEY)>,
}

fn message(e: &Error) -> String {
    let text = e.message();
    if text.is_empty() {
        format!("{:?}", e.code())
    } else {
        format!("{text} ({:?})", e.code())
    }
}
fn read_string(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
    let mut value = PWSTR::null();
    get(&mut value)?;
    Ok(take_pwstr(value))
}

/// Host-owned fixed script that collects visible clickable elements in the
/// viewport without modifying the DOM (safe under strict CSP and `allow_js=false`).
fn build_collect_hints_script(doc_gen: u64) -> String {
    format!(
        r#"((docGen)=>{{
const vw=window.innerWidth||document.documentElement.clientWidth||1;
const vh=window.innerHeight||document.documentElement.clientHeight||1;
const sel='a[href],button,input:not([type="hidden"]),textarea,select,summary,[role="button"],[role="link"],[role="tab"],[role="menuitem"],[role="checkbox"],[role="radio"],[contenteditable]:not([contenteditable="false"]),[onclick],[tabindex]:not([tabindex="-1"])';
const seen=new Set();
const raw=[];
const walk=(root)=>{{
  let nodes;
  try{{nodes=root.querySelectorAll(sel);}}catch(_){{return;}}
  for(const el of nodes){{if(!seen.has(el)){{seen.add(el);raw.push(el);}}}}
  let all;
  try{{all=root.querySelectorAll('*');}}catch(_){{return;}}
  for(const el of all){{if(el.shadowRoot)walk(el.shadowRoot);}}
}};
walk(document);
const isEdit=(el)=>{{
  const tag=(el.tagName||'').toUpperCase();
  if(tag==='TEXTAREA'||tag==='SELECT'||el.isContentEditable)return true;
  if(tag==='INPUT'){{
    const t=(el.type||'text').toLowerCase();
    return !['button','submit','reset','checkbox','radio','image','file'].includes(t);
  }}
  return false;
}};
const picked=[];
for(const el of raw){{
  if(el.disabled||el.getAttribute('aria-disabled')==='true')continue;
  const st=getComputedStyle(el);
  if(!st||st.display==='none'||st.visibility==='hidden'||parseFloat(st.opacity)===0||st.pointerEvents==='none')continue;
  const rects=el.getClientRects();
  let rect=null;
  for(const r of rects){{
    if(r.width>=2&&r.height>=2&&r.right>0&&r.bottom>0&&r.left<vw&&r.top<vh){{rect=r;break;}}
  }}
  if(!rect)continue;
  const cx=Math.min(vw-1,Math.max(0,(Math.max(0,rect.left)+Math.min(vw,rect.right))/2));
  const cy=Math.min(vh-1,Math.max(0,(Math.max(0,rect.top)+Math.min(vh,rect.bottom))/2));
  const hit=document.elementFromPoint(cx,cy);
  if(hit&&hit!==el&&!el.contains(hit)&&!hit.contains(el)){{
    const rn=el.getRootNode&&el.getRootNode();
    if(!rn||!rn.host||!hit.contains(rn.host))continue;
  }}
  const left=Math.min(vw-1,Math.max(0,rect.left));
  const top=Math.min(vh-1,Math.max(0,rect.top));
  const anchor=el.href?el:(el.closest?el.closest('a[href]'):null);
  picked.push({{
    el,left,top,u:left/vw,v:top/vh,
    href:anchor&&anchor.href?anchor.href:null,
    tag:(el.tagName||'').toLowerCase(),
    editable:isEdit(el),
    text:((el.innerText||el.getAttribute('aria-label')||el.getAttribute('title')||el.value||'').replace(/\s+/g,' ').trim()).slice(0,60)
  }});
}}
picked.sort((a,b)=>(Math.abs(a.top-b.top)>6?a.top-b.top:a.left-b.left));
const dedup=[];
for(const item of picked){{
  if(!dedup.some((p)=>Math.abs(p.left-item.left)<5&&Math.abs(p.top-item.top)<5))dedup.push(item);
  if(dedup.length>=250)break;
}}
window.__vimaHintTargets={{gen:docGen,els:dedup.map((d)=>d.el)}};
return dedup.map((d,i)=>({{i,u:d.u,v:d.v,href:d.href,tag:d.tag,editable:d.editable,text:d.text}}));
}})({doc_gen})"#
    )
}

/// Host-owned fixed script that activates a previously collected hint target.
fn build_activate_hint_script(doc_gen: u64, index: u32) -> String {
    format!(
        r#"((docGen,idx)=>{{
const t=window.__vimaHintTargets;
window.__vimaHintTargets=null;
if(!t||t.gen!==docGen)return;
const el=t.els[idx];
if(!el||!el.isConnected)return;
const tag=(el.tagName||'').toUpperCase();
const editable=tag==='TEXTAREA'||tag==='SELECT'||el.isContentEditable||
  (tag==='INPUT'&&!['button','submit','reset','checkbox','radio','image','file'].includes((el.type||'text').toLowerCase()));
if(editable){{el.focus();}}else{{el.click();}}
}})({doc_gen},{index})"#
    )
}
fn physical(core: RectF, (sx, sy): (f32, f32)) -> RECT {
    RECT {
        left: (core.x * sx).round() as i32,
        top: (core.y * sy).round() as i32,
        right: (core.right() * sx).round() as i32,
        bottom: (core.bottom() * sy).round() as i32,
    }
}
fn client_rect(hwnd: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut r);
    }
    r
}

/// Where a new visual goes in a window's back-to-front stack: panes stay
/// behind floats while newer panes stack above older panes (matching `hit_test`),
/// and newer floats stack above older floats. Returns the stack index and the
/// sibling to insert relative to (`true` = above). An explicit reference avoids
/// DirectComposition's inverted NULL semantics.
fn insertion<T>(
    stack: &[T],
    is_float: impl Fn(&T) -> bool,
    float: bool,
) -> (usize, Option<(usize, bool)>) {
    if stack.is_empty() {
        return (0, None);
    }
    if float {
        return (stack.len(), Some((stack.len() - 1, true)));
    }
    match stack.iter().position(is_float) {
        Some(0) => (0, Some((0, false))),
        Some(i) => (i, Some((i - 1, true))),
        None => (stack.len(), Some((stack.len() - 1, true))),
    }
}

fn attach_visual(stacks: &mut HashMap<WindowId, Vec<StackEntry>>, b: &Browser) -> Result<()> {
    unsafe {
        match &b.placement {
            Placement::Embedded {
                window,
                parent,
                float,
                ..
            } => {
                let stack = stacks.entry(*window).or_default();
                let (index, reference) = insertion(stack, |e| e.1, *float);
                match reference {
                    Some((at, above)) => parent.AddVisual(&b.visual, above, &stack[at].2)?,
                    None => parent.AddVisual(&b.visual, true, None)?,
                }
                stack.insert(index, (b.shared.id, *float, b.visual.clone()));
            }
            Placement::Standalone { target, .. } => target.SetRoot(&b.visual)?,
        }
    }
    Ok(())
}
fn detach_visual(stacks: &mut HashMap<WindowId, Vec<StackEntry>>, b: &Browser) -> Result<()> {
    unsafe {
        match &b.placement {
            Placement::Embedded { window, parent, .. } => {
                if let Some(stack) = stacks.get_mut(window) {
                    stack.retain(|e| e.0 != b.shared.id);
                }
                parent.RemoveVisual(&b.visual)
            }
            Placement::Standalone { target, .. } => target.SetRoot(None),
        }
    }
}
fn apply_bounds(b: &Browser) -> Result<()> {
    let rect = if b.hidden {
        None
    } else {
        match &b.placement {
            Placement::Embedded { .. } => b.rect,
            Placement::Standalone { hwnd, .. } => Some(client_rect(*hwnd)),
        }
        .filter(|r| r.right > r.left && r.bottom > r.top)
    };
    unsafe {
        if let Some(r) = rect {
            b.visual.SetOffsetX2(r.left as f32)?;
            b.visual.SetOffsetY2(r.top as f32)?;
        }
        if let Some(live) = &b.live {
            if let Some(r) = rect {
                live.controller.SetBounds(r)?;
            }
            live.controller.SetIsVisible(rect.is_some())?;
        }
    }
    Ok(())
}

impl WebView2Host {
    /// Stores the sink only: no COM call, no environment, no process.
    pub fn new(sink: Sink) -> Self {
        Self {
            sink,
            notes: Rc::default(),
            user_data_dir: None,
            env: Environment::Idle,
            dcomp: None,
            browsers: HashMap::new(),
            stacks: HashMap::new(),
            focused: None,
            hovered: None,
            reserved: Vec::new(),
        }
    }
    #[cfg(test)]
    pub fn with_user_data_dir(mut self, dir: PathBuf) -> Self {
        self.user_data_dir = Some(dir);
        self
    }
    /// True once the WebView2 environment has been requested.
    pub fn is_initialized(&self) -> bool {
        !matches!(self.env, Environment::Idle)
    }
    #[cfg(test)]
    fn standalone_hwnd(&self, id: BrowserId) -> Option<HWND> {
        self.browsers.get(&id)?.placement.standalone()
    }

    fn user_data_dir(&self) -> PathBuf {
        self.user_data_dir
            .clone()
            .or_else(|| std::env::var_os(USER_DATA_DIR_ENV).map(PathBuf::from))
            .or_else(|| {
                std::env::var_os("LOCALAPPDATA")
                    .map(|d| PathBuf::from(d).join("vima").join("WebView2"))
            })
            .unwrap_or_else(|| std::env::temp_dir().join("vima-WebView2"))
    }

    fn emit(&self, id: BrowserId, kind: BrowserEventKind) {
        (self.sink)(Command::BrowserHostEvent { id, kind });
    }

    fn ensure_environment(&mut self) {
        if !matches!(self.env, Environment::Idle) {
            return;
        }
        let dir = self.user_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        let notes = self.notes.clone();
        let handler =
            CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |result, env| {
                let env = result
                    .and_then(|()| env.ok_or_else(|| E_POINTER.into()))
                    .map_err(|e| message(&e));
                notes.borrow_mut().push_back(Note::Environment(env));
                Ok(())
            }));
        log::info!("Starting WebView2 environment in {}", dir.display());
        self.env = Environment::Pending;
        let started = unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                &HSTRING::from(dir.as_os_str()),
                None,
                &handler,
            )
        };
        if let Err(e) = started {
            self.env = Environment::Idle;
            self.on_environment(Err(message(&e)));
        }
    }

    fn on_environment(&mut self, env: std::result::Result<ICoreWebView2Environment, String>) {
        match env.and_then(|e| e.cast().map_err(|e| message(&e))) {
            Ok(env3) => {
                self.env = Environment::Ready(env3);
                let mut ids: Vec<_> = self.browsers.keys().copied().collect();
                ids.sort_unstable_by_key(|id| id.0);
                for id in ids {
                    self.start_controller(id);
                }
            }
            Err(reason) => {
                // Allow a later request to retry.
                self.env = Environment::Idle;
                let ids: Vec<_> = self
                    .browsers
                    .iter()
                    .filter(|(_, b)| b.live.is_none())
                    .map(|(id, _)| *id)
                    .collect();
                for id in ids {
                    self.fail_init(id, &reason);
                }
            }
        }
    }

    fn start_controller(&mut self, id: BrowserId) {
        let Environment::Ready(env) = &self.env else {
            return;
        };
        let Some(b) = self.browsers.get(&id) else {
            return;
        };
        *b.shared.env.borrow_mut() = Some(env.clone());
        let notes = self.notes.clone();
        let handler = CreateCoreWebView2CompositionControllerCompletedHandler::create(Box::new(
            move |result, controller| {
                let controller = result
                    .and_then(|()| controller.ok_or_else(|| E_POINTER.into()))
                    .map_err(|e| message(&e));
                notes
                    .borrow_mut()
                    .push_back(Note::Controller(id, controller));
                Ok(())
            },
        ));
        let started =
            unsafe { env.CreateCoreWebView2CompositionController(b.placement.hwnd(), &handler) };
        if let Err(e) = started {
            self.fail_init(id, &message(&e));
        }
    }

    fn fail_init(&mut self, id: BrowserId, reason: &str) {
        log::warn!("Browser {id:?} failed to initialize: {reason}");
        self.teardown(id);
        (self.sink)(Command::BrowserHostInitFailed {
            id,
            reason: reason.into(),
        });
    }

    fn on_controller(
        &mut self,
        id: BrowserId,
        result: std::result::Result<ICoreWebView2CompositionController, String>,
    ) {
        let composition = match result {
            Ok(c) => c,
            Err(reason) => return self.fail_init(id, &reason),
        };
        if !self.browsers.contains_key(&id) {
            // Closed while initializing.
            if let Ok(controller) = composition.cast::<ICoreWebView2Controller>() {
                unsafe {
                    let _ = controller.Close();
                }
            }
            return;
        }
        if let Err(e) = self.setup(id, composition) {
            return self.fail_init(id, &message(&e));
        }
        (self.sink)(Command::BrowserHostReady { id });
        let queued = std::mem::take(&mut self.browsers.get_mut(&id).unwrap().queued);
        for action in queued {
            self.content(action);
        }
    }

    fn setup(
        &mut self,
        id: BrowserId,
        composition: ICoreWebView2CompositionController,
    ) -> Result<()> {
        let b = self.browsers.get_mut(&id).ok_or(E_INVALIDARG)?;
        let controller: ICoreWebView2Controller = composition.cast()?;
        let webview = unsafe { controller.CoreWebView2()? };
        let weak = Rc::downgrade(&b.shared);
        let tokens = register(&webview, &controller, &weak)?;
        let live = Live {
            composition: composition.clone(),
            controller,
            webview,
            tokens,
        };
        *b.shared.composition.borrow_mut() = Some(composition);
        let attached = unsafe {
            live.controller
                .SetParentWindow(b.placement.hwnd())
                .and_then(|()| live.composition.SetRootVisualTarget(&b.visual))
        };
        b.live = Some(live);
        attached.and_then(|()| apply_bounds(b))?;
        if let Some(dcomp) = &self.dcomp {
            unsafe { dcomp.Commit()? };
        }
        for hwnd in b.retired.drain(..) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        let live = b.live.as_ref().unwrap();
        unsafe {
            if let Some(html) = &b.options.html {
                live.webview.NavigateToString(&HSTRING::from(html))?;
            } else if let Some(url) = &b.options.url {
                live.webview.Navigate(&HSTRING::from(url))?;
            }
        }
        Ok(())
    }

    /// Releases every resource of a browser without notifying the core.
    fn teardown(&mut self, id: BrowserId) -> bool {
        let Some(b) = self.browsers.remove(&id) else {
            return false;
        };
        if self.focused == Some(id) {
            self.focused = None;
        }
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        if let Some(live) = &b.live {
            live.teardown();
        }
        b.shared.composition.borrow_mut().take();
        b.shared.env.borrow_mut().take();
        b.shared.standalone.set(HWND::default());
        let _ = detach_visual(&mut self.stacks, &b);
        if let Some(dcomp) = &self.dcomp {
            unsafe {
                let _ = dcomp.Commit();
            }
        }
        for hwnd in b.retired.iter().copied().chain(b.placement.standalone()) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        true
    }

    fn close(&mut self, id: BrowserId) {
        if self.teardown(id) {
            self.emit(id, BrowserEventKind::Closed);
        }
    }

    fn create(
        &mut self,
        id: BrowserId,
        options: BrowserOpenOptions,
        windows: &HashMap<WindowId, WindowRecord>,
        ctx: &GraphicsContext,
    ) {
        if self.browsers.contains_key(&id) {
            return;
        }
        let dcomp = self
            .dcomp
            .get_or_insert_with(|| ctx.dcomp_device().clone())
            .clone();
        let shared = Rc::new(Shared {
            id,
            sink: self.sink.clone(),
            notes: self.notes.clone(),
            doc_gen: Cell::new(0),
            last_url: RefCell::default(),
            standalone: Cell::new(HWND::default()),
            composition: RefCell::default(),
            env: RefCell::default(),
            tracking_leave: Cell::new(false),
        });
        let hidden = matches!(options.mode, BrowserMode::Hidden);
        let embedded = match options.mode {
            BrowserMode::Window => None,
            BrowserMode::Pane { .. } | BrowserMode::Hidden => Some(false),
            BrowserMode::Float { .. } => Some(true),
        };
        let placed = (|| -> Result<(IDCompositionVisual, Placement)> {
            let visual = unsafe { dcomp.CreateVisual()? };
            let placement = match (embedded, windows.get(&WindowId::MAIN)) {
                (Some(float), Some(rec)) => Placement::Embedded {
                    window: WindowId::MAIN,
                    hwnd: rec.hwnd,
                    parent: rec.surface.embedded_root_visual().clone(),
                    float,
                },
                _ => {
                    let title = options.title.as_deref().unwrap_or("vima browser");
                    let (hwnd, target) = create_standalone(&shared, title, &dcomp)?;
                    Placement::Standalone { hwnd, target }
                }
            };
            Ok((visual, placement))
        })();
        let (visual, placement) = match placed {
            Ok(p) => p,
            Err(e) => {
                (self.sink)(Command::BrowserHostInitFailed {
                    id,
                    reason: message(&e),
                });
                return;
            }
        };
        // Embedded bounds arrive in core pixels through UpdateBounds/Attach
        // once Neovim's layout resolves the anchor.
        let browser = Browser {
            shared,
            visual,
            core_rect: None,
            rect: None,
            hidden,
            placement,
            live: None,
            options,
            queued: Vec::new(),
            retired: Vec::new(),
            last_press: None,
        };
        if let Err(e) = attach_visual(&mut self.stacks, &browser)
            .and_then(|()| apply_bounds(&browser))
            .and_then(|()| unsafe { dcomp.Commit() })
        {
            self.browsers.insert(id, browser);
            return self.fail_init(id, &message(&e));
        }
        let show_standalone = (!hidden).then(|| browser.placement.standalone()).flatten();
        self.browsers.insert(id, browser);
        if let Some(hwnd) = show_standalone {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOW);
                let _ = SetForegroundWindow(hwnd);
            }
        }
        match self.env {
            Environment::Idle => self.ensure_environment(),
            Environment::Pending => {}
            Environment::Ready(_) => self.start_controller(id),
        }
    }

    /// Moves a browser's visual and controller to `placement`. On failure
    /// the previous parent, visual tree and bounds are restored.
    fn move_to(
        &mut self,
        id: BrowserId,
        placement: Placement,
        core_rect: Option<RectF>,
        rect: Option<RECT>,
    ) -> Result<()> {
        let dcomp = self.dcomp.clone().ok_or(E_UNEXPECTED)?;
        let Self {
            browsers, stacks, ..
        } = self;
        let b = browsers.get_mut(&id).ok_or(E_INVALIDARG)?;
        let old = (b.placement.clone(), b.core_rect, b.rect);
        detach_visual(stacks, b)?;
        (b.placement, b.core_rect, b.rect) = (placement, core_rect, rect);
        let reparent = |b: &Browser| -> Result<()> {
            if let Some(live) = &b.live {
                unsafe {
                    live.controller.SetParentWindow(b.placement.hwnd())?;
                    live.composition.SetRootVisualTarget(&b.visual)?;
                }
            }
            Ok(())
        };
        let moved = attach_visual(stacks, b)
            .and_then(|()| reparent(b))
            .and_then(|()| apply_bounds(b))
            .and_then(|()| unsafe { dcomp.Commit() });
        if let Err(e) = moved {
            let _ = detach_visual(stacks, b);
            (b.placement, b.core_rect, b.rect) = old;
            let _ = attach_visual(stacks, b);
            let _ = reparent(b);
            let _ = apply_bounds(b);
            unsafe {
                let _ = dcomp.Commit();
            }
            return Err(e);
        }
        b.shared
            .standalone
            .set(b.placement.standalone().unwrap_or_default());
        Ok(())
    }

    fn detach(&mut self, id: BrowserId) -> Result<()> {
        let Some(b) = self.browsers.get(&id) else {
            return Ok(());
        };
        if let Some(hwnd) = b.placement.standalone() {
            let b = self.browsers.get_mut(&id).unwrap();
            if b.hidden {
                b.hidden = false;
                apply_bounds(b)?;
                self.commit()?;
                unsafe {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            return Ok(());
        }
        let dcomp = self.dcomp.clone().ok_or(E_UNEXPECTED)?;
        let title = b
            .options
            .title
            .clone()
            .unwrap_or_else(|| "vima browser".into());
        let shared = b.shared.clone();
        let old_hidden = b.hidden;
        let (hwnd, target) = create_standalone(&shared, &title, &dcomp)?;
        self.browsers.get_mut(&id).unwrap().hidden = false;
        if let Err(e) = self.move_to(id, Placement::Standalone { hwnd, target }, None, None) {
            if let Some(b) = self.browsers.get_mut(&id) {
                b.hidden = old_hidden;
            }
            shared.standalone.set(HWND::default());
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            return Err(e);
        }
        if let Some(live) = &self.browsers[&id].live
            && let Ok(title) = read_string(|t| unsafe { live.webview.DocumentTitle(t) })
            && !title.is_empty()
        {
            unsafe {
                let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
            }
        }
        // Show and activate only after `move_to` reparents the WebView2
        // controller, so WM_SETFOCUS's MoveFocus does not raise the old parent.
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
        Ok(())
    }

    fn hide(&mut self, id: BrowserId, windows: &HashMap<WindowId, WindowRecord>) -> Result<()> {
        let Some(b) = self.browsers.get(&id) else {
            return Ok(());
        };
        let return_focus_hwnd = match b.placement {
            Placement::Embedded { hwnd, .. } if self.focused == Some(id) => Some(hwnd),
            _ => None,
        };
        let standalone_hwnd = b.placement.standalone();
        let reparent_to_main = match b.placement {
            Placement::Embedded { window, .. } if window != WindowId::MAIN => {
                windows.get(&WindowId::MAIN).map(|rec| Placement::Embedded {
                    window: WindowId::MAIN,
                    hwnd: rec.hwnd,
                    parent: rec.surface.embedded_root_visual().clone(),
                    float: false,
                })
            }
            _ => None,
        };
        if self.focused == Some(id) {
            self.set_focus(id, false);
        }
        if self.hovered == Some(id) {
            self.hovered = None;
        }
        if let Some(hwnd) = return_focus_hwnd {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
        if let Some(placement) = reparent_to_main {
            self.browsers.get_mut(&id).unwrap().hidden = true;
            let _ = self.move_to(id, placement, None, None);
        } else {
            let b = self.browsers.get_mut(&id).unwrap();
            b.hidden = true;
            b.core_rect = None;
            b.rect = None;
            if let Some(hwnd) = standalone_hwnd {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            apply_bounds(b)?;
            self.commit()?;
        }
        Ok(())
    }

    fn embed(
        &mut self,
        id: BrowserId,
        window: WindowId,
        rec: &WindowRecord,
        float: bool,
        core_rect: Option<RectF>,
    ) -> Result<()> {
        let Some(b) = self.browsers.get(&id) else {
            return Ok(());
        };
        let same_window =
            matches!(b.placement, Placement::Embedded { window: w, .. } if w == window);
        let core_rect = core_rect.or(b.core_rect.filter(|_| same_window));
        let rect = core_rect.map(|r| physical(r, rec.scale));
        if let Placement::Embedded { float: f, .. } = b.placement
            && same_window
            && f == float
        {
            let b = self.browsers.get_mut(&id).unwrap();
            b.hidden = false;
            (b.core_rect, b.rect) = (core_rect, rect);
            apply_bounds(b)?;
            return self.commit();
        }
        let old_standalone = b.placement.standalone();
        let old_hidden = b.hidden;
        let live = b.live.is_some();
        let placement = Placement::Embedded {
            window,
            hwnd: rec.hwnd,
            parent: rec.surface.embedded_root_visual().clone(),
            float,
        };
        self.browsers.get_mut(&id).unwrap().hidden = false;
        if let Err(e) = self.move_to(id, placement, core_rect, rect) {
            if let Some(b) = self.browsers.get_mut(&id) {
                b.hidden = old_hidden;
            }
            return Err(e);
        }
        if let Some(hwnd) = old_standalone {
            if live {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            } else {
                // The pending controller was created against this window.
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                self.browsers.get_mut(&id).unwrap().retired.push(hwnd);
            }
        }
        Ok(())
    }

    fn commit(&self) -> Result<()> {
        match &self.dcomp {
            Some(d) => unsafe { d.Commit() },
            None => Ok(()),
        }
    }

    fn set_focus(&mut self, id: BrowserId, focused: bool) {
        if !self.browsers.contains_key(&id) {
            return;
        }
        if focused {
            if self.focused == Some(id) {
                return;
            }
            if let Some(previous) = self.focused.replace(id) {
                self.emit(previous, BrowserEventKind::FocusChanged { focused: false });
            }
            self.emit(id, BrowserEventKind::FocusChanged { focused: true });
        } else if self.focused == Some(id) {
            self.focused = None;
            self.emit(id, BrowserEventKind::FocusChanged { focused: false });
        }
    }

    fn focus(&mut self, id: BrowserId) {
        let Some(b) = self.browsers.get(&id) else {
            return;
        };
        if b.hidden {
            return;
        }
        let Some(live) = &b.live else {
            return self
                .browsers
                .get_mut(&id)
                .unwrap()
                .queued
                .push(BrowserHostAction::Focus { id });
        };
        unsafe {
            match b.placement.standalone() {
                Some(hwnd) => {
                    let _ = ShowWindow(hwnd, SW_SHOW);
                    let _ = SetForegroundWindow(hwnd);
                }
                None => {
                    let hwnd = b.placement.hwnd();
                    if GetFocus() != hwnd {
                        let _ = SetFocus(Some(hwnd));
                    }
                }
            }
            if let Err(e) = live
                .controller
                .MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC)
            {
                log::warn!("MoveFocus failed: {}", message(&e));
            }
        }
        self.set_focus(id, true);
    }

    /// Page operations. They wait in order until the controller exists.
    fn content(&mut self, action: BrowserHostAction) {
        use BrowserHostAction::*;
        let id = match &action {
            Navigate { id, .. }
            | SetHtml { id, .. }
            | Reload { id }
            | GoBack { id }
            | GoForward { id }
            | ScrollTo { id, .. }
            | SetZoom { id, .. }
            | EvalJs { id, .. }
            | PostMessage { id, .. }
            | CollectHints { id, .. }
            | SetHints { id, .. }
            | ActivateHint { id, .. }
            | Focus { id } => *id,
            _ => return,
        };
        let Some(b) = self.browsers.get_mut(&id) else {
            match action {
                EvalJs {
                    eval_req_id,
                    doc_gen,
                    ..
                } => {
                    (self.sink)(Command::BrowserEvalResult {
                        id,
                        eval_req_id,
                        doc_gen,
                        ok: false,
                        result: None,
                        error: Some("browser is closed".into()),
                    });
                }
                CollectHints {
                    req_id, doc_gen, ..
                } => {
                    (self.sink)(Command::BrowserHintsCollected {
                        id,
                        req_id,
                        doc_gen,
                        ok: false,
                        items_json: None,
                        error: Some("browser is closed".into()),
                    });
                }
                _ => {}
            }
            return;
        };
        let Some(live) = &b.live else {
            b.queued.push(action);
            return;
        };
        let webview = live.webview.clone();
        let controller = live.controller.clone();
        let shared = b.shared.clone();
        let result = unsafe {
            match action {
                Focus { id } => {
                    self.focus(id);
                    Ok(())
                }
                Navigate { url, .. } => webview.Navigate(&HSTRING::from(url)),
                SetHtml { html, base_url, .. } => {
                    // base_url never vouches for the document (FR-2); the
                    // HTML is loaded verbatim as an opaque local document.
                    if let Some(base) = base_url {
                        log::debug!("set_html base_url {base} is not applied");
                    }
                    webview.NavigateToString(&HSTRING::from(html))
                }
                Reload { .. } => webview.Reload(),
                GoBack { .. } => webview.GoBack(),
                GoForward { .. } => webview.GoForward(),
                ScrollTo { target, .. } => {
                    // Host-owned fixed script: never exposes Lua input and works even while unfocused.
                    let script = match target {
                        ScrollTarget::Top => {
                            "(()=>{const e=document.scrollingElement||document.documentElement||document.body;if(e&&e.scrollTo){e.scrollTo({top:0,behavior:'instant'});}else if(e){e.scrollTop=0;}window.scrollTo(0,0);})()"
                        }
                        ScrollTarget::Bottom => {
                            "(()=>{const e=document.scrollingElement||document.documentElement||document.body;const h=Math.max(e?e.scrollHeight:0,document.body?document.body.scrollHeight:0,document.documentElement?document.documentElement.scrollHeight:0);if(e&&e.scrollTo){e.scrollTo({top:h,behavior:'instant'});}else if(e){e.scrollTop=h;}window.scrollTo(0,h);})()"
                        }
                    };
                    let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
                    webview.ExecuteScript(&HSTRING::from(script), &handler)
                }
                SetZoom { factor, .. } => controller.SetZoomFactor(factor),
                EvalJs {
                    eval_req_id,
                    doc_gen,
                    code,
                    ..
                } => {
                    let sink = self.sink.clone();
                    let reply = move |ok: bool, result: Option<String>, error: Option<String>| {
                        sink(Command::BrowserEvalResult {
                            id,
                            eval_req_id,
                            doc_gen,
                            ok,
                            result,
                            error,
                        })
                    };
                    if shared.doc_gen.get() != doc_gen {
                        reply(false, None, Some("document changed".into()));
                        return;
                    }
                    let handler = ExecuteScriptCompletedHandler::create(Box::new({
                        let reply = reply.clone();
                        move |result, json| {
                            match result {
                                Ok(()) => reply(true, Some(json), None),
                                Err(e) => reply(false, None, Some(message(&e))),
                            }
                            Ok(())
                        }
                    }));
                    let started = webview.ExecuteScript(&HSTRING::from(code), &handler);
                    if let Err(e) = &started {
                        reply(false, None, Some(message(e)));
                    }
                    started
                }
                PostMessage {
                    doc_gen, payload, ..
                } => {
                    if shared.doc_gen.get() != doc_gen {
                        log::debug!("Dropping post_message for a previous document");
                        return;
                    }
                    let payload = HSTRING::from(payload);
                    webview
                        .PostWebMessageAsJson(&payload)
                        .or_else(|_| webview.PostWebMessageAsString(&payload))
                }
                CollectHints {
                    req_id, doc_gen, ..
                } => {
                    let sink = self.sink.clone();
                    let reply =
                        move |ok: bool, items_json: Option<String>, error: Option<String>| {
                            sink(Command::BrowserHintsCollected {
                                id,
                                req_id,
                                doc_gen,
                                ok,
                                items_json,
                                error,
                            })
                        };
                    if shared.doc_gen.get() != doc_gen {
                        reply(false, None, Some("document changed".into()));
                        return;
                    }
                    let script = build_collect_hints_script(doc_gen);
                    let handler = ExecuteScriptCompletedHandler::create(Box::new({
                        let reply = reply.clone();
                        move |result, json| {
                            match result {
                                Ok(()) => reply(true, Some(json), None),
                                Err(e) => reply(false, None, Some(message(&e))),
                            }
                            Ok(())
                        }
                    }));
                    let started = webview.ExecuteScript(&HSTRING::from(script), &handler);
                    if let Err(e) = &started {
                        reply(false, None, Some(message(e)));
                    }
                    started
                }
                SetHints { .. } => Ok(()),
                ActivateHint { index, doc_gen, .. } => {
                    if shared.doc_gen.get() != doc_gen {
                        return;
                    }
                    let script = build_activate_hint_script(doc_gen, index);
                    let handler = ExecuteScriptCompletedHandler::create(Box::new(|_, _| Ok(())));
                    webview.ExecuteScript(&HSTRING::from(script), &handler)
                }
                _ => Ok(()),
            }
        };
        if let Err(e) = result {
            log::warn!("Browser {id:?} operation failed: {}", message(&e));
        }
    }

    fn update_bounds(
        &mut self,
        id: BrowserId,
        bounds: RectF,
        windows: &HashMap<WindowId, WindowRecord>,
    ) {
        let Some(b) = self.browsers.get_mut(&id) else {
            return;
        };
        b.hidden = false;
        b.core_rect = Some(bounds);
        if let Placement::Embedded { window, .. } = b.placement
            && let Some(rec) = windows.get(&window)
        {
            b.rect = Some(physical(bounds, rec.scale));
            if let Err(e) = apply_bounds(b).and_then(|()| self.commit()) {
                log::warn!("Browser {id:?} bounds update failed: {}", message(&e));
            }
        }
    }

    /// Applies callback results. Call from the message loop, never from a
    /// WebView2 callback.
    pub fn poll(&mut self) {
        loop {
            let Some(note) = self.notes.borrow_mut().pop_front() else {
                break;
            };
            match note {
                Note::Environment(env) => self.on_environment(env),
                Note::Controller(id, c) => self.on_controller(id, c),
                Note::Focus(id, focused) => self.set_focus(id, focused),
                Note::CloseRequested(id) => self.close(id),
                Note::Reserved(id, vk) => {
                    let Some(b) = self.browsers.get(&id) else {
                        continue;
                    };
                    match b.placement.standalone() {
                        Some(hwnd) if vk == VK_F4 => unsafe {
                            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                        },
                        Some(_) => {}
                        None => self.reserved.push((b.placement.hwnd(), vk)),
                    }
                }
            }
        }
    }

    fn blur_and_return_focus(&mut self) {
        let Some(id) = self.focused else {
            return;
        };
        let return_hwnd = self.browsers.get(&id).and_then(|b| match b.placement {
            Placement::Embedded { hwnd, .. } => Some(hwnd),
            Placement::Standalone { .. } => None,
        });
        self.set_focus(id, false);
        if let Some(hwnd) = return_hwnd {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
        }
    }

    fn scroll(&self, id: BrowserId, dx: f32, dy: f32) {
        let Some(b) = self.browsers.get(&id) else {
            return;
        };
        if b.hidden || b.live.is_none() {
            return;
        }
        let rect = match &b.placement {
            Placement::Embedded { .. } => b.rect,
            Placement::Standalone { hwnd, .. } => Some(client_rect(*hwnd)),
        };
        let Some(r) = rect.filter(|r| r.right > r.left && r.bottom > r.top) else {
            return;
        };
        let cx = (r.right - r.left) as f32 / 2.;
        let cy = (r.bottom - r.top) as f32 / 2.;
        if dy != 0. {
            // Positive dy scrolls down, which is negative Win32 wheel delta.
            self.send_mouse(
                id,
                COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL,
                wheel_data(-dy),
                cx,
                cy,
            );
        }
        if dx != 0. {
            self.send_mouse(
                id,
                COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL,
                wheel_data(dx),
                cx,
                cy,
            );
        }
    }

    fn send_mouse(
        &self,
        id: BrowserId,
        kind: COREWEBVIEW2_MOUSE_EVENT_KIND,
        data: u32,
        x: f32,
        y: f32,
    ) -> bool {
        let Some(live) = self.browsers.get(&id).and_then(|b| b.live.as_ref()) else {
            return false;
        };
        let keys = virtual_keys();
        let point = POINT {
            x: x.round() as i32,
            y: y.round() as i32,
        };
        unsafe { live.composition.SendMouseInput(kind, keys, data, point) }.is_ok()
    }
}

impl Drop for WebView2Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl BrowserHostBridge for WebView2Host {
    fn handle_action(
        &mut self,
        action: BrowserHostAction,
        windows: &HashMap<WindowId, WindowRecord>,
        ctx: &GraphicsContext,
    ) {
        match action {
            BrowserHostAction::Create { id, options } => self.create(id, options, windows, ctx),
            BrowserHostAction::Close { id } => self.close(id),
            BrowserHostAction::Attach {
                id,
                mode,
                window_id,
                bounds,
            } => {
                let float = match mode {
                    BrowserMode::Window => {
                        if let Err(e) = self.detach(id) {
                            (self.sink)(Command::BrowserHostAttachFailed {
                                id,
                                reason: message(&e),
                            });
                        }
                        return;
                    }
                    BrowserMode::Hidden => {
                        if let Err(e) = self.hide(id, windows) {
                            (self.sink)(Command::BrowserHostAttachFailed {
                                id,
                                reason: message(&e),
                            });
                        }
                        return;
                    }
                    BrowserMode::Pane { .. } => false,
                    BrowserMode::Float { .. } => true,
                };
                let result = match windows.get(&window_id) {
                    Some(rec) => self.embed(id, window_id, rec, float, bounds),
                    None => Err(Error::new(E_INVALIDARG, "target window does not exist")),
                };
                if let Err(e) = result {
                    (self.sink)(Command::BrowserHostAttachFailed {
                        id,
                        reason: message(&e),
                    });
                }
            }
            BrowserHostAction::Detach { id } => {
                if let Err(e) = self.detach(id) {
                    (self.sink)(Command::BrowserHostAttachFailed {
                        id,
                        reason: message(&e),
                    });
                }
            }
            BrowserHostAction::Hide { id } => {
                if let Err(e) = self.hide(id, windows) {
                    log::warn!("Browser {id:?} hide failed: {}", message(&e));
                }
            }
            BrowserHostAction::UpdateBounds { id, bounds } => {
                self.update_bounds(id, bounds, windows)
            }
            BrowserHostAction::Focus { id } => self.focus(id),
            BrowserHostAction::Blur => self.blur_and_return_focus(),
            BrowserHostAction::Scroll { id, dx, dy } => self.scroll(id, dx, dy),
            content => self.content(content),
        }
    }

    fn on_snapshot_updated(
        &mut self,
        snapshot: &RenderSnapshot,
        windows: &HashMap<WindowId, WindowRecord>,
        _ctx: &GraphicsContext,
    ) {
        for surface in &snapshot.browsers {
            let Some(b) = self.browsers.get_mut(&surface.browser_id) else {
                continue;
            };
            let Placement::Embedded { window, .. } = b.placement else {
                continue;
            };
            if window == surface.window_id {
                b.core_rect = Some(surface.rect);
            } else if let Some(rec) = windows.get(&surface.window_id)
                && let Err(e) = self.embed(
                    surface.browser_id,
                    surface.window_id,
                    rec,
                    surface.is_float,
                    Some(surface.rect),
                )
            {
                log::warn!("Browser follow failed: {}", message(&e));
            }
        }
        let mut changed = false;
        for b in self.browsers.values_mut() {
            if b.hidden {
                continue;
            }
            let Placement::Embedded { window, .. } = b.placement else {
                continue;
            };
            let (Some(core), Some(rec)) = (b.core_rect, windows.get(&window)) else {
                continue;
            };
            let rect = Some(physical(core, rec.scale));
            if rect != b.rect {
                b.rect = rect;
                changed = true;
                if let Err(e) = apply_bounds(b) {
                    log::warn!("Browser bounds update failed: {}", message(&e));
                }
            }
        }
        if changed {
            let _ = self.commit();
        }
    }

    fn on_window_closed(&mut self, id: WindowId) {
        let ids: Vec<_> = self
            .browsers
            .iter()
            .filter(
                |(_, b)| matches!(b.placement, Placement::Embedded { window, .. } if window == id),
            )
            .map(|(id, _)| *id)
            .collect();
        for browser in ids {
            if self.browsers.get(&browser).is_some_and(|b| b.hidden) {
                if let Some(b) = self.browsers.get(&browser) {
                    let _ = detach_visual(&mut self.stacks, b);
                }
                let _ = self.commit();
                continue;
            }
            if let Err(e) = self.detach(browser) {
                log::warn!("Browser {browser:?} lost its window: {}", message(&e));
                self.close(browser);
            }
        }
        self.stacks.remove(&id);
    }

    fn forward_mouse(&mut self, id: BrowserId, mut mouse: MouseEvent) -> bool {
        let Some(b) = self.browsers.get_mut(&id) else {
            return false;
        };
        if b.hidden || !matches!(b.placement, Placement::Embedded { .. }) || b.live.is_none() {
            return false;
        }
        let Some((mut kind, data)) = mouse_event(&mouse) else {
            return false;
        };
        if mouse.action == MouseAction::Press {
            let now = Instant::now();
            let (cx, cy) = unsafe {
                (
                    GetSystemMetrics(SM_CXDOUBLECLK) as f32 / 2.,
                    GetSystemMetrics(SM_CYDOUBLECLK) as f32 / 2.,
                )
            };
            let limit = unsafe { GetDoubleClickTime() } as u128;
            if let Some((at, button, x, y)) = b.last_press.take()
                && button == mouse.button
                && now.duration_since(at).as_millis() <= limit
                && (mouse.x - x).abs() <= cx
                && (mouse.y - y).abs() <= cy
            {
                kind = double_click(kind);
            } else {
                b.last_press = Some((now, mouse.button, mouse.x, mouse.y));
            }
        }
        if let Some(previous) = self.hovered.replace(id)
            && previous != id
        {
            self.send_mouse(previous, COREWEBVIEW2_MOUSE_EVENT_KIND_LEAVE, 0, 0., 0.);
        }
        if mouse.action == MouseAction::Press && self.focused != Some(id) {
            self.focus(id);
        }
        mouse.x = mouse.x.max(0.);
        mouse.y = mouse.y.max(0.);
        self.send_mouse(id, kind, data, mouse.x, mouse.y)
    }

    fn mouse_outside(&mut self) {
        if let Some(previous) = self.hovered.take() {
            self.send_mouse(previous, COREWEBVIEW2_MOUSE_EVENT_KIND_LEAVE, 0, 0., 0.);
        }
    }

    fn forward_pointer(
        &mut self,
        id: BrowserId,
        msg: u32,
        w: WPARAM,
        _l: LPARAM,
        _local: PointF,
    ) -> bool {
        let Some(b) = self.browsers.get(&id) else {
            return false;
        };
        if b.hidden || !matches!(b.placement, Placement::Embedded { .. }) {
            return false;
        }
        let Some(r) = b.rect else {
            return false;
        };
        let mut origin = POINT {
            x: r.left,
            y: r.top,
        };
        unsafe {
            let _ = ClientToScreen(b.placement.hwnd(), &mut origin);
        }
        let handled = send_pointer(&b.shared, msg, w, origin);
        if handled && msg == WM_POINTERDOWN && self.focused != Some(id) {
            self.focus(id);
        }
        handled
    }

    fn has_focus(&self) -> Option<BrowserId> {
        self.focused
    }

    fn blur(&mut self) {
        if let Some(id) = self.focused {
            self.set_focus(id, false);
        }
    }

    fn cursor(&self, id: BrowserId) -> Option<HCURSOR> {
        let live = self.browsers.get(&id)?.live.as_ref()?;
        let mut cursor = HCURSOR::default();
        unsafe { live.composition.Cursor(&mut cursor) }.ok()?;
        (!cursor.is_invalid()).then_some(cursor)
    }

    fn poll(&mut self) {
        WebView2Host::poll(self);
    }

    fn take_reserved_keys(&mut self) -> Vec<(HWND, VIRTUAL_KEY)> {
        std::mem::take(&mut self.reserved)
    }

    fn shutdown(&mut self) {
        let ids: Vec<_> = self.browsers.keys().copied().collect();
        for id in ids {
            self.teardown(id);
        }
        self.notes.borrow_mut().clear();
        self.env = Environment::Idle;
        self.stacks.clear();
    }

    fn is_initialized(&self) -> bool {
        WebView2Host::is_initialized(self)
    }
}

fn register(
    webview: &ICoreWebView2,
    controller: &ICoreWebView2Controller,
    weak: &Weak<Shared>,
) -> Result<Tokens> {
    let mut t = Tokens::default();
    let shared = weak.clone();
    let with = move |f: &mut dyn FnMut(&Shared)| {
        if let Some(s) = shared.upgrade() {
            f(&s);
        }
    };
    let source = |webview: &ICoreWebView2| read_string(|s| unsafe { webview.Source(s) });
    unsafe {
        let w = with.clone();
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let url = match &args {
                    Some(a) => read_string(|u| a.Uri(u))?,
                    None => String::new(),
                };
                w(&mut |s| {
                    s.doc_gen.set(s.doc_gen.get() + 1);
                    s.emit(BrowserEventKind::NavigationStarting { url: url.clone() });
                });
                Ok(())
            })),
            &mut t.navigation_starting,
        )?;
        let w = with.clone();
        webview.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |webview, args| {
                let url = webview
                    .as_ref()
                    .map(source)
                    .transpose()?
                    .unwrap_or_default();
                let (mut success, mut status) = (false, None);
                if let Some(a) = &args {
                    let mut ok = Default::default();
                    a.IsSuccess(&mut ok)?;
                    success = ok.as_bool();
                    if let Ok(a2) = a.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                        let mut code = 0;
                        if a2.HttpStatusCode(&mut code).is_ok() && code != 0 {
                            status = Some(code);
                        }
                    }
                }
                let mut back = windows_core::BOOL::default();
                let mut forward = windows_core::BOOL::default();
                let has_history = if let Some(wv) = &webview {
                    let _ = wv.CanGoBack(&mut back);
                    let _ = wv.CanGoForward(&mut forward);
                    true
                } else {
                    false
                };
                w(&mut |s| {
                    *s.last_url.borrow_mut() = url.clone();
                    s.emit(BrowserEventKind::NavigationCompleted {
                        url: url.clone(),
                        success,
                        status_code: status,
                    });
                    if has_history {
                        s.emit(BrowserEventKind::HistoryChanged {
                            can_go_back: back.as_bool(),
                            can_go_forward: forward.as_bool(),
                        });
                    }
                });
                Ok(())
            })),
            &mut t.navigation_completed,
        )?;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |webview, args| {
                let Some(a) = args else {
                    return Ok(());
                };
                let uri = read_string(|u| a.Uri(u))?;
                let lower = uri.to_ascii_lowercase();
                if lower.starts_with("http://") || lower.starts_with("https://") {
                    a.SetHandled(true)?;
                    if let Some(wv) = webview {
                        let _ = wv.Navigate(&HSTRING::from(&uri));
                    }
                }
                Ok(())
            })),
            &mut t.new_window_requested,
        )?;
        let url_changed = {
            let with = with.clone();
            move |webview: Option<ICoreWebView2>| -> Result<()> {
                let Some(webview) = webview else {
                    return Ok(());
                };
                let url = source(&webview)?;
                with(&mut |s| {
                    if *s.last_url.borrow() != url {
                        *s.last_url.borrow_mut() = url.clone();
                        s.emit(BrowserEventKind::UrlChanged { url: url.clone() });
                    }
                });
                Ok(())
            }
        };
        let changed = url_changed.clone();
        webview.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |webview, _| changed(webview))),
            &mut t.source_changed,
        )?;
        let w = with.clone();
        webview.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |webview, _| {
                if let Some(wv) = &webview {
                    let mut back = windows_core::BOOL::default();
                    let mut forward = windows_core::BOOL::default();
                    let _ = wv.CanGoBack(&mut back);
                    let _ = wv.CanGoForward(&mut forward);
                    w(&mut |s| {
                        s.emit(BrowserEventKind::HistoryChanged {
                            can_go_back: back.as_bool(),
                            can_go_forward: forward.as_bool(),
                        });
                    });
                }
                url_changed(webview)
            })),
            &mut t.history_changed,
        )?;
        let w = with.clone();
        webview.add_DocumentTitleChanged(
            &DocumentTitleChangedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                let title = read_string(|t| webview.DocumentTitle(t))?;
                w(&mut |s| {
                    let hwnd = s.standalone.get();
                    if !hwnd.is_invalid() {
                        let _ = SetWindowTextW(hwnd, &HSTRING::from(&title));
                    }
                    s.emit(BrowserEventKind::TitleChanged {
                        title: title.clone(),
                    });
                });
                Ok(())
            })),
            &mut t.title_changed,
        )?;
        let w = with.clone();
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(a) = args else {
                    return Ok(());
                };
                let origin = read_string(|o| a.Source(o))?;
                let payload = read_string(|p| a.WebMessageAsJson(p))
                    .or_else(|_| read_string(|p| a.TryGetWebMessageAsString(p)))?;
                w(&mut |s| {
                    s.emit(BrowserEventKind::WebMessage {
                        origin: origin.clone(),
                        doc_gen: s.doc_gen.get(),
                        payload: payload.clone(),
                    });
                });
                Ok(())
            })),
            &mut t.web_message,
        )?;
        for (focused, token) in [(true, &mut t.got_focus), (false, &mut t.lost_focus)] {
            let w = with.clone();
            let handler = FocusChangedEventHandler::create(Box::new(move |_, _| {
                w(&mut |s| s.note(Note::Focus(s.id, focused)));
                Ok(())
            }));
            if focused {
                controller.add_GotFocus(&handler, token)?;
            } else {
                controller.add_LostFocus(&handler, token)?;
            }
        }
        let w = with.clone();
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(a) = args else {
                    return Ok(());
                };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                a.KeyEventKind(&mut kind)?;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                {
                    return Ok(());
                }
                let mut vk = 0;
                a.VirtualKey(&mut vk)?;
                let vk = VIRTUAL_KEY(vk as u16);
                let mods = input::modifiers();
                if input::is_browser_close(vk, mods) {
                    // Target the current standalone window. WM_CLOSE ignores retired HWNDs.
                    let mut hwnd = HWND::default();
                    w(&mut |s| hwnd = s.standalone.get());
                    if !hwnd.is_invalid() {
                        a.SetHandled(true)?;
                        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0))?;
                    }
                } else if input::is_host_reserved_shortcut(vk, mods)
                    || input::is_browser_focus_escape(vk, mods)
                {
                    a.SetHandled(true)?;
                    w(&mut |s| s.note(Note::Reserved(s.id, vk)));
                }
                Ok(())
            })),
            &mut t.accelerator,
        )?;
    }
    Ok(t)
}

fn virtual_keys() -> COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS {
    let down = |vk: VIRTUAL_KEY| unsafe { GetKeyState(vk.0 as i32) < 0 };
    let mut bits = 0;
    for (vk, bit) in [
        (
            VK_LBUTTON,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_LEFT_BUTTON,
        ),
        (
            VK_RBUTTON,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_RIGHT_BUTTON,
        ),
        (VK_SHIFT, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_SHIFT),
        (VK_CONTROL, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_CONTROL),
        (
            VK_MBUTTON,
            COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_MIDDLE_BUTTON,
        ),
        (VK_XBUTTON1, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON1),
        (VK_XBUTTON2, COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_X_BUTTON2),
    ] {
        if down(vk) {
            bits |= bit.0;
        }
    }
    COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS(bits)
}

fn wheel_data(delta: f32) -> u32 {
    (delta * WHEEL_DELTA as f32).round() as i32 as u32
}

/// Maps a normalized mouse event to `SendMouseInput` kind and mouse data.
fn mouse_event(mouse: &MouseEvent) -> Option<(COREWEBVIEW2_MOUSE_EVENT_KIND, u32)> {
    use MouseAction::*;
    use MouseButton::*;
    let x = |b: MouseButton| if b == X1 { 1 } else { 2 };
    Some(match (mouse.action, mouse.button) {
        (Press, Left) => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN, 0),
        (Press, Middle) => (COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOWN, 0),
        (Press, Right) => (COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN, 0),
        (Press, b) => (COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN, x(b)),
        (Release, Left) => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP, 0),
        (Release, Middle) => (COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_UP, 0),
        (Release, Right) => (COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_UP, 0),
        (Release, b) => (COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP, x(b)),
        (Move | Drag, _) => (COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, 0),
        (WheelVertical(d), _) => (COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, wheel_data(d)),
        (WheelHorizontal(d), _) => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL,
            wheel_data(d),
        ),
    })
}
fn double_click(kind: COREWEBVIEW2_MOUSE_EVENT_KIND) -> COREWEBVIEW2_MOUSE_EVENT_KIND {
    match kind {
        COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN => {
            COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOUBLE_CLICK
        }
        COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOWN => {
            COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOUBLE_CLICK
        }
        COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN => {
            COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOUBLE_CLICK
        }
        COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN => {
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOUBLE_CLICK
        }
        other => other,
    }
}

/// Maps a raw window mouse message (standalone windows) to WebView2 input.
fn window_mouse(msg: u32, w: WPARAM) -> Option<(COREWEBVIEW2_MOUSE_EVENT_KIND, u32)> {
    let high = (w.0 >> 16) as u16;
    Some(match msg {
        WM_MOUSEMOVE => (COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, 0),
        WM_LBUTTONDOWN => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN, 0),
        WM_LBUTTONUP => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_UP, 0),
        WM_LBUTTONDBLCLK => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOUBLE_CLICK, 0),
        WM_MBUTTONDOWN => (COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOWN, 0),
        WM_MBUTTONUP => (COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_UP, 0),
        WM_MBUTTONDBLCLK => (COREWEBVIEW2_MOUSE_EVENT_KIND_MIDDLE_BUTTON_DOUBLE_CLICK, 0),
        WM_RBUTTONDOWN => (COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN, 0),
        WM_RBUTTONUP => (COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_UP, 0),
        WM_RBUTTONDBLCLK => (COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOUBLE_CLICK, 0),
        WM_XBUTTONDOWN => (COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN, high.into()),
        WM_XBUTTONUP => (COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP, high.into()),
        WM_XBUTTONDBLCLK => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOUBLE_CLICK,
            high.into(),
        ),
        WM_MOUSEWHEEL => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL,
            high as i16 as i32 as u32,
        ),
        WM_MOUSEHWHEEL => (
            COREWEBVIEW2_MOUSE_EVENT_KIND_HORIZONTAL_WHEEL,
            high as i16 as i32 as u32,
        ),
        WM_MOUSELEAVE => (COREWEBVIEW2_MOUSE_EVENT_KIND_LEAVE, 0),
        _ => return None,
    })
}

/// Forwards a touch or pen `WM_POINTER*` message. Locations are translated
/// so the WebView's bounds origin (`origin`, screen pixels) becomes (0, 0);
/// HIMETRIC values stay in device space and the display rectangle moves with
/// the pixels, keeping the device-to-pixel mapping consistent.
fn send_pointer(shared: &Shared, msg: u32, w: WPARAM, origin: POINT) -> bool {
    let kind = match msg {
        WM_POINTERDOWN => COREWEBVIEW2_POINTER_EVENT_KIND_DOWN,
        WM_POINTERUP => COREWEBVIEW2_POINTER_EVENT_KIND_UP,
        WM_POINTERUPDATE => COREWEBVIEW2_POINTER_EVENT_KIND_UPDATE,
        WM_POINTERENTER => COREWEBVIEW2_POINTER_EVENT_KIND_ENTER,
        WM_POINTERLEAVE => COREWEBVIEW2_POINTER_EVENT_KIND_LEAVE,
        WM_POINTERACTIVATE => COREWEBVIEW2_POINTER_EVENT_KIND_ACTIVATE,
        _ => return false,
    };
    let (Some(composition), Some(env)) = (shared.composition(), shared.env.borrow().clone()) else {
        return false;
    };
    let pointer_id = (w.0 & 0xffff) as u32;
    let shift = |p: POINT| POINT {
        x: p.x - origin.x,
        y: p.y - origin.y,
    };
    let shift_rect = |r: RECT| RECT {
        left: r.left - origin.x,
        top: r.top - origin.y,
        right: r.right - origin.x,
        bottom: r.bottom - origin.y,
    };
    let send = || -> Result<()> {
        unsafe {
            let mut ty = POINTER_INPUT_TYPE::default();
            GetPointerType(pointer_id, &mut ty)?;
            let pi = env.CreateCoreWebView2PointerInfo()?;
            let info = if ty == PT_TOUCH {
                let mut t = POINTER_TOUCH_INFO::default();
                GetPointerTouchInfo(pointer_id, &mut t)?;
                pi.SetTouchFlags(t.touchFlags)?;
                pi.SetTouchMask(t.touchMask)?;
                pi.SetTouchContact(shift_rect(t.rcContact))?;
                pi.SetTouchContactRaw(shift_rect(t.rcContactRaw))?;
                pi.SetTouchOrientation(t.orientation)?;
                pi.SetTouchPressure(t.pressure)?;
                t.pointerInfo
            } else if ty == PT_PEN {
                let mut p = POINTER_PEN_INFO::default();
                GetPointerPenInfo(pointer_id, &mut p)?;
                pi.SetPenFlags(p.penFlags)?;
                pi.SetPenMask(p.penMask)?;
                pi.SetPenPressure(p.pressure)?;
                pi.SetPenRotation(p.rotation)?;
                pi.SetPenTiltX(p.tiltX)?;
                pi.SetPenTiltY(p.tiltY)?;
                p.pointerInfo
            } else {
                return Err(E_NOTIMPL.into());
            };
            let (mut device, mut display) = (RECT::default(), RECT::default());
            GetPointerDeviceRects(info.sourceDevice, &mut device, &mut display)?;
            pi.SetPointerKind(ty.0 as u32)?;
            pi.SetPointerId(info.pointerId)?;
            pi.SetFrameId(info.frameId)?;
            pi.SetPointerFlags(info.pointerFlags.0 as u32)?;
            pi.SetPointerDeviceRect(device)?;
            pi.SetDisplayRect(shift_rect(display))?;
            pi.SetPixelLocation(shift(info.ptPixelLocation))?;
            pi.SetHimetricLocation(info.ptHimetricLocation)?;
            pi.SetPixelLocationRaw(shift(info.ptPixelLocationRaw))?;
            pi.SetHimetricLocationRaw(info.ptHimetricLocationRaw)?;
            pi.SetTime(info.dwTime)?;
            pi.SetHistoryCount(info.historyCount)?;
            pi.SetInputData(info.InputData)?;
            pi.SetKeyStates(info.dwKeyStates)?;
            pi.SetPerformanceCount(info.PerformanceCount)?;
            pi.SetButtonChangeKind(info.ButtonChangeType.0)?;
            composition.SendPointerInput(kind, &pi)
        }
    };
    match send() {
        Ok(()) => true,
        Err(e) => {
            if e.code() != E_NOTIMPL {
                log::debug!("SendPointerInput failed: {}", message(&e));
            }
            false
        }
    }
}

fn register_class() -> Result<()> {
    thread_local! {
        static REGISTERED: Cell<bool> = const { Cell::new(false) };
    }
    if REGISTERED.get() {
        return Ok(());
    }
    unsafe {
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(standalone_proc),
            hInstance: GetModuleHandleW(None)?.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let error = Error::from_thread();
            if error.code() != ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(error);
            }
        }
    }
    REGISTERED.set(true);
    Ok(())
}

fn create_standalone(
    shared: &Rc<Shared>,
    title: &str,
    dcomp: &IDCompositionDevice,
) -> Result<(HWND, IDCompositionTarget)> {
    register_class()?;
    unsafe {
        let scale = GetDpiForSystem() as f32 / 96.;
        let hwnd = CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            CLASS,
            &HSTRING::from(title),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (1024. * scale) as i32,
            (768. * scale) as i32,
            None,
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        // Adopted by the window and released in WM_NCDESTROY.
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(shared.clone()) as isize);
        let target = match dcomp.CreateTargetForHwnd(hwnd, true) {
            Ok(t) => t,
            Err(e) => {
                let _ = DestroyWindow(hwnd);
                return Err(e);
            }
        };
        shared.standalone.set(hwnd);
        Ok((hwnd, target))
    }
}

unsafe extern "system" fn standalone_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared;
        if msg == WM_NCDESTROY {
            if !ptr.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Rc::from_raw(ptr));
            }
            return DefWindowProcW(hwnd, msg, w, l);
        }
        let Some(shared) = ptr.as_ref() else {
            return DefWindowProcW(hwnd, msg, w, l);
        };
        // Messages after a reparent belong to nobody: the window is retired.
        let owned = shared.standalone.get() == hwnd;
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let _ = ValidateRect(Some(hwnd), None);
                LRESULT(0)
            }
            WM_CLOSE => {
                if owned {
                    shared.note(Note::CloseRequested(shared.id));
                }
                LRESULT(0)
            }
            // The host has keyboard focus while the controller is starting.
            WM_KEYDOWN
                if owned
                    && input::is_browser_close(VIRTUAL_KEY(w.0 as u16), input::modifiers()) =>
            {
                shared.note(Note::CloseRequested(shared.id));
                LRESULT(0)
            }
            WM_SIZE => {
                if owned && let Some(c) = shared.controller() {
                    let r = client_rect(hwnd);
                    if r.right > 0 && r.bottom > 0 {
                        let _ = c.SetBounds(r);
                    }
                }
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = *(l.0 as *const RECT);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                LRESULT(0)
            }
            WM_SETFOCUS => {
                if owned && let Some(c) = shared.controller() {
                    let _ = c.MoveFocus(COREWEBVIEW2_MOVE_FOCUS_REASON_PROGRAMMATIC);
                }
                LRESULT(0)
            }
            WM_SETCURSOR if (l.0 & 0xffff) as u32 == HTCLIENT => {
                let mut cursor = HCURSOR::default();
                if let Some(c) = shared.composition()
                    && c.Cursor(&mut cursor).is_ok()
                    && !cursor.is_invalid()
                {
                    SetCursor(Some(cursor));
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, w, l)
            }
            WM_POINTERDOWN | WM_POINTERUP | WM_POINTERUPDATE | WM_POINTERENTER
            | WM_POINTERLEAVE | WM_POINTERACTIVATE => {
                let mut origin = POINT::default();
                let _ = ClientToScreen(hwnd, &mut origin);
                if owned && send_pointer(shared, msg, w, origin) {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, w, l)
                }
            }
            _ => {
                if let Some((kind, data)) = window_mouse(msg, w)
                    && owned
                    && let Some(c) = shared.composition()
                {
                    let mut p =
                        input::point(hwnd, l, matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL));
                    match msg {
                        WM_LBUTTONDOWN | WM_MBUTTONDOWN | WM_RBUTTONDOWN | WM_XBUTTONDOWN => {
                            let _ = SetCapture(hwnd);
                        }
                        WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP | WM_XBUTTONUP => {
                            let _ = ReleaseCapture();
                        }
                        WM_MOUSEMOVE if !shared.tracking_leave.get() => {
                            let mut track = TRACKMOUSEEVENT {
                                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                                dwFlags: TME_LEAVE,
                                hwndTrack: hwnd,
                                dwHoverTime: 0,
                            };
                            shared
                                .tracking_leave
                                .set(TrackMouseEvent(&mut track).is_ok());
                        }
                        WM_MOUSELEAVE => {
                            shared.tracking_leave.set(false);
                            p = POINT::default();
                        }
                        _ => {}
                    }
                    let keys = COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS((w.0 & 0xffff) as i32);
                    let keys = if msg == WM_MOUSELEAVE {
                        COREWEBVIEW2_MOUSE_EVENT_VIRTUAL_KEYS_NONE
                    } else {
                        keys
                    };
                    let _ = c.SendMouseInput(kind, keys, data, p);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, w, l)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_stay_behind_floats_and_align_with_hit_test() {
        // Simulate the stack with the same insertion rule the host uses.
        let mut stack: Vec<(u64, bool)> = Vec::new();
        for (id, float) in [(1, false), (2, true), (3, false), (4, true), (5, false)] {
            let (index, reference) = insertion(&stack, |e| e.1, float);
            match reference {
                Some((at, above)) => {
                    assert_eq!(index, if above { at + 1 } else { at });
                }
                None => assert!(stack.is_empty()),
            }
            stack.insert(index, (id, float));
        }
        let order: Vec<_> = stack.iter().map(|e| e.0).collect();
        assert_eq!(order, [1, 3, 5, 2, 4]);
        let first_float = stack.iter().position(|e| e.1).unwrap();
        assert!(stack[..first_float].iter().all(|e| !e.1));
        assert!(stack[first_float..].iter().all(|e| e.1));
    }

    #[test]
    fn mouse_mapping() {
        let ev = |action, button| MouseEvent {
            x: 0.,
            y: 0.,
            action,
            button,
            mods: Modifiers::default(),
        };
        assert_eq!(
            mouse_event(&ev(MouseAction::Press, MouseButton::Left)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_LEFT_BUTTON_DOWN, 0))
        );
        assert_eq!(
            mouse_event(&ev(MouseAction::Release, MouseButton::X2)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_UP, 2))
        );
        assert_eq!(
            mouse_event(&ev(MouseAction::Drag, MouseButton::Right)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_MOVE, 0))
        );
        assert_eq!(
            mouse_event(&ev(MouseAction::WheelVertical(-1.), MouseButton::Left)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, (-120i32) as u32))
        );
        assert_eq!(
            double_click(COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOWN),
            COREWEBVIEW2_MOUSE_EVENT_KIND_RIGHT_BUTTON_DOUBLE_CLICK
        );
        assert_eq!(
            window_mouse(WM_XBUTTONDOWN, WPARAM(2 << 16)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_X_BUTTON_DOWN, 2))
        );
        assert_eq!(
            window_mouse(WM_MOUSEWHEEL, WPARAM((120u16 as usize) << 16)),
            Some((COREWEBVIEW2_MOUSE_EVENT_KIND_WHEEL, 120))
        );
    }

    #[test]
    fn bounds_are_scaled_to_physical_pixels() {
        let r = RectF {
            x: 10.,
            y: 20.,
            width: 100.,
            height: 50.,
        };
        assert_eq!(
            physical(r, (1.5, 1.5)),
            RECT {
                left: 15,
                top: 30,
                right: 165,
                bottom: 105
            }
        );
    }

    #[test]
    fn construction_is_inert() {
        let log: Rc<RefCell<Vec<Command>>> = Rc::default();
        let sink = log.clone();
        let mut host = WebView2Host::new(Rc::new(move |c| sink.borrow_mut().push(c)));
        assert!(!host.is_initialized());
        // Operations on unknown browsers never start WebView2.
        host.content(BrowserHostAction::Navigate {
            id: BrowserId(9),
            url: "https://example.com".into(),
        });
        host.poll();
        assert!(!host.is_initialized());
        assert!(log.borrow().is_empty());
    }
}

#[cfg(test)]
#[path = "webview_live_tests.rs"]
mod live_tests;
