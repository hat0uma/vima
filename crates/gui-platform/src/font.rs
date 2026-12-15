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

/// Grid cells a glyph needs so it does not run into its neighbours: 2 when
/// it advances more than 1.5 cells, otherwise 1.
pub fn glyph_cells(advance_in_cells: f32) -> u8 {
    if advance_in_cells > 1.5 { 2 } else { 1 }
}

pub trait FontMetrics {
    fn primary_cell_metrics(&mut self, role: FontRole, dpi: DpiScale) -> CellMetrics;
    /// The advance of `ch` drawn alone in its regular style with `role`'s
    /// font and fallback chain (the shaping path used for drawing), in units
    /// of the primary cell width. Independent of DPI.
    fn advance_in_cells(&mut self, role: FontRole, ch: char) -> f32;
    fn set_font_spec(&mut self, role: FontRole, spec: FontSpec);
}

/// Deterministic measurements for tests without a system font provider: a
/// 10 x 20 px cell at 96 DPI; `①` advances 1.6 cells, `※`, `│` and `あ` 2
/// cells, every other character 1 cell.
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

    fn advance_in_cells(&mut self, _role: FontRole, ch: char) -> f32 {
        match ch {
            '①' => 1.6,
            '※' | '│' | 'あ' => 2.0,
            _ => 1.0,
        }
    }

    fn set_font_spec(&mut self, _role: FontRole, _spec: FontSpec) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyphs_over_one_and_a_half_cells_take_two() {
        assert_eq!(glyph_cells(1.0), 1);
        assert_eq!(glyph_cells(1.5), 1);
        assert_eq!(glyph_cells(1.51), 2);
        assert_eq!(glyph_cells(2.0), 2);
        assert_eq!(glyph_cells(0.0), 1);
    }
}
