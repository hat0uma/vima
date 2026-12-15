use crate::DpiScale;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct WindowId(pub u64);

impl WindowId {
    pub const MAIN: Self = Self(1);
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    X1,
    X2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MouseAction {
    Press,
    Release,
    Drag,
    Move,
    WheelVertical(f32),
    WheelHorizontal(f32),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
    pub dpi: DpiScale,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowCreateOptions {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub is_external_grid: bool,
}

pub trait WindowManager {
    fn create_window(&mut self, opts: WindowCreateOptions) -> Result<WindowId, String>;
    fn close_window(&mut self, id: WindowId) -> Result<(), String>;
    fn focus_window(&mut self, id: WindowId) -> Result<(), String>;
    fn set_title(&mut self, id: WindowId, title: &str);
    fn placement(&self, id: WindowId) -> Option<WindowPlacement>;
}
