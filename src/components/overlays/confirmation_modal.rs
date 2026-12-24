//! Confirmation modal component
//!
//! Reusable confirmation dialog for destructive or important actions:
//! - Ban user
//! - Clear chat history
//! - Delete saved settings/tabs
//!
//! Features:
//! - Destructive styling (red confirm button) for dangerous actions
//! - Cancel button focused by default for destructive actions
//! - Escape to cancel, Enter to confirm
//! - Action callbacks

use super::traits::OverlayPointerIsolation;
use crate::components::ui::{FocusNext, FocusPrev, PressToClick};
use crate::theme::{
    colors,
    tokens::{FontSize, Radii, RadiiPixels, Spacing},
};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::sync::Arc;

pub use echo_core::overlay_state::{ConfirmationButton, ConfirmationState};

/// Confirmation modal component
pub struct ConfirmationModal {
    pub state: ConfirmationState,
    pub on_confirm: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
    pub on_cancel: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
    pub on_alternate: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
    pub on_tertiary: Option<Arc<dyn Fn() + Send + Sync + 'static>>,
    pub focus_handle: FocusHandle,
    pub uploader_owner: Option<u64>,
}

impl ConfirmationModal {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: ConfirmationState::default(),
            focus_handle: cx.focus_handle(),
            on_confirm: None,
            on_cancel: None,
            on_alternate: None,
            on_tertiary: None,
            uploader_owner: None,
        }
    }

    pub fn supersede_pending(&mut self) {
        if self.state.is_open
            && let Some(cancel) = self.on_cancel.take()
        {
            cancel();
        }
        self.state.close();
        self.on_confirm = None;
        self.on_cancel = None;
        self.on_alternate = None;
        self.on_tertiary = None;
        self.uploader_owner = None;
    }

    /// Open a two-button confirmation with a "Cancel" button and only a confirm callback.
    pub fn open_simple(
        &mut self,
        title: String,
        message: String,
        confirm_text: String,
        is_destructive: bool,
        on_confirm: Arc<dyn Fn() + Send + Sync + 'static>,
        cx: &mut Context<Self>,
    ) {
        self.supersede_pending();
        self.state = ConfirmationState {
            is_open: true,
            title,
            message,
            confirm_text,
            cancel_text: "Cancel".to_string(),
            alternate_text: None,
            tertiary_text: None,
            is_destructive,
            focused: ConfirmationButton::initial(is_destructive),
        };
        self.on_confirm = Some(on_confirm);
        self.on_cancel = None;
        self.on_alternate = None;
        self.on_tertiary = None;
        cx.notify();
        Self::bring_main_window_forward(cx);
    }

    /// The modal draws in the main window. Bring that window forward so a
    /// confirmation asked for from another window is not hidden behind it.
    /// Deferred, because activating a window from inside this update could
    /// re-enter it.
    pub fn bring_main_window_forward(cx: &mut Context<Self>) {
        cx.defer(|cx| {
            let main_window = cx
                .windows()
                .into_iter()
                .find_map(|window| window.downcast::<crate::components::ui::Root>());
            if let Some(main_window) = main_window {
                let _ = main_window.update(cx, |_, window, _| window.activate_window());
            }
        });
    }

    /// Execute confirm action
    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(callback) = &self.on_confirm {
            callback();
        }
        self.state.close();
        cx.notify();
    }

    /// Execute cancel action
    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(callback) = &self.on_cancel {
            callback();
        }
        self.state.close();
        cx.notify();
    }

    /// Execute the optional secondary action.
    pub fn alternate(&mut self, cx: &mut Context<Self>) {
        if let Some(callback) = &self.on_alternate {
            callback();
        }
        self.state.close();
        cx.notify();
    }

    /// Execute the optional third action.
    pub fn tertiary(&mut self, cx: &mut Context<Self>) {
        if let Some(callback) = &self.on_tertiary {
            callback();
        }
        self.state.close();
        cx.notify();
    }

    /// Move keyboard focus to the next or previous button.
    pub fn move_focus(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.state.move_focus(forward);
        cx.notify();
    }

    /// Direction of a Tab or arrow press between the buttons.
    pub fn key_moves_forward(event: &KeyDownEvent) -> bool {
        match event.keystroke.key.as_str() {
            "left" => false,
            "tab" => !event.keystroke.modifiers.shift,
            _ => true,
        }
    }

    /// Execute focused action (Enter key handler)
    pub fn execute_focused(&mut self, cx: &mut Context<Self>) {
        self.activate(self.state.focused, cx);
    }

    fn activate(&mut self, button: ConfirmationButton, cx: &mut Context<Self>) {
        match button {
            ConfirmationButton::Cancel => self.cancel(cx),
            ConfirmationButton::Tertiary => self.tertiary(cx),
            ConfirmationButton::Alternate => self.alternate(cx),
            ConfirmationButton::Confirm => self.confirm(cx),
        }
    }

    /// The dialog keeps the focus handle and draws the focused button itself,
    /// so its buttons are not tab stops.
    fn render_button(
        &self,
        button: ConfirmationButton,
        label: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = match button {
            ConfirmationButton::Cancel => "confirm-cancel-btn",
            ConfirmationButton::Tertiary => "confirm-tertiary-btn",
            ConfirmationButton::Alternate => "confirm-alternate-btn",
            ConfirmationButton::Confirm => "confirm-confirm-btn",
        };
        let is_destructive = button == ConfirmationButton::Confirm && self.state.is_destructive;
        let modal = cx.weak_entity();
        render_button_styled(label, is_destructive, self.state.focused == button)
            .id(id)
            .role(Role::Button)
            .aria_label(label.to_string())
            .on_press_click(cx.listener(move |this, _, _window, cx| this.activate(button, cx)))
            .on_a11y_action(accesskit::Action::Click, move |_, _window, cx| {
                let _ = modal.update(cx, |this, cx| this.activate(button, cx));
            })
    }
}

impl Render for ConfirmationModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.state.is_open {
            return div().into_any_element();
        }

        super::clear_global_tooltip();

        let is_destructive = self.state.is_destructive;
        let title = self.state.title.clone();
        let message = self.state.message.clone();
        let confirm_text = self.state.confirm_text.clone();
        let cancel_text = self.state.cancel_text.clone();
        let alternate_text = self.state.alternate_text.clone();
        let tertiary_text = self.state.tertiary_text.clone();
        let preferred_width = if alternate_text.is_some() || tertiary_text.is_some() {
            560.0
        } else {
            400.0
        };
        let viewport = window.viewport_size();
        let fit = crate::utils::fit_overlay_to_viewport(
            viewport,
            preferred_width,
            f32::from(viewport.height),
            12.0,
        );

        div()
            .id("confirmation-backdrop")
            .absolute()
            .inset_0()
            .bg(colors::backdrop())
            .flex()
            .items_center()
            .justify_center()
            .block_overlay_pointer_passthrough()
            .when(!is_destructive, |el| {
                el.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _window, cx| {
                        this.cancel(cx);
                        cx.stop_propagation();
                    }),
                )
            })
            .child(
                div()
                    .id("confirmation-modal")
                    .w(px(fit.width))
                    .max_h(px(fit.height))
                    .bg(colors::bg_elevated())
                    .rounded(Radii::lg())
                    .border_1()
                    .border_color(colors::border())
                    .shadow_lg()
                    .overflow_hidden()
                    .overflow_y_scroll()
                    .block_overlay_pointer_passthrough()
                    .role(Role::Dialog)
                    .aria_label(title.clone())
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &FocusNext, _window, cx| {
                        this.move_focus(true, cx);
                        cx.stop_propagation();
                    }))
                    .on_action(cx.listener(|this, _: &FocusPrev, _window, cx| {
                        this.move_focus(false, cx);
                        cx.stop_propagation();
                    }))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                        match event.keystroke.key.as_str() {
                            "escape" => this.cancel(cx),
                            "enter" => {
                                if !event.is_held {
                                    this.execute_focused(cx);
                                }
                            }
                            "left" | "right" | "tab" => {
                                this.move_focus(Self::key_moves_forward(event), cx)
                            }
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .px(px(Spacing::LG))
                            .pt(px(Spacing::LG))
                            .pb(px(Spacing::SM))
                            .flex()
                            .items_center()
                            .gap(px(Spacing::SM))
                            .when(is_destructive, |el| {
                                el.child(
                                    div()
                                        .size(px(24.0))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .rounded(Radii::full())
                                        .bg(colors::error().opacity(0.15))
                                        .child(
                                            div()
                                                .text_size(px(FontSize::MD))
                                                .font_weight(FontWeight::BOLD)
                                                .text_color(colors::error())
                                                .child("!"),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(FontSize::LG))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if is_destructive {
                                        colors::error()
                                    } else {
                                        colors::text_primary()
                                    })
                                    .whitespace_normal()
                                    .child(title),
                            ),
                    )
                    .child(
                        div().px(px(Spacing::LG)).py(px(Spacing::SM)).child(
                            div()
                                .text_size(px(FontSize::MD))
                                .text_color(colors::text_secondary())
                                .whitespace_normal()
                                .child(message),
                        ),
                    )
                    .child(
                        div()
                            .px(px(Spacing::LG))
                            .py(px(Spacing::MD))
                            .flex()
                            .flex_wrap()
                            .justify_end()
                            .gap(px(Spacing::SM))
                            .child(self.render_button(ConfirmationButton::Cancel, &cancel_text, cx))
                            .children(tertiary_text.map(|label| {
                                self.render_button(ConfirmationButton::Tertiary, &label, cx)
                            }))
                            .children(alternate_text.map(|label| {
                                self.render_button(ConfirmationButton::Alternate, &label, cx)
                            }))
                            .child(self.render_button(
                                ConfirmationButton::Confirm,
                                &confirm_text,
                                cx,
                            )),
                    ),
            )
            .into_any_element()
    }
}

/// Create a styled button (without click handler - add that in the caller)
fn render_button_styled(label: &str, is_destructive: bool, is_focused: bool) -> Div {
    let (bg, text_color, hover_bg) = if is_destructive {
        (
            colors::error(),
            colors::text_on(colors::error()),
            colors::error().opacity(0.85),
        )
    } else {
        (
            colors::bg_hover(),
            colors::text_primary(),
            colors::pressed_surface(),
        )
    };

    div()
        .px(px(Spacing::MD))
        .py(px(Spacing::SM))
        .min_w(px(80.0))
        .rounded(Radii::md())
        .cursor_pointer()
        .text_size(px(FontSize::MD))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .max_w_full()
        .whitespace_normal()
        .bg(bg)
        .hover(|s| s.bg(hover_bg))
        .when(is_focused, |el| {
            el.border_2().border_color(colors::accent())
        })
        .when(!is_focused, |el| {
            el.border_2().border_color(gpui::transparent_black())
        })
        .flex()
        .items_center()
        .justify_center()
        .child(label.to_string())
}
