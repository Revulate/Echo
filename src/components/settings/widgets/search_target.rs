//! Search-match marking, per-setting scroll anchors and the setting target element.

use super::SettingsMetrics;
use crate::components::settings::settings_navigation::SettingDescriptor;
use crate::components::settings::settings_results::target_scroll_offset;
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

thread_local! {
    /// Labels of the settings the active search matched on the page being
    /// built. Rows with one of these labels mark it like a find-in-page hit.
    static SEARCH_MATCH_LABELS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
}

/// Set the labels the settings page currently being built should mark.
pub(crate) fn set_search_match_labels(labels: Vec<&'static str>) {
    SEARCH_MATCH_LABELS.with(|current| *current.borrow_mut() = labels);
}

pub(super) fn mark_search_match(label_text: Div, label: &str) -> Div {
    let matched = SEARCH_MATCH_LABELS.with(|labels| labels.borrow().contains(&label));
    label_text.when(matched, |text| {
        text.self_start()
            .px(px(Spacing::XS))
            .mx(px(-Spacing::XS))
            .rounded(Radii::sm())
            .bg(colors::bg_hover())
    })
}

struct SettingTargetContext {
    scroll: ScrollHandle,
    matched: Vec<&'static str>,
    selected: Option<&'static str>,
    anchors: HashMap<&'static str, SettingRowAnchor>,
}

#[derive(Clone)]
pub(crate) struct SettingRowAnchor {
    scroll: ScrollHandle,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
}

impl SettingRowAnchor {
    pub(crate) fn scroll_to(&self, window: &mut Window) -> bool {
        let Some(bounds) = self.bounds.get() else {
            return false;
        };
        let offset = self.scroll.offset();
        let viewport = self.scroll.bounds();
        let Some(y) = target_scroll_offset(
            viewport.top().into(),
            viewport.size.height.into(),
            bounds.top().into(),
            bounds.size.height.into(),
            offset.y.into(),
            self.scroll.max_offset().y.into(),
            SettingsMetrics::ROW_MIN_HEIGHT,
        ) else {
            return false;
        };
        self.scroll.set_offset(point(offset.x, px(y)));
        window.refresh();
        true
    }
}

thread_local! {
    static SETTING_TARGET_CONTEXT: RefCell<Option<SettingTargetContext>> = const { RefCell::new(None) };
}

/// Render-local capture restored even if a section renderer unwinds.
pub(crate) struct SettingTargetCapture(Option<SettingTargetContext>);

impl SettingTargetCapture {
    pub(crate) fn new(
        scroll: ScrollHandle,
        matched: Vec<&'static str>,
        selected: Option<&'static str>,
    ) -> Self {
        Self(SETTING_TARGET_CONTEXT.with(|current| {
            current.replace(Some(SettingTargetContext {
                scroll,
                matched,
                selected,
                anchors: HashMap::new(),
            }))
        }))
    }

    pub(crate) fn anchor(&self, id: &str) -> Option<SettingRowAnchor> {
        SETTING_TARGET_CONTEXT.with(|current| {
            current
                .borrow()
                .as_ref()
                .and_then(|context| context.anchors.get(id).cloned())
        })
    }
}

impl Drop for SettingTargetCapture {
    fn drop(&mut self) {
        SETTING_TARGET_CONTEXT.with(|current| *current.borrow_mut() = self.0.take());
    }
}

/// Exact row identity without an extra layout container around the control.
pub fn setting_target<C: IntoElement>(setting: SettingDescriptor, body: C) -> SettingTargetElement {
    let (anchor, matched, selected) = SETTING_TARGET_CONTEXT.with(|current| {
        let mut current = current.borrow_mut();
        let Some(context) = current.as_mut() else {
            return (None, false, false);
        };
        let anchor = SettingRowAnchor {
            scroll: context.scroll.clone(),
            bounds: Rc::new(Cell::new(None)),
        };
        debug_assert!(
            !context.anchors.contains_key(setting.id),
            "duplicate setting row {}",
            setting.id
        );
        context
            .anchors
            .entry(setting.id)
            .or_insert_with(|| anchor.clone());
        (
            Some(anchor),
            context.matched.contains(&setting.id),
            context.selected == Some(setting.id),
        )
    });
    SettingTargetElement {
        setting,
        body: body.into_any_element(),
        anchor,
        matched,
        selected,
    }
}

pub struct SettingTargetElement {
    setting: SettingDescriptor,
    body: AnyElement,
    anchor: Option<SettingRowAnchor>,
    matched: bool,
    selected: bool,
}

impl Element for SettingTargetElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.setting.id.into())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        (self.body.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(anchor) = &self.anchor {
            anchor.bounds.set(Some(Bounds::new(
                bounds.origin - window.element_offset(),
                bounds.size,
            )));
        }
        self.body.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.body.paint(window, cx);
        if self.matched {
            let width = if self.selected { px(3.0) } else { px(1.0) };
            let height = bounds.size.height.min(px(SettingsMetrics::ROW_MIN_HEIGHT));
            let color = if self.selected {
                colors::text_secondary()
            } else {
                colors::settings_group_rule(colors::bg_surface())
            };
            // Rows carry no horizontal padding (the group holds the inset), so
            // the marker sits centred in that gutter instead of over the label.
            let origin = point(
                bounds.left() - px(Spacing::MD / 2.0) - width / 2.0,
                bounds.top(),
            );
            window.paint_quad(fill(Bounds::new(origin, size(width, height)), color));
        }
    }
}
