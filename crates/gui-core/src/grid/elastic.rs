use super::{GridCell, GridKind, HlTable};
use crate::config::ElasticConfig;
use gui_platform::{DpiScale, FontMetrics, FontRole, FontStyle, RectF};
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RowLayout {
    pub col_x: Vec<f32>,
    pub is_elastic: bool,
    pub cell_w: f32,
}

impl RowLayout {
    fn mono(cols: usize, cell_w: f32) -> Self {
        Self {
            col_x: (0..=cols).map(|col| col as f32 * cell_w).collect(),
            is_elastic: false,
            cell_w,
        }
    }

    pub fn total_width(&self) -> f32 {
        self.col_x.last().copied().unwrap_or_default()
    }

    pub fn col_to_x(&self, col: usize) -> f32 {
        self.col_x
            .get(col)
            .copied()
            .unwrap_or_else(|| self.total_width())
    }

    pub fn col_rect(
        &self,
        col: usize,
        row: usize,
        line_h: f32,
        is_double_width_head: bool,
    ) -> RectF {
        let x = self.col_to_x(col);
        let end = col.saturating_add(if is_double_width_head { 2 } else { 1 });
        RectF {
            x,
            y: row as f32 * line_h,
            width: self.col_to_x(end) - x,
            height: line_h,
        }
    }

    pub fn x_to_col(&self, x: f32, cells: &[GridCell]) -> Option<usize> {
        if !(0.0..self.total_width()).contains(&x) {
            return None;
        }
        let col = self
            .col_x
            .partition_point(|&boundary| boundary <= x)
            .checked_sub(1)?;
        // Clipped, unused trailing blanks have no complete hit target.
        if self.col_x[col + 1] > (self.col_x.len() - 1) as f32 * self.cell_w + 1e-3 {
            return None;
        }
        if cells.get(col)?.is_wide_continuation {
            col.checked_sub(1)
        } else {
            Some(col)
        }
    }
}

fn absorb_spaces(cells: &[GridCell], edges: &mut [f32], cell_w: f32, excess: f32) {
    let eligible = |i: usize| {
        cells[i].text == " "
            && ((i > 0 && cells[i - 1].text == " ")
                || cells.get(i + 1).is_some_and(|c| c.text == " "))
    };
    let count = (0..cells.len()).filter(|&i| eligible(i)).count();
    if count == 0 {
        return;
    }
    let reduction = (excess / count as f32).min(0.65 * cell_w);
    let mut seen = 0;
    for (i, edge) in edges[1..].iter_mut().enumerate() {
        if eligible(i) {
            seen += 1;
        }
        *edge -= reduction * seen as f32;
    }
}

#[allow(clippy::too_many_arguments)]
pub fn compute_row_layout(
    cells: &[GridCell],
    hl_table: &HlTable,
    fonts: &mut dyn FontMetrics,
    role: FontRole,
    cell_w: f32,
    dpi: DpiScale,
    allow_elastic: bool,
    cursor_col: Option<usize>,
    selection_cols: Option<Range<usize>>,
    whitespace_absorption: bool,
) -> RowLayout {
    let cols = cells.len();
    if !allow_elastic {
        return RowLayout::mono(cols, cell_w);
    }
    let mut col_x = Vec::with_capacity(cols + 1);
    col_x.push(0.0);
    let mut x = 0.0;
    for (i, cell) in cells.iter().enumerate() {
        let wide_head = cells
            .get(i + 1)
            .is_some_and(|next| next.is_wide_continuation || next.text.is_empty());
        let width = if wide_head || cell.is_wide_continuation || cell.text.is_empty() {
            cell_w
        } else {
            let attr = hl_table.attr(cell.hl_id);
            let style = FontStyle {
                bold: attr.bold,
                italic: attr.italic,
            };
            let advance = fonts.measure_cluster_advance(role, style, &cell.text, dpi);
            // Like a terminal, let the glyph overhang into a following blank
            // cell instead of pushing the rest of the row right. Gutter icons
            // (fold/sign/statuscolumn, Nerd Font glyphs ~2 cells wide) are
            // always followed by a blank; shifting only those rows broke the
            // column alignment with the rows above and below.
            let room = if cells.get(i + 1).is_some_and(|next| next.text == " ") {
                cell_w
            } else {
                0.0
            };
            cell_w.max(advance - room)
        };
        x += width;
        col_x.push(x);
    }
    let max_width = cols as f32 * cell_w;
    if x > max_width + 1e-3 {
        if whitespace_absorption {
            absorb_spaces(cells, &mut col_x, cell_w, x - max_width);
        }
        // Blanks of a band that fills the row to the window edge (e.g.
        // 'cursorline', which paints every trailing cell) are unused space:
        // clipping them only shortens a band that stays visible. Requiring
        // the default background here made the cursor line always fall back
        // to mono. A coloured tail that would vanish entirely still blocks.
        let first_clipped = col_x[1..].partition_point(|&x| x <= max_width + 1e-3);
        let fill_hl = cells.last().map(|c| c.hl_id);
        let band_visible = first_clipped
            .checked_sub(1)
            .and_then(|i| cells.get(i))
            .is_some_and(|c| Some(c.hl_id) == fill_hl && c.text == " ");
        for (i, cell) in cells.iter().enumerate().rev() {
            if col_x[i + 1] <= max_width + 1e-3 {
                break;
            }
            // The right half is content too, even though its encoded text is empty.
            if cell.is_wide_continuation
                || (!cell.text.is_empty() && cell.text != " ")
                || (!hl_table.is_default_bg(cell.hl_id)
                    && !(band_visible && Some(cell.hl_id) == fill_hl))
                || cursor_col == Some(i)
                || selection_cols
                    .as_ref()
                    .is_some_and(|range| range.contains(&i))
            {
                return RowLayout::mono(cols, cell_w);
            }
        }
    }
    RowLayout {
        col_x,
        is_elastic: true,
        cell_w,
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WidthEnvState {
    pub ambiwidth: String,
    pub cellwidths_count: usize,
}

impl Default for WidthEnvState {
    fn default() -> Self {
        Self {
            ambiwidth: "single".into(),
            cellwidths_count: 0,
        }
    }
}

impl WidthEnvState {
    pub fn env_violation_reason(&self) -> Option<String> {
        if self.ambiwidth != "single" {
            Some(format!(
                "Strict monospace required because ambiwidth={} (expected single)",
                self.ambiwidth
            ))
        } else if self.cellwidths_count > 0 {
            Some(format!(
                "Strict monospace required because setcellwidths() has {} overrides",
                self.cellwidths_count
            ))
        } else {
            None
        }
    }
}

/// Runtime overrides are independent of the persisted user configuration.
#[derive(Clone, Debug, Default)]
pub struct WidthPolicy {
    filetype_overrides: HashMap<String, bool>,
}

impl WidthPolicy {
    pub fn set_filetype_strict_mono(&mut self, filetype: String, strict: Option<bool>) {
        if let Some(strict) = strict {
            self.filetype_overrides.insert(filetype, strict);
        } else {
            self.filetype_overrides.remove(&filetype);
        }
    }

    /// The preferred mode, independent of temporary environment restrictions.
    pub fn strict_mono(
        &self,
        grid_override: Option<bool>,
        filetype: &str,
        config: &ElasticConfig,
    ) -> bool {
        grid_override
            .or_else(|| self.filetype_overrides.get(filetype).copied())
            .unwrap_or_else(|| {
                !config.enabled || config.strict_mono_filetypes.iter().any(|ft| ft == filetype)
            })
    }

    pub fn should_use_elastic(
        &self,
        grid_kind: GridKind,
        grid_override: Option<bool>,
        filetype: &str,
        config: &ElasticConfig,
        width_env: &WidthEnvState,
    ) -> bool {
        grid_kind == GridKind::Editor
            && width_env.env_violation_reason().is_none()
            && !self.strict_mono(grid_override, filetype, config)
    }
}

pub fn should_use_elastic(
    grid_kind: GridKind,
    grid_override: Option<bool>,
    filetype: &str,
    config: &ElasticConfig,
    width_env: &WidthEnvState,
) -> bool {
    WidthPolicy::default().should_use_elastic(grid_kind, grid_override, filetype, config, width_env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::HlAttr;
    use gui_platform::MockFontMetrics;

    fn row(texts: &[&str]) -> Vec<GridCell> {
        texts
            .iter()
            .map(|&s| GridCell {
                text: s.into(),
                hl_id: 0,
                is_wide_continuation: s.is_empty(),
            })
            .collect()
    }

    fn layout(
        cells: &[GridCell],
        cursor: Option<usize>,
        selection: Option<Range<usize>>,
        absorb: bool,
    ) -> RowLayout {
        let mut table = HlTable::default();
        table.define(
            1,
            HlAttr {
                bg: Some(0x123456),
                ..Default::default()
            },
        );
        compute_row_layout(
            cells,
            &table,
            &mut MockFontMetrics,
            FontRole::Editor,
            10.,
            DpiScale::DEFAULT,
            true,
            cursor,
            selection,
            absorb,
        )
    }

    #[test]
    fn t1_exact_boundaries_wide_hits_and_overflow() {
        let cells = row(&["A", "①", "あ", "", "B", " "]);
        let l = layout(&cells, None, None, false);
        assert!(l.is_elastic);
        assert_eq!(&l.col_x[..6], &[0., 10., 26., 36., 46., 56.]);
        for (x, col) in [
            (-1., None),
            (0., Some(0)),
            (9.9, Some(0)),
            (10., Some(1)),
            (25.9, Some(1)),
            (26., Some(2)),
            (35.9, Some(2)),
            (36., Some(2)),
            (45.9, Some(2)),
            (46., Some(4)),
            (55.9, Some(4)),
            (56., None),
            (66., None),
            (f32::NAN, None),
        ] {
            assert_eq!(l.x_to_col(x, &cells), col, "x={x}");
        }
        assert_eq!(
            l.col_rect(2, 1, 20., true),
            RectF {
                x: 26.,
                y: 20.,
                width: 20.,
                height: 20.
            }
        );
        let tight = layout(&cells[..5], None, None, false);
        assert!(!tight.is_elastic);
        assert_eq!(tight.col_x, [0., 10., 20., 30., 40., 50.]);
        assert_eq!(tight.x_to_col(49.9, &cells[..5]), Some(4));
        assert!(!layout(&cells[..4], None, None, false).is_elastic);
    }

    #[test]
    fn only_unused_blanks_may_clip() {
        let cells = row(&["①", "B", " "]);
        assert!(layout(&cells, None, None, false).is_elastic);
        assert!(!layout(&cells, Some(2), None, false).is_elastic);
        assert!(!layout(&cells, None, Some(2..3), false).is_elastic);
        // A coloured blank inside the clipped tail that is not the row's fill
        // (e.g. a 'colorcolumn' cell) must not be hidden.
        let mut cells = row(&["①", "①", "B", " ", " "]);
        cells[3].hl_id = 1;
        assert!(!layout(&cells, None, None, false).is_elastic);
    }

    #[test]
    fn cursorline_fill_may_clip() {
        // 'cursorline' paints every trailing blank: the cursor row must stay elastic.
        let mut cells = row(&["①", "B", " ", " "]);
        for c in &mut cells[2..] {
            c.hl_id = 1;
        }
        cells[0].hl_id = 1;
        cells[1].hl_id = 1;
        let l = layout(&cells, Some(0), None, false);
        assert!(l.is_elastic);
        assert_eq!(&l.col_x[..3], &[0., 16., 26.]);
    }

    #[test]
    fn overhang_into_following_blank_keeps_columns() {
        // A fold/sign icon followed by a blank must not shift the text after it.
        let cells = row(&["①", " ", "B", "C"]);
        assert_eq!(
            layout(&cells, None, None, false).col_x,
            [0., 10., 20., 30., 40.]
        );
        // Without a blank after it the row still expands (FR-1).
        let cells = row(&["①", "B", " ", " "]);
        assert_eq!(
            layout(&cells, None, None, false).col_x,
            [0., 16., 26., 36., 46.]
        );
    }

    #[test]
    fn space_runs_compress_evenly_and_respect_floor() {
        let cells = row(&["①", "B", " ", " ", "C"]);
        assert_eq!(
            layout(&cells, None, None, true).col_x,
            [0., 16., 26., 33., 40., 50.]
        );
        assert!(!layout(&row(&["①", "B", " ", "C"]), None, None, true).is_elastic);
        assert!(!layout(&row(&["①", "①", "①", "①", " ", " ", "B"]), None, None, true).is_elastic);
    }

    #[test]
    fn width_policy_priority() {
        let env = WidthEnvState::default();
        let config = ElasticConfig::default();
        for kind in [GridKind::Terminal, GridKind::Ui, GridKind::Unknown] {
            assert!(!should_use_elastic(kind, Some(false), "", &config, &env));
        }
        assert!(!should_use_elastic(
            GridKind::Editor,
            None,
            "csv",
            &config,
            &env
        ));
        assert!(should_use_elastic(
            GridKind::Editor,
            Some(false),
            "csv",
            &config,
            &env
        ));
        assert!(!should_use_elastic(
            GridKind::Editor,
            Some(true),
            "rust",
            &config,
            &env
        ));
        assert!(should_use_elastic(
            GridKind::Editor,
            None,
            "rust",
            &config,
            &env
        ));
    }
}
