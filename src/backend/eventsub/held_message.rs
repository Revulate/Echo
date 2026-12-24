//! What moderators decided about the user's own messages that AutoMod held.
//!
//! The topic is requested for a channel only once a message was held there:
//! few chatters ever have one held, and every open channel would otherwise
//! carry one more subscription.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::backend::lock_utils::MutexExt;

pub(super) const USER_MESSAGE_UPDATE: &str = "channel.chat.user_message_update";

/// How long to expect a decision, and so to request the topic again on a new
/// EventSub session. Twitch does not say when a held message expires.
const REVIEW_WAIT: Duration = Duration::from_secs(10 * 60);

/// Held messages without a decision, per lowercase channel login.
static WAITING: LazyLock<Mutex<HashMap<String, HeldMessages>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct HeldMessages {
    count: usize,
    until: Instant,
}

/// AutoMod held a message the user sent to `channel`: ask Twitch to report what
/// moderators decide. A decision made before the subscription exists is missed.
/// Moderators see held messages, their own included, through their own topics.
pub(crate) fn watch_held_message(channel: &str) {
    if crate::backend::irc::can_moderate_channel(channel) {
        return;
    }
    note_held(channel, Instant::now());
    super::refresh_channel_authorization(channel);
}

fn note_held(channel: &str, now: Instant) {
    let mut waiting = WAITING.lock_or_recover();
    let held = waiting
        .entry(channel.to_lowercase())
        .or_insert(HeldMessages {
            count: 0,
            until: now,
        });
    held.count += 1;
    held.until = now + REVIEW_WAIT;
}

/// Whether a message held in `channel` still awaits a decision.
pub(super) fn is_waiting(channel: &str) -> bool {
    is_waiting_at(channel, Instant::now())
}

fn is_waiting_at(channel: &str, now: Instant) -> bool {
    let mut waiting = WAITING.lock_or_recover();
    waiting.retain(|_, held| held.until > now);
    waiting.contains_key(&channel.to_lowercase())
}

fn note_decided(channel: &str) {
    let mut waiting = WAITING.lock_or_recover();
    if let Some(held) = waiting.get_mut(channel) {
        held.count -= 1;
        if held.count == 0 {
            waiting.remove(channel);
        }
    }
}

pub(super) fn forget_channel(channel: &str) {
    WAITING.lock_or_recover().remove(channel);
}

pub(super) fn forget_all() {
    WAITING.lock_or_recover().clear();
}

#[derive(Debug, Deserialize)]
struct UserMessageUpdate {
    #[serde(default)]
    broadcaster_user_login: String,
    #[serde(default)]
    status: String,
}

/// The channel and the row for a decision. `None` when the message was neither
/// approved nor denied.
fn decision(event: &serde_json::Value) -> Result<Option<(String, &'static str)>, String> {
    let update: UserMessageUpdate = serde_json::from_value(event.clone())
        .map_err(|e| format!("Failed to parse held message update: {e}"))?;
    let text = match update.status.to_ascii_lowercase().as_str() {
        "approved" => "Moderators approved your held message.",
        "denied" => "Moderators denied your held message.",
        _ => return Ok(None),
    };
    Ok(Some((update.broadcaster_user_login.to_lowercase(), text)))
}

/// Report a decision in chat and take back the composer's hold notice.
pub(super) fn handle_update(event: &serde_json::Value) -> Result<(), String> {
    let Some((channel, text)) = decision(event)? else {
        return Ok(());
    };
    if !super::subscription_is_desired(&channel, None) {
        return Ok(());
    }
    note_decided(&channel);
    crate::backend::irc::add_system_message(
        &channel,
        text,
        crate::backend::models::SystemMessageType::Info,
    );
    crate::backend::ui_actions::push_pending_held_message_decision(channel);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn update(status: &str) -> serde_json::Value {
        serde_json::json!({
            "broadcaster_user_id": "1",
            "broadcaster_user_login": "host",
            "broadcaster_user_name": "Host",
            "user_id": "2",
            "user_login": "me",
            "user_name": "Me",
            "status": status,
            "message_id": "held-1",
            "message": { "text": "some words", "fragments": [] },
        })
    }

    #[test]
    fn only_approved_and_denied_messages_are_reported() {
        let text = |status: &str| decision(&update(status)).unwrap().map(|(_, text)| text);
        assert_eq!(
            text("approved"),
            Some("Moderators approved your held message.")
        );
        assert_eq!(text("denied"), Some("Moderators denied your held message."));
        assert_eq!(text("invalid"), None);
        assert_eq!(decision(&update("denied")).unwrap().unwrap().0, "host");
    }

    #[test]
    fn a_channel_waits_until_each_message_is_decided_or_expires() {
        let channel = "held_message_wait";
        let now = Instant::now();
        assert!(!is_waiting_at(channel, now));

        note_held("Held_Message_Wait", now);
        note_held(channel, now);
        note_decided(channel);
        assert!(is_waiting_at(channel, now));
        note_decided(channel);
        assert!(!is_waiting_at(channel, now));
        note_decided(channel);

        note_held(channel, now);
        assert!(is_waiting_at(
            channel,
            now + REVIEW_WAIT - Duration::from_secs(1)
        ));
        assert!(!is_waiting_at(channel, now + REVIEW_WAIT));

        note_held(channel, now);
        forget_channel(channel);
        assert!(!is_waiting_at(channel, now));
    }
}
