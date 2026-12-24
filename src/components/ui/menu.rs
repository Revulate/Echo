//! Chrome menus: the shared panel and row look, and their keyboard contract.
//!
//! [`MenuNav`] holds the highlighted row, shared between the rows (pointer
//! hover) and the key handler (arrows, Home/End, Tab). [`MenuKeyboard`] gives
//! a focused panel that key handling, [`MenuHost`] bundles what a menu owner
//! passes to the component that renders its panel, and [`menu_panel`],
//! [`menu_item`], [`menu_divider`] and [`menu_header`] build the visuals.
//! [`menu_content_height`] sizes a panel from its rows and [`menu_rows`]
//! scrolls them when the window is too short for the whole panel.

use crate::components::ui::{FocusNext, FocusPrev, PressToClick};
use crate::icons::MenuMetrics;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Activation callback of one keyboard-reachable menu row.
pub type MenuAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// Keyboard highlight shared by a menu's rows and its key handler.
///
/// Clones share one cell, so the row that the pointer last crossed and the row
/// the arrow keys moved to are always the same row.
#[derive(Clone, Default)]
pub struct MenuNav {
    highlighted: Rc<Cell<Option<usize>>>,
    /// The view whose render builds the menu rows. A highlight change
    /// notifies it; without one it refreshes the whole window.
    owner: Rc<Cell<Option<EntityId>>>,
    /// Scroll position of the rows when the panel is shorter than they are.
    scroll: ScrollHandle,
    /// Row layout and fitted height of the panel [`MenuNav::menu_rows`] last
    /// built, so keyboard moves can scroll the highlighted row into view.
    layout: Rc<RefCell<(Vec<MenuRow>, f32)>>,
    /// The menu, among those sharing this nav, that opened last. The others
    /// close themselves when they see another menu claimed it.
    claimed_by: Rc<Cell<Option<&'static str>>>,
}

impl MenuNav {
    /// Record the view that renders this menu, so highlight changes repaint
    /// that view instead of the whole window.
    pub fn set_owner(&self, owner: EntityId) {
        self.owner.set(Some(owner));
    }

    fn repaint(&self, window: &mut Window, cx: &mut App) {
        match self.owner.get() {
            Some(owner) => cx.notify(owner),
            None => window.refresh(),
        }
    }

    pub fn highlighted(&self) -> Option<usize> {
        self.highlighted.get()
    }

    pub fn is_highlighted(&self, index: usize) -> bool {
        self.highlighted.get() == Some(index)
    }

    pub fn reset(&self) {
        self.highlighted.set(None);
        self.scroll.set_offset(Point::default());
    }

    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Record that `menu` is the menu open on this nav now.
    pub fn claim(&self, menu: &'static str) {
        self.claimed_by.set(Some(menu));
    }

    /// Whether a menu other than `menu` opened on this nav since `menu` did.
    pub fn claimed_by_other(&self, menu: &'static str) -> bool {
        self.claimed_by.get().is_some_and(|owner| owner != menu)
    }

    /// [`menu_rows`] scrolled by this nav. `layout` lists every row in order
    /// (each [`MenuRow::Item`] is the next keyboard position) and sizes the
    /// panel, and is kept so keyboard moves scroll the highlight into view.
    pub fn menu_rows(
        &self,
        id: impl Into<ElementId>,
        layout: Vec<MenuRow>,
        height: f32,
        rows: impl IntoIterator<Item = impl IntoElement>,
    ) -> AnyElement {
        let content_height = menu_content_height(layout.iter().copied());
        *self.layout.borrow_mut() = (layout, height);
        menu_rows(id, &self.scroll, content_height, height, rows)
    }

    fn reveal_highlighted(&self) {
        let Some(index) = self.highlighted.get() else {
            return;
        };
        let layout = self.layout.borrow();
        let (rows, height) = &*layout;
        let Some(child) = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| **row == MenuRow::Item)
            .nth(index)
            .map(|(child, _)| child)
        else {
            return;
        };
        scroll_menu_row_into_view(&self.scroll, rows, child, *height);
    }

    /// Returns true when the highlight moved.
    pub fn highlight(&self, index: usize) -> bool {
        self.highlighted.replace(Some(index)) != Some(index)
    }

    fn step(&self, delta: isize, len: usize) {
        if len == 0 {
            self.highlighted.set(None);
            return;
        }
        let next = match (self.highlighted.get().filter(|index| *index < len), delta) {
            (None, delta) if delta < 0 => len - 1,
            (None, _) => 0,
            (Some(0), delta) if delta < 0 => len - 1,
            (Some(index), delta) if delta < 0 => index - 1,
            (Some(index), _) => (index + 1) % len,
        };
        self.highlighted.set(Some(next));
    }
}

/// What a menu owner hands the component that renders its panel: the focus
/// the panel tracks, the shared highlight, and how Escape closes it.
#[derive(Clone)]
pub struct MenuHost {
    pub focus: FocusHandle,
    pub nav: MenuNav,
    pub on_close: MenuAction,
}

impl MenuHost {
    pub fn close_handler(&self) -> impl Fn(&mut Window, &mut App) + 'static {
        let on_close = self.on_close.clone();
        move |window, cx| on_close(window, cx)
    }
}

/// Keys a menu reacts to. Modified presses are not menu keys, so application
/// shortcuts keep working while a menu is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKey {
    Close,
    Previous,
    Next,
    First,
    Last,
    Activate,
}

pub fn menu_key(event: &KeyDownEvent) -> Option<MenuKey> {
    let modifiers = event.keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.platform || modifiers.function {
        return None;
    }
    match event.keystroke.key.as_str() {
        "escape" => Some(MenuKey::Close),
        "up" => Some(MenuKey::Previous),
        "down" => Some(MenuKey::Next),
        "home" => Some(MenuKey::First),
        "end" => Some(MenuKey::Last),
        "enter" | "space" => Some(MenuKey::Activate),
        _ => None,
    }
}

impl MenuNav {
    /// Apply a menu key. Returns the action to run for `Activate`.
    pub fn apply(&self, key: MenuKey, actions: &[MenuAction]) -> Option<MenuAction> {
        match key {
            MenuKey::Previous => self.step(-1, actions.len()),
            MenuKey::Next => self.step(1, actions.len()),
            MenuKey::First if !actions.is_empty() => self.highlighted.set(Some(0)),
            MenuKey::Last if !actions.is_empty() => self.highlighted.set(Some(actions.len() - 1)),
            MenuKey::Activate => {
                return self
                    .highlighted
                    .get()
                    .and_then(|index| actions.get(index))
                    .cloned();
            }
            _ => {}
        }
        None
    }
}

/// Panel shared by every chrome menu: elevated surface, `Radii::md`, large
/// shadow and the [`MenuMetrics`] vertical inset.
pub fn menu_panel() -> Div {
    div()
        .bg(colors::bg_elevated())
        .rounded(Radii::md())
        .border_1()
        .border_color(colors::border())
        .shadow_lg()
        .py(px(MenuMetrics::PANEL_PADDING / 2.0))
        .overflow_hidden()
}

/// Kind of one row of a menu panel, for [`menu_content_height`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Item,
    Divider,
    Header,
}

impl MenuRow {
    pub fn height(self) -> f32 {
        match self {
            Self::Item => MenuMetrics::ITEM_HEIGHT,
            Self::Divider => MenuMetrics::DIVIDER_HEIGHT,
            Self::Header => MenuMetrics::HEADER_HEIGHT,
        }
    }
}

/// Vertical space [`menu_panel`] adds around its rows: padding and border.
const MENU_PANEL_CHROME: f32 = MenuMetrics::PANEL_PADDING + MenuMetrics::PANEL_BORDER * 2.0;

/// Painted height of a [`menu_panel`] holding `rows`, border included. Hand it
/// to `fit_overlay_to_viewport` uncapped, so a panel is only shorter than its
/// rows when the window is.
pub fn menu_content_height(rows: impl IntoIterator<Item = MenuRow>) -> f32 {
    MENU_PANEL_CHROME + rows.into_iter().map(MenuRow::height).sum::<f32>()
}

/// The rows of a [`menu_panel`] fitted to `height` whose rows need
/// `content_height` (both measured like [`menu_content_height`]). When the
/// window cut the panel short, the rows scroll with `scroll` and a thumb on
/// the right edge shows that they do and how far.
pub fn menu_rows(
    id: impl Into<ElementId>,
    scroll: &ScrollHandle,
    content_height: f32,
    height: f32,
    rows: impl IntoIterator<Item = impl IntoElement>,
) -> AnyElement {
    if content_height <= height + 0.5 {
        // Nothing scrolls, so an offset left from a shorter window is stale.
        if scroll.offset() != Point::default() {
            scroll.set_offset(Point::default());
        }
        return div().w_full().children(rows).into_any_element();
    }
    let viewport = (height - MENU_PANEL_CHROME).max(0.0);
    let content = content_height - MENU_PANEL_CHROME;
    let max_scroll = content - viewport;
    let scrolled = (-f32::from(scroll.offset().y)).clamp(0.0, max_scroll);
    let thumb = (viewport * viewport / content)
        .max(MenuMetrics::ITEM_HEIGHT / 2.0)
        .min(viewport);
    div()
        .relative()
        .w_full()
        .h(px(viewport))
        .child(
            div()
                .id(id)
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .children(rows),
        )
        .child(
            div()
                .absolute()
                .top(px(scrolled / max_scroll * (viewport - thumb)))
                .right(px(Spacing::XXS))
                .w(px(MenuMetrics::SCROLL_THUMB_WIDTH))
                .h(px(thumb))
                .rounded(Radii::full())
                .bg(colors::text_muted().opacity(0.5)),
        )
        .into_any_element()
}

/// Distance scrolled down that keeps row `child` of `layout` fully visible in
/// a panel fitted to `height`, moving as little as possible from `scrolled`.
/// Zero when the rows fit.
pub fn reveal_menu_row(layout: &[MenuRow], child: usize, height: f32, scrolled: f32) -> f32 {
    let viewport = (height - MENU_PANEL_CHROME).max(0.0);
    let content: f32 = layout.iter().map(|row| row.height()).sum();
    if content <= viewport + 0.5 {
        return 0.0;
    }
    let scrolled = scrolled.clamp(0.0, content - viewport);
    let Some(row) = layout.get(child) else {
        return scrolled;
    };
    let top: f32 = layout[..child].iter().map(|row| row.height()).sum();
    let bottom = top + row.height();
    if top < scrolled {
        top
    } else if bottom > scrolled + viewport {
        bottom - viewport
    } else {
        scrolled
    }
}

/// Apply [`reveal_menu_row`] to the rows `scroll` moves.
pub fn scroll_menu_row_into_view(
    scroll: &ScrollHandle,
    layout: &[MenuRow],
    child: usize,
    height: f32,
) {
    let scrolled = -f32::from(scroll.offset().y);
    let next = reveal_menu_row(layout, child, height, scrolled);
    if (next - scrolled).abs() > 0.01 {
        scroll.set_offset(point(px(0.0), px(-next)));
    }
}

/// Checkmark of a toggled or current menu row.
pub fn menu_check_icon() -> Svg {
    svg()
        .path("icons/check.svg")
        .size(px(MenuMetrics::ICON_SIZE))
        .flex_shrink_0()
        .text_color(colors::signal_green())
}

/// Height for a menu that opens downward from `anchor_y`, given the height
/// `fitted` to the window. When the space below the anchor holds a useful
/// menu, the menu is limited to it and scrolls in place under its trigger
/// instead of being pushed up over it; when it does not, the fitted height is
/// kept and the menu moves up as far as it must.
pub fn menu_height_below(fitted: f32, anchor_y: f32, viewport_height: f32, margin: f32) -> f32 {
    let below = viewport_height - anchor_y - margin;
    let useful = menu_content_height([MenuRow::Item; 6]).min(fitted);
    if below >= useful {
        fitted.min(below)
    } else {
        fitted
    }
}

/// One actionable menu row at keyboard position `index`: fixed row height,
/// the shared highlight (which the pointer moves too, so the pointer and the
/// arrow keys never light two rows), completed-click and assistive
/// activation.
pub fn menu_item(
    id: impl Into<ElementId>,
    index: usize,
    nav: &MenuNav,
    action: MenuAction,
) -> Stateful<Div> {
    let hover_nav = nav.clone();
    let accessible = action.clone();
    let highlighted = nav.is_highlighted(index);
    div()
        .id(id)
        .role(Role::MenuItem)
        .when(highlighted, |row| row.aria_active_descendant())
        .on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
            accessible(window, cx)
        })
        .w_full()
        .min_h(px(MenuMetrics::ITEM_HEIGHT))
        .px(px(MenuMetrics::ITEM_PADDING_X))
        .flex()
        .items_center()
        .gap(px(MenuMetrics::ITEM_GAP))
        .cursor_pointer()
        .when(highlighted, |row| row.bg(colors::bg_hover()))
        .on_mouse_move(move |_, window, cx| {
            if hover_nav.highlight(index) {
                hover_nav.repaint(window, cx);
            }
        })
        .on_press_click(move |_, window, cx| action(window, cx))
}

pub fn menu_divider() -> Div {
    div()
        .w_full()
        .h(px(MenuMetrics::PANEL_BORDER))
        .my(px((MenuMetrics::DIVIDER_HEIGHT
            - MenuMetrics::PANEL_BORDER)
            / 2.0))
        .bg(colors::border_subtle())
}

pub fn menu_header() -> Div {
    div()
        .w_full()
        .h(px(MenuMetrics::HEADER_HEIGHT))
        .px(px(MenuMetrics::ITEM_PADDING_X))
        .flex()
        .items_center()
        .text_size(px(MenuMetrics::SECONDARY_TEXT))
        .text_color(colors::text_muted())
}

/// Keyboard contract for an open menu panel that holds `focus`: Up/Down,
/// Home/End move the highlight across `actions` (Tab and Shift+Tab step like
/// Down and Up, as in Qt menus, instead of moving focus out), Enter/Space run
/// the highlighted row, Escape calls `on_close`. Other unmodified keys stop
/// here so typing does not leak into the view behind the menu.
/// Settings is an explicit exception: its shell captures both EchoRoot Tab
/// actions (modal) and raw Tab keys (native popout) before this handler, closes
/// menus without selecting an option, then traverses to the next/previous
/// control. Other chrome menus retain highlight stepping with Tab.
pub trait MenuKeyboard: InteractiveElement + Sized {
    fn menu_keyboard(
        self,
        focus: &FocusHandle,
        nav: &MenuNav,
        actions: Vec<MenuAction>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let nav = nav.clone();
        let action_count = actions.len();
        let next_nav = nav.clone();
        let prev_nav = nav.clone();
        self.track_focus(focus)
            .on_action(move |_: &FocusNext, window, cx| {
                next_nav.step(1, action_count);
                next_nav.reveal_highlighted();
                next_nav.repaint(window, cx);
            })
            .on_action(move |_: &FocusPrev, window, cx| {
                prev_nav.step(-1, action_count);
                prev_nav.reveal_highlighted();
                prev_nav.repaint(window, cx);
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                let Some(key) = menu_key(event) else {
                    let modifiers = event.keystroke.modifiers;
                    if !(modifiers.control || modifiers.alt || modifiers.platform) {
                        cx.stop_propagation();
                    }
                    return;
                };
                cx.stop_propagation();
                match key {
                    MenuKey::Close => {
                        on_close(window, cx);
                        window.refresh();
                    }
                    MenuKey::Activate if event.is_held => {}
                    MenuKey::Activate => {
                        if let Some(action) = nav.apply(key, &actions) {
                            action(window, cx);
                        }
                        window.refresh();
                    }
                    MenuKey::Previous | MenuKey::Next | MenuKey::First | MenuKey::Last => {
                        nav.apply(key, &actions);
                        nav.reveal_highlighted();
                        nav.repaint(window, cx);
                    }
                }
            })
    }
}

impl<E: InteractiveElement> MenuKeyboard for E {}

#[cfg(test)]
mod tests {
    use super::{
        MenuKey, MenuNav, MenuRow, menu_content_height, menu_height_below, reveal_menu_row,
    };
    use core::prelude::v1::test;
    use gpui::EntityId;

    #[test]
    fn clones_share_the_highlight_and_the_owner() {
        let nav = MenuNav::default();
        let rows = nav.clone();
        assert_eq!(rows.owner.get(), None);

        nav.set_owner(EntityId::from(7));
        assert!(rows.highlight(2));
        assert_eq!(rows.owner.get(), Some(EntityId::from(7)));
        assert_eq!(nav.highlighted(), Some(2));
        assert!(!nav.highlight(2));
    }

    #[test]
    fn navigation_keys_move_the_highlight_and_wrap() {
        let nav = MenuNav::default();
        assert!(nav.apply(MenuKey::Previous, &[]).is_none());
        assert_eq!(nav.highlighted(), None);

        let action: super::MenuAction = std::rc::Rc::new(|_, _| {});
        let actions = vec![action.clone(), action.clone(), action];
        nav.apply(MenuKey::Previous, &actions);
        assert_eq!(nav.highlighted(), Some(2));
        nav.apply(MenuKey::Next, &actions);
        assert_eq!(nav.highlighted(), Some(0));
        nav.apply(MenuKey::Last, &actions);
        assert_eq!(nav.highlighted(), Some(2));
        nav.apply(MenuKey::First, &actions);
        assert_eq!(nav.highlighted(), Some(0));
        assert!(nav.apply(MenuKey::Activate, &actions).is_some());
    }

    #[test]
    fn content_height_counts_rows_padding_and_border() {
        assert_eq!(menu_content_height(std::iter::empty()), 8.0);
        assert_eq!(menu_content_height([MenuRow::Item; 16]), 456.0);
        assert_eq!(
            menu_content_height([
                MenuRow::Header,
                MenuRow::Item,
                MenuRow::Divider,
                MenuRow::Item,
            ]),
            8.0 + 32.0 + 28.0 + 7.0 + 28.0
        );
    }

    #[test]
    fn keyboard_reveal_scrolls_as_little_as_possible() {
        // Header, 10 items, a divider, 2 items: rows 0..14, 32 + 12 * 28 + 7
        // = 375 px of rows in a panel whose 8 px of chrome leaves 150 px.
        let mut layout = vec![MenuRow::Header];
        layout.extend([MenuRow::Item; 10]);
        layout.push(MenuRow::Divider);
        layout.extend([MenuRow::Item; 2]);
        let height = 158.0;

        assert_eq!(reveal_menu_row(&layout, 1, height, 0.0), 0.0);
        // Item 5 spans 144..172: scroll just enough to show its bottom.
        assert_eq!(reveal_menu_row(&layout, 5, height, 0.0), 22.0);
        // Already visible: no movement.
        assert_eq!(reveal_menu_row(&layout, 5, height, 30.0), 30.0);
        // Above the viewport: align its top.
        assert_eq!(reveal_menu_row(&layout, 1, height, 100.0), 32.0);
        // The last row (after the divider) ends at the content bottom.
        assert_eq!(reveal_menu_row(&layout, 13, height, 0.0), 375.0 - 150.0);
        // Rows that fit never scroll.
        assert_eq!(reveal_menu_row(&layout, 13, 1000.0, 40.0), 0.0);
    }

    #[test]
    fn anchored_menus_scroll_under_their_trigger_unless_too_low() {
        let six_rows = menu_content_height([MenuRow::Item; 6]);
        assert_eq!(menu_height_below(500.0, 100.0, 600.0, 8.0), 492.0);
        assert_eq!(menu_height_below(300.0, 100.0, 600.0, 8.0), 300.0);
        assert_eq!(menu_height_below(500.0, 400.0, 600.0, 8.0), 192.0);
        assert!(192.0 >= six_rows);
        assert_eq!(menu_height_below(500.0, 500.0, 600.0, 8.0), 500.0);
        assert_eq!(menu_height_below(80.0, 500.0, 600.0, 8.0), 80.0);
    }
}
