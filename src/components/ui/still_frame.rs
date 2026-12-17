//! Static first frames for emotes that a display rule shows still.
//!
//! GPUI's `img(url)` decodes and plays every frame of a GIF or WebP, so element
//! surfaces outside the chat canvas (thread viewer, user card, tooltips) cannot
//! use it for a still emote. This source shows only the first frame Echo's
//! loader decoded into its static layer, which is what the canvas paints.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::{App, EntityId, ImageCacheError, ImageSource, SharedString, Window};

use crate::cache::loader::{self as image_cache, PreloadSource};

/// First re-check delay for a view showing a missing still frame; later
/// re-checks back off exponentially up to [`STILL_FRAME_POLL_MAX`].
const STILL_FRAME_POLL: Duration = Duration::from_millis(150);
const STILL_FRAME_POLL_MAX: Duration = Duration::from_millis(2_400);
/// Stop re-rendering a view for a frame that has not landed after this long.
/// The loader keeps retrying on its own backoff; the element shows its
/// fallback until something else re-renders the view.
const STILL_FRAME_GIVE_UP: Duration = Duration::from_secs(20);
/// Entries older than this are dropped whenever an entry is added or a frame
/// lands, so views that went away while their frame was missing never
/// accumulate. A view that gets its frame drops its own entry at once.
const STILL_FRAME_ENTRY_TTL: Duration = Duration::from_secs(60);

struct Recheck {
    first_seen: Instant,
    attempts: u32,
    pending: bool,
}

/// At most one pending re-check per view and URL, so a view showing several
/// missing frames, or rendering again before its re-check fires, never stacks
/// timers.
static RECHECKS: LazyLock<Mutex<HashMap<(EntityId, SharedString), Recheck>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Whether [`RECHECKS`] holds any entry, so the per-paint cache-hit path only
/// takes the lock while some frame is still being waited for.
static ANY_RECHECKS: AtomicBool = AtomicBool::new(false);

enum RecheckStep {
    /// A re-render is already scheduled for this view and URL.
    Wait,
    /// Schedule a re-render after this delay.
    Schedule(Duration),
    /// The frame has been missing for [`STILL_FRAME_GIVE_UP`]: show the
    /// fallback. The entry is dropped so a later render starts a fresh window.
    GiveUp,
}

fn plan_recheck<K: Eq + Hash + Clone>(
    rechecks: &mut HashMap<K, Recheck>,
    key: &K,
    now: Instant,
) -> RecheckStep {
    if !rechecks.contains_key(key) {
        drop_expired_rechecks(rechecks, now);
    }
    let entry = rechecks.entry(key.clone()).or_insert(Recheck {
        first_seen: now,
        attempts: 0,
        pending: false,
    });
    if now.duration_since(entry.first_seen) >= STILL_FRAME_GIVE_UP {
        rechecks.remove(key);
        return RecheckStep::GiveUp;
    }
    if entry.pending {
        return RecheckStep::Wait;
    }
    entry.pending = true;
    let delay = STILL_FRAME_POLL
        .saturating_mul(1 << entry.attempts.min(4))
        .min(STILL_FRAME_POLL_MAX);
    entry.attempts = entry.attempts.saturating_add(1);
    RecheckStep::Schedule(delay)
}

/// Drop waits older than [`STILL_FRAME_ENTRY_TTL`], left by views that went
/// away before their frame landed.
fn drop_expired_rechecks<K>(rechecks: &mut HashMap<K, Recheck>, now: Instant) {
    rechecks.retain(|_, entry| now.duration_since(entry.first_seen) < STILL_FRAME_ENTRY_TTL);
}

fn lock_rechecks() -> MutexGuard<'static, HashMap<(EntityId, SharedString), Recheck>> {
    RECHECKS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// An image source showing only the static first frame of `url`.
///
/// While the frame is not resident it queues a poster (first-frame) decode and
/// re-renders the current view with backoff until the frame lands, for at most
/// [`STILL_FRAME_GIVE_UP`]; it never starts an animated decode. A failed load
/// that will not retry, or one still missing after the give-up window, shows
/// the element's fallback.
pub fn still_frame_source(url: SharedString, source: PreloadSource) -> ImageSource {
    ImageSource::Custom(Arc::new(move |window: &mut Window, cx: &mut App| {
        if let Some(image) = image_cache::get_cached_render_image(url.as_ref()) {
            // Forget this view's wait, so a later eviction and reload starts a
            // fresh give-up window instead of inheriting this one's age.
            if ANY_RECHECKS.load(Ordering::Relaxed) {
                let mut rechecks = lock_rechecks();
                rechecks.remove(&(window.current_view(), url.clone()));
                drop_expired_rechecks(&mut rechecks, Instant::now());
                ANY_RECHECKS.store(!rechecks.is_empty(), Ordering::Relaxed);
            }
            return Some(Ok(image));
        }
        if matches!(
            image_cache::get_state(url.as_ref()),
            image_cache::ImageLoadState::Failed
        ) && !image_cache::should_retry(url.as_ref())
        {
            return Some(Err(ImageCacheError::Asset(
                "still frame unavailable".into(),
            )));
        }
        image_cache::trigger_animated_poster_preload_media_single(url.as_ref(), None, source);

        let key = (window.current_view(), url.clone());
        let step = {
            let mut rechecks = lock_rechecks();
            let step = plan_recheck(&mut rechecks, &key, Instant::now());
            ANY_RECHECKS.store(!rechecks.is_empty(), Ordering::Relaxed);
            step
        };
        match step {
            RecheckStep::Wait => {}
            RecheckStep::Schedule(delay) => {
                window
                    .spawn(cx, async move |cx| {
                        cx.background_executor().timer(delay).await;
                        if let Some(entry) = lock_rechecks().get_mut(&key) {
                            entry.pending = false;
                        }
                        cx.update(|_, cx| cx.notify(key.0)).ok();
                    })
                    .detach();
            }
            RecheckStep::GiveUp => {
                return Some(Err(ImageCacheError::Asset(
                    "still frame not loaded yet".into(),
                )));
            }
        }
        None
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn landed_frame_starts_a_fresh_give_up_window() {
        let start = Instant::now();
        let later = start + STILL_FRAME_GIVE_UP + Duration::from_secs(1);

        let mut kept = HashMap::new();
        assert!(matches!(
            plan_recheck(&mut kept, &1u64, start),
            RecheckStep::Schedule(delay) if delay == STILL_FRAME_POLL
        ));
        assert!(matches!(
            plan_recheck(&mut kept, &1u64, start),
            RecheckStep::Wait
        ));
        // An entry left behind past the window gives up at once.
        assert!(matches!(
            plan_recheck(&mut kept, &1u64, later),
            RecheckStep::GiveUp
        ));
        assert!(kept.is_empty());

        // Dropping the entry when the frame lands lets a later reload poll
        // again from the first delay.
        let mut cleared = HashMap::new();
        plan_recheck(&mut cleared, &1u64, start);
        cleared.remove(&1u64);
        assert!(matches!(
            plan_recheck(&mut cleared, &1u64, later),
            RecheckStep::Schedule(delay) if delay == STILL_FRAME_POLL
        ));
    }

    #[test]
    fn expired_waits_of_gone_views_are_dropped() {
        let start = Instant::now();
        let mut rechecks = HashMap::new();
        plan_recheck(&mut rechecks, &1u64, start);
        plan_recheck(&mut rechecks, &2u64, start + Duration::from_secs(1));
        drop_expired_rechecks(&mut rechecks, start + STILL_FRAME_ENTRY_TTL);
        assert!(!rechecks.contains_key(&1u64));
        assert!(rechecks.contains_key(&2u64));
    }
}
