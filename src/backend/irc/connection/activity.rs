//! Account-mention matching, the global mentions feed and per-channel tab activity.

use super::*;
use crate::backend::observers::{ChannelEvent, get_observer_registry};
use echo_core::channel_identity::MENTIONS_CHANNEL;
use echo_core::filtered_rows::RemovedRows;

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

pub(crate) const MAX_ACTIVITY_MENTIONS: usize = 500;

/// The retained mentions of every channel, oldest first. Activity lists them
/// and a Mentions split shows them as chat rows, so each change to them is
/// followed by [`notify_mentions_changed`], or by the new row itself.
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
    push_mention(channel_key, msg);
}

/// Take a mention that just arrived in `channel` into Activity, unread, and
/// into an open Mentions split, whose tab is marked for it.
pub(super) fn push_mention(channel: String, mut message: ChatMessage) {
    let evicted = {
        let mut mentions = GLOBAL_MENTIONS.write();
        let evicted = (mentions.len() >= MAX_ACTIVITY_MENTIONS)
            .then(|| mentions.pop_front())
            .flatten();
        message.flags.is_alternate_row = mentions
            .back()
            .is_some_and(|(_, newest)| !newest.flags.is_alternate_row);
        mentions.push_back((channel.clone(), message.clone()));
        evicted
    };
    if let Some((evicted_channel, evicted_message)) = evicted {
        remove_global_mention_unread(&evicted_channel, evicted_message.id.as_ref());
    }
    mark_global_mention_unread(&channel, message.id.as_ref());
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
    if !crate::backend::streamer_mode::should_hide_mention_content() {
        mark_channel_tab_activity(
            MENTIONS_CHANNEL,
            TAB_ACTIVITY_MESSAGE | TAB_ACTIVITY_MENTION,
            &message,
        );
        get_observer_registry().notify(MENTIONS_CHANNEL, ChannelEvent::NewMessage(message));
    }
}

/// The retained mentions, or which of them may be shown, changed other than by
/// a new one: an open Mentions split takes them again.
pub(crate) fn notify_mentions_changed() {
    get_observer_registry().notify(MENTIONS_CHANNEL, ChannelEvent::MessagesRetokenized);
}

/// Whether a split shows the mentions as chat rows. Activity lists plain text,
/// so only then do restored ones need their emotes.
pub(super) fn mentions_split_open() -> bool {
    get_observer_registry().has_live_observers(MENTIONS_CHANNEL)
}

/// The newest `limit` rows of a Mentions split, oldest first. Streamer mode
/// hides them all when it hides mentions.
pub(super) fn mention_rows(limit: usize) -> Vec<ChatMessage> {
    if crate::backend::streamer_mode::should_hide_mention_content() {
        return Vec::new();
    }
    let mentions = GLOBAL_MENTIONS.read();
    mentions
        .iter()
        .skip(mentions.len().saturating_sub(limit))
        .map(|(_, message)| message.clone())
        .collect()
}

/// Stripe the rows alternately from the newest, which keeps its background.
fn restripe(mentions: &mut VecDeque<(String, ChatMessage)>) {
    let mut alternate = mentions
        .back()
        .is_some_and(|(_, newest)| newest.flags.is_alternate_row);
    for (_, message) in mentions.iter_mut().rev() {
        message.flags.is_alternate_row = alternate;
        alternate = !alternate;
    }
}

/// Mark the retained mentions in `channel` that a moderator `removed`, like the
/// rows of the channel itself. They keep their text; each split decides how to
/// present them.
pub(super) fn mark_mentions_removed(channel: &str, removed: &RemovedRows) {
    let mut changed = false;
    for (mention_channel, message) in GLOBAL_MENTIONS.write().iter_mut() {
        if mention_channel == channel && !message.flags.is_deleted && removed.includes(message) {
            message.flags.is_deleted = true;
            changed = true;
        }
    }
    if !changed {
        return;
    }
    crate::backend::activity_persistence::mark_dirty();
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
    notify_mentions_changed();
}

/// What the user dismissed from Activity, which message history would
/// otherwise bring back. Saved with the account's Activity. It never says how
/// far Activity reaches: a mention missed while disconnected, or while a
/// channel's history could not be loaded, still joins on a later run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DismissedMentions {
    /// When Activity was last cleared (ms). Mentions up to then stay gone.
    pub(crate) cleared_at_ms: i64,
    /// `(channel, message id)` of entries removed one by one, oldest first.
    pub(crate) removed: Vec<(String, String)>,
}

/// Mentions found in message history on their way into Activity.
struct HistoryMentions {
    /// [`DismissedMentions::cleared_at_ms`]. `None` until the account's saved
    /// Activity is restored.
    cleared_at_ms: Option<i64>,
    /// Mentions waiting for that, newest last, with the account they are for.
    waiting: VecDeque<(String, String, ChatMessage)>,
    /// [`DismissedMentions::removed`].
    removed: LruCache<(String, String), ()>,
}

static HISTORY_MENTIONS: LazyLock<Mutex<HistoryMentions>> = LazyLock::new(|| {
    Mutex::new(HistoryMentions {
        cleared_at_ms: None,
        waiting: VecDeque::new(),
        removed: LruCache::new(
            NonZeroUsize::new(MAX_ACTIVITY_MENTIONS).expect("a non-zero capacity"),
        ),
    })
});

/// Take in the mentions of `account` among history rows that reached the
/// channel's buffer. They are added as read, without a sound or a notification.
pub(super) fn record_history_mentions_visibility_commit_held(
    commit: &crate::backend::blocked_users::VisibilityCommit,
    account: &str,
    channel: &str,
    rows: Vec<ChatMessage>,
) {
    if rows.is_empty() {
        return;
    }
    let channel = channel.trim().trim_start_matches('#').to_lowercase();
    {
        let mut history = HISTORY_MENTIONS.lock();
        history.waiting.extend(
            rows.into_iter()
                .map(|row| (account.to_string(), channel.clone(), row)),
        );
        let excess = history.waiting.len().saturating_sub(MAX_ACTIVITY_MENTIONS);
        history.waiting.drain(..excess);
    }
    admit_history_mentions_visibility_commit_held(commit);
}

/// The account's saved Activity is in place: mentions from history may join it,
/// except those `dismissed` in an earlier run.
pub(crate) fn accept_history_mentions_visibility_commit_held(
    commit: &crate::backend::blocked_users::VisibilityCommit,
    dismissed: DismissedMentions,
) {
    {
        let mut history = HISTORY_MENTIONS.lock();
        history.cleared_at_ms = Some(dismissed.cleared_at_ms);
        // Entries removed while the saved Activity was loading are the newest.
        let removed_since: Vec<_> = history
            .removed
            .iter()
            .rev()
            .map(|(key, ())| key.clone())
            .collect();
        for key in dismissed.removed.into_iter().chain(removed_since) {
            history.removed.put(key, ());
        }
    }
    admit_history_mentions_visibility_commit_held(commit);
}

/// What to save with the account's Activity.
pub(crate) fn dismissed_mentions_visibility_commit_held(
    _commit: &crate::backend::blocked_users::VisibilityCommit,
) -> DismissedMentions {
    let history = HISTORY_MENTIONS.lock();
    DismissedMentions {
        cleared_at_ms: history.cleared_at_ms.unwrap_or_default(),
        removed: history
            .removed
            .iter()
            .rev()
            .map(|(key, ())| key.clone())
            .collect(),
    }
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
        let Some(cleared_at_ms) = history.cleared_at_ms else {
            return;
        };
        let waiting = std::mem::take(&mut history.waiting);
        waiting
            .into_iter()
            .filter(|(account, channel, row)| {
                *account == username
                    && row.timestamp > cleared_at_ms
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
    notify_mentions_changed();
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
    restripe(mentions);
    (true, evicted)
}

/// The user is clearing Activity: nothing sent before now comes back, nor
/// anything it holds that Twitch's clock puts later than this one's.
pub(crate) fn forget_history_mentions() {
    let newest_held = GLOBAL_MENTIONS
        .read()
        .iter()
        .map(|(_, row)| row.timestamp)
        .max()
        .unwrap_or_default();
    let mut history = HISTORY_MENTIONS.lock();
    history.waiting.clear();
    if history.cleared_at_ms.is_some() {
        history.cleared_at_ms = Some(Utc::now().timestamp_millis().max(newest_held));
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
    {
        let mut history = HISTORY_MENTIONS.lock();
        history.cleared_at_ms = None;
        history.removed.clear();
    }
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
    notify_mentions_changed();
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
    restripe(&mut mentions);
}

/// Tab-activity flag: a new message arrived in the channel.
pub const TAB_ACTIVITY_MESSAGE: u8 = 0b01;
/// Tab-activity flag: a mention/highlight arrived in the channel.
pub const TAB_ACTIVITY_MENTION: u8 = 0b10;

/// What arrived in a channel since tabs last took it in.
#[derive(Default)]
pub struct ChannelTabActivity {
    /// `TAB_ACTIVITY_*` flags of every message together.
    pub flags: u8,
    /// The messages, each with its own flags, for tabs that show the channel
    /// only through split filters. Empty while no split filter is saved.
    pub messages: Vec<(u8, ChatMessage)>,
}

/// Messages kept per channel between two drains, which are a fraction of a
/// second apart.
const MAX_TAB_ACTIVITY_MESSAGES: usize = 256;

pub(super) static CHANNEL_TAB_ACTIVITY: LazyLock<Mutex<FxHashMap<String, ChannelTabActivity>>> =
    LazyLock::new(|| Mutex::new(FxHashMap::default()));

/// Record a message a channel received (`flags` tells whether it is also a
/// mention) for tab coloring.
pub(super) fn mark_channel_tab_activity(channel: &str, flags: u8, message: &ChatMessage) {
    let keep_message = crate::backend::split_filters::any_saved();
    let mut map = CHANNEL_TAB_ACTIVITY.lock();
    let activity = map.entry(channel.to_string()).or_default();
    activity.flags |= flags;
    if keep_message && activity.messages.len() < MAX_TAB_ACTIVITY_MESSAGES {
        activity.messages.push((flags, message.clone()));
    }
}

/// Take and clear all pending per-channel tab activity.
pub fn drain_channel_tab_activity() -> Vec<(String, ChannelTabActivity)> {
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

    /// Held by the tests that dismiss mentions, which one list records.
    static DISMISSING: Mutex<()> = Mutex::new(());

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
    fn a_mentions_split_follows_every_change_to_the_mentions() {
        use crate::backend::observers::ChannelObserver;

        let _dismissing = DISMISSING.lock();
        const CHANNEL: &str = "mentions_split_test";
        struct Split(Mutex<Vec<ChannelEvent>>);
        impl ChannelObserver for Split {
            fn on_event(&self, _channel: &str, event: ChannelEvent) {
                self.0.lock().push(event);
            }
        }
        // Streamer mode hides mentions until its first scan, which never runs here.
        crate::backend::lock_utils::MutexExt::lock_or_recover(
            &*crate::backend::settings::SETTINGS,
        )
        .streamer_mode
        .get_or_insert_default()
        .hide_mention_content = false;
        let split = Arc::new(Split(Mutex::new(Vec::new())));
        get_observer_registry().subscribe(MENTIONS_CHANNEL, split.clone());
        // Other tests may change the mentions of their own channels meanwhile.
        let told_to_refresh = || {
            let events = std::mem::take(&mut *split.0.lock());
            events
                .iter()
                .any(|event| matches!(event, ChannelEvent::MessagesRetokenized))
        };
        let shown = || {
            super::super::visible_channel_messages(MENTIONS_CHANNEL)
                .into_iter()
                .filter(|row| row.channel.as_ref() == CHANNEL)
                .collect::<Vec<_>>()
        };
        let mention = |id: &str, sender: &str, timestamp: i64| ChatMessage {
            channel: CHANNEL.into(),
            sender: sender.into(),
            ..row(id, timestamp)
        };

        push_mention(CHANNEL.to_string(), mention("first", "luna", 1));
        push_mention(CHANNEL.to_string(), mention("second", "alice", 2));
        let arrived: Vec<_> = split
            .0
            .lock()
            .iter()
            .filter_map(|event| match event {
                ChannelEvent::NewMessage(row) if row.channel.as_ref() == CHANNEL => {
                    Some(row.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(arrived.len(), 2);
        let tab_flags = CHANNEL_TAB_ACTIVITY
            .lock()
            .get(MENTIONS_CHANNEL)
            .map(|activity| activity.flags);
        assert_eq!(tab_flags, Some(TAB_ACTIVITY_MESSAGE | TAB_ACTIVITY_MENTION));
        let rows = shown();
        assert_eq!(rows.len(), 2);
        for (arrived, kept) in arrived.iter().zip(&rows) {
            assert_eq!(arrived.id, kept.id);
            assert_eq!(arrived.flags, kept.flags, "both carry the same stripe");
        }

        told_to_refresh();
        mark_mentions_removed("another_channel", &RemovedRows::All);
        assert!(shown().iter().all(|row| !row.flags.is_deleted));
        mark_mentions_removed(CHANNEL, &RemovedRows::Sender("Alice".into()));
        assert!(told_to_refresh());
        let removed: Vec<_> = shown()
            .into_iter()
            .map(|row| (row.id.to_string(), row.flags.is_deleted))
            .collect();
        assert_eq!(
            removed,
            [("first".to_string(), false), ("second".to_string(), true)]
        );

        assert!(crate::backend::remove_global_mention(CHANNEL, "first"));
        assert!(told_to_refresh());
        assert_eq!(shown().len(), 1);
        assert!(crate::backend::remove_global_mention(CHANNEL, "second"));
        assert!(shown().is_empty());
        HISTORY_MENTIONS.lock().removed.clear();
    }

    #[test]
    fn cleared_and_removed_mentions_do_not_come_back_from_history() {
        let _dismissing = DISMISSING.lock();
        const CHANNEL: &str = "history_mentions_test";
        let commit = crate::backend::blocked_users::visibility_commit_guard();
        let account = get_username_lowercase();
        let record = |rows: Vec<ChatMessage>| {
            record_history_mentions_visibility_commit_held(&commit, &account, CHANNEL, rows);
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
        // Before it was saved the user cleared it at 200 and removed an entry.
        record(vec![
            row("old", 100),
            row("dismissed", 250),
            row("missed", 300),
        ]);
        assert!(held().is_empty());
        let removed = |id: &str| global_mention_key(CHANNEL, id);
        accept_history_mentions_visibility_commit_held(
            &commit,
            DismissedMentions {
                cleared_at_ms: 200,
                removed: vec![removed("dismissed")],
            },
        );
        assert_eq!(held(), ["missed"]);
        assert!(
            !GLOBAL_UNREAD_MENTIONS
                .read()
                .contains(&global_mention_key(CHANNEL, "missed")),
            "history adds read entries"
        );
        record(vec![row("missed", 300), row("removed", 310)]);
        assert_eq!(held(), ["missed", "removed"]);

        // Decided for an account that is no longer the signed-in one.
        record_history_mentions_visibility_commit_held(
            &commit,
            "history_mentions_other_account",
            CHANNEL,
            vec![row("not-yours", 320)],
        );
        assert_eq!(held(), ["missed", "removed"]);

        // Removed by the user, then the channel is closed and opened again.
        forget_history_mention(CHANNEL, "removed");
        forget_rows();
        record(vec![row("missed", 300), row("removed", 310)]);
        assert_eq!(held(), ["missed"]);

        // Saving says what was dismissed, not that Activity is complete: a
        // mention from before the save that was never seen still joins.
        let dismissed = dismissed_mentions_visibility_commit_held(&commit);
        assert_eq!(
            dismissed,
            DismissedMentions {
                cleared_at_ms: 200,
                removed: vec![removed("dismissed"), removed("removed")],
            }
        );
        HISTORY_MENTIONS.lock().cleared_at_ms = None;
        HISTORY_MENTIONS.lock().removed.clear();
        accept_history_mentions_visibility_commit_held(&commit, dismissed);
        record(vec![
            row("while-disconnected", 260),
            row("dismissed", 250),
            row("removed", 310),
        ]);
        assert_eq!(held(), ["while-disconnected", "missed"]);

        forget_rows();
        forget_history_mentions();
        record(vec![row("missed", 300)]);
        assert!(held().is_empty(), "a cleared Activity stays clear");
        record(vec![row("later", Utc::now().timestamp_millis() + 1_000)]);
        assert_eq!(held(), ["later"]);

        // Another account signs in; rows wait again and a closed channel's go.
        HISTORY_MENTIONS.lock().cleared_at_ms = None;
        record(vec![row("waiting", i64::MAX)]);
        drop_waiting_history_mentions(CHANNEL);
        accept_history_mentions_visibility_commit_held(&commit, DismissedMentions::default());
        assert_eq!(held(), ["later"]);
        forget_rows();
        HISTORY_MENTIONS.lock().cleared_at_ms = None;
        HISTORY_MENTIONS.lock().removed.clear();
        drop(commit);
    }
}
