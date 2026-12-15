use crate::{DpiScale, SizeU, WindowId};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum VisualLayer {
    Base,
    Embedded,
    Overlay,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct SurfaceId(pub u64);

pub trait SurfaceCompositor {
    fn ensure_layer(&mut self, window: WindowId, layer: VisualLayer) -> Result<SurfaceId, String>;
    fn resize_window(&mut self, window: WindowId, size: SizeU, dpi: DpiScale)
    -> Result<(), String>;
    fn commit(&mut self, window: WindowId) -> Result<(), String>;
}
