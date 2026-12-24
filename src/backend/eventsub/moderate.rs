//! Decoding `channel.moderate`, the one topic that reports every moderation
//! action in a channel together with the moderator who took it.

use serde::Deserialize;

use crate::backend::components::event_notification::{TwitchEvent, TwitchEventType};
use crate::backend::irc::{ModerationKind, ModerationReport};

pub(super) const CHANNEL_MODERATE: &str = "channel.moderate";

/// Twitch accepts the subscription only from a token with one scope of each
/// group.
const SCOPE_GROUPS: &[&[&str]] = &[
    &[
        "moderator:read:blocked_terms",
        "moderator:manage:blocked_terms",
    ],
    &[
        "moderator:read:chat_settings",
        "moderator:manage:chat_settings",
    ],
    &[
        "moderator:read:unban_requests",
        "moderator:manage:unban_requests",
    ],
    &[
        "moderator:read:banned_users",
        "moderator:manage:banned_users",
    ],
    &[
        "moderator:read:chat_messages",
        "moderator:manage:chat_messages",
    ],
    &["moderator:read:warnings", "moderator:manage:warnings"],
    &["moderator:read:moderators"],
    &["moderator:read:vips"],
];

/// Topics whose events `channel.moderate` reports as well. Subscribing to
/// both would show each of those actions twice.
const COVERED_TOPICS: &[&str] = &[
    "channel.ban",
    "channel.unban",
    "channel.vip.add",
    "channel.vip.remove",
    "channel.moderator.add",
    "channel.moderator.remove",
    "channel.warning.send",
];

pub(super) fn is_authorized(has_any_scope: impl Fn(&[&str]) -> bool) -> bool {
    SCOPE_GROUPS.iter().all(|group| has_any_scope(group))
}

pub(super) fn covers(sub_type: &str) -> bool {
    COVERED_TOPICS.contains(&sub_type)
}

/// How a `channel.moderate` notification is surfaced.
#[derive(Debug)]
pub(super) enum ModerateNotification {
    /// Handled like the narrower topic that reports the same action.
    Event(TwitchEvent),
    /// An action IRC announces too, so the two share a row.
    Report(ModerationReport),
}

#[derive(Debug, Deserialize)]
struct ModerateHeader {
    #[serde(default)]
    broadcaster_user_login: String,
    #[serde(default)]
    source_broadcaster_user_login: Option<String>,
    #[serde(default)]
    moderator_user_login: String,
    #[serde(default)]
    moderator_user_name: String,
    action: String,
}

/// The object named after the action. Each action fills in some of the fields.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ActionDetail {
    user_id: String,
    user_login: String,
    user_name: String,
    reason: Option<String>,
    expires_at: String,
    message_id: String,
    message_body: String,
    chat_rules_cited: Option<Vec<String>>,
}

/// Decodes a `channel.moderate` event sent at `sent_at`. `None` for an action
/// Echo does not show.
pub(super) fn parse(
    event: &serde_json::Value,
    sent_at: &str,
) -> Result<Option<ModerateNotification>, String> {
    let header: ModerateHeader = serde_json::from_value(event.clone())
        .map_err(|e| format!("Failed to parse moderation action: {e}"))?;
    let detail = match event.get(&header.action) {
        None | Some(serde_json::Value::Null) => ActionDetail::default(),
        Some(detail) => serde_json::from_value(detail.clone())
            .map_err(|e| format!("Failed to parse {} details: {e}", header.action))?,
    };
    let (action, source_channel) = match header.action.strip_prefix("shared_chat_") {
        Some(action) => (
            action,
            header
                .source_broadcaster_user_login
                .filter(|login| !login.is_empty()),
        ),
        None => (header.action.as_str(), None),
    };

    let kind = match action {
        "ban" => ModerationKind::Ban,
        "timeout" => ModerationKind::Timeout,
        "clear" => ModerationKind::Clear,
        "delete" => ModerationKind::Delete,
        _ => {
            let event_type = match action {
                "unban" | "untimeout" => TwitchEventType::Unban,
                "vip" => TwitchEventType::VipAdd,
                "unvip" => TwitchEventType::VipRemove,
                "mod" => TwitchEventType::ModeratorAdd,
                "unmod" => TwitchEventType::ModeratorRemove,
                "warn" => TwitchEventType::WarningSend,
                _ => return Ok(None),
            };
            let status = (action == "untimeout").then(|| action.to_string());
            return Ok(Some(ModerateNotification::Event(TwitchEvent {
                event_type,
                channel: header.broadcaster_user_login,
                reason: warning_reason(&detail),
                user_name: Some(detail.user_name),
                user_login: Some(detail.user_login).filter(|login| !login.is_empty()),
                user_id: Some(detail.user_id).filter(|id| !id.is_empty()),
                moderator_name: Some(header.moderator_user_name).filter(|name| !name.is_empty()),
                status,
                source_channel,
                ..Default::default()
            })));
        }
    };
    Ok(Some(ModerateNotification::Report(ModerationReport {
        target_login: detail.user_login,
        timeout_secs: remaining_secs(sent_at, &detail.expires_at),
        message_id: detail.message_id,
        deleted_text: detail.message_body,
        reason: detail.reason.unwrap_or_default(),
        moderator_name: header.moderator_user_name,
        moderator_login: header.moderator_user_login,
        source_channel,
        ..ModerationReport::new(kind, header.broadcaster_user_login)
    })))
}

/// The reason a moderator typed, then the chat rules they picked.
fn warning_reason(detail: &ActionDetail) -> Option<String> {
    let reasons: Vec<&str> = detail
        .reason
        .iter()
        .chain(detail.chat_rules_cited.iter().flatten())
        .map(|reason| reason.trim())
        .filter(|reason| !reason.is_empty())
        .collect();
    (!reasons.is_empty()).then(|| reasons.join(", "))
}

/// Length of a timeout, which Twitch only gives as its end.
fn remaining_secs(sent_at: &str, expires_at: &str) -> Option<u64> {
    let sent_at = chrono::DateTime::parse_from_rfc3339(sent_at).ok()?;
    let expires_at = chrono::DateTime::parse_from_rfc3339(expires_at).ok()?;
    let millis = expires_at.signed_duration_since(sent_at).num_milliseconds();
    Some(u64::try_from(millis).ok()?.saturating_add(500) / 1_000).filter(|secs| *secs > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const SENT_AT: &str = "2026-12-23T12:00:00.250298776Z";

    fn payload(action: &str, field: &str, detail: serde_json::Value) -> serde_json::Value {
        let mut event = serde_json::json!({
            "broadcaster_user_id": "1",
            "broadcaster_user_login": "host",
            "broadcaster_user_name": "Host",
            "source_broadcaster_user_id": null,
            "source_broadcaster_user_login": null,
            "source_broadcaster_user_name": null,
            "moderator_user_id": "9",
            "moderator_user_login": "bob",
            "moderator_user_name": "Bob",
            "action": action,
            "ban": null,
            "timeout": null,
            "delete": null,
            "warn": null,
        });
        event[field] = detail;
        event
    }

    fn user(extra: serde_json::Value) -> serde_json::Value {
        let mut user = serde_json::json!({
            "user_id": "7", "user_login": "alice", "user_name": "Alice",
        });
        for (key, value) in extra.as_object().unwrap() {
            user[key] = value.clone();
        }
        user
    }

    fn report(event: &serde_json::Value) -> ModerationReport {
        match parse(event, SENT_AT).unwrap() {
            Some(ModerateNotification::Report(report)) => report,
            other => panic!("not a report: {other:?}"),
        }
    }

    fn twitch_event(event: &serde_json::Value) -> TwitchEvent {
        match parse(event, SENT_AT).unwrap() {
            Some(ModerateNotification::Event(event)) => event,
            other => panic!("not an event: {other:?}"),
        }
    }

    #[test]
    fn actions_irc_announces_become_named_reports() {
        let ban = report(&payload(
            "ban",
            "ban",
            user(serde_json::json!({ "reason": null })),
        ));
        assert_eq!(ban.kind, ModerationKind::Ban);
        assert_eq!(
            (ban.channel.as_str(), ban.target_login.as_str()),
            ("host", "alice")
        );
        assert_eq!(
            (ban.moderator_name.as_str(), ban.moderator_login.as_str()),
            ("Bob", "bob")
        );
        assert_eq!(ban.reason, "");

        let timeout = report(&payload(
            "timeout",
            "timeout",
            user(
                serde_json::json!({ "reason": "spam", "expires_at": "2026-12-23T12:10:00.100149527Z" }),
            ),
        ));
        assert_eq!(timeout.kind, ModerationKind::Timeout);
        assert_eq!(timeout.timeout_secs, Some(600));
        assert_eq!(timeout.reason, "spam");

        let delete = report(&payload(
            "delete",
            "delete",
            user(serde_json::json!({ "message_id": "m-1", "message_body": "bad words" })),
        ));
        assert_eq!(delete.kind, ModerationKind::Delete);
        assert_eq!(
            (delete.message_id.as_str(), delete.deleted_text.as_str()),
            ("m-1", "bad words")
        );

        let clear = report(&payload("clear", "warn", serde_json::Value::Null));
        assert_eq!(clear.kind, ModerationKind::Clear);
        assert_eq!(clear.target_login, "");
    }

    #[test]
    fn actions_only_eventsub_reports_become_events() {
        for (action, event_type, status) in [
            ("unban", TwitchEventType::Unban, None),
            ("untimeout", TwitchEventType::Unban, Some("untimeout")),
            ("vip", TwitchEventType::VipAdd, None),
            ("unvip", TwitchEventType::VipRemove, None),
            ("mod", TwitchEventType::ModeratorAdd, None),
            ("unmod", TwitchEventType::ModeratorRemove, None),
        ] {
            let event = twitch_event(&payload(action, action, user(serde_json::json!({}))));
            assert_eq!(event.event_type, event_type);
            assert_eq!(event.status.as_deref(), status);
            assert_eq!(event.user_id.as_deref(), Some("7"));
            assert_eq!(event.user_login.as_deref(), Some("alice"));
            assert_eq!(event.moderator_name.as_deref(), Some("Bob"));
            assert_eq!(event.reason, None);
        }

        let warn = twitch_event(&payload(
            "warn",
            "warn",
            user(serde_json::json!({
                "reason": "cut it out", "chat_rules_cited": ["Be nice", ""],
            })),
        ));
        assert_eq!(warn.event_type, TwitchEventType::WarningSend);
        assert_eq!(warn.reason.as_deref(), Some("cut it out, Be nice"));
    }

    #[test]
    fn shared_chat_actions_name_the_partner_channel() {
        let mut ban = payload(
            "shared_chat_ban",
            "shared_chat_ban",
            user(serde_json::json!({ "reason": "" })),
        );
        ban["source_broadcaster_user_login"] = "partner".into();
        assert_eq!(report(&ban).source_channel.as_deref(), Some("partner"));

        let mut unban = payload(
            "shared_chat_unban",
            "shared_chat_unban",
            user(serde_json::json!({})),
        );
        unban["source_broadcaster_user_login"] = "partner".into();
        let unban = twitch_event(&unban);
        assert_eq!(unban.event_type, TwitchEventType::Unban);
        assert_eq!(unban.source_channel.as_deref(), Some("partner"));
    }

    #[test]
    fn unknown_actions_are_skipped() {
        let event = payload("something_new", "warn", serde_json::Value::Null);
        assert!(parse(&event, SENT_AT).unwrap().is_none());
    }
}
