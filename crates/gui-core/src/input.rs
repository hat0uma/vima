//! FR-4 input normalization, IME coordination and reverse Z-order hit-testing.
//!
//! Everything here is OS independent. The UI thread translates platform key
//! and IME messages into these types, and the session thread owns the
//! [`ImeCoordinator`] so mode changes from Neovim and focus changes from the
//! host are serialized with the input they affect.

use std::collections::VecDeque;

use gui_platform::{BrowserId, PreeditState, RectF, WindowId};

use crate::session::RenderSnapshot;

/// Convert literal text to `nvim_input` notation. `<` is the only character
/// with special meaning to `nvim_input`, so the result is sent exactly once.
pub fn escape_nvim_input(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '<' {
            escaped.push_str("<LT>");
        } else {
            escaped.push(ch);
        }
    }
    escaped
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum KeyCode {
    Char(char),
    Enter,
    Escape,
    Backspace,
    Tab,
    Delete,
    Insert,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    /// Function keys F1 through F24.
    F(u8),
    Space,
}

pub use gui_platform::Modifiers;

fn special_key_name(key: KeyCode) -> Option<String> {
    Some(
        match key {
            KeyCode::Enter => "CR",
            KeyCode::Escape => "Esc",
            KeyCode::Backspace => "BS",
            KeyCode::Tab => "Tab",
            KeyCode::Delete => "Del",
            KeyCode::Insert => "Insert",
            KeyCode::Up => "Up",
            KeyCode::Down => "Down",
            KeyCode::Left => "Left",
            KeyCode::Right => "Right",
            KeyCode::Home => "Home",
            KeyCode::End => "End",
            KeyCode::PageUp => "PageUp",
            KeyCode::PageDown => "PageDown",
            KeyCode::Space => "Space",
            KeyCode::F(n @ 1..=24) => return Some(format!("F{n}")),
            KeyCode::F(_) | KeyCode::Char(_) => return None,
        }
        .to_owned(),
    )
}

/// Normalize one key press to `nvim_input` notation.
///
/// Printable characters already carry Shift (the OS produced `A` or `!`), so
/// `S-` is only added where Neovim cannot otherwise tell the chords apart:
/// named keys and Ctrl/Meta letter chords. Returns `None` for keys that have
/// no Neovim representation, such as raw control characters or `F25`.
pub fn format_key_chord(key: KeyCode, mods: Modifiers) -> Option<String> {
    let key = match key {
        KeyCode::Char(' ') => KeyCode::Space,
        key => key,
    };
    let (name, shift) = match key {
        KeyCode::Char(c) if c.is_control() => return None,
        KeyCode::Char(c) => {
            if !(mods.ctrl || mods.alt || mods.meta) {
                return Some(escape_nvim_input(&c.to_string()));
            }
            let name = match c {
                '<' => "LT".to_owned(),
                c => c.to_string(),
            };
            (
                name,
                mods.shift && (mods.ctrl || mods.meta) && c.is_alphabetic(),
            )
        }
        key => (special_key_name(key)?, mods.shift),
    };
    let mut chord = String::from("<");
    for (enabled, prefix) in [
        (mods.ctrl, "C-"),
        (shift, "S-"),
        (mods.alt, "M-"),
        (mods.meta, "D-"),
    ] {
        if enabled {
            chord.push_str(prefix);
        }
    }
    chord.push_str(&name);
    chord.push('>');
    Some(chord)
}

/// Ordered `nvim_input` payloads for one connection generation.
///
/// `nvim_input` may accept fewer bytes than offered when Neovim's input
/// buffer is full. The unaccepted suffix is put back at the front so it is
/// retried before anything typed later, never dropped or duplicated.
#[derive(Debug, Default)]
pub struct InputQueue {
    generation: u64,
    pending: VecDeque<String>,
    in_flight: Option<String>,
}

impl InputQueue {
    pub fn new(generation: u64) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Queue already escaped input. Input stamped with another generation
    /// belongs to an old connection and is discarded.
    pub fn push(&mut self, escaped: String, generation: u64) -> bool {
        if generation != self.generation || escaped.is_empty() {
            return false;
        }
        self.pending.push_back(escaped);
        true
    }

    pub fn is_idle(&self) -> bool {
        self.in_flight.is_none() && self.pending.is_empty()
    }

    pub fn has_in_flight(&self) -> bool {
        self.in_flight.is_some()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.iter().map(String::len).sum()
    }

    /// Coalesce everything queued into one payload. Only one payload is in
    /// flight at a time, which keeps retries ordered.
    pub fn take_batch(&mut self) -> Option<String> {
        if self.in_flight.is_some() || self.pending.is_empty() {
            return None;
        }
        let mut batch = self.pending.pop_front().unwrap_or_default();
        for next in self.pending.drain(..) {
            batch.push_str(&next);
        }
        self.in_flight = Some(batch.clone());
        Some(batch)
    }

    /// Record the byte count `nvim_input` returned for the in-flight batch.
    /// Returns the number of bytes that will be retried.
    pub fn on_written(&mut self, written: usize) -> usize {
        let Some(batch) = self.in_flight.take() else {
            return 0;
        };
        if written >= batch.len() {
            return 0;
        }
        // Neovim consumes whole keys, which always end on a character
        // boundary. Never split a character if a server reports otherwise:
        // a partial character cannot have been accepted.
        let mut start = written;
        while !batch.is_char_boundary(start) {
            start -= 1;
        }
        let rest = batch[start..].to_owned();
        let retry = rest.len();
        self.pending.push_front(rest);
        retry
    }

    /// The transport failed. Input for this connection is not replayed later.
    pub fn on_failed(&mut self) {
        self.in_flight = None;
        self.pending.clear();
    }

    /// Drop everything queued for the previous connection or restart.
    pub fn reset(&mut self, generation: u64) {
        self.generation = generation;
        self.in_flight = None;
        self.pending.clear();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputTarget {
    Neovim { window: WindowId, grid: u64 },
    Browser(BrowserId),
}

impl Default for InputTarget {
    fn default() -> Self {
        Self::Neovim {
            window: WindowId::MAIN,
            grid: 1,
        }
    }
}

/// Requests the UI thread performs against the platform IME.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImeDirective {
    /// Open or close the IME on the focused Neovim surface.
    SetOpenStatus(bool),
    /// Ask the IME to commit the composition (`CPS_COMPLETE`) while the old
    /// target is still valid. The resulting text must be stamped with
    /// `generation`.
    CompleteComposition { window: WindowId, generation: u64 },
    /// Discard the composition (`CPS_CANCEL`) because its target is gone.
    CancelComposition { window: WindowId },
    /// Compositions started from now on belong to this generation.
    SetGeneration(u64),
}

/// True for Normal and Operator-pending modes, as reported either by the
/// `mode_change` UI event (`normal`, `operator`) or by Lua `ModeChanged`
/// (`n`, `no`, `nov`, `niI`, `nt`, ...).
pub fn should_disable_ime_for_mode(mode: &str) -> bool {
    matches!(mode, "normal" | "operator") || mode.starts_with('n')
}

/// Serializes IME state against focus, mode and connection changes.
#[derive(Debug)]
pub struct ImeCoordinator {
    preedit: PreeditState,
    target: InputTarget,
    mode: String,
    generation: u64,
    /// Generation of a composition that was asked to complete on its old
    /// target. Its single commit is still accepted.
    completing: Option<u64>,
}

impl Default for ImeCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ImeCoordinator {
    pub fn new() -> Self {
        Self {
            preedit: PreeditState {
                generation: 1,
                ..PreeditState::default()
            },
            target: InputTarget::default(),
            mode: String::new(),
            generation: 1,
            completing: None,
        }
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn target(&self) -> InputTarget {
        self.target
    }

    pub fn mode(&self) -> &str {
        &self.mode
    }

    pub fn preedit(&self) -> &PreeditState {
        &self.preedit
    }

    /// Record the composition the UI is drawing. Updates from an older
    /// generation are ignored.
    pub fn on_preedit(&mut self, state: PreeditState) -> bool {
        if state.generation != self.generation {
            return false;
        }
        self.preedit = state;
        true
    }

    /// Accepts both UI (`normal`) and Lua (`n`) mode names, so a transition
    /// reported twice only closes the IME once.
    pub fn on_mode_changed(&mut self, new_mode: &str) -> Option<ImeDirective> {
        let was_disabled = should_disable_ime_for_mode(&self.mode);
        new_mode.clone_into(&mut self.mode);
        let disable = should_disable_ime_for_mode(new_mode) && !was_disabled;
        // WebView2 owns its IME. Only a focused Neovim surface is forced off.
        (disable && matches!(self.target, InputTarget::Neovim { .. }))
            .then_some(ImeDirective::SetOpenStatus(false))
    }

    /// Returns `nvim_input` text for a committed composition, or `None` when
    /// it belongs to a target that is no longer valid.
    pub fn on_commit_text(&mut self, text: &str, generation: u64) -> Option<String> {
        let current =
            generation == self.generation && matches!(self.target, InputTarget::Neovim { .. });
        let completing = self.completing == Some(generation);
        if !(current || completing) {
            return None;
        }
        if completing {
            self.completing = None;
        } else {
            self.preedit.clear();
        }
        (!text.is_empty()).then(|| escape_nvim_input(text))
    }

    /// Host-initiated focus change. An active composition on a Neovim target
    /// is completed there first; its commit is still accepted once.
    pub fn on_host_focus_switch(&mut self, new_target: InputTarget) -> Vec<ImeDirective> {
        if new_target == self.target {
            return Vec::new();
        }
        let mut directives = Vec::new();
        self.completing = None;
        if self.preedit.active
            && let InputTarget::Neovim { window, .. } = self.target
        {
            directives.push(ImeDirective::CompleteComposition {
                window,
                generation: self.generation,
            });
            self.completing = Some(self.generation);
        }
        self.target = new_target;
        directives.push(self.bump());
        directives
    }

    /// Focus was lost without a chance to commit (for example an unexpected
    /// `WM_KILLFOCUS`). The composition is canceled and late results from it
    /// are never delivered to the next target.
    pub fn on_unexpected_kill_focus(&mut self) -> Vec<ImeDirective> {
        let mut directives = Vec::new();
        if self.preedit.active
            && let InputTarget::Neovim { window, .. } = self.target
        {
            directives.push(ImeDirective::CancelComposition { window });
        }
        self.completing = None;
        directives.push(self.bump());
        directives
    }

    /// The completion window for a host-initiated switch has passed.
    pub fn finish_completion(&mut self) {
        self.completing = None;
    }

    pub fn is_completing(&self) -> bool {
        self.completing.is_some()
    }

    pub fn on_restart_or_disconnect(&mut self) -> ImeDirective {
        self.completing = None;
        self.mode.clear();
        self.bump()
    }

    fn bump(&mut self) -> ImeDirective {
        self.generation += 1;
        self.preedit.clear();
        self.preedit.generation = self.generation;
        ImeDirective::SetGeneration(self.generation)
    }
}

/// The front-most input surface at a point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitTarget {
    Popupmenu {
        index: usize,
    },
    Grid {
        grid_id: u64,
        row: usize,
        col: usize,
    },
    Browser {
        browser_id: BrowserId,
        local_x: f32,
        local_y: f32,
    },
}

/// Composition order of a Neovim grid inside one OS window.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum SurfaceLayer {
    Root,
    External,
    Split,
    Message,
    Float,
}

/// Where a grid is drawn, in physical pixels relative to its OS window.
#[derive(Clone, Debug, PartialEq)]
pub struct GridSurface {
    pub grid_id: u64,
    pub window_id: WindowId,
    pub winid: Option<i64>,
    pub layer: SurfaceLayer,
    pub rect: RectF,
    pub zindex: i64,
    pub compindex: i64,
    pub mouse_enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PopupmenuSurface {
    pub window_id: WindowId,
    pub rect: RectF,
    pub item_height: f32,
    pub first_item: usize,
    pub item_count: usize,
}

impl PopupmenuSurface {
    pub fn item_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.rect.contains(x, y) || self.item_height <= 0.0 {
            return None;
        }
        let index = ((y - self.rect.y) / self.item_height) as usize;
        (index < self.item_count).then_some(self.first_item + index)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrowserSurface {
    pub browser_id: BrowserId,
    pub window_id: WindowId,
    pub rect: RectF,
    pub is_float: bool,
}

fn grid_hit(snapshot: &RenderSnapshot, surface: &GridSurface, x: f32, y: f32) -> Option<HitTarget> {
    if !surface.rect.contains(x, y) {
        return None;
    }
    let grid = snapshot.grids.get(&surface.grid_id)?;
    let line_h = snapshot.cell_metrics.line_height.max(1.0);
    let cell_w = snapshot.cell_metrics.cell_width.max(1.0);
    let local_x = x - surface.rect.x;
    let row = (((y - surface.rect.y) / line_h) as usize).min(grid.rows.checked_sub(1)?);
    // Use the committed boundaries the renderer drew. Clipped trailing blanks
    // and the area past a short elastic row still belong to the grid.
    let col = grid
        .row_layouts
        .get(row)
        .and_then(|layout| layout.x_to_col(local_x, grid.row(row)))
        .unwrap_or_else(|| ((local_x / cell_w) as usize).min(grid.cols.saturating_sub(1)));
    Some(HitTarget::Grid {
        grid_id: surface.grid_id,
        row,
        col,
    })
}

/// Hit-test in reverse composition order. Empty transparent areas and the
/// IME preedit overlay are not surfaces, so they never intercept input.
pub fn hit_test(snapshot: &RenderSnapshot, window: WindowId, x: f32, y: f32) -> Option<HitTarget> {
    if let Some(index) = snapshot
        .popupmenu
        .as_ref()
        .filter(|pum| pum.window_id == window)
        .and_then(|pum| pum.item_at(x, y))
    {
        return Some(HitTarget::Popupmenu { index });
    }

    let on_window = |s: &&GridSurface| s.window_id == window;
    let mut floats: Vec<&GridSurface> = snapshot
        .surfaces
        .iter()
        .filter(on_window)
        .filter(|s| s.layer == SurfaceLayer::Float && s.mouse_enabled)
        .collect();
    floats.sort_by_key(|s| std::cmp::Reverse((s.zindex, s.compindex)));
    if let Some(hit) = floats.iter().find_map(|s| grid_hit(snapshot, s, x, y)) {
        return Some(hit);
    }

    for float in [true, false] {
        if let Some(browser) = snapshot
            .browsers
            .iter()
            .rev()
            .filter(|b| b.window_id == window && b.is_float == float)
            .find(|b| b.rect.contains(x, y))
        {
            return Some(HitTarget::Browser {
                browser_id: browser.browser_id,
                local_x: x - browser.rect.x,
                local_y: y - browser.rect.y,
            });
        }
    }

    let mut base: Vec<&GridSurface> = snapshot
        .surfaces
        .iter()
        .filter(on_window)
        .filter(|s| s.layer != SurfaceLayer::Float)
        .collect();
    base.sort_by_key(|s| std::cmp::Reverse((s.layer, s.zindex, s.compindex)));
    base.iter().find_map(|s| grid_hit(snapshot, s, x, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{GridCell, RowLayout};
    use crate::session::GridSnapshot;
    use gui_platform::{CellMetrics, FontRole};
    use std::sync::Arc;

    const NONE: Modifiers = Modifiers {
        shift: false,
        ctrl: false,
        alt: false,
        meta: false,
    };

    fn mods(ctrl: bool, shift: bool, alt: bool, meta: bool) -> Modifiers {
        Modifiers {
            shift,
            ctrl,
            alt,
            meta,
        }
    }

    #[test]
    fn less_than_is_escaped_once() {
        assert_eq!(escape_nvim_input("a<b<"), "a<LT>b<LT>");
        assert_eq!(escape_nvim_input("<LT>"), "<LT>LT>");
        assert_eq!(escape_nvim_input("日本語😀"), "日本語😀");
        assert_eq!(escape_nvim_input(""), "");
    }

    #[test]
    fn key_chords_use_neovim_names() {
        use KeyCode::*;
        for (key, m, expected) in [
            (Enter, NONE, Some("<CR>")),
            (Escape, NONE, Some("<Esc>")),
            (Backspace, NONE, Some("<BS>")),
            (Tab, mods(false, true, false, false), Some("<S-Tab>")),
            (Delete, NONE, Some("<Del>")),
            (Insert, NONE, Some("<Insert>")),
            (Up, mods(true, false, false, false), Some("<C-Up>")),
            (Down, NONE, Some("<Down>")),
            (Left, NONE, Some("<Left>")),
            (Right, mods(false, false, true, false), Some("<M-Right>")),
            (Home, NONE, Some("<Home>")),
            (End, NONE, Some("<End>")),
            (PageUp, NONE, Some("<PageUp>")),
            (PageDown, NONE, Some("<PageDown>")),
            (F(1), NONE, Some("<F1>")),
            (F(24), mods(false, true, false, false), Some("<S-F24>")),
            (F(0), NONE, None),
            (F(25), NONE, None),
            (Space, NONE, Some("<Space>")),
            (
                Char(' '),
                mods(true, false, false, false),
                Some("<C-Space>"),
            ),
            (Char('a'), NONE, Some("a")),
            (Char('A'), mods(false, true, false, false), Some("A")),
            (Char('!'), mods(false, true, false, false), Some("!")),
            (Char('<'), NONE, Some("<LT>")),
            (Char('<'), mods(true, false, false, false), Some("<C-LT>")),
            (Char('a'), mods(true, false, false, false), Some("<C-a>")),
            (Char('A'), mods(true, true, false, false), Some("<C-S-A>")),
            (Char('a'), mods(false, false, true, false), Some("<M-a>")),
            (Char('A'), mods(false, true, true, false), Some("<M-A>")),
            (Char('s'), mods(false, false, false, true), Some("<D-s>")),
            (Char('x'), mods(true, false, true, false), Some("<C-M-x>")),
            (Char('あ'), NONE, Some("あ")),
            (Char('\u{1b}'), NONE, None),
        ] {
            assert_eq!(
                format_key_chord(key, m).as_deref(),
                expected,
                "{key:?} {m:?}"
            );
        }
    }

    #[test]
    fn partial_writes_retry_the_exact_suffix_in_order() {
        let mut q = InputQueue::new(1);
        assert!(q.push("ab<LT>".into(), 1));
        let batch = q.take_batch().unwrap();
        assert_eq!(batch, "ab<LT>");
        assert!(q.push("あい".into(), 1));
        assert_eq!(q.take_batch(), None, "one batch in flight at a time");
        assert_eq!(q.on_written(2), 4);
        assert_eq!(q.take_batch().unwrap(), "<LT>あい");
        // A server never splits a character, but if it reports a byte inside
        // one the whole character is retried.
        assert_eq!(q.on_written(5), "あい".len());
        assert_eq!(q.take_batch().unwrap(), "あい");
        assert_eq!(q.on_written(6), 0);
        assert!(q.is_idle());
    }

    #[test]
    fn input_queue_drops_other_generations_and_failures() {
        let mut q = InputQueue::new(1);
        assert!(!q.push("x".into(), 2));
        assert!(!q.push(String::new(), 1));
        q.push("a".into(), 1);
        q.take_batch();
        q.push("b".into(), 1);
        q.on_failed();
        assert!(q.is_idle());
        q.push("c".into(), 1);
        q.reset(2);
        assert!(q.is_idle());
        assert_eq!(q.generation(), 2);
        assert!(!q.push("old".into(), 1));
        assert!(q.push("new".into(), 2));
        assert_eq!(q.pending_len(), 3);
    }

    #[test]
    fn mode_classification() {
        for mode in [
            "n", "niI", "niR", "niV", "nt", "ntT", "no", "nov", "noV", "no\x16", "normal",
            "operator",
        ] {
            assert!(should_disable_ime_for_mode(mode), "{mode}");
        }
        for mode in [
            "i",
            "ic",
            "ix",
            "R",
            "c",
            "t",
            "insert",
            "cmdline_normal",
            "terminal",
            "v",
            "visual",
            "",
        ] {
            assert!(!should_disable_ime_for_mode(mode), "{mode}");
        }
    }

    #[test]
    fn ime_turns_off_on_normal_only_for_neovim_targets() {
        let mut ime = ImeCoordinator::new();
        assert_eq!(ime.on_mode_changed("insert"), None);
        assert_eq!(
            ime.on_mode_changed("n"),
            Some(ImeDirective::SetOpenStatus(false))
        );
        // The UI event for the same transition does not repeat the request.
        assert_eq!(ime.on_mode_changed("normal"), None);
        assert_eq!(ime.on_mode_changed("i"), None);
        assert_eq!(
            ime.on_mode_changed("operator"),
            Some(ImeDirective::SetOpenStatus(false))
        );
        ime.on_mode_changed("insert");
        ime.on_host_focus_switch(InputTarget::Browser(BrowserId(3)));
        assert_eq!(ime.on_mode_changed("normal"), None, "browser keeps its IME");
        assert_eq!(ime.on_commit_text("x", ime.generation()), None);
    }

    fn composing(ime: &mut ImeCoordinator, window: WindowId) {
        let generation = ime.generation();
        assert!(ime.on_preedit(PreeditState {
            active: true,
            text: "にほん".into(),
            target_window: window,
            target_grid: 2,
            generation,
            ..PreeditState::default()
        }));
    }

    #[test]
    fn commits_are_guarded_by_generation() {
        let mut ime = ImeCoordinator::new();
        let g = ime.generation();
        composing(&mut ime, WindowId::MAIN);
        assert_eq!(ime.on_commit_text("a<b", g).as_deref(), Some("a<LT>b"));
        assert!(!ime.preedit().active);
        assert_eq!(ime.on_commit_text("", g), None);
        assert!(!ime.on_preedit(PreeditState {
            generation: g + 9,
            ..PreeditState::default()
        }));

        composing(&mut ime, WindowId::MAIN);
        let directives = ime.on_unexpected_kill_focus();
        assert_eq!(
            directives,
            [
                ImeDirective::CancelComposition {
                    window: WindowId::MAIN
                },
                ImeDirective::SetGeneration(g + 1)
            ]
        );
        assert_eq!(ime.on_commit_text("late", g), None, "stale commit dropped");
        assert!(!ime.preedit().active);

        let g = ime.generation();
        assert_eq!(
            ime.on_restart_or_disconnect(),
            ImeDirective::SetGeneration(g + 1)
        );
        assert_eq!(ime.on_commit_text("old", g), None);
        assert_eq!(ime.on_commit_text("new", g + 1).as_deref(), Some("new"));
    }

    #[test]
    fn host_switch_completes_on_the_old_target_once() {
        let mut ime = ImeCoordinator::new();
        let old = ime.generation();
        composing(&mut ime, WindowId::MAIN);
        let directives = ime.on_host_focus_switch(InputTarget::Browser(BrowserId(1)));
        assert_eq!(
            directives,
            [
                ImeDirective::CompleteComposition {
                    window: WindowId::MAIN,
                    generation: old
                },
                ImeDirective::SetGeneration(old + 1),
            ]
        );
        assert!(ime.is_completing());
        assert_eq!(ime.on_commit_text("確定", old).as_deref(), Some("確定"));
        assert_eq!(ime.on_commit_text("again", old), None, "only once");
        assert!(
            ime.on_host_focus_switch(InputTarget::Browser(BrowserId(1)))
                .is_empty()
        );

        // Without a composition there is nothing to complete.
        let next = ime.on_host_focus_switch(InputTarget::Neovim {
            window: WindowId(5),
            grid: 4,
        });
        assert_eq!(next, [ImeDirective::SetGeneration(old + 2)]);
        composing(&mut ime, WindowId(5));
        ime.on_host_focus_switch(InputTarget::default());
        ime.finish_completion();
        assert_eq!(ime.on_commit_text("late", old + 2), None);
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

    fn grid(id: u64, row: &[&str], rows: usize, layout: Option<Vec<f32>>) -> Arc<GridSnapshot> {
        let row_cells = cells(row);
        let cols = row_cells.len();
        let layout = RowLayout {
            col_x: layout.unwrap_or_else(|| (0..=cols).map(|c| c as f32 * 10.0).collect()),
            is_elastic: true,
            cell_w: 10.0,
        };
        Arc::new(GridSnapshot {
            id,
            cols,
            rows,
            cells: (0..rows).flat_map(|_| row_cells.clone()).collect(),
            row_layouts: vec![layout; rows],
            winid: Some(1000 + id as i64),
            font_role: FontRole::Editor,
            version: 1,
        })
    }

    fn surface(grid_id: u64, layer: SurfaceLayer, rect: RectF, z: i64) -> GridSurface {
        GridSurface {
            grid_id,
            window_id: WindowId::MAIN,
            winid: None,
            layer,
            rect,
            zindex: z,
            compindex: 0,
            mouse_enabled: true,
        }
    }

    fn rect(x: f32, y: f32, width: f32, height: f32) -> RectF {
        RectF {
            x,
            y,
            width,
            height,
        }
    }

    fn scene() -> RenderSnapshot {
        let mut s = RenderSnapshot {
            cell_metrics: CellMetrics {
                cell_width: 10.0,
                line_height: 20.0,
                ..CellMetrics::default()
            },
            ..RenderSnapshot::default()
        };
        // FR-1 example row: A①あB with ① 16 px wide.
        s.grids.insert(
            1,
            grid(
                1,
                &["A", "①", "あ", "", "B"],
                4,
                Some(vec![0.0, 10.0, 26.0, 36.0, 46.0, 56.0]),
            ),
        );
        s.grids.insert(2, grid(2, &["x"; 5], 4, None));
        s.grids.insert(3, grid(3, &["f"; 3], 2, None));
        s.grids.insert(4, grid(4, &["g"; 3], 2, None));
        s.grids.insert(5, grid(5, &["m"; 5], 1, None));
        s.surfaces = vec![
            surface(1, SurfaceLayer::Root, rect(0., 0., 50., 80.), 0),
            surface(2, SurfaceLayer::Split, rect(0., 0., 50., 40.), 0),
            surface(3, SurfaceLayer::Float, rect(5., 5., 30., 40.), 50),
            surface(4, SurfaceLayer::Float, rect(20., 5., 30., 40.), 60),
            surface(5, SurfaceLayer::Message, rect(0., 60., 50., 20.), 200),
        ];
        s
    }

    #[test]
    fn reverse_z_order_and_committed_elastic_columns() {
        let mut s = scene();
        let main = WindowId::MAIN;
        // Below the split, the root grid uses its elastic boundaries.
        let hit = |s: &RenderSnapshot, x, y| hit_test(s, main, x, y);
        assert_eq!(
            hit(&s, 30.0, 45.0),
            Some(HitTarget::Grid {
                grid_id: 1,
                row: 2,
                col: 2
            })
        );
        assert_eq!(
            hit(&s, 45.9, 45.0),
            Some(HitTarget::Grid {
                grid_id: 1,
                row: 2,
                col: 2
            }),
            "right half of a wide char maps to its head"
        );
        assert_eq!(
            hit(&s, 46.0, 45.0),
            Some(HitTarget::Grid {
                grid_id: 1,
                row: 2,
                col: 4
            })
        );
        // Higher zindex float wins where floats overlap.
        assert_eq!(
            hit(&s, 25.0, 10.0),
            Some(HitTarget::Grid {
                grid_id: 4,
                row: 0,
                col: 0
            })
        );
        assert_eq!(
            hit(&s, 6.0, 26.0),
            Some(HitTarget::Grid {
                grid_id: 3,
                row: 1,
                col: 0
            })
        );
        // Message grid overlays the root grid.
        assert!(matches!(
            hit(&s, 1.0, 61.0),
            Some(HitTarget::Grid { grid_id: 5, .. })
        ));
        // A float without mouse support is transparent to input.
        s.surfaces[3].mouse_enabled = false;
        assert!(matches!(
            hit(&s, 40.0, 10.0),
            Some(HitTarget::Grid { grid_id: 2, .. })
        ));
        // Outside every surface on the window, or on another window: nothing.
        assert_eq!(hit(&s, 500.0, 10.0), None);
        assert_eq!(hit_test(&s, WindowId(9), 1.0, 1.0), None);
    }

    #[test]
    fn browsers_sit_between_floats_and_base_grids_and_popupmenu_is_on_top() {
        let mut s = scene();
        s.browsers = vec![
            BrowserSurface {
                browser_id: BrowserId(1),
                window_id: WindowId::MAIN,
                rect: rect(0., 0., 50., 80.),
                is_float: false,
            },
            BrowserSurface {
                browser_id: BrowserId(2),
                window_id: WindowId::MAIN,
                rect: rect(40., 40., 10., 10.),
                is_float: true,
            },
        ];
        let main = WindowId::MAIN;
        assert!(matches!(
            hit_test(&s, main, 25.0, 10.0),
            Some(HitTarget::Grid { grid_id: 4, .. })
        ));
        assert_eq!(
            hit_test(&s, main, 45.0, 45.0),
            Some(HitTarget::Browser {
                browser_id: BrowserId(2),
                local_x: 5.0,
                local_y: 5.0
            })
        );
        assert!(matches!(
            hit_test(&s, main, 2.0, 70.0),
            Some(HitTarget::Browser {
                browser_id: BrowserId(1),
                ..
            })
        ));
        s.popupmenu = Some(PopupmenuSurface {
            window_id: main,
            rect: rect(20., 20., 30., 60.),
            item_height: 20.0,
            first_item: 3,
            item_count: 2,
        });
        assert_eq!(
            hit_test(&s, main, 25.0, 41.0),
            Some(HitTarget::Popupmenu { index: 4 })
        );
        // Empty rows of the menu rectangle do not block the browser below.
        assert!(matches!(
            hit_test(&s, main, 21.0, 70.0),
            Some(HitTarget::Browser { .. })
        ));
    }
}
