use super::{DefaultColors, HlTable};
use crate::{
    protocol::{FloatAnchor, GridLineCell, ModeInfo, PopupmenuItem, RedrawEvent},
    rpc::decode_nvim_ext_id,
};
use gui_platform::FontRole;
use rmpv::Value;
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GridCell {
    pub text: String,
    pub hl_id: u64,
    pub is_wide_continuation: bool,
}

impl Default for GridCell {
    fn default() -> Self {
        Self {
            text: " ".into(),
            hl_id: 0,
            is_wide_continuation: false,
        }
    }
}

/// The column under `x` pixels from the left edge of a row drawn with
/// `cell_w` wide cells, clamped to the row. The right half of a double-width
/// character (Neovim sends `["あ", ""]`) maps to its head column.
pub fn col_at_x(cells: &[GridCell], x: f32, cell_w: f32) -> usize {
    let last = cells.len().saturating_sub(1);
    // `as` saturates: NaN and negative positions land on column 0.
    let col = ((x / cell_w.max(1.0)) as usize).min(last);
    if cells.get(col).is_some_and(|c| c.is_wide_continuation) {
        col.saturating_sub(1)
    } else {
        col
    }
}

/// Per-window metadata the runtime-lua SDK reports, used to pick a font and
/// keep embedded browser panes below any Neovim winbar.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowMeta {
    pub winid: i64,
    pub buftype: String,
    pub winbar: bool,
}

impl WindowMeta {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            winid: decode_nvim_ext_id(&value["winid"])?,
            buftype: value["buftype"].as_str()?.into(),
            winbar: value["winbar"].as_bool().unwrap_or(false),
        })
    }

    /// `[font.terminal]` for terminal buffers, `[font.ui]` for special
    /// buffers (help, quickfix, plugin panels), `[font.editor]` otherwise.
    fn font_role(&self) -> FontRole {
        match self.buftype.as_str() {
            "terminal" => FontRole::Terminal,
            "" | "acwrite" => FontRole::Editor,
            _ => FontRole::Ui,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WinPos {
    pub win: i64,
    pub start_row: u32,
    pub start_col: u32,
    pub width: u32,
    pub height: u32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct WinFloatPos {
    pub win: i64,
    pub anchor: FloatAnchor,
    pub anchor_grid: u64,
    pub anchor_row: f64,
    pub anchor_col: f64,
    pub mouse_enabled: bool,
    pub zindex: i64,
    pub compindex: i64,
    pub screen_row: i64,
    pub screen_col: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct WinExternalPos {
    pub win: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct MsgSetPos {
    pub row: u32,
    pub scrolled: bool,
    pub sep_char: String,
    pub zindex: i64,
    pub compindex: i64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum GridPlacement {
    Root,
    Split(WinPos),
    Float(WinFloatPos),
    External(WinExternalPos),
    Message(MsgSetPos),
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Viewport {
    pub win: i64,
    pub topline: u64,
    pub botline: u64,
    pub curline: u64,
    pub curcol: u64,
    pub line_count: u64,
    pub scroll_delta: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Popupmenu {
    pub items: Vec<PopupmenuItem>,
    pub selected: i64,
    pub row: i64,
    pub col: i64,
    pub grid: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GridCursor {
    pub grid: u64,
    pub row: u32,
    pub col: u32,
}

#[derive(Clone, Debug)]
pub struct Grid {
    pub id: u64,
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<GridCell>,
    pub wraps: Vec<bool>,
    pub dirty_rows: Vec<bool>,
    pub winid: Option<i64>,
    pub font_role: FontRole,
    pub position: GridPlacement,
    pub viewport: Option<Viewport>,
}

impl Grid {
    fn new(id: u64) -> Self {
        Self {
            id,
            cols: 0,
            rows: 0,
            cells: vec![],
            wraps: vec![],
            dirty_rows: vec![],
            winid: None,
            font_role: if id == 1 {
                FontRole::Ui
            } else {
                FontRole::Editor
            },
            position: if id == 1 {
                GridPlacement::Root
            } else {
                GridPlacement::Hidden
            },
            viewport: None,
        }
    }

    pub fn row(&self, row: usize) -> &[GridCell] {
        if row >= self.rows {
            return &[];
        }
        &self.cells[row * self.cols..(row + 1) * self.cols]
    }

    fn resize(&mut self, cols: usize, rows: usize) {
        if (self.cols, self.rows) == (cols, rows) {
            return;
        }
        // Reject implausible remote dimensions before multiplying or allocating.
        if cols == 0 || rows == 0 || cols.saturating_mul(rows) > 4_194_304 {
            return;
        }
        let mut cells = vec![GridCell::default(); rows * cols];
        let retained = cols.min(self.cols);
        for row in 0..rows.min(self.rows) {
            cells[row * cols..row * cols + retained].clone_from_slice(&self.row(row)[..retained]);
        }
        self.cells = cells;
        self.cols = cols;
        self.rows = rows;
        self.wraps.resize(rows, false);
        self.dirty_rows = vec![true; rows];
    }

    fn line(&mut self, row: usize, mut col: usize, cells: Vec<GridLineCell>, wrap: bool) {
        if row >= self.rows || col >= self.cols {
            return;
        }
        let offset = row * self.cols;
        let mut hl_id = if col == 0 {
            0
        } else {
            self.cells[offset + col - 1].hl_id
        };
        for cell in cells {
            hl_id = cell.hl_id.unwrap_or(hl_id);
            let end = col.saturating_add(cell.repeat as usize).min(self.cols);
            let value = GridCell {
                is_wide_continuation: cell.text.is_empty(),
                text: cell.text,
                hl_id,
            };
            self.cells[offset + col..offset + end].fill(value);
            col = end;
            if col == self.cols {
                break;
            }
        }
        self.wraps[row] = wrap;
        self.dirty_rows[row] = true;
    }

    fn scroll(&mut self, rows: Range<usize>, cols: Range<usize>, dy: i32, dx: i32) {
        if rows.end > self.rows || cols.end > self.cols || rows.is_empty() || cols.is_empty() {
            return;
        }
        // Visit destinations opposite the motion, so overlapping source cells
        // are still intact. Exposed cells are blank until the next grid_line.
        for r in rows.clone() {
            let row = if dy < 0 {
                rows.end - 1 - (r - rows.start)
            } else {
                r
            };
            let src_row = row
                .checked_add_signed(dy as isize)
                .filter(|v| rows.contains(v));
            for c in cols.clone() {
                let col = if dx < 0 {
                    cols.end - 1 - (c - cols.start)
                } else {
                    c
                };
                let src_col = col
                    .checked_add_signed(dx as isize)
                    .filter(|v| cols.contains(v));
                let dst = row * self.cols + col;
                match (src_row, src_col) {
                    (Some(y), Some(x)) => self.cells.swap(dst, y * self.cols + x),
                    _ => self.cells[dst] = GridCell::default(),
                }
            }
            if cols == (0..self.cols) {
                self.wraps[row] = src_row.is_some_and(|y| self.wraps[y]);
            }
            self.dirty_rows[row] = true;
        }
    }
}

#[derive(Default)]
pub struct GridManager {
    pub grids: HashMap<u64, Grid>,
    pub windows: HashMap<i64, WindowMeta>,
    pub hl_table: HlTable,
    pub cursor: Option<GridCursor>,
    pub popupmenu: Option<Popupmenu>,
    pub mode: String,
    pub mode_idx: usize,
    pub cursor_style_enabled: bool,
    pub styles: Vec<ModeInfo>,
    pub pending_restart: Option<(String, Value)>,
    /// Rows changed at the most recent flush, grouped by grid ID.
    pub changed_rows: HashMap<u64, Vec<usize>>,
    pending: Vec<RedrawEvent>,
}

impl GridManager {
    pub fn font_role_for_grid(&self, grid_id: u64) -> FontRole {
        self.grids
            .get(&grid_id)
            .map_or(FontRole::Editor, |g| g.font_role)
    }

    pub fn has_winbar(&self, winid: i64) -> bool {
        self.windows.get(&winid).is_some_and(|w| w.winbar)
    }

    pub fn apply_grid_snapshot(&mut self, windows: Vec<WindowMeta>) {
        self.windows = windows.into_iter().map(|w| (w.winid, w)).collect();
    }

    pub fn apply_win_meta(&mut self, meta: WindowMeta) {
        self.windows.insert(meta.winid, meta);
    }

    pub fn apply_win_closed(&mut self, winid: i64) {
        self.windows.remove(&winid);
        for grid in self.grids.values_mut().filter(|g| g.winid == Some(winid)) {
            grid.winid = None;
            grid.viewport = None;
            if grid.id != 1 {
                grid.position = GridPlacement::Hidden;
            }
        }
    }

    /// Give every grid the font of what it shows: the default grid (tabline,
    /// statuslines, command line) and message grids use the UI font, window
    /// grids follow their window's buffer. Returns true when a role changed.
    pub fn classify(&mut self) -> bool {
        let mut changed = false;
        for grid in self.grids.values_mut() {
            let role = if grid.id == 1 || matches!(grid.position, GridPlacement::Message(_)) {
                FontRole::Ui
            } else {
                grid.winid
                    .and_then(|id| self.windows.get(&id))
                    .map_or(FontRole::Editor, WindowMeta::font_role)
            };
            if role != grid.font_role {
                grid.font_role = role;
                grid.dirty_rows.fill(true);
                changed = true;
            }
        }
        changed
    }

    /// Accept the payload of one runtime-lua notification for this connection.
    pub fn apply_lua_notification(
        &mut self,
        generation: u64,
        method: &str,
        payload: &Value,
    ) -> bool {
        if payload["generation"].as_u64() != Some(generation) {
            return false;
        }
        match method {
            "vima_grid_snapshot" => {
                let Some(windows) = payload["windows"].as_array() else {
                    return false;
                };
                let Some(snapshot) = windows
                    .iter()
                    .map(WindowMeta::from_value)
                    .collect::<Option<Vec<_>>>()
                else {
                    return false;
                };
                self.apply_grid_snapshot(snapshot);
            }
            "vima_win_meta" => {
                let Some(meta) = WindowMeta::from_value(payload) else {
                    return false;
                };
                self.apply_win_meta(meta);
            }
            "vima_win_closed" => {
                let Some(id) = decode_nvim_ext_id(&payload["winid"]) else {
                    return false;
                };
                self.apply_win_closed(id);
            }
            _ => return false,
        }
        true
    }

    /// Stage changes so even a partial redraw split across RPC notifications
    /// is never presented half-applied. Returns true when the caller can
    /// present a committed frame.
    pub fn apply_event(&mut self, event: RedrawEvent) -> bool {
        match event {
            RedrawEvent::Flush => {
                self.flush();
                true
            }
            RedrawEvent::Restart {
                listen_addr,
                chan_config,
            } => {
                // A final flush isn't guaranteed. Keep accepting input until EOF.
                self.pending_restart = Some((listen_addr, chan_config));
                false
            }
            event => {
                self.pending.push(event);
                false
            }
        }
    }

    pub fn has_pending_redraw(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn flush(&mut self) {
        let mut pending = std::mem::take(&mut self.pending);
        for event in pending.drain(..) {
            self.commit(event);
        }
        self.pending = pending;
        self.classify();
        self.take_dirty_rows();
    }

    /// Move the dirty rows of every grid into `changed_rows`.
    pub fn take_dirty_rows(&mut self) {
        self.changed_rows.clear();
        for grid in self.grids.values_mut() {
            let rows: Vec<usize> = grid
                .dirty_rows
                .iter()
                .enumerate()
                .filter_map(|(row, &dirty)| dirty.then_some(row))
                .collect();
            if !rows.is_empty() {
                grid.dirty_rows.fill(false);
                self.changed_rows.insert(grid.id, rows);
            }
        }
    }

    fn grid_mut(&mut self, id: u64) -> &mut Grid {
        self.grids.entry(id).or_insert_with(|| Grid::new(id))
    }

    fn place(&mut self, id: u64, win: Option<i64>, placement: GridPlacement) {
        let g = self.grid_mut(id);
        if g.winid != win {
            g.viewport = None;
        }
        g.winid = win;
        g.position = placement;
    }

    fn commit(&mut self, event: RedrawEvent) {
        use RedrawEvent as E;
        match event {
            E::GridResize {
                grid,
                width,
                height,
            } => self.grid_mut(grid).resize(width as usize, height as usize),
            E::DefaultColorsSet { fg, bg, sp } => {
                self.hl_table.defaults = DefaultColors { fg, bg, sp };
                for grid in self.grids.values_mut() {
                    grid.dirty_rows.fill(true);
                }
            }
            E::HlAttrDefine { id, attr } => {
                if self.hl_table.attr(id) != attr {
                    self.hl_table.define(id, attr);
                    for grid in self.grids.values_mut().filter(|g| g.cols != 0) {
                        for (row, dirty) in
                            grid.cells.chunks_exact(grid.cols).zip(&mut grid.dirty_rows)
                        {
                            if !*dirty && row.iter().any(|cell| cell.hl_id == id) {
                                *dirty = true;
                            }
                        }
                    }
                }
            }
            E::HlGroupSet { name, hl_id } => {
                self.hl_table.groups.insert(name, hl_id);
            }
            E::GridLine {
                grid,
                row,
                col_start,
                cells,
                wrap,
            } => {
                if let Some(g) = self.grids.get_mut(&grid) {
                    g.line(row as usize, col_start as usize, cells, wrap);
                }
            }
            E::GridClear { grid } => {
                if let Some(g) = self.grids.get_mut(&grid) {
                    g.cells.fill(GridCell::default());
                    g.wraps.fill(false);
                    g.dirty_rows.fill(true);
                }
            }
            E::GridDestroy { grid } => {
                self.grids.remove(&grid);
                if self.cursor.is_some_and(|c| c.grid == grid) {
                    self.cursor = None;
                }
                if self.popupmenu.as_ref().is_some_and(|p| p.grid == grid) {
                    self.popupmenu = None;
                }
            }
            E::GridCursorGoto { grid, row, col } => {
                self.cursor = Some(GridCursor { grid, row, col });
            }
            E::GridScroll {
                grid,
                top,
                bot,
                left,
                right,
                rows,
                cols,
            } => {
                if let Some(g) = self.grids.get_mut(&grid) {
                    g.scroll(
                        top as usize..bot as usize,
                        left as usize..right as usize,
                        rows,
                        cols,
                    );
                }
            }
            E::ModeInfoSet {
                cursor_style_enabled,
                styles,
            } => {
                self.cursor_style_enabled = cursor_style_enabled;
                self.styles = styles;
            }
            E::ModeChange { mode, mode_idx } => {
                self.mode = mode;
                self.mode_idx = mode_idx;
            }
            // 'guifont' is handled by the session before staging.
            E::OptionSet { .. } => {}
            E::WinPos {
                grid,
                win,
                start_row,
                start_col,
                width,
                height,
            } => self.place(
                grid,
                Some(win),
                GridPlacement::Split(WinPos {
                    win,
                    start_row,
                    start_col,
                    width,
                    height,
                }),
            ),
            E::WinFloatPos {
                grid,
                win,
                anchor,
                anchor_grid,
                anchor_row,
                anchor_col,
                mouse_enabled,
                zindex,
                compindex,
                screen_row,
                screen_col,
            } => self.place(
                grid,
                Some(win),
                GridPlacement::Float(WinFloatPos {
                    win,
                    anchor,
                    anchor_grid,
                    anchor_row,
                    anchor_col,
                    mouse_enabled,
                    zindex,
                    compindex,
                    screen_row,
                    screen_col,
                }),
            ),
            E::WinExternalPos { grid, win } => self.place(
                grid,
                Some(win),
                GridPlacement::External(WinExternalPos { win }),
            ),
            E::WinHide { grid } => {
                if let Some(g) = self.grids.get_mut(&grid) {
                    g.position = GridPlacement::Hidden;
                }
            }
            E::WinClose { grid } => {
                if let Some(g) = self.grids.get_mut(&grid) {
                    g.position = GridPlacement::Hidden;
                    g.winid = None;
                    g.viewport = None;
                }
            }
            E::MsgSetPos {
                grid,
                row,
                scrolled,
                sep_char,
                zindex,
                compindex,
            } => {
                if grid != 0 {
                    self.place(
                        grid,
                        None,
                        GridPlacement::Message(MsgSetPos {
                            row,
                            scrolled,
                            sep_char,
                            zindex,
                            compindex,
                        }),
                    );
                }
            }
            E::WinExtmark { .. } => {} // Handled by the session before staging.
            E::WinViewport {
                grid,
                win,
                topline,
                botline,
                curline,
                curcol,
                line_count,
                scroll_delta,
            } => {
                let g = self.grid_mut(grid);
                g.winid = Some(win);
                g.viewport = Some(Viewport {
                    win,
                    topline,
                    botline,
                    curline,
                    curcol,
                    line_count,
                    scroll_delta,
                });
            }
            E::PopupmenuShow {
                items,
                selected,
                row,
                col,
                grid,
            } => {
                self.popupmenu = Some(Popupmenu {
                    items,
                    selected,
                    row,
                    col,
                    grid,
                })
            }
            E::PopupmenuSelect { selected } => {
                if let Some(p) = &mut self.popupmenu {
                    p.selected = selected;
                }
            }
            E::PopupmenuHide => self.popupmenu = None,
            E::Flush | E::Restart { .. } => unreachable!("handled during staging"),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use RedrawEvent as E;

    fn meta(winid: i64, buftype: &str) -> WindowMeta {
        WindowMeta {
            winid,
            buftype: buftype.into(),
            winbar: false,
        }
    }

    fn apply(m: &mut GridManager, e: E) -> bool {
        m.apply_event(e)
    }

    fn flush(m: &mut GridManager) {
        assert!(apply(m, E::Flush));
    }

    fn line(grid: u64, row: u32, col_start: u32, texts: &[&str]) -> E {
        E::GridLine {
            grid,
            row,
            col_start,
            wrap: false,
            cells: texts
                .iter()
                .enumerate()
                .map(|(i, &s)| GridLineCell {
                    text: s.into(),
                    hl_id: (i == 0).then_some(5),
                    repeat: 1,
                })
                .collect(),
        }
    }

    fn split(m: &mut GridManager, grid: u64, win: i64, start_col: u32) {
        apply(
            m,
            E::GridResize {
                grid,
                width: 6,
                height: 3,
            },
        );
        apply(
            m,
            E::WinPos {
                grid,
                win,
                start_row: 0,
                start_col,
                width: 6,
                height: 3,
            },
        );
        apply(m, line(grid, 0, 0, &["A", "①", "あ", "", "B"]));
    }

    fn text(m: &GridManager, grid: u64, row: usize) -> String {
        m.grids[&grid]
            .row(row)
            .iter()
            .map(|c| c.text.as_str())
            .collect()
    }

    fn cells(texts: &[&str]) -> Vec<GridCell> {
        texts
            .iter()
            .map(|t| GridCell {
                text: (*t).into(),
                hl_id: 0,
                is_wide_continuation: t.is_empty(),
            })
            .collect()
    }

    #[test]
    fn x_maps_to_columns_by_integer_division() {
        let row = cells(&["A", "あ", "", "B"]);
        for (x, col) in [
            (0.0, 0),
            (9.9, 0),
            (10.0, 1),
            (19.9, 1),
            (20.0, 1), // right half of あ -> its head
            (29.9, 1),
            (30.0, 3),
            (39.9, 3),
            (500.0, 3), // past the row: last column
            (-5.0, 0),
            (f32::NAN, 0),
        ] {
            assert_eq!(col_at_x(&row, x, 10.0), col, "x={x}");
        }
        assert_eq!(col_at_x(&[], 15.0, 10.0), 0);
    }

    #[test]
    fn partial_update_scroll_and_resize_commit_at_flush() {
        let mut m = GridManager::default();
        split(&mut m, 2, 1000, 0);
        flush(&mut m);
        assert_eq!(text(&m, 2, 0), "A①あB ");
        assert!(m.grids[&2].row(0)[3].is_wide_continuation);
        // The grid_line inherits hl 5 from its first cell.
        assert_eq!(m.grids[&2].row(0)[3].hl_id, 5);
        assert_eq!(m.changed_rows[&2], [0, 1, 2]);
        apply(&mut m, line(2, 0, 1, &["a"]));
        // Staged, not committed, until the flush.
        assert_eq!(m.grids[&2].row(0)[1].text, "①");
        flush(&mut m);
        assert_eq!(text(&m, 2, 0), "AaあB ");
        assert_eq!(m.changed_rows[&2], [0]);
        flush(&mut m);
        assert!(m.changed_rows.is_empty());
        apply(&mut m, line(2, 1, 0, &["x", "y"]));
        apply(
            &mut m,
            E::GridScroll {
                grid: 2,
                top: 0,
                bot: 2,
                left: 0,
                right: 6,
                rows: 1,
                cols: 0,
            },
        );
        flush(&mut m);
        assert_eq!(m.changed_rows[&2], [0, 1]);
        assert_eq!(&text(&m, 2, 0)[..2], "xy");
        assert_eq!(m.grids[&2].row(1)[1], GridCell::default());
        apply(
            &mut m,
            E::GridResize {
                grid: 2,
                width: 5,
                height: 2,
            },
        );
        flush(&mut m);
        assert_eq!(m.changed_rows[&2], [0, 1]);
        assert_eq!(text(&m, 2, 0), "xy   ");
    }

    #[test]
    fn grids_take_the_font_of_their_buffer() {
        let mut m = GridManager::default();
        split(&mut m, 2, 1000, 0);
        split(&mut m, 3, 1001, 6);
        apply(
            &mut m,
            E::GridResize {
                grid: 1,
                width: 12,
                height: 4,
            },
        );
        flush(&mut m);
        // Before Lua reports the windows, window grids use the editor font.
        assert_eq!(m.font_role_for_grid(1), FontRole::Ui);
        assert_eq!(m.font_role_for_grid(2), FontRole::Editor);
        assert_eq!(m.font_role_for_grid(3), FontRole::Editor);
        m.apply_grid_snapshot(vec![meta(1000, ""), meta(1001, "terminal")]);
        assert!(m.classify());
        assert!(!m.classify(), "an unchanged classification is no change");
        assert_eq!(m.font_role_for_grid(3), FontRole::Terminal);
        m.take_dirty_rows();
        assert_eq!(m.changed_rows.keys().collect::<Vec<_>>(), [&3]);
        m.apply_win_meta(meta(1000, "help"));
        m.apply_win_meta(meta(1001, "acwrite"));
        flush(&mut m);
        assert_eq!(m.font_role_for_grid(2), FontRole::Ui);
        assert_eq!(m.font_role_for_grid(3), FontRole::Editor);
        // A message grid always uses the UI font.
        apply(
            &mut m,
            E::MsgSetPos {
                grid: 3,
                row: 2,
                scrolled: false,
                sep_char: String::new(),
                zindex: 200,
                compindex: 0,
            },
        );
        flush(&mut m);
        assert_eq!(m.font_role_for_grid(3), FontRole::Ui);
        m.apply_win_closed(1000);
        assert_eq!(m.grids[&2].winid, None);
        assert_eq!(m.grids[&2].position, GridPlacement::Hidden);
        assert!(m.classify());
        assert_eq!(m.font_role_for_grid(2), FontRole::Editor);
        apply(&mut m, E::GridDestroy { grid: 3 });
        flush(&mut m);
        assert!(!m.grids.contains_key(&3));
    }

    #[test]
    fn scroll_subrectangle_repeat_and_inherited_highlights() {
        let mut m = GridManager::default();
        apply(
            &mut m,
            E::GridResize {
                grid: 1,
                width: 5,
                height: 2,
            },
        );
        apply(
            &mut m,
            E::GridLine {
                grid: 1,
                row: 0,
                col_start: 0,
                wrap: true,
                cells: vec![
                    GridLineCell {
                        text: "A".into(),
                        hl_id: Some(4),
                        repeat: 2,
                    },
                    GridLineCell {
                        text: "B".into(),
                        hl_id: None,
                        repeat: 3,
                    },
                ],
            },
        );
        apply(
            &mut m,
            E::GridScroll {
                grid: 1,
                top: 0,
                bot: 2,
                left: 1,
                right: 4,
                rows: -1,
                cols: -1,
            },
        );
        flush(&mut m);
        assert_eq!(text(&m, 1, 0), "A   B");
        assert_eq!(text(&m, 1, 1), "  AB ");
        assert_eq!(m.grids[&1].row(1)[3].hl_id, 4);
        apply(&mut m, E::GridClear { grid: 1 });
        flush(&mut m);
        assert!(m.grids[&1].cells.iter().all(|c| *c == GridCell::default()));
    }

    #[test]
    fn zero_repeat_cell_ends_the_line_without_rejecting_it() {
        // Neovim 0.13 ends some grid_line calls with `[" ", 0, 0]`.
        let mut m = GridManager::default();
        apply(
            &mut m,
            E::GridResize {
                grid: 1,
                width: 4,
                height: 1,
            },
        );
        apply(
            &mut m,
            E::GridLine {
                grid: 1,
                row: 0,
                col_start: 0,
                wrap: false,
                cells: vec![
                    GridLineCell {
                        text: "S".into(),
                        hl_id: Some(2),
                        repeat: 2,
                    },
                    GridLineCell {
                        text: " ".into(),
                        hl_id: Some(0),
                        repeat: 0,
                    },
                ],
            },
        );
        flush(&mut m);
        assert_eq!(text(&m, 1, 0), "SS  ");
    }

    #[test]
    fn highlight_changes_mark_only_rows_that_use_them() {
        let mut m = GridManager::default();
        split(&mut m, 2, 10, 0);
        apply(&mut m, line(2, 1, 0, &["z"]));
        apply(
            &mut m,
            E::GridCursorGoto {
                grid: 2,
                row: 2,
                col: 0,
            },
        );
        flush(&mut m);
        // Moving the cursor needs no row redraw: the cursor is drawn on top.
        apply(
            &mut m,
            E::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 1,
            },
        );
        flush(&mut m);
        assert!(m.changed_rows.is_empty());
        assert_eq!(m.cursor.map(|c| (c.row, c.col)), Some((0, 1)));
        // Row 1 starts with hl 5 too; row 2 does not use it.
        apply(
            &mut m,
            E::HlAttrDefine {
                id: 5,
                attr: super::super::HlAttr {
                    reverse: true,
                    ..Default::default()
                },
            },
        );
        flush(&mut m);
        assert_eq!(m.changed_rows[&2], [0, 1]);
        apply(
            &mut m,
            E::DefaultColorsSet {
                fg: 1,
                bg: 2,
                sp: 3,
            },
        );
        flush(&mut m);
        assert_eq!(m.changed_rows[&2], [0, 1, 2]);
    }

    #[test]
    fn lua_notifications_need_the_current_generation() {
        let mut m = GridManager::default();
        split(&mut m, 2, 10, 0);
        flush(&mut m);
        let payload = Value::Map(vec![
            ("generation".into(), 2.into()),
            ("winid".into(), 10.into()),
            ("buftype".into(), "terminal".into()),
        ]);
        assert!(!m.apply_lua_notification(1, "vima_win_meta", &payload));
        assert!(m.windows.is_empty());
        assert!(m.apply_lua_notification(2, "vima_win_meta", &payload));
        assert!(m.classify());
        assert_eq!(m.font_role_for_grid(2), FontRole::Terminal);
        let snapshot = Value::Map(vec![
            ("generation".into(), 2.into()),
            (
                "windows".into(),
                Value::Array(vec![Value::Map(vec![
                    ("winid".into(), 10.into()),
                    ("buftype".into(), "".into()),
                ])]),
            ),
        ]);
        assert!(m.apply_lua_notification(2, "vima_grid_snapshot", &snapshot));
        assert!(m.classify());
        assert_eq!(m.font_role_for_grid(2), FontRole::Editor);
        let closed = Value::Map(vec![
            ("generation".into(), 2.into()),
            ("winid".into(), 10.into()),
        ]);
        assert!(m.apply_lua_notification(2, "vima_win_closed", &closed));
        assert!(m.windows.is_empty());
        assert!(!m.apply_lua_notification(2, "vima_unknown", &closed));
        let broken = Value::Map(vec![("generation".into(), 2.into())]);
        assert!(!m.apply_lua_notification(2, "vima_win_meta", &broken));
    }

    #[test]
    fn placement_popup_and_restart_lifecycle() {
        let mut m = GridManager::default();
        split(&mut m, 2, 1000, 0);
        apply(&mut m, E::WinExternalPos { grid: 2, win: 1000 });
        apply(
            &mut m,
            E::PopupmenuShow {
                items: vec![],
                selected: -1,
                row: 1,
                col: 1,
                grid: 2,
            },
        );
        apply(&mut m, E::PopupmenuSelect { selected: 0 });
        flush(&mut m);
        assert!(matches!(m.grids[&2].position, GridPlacement::External(_)));
        assert_eq!(m.popupmenu.as_ref().unwrap().selected, 0);
        apply(&mut m, E::PopupmenuHide);
        apply(&mut m, E::WinHide { grid: 2 });
        flush(&mut m);
        assert!(m.popupmenu.is_none());
        assert_eq!(m.grids[&2].winid, Some(1000));
        apply(&mut m, E::WinClose { grid: 2 });
        flush(&mut m);
        assert_eq!(m.grids[&2].winid, None);
        let chan_config = Value::Map(vec![("detach".into(), false.into())]);
        apply(
            &mut m,
            E::Restart {
                listen_addr: "//./pipe/nvim.1.0".into(),
                chan_config: chan_config.clone(),
            },
        );
        assert_eq!(
            m.pending_restart,
            Some(("//./pipe/nvim.1.0".into(), chan_config))
        );
    }
}
