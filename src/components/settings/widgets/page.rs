//! Per-page retained controls, focus reveal scrolling and the shared backend defaults.

use super::disclosure::SettingsDisclosureState;
use super::select::SettingsSelectState;
use crate::components::settings::settings_results::target_scroll_offset;
use crate::theme::tokens::Spacing;
use gpui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

/// Backend defaults shared by rows and reset handlers without repeated allocations.
pub fn settings_defaults() -> &'static crate::backend::settings::AppSettings {
    static DEFAULTS: LazyLock<crate::backend::settings::AppSettings> =
        LazyLock::new(crate::backend::settings::AppSettings::default);
    &DEFAULTS
}

/// Retained controls for one page in the current settings session.
#[derive(Default)]
pub struct SettingsPageUi {
    pub stacked: bool,
    pub searching: bool,
    pub selected_setting: Option<&'static str>,
    pub matched_settings: Vec<&'static str>,
    pub(crate) last_control_focus: Rc<RefCell<Option<WeakFocusHandle>>>,
    pub(crate) disclosures: HashMap<SharedString, SettingsDisclosureState>,
    selects: HashMap<SharedString, SettingsSelectState>,
}

/// Reveal a newly focused control using the exact-target minimal-scroll rule.
pub(crate) fn settings_focus_scroll(
    body: impl IntoElement,
    scroll: ScrollHandle,
    last_focus: Rc<RefCell<Option<WeakFocusHandle>>>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    if last_focus
        .borrow()
        .as_ref()
        .and_then(WeakFocusHandle::upgrade)
        != window.focused(cx)
    {
        *last_focus.borrow_mut() = None;
    }
    crate::components::ui::accessibility::focus_reveal_scope(
        body,
        Rc::new(move |focus, bounds, window, _cx| {
            if last_focus
                .borrow()
                .as_ref()
                .and_then(WeakFocusHandle::upgrade)
                .as_ref()
                == Some(focus)
            {
                // Already revealed: consume a repeated AT request too.
                crate::components::ui::accessibility::take_accessible_focus(focus);
                return;
            }
            *last_focus.borrow_mut() = Some(focus.downgrade());
            if !crate::components::ui::accessibility::should_reveal_focus(focus, window) {
                return;
            }
            crate::components::ui::accessibility::take_accessible_focus(focus);
            let offset = scroll.offset();
            let viewport = scroll.bounds();
            if let Some(y) = target_scroll_offset(
                viewport.top().into(),
                viewport.size.height.into(),
                (bounds.top() - offset.y).into(),
                bounds.size.height.into(),
                offset.y.into(),
                scroll.max_offset().y.into(),
                Spacing::XS,
            ) {
                scroll.set_offset(point(offset.x, px(y)));
                window.on_next_frame(|window, _| window.refresh());
            }
        }),
    )
}

impl SettingsPageUi {
    pub(crate) fn close_selects(&self, window: &mut Window, cx: &mut App) {
        for state in self.selects.values() {
            if state.is_open() {
                state.close(window, cx);
            }
        }
    }
    pub fn disclosure(
        &mut self,
        id: impl Into<SharedString>,
        cx: &mut App,
    ) -> SettingsDisclosureState {
        self.disclosures
            .entry(id.into())
            .or_insert_with(|| SettingsDisclosureState::new(cx))
            .clone()
    }

    pub fn select(&mut self, id: impl Into<SharedString>, cx: &mut App) -> SettingsSelectState {
        self.selects
            .entry(id.into())
            .or_insert_with(|| SettingsSelectState::new(cx))
            .clone()
    }
}
