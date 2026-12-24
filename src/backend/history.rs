//! Recent-message history for a channel: fetched from the recent-messages
//! service when a channel opens or reconnects, with the local history cache as
//! the fallback.

use super::irc::format::{CTCP_ACTION_PREFIX_CHARS, strip_ctcp_action};
use super::irc::{
    AccountRelation, MessageSource, PrivmsgFacts, PrivmsgOutcome, PrivmsgRules, PrivmsgTagFacts,
    UsernoticeFacts, run_usernotice_filters, shown_usernotice_highlight, usernotice_filter_facts,
    usernotice_system_text,
};
use super::models::{ChatMessage, HighlightType, MessageFlags, SystemMessageType};
use super::slots::compute_structure_hash;
use super::slots::parser::{parse_emotes_tag_with_offset, parse_to_slots};
use backon::ExponentialBuilder;
use backon::Retryable;
use chrono::Utc;
use rustc_hash::FxHashMap;
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Zonian merges recent-messages.robotty.de with logs instances and fails over
/// between them server-side.
const RECENT_MESSAGES_API: &str = "https://logs.zonian.dev/api/v2/recent-messages";
/// Used directly only when the Zonian host itself is unreachable or erroring.
const RECENT_MESSAGES_FALLBACK_API: &str =
    "https://recent-messages.robotty.de/api/v2/recent-messages";

/// Recent-message fetches gate reconnect and wake recovery, so a stalled host
/// must fail instead of pinning them.
static HISTORY_HTTP_CLIENT: std::sync::LazyLock<crate::backend::http::ClientCache> =
    std::sync::LazyLock::new(|| crate::backend::http::ClientCache::new(build_history_http_client));

fn build_history_http_client() -> reqwest::Client {
    crate::backend::http::client_builder()
        .timeout(Duration::from_secs(15))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap_or_else(|error| {
            crate::log_net!(
                error,
                "Failed to create recent-messages HTTP client: {error}"
            );
            crate::backend::http::timed_client(Duration::from_secs(15))
        })
}
const DEFAULT_LIMIT: u32 = 500;
const HISTORY_EMOTE_PRELOAD_MESSAGE_LIMIT: usize = 80;
const HISTORY_EMOTE_PRELOAD_URL_LIMIT: usize = 96;

/// Rows of the recent-messages service, oldest first.
#[derive(Default)]
pub struct HistoryRows {
    pub messages: Vec<ChatMessage>,
    /// Ids of the rows that belong in Activity Mentions.
    pub mention_ids: HashSet<Arc<str>>,
    /// Login the highlights and `mention_ids` were just decided for, empty
    /// when signed out. `None` for rows of the local cache, whose highlights
    /// date from when they were saved and which name no mentions.
    pub decided_for: Option<String>,
}

pub struct HistoryFetchResult {
    pub rows: HistoryRows,
    pub cache_fallback_error: Option<String>,
}

/// Extract and preload emote URLs from message history
/// Background preloading ensures emotes are ready before messages enter viewport
pub(crate) fn preload_emotes_from_history(messages: &[ChatMessage], channel: &str) {
    use super::slots::MessageSlot;
    use rustc_hash::FxHashSet;
    use std::sync::Arc;

    crate::log_net!(
        info,
        "ENTRY: Processing {} messages for channel {}",
        messages.len(),
        channel
    );

    let messages_to_scan = messages.len().min(HISTORY_EMOTE_PRELOAD_MESSAGE_LIMIT);
    let estimated_emotes = (messages_to_scan * 3).min(HISTORY_EMOTE_PRELOAD_URL_LIMIT);
    let mut media_requests = Vec::with_capacity(estimated_emotes);
    let mut seen_urls: FxHashSet<Arc<str>> = FxHashSet::default();

    // The size and identity chat displays, so nothing is downloaded twice.
    let resolver = super::slots::resolver::SlotResolver::new(channel);
    'messages: for msg in messages.iter().rev().take(messages_to_scan) {
        for slot in msg.slots.iter() {
            if !matches!(
                slot,
                MessageSlot::Emote(_) | MessageSlot::TwitchEmote { .. } | MessageSlot::Cheermote(_)
            ) {
                continue;
            }
            let Some(emote) = resolver.resolve(slot).into_image_emote() else {
                continue;
            };
            let url = super::emotes::chat_display_url_shared(&emote);
            if seen_urls.insert(Arc::clone(&url)) {
                media_requests.push(super::emotes::media_request_for_url(&emote, &url));
                if media_requests.len() >= HISTORY_EMOTE_PRELOAD_URL_LIMIT {
                    break 'messages;
                }
            }
        }
    }

    if !media_requests.is_empty() {
        crate::log_net!(
            info,
            "Triggering lazy preload for {} unique emotes from newest {} of {} history messages in channel {}",
            media_requests.len(),
            messages_to_scan,
            messages.len(),
            channel
        );
        crate::cache::loader::trigger_lazy_preload_media(
            media_requests,
            crate::cache::loader::PreloadSource::History,
        );
    } else {
        crate::log_net!(
            info,
            "No emotes found in {} messages for channel {}",
            messages.len(),
            channel
        );
    }
}

#[derive(Debug, Deserialize)]
struct RecentMessagesResponse {
    #[serde(default)]
    messages: Vec<String>,
    #[serde(default)]
    error: Option<String>,
}

/// Fetch recent messages with default limit (500)
pub async fn fetch_recent_messages(channel: &str) -> Result<Vec<ChatMessage>, String> {
    fetch_recent_messages_with_limit_tokenized(channel, DEFAULT_LIMIT, true)
        .await
        .map(|rows| rows.messages)
}

pub(crate) fn apply_blocked_visibility(
    mut messages: Vec<ChatMessage>,
    channel: &str,
) -> Vec<ChatMessage> {
    let visibility = crate::backend::irc::blocked_channel_visibility_snapshot(channel);
    messages.retain_mut(|message| {
        if super::irc::is_user_attributed_message(message)
            && visibility.should_hide_sender(message.user_id.as_deref(), message.sender.as_ref())
        {
            return false;
        }
        if message.reply.as_ref().is_some_and(|reply| {
            visibility.should_redact_reply_parent(reply.parent_user_login.as_ref())
        }) {
            message.reply = None;
        }
        true
    });
    messages
}

/// The channel's cached rows that no filter hides, without slots: the merge
/// parses every row against the current catalogs. Empty when the cache is
/// turned off. Blocking file work.
pub(crate) fn load_shown_cached_history(channel: &str) -> Vec<ChatMessage> {
    if !super::settings::get_persist_history_enabled() {
        return Vec::new();
    }
    let mut messages = super::history_cache::load_channel_history(channel, false);
    super::irc::retain_cached_rows_filters_show(&mut messages, channel);
    messages
}

/// Most messages requested from the recent-messages service per channel.
const HISTORY_FETCH_LIMIT: u32 = 800;

/// Fetch a channel's recent messages in one request of up to
/// [`HISTORY_FETCH_LIMIT`], falling back to the local history cache when the
/// service is unavailable. The cache is written once the caller has merged
/// the fetched messages into the channel's buffer.
pub async fn fetch_recent_messages_streaming(channel: &str) -> Result<HistoryFetchResult, String> {
    // Callers of `fetch_recent_messages_streaming` pass the returned rows into
    // `merge_visible_history_messages`, which tokenizes once against the
    // channel's resolved emote catalogs and triggers history emote preloading.
    match fetch_recent_messages_with_limit_tokenized(channel, HISTORY_FETCH_LIMIT, false).await {
        Ok(rows) if !rows.messages.is_empty() => {
            let count = rows.messages.len();

            crate::log_net!(
                info,
                "Loaded {} history messages for {} (API fetch)",
                count,
                channel
            );

            Ok(HistoryFetchResult {
                rows,
                cache_fallback_error: None,
            })
        }
        Ok(_empty) => {
            let load_channel = channel.to_string();
            let cached = tokio::task::spawn_blocking(move || {
                apply_blocked_visibility(load_shown_cached_history(&load_channel), &load_channel)
            })
            .await
            .unwrap_or_default();
            if cached.is_empty() {
                crate::log_net!(
                    info,
                    "No history for {} (no rows from the API, no local cache)",
                    channel
                );
                Ok(HistoryFetchResult {
                    rows: HistoryRows::default(),
                    cache_fallback_error: None,
                })
            } else {
                let count = cached.len();
                crate::log_net!(
                    info,
                    "Loaded {} history messages for {} (local cache, no rows from the API)",
                    count,
                    channel
                );
                Ok(HistoryFetchResult {
                    rows: HistoryRows {
                        messages: cached,
                        ..Default::default()
                    },
                    cache_fallback_error: None,
                })
            }
        }
        Err(e) => {
            let load_channel = channel.to_string();
            let cached = tokio::task::spawn_blocking(move || {
                apply_blocked_visibility(load_shown_cached_history(&load_channel), &load_channel)
            })
            .await
            .unwrap_or_default();
            if cached.is_empty() {
                crate::log_net!(
                    warn,
                    "History API failed for {}: {} (no local cache fallback)",
                    channel,
                    e
                );
                Err(e)
            } else {
                let count = cached.len();
                crate::log_net!(
                    info,
                    "Loaded {} history messages for {} (local cache fallback, API error: {})",
                    count,
                    channel,
                    e
                );
                Ok(HistoryFetchResult {
                    rows: HistoryRows {
                        messages: cached,
                        ..Default::default()
                    },
                    cache_fallback_error: Some(e),
                })
            }
        }
    }
}

/// The recent-messages services to ask, in order, each with its number of
/// retries. Empty when loading recent messages is turned off, so that nothing
/// is requested.
fn recent_messages_hosts(enabled: bool, custom_url: &str) -> Vec<(&str, usize)> {
    if !enabled {
        return Vec::new();
    }
    let custom_base = custom_url.trim().trim_end_matches('/');
    let mut hosts = Vec::with_capacity(3);
    if custom_base.starts_with("https://") || custom_base.starts_with("http://") {
        hosts.push((custom_base, 1));
    }
    hosts.extend([(RECENT_MESSAGES_API, 0), (RECENT_MESSAGES_FALLBACK_API, 3)]);
    hosts
}

/// Ask `hosts` in order until one answers. A refusal of the channel is final;
/// an unreachable host passes the request on to the next.
async fn fetch_raw_recent_messages_from_hosts(
    hosts: &[(&str, usize)],
    channel: &str,
    limit: u32,
) -> Result<Vec<String>, String> {
    let mut last_error = String::new();
    for (index, &(base_url, retries)) in hosts.iter().enumerate() {
        match fetch_raw_recent_messages(base_url, channel, limit, retries).await {
            Ok(raw) => return Ok(raw),
            Err(RecentMessagesError::Rejected(error)) => return Err(error),
            Err(RecentMessagesError::Unavailable(error)) => {
                if index + 1 < hosts.len() {
                    crate::log_net!(
                        warn,
                        "Recent-message API {} failed for {}: {}; trying the next one",
                        crate::log::redact_url(base_url),
                        channel,
                        error
                    );
                }
                last_error = error;
            }
        }
    }
    Err(last_error)
}

/// Fetch recent messages with custom limit (clamped to the API's 800),
/// optionally skipping initial slot tokenization when the caller will filter
/// and tokenize against resolved channel emote catalogs in a single pass.
/// Returns no rows, without a request, when loading them is turned off.
pub async fn fetch_recent_messages_with_limit_tokenized(
    channel: &str,
    limit: u32,
    tokenize: bool,
) -> Result<HistoryRows, String> {
    let custom_url = crate::backend::settings::get_recent_messages_url();
    let hosts = recent_messages_hosts(
        crate::backend::settings::get_load_recent_messages(),
        &custom_url,
    );
    if hosts.is_empty() {
        return Ok(HistoryRows::default());
    }
    let raw_messages =
        fetch_raw_recent_messages_from_hosts(&hosts, channel, limit.min(HISTORY_FETCH_LIMIT))
            .await?;

    let channel_owned = channel.to_string();
    tokio::task::spawn_blocking(move || {
        let username_lower = super::settings::get_username_lowercase();
        let channel_arc: std::sync::Arc<str> = std::sync::Arc::from(channel_owned.as_str());
        let mut messages = Vec::with_capacity(raw_messages.len());
        let mut mention_ids = HashSet::new();

        for raw in raw_messages {
            match twitch_irc::message::IRCMessage::parse(&raw) {
                Ok(msg) => {
                    if let Some((message, in_mentions)) = convert_history_irc_message(
                        msg,
                        &channel_owned,
                        &channel_arc,
                        &username_lower,
                        tokenize,
                    ) {
                        if in_mentions {
                            mention_ids.insert(message.id.clone());
                        }
                        messages.push(message);
                    }
                }
                Err(e) => {
                    crate::log_net!(debug, "Failed to parse IRC message: {} (raw: {})", e, raw);
                }
            }
        }

        HistoryRows {
            messages: apply_blocked_visibility(messages, &channel_owned),
            mention_ids,
            decided_for: Some(username_lower),
        }
    })
    .await
    .map_err(|err| format!("History parse task failed: {err}"))
}

enum RecentMessagesError {
    /// The service answered and refused the channel (e.g. invalid login);
    /// another host would give the same answer.
    Rejected(String),
    /// Transport failure, 5xx/429, or an unparseable body.
    Unavailable(String),
}

async fn fetch_raw_recent_messages(
    base_url: &str,
    channel: &str,
    limit: u32,
    retries: usize,
) -> Result<Vec<String>, RecentMessagesError> {
    let url = format!("{base_url}/{channel}?limit={limit}");
    let client = HISTORY_HTTP_CLIENT.client();

    let attempt = std::sync::atomic::AtomicU32::new(0);
    let fetch = || async {
        let started = std::time::Instant::now();
        let result = client.get(&url).send().await;
        crate::backend::http::log_http_outcome(
            crate::backend::http::LogCategory::Net,
            "GET",
            &url,
            result.as_ref().map(reqwest::Response::status),
            started.elapsed(),
            attempt.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1,
        );
        result
    };

    let backoff = ExponentialBuilder::default()
        .with_min_delay(Duration::from_millis(100))
        .with_max_delay(Duration::from_secs(2))
        .with_max_times(retries);

    let response = fetch
        .retry(backoff)
        .await
        .map_err(|e| RecentMessagesError::Unavailable(format!("Failed to fetch history: {}", e)))?;

    // log_http_outcome already warned with the channel's request path.
    let status = response.status();
    let retryable_status = status.is_server_error() || status.as_u16() == 429;
    let data: RecentMessagesResponse = match response.json().await {
        Ok(data) => data,
        Err(_) if !status.is_success() => {
            return Err(RecentMessagesError::Unavailable(format!(
                "Recent-message API returned HTTP {}",
                status
            )));
        }
        Err(e) => {
            return Err(RecentMessagesError::Unavailable(format!(
                "Failed to parse response: {}",
                e
            )));
        }
    };

    match data.error {
        // A not-yet-joined channel can still carry messages buffered earlier.
        Some(error) if status.is_success() && !data.messages.is_empty() => {
            crate::log_net!(info, "History API note for channel {}: {}", channel, error);
        }
        Some(error) => {
            crate::log_net!(warn, "History API error for channel {}: {}", channel, error);
            let error = format!("Recent-message API error: {}", error);
            return Err(if retryable_status {
                RecentMessagesError::Unavailable(error)
            } else {
                RecentMessagesError::Rejected(error)
            });
        }
        None if !status.is_success() => {
            let error = format!("Recent-message API returned HTTP {}", status);
            return Err(if retryable_status {
                RecentMessagesError::Unavailable(error)
            } else {
                RecentMessagesError::Rejected(error)
            });
        }
        None => {}
    }

    Ok(data.messages)
}

/// Parse one raw IRC line into an Echo chat message for the provided channel.
///
/// This supports chat `PRIVMSG` plus common Twitch server event commands as
/// local system rows for `/fakemsg`.
pub async fn parse_raw_irc_message_for_channel(raw: &str, channel: &str) -> Option<ChatMessage> {
    let msg = twitch_irc::message::IRCMessage::parse(raw).ok()?;
    let username_lower = super::settings::get_username_lowercase();
    let channel_arc: std::sync::Arc<str> = std::sync::Arc::from(channel);
    let (message, _) = convert_irc_message(
        msg,
        channel,
        &channel_arc,
        &username_lower,
        true,
        MessageSource::Fake,
    )?;
    apply_blocked_visibility(vec![message], channel).pop()
}

/// The row, and whether it belongs in Activity Mentions.
fn convert_history_irc_message(
    msg: twitch_irc::message::IRCMessage,
    channel: &str,
    channel_arc: &std::sync::Arc<str>,
    username_lower: &str,
    tokenize: bool,
) -> Option<(ChatMessage, bool)> {
    if super::history_filter::is_history_state_only_command(&msg.command) {
        return None;
    }

    convert_irc_message(
        msg,
        channel,
        channel_arc,
        username_lower,
        tokenize,
        MessageSource::History,
    )
}

fn convert_irc_message(
    msg: twitch_irc::message::IRCMessage,
    channel: &str,
    channel_arc: &std::sync::Arc<str>,
    username_lower: &str,
    tokenize: bool,
    source: MessageSource,
) -> Option<(ChatMessage, bool)> {
    match msg.command.as_str() {
        "PRIVMSG" => {
            // The login, as live rows have it: a localized display name is not one.
            let (sender_login, host) = match msg.prefix.as_ref() {
                Some(twitch_irc::message::IRCPrefix::Full { nick, .. }) => (Some(nick), None),
                Some(twitch_irc::message::IRCPrefix::HostOnly { host }) => (None, Some(host)),
                _ => (None, None),
            };
            let display_name = msg.tags.0.get("display-name");
            let sender = sender_login
                .or(display_name)
                .or(host)
                .cloned()
                .unwrap_or_else(|| "unknown".to_string());

            let content = msg.params.last().cloned().unwrap_or_default();

            let (mut clean_content, is_action) = match strip_ctcp_action(&content) {
                Some(text) => (text.to_string(), true),
                None => (content, false),
            };

            let reply = super::irc::reply_info_from_tags(&msg.tags);
            let reply_mention_strip_len = reply.as_ref().map_or(0, |reply| {
                super::irc::strip_reply_mention(
                    &mut clean_content,
                    &reply.parent_user_login,
                    Some(&reply.parent_display_name),
                )
            });
            let tag_facts = PrivmsgTagFacts::read(&msg.tags);
            let relation = AccountRelation::read(
                channel,
                &clean_content,
                &sender,
                reply.as_ref(),
                &msg.tags,
                username_lower,
            );

            let color = msg.tags.0.get("color").cloned();

            let user_id = msg.tags.0.get("user-id").cloned();

            let timestamp = msg
                .tags
                .0
                .get("tmi-sent-ts")
                .and_then(|ts| ts.parse::<i64>().ok())
                .unwrap_or_else(|| Utc::now().timestamp_millis());

            let id = msg
                .tags
                .0
                .get("id")
                .cloned()
                .unwrap_or_else(|| Uuid::new_v4().to_string());

            let twitch_emotes: FxHashMap<usize, (String, usize)> = msg
                .tags
                .0
                .get("emotes")
                .map(|s| parse_emotes_tag_with_offset(s, reply_mention_strip_len))
                .unwrap_or_default();

            let (clean_content, twitch_emotes, replaced_emote_tag) =
                match crate::backend::filters_replace::apply_ignore_replacements(
                    &clean_content,
                    &twitch_emotes,
                ) {
                    Some((new_text, new_map)) => {
                        let tag = crate::backend::filters_replace::serialize_emote_map(&new_map);
                        (new_text, new_map, Some(tag))
                    }
                    None => (clean_content, twitch_emotes, None),
                };
            let replacement_applied = replaced_emote_tag.is_some();

            let rules = PrivmsgRules::run_filters(PrivmsgFacts {
                source,
                tags: &tag_facts,
                channel,
                sender_login: &sender,
                sender_user_id: user_id.as_deref().unwrap_or_default(),
                content: &clean_content,
                color: color.as_deref().filter(|color| !color.is_empty()),
                username: username_lower,
                relation,
                is_action,
                is_reply: reply.is_some(),
                is_similar: false,
                is_monitored: false,
            });
            if rules.hidden() {
                return None;
            }
            // Only the row's look: history plays no sound and sends no alert.
            let PrivmsgOutcome {
                highlight: decision,
                in_mentions,
                filter_facts,
            } = rules.decide_highlight(false);

            let source_room_id = tag_value(&msg, "source-room-id");
            let source_broadcaster_login = tag_value(&msg, "source-broadcaster-user-login");
            let host_room_id = tag_value(&msg, "room-id").unwrap_or_default();
            let lookup_selection = crate::backend::irc::select_shared_chat_emote_lookup(
                channel,
                &host_room_id,
                source_broadcaster_login.as_deref(),
                source_room_id.as_deref(),
                crate::backend::twitch_api::get_cached_channel_login_by_id,
            );
            if source_broadcaster_login.is_some()
                && let Some(source_id) = source_room_id.as_deref()
            {
                crate::backend::twitch_api::cache_channel_id(
                    &lookup_selection.channel_key,
                    source_id,
                );
            }
            let emote_lookup_channel = lookup_selection.channel_key;

            let twitch_gifs_tag: Option<std::sync::Arc<str>> = (!replacement_applied)
                .then(|| {
                    msg.tags
                        .0
                        .get("gifs")
                        .map(|tag| std::sync::Arc::from(tag.as_str()))
                })
                .flatten();
            let (slots, structure_hash): (std::sync::Arc<[_]>, u64) = if tokenize {
                let parsed = crate::backend::slots::parser::parse_to_slots_with_gifs(
                    &clean_content,
                    &emote_lookup_channel,
                    crate::backend::emotes::EmoteSender::new(user_id.as_deref(), &sender),
                    &twitch_emotes,
                    twitch_gifs_tag.as_deref(),
                    reply_mention_strip_len,
                    tag_facts.bits_amount,
                );
                let hash = compute_structure_hash(&parsed);
                (parsed.into(), hash)
            } else {
                (std::sync::Arc::from([]), 0)
            };

            crate::log_net!(
                trace,
                "Message {}: parsed with {} emote slots",
                id.get(..8).unwrap_or(id.as_str()),
                slots
                    .iter()
                    .filter(|s| {
                        matches!(
                            s,
                            super::slots::MessageSlot::Emote(_)
                                | super::slots::MessageSlot::TwitchEmote { .. }
                        )
                    })
                    .count()
            );

            let display_name = msg
                .tags
                .0
                .get("display-name")
                .cloned()
                .unwrap_or_else(|| sender.clone());

            let twitch_emotes_tag = msg.tags.0.get("emotes").cloned();
            let sender_arc: std::sync::Arc<str> = sender.into();
            let display_name_arc: std::sync::Arc<str> = if display_name == sender_arc.as_ref() {
                std::sync::Arc::clone(&sender_arc)
            } else {
                display_name.into()
            };

            let message = ChatMessage {
                id: id.into(),
                channel: std::sync::Arc::clone(channel_arc),
                emote_lookup_channel: (emote_lookup_channel != channel)
                    .then(|| std::sync::Arc::from(emote_lookup_channel)),
                emote_lookup_source_id: lookup_selection
                    .unresolved_source_room_id
                    .map(std::sync::Arc::from),
                sender: sender_arc,
                display_name: display_name_arc,
                content: clean_content.into(),
                color: color.map(|c| std::sync::Arc::from(c.as_str())),
                badges: tag_facts.badge_keys.clone(),
                timestamp,
                slots,
                structure_hash,
                reply,
                flags: super::models::MessageFlags {
                    is_action,
                    highlight_type: decision.highlight_type,
                    is_first_message: tag_facts.is_first_msg,
                    is_shared_chat: source_broadcaster_login.is_some()
                        || source_room_id
                            .as_deref()
                            .is_some_and(|source_id| source_id != host_room_id),
                    is_elevated_message: tag_facts.is_elevated_message,
                    is_hype_chat: tag_facts.is_hype_chat,
                    bits: tag_facts.bits_amount,
                    filter_facts,
                    ..Default::default()
                },
                twitch_gifs_tag,
                twitch_emotes_tag: match replaced_emote_tag {
                    Some(tag) => tag.map(|t| std::sync::Arc::from(t.as_str())),
                    None => twitch_emotes_tag.map(|t| std::sync::Arc::from(t.as_str())),
                },
                user_id: user_id.map(|id| std::sync::Arc::from(id.as_str())),
                reply_emote_offset: if replacement_applied {
                    0
                } else {
                    reply_mention_strip_len
                },
            };
            Some((message, in_mentions))
        }
        "USERNOTICE" => convert_history_usernotice(&msg, channel, channel_arc, tokenize, source)
            .map(|message| (message, false)),
        _ => convert_fake_system_event(&msg, channel).map(|message| (message, false)),
    }
}

fn convert_history_usernotice(
    msg: &twitch_irc::message::IRCMessage,
    channel: &str,
    channel_arc: &std::sync::Arc<str>,
    tokenize: bool,
    source: MessageSource,
) -> Option<ChatMessage> {
    let msg_id = tag_value(msg, "msg-id").unwrap_or_default();
    let source_msg_id = tag_value(msg, "source-msg-id");
    let room_id = tag_value(msg, "room-id");
    let source_room_id = tag_value(msg, "source-room-id");
    let (notice_id, is_shared_chat) = crate::backend::usernotice_core::resolve_notice(
        &msg_id,
        source_msg_id.as_deref(),
        room_id.as_deref(),
        source_room_id.as_deref(),
    );
    if !crate::backend::usernotice_core::shows_in_channel(notice_id, is_shared_chat) {
        return None;
    }
    let sender_login = tag_value(msg, "login")
        .filter(|login| !login.trim().is_empty())
        .or_else(|| irc_sender_login(msg));
    let sender_login = sender_login.unwrap_or_else(|| "unknown".to_string());
    let display_name = tag_value(msg, "display-name").unwrap_or_else(|| sender_login.clone());
    let user_id = tag_value(msg, "user-id");
    let event = crate::backend::fakemsg_core::fake_irc_system_event(msg, channel)?;
    let highlight_type = fake_highlight_to_model(event.highlight);
    let authored_text = msg
        .params
        .get(1)
        .filter(|content| !content.trim().is_empty());
    let facts = UsernoticeFacts {
        source,
        tags: &msg.tags,
        channel,
        sender_login: &sender_login,
        sender_user_id: user_id.as_deref().unwrap_or_default(),
        color: msg
            .tags
            .0
            .get("color")
            .map(String::as_str)
            .filter(|color| !color.is_empty()),
        system_text: usernotice_system_text(notice_id, &msg.tags),
        authored_text: authored_text.map(String::as_str),
        highlight_type: highlight_type.as_ref(),
        is_shared_chat,
    };
    let filters = run_usernotice_filters(&facts);
    if filters.hide && source != MessageSource::Fake {
        return None;
    }
    let filter_facts = usernotice_filter_facts(&facts, authored_text.is_some());
    let highlight_type = shown_usernotice_highlight(highlight_type, filters);
    let base_id = tag_value(msg, "id").unwrap_or_else(|| Uuid::new_v4().to_string());
    let timestamp = tag_value(msg, "tmi-sent-ts")
        .and_then(|ts| ts.parse::<i64>().ok())
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    if let Some(raw_content) = authored_text {
        let (content, is_action, action_offset) = if let Some(text) = strip_ctcp_action(raw_content)
        {
            (text.to_string(), true, CTCP_ACTION_PREFIX_CHARS)
        } else {
            (raw_content.clone(), false, 0)
        };
        let emote_scope = crate::backend::irc::select_shared_chat_emote_lookup(
            channel,
            room_id.as_deref().unwrap_or_default(),
            tag_value(msg, "source-broadcaster-user-login").as_deref(),
            source_room_id.as_deref().filter(|_| is_shared_chat),
            crate::backend::twitch_api::get_cached_channel_login_by_id,
        );
        let (slots, structure_hash): (std::sync::Arc<[_]>, u64) = if tokenize {
            let twitch_emotes = tag_value(msg, "emotes")
                .map(|tag| parse_emotes_tag_with_offset(&tag, action_offset))
                .unwrap_or_default();
            let parsed: Vec<_> = parse_to_slots(
                &content,
                &emote_scope.channel_key,
                crate::backend::emotes::EmoteSender::new(user_id.as_deref(), &sender_login),
                &twitch_emotes,
            );
            let hash = compute_structure_hash(&parsed);
            (parsed.into(), hash)
        } else {
            (std::sync::Arc::from([]), 0)
        };
        let badges = tag_value(msg, "badges")
            .map(|badges| badges.split(',').map(std::sync::Arc::from).collect())
            .unwrap_or_default();

        return Some(ChatMessage {
            id: format!("{base_id}:content").into(),
            channel: std::sync::Arc::clone(channel_arc),
            emote_lookup_channel: (emote_scope.channel_key != channel)
                .then(|| std::sync::Arc::from(emote_scope.channel_key.as_str())),
            emote_lookup_source_id: emote_scope
                .unresolved_source_room_id
                .map(std::sync::Arc::from),
            sender: sender_login.into(),
            display_name: display_name.into(),
            content: content.into(),
            color: tag_value(msg, "color")
                .filter(|color| !color.trim().is_empty())
                .map(Into::into),
            badges,
            timestamp,
            slots,
            structure_hash,
            reply: None,
            flags: MessageFlags {
                is_action,
                highlight_type,
                is_usernotice: true,
                is_shared_chat,
                filter_facts,
                ..Default::default()
            },
            twitch_gifs_tag: None,
            twitch_emotes_tag: tag_value(msg, "emotes").map(Into::into),
            user_id: user_id.map(Into::into),
            reply_emote_offset: action_offset,
        });
    }

    let recipient_display_name = tag_value(msg, "msg-param-recipient-display-name")
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            tag_value(msg, "msg-param-recipient-user-name").filter(|name| !name.trim().is_empty())
        });
    let mut names = Vec::with_capacity(2);
    if !display_name.is_empty() {
        names.push(display_name.as_str());
    }
    if let Some(recipient_display_name) = recipient_display_name.as_deref() {
        names.push(recipient_display_name);
    }
    let slots = crate::backend::usernotice_core::usernotice_system_slots(&event.text, &names);

    let mut message = system_chat_message(channel, &event.text, highlight_type, msg);
    message.id = base_id.into();
    message.sender = sender_login.into();
    message.display_name = display_name.into();
    message.user_id = user_id.map(Into::into);
    message.color = tag_value(msg, "color")
        .filter(|color| !color.trim().is_empty())
        .map(Into::into);
    message.structure_hash = compute_structure_hash(&slots);
    message.slots = slots.into();
    message.flags.is_usernotice = true;
    message.flags.is_shared_chat = is_shared_chat;
    message.flags.filter_facts = filter_facts;
    Some(message)
}

fn irc_sender_login(msg: &twitch_irc::message::IRCMessage) -> Option<String> {
    match msg.prefix.as_ref() {
        Some(twitch_irc::message::IRCPrefix::Full { nick, .. }) => Some(nick.clone()),
        Some(twitch_irc::message::IRCPrefix::HostOnly { host }) => Some(host.clone()),
        _ => None,
    }
}

fn convert_fake_system_event(
    msg: &twitch_irc::message::IRCMessage,
    channel: &str,
) -> Option<ChatMessage> {
    let event = crate::backend::fakemsg_core::fake_irc_system_event(msg, channel)?;
    Some(system_chat_message(
        channel,
        &event.text,
        fake_highlight_to_model(event.highlight),
        msg,
    ))
}

fn fake_highlight_to_model(
    highlight: crate::backend::fakemsg_core::FakeIrcHighlight,
) -> Option<HighlightType> {
    match highlight {
        crate::backend::fakemsg_core::FakeIrcHighlight::None => None,
        crate::backend::fakemsg_core::FakeIrcHighlight::Whisper => Some(HighlightType::Whisper),
        crate::backend::fakemsg_core::FakeIrcHighlight::Subscription => {
            Some(HighlightType::Subscription)
        }
        crate::backend::fakemsg_core::FakeIrcHighlight::Raid => Some(HighlightType::Raid),
        crate::backend::fakemsg_core::FakeIrcHighlight::BitsBadge => Some(HighlightType::BitsBadge),
        crate::backend::fakemsg_core::FakeIrcHighlight::Announcement => {
            Some(HighlightType::Announcement { color: None })
        }
        crate::backend::fakemsg_core::FakeIrcHighlight::WatchStreak => {
            Some(HighlightType::WatchStreak)
        }
    }
}

fn system_chat_message(
    channel: &str,
    text: &str,
    highlight_type: Option<HighlightType>,
    raw: &twitch_irc::message::IRCMessage,
) -> ChatMessage {
    let slots: Vec<_> = parse_to_slots(
        text,
        channel,
        crate::backend::emotes::EmoteSender::NONE,
        &FxHashMap::default(),
    );
    let structure_hash = compute_structure_hash(&slots);
    let slots: std::sync::Arc<[_]> = slots.into();

    ChatMessage {
        id: tag_value(raw, "id")
            .or_else(|| tag_value(raw, "target-msg-id"))
            .unwrap_or_else(|| Uuid::new_v4().to_string())
            .into(),
        channel: std::sync::Arc::from(channel),
        emote_lookup_channel: None,
        emote_lookup_source_id: None,
        sender: std::sync::Arc::from("System"),
        display_name: std::sync::Arc::from("System"),
        content: std::sync::Arc::from(text),
        color: None,
        badges: smallvec::SmallVec::new(),
        timestamp: tag_value(raw, "tmi-sent-ts")
            .and_then(|ts| ts.parse::<i64>().ok())
            .unwrap_or_else(|| Utc::now().timestamp_millis()),
        slots,
        structure_hash,
        reply: None,
        flags: MessageFlags {
            highlight_type,
            is_system: true,
            is_usernotice: raw.command == "USERNOTICE",
            system_type: Some(SystemMessageType::Info),
            ..Default::default()
        },
        twitch_gifs_tag: None,
        twitch_emotes_tag: None,
        user_id: None,
        reply_emote_offset: 0,
    }
}

fn tag_value(msg: &twitch_irc::message::IRCMessage, key: &str) -> Option<String> {
    msg.tags.0.get(key).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::settings;
    use crate::backend::slots::MessageSlot;
    use core::prelude::v1::test;

    const CHANNEL: &str = "history_rules";

    #[test]
    fn recent_messages_ask_no_service_when_turned_off() {
        let custom = "https://history.example/api/";
        assert!(recent_messages_hosts(false, "").is_empty());
        assert!(recent_messages_hosts(false, custom).is_empty());

        let bases = |custom| {
            recent_messages_hosts(true, custom)
                .into_iter()
                .map(|(base, _)| base)
                .collect::<Vec<_>>()
        };
        let public = [RECENT_MESSAGES_API, RECENT_MESSAGES_FALLBACK_API];
        assert_eq!(bases(""), public);
        assert_eq!(bases("not a url"), public);
        assert_eq!(
            bases(custom),
            ["https://history.example/api", public[0], public[1]]
        );
    }

    fn parse(raw: &str, source: MessageSource) -> Option<ChatMessage> {
        convert_irc_message(
            twitch_irc::message::IRCMessage::parse(raw).expect("valid IRC line"),
            CHANNEL,
            &std::sync::Arc::from(CHANNEL),
            "me_login",
            false,
            source,
        )
        .map(|(message, _)| message)
    }

    /// A PRIVMSG line from `login`, whose display name is localized.
    fn privmsg(login: &str, tags: &str, text: &str) -> String {
        let id = text.replace(' ', "-");
        format!(
            "@badge-info=subscriber/24;badges=subscriber/24,vip/1;color=#FF0000;\
             display-name=ルナ;emotes=;id={id}-{login};room-id=1;\
             tmi-sent-ts=1700000000000;user-id=2;{tags} \
             :{login}!{login}@{login}.tmi.twitch.tv PRIVMSG #{CHANNEL} :{text}"
        )
    }

    fn with_filters<T>(rules: &[(&str, settings::FilterAction)], check: impl FnOnce() -> T) -> T {
        let ids: Vec<String> = rules
            .iter()
            .enumerate()
            .map(|(index, (expression, action))| {
                let id = format!("history-test-{index}-{expression}");
                settings::add_filter(settings::FilterRule {
                    id: id.clone(),
                    expression: expression.to_string(),
                    action: action.clone(),
                    enabled: true,
                    replacement: None,
                    pattern_is_regex: false,
                    name: None,
                    split_only: false,
                });
                id
            })
            .collect();
        let result = check();
        for id in ids {
            settings::remove_filter(&id);
        }
        result
    }

    #[test]
    fn hide_filters_drop_history_rows() {
        use settings::FilterAction::{Allow, Hide};

        let history = |login: &str, text: &str| {
            parse(&privmsg(login, "first-msg=0", text), MessageSource::History).is_some()
        };
        with_filters(
            &[
                (r#"message.content == "histkeep""#, Allow),
                (r#"message.content startswith "histkeep""#, Hide),
                (r#"message.content contains "histspam""#, Hide),
                // The tags carry the months and badges, so these are exact.
                (
                    r#"message.content == "histsub" && author.sub_length < 3"#,
                    Hide,
                ),
                (
                    r#"message.content == "histlogin" && author.login == "luna""#,
                    Hide,
                ),
                // Only live chat knows this.
                (r#"message.content == "histlive" && !channel.live"#, Hide),
            ],
            || {
                assert!(!history("luna", "histspam now"));
                assert!(history("luna", "histkeep"), "an earlier Allow rule wins");
                assert!(!history("luna", "histkeep more"));
                assert!(history("luna", "histsub"));
                assert!(!history("luna", "histlogin"), "the login, not the name");
                assert!(history("stella", "histlogin"));
                assert!(history("luna", "histlive"));

                let line = privmsg("luna", "first-msg=0", "histspam now");
                assert!(parse(&line, MessageSource::Fake).is_some());
                let notice = "@badge-info=;badges=;color=;display-name=Luna;emotes=;id=n1;\
                     login=luna;msg-id=resub;room-id=1;system-msg=Luna\\ssubscribed;\
                     tmi-sent-ts=1700000000000;user-id=2 \
                     :tmi.twitch.tv USERNOTICE #history_rules :histspam hello";
                assert!(parse(notice, MessageSource::History).is_none());
                assert!(parse(notice, MessageSource::Fake).is_some());

                settings::set_exclude_user_messages_from_filter(false);
                assert!(!history("me_login", "histspam mine"));
                settings::set_exclude_user_messages_from_filter(true);
                assert!(history("me_login", "histspam mine"));
                settings::set_exclude_user_messages_from_filter(false);
            },
        );
        assert!(history("luna", "histspam now"));
    }

    #[test]
    fn history_rows_get_the_highlights_of_live_chat() {
        use settings::{HighlightRuleTarget, is_builtin_highlight_enabled};

        let _switches = crate::backend::highlight_decision::SWITCHES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let highlight = |login: &str, tags: &str, text: &str| {
            parse(&privmsg(login, tags, text), MessageSource::History)
                .expect("a visible row")
                .flags
                .highlight_type
        };
        let plain = "first-msg=0";
        assert_eq!(highlight("luna", plain, "a me_login_channel"), None);
        assert_eq!(
            highlight("luna", plain, "hi @me_login!"),
            Some(HighlightType::Mention)
        );
        let reply = "reply-parent-msg-id=histroot;reply-parent-user-login=";
        assert_eq!(
            highlight("luna", &format!("{reply}me_login"), "sure"),
            Some(HighlightType::Mention),
            "a reply to you that does not name you"
        );
        assert_ne!(
            highlight("me_login", plain, "me_login here"),
            Some(HighlightType::Mention)
        );
        assert_eq!(
            highlight("luna", &format!("{reply}stella"), "sure"),
            Some(HighlightType::ParticipatedReply {
                username: "me_login".to_string()
            }),
            "the thread was answered above"
        );
        assert!(is_builtin_highlight_enabled("first_message"));
        assert_eq!(
            highlight("luna", "first-msg=1", "hello"),
            Some(HighlightType::FirstMessage)
        );
        assert_eq!(
            highlight("luna", "first-msg=0;bits=100", "Cheer100"),
            Some(HighlightType::BitsBadge)
        );

        let rule = settings::HighlightRule {
            id: "history-test-phrase".to_string(),
            target: HighlightRuleTarget::Phrase,
            pattern: "histphrase".to_string(),
            regex: false,
            case_sensitive: false,
            show_in_mentions: false,
            play_sound: false,
            alert: false,
            sound_path: None,
            enabled: true,
            color: None,
        };
        settings::add_highlight_rule(rule.clone());
        let matched = highlight("luna", plain, "a histphrase here");
        settings::remove_highlight_rule(&rule.id);
        assert!(matches!(matched, Some(HighlightType::CustomPhrase { .. })));
    }

    #[test]
    fn cheer_words_need_bits_and_the_channel_of_the_message() {
        let channel = "cheer-history";
        crate::backend::cheermotes::install_test_set(channel);
        let shown = |tags: &str, channel: &str| {
            let message = twitch_irc::message::IRCMessage::parse(&privmsg(
                "luna",
                &format!("id=cheer;{tags}"),
                "Cheer100 hi",
            ))
            .expect("valid IRC line");
            let (row, _) = convert_history_irc_message(
                message,
                channel,
                &std::sync::Arc::from(channel),
                "",
                true,
            )
            .expect("a visible row");
            assert_eq!(row.content.as_ref(), "Cheer100 hi");
            matches!(
                row.slots.as_ref(),
                [MessageSlot::Cheermote(cheer), MessageSlot::Text(rest)]
                    if cheer.amount() == "100" && rest.as_ref() == " hi"
            )
        };
        assert!(shown("bits=100", channel));
        assert!(!shown("bits=0", channel));
        assert!(!shown("bits=100", "cheer-history-without-a-set"));
        let shared = |login: &str| {
            format!("bits=100;room-id=1;source-room-id=2;source-broadcaster-user-login={login}")
        };
        assert!(shown(&shared(channel), "cheer-history-host"));
    }

    #[test]
    fn only_mentions_among_history_rows_are_offered_to_activity() {
        let in_mentions = |text: &str| {
            let message = twitch_irc::message::IRCMessage::parse(&privmsg("luna", "bits=1", text))
                .expect("valid IRC line");
            convert_history_irc_message(
                message,
                CHANNEL,
                &std::sync::Arc::from(CHANNEL),
                "me_login",
                false,
            )
            .expect("a visible row")
            .1
        };
        assert!(in_mentions("hello me_login"));
        assert!(!in_mentions("hello"), "highlighted for its bits only");
    }

    #[test]
    fn hide_filters_drop_cached_rows_only_by_what_the_cache_keeps() {
        use settings::FilterAction::Hide;

        let row = |text: &str| ChatMessage {
            id: text.into(),
            sender: "luna".into(),
            content: text.into(),
            badges: smallvec::smallvec!["vip/1".into()],
            ..Default::default()
        };
        with_filters(
            &[
                (r#"message.content == "diskspam""#, Hide),
                (r#"message.content == "disksub" && !author.subbed"#, Hide),
                (r#"message.content == "diskbits" && bits < 5"#, Hide),
                (
                    r#"message.content == "diskbadge" && !(author.badges contains "moderator")"#,
                    Hide,
                ),
            ],
            || {
                let mut shared = row("diskbadge");
                shared.id = "shared".into();
                shared.emote_lookup_channel = Some("source".into());
                let mut rows = vec![
                    row("diskspam"),
                    row("disksub"),
                    row("diskbits"),
                    row("diskbadge"),
                    shared,
                    row("plain"),
                ];
                crate::backend::irc::retain_cached_rows_filters_show(&mut rows, CHANNEL);
                let kept: Vec<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
                assert_eq!(kept, ["disksub", "diskbits", "shared", "plain"]);
            },
        );
    }

    #[test]
    fn history_rows_carry_the_login_as_their_sender() {
        let row = parse(
            &privmsg("luna", "first-msg=1", "hello"),
            MessageSource::History,
        )
        .expect("a visible row");
        assert_eq!(row.sender.as_ref(), "luna");
        assert_eq!(row.display_name.as_ref(), "ルナ");
        assert_eq!(
            row.badges.as_slice(),
            ["subscriber/24".into(), "vip/1".into()]
        );
        assert!(row.flags.is_first_message);
    }

    fn convert(raw: &str) -> Option<ChatMessage> {
        let msg = twitch_irc::message::IRCMessage::parse(raw).expect("valid IRC line");
        convert_irc_message(
            msg,
            "host",
            &std::sync::Arc::from("host"),
            "",
            true,
            MessageSource::History,
        )
        .map(|(message, _)| message)
    }

    #[test]
    fn a_highlight_my_message_redemption_keeps_its_highlight() {
        let line = |tags: &str| {
            convert(&format!(
                "@{tags};display-name=Alice;user-id=7;id=m1;room-id=1 :alice!alice@alice.tmi.twitch.tv PRIVMSG #host :look at this"
            ))
            .expect("chat row")
            .flags
            .highlight_type
        };
        assert_eq!(
            line("msg-id=highlighted-message"),
            Some(crate::backend::highlight_decision::redeemed_highlight_type())
        );
        assert_eq!(line("msg-id=other"), None);
    }

    #[test]
    fn notices_mirrored_from_a_shared_chat_partner_stay_out_except_announcements() {
        crate::backend::twitch_api::cache_channel_id("partner", "history-partner-room");
        let notice = |tags: &str, text: &str| {
            convert(&format!(
                "@{tags};login=alice;display-name=Alice;user-id=7;id=n1;room-id=1 :tmi.twitch.tv USERNOTICE #host{text}"
            ))
        };
        let mirrored = "msg-id=sharedchatnotice;source-room-id=history-partner-room";
        assert!(
            notice(
                &format!("{mirrored};source-msg-id=raid;system-msg=raid"),
                ""
            )
            .is_none()
        );
        assert!(notice("msg-id=resub;source-room-id=2;system-msg=resub", "").is_none());

        let own = notice("msg-id=resub;source-room-id=1;system-msg=resub", "").expect("own resub");
        assert!(!own.flags.is_shared_chat);
        assert_eq!(own.flags.highlight_type, Some(HighlightType::Subscription));

        let announcement = notice(
            &format!("{mirrored};source-msg-id=announcement;system-msg="),
            " :hello both",
        )
        .expect("mirrored announcement");
        assert!(announcement.flags.is_shared_chat);
        assert!(matches!(
            announcement.flags.highlight_type,
            Some(HighlightType::Announcement { .. })
        ));
        assert_eq!(announcement.content.as_ref(), "hello both");
        assert_eq!(
            announcement.emote_lookup_channel.as_deref(),
            Some("partner")
        );
    }
}
