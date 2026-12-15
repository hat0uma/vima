//! IMM32 owns the candidate list. The composition itself is drawn in D2D.
use gui_platform::{CandidateExclusionRect, ClauseAttr, PreeditClause, PreeditState, WindowId};
use windows::Win32::{
    Foundation::*,
    UI::{
        Input::Ime::*,
        WindowsAndMessaging::{DefWindowProcW, WM_IME_SETCONTEXT},
    },
};

#[derive(Default)]
pub struct ImeState {
    pub in_composition: bool,
    pub generation: u64,
    pub last_preedit: PreeditState,
}
impl ImeState {
    pub fn clear(&mut self) {
        self.in_composition = false;
        self.last_preedit.clear();
    }
}

pub fn handle_ime_setcontext(hwnd: HWND, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        DefWindowProcW(
            hwnd,
            WM_IME_SETCONTEXT,
            w,
            LPARAM(l.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize)),
        )
    }
}

struct Context(HWND, HIMC);
impl Drop for Context {
    fn drop(&mut self) {
        unsafe {
            let _ = ImmReleaseContext(self.0, self.1);
        }
    }
}
impl Context {
    fn get(hwnd: HWND) -> Option<Self> {
        let h = unsafe { ImmGetContext(hwnd) };
        if h.0.is_null() {
            None
        } else {
            Some(Self(hwnd, h))
        }
    }

    fn bytes(&self, key: IME_COMPOSITION_STRING) -> Vec<u8> {
        unsafe {
            let n = ImmGetCompositionStringW(self.1, key, None, 0);
            if n <= 0 {
                return vec![];
            }
            let mut data = vec![0u8; n as usize];
            let written =
                ImmGetCompositionStringW(self.1, key, Some(data.as_mut_ptr().cast()), n as u32);
            data.truncate(written.max(0) as usize);
            data
        }
    }
    fn string(&self, key: IME_COMPOSITION_STRING) -> String {
        let units: Vec<_> = self
            .bytes(key)
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| u16::from_le_bytes(*b))
            .collect();
        String::from_utf16_lossy(&units)
    }
}

#[derive(Default)]
pub struct ImeCompositionResult {
    pub result_text: Option<String>,
    pub preedit: Option<PreeditState>,
}

// Each entry maps a UTF-16 offset to the preceding scalar boundary. Never
// generate a byte offset inside a UTF-8 scalar, even for malformed IME data.
fn decode(text: String, attrs: &[u8], clauses: &[u32], cursor: usize) -> PreeditState {
    let mut offsets = Vec::with_capacity(text.len() + 1);
    let mut count = 0;
    for (byte, ch) in text.char_indices() {
        offsets.extend(std::iter::repeat_n((byte, count), ch.len_utf16()));
        count += 1;
    }
    offsets.push((text.len(), count));
    let units = offsets.len() - 1;
    let mut edges = vec![0, units];
    edges.extend(clauses.iter().map(|&v| (v as usize).min(units)));
    // Some IMEs only change COMPATTR while the clause array stays empty.
    edges.extend(
        attrs
            .windows(2)
            .enumerate()
            .filter_map(|(i, pair)| (pair[0] != pair[1] && i + 1 < units).then_some(i + 1)),
    );
    edges.sort_unstable();
    edges.dedup();
    let clauses = edges
        .windows(2)
        .filter_map(|edge| {
            let (start_byte, start_char) = offsets[edge[0]];
            let (end_byte, end_char) = offsets[edge[1]];
            let attr = match attrs.get(edge[0]).copied().unwrap_or_default() as u32 {
                ATTR_INPUT => ClauseAttr::Input,
                ATTR_TARGET_CONVERTED => ClauseAttr::TargetConverted,
                ATTR_CONVERTED => ClauseAttr::Converted,
                ATTR_TARGET_NOTCONVERTED => ClauseAttr::TargetNotConverted,
                ATTR_FIXEDCONVERTED => ClauseAttr::FixedConverted,
                _ => ClauseAttr::Other,
            };
            (end_char > start_char).then_some(PreeditClause {
                start_byte,
                end_byte,
                start_char,
                end_char,
                attr,
            })
        })
        .collect();
    PreeditState {
        active: !text.is_empty(),
        text,
        cursor_char: offsets[cursor.min(units)].1,
        clauses,
        ..Default::default()
    }
}

pub fn handle_ime_composition(
    hwnd: HWND,
    l: LPARAM,
    window_id: WindowId,
    grid_id: u64,
    generation: u64,
) -> ImeCompositionResult {
    let mut output = ImeCompositionResult::default();
    let flags = l.0 as u32;
    let Some(ctx) = Context::get(hwnd) else {
        return output;
    };
    if flags & GCS_RESULTSTR.0 != 0 {
        let text = ctx.string(GCS_RESULTSTR);
        output.result_text = (!text.is_empty()).then_some(text);
    }
    let updated =
        flags & (GCS_COMPSTR.0 | GCS_COMPATTR.0 | GCS_COMPCLAUSE.0 | GCS_CURSORPOS.0) != 0;
    if updated || flags == 0 || flags & GCS_RESULTSTR.0 != 0 {
        let mut state = if updated {
            let text = ctx.string(GCS_COMPSTR);
            let attrs = ctx.bytes(GCS_COMPATTR);
            let clauses: Vec<_> = ctx
                .bytes(GCS_COMPCLAUSE)
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect();
            let cursor = unsafe { ImmGetCompositionStringW(ctx.1, GCS_CURSORPOS, None, 0) };
            decode(text, &attrs, &clauses, cursor.max(0) as usize)
        } else {
            PreeditState::default()
        };
        state.target_window = window_id;
        state.target_grid = grid_id;
        state.generation = generation;
        output.preedit = Some(state);
    }
    output
}

pub fn set_candidate_window(hwnd: HWND, rect: CandidateExclusionRect) {
    if let Some(ctx) = Context::get(hwnd) {
        let area = rect.exclude;
        let form = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT {
                x: rect.caret.x.round() as i32,
                y: rect.caret.y.round() as i32,
            },
            rcArea: RECT {
                left: area.x.floor() as i32,
                top: area.y.floor() as i32,
                right: area.right().ceil() as i32,
                bottom: area.bottom().ceil() as i32,
            },
        };
        unsafe {
            let _ = ImmSetCandidateWindow(ctx.1, &form);
        }
    }
}
pub fn set_open_status(hwnd: HWND, open: bool) {
    if let Some(ctx) = Context::get(hwnd) {
        unsafe {
            let _ = ImmSetOpenStatus(ctx.1, open);
        }
    }
}
fn notify(hwnd: HWND, index: NOTIFY_IME_INDEX) {
    if let Some(ctx) = Context::get(hwnd) {
        unsafe {
            let _ = ImmNotifyIME(ctx.1, NI_COMPOSITIONSTR, index, 0);
        }
    }
}
pub fn complete_composition(hwnd: HWND) {
    notify(hwnd, CPS_COMPLETE)
}
pub fn cancel_composition(hwnd: HWND) {
    notify(hwnd, CPS_CANCEL)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn surrogate_pairs_and_clause_boundaries() {
        let p = decode("あ😀b".into(), &[0, 1, 1, 2], &[0, 1, 3, 4], 3);
        assert_eq!(p.cursor_char, 2);
        let c = &p.clauses[1];
        assert_eq!(
            (c.start_char, c.end_char, c.start_byte, c.end_byte),
            (1, 2, 3, 7)
        );
        assert_eq!(c.attr, ClauseAttr::TargetConverted);
        assert_eq!(p.clauses[2].attr, ClauseAttr::Converted);
        assert_eq!(decode("😀".into(), &[], &[0, 1, 2], 1).cursor_char, 0);
    }
    #[test]
    fn missing_clauses_and_invalid_offsets() {
        let p = decode("かな".into(), &[3, 5], &[], 100);
        assert_eq!(p.cursor_char, 2);
        assert_eq!(p.clauses[0].attr, ClauseAttr::TargetNotConverted);
        assert_eq!(p.clauses[1].attr, ClauseAttr::FixedConverted);
        assert!(!decode(String::new(), &[], &[5], 0).active);
    }
}
