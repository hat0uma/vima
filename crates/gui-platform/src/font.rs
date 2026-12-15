use serde::{Deserialize, Serialize};

use crate::{CellMetrics, DpiScale};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FontRole {
    Editor,
    Terminal,
    Ui,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct FontStyle {
    pub bold: bool,
    pub italic: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FontSpec {
    pub family: String,
    pub size_pt: f32,
    #[serde(default)]
    pub fallbacks: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphPlacement {
    pub glyph_id: u16,
    pub advance: f32,
    pub offset_x: f32,
    pub offset_y: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShapedCluster {
    pub text: String,
    pub advance: f32,
    pub font_key: u64,
    pub glyphs: Vec<GlyphPlacement>,
}

pub trait FontMetrics {
    fn primary_cell_metrics(&mut self, role: FontRole, dpi: DpiScale) -> CellMetrics;
    fn measure_cluster_advance(
        &mut self,
        role: FontRole,
        style: FontStyle,
        text: &str,
        dpi: DpiScale,
    ) -> f32;
    fn set_font_spec(&mut self, role: FontRole, spec: FontSpec);
}

/// Deterministic measurements for layout tests without a system font provider.
#[derive(Clone, Copy, Debug, Default)]
pub struct MockFontMetrics;

impl FontMetrics for MockFontMetrics {
    fn primary_cell_metrics(&mut self, _role: FontRole, dpi: DpiScale) -> CellMetrics {
        let scale = dpi.scale_factor();
        CellMetrics {
            cell_width: 10.0 * scale,
            line_height: 20.0 * scale,
            baseline: 15.0 * scale,
            underline_position: 17.0 * scale,
            underline_thickness: scale,
            dpi,
        }
        .snap_primary_metrics()
    }

    fn measure_cluster_advance(
        &mut self,
        _role: FontRole,
        _style: FontStyle,
        text: &str,
        dpi: DpiScale,
    ) -> f32 {
        let advance = match text {
            "" => 0.0,
            "①" => 16.0,
            "あ" => 20.0,
            _ => 10.0,
        };
        advance * dpi.scale_factor()
    }

    fn set_font_spec(&mut self, _role: FontRole, _spec: FontSpec) {}
}
