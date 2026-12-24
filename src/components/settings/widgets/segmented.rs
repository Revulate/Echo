//! Segmented option groups and their roving-selection keys.

use super::Callback;
use super::SettingsMetrics;
use super::focus::keyboard_control;
use super::select::SelectOption;
use crate::components::ui::PressToClick;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::rc::Rc;

/// Owned key-down listener, as handed to
/// [`InteractiveElement::on_key_down`](gpui::InteractiveElement::on_key_down).
pub type KeyDownListener = Box<dyn Fn(&KeyDownEvent, &mut Window, &mut App) + 'static>;

/// Roving-selection key handler shared by the segmented group and the theme
/// cards.
///
/// The group itself is the tab stop and keeps keyboard focus; arrows move the
/// selection and `aria_active_descendant` reports the selected option as the
/// focused node. That is the composite-widget pattern GPUI supports without
/// per-option focus handles.
pub(crate) fn option_group_keys<T: 'static, F: Fn(String, &mut Context<T>) + 'static>(
    values: Vec<String>,
    selected_index: Option<usize>,
    cx: &mut Context<T>,
    on_change: F,
) -> KeyDownListener {
    Box::new(
        cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
            let modifiers = &event.keystroke.modifiers;
            if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
                return;
            }
            let Some(last) = values.len().checked_sub(1) else {
                return;
            };
            let current = selected_index.unwrap_or(0);
            let next = match event.keystroke.key.as_str() {
                "left" | "up" => current.saturating_sub(1),
                "right" | "down" => (current + 1).min(last),
                "home" => 0,
                "end" => last,
                "enter" | "space" => current,
                _ => return,
            };
            cx.stop_propagation();
            if selected_index != Some(next) {
                on_change(values[next].clone(), cx);
            }
        }),
    )
}

/// Segmented button group (horizontal select)
pub fn select_buttons<T: 'static, F: Fn(String, &mut Context<T>) + 'static>(
    id_prefix: &str,
    options: &[SelectOption],
    selected: &str,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    select_buttons_element(id_prefix, options, selected, cx, Rc::new(on_change))
}

fn select_buttons_element<T: 'static>(
    id_prefix: &str,
    options: &[SelectOption],
    selected: &str,
    cx: &mut Context<T>,
    on_change: Callback<T, String>,
) -> impl IntoElement + use<T> {
    let prefix = id_prefix.to_string();
    let surface = colors::settings_group_surface();
    let count = options.len();
    let values: Vec<String> = options.iter().map(|opt| opt.value.clone()).collect();
    let selected_index = values.iter().position(|value| value == selected);
    let on_key = Rc::clone(&on_change);
    let key_listener = option_group_keys(values, selected_index, cx, move |value, cx| {
        on_key(value, cx)
    });

    keyboard_control(
        div()
            .id(SharedString::from(format!("{prefix}-segmented")))
            .role(Role::RadioGroup)
            .aria_orientation(Orientation::Horizontal),
        surface,
        cx,
        None,
    )
    // Hug the segments in a column parent too, instead of stretching across it.
    .self_start()
    .max_w_full()
    .flex()
    .flex_wrap()
    .items_center()
    .gap(px(Spacing::XXS))
    .p(px(Spacing::XXS))
    .rounded(Radii::md())
    .bg(colors::bg_plate())
    .border_1()
    .border_color(colors::border())
    .on_key_down(key_listener)
    .children(options.iter().enumerate().map(|(index, opt)| {
        let is_selected = opt.value == selected;
        let value = opt.value.clone();
        let label = opt.label.clone();
        let on_change = Rc::clone(&on_change);
        let id = format!("{}-{}", prefix, opt.value);

        div()
            .id(SharedString::from(id))
            .role(Role::RadioButton)
            .aria_label(SharedString::from(label.clone()))
            // Windows SelectionItem reads aria-checked for radio roles.
            .aria_toggled(if is_selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .aria_selected(is_selected)
            .aria_position_in_set(index + 1)
            .aria_size_of_set(count)
            .when(is_selected, |el| el.aria_active_descendant())
            .px(px(SettingsMetrics::SEGMENTED_PADDING_X))
            .py(px(3.0))
            .min_h(px(24.0))
            .flex()
            .items_center()
            .rounded(Radii::sm())
            .bg(if is_selected {
                colors::accent_transparent(0.16)
            } else {
                transparent_black()
            })
            .border_1()
            .border_color(if is_selected {
                colors::accent().opacity(0.55)
            } else {
                transparent_black()
            })
            .cursor_pointer()
            .hover(|s| {
                s.bg(if is_selected {
                    colors::accent_transparent(0.22)
                } else {
                    colors::bg_hover()
                })
            })
            .on_completed_click(cx.listener(move |_this, _event, _window, cx| {
                on_change(value.clone(), cx);
            }))
            .child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                    .font_weight(if is_selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_selected {
                        colors::text_primary()
                    } else {
                        colors::interactive_foreground()
                    })
                    .child(label),
            )
    }))
}
