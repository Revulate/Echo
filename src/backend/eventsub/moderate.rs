//! Decoding `channel.moderate`, the one topic that reports every moderation
//! action in a channel together with the moderator who took it.

use serde::Deserialize;

use crate::backend::components::event_notification::{TwitchEvent, TwitchEventType};
use crate::backend::irc::{ChatMode, ModerationKind, ModerationReport};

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
    Event(Box<TwitchEvent>),
    /// An action no narrower topic covers. IRC may announce it too, so the two
    /// share a row.
    Report(Box<ModerationReport>),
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

/// The object with an action's details. Each action fills in some of the fields.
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
    follow_duration_minutes: u64,
    wait_time_seconds: u64,
    viewer_count: u64,
    list: String,
    terms: Vec<String>,
    from_automod: bool,
    is_approved: bool,
    moderator_message: Option<String>,
}

/// Decodes a `channel.moderate` event sent at `sent_at`. `None` for an action
/// Echo does not show.
pub(super) fn parse(
    event: &serde_json::Value,
    sent_at: &str,
) -> Result<Option<ModerateNotification>, String> {
    let header: ModerateHeader = serde_json::from_value(event.clone())
        .map_err(|e| format!("Failed to parse moderation action: {e}"))?;
    let detail_field = match header.action.as_str() {
        "add_blocked_term"
        | "add_permitted_term"
        | "remove_blocked_term"
        | "remove_permitted_term" => "automod_terms",
        "approve_unban_request" | "deny_unban_request" => "unban_request",
        action => action,
    };
    let detail = match event.get(detail_field) {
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

    // A decision about a held message, with that message as the term. The hold
    // row already reports it through `automod.message.update`.
    if detail.from_automod && matches!(action, "add_blocked_term" | "add_permitted_term") {
        return Ok(None);
    }

    let kind = match action {
        "ban" => ModerationKind::Ban,
        "timeout" => ModerationKind::Timeout,
        "clear" => ModerationKind::Clear,
        "delete" => ModerationKind::Delete,
        "emoteonly" => chat_mode(ChatMode::EmoteOnly, true),
        "emoteonlyoff" => chat_mode(ChatMode::EmoteOnly, false),
        "followers" => chat_mode(ChatMode::Followers, true),
        "followersoff" => chat_mode(ChatMode::Followers, false),
        "slow" => chat_mode(ChatMode::Slow, true),
        "slowoff" => chat_mode(ChatMode::Slow, false),
        "subscribers" => chat_mode(ChatMode::Subscribers, true),
        "subscribersoff" => chat_mode(ChatMode::Subscribers, false),
        "uniquechat" => chat_mode(ChatMode::Unique, true),
        "uniquechatoff" => chat_mode(ChatMode::Unique, false),
        "add_blocked_term"
        | "add_permitted_term"
        | "remove_blocked_term"
        | "remove_permitted_term" => ModerationKind::AutomodTerms,
        "approve_unban_request" | "deny_unban_request" => ModerationKind::UnbanRequest,
        "raid" => ModerationKind::RaidStart,
        "unraid" => ModerationKind::RaidCancel,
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
            return Ok(Some(ModerateNotification::Event(Box::new(TwitchEvent {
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
            }))));
        }
    };
    Ok(Some(ModerateNotification::Report(Box::new(
        ModerationReport {
            deed: deed(kind, action, &detail),
            duration_secs: match kind {
                ModerationKind::Timeout => remaining_secs(sent_at, &detail.expires_at),
                _ => Some(detail.wait_time_seconds + detail.follow_duration_minutes * 60)
                    .filter(|secs| *secs > 0),
            },
            target_login: match kind {
                // The raided channel is not a chatter.
                ModerationKind::RaidStart | ModerationKind::RaidCancel => String::new(),
                _ => detail.user_login,
            },
            message_id: detail.message_id,
            deleted_text: detail.message_body,
            reason: detail
                .reason
                .or(detail.moderator_message)
                .unwrap_or_default(),
            moderator_name: header.moderator_user_name,
            moderator_login: header.moderator_user_login,
            source_channel,
            ..ModerationReport::new(kind, header.broadcaster_user_login)
        },
    ))))
}

fn chat_mode(mode: ChatMode, on: bool) -> ModerationKind {
    ModerationKind::ChatMode { mode, on }
}

/// What the moderator did, worded to follow their name. Empty for the kinds
/// whose row has its own wording.
fn deed(kind: ModerationKind, action: &str, detail: &ActionDetail) -> String {
    let user = &detail.user_name;
    match kind {
        ModerationKind::AutomodTerms => {
            let terms: Vec<_> = detail
                .terms
                .iter()
                .map(|term| format!("\"{term}\""))
                .collect();
            let terms = terms.join(", ");
            let list = &detail.list;
            if action.starts_with("remove") {
                format!("removed {terms} from the {list} AutoMod terms")
            } else {
                format!("added {terms} to the {list} AutoMod terms")
            }
        }
        ModerationKind::UnbanRequest if detail.is_approved => {
            format!("approved the unban request from {user}")
        }
        ModerationKind::UnbanRequest => format!("denied the unban request from {user}"),
        ModerationKind::RaidStart if detail.viewer_count > 0 => {
            format!(
                "started a raid to {user} with {} viewers",
                detail.viewer_count
            )
        }
        ModerationKind::RaidStart => format!("started a raid to {user}"),
        ModerationKind::RaidCancel => format!("canceled the raid to {user}"),
        _ => String::new(),
    }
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
            Some(ModerateNotification::Report(report)) => *report,
            other => panic!("not a report: {other:?}"),
        }
    }

    fn twitch_event(event: &serde_json::Value) -> TwitchEvent {
        match parse(event, SENT_AT).unwrap() {
            Some(ModerateNotification::Event(event)) => *event,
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
        assert_eq!(timeout.duration_secs, Some(600));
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
    fn chat_modes_carry_their_wait() {
        for (action, detail, mode, on, secs) in [
            (
                "slow",
                serde_json::json!({ "wait_time_seconds": 30 }),
                ChatMode::Slow,
                true,
                Some(30),
            ),
            (
                "followers",
                serde_json::json!({ "follow_duration_minutes": 10080 }),
                ChatMode::Followers,
                true,
                Some(604_800),
            ),
            (
                "followers",
                serde_json::json!({ "follow_duration_minutes": 0 }),
                ChatMode::Followers,
                true,
                None,
            ),
            (
                "subscribersoff",
                serde_json::Value::Null,
                ChatMode::Subscribers,
                false,
                None,
            ),
            (
                "uniquechat",
                serde_json::Value::Null,
                ChatMode::Unique,
                true,
                None,
            ),
            (
                "emoteonly",
                serde_json::Value::Null,
                ChatMode::EmoteOnly,
                true,
                None,
            ),
        ] {
            let report = report(&payload(action, action, detail));
            assert_eq!(report.kind, chat_mode(mode, on), "{action}");
            assert_eq!(report.duration_secs, secs, "{action}");
        }
    }

    #[test]
    fn other_actions_say_what_was_done() {
        let terms = |change: &str, list: &str| {
            serde_json::json!({
                "action": change, "list": list, "terms": ["foo", "bar"], "from_automod": false,
            })
        };
        let request = |approved: bool| {
            user(serde_json::json!({ "is_approved": approved, "moderator_message": "ok then" }))
        };
        for (action, field, detail, kind, deed, reason) in [
            (
                "add_blocked_term",
                "automod_terms",
                terms("add", "blocked"),
                ModerationKind::AutomodTerms,
                "added \"foo\", \"bar\" to the blocked AutoMod terms",
                "",
            ),
            (
                "remove_permitted_term",
                "automod_terms",
                terms("remove", "permitted"),
                ModerationKind::AutomodTerms,
                "removed \"foo\", \"bar\" from the permitted AutoMod terms",
                "",
            ),
            (
                "approve_unban_request",
                "unban_request",
                request(true),
                ModerationKind::UnbanRequest,
                "approved the unban request from Alice",
                "ok then",
            ),
            (
                "deny_unban_request",
                "unban_request",
                request(false),
                ModerationKind::UnbanRequest,
                "denied the unban request from Alice",
                "ok then",
            ),
            (
                "raid",
                "raid",
                user(serde_json::json!({ "viewer_count": 12 })),
                ModerationKind::RaidStart,
                "started a raid to Alice with 12 viewers",
                "",
            ),
            (
                "unraid",
                "unraid",
                user(serde_json::json!({})),
                ModerationKind::RaidCancel,
                "canceled the raid to Alice",
                "",
            ),
        ] {
            let report = report(&payload(action, field, detail));
            assert_eq!(report.kind, kind, "{action}");
            assert_eq!(report.deed, deed, "{action}");
            assert_eq!(report.reason, reason, "{action}");
        }
    }

    #[test]
    fn decisions_about_held_messages_are_not_term_edits() {
        let parsed = |action: &str, change: &str| {
            let detail = serde_json::json!({
                "action": change, "list": "permitted", "terms": ["held text"], "from_automod": true,
            });
            parse(&payload(action, "automod_terms", detail), SENT_AT).unwrap()
        };
        assert!(parsed("add_permitted_term", "add").is_none());
        assert!(parsed("add_blocked_term", "add").is_none());
        // Taking such a term off the list again is an edit.
        assert!(parsed("remove_permitted_term", "remove").is_some());
    }

    #[test]
    fn unknown_actions_are_skipped() {
        let event = payload("something_new", "warn", serde_json::Value::Null);
        assert!(parse(&event, SENT_AT).unwrap().is_none());
    }
}
