//! Moderation Log component (Logic Only)
use crate::backend::lock_utils::RwLockExt;
use chrono::Utc;
use std::sync::LazyLock;
use std::sync::RwLock;

/// Type of moderation action
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModActionType {
    Ban,
    Unban,
    Timeout,
    Delete,
    Clear,
    Mod,
    Unmod,
    Vip,
    Unvip,
    Warning,
    ShieldEnable,
    ShieldDisable,
    ChatMode,
    AutomodTerms,
    UnbanRequest,
    Raid,
}

/// Who reported an action. Echo can hear of one action from its own request,
/// from IRC and from EventSub, in any order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModActionSource {
    Local,
    Irc,
    EventSub,
}

/// What an action was done to, kept apart from the displayed fields so that a
/// masked or renamed entry still matches later reports of the same action.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModActionKey {
    channel: String,
    /// The user's login, a deleted message's id, or nothing for a chat clear.
    subject: String,
}

/// A moderation action entry
#[derive(Debug, Clone)]
pub struct ModAction {
    pub action_type: ModActionType,
    pub username: String,
    pub channel: String,
    pub details: String,
    pub timestamp: i64,
    /// Length of a timeout, when the source reported one.
    pub timeout_secs: Option<u64>,
    /// Streamer mode replaced the user, channel and details with placeholders.
    pub masked: bool,
    key: ModActionKey,
    /// Which of the [`ModActionSource`]s have reported the action.
    reported_by: [bool; 3],
}

impl ModAction {
    pub fn new(
        action_type: ModActionType,
        username: impl Into<String>,
        channel: impl Into<String>,
        details: impl Into<String>,
        timestamp: i64,
    ) -> Self {
        let username = username.into();
        let channel = channel.into();
        let subject = match action_type {
            ModActionType::Clear => String::new(),
            _ => username.to_lowercase(),
        };
        Self {
            key: ModActionKey {
                channel: channel.to_lowercase(),
                subject,
            },
            action_type,
            username,
            channel,
            details: details.into(),
            timestamp,
            timeout_secs: None,
            masked: false,
            reported_by: [false; 3],
        }
    }

    /// Tell deletions apart by message, since one user can have several
    /// messages deleted at once.
    pub fn with_message_id(mut self, message_id: &str) -> Self {
        self.key.subject = message_id.to_lowercase();
        self
    }

    /// Show the Shared Chat partner channel the action happened in, while
    /// still matching other reports made for this channel.
    pub fn in_source_channel(mut self, source_channel: Option<&str>) -> Self {
        if let Some(source_channel) = source_channel {
            self.channel = source_channel.to_string();
        }
        self
    }

    pub fn with_timeout_secs(mut self, timeout_secs: Option<u64>) -> Self {
        self.timeout_secs = timeout_secs;
        self
    }
}

/// Global mod action store
pub static MOD_ACTIONS: LazyLock<RwLock<Vec<ModAction>>> =
    LazyLock::new(|| RwLock::new(Vec::new()));

const MAX_MOD_ACTIONS: usize = 100;
const MOD_ACTION_DUPLICATE_WINDOW_MS: u64 = 3_000;
/// How far apart EventSub and the other sources may report one action.
const EVENTSUB_REPORT_WINDOW_MS: u64 = 10_000;

/// Add a mod action to the store, or fold it into the entry another source
/// already made for the same action.
pub fn add_mod_action(action: ModAction, source: ModActionSource) {
    let hide_details = hides_mod_action_details(action.action_type);
    let action = sanitize_mod_action(action, hide_details);
    record_mod_action(&mut MOD_ACTIONS.write_or_recover(), action, source);
}

fn record_mod_action(actions: &mut Vec<ModAction>, mut action: ModAction, source: ModActionSource) {
    if let Some(entry) = actions
        .iter_mut()
        .find(|entry| is_same_action(entry, &action, source))
    {
        // Only EventSub names the moderator, and a local deletion knows no
        // more than the message id.
        let only_local = entry.reported_by == [true, false, false];
        if source == ModActionSource::EventSub
            || (only_local && action.action_type == ModActionType::Delete)
        {
            entry.username = action.username;
            entry.channel = action.channel;
            entry.details = action.details;
            entry.masked = action.masked;
        }
        entry.timeout_secs = entry.timeout_secs.or(action.timeout_secs);
        entry.reported_by[source as usize] = true;
        return;
    }

    action.reported_by[source as usize] = true;
    actions.insert(0, action);
    actions.truncate(MAX_MOD_ACTIONS);
}

/// Record a locally initiated moderation action so overlay-driven moderation
/// updates appear immediately instead of waiting for a matching system row.
pub fn record_local_mod_action(
    action_type: ModActionType,
    username: impl Into<String>,
    channel: impl Into<String>,
    details: impl Into<String>,
) {
    let action = ModAction::new(
        action_type,
        username,
        channel,
        details,
        Utc::now().timestamp_millis(),
    );
    add_mod_action(action, ModActionSource::Local);
}

/// [`record_local_mod_action`] for a timeout of known length.
pub fn record_local_timeout(
    username: impl Into<String>,
    channel: impl Into<String>,
    details: impl Into<String>,
    timeout_secs: u64,
) {
    let action = ModAction::new(
        ModActionType::Timeout,
        username,
        channel,
        details,
        Utc::now().timestamp_millis(),
    )
    .with_timeout_secs(Some(timeout_secs));
    add_mod_action(action, ModActionSource::Local);
}

/// Best-effort current ban state for a user, derived from the most recent
/// recorded Ban/Unban/Timeout action for them (the store is newest-first and
/// fed by both CLEARCHAT system messages and locally issued commands).
/// Timeouts count as banned while their recorded length is still running.
/// The store holds only the last 100 actions, so this is a heuristic, not
/// ground truth — unknown users default to "not banned".
pub fn is_user_likely_banned(channel: &str, username: &str) -> bool {
    let actions = MOD_ACTIONS.read_or_recover();
    let now_ms = Utc::now().timestamp_millis();
    for action in actions.iter() {
        if !action.username.eq_ignore_ascii_case(username)
            || !action.channel.eq_ignore_ascii_case(channel)
        {
            continue;
        }
        match action.action_type {
            ModActionType::Ban => return true,
            ModActionType::Unban => return false,
            ModActionType::Timeout => {
                return action.timeout_secs.is_some_and(|seconds| {
                    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
                    now_ms
                        < action
                            .timestamp
                            .saturating_add(seconds.saturating_mul(1000))
                });
            }
            _ => continue,
        }
    }
    false
}

/// Whether `source` reporting `action` describes what `entry` already holds.
/// EventSub delivers each action once, so two of its reports are two actions.
fn is_same_action(entry: &ModAction, action: &ModAction, source: ModActionSource) -> bool {
    if entry.action_type != action.action_type || entry.key != action.key {
        return false;
    }
    let already_reported = entry.reported_by[source as usize];
    let window = if source == ModActionSource::EventSub {
        if already_reported {
            return false;
        }
        EVENTSUB_REPORT_WINDOW_MS
    } else if !already_reported && entry.reported_by[ModActionSource::EventSub as usize] {
        EVENTSUB_REPORT_WINDOW_MS
    } else {
        MOD_ACTION_DUPLICATE_WINDOW_MS
    };
    entry.timestamp.abs_diff(action.timestamp) <= window
}

/// Whether streamer mode hides who and what an action of this type was about.
/// AutoMod terms have a switch of their own.
pub fn hides_mod_action_details(action_type: ModActionType) -> bool {
    use crate::backend::streamer_mode;
    is_hidden_by(
        action_type,
        streamer_mode::should_hide_mod_actions(),
        streamer_mode::should_hide_automod_terms(),
    )
}

fn is_hidden_by(
    action_type: ModActionType,
    hide_mod_actions: bool,
    hide_automod_terms: bool,
) -> bool {
    hide_mod_actions || (hide_automod_terms && action_type == ModActionType::AutomodTerms)
}

fn sanitize_mod_action(mut action: ModAction, hide_details: bool) -> ModAction {
    if !hide_details {
        return action;
    }
    action.masked = true;

    match action.action_type {
        ModActionType::Ban => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Ban details hidden in streamer mode".to_string();
        }
        ModActionType::Unban => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Unban details hidden in streamer mode".to_string();
        }
        ModActionType::Timeout => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Timeout details hidden in streamer mode".to_string();
        }
        ModActionType::Delete => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Deleted-message details hidden in streamer mode".to_string();
        }
        ModActionType::Clear => {
            action.username = "Hidden channel".to_string();
            action.channel = "hidden".to_string();
            action.details = "Chat-clear details hidden in streamer mode".to_string();
        }
        ModActionType::Mod => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Moderator details hidden in streamer mode".to_string();
        }
        ModActionType::Unmod => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Moderator details hidden in streamer mode".to_string();
        }
        ModActionType::Vip => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "VIP details hidden in streamer mode".to_string();
        }
        ModActionType::Unvip => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "VIP details hidden in streamer mode".to_string();
        }
        ModActionType::Warning => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Warning details hidden in streamer mode".to_string();
        }
        ModActionType::ShieldEnable => {
            action.username = "Hidden channel".to_string();
            action.channel = "hidden".to_string();
            action.details = "Shield Mode details hidden in streamer mode".to_string();
        }
        ModActionType::ShieldDisable => {
            action.username = "Hidden channel".to_string();
            action.channel = "hidden".to_string();
            action.details = "Shield Mode details hidden in streamer mode".to_string();
        }
        ModActionType::ChatMode | ModActionType::AutomodTerms | ModActionType::Raid => {
            action.username = "Hidden moderator".to_string();
            action.channel = "hidden".to_string();
            action.details = "Channel change hidden in streamer mode".to_string();
        }
        ModActionType::UnbanRequest => {
            action.username = "Hidden user".to_string();
            action.channel = "hidden".to_string();
            action.details = "Unban request details hidden in streamer mode".to_string();
        }
    }

    action
}

/// Get all mod actions
pub fn get_mod_actions() -> Vec<ModAction> {
    MOD_ACTIONS.read_or_recover().clone()
}

/// Clear all mod actions
pub fn clear_mod_actions() {
    MOD_ACTIONS.write_or_recover().clear();
}

#[cfg(test)]
mod tests {
    use super::ModActionSource::{EventSub, Irc, Local};
    use super::*;
    use core::prelude::v1::test;

    fn timeout(details: &str, timestamp: i64) -> ModAction {
        ModAction::new(ModActionType::Timeout, "alice", "host", details, timestamp)
    }

    fn details(actions: &[ModAction]) -> Vec<&str> {
        actions
            .iter()
            .map(|action| action.details.as_str())
            .collect()
    }

    #[test]
    fn one_action_keeps_the_moderator_in_every_arrival_order() {
        let reports = [(Local, "mine"), (Irc, "nameless"), (EventSub, "by bob")];
        for order in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let mut actions = Vec::new();
            for (step, index) in order.into_iter().enumerate() {
                let (source, text) = reports[index];
                let action = timeout(text, 1_000 * step as i64)
                    .with_timeout_secs((source == Irc).then_some(600));
                record_mod_action(&mut actions, action, source);
            }
            assert_eq!(details(&actions), ["by bob"], "{order:?}");
            assert_eq!(actions[0].timeout_secs, Some(600), "{order:?}");
        }
    }

    #[test]
    fn two_quick_actions_on_one_user_stay_two_entries() {
        for order in [
            [Irc, EventSub, Irc, EventSub],
            [EventSub, EventSub, Irc, Irc],
            [EventSub, Irc, EventSub, Irc],
        ] {
            let mut actions = Vec::new();
            let mut named = 0;
            for (step, source) in order.into_iter().enumerate() {
                let text = match source {
                    EventSub => {
                        named += 1;
                        ["", "by bob", "by carol"][named]
                    }
                    _ => "nameless",
                };
                record_mod_action(&mut actions, timeout(text, step as i64 * 100), source);
            }
            assert_eq!(details(&actions), ["by carol", "by bob"], "{order:?}");
        }
    }

    #[test]
    fn deletions_match_by_message() {
        let delete = |user: &str, id: &str, text: &str| {
            ModAction::new(ModActionType::Delete, user, "host", text, 0).with_message_id(id)
        };
        let mut actions = Vec::new();
        record_mod_action(&mut actions, delete("m-1", "m-1", "mine"), Local);
        record_mod_action(&mut actions, delete("alice", "m-1", "first"), Irc);
        record_mod_action(&mut actions, delete("alice", "m-2", "second"), Irc);
        assert_eq!(details(&actions), ["second", "first"]);
        assert_eq!(actions[1].username, "alice");
        record_mod_action(&mut actions, delete("alice", "m-1", "by bob"), EventSub);
        assert_eq!(details(&actions), ["second", "by bob"]);
    }

    #[test]
    fn hiding_automod_terms_masks_only_term_edits() {
        let logged = |action_type, hide_mod_actions, hide_automod_terms| {
            let action = ModAction::new(action_type, "bob", "host", "added \"foo\"", 0);
            let hide = is_hidden_by(action_type, hide_mod_actions, hide_automod_terms);
            let action = sanitize_mod_action(action, hide);
            assert_eq!(action.masked, !action.details.contains("foo"));
            action.masked
        };
        assert!(logged(ModActionType::AutomodTerms, false, true));
        assert!(logged(ModActionType::AutomodTerms, true, false));
        assert!(!logged(ModActionType::AutomodTerms, false, false));
        assert!(!logged(ModActionType::Timeout, false, true));
        assert!(logged(ModActionType::Timeout, true, false));
    }

    #[test]
    fn masked_and_later_reports_are_told_apart() {
        let mut actions = Vec::new();
        let mut masked = timeout("hidden", 0);
        masked.username = "Hidden user".to_string();
        masked.masked = true;
        record_mod_action(&mut actions, masked.clone(), Irc);
        record_mod_action(&mut actions, masked, EventSub);
        assert_eq!(actions.len(), 1);
        record_mod_action(&mut actions, timeout("later", 20_000), EventSub);
        assert_eq!(actions.len(), 2);
    }
}
