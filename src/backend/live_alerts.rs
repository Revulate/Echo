//! Go-live alerts for channels the user listed, open in Echo or not.
//!
//! EventSub reports open channels only, and its session has too small a budget
//! to watch others. So while the list has entries and an account is signed in,
//! one Helix `/streams` request per 100 listed channels runs every
//! [`POLL_INTERVAL`]; with an empty list nothing runs. EventSub's go-live
//! events for listed channels go through the same tracker, so whichever
//! source is first raises the only alert.

use super::lock_utils::MutexExt;
use super::sounds::SOUND_STORE;
use super::twitch_api::{PolledStreamState, poll_stream_states_helix};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(60);
/// How soon to look again for an account while none is signed in.
const SIGN_IN_CHECK_INTERVAL: Duration = Duration::from_secs(15);
/// Polls in a row that must miss a live stream before it counts as ended.
const POLLS_UNTIL_OFFLINE: u8 = 2;

#[derive(Default)]
struct ChannelState {
    live: bool,
    /// The last stream seen, kept after it ends: Helix can go on reporting it.
    stream_id: Option<String>,
    missed_polls: u8,
}

/// Last known state per login, deciding which reports are a stream starting.
#[derive(Default)]
struct LiveTracker {
    channels: HashMap<String, ChannelState>,
}

impl LiveTracker {
    /// Whether this report is the start of a stream. A channel's first poll
    /// only records its state, so channels already live do not alert.
    fn polled_live(&mut self, login: &str, stream_id: Option<&str>) -> bool {
        let known = self.channels.contains_key(login);
        self.went_live(login, stream_id) && known
    }

    fn went_live(&mut self, login: &str, stream_id: Option<&str>) -> bool {
        let state = self.channels.entry(login.to_string()).or_default();
        let same_stream = stream_id.is_some() && state.stream_id.as_deref() == stream_id;
        if same_stream && !state.live {
            // Still listed after it ended. Counting it as live would swallow
            // the alert for the stream that comes next.
            return false;
        }
        let started = !state.live;
        state.live = true;
        state.missed_polls = 0;
        if let Some(stream_id) = stream_id
            && !same_stream
        {
            state.stream_id = Some(stream_id.to_string());
        }
        started
    }

    fn polled_offline(&mut self, login: &str) {
        let state = self.channels.entry(login.to_string()).or_default();
        state.missed_polls = state.missed_polls.saturating_add(1);
        if state.missed_polls >= POLLS_UNTIL_OFFLINE {
            state.live = false;
        }
    }

    fn went_offline(&mut self, login: &str) {
        self.channels.entry(login.to_string()).or_default().live = false;
    }
}

static TRACKER: LazyLock<Mutex<LiveTracker>> = LazyLock::new(Mutex::default);
static POLLING: AtomicBool = AtomicBool::new(false);

/// Start the poll when channels are listed and it is not running. It stops by
/// itself once the list is empty.
pub fn ensure_polling() {
    if crate::bench::ui_fixture::is_enabled()
        || super::settings::get_live_alert_channels().is_empty()
        || POLLING.swap(true, Ordering::AcqRel)
    {
        return;
    }
    crate::backend::bridge::RUNTIME.spawn(async {
        loop {
            let channels = super::settings::get_live_alert_channels();
            if channels.is_empty() {
                forget_states();
                POLLING.store(false, Ordering::Release);
                // A channel listed since the read above found this running.
                ensure_polling();
                return;
            }
            tokio::time::sleep(poll(&channels).await).await;
        }
    });
}

/// After a sleep the next poll only records which channels are live.
pub fn note_system_wake() {
    forget_states();
}

fn forget_states() {
    TRACKER.lock_or_recover().channels.clear();
}

fn signed_in() -> bool {
    !crate::backend::irc::is_anonymous_mode() && crate::backend::bridge::is_authenticated()
}

/// Poll the listed channels once and return how long to wait for the next.
async fn poll(channels: &[String]) -> Duration {
    let states = if signed_in() {
        poll_stream_states_helix(channels, |_| false).await
    } else {
        None
    };
    let states = match states {
        Some(Ok(states)) => states,
        Some(Err(error)) => {
            crate::log_net!(debug, "Live alert poll failed: {error}");
            return POLL_INTERVAL;
        }
        None => {
            forget_states();
            return SIGN_IN_CHECK_INTERVAL;
        }
    };
    let mut started = Vec::new();
    {
        let mut tracker = TRACKER.lock_or_recover();
        tracker
            .channels
            .retain(|login, _| states.contains_key(login));
        for (login, state) in states {
            match state {
                PolledStreamState::Live(stream) => {
                    if tracker.polled_live(&login, stream.stream_id.as_deref()) {
                        started.push((login, stream.title));
                    }
                }
                PolledStreamState::Offline(_) => tracker.polled_offline(&login),
            }
        }
    }
    for (login, title) in started {
        // Taken off the list while the request ran.
        if super::settings::is_live_alert_channel(&login) {
            raise(&login, Some(&title));
        }
    }
    POLL_INTERVAL
}

/// Feed an EventSub live change to the tracker, alerting if it is news.
/// Returns whether the channel is listed: its sound and notification then
/// come from here, not from the event.
pub fn note_eventsub_change(login: &str, live: bool, stream_id: Option<&str>) -> bool {
    let login = login.to_ascii_lowercase();
    if !super::settings::is_live_alert_channel(&login) {
        return false;
    }
    let started = {
        let mut tracker = TRACKER.lock_or_recover();
        if live {
            tracker.went_live(&login, stream_id)
        } else {
            tracker.went_offline(&login);
            false
        }
    };
    if started {
        raise(&login, None);
    }
    true
}

/// Whether a channel going live may make a sound while it is the one followed
/// in a `/watching` split.
pub fn watching_allows_live_sound(channel: &str) -> bool {
    super::settings::get_watching_tab_live_sound()
        || !super::browser_watching::current_channel()
            .is_some_and(|watched| watched.eq_ignore_ascii_case(channel))
}

fn raise(login: &str, title: Option<&str>) {
    crate::log_net!(info, "Live alert: #{login}");
    if super::streamer_mode::should_suppress_notifications() {
        return;
    }
    let choices = super::settings::get_live_alert_choices();
    if choices.sound && watching_allows_live_sound(login) {
        SOUND_STORE.play_live_alert_sound(login);
    }
    if SOUND_STORE.is_channel_desktop_muted(login) {
        return;
    }
    if choices.flash {
        super::notifications::flash_taskbar_for_attention();
    }
    if choices.notify {
        super::push_ui_action(super::UiAction::ShowLiveAlertToast {
            channel: login.to_string(),
            title: title
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .map(str::to_string),
        });
        super::notifications::notify_live_alert(login, title);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn only_a_change_to_live_alerts() {
        let mut tracker = LiveTracker::default();
        assert!(!tracker.polled_live("already_live", Some("1")));
        assert!(!tracker.polled_live("already_live", Some("1")));

        tracker.polled_offline("starts");
        assert!(tracker.polled_live("starts", Some("2")));
        assert!(!tracker.polled_live("starts", Some("2")));
    }

    #[test]
    fn one_missed_poll_is_not_the_end_of_a_stream() {
        let mut tracker = LiveTracker::default();
        tracker.polled_offline("flaky");
        assert!(tracker.polled_live("flaky", Some("1")));
        tracker.polled_offline("flaky");
        assert!(!tracker.polled_live("flaky", Some("2")));

        tracker.polled_offline("flaky");
        tracker.polled_offline("flaky");
        assert!(tracker.polled_live("flaky", Some("3")));
    }

    #[test]
    fn eventsub_and_the_poll_alert_once_between_them() {
        let mut tracker = LiveTracker::default();
        // EventSub is ahead of Helix, which still reports the channel offline.
        assert!(tracker.went_live("both", Some("1")));
        tracker.polled_offline("both");
        tracker.polled_offline("both");
        assert!(!tracker.polled_live("both", Some("1")));

        // The stream ends, and Helix goes on listing it for a while.
        tracker.went_offline("both");
        assert!(!tracker.polled_live("both", Some("1")));
        assert!(tracker.went_live("both", Some("2")));
        assert!(!tracker.polled_live("both", Some("2")));

        // The same with the poll first to see the next stream.
        tracker.went_offline("both");
        assert!(!tracker.polled_live("both", Some("2")));
        assert!(tracker.polled_live("both", Some("3")));
        assert!(!tracker.went_live("both", Some("3")));
    }
}
