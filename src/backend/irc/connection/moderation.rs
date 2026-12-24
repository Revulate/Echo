//! CLEARCHAT/CLEARMSG handling: deleted messages and moderation rows.

use super::*;
use echo_core::filtered_rows::RemovedRows;

/// Process a CLEARCHAT message (ban/timeout/clear)
pub(super) fn process_clearchat_message(msg: twitch_irc::message::ClearChatMessage) {
    use twitch_irc::message::ClearChatAction;
    let (text, streamer_text, target_user, deleted_sender) = match &msg.action {
        ClearChatAction::UserBanned { user_login, .. } => (
            format!("{} was permanently banned", user_login),
            "A user was permanently banned".to_string(),
            user_login.clone(),
            Some(user_login.as_str()),
        ),
        ClearChatAction::UserTimedOut {
            user_login,
            timeout_length,
            ..
        } => (
            format!(
                "{} timed out for {} seconds",
                user_login,
                timeout_length.as_secs()
            ),
            "A user was timed out".to_string(),
            user_login.clone(),
            Some(user_login.as_str()),
        ),
        ClearChatAction::ChatCleared => (
            "Chat was cleared by a moderator".to_string(),
            "Chat was cleared".to_string(),
            "moderator".to_string(),
            None,
        ),
    };
    let display_text = moderation_system_message_text(&text, &streamer_text);

    crate::log_irc!(info, "Mod: {}: {}", msg.channel_login, text);
    let (kind, timeout_secs) = match &msg.action {
        ClearChatAction::UserBanned { .. } => (ModerationKind::Ban, None),
        ClearChatAction::UserTimedOut { timeout_length, .. } => {
            (ModerationKind::Timeout, Some(timeout_length.as_secs()))
        }
        ClearChatAction::ChatCleared => (ModerationKind::Clear, None),
    };
    report_moderation_action(
        &ModerationReport {
            target_login: deleted_sender.unwrap_or_default().to_string(),
            duration_secs: timeout_secs,
            ..ModerationReport::new(kind, msg.channel_login.as_str())
        },
        ModActionSource::Irc,
    );

    if let Some(target_user_id) = msg.source.tags.0.get("target-user-id") {
        match &msg.action {
            ClearChatAction::UserBanned { .. } => {
                crate::backend::irc::room_state::note_self_moderation(
                    target_user_id,
                    &msg.channel_login,
                    None,
                );
            }
            ClearChatAction::UserTimedOut { timeout_length, .. } => {
                let sent_at = msg
                    .source
                    .tags
                    .0
                    .get("tmi-sent-ts")
                    .and_then(|timestamp| timestamp.parse::<i64>().ok())
                    .unwrap_or_else(|| Utc::now().timestamp_millis());
                let elapsed_ms =
                    Utc::now().timestamp_millis().saturating_sub(sent_at).max(0) as u64;
                let remaining =
                    timeout_length.saturating_sub(std::time::Duration::from_millis(elapsed_ms));
                crate::backend::irc::room_state::note_self_moderation(
                    target_user_id,
                    &msg.channel_login,
                    Some(remaining),
                );
            }
            ClearChatAction::ChatCleared => {}
        }
    }

    add_mod_action(
        ModAction::new(
            kind.mod_log_type(),
            target_user,
            msg.channel_login.as_str(),
            display_text,
            Utc::now().timestamp_millis(),
        )
        .with_timeout_secs(timeout_secs),
        ModActionSource::Irc,
    );

    apply_deleted_message_display_for_sender(&msg.channel_login, deleted_sender);
}

/// Process a CLEARMSG message (single message deletion)
pub(super) fn process_clearmsg_message(msg: twitch_irc::message::ClearMsgMessage) {
    let original_message = find_buffered_message_by_id(&msg.channel_login, &msg.message_id);
    let text = format!("Message from {} was deleted", msg.sender_login);
    // The notice carries the removed text so it stays readable
    // in a split that hides deleted rows. The log line never includes it.
    let notice = match original_message
        .as_ref()
        .map(|original| deleted_text_preview(&original.content))
    {
        Some(preview) if !preview.is_empty() => format!("{text}: {preview}"),
        _ => text.clone(),
    };
    let display_text = moderation_system_message_text(&notice, "A message was deleted");
    crate::log_irc!(
        info,
        "Mod: {}: {} (id: {})",
        msg.channel_login,
        text,
        msg.message_id
    );
    report_moderation_action(
        &ModerationReport {
            target_login: msg.sender_login.clone(),
            message_id: msg.message_id.clone(),
            deleted_text: original_message
                .as_ref()
                .map(|original| original.content.to_string())
                .unwrap_or_default(),
            ..ModerationReport::new(ModerationKind::Delete, msg.channel_login.as_str())
        },
        ModActionSource::Irc,
    );

    add_mod_action(
        ModAction::new(
            ModActionType::Delete,
            msg.sender_login.as_str(),
            msg.channel_login.as_str(),
            display_text.as_str(),
            Utc::now().timestamp_millis(),
        )
        .with_message_id(&msg.message_id),
        ModActionSource::Irc,
    );

    crate::backend::history_cache::record_readable_deleted_message(
        &msg.channel_login,
        &msg.message_id,
        &msg.sender_login,
        original_message.as_ref(),
    );

    apply_deleted_message_display(&msg.channel_login, &msg.message_id);
}

/// Longest removed-text preview a deletion notice carries.
pub(super) const DELETED_PREVIEW_LIMIT: usize = 100;

pub(super) fn deleted_text_preview(content: &str) -> String {
    let mut chars = content.trim().chars();
    let mut preview: String = chars.by_ref().take(DELETED_PREVIEW_LIMIT).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

pub(super) fn find_buffered_message_by_id(channel: &str, message_id: &str) -> Option<ChatMessage> {
    let channel_key = channel.trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() || message_id.trim().is_empty() {
        return None;
    }

    CHAT_MESSAGES.get(&channel_key).and_then(|buffer| {
        buffer
            .iter()
            .find(|msg| msg.id.as_ref() == message_id)
            .cloned()
    })
}

pub(super) fn moderation_system_message_text(text: &str, streamer_text: &str) -> String {
    if crate::backend::streamer_mode::should_hide_mod_actions() {
        streamer_text.to_string()
    } else {
        text.to_string()
    }
}

/// Compact duration: "10m", "1d", "1h 30m".
pub(super) fn format_timeout_duration(total_seconds: u64) -> String {
    const UNITS: [(u64, &str); 4] = [(86_400, "d"), (3_600, "h"), (60, "m"), (1, "s")];
    let mut remaining = total_seconds;
    let mut parts = Vec::new();
    for (unit_seconds, suffix) in UNITS {
        let count = remaining / unit_seconds;
        if count > 0 {
            parts.push(format!("{count}{suffix}"));
            remaining %= unit_seconds;
        }
    }
    if parts.is_empty() {
        "0s".to_string()
    } else {
        parts.join(" ")
    }
}

/// Whether the user's settings leave out the row for `event_action`.
pub(crate) fn moderation_notice_is_off(event_action: &str, target_login: &str) -> bool {
    use crate::backend::settings;
    notice_is_off(
        event_action,
        target_login,
        settings::get_username().as_deref(),
        settings::get_show_moderation_notices(),
        settings::get_show_deletion_notices(),
    )
}

/// Rows about the signed-in user stay: they explain why sending stopped working.
fn notice_is_off(
    event_action: &str,
    target_login: &str,
    self_login: Option<&str>,
    show_moderation: bool,
    show_deletions: bool,
) -> bool {
    let shown = match event_action {
        "timeout"
        | "ban"
        | "clear"
        | "unban"
        | "warning_send"
        | "warning_acknowledge"
        | "unban_request"
        | "automod_terms"
        | "vip_add"
        | "vip_remove"
        | "moderator_add"
        | "moderator_remove"
        | "shield_mode_begin"
        | "shield_mode_end" => show_moderation,
        "delete" => show_deletions,
        _ => true,
    };
    !shown && self_login.is_none_or(|login| !login.trim().eq_ignore_ascii_case(target_login.trim()))
}

/// Run the user's settings and channel filters over a moderation row: `None`
/// hides it, otherwise the highlight it should carry.
pub(super) fn moderation_row_filter_verdict(
    channel: &str,
    text: &str,
    author_login: &str,
    event_action: &str,
    moderator_login: &str,
    event_reason: &str,
) -> Option<Option<HighlightType>> {
    if moderation_notice_is_off(event_action, author_login) {
        return None;
    }
    let filter_ctx = TestContext {
        content: text.to_string(),
        author: author_login.to_string(),
        author_login: author_login.to_lowercase(),
        moderator_name: moderator_login.to_string(),
        moderator_login: moderator_login.to_lowercase(),
        target_name: author_login.to_string(),
        target_login: author_login.to_lowercase(),
        channel_name: channel.to_string(),
        event_action: event_action.to_string(),
        event_reason: event_reason.to_string(),
        event_source: "irc".to_string(),
        is_system: true,
        channel_watching: crate::backend::browser_watching::is_current_channel(channel),
        channel_live: crate::backend::bridge::get_cached_channel_live_status(channel),
        ..Default::default()
    };

    let mut should_hide = false;
    let mut filter_highlight_match: Option<String> = None;
    let mut filter_highlighted = false;
    for result in FILTER_STORE.test_message(&filter_ctx) {
        if !result.matched {
            continue;
        }

        match result.action {
            FilterAction::Hide => {
                should_hide = true;
                break;
            }
            FilterAction::Highlight => {
                filter_highlighted = true;
                if filter_highlight_match.is_none() {
                    filter_highlight_match =
                        result.matched_text.filter(|text| !text.trim().is_empty());
                }
            }
            FilterAction::Allow => {
                should_hide = false;
                filter_highlighted = false;
                filter_highlight_match = None;
                break;
            }
            FilterAction::Replace => {}
        }
    }

    if should_hide {
        return None;
    }

    Some(
        filter_highlight_match
            .map(|pattern| HighlightType::Phrase { pattern })
            .or_else(|| filter_highlighted.then_some(HighlightType::HighlightedMessage)),
    )
}

/// Tell the channel's views which rows a moderator removed. A filtered split
/// shows rows this channel's buffer has dropped, and the stream overlay may
/// show a reply that quotes a message the buffer does not hold; no buffered
/// row says that those were removed. The retained mentions among them are marked
/// too: they outlive the channel's buffer.
fn notify_rows_removed(channel_key: &str, removed: RemovedRows) {
    mark_mentions_removed(channel_key, &removed);
    crate::backend::observers::get_observer_registry().notify(
        channel_key,
        crate::backend::observers::ChannelEvent::RowsRemoved(removed),
    );
}

/// Mark one row deleted. The row keeps its original text: whether it fades,
/// collapses or disappears is each split's choice, so a split can reveal it later.
pub(super) fn apply_deleted_message_display(channel: &str, message_id: &str) {
    let channel_key = channel.trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() {
        return;
    }

    let affected_ids: HashSet<String> = std::iter::once(message_id.to_string()).collect();
    notify_rows_removed(&channel_key, RemovedRows::Message(message_id.into()));

    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let changed = CHAT_MESSAGES
        .get_mut(&channel_key)
        .map(|mut buffer| {
            buffer.update_by_id(message_id, |msg| {
                msg.flags.is_deleted = true;
            })
        })
        .unwrap_or(false);
    drop(visibility_commit);

    if changed {
        crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
            &affected_ids,
        );
        crate::backend::history_cache::schedule_visible_channel_history_persist(&channel_key);
        bump_chat_version();
        crate::backend::observers::get_observer_registry().notify(
            &channel_key,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }
}

/// Mark every ordinary row authored by `sender` deleted. A sender-less
/// CLEARCHAT is Twitch's full chat-clear event and therefore targets every
/// ordinary chat row while preserving the moderation notice and other system
/// rows. Rows keep their text; each split decides how to present them.
pub(super) fn apply_deleted_message_display_for_sender(channel: &str, sender: Option<&str>) {
    use crate::state::MessageReconcileAction;

    let channel_key = channel.trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() {
        return;
    }

    notify_rows_removed(
        &channel_key,
        match sender {
            Some(login) => RemovedRows::Sender(login.into()),
            None => RemovedRows::All,
        },
    );
    let mut mutated_ids = HashSet::new();
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let changed = CHAT_MESSAGES
        .get_mut(&channel_key)
        .map(|mut buffer| {
            let result = buffer.reconcile(|message| {
                let is_target = !message.flags.is_system
                    && sender.is_none_or(|login| message.sender.eq_ignore_ascii_case(login));
                if !is_target || message.flags.is_deleted {
                    return MessageReconcileAction::Keep;
                }

                message.flags.is_deleted = true;
                if sender.is_some() && !message.id.is_empty() {
                    mutated_ids.insert(message.id.to_string());
                }
                MessageReconcileAction::Mutated
            });
            result.removed != 0 || result.mutated != 0
        })
        .unwrap_or(false);
    drop(visibility_commit);

    if changed {
        if sender.is_none() {
            crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_channel(
                &channel_key,
            );
        } else {
            crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
                &mutated_ids,
            );
        }
        crate::backend::history_cache::schedule_visible_channel_history_persist(&channel_key);
        bump_chat_version();
        crate::backend::observers::get_observer_registry().notify(
            &channel_key,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn each_notice_switch_hides_its_own_rows() {
        for (action, hidden_by_moderation, hidden_by_deletions) in [
            ("timeout", true, false),
            ("ban", true, false),
            ("unban", true, false),
            ("clear", true, false),
            ("warning_send", true, false),
            ("warning_acknowledge", true, false),
            ("vip_add", true, false),
            ("moderator_remove", true, false),
            ("shield_mode_begin", true, false),
            ("delete", false, true),
            ("raid", false, false),
            ("info", false, false),
        ] {
            let off = |show_moderation, show_deletions| {
                notice_is_off(action, "alice", Some("me"), show_moderation, show_deletions)
            };
            assert!(!off(true, true), "{action}");
            assert_eq!(off(false, true), hidden_by_moderation, "{action}");
            assert_eq!(off(true, false), hidden_by_deletions, "{action}");
        }
        assert!(!notice_is_off("timeout", "Me", Some("me"), false, false));
        assert!(notice_is_off("clear", "", None, false, false));
    }

    #[test]
    fn views_hear_of_removed_messages_the_channel_does_not_hold() {
        use crate::backend::observers::{ChannelEvent, ChannelObserver, get_observer_registry};

        struct Removals(Mutex<Vec<RemovedRows>>);
        impl ChannelObserver for Removals {
            fn on_event(&self, _: &str, event: ChannelEvent) {
                if let ChannelEvent::RowsRemoved(removed) = event {
                    self.0.lock().push(removed);
                }
            }
        }

        let channel = "mod_rows_removed_unheld";
        let observer = Arc::new(Removals(Mutex::new(Vec::new())));
        get_observer_registry().subscribe(channel, observer.clone());
        apply_deleted_message_display(channel, "unseen");
        apply_deleted_message_display_for_sender(channel, Some("alice"));
        apply_deleted_message_display_for_sender(channel, None);
        assert_eq!(
            *observer.0.lock(),
            [
                RemovedRows::Message("unseen".into()),
                RemovedRows::Sender("alice".into()),
                RemovedRows::All,
            ]
        );
    }
}
