//! Spectrum plane and hue/opacity rails.

use super::state::commit_color_editor;
use super::state::set_color_editor_value;
use super::state::sync_color_editor_input_text;
use super::value::ColorAlphaMode;
use super::value::ColorValue;
use crate::components::settings::widgets::SettingsMetrics;
use crate::components::settings::widgets::focus::keyboard_control;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels};
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorControlKind {
    Spectrum,
    Hue,
    Opacity,
}

#[derive(Clone)]
struct ColorControlDrag {
    editor_key: String,
    control: ColorControlKind,
}

impl Render for ColorControlDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

const COLOR_HUE_SEGMENTS: usize = 6;

/// Diameter of the saturation/brightness cursor; it is centered on the picked point.
const COLOR_PLANE_CURSOR_SIZE: f32 = 12.0;
/// Diameter of the hue and alpha rail thumbs; they are centered on the picked value.
const COLOR_RAIL_THUMB_SIZE: f32 = 14.0;

pub(super) fn color_spectrum_plane<
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
>(
    key: &str,
    hue: f32,
    saturation: f32,
    value: f32,
    alpha: u8,
    mode: ColorAlphaMode,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let bounds_for_prepaint = Rc::clone(&bounds);
    let bounds_for_click = Rc::clone(&bounds);
    let key_for_click = key.to_string();
    let key_for_drag = key.to_string();
    let key_for_check = key.to_string();
    let key_for_keys = key.to_string();
    let on_change_for_click = on_change.clone();
    let on_change_for_keys = on_change.clone();
    let on_change_for_drag = on_change;
    let hue_color = ColorValue::from_hsv(hue, 1.0, 1.0, 255).to_hsla();
    let surface = colors::bg_elevated();

    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, window, cx| {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let delta = if modifiers.shift { 0.1 } else { 0.02 };
        let (mut next_saturation, mut next_value) = (saturation, value);
        match event.keystroke.key.as_str() {
            "left" => next_saturation -= delta,
            "right" => next_saturation += delta,
            "up" => next_value += delta,
            "down" => next_value -= delta,
            "home" => next_saturation = 0.0,
            "end" => next_saturation = 1.0,
            _ => return,
        }
        cx.stop_propagation();
        let color = ColorValue::from_hsv(
            hue,
            next_saturation.clamp(0.0, 1.0),
            next_value.clamp(0.0, 1.0),
            alpha,
        );
        set_color_editor_value(&key_for_keys, color, false);
        if let Some(committed) = commit_color_editor(&key_for_keys, mode) {
            on_change_for_keys(committed, cx);
        }
        sync_color_editor_input_text(&key_for_keys, false, window, cx);
        cx.notify();
    });

    keyboard_control(
        div()
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                bounds_for_prepaint.set(child_bounds.first().copied());
            })
            .id(SharedString::from(format!("{key}-color-plane")))
            .role(Role::Group)
            .aria_label("Color field")
            .aria_description("Arrow keys adjust saturation and brightness")
            .aria_value(SharedString::from(format!(
                "{}% saturation, {}% brightness",
                (saturation * 100.0).round(),
                (value * 100.0).round()
            ))),
        surface,
        cx,
        None,
    )
    .w_full()
    .h(px(164.0))
    .relative()
    .overflow_hidden()
    .rounded(Radii::lg())
    .border_1()
    .border_color(colors::border())
    .cursor_pointer()
    .on_key_down(key_listener)
    .on_drag(
        ColorControlDrag {
            editor_key: key_for_drag,
            control: ColorControlKind::Spectrum,
        },
        |drag, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| drag.clone())
        },
    )
    .on_drag_move(cx.listener(
        move |_this, event: &DragMoveEvent<ColorControlDrag>, window, cx| {
            let drag = event.drag(cx);
            if drag.editor_key != key_for_check || drag.control != ColorControlKind::Spectrum {
                return;
            }
            let relative_x: f32 = (event.event.position.x - event.bounds.origin.x).into();
            let relative_y: f32 = (event.event.position.y - event.bounds.origin.y).into();
            let width: f32 = event.bounds.size.width.into();
            let height: f32 = event.bounds.size.height.into();
            let next_saturation = (relative_x / width.max(1.0)).clamp(0.0, 1.0);
            let next_value = 1.0 - (relative_y / height.max(1.0)).clamp(0.0, 1.0);
            let color = ColorValue::from_hsv(hue, next_saturation, next_value, alpha);
            set_color_editor_value(&key_for_check, color, false);
            if let Some(value) = commit_color_editor(&key_for_check, mode) {
                on_change_for_drag(value, cx);
            }
            sync_color_editor_input_text(&key_for_check, false, window, cx);
            cx.notify();
        },
    ))
    .on_mouse_down(
        MouseButton::Left,
        cx.listener(move |_this, event: &MouseDownEvent, window, cx| {
            let Some(bounds) = bounds_for_click.get() else {
                return;
            };
            let relative_x: f32 = (event.position.x - bounds.origin.x).into();
            let relative_y: f32 = (event.position.y - bounds.origin.y).into();
            let width: f32 = bounds.size.width.into();
            let height: f32 = bounds.size.height.into();
            let next_saturation = (relative_x / width.max(1.0)).clamp(0.0, 1.0);
            let next_value = 1.0 - (relative_y / height.max(1.0)).clamp(0.0, 1.0);
            let color = ColorValue::from_hsv(hue, next_saturation, next_value, alpha);
            set_color_editor_value(&key_for_click, color, false);
            if let Some(value) = commit_color_editor(&key_for_click, mode) {
                on_change_for_click(value, cx);
            }
            sync_color_editor_input_text(&key_for_click, false, window, cx);
            cx.stop_propagation();
            cx.notify();
        }),
    )
    .child(div().absolute().inset_0().bg(hue_color))
    .child(div().absolute().inset_0().bg(linear_gradient(
        90.0,
        linear_color_stop(hsla(0.0, 0.0, 1.0, 1.0), 0.0),
        linear_color_stop(hsla(0.0, 0.0, 1.0, 0.0), 1.0),
    )))
    .child(div().absolute().inset_0().bg(linear_gradient(
        180.0,
        linear_color_stop(hsla(0.0, 0.0, 0.0, 0.0), 0.0),
        linear_color_stop(hsla(0.0, 0.0, 0.0, 1.0), 1.0),
    )))
    .child(
        div()
            .absolute()
            .left(relative(saturation.clamp(0.0, 1.0)))
            .top(relative((1.0 - value).clamp(0.0, 1.0)))
            .ml(px(-COLOR_PLANE_CURSOR_SIZE / 2.0))
            .mt(px(-COLOR_PLANE_CURSOR_SIZE / 2.0))
            .size(px(COLOR_PLANE_CURSOR_SIZE))
            .rounded_full()
            .border_2()
            .border_color(hsla(0.0, 0.0, 1.0, 0.95))
            .bg(hsla(0.0, 0.0, 0.0, 0.18))
            .shadow_sm(),
    )
}

pub(super) fn color_hue_rail<
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
>(
    key: &str,
    hue: f32,
    saturation: f32,
    value: f32,
    alpha: u8,
    mode: ColorAlphaMode,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let bounds_for_prepaint = Rc::clone(&bounds);
    let bounds_for_click = Rc::clone(&bounds);
    let key_for_click = key.to_string();
    let key_for_drag = key.to_string();
    let key_for_check = key.to_string();
    let key_for_keys = key.to_string();
    let on_change_for_click = on_change.clone();
    let on_change_for_keys = on_change.clone();
    let on_change_for_drag = on_change;
    let surface = colors::bg_elevated();

    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, window, cx| {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let delta = if modifiers.shift { 10.0 } else { 1.0 } / 360.0;
        let next_hue = match event.keystroke.key.as_str() {
            "left" | "down" => hue - delta,
            "right" | "up" => hue + delta,
            "home" => 0.0,
            "end" => 1.0 - 1.0 / 360.0,
            _ => return,
        };
        cx.stop_propagation();
        let color = ColorValue::from_hsv(next_hue.clamp(0.0, 1.0), saturation, value, alpha);
        set_color_editor_value(&key_for_keys, color, false);
        if let Some(committed) = commit_color_editor(&key_for_keys, mode) {
            on_change_for_keys(committed, cx);
        }
        sync_color_editor_input_text(&key_for_keys, false, window, cx);
        cx.notify();
    });

    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .text_color(colors::text_muted())
                .child("Hue")
                .child(format!("{}°", (hue * 360.0).round())),
        )
        .child(
            keyboard_control(
                div()
                    .on_children_prepainted(move |child_bounds, _window, _cx| {
                        bounds_for_prepaint.set(child_bounds.first().copied());
                    })
                    .id(SharedString::from(format!("{key}-color-hue")))
                    .role(Role::Slider)
                    .a11y_synthetic_children(
                        crate::components::ui::accessibility::apply_description,
                    )
                    .aria_label("Hue")
                    .aria_orientation(Orientation::Horizontal)
                    .aria_numeric_value((hue * 360.0).round() as f64)
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(359.0)
                    .aria_numeric_value_step(1.0),
                surface,
                cx,
                None,
            )
            .w_full()
            .h(px(20.0))
            .relative()
            .overflow_hidden()
            .rounded(Radii::md())
            .border_1()
            .border_color(colors::border())
            .cursor_pointer()
            .on_key_down(key_listener)
            .on_drag(
                ColorControlDrag {
                    editor_key: key_for_drag,
                    control: ColorControlKind::Hue,
                },
                |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                },
            )
            .on_drag_move(cx.listener(
                move |_this, event: &DragMoveEvent<ColorControlDrag>, window, cx| {
                    let drag = event.drag(cx);
                    if drag.editor_key != key_for_check || drag.control != ColorControlKind::Hue {
                        return;
                    }
                    let relative_x: f32 = (event.event.position.x - event.bounds.origin.x).into();
                    let width: f32 = event.bounds.size.width.into();
                    let next_hue = (relative_x / width.max(1.0)).clamp(0.0, 1.0);
                    let color = ColorValue::from_hsv(next_hue, saturation, value, alpha);
                    set_color_editor_value(&key_for_check, color, false);
                    if let Some(value) = commit_color_editor(&key_for_check, mode) {
                        on_change_for_drag(value, cx);
                    }
                    sync_color_editor_input_text(&key_for_check, false, window, cx);
                    cx.notify();
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, event: &MouseDownEvent, window, cx| {
                    let Some(bounds) = bounds_for_click.get() else {
                        return;
                    };
                    let relative_x: f32 = (event.position.x - bounds.origin.x).into();
                    let width: f32 = bounds.size.width.into();
                    let next_hue = (relative_x / width.max(1.0)).clamp(0.0, 1.0);
                    let color = ColorValue::from_hsv(next_hue, saturation, value, alpha);
                    set_color_editor_value(&key_for_click, color, false);
                    if let Some(value) = commit_color_editor(&key_for_click, mode) {
                        on_change_for_click(value, cx);
                    }
                    sync_color_editor_input_text(&key_for_click, false, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .children((0..COLOR_HUE_SEGMENTS).map(|index| {
                        let start = index as f32 / COLOR_HUE_SEGMENTS as f32;
                        let end = (index + 1) as f32 / COLOR_HUE_SEGMENTS as f32;
                        let start_color = ColorValue::from_hsv(start, 1.0, 1.0, 255).to_hsla();
                        let end_color = ColorValue::from_hsv(end, 1.0, 1.0, 255).to_hsla();
                        div().flex_1().h_full().bg(linear_gradient(
                            90.0,
                            linear_color_stop(start_color, 0.0),
                            linear_color_stop(end_color, 1.0),
                        ))
                    })),
            )
            .child(
                div()
                    .absolute()
                    .left(relative(hue.clamp(0.0, 1.0)))
                    .top(px(2.0))
                    .ml(px(-COLOR_RAIL_THUMB_SIZE / 2.0))
                    .size(px(COLOR_RAIL_THUMB_SIZE))
                    .rounded_full()
                    .bg(ColorValue::from_hsv(hue, 1.0, 1.0, 255).to_hsla())
                    .border_2()
                    .border_color(hsla(0.0, 0.0, 0.0, 0.7)),
            ),
        )
}

pub(super) fn color_alpha_rail<
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
>(
    key: &str,
    hue: f32,
    saturation: f32,
    value: f32,
    alpha: u8,
    mode: ColorAlphaMode,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F> {
    let bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let bounds_for_prepaint = Rc::clone(&bounds);
    let bounds_for_click = Rc::clone(&bounds);
    let key_for_click = key.to_string();
    let key_for_drag = key.to_string();
    let key_for_check = key.to_string();
    let key_for_keys = key.to_string();
    let on_change_for_click = on_change.clone();
    let on_change_for_keys = on_change.clone();
    let on_change_for_drag = on_change;
    let transparent = ColorValue::from_hsv(hue, saturation, value, 0).to_hsla();
    let opaque = ColorValue::from_hsv(hue, saturation, value, 255).to_hsla();
    let surface = colors::bg_elevated();

    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, window, cx| {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let delta = if modifiers.shift { 26 } else { 3 };
        let next_alpha = match event.keystroke.key.as_str() {
            "left" | "down" => alpha.saturating_sub(delta),
            "right" | "up" => alpha.saturating_add(delta),
            "home" => 0,
            "end" => 255,
            _ => return,
        };
        cx.stop_propagation();
        let color = ColorValue::from_hsv(hue, saturation, value, next_alpha);
        set_color_editor_value(&key_for_keys, color, false);
        if let Some(committed) = commit_color_editor(&key_for_keys, mode) {
            on_change_for_keys(committed, cx);
        }
        sync_color_editor_input_text(&key_for_keys, false, window, cx);
        cx.notify();
    });

    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .flex()
                .justify_between()
                .text_size(px(SettingsMetrics::HELPER_TEXT))
                .text_color(colors::text_muted())
                .child("Opacity")
                .child(format!("{}%", (alpha as f32 / 2.55).round())),
        )
        .child(
            keyboard_control(
                div()
                    .on_children_prepainted(move |child_bounds, _window, _cx| {
                        bounds_for_prepaint.set(child_bounds.first().copied());
                    })
                    .id(SharedString::from(format!("{key}-color-alpha")))
                    .role(Role::Slider)
                    .a11y_synthetic_children(
                        crate::components::ui::accessibility::apply_description,
                    )
                    .aria_label("Opacity")
                    .aria_orientation(Orientation::Horizontal)
                    .aria_numeric_value((alpha as f32 / 2.55).round() as f64)
                    .aria_min_numeric_value(0.0)
                    .aria_max_numeric_value(100.0)
                    .aria_numeric_value_step(1.0),
                surface,
                cx,
                None,
            )
            .w_full()
            .h(px(22.0))
            .relative()
            .overflow_hidden()
            .rounded(Radii::md())
            .border_1()
            .border_color(colors::border())
            .cursor_pointer()
            .on_key_down(key_listener)
            .on_drag(
                ColorControlDrag {
                    editor_key: key_for_drag,
                    control: ColorControlKind::Opacity,
                },
                |drag, _, _, cx| {
                    cx.stop_propagation();
                    cx.new(|_| drag.clone())
                },
            )
            .on_drag_move(cx.listener(
                move |_this, event: &DragMoveEvent<ColorControlDrag>, window, cx| {
                    let drag = event.drag(cx);
                    if drag.editor_key != key_for_check || drag.control != ColorControlKind::Opacity
                    {
                        return;
                    }
                    let relative_x: f32 = (event.event.position.x - event.bounds.origin.x).into();
                    let width: f32 = event.bounds.size.width.into();
                    let next_alpha =
                        ((relative_x / width.max(1.0)).clamp(0.0, 1.0) * 255.0).round() as u8;
                    let color = ColorValue::from_hsv(hue, saturation, value, next_alpha);
                    set_color_editor_value(&key_for_check, color, false);
                    if let Some(value) = commit_color_editor(&key_for_check, mode) {
                        on_change_for_drag(value, cx);
                    }
                    sync_color_editor_input_text(&key_for_check, false, window, cx);
                    cx.notify();
                },
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, event: &MouseDownEvent, window, cx| {
                    let Some(bounds) = bounds_for_click.get() else {
                        return;
                    };
                    let relative_x: f32 = (event.position.x - bounds.origin.x).into();
                    let width: f32 = bounds.size.width.into();
                    let next_alpha =
                        ((relative_x / width.max(1.0)).clamp(0.0, 1.0) * 255.0).round() as u8;
                    let color = ColorValue::from_hsv(hue, saturation, value, next_alpha);
                    set_color_editor_value(&key_for_click, color, false);
                    if let Some(value) = commit_color_editor(&key_for_click, mode) {
                        on_change_for_click(value, cx);
                    }
                    sync_color_editor_input_text(&key_for_click, false, window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(checkerboard(colors::bg_surface(), 6.0)),
            )
            .child(div().absolute().inset_0().bg(linear_gradient(
                90.0,
                linear_color_stop(transparent, 0.0),
                linear_color_stop(opaque, 1.0),
            )))
            .child(
                div()
                    .absolute()
                    .left(relative(alpha as f32 / 255.0))
                    .top(px(3.0))
                    .ml(px(-COLOR_RAIL_THUMB_SIZE / 2.0))
                    .size(px(COLOR_RAIL_THUMB_SIZE))
                    .rounded_full()
                    .bg(ColorValue::from_hsv(hue, saturation, value, alpha).to_hsla())
                    .border_2()
                    .border_color(hsla(0.0, 0.0, 0.0, 0.7)),
            ),
        )
}
