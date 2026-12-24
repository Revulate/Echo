//! Live BetterTTV channel emotes: one socket, open while a channel is open
//! and BTTV emotes are shown, that joins every open channel and applies the
//! emotes added, renamed and removed there. The 30-minute refresh stays as
//! the fallback for what the socket misses.

use super::*;
use crate::backend::models::SystemMessageType;
use futures_util::{FutureExt, SinkExt, StreamExt};
use std::collections::VecDeque;
use tokio::sync::Notify;
use tokio::time::{Instant as TokioInstant, sleep_until};
use tokio_tungstenite::tungstenite::Message;

const SOCKET_URL: &str = "wss://sockets.betterttv.net/ws";
const RECONNECT_BASE: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(60);
/// A connection that lived this long was healthy; losing it restarts the
/// backoff.
const HEALTHY_CONNECTION_LIFETIME: Duration = Duration::from_secs(60);
const PING_INTERVAL: Duration = Duration::from_secs(60);
const PONG_TIMEOUT: Duration = Duration::from_secs(15);
/// Time between two channels' refreshes after a reconnect.
const REFRESH_STAGGER: Duration = Duration::from_secs(1);
/// Waits before a refresh asks again after a list that is older than the
/// reconnect. BTTV's caches keep a list for 5 minutes, then may answer with it
/// once more while they fetch the next one, and drop it after 15.
const REFRESH_RETRIES: [Duration; 3] = [
    Duration::from_secs(5 * 60),
    Duration::from_secs(30),
    Duration::from_secs(10 * 60),
];
/// A list may lack changes reported up to this long before it was made, as
/// its age is known in whole seconds.
const LIST_AGE_TOLERANCE: Duration = Duration::from_secs(5);
const JOURNAL_MAX_CHANGES: usize = 64;

/// Open channels: login -> Twitch channel id.
static OPEN_CHANNELS: LazyLock<DashMap<String, String>> = LazyLock::new(DashMap::new);
static RUNNING: AtomicBool = AtomicBool::new(false);
/// The channels the socket should have joined may have changed.
static CHANNELS_CHANGED: Notify = Notify::const_new();
/// Replace the socket at once.
static RESTART: Notify = Notify::const_new();
/// Channel ids whose emotes are being refreshed, with when each was joined. A
/// later join takes over from the refresh of an earlier one.
static REFRESHES: LazyLock<DashMap<String, Instant>> = LazyLock::new(DashMap::new);
static JOURNAL: LazyLock<tokio::sync::Mutex<Journal>> = LazyLock::new(Default::default);

/// By login, what the BTTV emotes in a channel's catalog are made of. It is
/// locked while they change, so a catalog load that puts its list in place and
/// then settles it cannot lose a change that arrived meanwhile, nor apply two
/// of them out of order.
#[derive(Default)]
pub(super) struct Journal(HashMap<String, ChannelJournal>);

#[derive(Default)]
struct ChannelJournal {
    /// Age of the list in the catalog. An older one is not used, since it may
    /// lack changes that are no longer in `changes`.
    list_generated_at: Option<Instant>,
    /// Live changes the list may not have, in order.
    changes: VecDeque<JournalEntry>,
}

struct JournalEntry {
    at: Instant,
    change: LiveChange,
}

#[derive(Clone, Debug)]
enum LiveChange {
    Create(Arc<Emote>),
    Rename { id: String, name: String },
    Delete { id: String },
}

struct LiveEvent {
    channel_id: String,
    change: LiveChange,
}

#[derive(Debug, PartialEq, Eq)]
enum AppliedChange {
    Added(Arc<str>),
    Renamed { old: Arc<str>, new: Arc<str> },
    Removed(Arc<str>),
}

impl AppliedChange {
    fn notification(&self) -> String {
        match self {
            Self::Added(name) => format!("Added BTTV emote {name}."),
            Self::Renamed { old, new } => format!("Renamed BTTV emote {old} to {new}."),
            Self::Removed(name) => format!("Removed BTTV emote {name}."),
        }
    }
}

enum ConnectionEnd {
    /// No channel needs the socket, or Echo is closing.
    NotNeeded,
    Restart,
    Lost(String),
}

/// Follow an open channel, identified by its Twitch channel id (from
/// ROOMSTATE).
pub(crate) fn note_channel_joined(channel_login: &str, twitch_channel_id: &str) {
    let twitch_channel_id = twitch_channel_id.trim();
    if twitch_channel_id.is_empty()
        || crate::backend::irc::is_channel_closed(channel_login)
        || crate::backend::reliability::is_safe_mode()
        || crate::bench::network_lanes_suppressed()
    {
        return;
    }
    let previous = OPEN_CHANNELS.insert(
        normalize_channel_key(channel_login),
        twitch_channel_id.to_string(),
    );
    if previous.as_deref() != Some(twitch_channel_id) {
        CHANNELS_CHANGED.notify_one();
    }
    if !RUNNING.swap(true, Ordering::AcqRel) {
        crate::backend::bridge::RUNTIME.spawn(supervise());
    }
}

pub(crate) fn note_channel_closed(channel_login: &str) {
    if OPEN_CHANNELS
        .remove(&normalize_channel_key(channel_login))
        .is_some()
    {
        CHANNELS_CHANGED.notify_one();
    }
}

/// BTTV emotes may have been switched on or off, or Echo is closing.
pub(crate) fn note_need_changed() {
    CHANNELS_CHANGED.notify_one();
}

/// Replace the socket, for new proxy settings or after a system sleep.
pub(crate) fn restart() {
    if RUNNING.load(Ordering::Acquire) {
        RESTART.notify_one();
    }
}

fn wanted_channel_ids() -> HashSet<String> {
    if !emote_provider_enabled(EmoteProvider::BTTV) || crate::backend::is_shutdown_started() {
        return HashSet::new();
    }
    OPEN_CHANNELS
        .iter()
        .map(|entry| entry.value().clone())
        .collect()
}

async fn supervise() {
    // Channels joined before in this session. Joining one again means that
    // changes may have been missed since.
    let mut followed = HashSet::new();
    let mut delay = RECONNECT_BASE;
    while !crate::backend::is_shutdown_started() {
        if wanted_channel_ids().is_empty() {
            CHANNELS_CHANGED.notified().await;
            continue;
        }
        let connected_at = Instant::now();
        match run_connection(&mut followed).await {
            ConnectionEnd::NotNeeded | ConnectionEnd::Restart => delay = RECONNECT_BASE,
            ConnectionEnd::Lost(reason) => {
                if connected_at.elapsed() >= HEALTHY_CONNECTION_LIFETIME {
                    delay = RECONNECT_BASE;
                }
                crate::log_emotes!(
                    info,
                    "BTTV live updates: connection lost ({}), reconnecting in {:?}",
                    reason,
                    delay
                );
                tokio::select! {
                    () = tokio::time::sleep(
                        crate::backend::retry::with_reconnect_jitter(delay)
                    ) => {}
                    () = RESTART.notified() => {}
                }
                delay = (delay * 2).min(RECONNECT_MAX);
            }
        }
    }
}

async fn run_connection(followed: &mut HashSet<String>) -> ConnectionEnd {
    // A restart asked for while there was no socket is already met.
    let _ = RESTART.notified().now_or_never();
    let (socket, _) = match crate::backend::ws::connect_websocket(SOCKET_URL).await {
        Ok(connected) => connected,
        Err(error) => return ConnectionEnd::Lost(error),
    };
    crate::log_emotes!(info, "BTTV live updates: connected");

    let (mut sink, mut stream) = socket.split();
    let mut joined: HashSet<String> = HashSet::new();
    let mut wanted = wanted_channel_ids();
    let mut refreshes: VecDeque<(String, Instant)> = VecDeque::new();
    let mut next_refresh = TokioInstant::now() + REFRESH_STAGGER;
    let mut ping_at = TokioInstant::now() + PING_INTERVAL;
    let mut pong_due = None;
    loop {
        if wanted.is_empty() {
            let _ = sink.send(Message::Close(None)).await;
            return ConnectionEnd::NotNeeded;
        }
        for (join, channel_id) in membership_changes(&joined, &wanted) {
            let command = membership_command(join, &channel_id);
            if let Err(error) = sink.send(Message::Text(command.into())).await {
                return ConnectionEnd::Lost(format!("send failed: {error}"));
            }
            if join && !followed.insert(channel_id.clone()) {
                if refreshes.is_empty() {
                    next_refresh = TokioInstant::now() + REFRESH_STAGGER;
                }
                refreshes.push_back((channel_id, Instant::now()));
            }
        }
        joined.clone_from(&wanted);

        tokio::select! {
            () = CHANNELS_CHANGED.notified() => wanted = wanted_channel_ids(),
            () = RESTART.notified() => return ConnectionEnd::Restart,
            () = sleep_until(next_refresh), if !refreshes.is_empty() => {
                if let Some((channel_id, joined_at)) = refreshes.pop_front() {
                    REFRESHES.insert(channel_id.clone(), joined_at);
                    crate::backend::bridge::RUNTIME.spawn(refresh_channel(channel_id, joined_at));
                }
                next_refresh = TokioInstant::now() + REFRESH_STAGGER;
            }
            () = sleep_until(pong_due.unwrap_or(ping_at)) => {
                if pong_due.is_some() {
                    return ConnectionEnd::Lost("no answer to a ping".to_string());
                }
                if let Err(error) = sink.send(Message::Ping(Vec::new().into())).await {
                    return ConnectionEnd::Lost(format!("ping failed: {error}"));
                }
                pong_due = Some(TokioInstant::now() + PONG_TIMEOUT);
            }
            message = stream.next() => {
                let message = match message {
                    Some(Ok(message)) => message,
                    Some(Err(error)) => return ConnectionEnd::Lost(error.to_string()),
                    None => return ConnectionEnd::Lost("stream ended".to_string()),
                };
                ping_at = TokioInstant::now() + PING_INTERVAL;
                pong_due = None;
                match message {
                    Message::Text(text) => {
                        if let Some(event) = parse_live_event(&text) {
                            handle_live_event(event).await;
                        }
                    }
                    // Sends the pong that reading the ping queued.
                    Message::Ping(_) => {
                        if let Err(error) = sink.flush().await {
                            return ConnectionEnd::Lost(format!("pong failed: {error}"));
                        }
                    }
                    Message::Close(_) => {
                        return ConnectionEnd::Lost("closed by the server".to_string());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// What to send so that the socket follows `wanted` instead of `joined`:
/// channel ids to join (`true`) and to leave (`false`).
fn membership_changes(joined: &HashSet<String>, wanted: &HashSet<String>) -> Vec<(bool, String)> {
    joined
        .difference(wanted)
        .map(|id| (false, id.clone()))
        .chain(wanted.difference(joined).map(|id| (true, id.clone())))
        .collect()
}

fn membership_command(join: bool, channel_id: &str) -> String {
    serde_json::json!({
        "name": if join { "join_channel" } else { "part_channel" },
        "data": { "name": format!("twitch:{channel_id}") },
    })
    .to_string()
}

fn parse_live_event(text: &str) -> Option<LiveEvent> {
    #[derive(Deserialize)]
    struct Envelope {
        name: String,
        #[serde(default)]
        data: serde_json::Value,
    }

    let Envelope { name, data } = serde_json::from_str(text).ok()?;
    let is_id = |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
    let text_at = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
    };
    let channel_id = text_at(&data, "channel")?
        .strip_prefix("twitch:")
        .filter(|id| is_id(id))?
        .to_string();
    let change = match name.as_str() {
        "emote_create" => LiveChange::Create(Arc::new(bttv::parse_live_emote(data.get("emote")?)?)),
        "emote_update" => {
            let emote = data.get("emote")?;
            LiveChange::Rename {
                id: text_at(emote, "id")?,
                name: text_at(emote, "code").filter(|name| !name.is_empty())?,
            }
        }
        "emote_delete" => LiveChange::Delete {
            id: text_at(&data, "emoteId")?,
        },
        _ => return None,
    };
    let id = match &change {
        LiveChange::Create(emote) => emote.id.as_ref(),
        LiveChange::Rename { id, .. } | LiveChange::Delete { id } => id.as_str(),
    };
    is_id(id).then_some(LiveEvent { channel_id, change })
}

fn open_channels_with_id(channel_id: &str) -> Vec<String> {
    OPEN_CHANNELS
        .iter()
        .filter(|entry| entry.value() == channel_id)
        .map(|entry| entry.key().clone())
        .collect()
}

async fn handle_live_event(event: LiveEvent) {
    for channel in open_channels_with_id(&event.channel_id) {
        let applied = record_and_apply(&channel, &event.change).await;
        if !applied.is_empty() {
            trigger_open_channel_preload(&channel);
        }
        for change in applied {
            crate::backend::irc::add_system_message(
                &channel,
                &change.notification(),
                SystemMessageType::Info,
            );
        }
    }
}

async fn record_and_apply(channel: &str, change: &LiveChange) -> Vec<AppliedChange> {
    let mut journal = lock().await;
    // A channel without a catalog may be waiting for its first one.
    journal.0.retain(|channel, _| {
        OPEN_CHANNELS.contains_key(channel) || EMOTE_CACHE.channels.contains_key(channel)
    });
    journal
        .0
        .entry(channel.to_string())
        .or_default()
        .note(change.clone(), Instant::now());
    EMOTE_CACHE.apply_bttv_changes(channel, [change]).await
}

pub(super) async fn lock() -> tokio::sync::MutexGuard<'static, Journal> {
    JOURNAL.lock().await
}

impl Journal {
    /// Whether the catalog of `channel` is newer than a list made at
    /// `generated_at`.
    pub(super) fn is_outdated(&self, channel: &str, generated_at: Instant) -> bool {
        self.0
            .get(channel)
            .and_then(|journal| journal.list_generated_at)
            .is_some_and(|current| generated_at < current)
    }

    /// Bring a catalog of `channel` that was just put in place up to date with
    /// the live changes. `generated_at` is the age of its BTTV list, or `None`
    /// when it kept the BTTV emotes it had.
    pub(super) async fn settle(&mut self, channel: &str, generated_at: Option<Instant>) {
        if let Some(generated_at) = generated_at {
            self.0
                .entry(channel.to_string())
                .or_default()
                .use_list(generated_at);
        }
        if let Some(journal) = self.0.get(channel) {
            let changes = journal.changes.iter().map(|entry| &entry.change);
            EMOTE_CACHE.apply_bttv_changes(channel, changes).await;
        }
    }
}

impl ChannelJournal {
    fn note(&mut self, change: LiveChange, now: Instant) {
        if self.changes.len() == JOURNAL_MAX_CHANGES
            && let Some(dropped) = self.changes.pop_front()
        {
            // A list without the dropped change cannot be completed any more.
            self.list_generated_at = self
                .list_generated_at
                .max(Some(dropped.at + LIST_AGE_TOLERANCE));
        }
        self.changes.push_back(JournalEntry { at: now, change });
    }

    /// Forget the changes that a list made at `generated_at` has.
    fn use_list(&mut self, generated_at: Instant) {
        self.list_generated_at = Some(generated_at);
        self.changes
            .retain(|entry| entry.at + LIST_AGE_TOLERANCE >= generated_at);
    }
}

/// Bring the BTTV emotes of a channel whose changes may have been missed
/// before `joined_at` up to date, asking again while BTTV answers with a list
/// from before then.
async fn refresh_channel(channel_id: String, joined_at: Instant) {
    for delay in std::iter::once(Duration::ZERO).chain(REFRESH_RETRIES) {
        tokio::time::sleep(delay).await;
        let taken_over = REFRESHES
            .get(&channel_id)
            .is_none_or(|current| *current != joined_at);
        if taken_over {
            return;
        }
        if !wanted_channel_ids().contains(&channel_id) {
            break;
        }
        let mut up_to_date = true;
        for channel in open_channels_with_id(&channel_id) {
            match bttv::fetch_bttv_channel(&channel_id, &channel).await {
                Ok(list) => {
                    let made_since = list.generated_at >= joined_at;
                    up_to_date &= apply_list(&channel, list).await && made_since;
                }
                Err(error) => {
                    up_to_date = false;
                    crate::log_emotes!(
                        debug,
                        "BTTV live updates: refresh after a reconnect failed for {}: {}",
                        channel,
                        error
                    );
                }
            }
        }
        if up_to_date {
            break;
        }
    }
    REFRESHES.remove_if(&channel_id, |_, current| *current == joined_at);
}

/// Put `list` in the catalog of `channel`, with the live changes it may not
/// have. Returns `false` without doing so when the channel has no catalog,
/// whose first load is then still to come, or has a newer list.
async fn apply_list(channel: &str, list: BttvChannelList) -> bool {
    let mut journal = lock().await;
    if !EMOTE_CACHE.channels.contains_key(channel)
        || journal.is_outdated(channel, list.generated_at)
    {
        return false;
    }
    EMOTE_CACHE
        .apply_channel_provider_emotes(channel, channel, EmoteProvider::BTTV, list.emotes, None)
        .await;
    journal.settle(channel, Some(list.generated_at)).await;
    true
}

fn bttv_rows(entry: &CacheEntry) -> Vec<Arc<Emote>> {
    entry
        .emotes_by_id
        .0
        .get(&EmoteProvider::BTTV)
        .into_iter()
        .flat_map(|emotes| emotes.values().flatten())
        .cloned()
        .collect()
}

impl EmoteCache {
    /// Apply `changes` to the BTTV emotes of a loaded channel and publish the
    /// result. Returns the changes that had an effect.
    async fn apply_bttv_changes<'a>(
        &self,
        channel: &str,
        changes: impl IntoIterator<Item = &'a LiveChange>,
    ) -> Vec<AppliedChange> {
        let (applied, diff) = {
            let Some(mut entry) = self.channels.get_mut(channel) else {
                return Vec::new();
            };
            let mut emotes = bttv_rows(&entry);
            let applied: Vec<AppliedChange> = changes
                .into_iter()
                .filter_map(|change| apply_change(&mut emotes, change, channel))
                .collect();
            if applied.is_empty() {
                return applied;
            }
            let diff =
                Self::replace_provider_rows_incrementally(&mut entry, EmoteProvider::BTTV, emotes);
            (applied, diff)
        };
        match diff {
            Some(diff) => publish_channel_provider_diff(channel, diff).await,
            None => rebuild_emote_indices(channel).await,
        }
        applied
    }
}

/// Apply one change to a channel's BTTV emotes. `None` when it changes
/// nothing, so a change may be applied again.
fn apply_change(
    emotes: &mut Vec<Arc<Emote>>,
    change: &LiveChange,
    channel: &str,
) -> Option<AppliedChange> {
    let position = |id: &str| emotes.iter().position(|emote| emote.id.as_ref() == id);
    match change {
        LiveChange::Create(emote) => {
            if position(&emote.id).is_some() {
                return None;
            }
            let mut emote = Emote::clone(emote);
            emote.channel = Some(Arc::from(channel));
            let name = Arc::clone(&emote.name);
            emotes.push(Arc::new(emote));
            Some(AppliedChange::Added(name))
        }
        LiveChange::Rename { id, name } => {
            let index = position(id)?;
            let old = Arc::clone(&emotes[index].name);
            if old.as_ref() == name {
                return None;
            }
            let mut emote = Emote::clone(&emotes[index]);
            emote.name = Arc::from(name.as_str());
            let new = Arc::clone(&emote.name);
            emotes[index] = Arc::new(emote);
            Some(AppliedChange::Renamed { old, new })
        }
        LiveChange::Delete { id } => {
            let removed = emotes.remove(position(id)?);
            Some(AppliedChange::Removed(Arc::clone(&removed.name)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const CREATE: &str = r#"{"name":"emote_create","data":{"emote":{
        "id":"5f1b0186cf6d2144653d2970","code":"catJAM","imageType":"gif","animated":true,
        "user":{"id":"5e","name":"someone","displayName":"Someone","providerId":"1"}},
        "channel":"twitch:11148817"}}"#;

    fn change(text: &str) -> LiveChange {
        let event = parse_live_event(text).expect("a channel change");
        assert_eq!(event.channel_id, "11148817");
        event.change
    }

    fn rename(id: &str, name: &str) -> LiveChange {
        LiveChange::Rename {
            id: id.to_string(),
            name: name.to_string(),
        }
    }

    #[test]
    fn events_decode_and_unknown_ones_are_ignored() {
        let LiveChange::Create(emote) = change(CREATE) else {
            panic!("expected a new emote");
        };
        assert_eq!(emote.name.as_ref(), "catJAM");
        assert_eq!(emote.provider, EmoteProvider::BTTV);
        assert!(emote.is_animated);
        assert_eq!(
            emote.url_4x.as_deref(),
            Some("https://cdn.betterttv.net/emote/5f1b0186cf6d2144653d2970/3x")
        );
        assert!(matches!(
            change(
                r#"{"name":"emote_update","data":{"emote":{"id":"5f","code":"catjam"},
                    "channel":"twitch:11148817"}}"#
            ),
            LiveChange::Rename { id, name } if id == "5f" && name == "catjam"
        ));
        assert!(matches!(
            change(
                r#"{"name":"emote_delete","data":{"emoteId":"5f","channel":"twitch:11148817"}}"#
            ),
            LiveChange::Delete { id } if id == "5f"
        ));
        for ignored in [
            r#"{"name":"lookup_user","data":{"providerId":"1","channel":"twitch:1"}}"#,
            r#"{"name":"emote_delete","data":{"emoteId":"5f","channel":"youtube:1"}}"#,
            r#"{"name":"emote_delete","data":{"emoteId":"../x","channel":"twitch:1"}}"#,
            r#"{"name":"emote_create","data":{"emote":{"id":"5f"},"channel":"twitch:1"}}"#,
            r#"{"name":"emote_update","data":{"emote":{"id":"5f"},"channel":"twitch:1"}}"#,
            r#"{"data":{}}"#,
            "not json",
        ] {
            assert!(parse_live_event(ignored).is_none(), "{ignored}");
        }
    }

    #[test]
    fn changes_apply_once_and_compare_names_exactly() {
        let mut emotes = Vec::new();
        let created = change(CREATE);
        let id = "5f1b0186cf6d2144653d2970";
        let applied = apply_change(&mut emotes, &created, "chan").unwrap();
        assert_eq!(applied.notification(), "Added BTTV emote catJAM.");
        assert_eq!(emotes[0].channel.as_deref(), Some("chan"));
        assert_eq!(apply_change(&mut emotes, &created, "chan"), None);

        let applied = apply_change(&mut emotes, &rename(id, "CatJam"), "chan").unwrap();
        assert_eq!(
            applied.notification(),
            "Renamed BTTV emote catJAM to CatJam."
        );
        assert_eq!(
            apply_change(&mut emotes, &rename(id, "CatJam"), "chan"),
            None
        );
        assert_eq!(
            apply_change(&mut emotes, &rename("other", "x"), "chan"),
            None
        );
        assert!(emotes[0].is_animated, "a rename keeps the picture");

        let delete = LiveChange::Delete { id: id.to_string() };
        let applied = apply_change(&mut emotes, &delete, "chan").unwrap();
        assert_eq!(applied.notification(), "Removed BTTV emote CatJam.");
        assert_eq!(apply_change(&mut emotes, &delete, "chan"), None);
        assert!(emotes.is_empty());
    }

    #[test]
    fn a_reconnect_joins_every_open_channel_again() {
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<HashSet<_>>();
        let mut changes = membership_changes(&HashSet::new(), &ids(&["1", "2"]));
        changes.sort();
        assert_eq!(changes, [(true, "1".to_string()), (true, "2".to_string())]);
        let mut changes = membership_changes(&ids(&["1", "2"]), &ids(&["2", "3"]));
        changes.sort();
        assert_eq!(changes, [(false, "1".to_string()), (true, "3".to_string())]);
        assert!(membership_changes(&ids(&["1"]), &ids(&["1"])).is_empty());
        let command: serde_json::Value =
            serde_json::from_str(&membership_command(true, "1")).unwrap();
        assert_eq!(
            command,
            serde_json::json!({"name": "join_channel", "data": {"name": "twitch:1"}})
        );
    }

    #[test]
    fn the_journal_is_bounded_and_refuses_lists_it_cannot_complete() {
        let start = Instant::now();
        let mut journal = Journal::default();
        assert!(!journal.is_outdated("chan", start));
        let channel = journal.0.entry("chan".to_string()).or_default();
        for index in 0..JOURNAL_MAX_CHANGES + 3 {
            let at = start + Duration::from_secs(60) * index as u32;
            channel.note(rename("a", &index.to_string()), at);
        }
        let names: Vec<&str> = channel
            .changes
            .iter()
            .map(|entry| match &entry.change {
                LiveChange::Rename { name, .. } => name.as_str(),
                _ => panic!("only renames were noted"),
            })
            .collect();
        assert_eq!(names.len(), JOURNAL_MAX_CHANGES);
        assert_eq!(names[0], "3");
        assert_eq!(names[JOURNAL_MAX_CHANGES - 1], "66");
        // The last change dropped was the one at two minutes.
        assert!(journal.is_outdated("chan", start + Duration::from_secs(120)));
        assert!(!journal.is_outdated("chan", start + Duration::from_secs(130)));
    }

    #[test]
    fn a_list_drops_the_changes_made_before_it() {
        let start = Instant::now();
        let mut journal = ChannelJournal::default();
        for minute in [0, 2, 4] {
            let at = start + Duration::from_secs(60) * minute;
            journal.note(rename("a", &minute.to_string()), at);
        }
        let left = |journal: &ChannelJournal| journal.changes.len();
        journal.use_list(start);
        assert_eq!(left(&journal), 3);
        // Just before the list is not certainly in it.
        journal.use_list(start + Duration::from_secs(122));
        assert_eq!(left(&journal), 2);
        journal.use_list(start + Duration::from_secs(300));
        assert_eq!(left(&journal), 0);
    }

    #[test]
    fn an_older_list_does_not_undo_a_live_change() {
        let channel = "bttv_live_older_list_test";
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let LiveChange::Create(created) = change(CREATE) else {
                panic!("expected a new emote");
            };
            let list = |generated_at, emotes: &[&str]| BttvChannelList {
                emotes: emotes
                    .iter()
                    .map(|name| Emote {
                        id: Arc::from(format!("id{name}")),
                        name: Arc::from(*name),
                        ..Emote::clone(&created)
                    })
                    .collect(),
                generated_at,
            };
            let emotes = || {
                let mut names: Vec<String> = EMOTE_CACHE
                    .channels
                    .get(channel)
                    .map(|entry| bttv_rows(&entry))
                    .unwrap_or_default()
                    .iter()
                    .map(|emote| emote.name.to_string())
                    .collect();
                names.sort();
                names
            };
            let minutes = |minutes: u64| Duration::from_secs(60 * minutes);

            let now = Instant::now();
            assert!(!apply_list(channel, list(now, &["a"])).await, "no catalog");
            EMOTE_CACHE.channels.insert(
                channel.to_string(),
                CacheEntry {
                    emotes: HashMap::new(),
                    emotes_by_id: EmoteIdentityMap::default(),
                    fetched_at: now,
                },
            );
            assert!(apply_list(channel, list(now, &["a", "b"])).await);

            let applied = record_and_apply(channel, &change(CREATE)).await;
            assert_eq!(applied, [AppliedChange::Added(Arc::from("catJAM"))]);
            let delete = LiveChange::Delete {
                id: "idb".to_string(),
            };
            assert_eq!(record_and_apply(channel, &delete).await.len(), 1);
            assert_eq!(emotes(), ["a", "catJAM"]);

            // After a reconnect, the caches still have a list from before.
            assert!(apply_list(channel, list(now, &["a", "b"])).await);
            assert_eq!(emotes(), ["a", "catJAM"]);
            // A list from after the changes and the gap is taken as it is.
            assert!(apply_list(channel, list(now + minutes(10), &["a", "c"])).await);
            assert_eq!(emotes(), ["a", "c"]);
            // Another cache then answers with one from before the gap.
            assert!(!apply_list(channel, list(now + minutes(5), &["a", "b"])).await);
            assert_eq!(emotes(), ["a", "c"]);
        });
        EMOTE_CACHE.channels.remove(channel);
        CHANNEL_EMOTE_CATALOG_VERSIONS.remove(channel);
        remove_channel_emotes(channel);
    }
}
