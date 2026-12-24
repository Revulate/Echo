//! System rows: status, errors, AutoMod holds and local messages.

use super::*;

/// Tell the person using Echo something in a channel, such as how an upload or
/// a command went. For what anyone in the channel may know, use
/// [`add_public_system_message`].
pub fn add_system_message(channel: &str, text: &str, msg_type: SystemMessageType) {
    add_filtered_system_row(SystemRow::new(channel, text, msg_type));
}

/// Report something that happened in a channel and is no secret to its
/// chatters. Unlike [`add_system_message`] rows, the stream overlay shows it.
pub fn add_public_system_message(channel: &str, text: &str) {
    add_filtered_system_row(SystemRow {
        is_private: false,
        ..SystemRow::new(channel, text, SystemMessageType::Info)
    });
}

/// Add `row` unless the channel filters hide it, with the highlight they give.
fn add_filtered_system_row(row: SystemRow<'_>) {
    let Some(highlight) = generic_system_message_filter_highlight(row.channel, row.text, &row.kind)
    else {
        return;
    };
    add_system_row(SystemRow { highlight, ..row });
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMessageFlagOverrides {
    pub is_automod: bool,
    /// AutoMod hold awaiting a moderator decision (renders inline Allow/Deny).
    pub is_automod_pending: bool,
    pub is_suspicious_user: bool,
    pub is_restricted: bool,
    pub is_monitored: bool,
    /// See [`crate::backend::models::MessageFlags::is_moderators_only`].
    pub is_moderators_only: bool,
}

/// A system row for [`add_system_row`]. Start from [`SystemRow::new`] and set
/// the fields that differ.
pub struct SystemRow<'a> {
    pub channel: &'a str,
    pub text: &'a str,
    pub kind: SystemMessageType,
    pub highlight: Option<HighlightType>,
    pub flags: SystemMessageFlagOverrides,
    /// See [`crate::backend::models::MessageFlags::is_private`]. On unless
    /// cleared, so that a new kind of row does not end up on a stream unnoticed.
    pub is_private: bool,
    /// Pins the row id; a blank id is ignored and a row whose pinned id is
    /// already buffered is not added again. AutoMod hold rows key on
    /// [`automod_row_id`] so their inline Allow/Deny hitboxes and a later
    /// `automod.message.update` can target the row.
    pub id: Option<String>,
    /// Optional target chatter login (for moderation notices shown in usercards).
    pub target_user: Option<&'a str>,
}

impl<'a> SystemRow<'a> {
    pub fn new(channel: &'a str, text: &'a str, kind: SystemMessageType) -> Self {
        Self {
            channel,
            text,
            kind,
            highlight: None,
            flags: SystemMessageFlagOverrides::default(),
            is_private: true,
            id: None,
            target_user: None,
        }
    }
}

/// Add a system row as given, without running the channel filters.
pub fn add_system_row(row: SystemRow<'_>) {
    let SystemRow {
        channel,
        text,
        kind: msg_type,
        highlight: highlight_type,
        flags: flag_overrides,
        is_private,
        id: explicit_id,
        target_user,
    } = row;
    use crate::backend::slots::MessageSlot;

    let slots: Vec<MessageSlot> = if matches!(&msg_type, SystemMessageType::UploadSuccess { .. }) {
        parse_to_slots(
            text,
            channel,
            crate::backend::emotes::EmoteSender::NONE,
            &FxHashMap::default(),
        )
    } else {
        vec![MessageSlot::text(text)]
    };
    let structure_hash = compute_structure_hash(&slots);
    let slots: std::sync::Arc<[_]> = slots.into();

    let pinned_id = explicit_id.filter(|id| !id.trim().is_empty());
    let id_is_pinned = pinned_id.is_some();
    let id: Arc<str> = pinned_id
        .map(Arc::from)
        .unwrap_or_else(|| Uuid::new_v4().to_string().into());
    let sender = Arc::from("System");
    let display_name = Arc::from("System");
    let user_id = None;
    let timestamp = Utc::now().timestamp_millis();

    let mut msg = ChatMessage {
        id,
        channel: Arc::from(channel),
        emote_lookup_channel: None,
        emote_lookup_source_id: None,
        sender,
        display_name,
        content: Arc::from(text),
        color: None,
        badges: smallvec::SmallVec::new(),
        timestamp,
        slots,
        structure_hash,
        reply: None,
        flags: crate::backend::models::MessageFlags {
            highlight_type,
            is_system: true,
            system_type: Some(msg_type),
            is_automod: flag_overrides.is_automod,
            is_automod_pending: flag_overrides.is_automod_pending,
            is_suspicious_user: flag_overrides.is_suspicious_user,
            is_restricted: flag_overrides.is_restricted,
            is_monitored: flag_overrides.is_monitored,
            is_moderators_only: flag_overrides.is_moderators_only,
            is_private,
            target_user: target_user
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(Arc::from),
            ..Default::default()
        },
        twitch_gifs_tag: None,
        twitch_emotes_tag: None,
        user_id,
        reply_emote_offset: 0,
    };

    if is_channel_closed(channel) {
        return;
    }

    {
        let mut buffer = CHAT_MESSAGES
            .entry(channel.to_string())
            .or_insert_with(MessageBuffer::with_default_capacity);
        if id_is_pinned && buffer.contains_id(&msg.id) {
            return;
        }
        buffer.push_stamped(&mut msg);
    }
    crate::backend::history_cache::record_live_chat_message(channel, &msg);

    bump_chat_version();
    crate::backend::observers::get_observer_registry().notify(
        channel,
        crate::backend::observers::ChannelEvent::NewMessage(msg),
    );
}

static PENDING_MONITORED_MESSAGES: LazyLock<
    dashmap::DashMap<(String, String), std::time::Instant>,
> = LazyLock::new(dashmap::DashMap::new);

/// Mark an already-buffered IRC PRIVMSG as sent by a monitored user (unifying
/// EventSub `channel.suspicious_user.message` with the live IRC message row).
/// If the IRC row has not arrived yet, queues the notice briefly so
/// `privmsg.rs` can attach it on arrival without emitting a duplicate row.
/// Only for monitored users: a restricted user's message keeps the row built
/// from its EventSub notice. Returns false when an id is missing.
pub fn unify_monitored_user_message(channel: &str, message_id: &str) -> bool {
    let channel_key = channel.trim().trim_start_matches('#').to_ascii_lowercase();
    let msg_id = message_id.trim();
    if channel_key.is_empty() || msg_id.is_empty() {
        return false;
    }

    let updated = CHAT_MESSAGES.get_mut(&channel_key).is_some_and(|mut buf| {
        buf.update_by_id(msg_id, |msg| {
            msg.flags.is_suspicious_user = true;
            msg.flags.is_monitored = true;
        })
    });

    if updated {
        crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
            &HashSet::from([Arc::from(msg_id)]),
        );
        bump_chat_version();
        crate::backend::observers::get_observer_registry().notify(
            &channel_key,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
        return true;
    }

    // EventSub can arrive slightly before IRC PRIVMSG for active monitoring.
    let now = std::time::Instant::now();
    PENDING_MONITORED_MESSAGES.retain(|_, at| now.duration_since(*at).as_secs() < 15);
    PENDING_MONITORED_MESSAGES.insert((channel_key, msg_id.to_string()), now);
    true
}

/// Consume the pending EventSub monitored-user notice for an incoming IRC
/// PRIVMSG. Returns whether there was one.
pub(super) fn take_pending_monitored_notice(channel: &str, message_id: &str) -> bool {
    let key = (
        channel.trim().trim_start_matches('#').to_ascii_lowercase(),
        message_id.trim().to_string(),
    );
    PENDING_MONITORED_MESSAGES.remove(&key).is_some()
}

/// Prefix that keeps AutoMod hold rows out of Twitch's real chat-message id
/// namespace. Sharing the held id would make a CLEARMSG/mod-delete for that
/// message resolve to the AutoMod system row instead of the user's message,
/// and would let any later message carrying the id inherit the hold row's
/// cached layout.
pub const AUTOMOD_ROW_ID_PREFIX: &str = "automod_";

/// Row id for the inline AutoMod hold on `held_id`.
pub fn automod_row_id(held_id: &str) -> String {
    format!("{}{}", AUTOMOD_ROW_ID_PREFIX, held_id.trim())
}

/// Recover the bare Twitch message id from an AutoMod row id. The Helix
/// manage-held-message endpoint only accepts the un-namespaced id.
pub fn automod_held_message_id(row_id: &str) -> &str {
    row_id
        .strip_prefix(AUTOMOD_ROW_ID_PREFIX)
        .unwrap_or(row_id)
        .trim()
}

/// Resolve an inline AutoMod hold row in place when its `automod.message.update`
/// arrives: swap the row text for the resolved outcome and clear the pending
/// state so the renderer stops drawing the Allow/Deny actions, rather than
/// appending a second row. Returns true when a held row with `held_id` existed,
/// so the caller can skip inserting a duplicate resolved row.
pub fn resolve_automod_message(
    channel: &str,
    held_id: &str,
    text: &str,
    flag_overrides: SystemMessageFlagOverrides,
) -> bool {
    use crate::backend::slots::MessageSlot;

    let held_id = held_id.trim();
    if held_id.is_empty() {
        return false;
    }
    let row_id = automod_row_id(held_id);
    let resolved_text = text.to_string();

    let changed = CHAT_MESSAGES
        .get_mut(channel)
        .map(|mut buffer| {
            buffer.update_by_id(row_id.as_str(), |msg| {
                let slots: Vec<MessageSlot> = vec![MessageSlot::text(resolved_text.as_str())];
                msg.structure_hash = compute_structure_hash(&slots);
                msg.slots = slots.into();
                msg.content = Arc::from(resolved_text.as_str());
                msg.flags.is_automod = flag_overrides.is_automod;
                msg.flags.is_automod_pending = false;
                msg.flags.is_suspicious_user = flag_overrides.is_suspicious_user;
                msg.flags.is_restricted = flag_overrides.is_restricted;
                msg.flags.is_monitored = flag_overrides.is_monitored;
                msg.flags.is_moderators_only = flag_overrides.is_moderators_only;
            })
        })
        .unwrap_or(false);

    if changed {
        bump_chat_version();
        crate::backend::observers::get_observer_registry().notify(
            channel,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }
    changed
}

pub(super) fn generic_system_message_filter_highlight(
    channel: &str,
    text: &str,
    msg_type: &SystemMessageType,
) -> Option<Option<HighlightType>> {
    let filter_ctx = TestContext {
        content: text.to_string(),
        author: "System".to_string(),
        author_login: "system".to_string(),
        channel_name: channel.trim_start_matches('#').to_string(),
        event_action: system_message_filter_label(msg_type).to_string(),
        event_source: "echo".to_string(),
        event_status: system_message_filter_status(msg_type).to_string(),
        event_detail: system_message_filter_detail(msg_type, text),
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
        crate::log_irc!(debug, "Filter: Hiding generic system row in {}", channel);
        return None;
    }

    Some(
        filter_highlight_match
            .map(|pattern| HighlightType::Phrase { pattern })
            .or_else(|| filter_highlighted.then_some(HighlightType::HighlightedMessage)),
    )
}

pub(super) fn system_message_filter_label(msg_type: &SystemMessageType) -> &'static str {
    match msg_type {
        SystemMessageType::UploadStart => "upload_start",
        SystemMessageType::UploadSuccess { .. } => "upload_success",
        SystemMessageType::UploadError { .. } => "upload_error",
        SystemMessageType::Info => "info",
        SystemMessageType::Error { .. } => "error",
        SystemMessageType::ConnectionStatus { .. } => "connection",
    }
}

pub(super) fn system_message_filter_status(msg_type: &SystemMessageType) -> &str {
    match msg_type {
        SystemMessageType::UploadStart => "start",
        SystemMessageType::UploadSuccess { .. } => "success",
        SystemMessageType::UploadError { .. } => "error",
        SystemMessageType::Info => "info",
        SystemMessageType::Error { .. } => "error",
        SystemMessageType::ConnectionStatus { status } => status.as_str(),
    }
}

pub(super) fn system_message_filter_detail(msg_type: &SystemMessageType, text: &str) -> String {
    match msg_type {
        SystemMessageType::UploadSuccess { url, delete_url } => delete_url
            .as_ref()
            .map(|delete_url| format!("{url} {delete_url}"))
            .unwrap_or_else(|| url.clone()),
        SystemMessageType::UploadError { error } => error.clone(),
        SystemMessageType::Error { message } => message.clone(),
        _ => text.to_string(),
    }
}

pub(super) fn add_connection_status_message(channel: &str, text: &str, status: &str) {
    add_system_message(
        channel,
        text,
        SystemMessageType::ConnectionStatus {
            status: status.to_string(),
        },
    );
}

/// Row id for a channel's failed history load. It names the channel because
/// shaped layouts are cached by row id across channels.
fn history_error_row_id(channel: &str) -> String {
    format!("history_error_{channel}")
}

/// Report a failed history load. The channel keeps one such row: startup and
/// the first join can both fail, and the second report says nothing new.
pub(super) fn add_history_error_message(channel: &str, prefix: &str, error: &str) {
    add_history_error_row(channel, prefix, error, Some(history_error_row_id(channel)));
}

/// Report messages missed during an outage that could not be recovered. Each
/// outage is its own event, so each gets a row.
pub(super) fn add_gap_fill_error_message(channel: &str, error: &str) {
    add_history_error_row(
        channel,
        "Recent messages could not be recovered after reconnect.",
        error,
        None,
    );
}

fn add_history_error_row(channel: &str, prefix: &str, error: &str, id: Option<String>) {
    let detail = crate::backend::bridge::trim_error_detail(error, 180, "Unknown network error");
    let text = format!("{prefix} {detail}");
    let kind = SystemMessageType::Error {
        message: text.clone(),
    };
    add_filtered_system_row(SystemRow {
        id,
        ..SystemRow::new(channel, &text, kind)
    });
}

/// Take the failed-load row away once the channel's history has loaded.
pub(super) fn remove_history_error_message(channel: &str) {
    let row_id = history_error_row_id(channel);
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let removed = CHAT_MESSAGES
        .get_mut(channel)
        .is_some_and(|mut buffer| buffer.remove_by_id(&row_id));
    drop(visibility_commit);
    if !removed {
        return;
    }
    // A later failure reuses the id with other text.
    crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
        &HashSet::from([Arc::<str>::from(row_id)]),
    );
    bump_chat_version();
    crate::backend::observers::get_observer_registry().notify(
        channel,
        crate::backend::observers::ChannelEvent::MessagesRetokenized,
    );
}

/// Clear locally displayed messages for a channel without sending a Twitch
/// moderation command (`/clearmessages`).
pub fn clear_channel_messages(channel: &str) {
    let channel_key = channel.trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() {
        return;
    }

    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    if let Some(mut buffer) = CHAT_MESSAGES.get_mut(&channel_key) {
        buffer.replace_all(Vec::new());
    }
    drop(visibility_commit);

    crate::backend::history_cache::schedule_visible_channel_history_persist(&channel_key);
    bump_chat_version();
    crate::backend::observers::get_observer_registry().notify(
        &channel_key,
        crate::backend::observers::ChannelEvent::HistoryLoaded(Arc::new(Vec::new())),
    );
}

/// Insert a locally constructed chat message and notify current observers.
pub fn insert_local_message(channel: &str, mut message: ChatMessage) {
    let channel_key = channel.trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() {
        return;
    }

    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    CHAT_MESSAGES
        .entry(channel_key.clone())
        .or_insert_with(MessageBuffer::with_default_capacity)
        .push_stamped(&mut message);

    bump_chat_version();
    // Notify under the gate, like received rows, so the UI appends rows in
    // buffer order and each keeps the zebra parity it was stored with.
    crate::backend::observers::get_observer_registry().notify(
        &channel_key,
        crate::backend::observers::ChannelEvent::NewMessage(message),
    );
    drop(visibility_commit);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn an_early_monitored_notice_waits_for_its_message_once() {
        assert!(unify_monitored_user_message("#Early_Notice", " msg-1 "));
        assert!(!take_pending_monitored_notice("early_notice", "msg-2"));
        assert!(take_pending_monitored_notice("Early_Notice", "msg-1"));
        assert!(!take_pending_monitored_notice("early_notice", "msg-1"));
        assert!(!unify_monitored_user_message("early_notice", " "));
    }

    #[test]
    fn what_echo_tells_its_user_is_private_and_channel_events_are_not() {
        use crate::backend::components::event_notification::{TwitchEvent, TwitchEventType};

        let channel = "private_rows";
        let private_flags = || {
            let (_, buffer) = CHAT_MESSAGES.remove(channel).expect("rows were added");
            buffer
                .iter()
                .map(|row| row.flags.is_private)
                .collect::<Vec<_>>()
        };

        add_system_message(
            channel,
            "Uploaded image: https://i.example/a Delete: https://i.example/a/delete",
            SystemMessageType::UploadSuccess {
                url: "https://i.example/a".to_string(),
                delete_url: Some("https://i.example/a/delete".to_string()),
            },
        );
        add_system_message(channel, "Command feedback", SystemMessageType::Info);
        add_connection_status_message(channel, "Connected to chat.", "connected");
        add_gap_fill_error_message(channel, "timed out");
        assert_eq!(private_flags(), [true; 4]);

        add_public_system_message(channel, "Stream title updated: hello");
        crate::backend::bridge::insert_event_message(&TwitchEvent {
            event_type: TwitchEventType::Raid,
            channel: channel.to_string(),
            from_channel: Some("raider".to_string()),
            viewers: Some(5),
            ..Default::default()
        });
        assert_eq!(private_flags(), [false; 2]);
    }

    #[test]
    fn a_channel_shows_one_history_error_until_its_history_loads() {
        let channel = "history_error_rows";
        let rows = || {
            CHAT_MESSAGES.get(channel).map_or_else(Vec::new, |buffer| {
                buffer
                    .iter()
                    .map(|row| row.content.to_string())
                    .collect::<Vec<_>>()
            })
        };
        let fail = |error: &str| {
            add_history_error_message(channel, "Recent messages could not be loaded.", error);
        };

        fail("timed out");
        fail("refused");
        assert_eq!(rows(), ["Recent messages could not be loaded. timed out"]);

        add_gap_fill_error_message(channel, "timed out");
        add_gap_fill_error_message(channel, "timed out");
        assert_eq!(rows().len(), 3, "each outage is reported");

        remove_history_error_message(channel);
        assert!(rows().iter().all(|row| row.contains("after reconnect")));

        fail("refused");
        assert_eq!(rows().len(), 3, "a later failure is reported again");
        CHAT_MESSAGES.remove(channel);
    }
}
