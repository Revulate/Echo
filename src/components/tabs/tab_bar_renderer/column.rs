//! The tab column: the same tabs listed down the left or right side of the
//! window. The column scrolls, takes the width the user drags it to, and
//! collapses to a narrow rail that keeps each tab's initials and marks.

use super::tab_item::{
    TabItem, TabThemeStyle, hit_area_probe, live_indicator, render_tab_lock_glyph,
    title_clip_probe, unread_dot,
};
use super::{TAB_TITLE_FONT_SIZE_PX, TabBarRenderer};
use crate::backend;
use crate::components::overlays::{clear_global_tooltip, text_tooltip_on_hover};
use crate::components::ui::{Button, ButtonSize, ButtonVariant, PressToClick, focus_ring};
use crate::config;
use crate::managers::tab_manager::TabDropZone;
use crate::state::TabState;
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::ops::Range;
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

/// Narrowest expanded column: a short title beside its marks and close slot.
const MIN_WIDTH_PX: f32 = 120.0;
const MAX_WIDTH_PX: f32 = 400.0;
/// Width of the collapsed column.
const COLLAPSED_WIDTH_PX: f32 = 44.0;
/// Dragging the edge past the middle of the two widths collapses the column.
const COLLAPSE_BELOW_PX: f32 = (MIN_WIDTH_PX + COLLAPSED_WIDTH_PX) / 2.0;
const KEYBOARD_STEP_PX: f32 = 16.0;
/// Pointer movement that still counts as a click on the edge, not a drag.
const RESIZE_SLOP_PX: f32 = 2.0;
const ROW_HEIGHT_PX: f32 = config::TAB_BAR_HEIGHT_PX;
const RESIZE_HANDLE_WIDTH_PX: f32 = 5.0;
/// Room for the live mark ahead of every title, so titles line up whether or
/// not their channel is live.
const LIVE_SLOT_WIDTH_PX: f32 = 6.0;
/// Characters of the title a collapsed column shows.
const COLLAPSED_TITLE_CHARS: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabColumnSide {
    Left,
    Right,
}

impl TabColumnSide {
    pub(super) fn for_placement(placement: &backend::settings::TabPlacement) -> Option<Self> {
        use backend::settings::TabPlacement;
        match placement {
            TabPlacement::Left => Some(Self::Left),
            TabPlacement::Right => Some(Self::Right),
            TabPlacement::Dedicated | TabPlacement::Inline => None,
        }
    }

    /// Width gained by moving the column's inner edge by `delta_x`.
    fn width_delta(self, delta_x: f32) -> f32 {
        match self {
            Self::Left => delta_x,
            Self::Right => -delta_x,
        }
    }
}

/// The side column as laid out this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TabColumn {
    pub side: TabColumnSide,
    pub width: f32,
    pub height: f32,
    collapsed: bool,
    /// Widest the column may get in this window.
    widest: f32,
}

impl TabColumn {
    /// Whether this window has room for the narrowest expanded column. Without
    /// it there is nothing to resize or toggle.
    fn can_expand(self) -> bool {
        self.widest >= MIN_WIDTH_PX
    }

    /// Every field the rendered column depends on, for the view's fingerprint.
    pub(super) fn render_key(self) -> (bool, bool, bool, u32, u32) {
        (
            self.side == TabColumnSide::Left,
            self.collapsed,
            self.can_expand(),
            self.width.to_bits(),
            self.height.to_bits(),
        )
    }
}

/// The column's saved width and collapsed state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColumnLayout {
    pub(super) width: f32,
    pub(super) collapsed: bool,
}

impl ColumnLayout {
    /// Lay the column out in a window `window_width` wide, leaving the splits
    /// at least their minimum. Renaming needs a readable field, so it holds a
    /// collapsed column open.
    fn resolve(
        self,
        side: TabColumnSide,
        window_width: f32,
        height: f32,
        renaming: bool,
    ) -> TabColumn {
        let widest = (window_width - crate::app::MIN_SPLIT_TREE_WIDTH_PX).clamp(0.0, MAX_WIDTH_PX);
        let collapsed = !renaming && (self.collapsed || widest < MIN_WIDTH_PX);
        TabColumn {
            side,
            width: if collapsed {
                COLLAPSED_WIDTH_PX
            } else {
                self.expanded_width(widest)
            },
            height,
            collapsed,
            widest,
        }
    }

    /// The saved width as far as the window has room for it.
    fn expanded_width(self, widest: f32) -> f32 {
        self.width.clamp(MIN_WIDTH_PX, widest.max(MIN_WIDTH_PX))
    }

    /// The layout after its edge is dragged to `width`. Collapsing keeps the
    /// expanded width for the next time the column opens, and so does a drag
    /// that ends at the width a narrow window already squeezes it to.
    fn dragged_to(self, width: f32, widest: f32) -> Self {
        if widest < MIN_WIDTH_PX {
            return self;
        }
        if width < COLLAPSE_BELOW_PX {
            return Self {
                collapsed: true,
                ..self
            };
        }
        let width = width.clamp(MIN_WIDTH_PX, widest);
        Self {
            width: if width == self.expanded_width(widest) {
                self.width
            } else {
                width
            },
            collapsed: false,
        }
    }

    /// One keyboard step: `delta` wider or narrower, collapsing below the
    /// minimum and opening from the collapsed rail.
    fn stepped(self, delta: f32, widest: f32) -> Self {
        if self.collapsed {
            return Self {
                collapsed: delta <= 0.0,
                ..self
            };
        }
        let shown = self.expanded_width(widest);
        let width = shown + delta;
        if width < MIN_WIDTH_PX && shown <= MIN_WIDTH_PX {
            return self.toggled();
        }
        self.dragged_to(width.max(MIN_WIDTH_PX), widest)
    }

    fn toggled(self) -> Self {
        Self {
            collapsed: !self.collapsed,
            ..self
        }
    }
}

/// A pointer drag of the column's inner edge.
pub(super) struct ColumnResize {
    start_x: f32,
    start_width: f32,
    before: ColumnLayout,
    pub(super) layout: ColumnLayout,
}

/// The row to scroll into view while a tab is dragged over `row`: the one
/// before or after it when the pointer is within half a row of that end of the
/// list, so a drag can reach tabs outside the viewport.
fn drag_reveal_row(y: f32, viewport: Range<f32>, row: usize, row_count: usize) -> Option<usize> {
    let edge = ROW_HEIGHT_PX / 2.0;
    if y < viewport.start + edge {
        row.checked_sub(1)
    } else if y > viewport.end - edge {
        Some(row + 1).filter(|next| *next < row_count)
    } else {
        None
    }
}

/// The active tab's place in the column as of the last frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColumnRowGeometry {
    row: usize,
    column_height: f32,
}

/// Whether any of `row` shows in a list scrolled down by `scroll_top`.
fn row_is_in_view(row: usize, scroll_top: f32, viewport_height: f32) -> bool {
    let top = row as f32 * ROW_HEIGHT_PX;
    top + ROW_HEIGHT_PX > scroll_top + 0.5 && top < scroll_top + viewport_height - 0.5
}

/// What a collapsed column shows of a title.
fn collapsed_title(title: &str) -> SharedString {
    title
        .trim_start_matches('#')
        .graphemes(true)
        .take(COLLAPSED_TITLE_CHARS)
        .collect::<String>()
        .into()
}

impl TabBarRenderer {
    /// The side column this frame, or `None` while the tabs sit along the top
    /// or are hidden. Valid after `prepare`.
    pub fn column(&self) -> Option<TabColumn> {
        self.column
    }

    pub(super) fn column_is_collapsed(&self) -> bool {
        self.column.is_some_and(|column| column.collapsed)
    }

    /// The axis the tabs run along.
    pub(super) fn tab_axis(&self) -> Axis {
        if self.column.is_some() {
            Axis::Vertical
        } else {
            Axis::Horizontal
        }
    }

    pub(super) fn resolve_column(
        &self,
        side: TabColumnSide,
        saved: ColumnLayout,
        window: &Window,
    ) -> TabColumn {
        let viewport = window.viewport_size();
        self.column_resize
            .as_ref()
            .map_or(saved, |resize| resize.layout)
            .resolve(
                side,
                viewport.width.into(),
                (f32::from(viewport.height) - backend::settings::titlebar_height_px()).max(0.0),
                self.tab_manager.rename_state.is_active,
            )
    }

    /// Scroll the active tab into view when it changes, and keep it there when
    /// it moves or the column is resized around it. A tab the user scrolled
    /// away from stays where it is.
    pub(super) fn reveal_active_row(
        &mut self,
        column: TabColumn,
        tabs: &[(usize, &TabState)],
        active_idx: usize,
    ) {
        let Some((row, (_, tab))) = tabs
            .iter()
            .enumerate()
            .find(|(_, (idx, _))| *idx == active_idx)
        else {
            return;
        };
        let active_changed = self.scroll_active_tab_id.as_deref() != Some(tab.id.as_str());
        let geometry = ColumnRowGeometry {
            row,
            column_height: column.height,
        };
        let previous = self.column_active_row.replace(geometry);
        // The handle still holds the last layout, moved by any wheel input
        // since, which is what the user was looking at.
        let was_visible = || {
            let state = self.column_scroll.0.borrow();
            let list = &state.base_handle;
            previous.is_some_and(|previous| {
                row_is_in_view(
                    previous.row,
                    -f32::from(list.offset().y),
                    list.bounds().size.height.into(),
                )
            })
        };
        if active_changed || (previous != Some(geometry) && was_visible()) {
            self.column_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
        if active_changed {
            self.scroll_active_tab_id = Some(tab.id.clone());
        }
    }

    /// Hold the row being renamed in view. The list builds only the rows that
    /// show, so scrolling this one out would drop its focused field and commit
    /// a half-typed title.
    pub(super) fn reveal_renamed_row(&self, tabs: &[(usize, &TabState)]) {
        let rename = &self.tab_manager.rename_state;
        if rename.is_active
            && let Some(row) = tabs.iter().position(|(_, tab)| tab.id == rename.tab_id)
        {
            self.column_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// The column as a child view, cached unless `prepare` reported it stale.
    pub fn column_element(entity: &Entity<Self>, column: TabColumn, stale: bool) -> AnyElement {
        Self::cached_view_element(
            entity,
            StyleRefinement::default()
                .w(px(column.width))
                .h(px(column.height))
                .flex_shrink_0(),
            stale,
        )
    }

    pub fn is_resizing_column(&self) -> bool {
        self.column_resize.is_some()
    }

    fn saved_column_layout() -> ColumnLayout {
        let (_, width, collapsed) = backend::settings::get_tab_bar_position();
        ColumnLayout { width, collapsed }
    }

    fn save_column_layout(layout: ColumnLayout) {
        backend::settings::set_tab_column_layout(layout.width, layout.collapsed);
    }

    /// Follow a drag of the column's edge. Returns whether the column changed.
    pub fn drag_column_edge_to(&mut self, x: f32) -> bool {
        let (Some(column), Some(resize)) = (self.column, self.column_resize.as_mut()) else {
            return false;
        };
        let moved = x - resize.start_x;
        if resize.layout == resize.before && moved.abs() <= RESIZE_SLOP_PX {
            return false;
        }
        let width = resize.start_width + column.side.width_delta(moved);
        let layout = resize.before.dragged_to(width, column.widest);
        if resize.layout == layout {
            return false;
        }
        resize.layout = layout;
        true
    }

    /// End a drag of the column's edge and remember where it was left. Returns
    /// whether a drag was running.
    pub fn finish_column_resize(&mut self) -> bool {
        let Some(resize) = self.column_resize.take() else {
            return false;
        };
        if resize.layout != resize.before {
            Self::save_column_layout(resize.layout);
        }
        true
    }

    fn step_column(&mut self, delta: f32, cx: &mut Context<Self>) {
        if let Some(column) = self.column {
            Self::save_column_layout(Self::saved_column_layout().stepped(delta, column.widest));
            cx.notify();
        }
    }

    fn step_action(
        delta: f32,
        cx: &mut Context<Self>,
    ) -> impl Fn(Option<&accesskit::ActionData>, &mut Window, &mut App) + 'static + use<> {
        let tab_bar = cx.entity();
        move |_, _window, cx| tab_bar.update(cx, |this, cx| this.step_column(delta, cx))
    }

    fn toggle_column(&mut self, cx: &mut Context<Self>) {
        self.column_resize = None;
        Self::save_column_layout(Self::saved_column_layout().toggled());
        clear_global_tooltip();
        cx.notify();
    }

    /// Keep a tab drag moving through a list longer than the column.
    pub(super) fn reveal_column_neighbour(
        &mut self,
        idx: usize,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.column.is_none() {
            return;
        }
        let Some(viewport) = self.tab_manager.scroll_viewport_bounds else {
            return;
        };
        let visible = self.app_state.read(cx).visible_tab_indices();
        let Some(row) = visible.iter().position(|visible| *visible == idx) else {
            return;
        };
        let Some(target) = drag_reveal_row(
            position.y.into(),
            viewport.top().into()..viewport.bottom().into(),
            row,
            visible.len(),
        ) else {
            return;
        };
        let already_visible = self.tab_bounds(visible[target]).is_some_and(|bounds| {
            bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom()
        });
        if !already_visible {
            self.column_scroll
                .scroll_to_item(target, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    pub(super) fn render_tab_column(
        &mut self,
        column: TabColumn,
        tabs: Arc<Vec<TabState>>,
        visible_indices: Vec<usize>,
        active_idx: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row_count = visible_indices.len();
        let entity = cx.entity();
        let rows = uniform_list(
            "tab-column-rows",
            row_count,
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let tab_theme = Self::effective_tab_theme();
                range
                    .map(|row| {
                        let idx = visible_indices[row];
                        let tab = &tabs[idx];
                        match this.tab_models.get(&tab.id) {
                            Some(model) => this.render_column_row(
                                TabItem {
                                    idx,
                                    tab,
                                    model,
                                    is_active: idx == active_idx,
                                    assigned_width_px: None,
                                },
                                column,
                                &tab_theme,
                                cx,
                            ),
                            None => div().h(px(ROW_HEIGHT_PX)),
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.column_scroll)
        .size_full();

        let surface = div()
            .id("tab-column")
            .relative()
            .w(px(column.width))
            .h(px(column.height))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(colors::bg_plate())
            .border_color(colors::border_subtle())
            .map(|surface| match column.side {
                TabColumnSide::Left => surface.border_r_1(),
                TabColumnSide::Right => surface.border_l_1(),
            });
        Self::with_tab_list_tracking(surface, accesskit::Orientation::Vertical, cx)
            .child(
                // As tall as its rows until the column is full, so the new-tab
                // button follows the last tab and then stays pinned.
                div()
                    .relative()
                    .w_full()
                    .h(px(row_count as f32 * ROW_HEIGHT_PX))
                    .min_h_0()
                    .flex_shrink_1()
                    .child(rows)
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                let bounds = bounds.intersect(&window.content_mask().bounds);
                                entity.update(cx, |renderer, _| {
                                    renderer.tab_manager.scroll_viewport_bounds = Some(bounds);
                                });
                            },
                            |_, _: (), _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(ROW_HEIGHT_PX))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(column.collapsed, |row| row.justify_center())
                    .child(self.render_add_tab_button(cx)),
            )
            .child(Self::render_column_footer(column, cx))
            .when(column.can_expand(), |surface| {
                surface.child(self.render_column_resize_handle(column, cx))
            })
            .into_any_element()
    }

    /// The empty rest of the column. It moves the window like the title bar
    /// does, and holds the collapse button in its bottom corner.
    fn render_column_footer(column: TabColumn, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (label, points_left) = if column.collapsed {
            ("Expand tab column", column.side == TabColumnSide::Right)
        } else {
            ("Collapse tab column", column.side == TabColumnSide::Left)
        };
        let icon = if points_left {
            "icons/chevron-left.svg"
        } else {
            "icons/chevron-right.svg"
        };
        div()
            .id("tab-column-drag-surface")
            .w_full()
            .flex_1()
            .min_h(px(ROW_HEIGHT_PX))
            .flex()
            .items_end()
            .map(|footer| match (column.collapsed, column.side) {
                (true, _) => footer.justify_center(),
                (false, TabColumnSide::Left) => footer.justify_end(),
                (false, TabColumnSide::Right) => footer.justify_start(),
            })
            .px(px(Spacing::SM))
            .pb(px(Spacing::XXS))
            .on_mouse_down(MouseButton::Left, |_event, window, _cx| {
                if crate::utils::handle_titlebar_click() {
                    window.zoom_window();
                }
            })
            .on_right_click(|event, window, _cx| {
                window.show_window_menu(event.position());
            })
            .on_mouse_move(|_event: &MouseMoveEvent, window, _cx| {
                if crate::utils::should_start_drag() {
                    window.start_window_move();
                }
            })
            .on_mouse_up(MouseButton::Left, |_event, _window, _cx| {
                crate::utils::cancel_pending_drag();
            })
            .on_mouse_up_out(MouseButton::Left, |_event, _window, _cx| {
                crate::utils::cancel_pending_drag();
            })
            .when(column.can_expand(), |footer| {
                footer.child(
                    div().id("tab-column-toggle").block_right_press().child(
                        Button::icon_only("tab-column-toggle-button", icon, label)
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .surface(colors::bg_plate())
                            .on_hover(text_tooltip_on_hover(
                                "tab-column-toggle".to_string(),
                                label.to_string(),
                            ))
                            .on_accessible_activate(cx.listener(|this, _event, _window, cx| {
                                this.toggle_column(cx);
                            })),
                    ),
                )
            })
    }

    /// The inner edge of the column: drag it, or use the arrow keys, to resize;
    /// a double click or Enter collapses and expands. The app tracks the drag
    /// itself, so it survives leaving this thin strip.
    fn render_column_resize_handle(
        &self,
        column: TabColumn,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id("tab-column-resize")
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(RESIZE_HANDLE_WIDTH_PX))
            .map(|handle| match column.side {
                TabColumnSide::Left => handle.right_0(),
                TabColumnSide::Right => handle.left_0(),
            })
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .when(self.is_resizing_column(), |handle| {
                handle.bg(colors::accent().opacity(0.5))
            })
            .hover(|style| style.bg(colors::accent().opacity(0.35)))
            .role(Role::Splitter)
            .aria_label("Resize tab column")
            .aria_description("Arrow keys resize. Enter collapses or expands the column.")
            .aria_orientation(accesskit::Orientation::Vertical)
            .aria_numeric_value(f64::from(column.width))
            .aria_min_numeric_value(f64::from(COLLAPSED_WIDTH_PX))
            .aria_max_numeric_value(f64::from(column.widest.max(COLLAPSED_WIDTH_PX)))
            .aria_numeric_value_step(f64::from(KEYBOARD_STEP_PX))
            .on_a11y_action(
                accesskit::Action::Increment,
                Self::step_action(KEYBOARD_STEP_PX, cx),
            )
            .on_a11y_action(
                accesskit::Action::Decrement,
                Self::step_action(-KEYBOARD_STEP_PX, cx),
            )
            .tab_index(0)
            .focus_visible(|style| style.shadow(focus_ring(colors::bg_plate())))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _window, cx| {
                let modifiers = event.keystroke.modifiers;
                if modifiers.control || modifiers.alt || modifiers.platform || modifiers.shift {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "left" => this.step_column(column.side.width_delta(-KEYBOARD_STEP_PX), cx),
                    "right" => this.step_column(column.side.width_delta(KEYBOARD_STEP_PX), cx),
                    "enter" => this.toggle_column(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    if event.click_count >= 2 {
                        this.toggle_column(cx);
                        return;
                    }
                    let before = Self::saved_column_layout();
                    this.column_resize = Some(ColumnResize {
                        start_x: event.position.x.into(),
                        start_width: column.width,
                        before,
                        layout: before,
                    });
                    clear_global_tooltip();
                    cx.notify();
                }),
            )
    }

    /// One row of the column, holding its tab.
    fn render_column_row(
        &self,
        item: TabItem<'_>,
        column: TabColumn,
        tab_theme: &backend::TabTheme,
        cx: &mut Context<Self>,
    ) -> Div {
        let style = TabThemeStyle::for_theme(tab_theme);
        let visuals = self.tab_visuals(&item, &style);
        let shell = self.tab_shell(&item, &style, &visuals, cx);
        let TabItem {
            idx,
            tab,
            model,
            is_active,
            ..
        } = item;
        let entity = cx.entity();
        let marker = visuals.drop_zone.and_then(column_drop_marker);

        let shell = style
            .apply_column_shape(shell, is_active, visuals.state_line_color, column.side)
            .w_full()
            .min_w_0();
        let shell = if column.collapsed {
            shell
                .px(px(0.0))
                .justify_center()
                .child(
                    div()
                        .text_size(px(FontSize::SM))
                        .text_color(visuals.text_color)
                        .whitespace_nowrap()
                        .child(collapsed_title(&model.title)),
                )
                .when(visuals.is_live, |tab| {
                    tab.child(
                        live_indicator(idx, style.minimal, model, entity.clone())
                            .absolute()
                            .top(px(4.0))
                            .right(px(3.0)),
                    )
                })
                .when(visuals.has_unread && !style.minimal, |tab| {
                    tab.child(
                        unread_dot(visuals.unread_dot_color)
                            .absolute()
                            .bottom(px(4.0))
                            .right(px(3.0)),
                    )
                })
        } else {
            shell
                .px(px(Spacing::SM))
                .gap(px(Spacing::XS_PLUS))
                .child(
                    div()
                        .w(px(LIVE_SLOT_WIDTH_PX))
                        .flex_shrink_0()
                        .flex()
                        .justify_center()
                        .when(visuals.is_live, |slot| {
                            slot.child(live_indicator(idx, style.minimal, model, entity.clone()))
                        }),
                )
                .when(tab.is_locked && !visuals.is_renaming, |tab| {
                    tab.child(render_tab_lock_glyph(visuals.text_color))
                })
                .child(if visuals.is_renaming {
                    self.render_rename_field(idx, cx)
                } else {
                    div()
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_size(px(TAB_TITLE_FONT_SIZE_PX))
                        .text_color(visuals.text_color)
                        .child(model.title.clone())
                        .child(title_clip_probe(
                            idx,
                            model.shaped_title_width,
                            entity.clone(),
                        ))
                        .into_any_element()
                })
                .when(visuals.has_unread && !style.minimal, |tab| {
                    tab.child(unread_dot(visuals.unread_dot_color).flex_shrink_0())
                })
                .child(Self::render_close_slot(
                    idx,
                    &tab.id,
                    visuals.show_close_button,
                    style.minimal,
                    cx,
                ))
        };

        div()
            .relative()
            .w_full()
            .h(px(ROW_HEIGHT_PX))
            .flex()
            .items_center()
            // Rounded tabs float inside the column; flat ones fill it.
            .when(style.is_rounded(), |row| row.px(px(Spacing::XS)))
            .child(shell.child(hit_area_probe(idx, entity)))
            .children(marker)
    }
}

/// The insertion bar on the edge of the row a dragged tab will land on. A swap
/// is shown by the target's border instead.
fn column_drop_marker(zone: TabDropZone) -> Option<Div> {
    let marker = div()
        .absolute()
        .left(px(Spacing::XS))
        .right(px(Spacing::XS))
        .h(px(3.0))
        .rounded(Radii::xs())
        .bg(colors::accent());
    match zone {
        TabDropZone::InsertBefore => Some(marker.top_0()),
        TabDropZone::InsertAfter => Some(marker.bottom_0()),
        TabDropZone::SwapWith => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const SAVED: ColumnLayout = ColumnLayout {
        width: 200.0,
        collapsed: false,
    };

    fn resolve(layout: ColumnLayout, window_width: f32, renaming: bool) -> TabColumn {
        layout.resolve(TabColumnSide::Left, window_width, 600.0, renaming)
    }

    #[test]
    fn column_leaves_the_splits_their_minimum_width() {
        assert_eq!(resolve(SAVED, 1280.0, false).width, 200.0);
        let squeezed = resolve(SAVED, 380.0, false);
        assert_eq!(squeezed.width, 160.0);
        assert!(!squeezed.collapsed);
        // No room for the narrowest expanded column.
        let narrow = resolve(SAVED, 300.0, false);
        assert_eq!(narrow.width, COLLAPSED_WIDTH_PX);
        assert!(narrow.collapsed);
        // A saved width outside the limits is brought back inside them.
        for (saved, shown) in [(4.0, MIN_WIDTH_PX), (9000.0, MAX_WIDTH_PX)] {
            let layout = ColumnLayout {
                width: saved,
                ..SAVED
            };
            assert_eq!(resolve(layout, 1280.0, false).width, shown);
        }
    }

    #[test]
    fn renaming_holds_a_collapsed_column_open() {
        let collapsed = SAVED.toggled();
        assert_eq!(resolve(collapsed, 1280.0, false).width, COLLAPSED_WIDTH_PX);
        assert_eq!(resolve(collapsed, 1280.0, true).width, 200.0);
        assert_eq!(resolve(collapsed, 300.0, true).width, MIN_WIDTH_PX);
    }

    #[test]
    fn dragging_the_edge_in_collapses_and_keeps_the_expanded_width() {
        assert_eq!(SAVED.dragged_to(260.0, 400.0).width, 260.0);
        assert_eq!(SAVED.dragged_to(900.0, 300.0).width, 300.0);
        assert_eq!(SAVED.dragged_to(100.0, 400.0).width, MIN_WIDTH_PX);
        let collapsed = SAVED.dragged_to(COLLAPSE_BELOW_PX - 1.0, 400.0);
        assert_eq!(collapsed, SAVED.toggled());
        assert_eq!(collapsed.toggled(), SAVED);
        // The window was made too narrow during the drag.
        assert_eq!(SAVED.dragged_to(20.0, 80.0), SAVED);
        // The edge the user drags is the one facing the splits.
        assert_eq!(TabColumnSide::Left.width_delta(12.0), 12.0);
        assert_eq!(TabColumnSide::Right.width_delta(12.0), -12.0);
    }

    #[test]
    fn keyboard_steps_reach_every_state() {
        let mut layout = SAVED;
        for _ in 0..5 {
            layout = layout.stepped(-KEYBOARD_STEP_PX, 400.0);
        }
        assert_eq!(layout.width, MIN_WIDTH_PX);
        assert!(!layout.collapsed);
        layout = layout.stepped(-KEYBOARD_STEP_PX, 400.0);
        assert!(layout.collapsed);
        assert!(layout.stepped(-KEYBOARD_STEP_PX, 400.0).collapsed);
        layout = layout.stepped(KEYBOARD_STEP_PX, 400.0);
        assert!(!layout.collapsed);
        assert_eq!(layout.width, MIN_WIDTH_PX);
        assert_eq!(SAVED.stepped(KEYBOARD_STEP_PX, 205.0).width, 205.0);
    }

    #[test]
    fn a_squeezed_column_keeps_its_saved_width_until_it_visibly_changes() {
        let wide = ColumnLayout {
            width: 300.0,
            ..SAVED
        };
        let widest = 160.0;
        assert_eq!(wide.stepped(KEYBOARD_STEP_PX, widest), wide);
        assert_eq!(wide.dragged_to(widest, widest), wide);
        assert_eq!(wide.dragged_to(170.0, widest), wide);
        // Opening the collapsed column to all the room there is.
        assert_eq!(wide.toggled().dragged_to(200.0, widest), wide);
        // A narrower width is the user's choice.
        assert_eq!(wide.stepped(-KEYBOARD_STEP_PX, widest).width, 144.0);
        assert_eq!(wide.dragged_to(150.0, widest).width, 150.0);
        // Squeezed to the minimum, the next step in still collapses.
        assert_eq!(
            wide.stepped(-KEYBOARD_STEP_PX, MIN_WIDTH_PX),
            wide.toggled()
        );
    }

    #[test]
    fn a_tab_drag_reveals_the_rows_past_either_end() {
        let viewport = 100.0..300.0;
        let reveal = |y: f32, row: usize| drag_reveal_row(y, viewport.clone(), row, 20);
        assert_eq!(reveal(105.0, 4), Some(3));
        assert_eq!(reveal(105.0, 0), None);
        assert_eq!(reveal(200.0, 7), None);
        assert_eq!(reveal(295.0, 10), Some(11));
        assert_eq!(reveal(295.0, 19), None);
    }

    #[test]
    fn a_row_counts_as_in_view_while_any_of_it_shows() {
        let viewport = ROW_HEIGHT_PX * 4.5;
        let in_view = |row: usize, rows_scrolled: f32| {
            row_is_in_view(row, rows_scrolled * ROW_HEIGHT_PX, viewport)
        };
        assert!(in_view(0, 0.0));
        assert!(in_view(4, 0.0));
        assert!(!in_view(5, 0.0));
        assert!(in_view(2, 2.5));
        assert!(!in_view(2, 3.0));
        assert!(in_view(7, 3.0));
        assert!(!in_view(8, 3.5));
        // Nothing has been laid out yet.
        assert!(!row_is_in_view(0, 0.0, 0.0));
    }

    #[test]
    fn collapsed_titles_keep_whole_characters() {
        assert_eq!(collapsed_title("#forsen").as_ref(), "fo");
        assert_eq!(collapsed_title("x").as_ref(), "x");
        assert_eq!(collapsed_title("e\u{301}a!").as_ref(), "e\u{301}a");
        assert_eq!(collapsed_title("").as_ref(), "");
    }
}
