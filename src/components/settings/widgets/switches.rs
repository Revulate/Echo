//! Toggle switches and their painted track.

use super::Callback;
use super::SettingsMetrics;
use super::focus::control_focus;
use super::focus::keyboard_control;
use super::is_activation_key;
use crate::components::ui::PressToClick;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::rc::Rc;

/// Painted toggle track (32×18). Non-interactive: callers wrap it in a taller
/// pointer target so the compact visual never shrinks the click area.
fn toggle_track(is_on: bool, enabled: bool) -> impl IntoElement {
    let bg = colors::settings_switch_track(is_on, enabled);

    div()
        .w(px(SettingsMetrics::TOGGLE_TRACK_WIDTH))
        .h(px(SettingsMetrics::TOGGLE_TRACK_HEIGHT))
        .rounded(Radii::full())
        .bg(bg)
        .border_1()
        .border_color(if is_on && enabled {
            bg
        } else {
            colors::border()
        })
        .flex()
        .items_center()
        .px(px(Spacing::XXS))
        .child(
            div()
                .w(px(14.0))
                .h(px(14.0))
                .rounded_full()
                .bg(colors::settings_switch_knob(is_on, enabled))
                .shadow_sm()
                .when(!(is_on && enabled), |s| {
                    s.border_1().border_color(colors::border())
                })
                .when(is_on, |s| s.ml(px(Spacing::MD))),
        )
}

/// Attach the shared switch contract — `Role::Switch`, toggled state, pointer
/// and Space/Enter activation, an AccessKit Default (Click) action, and the
/// keyboard focus ring — to an already-styled element.
///
/// The a11y action reaches the owning entity rather than the render closure's
/// `Context`, because AccessKit handlers run with a bare `App`.
fn switch_behavior<T: 'static>(
    element: Stateful<Div>,
    label: Option<&str>,
    description: Option<&str>,
    is_on: bool,
    enabled: bool,
    cx: &mut Context<T>,
    on_change: Callback<T, bool>,
) -> Stateful<Div> {
    let surface = colors::settings_group_surface();
    let focus_id = Element::id(&element)
        .map(|id| format!("switch-{id:?}"))
        .unwrap_or_else(|| "switch".to_string());
    let focus = control_focus(&focus_id, cx);
    let pointer = Rc::clone(&on_change);
    let keyboard = Rc::clone(&on_change);
    let entity = cx.entity();

    let mouse_listener = cx.listener(move |_this, _event: &ClickEvent, _window, cx| {
        if enabled {
            (*pointer)(!is_on, cx);
        }
    });
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
        if enabled && is_activation_key(event) && !event.is_held {
            cx.stop_propagation();
            (*keyboard)(!is_on, cx);
        }
    });

    let element = element
        .role(Role::Switch)
        .a11y_synthetic_children(move |builder| {
            crate::components::ui::accessibility::apply_description(builder);
            if !enabled {
                builder.parent_node().set_disabled();
            }
        })
        .aria_toggled(if is_on { Toggled::True } else { Toggled::False })
        .when_some(label, |el, label| {
            el.aria_label(SharedString::from(label.to_string()))
        })
        .when_some(description, |el, description| {
            el.aria_description(SharedString::from(description.to_string()))
        });

    let element = if enabled {
        keyboard_control(element, surface, cx, Some(focus.clone())).cursor_pointer()
    } else {
        element.cursor_default()
    };

    element
        .on_completed_click(mouse_listener)
        .on_key_down(key_listener)
        .on_a11y_action(AccessibleAction::Click, move |_data, _window, app| {
            if enabled {
                entity.update(app, |_this, cx| (*on_change)(!is_on, cx));
            }
        })
}

/// Toggle switch widget
pub fn toggle<T: 'static, F: Fn(bool, &mut Context<T>) + 'static, I: Into<SharedString>>(
    id: I,
    is_on: bool,
    cx: &mut Context<T>,
    on_change: F,
) -> impl IntoElement + use<T, F, I> {
    toggle_with_enabled(id, is_on, true, cx, on_change)
}

/// Toggle with enabled/disabled state
/// When disabled, the toggle is visually muted and non-interactive
pub fn toggle_with_enabled<
    T: 'static,
    F: Fn(bool, &mut Context<T>) + 'static,
    I: Into<SharedString>,
>(
    id: I,
    is_on: bool,
    enabled: bool,
    cx: &mut Context<T>,
    on_change: F,
) -> Stateful<Div> {
    toggle_element(id.into(), is_on, enabled, cx, Rc::new(on_change))
}

fn toggle_element<T: 'static>(
    id: SharedString,
    is_on: bool,
    enabled: bool,
    cx: &mut Context<T>,
    on_change: Callback<T, bool>,
) -> Stateful<Div> {
    switch_behavior(
        div()
            .id(id)
            .w(px(SettingsMetrics::TOGGLE_TRACK_WIDTH))
            .h(px(SettingsMetrics::TOGGLE_TARGET_HEIGHT))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(Radii::full()),
        None,
        None,
        is_on,
        enabled,
        cx,
        on_change,
    )
    .when(
        enabled && colors::settings_switch_uses_accent(),
        |element| {
            element.focus_visible(|style| {
                let surface = colors::settings_group_surface();
                // Compact wrappers only. The same 4px outer edge and 2px gap
                // remain in place when Space changes the on/off state.
                style.shadow(vec![
                    BoxShadow::new(px(0.0), px(0.0), colors::focus_ring_color(surface))
                        .spread_radius(px(Spacing::XS)),
                    BoxShadow::new(px(0.0), px(0.0), surface.alpha(1.0))
                        .spread_radius(px(Spacing::XXS)),
                ])
            })
        },
    )
    .child(toggle_track(is_on, enabled))
}

/// Compact switch with an explicit accessible name, for a setting row.
pub fn labelled_toggle<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    is_on: bool,
    cx: &mut Context<T>,
    on_change: impl Fn(bool, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    toggle_with_enabled(id, is_on, true, cx, on_change)
        .aria_label(SharedString::from(label.to_string()))
}

/// Small toggle for compact displays (display only).
///
/// Shares the painted track with the interactive toggle. These callers embed it
/// in an already-clickable pill or list row, which owns the pointer target, so
/// the track is not padded out to the interactive minimum here — doing that
/// would make those rows taller rather than denser.
pub fn toggle_small_static(is_on: bool) -> impl IntoElement {
    div()
        .flex_shrink_0()
        .cursor_pointer()
        .child(toggle_track(is_on, true))
}
