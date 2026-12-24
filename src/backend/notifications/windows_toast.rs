//! Windows toasts filed under Echo's own name.
//!
//! Windows files a toast from an app without an installer package under an
//! AppUserModelID, and shows the name and icon registered for that id in the
//! user's registry. Echo registers its id when it shows its first toast and
//! removes it when desktop notifications are turned off. Everything here runs
//! on the notification thread.
//!
//! A click reaches Echo only while the process that showed the toast runs and
//! the toast has not been dismissed.

use crate::backend::ui_actions::NotificationTarget;
use crate::identity::APP_ID;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use tauri_winrt_notification::{Duration, Toast};
use windows_registry::CURRENT_USER;

static ICON: &[u8] = include_bytes!("../../../assets/echo-notification.png");
const ICON_FILE: &str = "notification-icon.png";

/// Echo's id is registered, as far as this process knows.
static REGISTERED: AtomicBool = AtomicBool::new(false);

fn registry_key() -> String {
    format!(r"Software\Classes\AppUserModelId\{APP_ID}")
}

/// Registry values naming Echo to Windows.
fn identity_values(icon: &Path) -> [(&'static str, String); 2] {
    [
        ("DisplayName", "Echo".to_string()),
        ("IconUri", icon.to_string_lossy().into_owned()),
    ]
}

/// Only a release build on the user's own profile may write to the registry:
/// not a development build, nor a benchmark or test profile.
fn may_register(debug_build: bool, isolated: bool) -> bool {
    !debug_build && !isolated
}

/// Where the icon goes, or `None` when this run must leave the registry alone.
fn icon_path() -> Option<PathBuf> {
    if !may_register(cfg!(debug_assertions), crate::storage_roots::is_isolated()) {
        return None;
    }
    crate::storage_roots::data_root().map(|root| root.join(ICON_FILE))
}

fn register(icon: &Path) -> Result<(), String> {
    if std::fs::read(icon).ok().as_deref() != Some(ICON) {
        if let Some(directory) = icon.parent() {
            std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        }
        std::fs::write(icon, ICON).map_err(|error| error.to_string())?;
    }
    let key = CURRENT_USER
        .create(registry_key())
        .map_err(|error| error.to_string())?;
    for (name, value) in identity_values(icon) {
        if key.get_string(name).ok().as_ref() != Some(&value) {
            key.set_string(name, &value)
                .map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

/// Echo's id once it is registered. Without it toasts keep the id of
/// PowerShell, which every Windows install has.
fn app_id() -> Option<&'static str> {
    if !REGISTERED.load(Ordering::Relaxed) {
        let icon = icon_path()?;
        if let Err(error) = register(&icon) {
            crate::log_ui!(warn, "Could not register Echo for notifications: {error}");
            return None;
        }
        REGISTERED.store(true, Ordering::Relaxed);
    }
    Some(APP_ID)
}

/// Remove what [`register`] wrote.
pub(super) fn forget_identity() {
    let Some(icon) = icon_path() else {
        return;
    };
    REGISTERED.store(false, Ordering::Relaxed);
    let _ = std::fs::remove_file(icon);
    let key = registry_key();
    if CURRENT_USER.open(&key).is_ok()
        && let Err(error) = CURRENT_USER.remove_tree(&key)
    {
        crate::log_ui!(warn, "Could not remove Echo's notification id: {error}");
    }
}

/// Show a silent toast. A click brings Echo forward and opens `target`.
pub(super) fn show(title: &str, body: &str, target: NotificationTarget) -> Result<(), String> {
    Toast::new(app_id().unwrap_or(Toast::POWERSHELL_APP_ID))
        .title(title)
        .text1(body)
        .sound(None)
        .duration(Duration::Short)
        .on_activated(move |_action| {
            crate::backend::push_ui_action(crate::backend::UiAction::OpenNotificationTarget(
                target.clone(),
            ));
            Ok(())
        })
        .show()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn only_a_release_build_on_the_users_profile_touches_the_registry() {
        assert!(may_register(false, false));
        assert!(!may_register(false, true));
        assert!(!may_register(true, false));

        assert!(crate::storage_roots::is_isolated());
        assert_eq!(icon_path(), None);
        assert_eq!(app_id(), None);
    }

    #[test]
    fn the_registered_identity_names_echo_and_its_icon() {
        assert_eq!(
            registry_key(),
            r"Software\Classes\AppUserModelId\com.echo.chat"
        );
        let icon = Path::new(r"C:\Data\echo").join(ICON_FILE);
        assert_eq!(
            identity_values(&icon),
            [
                ("DisplayName", "Echo".to_string()),
                ("IconUri", r"C:\Data\echo\notification-icon.png".to_string()),
            ]
        );
        assert!(ICON.starts_with(b"\x89PNG"));
    }
}
