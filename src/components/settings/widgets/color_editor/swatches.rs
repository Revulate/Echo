//! Swatches, the colour-code field, the message preview and presets.

use super::state::color_editor_input;
use super::state::commit_color_editor;
use super::state::ensure_color_editor_input;
use super::state::set_color_editor_value;
use super::state::sync_color_editor_input_text;
use super::value::ColorAlphaMode;
use super::value::ColorValue;
use crate::components::settings::widgets::SettingsMetrics;
use crate::components::settings::widgets::focus::keyboard_control;
use crate::components::settings::widgets::is_activation_key;
use crate::components::ui::PressToClick;
use crate::components::ui::input::Input;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels};
use gpui::prelude::FluentBuilder;
use gpui::*;

pub(super) fn color_swatch(color: ColorValue, visible: bool, size: f32) -> impl IntoElement {
    div()
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .relative()
        .overflow_hidden()
        .rounded(px((size / 5.0).max(5.0)))
        .border_1()
        .border_color(colors::border())
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_wrap()
                .children((0..16).map(|index| {
                    let light = (index / 4 + index % 4) % 2 == 0;
                    div().w(relative(0.25)).h(relative(0.25)).bg(if light {
                        hsla(0.0, 0.0, 0.78, 1.0)
                    } else {
                        hsla(0.0, 0.0, 0.48, 1.0)
                    })
                })),
        )
        .when(visible, |swatch| {
            swatch.child(div().absolute().inset_0().bg(color.to_hsla()))
        })
}

pub(super) fn color_text_field<
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
>(
    key: &str,
    label: &'static str,
    value: &str,
    invalid: bool,
    mode: ColorAlphaMode,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    let key_for_focus = key.to_string();
    let input = color_editor_input(key);
    let display_value = value.to_string();

    div()
        .id(SharedString::from(format!("{key}-color-code-field")))
        .flex_1()
        .min_w(px(180.0))
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::LABEL_GAP))
        .child(
            div()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if invalid {
                    colors::signal_red()
                } else {
                    colors::text_muted()
                })
                .child(label),
        )
        .map(|field| match input {
            Some(input) => field.child(
                div()
                    .w_full()
                    .h(px(SettingsMetrics::INPUT_MIN_HEIGHT))
                    .flex()
                    .items_center()
                    .text_size(px(SettingsMetrics::LABEL_TEXT))
                    .font_family(echo_chat_render::text_run_intern::mono_font_family())
                    .child(Input::new(&input).accessibility_label(label)),
            ),
            None => field.child(
                div()
                    .w_full()
                    .h(px(SettingsMetrics::INPUT_MIN_HEIGHT))
                    .px(px(SettingsMetrics::INPUT_PADDING_X))
                    .flex()
                    .items_center()
                    .rounded(Radii::sm())
                    .bg(colors::bg_surface())
                    .border_1()
                    .border_color(colors::border())
                    .cursor_text()
                    .text_size(px(SettingsMetrics::LABEL_TEXT))
                    .font_family(echo_chat_render::text_run_intern::mono_font_family())
                    .text_color(colors::text_primary())
                    .child(display_value),
            ),
        })
        .when(invalid, |field| {
            field.child(
                div()
                    .text_size(px(SettingsMetrics::HELPER_TEXT))
                    .text_color(colors::signal_red())
                    .child("Enter a hex value such as #7C3AED, or rgb(124, 58, 237)."),
            )
        })
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |_this, _event, window, cx| {
                let input =
                    ensure_color_editor_input(&key_for_focus, mode, on_change.clone(), window, cx);
                let handle = input.read(cx).focus_handle().clone();
                if !handle.is_focused(window) {
                    window.focus(&handle, cx);
                }
                cx.stop_propagation();
                cx.notify();
            }),
        )
}

pub(super) fn color_message_preview(color: ColorValue, visible: bool) -> impl IntoElement {
    let mut preview_color = color.to_hsla();
    preview_color.a = if visible { preview_color.a } else { 0.0 };
    div()
        .flex()
        .items_center()
        .gap_2()
        .p_2()
        .rounded(Radii::md())
        .bg(preview_color)
        .border_1()
        .border_color(colors::border())
        .child(
            div()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::text_primary())
                .child("Preview"),
        )
        .child(
            div()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .text_color(colors::text_secondary())
                .child(if visible {
                    "This is how the tint reads behind a chat message."
                } else {
                    "Choose a color to preview this override."
                }),
        )
}

pub(super) fn color_presets<
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
>(
    key: &str,
    presets: &[(&str, &str)],
    mode: ColorAlphaMode,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .text_color(colors::text_muted())
                .child("Presets"),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_1()
                .children(
                    presets
                        .iter()
                        .enumerate()
                        .filter_map(|(index, (name, value))| {
                            let color = ColorValue::from_text(value, mode)?;
                            let key = key.to_string();
                            let key_for_keys = key.clone();
                            let on_change = on_change.clone();
                            let on_change_for_keys = on_change.clone();
                            let name = (*name).to_string();
                            let element_id = SharedString::from(format!("{key}-preset-{index}"));
                            let mouse_listener =
                                cx.listener(move |_this, _event: &ClickEvent, window, cx| {
                                    set_color_editor_value(&key, color, false);
                                    if let Some(value) = commit_color_editor(&key, mode) {
                                        on_change(value, cx);
                                    }
                                    sync_color_editor_input_text(&key, false, window, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                });
                            let key_listener =
                                cx.listener(move |_this, event: &KeyDownEvent, window, cx| {
                                    if !is_activation_key(event) {
                                        return;
                                    }
                                    cx.stop_propagation();
                                    if event.is_held {
                                        return;
                                    }
                                    set_color_editor_value(&key_for_keys, color, false);
                                    if let Some(value) = commit_color_editor(&key_for_keys, mode) {
                                        on_change_for_keys(value, cx);
                                    }
                                    sync_color_editor_input_text(&key_for_keys, false, window, cx);
                                    cx.notify();
                                });
                            Some(
                                keyboard_control(
                                    div()
                                        .id(element_id)
                                        .role(Role::Button)
                                        .a11y_synthetic_children(
                                            crate::components::ui::accessibility::apply_description,
                                        )
                                        .aria_label(SharedString::from(name.clone())),
                                    colors::bg_elevated(),
                                    cx,
                                    None,
                                )
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py_1()
                                .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
                                .rounded(Radii::md())
                                .bg(colors::bg_surface())
                                .border_1()
                                .border_color(colors::border())
                                .cursor_pointer()
                                .hover(|style| {
                                    style.bg(colors::bg_hover()).border_color(colors::accent())
                                })
                                .on_completed_click(mouse_listener)
                                .on_key_down(key_listener)
                                .child(color_swatch(color, true, 14.0))
                                .child(
                                    div()
                                        .text_size(px(SettingsMetrics::HELPER_TEXT))
                                        .text_color(colors::interactive_foreground())
                                        .child(name),
                                ),
                            )
                        }),
                ),
        )
}
