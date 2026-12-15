use crate::{RectF, WindowId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClauseAttr {
    Input,
    TargetConverted,
    Converted,
    TargetNotConverted,
    FixedConverted,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PreeditClause {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_char: usize,
    pub end_char: usize,
    pub attr: ClauseAttr,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PreeditState {
    pub active: bool,
    pub text: String,
    pub cursor_char: usize,
    pub clauses: Vec<PreeditClause>,
    pub target_window: WindowId,
    pub target_grid: u64,
    pub generation: u64,
}

impl PreeditState {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Clear the composition and retain its generation for stale-event checks.
    pub fn clear(&mut self) {
        self.active = false;
        self.text.clear();
        self.cursor_char = 0;
        self.clauses.clear();
        self.target_window = WindowId::default();
        self.target_grid = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CandidateExclusionRect {
    pub caret: RectF,
    pub exclude: RectF,
}

pub trait ImeController {
    fn set_open_status(&mut self, window: WindowId, open: bool);
    fn complete_composition(&mut self, window: WindowId);
    fn cancel_composition(&mut self, window: WindowId);
    fn update_candidate_window(&mut self, window: WindowId, rect: CandidateExclusionRect);
}
