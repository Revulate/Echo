//! General › Window & startup: starting Echo at sign-in and after a crash.

use super::*;
use crate::backend::autostart::{self, AutostartState};
use crate::backend::lock_utils::MutexExt;

pub(super) const START_WITH_WINDOWS: SettingDescriptor = SettingDescriptor {
    id: "general.start-with-windows",
    label: "Start with Windows",
    aliases: &["autostart", "startup", "sign in", "boot", "login", "launch"],
    control_id: "toggle-start-with-windows",
    disclosures: &[],
};

pub(super) const RESTART_AFTER_CRASH: SettingDescriptor = SettingDescriptor {
    id: "general.restart-after-crash",
    label: "Restart after a crash",
    aliases: &["reopen", "relaunch", "recover", "crashed"],
    control_id: "toggle-restart-after-crash",
    disclosures: &[],
};

/// What the row shows, read from Windows off the UI thread.
struct Entry {
    /// `None` until the first read finishes.
    state: Option<Result<AutostartState, String>>,
    reading: bool,
    /// The value being written, shown until Windows has answered.
    pending: Option<bool>,
}

static ENTRY: Mutex<Entry> = Mutex::new(Entry {
    state: None,
    reading: false,
    pending: None,
});

/// Read the entry again the next time the row is shown: the user may have
/// changed it in Windows meanwhile.
pub(super) fn forget_autostart_state() {
    ENTRY.lock_or_recover().state = None;
}

fn read_entry<T: 'static>(cx: &mut Context<T>) {
    {
        let mut entry = ENTRY.lock_or_recover();
        if entry.state.is_some() || entry.reading {
            return;
        }
        entry.reading = true;
    }
    cx.spawn(async move |host, cx| {
        cx.background_executor()
            .spawn_blocking(|| {
                let state = autostart::state();
                let mut entry = ENTRY.lock_or_recover();
                entry.state = Some(state);
                entry.reading = false;
            })
            .await;
        let _ = host.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

fn write_entry<T: 'static>(enabled: bool, cx: &mut Context<T>) {
    {
        let mut entry = ENTRY.lock_or_recover();
        if entry.pending.is_some() {
            return;
        }
        entry.pending = Some(enabled);
    }
    cx.notify();
    cx.spawn(async move |host, cx| {
        cx.background_executor()
            .spawn_blocking(move || {
                let state = autostart::set(enabled);
                if let Err(error) = &state {
                    crate::log_ui!(warn, "Could not change the sign-in entry: {error}");
                }
                let mut entry = ENTRY.lock_or_recover();
                entry.state = Some(state);
                entry.pending = None;
            })
            .await;
        let _ = host.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// The help line, and whether the switch can be used in this state.
fn describe(state: Option<&Result<AutostartState, String>>) -> (String, bool) {
    const HELP: &str = "Open Echo when you sign in to Windows.";
    match state {
        None => (HELP.to_string(), false),
        Some(Ok(AutostartState::Off | AutostartState::On)) => (HELP.to_string(), true),
        Some(Ok(AutostartState::OtherCopy(command))) => (
            format!(
                "Windows starts another copy of Echo now: {command}. \
                 Turn this on to start this one instead."
            ),
            true,
        ),
        Some(Ok(AutostartState::DisabledByWindows)) => (
            "Echo is turned off under Startup apps in Task Manager. Turn it on there.".to_string(),
            false,
        ),
        Some(Err(error)) => (format!("Windows reported a problem: {error}"), true),
    }
}

pub(super) fn render_start_with_windows<T: 'static>(
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let (is_on, help, enabled) = if autostart::available() {
        read_entry(cx);
        let entry = ENTRY.lock_or_recover();
        let is_on = entry
            .pending
            .unwrap_or(matches!(entry.state, Some(Ok(AutostartState::On))));
        let (help, enabled) = describe(entry.state.as_ref());
        (is_on, help, enabled)
    } else {
        let help = "Not available in a development build or an isolated profile.";
        (false, help.to_string(), false)
    };
    setting_target(
        START_WITH_WINDOWS,
        crate::components::settings::widgets::setting_compact_row(
            "start-with-windows-row",
            START_WITH_WINDOWS.label,
            Some(&help),
            crate::components::settings::widgets::toggle_with_enabled(
                START_WITH_WINDOWS.control_id,
                is_on,
                enabled,
                cx,
                write_entry,
            )
            .aria_label(START_WITH_WINDOWS.label),
            false,
            None,
            stacked,
        ),
    )
}

fn restart_help(paused: bool) -> &'static str {
    if paused {
        "Paused, because Echo was restarted three times within an hour. Works again once \
         fewer than three of those were in the last hour."
    } else {
        "Open Echo again when it stops unexpectedly. Works once Echo has run for a \
         minute, up to three times an hour."
    }
}

pub(super) fn render_restart_after_crash<T: 'static>(
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let is_on = crate::backend::settings::get_restart_after_crash();
    let default = settings_defaults().restart_after_crash;
    setting_target(
        RESTART_AFTER_CRASH,
        crate::components::settings::widgets::setting_compact_row(
            "restart-after-crash-row",
            RESTART_AFTER_CRASH.label,
            Some(restart_help(
                is_on && crate::backend::crash_restart::is_paused(),
            )),
            labelled_toggle(
                RESTART_AFTER_CRASH.control_id,
                RESTART_AFTER_CRASH.label,
                is_on,
                cx,
                |enabled, cx| {
                    crate::backend::settings::set_restart_after_crash(enabled);
                    cx.notify();
                },
            ),
            is_on != default,
            (is_on != default).then(|| {
                setting_reset(
                    "reset-restart-after-crash",
                    RESTART_AFTER_CRASH.label,
                    cx,
                    move |cx| {
                        crate::backend::settings::set_restart_after_crash(default);
                        cx.notify();
                    },
                )
            }),
            stacked,
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn the_switch_is_locked_only_while_windows_decides() {
        assert!(!describe(None).1);
        for state in [
            AutostartState::Off,
            AutostartState::On,
            AutostartState::OtherCopy("x".to_string()),
        ] {
            assert!(describe(Some(&Ok(state))).1);
        }
        assert!(!describe(Some(&Ok(AutostartState::DisabledByWindows))).1);
        assert!(describe(Some(&Err("denied".to_string()))).1);
    }

    #[test]
    fn another_copys_command_is_named() {
        let command = r#""D:\old\echo.exe""#;
        let state = Ok(AutostartState::OtherCopy(command.to_string()));
        assert!(describe(Some(&state)).0.contains(command));
    }
}
