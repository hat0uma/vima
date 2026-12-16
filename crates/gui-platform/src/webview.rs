use serde::{Deserialize, Serialize};

use crate::{RectF, WindowId};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BrowserId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BrowserMode {
    Window,
    Pane { grid_id: u64, winid: i64 },
    Float { anchor_grid: u64, rect: RectF },
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserOpenOptions {
    pub url: Option<String>,
    pub html: Option<String>,
    pub base_url: Option<String>,
    pub mode: BrowserMode,
    pub bounds: Option<RectF>,
    pub title: Option<String>,
    pub allow_js: bool,
    pub allow_web_message: bool,
    pub allowed_origins: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BrowserEventKind {
    NavigationStarting {
        url: String,
    },
    NavigationCompleted {
        url: String,
        success: bool,
        status_code: Option<i32>,
    },
    UrlChanged {
        url: String,
    },
    TitleChanged {
        title: String,
    },
    WebMessage {
        origin: String,
        doc_gen: u64,
        payload: String,
    },
    Closed,
    FocusChanged {
        focused: bool,
    },
    HistoryChanged {
        can_go_back: bool,
        can_go_forward: bool,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BrowserEvent {
    pub browser_id: BrowserId,
    pub seq: u64,
    pub kind: BrowserEventKind,
}

pub trait WebViewHost {
    fn create_browser(&mut self, id: BrowserId, options: BrowserOpenOptions) -> Result<(), String>;
    fn close_browser(&mut self, id: BrowserId) -> Result<(), String>;
    fn focus_browser(&mut self, id: BrowserId) -> Result<(), String>;
    fn set_bounds(&mut self, id: BrowserId, bounds: RectF) -> Result<(), String>;
    fn set_visible(&mut self, id: BrowserId, visible: bool) -> Result<(), String>;
    fn attach_to_window(&mut self, id: BrowserId, window: WindowId) -> Result<(), String>;
    fn detach_to_standalone(&mut self, id: BrowserId) -> Result<(), String>;
    fn navigate(&mut self, id: BrowserId, url: &str) -> Result<(), String>;
    fn set_html(&mut self, id: BrowserId, html: &str, base_url: Option<&str>)
    -> Result<(), String>;
    fn reload(&mut self, id: BrowserId) -> Result<(), String>;
    fn go_back(&mut self, id: BrowserId) -> Result<(), String>;
    fn go_forward(&mut self, id: BrowserId) -> Result<(), String>;
    fn eval_js(&mut self, id: BrowserId, code: &str) -> Result<(), String>;
    fn post_message(&mut self, id: BrowserId, payload: &str) -> Result<(), String>;
}
