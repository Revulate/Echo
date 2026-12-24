//! Starting Echo again after a crash (Windows, off by default).
//!
//! Windows Error Reporting starts a registered program again when it crashes,
//! so Echo keeps no watchdog process. Windows does not do so for a crash in
//! the first minute, and Echo registers itself for at most [`MAX_RESTARTS`]
//! restarts per [`RESTART_WINDOW`], so a crash that keeps coming back stops
//! after a few tries; a run that reaches the limit registers later, once enough
//! of them are older than that. The new process inherits no environment, so a
//! run on an isolated profile must not register: it would come back on the
//! user's own.

use super::lock_utils::MutexExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

/// Tells a start that Windows made it, after a crash.
pub(crate) const RECOVERY_FLAG: &str = "--crash-recovery";
const RESTARTS_FILE: &str = "crash-restarts.txt";
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(60 * 60);

/// Whether this run may register with Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// Not started, or a run that must never register.
    Off,
    /// Over the restart limit until enough restarts are old enough.
    Paused,
    Allowed,
    /// Echo is quitting or being replaced.
    Stopped,
}

/// Each step returns the registration Windows must have now, if it changed.
struct Registration {
    stage: Stage,
    /// The "Restart after a crash" setting.
    enabled: bool,
}

impl Registration {
    fn apply(&mut self, enabled: bool) -> Option<bool> {
        self.enabled = enabled;
        (self.stage == Stage::Allowed).then_some(enabled)
    }

    fn start(&mut self, stage: Stage, enabled: bool) -> Option<bool> {
        self.stage = stage;
        self.apply(enabled)
    }

    fn resume(&mut self) -> Option<bool> {
        if self.stage != Stage::Paused {
            return None;
        }
        self.start(Stage::Allowed, self.enabled)
    }

    fn stop(&mut self) -> Option<bool> {
        let before = std::mem::replace(&mut self.stage, Stage::Stopped);
        (before == Stage::Allowed).then_some(false)
    }
}

static REGISTRATION: Mutex<Registration> = Mutex::new(Registration {
    stage: Stage::Off,
    enabled: false,
});

/// Take one step and tell Windows before another thread can take the next, so
/// a late [`Registration::resume`] cannot undo [`stop`].
fn step(step: impl FnOnce(&mut Registration) -> Option<bool>) {
    let mut registration = REGISTRATION.lock_or_recover();
    if let Some(enabled) = step(&mut registration) {
        register(enabled);
    }
}

pub fn is_recovery_start(args: &[String]) -> bool {
    args.iter().any(|arg| arg == RECOVERY_FLAG)
}

/// Decide once per GUI run whether it may be restarted, then follow the
/// setting. Call it after the single-instance lock is held.
pub fn start(args: &[String]) {
    if !cfg!(windows) || !crate::storage_roots::may_register_with_system() {
        return;
    }
    let enabled = super::settings::get_restart_after_crash();
    let now = unix_now();
    let restarts = recent_restarts(is_recovery_start(args), now);
    let Some(wait) = pause_after(restarts, now) else {
        step(|registration| registration.start(Stage::Allowed, enabled));
        return;
    };
    step(|registration| registration.start(Stage::Paused, enabled));
    if enabled {
        super::reliability::note_startup_degraded_feature(
            "Echo will not restart itself again for now",
            format!(
                "Windows restarted it {MAX_RESTARTS} times within an hour. If it crashes \
                 in the next {} min, start it yourself.",
                wait.as_secs().div_ceil(60)
            ),
        );
    }
    super::bridge::get_runtime().spawn(async move {
        tokio::time::sleep(wait).await;
        step(Registration::resume);
    });
}

/// Whether the restart limit keeps this run from being restarted for now.
pub fn is_paused() -> bool {
    REGISTRATION.lock_or_recover().stage == Stage::Paused
}

/// Follow the "Restart after a crash" setting.
pub fn apply(enabled: bool) {
    step(|registration| registration.apply(enabled));
}

/// Echo is quitting or being replaced by an update: a crash from here on must
/// not bring it back.
pub fn stop() {
    step(Registration::stop);
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// How long the limit holds after `restarts`, all within the window before
/// `now`; `None` while another restart is allowed.
fn pause_after(mut restarts: Vec<u64>, now: u64) -> Option<Duration> {
    let over = restarts.len().checked_sub(MAX_RESTARTS)?;
    restarts.sort_unstable();
    // Once this one is too old to count, fewer than the limit are left.
    let ends = restarts[over] + RESTART_WINDOW.as_secs();
    Some(Duration::from_secs(ends.saturating_sub(now)))
}

/// When Windows restarted Echo within the last [`RESTART_WINDOW`], counting
/// this start when it is one.
fn recent_restarts(recovering: bool, now: u64) -> Vec<u64> {
    let Some(path) = restarts_path() else {
        return Vec::new();
    };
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
        assert_eq!(REGISTRATION.lock_or_recover().stage, Stage::Off);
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
    fn the_limit_ends_once_enough_restarts_are_old() {
        let window = RESTART_WINDOW.as_secs();
        let now = 1_000_000;
        assert_eq!(pause_after(Vec::new(), now), None);
        assert_eq!(pause_after(vec![now - 20, now - 10], now), None);
        for restarts in [
            vec![now - 2400, now - 1200, now],
            vec![now, now - 2400, now - 1200],
            vec![now - 3000, now - 2400, now - 1200, now],
        ] {
            let wait = pause_after(restarts.clone(), now).unwrap();
            assert_eq!(wait.as_secs(), window - 2400);
            let recorded: String = restarts.iter().map(|time| format!("{time}\n")).collect();
            let left = |at| within_window(&recorded, at).len();
            assert_eq!(left(now + wait.as_secs()), MAX_RESTARTS - 1);
            assert_eq!(left(now + wait.as_secs() - 1), MAX_RESTARTS);
        }
    }

    #[test]
    fn a_paused_run_registers_later_unless_echo_is_quitting() {
        let new = || Registration {
            stage: Stage::Off,
            enabled: false,
        };
        // Following the setting never registers a run that may not.
        assert_eq!(new().apply(true), None);
        assert_eq!(new().resume(), None);

        let mut registration = new();
        assert_eq!(registration.start(Stage::Paused, true), None);
        assert_eq!(registration.resume(), Some(true));
        assert_eq!(registration.apply(false), Some(false));
        assert_eq!(registration.stop(), Some(false));
        assert_eq!(registration.apply(true), None);

        // The setting as it is when the pause ends counts.
        let mut registration = new();
        assert_eq!(registration.start(Stage::Paused, true), None);
        assert_eq!(registration.apply(false), None);
        assert_eq!(registration.resume(), Some(false));

        let mut registration = new();
        assert_eq!(registration.start(Stage::Paused, true), None);
        assert_eq!(registration.stop(), None);
        assert_eq!(registration.resume(), None);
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
