//! Links & Media › Link handling: the web search offered for selected text.

use super::*;
use crate::backend::lock_utils::MutexExt;
use crate::theme::tokens::FontSize;
use crate::utils::web_search::{SEARCH_ENGINES, parse_search_address};

pub(super) const WEB_SEARCH: SettingDescriptor = SettingDescriptor {
    id: "links-media.web-search",
    label: "Search selected text",
    aliases: &[
        "web search",
        "search engine",
        "duckduckgo",
        "google",
        "bing",
    ],
    control_id: "links-web-search",
    disclosures: &["links-more"],
};

const CUSTOM: &str = "custom";
const OFF: &str = "off";

/// The address being typed while "Custom address" is selected. It is saved as
/// it is typed, and only the draft keeps one that is not usable yet.
static CUSTOM_ADDRESS: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn custom_address_draft() -> Option<String> {
    CUSTOM_ADDRESS.lock_or_recover().clone()
}

fn set_custom_address_draft(draft: Option<String>) {
    *CUSTOM_ADDRESS.lock_or_recover() = draft;
}

pub(crate) fn reset_web_search_draft_after_settings_replace() {
    set_custom_address_draft(None);
}

/// Save a usable address; anything else turns the search off.
fn save_address(address: &str) {
    let usable = parse_search_address(address).is_ok();
    crate::backend::settings::set_web_search_url(if usable {
        address.trim().to_string()
    } else {
        String::new()
    });
}

/// The saved address's option: an engine name, `CUSTOM` or `OFF`.
fn saved_option(saved: &str) -> &'static str {
    if saved.is_empty() {
        return OFF;
    }
    SEARCH_ENGINES
        .iter()
        .find(|(_, address)| *address == saved)
        .map_or(CUSTOM, |(name, _)| *name)
}

pub(super) fn web_search_modified() -> bool {
    crate::backend::settings::get_web_search_url() != settings_defaults().web_search_url
}

/// The custom address field, prepared while the window is available.
pub(super) struct WebSearchField<T>(Option<DraftField<T>>);

pub(super) fn prepare_web_search_field<T: 'static>(
    expanded: bool,
    window: &mut Window,
    cx: &mut Context<T>,
) -> WebSearchField<T> {
    let saved = crate::backend::settings::get_web_search_url();
    let draft = custom_address_draft();
    if !expanded || (draft.is_none() && saved_option(&saved) != CUSTOM) {
        return WebSearchField(None);
    }
    WebSearchField(Some(
        DraftInput::new(
            "links-web-search-address",
            draft.as_deref().unwrap_or(&saved),
            "https://example.com/search?q=",
        )
        .label("Search address")
        .monospace(true)
        .on_change(|text, cx| {
            save_address(&text);
            set_custom_address_draft(Some(text));
            cx.notify();
        })
        .prepare(window, cx),
    ))
}

pub(super) fn render_web_search_rows<T: 'static>(
    field: WebSearchField<T>,
    select: &SettingsSelectState,
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let saved = crate::backend::settings::get_web_search_url();
    let draft = custom_address_draft();
    let selected = if draft.is_some() {
        CUSTOM
    } else {
        saved_option(&saved)
    };
    let modified = web_search_modified() || draft.is_some();
    let problem = draft
        .as_deref()
        .filter(|address| !address.trim().is_empty())
        .and_then(|address| parse_search_address(address).err());

    let mut options = vec![SelectOption::new(OFF, "Off")];
    options.extend(SEARCH_ENGINES.map(|(name, _)| SelectOption::new(name, name)));
    options.push(SelectOption::new(CUSTOM, "Custom address"));

    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap_2()
        .child(setting_target(
            WEB_SEARCH,
            crate::components::settings::widgets::setting_row_with_control_width(
                WEB_SEARCH.id,
                WEB_SEARCH.label,
                Some("Offer a web search when you right-click selected chat text."),
                settings_select(
                    WEB_SEARCH.control_id,
                    WEB_SEARCH.label,
                    &options,
                    selected,
                    select,
                    cx,
                    |value, cx| {
                        if value == CUSTOM {
                            set_custom_address_draft(Some(
                                crate::backend::settings::get_web_search_url(),
                            ));
                        } else {
                            set_custom_address_draft(None);
                            save_address(
                                SEARCH_ENGINES
                                    .iter()
                                    .find(|(name, _)| value == *name)
                                    .map_or("", |(_, address)| *address),
                            );
                        }
                        cx.notify();
                    },
                ),
                modified,
                modified.then(|| {
                    setting_reset("reset-links-web-search", WEB_SEARCH.label, cx, |cx| {
                        set_custom_address_draft(None);
                        crate::backend::settings::set_web_search_url(
                            settings_defaults().web_search_url.clone(),
                        );
                        cx.notify();
                    })
                }),
                stacked,
                super::super::uploader::LINKS_SELECT_CONTROL_WIDTH,
            ),
        ))
        .when_some(field.0, |rows, field| {
            rows.child(field.render(cx)).child(
                div()
                    .text_size(px(FontSize::SM))
                    .text_color(if problem.is_some() {
                        colors::signal_red()
                    } else {
                        colors::text_muted()
                    })
                    .child(problem.unwrap_or("The selected text is added at the end.")),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_saved_address_selects_its_engine_or_the_custom_field() {
        assert_eq!(saved_option(""), OFF);
        for (name, address) in SEARCH_ENGINES {
            assert_eq!(saved_option(address), name);
        }
        assert_eq!(saved_option("https://example.com/?q="), CUSTOM);
        assert!(settings_defaults().web_search_url.is_empty());
    }
}
