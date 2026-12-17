use crate::theme::colors;
use crate::theme::tokens::{FontSize, Sizes, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

/// A centred message for a list or panel with nothing to show: an optional
/// monochrome icon, a title, an optional subtitle and an optional action.
///
/// The title takes the root's text size, so a caller can resize it with
/// `.text_size(..)`; other styles set on it (`.flex_1()` to fill a panel, a
/// boxed surface) apply to the root.
#[derive(IntoElement)]
pub struct EmptyState {
    base: Div,
    icon: Option<&'static str>,
    title: SharedString,
    subtitle: Option<SharedString>,
    action: Option<AnyElement>,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            base: div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(Spacing::SM))
                .text_center()
                .text_size(px(FontSize::MD))
                .text_color(colors::text_muted()),
            icon: None,
            title: title.into(),
            subtitle: None,
            action: None,
        }
    }

    /// An `icons/*.svg` path drawn above the title.
    pub fn icon(mut self, icon: &'static str) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// A control under the text, usually a [`super::Button`].
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

impl Styled for EmptyState {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl RenderOnce for EmptyState {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        self.base
            .when_some(self.icon, |state, icon| {
                state.child(
                    svg()
                        .path(icon)
                        .size(px(Sizes::ICON_LG))
                        .flex_shrink_0()
                        .text_color(colors::text_muted()),
                )
            })
            .child(div().child(self.title))
            .when_some(self.subtitle, |state, subtitle| {
                state.child(div().text_size(px(FontSize::SM)).child(subtitle))
            })
            .when_some(self.action, |state, action| state.child(action))
    }
}
