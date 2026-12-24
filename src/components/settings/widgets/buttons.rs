//! Compact, action, quiet and reset buttons.

use super::Callback;
use super::SettingsMetrics;
use super::focus::control_focus;
use super::focus::control_slug;
use super::focus::keyboard_control;
use super::focus::settings_action;
use super::focus::settings_action_with_focus_return;
use super::is_activation_key;
use crate::components::ui::PressToClick;
use crate::components::ui::menu::MenuAction;
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use gpui::*;
use std::rc::Rc;

/// Stable secondary list action without a filled danger surface.
pub fn quiet_action_button<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    danger: bool,
    cx: &mut Context<T>,
    on_click: impl Fn(&mut Context<T>) + 'static,
) -> Stateful<Div> {
    let id = id.into();
    let focus = control_focus(&id, cx);
    let entity = cx.entity();
    let action = Rc::new(move |_: &mut Window, cx: &mut App| {
        entity.update(cx, |_, cx| on_click(cx));
    });
    quiet_action_element(id, label, danger, focus, action)
}

fn quiet_action_element(
    id: SharedString,
    label: &str,
    danger: bool,
    focus: FocusHandle,
    action: MenuAction,
) -> Stateful<Div> {
    settings_action(id, label, action, focus)
        .px(px(Spacing::SM))
        .py(px(Spacing::XS))
        .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
        .flex_shrink_0()
        .border_1()
        .border_color(colors::border())
        .bg(colors::bg_surface())
        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
        .text_color(if danger {
            colors::signal_red()
        } else {
            colors::text_secondary()
        })
        .child(label.to_string())
}

/// Independent reset action; activation preserves each setting's backend setter.
pub fn setting_reset<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    cx: &mut Context<T>,
    on_reset: impl Fn(&mut Context<T>) + 'static,
) -> AnyElement {
    setting_reset_with_window(id, label, cx, move |_, cx| on_reset(cx))
}

pub fn setting_reset_with_window<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    cx: &mut Context<T>,
    on_reset: impl Fn(&mut Window, &mut Context<T>) + 'static,
) -> AnyElement {
    let entity = cx.entity();
    let id = id.into();
    let focus = control_focus(&id, cx);
    let action = Rc::new(move |window: &mut Window, cx: &mut App| {
        entity.update(cx, |_, cx| on_reset(window, cx));
    });
    setting_reset_element(id, label, focus, action)
}

fn setting_reset_element(
    id: SharedString,
    label: &str,
    focus: FocusHandle,
    action: MenuAction,
) -> AnyElement {
    let keyboard_focus = focus.clone();
    let label = format!("Reset {label} to default");
    let group_surface = colors::settings_group_surface();
    let chip_fill = colors::settings_selection_fill(group_surface);
    let chip_fg = colors::settings_selection_rail(group_surface);
    settings_action_with_focus_return(id, &label, action, Some(focus.clone()), focus)
        .aria_description("Restore this setting's default value")
        .capture_key_down(move |event, window, cx| {
            if is_activation_key(event) && !event.is_held && keyboard_focus.is_focused(window) {
                window.focus_prev(cx);
            }
        })
        .flex_shrink_0()
        .px(px(Spacing::XS_PLUS))
        .py(px(Spacing::XXS))
        .rounded(Radii::sm())
        .bg(chip_fill)
        .text_color(chip_fg)
        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .child("Reset")
        .into_any_element()
}

/// Compact primary/secondary pill for list-row and editor-form actions
/// (Edit, Delete, Save, Cancel). Its element id derives from the label; use
/// [`button_keyed`] where one label repeats on a surface.
pub fn button<T: 'static, F: Fn(&mut Context<T>) + 'static>(
    label: &'static str,
    primary: bool,
    on_click: F,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T, F> {
    let id = SharedString::from(format!("settings-button-{}", control_slug(label)));
    button_keyed(id, label, primary, cx, on_click)
}

/// [`button`] with an explicit element id.
///
/// A button's id owns its focus slot, so repeated list-row actions ("Edit",
/// "Delete") must supply one per row; the label-derived id in [`button`] is
/// only unique when the surrounding row already carries an id of its own.
pub fn button_keyed<T: 'static, F: Fn(&mut Context<T>) + 'static, I: Into<SharedString>>(
    id: I,
    label: &str,
    primary: bool,
    cx: &mut Context<T>,
    on_click: F,
) -> impl IntoElement + use<T, F, I> {
    button_element(
        id.into(),
        label,
        primary,
        cx,
        Rc::new(move |(), cx| on_click(cx)),
    )
}

fn button_element<T: 'static>(
    id: SharedString,
    label: &str,
    primary: bool,
    cx: &mut Context<T>,
    on_click: Callback<T>,
) -> Stateful<Div> {
    let surface = colors::settings_group_surface();
    let click = Rc::clone(&on_click);
    let keyboard = Rc::clone(&on_click);
    let entity = cx.entity();

    let mouse_listener = cx.listener(move |_this, _event: &ClickEvent, _window, cx| {
        (*click)((), cx);
    });
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
        if is_activation_key(event) {
            cx.stop_propagation();
            if !event.is_held {
                (*keyboard)((), cx);
            }
        }
    });

    keyboard_control(
        div()
            .id(id)
            .role(Role::Button)
            .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
            .aria_label(SharedString::from(label.to_string())),
        surface,
        cx,
        None,
    )
    .px(px(SettingsMetrics::COMPACT_BUTTON_PADDING_X))
    .py(px(SettingsMetrics::COMPACT_BUTTON_PADDING_Y))
    .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
    .flex()
    .items_center()
    .rounded(Radii::sm())
    .cursor_pointer()
    .bg(if primary {
        colors::accent().alpha(1.0)
    } else {
        colors::bg_surface()
    })
    .border_1()
    .border_color(if primary {
        colors::accent()
    } else {
        colors::border()
    })
    .hover(move |style| {
        if primary {
            style
                .bg(colors::accent_hover())
                .text_color(colors::text_on_aa(colors::accent_hover()))
        } else {
            style.bg(colors::bg_hover())
        }
    })
    .text_size(px(FontSize::SM))
    .font_weight(FontWeight::SEMIBOLD)
    .text_color(if primary {
        colors::text_on_accent_contrast()
    } else {
        colors::interactive_foreground()
    })
    .child(label.to_string())
    .on_completed_click(mouse_listener)
    .on_key_down(key_listener)
    .on_a11y_action(AccessibleAction::Click, move |_data, _window, app| {
        entity.update(app, |_this, cx| (*on_click)((), cx));
    })
}

/// Standalone action control with an optional destructive (red) treatment.
/// Derives its element id from the
/// label, so it is only for SINGLETON buttons (unique label per surface);
/// repeated list-row actions must use [`action_button_keyed`] so each row
/// gets a distinct element id.
pub fn action_button<T: 'static, F: Fn(&mut Context<T>) + 'static>(
    label: &str,
    is_destructive: bool,
    cx: &mut Context<T>,
    on_click: F,
) -> impl IntoElement + use<T, F> {
    let id = SharedString::from(format!("btn-{}", label.replace(' ', "-")));
    action_button_keyed(id, label, is_destructive, cx, on_click)
}

/// [`action_button`] with an explicit element id, for repeated rows (e.g. a
/// Delete per list entry) where a label-derived id would collide across rows
/// and share one GPUI element-state slot.
pub fn action_button_keyed<T: 'static, F: Fn(&mut Context<T>) + 'static, I: Into<SharedString>>(
    id: I,
    label: &str,
    is_destructive: bool,
    cx: &mut Context<T>,
    on_click: F,
) -> impl IntoElement + use<T, F, I> {
    action_button_element(
        id.into(),
        label,
        is_destructive,
        cx,
        Rc::new(move |(), cx| on_click(cx)),
    )
}

fn action_button_element<T: 'static>(
    id: SharedString,
    label: &str,
    is_destructive: bool,
    cx: &mut Context<T>,
    on_click: Callback<T>,
) -> Stateful<Div> {
    let bg_color = if is_destructive {
        let mut c = colors::error();
        c.a = 0.1;
        c
    } else {
        colors::bg_elevated()
    };
    let text_color = if is_destructive {
        colors::error()
    } else {
        colors::text_primary()
    };
    let border_color = if is_destructive {
        let mut c = colors::error();
        c.a = 0.3;
        c
    } else {
        colors::border()
    };

    let surface = colors::settings_group_surface();
    let click = Rc::clone(&on_click);
    let keyboard = Rc::clone(&on_click);
    let entity = cx.entity();

    let mouse_listener = cx.listener(move |_this, _event: &ClickEvent, _window, cx| {
        (*click)((), cx);
    });
    let key_listener = cx.listener(move |_this, event: &KeyDownEvent, _window, cx| {
        if is_activation_key(event) {
            cx.stop_propagation();
            if !event.is_held {
                (*keyboard)((), cx);
            }
        }
    });

    keyboard_control(
        div()
            .id(id)
            .role(Role::Button)
            .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
            .aria_label(SharedString::from(label.to_string())),
        surface,
        cx,
        None,
    )
    .px(px(SettingsMetrics::ACTION_BUTTON_PADDING_X))
    .py(px(SettingsMetrics::ACTION_BUTTON_PADDING_Y))
    .min_h(px(SettingsMetrics::CONTROL_MIN_HEIGHT))
    .flex()
    .items_center()
    .rounded(Radii::sm())
    .bg(bg_color)
    .border_1()
    .border_color(border_color)
    .cursor_pointer()
    .hover(|s| {
        s.bg(if is_destructive {
            colors::error().opacity(0.18)
        } else {
            colors::bg_hover()
        })
    })
    .on_completed_click(mouse_listener)
    .on_key_down(key_listener)
    .on_a11y_action(AccessibleAction::Click, move |_data, _window, app| {
        entity.update(app, |_this, cx| (*on_click)((), cx));
    })
    .child(
        div()
            .text_size(px(SettingsMetrics::LABEL_TEXT))
            .font_weight(FontWeight::MEDIUM)
            .text_color(text_color)
            .child(label.to_string()),
    )
}
