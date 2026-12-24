//! Holds emote playback while Echo is out of focus, for users who asked for it.
//!
//! The test covers the whole app: moving to Echo's own settings, picker or
//! user-card window keeps chat animating. The stream overlay is watched
//! without being focused, so while it is open nothing is held; there is one
//! playback clock for the whole app, so the splits animate too. Held
//! animations stay on the frame they show, new messages included, and run on
//! from it afterwards.

use std::time::Duration;

use gpui::App;

use crate::cache::frame_layer;

/// Moving between two Echo windows deactivates the first before it activates
/// the second, so a loss of focus counts only once it has lasted this long.
const FOCUS_LOSS_SETTLE: Duration = Duration::from_millis(150);

fn holds_playback(
    only_when_focused: bool,
    echo_window_is_active: bool,
    overlay_is_open: bool,
) -> bool {
    only_when_focused && !echo_window_is_active && !overlay_is_open
}

/// Reads only state whose every change calls `sync`. A native dialog of Echo's
/// process counts as unfocused: leaving it for another app is not reported, so
/// a wait for that would never end.
fn wants_hold() -> bool {
    holds_playback(
        crate::backend::settings::get_animate_only_when_focused(),
        crate::utils::any_echo_window_is_active(),
        crate::components::streamer_overlay::overlay_is_open(),
    )
}

/// Bring playback in line with Echo's focus. Called when a window's
/// activation, a window's lifetime, the stream overlay or the setting changed.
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
    fn playback_is_held_only_while_nobody_watches_echo() {
        assert!(holds_playback(true, false, false));
        assert!(!holds_playback(true, true, false));
        assert!(!holds_playback(true, false, true), "the overlay is open");
        assert!(!holds_playback(false, false, false));
        assert!(!holds_playback(false, true, false));
    }
}
