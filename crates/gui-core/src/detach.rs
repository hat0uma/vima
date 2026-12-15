//! FR-3 multi-OS-window detachment and focus synchronization.
//!
//! The authoritative placement of every grid is the committed
//! [`GridManager`](crate::grid::GridManager) state at a `flush`. The detach
//! manager reconciles that state with the OS windows it owns, so every way a
//! grid can leave the external state (`win_pos`, `win_float_pos`, `win_close`,
//! `grid_destroy`) closes its OS window exactly once.

use std::collections::{HashMap, HashSet};

use gui_platform::WindowId;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExternalWindowEntry {
    pub window_id: WindowId,
    pub grid_id: u64,
    pub winid: i64,
    pub last_cols: u32,
    pub last_rows: u32,
}

/// A grid that Neovim currently reports as external.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExternalPlacement {
    pub grid_id: u64,
    pub winid: i64,
    pub cols: u32,
    pub rows: u32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DetachChanges {
    pub opened: Vec<ExternalWindowEntry>,
    pub closed: Vec<WindowId>,
    pub resized: Vec<ExternalWindowEntry>,
}

impl DetachChanges {
    pub fn is_empty(&self) -> bool {
        self.opened.is_empty() && self.closed.is_empty() && self.resized.is_empty()
    }
}

#[derive(Debug)]
pub struct WindowDetachManager {
    next_window: u64,
    by_grid: HashMap<u64, ExternalWindowEntry>,
    grid_by_window: HashMap<WindowId, u64>,
    window_by_winid: HashMap<i64, WindowId>,
    reattaching: HashSet<WindowId>,
}

impl Default for WindowDetachManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowDetachManager {
    pub fn new() -> Self {
        Self {
            // WindowId::MAIN is 1. IDs are never reused, even across restarts,
            // so a late UI message for a closed window cannot hit a new one.
            next_window: WindowId::MAIN.0 + 1,
            by_grid: HashMap::new(),
            grid_by_window: HashMap::new(),
            window_by_winid: HashMap::new(),
            reattaching: HashSet::new(),
        }
    }

    pub fn entries(&self) -> impl Iterator<Item = &ExternalWindowEntry> {
        self.by_grid.values()
    }

    pub fn window_for_grid(&self, grid_id: u64) -> Option<WindowId> {
        self.by_grid.get(&grid_id).map(|e| e.window_id)
    }

    pub fn grid_for_window(&self, window_id: WindowId) -> Option<u64> {
        self.grid_by_window.get(&window_id).copied()
    }

    pub fn window_for_winid(&self, winid: i64) -> Option<WindowId> {
        self.window_by_winid.get(&winid).copied()
    }

    pub fn winid_for_window(&self, window_id: WindowId) -> Option<i64> {
        let grid = self.grid_for_window(window_id)?;
        self.by_grid.get(&grid).map(|e| e.winid)
    }

    /// `win_external_pos` for a grid. Allocates an OS window the first time.
    pub fn on_win_external_pos(
        &mut self,
        grid_id: u64,
        winid: i64,
        cols: u32,
        rows: u32,
    ) -> Option<ExternalWindowEntry> {
        if let Some(entry) = self.by_grid.get_mut(&grid_id) {
            if entry.winid != winid {
                self.window_by_winid.remove(&entry.winid);
                entry.winid = winid;
                self.window_by_winid.insert(winid, entry.window_id);
            }
            entry.last_cols = cols;
            entry.last_rows = rows;
            return None;
        }
        let window_id = WindowId(self.next_window);
        self.next_window += 1;
        let entry = ExternalWindowEntry {
            window_id,
            grid_id,
            winid,
            last_cols: cols,
            last_rows: rows,
        };
        self.by_grid.insert(grid_id, entry.clone());
        self.grid_by_window.insert(window_id, grid_id);
        self.window_by_winid.insert(winid, window_id);
        Some(entry)
    }

    /// The grid moved back into the main window, was closed or destroyed.
    /// Returns the OS window that must now be closed.
    pub fn on_grid_left_external(&mut self, grid_id: u64) -> Option<WindowId> {
        let entry = self.by_grid.remove(&grid_id)?;
        self.grid_by_window.remove(&entry.window_id);
        if self.window_by_winid.get(&entry.winid) == Some(&entry.window_id) {
            self.window_by_winid.remove(&entry.winid);
        }
        self.reattaching.remove(&entry.window_id);
        Some(entry.window_id)
    }

    /// Bring the OS windows in line with the committed external grids.
    pub fn reconcile(&mut self, externals: &[ExternalPlacement]) -> DetachChanges {
        let mut changes = DetachChanges::default();
        let current: HashSet<u64> = externals.iter().map(|p| p.grid_id).collect();
        let mut gone: Vec<u64> = self
            .by_grid
            .keys()
            .filter(|g| !current.contains(g))
            .copied()
            .collect();
        gone.sort_unstable();
        changes.closed = gone
            .into_iter()
            .filter_map(|g| self.on_grid_left_external(g))
            .collect();
        for p in externals {
            let before = self.by_grid.get(&p.grid_id).cloned();
            if let Some(entry) = self.on_win_external_pos(p.grid_id, p.winid, p.cols, p.rows) {
                changes.opened.push(entry);
            } else if let Some(before) = before
                && (before.last_cols, before.last_rows) != (p.cols, p.rows)
            {
                changes.resized.push(self.by_grid[&p.grid_id].clone());
            }
        }
        changes
    }

    /// Closing an external OS window means reattaching its Neovim window. The
    /// caller runs `require('vima.window').reattach(winid)` and keeps the OS
    /// window until a placement event moves the grid back. Returns `None` for
    /// unknown windows and for a reattach already in progress.
    pub fn on_os_window_close_requested(&mut self, window_id: WindowId) -> Option<i64> {
        let winid = self.winid_for_window(window_id)?;
        self.reattaching.insert(window_id).then_some(winid)
    }

    /// Reattach failed: the external window stays open with its buffer and
    /// any terminal job, and the user may try again.
    pub fn on_reattach_failed(&mut self, window_id: WindowId) {
        self.reattaching.remove(&window_id);
    }

    pub fn is_reattaching(&self, window_id: WindowId) -> bool {
        self.reattaching.contains(&window_id)
    }

    /// Forget every association with the old server. The new server's
    /// placement events rebuild them. Returns OS windows to close.
    pub fn on_restart(&mut self) -> Vec<WindowId> {
        let mut windows: Vec<WindowId> = self.by_grid.values().map(|e| e.window_id).collect();
        windows.sort_unstable_by_key(|w| w.0);
        self.by_grid.clear();
        self.grid_by_window.clear();
        self.window_by_winid.clear();
        self.reattaching.clear();
        windows
    }
}

/// Keeps OS focus and Neovim's current window in sync without feedback loops.
#[derive(Clone, Debug)]
pub struct FocusSyncState {
    pub active_window: WindowId,
    pub active_winid: Option<i64>,
    pub focus_generation: u64,
    requested: Option<(i64, u64)>,
}

impl Default for FocusSyncState {
    fn default() -> Self {
        Self {
            active_window: WindowId::MAIN,
            active_winid: None,
            focus_generation: 0,
            requested: None,
        }
    }
}

impl FocusSyncState {
    /// An OS window gained focus. Returns the `nvim_set_current_win` request
    /// to send, only when Neovim's window actually needs to change.
    pub fn on_os_focus(
        &mut self,
        window_id: WindowId,
        target_winid: Option<i64>,
    ) -> Option<(i64, u64)> {
        self.active_window = window_id;
        let winid = target_winid?;
        if self.active_winid == Some(winid) && self.requested.is_none() {
            return None;
        }
        if self.requested.is_some_and(|(w, _)| w == winid) {
            return None;
        }
        self.focus_generation += 1;
        self.active_winid = Some(winid);
        self.requested = Some((winid, self.focus_generation));
        self.requested
    }

    /// Neovim reports its current window (for example after `WinEnter` or a
    /// committed cursor grid). This only updates tracking: the OS window is
    /// never brought to the foreground from here, so cursor movement cannot
    /// steal focus. Reports older than an outstanding request are ignored.
    pub fn on_nvim_win_enter(&mut self, winid: i64) {
        match self.requested {
            Some((requested, _)) if requested == winid => {
                self.requested = None;
                self.active_winid = Some(winid);
            }
            Some(_) => {}
            None => self.active_winid = Some(winid),
        }
    }

    /// `nvim_set_current_win` completed for a focus request.
    pub fn on_set_current_win_result(&mut self, generation: u64, ok: bool) {
        if self.requested.is_some_and(|(_, g)| g == generation) {
            self.requested = None;
            if !ok {
                self.active_winid = None;
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Self {
            focus_generation: self.focus_generation,
            active_window: self.active_window,
            ..Self::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ext(grid_id: u64, winid: i64, cols: u32, rows: u32) -> ExternalPlacement {
        ExternalPlacement {
            grid_id,
            winid,
            cols,
            rows,
        }
    }

    #[test]
    fn external_grids_open_resize_and_close_once() {
        let mut m = WindowDetachManager::new();
        let c = m.reconcile(&[ext(4, 1001, 80, 20)]);
        assert_eq!(c.opened.len(), 1);
        let window = c.opened[0].window_id;
        assert_ne!(window, WindowId::MAIN);
        assert_eq!(m.window_for_grid(4), Some(window));
        assert_eq!(m.window_for_winid(1001), Some(window));
        assert_eq!(m.winid_for_window(window), Some(1001));
        assert!(m.reconcile(&[ext(4, 1001, 80, 20)]).is_empty());
        let c = m.reconcile(&[ext(4, 1001, 60, 10)]);
        assert_eq!(c.resized[0].last_cols, 60);
        // win_pos / win_close / grid_destroy all remove the grid from the set.
        let c = m.reconcile(&[]);
        assert_eq!(c.closed, [window]);
        assert!(m.reconcile(&[]).is_empty());
        assert_eq!(m.window_for_winid(1001), None);
        // A new detachment never reuses an old OS window ID.
        let c = m.reconcile(&[ext(4, 1001, 80, 20)]);
        assert_ne!(c.opened[0].window_id, window);
    }

    #[test]
    fn closing_an_external_window_requests_reattach_and_survives_failure() {
        let mut m = WindowDetachManager::new();
        let window = m.on_win_external_pos(5, 1002, 40, 10).unwrap().window_id;
        assert_eq!(m.on_os_window_close_requested(WindowId::MAIN), None);
        assert_eq!(m.on_os_window_close_requested(window), Some(1002));
        assert_eq!(m.on_os_window_close_requested(window), None, "in progress");
        m.on_reattach_failed(window);
        assert_eq!(m.grid_for_window(window), Some(5), "window kept alive");
        assert_eq!(m.on_os_window_close_requested(window), Some(1002));
        assert_eq!(m.on_grid_left_external(5), Some(window));
        assert!(!m.is_reattaching(window));
    }

    #[test]
    fn restart_unlinks_everything() {
        let mut m = WindowDetachManager::new();
        let a = m.on_win_external_pos(4, 1001, 1, 1).unwrap().window_id;
        let b = m.on_win_external_pos(6, 1003, 1, 1).unwrap().window_id;
        assert_eq!(m.on_restart(), [a, b]);
        assert_eq!(m.entries().count(), 0);
        assert_eq!(m.window_for_winid(1001), None);
        // The new server reuses grid and window numbers freely.
        let c = m.reconcile(&[ext(4, 1001, 2, 2)]);
        assert!(c.closed.is_empty());
        assert!(c.opened[0].window_id.0 > b.0);
    }

    #[test]
    fn focus_requests_only_on_real_changes_and_ignore_echoes() {
        let mut f = FocusSyncState::default();
        let ext = WindowId(2);
        assert_eq!(f.on_os_focus(WindowId::MAIN, None), None);
        assert_eq!(f.on_os_focus(ext, Some(1001)), Some((1001, 1)));
        assert_eq!(f.on_os_focus(ext, Some(1001)), None, "repeated focus");
        // A stale report from before the request does not undo it.
        f.on_nvim_win_enter(1000);
        assert_eq!(f.active_winid, Some(1001));
        f.on_nvim_win_enter(1001);
        assert_eq!(f.on_os_focus(ext, Some(1001)), None, "echo is not a change");
        // Neovim moved on its own: tracked, never raised.
        f.on_nvim_win_enter(1000);
        assert_eq!(f.active_winid, Some(1000));
        assert_eq!(f.active_window, ext);
        assert_eq!(f.on_os_focus(ext, Some(1001)), Some((1001, 2)));
        f.on_set_current_win_result(1, false);
        assert!(f.on_os_focus(ext, Some(1001)).is_none(), "gen 2 pending");
        f.on_set_current_win_result(2, false);
        assert_eq!(f.on_os_focus(ext, Some(1001)), Some((1001, 3)));
        // Successful completion clears `requested` even if no WinEnter echo follows.
        f.on_set_current_win_result(3, true);
        assert_eq!(f.active_winid, Some(1001));
        assert_eq!(f.on_os_focus(ext, Some(1001)), None);
        f.on_nvim_win_enter(1002);
        assert_eq!(f.active_winid, Some(1002));
    }
}
