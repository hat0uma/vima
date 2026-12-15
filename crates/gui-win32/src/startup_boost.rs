//! Temporary startup boost for `vima.exe` in normal mode.
//!
//! Until the first frame is drawn the process runs in
//! `ABOVE_NORMAL_PRIORITY_CLASS` with EcoQoS disabled, so the UI, session and
//! GPU-init threads are scheduled on P-cores on hybrid CPUs. [`StartupBoost`]
//! puts both back on [`StartupBoost::release`] (first frame) or on `Drop`
//! (early exit or error). It never lowers a process that was started in
//! `HIGH` or `REALTIME` priority. The Resident Host (`--daemon`) never takes
//! it: it stays resident, and only each session's `nvim --embed` is boosted
//! until its first `flush` (see `gui_core::rpc::transport::ChildGuard`).
use windows::Win32::{
    Foundation::HANDLE,
    System::Threading::{
        ABOVE_NORMAL_PRIORITY_CLASS, BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess,
        GetPriorityClass, IDLE_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS, PROCESS_CREATION_FLAGS,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling, SetPriorityClass,
        SetProcessInformation,
    },
};

pub struct StartupBoost {
    process: HANDLE,
    /// The class to restore; `None` when the priority was left alone.
    original: Option<PROCESS_CREATION_FLAGS>,
    eco_qos_disabled: bool,
}

/// `true` opts the process out of EcoQoS; `false` hands the decision back
/// to the system. Best effort: older Windows rejects the class.
fn set_eco_qos_disabled(process: HANDLE, disabled: bool) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: if disabled {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
        StateMask: 0,
    };
    // SAFETY: `process` is a live process handle and `state` is a valid
    // PROCESS_POWER_THROTTLING_STATE for the duration of the call.
    unsafe {
        SetProcessInformation(
            process,
            ProcessPowerThrottling,
            (&raw const state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .is_ok()
    }
}

impl StartupBoost {
    /// Boost this process until [`Self::release`] or `Drop`.
    pub fn acquire() -> Self {
        // SAFETY: the pseudo handle is always valid and needs no closing.
        Self::acquire_for(unsafe { GetCurrentProcess() })
    }

    /// `process` must stay valid until the guard is released or dropped.
    fn acquire_for(process: HANDLE) -> Self {
        // SAFETY: `process` is a live process handle (see above).
        let class = PROCESS_CREATION_FLAGS(unsafe { GetPriorityClass(process) });
        let original = [
            NORMAL_PRIORITY_CLASS,
            BELOW_NORMAL_PRIORITY_CLASS,
            IDLE_PRIORITY_CLASS,
        ]
        .contains(&class)
        .then(|| unsafe { SetPriorityClass(process, ABOVE_NORMAL_PRIORITY_CLASS) }.ok())
        .flatten()
        .map(|()| class);
        let eco_qos_disabled = set_eco_qos_disabled(process, true);
        log::debug!(
            "startup boost: priority {:#x} -> {}, EcoQoS disabled: {eco_qos_disabled}",
            class.0,
            if original.is_some() {
                "ABOVE_NORMAL"
            } else {
                "unchanged"
            },
        );
        Self {
            process,
            original,
            eco_qos_disabled,
        }
    }

    /// Restore the original priority class and EcoQoS decision.
    pub fn release(self) {
        drop(self);
    }

    fn restore(&mut self) {
        if let Some(class) = self.original.take() {
            // SAFETY: `process` is still valid (see `acquire_for`).
            let _ = unsafe { SetPriorityClass(self.process, class) };
        }
        if std::mem::take(&mut self.eco_qos_disabled) {
            set_eco_qos_disabled(self.process, false);
        }
    }
}

impl Drop for StartupBoost {
    fn drop(&mut self) {
        self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command, Stdio};
    use windows::Win32::System::Threading::{GetProcessInformation, HIGH_PRIORITY_CLASS};

    /// A silent process that waits for its piped stdin, created in `class`.
    fn child(class: PROCESS_CREATION_FLAGS) -> Child {
        Command::new("cmd.exe")
            .args(["/d", "/q", "/c", "set /p x="])
            .creation_flags(0x0800_0000 | class.0) // CREATE_NO_WINDOW
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    fn handle(child: &Child) -> HANDLE {
        HANDLE(child.as_raw_handle())
    }

    fn class(process: HANDLE) -> PROCESS_CREATION_FLAGS {
        PROCESS_CREATION_FLAGS(unsafe { GetPriorityClass(process) })
    }

    /// `None` when this Windows cannot report the state.
    fn throttling(process: HANDLE) -> Option<(u32, u32)> {
        let mut state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ..Default::default()
        };
        unsafe {
            GetProcessInformation(
                process,
                ProcessPowerThrottling,
                (&raw mut state).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }
        .ok()
        .map(|()| (state.ControlMask, state.StateMask))
    }

    fn finish(mut child: Child) {
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn boosts_normal_and_restores_on_release_and_drop() {
        let proc = child(NORMAL_PRIORITY_CLASS);
        let h = handle(&proc);
        assert_eq!(class(h), NORMAL_PRIORITY_CLASS);

        let boost = StartupBoost::acquire_for(h);
        assert_eq!(class(h), ABOVE_NORMAL_PRIORITY_CLASS);
        if boost.eco_qos_disabled
            && let Some(state) = throttling(h)
        {
            assert_eq!(state, (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0));
        }
        boost.release();
        assert_eq!(class(h), NORMAL_PRIORITY_CLASS);
        if let Some(state) = throttling(h) {
            assert_eq!(state, (0, 0));
        }

        {
            let _boost = StartupBoost::acquire_for(h);
            assert_eq!(class(h), ABOVE_NORMAL_PRIORITY_CLASS);
        } // Early exit: Drop restores.
        assert_eq!(class(h), NORMAL_PRIORITY_CLASS);
        if let Some(state) = throttling(h) {
            assert_eq!(state, (0, 0));
        }
        finish(proc);
    }

    #[test]
    fn restores_a_lower_class_and_never_downgrades_high() {
        let low = child(BELOW_NORMAL_PRIORITY_CLASS);
        let boost = StartupBoost::acquire_for(handle(&low));
        assert_eq!(class(handle(&low)), ABOVE_NORMAL_PRIORITY_CLASS);
        drop(boost);
        assert_eq!(class(handle(&low)), BELOW_NORMAL_PRIORITY_CLASS);
        finish(low);

        let high = child(HIGH_PRIORITY_CLASS);
        let boost = StartupBoost::acquire_for(handle(&high));
        assert!(boost.original.is_none());
        assert_eq!(class(handle(&high)), HIGH_PRIORITY_CLASS);
        boost.release();
        assert_eq!(class(handle(&high)), HIGH_PRIORITY_CLASS);
        finish(high);
    }

    #[test]
    fn current_process_round_trips() {
        let h = unsafe { GetCurrentProcess() };
        let before = class(h);
        let boost = StartupBoost::acquire();
        if before == NORMAL_PRIORITY_CLASS {
            assert_eq!(class(h), ABOVE_NORMAL_PRIORITY_CLASS);
        }
        boost.release();
        assert_eq!(class(h), before);
    }
}
