//! Holds emote playback while Echo is out of focus, for users who asked for it.
//!
//! The test covers the whole app: moving to Echo's own settings, picker or
//! user-card window keeps chat animating. Held animations stay on the frame
//! they show, new messages included, and run on from it afterwards.

use std::time::Duration;

use gpui::App;

use crate::cache::frame_layer;

/// Moving between two Echo windows deactivates the first before it activates
/// the second, so a loss of focus counts only once it has lasted this long.
const FOCUS_LOSS_SETTLE: Duration = Duration::from_millis(150);

/// The streamer overlay is watched without ever being focused, so an open one
/// keeps playback running.
fn holds_playback(only_when_focused: bool, echo_is_focused: bool, overlay_is_open: bool) -> bool {
    only_when_focused && !echo_is_focused && !overlay_is_open
}

fn wants_hold() -> bool {
    holds_playback(
        crate::backend::settings::get_animate_only_when_focused(),
        crate::utils::echo_is_focused(),
        crate::components::streamer_overlay::is_overlay_open(),
    )
}

/// Bring playback in line with Echo's focus. Called when a window's
/// activation, a window's lifetime or the setting changed.
pub fn sync(cx: &mut App) {
    if !wants_hold() {
        apply(cx);
    } else if !frame_layer::animation_playback_held() {
        cx.spawn(async move |cx| {
            cx.background_executor().timer(FOCUS_LOSS_SETTLE).await;
            cx.update(apply);
        })
        .detach();
    }
}

fn apply(cx: &mut App) {
    let hold = wants_hold();
    if frame_layer::set_animation_playback_held(hold) && !hold {
        // The wake loops ended while playback was held; a render starts them.
        crate::backend::metrics::record_ui_notify_source("animation_focus.resumed");
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn playback_is_held_only_out_of_focus_without_an_overlay() {
        assert!(holds_playback(true, false, false));
        assert!(!holds_playback(false, false, false));
        assert!(!holds_playback(true, true, false));
        assert!(!holds_playback(true, false, true));
    }
}
