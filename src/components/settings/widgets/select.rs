//! Select menus and menu buttons with the shared menu key contract.

use super::Callback;
use super::SettingsMetrics;
use super::focus::settings_action_without_hover;
use crate::components::ui::ButtonExt;
use crate::components::ui::menu::{MenuAction, MenuKeyboard, MenuNav, menu_item, menu_panel};
use crate::theme::colors;
use crate::theme::tokens::Spacing;
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::Cell;
use std::rc::Rc;

/// Option for select widget
pub struct SelectOption {
    pub value: String,
    pub label: String,
}

impl SelectOption {
    pub fn new(value: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            label: label.into(),
        }
    }
}

/// Retained menu focus and highlight for a compact settings select.
#[derive(Clone)]
pub struct SettingsSelectState {
    open: Rc<Cell<bool>>,
    focus: FocusHandle,
    menu_focus: FocusHandle,
    nav: MenuNav,
}

impl SettingsSelectState {
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus, cx);
    }
    pub fn new(cx: &mut App) -> Self {
        Self {
            open: Rc::new(Cell::new(false)),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            menu_focus: cx.focus_handle().tab_stop(false),
            nav: MenuNav::default(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.get()
    }

    pub fn open(&self, selected_index: Option<usize>, window: &mut Window, cx: &mut App) {
        if self.open.replace(true) {
            return;
        }
        self.nav.highlight(selected_index.unwrap_or(0));
        window.focus(&self.menu_focus, cx);
        window.refresh();
    }

    pub fn close(&self, window: &mut Window, cx: &mut App) {
        if !self.open.replace(false) {
            return;
        }
        self.nav.reset();
        if self.menu_focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        window.refresh();
        // Blur can run during prepaint, when refresh is intentionally ignored.
        window.on_next_frame(|window, _| window.refresh());
    }
}

/// Finite choices in one compact trigger, using the shared menu key contract.
pub fn settings_select<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    options: &[SelectOption],
    selected: &str,
    state: &SettingsSelectState,
    cx: &mut Context<T>,
    on_change: impl Fn(String, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    render_settings_choice_menu(
        id.into(),
        label,
        options,
        Some(selected),
        state,
        cx,
        Rc::new(on_change),
    )
}

/// A compact action menu, retaining the shared select menu's focus and keys.
pub fn settings_menu_button<T: 'static>(
    id: impl Into<SharedString>,
    label: &str,
    options: &[SelectOption],
    state: &SettingsSelectState,
    cx: &mut Context<T>,
    on_activate: impl Fn(String, &mut Context<T>) + 'static,
) -> Stateful<Div> {
    render_settings_choice_menu(
        id.into(),
        label,
        options,
        None,
        state,
        cx,
        Rc::new(on_activate),
    )
}

fn render_settings_choice_menu<T: 'static>(
    id: SharedString,
    label: &str,
    options: &[SelectOption],
    selected: Option<&str>,
    state: &SettingsSelectState,
    cx: &mut Context<T>,
    on_change: Callback<T, String>,
) -> Stateful<Div> {
    let is_open = state.is_open() && !options.is_empty();
    let selected_index =
        selected.and_then(|value| options.iter().position(|option| option.value == value));
    let display = selected_index.map_or(selected.unwrap_or(label), |index| {
        options[index].label.as_str()
    });
    let entity = cx.entity();
    state.nav.set_owner(entity.entity_id());
    let actions: Vec<MenuAction> = options
        .iter()
        .map(|option| {
            let value = option.value.clone();
            let on_change = on_change.clone();
            let state = state.clone();
            let entity = entity.clone();
            Rc::new(move |window: &mut Window, cx: &mut App| {
                state.close(window, cx);
                entity.update(cx, |_, cx| on_change(value.clone(), cx));
            }) as MenuAction
        })
        .collect();
    let toggle = state.clone();
    let has_options = !options.is_empty();
    let open_action: MenuAction = Rc::new(move |window, cx| {
        if !has_options {
            return;
        }
        if toggle.is_open() {
            toggle.close(window, cx);
        } else {
            toggle.open(selected_index, window, cx);
        }
    });
    let expand = state.clone();
    let collapse = state.clone();
    let trigger = settings_action_without_hover(
        SharedString::from(format!("{id}-trigger")),
        label,
        open_action,
        None,
        state.focus.clone().tab_stop(has_options),
    )
    .map(|trigger| {
        if has_options {
            trigger.hover(|style| style.bg(colors::bg_hover()))
        } else {
            trigger.disabled_button()
        }
    })
    .role(if selected.is_some() {
        Role::ComboBox
    } else {
        Role::Button
    })
    .aria_expanded(is_open)
    .when(selected.is_some(), |trigger| {
        trigger.aria_value(SharedString::from(display.to_string()))
    })
    .w_full()
    .min_w_0()
    .min_h(px(SettingsMetrics::INPUT_MIN_HEIGHT))
    .px(px(SettingsMetrics::INPUT_PADDING_X))
    .border_1()
    .border_color(colors::border())
    .bg(colors::bg_surface())
    .text_color(colors::text_secondary())
    .flex()
    .items_center()
    .gap(px(Spacing::SM))
    .child(
        div()
            .min_w_0()
            .flex_1()
            .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
            .text_color(colors::text_primary())
            .text_ellipsis()
            .whitespace_nowrap()
            .child(display.to_string()),
    )
    .child(if is_open { "▴" } else { "▾" })
    .on_a11y_action(AccessibleAction::Expand, move |_, window, cx| {
        if has_options {
            expand.open(selected_index, window, cx);
        }
    })
    .on_a11y_action(AccessibleAction::Collapse, move |_, window, cx| {
        collapse.close(window, cx);
    });
    let outside = state.clone();
    let blur = state.clone();
    div()
        .id(id.clone())
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(Spacing::XS))
        .on_mouse_down_out(move |_, window, cx| {
            if outside.is_open() {
                outside.close(window, cx);
            }
        })
        .child(trigger)
        .when(is_open, |root| {
            root.child(
                canvas(
                    move |_, window, cx| {
                        if blur.is_open()
                            && !blur.menu_focus.contains_focused(window, cx)
                            && !blur.focus.is_focused(window)
                        {
                            blur.close(window, cx);
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        })
        .when(is_open, |root| {
            let close = state.clone();
            root.child(
                menu_panel()
                    .id(SharedString::from(format!("{id}-menu")))
                    .role(Role::Menu)
                    .aria_label(SharedString::from(label.to_string()))
                    .menu_keyboard(
                        &state.menu_focus,
                        &state.nav,
                        actions.clone(),
                        move |window, cx| close.close(window, cx),
                    )
                    .max_h(px(240.0))
                    .overflow_y_scroll()
                    .children(options.iter().zip(actions).enumerate().map(
                        |(index, (option, action))| {
                            menu_item(
                                SharedString::from(format!("{id}-option-{index}")),
                                index,
                                &state.nav,
                                action,
                            )
                            .aria_label(SharedString::from(option.label.clone()))
                            .when(selected.is_some(), |item| {
                                item.aria_selected(selected == Some(option.value.as_str()))
                            })
                            .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                            .text_color(colors::text_primary())
                            .child(option.label.clone())
                            .when(selected == Some(option.value.as_str()), |row| {
                                row.child("✓")
                            })
                        },
                    )),
            )
        })
}
