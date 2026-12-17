//! Keyboard tab stops, retained control focus handles and the shared action element.

use super::focus_ring;
use crate::components::ui::ButtonExt;
use crate::components::ui::menu::MenuAction;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

/// Make a settings control a keyboard tab stop with the shared focus ring.
///
/// `focus_visible` is GPUI's `:focus-visible` equivalent, so the ring appears
/// for keyboard traversal and stays out of the way of pointer interaction.
pub(super) fn keyboard_control<T: 'static>(
    element: Stateful<Div>,
    surface: Hsla,
    cx: &mut Context<T>,
    focus: Option<FocusHandle>,
) -> Stateful<Div> {
    let focus = focus.unwrap_or_else(|| {
        let id = Element::id(&element)
            .map(|id| format!("control-{id:?}"))
            .unwrap_or_else(|| "control".to_string());
        control_focus(&id, cx)
    });
    let ring = focus_ring(surface);
    crate::components::ui::accessibility::accessible_focus(element, focus)
        .tab_index(0)
        .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
        .focus_visible(move |style| style.shadow(ring))
}

pub(crate) fn settings_keyboard_control<T: 'static>(
    element: Stateful<Div>,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    keyboard_control(element, colors::settings_group_surface(), cx, None)
}

pub(crate) fn settings_keyboard_control_if_enabled<T: 'static>(
    element: Stateful<Div>,
    enabled: bool,
    cx: &mut Context<T>,
) -> Stateful<Div> {
    let id = Element::id(&element)
        .map(|id| format!("control-{id:?}"))
        .unwrap_or_else(|| "control".to_string());
    let focus = control_focus(&id, cx).tab_stop(enabled);
    if enabled {
        keyboard_control(element, colors::settings_group_surface(), cx, Some(focus))
    } else {
        // Retain the same focused handle at a bound, but skip it on the next
        // traversal. Removing it would restart Tab at the window's beginning.
        element.track_focus(&focus)
    }
}

pub(crate) fn settings_keyboard_control_with_focus<T: 'static>(
    element: Stateful<Div>,
    cx: &mut Context<T>,
    focus: FocusHandle,
) -> Stateful<Div> {
    keyboard_control(element, colors::settings_group_surface(), cx, Some(focus))
}

/// Stable, human-readable element-id fragment derived from a label.
///
/// Widget helpers that take a label but no id derive their id (and therefore
/// their focus slot) from it, matching [`action_button`].
pub fn control_slug(value: &str) -> String {
    let mut slug = String::with_capacity(value.len());
    let mut pending_separator = false;
    for character in value.chars() {
        if character.is_ascii_alphanumeric() {
            if pending_separator && !slug.is_empty() {
                slug.push('-');
            }
            pending_separator = false;
            slug.push(character.to_ascii_lowercase());
        } else {
            pending_separator = true;
        }
    }
    slug
}

pub(super) fn settings_action(
    id: impl Into<SharedString>,
    label: &str,
    action: MenuAction,
    focus: FocusHandle,
) -> Stateful<Div> {
    settings_action_with_focus_return(id, label, action, None, focus)
}

pub(super) fn settings_action_with_focus_return(
    id: impl Into<SharedString>,
    label: &str,
    action: MenuAction,
    return_focus: Option<FocusHandle>,
    focus: FocusHandle,
) -> Stateful<Div> {
    settings_action_without_hover(id, label, action, return_focus, focus)
        .hover(|style| style.bg(colors::bg_hover()))
}

/// [`settings_action_with_focus_return`] without its hover style, for a
/// control that may be disabled: GPUI allows one hover style per element and
/// `disabled_button` sets its own.
pub(super) fn settings_action_without_hover(
    id: impl Into<SharedString>,
    label: &str,
    action: MenuAction,
    return_focus: Option<FocusHandle>,
    focus: FocusHandle,
) -> Stateful<Div> {
    let click = action.clone();
    div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(SharedString::from(label.to_string()))
        .a11y_synthetic_children(crate::components::ui::accessibility::apply_description)
        .map(|element| crate::components::ui::accessibility::accessible_focus(element, focus))
        .rounded(Radii::md())
        .text_color(colors::text_secondary())
        .cursor_pointer()
        .on_activate(move |_, window, cx| click(window, cx))
        .focus_visible(|style| {
            style
                .bg(colors::settings_group_surface())
                .shadow(focus_ring(colors::settings_group_surface()))
        })
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            if return_focus
                .as_ref()
                .is_some_and(|handle| handle.is_focused(window))
            {
                window.focus_prev(cx);
            }
            action(window, cx)
        })
}

pub(crate) fn control_focus<T: 'static>(id: &str, cx: &mut Context<T>) -> FocusHandle {
    let key = format!("{:?}:{id}", cx.entity_id());
    CONTROL_FOCUS_HANDLES.with(|handles| {
        let mut handles = handles.borrow_mut();
        // Most renders stay below this bound; avoid an O(n) scan per control.
        if handles.len() >= CONTROL_FOCUS_PRUNE_AT.with(Cell::get) {
            handles.retain(|_, handle| handle.upgrade().is_some());
            CONTROL_FOCUS_PRUNE_AT.with(|threshold| threshold.set(512.max(handles.len() * 2)));
        }
        if let Some(handle) = handles.get(&key).and_then(WeakFocusHandle::upgrade) {
            return handle;
        }
        let handle = cx.focus_handle().tab_index(0).tab_stop(true);
        handles.insert(key, handle.downgrade());
        handle
    })
}

thread_local! {
    static CONTROL_FOCUS_HANDLES: RefCell<HashMap<String, WeakFocusHandle>> = RefCell::new(HashMap::new());
    static CONTROL_FOCUS_PRUNE_AT: Cell<usize> = const { Cell::new(512) };
}
