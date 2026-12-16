//! The RPC thread and UI thread use identical layout code, with independent caches.
use gui_core::config::FontConfig;
use gui_platform::{CellMetrics, DpiScale, FontMetrics, FontRole, FontSpec, FontStyle};
use std::{cell::Cell, collections::HashMap, mem::ManuallyDrop, ptr::null_mut};
use windows::Win32::{
    Foundation::{E_FAIL, ERROR_INSUFFICIENT_BUFFER},
    Graphics::DirectWrite::*,
};
use windows_core::{ComObject, HSTRING, Interface, OutRef, PCWSTR, Ref, Result, w};

const LOCALE: PCWSTR = w!("ja-JP");

// DirectWrite borrows the UTF-16 storage for the duration of analysis. Neovim
// supplies one cluster per head cell, already in visual order.
#[windows_core::implement(IDWriteTextAnalysisSource, IDWriteTextAnalysisSink)]
struct Analysis {
    units: Vec<u16>,
    script: Cell<DWRITE_SCRIPT_ANALYSIS>,
}

impl IDWriteTextAnalysisSource_Impl for Analysis_Impl {
    fn GetTextAtPosition(&self, pos: u32, out: *mut *mut u16, len: *mut u32) -> Result<()> {
        let tail = self.units.get(pos as usize..).unwrap_or_default();
        unsafe {
            *len = tail.len() as u32;
            *out = if tail.is_empty() {
                null_mut()
            } else {
                tail.as_ptr().cast_mut()
            };
        }
        Ok(())
    }
    fn GetTextBeforePosition(&self, pos: u32, out: *mut *mut u16, len: *mut u32) -> Result<()> {
        let head = self.units.get(..pos as usize).unwrap_or_default();
        unsafe {
            *len = head.len() as u32;
            *out = if head.is_empty() {
                null_mut()
            } else {
                head.as_ptr().cast_mut()
            };
        }
        Ok(())
    }
    fn GetParagraphReadingDirection(&self) -> DWRITE_READING_DIRECTION {
        DWRITE_READING_DIRECTION_LEFT_TO_RIGHT
    }
    fn GetLocaleName(&self, pos: u32, len: *mut u32, name: *mut *mut u16) -> Result<()> {
        unsafe {
            *len = (self.units.len() as u32).saturating_sub(pos);
            *name = LOCALE.0.cast_mut();
        }
        Ok(())
    }
    fn GetNumberSubstitution(
        &self,
        pos: u32,
        len: *mut u32,
        out: OutRef<IDWriteNumberSubstitution>,
    ) -> Result<()> {
        unsafe {
            *len = (self.units.len() as u32).saturating_sub(pos);
        }
        out.write(None)
    }
}
impl IDWriteTextAnalysisSink_Impl for Analysis_Impl {
    fn SetScriptAnalysis(
        &self,
        pos: u32,
        _: u32,
        script: *const DWRITE_SCRIPT_ANALYSIS,
    ) -> Result<()> {
        if pos == 0 {
            self.script.set(unsafe { *script });
        }
        Ok(())
    }
    fn SetLineBreakpoints(&self, _: u32, _: u32, _: *const DWRITE_LINE_BREAKPOINT) -> Result<()> {
        Ok(())
    }
    fn SetBidiLevel(&self, _: u32, _: u32, _: u8, _: u8) -> Result<()> {
        Ok(())
    }
    fn SetNumberSubstitution(
        &self,
        _: u32,
        _: u32,
        _: Ref<IDWriteNumberSubstitution>,
    ) -> Result<()> {
        Ok(())
    }
}

pub struct ShapedGlyphRun {
    face: IDWriteFontFace,
    font_em_size: f32,
    glyph_indices: Vec<u16>,
    glyph_advances: Vec<f32>,
    glyph_offsets: Vec<DWRITE_GLYPH_OFFSET>,
    pub total_advance: f32,
}

struct RunGuard(DWRITE_GLYPH_RUN);
impl Drop for RunGuard {
    fn drop(&mut self) {
        // windows-rs does not drop the embedded COM interface. This guard owns one clone.
        unsafe {
            ManuallyDrop::drop(&mut self.0.fontFace);
        }
    }
}

impl ShapedGlyphRun {
    pub fn with_run(&self, draw: impl FnOnce(&DWRITE_GLYPH_RUN)) {
        let run = RunGuard(DWRITE_GLYPH_RUN {
            fontFace: ManuallyDrop::new(Some(self.face.clone())),
            fontEmSize: self.font_em_size,
            glyphCount: self.glyph_indices.len() as u32,
            glyphIndices: self.glyph_indices.as_ptr(),
            glyphAdvances: self.glyph_advances.as_ptr(),
            glyphOffsets: self.glyph_offsets.as_ptr(),
            ..Default::default()
        });
        draw(&run.0)
    }
}

/// The system font collection, fallback and analyzer. DirectWrite objects
/// from a shared factory are thread-safe, so the Resident Host loads these
/// once and every session's shapers clone them.
#[derive(Clone)]
pub struct SharedDirectWrite {
    fonts: IDWriteFontCollection,
    fallback: IDWriteFontFallback,
    analyzer: IDWriteTextAnalyzer,
}

impl SharedDirectWrite {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: IDWriteFactory4 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mut fonts = None;
            factory
                .cast::<IDWriteFactory>()?
                .GetSystemFontCollection(&mut fonts, false)?;
            Ok(Self {
                fonts: fonts.ok_or(E_FAIL)?,
                fallback: factory.GetSystemFontFallback()?,
                analyzer: factory.CreateTextAnalyzer()?,
            })
        }
    }
}

type RunCache = HashMap<(FontRole, FontStyle, u32), HashMap<String, ShapedGlyphRun>>;
pub struct DirectWriteShaper {
    config: FontConfig,
    fonts: IDWriteFontCollection,
    fallback: IDWriteFontFallback,
    analyzer: IDWriteTextAnalyzer,
    families: HashMap<(String, FontStyle), Option<IDWriteFont>>,
    runs: RunCache,
    cells: HashMap<(FontRole, u32), CellMetrics>,
}
pub type DirectWriteMetrics = DirectWriteShaper;

fn weight(style: FontStyle) -> DWRITE_FONT_WEIGHT {
    if style.bold {
        DWRITE_FONT_WEIGHT_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    }
}
fn slant(style: FontStyle) -> DWRITE_FONT_STYLE {
    if style.italic {
        DWRITE_FONT_STYLE_ITALIC
    } else {
        DWRITE_FONT_STYLE_NORMAL
    }
}

impl DirectWriteShaper {
    /// The font currently configured for `role`.
    pub fn font_spec(&self, role: FontRole) -> Option<&FontSpec> {
        match role {
            FontRole::Editor => Some(&self.config.editor),
            FontRole::Terminal => Some(&self.config.terminal),
            FontRole::Ui => self.config.ui.as_ref(),
        }
    }
    pub fn new(config: FontConfig) -> Result<Self> {
        Ok(Self::from_shared(SharedDirectWrite::new()?, config))
    }
    /// A shaper with its own caches over shared system font objects.
    pub fn from_shared(shared: SharedDirectWrite, config: FontConfig) -> Self {
        Self {
            config,
            fonts: shared.fonts,
            fallback: shared.fallback,
            analyzer: shared.analyzer,
            families: HashMap::new(),
            runs: HashMap::new(),
            cells: HashMap::new(),
        }
    }
    fn spec(&self, role: FontRole) -> &FontSpec {
        match role {
            FontRole::Editor => &self.config.editor,
            FontRole::Terminal => &self.config.terminal,
            FontRole::Ui => self.config.ui.as_ref().unwrap_or(&self.config.editor),
        }
    }

    fn family(&mut self, name: &str, style: FontStyle) -> Option<&IDWriteFont> {
        self.families
            .entry((name.to_owned(), style))
            .or_insert_with(|| unsafe {
                let mut index = 0;
                let mut exists = Default::default();
                self.fonts
                    .FindFamilyName(&HSTRING::from(name), &mut index, &mut exists)
                    .ok()?;
                if !exists.as_bool() {
                    return None;
                }
                self.fonts
                    .GetFontFamily(index)
                    .ok()?
                    .GetFirstMatchingFont(weight(style), DWRITE_FONT_STRETCH_NORMAL, slant(style))
                    .ok()
            })
            .as_ref()
    }

    pub fn shape_cluster(
        &mut self,
        role: FontRole,
        style: FontStyle,
        text: &str,
        dpi: DpiScale,
    ) -> Option<&ShapedGlyphRun> {
        if text.is_empty() {
            return None;
        }
        let key = (role, style, dpi.dpi);
        if !self
            .runs
            .get(&key)
            .is_some_and(|runs| runs.contains_key(text))
        {
            let run = self
                .shape(role, style, text, dpi)
                .map_err(|e| log::warn!("DirectWrite shaping failed: {e}"))
                .ok()?;
            let runs = self.runs.entry(key).or_default();
            if runs.len() >= 16384 {
                runs.clear();
            }
            runs.insert(text.to_owned(), run);
        }
        self.runs.get(&key)?.get(text)
    }

    fn shape(
        &mut self,
        role: FontRole,
        style: FontStyle,
        text: &str,
        dpi: DpiScale,
    ) -> Result<ShapedGlyphRun> {
        let spec = self.spec(role).clone();
        let analysis = ComObject::new(Analysis {
            units: text.encode_utf16().collect(),
            script: Cell::default(),
        });
        let source = analysis.as_interface::<IDWriteTextAnalysisSource>();
        let sink = analysis.as_interface::<IDWriteTextAnalysisSink>();
        let units = &analysis.get().units;
        let n = units.len() as u32;
        let chars = PCWSTR(units.as_ptr());
        let mut scale = 1.0;
        let mut font = None;
        // Prefer explicit fallbacks over the system locale's default mapping.
        for name in std::iter::once(&spec.family).chain(&spec.fallbacks) {
            if let Some(candidate) = self.family(name, style)
                && text.chars().all(|c| {
                    matches!(c, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}')
                        || unsafe { candidate.HasCharacter(c as u32) }
                            .is_ok_and(|yes| yes.as_bool())
                })
            {
                font = Some(candidate.clone());
                break;
            }
        }
        unsafe {
            if font.is_none() {
                let mut mapped = 0;
                self.fallback.MapCharacters(
                    &*source,
                    0,
                    n,
                    &self.fonts,
                    &HSTRING::from(&spec.family),
                    weight(style),
                    slant(style),
                    DWRITE_FONT_STRETCH_NORMAL,
                    &mut mapped,
                    &mut font,
                    &mut scale,
                )?;
                if font.is_none() || mapped == 0 {
                    font = self.family("Consolas", style).cloned();
                    scale = 1.0;
                }
            }
            let face = font.ok_or(E_FAIL)?.CreateFontFace()?;
            let font_em_size = spec.size_pt.max(1.0) * dpi.dpi as f32 / 72.0 * scale;
            self.analyzer.AnalyzeScript(&*source, 0, n, &*sink)?;
            let script = analysis.get().script.get();
            let mut map = vec![0; units.len()];
            let mut tp = vec![Default::default(); units.len()];
            let mut capacity = units.len() * 3 / 2 + 16;
            let mut indices = Vec::new();
            let mut props = Vec::new();
            let mut count = 0;
            loop {
                indices.resize(capacity, 0);
                props.resize(capacity, Default::default());
                let result = self.analyzer.GetGlyphs(
                    chars,
                    n,
                    &face,
                    false,
                    false,
                    &script,
                    LOCALE,
                    None,
                    None,
                    None,
                    0,
                    capacity as u32,
                    map.as_mut_ptr(),
                    tp.as_mut_ptr(),
                    indices.as_mut_ptr(),
                    props.as_mut_ptr(),
                    &mut count,
                );
                if let Err(e) = result {
                    if e.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() && capacity < 65536 {
                        capacity *= 2;
                        continue;
                    }
                    return Err(e);
                }
                break;
            }
            indices.truncate(count as usize);
            let mut advances = vec![0.; count as usize];
            let mut offsets = vec![Default::default(); count as usize];
            self.analyzer.GetGlyphPlacements(
                chars,
                map.as_ptr(),
                tp.as_mut_ptr(),
                n,
                indices.as_ptr(),
                props.as_ptr(),
                count,
                &face,
                font_em_size,
                false,
                false,
                &script,
                LOCALE,
                None,
                None,
                0,
                advances.as_mut_ptr(),
                offsets.as_mut_ptr(),
            )?;
            Ok(ShapedGlyphRun {
                face,
                font_em_size,
                glyph_indices: indices,
                total_advance: advances.iter().sum(),
                glyph_advances: advances,
                glyph_offsets: offsets,
            })
        }
    }
}

impl FontMetrics for DirectWriteShaper {
    fn primary_cell_metrics(&mut self, role: FontRole, dpi: DpiScale) -> CellMetrics {
        if let Some(cell) = self.cells.get(&(role, dpi.dpi)) {
            return *cell;
        }
        let em = self.spec(role).size_pt.max(1.) * dpi.dpi as f32 / 72.;
        let mut m = DWRITE_FONT_METRICS::default();
        let width = if let Some(run) = self.shape_cluster(role, FontStyle::default(), "M", dpi) {
            unsafe {
                run.face.GetMetrics(&mut m);
            }
            run.total_advance
        } else {
            em * 0.6
        };
        let unit = em / f32::from(m.designUnitsPerEm.max(1));
        let ascent = f32::from(m.ascent) * unit;
        let descent = f32::from(m.descent) * unit;
        let gap = (f32::from(m.lineGap) * unit).max(0.);
        let baseline = (ascent + gap / 2.).round().max(em * 0.75);
        let cell = CellMetrics {
            cell_width: width,
            line_height: (ascent + descent + gap).max(em),
            baseline,
            underline_position: baseline - f32::from(m.underlinePosition) * unit,
            underline_thickness: (f32::from(m.underlineThickness) * unit).max(1.),
            dpi,
        }
        .snap_primary_metrics();
        self.cells.insert((role, dpi.dpi), cell);
        cell
    }
    fn advance_in_cells(&mut self, role: FontRole, ch: char) -> f32 {
        // Ideal (natural) advances scale with the em size, so the ratio to the
        // unsnapped primary cell width is the same at every DPI.
        let dpi = DpiScale::DEFAULT;
        let mut advance = |text: &str| {
            self.shape_cluster(role, FontStyle::default(), text, dpi)
                .map_or(0., |run| run.total_advance)
        };
        let cell = advance("M");
        let mut buf = [0; 4];
        let glyph = advance(ch.encode_utf8(&mut buf));
        if cell > 0. { glyph / cell } else { 1. }
    }
    fn set_font_spec(&mut self, role: FontRole, spec: FontSpec) {
        match role {
            FontRole::Editor => self.config.editor = spec,
            FontRole::Terminal => self.config.terminal = spec,
            FontRole::Ui => self.config.ui = Some(spec),
        }
        let changed = |r: FontRole| {
            r == role || (role == FontRole::Editor && r == FontRole::Ui && self.config.ui.is_none())
        };
        self.cells.retain(|(r, _), _| !changed(*r));
        self.runs.retain(|(r, _, _), _| !changed(*r));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gui_platform::glyph_cells;
    #[test]
    fn snapped_metrics_and_real_cluster_advances() {
        let config = FontConfig::default();
        let mut fonts = DirectWriteMetrics::new(config.clone()).unwrap();
        let role = FontRole::Editor;
        for dpi in [DpiScale::DEFAULT, DpiScale::from_dpi(144)] {
            let cell = fonts.primary_cell_metrics(role, dpi);
            assert_eq!(cell.cell_width.fract(), 0.);
            assert_eq!(cell.line_height.fract(), 0.);
            assert!(cell.line_height > cell.baseline && cell.baseline > 0.);
            let ascii = fonts
                .shape_cluster(role, FontStyle::default(), "A", dpi)
                .unwrap()
                .total_advance;
            assert!((ascii - cell.cell_width).abs() < 1.);
            assert!(
                fonts
                    .shape_cluster(role, FontStyle::default(), "😀", dpi)
                    .is_some()
            );
        }
        // The system fallback for Japanese varies with installed language packs.
        // Only assert exact cell counts for a known font stack.
        let known_stack = ["Cascadia Mono", "Consolas", "BIZ UDGothic"]
            .iter()
            .all(|name| fonts.family(name, FontStyle::default()).is_some());
        for (ch, cells) in [('A', 1), ('│', 1), ('①', 1), ('※', 2), ('あ', 2)] {
            let ratio = fonts.advance_in_cells(role, ch);
            if known_stack || ch == 'A' || ch == '│' {
                assert_eq!(glyph_cells(ratio), cells, "{ch}: {ratio}");
            }
            let mut advance = |s: &str| {
                fonts
                    .shape_cluster(role, FontStyle::default(), s, DpiScale::from_dpi(144))
                    .unwrap()
                    .total_advance
            };
            let at_144 = advance(&ch.to_string()) / advance("M");
            assert!(
                ratio > 0. && (ratio - at_144).abs() < 1e-3,
                "{ch}: {ratio} vs {at_144}"
            );
        }
        // The ratio is to the unsnapped primary cell (Cascadia Mono's M), the
        // same at every DPI.
        assert!((fonts.advance_in_cells(role, 'A') - 1.).abs() < 1e-4);
        let old = fonts.primary_cell_metrics(FontRole::Ui, DpiScale::DEFAULT);
        fonts.set_font_spec(
            role,
            FontSpec {
                size_pt: 24.,
                ..config.editor
            },
        );
        assert!(
            fonts
                .primary_cell_metrics(FontRole::Ui, DpiScale::DEFAULT)
                .cell_width
                > old.cell_width
        );
    }
}
