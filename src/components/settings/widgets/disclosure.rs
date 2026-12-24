//! Disclosure state, disclosures, summary disclosures and editor rows.

use super::SettingsMetrics;
use super::focus::settings_action;
use super::rows::setting_row;
use crate::components::ui::menu::MenuAction;
use crate::theme::colors;
use crate::theme::tokens::Spacing;
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

/// Session-only disclosure state retained by the shared settings surface.
#[derive(Clone)]
pub struct SettingsDisclosureState {
    expanded: Rc<Cell<bool>>,
    search_revealed: Rc<Cell<bool>>,
    search_dismissed: Rc<Cell<bool>>,
    trigger_focus: FocusHandle,
    content_focus: FocusHandle,
}

impl SettingsDisclosureState {
    pub(crate) fn focus_trigger(&self, window: &mut Window, cx: &mut App) {
        self.trigger_focus.focus(window, cx);
    }
    pub fn new(cx: &mut App) -> Self {
        Self {
            expanded: Rc::new(Cell::new(false)),
            search_revealed: Rc::new(Cell::new(false)),
            search_dismissed: Rc::new(Cell::new(false)),
            trigger_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            content_focus: cx.focus_handle().tab_stop(false),
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.expanded.get() || self.search_revealed.get()
    }

    /// Identity of this retained state. A settings surface that closes and
    /// reopens gets a new one, so callers can tell a fresh expansion apart.
    pub(crate) fn instance_key(&self) -> usize {
        Rc::as_ptr(&self.expanded) as usize
    }

    pub fn is_manually_expanded(&self) -> bool {
        self.expanded.get()
    }

    pub fn is_search_revealed(&self) -> bool {
        self.search_revealed.get()
    }

    pub(crate) fn reset_search_dismissal(&self) {
        self.search_dismissed.set(false);
    }

    pub fn contains_focus(&self, window: &Window, cx: &App) -> bool {
        self.trigger_focus.is_focused(window) || self.content_focus.contains_focused(window, cx)
    }

    pub(crate) fn reveal_for_search(&self, revealed: bool, window: &mut Window, cx: &mut App) {
        if !revealed {
            self.search_dismissed.set(false);
        }
        let revealed = revealed && !self.search_dismissed.get();
        let collapsing = self.is_expanded() && !self.expanded.get() && !revealed;
        if collapsing && self.content_focus.contains_focused(window, cx) {
            window.focus(&self.trigger_focus, cx);
        }
        if self.search_revealed.replace(revealed) != revealed {
            window.refresh();
        }
    }

    /// Return descendant focus before removing the disclosure body.
    pub fn set_expanded(&self, expanded: bool, window: &mut Window, cx: &mut App) -> bool {
        if self.is_expanded() == expanded {
            return false;
        }
        if !expanded && self.content_focus.contains_focused(window, cx) {
            window.focus(&self.trigger_focus, cx);
        }
        if !expanded && self.search_revealed.get() {
            self.search_revealed.set(false);
            self.search_dismissed.set(true);
        }
        self.expanded.set(expanded);
        window.refresh();
        true
    }
}

/// One heading and a lazily built body; collapsed children are not tab stops.
pub fn settings_disclosure<T: 'static, C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    summary: Option<&str>,
    modified_count: usize,
    state: &SettingsDisclosureState,
    cx: &mut Context<T>,
    body: impl FnOnce(&mut Context<T>) -> C,
) -> Stateful<Div> {
    settings_disclosure_with_layout(id, label, summary, modified_count, state, false, cx, body)
}

pub fn settings_disclosure_with_layout<T: 'static, C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    summary: Option<&str>,
    modified_count: usize,
    state: &SettingsDisclosureState,
    stacked: bool,
    cx: &mut Context<T>,
    body: impl FnOnce(&mut Context<T>) -> C,
) -> Stateful<Div> {
    let body = state.is_expanded().then(|| body(cx).into_any_element());
    disclosure_element(
        id.into(),
        label,
        summary,
        modified_count,
        state,
        stacked,
        body,
    )
}

/// A disclosure whose `body` was built because it is expanded.
fn disclosure_element(
    id: SharedString,
    label: &str,
    summary: Option<&str>,
    modified_count: usize,
    state: &SettingsDisclosureState,
    stacked: bool,
    body: Option<AnyElement>,
) -> Stateful<Div> {
    let expanded = body.is_some();
    let toggle = state.clone();
    let expand = state.clone();
    let collapse = state.clone();
    let detail = match (summary, modified_count) {
        (Some(summary), 0) => summary.to_string(),
        (None, 0) => String::new(),
        (Some(summary), count) => format!("{summary} · {count} modified"),
        (None, count) => format!("{count} modified"),
    };

    div()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(Spacing::SM))
        .child(
            settings_action(
                SharedString::from(format!("{id}-trigger")),
                label,
                Rc::new(move |window, cx| {
                    toggle.set_expanded(!toggle.is_expanded(), window, cx);
                }),
                state.trigger_focus.clone(),
            )
            .aria_expanded(expanded)
            .when(!detail.is_empty(), |trigger| {
                trigger.aria_description(SharedString::from(detail.clone()))
            })
            .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
                expand.set_expanded(true, window, cx);
            })
            .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
                collapse.set_expanded(false, window, cx);
            })
            .h(px(SettingsMetrics::ROW_MIN_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(Spacing::SM))
            .child(
                div()
                    .min_w_0()
                    // Beside the title, the summary takes whatever width the
                    // title does not need; the title keeps its natural width.
                    .when(stacked || summary.is_none(), |column| column.flex_1())
                    .flex()
                    .flex_col()
                    .gap(px(Spacing::XXS))
                    .child(
                        div()
                            .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(colors::text_primary())
                            .child(label.to_string()),
                    )
                    .when(stacked && !detail.is_empty(), |column| {
                        column.child(
                            div()
                                .min_w_0()
                                .flex()
                                .items_center()
                                .gap(px(Spacing::SM))
                                .when_some(summary, |row, summary| {
                                    row.child(
                                        div()
                                            .min_w_0()
                                            .flex_1()
                                            .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                                            .text_color(colors::text_secondary())
                                            .text_ellipsis()
                                            .whitespace_nowrap()
                                            .child(summary.to_string()),
                                    )
                                })
                                .when(modified_count > 0, |row| {
                                    row.child(disclosure_modified_count(modified_count))
                                }),
                        )
                    }),
            )
            .when(!stacked, |row| {
                row.when_some(summary, |row, summary| {
                    row.child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .text_right()
                            .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                            .text_color(colors::text_secondary())
                            .truncate()
                            .child(summary.to_string()),
                    )
                })
                .when(modified_count > 0, |row| {
                    row.child(disclosure_modified_count(modified_count))
                })
            })
            .child(
                div()
                    .flex_shrink_0()
                    .when(stacked, |glyph| glyph.self_start().mt(px(Spacing::XS)))
                    .child(if expanded { "▾" } else { "▸" }),
            ),
        )
        .when_some(body, |root, body| {
            root.child(
                div()
                    .id(SharedString::from(format!("{id}-body")))
                    .role(Role::Group)
                    .aria_label(SharedString::from(label.to_string()))
                    .track_focus(&state.content_focus)
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .child(body),
            )
        })
}

fn disclosure_modified_count(count: usize) -> Div {
    div()
        .flex_shrink_0()
        .whitespace_nowrap()
        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
        .text_color(colors::text_secondary())
        .child(format!("{count} modified"))
}

fn settings_summary_row_with_chevron(
    id: SharedString,
    label: &str,
    summary: &str,
    chevron: &'static str,
    focus: FocusHandle,
    on_open: MenuAction,
) -> Stateful<Div> {
    settings_action(id, label, on_open, focus)
        .aria_description(SharedString::from(summary.to_string()))
        .w_full()
        .min_w_0()
        .min_h(px(SettingsMetrics::ROW_MIN_HEIGHT))
        .flex()
        .items_center()
        .gap(px(Spacing::SM))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .flex_col()
                .gap(px(SettingsMetrics::LABEL_GAP))
                .child(
                    div()
                        .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors::text_primary())
                        .child(label.to_string()),
                )
                .child(
                    div()
                        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                        .text_color(colors::text_secondary())
                        .child(summary.to_string()),
                ),
        )
        .child(chevron)
}

/// Summary entry with a focus-safe, lazily mounted collection editor.
pub fn settings_summary_disclosure<T: 'static, C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    summary: &str,
    state: &SettingsDisclosureState,
    cx: &mut Context<T>,
    body: impl FnOnce(&mut Context<T>) -> C,
) -> Stateful<Div> {
    let body = state.is_expanded().then(|| body(cx).into_any_element());
    summary_disclosure_element(id.into(), label, summary, state, body)
}

/// A summary disclosure whose `body` was built because it is expanded.
fn summary_disclosure_element(
    id: SharedString,
    label: &str,
    summary: &str,
    state: &SettingsDisclosureState,
    body: Option<AnyElement>,
) -> Stateful<Div> {
    let toggle = state.clone();
    let expand = state.clone();
    let collapse = state.clone();
    let expanded = body.is_some();
    div()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(Spacing::SM))
        .child(
            settings_summary_row_with_chevron(
                SharedString::from(format!("{id}-trigger")),
                label,
                summary,
                if expanded { "▾" } else { "▸" },
                state.trigger_focus.clone(),
                Rc::new(move |window, cx| {
                    toggle.set_expanded(!toggle.is_expanded(), window, cx);
                }),
            )
            .aria_expanded(expanded)
            .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
                expand.set_expanded(true, window, cx);
            })
            .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
                collapse.set_expanded(false, window, cx);
            }),
        )
        .when_some(body, |root, body| {
            root.child(
                div()
                    .id(SharedString::from(format!("{id}-body")))
                    .role(Role::Group)
                    .aria_label(SharedString::from(label.to_string()))
                    .track_focus(&state.content_focus)
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .child(body),
            )
        })
}

/// Scalar summary and action with a full-width, focus-safe editor underneath.
pub fn settings_editor_row<T: 'static, C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    summary: &str,
    action_label: &'static str,
    modified: bool,
    reset: Option<AnyElement>,
    state: &SettingsDisclosureState,
    stacked: bool,
    cx: &mut Context<T>,
    body: impl FnOnce(&mut Context<T>) -> C,
) -> Stateful<Div> {
    let id = id.into();
    let expanded = state.is_expanded();
    let toggle = state.clone();
    let expand = state.clone();
    let collapse = state.clone();
    let action = settings_action(
        SharedString::from(format!("{id}-trigger")),
        &format!("{action_label} {label}"),
        Rc::new(move |window, cx| {
            toggle.set_expanded(!toggle.is_expanded(), window, cx);
        }),
        state.trigger_focus.clone(),
    )
    .aria_expanded(expanded)
    .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
        expand.set_expanded(true, window, cx);
    })
    .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
        collapse.set_expanded(false, window, cx);
    })
    .px(px(Spacing::SM))
    .py(px(Spacing::XS))
    .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
    .border_1()
    .border_color(colors::border())
    .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
    .child(if expanded { "Close" } else { action_label });
    div()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(Spacing::SM))
        .child(setting_row(
            SharedString::from(format!("{id}-row")),
            label,
            Some(summary),
            action,
            modified,
            reset,
            stacked,
        ))
        .when(expanded, |root| {
            root.child(
                div()
                    .id(SharedString::from(format!("{id}-body")))
                    .role(Role::Group)
                    .aria_label(SharedString::from(label.to_string()))
                    .track_focus(&state.content_focus)
                    .flex_shrink_0()
                    .w_full()
                    .min_w_0()
                    .child(body(cx)),
            )
        })
}
