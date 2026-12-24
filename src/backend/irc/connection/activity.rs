//! Account-mention matching, the global mentions feed and per-channel tab activity.

use super::*;

pub(super) struct AccountMentionMatcher {
    pub(super) login: String,
    pub(super) display_name: String,
    pub(super) pattern: Option<regex::Regex>,
    /// When the display name was last read from settings; this runs for every
    /// message, so the settings lock is taken at most once per interval.
    pub(super) checked_at: std::time::Instant,
}

pub(super) const ACCOUNT_MENTION_NAME_RECHECK: std::time::Duration =
    std::time::Duration::from_secs(30);

impl AccountMentionMatcher {
    pub(super) fn new(login: &str, display_name: &str) -> Self {
        let mut names = regex::escape(login);
        if !display_name.is_empty() && !display_name.eq_ignore_ascii_case(login) {
            names.push('|');
            names.push_str(&regex::escape(display_name));
        }
        let pattern = (!login.is_empty())
            .then(|| {
                regex::RegexBuilder::new(&format!(r"\b(?:{names})\b"))
                    .case_insensitive(true)
                    .unicode(true)
                    .build()
                    .ok()
            })
            .flatten();
        Self {
            login: login.to_string(),
            display_name: display_name.to_string(),
            pattern,
            checked_at: std::time::Instant::now(),
        }
    }

    pub(super) fn is_match(&self, text: &str) -> bool {
        self.pattern
            .as_ref()
            .is_some_and(|pattern| pattern.is_match(text))
    }
}

pub(super) static ACCOUNT_MENTION_MATCHER: LazyLock<RwLock<Option<AccountMentionMatcher>>> =
    LazyLock::new(|| RwLock::new(None));

pub(crate) fn contains_account_mention(text: &str, login: &str) -> bool {
    use crate::backend::lock_utils::MutexExt;

    if login.is_empty() {
        return false;
    }
    {
        let cache = ACCOUNT_MENTION_MATCHER.read();
        if let Some(matcher) = cache.as_ref()
            && matcher.login == login
            && matcher.checked_at.elapsed() < ACCOUNT_MENTION_NAME_RECHECK
        {
            return matcher.is_match(text);
        }
    }
    let display_name = crate::backend::settings::SETTINGS
        .lock_or_recover()
        .accounts
        .iter()
        .find(|account| account.is_active && account.username.eq_ignore_ascii_case(login))
        .and_then(|account| account.display_name.as_deref())
        .unwrap_or_default()
        .trim()
        .to_string();
    {
        let mut cache = ACCOUNT_MENTION_MATCHER.write();
        if let Some(matcher) = cache.as_mut()
            && matcher.login == login
            && matcher.display_name == display_name
        {
            matcher.checked_at = std::time::Instant::now();
            return matcher.is_match(text);
        }
    }
    let matcher = AccountMentionMatcher::new(login, &display_name);
    let matched = matcher.is_match(text);
    *ACCOUNT_MENTION_MATCHER.write() = Some(matcher);
    matched
}

pub(super) const MAX_ACTIVITY_MENTIONS: usize = 500;

pub static GLOBAL_MENTIONS: LazyLock<RwLock<VecDeque<(String, ChatMessage)>>> =
    LazyLock::new(|| RwLock::new(VecDeque::with_capacity(MAX_ACTIVITY_MENTIONS)));

/// Unread keys are kept separately from the bounded Activity history so
/// observing a mention can clear attention without deleting its useful row.
pub(super) static GLOBAL_UNREAD_MENTIONS: LazyLock<RwLock<HashSet<(String, String)>>> =
    LazyLock::new(|| RwLock::new(HashSet::with_capacity(MAX_ACTIVITY_MENTIONS)));

pub(super) fn global_mention_key(channel: &str, message_id: &str) -> (String, String) {
    (
        channel.trim_start_matches('#').to_lowercase(),
        message_id.to_string(),
    )
}

pub(crate) fn mark_global_mention_unread(channel: &str, message_id: &str) {
    if message_id.is_empty() {
        return;
    }
    GLOBAL_UNREAD_MENTIONS
        .write()
        .insert(global_mention_key(channel, message_id));
    crate::backend::activity_persistence::mark_dirty();
}

pub(crate) fn remove_global_mention_unread(channel: &str, message_id: &str) -> bool {
    let changed = GLOBAL_UNREAD_MENTIONS
        .write()
        .remove(&global_mention_key(channel, message_id));
    // Removing a retained row also calls this when it was already read.
    crate::backend::activity_persistence::mark_dirty();
    changed
}

pub(crate) fn clear_global_mention_unread() -> bool {
    let mut unread = GLOBAL_UNREAD_MENTIONS.write();
    let changed = !unread.is_empty();
    unread.clear();
    crate::backend::activity_persistence::mark_dirty();
    changed
}

pub(crate) fn unread_global_mention_count() -> usize {
    GLOBAL_UNREAD_MENTIONS.read().len()
}

/// Record a message (such as a forwarded channel-point redemption) into Activity Mentions.
pub fn record_activity_mention(channel: &str, msg: ChatMessage) {
    let channel_key = channel.trim().trim_start_matches('#').to_lowercase();
    if channel_key.is_empty() {
        return;
    }
    let msg_id = msg.id.clone();
    let evicted = {
        let mut mentions = GLOBAL_MENTIONS.write();
        let evicted = (mentions.len() >= MAX_ACTIVITY_MENTIONS)
            .then(|| mentions.pop_front())
            .flatten();
        mentions.push_back((channel_key.clone(), msg));
        evicted
    };
    if let Some((evicted_channel, evicted_message)) = evicted {
        remove_global_mention_unread(&evicted_channel, evicted_message.id.as_ref());
    }
    mark_global_mention_unread(&channel_key, msg_id.as_ref());
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
}

/// Decides which mentions found in message history join Activity: only those it
/// cannot have held yet, so one the user cleared or removed stays gone.
struct HistoryMentions {
    /// Activity already took in every mention up to this time (ms): when it was
    /// last saved before this run, or cleared since. `None` until the account's
    /// saved Activity is restored.
    complete_until: Option<i64>,
    /// Mentions waiting for that, newest last, with the account they are for.
    waiting: VecDeque<(String, String, ChatMessage)>,
    /// Entries the user removed since, which reopening their channel would
    /// find again.
    removed: LruCache<(String, String), ()>,
}

static HISTORY_MENTIONS: LazyLock<Mutex<HistoryMentions>> = LazyLock::new(|| {
    Mutex::new(HistoryMentions {
        complete_until: None,
        waiting: VecDeque::new(),
        removed: LruCache::new(
            NonZeroUsize::new(MAX_ACTIVITY_MENTIONS).expect("a non-zero capacity"),
        ),
    })
});

/// Take in the mentions among history rows that just reached the channel's
/// buffer. They are added as read, without a sound or a notification.
pub(super) fn record_history_mentions_visibility_commit_held(
    commit: &crate::backend::blocked_users::VisibilityCommit,
    channel: &str,
    rows: Vec<ChatMessage>,
) {
    if rows.is_empty() {
        return;
    }
    let username = get_username_lowercase();
    let channel = channel.trim().trim_start_matches('#').to_lowercase();
    {
        let mut history = HISTORY_MENTIONS.lock();
        history.waiting.extend(
            rows.into_iter()
                .map(|row| (username.clone(), channel.clone(), row)),
        );
        let excess = history.waiting.len().saturating_sub(MAX_ACTIVITY_MENTIONS);
        history.waiting.drain(..excess);
    }
    admit_history_mentions_visibility_commit_held(commit);
}

/// The account's saved Activity, last saved at `saved_at_ms`, is in place:
/// newer mentions from history may join it. Without a saved Activity all may.
pub(crate) fn accept_history_mentions_visibility_commit_held(
    commit: &crate::backend::blocked_users::VisibilityCommit,
    saved_at_ms: Option<i64>,
) {
    HISTORY_MENTIONS.lock().complete_until = Some(saved_at_ms.unwrap_or(i64::MIN));
    admit_history_mentions_visibility_commit_held(commit);
}

/// Move the waiting mentions into Activity once it is restored and the block
/// list is known.
pub(crate) fn admit_history_mentions_visibility_commit_held(
    _commit: &crate::backend::blocked_users::VisibilityCommit,
) {
    if crate::backend::blocked_users::initial_visibility_pending() {
        return;
    }
    let username = get_username_lowercase();
    let rows: Vec<(String, ChatMessage)> = {
        let mut history = HISTORY_MENTIONS.lock();
        let Some(complete_until) = history.complete_until else {
            return;
        };
        let waiting = std::mem::take(&mut history.waiting);
        waiting
            .into_iter()
            .filter(|(account, channel, row)| {
                *account == username
                    && row.timestamp > complete_until
                    && !history
                        .removed
                        .contains(&global_mention_key(channel, row.id.as_ref()))
            })
            .map(|(_, channel, row)| (channel, row))
            .collect()
    };
    let rows: Vec<_> = rows
        .into_iter()
        .filter_map(|(channel, row)| {
            crate::backend::history::apply_blocked_visibility(vec![row], &channel)
                .pop()
                .map(|row| (channel, row))
        })
        .collect();
    let (added, evicted) = merge_history_mentions(&mut GLOBAL_MENTIONS.write(), rows);
    if !added {
        return;
    }
    {
        let mut unread = GLOBAL_UNREAD_MENTIONS.write();
        for key in &evicted {
            unread.remove(key);
        }
    }
    crate::backend::activity_persistence::mark_dirty();
    bump_chat_version();
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
}

/// Insert `rows` by time, without those `mentions` already holds, and keep the
/// newest [`MAX_ACTIVITY_MENTIONS`]. Returns whether any row was new and the
/// keys of the entries that no longer fit.
fn merge_history_mentions(
    mentions: &mut VecDeque<(String, ChatMessage)>,
    rows: Vec<(String, ChatMessage)>,
) -> (bool, Vec<(String, String)>) {
    if rows.is_empty() {
        return (false, Vec::new());
    }
    let mut held: HashSet<(String, String)> = mentions
        .iter()
        .map(|(channel, row)| global_mention_key(channel, row.id.as_ref()))
        .collect();
    let before = mentions.len();
    mentions.extend(
        rows.into_iter()
            .filter(|(channel, row)| held.insert(global_mention_key(channel, row.id.as_ref()))),
    );
    if mentions.len() == before {
        return (false, Vec::new());
    }
    mentions
        .make_contiguous()
        .sort_by_key(|(_, row)| row.timestamp);
    let excess = mentions.len().saturating_sub(MAX_ACTIVITY_MENTIONS);
    let evicted = mentions
        .drain(..excess)
        .map(|(channel, row)| global_mention_key(&channel, row.id.as_ref()))
        .collect();
    (true, evicted)
}

/// The user cleared Activity: nothing sent before now comes back.
pub(crate) fn forget_history_mentions() {
    let mut history = HISTORY_MENTIONS.lock();
    history.waiting.clear();
    if history.complete_until.is_some() {
        history.complete_until = Some(Utc::now().timestamp_millis());
    }
}

/// The user removed one entry; history does not bring it back.
pub(crate) fn forget_history_mention(channel: &str, message_id: &str) {
    HISTORY_MENTIONS
        .lock()
        .removed
        .put(global_mention_key(channel, message_id), ());
}

/// A closed channel takes its waiting mentions along.
pub(super) fn drop_waiting_history_mentions(channel: &str) {
    HISTORY_MENTIONS
        .lock()
        .waiting
        .retain(|(_, waiting_channel, _)| waiting_channel != channel);
}

/// Mark only mention rows the canvas has proved are inside a visible viewport.
pub(crate) fn mark_visible_global_mentions_read(visible: &HashSet<(String, String)>) -> bool {
    if visible.is_empty() {
        return false;
    }
    let mut unread = GLOBAL_UNREAD_MENTIONS.write();
    let before = unread.len();
    unread.retain(|key| !visible.contains(key));
    let changed = before != unread.len();
    if changed {
        crate::backend::activity_persistence::mark_dirty();
    }
    changed
}

/// Mark every unread mention for the given visible, live-following channels as
/// read so visiting a channel clears its stale/caught-up notifications just
/// like standard chat clients.
pub(crate) fn mark_channel_global_mentions_read(channels: &HashSet<String>) -> bool {
    if channels.is_empty() {
        return false;
    }
    let mut unread = GLOBAL_UNREAD_MENTIONS.write();
    let before = unread.len();
    unread.retain(|(channel, _)| !channels.contains(channel));
    let changed = before != unread.len();
    if changed {
        crate::backend::activity_persistence::mark_dirty();
    }
    changed
}

/// Snapshot of currently unread `(normalized_channel, message_id)` keys so the
/// Activity UI can distinguish unread items from already-read history.
pub(crate) fn unread_global_mention_keys_snapshot() -> HashSet<(String, String)> {
    GLOBAL_UNREAD_MENTIONS.read().clone()
}

/// Drop unread keys whose retained Activity row was filtered or evicted.
pub(crate) fn reconcile_global_mention_unread() {
    let retained: HashSet<_> = GLOBAL_MENTIONS
        .read()
        .iter()
        .map(|(channel, message)| global_mention_key(channel, message.id.as_ref()))
        .collect();
    GLOBAL_UNREAD_MENTIONS
        .write()
        .retain(|key| retained.contains(key));
    crate::backend::activity_persistence::mark_dirty();
}

pub(crate) fn activity_mentions_snapshot_visibility_commit_held(
    _commit: &crate::backend::blocked_users::VisibilityCommit,
) -> Vec<(String, ChatMessage, bool)> {
    let mentions = GLOBAL_MENTIONS.read();
    let unread = GLOBAL_UNREAD_MENTIONS.read();
    mentions
        .iter()
        .skip(mentions.len().saturating_sub(MAX_ACTIVITY_MENTIONS))
        .map(|(channel, message)| {
            let is_unread = unread.contains(&global_mention_key(channel, message.id.as_ref()));
            (channel.clone(), message.clone(), is_unread)
        })
        .collect()
}

pub(crate) fn clear_activity_mentions_visibility_commit_held(
    _commit: &crate::backend::blocked_users::VisibilityCommit,
) {
    GLOBAL_MENTIONS.write().clear();
    GLOBAL_UNREAD_MENTIONS.write().clear();
    // Mentions still waiting are kept: they name their account, and the same
    // one may be authenticating again.
    HISTORY_MENTIONS.lock().complete_until = None;
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
}

pub(crate) fn restore_activity_mentions_visibility_commit_held(
    _commit: &crate::backend::blocked_users::VisibilityCommit,
    rows: Vec<(String, ChatMessage, bool)>,
) {
    let mut mentions = GLOBAL_MENTIONS.write();
    let mut unread_keys = GLOBAL_UNREAD_MENTIONS.write();
    let resident = mentions.iter().map(|(channel, message)| {
        let unread = unread_keys.contains(&global_mention_key(channel, message.id.as_ref()));
        (channel.clone(), message.clone(), unread)
    });
    let mut merged = HashMap::new();
    for (channel, message, unread) in rows.into_iter().chain(resident) {
        if message.id.is_empty()
            || crate::backend::blocked_users::is_blocked(
                message.user_id.as_deref(),
                message.sender.as_ref(),
            )
        {
            continue;
        }
        let key = global_mention_key(&channel, message.id.as_ref());
        merged.insert(key, (channel, message, unread));
    }
    let mut rows: Vec<_> = merged.into_values().collect();
    rows.sort_by(|a, b| {
        a.1.timestamp
            .cmp(&b.1.timestamp)
            .then_with(|| a.0.cmp(&b.0))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    let discard = rows.len().saturating_sub(MAX_ACTIVITY_MENTIONS);
    mentions.clear();
    unread_keys.clear();
    for (channel, mut message, unread) in rows.into_iter().skip(discard) {
        if message.reply.as_ref().is_some_and(|reply| {
            crate::backend::blocked_users::is_blocked(None, reply.parent_user_login.as_ref())
        }) {
            message.reply = None;
        }
        if unread {
            unread_keys.insert(global_mention_key(&channel, message.id.as_ref()));
        }
        mentions.push_back((channel, message));
    }
}

/// Tab-activity flag: a new message arrived in the channel.
pub const TAB_ACTIVITY_MESSAGE: u8 = 0b01;
/// Tab-activity flag: a mention/highlight arrived in the channel.
pub const TAB_ACTIVITY_MENTION: u8 = 0b10;

pub(super) static CHANNEL_TAB_ACTIVITY: LazyLock<Mutex<FxHashMap<String, u8>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

/// Record that a channel saw activity (message and/or mention) for tab coloring.
pub fn mark_channel_tab_activity(channel: &str, flags: u8) {
    if flags == 0 {
        return;
    }
    let mut map = CHANNEL_TAB_ACTIVITY.lock();
    *map.entry(channel.to_string()).or_insert(0) |= flags;
}

/// Take and clear all pending per-channel tab-activity flags.
pub fn drain_channel_tab_activity() -> Vec<(String, u8)> {
    let mut map = CHANNEL_TAB_ACTIVITY.lock();
    if map.is_empty() {
        return Vec::new();
    }
    std::mem::take(&mut *map).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn row(id: &str, timestamp: i64) -> ChatMessage {
        ChatMessage {
            id: id.into(),
            sender: "luna".into(),
            timestamp,
            ..Default::default()
        }
    }

    #[test]
    fn history_mentions_are_inserted_by_time_once() {
        let mut mentions = VecDeque::from([
            ("a".to_string(), row("live-1", 10)),
            ("a".to_string(), row("live-2", 30)),
        ]);
        let rows = || {
            vec![
                ("b".to_string(), row("missed", 20)),
                ("A".to_string(), row("live-1", 10)),
            ]
        };
        let (added, evicted) = merge_history_mentions(&mut mentions, rows());
        assert!(added && evicted.is_empty());
        let ids = |mentions: &VecDeque<(String, ChatMessage)>| {
            mentions
                .iter()
                .map(|(_, row)| row.id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&mentions), ["live-1", "missed", "live-2"]);
        assert!(!merge_history_mentions(&mut mentions, rows()).0);
        assert_eq!(mentions.len(), 3);

        let many = (0..MAX_ACTIVITY_MENTIONS as i64)
            .map(|index| ("c".to_string(), row(&format!("new-{index}"), 100 + index)))
            .collect();
        let (_, evicted) = merge_history_mentions(&mut mentions, many);
        assert_eq!(mentions.len(), MAX_ACTIVITY_MENTIONS);
        assert_eq!(mentions[0].1.id.as_ref(), "new-0");
        assert_eq!(evicted.len(), 3);
        assert!(evicted.contains(&("b".to_string(), "missed".to_string())));
    }

    #[test]
    fn cleared_and_removed_mentions_do_not_come_back_from_history() {
        const CHANNEL: &str = "history_mentions_test";
        let commit = crate::backend::blocked_users::visibility_commit_guard();
        let record = |rows: Vec<ChatMessage>| {
            record_history_mentions_visibility_commit_held(&commit, CHANNEL, rows);
        };
        let held = || {
            GLOBAL_MENTIONS
                .read()
                .iter()
                .filter(|(channel, _)| channel == CHANNEL)
                .map(|(_, row)| row.id.to_string())
                .collect::<Vec<_>>()
        };
        let forget_rows = || {
            GLOBAL_MENTIONS
                .write()
                .retain(|(channel, _)| channel != CHANNEL);
        };

        // The saved Activity is not restored yet, so the rows wait for it.
        record(vec![row("old", 100), row("missed", 300)]);
        assert!(held().is_empty());
        accept_history_mentions_visibility_commit_held(&commit, Some(200));
        assert_eq!(held(), ["missed"]);
        assert!(
            !GLOBAL_UNREAD_MENTIONS
                .read()
                .contains(&global_mention_key(CHANNEL, "missed")),
            "history adds read entries"
        );
        record(vec![row("missed", 300), row("removed", 310)]);
        assert_eq!(held(), ["missed", "removed"]);

        // Removed by the user, then the channel is closed and opened again.
        forget_history_mention(CHANNEL, "removed");
        forget_rows();
        record(vec![row("missed", 300), row("removed", 310)]);
        assert_eq!(held(), ["missed"]);

        forget_rows();
        forget_history_mentions();
        record(vec![row("missed", 300)]);
        assert!(held().is_empty(), "a cleared Activity stays clear");
        record(vec![row("later", Utc::now().timestamp_millis() + 1_000)]);
        assert_eq!(held(), ["later"]);

        // Another account signs in; rows wait again and a closed channel's go.
        HISTORY_MENTIONS.lock().complete_until = None;
        record(vec![row("waiting", i64::MAX)]);
        drop_waiting_history_mentions(CHANNEL);
        accept_history_mentions_visibility_commit_held(&commit, None);
        assert_eq!(held(), ["later"]);
        forget_rows();
        HISTORY_MENTIONS.lock().complete_until = None;
        drop(commit);
    }
}
