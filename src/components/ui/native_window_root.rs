//! Shared root for every Echo-owned native GPUI window.
//!
//! `img()` resolves generic URI assets through a tree-scoped image-cache
//! provider. Keeping that provider here makes the cache policy a property of
//! creating an Echo native window, rather than a convention each popout must
//! remember to reproduce in its own render tree. The root also reports the
//! window's activation, so Echo knows whether any of its windows is in front.

use std::time::Duration;

use gpui::{
    AnyView, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Result, Styled as _, Subscription, Window, WindowHandle, WindowId,
    WindowOptions, div,
};

/// Opens an Echo-owned native window with the shared URI image cache installed
/// at its outermost view boundary.
///
/// All application `open_window` calls must use this helper. The returned root
/// entity deliberately contains the feature-specific view, so callers keep
/// their existing native-window lifecycle behavior while URI-backed GPUI
/// images share Echo's bounded cache policy.
///
/// Every window gets Echo's unfocused frame gate in place of GPUI's 30 fps
/// default, so chat and emotes in a popout keep their cadence without focus.
pub fn open_native_window<V: 'static + Render>(
    cx: &mut App,
    mut options: WindowOptions,
    build_root_view: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> Result<WindowHandle<NativeWindowRoot>> {
    options.inactive_frame_interval = inactive_frame_interval();
    cx.open_window_sync(options, |window, cx| {
        window.set_patch_present_damage(
            crate::components::chat::canvas_renderer::painter::patch_present_damage_enabled(),
        );
        window.set_frame_demand_gating(frame_demand_gating_enabled());
        let view = build_root_view(window, cx);
        cx.new(|cx| NativeWindowRoot::new(view, window, cx))
    })
}

/// Unfocused-window frame interval forced by `ECHO_INACTIVE_THROTTLE=1`: 30 fps.
const FORCED_INACTIVE_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);

/// GPUI's frame gate for an unfocused window. `ECHO_INACTIVE_THROTTLE` forces
/// 30 fps when on, disables the gate when off, and otherwise leaves the
/// scheduler's default.
fn inactive_frame_interval() -> Option<Duration> {
    match echo_core::env::tristate("ECHO_INACTIVE_THROTTLE") {
        echo_core::env::Tristate::On => Some(FORCED_INACTIVE_FRAME_INTERVAL),
        echo_core::env::Tristate::Off => None,
        echo_core::env::Tristate::Default => Some(Duration::from_millis(
            crate::managers::dynamic_tick_scheduler::inactive_frame_gate_interval_ms(),
        )),
    }
}

/// Whether the platform asks a window for a frame only while it has frame
/// demand (`Window::set_frame_demand_gating`). On by default; on Windows,
/// `ECHO_FRAME_DEMAND_GATING=0` restores a frame request on every vsync for
/// every window. Other platforms ignore it. Read once.
fn frame_demand_gating_enabled() -> bool {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| echo_core::env::flag_or("ECHO_FRAME_DEMAND_GATING", true));
    *ENABLED
}

/// A cache-owning native-window root that renders an arbitrary Echo view.
pub struct NativeWindowRoot {
    view: AnyView,
    _activation: Subscription,
    _release: Subscription,
}

impl NativeWindowRoot {
    fn new(view: impl Into<AnyView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_id = window.window_handle().window_id();
        report_window_activation(window_id, window.is_window_active(), cx);
        let activation = cx.observe_window_activation(window, move |_, window, cx| {
            report_window_activation(window_id, window.is_window_active(), cx);
        });
        // A window closed while active never reports its deactivation.
        let release = cx.on_release(move |_, cx| report_window_activation(window_id, false, cx));
        Self {
            view: view.into(),
            _activation: activation,
            _release: release,
        }
    }
}

fn report_window_activation(window_id: WindowId, active: bool, cx: &mut App) {
    crate::utils::record_window_activation(window_id, active);
    crate::managers::animation_focus::sync(cx);
}

impl Render for NativeWindowRoot {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Every window starts its frame as a secondary one, so a popout never
        // inherits the main window's translucent theme fills from the frame
        // drawn before it. The main window's view renders after this root and
        // switches the role back.
        crate::theme::colors::begin_secondary_window_frame();
        let root = div()
            .image_cache(crate::cache::uri_layer::provider(cx))
            .id("echo-native-window-root")
            .relative()
            .size_full();
        // Popouts take their text family from here. On Linux GPUI's
        // `.SystemUIFont` names IBM Plex Sans, which Echo does not bundle.
        #[cfg(target_os = "linux")]
        let root = root.font_family(echo_chat_render::text_run_intern::ui_font_family());
        root.child(self.view.clone())
    }
}
