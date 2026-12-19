//! Cursor shapes share one palette and blink phase per frame. The session
//! badge stays visible even during the off phase.
use super::*;
use gui_core::{protocol::lua_bridge::MulticursorWindow, session::GridSnapshot};

fn contrast(a: Color, b: Color) -> i32 {
    let luma =
        |c: Color| (299 * i32::from(c.r) + 587 * i32::from(c.g) + 114 * i32::from(c.b)) / 1000;
    (luma(a) - luma(b)).abs()
}

fn palette(
    snap: &RenderSnapshot,
    mc: Option<&MulticursorWindow>,
    accent: Color,
) -> Option<(Color, Color)> {
    // Resolve once per grid. Secondary cells may already contain the
    // MCursor background, while the primary has CursorLine underneath.
    snap.cursor_style()
        .filter(|m| m.attr_id != 0)
        .map(|m| {
            let hl = snap.hl_table.resolve(m.attr_id);
            (hl.fg, hl.bg)
        })
        .or_else(|| {
            mc.map(|w| {
                let normal = snap.default_colors;
                let text = w.cursor_text.map(rgb).unwrap_or_else(|| {
                    if contrast(accent, rgb(normal.bg)) >= contrast(accent, rgb(normal.fg)) {
                        rgb(normal.bg)
                    } else {
                        rgb(normal.fg)
                    }
                });
                (text, accent)
            })
        })
}

impl Renderer {
    pub(super) fn cursors(&mut self, f: &Frame, grid: &GridSnapshot, area: RectF) -> Result<()> {
        let snap = f.snapshot;
        let mc = snap.multicursor(grid.winid);
        let primary = snap
            .cursor
            .filter(|c| c.grid == grid.id)
            .map(|c| (c.row as usize, c.col as usize));
        if primary.is_none() && mc.is_none() {
            return Ok(());
        }
        let cell = f.view.cell;
        let accent = rgb(mc.and_then(|w| w.accent).unwrap_or(snap.default_colors.fg));
        if f.cursors_visible {
            let info = snap.cursor_style();
            let pct = info.map_or(25, |m| m.cell_percentage.clamp(1, 100)) as f32 / 100.;
            let palette = palette(snap, mc, accent);
            // Q may put a tracking mark directly under the primary cursor.
            let extra = mc
                .into_iter()
                .flat_map(|w| w.points.iter().copied())
                .filter(|p| Some(*p) != primary);
            for (row, col) in primary.into_iter().chain(extra) {
                let cells = grid.row(row);
                let Some(c) = cells.get(col) else { continue };
                let wide = cells.get(col + 1).is_some_and(|c| c.is_wide_continuation);
                let r = rect(
                    area.x + col as f32 * cell.cell_width,
                    area.y + row as f32 * cell.line_height,
                    cell.cell_width * if wide { 2. } else { 1. },
                    cell.line_height,
                );
                let colors = snap.hl_table.resolve(c.hl_id);
                let (fg, ink) = palette.unwrap_or((colors.bg, colors.fg));
                match info.map(|m| m.cursor_shape.as_str()) {
                    Some("vertical") => self.fill(
                        rect(r.x, r.y, (cell.cell_width * pct).round().max(1.), r.height),
                        ink,
                    )?,
                    Some("horizontal") => {
                        let h = (r.height * pct).round().max(1.);
                        self.fill(rect(r.x, r.bottom() - h, r.width, h), ink)?;
                    }
                    _ => {
                        self.fill(r, ink)?;
                        if mc.is_some() {
                            self.border(
                                rect(r.x + 0.5, r.y + 0.5, r.width - 1., r.height - 1.),
                                fg,
                            )?;
                        }
                        if !c.is_wide_continuation && c.text != " " {
                            self.clip(r, |this| {
                                this.glyph(
                                    point(r.x, r.y + cell.baseline),
                                    &c.text,
                                    grid.font_role,
                                    FontStyle {
                                        bold: colors.bold,
                                        italic: colors.italic,
                                    },
                                    cell.dpi,
                                    fg,
                                )
                                .map(|_| ())
                            })?;
                        }
                    }
                }
            }
        }

        if let Some(mc) = mc {
            self.cursor_badge(f, grid.rows, area, primary, mc, accent)?;
        }
        Ok(())
    }

    fn cursor_badge(
        &mut self,
        f: &Frame,
        rows: usize,
        area: RectF,
        primary: Option<(usize, usize)>,
        mc: &MulticursorWindow,
        accent: Color,
    ) -> Result<()> {
        let cell = f.view.cell;
        let snap = f.snapshot;
        let mut label = format!("{}{}×", if mc.follow { "=" } else { "" }, mc.total);
        if mc.above > 0 {
            label.push_str(&format!(" ↑{}", mc.above));
        }
        if mc.below > 0 {
            label.push_str(&format!(" ↓{}", mc.below));
        }
        let width = (label.chars().count() + 2) as f32 * cell.cell_width;
        if width <= area.width && rows > 1 {
            let x = area.right() - width;
            // Prefer the top right, but never cover an insertion point.
            let overlaps = |col: usize| area.x + (col + 2) as f32 * cell.cell_width > x;
            let free = |row: &usize| {
                !primary.is_some_and(|(r, c)| r == *row && overlaps(c))
                    && !mc.points.iter().any(|&(r, c)| r == *row && overlaps(c))
            };
            let Some(row) = [0, rows - 1].into_iter().find(free) else {
                return Ok(());
            };
            let y = area.y + row as f32 * cell.line_height;
            let badge = rect(x, y, width, cell.line_height);
            let fg = rgb(snap.default_colors.fg);
            let bg = rgb(snap.default_colors.bg);
            self.fill(badge, bg.with_alpha(235))?;
            self.fill(
                rect(x, y, 2., cell.line_height),
                if contrast(accent, bg) < 60 {
                    fg
                } else {
                    accent
                },
            )?;
            self.label(
                rect(
                    x + cell.cell_width,
                    y,
                    width - cell.cell_width,
                    cell.line_height,
                ),
                &label,
                cell,
                fg,
            )?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dcomp::create_d3d11_device;
    use gui_core::config::{FontConfig, GpuPreference};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;

    #[test]
    fn multicursor_blinks_over_cursorline_without_changing_ink() {
        use gui_core::{
            grid::{GridCell, GridCursor, HlAttr},
            protocol::{ModeInfo, lua_bridge::MulticursorWindow},
            session::GridSnapshot,
        };
        use std::sync::Arc;
        let ctx =
            GraphicsContext::from_d3d11(create_d3d11_device(GpuPreference::Warp).unwrap()).unwrap();
        let mut renderer =
            Renderer::new(&ctx, DirectWriteShaper::new(FontConfig::default()).unwrap()).unwrap();
        let mut cell = renderer
            .fonts
            .primary_cell_metrics(FontRole::Editor, DpiScale::from_dpi(96));
        cell.cell_width = 12.;
        cell.line_height = 24.;
        let mut snap = RenderSnapshot {
            cursor: Some(GridCursor {
                grid: 2,
                row: 1,
                col: 0,
            }),
            cursor_style_enabled: true,
            ..Default::default()
        };
        let table = Arc::make_mut(&mut snap.hl_table);
        table.define(
            1,
            HlAttr {
                bg: Some(0x123457),
                ..Default::default()
            },
        );
        table.define(
            2,
            HlAttr {
                bg: Some(0xff1234),
                ..Default::default()
            },
        );
        snap.grids.insert(
            2,
            Arc::new(GridSnapshot {
                id: 2,
                cols: 1,
                rows: 2,
                winid: Some(1000),
                font_role: FontRole::Editor,
                version: 1,
                cells: vec![
                    GridCell::default(),
                    GridCell {
                        hl_id: 1,
                        ..Default::default()
                    },
                ],
            }),
        );
        snap.multicursors = Arc::from([MulticursorWindow {
            win: 1000,
            total: 1,
            above: 0,
            below: 0,
            follow: true,
            accent: Some(0x008888),
            cursor_text: None,
            points: vec![(0, 0)],
        }]);
        let surface = GridSurface {
            grid_id: 2,
            window_id: WindowId::MAIN,
            winid: Some(1000),
            layer: SurfaceLayer::Split,
            rect: rect(0., 0., 12., 48.),
            zindex: 0,
            compindex: 0,
            mouse_enabled: true,
        };
        let size = D2D_SIZE_U {
            width: 12,
            height: 48,
        };
        let bitmap = |options| unsafe {
            ctx.dc
                .CreateBitmap(
                    size,
                    None,
                    0,
                    &D2D1_BITMAP_PROPERTIES1 {
                        pixelFormat: D2D1_PIXEL_FORMAT {
                            format: DXGI_FORMAT_B8G8R8A8_UNORM,
                            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                        },
                        dpiX: 96.,
                        dpiY: 96.,
                        bitmapOptions: options,
                        ..Default::default()
                    },
                )
                .unwrap()
        };
        let target = bitmap(D2D1_BITMAP_OPTIONS_TARGET);
        let staging = bitmap(D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW);
        for (shape, x, y) in [("block", 6, 12), ("vertical", 1, 12), ("horizontal", 6, 22)] {
            snap.mode_info = Arc::new(vec![ModeInfo {
                cursor_shape: shape.into(),
                attr_id: 2,
                cell_percentage: 25,
                ..Default::default()
            }]);
            for visible in [true, false] {
                let frame = Frame {
                    snapshot: &snap,
                    cursors_visible: visible,
                    view: View::new(
                        WindowId::MAIN,
                        SizeU {
                            width: 12,
                            height: 48,
                        },
                        cell,
                        cell,
                    ),
                    preedit: &PreeditState::default(),
                    banner: None,
                    focused_browser: None,
                    browser_hints: vec![],
                };
                unsafe {
                    ctx.dc.SetTarget(&target);
                    ctx.dc.BeginDraw();
                }
                renderer.grid(&frame, &surface).unwrap();
                let pixels = unsafe {
                    ctx.dc.EndDraw(None, None).unwrap();
                    ctx.dc.SetTarget(None);
                    staging.CopyFromBitmap(None, &target, None).unwrap();
                    let mapped = staging.Map(D2D1_MAP_OPTIONS_READ).unwrap();
                    let colors = [y, y + 24].map(|row| {
                        mapped
                            .bits
                            .add((row * mapped.pitch + x * 4) as usize)
                            .cast::<u32>()
                            .read_unaligned()
                            & 0xffffff
                    });
                    staging.Unmap().unwrap();
                    colors
                };
                assert_eq!(
                    pixels,
                    if visible {
                        [0xff1234; 2]
                    } else {
                        [0, 0x123457]
                    },
                    "{shape} visible={visible}"
                );
            }
        }
    }
}
