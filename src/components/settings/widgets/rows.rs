//! Setting rows: label, help, trailing control, reset slot and the boolean toggle row.

use super::Callback;
use super::SettingsMetrics;
use super::buttons::setting_reset;
use super::search_target::mark_search_match;
use super::search_target::setting_target;
use super::switches::labelled_toggle;
use crate::components::settings::settings_navigation::SettingDescriptor;
use crate::theme::colors;
use crate::theme::tokens::Spacing;
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::rc::Rc;

fn row_text_column(label: &str, description: Option<&str>) -> Div {
    div()
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .flex_basis(px(SettingsMetrics::ROW_TEXT_BASIS))
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::LABEL_GAP))
        .child(mark_search_match(
            div()
                .text_size(px(SettingsMetrics::LABEL_TEXT))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors::text_primary())
                .child(label.to_string()),
            label,
        ))
        .when_some(description, |column, description| {
            column.child(
                div()
                    .text_size(px(SettingsMetrics::HELPER_TEXT))
                    .text_color(colors::text_secondary())
                    .child(description.to_string()),
            )
        })
}

/// A setting row that spans full width (for larger controls).
///
/// Full-width editors always stack, so this row never splits into columns
/// regardless of the content width.
pub fn setting_row_full<C: IntoElement>(
    label: &str,
    description: Option<&str>,
    control: C,
) -> impl IntoElement + use<C> {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::LABEL_GAP))
        .py(px(SettingsMetrics::ROW_PADDING_Y))
        .child(row_text_column(label, description).flex_none())
        .child(control)
}

/// Label, optional short help, trailing control and an independent reset slot.
/// Use `stacked` at compact widths; the row itself never activates its children.
pub fn setting_row<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    control: C,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
) -> Stateful<Div> {
    setting_row_with_control_width(
        id,
        label,
        help,
        control,
        modified,
        reset,
        stacked,
        SettingsMetrics::ROW_CONTROL_WIDTH,
    )
}

pub fn setting_slider_row<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    control: C,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
) -> Stateful<Div> {
    setting_row_with_control_width(
        id,
        label,
        help,
        control,
        modified,
        reset,
        stacked,
        SettingsMetrics::ROW_SLIDER_CONTROL_WIDTH,
    )
}

pub fn setting_float_modified(value: f32, default: f32) -> bool {
    (value - default).abs() >= 0.0001
}

/// A compact path row: actions align with the label, and the path occupies one
/// full-width line. The prefix truncates while the final component remains
/// visible; accessibility and Copy retain the complete path.
pub fn settings_path_row<C: IntoElement>(
    id: &str,
    label: &str,
    path: &str,
    actions: C,
    stacked: bool,
) -> impl IntoElement + use<C> {
    let chars: Vec<char> = path.chars().collect();
    let split = chars.len().saturating_sub(24);
    let (prefix, suffix) = if chars.len() > 36 {
        (
            chars[..split].iter().collect::<String>(),
            chars[split..].iter().collect::<String>(),
        )
    } else {
        (path.to_string(), String::new())
    };
    div()
        .id(SharedString::from(format!("{id}-path-row")))
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .child(setting_row_with_enabled(
            id.to_string(),
            label,
            None,
            crate::components::ui::accessibility::described_control(actions, label, Some(path)),
            false,
            None,
            stacked,
            SettingsMetrics::ROW_CONTROL_WIDTH,
            !stacked,
            true,
        ))
        .child(
            div()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .whitespace_nowrap()
                .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                .text_color(colors::text_secondary())
                .child(div().min_w_0().flex_shrink_1().truncate().child(prefix))
                .child(div().flex_shrink_0().child(suffix)),
        )
}

pub fn setting_row_with_control_width<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    control: C,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
    control_width: f32,
) -> Stateful<Div> {
    setting_row_with_enabled(
        id,
        label,
        help,
        control,
        modified,
        reset,
        stacked,
        control_width,
        false,
        true,
    )
}

/// Small controls stay beside the label at narrow widths; help uses full width.
pub fn setting_compact_row<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    control: C,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
) -> Stateful<Div> {
    setting_row_with_enabled(
        id,
        label,
        help,
        control,
        modified,
        reset,
        stacked,
        SettingsMetrics::ROW_CONTROL_WIDTH,
        true,
        true,
    )
}

fn row_text_block(
    label: &str,
    help: Option<&str>,
    modified: bool,
    reset: Option<AnyElement>,
    enabled: bool,
) -> Div {
    let show_modified_only = modified && reset.is_none();
    div()
        .min_w_0()
        .flex_1()
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::LABEL_GAP))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(Spacing::XS_PLUS))
                .child(mark_search_match(
                    div()
                        .text_size(px(SettingsMetrics::ROW_LABEL_TEXT))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if enabled {
                            colors::text_primary()
                        } else {
                            colors::text_muted()
                        })
                        .child(label.to_string()),
                    label,
                ))
                .when_some(reset, |row, reset| row.child(reset))
                .when(show_modified_only, |row| {
                    row.child(
                        div()
                            .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                            .text_color(colors::text_secondary())
                            .child("Modified"),
                    )
                }),
        )
        .when_some(help, |text, help| {
            text.child(
                div()
                    .min_w_0()
                    .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                    .text_color(if enabled {
                        colors::text_secondary()
                    } else {
                        colors::text_muted()
                    })
                    .whitespace_normal()
                    .child(help.to_string()),
            )
        })
}

/// The one row layout behind every `setting_*row` helper. Disabled rows dim
/// their text without fading contrast-qualified controls.
pub fn setting_row_with_enabled<C: IntoElement>(
    id: impl Into<SharedString>,
    label: &str,
    help: Option<&str>,
    control: C,
    modified: bool,
    reset: Option<AnyElement>,
    stacked: bool,
    control_width: f32,
    compact: bool,
    enabled: bool,
) -> Stateful<Div> {
    let reset = reset.filter(|_| modified);
    let control = div()
        .min_w_0()
        .flex_shrink_0()
        .map(|column| {
            if compact {
                column
            } else if stacked {
                column.w_full()
            } else {
                column.w(px(control_width))
            }
        })
        .flex()
        .items_center()
        .justify_end()
        .gap(px(Spacing::SM))
        .child(
            div()
                .min_w_0()
                .map(|column| if compact { column } else { column.flex_1() })
                .flex()
                .items_center()
                .justify_end()
                .child(crate::components::ui::accessibility::described_control(
                    control, label, help,
                )),
        );
    let root = div()
        .id(id.into())
        .w_full()
        .min_w_0()
        .min_h(px(SettingsMetrics::ROW_MIN_HEIGHT))
        .flex();
    if compact {
        root.py(px(Spacing::XS))
            .flex_col()
            .gap(px(SettingsMetrics::LABEL_GAP))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::SM))
                    .child(row_text_block(label, None, modified, reset, enabled))
                    .child(control),
            )
            .when_some(help, |row, help| {
                row.child(
                    div()
                        .min_w_0()
                        .text_size(px(SettingsMetrics::ROW_HELPER_TEXT))
                        .text_color(if enabled {
                            colors::text_secondary()
                        } else {
                            colors::text_muted()
                        })
                        .whitespace_normal()
                        .child(help.to_string()),
                )
            })
    } else {
        root.py(px(Spacing::SM))
            .gap(px(SettingsMetrics::ROW_COLUMN_GAP))
            .map(|row| {
                if stacked {
                    row.flex_col().items_start()
                } else {
                    row.items_center()
                }
            })
            .child(row_text_block(label, help, modified, reset, enabled))
            .child(control)
    }
}

/// A searchable compact switch row for one boolean setting, with a reset to
/// `default` while the value differs from it.
pub fn setting_toggle_row<T: 'static, F: Fn(bool) + 'static>(
    descriptor: SettingDescriptor,
    value: bool,
    default: bool,
    help: &'static str,
    stacked: bool,
    cx: &mut Context<T>,
    set: F,
) -> impl IntoElement + use<T, F> {
    let set = Rc::new(move |enabled, cx: &mut Context<T>| {
        set(enabled);
        cx.notify();
    });
    setting_toggle_row_element(descriptor, value, default, help, stacked, cx, set)
}

fn setting_toggle_row_element<T: 'static>(
    descriptor: SettingDescriptor,
    value: bool,
    default: bool,
    help: &'static str,
    stacked: bool,
    cx: &mut Context<T>,
    set: Callback<T, bool>,
) -> impl IntoElement + use<T> {
    let reset = Rc::clone(&set);
    let modified = value != default;
    setting_target(
        descriptor,
        setting_compact_row(
            descriptor.id,
            descriptor.label,
            Some(help),
            labelled_toggle(
                SharedString::from(format!("toggle-{}", descriptor.control_id)),
                descriptor.label,
                value,
                cx,
                move |enabled, cx| set(enabled, cx),
            ),
            modified,
            modified.then(|| {
                setting_reset(
                    format!("reset-{}", descriptor.control_id),
                    descriptor.label,
                    cx,
                    move |cx| reset(default, cx),
                )
            }),
            stacked,
        ),
    )
}
