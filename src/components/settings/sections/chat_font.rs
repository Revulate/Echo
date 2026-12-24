//! Appearance › Chat font: a searchable list of the installed font families.

use crate::backend::lock_utils::MutexExt;
use crate::backend::settings;
use crate::components::settings::draft_input::DraftInput;
use crate::components::settings::settings_navigation::SettingDescriptor;
use crate::components::settings::widgets::{
    SettingsMetrics, SettingsPageUi, empty_state, setting_target, settings_disclosure_with_layout,
    settings_keyboard_control,
};
use crate::components::ui::ButtonExt;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

const DISCLOSURE: &str = "appearance-chat-font";
const SYSTEM_DEFAULT: &str = "System default";
/// Families listed at once; the search narrows the rest down.
const MAX_LISTED: usize = 40;

pub(super) const CHAT_FONT: SettingDescriptor = SettingDescriptor {
    id: "appearance.chat-font",
    label: "Chat font",
    aliases: &["font family", "typeface", "dyslexia", "text font"],
    control_id: "chat-font",
    disclosures: &[DISCLOSURE],
};

/// Installed families, listed once per run when the list is first opened.
static FAMILIES: OnceLock<Vec<String>> = OnceLock::new();
static LISTING_STARTED: AtomicBool = AtomicBool::new(false);
static SEARCH: Mutex<String> = Mutex::new(String::new());

/// Forget the search text when a settings window closes.
pub(super) fn clear_search() {
    SEARCH.lock_or_recover().clear();
}

/// List the installed families off the UI thread and redraw with them.
fn list_families<T: 'static>(cx: &mut Context<T>) {
    if LISTING_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let text_system = cx.text_system().clone();
    let listing = cx.background_spawn(async move { text_system.all_font_names() });
    cx.spawn(async move |host, cx| {
        let mut families = listing.await;
        // `.` marks GPUI's own aliases, `@` Windows' sideways variants.
        families.retain(|family| !family.starts_with(['.', '@']));
        let _ = FAMILIES.set(families);
        let _ = host.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// The families whose name contains every word of `search`, and how many more
/// than [`MAX_LISTED`] there are.
fn matching_families<'a>(families: &'a [String], search: &str) -> (Vec<&'a str>, usize) {
    let search = search.to_lowercase();
    let mut matches: Vec<&str> = families
        .iter()
        .filter(|family| {
            let family = family.to_lowercase();
            search.split_whitespace().all(|word| family.contains(word))
        })
        .map(String::as_str)
        .collect();
    let hidden = matches.len().saturating_sub(MAX_LISTED);
    matches.truncate(MAX_LISTED);
    (matches, hidden)
}

pub(super) fn render_chat_font<T: 'static>(
    ui: &mut SettingsPageUi,
    window: &mut Window,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let selected = settings::get_chat_font_family();
    let disclosure = ui.disclosure(DISCLOSURE, cx);
    let search = SEARCH.lock_or_recover().clone();
    let search_field = disclosure.is_expanded().then(|| {
        list_families(cx);
        DraftInput::new("chat-font-search", &search, "Search installed fonts")
            .on_change(|value, _| *SEARCH.lock_or_recover() = value)
            .escape_focus(disclosure.clone())
            .prepare(window, cx)
    });
    let summary = selected.as_deref().unwrap_or(SYSTEM_DEFAULT).to_string();

    settings_disclosure_with_layout(
        DISCLOSURE,
        CHAT_FONT.label,
        Some(&summary),
        usize::from(selected.is_some()),
        &disclosure,
        ui.stacked,
        cx,
        move |cx| {
            setting_target(
                CHAT_FONT,
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(Spacing::SM))
                    .child(
                        div()
                            .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                            .text_color(colors::text_secondary())
                            .child("Used for chat messages. A change applies when Echo restarts."),
                    )
                    .children(search_field.map(|field| field.render(cx)))
                    .child(render_families(selected.as_deref(), &search, cx)),
            )
        },
    )
}

fn render_families<T: 'static>(
    selected: Option<&str>,
    search: &str,
    cx: &mut Context<T>,
) -> AnyElement {
    let Some(families) = FAMILIES.get() else {
        return empty_state("Listing installed fonts…").into_any_element();
    };
    let (matches, hidden) = matching_families(families, search);
    if matches.is_empty() {
        return empty_state("No installed font matches.").into_any_element();
    }
    // The way back to the default heads the full list.
    let default_row = search.trim().is_empty().then_some(None);
    let rows = default_row.into_iter().chain(matches.into_iter().map(Some));

    div()
        .id("chat-font-list")
        .role(Role::ListBox)
        .aria_label(CHAT_FONT.label)
        .w_full()
        .max_h(px(240.0))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .children(rows.enumerate().map(|(index, family)| {
            let is_selected = family == selected;
            let label = SharedString::from(family.unwrap_or(SYSTEM_DEFAULT).to_string());
            let family = family.map(str::to_owned);
            settings_keyboard_control(
                div()
                    .id(("chat-font-option", index))
                    .role(Role::ListBoxOption)
                    .aria_label(label.clone())
                    .aria_selected(is_selected),
                cx,
            )
            .flex_shrink_0()
            .px(px(Spacing::SM))
            .py(px(Spacing::XS))
            .rounded(Radii::sm())
            .flex()
            .justify_between()
            .gap(px(Spacing::SM))
            .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
            .text_color(colors::text_primary())
            .cursor_pointer()
            .hover(|row| row.bg(colors::bg_hover()))
            .on_accessible_activate(cx.listener(move |_, _, _, cx| {
                settings::set_chat_font_family(family.clone());
                cx.notify();
            }))
            .child(label)
            .when(is_selected, |row| row.child("✓"))
        }))
        .when(hidden > 0, |list| {
            list.child(
                div()
                    .px(px(Spacing::SM))
                    .py(px(Spacing::XS))
                    .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                    .text_color(colors::text_secondary())
                    .child(format!("{hidden} more. Search to find them.")),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn the_search_matches_every_word_and_counts_what_it_leaves_out() {
        let families: Vec<String> = ["Georgia", "Noto Sans", "Noto Sans JP", "Noto Serif"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            matching_families(&families, " sans NOTO ").0,
            ["Noto Sans", "Noto Sans JP"]
        );
        assert_eq!(matching_families(&families, "").0.len(), 4);
        assert!(matching_families(&families, "arial").0.is_empty());

        let many: Vec<String> = (0..MAX_LISTED + 3).map(|n| format!("Font {n}")).collect();
        let (listed, hidden) = matching_families(&many, "font");
        assert_eq!((listed.len(), hidden), (MAX_LISTED, 3));
    }
}
