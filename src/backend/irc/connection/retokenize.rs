//! Re-tokenizing buffered rows when emote catalogs change, and buffer snapshots.

use super::*;

/// Reparse resident rows for one generation-fenced provider-visibility transaction.
/// Catalog publication itself never calls this: add/remove/rename events retain
/// parse-time bindings for already resident messages.
pub fn retokenize_all_channels_if_current(is_current: impl Fn() -> bool) {
    let channels: Vec<String> = CHAT_MESSAGES.iter().map(|r| r.key().clone()).collect();

    crate::log_emotes!(
        debug,
        "Provider visibility changed - re-tokenizing {} channels",
        channels.len()
    );
    for channel in channels {
        if !is_current() {
            return;
        }
        retokenize_channel_messages_if_current(&channel, &is_current);
    }
    if is_current() {
        retokenize_mentions(|_, _| true);
    }
}

pub(super) fn snapshot_channel_messages_for_observers(
    commit: &crate::backend::blocked_users::VisibilityCommit,
    channel: &str,
) -> Arc<Vec<ChatMessage>> {
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return Arc::new(Vec::new());
    }
    let pending_ids =
        crate::backend::blocked_users::pending_channel_row_ids_commit_held(commit, channel);
    // Built fresh rather than through `MessageBuffer::snapshot`, whose cache
    // would keep a second copy of a quiet channel's rows after the observers
    // have merged and dropped theirs.
    CHAT_MESSAGES
        .get(channel)
        .map(|buffer| {
            if pending_ids.is_empty() {
                Arc::new(buffer.iter().cloned().collect())
            } else {
                Arc::new(
                    buffer
                        .iter()
                        .filter(|message| !pending_ids.contains(message.id.as_ref()))
                        .cloned()
                        .collect(),
                )
            }
        })
        .unwrap_or_else(|| Arc::new(Vec::new()))
}

/// Return the externally visible backend snapshot without exposing rows held
/// for the initial blocked-user authority decision.
pub(crate) fn visible_channel_messages(channel: &str) -> Vec<ChatMessage> {
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return Vec::new();
    }
    if echo_core::channel_identity::is_mentions_channel(channel) {
        return mention_rows(usize::MAX);
    }
    let channel = channel.to_lowercase();
    let pending_ids = crate::backend::blocked_users::pending_channel_row_ids_commit_held(
        &visibility_commit,
        &channel,
    );
    let messages = CHAT_MESSAGES
        .get(&channel)
        .map(|buffer| {
            buffer
                .iter()
                .filter(|message| !pending_ids.contains(message.id.as_ref()))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    drop(visibility_commit);
    messages
}

/// Catalog scopes currently referenced by resident rows. Shared-chat source
/// channels may not be IRC-desired hosts but still need visibility rebuilds.
pub fn active_emote_lookup_channels() -> HashSet<String> {
    let mut channels = HashSet::new();
    for buffer in CHAT_MESSAGES.iter() {
        for message in buffer.value().iter() {
            match message.emote_lookup_channel.as_deref() {
                Some("") => {}
                Some(source) => {
                    channels.insert(source.to_string());
                }
                None if !message.channel.is_empty() => {
                    channels.insert(message.channel.to_string());
                }
                None => {}
            }
        }
    }
    channels
}

/// Return only the newest externally visible rows without cloning the entire
/// bounded channel buffer. This keeps small bridge reads cheap while the
/// initial blocked-user transaction still filters backend-only rows.
pub(crate) fn visible_channel_messages_tail(channel: &str, limit: usize) -> Vec<ChatMessage> {
    if limit == 0 {
        return Vec::new();
    }
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return Vec::new();
    }
    if echo_core::channel_identity::is_mentions_channel(channel) {
        return mention_rows(limit);
    }
    let channel = channel.to_lowercase();
    let pending_ids = crate::backend::blocked_users::pending_channel_row_ids_commit_held(
        &visibility_commit,
        &channel,
    );
    let mut messages = CHAT_MESSAGES
        .get(&channel)
        .map(|buffer| {
            buffer
                .iter_recent(buffer.len())
                .filter(|message| !pending_ids.contains(message.id.as_ref()))
                .take(limit)
                .cloned()
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    messages.reverse();
    drop(visibility_commit);
    messages
}

pub(super) fn parse_twitch_emotes_for_message(
    msg: &ChatMessage,
) -> FxHashMap<usize, (String, usize)> {
    msg.twitch_emotes_tag
        .as_ref()
        .map(|tag| parse_emotes_tag_with_offset(tag, msg.reply_emote_offset))
        .unwrap_or_default()
}

pub(super) fn message_emote_lookup_channel<'a>(
    msg: &'a ChatMessage,
    fallback_channel: &'a str,
) -> &'a str {
    msg.emote_lookup_channel
        .as_deref()
        .unwrap_or(fallback_channel)
}

pub(super) fn publish_resolved_message_emote_scope(
    channel: &str,
    message_id: &str,
    source_channel: &str,
) {
    let channel = channel.to_lowercase();
    let message_id = message_id.to_string();
    let source_channel: Arc<str> = source_channel.to_lowercase().into();
    let mut pending = PENDING_MESSAGE_EMOTE_SCOPES.lock();
    let changed = update_buffered_message_emote_lookup_scope(
        &channel,
        &message_id,
        Arc::clone(&source_channel),
    );
    if changed {
        drop(pending);
        crate::backend::history_cache::schedule_visible_channel_history_persist(&channel);
        return;
    }
    if pending.len() >= MAX_PENDING_MESSAGE_EMOTE_SCOPES
        && let Some(stale_key) = pending.keys().next().cloned()
    {
        pending.remove(&stale_key);
    }
    pending.insert((channel, message_id), source_channel);
}

pub(super) fn apply_pending_message_emote_scope(channel: &str, message_id: &str) {
    let mut pending = PENDING_MESSAGE_EMOTE_SCOPES.lock();
    if pending.is_empty() {
        return;
    }
    let channel = channel.to_lowercase();
    let message_id = message_id.to_string();
    if let Some(source_channel) = pending.remove(&(channel.clone(), message_id.clone())) {
        update_buffered_message_emote_lookup_scope(&channel, &message_id, source_channel);
    }
}

pub(super) fn update_buffered_message_emote_lookup_scope(
    channel: &str,
    message_id: &str,
    source_channel: Arc<str>,
) -> bool {
    CHAT_MESSAGES.get_mut(channel).is_some_and(|mut messages| {
        messages.update_by_id(message_id, |message| {
            message.emote_lookup_channel = Some(Arc::clone(&source_channel));
            message.emote_lookup_source_id = None;
        })
    })
}

pub(super) fn reparse_message_slots(
    msg: &mut ChatMessage,
    fallback_channel: &str,
    force_install: bool,
) -> bool {
    let twitch_emotes = parse_twitch_emotes_for_message(msg);
    let emote_lookup_channel = message_emote_lookup_channel(msg, fallback_channel);
    let sender = if msg.flags.is_system {
        crate::backend::emotes::EmoteSender::NONE
    } else {
        crate::backend::emotes::EmoteSender::new(msg.user_id.as_deref(), &msg.sender)
    };
    let new_slots = crate::backend::slots::parser::parse_to_slots_with_gifs(
        &msg.content,
        emote_lookup_channel,
        sender,
        &twitch_emotes,
        msg.twitch_gifs_tag.as_deref(),
        msg.reply_emote_offset,
        msg.flags.bits,
    );
    let new_hash = compute_structure_hash(&new_slots);
    let semantic_changed = !slots_semantically_equal(&msg.slots, &new_slots);
    if !force_install && !semantic_changed {
        return false;
    }
    msg.slots = new_slots.into();
    msg.structure_hash = new_hash;
    semantic_changed
}

/// Install the slots of `reparsed`, a row cloned and reparsed with no lock
/// held, on the resident row it came from. Only the slots are written: the row
/// may have been deleted or redacted since the clone, and a row whose text or
/// emote scope changed keeps the slots that belong to its new state.
fn install_reparsed_slots(
    buffer: &mut MessageBuffer,
    index_hint: Option<usize>,
    reparsed: &ChatMessage,
) -> bool {
    let install = |row: &mut ChatMessage| take_reparsed_slots(row, reparsed);
    let id = reparsed.id.as_ref();
    if index_hint.is_some_and(|index| buffer.update_at_with(index, id, install)) {
        return true;
    }
    buffer
        .index_of(id)
        .is_some_and(|index| buffer.update_at_with(index, id, install))
}

fn take_reparsed_slots(row: &mut ChatMessage, reparsed: &ChatMessage) {
    if row.content == reparsed.content && row.emote_lookup_channel == reparsed.emote_lookup_channel
    {
        row.slots = reparsed.slots.clone();
        row.structure_hash = reparsed.structure_hash;
    }
}

/// Reparse the retained mentions `matches` picks. Returns whether any changed.
fn retokenize_mentions(matches: impl Fn(&str, &ChatMessage) -> bool) -> bool {
    let candidates: Vec<(String, ChatMessage)> = GLOBAL_MENTIONS
        .read()
        .iter()
        .filter(|(channel, message)| !message.flags.is_system && matches(channel, message))
        .cloned()
        .collect();
    let reparsed: HashMap<(String, Arc<str>), ChatMessage> = candidates
        .into_iter()
        .filter_map(|(channel, mut message)| {
            reparse_message_slots(&mut message, &channel, false)
                .then(|| ((channel, Arc::clone(&message.id)), message))
        })
        .collect();
    if reparsed.is_empty() {
        return false;
    }
    for (channel, message) in GLOBAL_MENTIONS.write().iter_mut() {
        let key = (channel.clone(), Arc::clone(&message.id));
        if let Some(reparsed) = reparsed.get(&key) {
            take_reparsed_slots(message, reparsed);
        }
    }
    notify_mentions_changed();
    true
}

/// Parse the mentions restored from disk, of `channel` or of all, while a split
/// shows them: they are saved without their emotes. Rows that arrived this
/// session keep the emotes they came with.
pub(crate) fn parse_restored_mentions(channel: Option<String>) {
    if !mentions_split_open() {
        return;
    }
    crate::backend::bridge::RUNTIME.spawn_blocking(move || {
        retokenize_mentions(|mention_channel, message| {
            message.flags.is_from_cache
                && channel
                    .as_deref()
                    .is_none_or(|channel| channel == mention_channel)
        });
    });
}

/// Reparse the resident rows `user_id` sent in `channels` after that user's
/// 7TV personal emote set loaded or changed.
pub fn retokenize_user_messages(user_id: &str, channels: &[Arc<str>]) {
    let channels = channels.iter().map(|channel| channel.to_lowercase());
    let sent_by_user = |_: &str, msg: &ChatMessage| {
        !msg.flags.is_system && msg.user_id.as_deref() == Some(user_id)
    };
    if retokenize_matching_messages(channels, sent_by_user) | retokenize_mentions(sent_by_user) {
        bump_chat_version();
    }
}

/// Reparse the rows sent with Bits that use the cheermotes of `source_channel`
/// after that set arrived or changed. Shared Chat puts them in other channels'
/// buffers too.
pub(crate) fn retokenize_cheers(source_channel: &str) {
    let uses_set = |channel: &str, msg: &ChatMessage| {
        msg.flags.bits > 0 && message_emote_lookup_channel(msg, channel) == source_channel
    };
    let channels: Vec<String> = CHAT_MESSAGES.iter().map(|r| r.key().clone()).collect();
    if retokenize_matching_messages(channels, uses_set) | retokenize_mentions(uses_set) {
        bump_chat_version();
    }
}

/// Reparse the resident rows of `channels` that `matches` picks. Returns
/// whether any row changed.
fn retokenize_matching_messages(
    channels: impl IntoIterator<Item = String>,
    matches: impl Fn(&str, &ChatMessage) -> bool,
) -> bool {
    let mut any_updated = false;
    for channel in channels {
        let candidates: Vec<ChatMessage> = match CHAT_MESSAGES.get(&channel) {
            Some(buffer) => buffer
                .iter()
                .filter(|msg| matches(&channel, msg))
                .cloned()
                .collect(),
            None => continue,
        };
        let updated: Vec<ChatMessage> = candidates
            .into_iter()
            .filter_map(|mut msg| reparse_message_slots(&mut msg, &channel, false).then_some(msg))
            .collect();
        if updated.is_empty() {
            continue;
        }
        if let Some(mut buffer) = CHAT_MESSAGES.get_mut(&channel) {
            for msg in &updated {
                install_reparsed_slots(&mut buffer, None, msg);
            }
        }
        any_updated = true;
        crate::backend::observers::get_observer_registry().notify(
            &channel,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }
    any_updated
}

pub(super) fn retokenize_channel_messages_if_current(
    channel: &str,
    is_current: &impl Fn() -> bool,
) -> bool {
    let messages_to_process: Vec<(usize, ChatMessage)> = match CHAT_MESSAGES.get(channel) {
        Some(buffer) => buffer
            .iter()
            .enumerate()
            .filter(|(_, msg)| !msg.flags.is_system)
            .map(|(idx, msg)| (idx, msg.clone()))
            .collect(),
        None => {
            return false;
        }
    };

    let mut updated_messages: Vec<(usize, ChatMessage)> =
        Vec::with_capacity(messages_to_process.len() / 10);
    for (idx, mut msg) in messages_to_process {
        let old_hash = msg.structure_hash;
        let emote_lookup_channel = message_emote_lookup_channel(&msg, channel).to_string();
        if reparse_message_slots(&mut msg, channel, false) {
            if crate::log::emote_trace_enabled() {
                let preview = msg.content.chars().take(60).collect::<String>();
                crate::log_emotes!(
                    debug,
                    "[RETOKENIZE] Message '{}' structure changed (ch={}, emote_ch={}): old_hash={}, new_hash={}, slots: {:?}",
                    preview,
                    channel,
                    emote_lookup_channel,
                    old_hash,
                    msg.structure_hash,
                    msg.slots
                        .iter()
                        .map(|s| match s {
                            crate::backend::slots::MessageSlot::Text(t) => {
                                let text_preview = t.chars().take(15).collect::<String>();
                                format!("Text({})", text_preview)
                            }
                            crate::backend::slots::MessageSlot::Emote(e) =>
                                format!("Emote({})", e.name),
                            crate::backend::slots::MessageSlot::TwitchEmote { name, .. } =>
                                format!("TwitchEmote({})", name),
                            _ => "Other".to_string(),
                        })
                        .collect::<Vec<_>>()
                );
            }
            updated_messages.push((idx, msg));
        }
    }

    let updated_count = updated_messages.len();

    if !is_current() {
        return false;
    }

    if !updated_messages.is_empty()
        && is_current()
        && let Some(mut buffer) = CHAT_MESSAGES.get_mut(channel)
    {
        for (idx, updated_msg) in updated_messages {
            if !is_current() {
                return false;
            }
            install_reparsed_slots(&mut buffer, Some(idx), &updated_msg);
        }
    }

    if !is_current() {
        return false;
    }

    if updated_count > 0 {
        crate::log_emotes!(
            info,
            "Re-tokenized {} messages for channel {}",
            updated_count,
            channel
        );

        crate::backend::observers::get_observer_registry().notify(
            channel,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }

    bump_chat_version();
    updated_count > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn row(id: &str, channel: &str, source: Option<&str>, bits: u32) -> ChatMessage {
        let slots = vec![MessageSlot::text("Cheer100 hi")];
        ChatMessage {
            id: id.into(),
            channel: channel.into(),
            emote_lookup_channel: source.map(Arc::from),
            sender: "luna".into(),
            content: "Cheer100 hi".into(),
            structure_hash: compute_structure_hash(&slots),
            slots: slots.into(),
            flags: crate::backend::models::MessageFlags {
                bits,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn cheers_are_reparsed_wherever_the_new_set_applies() {
        let host = "cheer-host";
        let source = "cheer-source";
        let mut buffer = MessageBuffer::with_default_capacity();
        for (id, row_source, bits) in [
            ("shared", Some(source), 100),
            ("no-bits", Some(source), 0),
            ("other-set", None, 100),
        ] {
            buffer.push(row(id, host, row_source, bits));
        }
        CHAT_MESSAGES.insert(host.to_string(), buffer);
        crate::backend::cheermotes::install_test_set(source);
        crate::backend::cheermotes::install_test_set(host);

        retokenize_cheers(source);
        let cheers = || {
            let buffer = CHAT_MESSAGES.get(host).expect("the buffer");
            buffer
                .iter()
                .filter(|row| matches!(row.slots[0], MessageSlot::Cheermote(_)))
                .map(|row| row.id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(cheers(), ["shared"]);

        // A later reparse of every row keeps the cheermote.
        retokenize_channel_messages_if_current(host, &|| true);
        assert_eq!(cheers(), ["shared", "other-set"]);
        CHAT_MESSAGES.remove(host);
    }
}
