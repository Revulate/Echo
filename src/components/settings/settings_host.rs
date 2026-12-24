//! The view behind both settings hosts.
//!
//! The in-window modal and the native popout are one type with different
//! chrome. Every settings section and widget is generic over the view that
//! hosts it, so a second host type would compile all of them a second time.

use super::settings_navigation::SettingsSectionId;
use super::settings_popout::SettingsPopoutShell;
use super::settings_surface::{SettingsOpenRequest, SettingsSurface, SettingsSurfaceHost};
use gpui::*;

/// Retained state of one settings host, modal or popout.
pub struct SettingsHost {
    /// Whether the modal is on screen. Always true for a popout, which is
    /// dropped with its window.
    pub is_open: bool,
    /// Mirror of the modal surface's current page.
    ///
    /// The no-send interaction harness navigates by writing this field directly,
    /// so it is a real field rather than an accessor: writes are reconciled into
    /// the surface at the next mutation or render, and surface-driven navigation
    /// is mirrored back out.
    pub selected_section: SettingsSectionId,
    /// Last value both sides agreed on, which is what makes an external write
    /// distinguishable from surface-driven navigation.
    pub(super) mirrored_section: SettingsSectionId,
    pub(super) surface: SettingsSurface,
    /// Window state of the native popout; `None` for the modal.
    pub(super) popout: Option<SettingsPopoutShell>,
    /// Keeps an open host synchronized with palette changes made elsewhere.
    /// The retained modal can be closed without being dropped, so the shared
    /// watcher deliberately checks `is_open` before requesting a redraw.
    pub(super) _appearance_changes_task: Task<()>,
}

impl SettingsSurfaceHost for SettingsHost {
    fn surface(&self) -> &SettingsSurface {
        &self.surface
    }

    fn surface_mut(&mut self) -> &mut SettingsSurface {
        &mut self.surface
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.popout.is_some() {
            self.surface.persist_current_location();
            window.remove_window();
        } else {
            self.close();
            self.surface.restore_focus(window, cx);
            cx.notify();
        }
    }

    fn request_popout(
        &mut self,
        request: SettingsOpenRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.popout.is_some() {
            return;
        }
        self.close();
        crate::components::settings::request_settings_popout(request);
        self.surface.restore_focus(window, cx);
        cx.notify();
    }
}

impl Drop for SettingsHost {
    fn drop(&mut self) {
        if self.popout.is_some() {
            self.surface.persist_current_location();
            super::settings_popout::reset_settings_popout_state();
        }
    }
}

impl Render for SettingsHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.popout.is_some() {
            self.render_popout(window, cx)
        } else {
            self.render_modal(window, cx)
        }
    }
}
