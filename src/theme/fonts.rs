//! The chat font the user chose, and font families on platforms where GPUI's
//! defaults are not installed.
//!
//! GPUI resolves a family only by its exact name and, on Linux, maps
//! `.SystemUIFont` to IBM Plex Sans, which Echo does not bundle. Without an
//! installed family, chat, chrome, and ASCII-art text fall through GPUI's
//! generic fallback stack to whatever happens to be installed, and monospace
//! text turns proportional. Linux therefore picks installed families once at
//! startup, preferring the fonts configured in KDE Plasma.

use gpui::App;

/// Install the chat font from the settings, if one is chosen and installed.
/// Runs once, before [`install_platform_font_families`]: metrics and layouts
/// are calibrated for one chat font, so a change waits for a restart.
pub fn install_chat_font_family(cx: &App) {
    let Some(chosen) = crate::backend::settings::get_chat_font_family() else {
        return;
    };
    let Some(family) = installed_family(&chosen, cx.text_system().all_font_names()) else {
        crate::log_ui!(
            warn,
            family = %chosen,
            "The chosen chat font is not installed; chat keeps the default font"
        );
        return;
    };
    if !echo_chat_render::text_run_intern::install_chat_font_family(family.into()) {
        crate::log_ui!(
            warn,
            "The chat font was installed after text layout started; some text keeps the default"
        );
    }
}

/// The installed spelling of `chosen`; GPUI resolves families by exact name.
fn installed_family(chosen: &str, installed: Vec<String>) -> Option<String> {
    installed
        .into_iter()
        .find(|family| family.eq_ignore_ascii_case(chosen))
}

/// Common Linux sans-serif families, the KDE Plasma default first.
#[cfg(target_os = "linux")]
const UI_CANDIDATES: &[&str] = &[
    "Noto Sans",
    "Adwaita Sans",
    "Cantarell",
    "Ubuntu",
    "DejaVu Sans",
    "Liberation Sans",
    "Roboto",
    "Open Sans",
    "Arial",
];

/// GNOME's own defaults, preferred inside a GNOME session.
#[cfg(target_os = "linux")]
const GNOME_UI_CANDIDATES: &[&str] = &["Adwaita Sans", "Cantarell"];

/// Monospace families for ASCII art: Echo's Windows family when installed,
/// then families with wide symbol and braille coverage.
#[cfg(target_os = "linux")]
const MONO_CANDIDATES: &[&str] = &[
    "Cascadia Code",
    "Cascadia Mono",
    "DejaVu Sans Mono",
    "Hack",
    "Noto Sans Mono",
    "Adwaita Mono",
    "JetBrains Mono",
    "Source Code Pro",
    "Fira Mono",
    "Liberation Mono",
    "Ubuntu Mono",
];

/// Install this platform's chat, chrome, and monospace families. Runs once,
/// before any text is laid out; other platforms keep the defaults.
#[cfg(target_os = "linux")]
pub fn install_platform_font_families(cx: &App) {
    use echo_core::freedesktop::{ini_value, qt_font_family};

    let installed: std::collections::HashSet<String> =
        cx.text_system().all_font_names().into_iter().collect();
    let kdeglobals = crate::storage_roots::external_config_dir()
        .and_then(|dir| std::fs::read_to_string(dir.join("kdeglobals")).ok())
        .unwrap_or_default();
    let configured = |key| ini_value(&kdeglobals, "General", key).and_then(qt_font_family);
    let gnome = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktops| {
        desktops
            .split(':')
            .any(|desktop| desktop.eq_ignore_ascii_case("GNOME"))
    });
    let desktop_ui: &[&str] = if gnome { GNOME_UI_CANDIDATES } else { &[] };
    let pick = |configured: Option<&str>, candidates: &[&[&str]]| {
        configured
            .into_iter()
            .chain(candidates.iter().flat_map(|list| list.iter().copied()))
            .find(|family| installed.contains(*family))
            .map(str::to_owned)
    };

    let Some(ui) = pick(configured("font"), &[desktop_ui, UI_CANDIDATES]) else {
        crate::log_ui!(
            warn,
            "No common sans-serif font is installed; text uses GPUI's fallback fonts"
        );
        return;
    };
    let mono = pick(configured("fixed"), &[MONO_CANDIDATES]).unwrap_or_else(|| ui.clone());
    crate::log_ui!(info, ui = %ui, mono = %mono, "Using installed font families");
    if !echo_chat_render::text_run_intern::install_font_families(ui.into(), mono.into()) {
        crate::log_ui!(
            warn,
            "Font families were installed after text layout started; some text keeps the defaults"
        );
    }
}

#[cfg(not(target_os = "linux"))]
pub fn install_platform_font_families(_cx: &App) {}

#[cfg(test)]
mod tests {
    use super::installed_family;
    use core::prelude::v1::test;

    #[test]
    fn a_chosen_font_that_is_not_installed_keeps_the_default() {
        let installed = || vec!["Georgia".to_string(), "Segoe UI".to_string()];
        assert_eq!(
            installed_family("georgia", installed()).as_deref(),
            Some("Georgia")
        );
        assert_eq!(installed_family("Gone Sans", installed()), None);
    }
}
