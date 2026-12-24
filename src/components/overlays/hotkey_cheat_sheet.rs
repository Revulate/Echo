//! Hotkey Cheat Sheet Overlay
//!
//! Quick reference modal showing all keyboard shortcuts.
//! Organized by category: Navigation, Chat, Moderation, Other.
//!
//! Features:
//! - Shows current key bindings (respects user customizations)
//! - Categorized layout for easy scanning
//! - Press Ctrl+/ (Keyboard Shortcuts hotkey) to toggle
//! - Escape to dismiss
//! - Holds the keyboard while open: the arrow and page keys scroll it, and
//!   nothing reaches the composer or the chat behind it

use super::traits::OverlayPointerIsolation;
use crate::backend::hotkeys::{
    self, CHAT_ACTIONS, HotkeyAction, MODERATION_ACTIONS, NAVIGATION_ACTIONS, OTHER_ACTIONS,
    SEARCH_ACTIONS, custom_hotkeys,
};
use crate::components::overlays::text_tooltip_on_hover;
use crate::components::ui::{ButtonExt, FocusNext, FocusPrev, cycle_focus_within};
use crate::icons::CLOSE_GLYPH;
use crate::theme::tokens::FontSize;
use crate::theme::{
    colors,
    tokens::{Radii, RadiiPixels, Sizes, Spacing},
};
use gpui::*;

pub use echo_core::overlay_state::HotkeyCheatSheetState;

/// Hotkey category for grouping
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyCategory {
    Navigation,
    Chat,
    Search,
    Moderation,
    Other,
    Custom,
}

impl HotkeyCategory {
    pub fn all() -> &'static [HotkeyCategory] {
        use HotkeyCategory::*;
        &[Navigation, Chat, Search, Moderation, Other, Custom]
    }

    pub fn label(&self) -> &'static str {
        match self {
            HotkeyCategory::Navigation => "Navigation",
            HotkeyCategory::Chat => "Chat",
            HotkeyCategory::Search => "Search",
            HotkeyCategory::Moderation => "Moderation",
            HotkeyCategory::Other => "Other",
            HotkeyCategory::Custom => "Custom",
        }
    }

    /// Get actions belonging to this category
    pub fn actions(&self) -> &'static [HotkeyAction] {
        match self {
            HotkeyCategory::Navigation => NAVIGATION_ACTIONS,
            HotkeyCategory::Chat => CHAT_ACTIONS,
            HotkeyCategory::Search => SEARCH_ACTIONS,
            HotkeyCategory::Moderation => MODERATION_ACTIONS,
            HotkeyCategory::Other => OTHER_ACTIONS,
            HotkeyCategory::Custom => &[],
        }
    }
}

/// Hotkey cheat sheet component
pub struct HotkeyCheatSheet {
    pub state: HotkeyCheatSheetState,
    focus_handle: FocusHandle,
    focus_on_open: bool,
    scroll_handle: ScrollHandle,
}

/// Distance one press of an arrow key scrolls.
const ARROW_SCROLL_PX: f32 = 40.0;

/// Where a navigation key scrolls to from `position`, in a list that shows
/// `page` pixels at once and ends at `end`; `None` for any other key.
fn scroll_target(key: &str, position: f32, page: f32, end: f32) -> Option<f32> {
    let target = match key {
        "up" => position - ARROW_SCROLL_PX,
        "down" => position + ARROW_SCROLL_PX,
        "pageup" => position - page * 0.9,
        "pagedown" => position + page * 0.9,
        "home" => 0.0,
        "end" => end,
        _ => return None,
    };
    Some(target.clamp(0.0, end.max(0.0)))
}

impl HotkeyCheatSheet {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            state: HotkeyCheatSheetState::default(),
            focus_handle: cx.focus_handle(),
            focus_on_open: false,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn open(&mut self) {
        self.state.is_open = true;
        self.focus_on_open = true;
        self.scroll_handle.set_offset(Point::default());
    }

    /// Close the sheet and give the keyboard back to the composer.
    pub fn close(&mut self) {
        if self.state.is_open {
            crate::backend::ui_actions::push_pending_refocus_active_input();
        }
        self.state.close();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let position = -f32::from(self.scroll_handle.offset().y);
        let page = f32::from(self.scroll_handle.bounds().size.height);
        let end = f32::from(self.scroll_handle.max_offset().y);
        if !event.keystroke.modifiers.modified()
            && let Some(target) = scroll_target(&event.keystroke.key, position, page, end)
        {
            self.scroll_handle.set_offset(point(px(0.0), px(-target)));
            cx.notify();
            cx.stop_propagation();
        }
    }

    pub fn is_open(&self) -> bool {
        self.state.is_open
    }
}

impl Render for HotkeyCheatSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.state.is_open {
            return div().into_any_element();
        }

        if std::mem::take(&mut self.focus_on_open) {
            window.focus(&self.focus_handle, cx);
        }
        super::clear_global_tooltip();
        let modal_fit =
            crate::utils::fit_overlay_to_viewport(window.viewport_size(), 600.0, 500.0, 12.0);

        div()
            .id("hotkey-cheat-sheet-backdrop")
            .absolute()
            .inset_0()
            .bg(colors::backdrop())
            .flex()
            .items_center()
            .justify_center()
            .block_overlay_pointer_passthrough()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| {
                    this.close();
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .id("hotkey-cheat-sheet")
                    .role(Role::Dialog)
                    .aria_label("Keyboard shortcuts")
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &FocusNext, window, cx| {
                        cycle_focus_within(&this.focus_handle, true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FocusPrev, window, cx| {
                        cycle_focus_within(&this.focus_handle, false, window, cx);
                    }))
                    .on_key_down(cx.listener(Self::on_key_down))
                    .w(px(modal_fit.width))
                    .h(px(modal_fit.height))
                    .flex()
                    .flex_col()
                    .bg(colors::bg_elevated())
                    .rounded(Radii::lg())
                    .border_1()
                    .border_color(colors::border())
                    .shadow_lg()
                    .overflow_hidden()
                    .block_overlay_pointer_passthrough()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| {
                        cx.stop_propagation();
                    })
                    .child(render_header(cx))
                    .child(
                        div()
                            .id("hotkey-cheat-sheet-content")
                            .w_full()
                            .flex_1()
                            .min_h_0()
                            .p_4()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .child(render_categories()),
                    ),
            )
            .into_any_element()
    }
}

/// Render the modal header
fn render_header(cx: &mut Context<HotkeyCheatSheet>) -> impl IntoElement + use<> {
    div()
        .flex_shrink_0()
        .px(px(Spacing::LG))
        .py(px(Spacing::MD))
        .flex()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(colors::border())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(Spacing::SM))
                .child(
                    svg()
                        .path("icons/keyboard.svg")
                        .size(px(FontSize::LG))
                        .flex_shrink_0()
                        .text_color(colors::text_secondary()),
                )
                .child(
                    div()
                        .text_size(px(FontSize::LG))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors::text_primary())
                        .child("Keyboard shortcuts"),
                ),
        )
        .child(
            div()
                .id("cheat-sheet-close")
                .role(Role::Button)
                .aria_label("Close keyboard shortcuts")
                .on_hover(text_tooltip_on_hover(
                    "cheat-sheet-close".to_string(),
                    "Close".to_string(),
                ))
                .size(px(Sizes::BUTTON_SM))
                .flex()
                .items_center()
                .justify_center()
                .rounded(Radii::sm())
                .cursor_pointer()
                .text_color(colors::text_muted())
                .hover(|s| s.bg(colors::bg_hover()).text_color(colors::text_primary()))
                .on_activate(cx.listener(|this, _, _window, cx| {
                    this.close();
                    cx.notify();
                }))
                .child(CLOSE_GLYPH),
        )
}

/// Render all hotkey categories
fn render_categories() -> impl IntoElement {
    let categories: Vec<_> = HotkeyCategory::all()
        .iter()
        .copied()
        .filter(|category| *category != HotkeyCategory::Custom || !custom_hotkeys().is_empty())
        .collect();

    div()
        .flex()
        .flex_col()
        .gap(px(Spacing::MD))
        .children(categories.into_iter().map(render_category))
}

/// Render a single category with its hotkeys
fn render_category(category: HotkeyCategory) -> impl IntoElement {
    let actions = category.actions();
    let custom_actions = if category == HotkeyCategory::Custom {
        custom_hotkeys()
    } else {
        Vec::new()
    };

    div()
        .flex()
        .flex_col()
        .gap(px(Spacing::XS))
        .child(
            div()
                .pt(px(Spacing::SM))
                .text_size(px(FontSize::MD))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors::text_secondary())
                .child(category.label()),
        )
        .child(
            div().flex().flex_wrap().gap(px(Spacing::XS)).children(
                actions
                    .iter()
                    .copied()
                    .map(render_hotkey_row)
                    .chain(custom_actions.into_iter().map(render_custom_hotkey_row)),
            ),
        )
}

/// Render a single hotkey row
fn render_hotkey_row(action: HotkeyAction) -> AnyElement {
    let binding = hotkeys::get_binding(action);
    let is_set = binding.is_some();
    let binding_display = binding
        .map(|b| b.to_display())
        .unwrap_or_else(|| "Not set".to_string());
    render_binding_row(
        action.display_name(),
        action.scope_label(),
        &binding_display,
        is_set,
    )
}

fn render_custom_hotkey_row(action: hotkeys::CustomHotkeyAction) -> AnyElement {
    let (is_set, binding_display) = hotkeys::custom_hotkey_binding_display(&action.id);
    let scope_label = action.scope_label();
    render_binding_row(action.name, scope_label, &binding_display, is_set)
}

fn render_binding_row(
    name: impl Into<SharedString>,
    scope_label: impl Into<SharedString>,
    binding_display: &str,
    is_set: bool,
) -> AnyElement {
    div()
        .w(px(280.0))
        .max_w_full()
        .px(px(Spacing::SM))
        .py(px(Spacing::XS))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(Spacing::SM))
        .rounded(Radii::sm())
        .bg(colors::bg_hover())
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(Spacing::XXS))
                .child(
                    div()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_primary())
                        .text_ellipsis()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(name.into()),
                )
                .child(
                    div()
                        .text_size(px(FontSize::SM))
                        .text_color(colors::text_muted())
                        .text_ellipsis()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .child(scope_label.into()),
                ),
        )
        .child(render_key_badge(binding_display, is_set))
        .into_any_element()
}

/// Render a key binding badge
fn render_key_badge(binding: &str, is_set: bool) -> impl IntoElement + use<> {
    div()
        .px(px(Spacing::XS_PLUS))
        .py(px(Spacing::XXS))
        .rounded(Radii::xs())
        .bg(if is_set {
            colors::accent_transparent(0.15)
        } else {
            colors::bg_hover()
        })
        .text_size(px(FontSize::SM))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if is_set {
            colors::accent_text()
        } else {
            colors::text_muted()
        })
        .whitespace_nowrap()
        .child(binding.to_string())
}

/// Render an inline keyboard hint badge
/// Use this to show hotkey hints on buttons when Alt is held
pub fn keyboard_hint(key: &str) -> impl IntoElement + use<> {
    div()
        .px(px(Spacing::XS))
        .py(px(Spacing::XXS))
        .rounded(Radii::xs())
        .bg(colors::bg_elevated())
        .border_1()
        .border_color(colors::border())
        .text_size(px(FontSize::SM))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors::text_muted())
        .child(key.to_string())
}

/// Render an inline keyboard hint with optional action lookup
pub fn keyboard_hint_for_action(action: HotkeyAction) -> AnyElement {
    if let Some(binding) = hotkeys::get_binding(action) {
        keyboard_hint(&binding.to_display()).into_any_element()
    } else {
        div()
            .bg(colors::bg_elevated())
            .border_1()
            .border_color(colors::border())
            .rounded(Radii::sm())
            .shadow_lg()
            .px(px(Spacing::XS_PLUS))
            .py(px(Spacing::XS))
            .child(
                div()
                    .text_size(px(FontSize::XS))
                    .text_color(colors::text_primary())
                    .whitespace_normal()
                    .child(action.display_name()),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn test_category_actions() {
        for cat in HotkeyCategory::all() {
            if *cat == HotkeyCategory::Custom {
                continue;
            }
            assert!(!cat.actions().is_empty(), "{:?} has no actions", cat);
        }
    }

    #[test]
    fn navigation_keys_stay_inside_the_sheet() {
        let from = |key, position| scroll_target(key, position, 400.0, 900.0);
        assert_eq!(from("pagedown", 0.0), Some(360.0));
        assert_eq!(from("pagedown", 800.0), Some(900.0));
        assert_eq!(from("up", 10.0), Some(0.0));
        assert_eq!(from("end", 10.0), Some(900.0));
        assert_eq!(from("home", 10.0), Some(0.0));
        assert_eq!(scroll_target("end", 0.0, 400.0, 0.0), Some(0.0));
        assert_eq!(from("a", 10.0), None);
    }
}
