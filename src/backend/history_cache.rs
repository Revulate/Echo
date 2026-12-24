//! Local message history cache for offline/fallback message persistence.
//!
//! Stores per-channel message history as Postcard + zstd compressed files.
//! Legacy Bincode snapshots remain readable for migration compatibility.
//! Uses a lightweight `StoredMessage` DTO to avoid serializing complex Arc types.
//! On load, messages are reconstructed and slots retokenized.

use super::models::{ChatMessage, HighlightType, MessageFlags, ReplyInfo};
use super::slots::compute_structure_hash;
use super::slots::parser::parse_emotes_tag;
use crate::backend::lock_utils::MutexExt;
use bincode::Decode;
#[cfg(test)]
use bincode::Encode;
use chrono::{Local, TimeZone, Utc};
use dashmap::DashSet;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::fmt;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

mod legacy;
mod readable_logs;

use legacy::*;
pub use readable_logs::*;

/// Maximum messages to store per channel
const MAX_STORED_MESSAGES: usize = 200;
/// History snapshots are generated locally from at most 200 bounded chat rows.
/// These deliberately generous ceilings keep existing caches compatible while
/// preventing a corrupt or replaced file from allocating without limit.
const MAX_HISTORY_CACHE_COMPRESSED_BYTES: u64 = 8 * 1024 * 1024;
const MAX_HISTORY_CACHE_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
/// Prefix for the history-cache format that persists reply-parent user IDs.
const HISTORY_CACHE_V2_MAGIC: &[u8; 8] = b"ECHOHC2\0";
/// Prefix for parse-time third-party emote lookup-scope persistence.
const HISTORY_CACHE_V3_MAGIC: &[u8; 8] = b"ECHOHC3\0";
/// Prefix for the original Postcard-backed history-cache format.
const HISTORY_CACHE_V4_MAGIC: &[u8; 8] = b"ECHOHC4\0";
/// Postcard format preserving Twitch GIF annotations.
const HISTORY_CACHE_V5_MAGIC: &[u8; 8] = b"ECHOHC5\0";
/// Current Postcard format, preserving highlights, message flags and reply
/// thread roots.
const HISTORY_CACHE_V6_MAGIC: &[u8; 8] = b"ECHOHC6\0";

/// Failures while loading a locally generated history snapshot.
///
/// Filesystem failures are deliberately distinct from invalid bytes: a transient
/// open/read failure must not erase an otherwise recoverable cache file.
#[derive(Debug)]
enum HistoryCacheReadError {
    Io {
        operation: &'static str,
        source: std::io::Error,
    },
    CompressedSizeLimit {
        observed_bytes: u64,
        limit_bytes: u64,
    },
    DecompressedSizeLimit {
        limit_bytes: usize,
    },
    InvalidSnapshot {
        stage: &'static str,
        detail: String,
    },
}

impl HistoryCacheReadError {
    fn io(operation: &'static str, source: std::io::Error) -> Self {
        Self::Io { operation, source }
    }

    fn invalid_snapshot(stage: &'static str, error: impl fmt::Display) -> Self {
        Self::InvalidSnapshot {
            stage,
            detail: error.to_string(),
        }
    }
}

impl fmt::Display for HistoryCacheReadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { operation, source } => {
                write!(
                    formatter,
                    "failed to {operation} history cache file: {source}"
                )
            }
            Self::CompressedSizeLimit {
                observed_bytes,
                limit_bytes,
            } => write!(
                formatter,
                "history cache file is too large ({observed_bytes} bytes observed; maximum is {limit_bytes})"
            ),
            Self::DecompressedSizeLimit { limit_bytes } => write!(
                formatter,
                "decompressed history cache exceeds {limit_bytes} bytes"
            ),
            Self::InvalidSnapshot { stage, detail } => {
                write!(formatter, "invalid history cache {stage}: {detail}")
            }
        }
    }
}

impl std::error::Error for HistoryCacheReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::CompressedSizeLimit { .. }
            | Self::DecompressedSizeLimit { .. }
            | Self::InvalidSnapshot { .. } => None,
        }
    }
}

/// New saves after a clear action only persist messages newer than this cutoff.
static HISTORY_CACHE_CLEAR_AFTER_MS: AtomicI64 = AtomicI64::new(0);
static HISTORY_CACHE_IO_LOCK: Mutex<()> = Mutex::new(());
/// The buffer version (`MessageBuffer::version`) whose rows each channel's
/// cache file holds, recorded after a successful write. Every change to a
/// buffer's rows gives it a version no other rows ever had, so a channel whose
/// buffer still has the recorded version needs no write. Cleared by
/// [`clear_history_cache`].
static PERSISTED_HISTORY_VERSIONS: LazyLock<Mutex<FxHashMap<String, u64>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

/// Lightweight DTO for serialization — no Arc, no complex types
#[derive(Serialize, Deserialize, Clone, Default)]
struct StoredMessage {
    id: String,
    sender: String,
    display_name: String,
    content: String,
    emote_lookup_channel: Option<String>,
    emote_lookup_source_id: Option<String>,
    color: Option<String>,
    badges: Vec<String>,
    timestamp: i64,
    user_id: Option<String>,
    twitch_emotes_tag: Option<String>,
    reply_emote_offset: usize,
    is_action: bool,
    reply_parent_msg_id: Option<String>,
    reply_parent_user_login: Option<String>,
    reply_parent_display_name: Option<String>,
    reply_parent_msg_body: Option<String>,
    reply_parent_user_id: Option<String>,
    twitch_gifs_tag: Option<String>,
    reply_thread_root_id: Option<String>,
    /// The row's [`HighlightType`] as JSON: its tagged representation is not
    /// one Postcard can read back.
    highlight: Option<String>,
    is_first_message: bool,
    is_shared_chat: bool,
    is_elevated_message: bool,
    is_hype_chat: bool,
    /// Takes the place of a "sent with Bits" flag: Postcard writes 0 and 1 of a
    /// `u32` like the two values of a `bool`, so those files still load.
    bits: u32,
}

impl StoredMessage {
    /// Convert a ChatMessage into a StoredMessage for serialization
    fn from_chat_message(msg: &ChatMessage) -> Self {
        Self {
            twitch_gifs_tag: msg.twitch_gifs_tag.as_ref().map(|tag| tag.to_string()),
            id: msg.id.to_string(),
            sender: msg.sender.to_string(),
            display_name: msg.display_name.to_string(),
            content: msg.content.to_string(),
            emote_lookup_channel: msg
                .emote_lookup_channel
                .as_ref()
                .map(|channel| channel.to_string()),
            emote_lookup_source_id: msg.emote_lookup_source_id.as_ref().map(|id| id.to_string()),
            color: msg.color.as_ref().map(|c| c.to_string()),
            badges: msg.badges.iter().map(|b| b.to_string()).collect(),
            timestamp: msg.timestamp,
            user_id: msg.user_id.as_ref().map(|id| id.to_string()),
            twitch_emotes_tag: msg.twitch_emotes_tag.as_ref().map(|t| t.to_string()),
            reply_emote_offset: msg.reply_emote_offset,
            is_action: msg.flags.is_action,
            reply_parent_msg_id: msg.reply.as_ref().map(|r| r.parent_msg_id.to_string()),
            reply_parent_user_login: msg.reply.as_ref().map(|r| r.parent_user_login.to_string()),
            reply_parent_display_name: msg
                .reply
                .as_ref()
                .map(|r| r.parent_display_name.to_string()),
            reply_parent_msg_body: msg
                .reply
                .as_ref()
                .and_then(|r| r.parent_msg_body.as_ref().map(|b| b.to_string())),
            reply_parent_user_id: msg
                .reply
                .as_ref()
                .and_then(|r| r.parent_user_id.as_ref().map(|id| id.to_string())),
            reply_thread_root_id: msg
                .reply
                .as_ref()
                .and_then(|r| r.thread_root_id.as_ref().map(|id| id.to_string())),
            highlight: msg
                .flags
                .highlight_type
                .as_ref()
                .and_then(|highlight| serde_json::to_string(highlight).ok()),
            is_first_message: msg.flags.is_first_message,
            is_shared_chat: msg.flags.is_shared_chat,
            is_elevated_message: msg.flags.is_elevated_message,
            is_hype_chat: msg.flags.is_hype_chat,
            bits: msg.flags.bits,
        }
    }

    /// Reconstruct a ChatMessage from stored data, retokenizing slots
    /// The stored row as a chat row. Without `tokenize` its slots are left
    /// empty, for a caller that parses every row again anyway.
    fn into_chat_message(self, channel: &str, tokenize: bool) -> ChatMessage {
        let stored_emote_lookup_channel = self.emote_lookup_channel.map(Arc::from);
        let stored_emote_lookup_source_id = self.emote_lookup_source_id.map(Arc::from);
        // Formats before V6 did not store the flag, but a row has an emote scope
        // of its own only when it came from a Shared Chat partner's channel.
        let is_shared_chat = self.is_shared_chat
            || stored_emote_lookup_channel.is_some()
            || stored_emote_lookup_source_id.is_some();
        let slots = if tokenize {
            let twitch_emotes: FxHashMap<usize, (String, usize)> = self
                .twitch_emotes_tag
                .as_deref()
                .map(parse_emotes_tag)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|(start, (id, end))| {
                    if end <= self.reply_emote_offset {
                        return None;
                    }
                    let new_start = start.saturating_sub(self.reply_emote_offset);
                    let new_end = end.saturating_sub(self.reply_emote_offset);
                    if new_end <= new_start {
                        return None;
                    }
                    Some((new_start, (id, new_end)))
                })
                .collect();
            let emote_lookup_channel = stored_emote_lookup_channel.as_deref().unwrap_or(channel);
            crate::backend::slots::parser::parse_to_slots_with_gifs(
                &self.content,
                emote_lookup_channel,
                crate::backend::emotes::EmoteSender::new(self.user_id.as_deref(), &self.sender),
                &twitch_emotes,
                self.twitch_gifs_tag.as_deref(),
                self.reply_emote_offset,
                self.bits,
            )
        } else {
            Vec::new()
        };
        let structure_hash = compute_structure_hash(&slots);
        let slots: Arc<[_]> = slots.into();

        let reply = if let (Some(parent_id), Some(parent_user)) =
            (self.reply_parent_msg_id, self.reply_parent_user_login)
        {
            Some(ReplyInfo {
                parent_msg_id: Arc::from(parent_id),
                parent_user_login: Arc::from(parent_user.clone()),
                parent_display_name: Arc::from(
                    self.reply_parent_display_name.unwrap_or(parent_user),
                ),
                parent_user_id: self.reply_parent_user_id.map(Arc::from),
                parent_msg_body: self.reply_parent_msg_body.map(Arc::from),
                thread_root_id: self.reply_thread_root_id.map(Arc::from),
            })
        } else {
            None
        };

        let badges: SmallVec<[Arc<str>; 4]> = self.badges.into_iter().map(Arc::from).collect();

        let highlight_type = restored_highlight(
            self.highlight
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok()),
            &self.content,
            &self.sender,
            reply.as_ref(),
            &super::settings::get_username_lowercase(),
        );

        let is_usernotice = self.id.ends_with(":content");
        ChatMessage {
            id: Arc::from(self.id),
            channel: Arc::from(channel),
            emote_lookup_channel: stored_emote_lookup_channel,
            emote_lookup_source_id: stored_emote_lookup_source_id,
            sender: Arc::from(self.sender),
            display_name: Arc::from(self.display_name),
            content: Arc::from(self.content),
            color: self.color.map(|c| Arc::from(c.as_str())),
            badges,
            timestamp: self.timestamp,
            slots,
            structure_hash,
            reply,
            flags: MessageFlags {
                is_action: self.is_action,
                highlight_type,
                is_system: false,
                is_usernotice,
                is_first_message: self.is_first_message,
                system_type: None,
                is_shared_chat,
                is_deleted: false,
                deleted_presentation: Default::default(),
                is_elevated_message: self.is_elevated_message,
                is_hype_chat: self.is_hype_chat,
                bits: self.bits,
                is_from_cache: true,
                is_automod: false,
                is_automod_pending: false,
                is_suspicious_user: false,
                is_restricted: false,
                is_monitored: false,
                is_similar: false,
                is_alternate_row: false,
                ..Default::default()
            },
            twitch_gifs_tag: self.twitch_gifs_tag.map(Arc::from),
            twitch_emotes_tag: self.twitch_emotes_tag.map(|t| Arc::from(t.as_str())),
            user_id: self.user_id.map(|id| Arc::from(id.as_str())),
            reply_emote_offset: self.reply_emote_offset,
        }
    }
}

/// The highlight a cached row shows to `username`. The saved one is kept while
/// the settings can still produce it. What depends on the account is decided
/// again: another one may be signed in now, and older formats saved no
/// highlight at all.
fn restored_highlight(
    saved: Option<HighlightType>,
    content: &str,
    sender: &str,
    reply: Option<&ReplyInfo>,
    username: &str,
) -> Option<HighlightType> {
    let own_sender = !username.is_empty() && sender.eq_ignore_ascii_case(username);
    let saved = saved.filter(|saved| {
        let applies = match saved {
            HighlightType::Mention => false,
            HighlightType::SelfMessage => own_sender,
            HighlightType::ParticipatedReply { username: joined } => {
                joined.eq_ignore_ascii_case(username)
            }
            _ => true,
        };
        applies && super::highlight_decision::highlight_still_enabled(saved)
    });
    saved.or_else(|| {
        let mentions_user = !username.is_empty()
            && !own_sender
            && (reply.is_some_and(|reply| reply.parent_user_login.eq_ignore_ascii_case(username))
                || super::irc::contains_account_mention(content, username));
        (mentions_user
            && super::settings::is_builtin_highlight_enabled("mention")
            && !super::settings::is_highlight_blacklisted_user(sender))
        .then_some(HighlightType::Mention)
    })
}

fn is_legacy_protocol_status_message(message: &StoredMessage) -> bool {
    super::history_filter::is_legacy_protocol_status_row(
        &message.sender,
        &message.display_name,
        message.user_id.is_some(),
        !message.badges.is_empty(),
        message.twitch_emotes_tag.is_some(),
        &message.content,
    )
}

/// Benchmark fixture rows from versions that allowed replay persistence.
///
/// This intentionally examines the stable synthetic message ID only: sender
/// names are user-controlled and must not affect history retention.
fn is_synthetic_replay_message_id(message_id: &str) -> bool {
    message_id.starts_with("echo-bench-") || message_id.starts_with("echo-replay-")
}

/// Synthetic replay rows and local-echo rows (`optimistic-…` ids) written by
/// older builds are not real Twitch messages and are dropped on load.
fn is_legacy_synthetic_message(message: &StoredMessage) -> bool {
    is_synthetic_replay_message_id(&message.id) || message.id.starts_with("optimistic-")
}

/// Moderator-removed rows keep their text in memory so a split can reveal them,
/// but the disk cache stores no flag for it: persisting one would bring the
/// removed message back as an ordinary row after a restart.
fn should_persist_history_message(message: &ChatMessage) -> bool {
    !message.flags.is_system
        && !message.flags.is_deleted
        && !crate::backend::whispers::is_whispers_channel(&message.channel)
        && !is_synthetic_replay_message_id(message.id.as_ref())
}

const LIVE_HISTORY_FLUSH_INTERVAL: Duration = Duration::from_secs(30);

static LIVE_HISTORY_DIRTY_CHANNELS: LazyLock<Arc<DashSet<String>>> =
    LazyLock::new(|| Arc::new(DashSet::new()));
static LIVE_HISTORY_TX: OnceLock<crossbeam_channel::Sender<LiveHistoryJob>> = OnceLock::new();
static LIVE_HISTORY_INTAKE_OPEN: AtomicBool = AtomicBool::new(true);
static LIVE_HISTORY_SEND_WARN_EMITTED: AtomicBool = AtomicBool::new(false);
/// Channels [`persist_channel_history_soon`] asked for: the writer persists
/// these on its next wake instead of at the flush deadline. Other dirty
/// channels keep waiting for the deadline.
static LIVE_HISTORY_URGENT_CHANNELS: LazyLock<Arc<DashSet<String>>> =
    LazyLock::new(|| Arc::new(DashSet::new()));

enum LiveHistoryJob {
    Wake,
    Shutdown(std::sync::mpsc::Sender<()>),
}

fn live_history_tx() -> &'static crossbeam_channel::Sender<LiveHistoryJob> {
    LIVE_HISTORY_TX.get_or_init(|| {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let dirty_channels = Arc::clone(&LIVE_HISTORY_DIRTY_CHANNELS);
        let urgent_channels = Arc::clone(&LIVE_HISTORY_URGENT_CHANNELS);
        if let Err(error) = std::thread::Builder::new()
            .name("live-history-cache".into())
            .spawn(move || {
                live_history_writer_loop(
                    dirty_channels,
                    rx,
                    LIVE_HISTORY_FLUSH_INTERVAL,
                    urgent_channels,
                    persist_live_history_channels,
                )
            })
        {
            crate::log_net!(warn, "Failed to spawn live history cache writer: {}", error);
        }
        tx
    })
}

fn mark_live_history_channel_dirty(dirty_channels: &DashSet<String>, channel: &str) -> bool {
    let channel = channel.trim().trim_start_matches('#');
    !channel.is_empty() && dirty_channels.insert(channel.to_ascii_lowercase())
}

fn take_dirty_live_history_channels(dirty_channels: &DashSet<String>) -> Vec<String> {
    let channels: Vec<String> = dirty_channels
        .iter()
        .map(|channel| channel.key().clone())
        .collect();
    for channel in &channels {
        dirty_channels.remove(channel);
    }
    channels
}

fn live_history_writer_loop<F>(
    dirty_channels: Arc<DashSet<String>>,
    rx: crossbeam_channel::Receiver<LiveHistoryJob>,
    flush_interval: Duration,
    urgent_channels: Arc<DashSet<String>>,
    mut persist: F,
) where
    F: FnMut(Vec<String>),
{
    let mut deadline = Instant::now() + flush_interval;
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(wait) {
            Ok(LiveHistoryJob::Wake) | Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Ok(LiveHistoryJob::Shutdown(ack)) => {
                persist_urgent_live_history_channels(
                    &urgent_channels,
                    &dirty_channels,
                    &mut persist,
                );
                persist_dirty_live_history_channels(&dirty_channels, &mut persist);
                let _ = ack.send(());
                return;
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                persist_urgent_live_history_channels(
                    &urgent_channels,
                    &dirty_channels,
                    &mut persist,
                );
                persist_dirty_live_history_channels(&dirty_channels, &mut persist);
                return;
            }
        }

        persist_urgent_live_history_channels(&urgent_channels, &dirty_channels, &mut persist);
        if Instant::now() >= deadline {
            persist_dirty_live_history_channels(&dirty_channels, &mut persist);
            deadline = Instant::now() + flush_interval;
        }
    }
}

/// Persist the channels asked for urgently, taking them off the dirty set:
/// this write covers whatever made them dirty.
fn persist_urgent_live_history_channels<F>(
    urgent_channels: &DashSet<String>,
    dirty_channels: &DashSet<String>,
    persist: &mut F,
) where
    F: FnMut(Vec<String>),
{
    let channels = take_dirty_live_history_channels(urgent_channels);
    if channels.is_empty() {
        return;
    }
    for channel in &channels {
        dirty_channels.remove(channel);
    }
    persist(channels);
}

fn persist_dirty_live_history_channels<F>(dirty_channels: &DashSet<String>, persist: &mut F)
where
    F: FnMut(Vec<String>),
{
    let channels = take_dirty_live_history_channels(dirty_channels);
    if !channels.is_empty() {
        persist(channels);
    }
}

fn persist_live_history_channels(channels: Vec<String>) {
    for channel in channels {
        persist_buffered_channel_history(&channel);
    }
}

/// Mark `channel` for the live writer's next flush (at most
/// [`LIVE_HISTORY_FLUSH_INTERVAL`] away).
pub(crate) fn schedule_visible_channel_history_persist(channel: &str) {
    request_channel_history_persist(channel, false);
}

/// Mark `channel` and have the live writer flush on its next wake, without
/// waiting for the flush deadline. For a history merge: its rows reach the
/// cache file right after they reach the buffer, not with the first flush
/// after the next live row (or at shutdown, in a quiet channel).
pub(crate) fn persist_channel_history_soon(channel: &str) {
    request_channel_history_persist(channel, true);
}

fn request_channel_history_persist(channel: &str, flush_now: bool) {
    if !LIVE_HISTORY_INTAKE_OPEN.load(Ordering::Acquire)
        || !super::settings::get_persist_history_enabled()
        || super::chat_replay::suppresses_history_persistence()
    {
        return;
    }
    let channels = if flush_now {
        &LIVE_HISTORY_URGENT_CHANNELS
    } else {
        &LIVE_HISTORY_DIRTY_CHANNELS
    };
    if !mark_live_history_channel_dirty(channels, channel) {
        return;
    }

    match live_history_tx().try_send(LiveHistoryJob::Wake) {
        Ok(()) | Err(crossbeam_channel::TrySendError::Full(_)) => {}
        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
            if !LIVE_HISTORY_SEND_WARN_EMITTED.swap(true, Ordering::Relaxed) {
                crate::log_net!(
                    warn,
                    "live history persistence disabled: writer unavailable"
                );
            }
        }
    }
}

/// Stop accepting live-history work, drain dirty channels, and wait at most
/// `timeout` for the writer to acknowledge completion.
pub(crate) fn shutdown_live_history_writer(timeout: Duration) -> bool {
    if !LIVE_HISTORY_INTAKE_OPEN.swap(false, Ordering::AcqRel) {
        return true;
    }
    let Some(tx) = LIVE_HISTORY_TX.get() else {
        return true;
    };
    let started = Instant::now();
    let (ack_tx, ack_rx) = std::sync::mpsc::channel();
    match tx.send_timeout(LiveHistoryJob::Shutdown(ack_tx), timeout) {
        Ok(()) => {}
        Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {
            crate::log_net!(warn, "Timed out requesting live history cache shutdown");
            return false;
        }
        Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
            crate::log_net!(warn, "Live history cache writer stopped before shutdown");
            return false;
        }
    }
    match ack_rx.recv_timeout(timeout.saturating_sub(started.elapsed())) {
        Ok(()) => true,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            crate::log_net!(
                warn,
                "Timed out draining live history cache during shutdown"
            );
            false
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            crate::log_net!(
                warn,
                "Live history cache writer stopped before acknowledging shutdown"
            );
            false
        }
    }
}

/// Record one newly inserted live row for bounded binary persistence and the
/// opt-in human-readable channel log.
///
/// Both paths are write-behind; the caller never touches the filesystem.
pub fn record_live_chat_message(channel: &str, message: &ChatMessage) {
    if should_persist_history_message(message) {
        schedule_visible_channel_history_persist(channel);
    }

    if super::settings::channel_logging(channel) != super::settings::ChannelLogging::Logged {
        return;
    }
    if message.flags.is_deleted && !super::settings::get_log_deleted_messages() {
        return;
    }
    let Some(_intake) = begin_readable_log_intake() else {
        return;
    };

    send_readable_log_job(ReadableLogJob::Append {
        channel: sanitize_export_file_stem(channel.trim_start_matches('#')),
        day: readable_log_day(message.timestamp),
        stream_id: readable_log_stream_id(channel),
        line: format_readable_log_line(message),
    });
}

fn read_stored_history_file(path: &Path) -> Result<Vec<StoredMessage>, HistoryCacheReadError> {
    let decompressed = read_bounded_history_payload(path)?;
    decode_stored_messages(&decompressed)
}

fn read_bounded_history_payload(path: &Path) -> Result<Vec<u8>, HistoryCacheReadError> {
    let file =
        std::fs::File::open(path).map_err(|error| HistoryCacheReadError::io("open", error))?;
    let compressed_bytes = file
        .metadata()
        .map_err(|error| HistoryCacheReadError::io("inspect", error))?
        .len();
    if compressed_bytes > MAX_HISTORY_CACHE_COMPRESSED_BYTES {
        return Err(HistoryCacheReadError::CompressedSizeLimit {
            observed_bytes: compressed_bytes,
            limit_bytes: MAX_HISTORY_CACHE_COMPRESSED_BYTES,
        });
    }

    let mut compressed = Vec::new();
    file.take(MAX_HISTORY_CACHE_COMPRESSED_BYTES + 1)
        .read_to_end(&mut compressed)
        .map_err(|error| HistoryCacheReadError::io("read", error))?;
    if compressed.len() as u64 > MAX_HISTORY_CACHE_COMPRESSED_BYTES {
        return Err(HistoryCacheReadError::CompressedSizeLimit {
            observed_bytes: compressed.len() as u64,
            limit_bytes: MAX_HISTORY_CACHE_COMPRESSED_BYTES,
        });
    }

    decode_bounded_history_payload(&compressed, MAX_HISTORY_CACHE_DECOMPRESSED_BYTES)
}

fn decode_bounded_history_payload(
    compressed: &[u8],
    max_decompressed_bytes: usize,
) -> Result<Vec<u8>, HistoryCacheReadError> {
    let mut decoder = zstd::stream::read::Decoder::new(Cursor::new(compressed))
        .map_err(|error| HistoryCacheReadError::invalid_snapshot("compressed payload", error))?;
    decoder
        .window_log_max(25)
        .map_err(|error| HistoryCacheReadError::invalid_snapshot("compressed payload", error))?;
    let decompressed_capture_limit = u64::try_from(max_decompressed_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut limited = decoder.take(decompressed_capture_limit);
    let mut decompressed = Vec::new();
    limited
        .read_to_end(&mut decompressed)
        .map_err(|error| HistoryCacheReadError::invalid_snapshot("compressed payload", error))?;
    if decompressed.len() > max_decompressed_bytes {
        return Err(HistoryCacheReadError::DecompressedSizeLimit {
            limit_bytes: max_decompressed_bytes,
        });
    }
    Ok(decompressed)
}

fn encode_stored_messages(messages: &[StoredMessage]) -> Result<Vec<u8>, postcard::Error> {
    let payload = postcard::to_stdvec(messages)?;
    let mut versioned = Vec::with_capacity(HISTORY_CACHE_V6_MAGIC.len() + payload.len());
    versioned.extend_from_slice(HISTORY_CACHE_V6_MAGIC);
    versioned.extend_from_slice(&payload);
    Ok(versioned)
}

fn trailing_payload_error(stage: &'static str, remaining_bytes: usize) -> HistoryCacheReadError {
    HistoryCacheReadError::InvalidSnapshot {
        stage,
        detail: format!(
            "contains {remaining_bytes} trailing byte{}",
            if remaining_bytes == 1 { "" } else { "s" }
        ),
    }
}

fn decode_postcard_payload<'a, T>(
    payload: &'a [u8],
    stage: &'static str,
) -> Result<T, HistoryCacheReadError>
where
    T: Deserialize<'a>,
{
    let (value, remaining) = postcard::take_from_bytes(payload)
        .map_err(|error| HistoryCacheReadError::invalid_snapshot(stage, error))?;
    if !remaining.is_empty() {
        return Err(trailing_payload_error(stage, remaining.len()));
    }
    Ok(value)
}

fn decode_legacy_payload<T>(payload: &[u8], stage: &'static str) -> Result<T, HistoryCacheReadError>
where
    T: Decode<()>,
{
    let config =
        bincode::config::standard().with_limit::<{ MAX_HISTORY_CACHE_DECOMPRESSED_BYTES }>();
    let (value, consumed) = bincode::decode_from_slice(payload, config)
        .map_err(|error| HistoryCacheReadError::invalid_snapshot(stage, error))?;
    if consumed > payload.len() {
        return Err(HistoryCacheReadError::InvalidSnapshot {
            stage,
            detail: format!(
                "decoder reported consuming {consumed} bytes from a {} byte payload",
                payload.len()
            ),
        });
    }
    if consumed != payload.len() {
        return Err(trailing_payload_error(stage, payload.len() - consumed));
    }
    Ok(value)
}

fn decode_stored_messages(bytes: &[u8]) -> Result<Vec<StoredMessage>, HistoryCacheReadError> {
    let messages = if let Some(payload) = bytes.strip_prefix(HISTORY_CACHE_V6_MAGIC) {
        decode_postcard_payload::<Vec<StoredMessage>>(payload, "V6 payload")?
    } else if let Some(payload) = bytes.strip_prefix(HISTORY_CACHE_V5_MAGIC) {
        decode_postcard_payload::<Vec<StoredMessageV5>>(payload, "V5 payload")?
            .into_iter()
            .map(StoredMessage::from)
            .collect()
    } else if let Some(payload) = bytes.strip_prefix(HISTORY_CACHE_V4_MAGIC) {
        decode_postcard_payload::<Vec<StoredMessageV4>>(payload, "V4 payload")?
            .into_iter()
            .map(StoredMessage::from)
            .collect()
    } else if let Some(payload) = bytes.strip_prefix(HISTORY_CACHE_V3_MAGIC) {
        decode_legacy_payload::<Vec<StoredMessageV3>>(payload, "V3 payload")?
            .into_iter()
            .map(StoredMessage::from)
            .collect()
    } else if let Some(payload) = bytes.strip_prefix(HISTORY_CACHE_V2_MAGIC) {
        decode_legacy_payload::<Vec<StoredMessageV2>>(payload, "V2 payload")?
            .into_iter()
            .map(StoredMessage::from)
            .collect()
    } else {
        decode_legacy_payload::<Vec<StoredMessageV1>>(bytes, "V1 payload")?
            .into_iter()
            .map(StoredMessage::from)
            .collect()
    };
    if messages.len() > MAX_STORED_MESSAGES {
        return Err(HistoryCacheReadError::InvalidSnapshot {
            stage: "message list",
            detail: format!(
                "contains {} messages; maximum is {MAX_STORED_MESSAGES}",
                messages.len()
            ),
        });
    }
    Ok(messages)
}

/// Get the history cache directory, creating it if needed
fn get_history_dir() -> Option<PathBuf> {
    let history_dir = history_dir_path()?;
    if !history_dir.exists()
        && let Err(e) = std::fs::create_dir_all(&history_dir)
    {
        crate::log_net!(warn, "Failed to create history cache dir: {}", e);
        return None;
    }
    Some(history_dir)
}

fn history_cache_io_guard() -> MutexGuard<'static, ()> {
    HISTORY_CACHE_IO_LOCK.lock_or_recover()
}

fn remove_channel_history_snapshot(path: &Path, channel: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => crate::log_net!(debug, "Removed empty history cache for {}", channel),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            crate::log_net!(warn, "Failed to remove history for {}: {}", channel, error);
        }
    }
}

fn log_history_cache_load_failure(channel: &str, error: &HistoryCacheReadError) {
    match error {
        HistoryCacheReadError::Io { .. } => crate::log_net!(
            warn,
            "History cache unavailable for {}; preserving snapshot: {}",
            channel,
            error
        ),
        HistoryCacheReadError::CompressedSizeLimit { .. }
        | HistoryCacheReadError::DecompressedSizeLimit { .. }
        | HistoryCacheReadError::InvalidSnapshot { .. } => crate::log_net!(
            warn,
            "Invalid history cache snapshot for {}; preserving it until the next save: {}",
            channel,
            error
        ),
    }
}

/// Save channel history to local cache file
/// `<history dir>/<channel><suffix>`, or `None` when `channel` is not a
/// Twitch login, so an untrusted name can never escape the history directory.
fn channel_history_path(history_dir: &Path, channel: &str, suffix: &str) -> Option<PathBuf> {
    if !crate::utils::channel_input::is_valid_twitch_login(&channel.to_ascii_lowercase()) {
        crate::log_net!(
            warn,
            "Skipping history cache for invalid channel name {:?}",
            channel
        );
        return None;
    }
    Some(history_dir.join(format!("{channel}{suffix}")))
}

/// The rows the cache file keeps, oldest first, from `newest_first` (a
/// buffer's rows, newest first): the newest [`MAX_STORED_MESSAGES`] that are
/// persisted at all and newer than a clear. Only those rows are cloned.
fn newest_persisted_history_rows<'a>(
    newest_first: impl Iterator<Item = &'a ChatMessage>,
    clear_after_ms: i64,
) -> Vec<ChatMessage> {
    let mut rows: Vec<ChatMessage> = newest_first
        .filter(|m| should_persist_history_message(m))
        .filter(|m| clear_after_ms == 0 || m.timestamp > clear_after_ms)
        .take(MAX_STORED_MESSAGES)
        .cloned()
        .collect();
    rows.reverse();
    rows
}

/// Write `channel`'s buffered history unless its cache file already holds
/// this buffer version. Rows are copied out under the buffer's shard guard,
/// then encoded and written without it. Returns whether a write happened.
fn persist_buffered_channel_history(channel: &str) -> bool {
    use super::irc::CHAT_MESSAGES;

    if !super::settings::get_persist_history_enabled()
        || super::chat_replay::suppresses_history_persistence()
    {
        return false;
    }
    let _io_guard = history_cache_io_guard();
    let Some(history_dir) = get_history_dir() else {
        return false;
    };
    let clear_after_ms = HISTORY_CACHE_CLEAR_AFTER_MS.load(Ordering::Relaxed);
    let Some(buffer) = CHAT_MESSAGES.get(channel) else {
        return false;
    };
    let pending = rows_to_persist(
        &PERSISTED_HISTORY_VERSIONS,
        channel,
        &buffer,
        clear_after_ms,
    );
    drop(buffer);
    pending.is_some_and(|(version, rows)| {
        write_recorded(
            &PERSISTED_HISTORY_VERSIONS,
            &history_dir,
            channel,
            version,
            &rows,
        )
    })
}

/// The version and kept rows of `buffer` when its cache file does not
/// already hold that version. Called under the buffer's shard guard.
fn rows_to_persist(
    persisted: &Mutex<FxHashMap<String, u64>>,
    channel: &str,
    buffer: &crate::state::MessageBuffer,
    clear_after_ms: i64,
) -> Option<(u64, Vec<ChatMessage>)> {
    let version = buffer.version();
    if persisted.lock_or_recover().get(channel) == Some(&version) {
        return None;
    }
    let rows = newest_persisted_history_rows(buffer.iter_recent(usize::MAX), clear_after_ms);
    Some((version, rows))
}

/// Write `rows` and, when the file now holds them, record `version` as
/// persisted for `channel`. A failed write records nothing.
fn write_recorded(
    persisted: &Mutex<FxHashMap<String, u64>>,
    history_dir: &Path,
    channel: &str,
    version: u64,
    rows: &[ChatMessage],
) -> bool {
    let written = write_channel_history(history_dir, channel, rows);
    if written {
        persisted
            .lock_or_recover()
            .insert(channel.to_string(), version);
    }
    written
}

/// Replace `channel`'s cache file with `rows` (oldest first), or remove it
/// when there are none. The caller holds [`history_cache_io_guard`]. Returns
/// whether the file now holds `rows`.
fn write_channel_history(history_dir: &Path, channel: &str, rows: &[ChatMessage]) -> bool {
    let Some(path) = channel_history_path(history_dir, channel, ".bin.zst") else {
        return false;
    };
    if rows.is_empty() {
        remove_channel_history_snapshot(&path, channel);
        return !path.exists();
    }
    let stored: Vec<StoredMessage> = rows.iter().map(StoredMessage::from_chat_message).collect();

    let encoded = match encode_stored_messages(&stored) {
        Ok(data) => data,
        Err(e) => {
            crate::log_net!(warn, "Failed to encode history for {}: {}", channel, e);
            return false;
        }
    };

    let compressed = match zstd::encode_all(encoded.as_slice(), 3) {
        Ok(data) => data,
        Err(e) => {
            crate::log_net!(warn, "Failed to compress history for {}: {}", channel, e);
            return false;
        }
    };

    let Some(tmp_path) = channel_history_path(history_dir, channel, ".bin.zst.tmp") else {
        return false;
    };

    if let Err(e) = std::fs::write(&tmp_path, &compressed) {
        crate::log_net!(warn, "Failed to write history for {}: {}", channel, e);
        let _ = std::fs::remove_file(&tmp_path);
        return false;
    }

    if let Err(e) = crate::utils::replace_file(&tmp_path, &path) {
        crate::log_net!(warn, "Failed to replace history for {}: {}", channel, e);
        let _ = std::fs::remove_file(&tmp_path);
        return false;
    }

    crate::log_net!(
        debug,
        "Saved {} messages for {} ({} bytes compressed)",
        stored.len(),
        channel,
        compressed.len()
    );
    true
}

/// Load channel history from local cache file
/// The channel's cached history rows, oldest first. Without `tokenize` the
/// rows have no slots: for a caller that reparses every row against the
/// current catalogs before showing it.
pub fn load_channel_history(channel: &str, tokenize: bool) -> Vec<ChatMessage> {
    let Some(history_dir) = get_history_dir() else {
        return vec![];
    };

    let Some(path) = channel_history_path(&history_dir, channel, ".bin.zst") else {
        return vec![];
    };
    if !path.exists() {
        return vec![];
    }

    let decompressed = match read_bounded_history_payload(&path) {
        Ok(data) => data,
        Err(error) => {
            log_history_cache_load_failure(channel, &error);
            return vec![];
        }
    };

    let stored = match decode_stored_messages(&decompressed) {
        Ok(data) => data,
        Err(error) => {
            log_history_cache_load_failure(channel, &error);
            return vec![];
        }
    };

    let stored_count = stored.len();
    let messages: Vec<ChatMessage> = stored
        .into_iter()
        .filter(|message| {
            !is_legacy_protocol_status_message(message) && !is_legacy_synthetic_message(message)
        })
        .map(|s| s.into_chat_message(channel, tokenize))
        .collect();
    let count = messages.len();
    let filtered_count = stored_count.saturating_sub(count);

    if filtered_count > 0 {
        crate::log_net!(
            info,
            "Loaded {} cached messages for {} (filtered {} legacy status or replay rows)",
            count,
            channel,
            filtered_count
        );
    } else {
        crate::log_net!(info, "Loaded {} cached messages for {}", count, channel);
    }

    messages
}

/// Remove persisted local message history cache files. A file that cannot be
/// removed is counted and skipped. Waits for running history and log work, so
/// call it off the UI thread.
pub fn clear_history_cache() -> Result<ClearedFiles, String> {
    let _io_guard = history_cache_io_guard();
    HISTORY_CACHE_CLEAR_AFTER_MS.store(Utc::now().timestamp_millis(), Ordering::Relaxed);
    PERSISTED_HISTORY_VERSIONS.lock_or_recover().clear();

    match history_dir_path() {
        Some(history_dir) => clear_history_cache_in(&history_dir),
        None => Ok(ClearedFiles::default()),
    }
}

fn clear_history_cache_in(history_dir: &Path) -> Result<ClearedFiles, String> {
    let mut cleared = ClearedFiles::default();
    let Some(entries) = read_dir_if_exists(history_dir)? else {
        return Ok(cleared);
    };

    for entry in entries.flatten() {
        let is_cache_file = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.ends_with(".bin.zst") || name.ends_with(".bin.zst.tmp"));
        let path = entry.path();
        if is_cache_file && path.is_file() {
            cleared.remove(&path);
        }
    }

    crate::log_net!(info, "Cleared {} history cache files", cleared.removed);
    Ok(cleared)
}

/// Save every channel whose cache file does not hold its current rows
/// (called on shutdown, after the live writer drained). A channel whose
/// buffer has not changed since its last write is skipped: any change to a
/// buffer's rows (a live row, a history merge, a deletion, retokenization,
/// a policy prune) gives it a new version.
pub fn save_all_channels() {
    use super::irc::CHAT_MESSAGES;

    if !super::settings::get_persist_history_enabled() {
        return;
    }

    let channels: Vec<String> = CHAT_MESSAGES.iter().map(|r| r.key().clone()).collect();
    let written = channels
        .iter()
        .filter(|channel| persist_buffered_channel_history(channel))
        .count();

    crate::log_net!(
        info,
        "Saved history cache for {} of {} channels (the rest were current)",
        written,
        channels.len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::settings;
    use core::prelude::v1::test;

    #[test]
    fn history_paths_reject_non_login_channel_names() {
        let dir = Path::new("history");
        assert_eq!(
            channel_history_path(dir, "Forsen_1", ".bin.zst"),
            Some(dir.join("Forsen_1.bin.zst"))
        );
        for bad in [
            "",
            "../evil",
            "a/b",
            "a\\b",
            "c:x",
            "#forsen",
            &"a".repeat(26),
        ] {
            assert_eq!(channel_history_path(dir, bad, ".bin.zst"), None, "{bad}");
        }
    }

    #[test]
    fn readable_day_log_names_match_only_echo_daily_logs() {
        assert!(is_readable_day_log_file_name(
            "forsen",
            "forsen-2026-09-25.txt"
        ));
        assert!(is_readable_day_log_file_name(
            "forsen",
            "forsen-2026-09-25.LOG"
        ));
        assert!(!is_readable_day_log_file_name("forsen", "forsen.txt"));
        assert!(!is_readable_day_log_file_name(
            "forsen",
            "xqc-2026-09-25.txt"
        ));
        assert!(!is_readable_day_log_file_name(
            "forsen",
            "forsen-2026-13-01.txt"
        ));
        assert!(!is_readable_day_log_file_name("forsen", "forsen-notes.txt"));
        assert!(!is_readable_day_log_file_name(
            "forsen",
            "forsen-2026-09-25.md"
        ));
        assert!(!is_readable_day_log_file_name(
            "forsen",
            "forsen-2026-09-25"
        ));
    }

    #[test]
    fn day_log_writer_emits_the_header_clear_requires() {
        let directory = tempfile::tempdir().expect("temporary log directory should exist");
        let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 25).expect("valid date");
        let path = readable_log_day_path(directory.path(), "forsen", "txt", day);
        drop(open_readable_log_day_file(&path, "forsen").expect("day log should open"));
        assert!(file_starts_with(&path, READABLE_LOG_HEADER_PREFIX));

        let foreign = path.with_file_name("forsen-2026-09-24.txt");
        std::fs::write(&foreign, "user notes\n").expect("foreign file should write");
        assert!(!file_starts_with(&foreign, READABLE_LOG_HEADER_PREFIX));
    }

    fn log_line(id: &str, text: &str) -> String {
        format!("[2026-09-25 12:00:00] msg_id={id} <viewer> {text}")
    }

    #[test]
    fn stream_logs_copy_lines_and_are_redacted_and_cleared_with_the_daily_log() {
        let directory = tempfile::tempdir().expect("temporary log directory should exist");
        let dir = directory.path();
        let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 25).expect("valid date");
        let day_path = readable_log_day_path(dir, "forsen", "txt", day);
        let first = readable_log_stream_path(dir, "forsen", "txt", "1001");
        let second = readable_log_stream_path(dir, "forsen", "txt", "1002");
        let mut recent = ReadableLogRecentIndex::default();
        let mut write = |stream: Option<&str>, line: String| {
            let mut pending = ReadableLogPending::default();
            if let Some(stream) = stream {
                pending.insert(
                    ("forsen".to_string(), ReadableLogFile::Stream(stream.into())),
                    vec![line.clone()],
                );
            }
            pending.insert(
                ("forsen".to_string(), ReadableLogFile::Day(day)),
                vec![line],
            );
            write_readable_log_buffers(dir, "txt", &mut pending, &mut recent);
        };
        write(None, log_line("offline", "before the stream"));
        write(Some("1001"), log_line("a", "first stream"));
        write(Some("1002"), log_line("b", "second stream"));
        write(Some("1002"), log_line("c", "kept"));
        write(Some("1002"), log_line("d", "after a gap"));

        let read = |path: &Path| std::fs::read_to_string(path).expect("log should be readable");
        assert_eq!(read(&day_path).lines().count(), 6, "header and every line");
        assert_eq!(
            read(&first).lines().count(),
            2,
            "one line of the first stream"
        );
        assert_eq!(
            read(&second).lines().count(),
            4,
            "a new id starts a new file"
        );

        // Through the recent index, then by scanning files after a restart.
        let redact = |id: &str, recent: Option<&mut ReadableLogChannelFile>| {
            redact_deleted_readable_log_line(dir, "forsen", "txt", day, id, recent)
                .expect("redaction should work")
        };
        assert!(redact("b", recent.get_mut("forsen")));
        // A failed stream write empties the stream index and leaves the daily one.
        let channel_file = recent.get_mut("forsen").expect("lines were indexed");
        channel_file.recent_stream.clear();
        assert!(redact("d", Some(channel_file)));
        assert!(redact("a", None));
        assert!(!redact("unknown", None));
        for (path, text) in [
            (&day_path, "second stream"),
            (&second, "second stream"),
            (&day_path, "after a gap"),
            (&second, "after a gap"),
            (&day_path, "first stream"),
            (&first, "first stream"),
        ] {
            assert!(!read(path).contains(text), "{text} in {}", path.display());
        }
        assert!(read(&second).contains("kept"));

        assert_eq!(
            readable_log_files_newest_first(dir).expect("logs should list"),
            [day_path],
            "a search reads the daily file only, which holds every line"
        );
        let foreign = first.with_file_name("forsen-notes.txt");
        std::fs::write(&foreign, "user notes\n").expect("foreign file should write");
        let cleared = clear_readable_logs_in(dir).expect("clear should work");
        assert_eq!((cleared.removed, cleared.failed), (3, 0));
        assert!(!first.exists() && !second.exists() && foreign.exists());
    }

    #[test]
    fn clearing_the_history_cache_skips_a_file_it_cannot_remove() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let dir = directory.path();
        for name in [
            "one.bin.zst",
            "two.bin.zst",
            "three.bin.zst.tmp",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").expect("fixture should write");
        }
        // Windows refuses to remove a file another handle holds without delete
        // sharing. Elsewhere removal succeeds, and only the counts differ.
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(dir.join("one.bin.zst"))
                .expect("fixture should open")
        };
        let failed = usize::from(cfg!(windows));
        let cleared = clear_history_cache_in(dir).expect("clear should finish");
        assert_eq!((cleared.removed, cleared.failed), (3 - failed, failed));
        assert!(!dir.join("two.bin.zst").exists());
        assert!(dir.join("notes.txt").exists());

        #[cfg(windows)]
        drop(held);
        let missing = clear_history_cache_in(&dir.join("missing")).expect("nothing to clear");
        assert_eq!(missing, ClearedFiles::default());
    }

    #[test]
    fn stream_log_names_need_a_numeric_stream_id() {
        assert!(is_readable_stream_log_file_name(
            "forsen",
            "forsen-317164503771.txt"
        ));
        assert!(!is_readable_stream_log_file_name(
            "forsen",
            "forsen-2026-09-25.txt"
        ));
        assert!(!is_readable_stream_log_file_name("forsen", "forsen-.txt"));
        assert!(!is_readable_stream_log_file_name("forsen", "forsen-1.md"));
        assert!(!is_readable_day_log_file_name(
            "forsen",
            "forsen-3171645037.txt"
        ));
    }

    #[test]
    fn history_export_names_match_only_sanitized_stems() {
        assert!(is_history_export_file_name("forsen.txt"));
        assert!(is_history_export_file_name("some_chan-1.txt"));
        assert!(!is_history_export_file_name(".txt"));
        assert!(!is_history_export_file_name("my notes.txt"));
        assert!(!is_history_export_file_name("forsen.log"));
    }

    #[test]
    fn readable_log_in_place_redaction_keeps_byte_length() {
        let line = "[2026-09-23 10:00:00] msg_id=abc <User> hello there";
        let redacted = redacted_readable_log_line_in_place(line, "msg_id=abc").unwrap();
        assert_eq!(redacted.len(), line.len());
        assert!(redacted.starts_with("[2026-09-23 10:00:00] msg_id=abc [redacted"));
        assert!(!redacted.contains("hello"));
        assert!(redacted_readable_log_line_in_place(line, "msg_id=ab").is_none());
    }

    #[test]
    fn readable_log_tail_scan_redacts_only_the_matching_whole_row() {
        let text = concat!(
            "ial row msg_id=abc tail\n",
            "[t1] msg_id=abc <A> first secret\n",
            "[t2] msg_id=abcd <B> other\n",
            "[t3] msg_id=abc [deleted] sender=a\n",
        );
        let (offset, redacted) =
            find_redactable_readable_log_line(text.as_bytes(), true, "msg_id=abc").unwrap();
        let line = "[t1] msg_id=abc <A> first secret";
        assert_eq!(&text[offset..offset + line.len()], line);
        assert_eq!(redacted.len(), line.len());
        assert!(!redacted.contains("secret"));
        assert!(
            find_redactable_readable_log_line(redacted.as_bytes(), false, "msg_id=abc").is_none()
        );
        assert!(redactable_readable_log_line("[t] msg_id=abc <A> x\n[t", "msg_id=abc").is_none());
    }

    #[test]
    fn readable_log_channel_name_reads_daily_and_legacy_paths() {
        assert_eq!(
            channel_name_from_log_path(Path::new("logs/forsen/forsen-2026-09-23.log")).as_deref(),
            Some("forsen")
        );
        assert_eq!(
            channel_name_from_log_path(Path::new("logs/forsen.txt")).as_deref(),
            Some("forsen")
        );
    }

    #[test]
    fn live_history_dirty_channels_are_coalesced_per_flush_window() {
        let dirty_channels = DashSet::new();

        assert!(mark_live_history_channel_dirty(&dirty_channels, "#Example"));
        assert!(!mark_live_history_channel_dirty(&dirty_channels, "example"));

        assert_eq!(
            take_dirty_live_history_channels(&dirty_channels),
            vec!["example".to_string()]
        );
        assert!(dirty_channels.is_empty());
    }

    #[test]
    fn live_history_flush_deadline_is_not_postponed_by_continuous_wakes() {
        let dirty_channels = Arc::new(DashSet::new());
        assert!(mark_live_history_channel_dirty(
            &dirty_channels,
            "continuous"
        ));
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        let (persisted_tx, persisted_rx) = crossbeam_channel::bounded(1);
        let worker_dirty_channels = Arc::clone(&dirty_channels);
        let worker = std::thread::spawn(move || {
            live_history_writer_loop(
                worker_dirty_channels,
                wake_rx,
                Duration::from_millis(25),
                Arc::new(DashSet::new()),
                move |channels| {
                    let _ = persisted_tx.send(channels);
                },
            );
        });
        let producer_tx = wake_tx.clone();
        let producer = std::thread::spawn(move || {
            let started = Instant::now();
            while started.elapsed() < Duration::from_millis(250) {
                let _ = producer_tx.try_send(LiveHistoryJob::Wake);
                std::thread::sleep(Duration::from_millis(1));
            }
        });

        let persisted = persisted_rx
            .recv_timeout(Duration::from_millis(175))
            .expect("fixed deadline should flush while wake traffic is still active");
        assert_eq!(persisted, vec!["continuous".to_string()]);

        producer.join().expect("wake producer should finish");
        drop(wake_tx);
        worker.join().expect("history writer should stop");
    }

    #[test]
    fn live_history_urgent_channel_is_persisted_without_waiting_for_the_deadline() {
        let dirty_channels = Arc::new(DashSet::new());
        let urgent_channels = Arc::new(DashSet::new());
        let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
        let (persisted_tx, persisted_rx) = crossbeam_channel::unbounded();
        let worker_dirty_channels = Arc::clone(&dirty_channels);
        let worker_urgent_channels = Arc::clone(&urgent_channels);
        let worker = std::thread::spawn(move || {
            live_history_writer_loop(
                worker_dirty_channels,
                wake_rx,
                Duration::from_secs(60),
                worker_urgent_channels,
                move |channels| {
                    let _ = persisted_tx.send(channels);
                },
            );
        });

        // A dirty channel waits for the deadline.
        assert!(mark_live_history_channel_dirty(&dirty_channels, "live"));
        assert!(mark_live_history_channel_dirty(&dirty_channels, "merged"));
        wake_tx.send(LiveHistoryJob::Wake).unwrap();
        assert!(
            persisted_rx
                .recv_timeout(Duration::from_millis(100))
                .is_err()
        );

        // An urgent channel is persisted on the next wake, alone, and leaves
        // the dirty set; the other dirty channel keeps waiting.
        assert!(mark_live_history_channel_dirty(&urgent_channels, "#Merged"));
        wake_tx.send(LiveHistoryJob::Wake).unwrap();
        assert_eq!(
            persisted_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("an urgent channel should persist before the deadline"),
            vec!["merged".to_string()]
        );
        assert!(urgent_channels.is_empty());
        assert!(!dirty_channels.contains("merged"));
        assert!(dirty_channels.contains("live"));

        drop(wake_tx);
        assert_eq!(
            persisted_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the writer should flush dirty channels when it stops"),
            vec!["live".to_string()]
        );
        worker.join().expect("history writer should stop");
    }

    #[test]
    fn history_writer_skips_an_unchanged_buffer_and_writes_after_a_change() {
        // A temporary directory, a local buffer and a local record: nothing
        // here reads settings or Echo's storage roots.
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let persisted = Mutex::new(FxHashMap::default());
        let row = |id: &str, timestamp: i64| ChatMessage {
            id: Arc::from(id),
            channel: Arc::from("example"),
            content: Arc::from("hello"),
            timestamp,
            ..Default::default()
        };
        let mut buffer = crate::state::MessageBuffer::new(50);
        buffer.push(row("a", 1));
        let path = directory.path().join("example.bin.zst");

        let (version, rows) = rows_to_persist(&persisted, "example", &buffer, 0)
            .expect("a buffer never written must be written");
        assert!(write_recorded(
            &persisted,
            directory.path(),
            "example",
            version,
            &rows
        ));
        assert_eq!(read_stored_history_file(&path).unwrap().len(), 1);

        // Unchanged: nothing to write, even after the file was replaced.
        std::fs::write(&path, b"sentinel").unwrap();
        assert!(rows_to_persist(&persisted, "example", &buffer, 0).is_none());
        assert_eq!(std::fs::read(&path).unwrap(), b"sentinel");

        // Any change (here a deletion flag, which also drops the row from the
        // file) makes the next pass write.
        buffer.push(row("b", 2));
        assert!(buffer.update_by_id("a", |message| message.flags.is_deleted = true));
        let (version, rows) = rows_to_persist(&persisted, "example", &buffer, 0)
            .expect("a changed buffer must be written");
        assert_eq!(rows.len(), 1);
        assert!(write_recorded(
            &persisted,
            directory.path(),
            "example",
            version,
            &rows
        ));
        let stored = read_stored_history_file(&path).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, "b");
        assert!(rows_to_persist(&persisted, "example", &buffer, 0).is_none());

        // A failed write records nothing, so the next pass tries again.
        let missing = directory.path().join("missing");
        buffer.push(row("c", 3));
        let (version, rows) = rows_to_persist(&persisted, "example", &buffer, 0).unwrap();
        assert!(!write_recorded(
            &persisted, &missing, "example", version, &rows
        ));
        assert!(rows_to_persist(&persisted, "example", &buffer, 0).is_some());
    }

    #[test]
    fn persisted_history_rows_are_the_newest_kept_rows_oldest_first() {
        let row = |id: &str, timestamp: i64| ChatMessage {
            id: Arc::from(id),
            channel: Arc::from("example"),
            timestamp,
            ..Default::default()
        };
        let mut deleted = row("deleted", 5);
        deleted.flags.is_deleted = true;
        let mut system = row("system", 6);
        system.flags.is_system = true;
        let mut rows: Vec<ChatMessage> = (0..MAX_STORED_MESSAGES as i64 + 10)
            .map(|index| row(&format!("m{index}"), 10 + index))
            .collect();
        rows.insert(3, deleted);
        rows.push(system);

        let kept = newest_persisted_history_rows(rows.iter().rev(), 0);
        assert_eq!(kept.len(), MAX_STORED_MESSAGES);
        assert_eq!(kept.first().unwrap().id.as_ref(), "m10");
        assert_eq!(
            kept.last().unwrap().id.as_ref(),
            format!("m{}", MAX_STORED_MESSAGES + 9)
        );
        assert!(
            kept.windows(2)
                .all(|pair| pair[0].timestamp < pair[1].timestamp)
        );

        // Rows from before a clear are left out.
        let cleared = newest_persisted_history_rows(rows.iter().rev(), 10 + 205);
        assert_eq!(cleared.len(), 4);
        assert_eq!(cleared.first().unwrap().id.as_ref(), "m206");
    }

    #[test]
    fn live_history_shutdown_flushes_dirty_channels() {
        let dirty_channels = Arc::new(DashSet::new());
        assert!(mark_live_history_channel_dirty(&dirty_channels, "shutdown"));
        let (job_tx, job_rx) = crossbeam_channel::bounded(1);
        let (persisted_tx, persisted_rx) = crossbeam_channel::bounded(1);
        let worker_dirty_channels = Arc::clone(&dirty_channels);
        let worker = std::thread::spawn(move || {
            live_history_writer_loop(
                worker_dirty_channels,
                job_rx,
                Duration::from_secs(60),
                Arc::new(DashSet::new()),
                move |channels| {
                    let _ = persisted_tx.send(channels);
                },
            );
        });
        let (ack_tx, ack_rx) = std::sync::mpsc::channel();

        job_tx
            .send(LiveHistoryJob::Shutdown(ack_tx))
            .expect("shutdown should reach the history writer");
        ack_rx
            .recv_timeout(Duration::from_millis(100))
            .expect("history writer should acknowledge shutdown");

        assert_eq!(
            persisted_rx
                .recv_timeout(Duration::from_millis(100))
                .expect("shutdown should flush dirty channels"),
            vec!["shutdown".to_string()]
        );
        worker.join().expect("history writer should stop");
    }

    #[test]
    fn live_history_empty_snapshot_removes_stale_file() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let path = directory.path().join("example.bin.zst");
        std::fs::write(&path, b"stale").expect("stale history fixture should be written");

        remove_channel_history_snapshot(&path, "example");

        assert!(!path.exists());
    }

    fn compressed_history_fixture(payload: &[u8]) -> Vec<u8> {
        zstd::encode_all(payload, 3).expect("history fixture should compress")
    }

    #[test]
    fn history_cache_filesystem_failure_preserves_path() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");

        let error = read_bounded_history_payload(directory.path())
            .expect_err("a directory cannot be read as a history snapshot");

        assert!(matches!(&error, HistoryCacheReadError::Io { .. }));
        assert!(directory.path().exists());
    }

    #[test]
    fn history_cache_compressed_limit_preserves_sparse_snapshot() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let path = directory.path().join("oversized.bin.zst");
        let file = std::fs::File::create(&path).expect("sparse history fixture should be created");
        file.set_len(MAX_HISTORY_CACHE_COMPRESSED_BYTES + 1)
            .expect("sparse history fixture should be sized");
        drop(file);

        let error = read_bounded_history_payload(&path)
            .expect_err("oversized sparse snapshots must exceed the compressed limit");
        assert!(matches!(
            &error,
            HistoryCacheReadError::CompressedSizeLimit { .. }
        ));
        assert!(path.exists());
    }

    #[test]
    fn history_cache_corrupt_zstd_preserves_snapshot() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let path = directory.path().join("corrupt-zstd.bin.zst");
        std::fs::write(&path, b"not zstd").expect("corrupt history fixture should be written");

        let error = read_bounded_history_payload(&path)
            .expect_err("corrupt zstd bytes must be classified as invalid snapshots");
        assert!(matches!(
            &error,
            HistoryCacheReadError::InvalidSnapshot { .. }
        ));
        assert!(path.exists());
    }

    #[test]
    fn history_cache_small_decompression_limit_preserves_snapshot() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let path = directory.path().join("decompression-limit.bin.zst");
        let compressed = compressed_history_fixture(b"small bounded fixture");
        std::fs::write(&path, &compressed).expect("compressed history fixture should be written");
        const SMALL_DECOMPRESSED_LIMIT: usize = 4;

        let error = decode_bounded_history_payload(&compressed, SMALL_DECOMPRESSED_LIMIT)
            .expect_err("small fixture must exceed the test decompression limit");
        assert!(matches!(
            &error,
            HistoryCacheReadError::DecompressedSizeLimit {
                limit_bytes: SMALL_DECOMPRESSED_LIMIT
            }
        ));
        assert!(path.exists());
    }

    #[test]
    fn history_cache_valid_zstd_with_corrupt_bincode_preserves_snapshot() {
        let directory = tempfile::tempdir().expect("temporary history directory should exist");
        let path = directory.path().join("corrupt-bincode.bin.zst");
        std::fs::write(
            &path,
            compressed_history_fixture(b"not a bincode history payload"),
        )
        .expect("valid zstd fixture should be written");

        let decompressed = read_bounded_history_payload(&path)
            .expect("valid zstd fixture should decompress before bincode validation");
        let error = decode_stored_messages(&decompressed)
            .map(|messages| messages.len())
            .expect_err("corrupt bincode must be classified as an invalid snapshot");
        assert!(matches!(
            &error,
            HistoryCacheReadError::InvalidSnapshot { .. }
        ));
        assert!(path.exists());
    }

    #[test]
    fn untokenized_rows_keep_everything_but_the_slots() {
        let tokenized = stored_message_fixture().into_chat_message("host", true);
        let bare = stored_message_fixture().into_chat_message("host", false);
        assert!(!tokenized.slots.is_empty());
        assert!(bare.slots.is_empty());
        assert_eq!(
            bare.structure_hash,
            crate::backend::slots::compute_structure_hash(&[])
        );
        assert_eq!(bare.id, tokenized.id);
        assert_eq!(bare.content, tokenized.content);
        assert_eq!(bare.twitch_emotes_tag, tokenized.twitch_emotes_tag);
        assert_eq!(bare.emote_lookup_channel, tokenized.emote_lookup_channel);
        assert_eq!(
            bare.emote_lookup_source_id,
            tokenized.emote_lookup_source_id
        );
        assert_eq!(bare.user_id, tokenized.user_id);
        assert_eq!(bare.reply_emote_offset, tokenized.reply_emote_offset);
        assert_eq!(bare.flags.highlight_type, tokenized.flags.highlight_type);
    }

    #[test]
    fn a_restored_shared_chat_partner_row_stays_one() {
        let restored = |channel: Option<&str>, source_id: Option<&str>| {
            let mut stored = stored_message_fixture();
            stored.emote_lookup_channel = channel.map(str::to_string);
            stored.emote_lookup_source_id = source_id.map(str::to_string);
            // As the formats before V6 load.
            stored.is_shared_chat = false;
            stored.into_chat_message("host", false)
        };
        // A partner whose login was not known yet is stored with an empty
        // channel and its room id.
        for partner in [
            restored(Some("partner"), None),
            restored(Some(""), Some("42")),
        ] {
            assert!(partner.flags.is_shared_chat);
            assert!(!partner.allows_pinning());
        }
        let own = restored(None, None);
        assert!(!own.flags.is_shared_chat);
        assert!(own.allows_pinning());
    }

    fn stored_message_fixture() -> StoredMessage {
        StoredMessage {
            twitch_gifs_tag: None,
            id: "postcard-v4".to_string(),
            sender: "sender".to_string(),
            display_name: "Sender".to_string(),
            content: "plain".to_string(),
            emote_lookup_channel: Some("source".to_string()),
            emote_lookup_source_id: Some("source-id".to_string()),
            color: Some("#abcdef".to_string()),
            badges: vec!["subscriber".to_string()],
            timestamp: 1,
            user_id: Some("123".to_string()),
            twitch_emotes_tag: Some("25:0-4".to_string()),
            reply_emote_offset: 0,
            is_action: false,
            reply_parent_msg_id: Some("parent".to_string()),
            reply_parent_user_login: Some("parent-login".to_string()),
            reply_parent_display_name: Some("Parent".to_string()),
            reply_parent_msg_body: Some("parent body".to_string()),
            reply_parent_user_id: Some("456".to_string()),
            reply_thread_root_id: Some("root".to_string()),
            highlight: None,
            is_first_message: false,
            is_shared_chat: true,
            is_elevated_message: false,
            is_hype_chat: false,
            bits: 0,
        }
    }

    fn stored_message_v3_fixture() -> StoredMessageV3 {
        StoredMessageV3 {
            id: "legacy-v3".to_string(),
            sender: "sender".to_string(),
            display_name: "Sender".to_string(),
            content: "plain".to_string(),
            emote_lookup_channel: Some("source".to_string()),
            emote_lookup_source_id: Some("source-id".to_string()),
            color: Some("#abcdef".to_string()),
            badges: vec!["subscriber".to_string()],
            timestamp: 1,
            user_id: Some("123".to_string()),
            twitch_emotes_tag: Some("25:0-4".to_string()),
            reply_emote_offset: 0,
            is_action: false,
            reply_parent_msg_id: Some("parent".to_string()),
            reply_parent_user_login: Some("parent-login".to_string()),
            reply_parent_display_name: Some("Parent".to_string()),
            reply_parent_msg_body: Some("parent body".to_string()),
            reply_parent_user_id: Some("456".to_string()),
        }
    }

    fn stored_message_v1_fixture() -> StoredMessageV1 {
        StoredMessageV1 {
            id: "legacy-v1".to_string(),
            sender: "sender".to_string(),
            display_name: "Sender".to_string(),
            content: "plain".to_string(),
            color: None,
            badges: Vec::new(),
            timestamp: 1,
            user_id: None,
            twitch_emotes_tag: None,
            reply_emote_offset: 0,
            is_action: false,
            reply_parent_msg_id: None,
            reply_parent_user_login: None,
            reply_parent_display_name: None,
            reply_parent_msg_body: None,
        }
    }

    fn stored_message_v2_fixture() -> StoredMessageV2 {
        StoredMessageV2 {
            id: "legacy-v2".to_string(),
            sender: "sender".to_string(),
            display_name: "Sender".to_string(),
            content: "plain".to_string(),
            color: None,
            badges: Vec::new(),
            timestamp: 1,
            user_id: None,
            twitch_emotes_tag: None,
            reply_emote_offset: 0,
            is_action: false,
            reply_parent_msg_id: None,
            reply_parent_user_login: None,
            reply_parent_display_name: None,
            reply_parent_msg_body: None,
            reply_parent_user_id: None,
        }
    }

    #[test]
    fn history_v6_round_trip_preserves_current_message_fields() {
        let stored = vec![stored_message_fixture()];
        let payload = encode_stored_messages(&stored).expect("v6 history should encode");
        assert!(payload.starts_with(HISTORY_CACHE_V6_MAGIC));

        let restored = decode_stored_messages(&payload).expect("v6 history should decode");
        assert_eq!(restored.len(), 1);
        let restored = &restored[0];
        assert_eq!(restored.id, stored[0].id);
        assert_eq!(
            restored.emote_lookup_channel,
            stored[0].emote_lookup_channel
        );
        assert_eq!(
            restored.emote_lookup_source_id,
            stored[0].emote_lookup_source_id
        );
        assert_eq!(
            restored.reply_parent_user_id,
            stored[0].reply_parent_user_id
        );
    }

    #[test]
    fn history_v6_rejects_trailing_payload_bytes() {
        let mut payload = encode_stored_messages(&[stored_message_fixture()])
            .expect("v6 history fixture should encode");
        payload.push(0);

        let error = decode_stored_messages(&payload)
            .map(|messages| messages.len())
            .expect_err("v6 history must consume the complete payload");
        assert!(matches!(
            error,
            HistoryCacheReadError::InvalidSnapshot {
                stage: "V6 payload",
                ..
            }
        ));
    }

    #[test]
    fn history_v5_loads_with_defaults_for_the_newer_fields() {
        let current = stored_message_fixture();
        let row = StoredMessageV5 {
            id: "legacy-v5".to_string(),
            sender: current.sender,
            display_name: current.display_name,
            content: current.content,
            emote_lookup_channel: current.emote_lookup_channel,
            emote_lookup_source_id: current.emote_lookup_source_id,
            color: current.color,
            badges: current.badges,
            timestamp: 7,
            user_id: current.user_id,
            twitch_emotes_tag: current.twitch_emotes_tag,
            reply_emote_offset: 3,
            is_action: true,
            reply_parent_msg_id: current.reply_parent_msg_id,
            reply_parent_user_login: current.reply_parent_user_login,
            reply_parent_display_name: current.reply_parent_display_name,
            reply_parent_msg_body: current.reply_parent_msg_body,
            reply_parent_user_id: current.reply_parent_user_id,
            twitch_gifs_tag: Some("gifs".to_string()),
        };
        let mut payload = HISTORY_CACHE_V5_MAGIC.to_vec();
        payload.extend(postcard::to_stdvec(&vec![row]).expect("v5 history should encode"));

        let restored = decode_stored_messages(&payload)
            .expect("v5 history should decode")
            .pop()
            .expect("one row");
        assert_eq!(restored.id, "legacy-v5");
        assert_eq!(restored.timestamp, 7);
        assert_eq!(restored.reply_emote_offset, 3);
        assert!(restored.is_action);
        assert_eq!(restored.reply_parent_user_id.as_deref(), Some("456"));
        assert_eq!(restored.twitch_gifs_tag.as_deref(), Some("gifs"));
        assert_eq!(restored.reply_thread_root_id, None);
        assert_eq!(restored.highlight, None);
        assert!(!restored.is_shared_chat);
    }

    #[test]
    fn cached_rows_keep_their_highlight_flags_and_thread() {
        let message = ChatMessage {
            id: Arc::from("row"),
            sender: Arc::from("luna"),
            reply: Some(ReplyInfo {
                parent_msg_id: Arc::from("bob"),
                parent_user_login: Arc::from("bob"),
                thread_root_id: Some(Arc::from("root")),
                ..Default::default()
            }),
            flags: MessageFlags {
                highlight_type: Some(HighlightType::CustomPhrase {
                    pattern: "cachedrops".to_string(),
                    color: Some("#112233".to_string()),
                }),
                is_first_message: true,
                bits: 1500,
                ..Default::default()
            },
            ..Default::default()
        };
        let payload = encode_stored_messages(&[StoredMessage::from_chat_message(&message)])
            .expect("history should encode");
        let restore = || {
            decode_stored_messages(&payload)
                .expect("history should decode")
                .pop()
                .expect("one row")
                .into_chat_message("host", false)
        };
        let _switches = crate::backend::highlight_decision::SWITCHES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let rule_id = "history-cache-test-rule";
        settings::add_highlight_rule(settings::HighlightRule {
            id: rule_id.to_string(),
            target: settings::HighlightRuleTarget::Phrase,
            pattern: "cachedrops".to_string(),
            regex: false,
            case_sensitive: false,
            show_in_mentions: false,
            play_sound: false,
            alert: false,
            sound_path: None,
            enabled: true,
            color: Some("#112233".to_string()),
        });
        let restored = restore();
        settings::remove_highlight_rule(rule_id);
        assert_eq!(
            restore().flags.highlight_type,
            None,
            "the rule is gone, and with it the highlight"
        );
        assert_eq!(restored.flags.highlight_type, message.flags.highlight_type);
        assert!(restored.flags.is_from_cache);
        assert!(restored.flags.is_first_message);
        assert_eq!(restored.flags.bits, 1500);
        assert!(!restored.flags.is_hype_chat);
        assert_eq!(restored.reply, message.reply);
    }

    #[test]
    fn a_saved_bits_flag_reads_as_an_amount() {
        for (flag, bits) in [(false, 0u32), (true, 1)] {
            assert_eq!(
                postcard::to_stdvec(&flag).expect("a flag should encode"),
                postcard::to_stdvec(&bits).expect("an amount should encode")
            );
        }
    }

    #[test]
    fn cached_highlights_are_checked_against_the_account_and_settings() {
        let _switches = crate::backend::highlight_decision::SWITCHES
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let restore = |saved: Option<HighlightType>, content: &str, sender: &str, parent: &str| {
            let reply = ReplyInfo {
                parent_user_login: Arc::from(parent),
                ..Default::default()
            };
            restored_highlight(saved, content, sender, Some(&reply), "ann")
        };
        let mention = Some(HighlightType::Mention);
        // An older format saved nothing; the name must stand alone.
        assert_eq!(restore(None, "the channel", "luna", "bob"), None);
        assert_eq!(restore(None, "hi ann", "luna", "bob"), mention);
        assert_eq!(restore(None, "sure", "luna", "Ann"), mention);
        assert_eq!(restore(None, "ann here", "ann", "ann"), None);
        // Saved while another account was signed in.
        assert_eq!(restore(mention.clone(), "hi bob", "luna", "bob"), None);
        let joined = |username: &str| {
            Some(HighlightType::ParticipatedReply {
                username: username.to_string(),
            })
        };
        assert_eq!(restore(joined("bob"), "sure", "luna", "dan"), None);
        assert_eq!(restore(joined("ann"), "sure", "luna", "dan"), joined("ann"));
        let own = Some(HighlightType::SelfMessage);
        settings::set_enable_self_message_highlight(true);
        assert_eq!(restore(own.clone(), "hi", "luna", "dan"), None);
        assert_eq!(restore(own.clone(), "hi", "ann", "dan"), own);
        settings::set_enable_self_message_highlight(false);
        assert_eq!(restore(own, "hi", "ann", "dan"), None);
        let first = Some(HighlightType::FirstMessage);
        assert_eq!(restore(first.clone(), "hi", "luna", "dan"), first);
        settings::set_builtin_highlight_enabled("first_message", false);
        assert_eq!(restore(first.clone(), "hi", "luna", "dan"), None);
        assert_eq!(restore(first, "hi ann", "luna", "dan"), mention);
        settings::set_builtin_highlight_enabled("first_message", true);
    }

    #[test]
    fn history_v4_rejects_corrupt_payload() {
        let mut payload = HISTORY_CACHE_V4_MAGIC.to_vec();
        payload.push(0x80);

        let error = decode_stored_messages(&payload)
            .map(|messages| messages.len())
            .expect_err("truncated postcard payload must be classified as invalid");
        assert!(matches!(
            error,
            HistoryCacheReadError::InvalidSnapshot {
                stage: "V4 payload",
                ..
            }
        ));
    }

    #[test]
    fn history_v3_preserves_shared_emote_lookup_scope() {
        let stored = vec![stored_message_v3_fixture()];
        let encoded = bincode::encode_to_vec(&stored, bincode::config::standard())
            .expect("v3 history should encode");
        let mut payload = HISTORY_CACHE_V3_MAGIC.to_vec();
        payload.extend(encoded);

        let restored = decode_stored_messages(&payload)
            .expect("v3 history should decode")
            .pop()
            .expect("one row")
            .into_chat_message("host", true);

        assert_eq!(restored.emote_lookup_channel.as_deref(), Some("source"));
        assert_eq!(
            restored.emote_lookup_source_id.as_deref(),
            Some("source-id")
        );
    }

    #[test]
    fn history_v3_rejects_trailing_payload_bytes() {
        let encoded =
            bincode::encode_to_vec(&[stored_message_v3_fixture()], bincode::config::standard())
                .expect("v3 history fixture should encode");
        let mut payload = HISTORY_CACHE_V3_MAGIC.to_vec();
        payload.extend(encoded);
        payload.push(0);

        let error = decode_stored_messages(&payload)
            .map(|messages| messages.len())
            .expect_err("v3 history must consume the complete payload");
        assert!(matches!(
            error,
            HistoryCacheReadError::InvalidSnapshot {
                stage: "V3 payload",
                ..
            }
        ));
    }

    #[test]
    fn history_v1_defaults_newer_fields() {
        let stored = vec![stored_message_v1_fixture()];
        let payload = bincode::encode_to_vec(&stored, bincode::config::standard())
            .expect("v1 history fixture should encode");

        let restored = decode_stored_messages(&payload)
            .expect("v1 history should decode")
            .pop()
            .expect("one row");

        assert_eq!(restored.emote_lookup_channel, None);
        assert_eq!(restored.emote_lookup_source_id, None);
        assert_eq!(restored.reply_parent_user_id, None);
    }

    #[test]
    fn history_v1_rejects_trailing_payload_bytes() {
        let encoded =
            bincode::encode_to_vec(&[stored_message_v1_fixture()], bincode::config::standard())
                .expect("v1 history fixture should encode");
        let mut payload = encoded;
        payload.push(0);

        let error = decode_stored_messages(&payload)
            .map(|messages| messages.len())
            .expect_err("v1 history must consume the complete payload");
        assert!(matches!(
            error,
            HistoryCacheReadError::InvalidSnapshot {
                stage: "V1 payload",
                ..
            }
        ));
    }

    #[test]
    fn history_v2_defaults_emote_lookup_to_owning_channel() {
        let stored = vec![stored_message_v2_fixture()];
        let encoded = bincode::encode_to_vec(&stored, bincode::config::standard())
            .expect("v2 history fixture should encode");
        let mut payload = HISTORY_CACHE_V2_MAGIC.to_vec();
        payload.extend(encoded);

        let restored = decode_stored_messages(&payload)
            .expect("v2 history should decode")
            .pop()
            .expect("one row")
            .into_chat_message("host", true);

        assert_eq!(restored.emote_lookup_channel, None);
    }

    #[test]
    fn history_v2_rejects_trailing_payload_bytes() {
        let encoded =
            bincode::encode_to_vec(&[stored_message_v2_fixture()], bincode::config::standard())
                .expect("v2 history fixture should encode");
        let mut payload = HISTORY_CACHE_V2_MAGIC.to_vec();
        payload.extend(encoded);
        payload.push(0);

        let error = decode_stored_messages(&payload)
            .map(|messages| messages.len())
            .expect_err("v2 history must consume the complete payload");
        assert!(matches!(
            error,
            HistoryCacheReadError::InvalidSnapshot {
                stage: "V2 payload",
                ..
            }
        ));
    }
}
