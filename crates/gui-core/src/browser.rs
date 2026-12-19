//! FR-2 browser logical model and security policy.
//!
//! [`BrowserManager`] answers `vima_browser_cmd` requests synchronously on the
//! RPC thread from in-memory state only: it never waits for the UI thread or
//! issues requests back to Neovim. Work for WebView2 is returned as
//! [`BrowserHostAction`]s that the UI thread performs asynchronously.

use std::collections::{HashMap, VecDeque};

use gui_platform::{BrowserEventKind, BrowserId, BrowserMode, BrowserOpenOptions, RectF, WindowId};
use rmpv::Value;

use crate::config::BrowserConfig;
use crate::rpc::{TransportInfo, decode_nvim_ext_id};

/// Web messages larger than this are dropped instead of forwarded to Lua.
pub const MAX_WEB_MESSAGE_BYTES: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserLifecycle {
    PendingInit,
    Ready,
    Closing,
    Closed,
}

/// An operation accepted while WebView2 was still initializing. It is
/// replayed in request order, with security checks against the page state
/// at the time it runs.
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedBrowserOp {
    pub op: String,
    pub opts: Value,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AnchorLostPolicy {
    #[default]
    Detach,
    Hide,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserInstanceState {
    pub id: BrowserId,
    pub lifecycle: BrowserLifecycle,
    pub mode: BrowserMode,
    pub previous_mode: Option<BrowserMode>,
    pub anchor_lost_policy: AnchorLostPolicy,
    /// Physical pixel bounds in `window_id` for pane and float modes.
    pub bounds: Option<RectF>,
    pub window_id: WindowId,
    pub title: Option<String>,
    pub current_url: String,
    pub current_origin: Option<String>,
    pub doc_gen: u64,
    pub focused: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub zoom_factor: f64,
    pub is_local_html: bool,
    pub allow_js: bool,
    pub allow_web_message: bool,
    pub allowed_origins: Vec<String>,
    pub pending_ops: VecDeque<QueuedBrowserOp>,
    pub closed_emitted: bool,
    /// The connection generation allowed to control this browser, or 0 once
    /// a restart revoked the old connection's permissions.
    pub owner_generation: u64,
    pending_local_html: bool,
    anchor_resolved: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollTarget {
    Top,
    Bottom,
}

/// One Link Hint badge rendered on the DirectComposition Overlay Layer over an
/// embedded browser surface. Coordinates are normalized (`0.0..=1.0`) to the
/// browser's viewport so they stay aligned across zoom levels and DPI scales.
#[derive(Clone, Debug, PartialEq)]
pub struct BrowserHintBadge {
    pub u: f32,
    pub v: f32,
    pub label: String,
    pub matched: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BrowserHostAction {
    Create {
        id: BrowserId,
        options: BrowserOpenOptions,
    },
    Close {
        id: BrowserId,
    },
    Focus {
        id: BrowserId,
    },
    Blur,
    Attach {
        id: BrowserId,
        mode: BrowserMode,
        window_id: WindowId,
        bounds: Option<RectF>,
    },
    Detach {
        id: BrowserId,
    },
    Hide {
        id: BrowserId,
    },
    Navigate {
        id: BrowserId,
        url: String,
    },
    SetHtml {
        id: BrowserId,
        html: String,
        base_url: Option<String>,
    },
    Reload {
        id: BrowserId,
    },
    GoBack {
        id: BrowserId,
    },
    GoForward {
        id: BrowserId,
    },
    Scroll {
        id: BrowserId,
        dx: f32,
        dy: f32,
    },
    ScrollTo {
        id: BrowserId,
        target: ScrollTarget,
    },
    SetZoom {
        id: BrowserId,
        factor: f64,
    },
    EvalJs {
        id: BrowserId,
        eval_req_id: u64,
        doc_gen: u64,
        code: String,
    },
    PostMessage {
        id: BrowserId,
        doc_gen: u64,
        payload: String,
    },
    CollectHints {
        id: BrowserId,
        req_id: u64,
        doc_gen: u64,
    },
    SetHints {
        id: BrowserId,
        badges: Vec<BrowserHintBadge>,
    },
    ActivateHint {
        id: BrowserId,
        index: u32,
        doc_gen: u64,
    },
    UpdateBounds {
        id: BrowserId,
        bounds: RectF,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserLuaEvent {
    Host(BrowserEventKind),
    Error(String),
}

/// An event for Lua with its per-connection sequence number.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SequencedBrowserEvent {
    pub generation: u64,
    pub seq: u64,
    pub id: BrowserId,
    pub event: BrowserLuaEvent,
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(entries.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

impl SequencedBrowserEvent {
    pub fn event_name(&self) -> &'static str {
        match &self.event {
            BrowserLuaEvent::Error(_) => "error",
            BrowserLuaEvent::Host(kind) => match kind {
                BrowserEventKind::NavigationStarting { .. } => "navigation_starting",
                BrowserEventKind::NavigationCompleted { .. } => "navigation_completed",
                BrowserEventKind::UrlChanged { .. } => "url_changed",
                BrowserEventKind::TitleChanged { .. } => "title_changed",
                BrowserEventKind::WebMessage { .. } => "web_message",
                BrowserEventKind::Closed => "closed",
                BrowserEventKind::FocusChanged { .. } => "focus_changed",
                BrowserEventKind::HistoryChanged { .. } => "history_changed",
            },
        }
    }

    /// The table passed to `require('vima.browser')._on_event`. Web message
    /// data is a plain string the SDK never executes.
    pub fn to_lua_payload(&self) -> Value {
        let mut entries = vec![
            ("generation", self.generation.into()),
            ("seq", self.seq.into()),
            ("browser_id", self.id.0.into()),
            ("event", self.event_name().into()),
        ];
        match &self.event {
            BrowserLuaEvent::Error(reason) => entries.push(("error", reason.as_str().into())),
            BrowserLuaEvent::Host(kind) => match kind {
                BrowserEventKind::NavigationStarting { url }
                | BrowserEventKind::UrlChanged { url } => {
                    entries.push(("url", url.as_str().into()))
                }
                BrowserEventKind::NavigationCompleted {
                    url,
                    success,
                    status_code,
                } => {
                    entries.push(("url", url.as_str().into()));
                    entries.push(("success", (*success).into()));
                    if let Some(code) = status_code {
                        entries.push(("status_code", (*code).into()));
                    }
                }
                BrowserEventKind::TitleChanged { title } => {
                    entries.push(("title", title.as_str().into()))
                }
                BrowserEventKind::WebMessage {
                    origin, payload, ..
                } => {
                    entries.push(("origin", origin.as_str().into()));
                    entries.push(("data", payload.as_str().into()));
                }
                BrowserEventKind::Closed => {}
                BrowserEventKind::FocusChanged { focused } => {
                    entries.push(("focused", (*focused).into()))
                }
                BrowserEventKind::HistoryChanged {
                    can_go_back,
                    can_go_forward,
                } => {
                    entries.push(("can_go_back", (*can_go_back).into()));
                    entries.push(("can_go_forward", (*can_go_forward).into()));
                }
            },
        }
        map(entries)
    }
}

/// The table passed to `require('vima.browser')._on_eval_result`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvalResultForLua {
    pub generation: u64,
    pub browser_id: BrowserId,
    pub eval_req_id: u64,
    pub ok: bool,
    pub result: Option<String>,
    pub error: Option<String>,
}

impl EvalResultForLua {
    pub fn to_lua_payload(&self) -> Value {
        let mut entries = vec![
            ("generation", self.generation.into()),
            ("browser_id", self.browser_id.0.into()),
            ("eval_req_id", self.eval_req_id.into()),
            ("ok", self.ok.into()),
        ];
        if let Some(result) = &self.result {
            entries.push(("result", result.as_str().into()));
        }
        if let Some(error) = &self.error {
            entries.push(("error", error.as_str().into()));
        }
        map(entries)
    }
}

/// The table passed to `require('vima.browser')._on_hints_collected`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HintsCollectedForLua {
    pub generation: u64,
    pub browser_id: BrowserId,
    pub req_id: u64,
    pub ok: bool,
    pub items_json: Option<String>,
    pub error: Option<String>,
}

impl HintsCollectedForLua {
    pub fn to_lua_payload(&self) -> Value {
        let mut entries = vec![
            ("generation", self.generation.into()),
            ("browser_id", self.browser_id.0.into()),
            ("req_id", self.req_id.into()),
            ("ok", self.ok.into()),
        ];
        if let Some(items_json) = &self.items_json {
            entries.push(("items_json", items_json.as_str().into()));
        }
        if let Some(error) = &self.error {
            entries.push(("error", error.as_str().into()));
        }
        map(entries)
    }
}

/// Strict `scheme://host[:port]` origin of an HTTP(S) URL. Opaque documents
/// (`about:blank`, `data:`, `file:`, `blob:`) have no trusted web origin.
pub fn extract_origin(url: &str) -> Option<String> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let (host, port) = if let Some(v6) = host_port.strip_prefix('[') {
        let (addr, after) = v6.split_once(']')?;
        if addr.is_empty()
            || !addr
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return None;
        }
        let port = match after {
            "" => None,
            p => Some(p.strip_prefix(':')?),
        };
        (format!("[{}]", addr.to_ascii_lowercase()), port)
    } else {
        let (host, port) = match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        };
        if host.is_empty()
            || host.starts_with(['.', '-'])
            || !host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        {
            return None;
        }
        (host.to_ascii_lowercase(), port)
    };
    let port = match port {
        None => None,
        Some(p) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok()?)
        }
        Some(_) => return None,
    };
    Some(match port {
        Some(p) if p != default_port => format!("{scheme}://{host}:{p}"),
        _ => format!("{scheme}://{host}"),
    })
}

/// URLs a plugin may navigate to. Script URLs are never accepted.
fn is_navigable_url(url: &str) -> bool {
    extract_origin(url).is_some()
        || url == "about:blank"
        || url
            .get(..8)
            .is_some_and(|s| s.eq_ignore_ascii_case("file:///"))
}

fn origin_trusted(origin: &str, instance: &BrowserInstanceState, config: &BrowserConfig) -> bool {
    instance
        .allowed_origins
        .iter()
        .chain(&config.allowed_script_origins)
        .any(|allowed| extract_origin(allowed).as_deref() == Some(origin))
}

/// External pages may not run plugin JavaScript unless the instance opted in
/// and the current document's origin is explicitly allowed. Content loaded
/// with `set_html` is the plugin's own document, but its `base_url` never
/// counts as an origin.
pub fn is_js_allowed(instance: &BrowserInstanceState, config: &BrowserConfig) -> bool {
    if !instance.allow_js {
        return false;
    }
    if instance.is_local_html {
        return true;
    }
    instance
        .current_origin
        .as_deref()
        .is_some_and(|origin| origin_trusted(origin, instance, config))
}

/// Validates a web message (either direction) against the document
/// generation, the instance permission and the sender's origin.
pub fn is_web_message_allowed(
    instance: &BrowserInstanceState,
    origin: &str,
    doc_gen: u64,
    config: &BrowserConfig,
) -> bool {
    if doc_gen != instance.doc_gen || !instance.allow_web_message {
        return false;
    }
    let claimed = extract_origin(origin);
    if instance.is_local_html {
        // The plugin's own opaque document. A web origin here would be a
        // frame or a navigation, which base_url must not vouch for.
        return claimed.is_none();
    }
    match (claimed, instance.current_origin.as_deref()) {
        (Some(claimed), Some(current)) => {
            claimed == current && origin_trusted(current, instance, config)
        }
        _ => false,
    }
}

fn ok_response(id: Option<BrowserId>) -> Value {
    let mut entries = vec![("ok", true.into())];
    if let Some(id) = id {
        entries.push(("id", id.0.into()));
    }
    map(entries)
}

fn error_response(reason: &str) -> Value {
    map(vec![("ok", false.into()), ("error", reason.into())])
}

fn opt_str(opts: &Value, key: &str) -> Result<Option<String>, String> {
    match &opts[key] {
        Value::Nil => Ok(None),
        v => v
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| format!("{key} must be a string")),
    }
}

fn opt_bool(opts: &Value, key: &str) -> Result<bool, String> {
    match &opts[key] {
        Value::Nil => Ok(false),
        Value::Boolean(b) => Ok(*b),
        _ => Err(format!("{key} must be a boolean")),
    }
}

fn number(v: &Value) -> Option<f32> {
    v.as_f64()
        .or_else(|| v.as_i64().map(|i| i as f64))
        .map(|f| f as f32)
        .filter(|f| f.is_finite())
}

const MAX_HINT_BADGES: usize = 512;

fn parse_hint_badges(v: &Value) -> Result<Vec<BrowserHintBadge>, String> {
    match v {
        Value::Nil => Ok(Vec::new()),
        Value::Map(entries) if entries.is_empty() => Ok(Vec::new()),
        Value::Array(items) => {
            if items.len() > MAX_HINT_BADGES {
                return Err(format!("too many hint badges (max {MAX_HINT_BADGES})"));
            }
            let mut badges = Vec::with_capacity(items.len());
            for item in items {
                let u = number(&item["u"])
                    .ok_or("badge.u must be a finite number")?
                    .clamp(0.0, 1.0);
                let v = number(&item["v"])
                    .ok_or("badge.v must be a finite number")?
                    .clamp(0.0, 1.0);
                let label = item["label"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 16)
                    .ok_or("badge.label must be a non-empty string")?
                    .to_owned();
                let matched = item["matched"].as_u64().unwrap_or(0) as usize;
                badges.push(BrowserHintBadge {
                    u,
                    v,
                    label,
                    matched,
                });
            }
            Ok(badges)
        }
        _ => Err("badges must be an array".into()),
    }
}

/// Bounds from Lua are in grid cells: `{ row, col, width, height }` (or
/// `x`/`y` for `col`/`row`).
fn parse_cell_rect(v: &Value) -> Result<Option<RectF>, String> {
    if v.is_nil() {
        return Ok(None);
    }
    let field = |a: &str, b: &str| number(&v[a]).or_else(|| number(&v[b]));
    let (Some(x), Some(y), Some(width), Some(height)) = (
        field("col", "x"),
        field("row", "y"),
        field("width", "width"),
        field("height", "height"),
    ) else {
        return Err("bounds must have row, col, width and height".into());
    };
    if width <= 0.0 || height <= 0.0 {
        return Err("bounds must have a positive size".into());
    }
    Ok(Some(RectF {
        x,
        y,
        width,
        height,
    }))
}

fn parse_mode(opts: &Value, default_window: bool) -> Result<BrowserMode, String> {
    let mode = opts["mode"].as_str();
    let winid = decode_nvim_ext_id(&opts["winid"]);
    let grid_id = opts["grid_id"].as_u64();
    match mode {
        None if default_window => Ok(BrowserMode::Window),
        Some("window") => Ok(BrowserMode::Window),
        Some("pane") => {
            if winid.is_none() && grid_id.is_none() {
                return Err("pane mode requires winid or grid_id".into());
            }
            Ok(BrowserMode::Pane {
                grid_id: grid_id.unwrap_or(0),
                winid: winid.unwrap_or(0),
            })
        }
        Some("float") => Ok(BrowserMode::Float {
            anchor_grid: grid_id.unwrap_or(1),
            rect: parse_cell_rect(&opts["bounds"])?.ok_or("float mode requires bounds")?,
        }),
        Some("hidden") => Ok(BrowserMode::Hidden),
        None => Err("mode is required".into()),
        Some(other) => Err(format!("unknown browser mode '{other}'")),
    }
}

fn parse_anchor_lost_policy(opts: &Value) -> Result<Option<AnchorLostPolicy>, String> {
    match &opts["on_anchor_lost"] {
        Value::Nil => Ok(None),
        v => match v.as_str() {
            Some("detach") => Ok(Some(AnchorLostPolicy::Detach)),
            Some("hide") => Ok(Some(AnchorLostPolicy::Hide)),
            Some(other) => Err(format!("unknown on_anchor_lost policy '{other}'")),
            None => Err("on_anchor_lost must be a string".into()),
        },
    }
}

fn parse_origins(v: &Value) -> Result<Vec<String>, String> {
    match v {
        Value::Nil => Ok(Vec::new()),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .and_then(extract_origin)
                    .ok_or_else(|| format!("invalid allowed origin {item}"))
            })
            .collect(),
        _ => Err("allowed_origins must be a list".into()),
    }
}

#[derive(Debug)]
pub struct BrowserManager {
    config: BrowserConfig,
    instances: HashMap<BrowserId, BrowserInstanceState>,
    next_id: u64,
    active_generation: u64,
    authorized: bool,
    seq: u64,
}

impl BrowserManager {
    pub fn new(config: BrowserConfig, generation: u64, authorized: bool) -> Self {
        Self {
            config,
            instances: HashMap::new(),
            next_id: 1,
            active_generation: generation,
            authorized,
            seq: 0,
        }
    }

    /// Local connections follow `allow_local`. Remote connections (WSL, SSH,
    /// sockets) need an explicit entry in `allowed_remote_targets`; without
    /// one the browser API is disabled while editing continues.
    pub fn is_connection_authorized(transport: &TransportInfo, config: &BrowserConfig) -> bool {
        if transport.is_local {
            config.allow_local
        } else {
            config
                .allowed_remote_targets
                .iter()
                .any(|t| t == &transport.target_id)
        }
    }

    pub fn is_authorized(&self) -> bool {
        self.authorized
    }

    pub fn active_generation(&self) -> u64 {
        self.active_generation
    }

    pub fn config(&self) -> &BrowserConfig {
        &self.config
    }

    pub fn instance(&self, id: BrowserId) -> Option<&BrowserInstanceState> {
        self.instances.get(&id)
    }

    pub fn instances(&self) -> impl Iterator<Item = &BrowserInstanceState> {
        self.instances.values()
    }

    fn next_event(&mut self, id: BrowserId, event: BrowserLuaEvent) -> SequencedBrowserEvent {
        self.seq += 1;
        SequencedBrowserEvent {
            generation: self.active_generation,
            seq: self.seq,
            id,
            event,
        }
    }

    fn is_linked(&self, id: BrowserId) -> bool {
        self.instances.get(&id).is_some_and(|i| {
            i.owner_generation == self.active_generation && i.owner_generation != 0
        })
    }

    /// Answer one `vima_browser_cmd` request from in-memory state.
    pub fn handle_lua_command(
        &mut self,
        generation: u64,
        op: &str,
        id: Option<BrowserId>,
        opts: &Value,
    ) -> (Value, Vec<BrowserHostAction>) {
        match self.handle(generation, op, id, opts) {
            Ok((response, actions)) => (response, actions),
            Err(reason) => (error_response(&reason), Vec::new()),
        }
    }

    fn handle(
        &mut self,
        generation: u64,
        op: &str,
        id: Option<BrowserId>,
        opts: &Value,
    ) -> Result<(Value, Vec<BrowserHostAction>), String> {
        if !self.authorized {
            return Err("browser API is disabled for this connection".into());
        }
        if generation != self.active_generation {
            return Err("stale connection generation".into());
        }
        let opts = if opts.is_nil() {
            &Value::Map(Vec::new())
        } else {
            opts
        };
        if op == "open" {
            return self.open(opts);
        }
        if op == "blur" {
            for instance in self.instances.values_mut() {
                instance.focused = false;
            }
            return Ok((ok_response(None), vec![BrowserHostAction::Blur]));
        }
        let id = id.ok_or("browser id is required")?;
        let instance = self.instances.get(&id).ok_or("unknown browser id")?;
        if instance.lifecycle == BrowserLifecycle::Closed {
            return Err("browser is closed".into());
        }
        if !self.is_linked(id) {
            return Err("browser belongs to a previous session".into());
        }
        if instance.lifecycle == BrowserLifecycle::Closing && op != "close" {
            return Err("browser is closing".into());
        }
        Self::validate(op, opts)?;
        let instance = self.instances.get_mut(&id).expect("checked above");
        if instance.lifecycle == BrowserLifecycle::PendingInit {
            instance.pending_ops.push_back(QueuedBrowserOp {
                op: op.into(),
                opts: opts.clone(),
            });
            return Ok((ok_response(None), Vec::new()));
        }
        let actions = Self::apply_op(instance, &self.config, op, opts)?;
        Ok((ok_response(None), actions))
    }

    fn open(&mut self, opts: &Value) -> Result<(Value, Vec<BrowserHostAction>), String> {
        let url = opt_str(opts, "url")?;
        let html = opt_str(opts, "html")?;
        let base_url = opt_str(opts, "base_url")?;
        if let Some(url) = &url
            && !is_navigable_url(url)
        {
            return Err(format!("refusing to open URL '{url}'"));
        }
        let mode = parse_mode(opts, true)?;
        let anchor_lost_policy = parse_anchor_lost_policy(opts)?.unwrap_or_default();
        let options = BrowserOpenOptions {
            url: if html.is_some() { None } else { url.clone() },
            html: html.clone(),
            base_url: if html.is_some() { base_url } else { None },
            mode,
            bounds: parse_cell_rect(&opts["bounds"])?,
            title: opt_str(opts, "title")?,
            allow_js: opt_bool(opts, "allow_js")?,
            allow_web_message: opt_bool(opts, "allow_web_message")?,
            allowed_origins: parse_origins(&opts["allowed_origins"])?,
        };
        let id = BrowserId(self.next_id);
        self.next_id += 1;
        self.instances.insert(
            id,
            BrowserInstanceState {
                id,
                lifecycle: BrowserLifecycle::PendingInit,
                mode,
                previous_mode: None,
                anchor_lost_policy,
                bounds: None,
                window_id: WindowId::MAIN,
                title: options.title.clone(),
                current_url: String::new(),
                current_origin: None,
                doc_gen: 0,
                focused: false,
                can_go_back: false,
                can_go_forward: false,
                zoom_factor: 1.0,
                is_local_html: false,
                allow_js: options.allow_js,
                allow_web_message: options.allow_web_message,
                allowed_origins: options.allowed_origins.clone(),
                pending_ops: VecDeque::new(),
                closed_emitted: false,
                owner_generation: self.active_generation,
                pending_local_html: html.is_some(),
                anchor_resolved: false,
            },
        );
        Ok((
            ok_response(Some(id)),
            vec![BrowserHostAction::Create { id, options }],
        ))
    }

    /// Argument validation that does not depend on page state, so malformed
    /// requests fail synchronously even while WebView2 initializes.
    fn validate(op: &str, opts: &Value) -> Result<(), String> {
        match op {
            "close" | "focus" | "detach" | "hide" | "reload" | "go_back" | "go_forward" => Ok(()),
            "attach" => {
                parse_mode(opts, false)?;
                parse_anchor_lost_policy(opts).map(drop)
            }
            "navigate" => {
                let url = opt_str(opts, "url")?.ok_or("url is required")?;
                if is_navigable_url(&url) {
                    Ok(())
                } else {
                    Err(format!("refusing to navigate to '{url}'"))
                }
            }
            "set_html" => {
                opt_str(opts, "html")?.ok_or("html is required")?;
                opt_str(opts, "base_url").map(drop)
            }
            "eval_js" => opt_str(opts, "code")?
                .map(drop)
                .ok_or("code is required".into()),
            "post_message" => {
                let payload = opt_str(opts, "payload")?.ok_or("payload is required")?;
                if payload.len() > MAX_WEB_MESSAGE_BYTES {
                    return Err("payload is too large".into());
                }
                Ok(())
            }
            "scroll" => {
                if let Some(to) = opt_str(opts, "to")? {
                    if !matches!(to.as_str(), "top" | "bottom") {
                        return Err("scroll to must be 'top' or 'bottom'".into());
                    }
                    if !matches!(&opts["dx"], Value::Nil) || !matches!(&opts["dy"], Value::Nil) {
                        return Err("scroll cannot combine 'to' with dx/dy".into());
                    }
                    return Ok(());
                }
                let dx = number(&opts["dx"]).unwrap_or(0.0);
                let dy = number(&opts["dy"]).unwrap_or(0.0);
                if dx == 0.0 && dy == 0.0 {
                    return Err("scroll requires non-zero dx or dy".into());
                }
                Ok(())
            }
            "set_zoom" => {
                let factor = opts["factor"]
                    .as_f64()
                    .or_else(|| opts["factor"].as_i64().map(|i| i as f64))
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .ok_or("factor must be a positive number")?;
                let _ = factor;
                Ok(())
            }
            "hints_collect" => {
                if opts["req_id"].as_u64().is_none() {
                    return Err("req_id must be a non-negative integer".into());
                }
                Ok(())
            }
            "hints_set" => {
                let _ = parse_hint_badges(&opts["badges"])?;
                Ok(())
            }
            "hints_activate" => {
                if opts["index"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .is_none()
                {
                    return Err("index must be a non-negative integer".into());
                }
                Ok(())
            }
            other => Err(format!("unknown browser op '{other}'")),
        }
    }

    fn apply_op(
        instance: &mut BrowserInstanceState,
        config: &BrowserConfig,
        op: &str,
        opts: &Value,
    ) -> Result<Vec<BrowserHostAction>, String> {
        let id = instance.id;
        Ok(vec![match op {
            "close" => {
                instance.lifecycle = BrowserLifecycle::Closing;
                instance.pending_ops.clear();
                BrowserHostAction::Close { id }
            }
            "focus" => BrowserHostAction::Focus { id },
            "attach" => {
                let mode = parse_mode(opts, false)?;
                if let Some(policy) = parse_anchor_lost_policy(opts)? {
                    instance.anchor_lost_policy = policy;
                }
                if mode == BrowserMode::Window {
                    return Self::apply_op(instance, config, "detach", opts);
                }
                if mode == BrowserMode::Hidden {
                    return Self::apply_op(instance, config, "hide", opts);
                }
                instance.previous_mode = Some(instance.mode);
                instance.mode = mode;
                instance.anchor_resolved = false;
                BrowserHostAction::Attach {
                    id,
                    mode,
                    window_id: instance.window_id,
                    bounds: instance.bounds,
                }
            }
            "detach" => {
                if instance.mode == BrowserMode::Window {
                    return Ok(Vec::new());
                }
                instance.previous_mode = Some(instance.mode);
                instance.mode = BrowserMode::Window;
                instance.bounds = None;
                instance.anchor_resolved = false;
                BrowserHostAction::Detach { id }
            }
            "hide" => {
                if instance.mode == BrowserMode::Hidden {
                    return Ok(Vec::new());
                }
                instance.previous_mode = Some(instance.mode);
                instance.mode = BrowserMode::Hidden;
                instance.bounds = None;
                instance.focused = false;
                instance.anchor_resolved = false;
                BrowserHostAction::Hide { id }
            }
            "navigate" => BrowserHostAction::Navigate {
                id,
                url: opt_str(opts, "url")?.ok_or("url is required")?,
            },
            "set_html" => {
                instance.pending_local_html = true;
                BrowserHostAction::SetHtml {
                    id,
                    html: opt_str(opts, "html")?.ok_or("html is required")?,
                    base_url: opt_str(opts, "base_url")?,
                }
            }
            "reload" => BrowserHostAction::Reload { id },
            "go_back" => BrowserHostAction::GoBack { id },
            "go_forward" => BrowserHostAction::GoForward { id },
            "scroll" => {
                if let Some(to) = opt_str(opts, "to")? {
                    let target = match to.as_str() {
                        "top" => ScrollTarget::Top,
                        "bottom" => ScrollTarget::Bottom,
                        _ => return Err("scroll to must be 'top' or 'bottom'".into()),
                    };
                    if !matches!(&opts["dx"], Value::Nil) || !matches!(&opts["dy"], Value::Nil) {
                        return Err("scroll cannot combine 'to' with dx/dy".into());
                    }
                    BrowserHostAction::ScrollTo { id, target }
                } else {
                    BrowserHostAction::Scroll {
                        id,
                        dx: number(&opts["dx"]).unwrap_or(0.0),
                        dy: number(&opts["dy"]).unwrap_or(0.0),
                    }
                }
            }
            "set_zoom" => {
                let factor = opts["factor"]
                    .as_f64()
                    .or_else(|| opts["factor"].as_i64().map(|i| i as f64))
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .ok_or("factor must be a positive number")?
                    .clamp(0.25, 5.0);
                instance.zoom_factor = factor;
                BrowserHostAction::SetZoom { id, factor }
            }
            "eval_js" => {
                if !is_js_allowed(instance, config) {
                    return Err("eval_js is not allowed for this page".into());
                }
                BrowserHostAction::EvalJs {
                    id,
                    eval_req_id: opts["eval_req_id"].as_u64().unwrap_or_default(),
                    doc_gen: instance.doc_gen,
                    code: opt_str(opts, "code")?.ok_or("code is required")?,
                }
            }
            "post_message" => {
                let origin = instance.current_origin.clone().unwrap_or_default();
                if !is_web_message_allowed(instance, &origin, instance.doc_gen, config) {
                    return Err("post_message is not allowed for this page".into());
                }
                BrowserHostAction::PostMessage {
                    id,
                    doc_gen: instance.doc_gen,
                    payload: opt_str(opts, "payload")?.ok_or("payload is required")?,
                }
            }
            "hints_collect" => BrowserHostAction::CollectHints {
                id,
                req_id: opts["req_id"]
                    .as_u64()
                    .ok_or("req_id must be a non-negative integer")?,
                doc_gen: instance.doc_gen,
            },
            "hints_set" => BrowserHostAction::SetHints {
                id,
                badges: parse_hint_badges(&opts["badges"])?,
            },
            "hints_activate" => BrowserHostAction::ActivateHint {
                id,
                index: opts["index"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or("index must be a non-negative integer")?,
                doc_gen: instance.doc_gen,
            },
            other => return Err(format!("unknown browser op '{other}'")),
        }])
    }

    /// WebView2 finished initializing. Queued operations run in request order;
    /// any that are now refused are reported as `error` events.
    pub fn on_host_ready(
        &mut self,
        id: BrowserId,
    ) -> (Vec<BrowserHostAction>, Vec<SequencedBrowserEvent>) {
        let Some(instance) = self.instances.get_mut(&id) else {
            return Default::default();
        };
        if instance.lifecycle != BrowserLifecycle::PendingInit {
            return Default::default();
        }
        instance.lifecycle = BrowserLifecycle::Ready;
        let queued: Vec<_> = instance.pending_ops.drain(..).collect();
        let mut actions = Vec::new();
        let mut errors = Vec::new();
        for op in queued {
            let instance = self.instances.get_mut(&id).expect("present");
            if instance.lifecycle == BrowserLifecycle::Closing {
                break;
            }
            match Self::apply_op(instance, &self.config, &op.op, &op.opts) {
                Ok(mut a) => actions.append(&mut a),
                Err(reason) => errors.push(reason),
            }
        }
        let linked = self.is_linked(id);
        let events = errors
            .into_iter()
            .filter(|_| linked)
            .map(|reason| self.next_event(id, BrowserLuaEvent::Error(reason)))
            .collect();
        (actions, events)
    }

    fn close_with_error(&mut self, id: BrowserId, reason: String) -> Vec<SequencedBrowserEvent> {
        let Some(instance) = self.instances.get_mut(&id) else {
            return Vec::new();
        };
        if instance.lifecycle == BrowserLifecycle::Closed {
            return Vec::new();
        }
        instance.lifecycle = BrowserLifecycle::Closed;
        instance.pending_ops.clear();
        let emit_closed = !std::mem::replace(&mut instance.closed_emitted, true);
        if !self.is_linked(id) {
            return Vec::new();
        }
        let mut events = vec![self.next_event(id, BrowserLuaEvent::Error(reason))];
        if emit_closed {
            events.push(self.next_event(id, BrowserLuaEvent::Host(BrowserEventKind::Closed)));
        }
        events
    }

    /// WebView2 creation failed: the ID becomes invalid and Lua receives the
    /// reason followed by a single `closed`.
    pub fn on_host_init_failed(
        &mut self,
        id: BrowserId,
        reason: &str,
    ) -> Vec<SequencedBrowserEvent> {
        self.close_with_error(id, format!("browser initialization failed: {reason}"))
    }

    /// Moving between window, pane and float failed: keep the old display.
    pub fn on_host_attach_failed(
        &mut self,
        id: BrowserId,
        reason: &str,
    ) -> Vec<SequencedBrowserEvent> {
        let Some(instance) = self.instances.get_mut(&id) else {
            return Vec::new();
        };
        if let Some(previous) = instance.previous_mode.take() {
            instance.mode = previous;
            instance.anchor_resolved = false;
        }
        if !self.is_linked(id) {
            return Vec::new();
        }
        vec![self.next_event(
            id,
            BrowserLuaEvent::Error(format!("attach failed: {reason}")),
        )]
    }

    /// A new document starts loading. Responses and messages from the old
    /// document carry an older `doc_gen` and are discarded from now on.
    pub fn on_navigation_starting(&mut self, id: BrowserId, url: &str) {
        let Some(instance) = self.instances.get_mut(&id) else {
            return;
        };
        instance.doc_gen += 1;
        url.clone_into(&mut instance.current_url);
        instance.current_origin = extract_origin(url);
        // NavigateToString reports an opaque URL. Only that load is the
        // plugin's own HTML; any later navigation is an external page.
        instance.is_local_html =
            std::mem::take(&mut instance.pending_local_html) && instance.current_origin.is_none();
    }

    pub fn on_host_event(
        &mut self,
        id: BrowserId,
        kind: BrowserEventKind,
    ) -> Option<SequencedBrowserEvent> {
        if self.instances.get(&id)?.lifecycle == BrowserLifecycle::Closed {
            return None;
        }
        if let BrowserEventKind::NavigationStarting { url } = &kind {
            self.on_navigation_starting(id, url);
        }
        if let BrowserEventKind::FocusChanged { focused: true } = &kind {
            for (&other_id, other) in &mut self.instances {
                if other_id != id {
                    other.focused = false;
                }
            }
        }
        let instance = self.instances.get_mut(&id)?;
        match &kind {
            BrowserEventKind::NavigationStarting { .. } => {}
            BrowserEventKind::UrlChanged { url } => url.clone_into(&mut instance.current_url),
            BrowserEventKind::TitleChanged { title } => instance.title = Some(title.clone()),
            BrowserEventKind::WebMessage {
                origin,
                doc_gen,
                payload,
            } => {
                if payload.len() > MAX_WEB_MESSAGE_BYTES
                    || !is_web_message_allowed(instance, origin, *doc_gen, &self.config)
                {
                    return None;
                }
            }
            BrowserEventKind::Closed => {
                instance.lifecycle = BrowserLifecycle::Closed;
                instance.focused = false;
                instance.pending_ops.clear();
                if std::mem::replace(&mut instance.closed_emitted, true) {
                    return None;
                }
            }
            BrowserEventKind::FocusChanged { focused } => {
                instance.focused = *focused;
            }
            BrowserEventKind::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => {
                instance.can_go_back = *can_go_back;
                instance.can_go_forward = *can_go_forward;
            }
            BrowserEventKind::NavigationCompleted { .. } => {}
        }
        if !self.is_linked(id) {
            return None;
        }
        Some(self.next_event(id, BrowserLuaEvent::Host(kind)))
    }

    /// Results from a document that has since navigated away are dropped.
    pub fn on_host_eval_result(
        &mut self,
        id: BrowserId,
        eval_req_id: u64,
        doc_gen: u64,
        ok: bool,
        result: Option<String>,
        error: Option<String>,
    ) -> Option<EvalResultForLua> {
        let instance = self.instances.get(&id)?;
        if instance.lifecycle == BrowserLifecycle::Closed
            || doc_gen != instance.doc_gen
            || !self.is_linked(id)
        {
            return None;
        }
        Some(EvalResultForLua {
            generation: self.active_generation,
            browser_id: id,
            eval_req_id,
            ok,
            result: if ok { result } else { None },
            error,
        })
    }

    /// Link hint collection results from an outdated document are dropped.
    pub fn on_host_hints_collected(
        &mut self,
        id: BrowserId,
        req_id: u64,
        doc_gen: u64,
        ok: bool,
        items_json: Option<String>,
        error: Option<String>,
    ) -> Option<HintsCollectedForLua> {
        let instance = self.instances.get(&id)?;
        if instance.lifecycle == BrowserLifecycle::Closed
            || doc_gen != instance.doc_gen
            || !self.is_linked(id)
        {
            return None;
        }
        Some(HintsCollectedForLua {
            generation: self.active_generation,
            browser_id: id,
            req_id,
            ok,
            items_json: if ok { items_json } else { None },
            error,
        })
    }

    /// Resolve concrete OS window and pixel bounds for `Create` and `Attach`
    /// actions right away when the session already has a committed layout.
    pub fn resolve_action_anchors(
        &mut self,
        actions: &mut Vec<BrowserHostAction>,
        resolve: &dyn Fn(&BrowserMode) -> Option<(WindowId, RectF)>,
    ) {
        let mut extra = Vec::new();
        for action in actions.iter_mut() {
            match action {
                BrowserHostAction::Create { id, options } => {
                    if let Some((window_id, bounds)) = resolve(&options.mode)
                        && let Some(instance) = self.instances.get_mut(id)
                    {
                        instance.window_id = window_id;
                        instance.bounds = Some(bounds);
                        instance.anchor_resolved = true;
                        if window_id != WindowId::MAIN {
                            extra.push(BrowserHostAction::Attach {
                                id: *id,
                                mode: options.mode,
                                window_id,
                                bounds: Some(bounds),
                            });
                        } else {
                            extra.push(BrowserHostAction::UpdateBounds { id: *id, bounds });
                        }
                    }
                }
                BrowserHostAction::Attach {
                    id,
                    mode,
                    window_id,
                    bounds,
                } => {
                    if let Some((resolved_win, resolved_bounds)) = resolve(mode)
                        && let Some(instance) = self.instances.get_mut(id)
                    {
                        instance.window_id = resolved_win;
                        instance.bounds = Some(resolved_bounds);
                        instance.anchor_resolved = true;
                        *window_id = resolved_win;
                        *bounds = Some(resolved_bounds);
                    }
                }
                _ => {}
            }
        }
        actions.extend(extra);
    }

    /// Recompute pixel bounds for pane and float browsers. `resolve` maps a
    /// mode to its OS window and pixel rectangle. A browser whose anchor was
    /// known and has disappeared moves to a standalone window.
    pub fn update_anchors(
        &mut self,
        resolve: &dyn Fn(&BrowserMode) -> Option<(WindowId, RectF)>,
    ) -> Vec<BrowserHostAction> {
        let mut actions = Vec::new();
        let mut ids: Vec<BrowserId> = self.instances.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        for id in ids {
            let instance = self.instances.get_mut(&id).expect("listed");
            if matches!(
                instance.lifecycle,
                BrowserLifecycle::Closing | BrowserLifecycle::Closed
            ) || matches!(instance.mode, BrowserMode::Window | BrowserMode::Hidden)
            {
                continue;
            }
            match resolve(&instance.mode) {
                Some((window_id, bounds)) => {
                    instance.anchor_resolved = true;
                    if window_id != instance.window_id {
                        instance.window_id = window_id;
                        instance.bounds = Some(bounds);
                        actions.push(BrowserHostAction::Attach {
                            id,
                            mode: instance.mode,
                            window_id,
                            bounds: Some(bounds),
                        });
                    } else if instance.bounds != Some(bounds) {
                        instance.bounds = Some(bounds);
                        actions.push(BrowserHostAction::UpdateBounds { id, bounds });
                    }
                }
                None if instance.anchor_resolved => match instance.anchor_lost_policy {
                    AnchorLostPolicy::Detach => {
                        instance.previous_mode = None;
                        instance.mode = BrowserMode::Window;
                        instance.bounds = None;
                        instance.window_id = WindowId::MAIN;
                        actions.push(BrowserHostAction::Detach { id });
                    }
                    AnchorLostPolicy::Hide => {
                        if instance.bounds.take().is_some() {
                            actions.push(BrowserHostAction::Hide { id });
                        }
                    }
                },
                None => {}
            }
        }
        actions
    }

    /// Embedded surfaces for hit-testing and composition.
    pub fn surfaces(&self) -> Vec<crate::input::BrowserSurface> {
        let mut surfaces: Vec<_> = self
            .instances
            .values()
            .filter(|i| i.lifecycle == BrowserLifecycle::Ready)
            .filter_map(|i| {
                let is_float = match i.mode {
                    BrowserMode::Window | BrowserMode::Hidden => return None,
                    BrowserMode::Pane { .. } => false,
                    BrowserMode::Float { .. } => true,
                };
                Some(crate::input::BrowserSurface {
                    browser_id: i.id,
                    window_id: i.window_id,
                    rect: i.bounds?,
                    is_float,
                })
            })
            .collect();
        surfaces.sort_unstable_by_key(|s| s.browser_id.0);
        surfaces
    }

    /// Once the old server is gone, close its embedded and hidden browsers.
    /// Standalone windows survive without granting the new session control.
    pub fn on_restart(
        &mut self,
        new_generation: u64,
        new_authorized: bool,
    ) -> Vec<BrowserHostAction> {
        self.active_generation = new_generation;
        self.authorized = new_authorized;
        self.seq = 0;
        let mut ids: Vec<BrowserId> = self.instances.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        let mut actions = Vec::new();
        for id in ids {
            let instance = self.instances.get_mut(&id).expect("listed");
            if matches!(
                instance.lifecycle,
                BrowserLifecycle::Closed | BrowserLifecycle::Closing
            ) {
                self.instances.remove(&id);
                continue;
            }
            if instance.mode == BrowserMode::Window {
                instance.owner_generation = 0;
                instance.pending_ops.clear();
            } else {
                // Forget the ID immediately so late host callbacks cannot reach Lua.
                self.instances.remove(&id);
                actions.push(BrowserHostAction::Close { id });
            }
        }
        actions
    }

    /// Explicit, host-approved association of a pre-restart browser with the
    /// current authorized connection.
    pub fn reassociate(&mut self, id: BrowserId, generation: u64) -> Result<(), String> {
        if !self.authorized || generation != self.active_generation {
            return Err("connection is not authorized for browsers".into());
        }
        let instance = self.instances.get_mut(&id).ok_or("unknown browser id")?;
        if instance.lifecycle == BrowserLifecycle::Closed {
            return Err("browser is closed".into());
        }
        instance.owner_generation = generation;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(entries: Vec<(&str, Value)>) -> Value {
        map(entries)
    }

    fn manager() -> BrowserManager {
        BrowserManager::new(BrowserConfig::default(), 1, true)
    }

    fn open(m: &mut BrowserManager, entries: Vec<(&str, Value)>) -> BrowserId {
        let (res, actions) = m.handle_lua_command(1, "open", None, &opts(entries));
        assert_eq!(res["ok"], Value::from(true), "{res}");
        let id = BrowserId(res["id"].as_u64().unwrap());
        assert!(matches!(&actions[..], [BrowserHostAction::Create { id: i, .. }] if *i == id));
        id
    }

    fn ok(
        m: &mut BrowserManager,
        op: &str,
        id: BrowserId,
        entries: Vec<(&str, Value)>,
    ) -> Vec<BrowserHostAction> {
        let (res, actions) = m.handle_lua_command(1, op, Some(id), &opts(entries));
        assert_eq!(res["ok"], Value::from(true), "{op}: {res}");
        actions
    }

    fn err(
        m: &mut BrowserManager,
        op: &str,
        id: Option<BrowserId>,
        entries: Vec<(&str, Value)>,
    ) -> String {
        let (res, actions) = m.handle_lua_command(1, op, id, &opts(entries));
        assert_eq!(res["ok"], Value::from(false), "{op}: {res}");
        assert!(actions.is_empty());
        res["error"].as_str().unwrap().to_owned()
    }

    fn navigate(m: &mut BrowserManager, id: BrowserId, url: &str) {
        m.on_host_event(id, BrowserEventKind::NavigationStarting { url: url.into() })
            .unwrap();
    }

    #[test]
    fn origins_are_strict() {
        for (url, expected) in [
            ("https://Example.COM/path?q#f", Some("https://example.com")),
            ("https://example.com:443/", Some("https://example.com")),
            ("http://example.com:80", Some("http://example.com")),
            ("http://example.com:8080/x", Some("http://example.com:8080")),
            ("https://user:pw@example.com/", Some("https://example.com")),
            ("https://[::1]:8443/", Some("https://[::1]:8443")),
            ("about:blank", None),
            ("data:text/html,hi", None),
            ("file:///C:/x.html", None),
            ("javascript:alert(1)", None),
            ("https://", None),
            ("https://exa mple.com", None),
            ("https://example.com:99999", None),
            ("https://example.com:", None),
            ("ftp://example.com", None),
            ("https://ex_ample.com", None),
        ] {
            assert_eq!(extract_origin(url).as_deref(), expected, "{url}");
        }
    }

    #[test]
    fn remote_connections_need_explicit_approval() {
        let local = TransportInfo {
            is_local: true,
            target_id: "local".into(),
            supports_restart: true,
        };
        let remote = TransportInfo {
            is_local: false,
            target_id: "me@host".into(),
            supports_restart: false,
        };
        let mut config = BrowserConfig::default();
        assert!(BrowserManager::is_connection_authorized(&local, &config));
        assert!(!BrowserManager::is_connection_authorized(&remote, &config));
        config.allowed_remote_targets.push("me@host".into());
        assert!(BrowserManager::is_connection_authorized(&remote, &config));
        config.allow_local = false;
        assert!(!BrowserManager::is_connection_authorized(&local, &config));

        let mut denied = BrowserManager::new(BrowserConfig::default(), 1, false);
        let (res, actions) = denied.handle_lua_command(1, "open", None, &Value::Nil);
        assert_eq!(res["ok"], Value::from(false));
        assert!(res["error"].as_str().unwrap().contains("disabled"));
        assert!(actions.is_empty());
    }

    #[test]
    fn open_returns_ids_immediately_and_queues_ops_in_order() {
        let mut m = manager();
        let a = open(&mut m, vec![("url", "https://example.com".into())]);
        let b = open(&mut m, vec![("html", "<p>hi</p>".into())]);
        assert!(b.0 > a.0);
        assert_eq!(
            m.instance(a).unwrap().lifecycle,
            BrowserLifecycle::PendingInit
        );
        assert!(
            ok(
                &mut m,
                "navigate",
                a,
                vec![("url", "https://example.org".into())]
            )
            .is_empty()
        );
        assert!(ok(&mut m, "reload", a, vec![]).is_empty());
        assert!(ok(&mut m, "focus", a, vec![]).is_empty());
        // Malformed requests fail synchronously even while pending.
        assert!(
            err(
                &mut m,
                "navigate",
                Some(a),
                vec![("url", "javascript:x".into())]
            )
            .contains("refusing")
        );
        assert!(err(&mut m, "bogus", Some(a), vec![]).contains("unknown"));
        let (actions, events) = m.on_host_ready(a);
        assert!(events.is_empty());
        assert_eq!(
            actions,
            [
                BrowserHostAction::Navigate {
                    id: a,
                    url: "https://example.org".into()
                },
                BrowserHostAction::Reload { id: a },
                BrowserHostAction::Focus { id: a },
            ]
        );
        assert_eq!(m.on_host_ready(a), Default::default(), "drained once");
        assert_eq!(
            ok(&mut m, "go_back", a, vec![]),
            [BrowserHostAction::GoBack { id: a }]
        );
        // A queued eval_js is checked against the page when it actually runs.
        ok(
            &mut m,
            "eval_js",
            b,
            vec![("code", "1".into()), ("eval_req_id", 7.into())],
        );
        let (actions, events) = m.on_host_ready(b);
        assert!(actions.is_empty());
        assert!(matches!(&events[0].event, BrowserLuaEvent::Error(e) if e.contains("eval_js")));
    }

    #[test]
    fn init_failure_invalidates_the_id_with_one_closed() {
        let mut m = manager();
        let id = open(&mut m, vec![]);
        ok(&mut m, "reload", id, vec![]);
        let events = m.on_host_init_failed(id, "no runtime");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_name(), "error");
        assert_eq!(events[1].event_name(), "closed");
        assert!(events[0].seq < events[1].seq);
        assert!(m.on_host_init_failed(id, "again").is_empty());
        assert_eq!(m.on_host_event(id, BrowserEventKind::Closed), None);
        assert!(err(&mut m, "reload", Some(id), vec![]).contains("closed"));
        assert!(m.instance(id).unwrap().pending_ops.is_empty());
        assert!(err(&mut m, "focus", Some(BrowserId(99)), vec![]).contains("unknown"));
        assert!(err(&mut m, "focus", None, vec![]).contains("required"));
    }

    #[test]
    fn closed_is_emitted_at_most_once_and_nothing_follows() {
        let mut m = manager();
        let id = open(&mut m, vec![]);
        m.on_host_ready(id);
        assert_eq!(
            ok(&mut m, "close", id, vec![]),
            [BrowserHostAction::Close { id }]
        );
        assert!(err(&mut m, "focus", Some(id), vec![]).contains("closing"));
        let closed = m.on_host_event(id, BrowserEventKind::Closed).unwrap();
        assert_eq!(closed.event_name(), "closed");
        assert_eq!(m.on_host_event(id, BrowserEventKind::Closed), None);
        assert_eq!(
            m.on_host_event(id, BrowserEventKind::TitleChanged { title: "x".into() }),
            None
        );
    }

    #[test]
    fn attach_and_detach_keep_the_id_and_roll_back_on_failure() {
        let mut m = manager();
        let id = open(&mut m, vec![("url", "https://example.com".into())]);
        m.on_host_ready(id);
        let actions = ok(
            &mut m,
            "attach",
            id,
            vec![("mode", "pane".into()), ("winid", 1001.into())],
        );
        assert!(matches!(
            actions[..],
            [BrowserHostAction::Attach {
                mode: BrowserMode::Pane { winid: 1001, .. },
                ..
            }]
        ));
        let events = m.on_host_attach_failed(id, "no visual");
        assert_eq!(events[0].event_name(), "error");
        assert_eq!(m.instance(id).unwrap().mode, BrowserMode::Window);

        ok(
            &mut m,
            "attach",
            id,
            vec![
                ("mode", "float".into()),
                (
                    "bounds",
                    opts(vec![
                        ("row", 1.into()),
                        ("col", 2.into()),
                        ("width", 30.into()),
                        ("height", 10.into()),
                    ]),
                ),
            ],
        );
        let resolve = |mode: &BrowserMode| match mode {
            BrowserMode::Float { rect, .. } => Some((
                WindowId::MAIN,
                RectF {
                    x: rect.x * 10.0,
                    y: rect.y * 20.0,
                    width: rect.width * 10.0,
                    height: rect.height * 20.0,
                },
            )),
            _ => None,
        };
        let actions = m.update_anchors(&resolve);
        assert!(matches!(
            actions[..],
            [BrowserHostAction::UpdateBounds {
                bounds: RectF {
                    x: 20.0,
                    y: 20.0,
                    ..
                },
                ..
            }]
        ));
        assert!(m.update_anchors(&resolve).is_empty());
        assert_eq!(m.surfaces().len(), 1);
        assert!(m.surfaces()[0].is_float);
        assert_eq!(
            ok(&mut m, "detach", id, vec![]),
            [BrowserHostAction::Detach { id }]
        );
        assert!(ok(&mut m, "detach", id, vec![]).is_empty());
        assert!(m.surfaces().is_empty());
        let events = m.on_host_attach_failed(id, "busy");
        assert_eq!(events.len(), 1);
        assert!(
            matches!(m.instance(id).unwrap().mode, BrowserMode::Float { .. }),
            "rolled back"
        );
        assert!(err(&mut m, "attach", Some(id), vec![("mode", "float".into())]).contains("bounds"));
        assert!(err(&mut m, "attach", Some(id), vec![("mode", "pane".into())]).contains("winid"));
    }

    #[test]
    fn lost_pane_anchor_moves_to_a_standalone_window() {
        let mut m = manager();
        let id = open(
            &mut m,
            vec![("mode", "pane".into()), ("winid", 1001.into())],
        );
        m.on_host_ready(id);
        let rect = RectF {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 50.0,
        };
        assert!(
            m.update_anchors(&|_: &BrowserMode| None).is_empty(),
            "not resolved yet"
        );
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId::MAIN, rect))),
            [BrowserHostAction::UpdateBounds { id, bounds: rect }]
        );
        assert!(matches!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId(3), rect)))[..],
            [BrowserHostAction::Attach {
                window_id: WindowId(3),
                ..
            }]
        ));
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| None),
            [BrowserHostAction::Detach { id }]
        );
        assert_eq!(m.instance(id).unwrap().mode, BrowserMode::Window);
    }

    #[test]
    fn external_pages_deny_scripts_and_messages_by_default() {
        let mut m = manager();
        let id = open(&mut m, vec![("url", "https://example.com".into())]);
        m.on_host_ready(id);
        navigate(&mut m, id, "https://example.com/");
        assert!(
            err(&mut m, "eval_js", Some(id), vec![("code", "1".into())]).contains("not allowed")
        );
        assert!(
            err(
                &mut m,
                "post_message",
                Some(id),
                vec![("payload", "x".into())]
            )
            .contains("not allowed")
        );
        let doc_gen = m.instance(id).unwrap().doc_gen;
        let message = BrowserEventKind::WebMessage {
            origin: "https://example.com".into(),
            doc_gen,
            payload: "{}".into(),
        };
        assert_eq!(m.on_host_event(id, message), None);

        // Opting in still requires an allowed origin.
        let id = open(
            &mut m,
            vec![
                ("url", "https://example.com".into()),
                ("allow_js", true.into()),
                ("allow_web_message", true.into()),
            ],
        );
        m.on_host_ready(id);
        navigate(&mut m, id, "https://example.com/");
        assert!(
            err(&mut m, "eval_js", Some(id), vec![("code", "1".into())]).contains("not allowed")
        );
    }

    #[test]
    fn allowed_origin_and_document_generation_are_both_checked() {
        let mut config = BrowserConfig::default();
        config
            .allowed_script_origins
            .push("https://docs.example.org".into());
        let mut m = BrowserManager::new(config, 1, true);
        let id = open(
            &mut m,
            vec![
                ("url", "https://example.com".into()),
                ("allow_js", true.into()),
                ("allow_web_message", true.into()),
                (
                    "allowed_origins",
                    Value::Array(vec!["https://EXAMPLE.com:443".into()]),
                ),
            ],
        );
        m.on_host_ready(id);
        navigate(&mut m, id, "https://example.com/a");
        let first = m.instance(id).unwrap().doc_gen;
        let actions = ok(
            &mut m,
            "eval_js",
            id,
            vec![("code", "document.title".into()), ("eval_req_id", 3.into())],
        );
        assert!(
            matches!(actions[..], [BrowserHostAction::EvalJs { eval_req_id: 3, doc_gen, .. }] if doc_gen == first)
        );
        assert!(matches!(
            ok(&mut m, "post_message", id, vec![("payload", "hi".into())])[..],
            [BrowserHostAction::PostMessage { .. }]
        ));
        let msg = |origin: &str, doc_gen| BrowserEventKind::WebMessage {
            origin: origin.into(),
            doc_gen,
            payload: "p".into(),
        };
        let delivered = m
            .on_host_event(id, msg("https://example.com", first))
            .unwrap();
        assert_eq!(delivered.to_lua_payload()["data"], Value::from("p"));
        assert_eq!(
            m.on_host_event(id, msg("https://evil.example", first)),
            None
        );

        // Navigation to a page that is not allowed.
        navigate(&mut m, id, "https://evil.example/");
        assert_eq!(
            m.on_host_eval_result(id, 3, first, true, Some("secret".into()), None),
            None,
            "pre-navigation response"
        );
        assert_eq!(
            m.on_host_event(id, msg("https://example.com", first)),
            None,
            "old document"
        );
        let second = m.instance(id).unwrap().doc_gen;
        assert_eq!(
            m.on_host_event(id, msg("https://evil.example", second)),
            None,
            "unallowed origin"
        );
        assert!(
            err(&mut m, "eval_js", Some(id), vec![("code", "1".into())]).contains("not allowed")
        );

        // Config-wide origins are trusted too.
        navigate(&mut m, id, "https://docs.example.org/x");
        let third = m.instance(id).unwrap().doc_gen;
        let result = m
            .on_host_eval_result(id, 4, third, true, Some("42".into()), None)
            .unwrap();
        assert_eq!(result.result.as_deref(), Some("42"));
        assert_eq!(result.to_lua_payload()["eval_req_id"], Value::from(4));
        assert!(
            m.on_host_event(id, msg("https://docs.example.org", third))
                .is_some()
        );
        // SPA URL changes keep the document generation.
        m.on_host_event(
            id,
            BrowserEventKind::UrlChanged {
                url: "https://docs.example.org/y".into(),
            },
        );
        assert_eq!(m.instance(id).unwrap().doc_gen, third);
    }

    #[test]
    fn set_html_base_url_never_grants_trust() {
        let mut m = manager();
        let id = open(
            &mut m,
            vec![
                ("html", "<p>x</p>".into()),
                ("base_url", "https://example.com/".into()),
                ("allow_web_message", true.into()),
            ],
        );
        m.on_host_ready(id);
        // NavigateToString reports an opaque URL.
        navigate(&mut m, id, "about:blank");
        let inst = m.instance(id).unwrap();
        assert!(inst.is_local_html);
        assert_eq!(inst.current_origin, None);
        assert!(
            !is_js_allowed(inst, m.config()),
            "allow_js was not requested"
        );
        let doc_gen = inst.doc_gen;
        let msg = |origin: &str| BrowserEventKind::WebMessage {
            origin: origin.into(),
            doc_gen,
            payload: "p".into(),
        };
        assert_eq!(
            m.on_host_event(id, msg("https://example.com")),
            None,
            "base_url is not an origin"
        );
        assert!(m.on_host_event(id, msg("about:blank")).is_some());

        // set_html claiming a web origin, even via base_url, is not local.
        let actions = ok(
            &mut m,
            "set_html",
            id,
            vec![
                ("html", "<b>".into()),
                ("base_url", "https://example.com".into()),
            ],
        );
        assert!(matches!(
            &actions[..],
            [BrowserHostAction::SetHtml {
                base_url: Some(_),
                ..
            }]
        ));
        navigate(&mut m, id, "https://example.com/");
        assert!(!m.instance(id).unwrap().is_local_html);
        // A later external navigation is never local.
        ok(&mut m, "set_html", id, vec![("html", "<b>".into())]);
        navigate(&mut m, id, "about:blank");
        assert!(m.instance(id).unwrap().is_local_html);
        navigate(&mut m, id, "about:blank");
        assert!(!m.instance(id).unwrap().is_local_html);
    }

    #[test]
    fn local_html_may_run_scripts_when_requested() {
        let mut m = manager();
        let id = open(
            &mut m,
            vec![("html", "<p>".into()), ("allow_js", true.into())],
        );
        m.on_host_ready(id);
        navigate(&mut m, id, "about:blank");
        assert!(matches!(
            ok(&mut m, "eval_js", id, vec![("code", "1".into())])[..],
            [BrowserHostAction::EvalJs { .. }]
        ));
    }

    #[test]
    fn events_carry_monotonic_sequence_numbers() {
        let mut m = manager();
        let a = open(&mut m, vec![]);
        let b = open(&mut m, vec![]);
        let e1 = m
            .on_host_event(a, BrowserEventKind::TitleChanged { title: "t".into() })
            .unwrap();
        let e2 = m
            .on_host_event(b, BrowserEventKind::FocusChanged { focused: true })
            .unwrap();
        let e3 = m
            .on_host_event(
                a,
                BrowserEventKind::NavigationCompleted {
                    url: "u".into(),
                    success: true,
                    status_code: Some(200),
                },
            )
            .unwrap();
        assert!(e1.seq < e2.seq && e2.seq < e3.seq);
        let p = e3.to_lua_payload();
        assert_eq!(p["event"], Value::from("navigation_completed"));
        assert_eq!(p["status_code"], Value::from(200));
        assert_eq!(p["browser_id"], Value::from(a.0));
        assert_eq!(p["generation"], Value::from(1));
    }

    #[test]
    fn restart_closes_embedded_browsers_and_revokes_old_permissions() {
        let mut m = manager();
        let pane = open(
            &mut m,
            vec![
                ("url", "https://example.com".into()),
                ("mode", "pane".into()),
                ("winid", 1001.into()),
            ],
        );
        let window = open(&mut m, vec![("url", "https://example.org".into())]);
        let pending = open(&mut m, vec![]);
        m.on_host_ready(pane);
        m.on_host_ready(window);
        navigate(&mut m, window, "https://example.org/page");
        let closed = open(&mut m, vec![]);
        m.on_host_init_failed(closed, "x");
        ok(&mut m, "reload", pending, vec![]);

        let actions = m.on_restart(2, true);
        assert_eq!(actions, [BrowserHostAction::Close { id: pane }]);
        assert!(m.instance(pane).is_none());
        assert_eq!(m.on_host_event(pane, BrowserEventKind::Closed), None);
        let inst = m.instance(window).unwrap();
        assert_eq!(
            inst.current_url, "https://example.org/page",
            "browsing state kept"
        );
        assert_eq!(inst.owner_generation, 0);
        assert!(m.instance(pending).unwrap().pending_ops.is_empty());
        assert!(m.instance(closed).is_none());

        // Old generation requests are stale; new ones cannot control old IDs.
        let (res, _) = m.handle_lua_command(1, "focus", Some(window), &Value::Nil);
        assert!(res["error"].as_str().unwrap().contains("stale"));
        let (res, _) = m.handle_lua_command(2, "focus", Some(window), &Value::Nil);
        assert!(res["error"].as_str().unwrap().contains("previous session"));
        // Events and eval results from old browsers never reach the new Lua.
        assert_eq!(
            m.on_host_event(window, BrowserEventKind::TitleChanged { title: "t".into() }),
            None
        );
        let doc_gen = m.instance(window).unwrap().doc_gen;
        assert_eq!(
            m.on_host_eval_result(window, 1, doc_gen, true, None, None),
            None
        );
        // Explicit re-association restores control.
        m.reassociate(window, 2).unwrap();
        let (res, actions) = m.handle_lua_command(2, "focus", Some(window), &Value::Nil);
        assert_eq!(res["ok"], Value::from(true));
        assert_eq!(actions, [BrowserHostAction::Focus { id: window }]);
        // IDs are never reused across restarts.
        let (res, _) = m.handle_lua_command(2, "open", None, &Value::Nil);
        assert!(res["id"].as_u64().unwrap() > closed.0);

        // A restart onto an unapproved connection disables the API.
        m.on_restart(3, false);
        let (res, _) = m.handle_lua_command(3, "open", None, &Value::Nil);
        assert_eq!(res["ok"], Value::from(false));
        assert!(m.reassociate(window, 3).is_err());
    }

    #[test]
    fn restart_closes_hidden_and_initializing_browsers_once_and_keeps_detached_windows() {
        let mut m = manager();
        let pane = || vec![("mode", "pane".into()), ("winid", 1001.into())];
        let hidden = open(&mut m, pane());
        m.on_host_ready(hidden);
        ok(&mut m, "hide", hidden, vec![]);
        let pending = open(&mut m, pane());
        let detached = open(&mut m, pane());
        m.on_host_ready(detached);
        ok(&mut m, "detach", detached, vec![]);
        let closing = open(&mut m, pane());
        m.on_host_ready(closing);
        ok(&mut m, "close", closing, vec![]);

        assert_eq!(
            m.on_restart(2, true),
            [
                BrowserHostAction::Close { id: hidden },
                BrowserHostAction::Close { id: pending },
            ]
        );
        assert_eq!(m.on_host_ready(pending), Default::default());
        assert!(m.instance(pending).is_none());
        assert_eq!(m.instance(detached).unwrap().owner_generation, 0);
        assert!(m.on_restart(3, true).is_empty());
    }

    #[test]
    fn hide_and_on_anchor_lost_hide_keep_browser_without_detaching() {
        let mut m = manager();
        let id = open(
            &mut m,
            vec![
                ("mode", "pane".into()),
                ("winid", 1001.into()),
                ("on_anchor_lost", "hide".into()),
            ],
        );
        m.on_host_ready(id);
        let rect = RectF {
            x: 10.0,
            y: 20.0,
            width: 300.0,
            height: 200.0,
        };
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId::MAIN, rect))),
            [BrowserHostAction::UpdateBounds { id, bounds: rect }]
        );
        assert_eq!(m.surfaces().len(), 1);

        // Anchor disappears (e.g. tab switch): hide instead of detaching.
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| None),
            [BrowserHostAction::Hide { id }]
        );
        assert!(m.surfaces().is_empty());
        assert!(matches!(
            m.instance(id).unwrap().mode,
            BrowserMode::Pane { winid: 1001, .. }
        ));
        // Repeated redraws while hidden do not spam Hide.
        assert!(m.update_anchors(&|_: &BrowserMode| None).is_empty());

        // Anchor returns (e.g. switch back to tab): re-shown immediately.
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId::MAIN, rect))),
            [BrowserHostAction::UpdateBounds { id, bounds: rect }]
        );
        assert_eq!(m.surfaces().len(), 1);

        // Explicit hide removes surface and is idempotent.
        assert_eq!(
            ok(&mut m, "hide", id, vec![]),
            [BrowserHostAction::Hide { id }]
        );
        assert!(ok(&mut m, "hide", id, vec![]).is_empty());
        assert_eq!(m.instance(id).unwrap().mode, BrowserMode::Hidden);
        assert!(m.surfaces().is_empty());
        assert!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId::MAIN, rect)))
                .is_empty(),
            "explicitly hidden browser stays hidden until re-attached"
        );

        // Re-attaching to another window restores pane mode.
        assert!(matches!(
            ok(
                &mut m,
                "attach",
                id,
                vec![
                    ("mode", "pane".into()),
                    ("winid", 1002.into()),
                    ("on_anchor_lost", "hide".into()),
                ]
            )[..],
            [BrowserHostAction::Attach {
                mode: BrowserMode::Pane { winid: 1002, .. },
                ..
            }]
        ));
        assert_eq!(
            m.update_anchors(&|_: &BrowserMode| Some((WindowId::MAIN, rect))),
            [BrowserHostAction::UpdateBounds { id, bounds: rect }]
        );
        assert_eq!(m.surfaces().len(), 1);

        // Explicit hide -> detach moves cleanly to standalone window.
        assert_eq!(
            ok(&mut m, "hide", id, vec![]),
            [BrowserHostAction::Hide { id }]
        );
        assert_eq!(
            ok(&mut m, "detach", id, vec![]),
            [BrowserHostAction::Detach { id }]
        );
        assert_eq!(m.instance(id).unwrap().mode, BrowserMode::Window);
    }

    #[test]
    fn blur_scroll_zoom_and_history_state() {
        let mut m = manager();
        let a = open(&mut m, vec![]);
        let b = open(&mut m, vec![]);
        m.on_host_ready(a);
        m.on_host_ready(b);

        // Focus tracking switches cleanly between instances and clears on blur.
        m.on_host_event(a, BrowserEventKind::FocusChanged { focused: true });
        assert!(m.instance(a).unwrap().focused);
        assert!(!m.instance(b).unwrap().focused);
        m.on_host_event(b, BrowserEventKind::FocusChanged { focused: true });
        assert!(!m.instance(a).unwrap().focused);
        assert!(m.instance(b).unwrap().focused);
        let (res, actions) = m.handle_lua_command(1, "blur", None, &Value::Nil);
        assert_eq!(res["ok"], Value::from(true));
        assert_eq!(actions, [BrowserHostAction::Blur]);
        assert!(!m.instance(b).unwrap().focused);

        // Scroll validates non-zero delta and forwards dx/dy.
        assert!(err(&mut m, "scroll", Some(a), vec![]).contains("non-zero"));
        assert_eq!(
            ok(
                &mut m,
                "scroll",
                a,
                vec![("dx", 1.5.into()), ("dy", (-3.0).into())]
            ),
            [BrowserHostAction::Scroll {
                id: a,
                dx: 1.5,
                dy: -3.0,
            }]
        );
        assert_eq!(
            ok(&mut m, "scroll", a, vec![("to", "top".into())]),
            [BrowserHostAction::ScrollTo {
                id: a,
                target: ScrollTarget::Top,
            }]
        );
        assert_eq!(
            ok(&mut m, "scroll", a, vec![("to", "bottom".into())]),
            [BrowserHostAction::ScrollTo {
                id: a,
                target: ScrollTarget::Bottom,
            }]
        );
        assert!(err(&mut m, "scroll", Some(a), vec![("to", "middle".into())]).contains("top"));
        assert!(
            err(
                &mut m,
                "scroll",
                Some(a),
                vec![("to", "top".into()), ("dy", 1.0.into())]
            )
            .contains("combine")
        );

        // SetZoom validates positive factor and clamps to [0.25, 5.0].
        assert!(
            err(&mut m, "set_zoom", Some(a), vec![("factor", 0.0.into())]).contains("positive")
        );
        assert_eq!(
            ok(&mut m, "set_zoom", a, vec![("factor", 10.0.into())]),
            [BrowserHostAction::SetZoom { id: a, factor: 5.0 }]
        );
        assert_eq!(m.instance(a).unwrap().zoom_factor, 5.0);
        assert_eq!(
            ok(&mut m, "set_zoom", a, vec![("factor", 0.1.into())]),
            [BrowserHostAction::SetZoom {
                id: a,
                factor: 0.25
            }]
        );
        assert_eq!(m.instance(a).unwrap().zoom_factor, 0.25);

        // HistoryChanged updates instance state and serializes for Lua.
        let ev = m
            .on_host_event(
                a,
                BrowserEventKind::HistoryChanged {
                    can_go_back: true,
                    can_go_forward: false,
                },
            )
            .unwrap();
        assert!(m.instance(a).unwrap().can_go_back);
        assert!(!m.instance(a).unwrap().can_go_forward);
        let payload = ev.to_lua_payload();
        assert_eq!(payload["event"], Value::from("history_changed"));
        assert_eq!(payload["can_go_back"], Value::from(true));
        assert_eq!(payload["can_go_forward"], Value::from(false));

        // Link hints work even when allow_js = false on external origins.
        navigate(&mut m, a, "https://example.org/docs");
        let doc_gen = m.instance(a).unwrap().doc_gen;
        assert_eq!(
            ok(&mut m, "hints_collect", a, vec![("req_id", 7u64.into())]),
            [BrowserHostAction::CollectHints {
                id: a,
                req_id: 7,
                doc_gen,
            }]
        );
        let collected = m
            .on_host_hints_collected(a, 7, doc_gen, true, Some("[]".into()), None)
            .unwrap();
        assert_eq!(collected.to_lua_payload()["items_json"], Value::from("[]"));
        assert!(
            m.on_host_hints_collected(a, 7, doc_gen - 1, true, Some("[]".into()), None)
                .is_none()
        );
        assert_eq!(
            ok(
                &mut m,
                "hints_set",
                a,
                vec![(
                    "badges",
                    Value::Array(vec![opts(vec![
                        ("u", 0.25.into()),
                        ("v", 0.5.into()),
                        ("label", "as".into()),
                        ("matched", 1u64.into()),
                    ])])
                )]
            ),
            [BrowserHostAction::SetHints {
                id: a,
                badges: vec![BrowserHintBadge {
                    u: 0.25,
                    v: 0.5,
                    label: "as".into(),
                    matched: 1,
                }],
            }]
        );
        assert_eq!(
            ok(&mut m, "hints_set", a, vec![("badges", Value::Map(vec![]))]),
            [BrowserHostAction::SetHints {
                id: a,
                badges: vec![],
            }]
        );
        assert_eq!(
            ok(&mut m, "hints_activate", a, vec![("index", 3u64.into())]),
            [BrowserHostAction::ActivateHint {
                id: a,
                index: 3,
                doc_gen,
            }]
        );
    }
}
