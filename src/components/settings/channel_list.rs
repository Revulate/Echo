//! An editable list of Twitch channels, for settings that apply to chosen
//! channels: a field that takes names or links, and the listed channels with a
//! Remove button each.

use crate::components::settings::draft_input::{DraftField, DraftInput};
use crate::components::settings::widgets::{
    SettingsDisclosureState, SettingsMetrics, empty_state, quiet_action_button,
};
use crate::theme::colors;
use crate::theme::tokens::Spacing;
use crate::utils::channel_input::{
    ChannelInputError, is_valid_twitch_login, normalize_channel_input,
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::RefCell;
use std::collections::HashMap;

/// What is typed into a list's field and not added yet.
#[derive(Clone, Default)]
struct Draft {
    text: String,
    status: Option<&'static str>,
}

thread_local! {
    static DRAFTS: RefCell<HashMap<&'static str, Draft>> = RefCell::new(HashMap::new());
}

/// "No channels", "1 channel" or "3 channels".
pub fn channel_count_label(count: usize) -> String {
    match count {
        0 => "No channels".to_string(),
        1 => "1 channel".to_string(),
        count => format!("{count} channels"),
    }
}

/// The logins in a comma or space separated list of names and links, and the
/// entries that are not Twitch channels.
fn parse_channels(text: &str) -> (Vec<String>, Vec<&str>) {
    let mut logins = Vec::new();
    let mut rejected = Vec::new();
    for entry in text.split(|c: char| c == ',' || c.is_whitespace()) {
        if entry.is_empty() {
            continue;
        }
        match normalize_channel_input(entry) {
            Ok(login) if is_valid_twitch_login(&login) => logins.push(login),
            _ => rejected.push(entry),
        }
    }
    (logins, rejected)
}

/// One channel list and the setting it edits.
#[derive(Clone, Copy)]
pub struct ChannelList {
    /// Id of the field, unique within the settings window.
    pub key: &'static str,
    pub label: &'static str,
    /// Shown while the list is empty.
    pub empty: &'static str,
    /// Put channels on the list or take them off. False when the list is full.
    pub set: fn(&[String], bool) -> bool,
}

impl ChannelList {
    /// Create the text field, which needs the window. `disclosure` is where
    /// Escape returns the focus to.
    pub fn prepare<T: 'static>(
        self,
        channels: Vec<String>,
        disclosure: SettingsDisclosureState,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> PreparedChannelList<T> {
        let draft =
            DRAFTS.with(|drafts| drafts.borrow().get(self.key).cloned().unwrap_or_default());
        let input = DraftInput::new(self.key, &draft.text, "Channel name or link")
            .label(self.label)
            .on_change(move |text, _cx| self.set_draft(Draft { text, status: None }))
            .on_enter(move |_cx| self.add_draft())
            .escape_focus(disclosure)
            .prepare(window, cx);
        PreparedChannelList {
            list: self,
            channels,
            status: draft.status,
            input,
        }
    }

    fn set_draft(self, draft: Draft) {
        DRAFTS.with(|drafts| drafts.borrow_mut().insert(self.key, draft));
    }

    fn add_draft(self) {
        let text = DRAFTS.with(|drafts| {
            drafts
                .borrow()
                .get(self.key)
                .map(|draft| draft.text.clone())
                .unwrap_or_default()
        });
        let (logins, rejected) = parse_channels(&text);
        let full = !logins.is_empty() && !(self.set)(&logins, true);
        self.set_draft(Draft {
            text: if full {
                text.clone()
            } else {
                rejected.join(" ")
            },
            status: if full {
                Some("This list is full. Remove a channel first.")
            } else {
                (!rejected.is_empty()).then(|| ChannelInputError::Invalid.message())
            },
        });
    }
}

/// A channel list whose text field exists, ready to draw.
pub struct PreparedChannelList<T> {
    list: ChannelList,
    channels: Vec<String>,
    status: Option<&'static str>,
    input: DraftField<T>,
}

impl<T: 'static> PreparedChannelList<T> {
    pub fn render(self, cx: &mut Context<T>) -> AnyElement {
        let list = self.list;
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(Spacing::SM))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::SM))
                    .child(div().flex_1().min_w_0().child(self.input.render(cx)))
                    .child(quiet_action_button(
                        format!("{}-add", list.key),
                        "Add",
                        false,
                        cx,
                        move |cx| {
                            list.add_draft();
                            cx.notify();
                        },
                    )),
            )
            .when_some(self.status, |body, status| {
                body.child(
                    div()
                        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                        .text_color(colors::warning())
                        .child(status),
                )
            })
            .when(self.channels.is_empty(), |body| {
                body.child(empty_state(list.empty))
            })
            .children(self.channels.into_iter().map(|channel| {
                let remove = quiet_action_button(
                    format!("{}-remove-{channel}", list.key),
                    "Remove",
                    false,
                    cx,
                    {
                        let channel = channel.clone();
                        move |cx| {
                            (list.set)(std::slice::from_ref(&channel), false);
                            cx.notify();
                        }
                    },
                )
                .aria_label(SharedString::from(format!("Remove {channel}")));
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(Spacing::SM))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                            .text_color(colors::text_primary())
                            .child(channel),
                    )
                    .child(remove)
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn typed_channels_split_into_logins_and_entries_to_fix() {
        let (logins, rejected) =
            parse_channels(" #Forsen, https://www.twitch.tv/xqc\tnot-a-name x.q.c ");
        assert_eq!(logins, ["forsen", "xqc"]);
        assert_eq!(rejected, ["not-a-name", "x.q.c"]);
        assert_eq!(parse_channels(" , "), (Vec::new(), Vec::new()));
    }
}
