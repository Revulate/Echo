use crate::slot::MessageSlot;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use std::sync::Arc;
use uuid::Uuid;

/// Type of highlight applied to a message
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HighlightType {
    Whisper,
    Mention,
    User {
        username: String,
    },
    ParticipatedReply {
        username: String,
    },
    Badge {
        badge: String,
    },
    HighlightedMessage,
    FirstMessage,
    ReturningChatter,
    Subscription,
    Raid,
    BitsBadge,
    Announcement {
        /// Twitch Helix announcement color variant (PRIMARY/BLUE/GREEN/ORANGE/PURPLE).
        #[serde(default)]
        color: Option<String>,
    },
    WatchStreak,
    Phrase {
        pattern: String,
    },
    CustomPhrase {
        pattern: String,
        color: Option<String>,
    },
    CustomUser {
        username: String,
        color: Option<String>,
    },
    CustomBadge {
        badge: String,
        color: Option<String>,
    },
    SelfMessage,
    /// Paid/elevated chat or Hype Chat message.
    Elevated,
    ChannelPointRedeem {
        reward_id: String,
        reward_title: String,
        reward_cost: u32,
    },
}

/// Reply information for messages that are replies to other messages
///
/// Uses Arc<str> for zero-cost cloning, matching ChatMessage's string strategy
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ReplyInfo {
    pub parent_msg_id: Arc<str>,
    pub parent_user_login: Arc<str>,
    pub parent_display_name: Arc<str>,
    /// Optional Twitch ID supplied by reply metadata; it is only consumed by
    /// cosmetic display-name rules and never replaces the canonical login.
    pub parent_user_id: Option<Arc<str>>,
    pub parent_msg_body: Option<Arc<str>>,
    /// First message of the thread, when it is not the direct parent.
    pub thread_root_id: Option<Arc<str>>,
}

impl ReplyInfo {
    /// Id of the thread's first message, which every reply in it shares. For a
    /// reply without the metadata this is the direct parent.
    pub fn root_id(&self) -> &str {
        self.thread_root_id
            .as_deref()
            .unwrap_or(&self.parent_msg_id)
    }
}

/// Prefix of the synthetic id carried by derived day-divider display rows.
///
/// Day dividers are built by `ChatState`'s display projection and never enter
/// the authoritative channel buffer, so this prefix cannot collide with a Twitch
/// message id (UUID) or an optimistic echo id (`optimistic-…`).
pub const DAY_DIVIDER_ID_PREFIX: &str = "__echo_day__";

/// Build the stable synthetic id of the day divider that precedes
/// `next_message_id`: `__echo_day__:{channel}:{YYYY-MM-DD}:{next_real_message_id}`.
///
/// Keying the id on the following real message keeps it stable across history
/// pages, so a boundary that is already on screen is not duplicated when older
/// messages are prepended.
pub fn day_divider_id(channel: &str, date_iso: &str, next_message_id: &str) -> String {
    format!("{DAY_DIVIDER_ID_PREFIX}:{channel}:{date_iso}:{next_message_id}")
}

/// Prefix of the id of the notice added when a moderator deletes one message.
const DELETION_NOTICE_ID_PREFIX: &str = "deletion-notice-";

/// Id of the notice for the deleted message `message_id`. The notice quotes
/// the removed text, so a view that hides removed text finds it by this id.
pub fn deletion_notice_id(message_id: &str) -> String {
    format!("{DELETION_NOTICE_ID_PREFIX}{message_id}")
}

/// Type of system message
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SystemMessageType {
    /// Upload started
    UploadStart,
    /// Upload completed successfully
    UploadSuccess {
        url: String,
        delete_url: Option<String>,
    },
    /// Upload failed
    UploadError { error: String },
    /// Informational message
    Info,
    /// Error message
    Error { message: String },
    /// Connection status change
    ConnectionStatus { status: String },
}

/// How moderator-removed (CLEARMSG, timeout, ban, chat clear) rows are shown.
///
/// The backend always keeps the original row and marks it deleted; this mode
/// is a presentation choice made by the global setting or overridden per split.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DeletedMessageMode {
    /// Show removed rows as if nothing happened.
    Disable,
    /// Remove them from the split.
    Hide,
    /// Collapse each to `<message deleted>`; a click reveals the original.
    Replace,
    /// Fade and strike through the original text.
    Strikethrough,
    /// Fade the original text.
    #[default]
    Dim,
}

/// How a deleted row looks once a split has applied its [`DeletedMessageMode`].
/// Splits derive the row they paint, so the shared layout cache never has to
/// know which split asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum DeletedPresentation {
    /// Original text, faded.
    #[default]
    Dimmed,
    /// Original text, faded and struck through.
    Struck,
    /// `<message deleted>` stand-in that a click expands.
    Collapsed,
}

/// Client platform inferred from Twitch's `client-nonce` IRC tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientOrigin {
    #[default]
    Unknown,
    Web,
    Android,
    Ios,
    Mobile,
    Abnormal,
}

impl ClientOrigin {
    /// Detect client origin using Twitch's `client-nonce` conventions:
    /// - 8..=13 lowercase ASCII alphanumeric chars -> `Mobile` (new mobile client)
    /// - 32 lowercase hex chars -> `Web`
    /// - 36-char UUIDv4 lowercase -> `Android`
    /// - 36-char UUIDv4 uppercase -> `Ios`
    /// - non-empty but unmatched -> `Abnormal`
    /// - missing or empty -> `Unknown`
    pub fn detect_from_nonce(nonce: Option<&str>) -> Self {
        let Some(nonce) = nonce.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Unknown;
        };
        let bytes = nonce.as_bytes();
        if (8..=13).contains(&bytes.len()) {
            if bytes
                .iter()
                .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
            {
                return Self::Mobile;
            }
            return Self::Abnormal;
        }
        if bytes.len() == 32 {
            if bytes
                .iter()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
            {
                return Self::Web;
            }
            return Self::Abnormal;
        }
        if bytes.len() == 36
            && bytes[8] == b'-'
            && bytes[13] == b'-'
            && bytes[18] == b'-'
            && bytes[23] == b'-'
            && bytes[14] == b'4'
        {
            let variant_lower = matches!(bytes[19], b'8' | b'9' | b'a' | b'b');
            let variant_upper = matches!(bytes[19], b'8' | b'9' | b'A' | b'B');
            let is_lower = variant_lower
                && bytes.iter().enumerate().all(|(i, b)| {
                    matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_digit() || (b'a'..=b'f').contains(b)
                });
            if is_lower {
                return Self::Android;
            }
            let is_upper = variant_upper
                && bytes.iter().enumerate().all(|(i, b)| {
                    matches!(i, 8 | 13 | 18 | 23) || b.is_ascii_digit() || (b'A'..=b'F').contains(b)
                });
            if is_upper {
                return Self::Ios;
            }
        }
        Self::Abnormal
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Web => "web",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Mobile => "mobile",
            Self::Abnormal => "abnormal",
        }
    }

    pub fn badge_label(self) -> Option<&'static str> {
        match self {
            Self::Web => Some("WEB"),
            Self::Android => Some("AND"),
            Self::Ios => Some("iOS"),
            Self::Mobile => Some("MOB"),
            Self::Abnormal => Some("!"),
            Self::Unknown => None,
        }
    }
}

/// Flags for message rendering behavior
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MessageFlags {
    /// `/me` action message.
    pub is_action: bool,
    /// Highlight that colors the row's bar and background.
    pub highlight_type: Option<HighlightType>,
    /// System message (sub notification, etc.).
    pub is_system: bool,
    /// Twitch USERNOTICE row: a stable id, but not a reply or delete target.
    pub is_usernotice: bool,
    /// The sender's first message in this channel.
    pub is_first_message: bool,
    /// Kind of system message, with its associated data.
    pub system_type: Option<SystemMessageType>,
    /// Message from shared chat (a different source room).
    pub is_shared_chat: bool,
    /// Removed by Twitch CLEARMSG, a timeout, a ban or a chat clear.
    pub is_deleted: bool,
    /// Presentation of a deleted row; only read while `is_deleted` is set.
    pub deleted_presentation: DeletedPresentation,
    /// The user opened this row in one split, so that split's copy of it is
    /// exempt from the message height limit. Never set on the stored row.
    pub height_expanded: bool,
    /// Twitch paid/elevated chat message.
    pub is_elevated_message: bool,
    /// Twitch Hype Chat / paid pinned chat message.
    pub is_hype_chat: bool,
    /// Bits the message was sent with, zero for most. They pay for its
    /// cheermotes; see [`crate::cheermote`].
    pub bits: u32,
    /// Read back from the disk history cache: the highlight and the flags
    /// above date from when the row was saved.
    pub is_from_cache: bool,
    /// Joined the channel's buffer from message history instead of arriving
    /// live. Only the optional history fade reads it, so it is no part of the
    /// layout fingerprint.
    pub is_history: bool,
    /// AutoMod held/updated system row.
    pub is_automod: bool,
    /// AutoMod hold awaiting a moderator decision (renders inline Allow/Deny).
    pub is_automod_pending: bool,
    /// Suspicious-user system row.
    pub is_suspicious_user: bool,
    /// Restricted suspicious-user state.
    pub is_restricted: bool,
    /// Monitored suspicious-user state.
    pub is_monitored: bool,
    /// System row with something Twitch tells only moderators: who acted and
    /// why, a held message, a term. The stream overlay leaves such rows out.
    pub is_moderators_only: bool,
    /// Meant only for the person using Echo, such as a report on an upload, a
    /// command, the connection or an error, or the copy of a whisper shown in
    /// a channel. The stream overlay leaves such rows out.
    pub is_private: bool,
    /// Similarity detector flagged this message as repeating recent chat.
    /// Such rows are dimmed (shaded toward the background) instead of
    /// highlighted; set only when no stronger highlight applies and the
    /// "Shade similar messages" option is enabled.
    pub is_similar: bool,
    /// Zebra-striping parity, assigned when the message enters its channel
    /// buffer. Stored on the message rather than derived from the row index
    /// so pruning the buffer front does not flip the parity of every visible
    /// row.
    pub is_alternate_row: bool,
    /// Client platform inferred from the `client-nonce` IRC tag.
    pub client_origin: ClientOrigin,
    /// Twitch Bits power-up gigantified emote (`msg-id=gigantified-emote-message`).
    pub is_gigantified_emote: bool,
    /// FrankerFaceZ Giant Emote channel-point reward (`FFZ:GE`).
    pub is_ffz_giant_emote: bool,
    /// Optional target chatter login for moderation system notices and gift-sub
    /// recipient notices so usercards include them in recent messages.
    pub target_user: Option<Arc<str>>,
    /// What only a split's own filters still ask about the message.
    pub filter_facts: FilterFacts,
}

/// Kind of USERNOTICE a row came from, whichever highlight it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum NoticeKind {
    #[default]
    None,
    Subscription,
    WatchStreak,
    Announcement,
    BitsBadge,
    /// A raid or any other notice.
    Other,
}

/// What a filter can read about a message that its row does not otherwise
/// keep. Channel filters read the message's tags when it arrives; a split's
/// own filters are evaluated against its row, possibly much later. Rows read
/// back from the disk history cache have none of this until the message
/// history service returns the same message; the Bits a message was sent with
/// are in the cache, because they are no part of this.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct FilterFacts {
    /// Bits total a Bits badge notice announces. What a message was sent with
    /// is [`MessageFlags::bits`].
    pub notice_bits: u32,
    /// Months the sender has been subscribed, or 0.
    pub sub_months: u16,
    pub notice: NoticeKind,
    /// A mention or highlight rule matched, also when the row shows another
    /// highlight.
    pub is_highlighted: bool,
    pub is_similar: bool,
    pub is_returning_chatter: bool,
    /// Sent with a channel point redemption.
    pub is_points_redeemed: bool,
    /// Kept apart because few messages have either.
    pub rare: Option<Arc<RareFilterFacts>>,
}

/// The [`FilterFacts`] few messages have.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RareFilterFacts {
    /// Channel point custom reward attached to the message, or empty.
    pub reward_id: String,
    /// Names of the sender's badges the row does not show, such as those from
    /// a Shared Chat partner's channel.
    pub hidden_badges: Vec<String>,
}

impl RareFilterFacts {
    /// The facts to store, or none when there is nothing in them.
    pub fn stored(self) -> Option<Arc<Self>> {
        (self != Self::default()).then(|| Arc::new(self))
    }
}

/// Complete chat message with all parsed data
///
/// String fields are `Arc<str>` so message clones share them, and badges are
/// a `SmallVec` so the common case of 1-4 badges needs no heap allocation.
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub id: Arc<str>,
    pub channel: Arc<str>,
    /// Channel catalog used to resolve third-party emotes for this row.
    /// `None` means the owning `channel`; `Some("")` intentionally means
    /// global/user catalogs only for an unresolved shared-chat source.
    pub emote_lookup_channel: Option<Arc<str>>,
    /// Source room id retained only while a shared-chat source login is unresolved.
    pub emote_lookup_source_id: Option<Arc<str>>,
    pub sender: Arc<str>,
    pub display_name: Arc<str>,
    pub content: Arc<str>,
    pub color: Option<Arc<str>>,
    pub badges: SmallVec<[Arc<str>; 4]>, // "name:version"
    pub timestamp: i64,
    /// Immutable message slots. Emotes are resolved when the message is
    /// parsed; a word whose emote is not loaded stays text until a reparse.
    pub slots: Arc<[MessageSlot]>,
    /// Pre-computed structure hash for cache invalidation
    pub structure_hash: u64,
    pub reply: Option<ReplyInfo>,
    pub flags: MessageFlags,
    /// IRC emotes tag stored for Twitch emote position lookups
    pub twitch_emotes_tag: Option<Arc<str>>,
    /// Original Twitch IRC GIF annotations. URLs and scalar ranges are retained
    /// verbatim so history and reparsing preserve the provider's media identity.
    pub twitch_gifs_tag: Option<Arc<str>>,
    /// Twitch user ID (from user-id IRC tag)
    pub user_id: Option<Arc<str>>,
    /// Offset applied to twitch_emotes_tag positions due to reply mention stripping.
    /// The raw tag keeps its unadjusted positions, so retokenizing subtracts
    /// this from parsed positions to land the emotes on the stripped text.
    pub reply_emote_offset: usize,
}

impl ChatMessage {
    /// Whether Twitch accepts reply/delete/moderation actions against this row.
    /// USERNOTICE IDs are stable for display deduplication but are not ordinary
    /// chat-message targets.
    pub fn allows_remote_message_actions(&self) -> bool {
        !self.flags.is_system
            && !self.flags.is_usernotice
            && !matches!(
                self.flags.highlight_type.as_ref(),
                Some(HighlightType::Whisper)
            )
    }

    /// Whether a moderator can pin this row: an ordinary message of this
    /// channel that has not been deleted. A row mirrored from a Shared Chat
    /// partner belongs to the partner's channel.
    pub fn allows_pinning(&self) -> bool {
        self.allows_remote_message_actions() && !self.flags.is_shared_chat && !self.flags.is_deleted
    }

    /// ISO `YYYY-MM-DD` label when this row is a derived day divider.
    ///
    /// Day dividers are display-only rows produced by `ChatState`'s projection:
    /// they never enter the authoritative buffer, carry no content, sender,
    /// badges, or slots, and are excluded from retention, unread counts, search,
    /// replies, moderation, and exports simply by never existing there. The date
    /// travels in the synthetic id (see [`day_divider_id`]) so no extra
    /// per-message allocation or model field is required.
    pub fn day_divider_date(&self) -> Option<&str> {
        if !self.flags.is_system {
            return None;
        }
        // `{channel}:{YYYY-MM-DD}:{next_real_message_id}` — Twitch logins and ISO
        // dates never contain ':', so the first two fields split unambiguously.
        let rest = self
            .id
            .strip_prefix(DAY_DIVIDER_ID_PREFIX)?
            .strip_prefix(':')?;
        let mut parts = rest.splitn(3, ':');
        let _channel = parts.next()?;
        let date_iso = parts.next()?;
        (!date_iso.is_empty()).then_some(date_iso)
    }

    /// Id of the deleted message this row reports, when it is the notice for
    /// one (see [`deletion_notice_id`]).
    pub fn reported_deletion_id(&self) -> Option<&str> {
        self.flags
            .is_system
            .then(|| self.id.strip_prefix(DELETION_NOTICE_ID_PREFIX))
            .flatten()
    }

    /// Whether the stream overlay leaves this row out: it is meant only for
    /// the person using Echo or for moderators, or quotes a deleted message.
    pub fn stays_off_stream(&self) -> bool {
        self.flags.is_private
            || self.flags.is_moderators_only
            || self.reported_deletion_id().is_some()
    }
}

impl Default for ChatMessage {
    fn default() -> Self {
        Self {
            id: Uuid::new_v4().to_string().into(),
            channel: Arc::from(""),
            emote_lookup_channel: None,
            emote_lookup_source_id: None,
            sender: Arc::from(""),
            display_name: Arc::from(""),
            content: Arc::from(""),
            color: None,
            badges: SmallVec::new(),
            timestamp: 0,
            slots: Arc::from([]),
            structure_hash: 0,
            reply: None,
            flags: MessageFlags::default(),
            twitch_emotes_tag: None,
            twitch_gifs_tag: None,
            user_id: None,
            reply_emote_offset: 0,
        }
    }
}
