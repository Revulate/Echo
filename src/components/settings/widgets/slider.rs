//! Sliders, slider keyboard semantics and slider drag markers.

use super::SettingsMetrics;
use super::focus::keyboard_control;
use crate::components::ui::PressToClick;
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels};
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

/// Marker struct for intensity slider drag state
#[derive(Clone)]
pub struct IntensitySliderDrag {
    pub slider_id: String,
}

impl Render for IntensitySliderDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

/// Marker struct for generic slider drag state
#[derive(Clone)]
pub struct SliderDrag {
    pub slider_id: String,
}

impl Render for SliderDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

/// Clamp `value` into `min..=max` and snap it onto the nearest `step`.
///
/// Shared by pointer, wheel, and keyboard input so all three land on the same
/// values instead of drifting off the step grid.
fn snap_slider_value(value: f32, min: f32, max: f32, step: f32) -> f32 {
    if step <= 0.0 {
        return value.clamp(min, max);
    }
    let snapped = ((value - min) / step).round() * step + min;
    snapped.clamp(min, max)
}

/// Value a press at `press_x` (relative to the track's left edge) seeks to.
///
/// `None` when the press lands on the thumb, so grabbing it to drag never
/// moves it, or when the snapped value would not change.
fn track_press_value(
    press_x: f32,
    track_width: f32,
    thumb_size: f32,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
) -> Option<f32> {
    let width = track_width.max(1.0);
    let span = max - min;
    let normalized = if span > 0.0 {
        ((value - min) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if (press_x - normalized * width).abs() <= thumb_size / 2.0 {
        return None;
    }
    let pressed = (press_x / width).clamp(0.0, 1.0);
    let next = snap_slider_value(min + pressed * span, min, max, step);
    ((next - value).abs() > f32::EPSILON).then_some(next)
}

/// Slider semantics for a custom-drawn slider: `Role::Slider` with its label
/// and value attributes, a tab stop with the focus ring, arrow/Page/Home/End
/// keys, and AccessKit increment/decrement. Values snap to `step`.
pub fn slider_keyboard<T: 'static, F: Fn(f32, &mut Context<T>) + Clone + 'static>(
    element: Stateful<Div>,
    label: &'static str,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    display_value: String,
    cx: &mut Context<T>,
    on_change: F,
) -> Stateful<Div> {
    let page = ((max - min) / 10.0).max(step);
    let on_change_keys = on_change.clone();
    let on_change_increment = on_change.clone();
    let on_change_decrement = on_change;
    let entity_increment = cx.entity();
    let entity_decrement = cx.entity();
    let next_value = snap_slider_value(value + step, min, max, step);
    let prev_value = snap_slider_value(value - step, min, max, step);
    // Key auto-repeat can arrive before the next render rebuilds this
    // listener, so step from the last value it set rather than `value`.
    let current = Cell::new(value);
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let value = current.get();
        let candidate = match event.keystroke.key.as_str() {
            "left" | "down" => value - step,
            "right" | "up" => value + step,
            "pageup" => value + page,
            "pagedown" => value - page,
            "home" => min,
            "end" => max,
            _ => return,
        };
        cx.stop_propagation();
        let snapped = snap_slider_value(candidate, min, max, step);
        if (snapped - value).abs() > f32::EPSILON {
            current.set(snapped);
            on_change_keys(snapped, cx);
        }
    });

    keyboard_control(
        element
            .role(Role::Slider)
            .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
            .aria_label(label)
            .aria_orientation(Orientation::Horizontal)
            .aria_value(SharedString::from(display_value))
            .aria_numeric_value(value as f64)
            .aria_min_numeric_value(min as f64)
            .aria_max_numeric_value(max as f64)
            .aria_numeric_value_step(step as f64),
        colors::settings_group_surface(),
        cx,
        None,
    )
    .on_key_down(key_listener)
    .on_a11y_action(AccessibleAction::Increment, move |_data, _window, app| {
        entity_increment.update(app, |_this, cx| on_change_increment(next_value, cx));
    })
    .on_a11y_action(AccessibleAction::Decrement, move |_data, _window, app| {
        entity_decrement.update(app, |_this, cx| on_change_decrement(prev_value, cx));
    })
}

/// Draggable slider with value display, +/- buttons, and scroll-wheel support
pub fn slider<
    T: 'static,
    I: Into<SharedString>,
    V: Fn(f32) -> String + 'static,
    F: Fn(f32, &mut Context<T>) + Clone + 'static,
>(
    id: I,
    value: f32,
    min: f32,
    max: f32,
    step: f32,
    format_value: V,
    cx: &mut Context<T>,
    on_change: F,
) -> Stateful<Div> {
    let normalized = ((value - min) / (max - min)).clamp(0.0, 1.0);
    let display_value = format_value(value);

    let prev_value = (value - step).max(min);
    let next_value = (value + step).min(max);

    let id_str: SharedString = id.into();
    let id_root = SharedString::from(format!("{}-slider", id_str));
    let id_minus = SharedString::from(format!("{}-minus", id_str));
    let id_plus = SharedString::from(format!("{}-plus", id_str));
    let id_drag = SharedString::from(format!("{}-drag", id_str));
    let slider_id_string = id_str.to_string();
    let slider_id_for_check = slider_id_string.clone();

    let surface = colors::settings_group_surface();
    let entity_increment = cx.entity();
    let entity_decrement = cx.entity();
    let on_change_minus = on_change.clone();
    let on_change_plus = on_change.clone();
    let on_change_drag = on_change.clone();
    let on_change_click = on_change.clone();
    let on_change_keys = on_change.clone();
    let on_change_increment = on_change.clone();
    let on_change_decrement = on_change;
    let track_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let track_bounds_for_prepaint = Rc::clone(&track_bounds);

    let page = ((max - min) / 10.0).max(step);
    let current = Cell::new(value);
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
        let modifiers = &event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
            return;
        }
        let value = current.get();
        let candidate = match event.keystroke.key.as_str() {
            "left" | "down" => value - step,
            "right" | "up" => value + step,
            "pageup" => value + page,
            "pagedown" => value - page,
            "home" => min,
            "end" => max,
            _ => return,
        };
        cx.stop_propagation();
        let snapped = snap_slider_value(candidate, min, max, step);
        if (snapped - value).abs() > f32::EPSILON {
            current.set(snapped);
            on_change_keys(snapped, cx);
        }
    });

    let track_height = 8.0_f32;
    let thumb_size = 18.0_f32;

    keyboard_control(
        div()
            .id(id_root)
            .role(Role::Slider)
            .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
            .aria_orientation(Orientation::Horizontal)
            .aria_value(SharedString::from(display_value.clone()))
            .aria_numeric_value(value as f64)
            .aria_min_numeric_value(min as f64)
            .aria_max_numeric_value(max as f64)
            .aria_numeric_value_step(step as f64),
        surface,
        cx,
        None,
    )
    .rounded(Radii::sm())
    .on_key_down(key_listener)
    .on_a11y_action(AccessibleAction::Increment, move |_data, _window, app| {
        entity_increment.update(app, |_this, cx| on_change_increment(next_value, cx));
    })
    .on_a11y_action(AccessibleAction::Decrement, move |_data, _window, app| {
        entity_decrement.update(app, |_this, cx| on_change_decrement(prev_value, cx));
    })
    .flex()
    .items_center()
    .gap_3()
    .w_full()
    .min_w_0()
    .child(
        div()
            .id(id_minus)
            .w(px(28.0))
            .h(px(28.0))
            .rounded(Radii::md())
            .bg(colors::bg_surface())
            .border_1()
            .border_color(colors::border())
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .hover(|s| s.bg(colors::bg_hover()))
            .active(|s| s.bg(colors::bg_hover()))
            .on_completed_click(cx.listener(move |_this, _event, _window, cx| {
                on_change_minus(prev_value, cx);
            }))
            .child(
                div()
                    .text_size(px(FontSize::MD))
                    .font_weight(FontWeight::BOLD)
                    .text_color(colors::interactive_foreground())
                    .child("\u{2212}"),
            ),
    )
    .child(
        div()
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                track_bounds_for_prepaint.set(child_bounds.first().copied());
            })
            .id(id_str.clone())
            .flex_1()
            .min_w(px(128.0))
            .h(px(thumb_size))
            .relative()
            .cursor(CursorStyle::PointingHand)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px((thumb_size - track_height) / 2.0))
                    .h(px(track_height))
                    .rounded(px(track_height / 2.0))
                    .bg(colors::settings_rule(colors::settings_group_surface())),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top(px((thumb_size - track_height) / 2.0))
                    .h(px(track_height))
                    .w(relative(normalized))
                    .rounded(px(track_height / 2.0))
                    .bg(colors::accent()),
            )
            .child(
                div()
                    .id(id_drag)
                    .absolute()
                    .inset_0()
                    .on_drag(
                        SliderDrag {
                            slider_id: slider_id_string,
                        },
                        |drag, _, _, cx| {
                            cx.stop_propagation();
                            cx.new(|_| drag.clone())
                        },
                    )
                    .on_drag_move(cx.listener(
                        move |_this, event: &DragMoveEvent<SliderDrag>, _window, cx| {
                            let drag_state = event.drag(cx);
                            if drag_state.slider_id != slider_id_for_check {
                                return;
                            }
                            let bounds = event.bounds;
                            let mouse_x = event.event.position.x;
                            let relative_x = mouse_x - bounds.origin.x;
                            let width = bounds.size.width;
                            let norm = (relative_x / width).clamp(0.0, 1.0);
                            let raw_value = min + norm * (max - min);
                            let snapped = ((raw_value - min) / step).round() * step + min;
                            on_change_drag(snapped.clamp(min, max), cx);
                        },
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |_this, event: &MouseDownEvent, _window, cx| {
                            cx.stop_propagation();
                            let Some(bounds) = track_bounds.get() else {
                                return;
                            };
                            if let Some(next) = track_press_value(
                                (event.position.x - bounds.origin.x).into(),
                                bounds.size.width.into(),
                                thumb_size,
                                value,
                                min,
                                max,
                                step,
                            ) {
                                on_change_click(next, cx);
                            }
                        }),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left(relative(normalized))
                    .ml(px(-thumb_size / 2.0))
                    .w(px(thumb_size))
                    .h(px(thumb_size))
                    .rounded_full()
                    .bg(colors::white_alpha(1.0))
                    .border_2()
                    .border_color(colors::accent())
                    .shadow_sm(),
            ),
    )
    .child(
        div()
            .id(id_plus)
            .w(px(28.0))
            .h(px(28.0))
            .rounded(Radii::md())
            .bg(colors::bg_surface())
            .border_1()
            .border_color(colors::border())
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .hover(|s| s.bg(colors::bg_hover()))
            .active(|s| s.bg(colors::bg_hover()))
            .on_completed_click(cx.listener(move |_this, _event, _window, cx| {
                on_change_plus(next_value, cx);
            }))
            .child(
                div()
                    .text_size(px(FontSize::MD))
                    .font_weight(FontWeight::BOLD)
                    .text_color(colors::interactive_foreground())
                    .child("+"),
            ),
    )
    .child(
        div()
            .min_w(px(52.0))
            .px_2()
            .py_1()
            .rounded(Radii::sm())
            .bg(colors::bg_surface())
            .border_1()
            .border_color(colors::border())
            .text_center()
            .text_size(px(SettingsMetrics::LABEL_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors::text_primary())
            .child(display_value),
    )
}

#[cfg(test)]
mod tests {
    use super::track_press_value;
    use core::prelude::v1::test;

    #[test]
    fn pressing_the_thumb_does_not_seek() {
        // Value 50 of 0..100 on a 200px track puts the thumb centre at 100px.
        for press in [91.0, 100.0, 109.0] {
            assert_eq!(
                track_press_value(press, 200.0, 18.0, 50.0, 0.0, 100.0, 1.0),
                None
            );
        }
    }

    #[test]
    fn pressing_the_track_seeks_to_the_snapped_value() {
        assert_eq!(
            track_press_value(150.0, 200.0, 18.0, 50.0, 0.0, 100.0, 10.0),
            Some(80.0)
        );
        assert_eq!(
            track_press_value(-20.0, 200.0, 18.0, 50.0, 0.0, 100.0, 1.0),
            Some(0.0)
        );
        assert_eq!(
            track_press_value(8.0, 200.0, 18.0, 0.0, 0.0, 100.0, 1.0),
            None
        );
    }
}
