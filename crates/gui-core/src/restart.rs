//! FR-5 `:restart` state machine.
//!
//! Ground truth (doc/DECISIONS.md 5.1, Neovim 0.13-dev):
//! * The `restart` UI event (`["restart", listen_addr, chan_config]`) arrives
//!   *before* Neovim checks for unsaved changes. `listen_addr` uses forward
//!   slashes (`//./pipe/nvim.<pid>.0`).
//! * On `E37`, or when `set confirm` opens a prompt, the old channel stays
//!   open and still needs keyboard input. Canceling the prompt kills the new
//!   server and resets `v:exitreason` to `""`. The prompt itself shows up as
//!   mode `cmdline_normal`, and requests are still answered during it.
//! * So a restart is only *pending* until the old channel actually closes
//!   (after every already received UI event has been processed). Only then
//!   does the GUI connect to the new server: `nvim_chan_set(0, chan_config)`
//!   before `nvim_ui_attach`, `nvim_set_client_info` again, and the new
//!   channel ID passed to the Lua SDK.
//! * The restarted server is not a child of the GUI. With
//!   `chan_config = {detach = false}` it exits when the GUI's channel closes.
//! * A normal `:qall`, an unexpected disconnect or a child exit is never a
//!   restart, and the GUI never starts a second `nvim` or retries on its own.

use std::fmt;
use std::time::Instant;

use rmpv::Value;

use crate::rpc::is_valid_local_pipe_addr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestartStage {
    WaitingChannelClose,
    ConnectingPipe,
    RestoringChannel,
    AttachingUi,
    RebuildingSession,
}

impl fmt::Display for RestartStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WaitingChannelClose => "waiting for the old channel to close",
            Self::ConnectingPipe => "connecting to the new server",
            Self::RestoringChannel => "restoring channel settings",
            Self::AttachingUi => "attaching the UI",
            Self::RebuildingSession => "rebuilding the session",
        })
    }
}

/// Timestamps for NFR-4 restart measurements. GUI reconnect time is
/// `old_channel_closed_at..first_flush_at`; the rest is Neovim's own exit and
/// startup.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RestartTimings {
    pub restart_received_at: Option<Instant>,
    pub old_channel_closed_at: Option<Instant>,
    pub pipe_connected_at: Option<Instant>,
    pub chan_restored_at: Option<Instant>,
    pub reattached_at: Option<Instant>,
    pub first_flush_at: Option<Instant>,
}

impl RestartTimings {
    fn since(&self, at: Option<Instant>) -> Option<f64> {
        Some(
            at?.saturating_duration_since(self.restart_received_at?)
                .as_secs_f64()
                * 1000.0,
        )
    }

    /// Cumulative milliseconds since the `restart` event, per checkpoint.
    pub fn checkpoints_ms(&self) -> [(&'static str, Option<f64>); 5] {
        [
            (
                "old_channel_closed_ms",
                self.since(self.old_channel_closed_at),
            ),
            ("pipe_connected_ms", self.since(self.pipe_connected_at)),
            ("chan_restored_ms", self.since(self.chan_restored_at)),
            ("reattached_ms", self.since(self.reattached_at)),
            ("first_flush_ms", self.since(self.first_flush_at)),
        ]
    }

    /// Whether the checkpoints happened in the required order.
    pub fn is_ordered(&self) -> bool {
        let points = [
            self.restart_received_at,
            self.old_channel_closed_at,
            self.pipe_connected_at,
            self.chan_restored_at,
            self.reattached_at,
            self.first_flush_at,
        ];
        points.iter().all(Option::is_some) && points.windows(2).all(|w| w[0] <= w[1])
    }

    pub fn to_json_line(&self) -> String {
        let fields: Vec<String> = self
            .checkpoints_ms()
            .iter()
            .map(|(key, value)| match value {
                Some(ms) => format!("\"restart_{key}\":{ms:.3}"),
                None => format!("\"restart_{key}\":null"),
            })
            .collect();
        format!("{{{}}}", fields.join(","))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RestartState {
    Idle,
    /// The old grid stays interactive: a `confirm` prompt may need input.
    Pending {
        listen_addr: String,
        chan_config: Value,
        received_at: Instant,
    },
    Reconnecting {
        listen_addr: String,
        chan_config: Value,
        stage: RestartStage,
        timings: RestartTimings,
    },
    Failed {
        listen_addr: String,
        chan_config: Value,
        stage: RestartStage,
        reason: String,
    },
}

#[derive(Debug)]
pub struct RestartController {
    state: RestartState,
    /// Identifies the pending restart that an asynchronous `v:exitreason`
    /// check belongs to.
    token: u64,
    /// The failure happened while the old channel was still open, so a
    /// canceled restart returns to normal editing.
    failed_while_open: bool,
    last_timings: Option<RestartTimings>,
}

impl Default for RestartController {
    fn default() -> Self {
        Self::new()
    }
}

impl RestartController {
    pub fn new() -> Self {
        Self {
            state: RestartState::Idle,
            token: 0,
            failed_while_open: false,
            last_timings: None,
        }
    }

    pub fn state(&self) -> &RestartState {
        &self.state
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.state, RestartState::Pending { .. })
    }

    pub fn is_reconnecting(&self) -> bool {
        matches!(self.state, RestartState::Reconnecting { .. })
    }

    pub fn reconnecting_stage(&self) -> Option<RestartStage> {
        match &self.state {
            RestartState::Reconnecting { stage, .. } => Some(*stage),
            _ => None,
        }
    }

    pub fn is_failed(&self) -> bool {
        matches!(self.state, RestartState::Failed { .. })
    }

    /// The token of the current pending restart, for exit reason checks.
    pub fn pending_token(&self) -> Option<u64> {
        self.is_pending().then_some(self.token)
    }

    pub fn last_timings(&self) -> Option<RestartTimings> {
        self.last_timings
    }

    /// Record a `restart` UI event. Reconnection waits for the old channel.
    pub fn on_restart_event(
        &mut self,
        listen_addr: String,
        chan_config: Value,
        transport_supports_restart: bool,
    ) -> Result<(), String> {
        if !transport_supports_restart {
            // Windows remote restart is out of scope (FR-5): a WSL or SSH
            // connection simply ends like a normal exit.
            return Err("restart is only supported for local Neovim on Windows".into());
        }
        self.token += 1;
        if !is_valid_local_pipe_addr(&listen_addr) {
            let reason = format!("refusing to connect to non-local address '{listen_addr}'");
            self.state = RestartState::Failed {
                listen_addr,
                chan_config,
                stage: RestartStage::ConnectingPipe,
                reason: reason.clone(),
            };
            self.failed_while_open = true;
            return Err(reason);
        }
        self.failed_while_open = false;
        self.state = RestartState::Pending {
            listen_addr,
            chan_config,
            received_at: Instant::now(),
        };
        Ok(())
    }

    /// `E37` or a canceled confirm prompt: the old channel keeps running and
    /// editing continues uninterrupted.
    pub fn cancel_if_pending(&mut self) -> bool {
        let cancel = self.is_pending() || (self.is_failed() && self.failed_while_open);
        if cancel {
            self.state = RestartState::Idle;
            self.failed_while_open = false;
        }
        cancel
    }

    pub fn on_old_channel_confirmed_alive(&mut self) -> bool {
        self.cancel_if_pending()
    }

    /// Result of a non-blocking `v:exitreason` check sent while pending.
    /// Neovim resets it to `""` when the restart is aborted.
    pub fn on_exit_reason(&mut self, token: u64, exit_reason: &str) -> bool {
        token == self.token && exit_reason != "restart" && self.cancel_if_pending()
    }

    /// The old channel reached EOF. Only a pending restart reconnects; any
    /// other close is a normal exit or a disconnect.
    pub fn on_old_channel_closed(&mut self) -> Option<(String, Value, RestartTimings)> {
        self.failed_while_open = false;
        // A failure banner (with Retry and Exit) stays as it is.
        let RestartState::Pending {
            listen_addr,
            chan_config,
            received_at,
        } = self.state.clone()
        else {
            return None;
        };
        let timings = RestartTimings {
            restart_received_at: Some(received_at),
            old_channel_closed_at: Some(Instant::now()),
            ..RestartTimings::default()
        };
        self.state = RestartState::Reconnecting {
            listen_addr: listen_addr.clone(),
            chan_config: chan_config.clone(),
            stage: RestartStage::ConnectingPipe,
            timings,
        };
        Some((listen_addr, chan_config, timings))
    }

    /// Advance to `stage`, recording when the previous one completed.
    pub fn on_stage(&mut self, stage: RestartStage) {
        if let RestartState::Reconnecting {
            stage: current,
            timings,
            ..
        } = &mut self.state
        {
            let now = Some(Instant::now());
            match stage {
                RestartStage::RestoringChannel => timings.pipe_connected_at = now,
                RestartStage::AttachingUi => timings.chan_restored_at = now,
                RestartStage::RebuildingSession => timings.reattached_at = now,
                RestartStage::WaitingChannelClose | RestartStage::ConnectingPipe => {}
            }
            *current = stage;
        }
    }

    pub fn current_stage(&self) -> Option<RestartStage> {
        match &self.state {
            RestartState::Reconnecting { stage, .. } | RestartState::Failed { stage, .. } => {
                Some(*stage)
            }
            RestartState::Pending { .. } => Some(RestartStage::WaitingChannelClose),
            RestartState::Idle => None,
        }
    }

    /// The new server committed its first frame: input resumes.
    pub fn on_first_flush(&mut self) -> Option<RestartTimings> {
        let RestartState::Reconnecting { mut timings, .. } = self.state else {
            return None;
        };
        timings.first_flush_at = Some(Instant::now());
        self.state = RestartState::Idle;
        self.last_timings = Some(timings);
        Some(timings)
    }

    /// Waiting, connecting or restoring failed. The GUI stays up and shows the
    /// stage and reason with Retry and Exit choices; it never retries alone.
    pub fn on_reconnect_failure(&mut self, stage: RestartStage, reason: String) {
        let (listen_addr, chan_config) =
            match std::mem::replace(&mut self.state, RestartState::Idle) {
                RestartState::Pending {
                    listen_addr,
                    chan_config,
                    ..
                }
                | RestartState::Reconnecting {
                    listen_addr,
                    chan_config,
                    ..
                }
                | RestartState::Failed {
                    listen_addr,
                    chan_config,
                    ..
                } => (listen_addr, chan_config),
                RestartState::Idle => (String::new(), Value::Nil),
            };
        self.failed_while_open = false;
        self.state = RestartState::Failed {
            listen_addr,
            chan_config,
            stage,
            reason,
        };
    }

    /// A user-initiated retry of the same validated local address.
    pub fn request_manual_retry(&mut self) -> Option<(String, Value)> {
        let RestartState::Failed {
            listen_addr,
            chan_config,
            ..
        } = &self.state
        else {
            return None;
        };
        // The old channel may still be open after an invalid address; a
        // retry would also race it. Validate again on every attempt.
        if self.failed_while_open || !is_valid_local_pipe_addr(listen_addr) {
            return None;
        }
        let (listen_addr, chan_config) = (listen_addr.clone(), chan_config.clone());
        let now = Some(Instant::now());
        self.state = RestartState::Reconnecting {
            listen_addr: listen_addr.clone(),
            chan_config: chan_config.clone(),
            stage: RestartStage::ConnectingPipe,
            timings: RestartTimings {
                restart_received_at: now,
                old_channel_closed_at: now,
                ..RestartTimings::default()
            },
        };
        Some((listen_addr, chan_config))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDR: &str = "//./pipe/nvim.1234.0";

    fn config() -> Value {
        Value::Map(vec![("detach".into(), false.into())])
    }

    fn pending() -> RestartController {
        let mut c = RestartController::new();
        c.on_restart_event(ADDR.into(), config(), true).unwrap();
        c
    }

    #[test]
    fn restart_waits_for_the_old_channel_then_reconnects_in_order() {
        let mut c = pending();
        assert!(c.is_pending());
        assert_eq!(c.current_stage(), Some(RestartStage::WaitingChannelClose));
        let token = c.pending_token().unwrap();
        // The confirm prompt is still open: exitreason stays "restart".
        assert!(!c.on_exit_reason(token, "restart"));
        assert!(c.is_pending());
        let (addr, cfg, timings) = c.on_old_channel_closed().unwrap();
        assert_eq!(addr, ADDR);
        assert_eq!(cfg, config(), "chan_config passed through unchanged");
        assert!(timings.old_channel_closed_at.is_some());
        assert!(c.is_reconnecting());
        assert_eq!(c.pending_token(), None);
        for stage in [
            RestartStage::RestoringChannel,
            RestartStage::AttachingUi,
            RestartStage::RebuildingSession,
        ] {
            c.on_stage(stage);
            assert_eq!(c.current_stage(), Some(stage));
        }
        let timings = c.on_first_flush().unwrap();
        assert!(timings.is_ordered());
        assert_eq!(c.state(), &RestartState::Idle);
        assert_eq!(c.last_timings(), Some(timings));
        let json = timings.to_json_line();
        for key in ["restart_old_channel_closed_ms", "restart_first_flush_ms"] {
            assert!(json.contains(key), "{json}");
        }
        assert!(!json.contains("null"));
        assert_eq!(c.on_first_flush(), None);
    }

    #[test]
    fn remote_and_non_local_addresses_never_connect() {
        let mut c = RestartController::new();
        assert!(c.on_restart_event(ADDR.into(), config(), false).is_err());
        assert_eq!(c.state(), &RestartState::Idle, "remote: normal exit path");
        assert_eq!(c.on_old_channel_closed(), None);

        for addr in [
            r"\\server\pipe\nvim",
            "//./pipe/../evil",
            "//./pipe/a/b",
            "127.0.0.1:6666",
            "/tmp/nvim.sock",
            "",
        ] {
            let mut c = RestartController::new();
            let reason = c.on_restart_event(addr.into(), config(), true).unwrap_err();
            assert!(reason.contains("non-local"));
            assert!(matches!(
                c.state(),
                RestartState::Failed {
                    stage: RestartStage::ConnectingPipe,
                    ..
                }
            ));
            assert_eq!(c.on_old_channel_closed(), None, "{addr}");
            assert!(c.is_failed(), "failure stays visible after EOF");
            assert_eq!(c.request_manual_retry(), None);
        }
    }

    #[test]
    fn e37_or_canceled_confirm_returns_to_editing() {
        let mut c = pending();
        let token = c.pending_token().unwrap();
        // A check from an older restart cannot cancel this one.
        assert!(!c.on_exit_reason(token - 1, ""));
        assert!(c.on_exit_reason(token, ""));
        assert_eq!(c.state(), &RestartState::Idle);
        // A later disconnect is not a restart.
        assert_eq!(c.on_old_channel_closed(), None);

        let mut c = pending();
        assert!(c.on_old_channel_confirmed_alive());
        assert!(!c.cancel_if_pending());

        // Invalid address followed by E37: editing simply continues.
        let mut c = RestartController::new();
        let _ = c.on_restart_event("tcp:1".into(), config(), true);
        assert!(c.cancel_if_pending());
        assert_eq!(c.state(), &RestartState::Idle);
    }

    #[test]
    fn normal_exit_and_disconnect_never_restart() {
        let mut c = RestartController::new();
        assert_eq!(c.on_old_channel_closed(), None);
        assert_eq!(c.state(), &RestartState::Idle);
        assert_eq!(c.request_manual_retry(), None);
        assert!(!c.cancel_if_pending());
    }

    #[test]
    fn failures_keep_stage_and_reason_and_retry_only_on_request() {
        let mut c = pending();
        assert_eq!(c.reconnecting_stage(), None);
        c.on_old_channel_closed().unwrap();
        assert_eq!(c.reconnecting_stage(), Some(RestartStage::ConnectingPipe));
        c.on_stage(RestartStage::RestoringChannel);
        assert_eq!(c.reconnecting_stage(), Some(RestartStage::RestoringChannel));
        c.on_reconnect_failure(RestartStage::RestoringChannel, "nvim_chan_set: boom".into());
        assert_eq!(c.reconnecting_stage(), None);
        let RestartState::Failed {
            stage,
            reason,
            listen_addr,
            ..
        } = c.state()
        else {
            panic!("expected failure")
        };
        assert_eq!(*stage, RestartStage::RestoringChannel);
        assert_eq!(reason, "nvim_chan_set: boom");
        assert_eq!(listen_addr, ADDR);
        assert!(!c.cancel_if_pending(), "a closed channel cannot be resumed");
        assert_eq!(c.on_old_channel_closed(), None);
        assert!(c.is_failed(), "no automatic retry");
        let (addr, cfg) = c.request_manual_retry().unwrap();
        assert_eq!((addr.as_str(), cfg), (ADDR, config()));
        assert!(c.is_reconnecting());
        assert_eq!(c.request_manual_retry(), None, "one attempt at a time");
        c.on_reconnect_failure(RestartStage::ConnectingPipe, "gone".into());
        assert!(c.request_manual_retry().is_some());
        assert!(c.on_first_flush().is_some());
    }
}
