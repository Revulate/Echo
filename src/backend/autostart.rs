//! Whether Windows starts Echo when the user signs in.
//!
//! The registry is the only record: the user's `Run` key holds Echo's command,
//! and Windows keeps its own on/off switch (Task Manager's Startup apps)
//! beside it. Nothing is stored in Echo's settings, so an imported or
//! exported settings file cannot turn this on, and nothing is written except
//! by [`set`], which the settings switch calls. Every call here touches the
//! registry, so call it off the UI thread.

use std::path::Path;
use windows_registry::CURRENT_USER;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Where Windows records which `Run` entries the user switched off.
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const VALUE_NAME: &str = "Echo";
/// `HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND)`: the key or value is not there.
const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutostartState {
    Off,
    On,
    /// The entry starts another copy of Echo; this is its command.
    OtherCopy(String),
    /// The entry is there, for this copy or another, but the user switched it
    /// off in Windows. Writing the entry again does not switch it on.
    DisabledByWindows,
}

/// Whether this run may read or change the entry at all: a development build
/// or an isolated profile must leave the user's sign-in alone.
pub fn available() -> bool {
    crate::storage_roots::may_register_with_system()
}

/// The command stored for `exe`, quoted because the path can hold spaces.
fn run_command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

/// Windows sets the low bit of the first byte for an entry that is switched off.
fn is_switched_off(approved: Option<&[u8]>) -> bool {
    approved
        .and_then(|value| value.first())
        .is_some_and(|flags| flags & 1 == 1)
}

fn classify(command: Option<String>, approved: Option<&[u8]>, exe: &Path) -> AutostartState {
    match command {
        None => AutostartState::Off,
        Some(_) if is_switched_off(approved) => AutostartState::DisabledByWindows,
        Some(command) if command.to_lowercase() != run_command(exe).to_lowercase() => {
            AutostartState::OtherCopy(command)
        }
        Some(_) => AutostartState::On,
    }
}

fn found<T>(result: windows_registry::Result<T>) -> Result<Option<T>, String> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.code().0 == NOT_FOUND => Ok(None),
        Err(error) => Err(error.to_string()),
    }
}

fn current_exe() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|error| error.to_string())
}

/// Read the entry as Windows has it now.
pub fn state() -> Result<AutostartState, String> {
    if !available() {
        return Ok(AutostartState::Off);
    }
    let command = found(
        CURRENT_USER
            .open(RUN_KEY)
            .and_then(|key| key.get_string(VALUE_NAME)),
    )?;
    let approved = found(
        CURRENT_USER
            .open(APPROVED_KEY)
            .and_then(|key| key.get_value(VALUE_NAME)),
    )?;
    Ok(classify(command, approved.as_deref(), &current_exe()?))
}

/// Add the entry for this copy of Echo, or remove the entry, and report what
/// Windows has afterwards.
pub fn set(enabled: bool) -> Result<AutostartState, String> {
    if !available() {
        return Err("This run of Echo cannot change it".to_string());
    }
    if enabled {
        let command = run_command(&current_exe()?);
        CURRENT_USER
            .create(RUN_KEY)
            .and_then(|key| key.set_string(VALUE_NAME, &command))
            .map_err(|error| error.to_string())?;
    } else {
        found(
            CURRENT_USER
                .create(RUN_KEY)
                .and_then(|key| key.remove_value(VALUE_NAME)),
        )?;
    }
    state()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_test_run_never_touches_the_registry() {
        assert!(crate::storage_roots::is_isolated());
        assert!(!available());
        assert_eq!(state(), Ok(AutostartState::Off));
        assert!(set(true).is_err());
        assert!(set(false).is_err());
    }

    #[test]
    fn the_entry_is_on_only_for_this_copy_and_while_windows_allows_it() {
        let exe = Path::new(r"C:\Program Files\Echo\echo.exe");
        let own = Some(r#""C:\Program Files\Echo\echo.exe""#.to_string());
        assert_eq!(run_command(exe), own.clone().unwrap());

        assert_eq!(classify(None, None, exe), AutostartState::Off);
        // Windows keeps its switch after the entry itself is gone.
        assert_eq!(classify(None, Some(&[3, 0]), exe), AutostartState::Off);
        assert_eq!(classify(own.clone(), None, exe), AutostartState::On);
        assert_eq!(
            classify(own.clone(), Some(&[2, 0, 0]), exe),
            AutostartState::On
        );
        assert_eq!(classify(own.clone(), Some(&[]), exe), AutostartState::On);
        assert_eq!(
            classify(own.clone(), Some(&[3, 0, 0]), exe),
            AutostartState::DisabledByWindows
        );
        assert_eq!(
            classify(own.map(|own| own.to_uppercase()), None, exe),
            AutostartState::On
        );

        let other = r#""D:\old\echo.exe""#.to_string();
        for approved in [None, Some(&[2, 0, 0][..])] {
            assert_eq!(
                classify(Some(other.clone()), approved, exe),
                AutostartState::OtherCopy(other.clone())
            );
        }
        // Windows starts neither copy while the entry is switched off.
        assert_eq!(
            classify(Some(other), Some(&[3, 0, 0]), exe),
            AutostartState::DisabledByWindows
        );
    }
}
