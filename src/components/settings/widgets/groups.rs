//! Group surfaces, subtopics, subheadings and the empty state.

use super::SettingsMetrics;
use super::focus::control_slug;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

/// A single quiet group surface with an optional, non-duplicated heading.
pub fn settings_group<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    show_heading: bool,
    content: C,
) -> Stateful<Div> {
    settings_group_surface(id, label, show_heading, content, true)
}

/// Quiet subtopics reuse the enclosing surface and inset.
pub fn settings_subtopic<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    content: C,
) -> Stateful<Div> {
    settings_group_contents(
        id,
        label,
        false,
        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(Spacing::SM))
            .child(settings_subheading(label))
            .child(content),
    )
}

pub fn settings_subheading(label: &str) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!(
            "subheading-{}",
            control_slug(label)
        )))
        .role(Role::Heading)
        .aria_label(SharedString::from(label.to_string()))
        .aria_level(3)
        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors::text_secondary())
        .child(label.to_string())
}

/// Nested contents keep the enclosing group's inset and surface.
pub fn settings_group_contents<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    show_heading: bool,
    content: C,
) -> Stateful<Div> {
    settings_group_surface(id, label, show_heading, content, false)
}

fn settings_group_surface<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    show_heading: bool,
    content: C,
    surface: bool,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .when(surface, |group| {
            group.role(Role::Group).when(!show_heading, |group| {
                group.aria_label(SharedString::from(label.to_string()))
            })
        })
        .w_full()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(Spacing::MD))
        .when(surface, |group| {
            group
                .px(px(Spacing::MD))
                .py(px(Spacing::XS))
                .rounded(Radii::lg())
                .bg(colors::settings_group_surface())
                .when(
                    colors::settings_group_border(colors::settings_group_surface())
                        != colors::settings_group_surface(),
                    |group| {
                        group.border_1().border_color(colors::settings_group_border(
                            colors::settings_group_surface(),
                        ))
                    },
                )
        })
        .when(show_heading, |group| {
            group.child(
                div()
                    .id("heading")
                    .role(Role::Heading)
                    .aria_label(SharedString::from(label.to_string()))
                    .aria_level(2)
                    .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::text_primary())
                    .child(label.to_string()),
            )
        })
        .child(content)
}

/// Shared empty-state treatment for list sections: boxed + centered.
pub fn empty_state(message: impl Into<SharedString>) -> impl IntoElement {
    div()
        .w_full()
        .p_2()
        .bg(colors::bg_surface())
        .rounded(Radii::sm())
        .border_1()
        .border_color(colors::border())
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .text_size(px(SettingsMetrics::LABEL_TEXT))
                .text_color(colors::text_muted())
                .child(message.into()),
        )
}
