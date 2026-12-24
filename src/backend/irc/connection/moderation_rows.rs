//! One chat row per moderation action.
//!
//! IRC announces an action to every chatter without naming the moderator;
//! EventSub names them, but only for moderators, and either can arrive first.
//! A slash command also confirms its own action. Each source's reports of one
//! action are counted against the same row, so a later report fills the row in
//! instead of adding another.

use super::*;

/// How long a row waits for the other source's report of the same action.
const REPORT_WINDOW_MS: i64 = 10_000;

/// Repeated timeouts of one user within this window and row distance merge
/// into one row.
const TIMEOUT_STACK_WINDOW_MS: i64 = 5_000;
const TIMEOUT_STACK_RECENT_ROWS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ModerationKind {
    Ban,
    Timeout,
    Clear,
    Delete,
    ChatMode { mode: ChatMode, on: bool },
    AutomodTerms,
    UnbanRequest,
    RaidStart,
    RaidCancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ChatMode {
    EmoteOnly,
    Followers,
    Slow,
    Subscribers,
    Unique,
}

impl ChatMode {
    fn name(self) -> &'static str {
        match self {
            Self::EmoteOnly => "emote-only",
            Self::Followers => "followers-only",
            Self::Slow => "slow",
            Self::Subscribers => "subscribers-only",
            Self::Unique => "unique-chat",
        }
    }
}

impl ModerationKind {
    /// The `event.action` value channel filters see.
    fn filter_label(self) -> &'static str {
        match self {
            Self::Ban => "ban",
            Self::Timeout => "timeout",
            Self::Clear => "clear",
            Self::Delete => "delete",
            Self::AutomodTerms => "automod_terms",
            Self::UnbanRequest => "unban_request",
            Self::ChatMode { .. } | Self::RaidStart | Self::RaidCancel => "info",
        }
    }

    /// The action a NOTICE announces, from its `msg-id`.
    fn from_notice(message_id: &str) -> Option<Self> {
        let (mode, on) = match message_id {
            "emote_only_on" => (ChatMode::EmoteOnly, true),
            "emote_only_off" => (ChatMode::EmoteOnly, false),
            "followers_on" | "followers_on_zero" => (ChatMode::Followers, true),
            "followers_off" => (ChatMode::Followers, false),
            "slow_on" => (ChatMode::Slow, true),
            "slow_off" => (ChatMode::Slow, false),
            "subs_on" => (ChatMode::Subscribers, true),
            "subs_off" => (ChatMode::Subscribers, false),
            "r9k_on" => (ChatMode::Unique, true),
            "r9k_off" => (ChatMode::Unique, false),
            _ => return None,
        };
        Some(Self::ChatMode { mode, on })
    }

    /// The action a slash command takes, when its confirmation is a chat row.
    fn from_command(command: &str) -> Option<Self> {
        let (mode, on) = match command {
            "emoteonly" => (ChatMode::EmoteOnly, true),
            "emoteonlyoff" => (ChatMode::EmoteOnly, false),
            "followers" => (ChatMode::Followers, true),
            "followersoff" => (ChatMode::Followers, false),
            "slow" => (ChatMode::Slow, true),
            "slowoff" => (ChatMode::Slow, false),
            "subscribers" => (ChatMode::Subscribers, true),
            "subscribersoff" => (ChatMode::Subscribers, false),
            "r9kbeta" | "r9k" | "uniquechat" => (ChatMode::Unique, true),
            "r9kbetaoff" | "r9koff" | "uniquechatoff" => (ChatMode::Unique, false),
            "raid" => return Some(Self::RaidStart),
            "unraid" => return Some(Self::RaidCancel),
            _ => return None,
        };
        Some(Self::ChatMode { mode, on })
    }

    pub(super) fn mod_log_type(self) -> ModActionType {
        match self {
            Self::Ban => ModActionType::Ban,
            Self::Timeout => ModActionType::Timeout,
            Self::Clear => ModActionType::Clear,
            Self::Delete => ModActionType::Delete,
            Self::ChatMode { .. } => ModActionType::ChatMode,
            Self::AutomodTerms => ModActionType::AutomodTerms,
            Self::UnbanRequest => ModActionType::UnbanRequest,
            Self::RaidStart | Self::RaidCancel => ModActionType::Raid,
        }
    }
}

/// What one source says about one action. Fields it does not know stay empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModerationReport {
    pub kind: ModerationKind,
    pub channel: String,
    pub target_login: String,
    pub message_id: String,
    pub moderator_name: String,
    pub moderator_login: String,
    pub reason: String,
    /// Length of a timeout, or the wait a chat mode asks for.
    pub duration_secs: Option<u64>,
    /// Text of the deleted message.
    pub deleted_text: String,
    /// What the moderator did, for the kinds without fixed wording. Follows
    /// their name.
    pub deed: String,
    /// The whole row as a source that does not name the moderator words it.
    pub announcement: String,
    /// The Shared Chat partner channel the action happened in.
    pub source_channel: Option<String>,
}

impl ModerationReport {
    pub(crate) fn new(kind: ModerationKind, channel: impl Into<String>) -> Self {
        Self {
            kind,
            channel: channel.into(),
            target_login: String::new(),
            message_id: String::new(),
            moderator_name: String::new(),
            moderator_login: String::new(),
            reason: String::new(),
            duration_secs: None,
            deleted_text: String::new(),
            deed: String::new(),
            announcement: String::new(),
            source_channel: None,
        }
    }

    /// What tells this action apart from others of its kind in the channel.
    fn subject(&self) -> String {
        match self.kind {
            ModerationKind::Delete => self.message_id.clone(),
            _ => self.target_login.to_lowercase(),
        }
    }
}

/// A row and what has been reported about the action (or, for stacked
/// timeouts, actions) it stands for.
struct ActionRow {
    id: String,
    kind: ModerationKind,
    target_login: String,
    /// Reports received from each [`ModActionSource`].
    reports: [u32; 3],
    at_ms: i64,
    moderators: Vec<String>,
    moderator_login: String,
    reason: String,
    duration_secs: Option<u64>,
    /// The length EventSub gave with its latest report.
    eventsub_secs: Option<u64>,
    deleted_text: String,
    deed: String,
    announcement: String,
    source_channel: Option<String>,
    /// The row as it is in the buffer; `None` while a filter or setting hides
    /// it.
    shown: Option<ShownRow>,
}

#[derive(PartialEq)]
struct ShownRow {
    text: String,
    highlight: Option<HighlightType>,
    is_moderators_only: bool,
    is_private: bool,
}

impl ActionRow {
    fn new(report: &ModerationReport, at_ms: i64) -> Self {
        Self {
            id: match report.kind {
                // Views that hide removed text find the row that quotes it by
                // this id.
                ModerationKind::Delete if !report.message_id.is_empty() => {
                    echo_core::message::deletion_notice_id(&report.message_id)
                }
                _ => Uuid::new_v4().to_string(),
            },
            kind: report.kind,
            target_login: report.target_login.clone(),
            reports: [0; 3],
            at_ms,
            moderators: Vec::new(),
            moderator_login: String::new(),
            reason: String::new(),
            duration_secs: None,
            eventsub_secs: None,
            deleted_text: String::new(),
            deed: String::new(),
            announcement: String::new(),
            source_channel: None,
            shown: None,
        }
    }

    /// How many actions the row stands for.
    fn count(&self) -> u32 {
        self.reports.into_iter().max().unwrap_or_default()
    }

    /// Whether another source has reported an action that `source` has not.
    fn awaits(&self, source: ModActionSource) -> bool {
        self.reports[source as usize] < self.count()
    }

    /// Whether `report` can be about this row's channel. Only EventSub says
    /// which Shared Chat channel an action happened in.
    fn is_same_place(&self, report: &ModerationReport, source: ModActionSource) -> bool {
        source != ModActionSource::EventSub
            || !self.reported(ModActionSource::EventSub)
            || self.source_channel == report.source_channel
    }

    /// Give up one report from each source that is ahead of EventSub: they were
    /// stacked here before EventSub placed their action in another channel.
    fn release_reports(&mut self) -> [u32; 3] {
        let named = self.reports[ModActionSource::EventSub as usize];
        let released = self.reports.map(|count| u32::from(count > named));
        for (count, released) in self.reports.iter_mut().zip(released) {
            *count -= released;
        }
        // The length may have come from a released report.
        self.duration_secs = self.eventsub_secs.or(self.duration_secs);
        released
    }

    fn adopt_reports(&mut self, released: [u32; 3]) {
        for (count, released) in self.reports.iter_mut().zip(released) {
            *count += released;
        }
        self.duration_secs = None;
    }

    fn absorb(&mut self, report: &ModerationReport, source: ModActionSource) {
        self.reports[source as usize] += 1;
        // IRC states the exact length; EventSub's is derived from an end time.
        if source == ModActionSource::Irc
            || !self.reported(ModActionSource::Irc)
            || self.duration_secs.is_none()
        {
            self.duration_secs = report.duration_secs.or(self.duration_secs);
        }
        if !report.deleted_text.is_empty() {
            self.deleted_text = report.deleted_text.clone();
        }
        // Twitch's announcement says more than a command's confirmation.
        if source == ModActionSource::Irc || self.announcement.is_empty() {
            self.announcement = report.announcement.clone();
        }
        if source == ModActionSource::EventSub {
            self.deed = report.deed.clone();
            self.eventsub_secs = report.duration_secs;
            self.reason = report.reason.trim().to_string();
            self.source_channel = report.source_channel.clone();
            self.moderator_login = report.moderator_login.clone();
            if !report.moderator_name.is_empty()
                && !self.moderators.contains(&report.moderator_name)
            {
                self.moderators.push(report.moderator_name.clone());
            }
        }
    }

    fn reported(&self, source: ModActionSource) -> bool {
        self.reports[source as usize] > 0
    }

    /// Whether the row is so far no more than the confirmation of the user's
    /// own slash command.
    fn is_known_from_command_only(&self) -> bool {
        !self.reported(ModActionSource::Irc) && !self.reported(ModActionSource::EventSub)
    }

    fn text(&self, hide_names: bool) -> String {
        let count = match self.count() {
            0 | 1 => String::new(),
            count => format!(" ({count} times)"),
        };
        if hide_names {
            let text = match self.kind {
                ModerationKind::Ban => "A user was permanently banned",
                ModerationKind::Timeout => "A user was timed out",
                ModerationKind::Clear => "Chat was cleared",
                ModerationKind::Delete => "A message was deleted",
                ModerationKind::ChatMode { mode, on } => {
                    if !self.announcement.is_empty() {
                        return self.announcement.clone();
                    }
                    let state = if on { "on" } else { "off" };
                    return format!("Chat's {} mode was turned {state}", mode.name());
                }
                ModerationKind::AutomodTerms => "The AutoMod terms were changed",
                ModerationKind::UnbanRequest => "An unban request was answered",
                ModerationKind::RaidStart => "A raid was started",
                ModerationKind::RaidCancel => "A raid was canceled",
            };
            return format!("{text}{count}");
        }

        let target = &self.target_login;
        let moderators = join_names(&self.moderators);
        let by = match moderators.as_str() {
            "" => String::new(),
            names => format!(" by {names}"),
        };
        let place = self
            .source_channel
            .as_deref()
            .map(|channel| format!(" in #{channel}"))
            .unwrap_or_default();
        let detail = |detail: &str| match detail {
            "" => String::new(),
            detail => format!(": {detail}"),
        };
        match self.kind {
            ModerationKind::Ban => format!(
                "{target} was permanently banned{by}{place}{count}{}",
                detail(&self.reason)
            ),
            ModerationKind::Timeout => format!(
                "{target} timed out for {}{by}{place}{count}{}",
                format_timeout_duration(self.duration_secs.unwrap_or_default()),
                detail(&self.reason)
            ),
            ModerationKind::Clear if by.is_empty() => {
                format!("Chat was cleared by a moderator{count}")
            }
            ModerationKind::Clear => format!("Chat was cleared{by}{place}{count}"),
            ModerationKind::Delete => format!(
                "Message from {target} was deleted{by}{place}{}",
                detail(&deleted_text_preview(&self.deleted_text))
            ),
            _ if moderators.is_empty() && !self.announcement.is_empty() => {
                self.announcement.clone()
            }
            ModerationKind::ChatMode { mode, on } => {
                let state = if on { "on" } else { "off" };
                let wait = self
                    .duration_secs
                    .map(|secs| format!(" ({})", format_timeout_duration(secs)))
                    .unwrap_or_default();
                format!("{moderators} turned {state} {} mode{wait}", mode.name())
            }
            ModerationKind::AutomodTerms
            | ModerationKind::UnbanRequest
            | ModerationKind::RaidStart
            | ModerationKind::RaidCancel => {
                format!("{moderators} {}{}", self.deed, detail(&self.reason))
            }
        }
    }
}

/// "a", "a and b", "a, b and c".
fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [name] => name.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

type ActionKey = (String, ModerationKind, String);

static RECENT_ACTION_ROWS: LazyLock<Mutex<HashMap<ActionKey, Vec<ActionRow>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Count `report` against the row of the action it describes, adding the row
/// when no other source reported the action before.
pub(super) fn report_moderation_action(report: &ModerationReport, source: ModActionSource) {
    let channel = report.channel.to_lowercase();
    let now_ms = Utc::now().timestamp_millis();
    let is_recent = |row: &ActionRow, window: i64| now_ms.saturating_sub(row.at_ms) <= window;

    // Held until the row is in the buffer, so the other source's report on
    // another thread finds it there.
    let mut recent = RECENT_ACTION_ROWS.lock();
    recent.retain(|_, rows| {
        rows.retain(|row| is_recent(row, REPORT_WINDOW_MS));
        !rows.is_empty()
    });
    let rows = recent
        .entry((channel.clone(), report.kind, report.subject()))
        .or_default();

    let known = rows
        .iter()
        .position(|row| row.awaits(source) && row.is_same_place(report, source));
    // A row still waiting for this source stacked an action from another
    // channel: this one.
    let released = known
        .is_none()
        .then(|| rows.iter_mut().find(|row| row.awaits(source)))
        .flatten()
        .map(|row| {
            let released = row.release_reports();
            show_action_row(&channel, row);
            released
        });
    let index = known.or_else(|| {
        let index = rows
            .iter()
            .rposition(|row| row.is_same_place(report, source))?;
        let row = &rows[index];
        (report.kind == ModerationKind::Timeout
            && is_recent(row, TIMEOUT_STACK_WINDOW_MS)
            && crate::backend::settings::get_stack_timeout_notices()
            && is_among_recent_rows(&channel, &row.id))
        .then_some(index)
    });
    let row = match index {
        Some(index) => &mut rows[index],
        None => {
            rows.push(ActionRow::new(report, now_ms));
            rows.last_mut().expect("a row was just added")
        }
    };
    if known.is_none() {
        row.at_ms = now_ms;
    }
    if let Some(released) = released {
        row.adopt_reports(released);
    }
    row.absorb(report, source);
    show_action_row(&channel, row);
}

fn is_among_recent_rows(channel: &str, row_id: &str) -> bool {
    CHAT_MESSAGES.get(channel).is_some_and(|buffer| {
        buffer
            .iter_recent(TIMEOUT_STACK_RECENT_ROWS)
            .any(|message| message.id.as_ref() == row_id)
    })
}

/// Bring the buffered row in line with what is now known about the action.
fn show_action_row(channel: &str, row: &mut ActionRow) {
    let text = row.text(hides_mod_action_details(row.kind.mod_log_type()));
    let verdict = match row.kind {
        // Shown to every chatter and by the command, as a plain system row.
        ModerationKind::ChatMode { .. }
        | ModerationKind::RaidStart
        | ModerationKind::RaidCancel => {
            generic_system_message_filter_highlight(channel, &text, &SystemMessageType::Info)
        }
        _ => moderation_row_filter_verdict(
            channel,
            &text,
            &row.target_login,
            row.kind.filter_label(),
            &row.moderator_login,
            &row.reason,
        ),
    };
    let next = verdict.map(|highlight| ShownRow {
        text,
        highlight,
        // Also when streamer mode masks the row now: it may name more later.
        is_moderators_only: row.reported(ModActionSource::EventSub),
        is_private: row.is_known_from_command_only(),
    });
    if row.shown == next {
        return;
    }
    match (&row.shown, &next) {
        (None, Some(next)) => add_system_row(SystemRow {
            highlight: next.highlight.clone(),
            flags: SystemMessageFlagOverrides {
                is_moderators_only: next.is_moderators_only,
                ..Default::default()
            },
            is_private: next.is_private,
            id: Some(row.id.clone()),
            target_user: (!row.target_login.is_empty()).then_some(row.target_login.as_str()),
            ..SystemRow::new(channel, &next.text, SystemMessageType::Info)
        }),
        (_, next) => replace_system_row(channel, &row.id, next.as_ref()),
    }
    row.shown = next;
}

/// Change a buffered system row, or remove it.
fn replace_system_row(channel: &str, row_id: &str, next: Option<&ShownRow>) {
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let changed = CHAT_MESSAGES
        .get_mut(channel)
        .is_some_and(|mut buffer| match next {
            None => buffer.remove_by_id(row_id),
            Some(next) => buffer.update_by_id(row_id, |message| {
                let slots = vec![MessageSlot::text(next.text.as_str())];
                message.structure_hash = compute_structure_hash(&slots);
                message.slots = slots.into();
                message.content = Arc::from(next.text.as_str());
                message.flags.highlight_type = next.highlight.clone();
                message.flags.is_moderators_only = next.is_moderators_only;
                message.flags.is_private = next.is_private;
            }),
        });
    drop(visibility_commit);
    if !changed {
        return;
    }
    crate::components::chat::canvas_renderer::global_layout_cache::clear_layouts_for_messages(
        &HashSet::from([Arc::<str>::from(row_id)]),
    );
    crate::backend::history_cache::schedule_visible_channel_history_persist(channel);
    bump_chat_version();
    crate::backend::observers::get_observer_registry().notify(
        channel,
        crate::backend::observers::ChannelEvent::MessagesRetokenized,
    );
}

/// Show a NOTICE that announces a moderation action. Returns whether it is one.
pub(super) fn report_notice(channel: &str, message_id: &str, text: &str) -> bool {
    report_announcement(
        ModerationKind::from_notice(message_id),
        channel,
        text,
        ModActionSource::Irc,
    )
}

/// Show a slash command's confirmation when IRC or EventSub may report the same
/// action. Returns whether that is the case.
pub(crate) fn report_command(channel: &str, command: &str, text: &str) -> bool {
    report_announcement(
        ModerationKind::from_command(command),
        channel,
        text,
        ModActionSource::Local,
    )
}

fn report_announcement(
    kind: Option<ModerationKind>,
    channel: &str,
    text: &str,
    source: ModActionSource,
) -> bool {
    let Some(kind) = kind else {
        return false;
    };
    report_moderation_action(
        &ModerationReport {
            announcement: text.to_string(),
            ..ModerationReport::new(kind, channel)
        },
        source,
    );
    true
}

/// Show and log an action EventSub reported.
pub(crate) fn apply_eventsub_moderation(report: &ModerationReport) {
    report_moderation_action(report, ModActionSource::EventSub);

    let mut action = ActionRow::new(report, 0);
    action.absorb(report, ModActionSource::EventSub);
    let subject = match report.kind {
        ModerationKind::Clear
        | ModerationKind::ChatMode { .. }
        | ModerationKind::AutomodTerms
        | ModerationKind::RaidStart
        | ModerationKind::RaidCancel => &report.moderator_login,
        _ => &report.target_login,
    };
    let mut entry = ModAction::new(
        report.kind.mod_log_type(),
        subject.as_str(),
        report.channel.as_str(),
        action.text(false),
        Utc::now().timestamp_millis(),
    )
    .with_timeout_secs(report.duration_secs)
    .in_source_channel(report.source_channel.as_deref());
    if report.kind == ModerationKind::Delete {
        entry = entry.with_message_id(&report.message_id);
    }
    add_mod_action(entry, ModActionSource::EventSub);
}

#[cfg(test)]
mod tests {
    use super::ModActionSource::{EventSub, Irc, Local};
    use super::*;
    use core::prelude::v1::test;

    fn timeout(channel: &str, secs: u64, moderator: &str) -> ModerationReport {
        ModerationReport {
            target_login: "alice".to_string(),
            duration_secs: Some(secs),
            moderator_name: moderator.to_string(),
            moderator_login: moderator.to_lowercase(),
            ..ModerationReport::new(ModerationKind::Timeout, channel)
        }
    }

    fn rows(channel: &str) -> Vec<String> {
        CHAT_MESSAGES.get(channel).map_or_else(Vec::new, |buffer| {
            buffer.iter().map(|row| row.content.to_string()).collect()
        })
    }

    /// Streamer mode hides names until its first scan, which never runs here.
    fn show_names() {
        use crate::backend::lock_utils::MutexExt;
        crate::backend::settings::SETTINGS
            .lock_or_recover()
            .streamer_mode
            .get_or_insert_default()
            .hide_mod_actions = false;
    }

    fn irc_line(line: &str) {
        let line = twitch_irc::message::IRCMessage::parse(line).expect("valid IRC line");
        match ServerMessage::try_from(line).expect("valid message") {
            ServerMessage::ClearChat(msg) => process_clearchat_message(msg),
            ServerMessage::ClearMsg(msg) => process_clearmsg_message(msg),
            _ => panic!("not a moderation line"),
        }
    }

    /// The row and mod-log entries left after both sources reported `report`.
    fn both_orders(name: &str, line: &str, report: ModerationReport) -> [(Vec<String>, String); 2] {
        [true, false].map(|irc_first| {
            let channel = format!("mod_rows_{name}_{irc_first}");
            let report = ModerationReport {
                channel: channel.clone(),
                ..report.clone()
            };
            let line = line.replace("#host", &format!("#{channel}"));
            if irc_first {
                irc_line(&line);
                apply_eventsub_moderation(&report);
            } else {
                apply_eventsub_moderation(&report);
                irc_line(&line);
            }
            let logged: Vec<_> = crate::backend::components::mod_log::get_mod_actions()
                .into_iter()
                .filter(|action| action.channel == channel)
                .map(|action| action.details)
                .collect();
            assert_eq!(logged.len(), 1, "{name}: {logged:?}");
            let shown = rows(&channel);
            // The stream overlay leaves out the row that quotes removed text.
            assert!(CHAT_MESSAGES.get(&channel).is_none_or(|buffer| {
                buffer.iter().all(|row| {
                    row.reported_deletion_id().is_some() == (report.kind == ModerationKind::Delete)
                })
            }));
            CHAT_MESSAGES.remove(&channel);
            (shown, logged.into_iter().next().unwrap())
        })
    }

    #[test]
    fn irc_and_eventsub_share_one_named_row_in_either_order() {
        show_names();
        let report = |kind| ModerationReport {
            target_login: "alice".to_string(),
            moderator_name: "Bob".to_string(),
            moderator_login: "bob".to_string(),
            reason: "spam".to_string(),
            ..ModerationReport::new(kind, "host")
        };
        let cases = [
            (
                "ban",
                "@room-id=1;target-user-id=2;tmi-sent-ts=5 :tmi.twitch.tv CLEARCHAT #host :alice",
                report(ModerationKind::Ban),
                "alice was permanently banned by Bob: spam",
            ),
            (
                "timeout",
                "@ban-duration=600;room-id=1;target-user-id=2;tmi-sent-ts=5 :tmi.twitch.tv CLEARCHAT #host :alice",
                ModerationReport {
                    duration_secs: Some(600),
                    ..report(ModerationKind::Timeout)
                },
                "alice timed out for 10m by Bob: spam",
            ),
            (
                "clear",
                "@room-id=1;tmi-sent-ts=5 :tmi.twitch.tv CLEARCHAT #host",
                ModerationReport {
                    target_login: String::new(),
                    reason: String::new(),
                    ..report(ModerationKind::Clear)
                },
                "Chat was cleared by Bob",
            ),
            (
                "delete",
                "@login=alice;room-id=;target-msg-id=m-1;tmi-sent-ts=5 :tmi.twitch.tv CLEARMSG #host :bad words",
                ModerationReport {
                    message_id: "m-1".to_string(),
                    deleted_text: "bad words".to_string(),
                    reason: String::new(),
                    ..report(ModerationKind::Delete)
                },
                "Message from alice was deleted by Bob: bad words",
            ),
        ];
        for (name, line, report, text) in cases {
            for (shown, logged) in both_orders(name, line, report) {
                assert_eq!(shown, [text], "{name}");
                assert_eq!(logged, text, "{name}");
            }
        }
    }

    #[test]
    fn a_row_is_for_moderators_only_once_eventsub_told_of_the_action() {
        show_names();
        for (index, (order, expected)) in [
            (vec![Irc], vec![false]),
            (vec![Irc, EventSub], vec![false, true]),
            (vec![EventSub, Irc], vec![true, true]),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = format!("mod_rows_audience_{index}");
            for (source, expected) in order.into_iter().zip(expected) {
                let moderator = if source == EventSub { "Bob" } else { "" };
                report_moderation_action(&timeout(&channel, 60, moderator), source);
                let flags: Vec<bool> = CHAT_MESSAGES
                    .get(&channel)
                    .expect("a row was added")
                    .iter()
                    .map(|row| row.flags.is_moderators_only)
                    .collect();
                assert_eq!(flags, [expected], "{index}");
            }
            CHAT_MESSAGES.remove(&channel);
        }
    }

    #[test]
    fn a_commands_confirmation_is_private_until_twitch_announces_the_action() {
        show_names();
        let channel = "mod_rows_command";
        let private_flags = || {
            CHAT_MESSAGES
                .get(channel)
                .expect("a row was added")
                .iter()
                .map(|row| row.flags.is_private)
                .collect::<Vec<_>>()
        };
        // The same text both times, so only the flag tells the rows apart.
        let text = "This room is now in slow mode.";
        assert!(report_command(channel, "slow", text));
        assert_eq!(private_flags(), [true]);
        assert!(report_notice(channel, "slow_on", text));
        assert_eq!(private_flags(), [false]);
        CHAT_MESSAGES.remove(channel);
    }

    #[test]
    fn stacked_timeouts_count_actions_not_reports() {
        show_names();
        for (index, order) in [
            [(Irc, ""), (EventSub, "Bob"), (Irc, ""), (EventSub, "Carol")],
            [(Irc, ""), (Irc, ""), (EventSub, "Bob"), (EventSub, "Carol")],
            [(EventSub, "Bob"), (EventSub, "Carol"), (Irc, ""), (Irc, "")],
        ]
        .into_iter()
        .enumerate()
        {
            let channel = format!("mod_rows_stack_{index}");
            for (source, moderator) in order {
                report_moderation_action(&timeout(&channel, 60, moderator), source);
            }
            assert_eq!(
                rows(&channel),
                ["alice timed out for 1m by Bob and Carol (2 times)"]
            );
            CHAT_MESSAGES.remove(&channel);
        }
    }

    #[test]
    fn timeouts_in_two_shared_chat_channels_stay_two_rows() {
        show_names();
        const HOST: &str = "alice timed out for 10m by HostMod";
        const PARTNER: &str = "alice timed out for 1m by PartnerMod in #partner";
        let host = |channel: &str| timeout(channel, 600, "HostMod");
        let partner = |channel: &str| ModerationReport {
            source_channel: Some("partner".to_string()),
            ..timeout(channel, 60, "PartnerMod")
        };
        // Whether each report is about the partner's channel, in arrival order.
        for (index, (order, expected)) in [
            (vec![(EventSub, false), (EventSub, true)], [HOST, PARTNER]),
            (vec![(EventSub, true), (EventSub, false)], [PARTNER, HOST]),
            (
                vec![
                    (Irc, false),
                    (EventSub, false),
                    (Irc, true),
                    (EventSub, true),
                ],
                [HOST, PARTNER],
            ),
            (
                vec![
                    (Irc, false),
                    (Irc, true),
                    (EventSub, true),
                    (EventSub, false),
                ],
                [PARTNER, HOST],
            ),
            (
                vec![
                    (EventSub, false),
                    (EventSub, true),
                    (Irc, false),
                    (Irc, true),
                ],
                [HOST, PARTNER],
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = format!("mod_rows_place_{index}");
            for (source, in_partner) in order {
                let mut report = if in_partner {
                    partner(&channel)
                } else {
                    host(&channel)
                };
                if source == Irc {
                    report.moderator_name.clear();
                    report.source_channel = None;
                }
                report_moderation_action(&report, source);
            }
            assert_eq!(rows(&channel), expected, "{index}");
            CHAT_MESSAGES.remove(&channel);
        }
    }

    #[test]
    fn a_third_timeout_joins_the_row_of_its_own_channel() {
        show_names();
        let channel = "mod_rows_place_third";
        let partner = ModerationReport {
            source_channel: Some("partner".to_string()),
            ..timeout(channel, 60, "PartnerMod")
        };
        report_moderation_action(&timeout(channel, 60, "Bob"), EventSub);
        report_moderation_action(&partner, EventSub);
        report_moderation_action(&timeout(channel, 60, "Carol"), EventSub);
        assert_eq!(
            rows(channel),
            [
                "alice timed out for 1m by Bob and Carol (2 times)",
                "alice timed out for 1m by PartnerMod in #partner"
            ]
        );
        CHAT_MESSAGES.remove(channel);
    }

    #[test]
    fn rows_without_a_moderator_keep_their_wording() {
        show_names();
        let channel = "mod_rows_irc_only";
        for _ in 0..3 {
            report_moderation_action(&timeout(channel, 90, ""), Irc);
        }
        report_moderation_action(&ModerationReport::new(ModerationKind::Clear, channel), Irc);
        assert_eq!(
            rows(channel),
            [
                "alice timed out for 1m 30s (3 times)",
                "Chat was cleared by a moderator"
            ]
        );
        CHAT_MESSAGES.remove(channel);
    }

    #[test]
    fn hidden_names_and_shared_chat_sources() {
        let mut row = ActionRow::new(&timeout("host", 60, "Bob"), 0);
        row.absorb(
            &ModerationReport {
                source_channel: Some("partner".to_string()),
                ..timeout("host", 60, "Bob")
            },
            EventSub,
        );
        assert_eq!(row.text(false), "alice timed out for 1m by Bob in #partner");
        assert_eq!(row.text(true), "A user was timed out");
    }

    #[test]
    fn a_chat_mode_change_is_one_row_for_every_source() {
        show_names();
        let slow = ModerationKind::from_notice("slow_on").unwrap();
        assert_eq!(ModerationKind::from_command("slow"), Some(slow));
        const NOTICE: &str = "This room is now in slow mode.";
        const CONFIRMATION: &str = "Enabled 30s slow mode in #host";
        for (index, (order, text)) in [
            (vec![Local], CONFIRMATION),
            (vec![Local, Irc], NOTICE),
            (vec![Irc, Local], NOTICE),
            (vec![Local, Irc, EventSub], "Bob turned on slow mode (30s)"),
            (vec![EventSub, Irc, Local], "Bob turned on slow mode (30s)"),
        ]
        .into_iter()
        .enumerate()
        {
            let channel = format!("mod_rows_mode_{index}");
            for source in order {
                match source {
                    Local => assert!(report_command(&channel, "slow", CONFIRMATION)),
                    Irc => assert!(report_notice(&channel, "slow_on", NOTICE)),
                    EventSub => apply_eventsub_moderation(&ModerationReport {
                        moderator_name: "Bob".to_string(),
                        moderator_login: "bob".to_string(),
                        duration_secs: Some(30),
                        ..ModerationReport::new(slow, channel.as_str())
                    }),
                }
            }
            assert_eq!(rows(&channel), [text]);
            CHAT_MESSAGES.remove(&channel);
        }
        assert!(!report_notice("mod_rows_mode", "already_banned", "no"));
        assert!(!report_command("mod_rows_mode", "marker", "no"));
    }
}
