//! Starting Echo again after a crash (Windows, off by default).
//!
//! Windows Error Reporting starts a registered program again when it crashes,
//! so Echo keeps no watchdog process. Windows does not do so for a crash in
//! the first minute, and Echo registers itself for at most [`MAX_RESTARTS`]
//! restarts per [`RESTART_WINDOW`], so a crash that keeps coming back stops
//! after a few tries. The new process inherits no environment, so a run on an
//! isolated profile must not register: it would come back on the user's own.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Tells a start that Windows made it, after a crash.
const RECOVERY_FLAG: &str = "--crash-recovery";
const RESTARTS_FILE: &str = "crash-restarts.txt";
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60 * 60);

/// This run may register: [`start`] found it on the user's own profile and
/// within the restart limit, and Echo is not quitting.
static ALLOWED: AtomicBool = AtomicBool::new(false);

pub fn is_recovery_start(args: &[String]) -> bool {
    args.iter().any(|arg| arg == RECOVERY_FLAG)
}

/// Decide once per GUI run whether it may be restarted, then follow the
/// setting. Call it after the single-instance lock is held.
pub fn start(args: &[String]) {
    if !cfg!(windows) || !crate::storage_roots::may_register_with_system() {
        return;
    }
    let recovering = is_recovery_start(args);
    if recent_restarts(recovering).len() >= MAX_RESTARTS {
        if recovering {
            super::reliability::note_startup_degraded_feature(
                "Echo will not restart itself again for now",
                format!(
                    "Windows restarted it {MAX_RESTARTS} times within an hour. \
                     After another crash, start it yourself."
                ),
            );
        }
        return;
    }
    ALLOWED.store(true, Ordering::Release);
    apply(super::settings::get_restart_after_crash());
}

/// Follow the "Restart after a crash" setting.
pub fn apply(enabled: bool) {
    if ALLOWED.load(Ordering::Acquire) {
        register(enabled);
    }
}

/// Echo is quitting or being replaced by an update: a crash from here on must
/// not bring it back.
pub fn stop() {
    if ALLOWED.swap(false, Ordering::AcqRel) {
        register(false);
    }
}

/// When Windows restarted Echo within the last [`RESTART_WINDOW`], counting
/// this start when it is one.
fn recent_restarts(recovering: bool) -> Vec<u64> {
    let Some(path) = restarts_path() else {
        return Vec::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let recorded = std::fs::read_to_string(&path).unwrap_or_default();
    let mut restarts = within_window(&recorded, now);
    if recovering {
        restarts.push(now);
        let lines: String = restarts.iter().map(|time| format!("{time}\n")).collect();
        if let Err(error) = std::fs::write(&path, lines) {
            crate::log_app!(
                warn,
                "Could not record the restart in {}: {error}",
                path.display()
            );
            // Without a record the limit cannot work, so do not go on.
            restarts.resize(MAX_RESTARTS, now);
        }
    }
    restarts
}

/// The Unix times in `recorded`, one per line, that are at most
/// [`RESTART_WINDOW`] old. One in the future comes from a changed clock.
fn within_window(recorded: &str, now: u64) -> Vec<u64> {
    recorded
        .lines()
        .filter_map(|line| line.trim().parse::<u64>().ok())
        .filter(|&time| {
            now.checked_sub(time)
                .is_some_and(|age| age < RESTART_WINDOW.as_secs())
        })
        .collect()
}

fn restarts_path() -> Option<PathBuf> {
    crate::storage_roots::config_root().map(|root| root.join(RESTARTS_FILE))
}

/// What Windows passes to the restarted Echo.
#[cfg(any(windows, test))]
fn restart_arguments(safe_mode: bool) -> String {
    if safe_mode {
        format!("{RECOVERY_FLAG} {}", super::reliability::SAFE_MODE_FLAG)
    } else {
        RECOVERY_FLAG.to_string()
    }
}

#[cfg(windows)]
fn register(enabled: bool) {
    const RESTART_NO_HANG: u32 = 2;
    const RESTART_NO_PATCH: u32 = 4;
    const RESTART_NO_REBOOT: u32 = 8;
    const SEM_NOGPFAULTERRORBOX: u32 = 2;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn RegisterApplicationRestart(command_line: *const u16, flags: u32) -> i32;
        fn UnregisterApplicationRestart() -> i32;
        fn GetErrorMode() -> u32;
        fn SetErrorMode(mode: u32) -> u32;
    }

    let result = if enabled {
        let arguments: Vec<u16> = restart_arguments(super::reliability::is_safe_mode())
            .encode_utf16()
            .chain(Some(0))
            .collect();
        // SAFETY: `arguments` is NUL-terminated and copied during the call;
        // the error-mode calls take no pointers.
        unsafe {
            // Some launchers pass on a mode that keeps Windows from handling
            // a crash at all, and with it the restart.
            SetErrorMode(GetErrorMode() & !SEM_NOGPFAULTERRORBOX);
            RegisterApplicationRestart(
                arguments.as_ptr(),
                RESTART_NO_HANG | RESTART_NO_PATCH | RESTART_NO_REBOOT,
            )
        }
    } else {
        // SAFETY: the call takes no arguments; it fails harmlessly when
        // nothing is registered.
        unsafe { UnregisterApplicationRestart() };
        0
    };
    if result < 0 {
        crate::log_app!(
            warn,
            "Windows will not restart Echo after a crash (error {result:#x})"
        );
    }
}

#[cfg(not(windows))]
fn register(_enabled: bool) {}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_test_run_never_registers() {
        start(&args(&[RECOVERY_FLAG]));
        assert!(!ALLOWED.load(Ordering::Acquire));
        assert!(!restarts_path().unwrap().exists());
    }

    #[test]
    fn the_restarted_echo_knows_why_and_keeps_safe_mode() {
        for (safe_mode, expected) in [
            (false, &["--crash-recovery"][..]),
            (true, &["--crash-recovery", "--safe-mode"]),
        ] {
            let arguments = restart_arguments(safe_mode);
            let split: Vec<&str> = arguments.split(' ').collect();
            assert_eq!(split, expected);
            assert!(is_recovery_start(&args(&split)));
        }
        assert!(!is_recovery_start(&args(&["--safe-mode"])));
    }

    #[test]
    fn only_restarts_within_the_window_count() {
        let window = RESTART_WINDOW.as_secs();
        let now = 1_000_000;
        let recorded = format!(
            "{}\n{}\nnot a time\n{}\n{}\n",
            now - window,
            now - window + 1,
            now,
            now + 1,
        );
        assert_eq!(within_window(&recorded, now), [now - window + 1, now]);
        assert!(within_window("", now).is_empty());
    }

    #[test]
    fn a_crash_that_keeps_coming_back_stops_after_three_restarts() {
        // Each run lives a little over the minute Windows asks for.
        let (mut recorded, mut now, mut restarts) = (String::new(), 1_000_000, 0);
        while within_window(&recorded, now).len() < MAX_RESTARTS {
            now += 66;
            restarts += 1;
            recorded.push_str(&format!("{now}\n"));
            assert!(restarts <= MAX_RESTARTS);
        }
        assert_eq!(restarts, MAX_RESTARTS);
    }
}
