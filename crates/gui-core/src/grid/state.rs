use super::{DefaultColors, HlTable, RowLayout, WidthEnvState, WidthPolicy, compute_row_layout};
use crate::{
    config::ElasticConfig,
    protocol::{FloatAnchor, GridLineCell, ModeInfo, PopupmenuItem, RedrawEvent},
    rpc::decode_nvim_ext_id,
};
use gui_platform::{DpiScale, FontMetrics, FontRole};
use rmpv::Value;
use std::collections::HashMap;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GridKind {
    Editor,
    Terminal,
    Ui,
    #[default]
    Unknown,
}

impl GridKind {
    fn font_role(self) -> FontRole {
        match self {
            Self::Terminal => FontRole::Terminal,
            Self::Ui => FontRole::Ui,
            Self::Editor | Self::Unknown => FontRole::Editor,
        }
    }
}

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

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WindowMeta {
    pub winid: i64,
    pub bufnr: i64,
    pub buftype: String,
    pub filetype: String,
    pub is_float: bool,
    pub is_external: bool,
    pub tabpage: i64,
}

impl WindowMeta {
    pub fn from_value(value: &Value) -> Option<Self> {
        Some(Self {
            winid: decode_nvim_ext_id(&value["winid"])?,
            bufnr: decode_nvim_ext_id(&value["bufnr"])?,
            buftype: value["buftype"].as_str()?.into(),
            filetype: value["filetype"].as_str()?.into(),
            is_float: value["is_float"].as_bool().unwrap_or(false),
            is_external: value["is_external"].as_bool().unwrap_or(false),
            tabpage: decode_nvim_ext_id(&value["tabpage"]).unwrap_or_default(),
        })
    }

    fn kind(&self) -> GridKind {
        match self.buftype.as_str() {
            "terminal" => GridKind::Terminal,
            "" | "acwrite" => GridKind::Editor,
            _ => GridKind::Ui,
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
    pub row_layouts: Vec<RowLayout>,
    pub winid: Option<i64>,
    pub kind: GridKind,
    pub position: GridPlacement,
    pub strict_mono_override: Option<bool>,
    pub viewport: Option<Viewport>,
    selections: HashMap<usize, Range<usize>>,
    elastic: bool,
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
            row_layouts: vec![],
            winid: None,
            kind: GridKind::Unknown,
            position: if id == 1 {
                GridPlacement::Root
            } else {
                GridPlacement::Hidden
            },
            strict_mono_override: None,
            viewport: None,
            selections: HashMap::new(),
            elastic: false,
        }
    }

    pub fn row(&self, row: usize) -> &[GridCell] {
        if row >= self.rows {
            return &[];
        }
        &self.cells[row * self.cols..(row + 1) * self.cols]
    }

    pub fn set_selection(&mut self, row: usize, cols: Option<Range<usize>>) {
        if row >= self.rows || self.selections.get(&row) == cols.as_ref() {
            return;
        }
        if let Some(cols) = cols {
            self.selections.insert(row, cols);
        } else {
            self.selections.remove(&row);
        }
        self.dirty_rows[row] = true;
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
        self.row_layouts.resize_with(rows, RowLayout::default);
        self.dirty_rows = vec![true; rows];
        self.selections.retain(|&row, _| row < rows);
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
    pub options: HashMap<String, Value>,
    pub pending_restart: Option<(String, Value)>,
    pub width_env: WidthEnvState,
    pub config: ElasticConfig,
    pub multigrid: bool,
    /// Rows recomputed at the most recent flush, grouped by grid ID.
    pub changed_rows: HashMap<u64, Vec<usize>>,
    pub width_policy: WidthPolicy,
    pending: Vec<RedrawEvent>,
    metrics: Option<(f32, DpiScale)>,
    body_rows: Option<Range<usize>>,
    whitespace_absorption: bool,
}

impl GridManager {
    pub fn new(config: ElasticConfig, multigrid: bool) -> Self {
        Self {
            config,
            multigrid,
            ..Default::default()
        }
    }

    pub fn font_role_for_grid(&self, grid_id: u64) -> FontRole {
        self.grids
            .get(&grid_id)
            .map_or(FontRole::Editor, |g| g.kind.font_role())
    }

    pub fn apply_grid_snapshot(&mut self, windows: Vec<WindowMeta>) {
        self.windows = windows.into_iter().map(|w| (w.winid, w)).collect();
        self.classify();
    }

    pub fn apply_win_meta(&mut self, meta: WindowMeta) {
        self.windows.insert(meta.winid, meta);
        self.classify();
    }

    pub fn apply_win_closed(&mut self, winid: i64) {
        self.windows.remove(&winid);
        for grid in self.grids.values_mut().filter(|g| g.winid == Some(winid)) {
            grid.winid = None;
            grid.viewport = None;
            grid.strict_mono_override = None;
            if grid.id != 1 {
                grid.position = GridPlacement::Hidden;
            }
        }
        self.classify();
    }

    pub fn apply_width_env(&mut self, env: WidthEnvState) {
        self.width_env = env;
    }

    pub fn set_strict_mono(&mut self, grid_id: u64, strict: Option<bool>) {
        if let Some(grid) = self.grids.get_mut(&grid_id) {
            grid.strict_mono_override = strict;
        }
    }

    pub fn set_filetype_strict_mono(&mut self, ft: String, strict: Option<bool>) {
        self.width_policy.set_filetype_strict_mono(ft, strict);
    }

    /// Supply the known text-only interval when a single-grid host has custom
    /// tabline, winbar, statusline or command-area dimensions.
    pub fn set_body_rows(&mut self, rows: Option<Range<usize>>) {
        if rows != self.body_rows {
            self.body_rows = rows;
            if let Some(root) = self.grids.get_mut(&1) {
                root.dirty_rows.fill(true);
            }
        }
    }

    /// Also call after changing font specs without changing DPI or base width.
    pub fn invalidate_layouts(&mut self) {
        for grid in self.grids.values_mut() {
            grid.dirty_rows.fill(true);
        }
    }

    fn classify(&mut self) {
        for grid in self.grids.values_mut() {
            if grid.id == 1 {
                // A snapshot lists every window. Without independent grids, only
                // a single unambiguous editing area is eligible for expansion.
                grid.winid = if !self.multigrid && self.windows.len() == 1 {
                    self.windows
                        .values()
                        .next()
                        .filter(|w| !w.is_float && !w.is_external)
                        .map(|w| w.winid)
                } else {
                    None
                };
            }
            let kind = if (grid.id == 1 && self.multigrid)
                || matches!(grid.position, GridPlacement::Message(_))
            {
                GridKind::Ui
            } else {
                grid.winid
                    .and_then(|id| self.windows.get(&id))
                    .map_or(GridKind::Unknown, WindowMeta::kind)
            };
            if kind != grid.kind {
                grid.kind = kind;
                grid.dirty_rows.fill(true);
            }
        }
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
        let winid = decode_nvim_ext_id(&payload["winid"]);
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
                let Some(id) = winid else { return false };
                self.apply_win_closed(id);
            }
            "vima_width_env" => {
                let (Some(ambiwidth), Some(count)) = (
                    payload["ambiwidth"].as_str(),
                    payload["cellwidths_count"].as_u64(),
                ) else {
                    return false;
                };
                self.apply_width_env(WidthEnvState {
                    ambiwidth: ambiwidth.into(),
                    cellwidths_count: count as usize,
                });
            }
            "vima_strict_mono" => {
                let enabled = payload["enabled"].as_bool();
                match payload["scope"].as_str() {
                    Some("filetype") => {
                        let Some(ft) = payload["filetype"].as_str() else {
                            return false;
                        };
                        let current = self.width_policy.strict_mono(None, ft, &self.config);
                        self.set_filetype_strict_mono(ft.into(), Some(enabled.unwrap_or(!current)));
                    }
                    Some("grid") => {
                        let Some(win) = winid else { return false };
                        let Some(grid) = self.grids.values().find(|g| g.winid == Some(win)) else {
                            return false;
                        };
                        let ft = self.windows.get(&win).map_or("", |w| w.filetype.as_str());
                        let current = self.width_policy.strict_mono(
                            grid.strict_mono_override,
                            ft,
                            &self.config,
                        );
                        self.set_strict_mono(grid.id, Some(enabled.unwrap_or(!current)));
                    }
                    _ => return false,
                }
            }
            _ => return false,
        }
        true
    }

    /// Stage changes so even a partial redraw split across RPC notifications
    /// cannot expose new cells with the previous frame's hit-test boundaries.
    /// Returns true when the caller can present a committed frame.
    pub fn apply_event(
        &mut self,
        event: RedrawEvent,
        fonts: &mut dyn FontMetrics,
        cell_w: f32,
        dpi: DpiScale,
    ) -> bool {
        match event {
            RedrawEvent::Flush => {
                self.flush(fonts, cell_w, dpi);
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

    fn body_rows_range(&self) -> Range<usize> {
        self.body_rows.clone().unwrap_or_else(|| {
            let option = |name: &str, default: u64| {
                self.options
                    .get(name)
                    .and_then(Value::as_u64)
                    .unwrap_or(default)
            };
            let tabline = usize::from(option("showtabline", 1) == 2);
            let winbar = usize::from(
                self.options
                    .get("winbar")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
            );
            let status = usize::from(option("laststatus", 2) >= 2);
            let cmdheight = option("cmdheight", 1).max(1) as usize;
            let rows = self.grids.get(&1).map_or(0, |g| g.rows);
            tabline + winbar..rows.saturating_sub(status).saturating_sub(cmdheight)
        })
    }

    fn sync_layout_params(&mut self, cell_w: f32, dpi: DpiScale) {
        if self.metrics != Some((cell_w, dpi))
            || self.whitespace_absorption != self.config.whitespace_absorption
        {
            self.metrics = Some((cell_w, dpi));
            self.whitespace_absorption = self.config.whitespace_absorption;
            self.invalidate_layouts();
        }
    }

    fn recompute_dirty_layouts(
        &mut self,
        fonts: &mut dyn FontMetrics,
        cell_w: f32,
        dpi: DpiScale,
        only_if_layout_changed: bool,
    ) {
        let body = self.body_rows_range();
        for grid in self.grids.values_mut() {
            let ft = grid
                .winid
                .and_then(|id| self.windows.get(&id))
                .map_or("", |w| w.filetype.as_str());
            let elastic = self.width_policy.should_use_elastic(
                grid.kind,
                grid.strict_mono_override,
                ft,
                &self.config,
                &self.width_env,
            );
            if elastic != grid.elastic {
                grid.elastic = elastic;
                grid.dirty_rows.fill(true);
            }
            let cursor = self.cursor.filter(|c| c.grid == grid.id);
            for row in 0..grid.rows {
                if !grid.dirty_rows[row] {
                    continue;
                }
                let allow = elastic && (grid.id != 1 || body.contains(&row));
                let layout = compute_row_layout(
                    grid.row(row),
                    &self.hl_table,
                    fonts,
                    grid.kind.font_role(),
                    cell_w,
                    dpi,
                    allow,
                    cursor
                        .filter(|c| c.row as usize == row)
                        .map(|c| c.col as usize),
                    grid.selections.get(&row).cloned(),
                    self.whitespace_absorption,
                );
                let changed = !only_if_layout_changed || grid.row_layouts[row] != layout;
                grid.row_layouts[row] = layout;
                grid.dirty_rows[row] = false;
                if changed {
                    self.changed_rows.entry(grid.id).or_default().push(row);
                }
            }
        }
    }

    pub fn flush(&mut self, fonts: &mut dyn FontMetrics, cell_w: f32, dpi: DpiScale) {
        let mut pending = std::mem::take(&mut self.pending);
        for event in pending.drain(..) {
            self.commit(event);
        }
        self.pending = pending;
        self.classify();
        self.sync_layout_params(cell_w, dpi);
        self.changed_rows.clear();
        self.recompute_dirty_layouts(fonts, cell_w, dpi, false);
    }

    /// Reclassify grids and recompute affected layouts after Lua metadata
    /// notifications without flushing staged redraw events. Returns true when
    /// any grid's font role or row boundaries changed.
    pub fn flush_lua_changes(
        &mut self,
        fonts: &mut dyn FontMetrics,
        cell_w: f32,
        dpi: DpiScale,
    ) -> bool {
        let old_roles: HashMap<u64, FontRole> = self
            .grids
            .iter()
            .map(|(&id, g)| (id, g.kind.font_role()))
            .collect();
        self.classify();
        self.sync_layout_params(cell_w, dpi);
        self.changed_rows.clear();
        self.recompute_dirty_layouts(fonts, cell_w, dpi, true);
        let role_changed = self
            .grids
            .iter()
            .any(|(id, g)| old_roles.get(id).copied() != Some(g.kind.font_role()));
        !self.changed_rows.is_empty() || role_changed
    }

    fn grid_mut(&mut self, id: u64) -> &mut Grid {
        if id != 1 {
            self.multigrid = true;
        }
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

    fn set_cursor(&mut self, next: Option<GridCursor>) {
        if self.cursor == next {
            return;
        }
        for c in [self.cursor, next].into_iter().flatten() {
            if let Some(dirty) = self
                .grids
                .get_mut(&c.grid)
                .and_then(|g| g.dirty_rows.get_mut(c.row as usize))
            {
                *dirty = true;
            }
        }
        self.cursor = next;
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
                self.invalidate_layouts();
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
                    self.set_cursor(None);
                }
                if self.popupmenu.as_ref().is_some_and(|p| p.grid == grid) {
                    self.popupmenu = None;
                }
            }
            E::GridCursorGoto { grid, row, col } => {
                self.set_cursor(Some(GridCursor { grid, row, col }))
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
            E::OptionSet { name, value } => {
                if name == "ambiwidth"
                    && let Some(aw) = value.as_str()
                {
                    self.width_env.ambiwidth = aw.to_owned();
                }
                if name == "guifont" || name == "guifontwide" {
                    self.invalidate_layouts();
                }
                if matches!(
                    name.as_str(),
                    "showtabline" | "winbar" | "laststatus" | "cmdheight"
                ) && let Some(root) = self.grids.get_mut(&1)
                {
                    root.dirty_rows.fill(true);
                }
                self.options.insert(name, value);
            }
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
                    g.strict_mono_override = None;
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
    use gui_platform::MockFontMetrics;

    fn meta(winid: i64, buftype: &str) -> WindowMeta {
        WindowMeta {
            winid,
            bufnr: winid + 1,
            buftype: buftype.into(),
            filetype: "rust".into(),
            ..Default::default()
        }
    }

    fn apply(m: &mut GridManager, e: E) -> bool {
        m.apply_event(e, &mut MockFontMetrics, 10., DpiScale::DEFAULT)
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

    fn layout(m: &GridManager, id: u64, row: usize) -> &RowLayout {
        &m.grids[&id].row_layouts[row]
    }

    #[test]
    fn t1_partial_update_scroll_and_resize_commit_atomically() {
        let mut m = GridManager::default();
        m.apply_win_meta(meta(1000, ""));
        split(&mut m, 2, 1000, 0);
        flush(&mut m);
        assert_eq!(&layout(&m, 2, 0).col_x[..6], &[0., 10., 26., 36., 46., 56.]);
        assert_eq!(m.grids[&2].row(0)[3].hl_id, 5);
        apply(&mut m, line(2, 0, 1, &["a"]));
        assert_eq!(m.grids[&2].row(0)[1].text, "①");
        assert_eq!(layout(&m, 2, 0).col_to_x(2), 26.);
        flush(&mut m);
        assert_eq!(layout(&m, 2, 0).col_to_x(2), 20.);
        assert_eq!(m.changed_rows[&2], [0]);
        flush(&mut m);
        assert!(m.changed_rows.is_empty());
        apply(&mut m, line(2, 1, 0, &["A", "①", "あ", "", "B"]));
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
        assert_eq!(layout(&m, 2, 0).col_to_x(4), 46.);
        assert_eq!(layout(&m, 2, 1).col_to_x(4), 40.);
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
        assert_eq!(layout(&m, 2, 0).col_x, [0., 10., 20., 30., 40., 50.]);
        assert_eq!(m.grids[&2].row(0)[4].text, "B");
        m.flush(&mut MockFontMetrics, 15., DpiScale::from_dpi(144));
        assert_eq!(m.changed_rows[&2], [0, 1]);
        assert_eq!(layout(&m, 2, 0).col_to_x(4), 60.);
    }

    #[test]
    fn t2_editor_and_terminal_policies_and_metadata_changes() {
        let mut m = GridManager::new(Default::default(), true);
        split(&mut m, 2, 1000, 0);
        split(&mut m, 3, 1001, 6);
        flush(&mut m);
        assert_eq!(m.grids[&2].kind, GridKind::Unknown);
        assert!(!layout(&m, 2, 0).is_elastic);
        m.apply_grid_snapshot(vec![meta(1000, ""), meta(1001, "terminal")]);
        flush(&mut m);
        assert!(layout(&m, 2, 0).is_elastic);
        assert_eq!(m.font_role_for_grid(3), FontRole::Terminal);
        assert_eq!(layout(&m, 3, 0).col_x, [0., 10., 20., 30., 40., 50., 60.]);
        assert!(m.grids[&3].row(0)[3].is_wide_continuation);
        assert_eq!(layout(&m, 3, 0).x_to_col(35., m.grids[&3].row(0)), Some(2));
        m.set_strict_mono(2, Some(true));
        m.set_strict_mono(3, Some(false));
        flush(&mut m);
        assert!(!layout(&m, 2, 0).is_elastic);
        assert!(!layout(&m, 3, 0).is_elastic);
        assert!(!m.changed_rows.contains_key(&3));
        m.set_strict_mono(2, Some(false));
        flush(&mut m);
        assert!(layout(&m, 2, 0).is_elastic);
        for (env, reason) in [
            (
                WidthEnvState {
                    ambiwidth: "double".into(),
                    cellwidths_count: 0,
                },
                "ambiwidth=double",
            ),
            (
                WidthEnvState {
                    cellwidths_count: 1,
                    ..Default::default()
                },
                "setcellwidths()",
            ),
        ] {
            m.apply_width_env(env);
            flush(&mut m);
            assert!(m.width_env.env_violation_reason().unwrap().contains(reason));
            assert!(!layout(&m, 2, 0).is_elastic);
            assert!(m.config.enabled);
        }
        m.apply_width_env(Default::default());
        m.apply_win_meta(meta(1000, "terminal"));
        m.apply_win_meta(meta(1001, ""));
        flush(&mut m);
        assert_eq!(m.font_role_for_grid(2), FontRole::Terminal);
        assert!(!layout(&m, 2, 0).is_elastic);
        assert!(layout(&m, 3, 0).is_elastic);
        m.apply_win_closed(1000);
        assert_eq!(m.grids[&2].winid, None);
        apply(&mut m, E::GridDestroy { grid: 3 });
        flush(&mut m);
        assert!(!m.grids.contains_key(&3));
    }

    #[test]
    fn shared_root_reserves_ui_and_disables_mixed_layout() {
        let mut m = GridManager::default();
        m.apply_win_meta(meta(10, ""));
        apply(
            &mut m,
            E::GridResize {
                grid: 1,
                width: 6,
                height: 4,
            },
        );
        for r in 0..4 {
            apply(&mut m, line(1, r, 0, &["①"]));
        }
        flush(&mut m);
        assert!(layout(&m, 1, 0).is_elastic);
        assert!(!layout(&m, 1, 2).is_elastic);
        assert!(!layout(&m, 1, 3).is_elastic);
        m.set_body_rows(Some(1..2));
        flush(&mut m);
        assert!(!layout(&m, 1, 0).is_elastic);
        assert!(layout(&m, 1, 1).is_elastic);
        m.apply_win_meta(meta(11, ""));
        flush(&mut m);
        assert!(!layout(&m, 1, 1).is_elastic);
        m.apply_win_meta(meta(11, "terminal"));
        m.set_strict_mono(1, Some(false));
        flush(&mut m);
        assert!(!layout(&m, 1, 1).is_elastic);
        m.apply_win_closed(10);
        flush(&mut m);
        assert_eq!(m.font_role_for_grid(1), FontRole::Terminal);
        assert!(!layout(&m, 1, 1).is_elastic);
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
        let g = &m.grids[&1];
        assert_eq!(
            g.row(0).iter().map(|c| c.text.as_str()).collect::<String>(),
            "A   B"
        );
        assert_eq!(
            g.row(1).iter().map(|c| c.text.as_str()).collect::<String>(),
            "  AB "
        );
        assert_eq!(g.row(1)[3].hl_id, 4);
        apply(&mut m, E::GridClear { grid: 1 });
        flush(&mut m);
        assert!(m.grids[&1].cells.iter().all(|c| *c == GridCell::default()));
    }

    #[test]
    fn cursor_selection_and_color_invalidate_affected_rows() {
        let mut m = GridManager::default();
        m.apply_win_meta(meta(10, ""));
        split(&mut m, 2, 10, 0);
        apply(
            &mut m,
            E::GridCursorGoto {
                grid: 2,
                row: 0,
                col: 5,
            },
        );
        flush(&mut m);
        assert!(!layout(&m, 2, 0).is_elastic);
        apply(
            &mut m,
            E::GridCursorGoto {
                grid: 2,
                row: 1,
                col: 0,
            },
        );
        flush(&mut m);
        assert!(layout(&m, 2, 0).is_elastic);
        m.grids.get_mut(&2).unwrap().set_selection(0, Some(5..6));
        flush(&mut m);
        assert!(!layout(&m, 2, 0).is_elastic);
        m.grids.get_mut(&2).unwrap().set_selection(0, None);
        apply(&mut m, line(2, 0, 5, &[" "]));
        flush(&mut m);
        assert!(layout(&m, 2, 0).is_elastic);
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
        assert!(!layout(&m, 2, 0).is_elastic);
        assert_eq!(m.changed_rows[&2], [0]);
    }

    #[test]
    fn lua_generation_and_filetype_precedence() {
        let mut m = GridManager::default();
        split(&mut m, 2, 10, 0);
        let payload = Value::Map(vec![
            ("generation".into(), 2.into()),
            ("winid".into(), 10.into()),
            ("bufnr".into(), 5.into()),
            ("filetype".into(), "csv".into()),
            ("buftype".into(), "".into()),
        ]);
        assert!(!m.apply_lua_notification(1, "vima_win_meta", &payload));
        assert!(m.windows.is_empty());
        assert!(m.apply_lua_notification(2, "vima_win_meta", &payload));
        flush(&mut m);
        assert!(!layout(&m, 2, 0).is_elastic);
        let toggle = |scope: &str| {
            Value::Map(vec![
                ("generation".into(), 2.into()),
                ("winid".into(), 10.into()),
                ("filetype".into(), "csv".into()),
                ("scope".into(), scope.into()),
            ])
        };
        assert!(m.apply_lua_notification(2, "vima_strict_mono", &toggle("filetype")));
        flush(&mut m);
        assert!(layout(&m, 2, 0).is_elastic);
        assert!(m.apply_lua_notification(2, "vima_strict_mono", &toggle("grid")));
        flush(&mut m);
        assert!(!layout(&m, 2, 0).is_elastic);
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

    #[test]
    fn flush_lua_changes_reclassifies_elastic_and_terminal_without_redraw() {
        let mut m = GridManager::default();
        let mut fonts = MockFontMetrics;
        split(&mut m, 2, 10, 0);
        apply(&mut m, line(2, 0, 0, &["A", "①", "B"]));
        flush(&mut m);
        // Before Lua classification arrives, grid 2 is Unknown -> strict mono.
        assert!(!layout(&m, 2, 0).is_elastic);
        assert_eq!(m.font_role_for_grid(2), FontRole::Editor);

        // Classifying as Editor flips row 0 to elastic via flush_lua_changes alone.
        let editor_snap = Value::Map(vec![
            ("generation".into(), 1.into()),
            (
                "windows".into(),
                Value::Array(vec![Value::Map(vec![
                    ("winid".into(), 10.into()),
                    ("bufnr".into(), 1.into()),
                    ("buftype".into(), "".into()),
                    ("filetype".into(), "text".into()),
                ])]),
            ),
        ]);
        assert!(m.apply_lua_notification(1, "vima_grid_snapshot", &editor_snap));
        assert!(m.flush_lua_changes(&mut fonts, 10.0, DpiScale::DEFAULT));
        assert!(layout(&m, 2, 0).is_elastic);
        assert_eq!(m.changed_rows[&2], [0, 1, 2]);

        // Repeating the identical snapshot produces no redundant changes.
        assert!(!m.flush_lua_changes(&mut fonts, 10.0, DpiScale::DEFAULT));

        // Reclassifying an ASCII-only grid to Terminal still triggers role change.
        split(&mut m, 3, 20, 0);
        apply(&mut m, line(3, 0, 0, &["hi"]));
        m.apply_win_meta(meta(20, ""));
        flush(&mut m);
        let term_meta = Value::Map(vec![
            ("generation".into(), 1.into()),
            ("winid".into(), 20.into()),
            ("bufnr".into(), 2.into()),
            ("buftype".into(), "terminal".into()),
            ("filetype".into(), "".into()),
        ]);
        assert!(m.apply_lua_notification(1, "vima_win_meta", &term_meta));
        assert!(m.flush_lua_changes(&mut fonts, 10.0, DpiScale::DEFAULT));
        assert_eq!(m.font_role_for_grid(3), FontRole::Terminal);
    }
}
