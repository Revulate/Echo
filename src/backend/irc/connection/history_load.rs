//! Loading recent-message history and filling gaps after a reconnect.

use super::*;
use crate::backend::history::HistoryRows;

/// When each channel's history last finished loading. Used to skip the
/// connect-time streaming reload right after the startup prefetch while still
/// allowing reconnect gap-fill (which happens outside the skip window).
pub(super) static HISTORY_LOADED_AT: LazyLock<Mutex<HashMap<String, std::time::Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) const HISTORY_RELOAD_SKIP_WINDOW_SECS: u64 = 30;

pub(super) fn record_history_loaded_now(channel_lower: &str) {
    HISTORY_LOADED_AT
        .lock()
        .insert(channel_lower.to_string(), std::time::Instant::now());
}

/// True once a recent-messages pass has completed for the channel since it was
/// opened. A failed pass leaves this false and posts an error row instead.
pub fn is_history_loaded(channel: &str) -> bool {
    let channel = channel.trim().trim_start_matches('#').to_lowercase();
    HISTORY_LOADED_AT.lock().contains_key(&channel)
}

pub(super) fn history_recently_loaded(channel: &str) -> bool {
    let channel_lower = channel.to_lowercase();
    HISTORY_LOADED_AT
        .lock()
        .get(&channel_lower)
        .is_some_and(|loaded_at| {
            loaded_at.elapsed() < std::time::Duration::from_secs(HISTORY_RELOAD_SKIP_WINDOW_SECS)
        })
}

pub(super) static HISTORY_LOADED_CHANNELS: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// True while `load_channel_history_async` owns the channel's first history
/// pass: it claimed the channel but has not recorded a completed load yet.
/// A failed pass releases the claim, so a later join fetches again.
pub(super) fn history_load_in_flight(channel: &str) -> bool {
    let channel_lower = channel.to_lowercase();
    HISTORY_LOADED_CHANNELS.lock().contains(&channel_lower)
        && !HISTORY_LOADED_AT.lock().contains_key(&channel_lower)
}

/// Spawn history loading for a channel (call after join_channel_immediately succeeds)
/// This is an async function that should be spawned on the runtime
pub async fn spawn_history_load(channel: String) {
    if crate::bench::ui_fixture::is_fixture_channel(&channel) {
        crate::log_irc!(
            debug,
            "Skipping history hydration for hermetic UI fixture channel {}",
            channel
        );
        return;
    }
    super::wait_for_pending_streamer_detection().await;
    load_channel_history_async(&channel).await;
}

/// Recheck the current blocked membership at the final history commit, after
/// network/cache loading and message parsing have completed.
pub(super) fn track_visible_history_chatter(channel: &str, message: &ChatMessage) {
    if message.flags.is_system
        || message.flags.is_usernotice
        || message.sender.trim().is_empty()
        || message.sender.eq_ignore_ascii_case("system")
    {
        return;
    }
    let display_name = if message.display_name.trim().is_empty() {
        message.sender.as_ref()
    } else {
        message.display_name.as_ref()
    };
    track_chatter(
        channel,
        message.sender.as_ref(),
        display_name,
        message.color.as_deref().map(str::to_owned),
    );
}

pub(super) fn seed_chatters_from_visible_buffer(channel: &str) {
    let rows: Vec<_> = CHAT_MESSAGES
        .get(channel)
        .map(|buffer| {
            buffer
                .iter()
                .filter(|message| {
                    !message.flags.is_system
                        && !message.flags.is_usernotice
                        && !message.sender.trim().is_empty()
                        && !message.sender.eq_ignore_ascii_case("system")
                })
                .map(|message| {
                    (
                        message.sender.to_string(),
                        message.display_name.to_string(),
                        message.color.as_deref().map(str::to_owned),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    for (sender, display_name, color) in rows {
        let display_name = if display_name.trim().is_empty() {
            sender.as_str()
        } else {
            display_name.as_str()
        };
        track_chatter(channel, &sender, display_name, color);
    }
}

/// Take the rows the channel's buffer already holds out of a history batch and
/// return them; repeats within the batch are dropped.
pub(super) fn take_buffered_history_rows(
    messages: &mut Vec<ChatMessage>,
    buffer: Option<&MessageBuffer>,
) -> Vec<ChatMessage> {
    let mut seen_ids = HashSet::with_capacity(messages.len());
    let mut buffered = Vec::new();
    for message in std::mem::take(messages) {
        if !seen_ids.insert(message.id.clone()) {
            continue;
        }
        if buffer.is_some_and(|buffer| buffer.contains_id(message.id.as_ref())) {
            buffered.push(message);
        } else {
            messages.push(message);
        }
    }
    buffered
}

/// Mark rows that are about to join the buffer from history. A message the
/// buffer already received live is not among them.
fn mark_history_rows(messages: &mut [ChatMessage]) {
    for message in messages {
        message.flags.is_history = true;
    }
}

/// Give the buffer's rows from the disk cache what was just decided about the
/// same messages: their highlights follow rules and switches changed since they
/// were saved, and rows of older cache formats get the flags those did not
/// hold. Rows that arrived live keep theirs. `with_filter_facts` adds what only
/// split filters read; the disk cache saves none of it, so without a split
/// filter to use it, it would change nearly every row for nothing. Returns the
/// ids of the rows that changed.
fn adopt_history_decisions(
    buffer: &mut MessageBuffer,
    decided: &[ChatMessage],
    with_filter_facts: bool,
) -> HashSet<Arc<str>> {
    let decided: HashMap<&str, &ChatMessage> = decided
        .iter()
        .map(|message| (message.id.as_ref(), message))
        .collect();
    let mut changed_ids = HashSet::new();
    if decided.is_empty() {
        return changed_ids;
    }
    buffer.reconcile(|row| {
        let Some(decided) = decided
            .get(row.id.as_ref())
            .filter(|_| row.flags.is_from_cache)
        else {
            return MessageReconcileAction::Keep;
        };
        let flags = crate::backend::models::MessageFlags {
            highlight_type: decided.flags.highlight_type.clone(),
            is_first_message: decided.flags.is_first_message,
            is_shared_chat: decided.flags.is_shared_chat,
            is_elevated_message: decided.flags.is_elevated_message,
            is_hype_chat: decided.flags.is_hype_chat,
            bits: decided.flags.bits,
            filter_facts: if with_filter_facts {
                decided.flags.filter_facts.clone()
            } else {
                row.flags.filter_facts.clone()
            },
            ..row.flags.clone()
        };
        let mut changed = flags != row.flags;
        let bits_changed = flags.bits != row.flags.bits;
        row.flags = flags;
        if bits_changed {
            // Older cache formats did not hold the amount, so the row was
            // parsed without its cheermotes.
            let channel = Arc::clone(&row.channel);
            reparse_message_slots(row, &channel, false);
        }
        if let (Some(reply), Some(decided)) = (row.reply.as_mut(), decided.reply.as_ref())
            && reply.thread_root_id != decided.thread_root_id
        {
            reply.thread_root_id = decided.thread_root_id.clone();
            changed = true;
        }
        if !changed {
            return MessageReconcileAction::Keep;
        }
        changed_ids.insert(row.id.clone());
        MessageReconcileAction::Mutated
    });
    changed_ids
}

/// Merge history rows into the channel's buffer and return how many joined it.
/// Rows it already holds from the disk cache take over what was decided about
/// them now. The mentions among the batch are offered to Activity.
pub(super) async fn merge_visible_history_messages(channel: &str, rows: HistoryRows) -> usize {
    if READ_SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        return 0;
    }
    let HistoryRows {
        mut messages,
        mention_ids,
        decided_for,
    } = rows;
    prepare_history_emote_scopes(&mut messages, channel).await;
    // Rows the buffer holds need no parsing. The commit checks again under the
    // gate, for rows that arrive meanwhile.
    let mut buffered =
        take_buffered_history_rows(&mut messages, CHAT_MESSAGES.get(channel).as_deref());
    // Retokenize before taking the gate: every live PRIVMSG commit and the
    // UI's visible-row reads wait on it, and a large history batch takes
    // milliseconds to parse, so it runs on the blocking pool rather than a
    // runtime worker that IRC ingest shares. A catalog that changed while
    // parsing gets one more pass under the gate so committed rows match the
    // current catalog.
    let mut parsed_against = history_emote_versions(channel);
    let reparse_channel = channel.to_string();
    let Ok(mut messages) = tokio::task::spawn_blocking(move || {
        for message in &mut messages {
            reparse_message_slots(message, &reparse_channel, true);
        }
        messages
    })
    .await
    else {
        return 0;
    };
    crate::backend::history::preload_emotes_from_history(&messages, channel);
    let mut visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    if READ_SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
        return 0;
    }
    if history_emote_versions(channel) != parsed_against {
        // Drop the global commit gate before reparsing the batch off-thread so
        // live PRIVMSG commits and UI visible-row reads are not blocked.
        drop(visibility_commit);
        parsed_against = history_emote_versions(channel);
        let reparse_channel = channel.to_string();
        messages = match tokio::task::spawn_blocking(move || {
            for message in &mut messages {
                reparse_message_slots(message, &reparse_channel, true);
            }
            messages
        })
        .await
        {
            Ok(parsed) => parsed,
            Err(_) => return 0,
        };
        crate::backend::history::preload_emotes_from_history(&messages, channel);
        visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
        if READ_SHUTDOWN_REQUESTED.load(Ordering::Acquire) {
            return 0;
        }
        if history_emote_versions(channel) != parsed_against {
            for message in &mut messages {
                reparse_message_slots(message, channel, true);
            }
        }
    }
    let mut messages = crate::backend::history::apply_blocked_visibility(messages, channel);
    if is_channel_closed(channel) {
        crate::log_irc!(
            debug,
            "Dropping late history rows for closed channel {}",
            channel
        );
        return 0;
    }
    if messages.is_empty() && buffered.is_empty() {
        return 0;
    }
    let decided_now = decided_for
        .as_deref()
        .is_some_and(|account| account == get_username_lowercase());
    let with_filter_facts = crate::backend::split_filters::any_saved();
    let defer_visibility = crate::backend::blocked_users::initial_visibility_pending();
    let mut inserted_ids = Vec::new();
    let mut buffer = CHAT_MESSAGES
        .entry(channel.to_string())
        .or_insert_with(MessageBuffer::with_default_capacity);
    buffered.extend(take_buffered_history_rows(&mut messages, Some(&buffer)));
    let changed_ids = if decided_now {
        adopt_history_decisions(&mut buffer, &buffered, with_filter_facts)
    } else {
        HashSet::new()
    };
    if defer_visibility {
        let remaining =
            crate::backend::blocked_users::pending_channel_capacity_remaining_commit_held(
                &visibility_commit,
            );
        if messages.len() > remaining {
            let drop_count = messages.len() - remaining;
            messages.drain(..drop_count);
            log_pending_channel_overflow();
        }
        inserted_ids.extend(messages.iter().map(|message| message.id.clone()));
    }
    let admitted = messages.len();
    if !defer_visibility {
        for message in &messages {
            track_visible_history_chatter(channel, message);
        }
    }
    // Including those already buffered: a row may have come from the disk
    // cache, saved by a run that ended before Activity took it in.
    let mentions: Vec<ChatMessage> = if mention_ids.is_empty() {
        Vec::new()
    } else {
        buffer
            .iter()
            .chain(&messages)
            .filter(|message| mention_ids.contains(&message.id))
            .cloned()
            .collect()
    };
    mark_history_rows(&mut messages);
    buffer.merge_history(messages);
    if defer_visibility {
        inserted_ids.retain(|id| buffer.contains_id(id.as_ref()));
    }
    drop(buffer);
    for message_id in inserted_ids {
        defer_buffered_row_visibility_commit_held(&visibility_commit, channel, message_id.as_ref());
    }
    record_history_mentions_visibility_commit_held(
        &visibility_commit,
        decided_for.as_deref().unwrap_or_default(),
        channel,
        mentions,
    );
    drop(visibility_commit);
    if !changed_ids.is_empty() {
        crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
            &changed_ids,
        );
        crate::backend::history_cache::persist_channel_history_soon(channel);
        bump_chat_version();
        // `HistoryLoaded` only adds rows; this one replaces changed ones.
        crate::backend::observers::get_observer_registry().notify(
            channel,
            crate::backend::observers::ChannelEvent::MessagesRetokenized,
        );
    }
    admitted
}

pub(super) fn history_emote_versions(channel: &str) -> (u32, u32, u32) {
    (
        crate::backend::emotes::get_global_emote_version(),
        crate::backend::emotes::get_emote_cache_version(channel),
        crate::backend::cheermotes::version(),
    )
}

pub(super) async fn prepare_history_emote_scopes(
    messages: &mut [ChatMessage],
    fallback_channel: &str,
) {
    use futures_util::StreamExt;
    let _ = tokio::time::timeout(
        INITIAL_GLOBAL_EMOTE_READY_TIMEOUT,
        crate::backend::emotes::wait_for_initial_catalogs_ready(),
    )
    .await;
    let preparation = async {
        let mut unresolved_by_id: HashMap<String, Vec<usize>> = HashMap::new();
        for (index, message) in messages.iter().enumerate() {
            if message.emote_lookup_channel.as_deref() == Some("")
                && let Some(source_id) = message.emote_lookup_source_id.as_deref()
            {
                unresolved_by_id
                    .entry(source_id.to_string())
                    .or_default()
                    .push(index);
            }
        }

        let mut resolutions = futures_util::stream::iter(unresolved_by_id)
            .map(|(source_id, indices)| async move {
                let source_login =
                    crate::backend::twitch_api::get_channel_login_by_id_cached(&source_id).await;
                (source_id, indices, source_login)
            })
            .buffer_unordered(4);
        while let Some((source_id, indices, source_login)) = resolutions.next().await {
            if let Some(source_login) = source_login {
                crate::backend::twitch_api::cache_channel_id(&source_login, &source_id);
                let source_login: Arc<str> = source_login.into();
                for index in indices {
                    messages[index].emote_lookup_channel = Some(Arc::clone(&source_login));
                    messages[index].emote_lookup_source_id = None;
                }
            }
        }

        let mut sources = HashSet::new();
        if !crate::backend::whispers::is_whispers_channel(fallback_channel) {
            sources.insert(fallback_channel.to_string());
        }
        for message in messages.iter() {
            if let Some(source) = message
                .emote_lookup_channel
                .as_deref()
                .filter(|source| !source.is_empty())
            {
                sources.insert(source.to_string());
            }
        }
        futures_util::stream::iter(sources)
            .map(|source| async move {
                ensure_channel_emotes_ready_for_history(&source, None).await
            })
            .buffer_unordered(4)
            .collect::<Vec<_>>()
            .await;
    };
    let _ = tokio::time::timeout(HISTORY_EMOTE_READY_TIMEOUT, preparation).await;
}

/// Publish a history snapshot under the same gate as membership replacement.
/// Retokenization stays outside the gate; this final prune/snapshot/observer
/// commit makes its result current without holding the gate during parsing.
pub(super) fn notify_visible_history_loaded(channel: &str) -> bool {
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let blocked_rows_changed = apply_blocked_user_filter_to_channel(channel);
    if crate::backend::blocked_users::initial_visibility_pending() {
        return false;
    }
    let messages_for_observers =
        snapshot_channel_messages_for_observers(&visibility_commit, channel);
    drop(visibility_commit);
    crate::backend::observers::get_observer_registry().notify(
        channel,
        crate::backend::observers::ChannelEvent::HistoryLoaded(messages_for_observers),
    );
    // The channel's emotes are known by now.
    parse_restored_mentions(Some(channel.to_lowercase()));
    if blocked_rows_changed {
        dispatch_blocked_channel_refreshes(HashSet::from([channel.to_lowercase()]));
    }
    true
}

/// Load channel history asynchronously (extracted for reuse)
/// Prevents duplicate loads from multiple splits showing the same channel
pub(super) async fn load_channel_history_async(channel: &str) {
    let channel_lower = channel.to_lowercase();

    {
        let mut loaded = HISTORY_LOADED_CHANNELS.lock();

        if loaded.contains(&channel_lower) {
            crate::log_irc!(
                debug,
                "History already loaded for {}, skipping duplicate load",
                channel
            );
            return;
        }

        loaded.insert(channel_lower.clone());
    }

    crate::backend::emote_candidates::mark_channel_loading(&channel_lower);

    // The disk merge can wait a long time on emote readiness (shared-chat rows
    // resolve their source channels over the network), so the network fetch
    // runs alongside it instead of after it. Join-time fetches skip while this
    // pass is in flight, so it must not be held up by the disk merge.
    let cached = async {
        // The file read and decode are synchronous, so they run on the
        // blocking pool.
        let load_channel = channel.to_string();
        let local = tokio::task::spawn_blocking(move || {
            crate::backend::history::load_shown_cached_history(&load_channel)
        })
        .await
        .unwrap_or_default();
        if local.is_empty() {
            return;
        }
        let rows = HistoryRows {
            messages: local,
            ..Default::default()
        };
        let n = merge_visible_history_messages(channel, rows).await;
        if n > 0 && notify_visible_history_loaded(channel) {
            bump_chat_version();
            crate::diagnostics::startup_metrics::record(
                crate::diagnostics::startup_metrics::StartupMarker::CachedHistoryCommitted,
            );
        }

        crate::log_irc!(
            info,
            "Eager-loaded {} cached history messages for {} (instant paint)",
            n,
            channel
        );
    };

    let network = async {
        match crate::backend::history::fetch_recent_messages_streaming(channel).await {
            Ok(result) => {
                if let Some(error) = result.cache_fallback_error.as_deref() {
                    add_history_error_message(
                        channel,
                        "Showing cached history because recent messages could not be loaded.",
                        error,
                    );
                } else {
                    remove_history_error_message(channel);
                }

                crate::log_irc!(
                    info,
                    "Loaded {} initial history messages for {} (immediate)",
                    result.rows.messages.len(),
                    channel
                );

                let rows = result.rows;
                if merge_visible_history_messages(channel, rows).await > 0 {
                    crate::backend::history_cache::persist_channel_history_soon(channel);
                }
                record_history_loaded_now(&channel_lower);

                if notify_visible_history_loaded(channel) {
                    bump_chat_version();
                }
            }
            Err(e) => {
                crate::log_irc!(
                    warn,
                    "Immediate history fetch failed for {}: {}",
                    channel,
                    e
                );
                add_history_error_message(channel, "Recent messages could not be loaded.", &e);

                {
                    let mut loaded = HISTORY_LOADED_CHANNELS.lock();
                    loaded.remove(&channel_lower);
                }
            }
        }
    };

    tokio::join!(cached, network);
}

/// Fill in missing messages for a channel after reconnection
/// Uses per-channel disconnect state to:
/// 1. Calculate how many messages to fetch based on disconnect duration
/// 2. Filter messages to only those after the last received message
/// 3. Insert at correct chronological position
///
/// Uses DashMap for per-channel access and MessageBuffer for O(N) merge
pub(super) async fn fill_in_missing_messages(channel: &str) -> Result<usize, String> {
    let channel_lower = channel.to_lowercase();

    let disconnect_state = match take_channel_disconnect_state(&channel_lower) {
        Some(state) => state,
        None => {
            crate::log_irc!(
                debug,
                "No disconnect state for {}, skipping gap-fill",
                channel_lower
            );
            return Ok(0);
        }
    };

    let now_ms = crate::utils::unix_now_ms();
    let disconnect_secs = (now_ms - disconnect_state.disconnect_time_ms) / 1000;
    let limit = crate::config::calculate_adaptive_history_limit(disconnect_secs);

    crate::log_irc!(
        info,
        "Gap-fill {}: disconnect was {}s ago, fetching up to {} messages (last_msg_ts: {})",
        channel_lower,
        disconnect_secs,
        limit,
        disconnect_state.last_message_time_ms
    );

    let fetched = match crate::backend::history::fetch_recent_messages_with_limit_tokenized(
        &channel_lower,
        limit,
        false,
    )
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            restore_channel_disconnect_state(&channel_lower, disconnect_state);
            return Err(error);
        }
    };

    if fetched.messages.is_empty() {
        return Ok(0);
    }

    let existing_ids: HashSet<Arc<str>> = CHAT_MESSAGES
        .get(&channel_lower)
        .map(|buffer| buffer.iter().map(|m| m.id.clone()).collect())
        .unwrap_or_default();

    let disconnect_ts = disconnect_state.last_message_time_ms;
    let gap_messages: Vec<ChatMessage> = fetched
        .messages
        .into_iter()
        .filter(|msg| msg.timestamp > disconnect_ts && !existing_ids.contains(&msg.id))
        .collect();

    if gap_messages.is_empty() {
        crate::log_irc!(
            debug,
            "No new gap messages for {} (filtered by timestamp/existing)",
            channel_lower
        );
        return Ok(0);
    }

    let gap_messages: Vec<ChatMessage> = gap_messages
        .into_iter()
        .filter(|msg| mark_message_seen(&channel_lower, &msg.id))
        .collect();

    if gap_messages.is_empty() {
        crate::log_irc!(
            debug,
            "No new gap messages for {} (all duplicates in dedup cache)",
            channel_lower
        );
        return Ok(0);
    }

    let gap_rows = HistoryRows {
        messages: gap_messages,
        ..fetched
    };
    let gap_count = merge_visible_history_messages(&channel_lower, gap_rows).await;
    if gap_count == 0 {
        crate::log_irc!(
            debug,
            "No visible gap messages remained for {} after final blocked-user recheck",
            channel_lower
        );
        return Ok(0);
    }
    crate::backend::history_cache::persist_channel_history_soon(&channel_lower);

    if notify_visible_history_loaded(&channel_lower) {
        bump_chat_version();
    }

    crate::log_irc!(
        info,
        "Gap-fill: Inserted {} gap messages for channel {}",
        gap_count,
        channel_lower
    );

    Ok(gap_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::models::MessageFlags;
    use core::prelude::v1::test;

    fn row(id: &str, highlight_type: Option<HighlightType>, is_from_cache: bool) -> ChatMessage {
        ChatMessage {
            id: id.into(),
            reply: Some(ReplyInfo {
                parent_msg_id: "parent".into(),
                ..Default::default()
            }),
            flags: MessageFlags {
                highlight_type,
                is_from_cache,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn cached_rows_take_over_what_was_just_decided() {
        let first = || Some(HighlightType::FirstMessage);
        let mut buffer = MessageBuffer::with_default_capacity();
        buffer.merge_history(vec![
            // First message was switched off since.
            row("off", first(), true),
            // A rule was added since, and the old format held no flags.
            row("on", None, true),
            row("same", first(), true),
            row("live", first(), false),
        ]);
        let rule = Some(HighlightType::CustomPhrase {
            pattern: "drops".to_string(),
            color: None,
        });
        let mut on = row("on", rule.clone(), false);
        on.flags.bits = 100;
        on.reply.as_mut().expect("a reply").thread_root_id = Some("root".into());
        let mut batch = vec![
            row("off", None, false),
            on,
            row("same", first(), false),
            row("live", None, false),
            row("new", None, false),
            row("new", None, false),
        ];

        let buffered = take_buffered_history_rows(&mut batch, Some(&buffer));
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].id.as_ref(), "new");
        let mut changed: Vec<_> = adopt_history_decisions(&mut buffer, &buffered, false)
            .into_iter()
            .collect();
        changed.sort();
        assert_eq!(changed, ["off".into(), "on".into()]);

        let held = |id: &str| buffer.iter().find(|row| row.id.as_ref() == id).unwrap();
        assert_eq!(held("off").flags.highlight_type, None);
        assert_eq!(held("on").flags.highlight_type, rule);
        assert_eq!(held("on").flags.bits, 100);
        let reply = held("on").reply.as_ref().expect("a reply");
        assert_eq!(reply.root_id(), "root");
        assert_eq!(held("same").flags.highlight_type, first());
        assert_eq!(held("live").flags.highlight_type, first());
    }

    #[test]
    fn a_cached_row_that_learns_its_bits_gets_its_cheermotes() {
        let channel = "cheer-adopted";
        crate::backend::cheermotes::install_test_set(channel);
        let cheer = |bits: u32, is_from_cache: bool| {
            let mut message = row("cheer", None, is_from_cache);
            message.channel = channel.into();
            message.content = "Cheer100".into();
            message.slots = vec![MessageSlot::text("Cheer100")].into();
            message.flags.bits = bits;
            message
        };
        let mut buffer = MessageBuffer::with_default_capacity();
        buffer.merge_history(vec![cheer(0, true)]);
        let changed = adopt_history_decisions(&mut buffer, &[cheer(100, false)], false);
        assert_eq!(changed.len(), 1);
        let held = buffer.iter().next().expect("the row");
        assert!(matches!(held.slots.as_ref(), [MessageSlot::Cheermote(_)]));
    }

    #[test]
    fn only_rows_that_join_from_history_are_marked_as_history() {
        let mut buffer = MessageBuffer::with_default_capacity();
        buffer.push(row("live", None, false));
        let mut batch = vec![row("live", None, false), row("older", None, false)];

        take_buffered_history_rows(&mut batch, Some(&buffer));
        mark_history_rows(&mut batch);
        buffer.merge_history(batch);

        let is_history = |id: &str| {
            let row = buffer.iter().find(|row| row.id.as_ref() == id).unwrap();
            row.flags.is_history
        };
        assert!(is_history("older"));
        assert!(!is_history("live"));
    }

    #[test]
    fn cached_rows_take_filter_facts_only_for_split_filters() {
        let mut buffer = MessageBuffer::with_default_capacity();
        buffer.merge_history(vec![row("sub", None, true)]);
        let mut decided = row("sub", None, false);
        decided.flags.filter_facts.sub_months = 14;
        let decided = [decided];

        assert!(adopt_history_decisions(&mut buffer, &decided, false).is_empty());
        assert_eq!(
            adopt_history_decisions(&mut buffer, &decided, true).len(),
            1
        );
        let held = buffer.iter().next().expect("the row");
        assert_eq!(held.flags.filter_facts.sub_months, 14);
        assert!(adopt_history_decisions(&mut buffer, &decided, true).is_empty());
    }
}
