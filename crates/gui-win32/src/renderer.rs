use crate::{
    dcomp::{GraphicsContext, StagedLayers, WindowSurface},
    dwrite::DirectWriteShaper,
};
use gui_core::{
    grid::ResolvedColors,
    input::{GridSurface, SurfaceLayer},
    session::{BannerAction, BannerKind, RenderSnapshot, StatusBanner},
};
use gui_platform::*;
use std::collections::{HashMap, hash_map::Entry};
use windows::Win32::Graphics::{
    Direct2D::{Common::*, *},
    DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
};
use windows_core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

fn rect(x: f32, y: f32, width: f32, height: f32) -> RectF {
    RectF {
        x,
        y,
        width,
        height,
    }
}
fn bounds(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.right(),
        bottom: r.bottom(),
    }
}
fn point(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}
fn rgb(v: u32) -> Color {
    Color::from_rgb_u32(v)
}
fn rgba(c: Color) -> D2D1_COLOR_F {
    let [r, g, b, a] = c.to_rgba_f32();
    D2D1_COLOR_F { r, g, b, a }
}

#[derive(Default)]
pub struct OverlayInfo {
    pub visible: bool,
    pub candidate: Option<CandidateExclusionRect>,
    pub buttons: Vec<(BannerAction, RectF)>,
}

#[derive(Clone, Copy, Default)]
pub struct Damage {
    pub base: bool,
    pub overlay: bool,
}
impl Damage {
    pub const ALL: Self = Self {
        base: true,
        overlay: true,
    };
    pub fn any(self) -> bool {
        self.base || self.overlay
    }
}

// Core geometry (surfaces, popup menu) uses the main monitor's metrics.
// Scale it and its inverse for a detached HWND on another monitor.
#[derive(Clone, Copy)]
pub struct View {
    pub id: WindowId,
    pub size: SizeU,
    pub cell: CellMetrics,
    sx: f32,
    sy: f32,
}
impl View {
    pub fn new(id: WindowId, size: SizeU, cell: CellMetrics, source: CellMetrics) -> Self {
        Self {
            id,
            size,
            cell,
            sx: cell.cell_width / source.cell_width.max(1.),
            sy: cell.line_height / source.line_height.max(1.),
        }
    }
    fn transform(self, r: RectF) -> RectF {
        rect(
            r.x * self.sx,
            r.y * self.sy,
            r.width * self.sx,
            r.height * self.sy,
        )
    }
    pub fn to_core(self, x: f32, y: f32) -> (f32, f32) {
        (x / self.sx, y / self.sy)
    }
    /// Physical pixels per core pixel on each axis.
    pub fn scale(self) -> (f32, f32) {
        (self.sx, self.sy)
    }
}

pub struct Frame<'a> {
    pub snapshot: &'a RenderSnapshot,
    pub view: View,
    pub preedit: &'a PreeditState,
    pub banner: Option<&'a StatusBanner>,
}
impl Frame<'_> {
    fn surfaces(&self, overlay: bool) -> impl Iterator<Item = &GridSurface> {
        self.snapshot
            .window_grids
            .get(&self.view.id)
            .into_iter()
            .flatten()
            .filter_map(|grid| self.snapshot.surfaces.iter().find(|s| s.grid_id == *grid))
            .filter(move |s| (s.layer == SurfaceLayer::Float) == overlay)
    }
    fn has_popup(&self) -> bool {
        self.snapshot
            .popupmenu
            .as_ref()
            .is_some_and(|p| p.window_id == self.view.id)
    }
    fn has_preedit(&self) -> bool {
        self.preedit.active && self.preedit.target_window == self.view.id
    }
    pub fn needs_overlay(&self) -> bool {
        self.surfaces(true).next().is_some()
            || self.has_popup()
            || self.has_preedit()
            || self.banner.is_some()
    }
}

pub struct Renderer {
    pub fonts: DirectWriteShaper,
    dc: ID2D1DeviceContext,
    brushes: HashMap<u32, ID2D1SolidColorBrush>,
    dotted: ID2D1StrokeStyle,
}

fn dotted_stroke(ctx: &GraphicsContext) -> Result<ID2D1StrokeStyle> {
    let props = D2D1_STROKE_STYLE_PROPERTIES {
        dashStyle: D2D1_DASH_STYLE_DOT,
        dashCap: D2D1_CAP_STYLE_ROUND,
        miterLimit: 10.,
        ..Default::default()
    };
    unsafe {
        ctx.factory
            .cast::<ID2D1Factory>()?
            .CreateStrokeStyle(&props, None)
    }
}

impl Renderer {
    pub fn new(ctx: &GraphicsContext, fonts: DirectWriteShaper) -> Result<Self> {
        Ok(Self {
            fonts,
            dc: ctx.dc.clone(),
            brushes: HashMap::new(),
            dotted: dotted_stroke(ctx)?,
        })
    }
    /// Draw with another device's context from now on. Brushes and the
    /// stroke style belong to the old device/factory; DirectWrite fonts and
    /// shaping caches are device-independent and stay.
    pub fn rebind(&mut self, ctx: &GraphicsContext) -> Result<()> {
        let dotted = dotted_stroke(ctx)?;
        self.brushes.clear();
        self.dc = ctx.dc.clone();
        self.dotted = dotted;
        Ok(())
    }
    fn brush<'a>(
        dc: &ID2D1DeviceContext,
        cache: &'a mut HashMap<u32, ID2D1SolidColorBrush>,
        c: Color,
    ) -> Result<&'a ID2D1SolidColorBrush> {
        let key = u32::from_be_bytes([c.r, c.g, c.b, c.a]);
        Ok(match cache.entry(key) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(unsafe { dc.CreateSolidColorBrush(&rgba(c), None)? }),
        })
    }
    fn fill(&mut self, r: RectF, c: Color) -> Result<()> {
        let b = Self::brush(&self.dc, &mut self.brushes, c)?;
        unsafe {
            self.dc.FillRectangle(&bounds(r), b);
        }
        Ok(())
    }
    fn border(&mut self, r: RectF, c: Color) -> Result<()> {
        let b = Self::brush(&self.dc, &mut self.brushes, c)?;
        unsafe {
            self.dc.DrawRectangle(&bounds(r), b, 1., None);
        }
        Ok(())
    }
    fn clip(&mut self, r: RectF, draw: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        unsafe {
            self.dc
                .PushAxisAlignedClip(&bounds(r), D2D1_ANTIALIAS_MODE_ALIASED);
        }
        let result = draw(self);
        unsafe {
            self.dc.PopAxisAlignedClip();
        }
        result
    }
    fn line(&mut self, r: RectF, c: Color, dotted: bool) -> Result<()> {
        let b = Self::brush(&self.dc, &mut self.brushes, c)?;
        unsafe {
            self.dc.DrawLine(
                point(r.x, r.y),
                point(r.right(), r.y),
                b,
                r.height,
                dotted.then_some(&self.dotted),
            );
        }
        Ok(())
    }
    fn glyph(
        &mut self,
        origin: Vector2,
        text: &str,
        role: FontRole,
        style: FontStyle,
        dpi: DpiScale,
        fg: Color,
    ) -> Result<f32> {
        let Some(run) = self.fonts.shape_cluster(role, style, text, dpi) else {
            return Ok(0.);
        };
        if text != " " {
            let brush = Self::brush(&self.dc, &mut self.brushes, fg)?;
            run.with_run(|run| unsafe {
                self.dc
                    .DrawGlyphRun(origin, run, None, brush, DWRITE_MEASURING_MODE_NATURAL)
            });
        }
        Ok(run.total_advance)
    }
    /// Draw a grid glyph within `room` px from `origin`: one wider than that is
    /// scaled down uniformly about (`origin.X`, `mid_y`) to fit.
    #[allow(clippy::too_many_arguments)]
    fn fitted_glyph(
        &mut self,
        origin: Vector2,
        text: &str,
        role: FontRole,
        style: FontStyle,
        dpi: DpiScale,
        fg: Color,
        room: f32,
        mid_y: f32,
    ) -> Result<()> {
        let Some(run) = self.fonts.shape_cluster(role, style, text, dpi) else {
            return Ok(());
        };
        let brush = Self::brush(&self.dc, &mut self.brushes, fg)?;
        let advance = run.total_advance;
        if advance <= room + 0.5 {
            run.with_run(|run| unsafe {
                self.dc
                    .DrawGlyphRun(origin, run, None, brush, DWRITE_MEASURING_MODE_NATURAL)
            });
            return Ok(());
        }
        let scale = room / advance;
        let mut base = Matrix3x2::identity();
        unsafe { self.dc.GetTransform(&mut base) };
        let fit = Matrix3x2::scale_around(scale, scale, point(origin.X, mid_y));
        unsafe { self.dc.SetTransform(&(fit * base)) };
        run.with_run(|run| unsafe {
            self.dc
                .DrawGlyphRun(origin, run, None, brush, DWRITE_MEASURING_MODE_NATURAL)
        });
        unsafe { self.dc.SetTransform(&base) };
        Ok(())
    }
    fn label(&mut self, r: RectF, text: &str, cell: CellMetrics, fg: Color) -> Result<()> {
        self.clip(r, |this| {
            let mut x = r.x;
            for ch in text.chars() {
                if x >= r.right() {
                    break;
                }
                let mut buf = [0; 4];
                x += this.glyph(
                    point(x, r.y + cell.baseline),
                    ch.encode_utf8(&mut buf),
                    FontRole::Ui,
                    FontStyle::default(),
                    cell.dpi,
                    fg,
                )?;
            }
            Ok(())
        })
    }

    fn decorations(&mut self, r: RectF, cell: CellMetrics, c: ResolvedColors) -> Result<()> {
        let y = (r.y + cell.underline_position).min(r.bottom() - 1.);
        if c.underline || c.underdouble || c.underdotted || c.underdashed {
            self.line(
                rect(r.x, y, r.width, cell.underline_thickness),
                c.sp,
                c.underdotted || c.underdashed,
            )?;
            if c.underdouble {
                self.line(rect(r.x, y - 2., r.width, 1.), c.sp, false)?;
            }
        }
        if c.undercurl {
            let b = Self::brush(&self.dc, &mut self.brushes, c.sp)?;
            let mut x = r.x;
            let mut up = true;
            while x < r.right() {
                let end = (x + 2.).min(r.right());
                let offset = if up { 1. } else { -1. };
                unsafe {
                    self.dc
                        .DrawLine(point(x, y - offset), point(end, y + offset), b, 1., None);
                }
                x = end;
                up = !up;
            }
        }
        if c.strikethrough {
            self.line(rect(r.x, r.y + r.height * 0.55, r.width, 1.), c.fg, false)?;
        }
        Ok(())
    }

    fn grid(&mut self, f: &Frame, s: &GridSurface) -> Result<()> {
        let snap = f.snapshot;
        let Some(grid) = snap.grids.get(&s.grid_id) else {
            return Ok(());
        };
        let area = f.view.transform(s.rect);
        let cell = f.view.cell;
        let float = s.layer == SurfaceLayer::Float;
        self.clip(area, |this| {
            for row in 0..grid.rows {
                let cells = grid.row(row);
                let y = area.y + row as f32 * cell.line_height;
                if y + cell.line_height <= 0. || y >= f.view.size.height as f32 {
                    continue;
                }
                let x = |col: usize| area.x + col as f32 * cell.cell_width;
                let span = |a, b| rect(x(a), y, x(b) - x(a), cell.line_height);
                let bg = |id| {
                    let c = snap.hl_table.resolve(id);
                    if float {
                        c.bg.with_alpha(((100 - u32::from(c.blend.min(100))) * 255 / 100) as u8)
                    } else {
                        c.bg
                    }
                };
                let mut start = 0;
                while start < cells.len() {
                    let color = bg(cells[start].hl_id);
                    let mut end = start + 1;
                    while end < cells.len()
                        && (cells[end].hl_id == cells[start].hl_id || bg(cells[end].hl_id) == color)
                    {
                        end += 1;
                    }
                    this.fill(span(start, end), color)?;
                    start = end;
                }
                for (col, c) in cells.iter().enumerate() {
                    if c.is_wide_continuation || c.text.is_empty() {
                        continue;
                    }
                    let colors = snap.hl_table.resolve(c.hl_id);
                    let style = FontStyle {
                        bold: colors.bold,
                        italic: colors.italic,
                    };
                    let wide = cells
                        .get(col + 1)
                        .is_some_and(|next| next.is_wide_continuation);
                    let r = span(col, col + 1 + usize::from(wide));
                    if c.text != " " {
                        // A glyph wider than its cells (a Nerd Font icon is
                        // 1em in a 1-cell slot) may overhang the next cell only
                        // when that cell is blank, as terminals do; otherwise it
                        // is scaled down to its own cells instead of covering
                        // the next character (a quote, a 'listchars' dot).
                        let next_blank =
                            !wide && cells.get(col + 1).is_some_and(|next| next.text == " ");
                        let room = if next_blank {
                            span(col, col + 2).width
                        } else {
                            r.width
                        };
                        this.fitted_glyph(
                            point(r.x, y + cell.baseline),
                            &c.text,
                            grid.font_role,
                            style,
                            cell.dpi,
                            colors.fg,
                            room,
                            y + cell.line_height / 2.,
                        )?;
                    }
                    this.decorations(r, cell, colors)?;
                }
                if let Some(cursor) = snap
                    .cursor
                    .filter(|cur| cur.grid == grid.id && cur.row as usize == row)
                    && let Some(c) = cells.get(cursor.col as usize)
                {
                    let col = cursor.col as usize;
                    let wide = cells
                        .get(col + 1)
                        .is_some_and(|next| next.is_wide_continuation);
                    let mut r = span(col, col + 1 + usize::from(wide));
                    let info = snap
                        .mode_info
                        .get(snap.mode_idx)
                        .filter(|_| snap.cursor_style_enabled);
                    let pct = info.map_or(25, |m| m.cell_percentage.clamp(1, 100)) as f32 / 100.;
                    let (fg, bg) = if let Some(m) = info.filter(|m| m.attr_id != 0) {
                        let hl = snap.hl_table.resolve(m.attr_id);
                        (hl.fg, hl.bg)
                    } else {
                        let hl = snap.hl_table.resolve(c.hl_id);
                        (hl.bg, hl.fg)
                    };
                    match info.map(|m| m.cursor_shape.as_str()) {
                        Some("vertical") => {
                            r.width = (span(col, col + 1).width * pct).round().max(1.);
                        }
                        Some("horizontal") => {
                            let h = (r.height * pct).round().max(1.);
                            r.y = r.bottom() - h;
                            r.height = h;
                        }
                        _ => {
                            this.fill(r, bg)?;
                            if !c.is_wide_continuation && c.text != " " {
                                let hl = snap.hl_table.attr(c.hl_id);
                                this.clip(r, |this| {
                                    this.fitted_glyph(
                                        point(r.x, y + cell.baseline),
                                        &c.text,
                                        grid.font_role,
                                        FontStyle {
                                            bold: hl.bold,
                                            italic: hl.italic,
                                        },
                                        cell.dpi,
                                        fg,
                                        r.width,
                                        y + cell.line_height / 2.,
                                    )
                                })?;
                            }
                            continue;
                        }
                    }
                    this.fill(r, bg)?;
                }
            }
            Ok(())
        })?;
        if float {
            self.border(area, rgb(snap.default_colors.fg).with_alpha(90))?;
        }
        Ok(())
    }

    fn popup(&mut self, f: &Frame) -> Result<()> {
        let snap = f.snapshot;
        let (Some(menu), Some(items)) = (&snap.popupmenu, &snap.popupmenu_items) else {
            return Ok(());
        };
        let panel = f.view.transform(menu.rect);
        let cell = f.view.cell;
        let colors = |group: &str, fallback: u32| {
            snap.hl_table
                .groups
                .get(group)
                .map(|id| {
                    let c = snap.hl_table.resolve(*id);
                    (c.bg, c.fg)
                })
                .unwrap_or((rgb(fallback), rgb(0xffffff)))
        };
        let normal = colors("Pmenu", 0x252935);
        let selected = colors("PmenuSel", 0x345ba1);
        self.fill(panel, normal.0)?;
        for (i, item) in items
            .items
            .iter()
            .enumerate()
            .skip(menu.first_item)
            .take(menu.item_count)
        {
            let r = rect(
                panel.x,
                panel.y + (i - menu.first_item) as f32 * cell.line_height,
                panel.width,
                cell.line_height,
            );
            let (bg, fg) = if items.selected == i as i64 {
                selected
            } else {
                normal
            };
            self.fill(r, bg)?;
            self.label(
                r,
                &format!(" {} {} {}", item.word, item.kind, item.menu),
                cell,
                fg,
            )?;
        }
        self.border(panel, normal.1.with_alpha(128))
    }

    fn preedit(&mut self, f: &Frame) -> Result<Option<CandidateExclusionRect>> {
        let p = f.preedit;
        let snap = f.snapshot;
        let Some(cursor) = snap.cursor.filter(|c| c.grid == p.target_grid) else {
            return Ok(None);
        };
        let Some(surface) = snap
            .surfaces
            .iter()
            .find(|s| s.grid_id == cursor.grid && s.window_id == f.view.id)
        else {
            return Ok(None);
        };
        let Some(grid) = snap.grids.get(&cursor.grid) else {
            return Ok(None);
        };
        let cell = f.view.cell;
        let h = cell.line_height;
        let max_w = (f.view.size.width as f32 - 2.).max(1.);
        let origin = f.view.transform(surface.rect);
        let x = origin.x + cursor.col as f32 * cell.cell_width;
        let y = origin.y + cursor.row as f32 * h;
        let role = grid.font_role;
        let style = FontStyle::default();
        let fg = rgb(snap.default_colors.fg);
        let bg = rgb(snap.default_colors.bg);
        let mut lines = vec![(0usize, vec![0f32])];
        let chars: Vec<_> = p.text.chars().collect();
        for (i, &ch) in chars.iter().enumerate() {
            // One cell, or two for a glyph over 1.5 cells (the rule of the
            // automatic cell widths; kana and kanji are two cells anyway).
            let cells = glyph_cells(self.fonts.advance_in_cells(role, ch));
            let w = f32::from(cells) * cell.cell_width;
            let edges = &mut lines.last_mut().unwrap().1;
            let left = *edges.last().unwrap();
            if left > 0. && left + w > max_w {
                lines.push((i, vec![0., w]));
            } else {
                edges.push(left + w);
            }
        }
        let top = y
            .min(f.view.size.height as f32 - h * lines.len() as f32)
            .max(0.);
        let caret_idx = p.cursor_char.min(chars.len());
        let mut caret = RectF::default();
        let mut exclude = None;
        for (i, (start, edges)) in lines.iter().enumerate() {
            let start = *start;
            let end = start + edges.len() - 1;
            let w = edges.last().copied().unwrap_or_default().max(1.);
            let left = if i == 0 { x.min(max_w - w).max(0.) } else { 0. };
            let y = top + i as f32 * h;
            let panel = rect(left, y, w + 1., h);
            self.fill(panel, bg)?;
            self.border(panel, fg.with_alpha(115))?;
            for (ch, dx) in chars[start..end].iter().zip(edges) {
                let mut buf = [0; 4];
                self.glyph(
                    point(left + dx, y + cell.baseline),
                    ch.encode_utf8(&mut buf),
                    role,
                    style,
                    cell.dpi,
                    fg,
                )?;
            }
            if (start..end).contains(&caret_idx) || (end == chars.len() && caret_idx == end) {
                caret = rect(
                    (left + edges[caret_idx - start]).round().min(max_w),
                    y,
                    1.,
                    h,
                );
            }
            for clause in &p.clauses {
                let a = clause.start_char.max(start);
                let b = clause.end_char.min(end);
                if b <= a {
                    continue;
                }
                let x = left + edges[a - start];
                let width = edges[b - start] - edges[a - start];
                if matches!(
                    clause.attr,
                    ClauseAttr::TargetConverted | ClauseAttr::TargetNotConverted
                ) && (exclude.is_none() || (a..=b).contains(&caret_idx))
                {
                    exclude = Some(rect(x, y, width, h));
                }
                let thickness = if clause.attr == ClauseAttr::TargetConverted {
                    2.5
                } else {
                    1.
                };
                self.line(
                    rect(x + 1., y + h - 1.5, (width - 2.).max(0.), thickness),
                    fg,
                    clause.attr == ClauseAttr::Input,
                )?;
            }
        }
        self.fill(caret, fg)?;
        Ok(Some(CandidateExclusionRect {
            caret,
            exclude: exclude.unwrap_or(caret),
        }))
    }

    fn banner(&mut self, view: View, banner: &StatusBanner, info: &mut OverlayInfo) -> Result<()> {
        let cell = view.cell;
        let width = view.size.width as f32;
        let bg = match banner.kind {
            BannerKind::Info => 0x19406b,
            BannerKind::Warning => 0x79510d,
            BannerKind::Error => 0x882636,
        };
        let h = cell.line_height + 10.;
        self.fill(rect(0., 0., width, h), rgb(bg))?;
        let mut right = width;
        for action in banner.actions.iter().rev() {
            let text = match action {
                BannerAction::Retry => "[Retry]",
                BannerAction::Exit => "[Exit]",
            };
            let w = (9. * cell.cell_width).min(width / banner.actions.len() as f32);
            right -= w;
            let button = rect(right, 0., w, h);
            self.fill(button, rgb(0x172032))?;
            self.label(
                rect(right + 4., 5., w - 4., cell.line_height),
                text,
                cell,
                rgb(0xffffff),
            )?;
            info.buttons.push((*action, button));
        }
        if right > 8. {
            self.label(
                rect(8., 5., right - 8., cell.line_height),
                &banner.message,
                cell,
                rgb(0xffffff),
            )?;
        }
        Ok(())
    }

    pub fn render(
        &mut self,
        ctx: &GraphicsContext,
        surface: &mut WindowSurface,
        f: &Frame,
        damage: Damage,
        info: &mut OverlayInfo,
    ) -> Result<bool> {
        let visible = f.needs_overlay();
        let overlay = damage.overlay && (visible || info.visible);
        if visible {
            surface.ensure_overlay(ctx)?;
        }
        if !surface.ready(damage.base, overlay)? {
            return Ok(false);
        }
        if damage.base {
            surface.draw(ctx, false, Self::base_clear(f), || self.paint_base(f))?;
        }
        if overlay {
            *info = OverlayInfo {
                visible,
                ..Default::default()
            };
            surface.draw(ctx, true, D2D1_COLOR_F::default(), || {
                self.paint_overlay(f, info)
            })?;
        }
        Ok(true)
    }

    /// Paint the whole frame into the swap chains a GPU promotion staged
    /// ([`WindowSurface::promote`]): the base and, when the window has one,
    /// the overlay, exactly as [`Renderer::render`] would.
    pub fn render_staged(
        &mut self,
        staged: &mut StagedLayers,
        f: &Frame,
        info: &mut OverlayInfo,
    ) -> Result<()> {
        staged.draw(false, Self::base_clear(f), || self.paint_base(f))?;
        if staged.has_overlay() {
            *info = OverlayInfo {
                visible: f.needs_overlay(),
                ..Default::default()
            };
            staged.draw(true, D2D1_COLOR_F::default(), || {
                self.paint_overlay(f, info)
            })?;
        }
        Ok(())
    }

    fn base_clear(f: &Frame) -> D2D1_COLOR_F {
        rgba(rgb(f.snapshot.default_colors.bg))
    }
    fn paint_base(&mut self, f: &Frame) -> Result<()> {
        for s in f.surfaces(false) {
            self.grid(f, s)?;
        }
        Ok(())
    }
    fn paint_overlay(&mut self, f: &Frame, info: &mut OverlayInfo) -> Result<()> {
        for s in f.surfaces(true) {
            self.grid(f, s)?;
        }
        if f.has_popup() {
            self.popup(f)?;
        }
        if f.has_preedit() {
            info.candidate = self.preedit(f)?;
        }
        if let Some(banner) = f.banner {
            self.banner(f.view, banner, info)?;
        }
        Ok(())
    }
}
