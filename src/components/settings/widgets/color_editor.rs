//! Shared HSV colour editor: trigger, expanded body and editor actions.

mod spectrum;
mod state;
mod swatches;
mod value;

pub(crate) use state::release_color_editors_for_host;
pub use state::reset_color_editor_draft;
pub use value::{ColorAlphaMode, setting_colors_match};

use super::Callback;
use super::SettingsMetrics;
use super::focus::control_focus;
use super::focus::keyboard_control;
use super::is_activation_key;
use super::rows::setting_row_with_control_width;
use crate::components::ui::ButtonExt;
use crate::components::ui::PressToClick;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use spectrum::color_alpha_rail;
use spectrum::color_hue_rail;
use spectrum::color_spectrum_plane;
use state::clear_color_editor;
use state::color_editor_key;
use state::color_editor_state;
use state::commit_color_editor;
use state::release_color_editor_input;
use state::set_color_editor_value;
use state::sync_color_editor_input_text;
use state::toggle_color_editor;
use std::rc::Rc;
use swatches::color_message_preview;
use swatches::color_presets;
use swatches::color_swatch;
use swatches::color_text_field;
use value::ColorValue;
use value::default_editor_color;

/// Options for the shared Settings color editor.
pub struct ColorEditorOptions<'a> {
    pub alpha_mode: ColorAlphaMode,
    pub presets: &'a [(&'a str, &'a str)],
    pub allow_clear: bool,
    pub default_value: Option<&'a str>,
}

/// Shared full-spectrum color editor used by Theme and Highlights settings.
///
/// The spectrum, hue, and opacity surfaces update continuously while dragging.
/// Their backend setters use the shared debounced settings save path so live
/// feedback does not translate into one disk write per pointer event.
pub fn color_editor<T: 'static, F: Fn(Option<String>, &mut Context<T>) + 'static>(
    id_prefix: &str,
    persisted_value: Option<&str>,
    options: ColorEditorOptions<'_>,
    cx: &mut Context<T>,
    on_change: F,
) -> Stateful<Div> {
    render_color_editor(
        id_prefix,
        persisted_value,
        options,
        None,
        cx,
        Rc::new(on_change),
    )
}

struct ColorSettingRow {
    id: SharedString,
    label: String,
    help: Option<String>,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
}

/// Compact trigger in the row; the spectrum and code editor span the group below.
pub fn color_setting_row<T: 'static, F: Fn(Option<String>, &mut Context<T>) + 'static>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    id_prefix: &str,
    persisted_value: Option<&str>,
    options: ColorEditorOptions<'_>,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
    cx: &mut Context<T>,
    on_change: F,
) -> Stateful<Div> {
    let row = ColorSettingRow {
        id: id.into(),
        label: label.to_string(),
        help: help.map(str::to_string),
        modified,
        reset,
        stacked,
    };
    render_color_editor(
        id_prefix,
        persisted_value,
        options,
        Some(row),
        cx,
        Rc::new(on_change),
    )
}

fn render_color_editor<T: 'static>(
    id_prefix: &str,
    persisted_value: Option<&str>,
    options: ColorEditorOptions<'_>,
    row: Option<ColorSettingRow>,
    cx: &mut Context<T>,
    on_change: Callback<T, Option<String>>,
) -> Stateful<Div> {
    // One closure type for every editor, so the parts below compile once too.
    let on_change = move |value, cx: &mut Context<T>| on_change(value, cx);
    let compact = row.is_some();
    let alpha_mode = options.alpha_mode;
    let key = color_editor_key(id_prefix, cx);
    let fallback = default_editor_color(options.default_value, alpha_mode);
    let state = color_editor_state(&key, persisted_value, fallback, alpha_mode);
    let (hue, saturation, value) = state.draft.to_hsv();
    let is_alpha_target = alpha_mode.allows_alpha();
    let is_expanded = state.expanded;
    let is_clear = state.is_clear;
    if !is_expanded {
        release_color_editor_input(&key);
    }
    let display_value = if is_clear {
        "No override".to_string()
    } else if compact && is_alpha_target {
        format!(
            "{} · {}%",
            state.draft.to_rgb_hex(),
            (state.draft.alpha as f32 / 2.55).round()
        )
    } else if compact {
        state.draft.to_rgb_hex()
    } else if is_alpha_target {
        format!(
            "{} · {}% opacity",
            state.draft.to_rgb_hex(),
            (state.draft.alpha as f32 / 2.55).round()
        )
    } else {
        state.draft.to_rgb_hex()
    };
    let editor_key_for_toggle = key.clone();
    let editor_key_for_accessible = key.clone();
    let trigger_focus = control_focus(&format!("{key}-color-trigger"), cx);
    let content_focus = control_focus(&format!("{key}-color-body"), cx).tab_stop(false);
    let pointer_focus = trigger_focus.clone();
    let pointer_content = content_focus.clone();
    let accessible_focus = trigger_focus.clone();
    let accessible_content = content_focus.clone();
    let entity = cx.entity();
    let trigger_label = row.as_ref().map_or_else(
        || display_value.clone(),
        |row| {
            if is_alpha_target && !is_clear {
                format!(
                    "{}: {}, {}% opacity",
                    row.label,
                    state.draft.to_rgb_hex(),
                    (state.draft.alpha as f32 / 2.55).round()
                )
            } else {
                format!("Edit {}: {display_value}", row.label)
            }
        },
    );
    let surface = colors::settings_group_surface();

    div()
        .id(SharedString::from(format!("{key}-color-editor")))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::GROUP_GAP))
        .map(|root| {
            let trigger = keyboard_control(
                div()
                    .id(SharedString::from(format!("{key}-color-trigger")))
                    .role(Role::Button)
                    .aria_label(SharedString::from(trigger_label))
                    .aria_expanded(is_expanded),
                surface,
             cx, Some(trigger_focus.clone()))
                .w_full()
                .flex()
                .items_center()
                .gap_2()
                .p(px(if compact { Spacing::SM } else { SettingsMetrics::CARD_PADDING }))
                .rounded(Radii::lg())
                .bg(if is_expanded {
                    colors::bg_elevated()
                } else {
                    colors::bg_surface()
                })
                .border_1()
                .border_color(if is_expanded {
                    colors::accent().opacity(0.7)
                } else {
                    colors::border()
                })
                .cursor_pointer()
                .hover(|style| style.bg(colors::bg_hover()).border_color(colors::accent().opacity(0.55)))
                .on_activate(
                    cx.listener(move |_this, _event: &ClickEvent, window, cx| {
                        if is_expanded && pointer_content.contains_focused(window, cx) {
                            window.focus(&pointer_focus, cx);
                        }
                        toggle_color_editor(&editor_key_for_toggle);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                )
                .on_a11y_action(AccessibleAction::Click, move |_, window, app| {
                    entity.update(app, |_, cx| {
                        if is_expanded && accessible_content.contains_focused(window, cx) {
                            window.focus(&accessible_focus, cx);
                        }
                        toggle_color_editor(&editor_key_for_accessible);
                        cx.notify();
                    });
                })
                .child(color_swatch(state.draft, !is_clear, if compact { 20.0 } else { 30.0 }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(SettingsMetrics::LABEL_GAP))
                        .child(
                            div()
                                .text_size(px(SettingsMetrics::LABEL_TEXT))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if is_clear {
                                    colors::text_muted()
                                } else {
                                    colors::text_primary()
                                })
                                .whitespace_nowrap().child(display_value),
                        )
                        .when(!compact, |column| column.child(
                            div()
                                .text_size(px(SettingsMetrics::HELPER_TEXT))
                                .text_color(colors::text_muted())
                                .child(if is_alpha_target {
                                    "Click to choose color and opacity"
                                } else {
                                    "Click to choose a color"
                                }),
                        )),
                )
                .child(
                    div()
                        .px(px(SettingsMetrics::COMPACT_BUTTON_PADDING_X))
                        .py(px(SettingsMetrics::COMPACT_BUTTON_PADDING_Y))
                        .rounded(Radii::md())
                        .bg(colors::accent().opacity(0.12))
                        .text_size(px(SettingsMetrics::HELPER_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors::accent_text())
                        .child(if is_expanded { "Close" } else { "Edit" }),
                );
            let trigger = if let Some(row) = row {
                setting_row_with_control_width(row.id, &row.label, row.help.as_deref(), trigger,
                    row.modified, row.reset, row.stacked, SettingsMetrics::ROW_COLOR_CONTROL_WIDTH).into_any_element()
            } else { trigger.into_any_element() };
            root.child(trigger)
        })
        .when(is_expanded, |root| {
            let editor_key_for_default = key.clone();
            let editor_key_for_clear = key.clone();
            let on_change_for_default = on_change.clone();
            let on_change_for_clear = on_change.clone();
            let default_value = options.default_value.map(str::to_string);

            root.child(
                div()
                    .id(SharedString::from(format!("{key}-color-body")))
                    .track_focus(&content_focus)
                    .w_full()
                    .min_w(px(SettingsMetrics::COLOR_EDITOR_MIN_WIDTH))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .rounded(Radii::xl())
                    .bg(colors::bg_elevated())
                    .border_1()
                    .border_color(colors::border())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(SettingsMetrics::LABEL_GAP))
                                    .child(
                                        div()
                                            .text_size(px(SettingsMetrics::LABEL_TEXT))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(colors::text_primary())
                                            .child("Color spectrum"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(SettingsMetrics::HELPER_TEXT))
                                            .text_color(colors::text_muted())
                                            .child("Drag anywhere in the color field, then adjust hue or opacity below."),
                                    ),
                            )
                            .child(color_swatch(state.draft, !state.is_clear, 38.0)),
                    )
                    .child(color_spectrum_plane(
                        &key,
                        hue,
                        saturation,
                        value,
                        state.draft.alpha,
                        alpha_mode,
                        cx,
                        on_change.clone(),
                    ))
                    .child(color_hue_rail(
                        &key,
                        hue,
                        saturation,
                        value,
                        state.draft.alpha,
                        alpha_mode,
                        cx,
                        on_change.clone(),
                    ))
                    .when(is_alpha_target, |content| {
                        content.child(color_alpha_rail(
                            &key,
                            hue,
                            saturation,
                            value,
                            state.draft.alpha,
                            alpha_mode,
                            cx,
                            on_change.clone(),
                        ))
                    })
                    .child(color_text_field(
                        &key,
                        "Color code",
                        &state.value_text,
                        state.invalid,
                        alpha_mode,
                        cx,
                        on_change.clone(),
                    ))
                    .child(color_message_preview(state.draft, !state.is_clear))
                    .when(!options.presets.is_empty(), |content| {
                        content.child(color_presets(
                            &key,
                            options.presets,
                            alpha_mode,
                            cx,
                            on_change.clone(),
                        ))
                    })
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .when_some(default_value, |actions, default_value| {
                                let on_change = on_change_for_default.clone();
                                actions.child(color_editor_action(
                                    SharedString::from(format!(
                                        "{}-color-reset",
                                        editor_key_for_default
                                    )),
                                    "Reset",
                                    false,
                                    cx,
                                    move |window, cx| {
                                        let Some(color) =
                                            ColorValue::from_text(&default_value, alpha_mode)
                                        else {
                                            return;
                                        };
                                        set_color_editor_value(
                                            &editor_key_for_default,
                                            color,
                                            false,
                                        );
                                        if let Some(value) = commit_color_editor(
                                            &editor_key_for_default,
                                            alpha_mode,
                                        ) {
                                            on_change(value, cx);
                                        }
                                        sync_color_editor_input_text(
                                            &editor_key_for_default,
                                            false,
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            })
                            .when(options.allow_clear, |actions| {
                                actions.child(color_editor_action(
                                    SharedString::from(format!(
                                        "{}-color-clear",
                                        editor_key_for_clear
                                    )),
                                    "Clear override",
                                    true,
                                    cx,
                                    move |window, cx| {
                                        clear_color_editor(&editor_key_for_clear);
                                        if let Some(value) =
                                            commit_color_editor(&editor_key_for_clear, alpha_mode)
                                        {
                                            on_change_for_clear(value, cx);
                                        }
                                        sync_color_editor_input_text(
                                            &editor_key_for_clear,
                                            false,
                                            window,
                                            cx,
                                        );
                                    },
                                ))
                            }),
                    ),
            )
        })
}

/// Secondary action inside the expanded color editor (Reset, Clear override).
///
/// Kept separate from [`action_button_keyed`] because these sit inside the
/// editor's own container and read at helper-text size, but they carry the same
/// button contract: role, label, focus ring, Space/Enter, and a Click action.
fn color_editor_action<T: 'static, F: Fn(&mut Window, &mut Context<T>) + 'static>(
    id: SharedString,
    label: &'static str,
    danger: bool,
    cx: &mut Context<T>,
    action: F,
) -> impl IntoElement + use<T, F> {
    let surface = colors::bg_elevated();
    let action = Rc::new(action);
    let pointer = Rc::clone(&action);
    let keyboard = Rc::clone(&action);

    let mouse_listener = cx.listener(move |_this, _event: &ClickEvent, window, cx| {
        (*pointer)(window, cx);
        cx.stop_propagation();
        cx.notify();
    });
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, window, cx| {
        if is_activation_key(event) {
            cx.stop_propagation();
            if !event.is_held {
                (*keyboard)(window, cx);
                cx.notify();
            }
        }
    });

    keyboard_control(
        div()
            .id(id)
            .role(Role::Button)
            .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
            .aria_label(SharedString::new_static(label)),
        surface,
        cx,
        None,
    )
    .px(px(SettingsMetrics::COMPACT_BUTTON_PADDING_X))
    .py(px(SettingsMetrics::COMPACT_BUTTON_PADDING_Y))
    .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
    .flex()
    .items_center()
    .rounded(Radii::md())
    .bg(colors::bg_surface())
    .border_1()
    .border_color(colors::border())
    .cursor_pointer()
    .hover(move |style| {
        style.bg(colors::bg_hover()).border_color(if danger {
            colors::signal_red()
        } else {
            colors::accent()
        })
    })
    .on_completed_click(mouse_listener)
    .on_key_down(key_listener)
    .child(
        div()
            .text_size(px(SettingsMetrics::HELPER_TEXT))
            .text_color(colors::text_secondary())
            .child(label),
    )
}
