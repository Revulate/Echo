//! The highlight decision for an incoming chat message.
//!
//! IRC ingress (`process_privmsg_message`) and the Highlights tester both run
//! [`decide_privmsg_highlight`], [`fold_privmsg_filter_results`] and
//! [`privmsg_shows_in_mentions`], so what the tester reports is what live chat
//! does. Kept out of `highlight_priority.rs`, which a contract tool compiles
//! against stubs.

use super::filters::{FilterAction, FilterTestResult};
use super::highlight_priority::{PrivmsgHighlightInput, select_privmsg_highlight};
use super::models::HighlightType;
use super::settings::{HighlightRuleEffects, HighlightRuleTarget, MatchedHighlightRule};
use super::sound_events::sound_for_highlight_type;
use super::sounds::{SOUND_STORE, SoundEventType};
use std::sync::Arc;

/// Targets of the first configured match, in match order.
pub const CUSTOM_RULE_TARGETS: [HighlightRuleTarget; 3] = [
    HighlightRuleTarget::Phrase,
    HighlightRuleTarget::User,
    HighlightRuleTarget::Filter,
];
/// Target of the configured badge match.
pub const CUSTOM_BADGE_TARGETS: [HighlightRuleTarget; 1] = [HighlightRuleTarget::Badge];

/// What the enabled filters decided for a message.
#[derive(Debug, Default)]
pub struct PrivmsgFilterOutcome {
    pub hide: bool,
    pub highlighted: bool,
    /// Text a highlighting filter matched, when it recorded any.
    pub matched_text: Option<String>,
}

/// Fold filter results in rule order: Hide and Allow stop the scan, Allow
/// also clears an earlier Highlight.
pub fn fold_privmsg_filter_results(results: &[FilterTestResult]) -> PrivmsgFilterOutcome {
    let mut outcome = PrivmsgFilterOutcome::default();
    for result in results {
        if result.matched {
            match result.action {
                FilterAction::Hide => {
                    outcome.hide = true;
                    break;
                }
                FilterAction::Highlight => {
                    outcome.highlighted = true;
                    if outcome.matched_text.is_none() {
                        outcome.matched_text = result
                            .matched_text
                            .clone()
                            .filter(|text| !text.trim().is_empty());
                    }
                }
                FilterAction::Allow => {
                    outcome.hide = false;
                    outcome.highlighted = false;
                    outcome.matched_text = None;
                    break;
                }
                FilterAction::Replace => {}
            }
        }
    }
    outcome
}

/// A mention: the message names the signed-in account or replies to one of
/// its messages, and the sender is not excluded from highlights.
pub fn is_mention_highlight(blacklisted_sender: bool, account_name_mention: bool) -> bool {
    !blacklisted_sender && account_name_mention
}

/// The switch (see [`super::settings::is_builtin_highlight_enabled`]) that
/// turns a kind of highlight on.
pub fn highlight_switch(highlight: &HighlightType) -> &'static str {
    match highlight {
        HighlightType::Whisper => "whisper",
        HighlightType::Mention => "mention",
        HighlightType::ParticipatedReply { .. } => "thread",
        HighlightType::Phrase { .. } | HighlightType::HighlightedMessage => "filter",
        HighlightType::CustomPhrase { .. }
        | HighlightType::CustomUser { .. }
        | HighlightType::User { .. } => "custom_rule",
        HighlightType::CustomBadge { .. } | HighlightType::Badge { .. } => "custom_badge",
        HighlightType::FirstMessage => "first_message",
        HighlightType::ReturningChatter => "returning_chatter",
        HighlightType::Subscription => "subscription",
        HighlightType::Raid => "raid",
        HighlightType::BitsBadge => "bits",
        HighlightType::Announcement { .. } => "announcement",
        HighlightType::WatchStreak => "watchstreak",
        HighlightType::ChannelPointRedeem { .. } => "redeem",
        HighlightType::SelfMessage => "self_message",
        HighlightType::Elevated => "elevated",
    }
}

/// Whether the current settings can still produce a highlight decided earlier:
/// its switch is on, and a rule or filter of its kind is still there.
pub fn highlight_still_enabled(highlight: &HighlightType) -> bool {
    use super::settings::{has_enabled_highlight_rule_for_origin, is_builtin_highlight_enabled};

    is_builtin_highlight_enabled(highlight_switch(highlight))
        && match highlight {
            HighlightType::Phrase { .. } | HighlightType::HighlightedMessage => {
                super::filters::FILTER_STORE.has_enabled_highlight_rules()
            }
            _ => echo_core::highlight_explanation::highlight_rule_origin(highlight)
                .is_none_or(has_enabled_highlight_rule_for_origin),
        }
}

/// Whether a phrase, user or badge rule would highlight the message, for
/// `flags.highlighted`. Filter rules are left out: they can read that flag
/// themselves. `matches` runs the rules with the given targets.
pub fn custom_rule_highlights(matches: impl Fn(&[HighlightRuleTarget]) -> bool) -> bool {
    use super::settings::is_builtin_highlight_enabled;

    (is_builtin_highlight_enabled("custom_rule")
        && matches(&[HighlightRuleTarget::Phrase, HighlightRuleTarget::User]))
        || (is_builtin_highlight_enabled("custom_badge") && matches(&CUSTOM_BADGE_TARGETS))
}

/// Whether a PRIVMSG `msg-id` tag marks a message sent with Twitch's built-in
/// "Highlight My Message" redemption, which carries no custom reward id.
pub fn is_redeemed_highlight(msg_id: Option<&str>) -> bool {
    msg_id.is_some_and(|ids| ids.split(';').any(|id| id == "highlighted-message"))
}

/// The highlight of a "Highlight My Message" redemption.
pub fn redeemed_highlight_type() -> HighlightType {
    HighlightType::ChannelPointRedeem {
        reward_id: "highlighted-message".to_string(),
        reward_title: "Highlight My Message".to_string(),
        reward_cost: 0,
    }
}

/// Facts about a message gathered before its highlight is decided.
pub struct PrivmsgHighlightSignals<'a> {
    /// The sender is on the highlight exclusion list.
    pub blacklisted_sender: bool,
    /// Names the signed-in account, or replies to one of its messages.
    pub account_name_mention: bool,
    /// Sent by the signed-in account.
    pub own_sender: bool,
    /// The signed-in login, when the message replies in a thread it posted in.
    pub participated_thread_username: Option<&'a str>,
    pub filter_matched_text: Option<String>,
    pub filter_highlighted: bool,
    pub cheer: bool,
    pub first_message: bool,
    pub returning_chatter: bool,
    /// Elevated or Hype Chat message.
    pub elevated: bool,
    /// Channel point custom reward redemption attached to this PRIVMSG.
    pub redeem_reward_id: Option<&'a str>,
    /// Sent with Twitch's built-in "Highlight My Message" redemption.
    pub redeemed_highlight: bool,
    /// Similar to a recent message while similar messages are dimmed.
    pub similar_dim_candidate: bool,
}

/// The highlight, sound and alert choice for one message.
#[derive(Debug)]
pub struct PrivmsgHighlightDecision {
    /// A mention (see [`is_mention_highlight`]).
    pub highlighted: bool,
    pub highlight_type: Option<HighlightType>,
    /// Dimmed as a similar message instead of highlighted.
    pub is_similar_dim: bool,
    /// A custom highlight rule chose `highlight_type`.
    pub rule_chose_highlight: bool,
    /// Effects merged across every matching custom rule, whichever highlight
    /// the row shows. `None` when no enabled kind of rule matched.
    pub rule_effects: Option<HighlightRuleEffects>,
    /// The event sound for the row when no rule's sound file plays.
    pub highlight_sound: Option<SoundEventType>,
    /// A matching rule's sound file plays instead of `highlight_sound`. The
    /// Phrase sound gates rule files, so while it is off a row whose highlight
    /// has a sound of its own keeps that sound.
    pub rule_file_plays: bool,
}

/// The sound live chat plays for a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivmsgHighlightSound<'a> {
    Event(SoundEventType),
    /// A rule's sound file, falling back to the Phrase sound when it is missing.
    RuleFile(&'a str),
}

/// The desktop alert live chat raises for a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivmsgHighlightAlert {
    None,
    /// Mention notification; flashes the taskbar when "Flash window on
    /// mention" is on.
    Mention,
    /// Custom-rule notification; always flashes the taskbar.
    Rule,
}

impl PrivmsgHighlightDecision {
    /// A matching custom rule has Alert on.
    pub fn rule_alert(&self) -> bool {
        self.rule_effects
            .as_ref()
            .map(|effects| effects.alert)
            .unwrap_or(false)
    }

    /// The sound file of the first matching rule that plays one.
    pub fn rule_sound_path(&self) -> Option<&str> {
        self.rule_effects
            .as_ref()
            .filter(|effects| effects.play_sound)
            .and_then(|effects| effects.sound_path.as_deref())
    }

    pub fn sound(&self) -> Option<PrivmsgHighlightSound<'_>> {
        match self.rule_sound_path() {
            Some(path) if self.rule_file_plays => Some(PrivmsgHighlightSound::RuleFile(path)),
            _ => self.highlight_sound.map(PrivmsgHighlightSound::Event),
        }
    }

    /// The row's sound is the mention sound or a rule's file in its place, so
    /// streamer mode mutes it with the mentions. A reply in a thread the user
    /// posted in uses the mention sound without being a mention.
    pub fn sound_is_mention(&self) -> bool {
        self.highlight_sound == Some(SoundEventType::Mention)
    }

    pub fn alert(&self) -> PrivmsgHighlightAlert {
        if self.highlighted {
            PrivmsgHighlightAlert::Mention
        } else if self.rule_alert() {
            PrivmsgHighlightAlert::Rule
        } else {
            PrivmsgHighlightAlert::None
        }
    }
}

/// Select the highest-priority enabled PRIVMSG highlight according to the user's
/// configured priority order and per-item enable toggles. Falls back to the
/// canonical `select_privmsg_highlight` when default priority and toggles apply.
fn select_configured_privmsg_highlight(
    input: PrivmsgHighlightInput,
    redeem: Option<HighlightType>,
) -> Option<HighlightType> {
    use super::settings::{
        HighlightPriorityKind, get_highlight_priority_order, is_builtin_highlight_enabled,
        is_highlight_priority_modified,
    };

    let order = get_highlight_priority_order();
    let use_custom = is_highlight_priority_modified()
        || order
            .iter()
            .any(|kind| !is_builtin_highlight_enabled(kind.key()));

    if !use_custom {
        return select_privmsg_highlight(input).or(redeem);
    }

    for kind in order {
        if !is_builtin_highlight_enabled(kind.key()) {
            continue;
        }
        match kind {
            HighlightPriorityKind::Mention => {
                if input.account_name_mention {
                    return Some(HighlightType::Mention);
                }
            }
            HighlightPriorityKind::CustomRule => {
                if let Some(highlight) = input.configured_highlight.clone() {
                    return Some(highlight);
                }
            }
            HighlightPriorityKind::Filter => {
                if let Some(pattern) = input
                    .filter_matched_text
                    .as_deref()
                    .filter(|pattern| !pattern.trim().is_empty())
                {
                    return Some(HighlightType::Phrase {
                        pattern: pattern.to_string(),
                    });
                }
                if input.filter_highlighted {
                    return Some(HighlightType::HighlightedMessage);
                }
            }
            HighlightPriorityKind::ReplyThread => {
                if let Some(username) = input
                    .reply_thread_username
                    .as_deref()
                    .filter(|username| !username.trim().is_empty())
                {
                    return Some(HighlightType::ParticipatedReply {
                        username: username.to_string(),
                    });
                }
            }
            HighlightPriorityKind::CustomBadge => {
                if let Some(highlight) = input.configured_badge_highlight.clone() {
                    return Some(highlight);
                }
            }
            HighlightPriorityKind::Bits => {
                if input.cheer {
                    return Some(HighlightType::BitsBadge);
                }
            }
            HighlightPriorityKind::FirstMessage => {
                if input.first_message {
                    return Some(HighlightType::FirstMessage);
                }
            }
            HighlightPriorityKind::ReturningChatter => {
                if input.returning_chatter {
                    return Some(HighlightType::ReturningChatter);
                }
            }
            HighlightPriorityKind::Redeem => {
                if let Some(highlight) = redeem.clone() {
                    return Some(highlight);
                }
            }
        }
    }

    None
}

/// Pick the highlight, then the self-message and elevated overrides, then the
/// sound. `rule_effects` merges the effects of every matching rule with one of
/// the given targets. It runs only when a rule of an enabled kind matched, so
/// messages no rule matches do no second pass.
pub fn decide_privmsg_highlight(
    signals: PrivmsgHighlightSignals<'_>,
    configured_highlight: Option<&MatchedHighlightRule>,
    configured_badge_highlight: Option<&MatchedHighlightRule>,
    rule_effects: impl FnOnce(&[HighlightRuleTarget]) -> Option<HighlightRuleEffects>,
) -> PrivmsgHighlightDecision {
    let mention_enabled = super::settings::is_builtin_highlight_enabled("mention");
    let highlighted = mention_enabled
        && is_mention_highlight(signals.blacklisted_sender, signals.account_name_mention);
    let redeem = signals
        .redeem_reward_id
        .map(|reward_id| HighlightType::ChannelPointRedeem {
            reward_id: reward_id.to_string(),
            reward_title: "Channel reward".to_string(),
            reward_cost: 0,
        })
        .or_else(|| signals.redeemed_highlight.then(redeemed_highlight_type));
    let mut highlight_type = if signals.blacklisted_sender {
        None
    } else {
        select_configured_privmsg_highlight(
            PrivmsgHighlightInput {
                account_name_mention: signals.account_name_mention && mention_enabled,
                configured_highlight: configured_highlight
                    .map(|matched| matched.highlight_type.clone()),
                configured_badge_highlight: configured_badge_highlight
                    .map(|matched| matched.highlight_type.clone()),
                reply_thread_username: signals.participated_thread_username.map(str::to_owned),
                filter_matched_text: signals.filter_matched_text,
                filter_highlighted: signals.filter_highlighted,
                cheer: signals.cheer,
                first_message: signals.first_message,
                returning_chatter: signals.returning_chatter,
            },
            redeem,
        )
    };
    if highlight_type.is_none()
        && signals.own_sender
        && super::settings::get_enable_self_message_highlight()
    {
        highlight_type = Some(HighlightType::SelfMessage);
    }
    if signals.elevated && super::settings::get_enable_elevated_highlight() {
        highlight_type = Some(HighlightType::Elevated);
    }
    let is_similar_dim =
        !signals.blacklisted_sender && highlight_type.is_none() && signals.similar_dim_candidate;
    let rule_chose_highlight = configured_highlight
        .into_iter()
        .chain(configured_badge_highlight)
        .any(|matched| highlight_type.as_ref() == Some(&matched.highlight_type));
    let mut effect_targets: smallvec::SmallVec<[HighlightRuleTarget; 4]> =
        smallvec::SmallVec::new();
    if configured_highlight.is_some()
        && super::settings::is_builtin_highlight_enabled("custom_rule")
    {
        effect_targets.extend(CUSTOM_RULE_TARGETS);
    }
    if configured_badge_highlight.is_some()
        && super::settings::is_builtin_highlight_enabled("custom_badge")
    {
        effect_targets.extend(CUSTOM_BADGE_TARGETS);
    }
    let rule_effects = if effect_targets.is_empty() {
        None
    } else {
        rule_effects(&effect_targets)
    };
    let rule_plays_sound = rule_effects
        .as_ref()
        .map(|effects| effects.play_sound)
        .unwrap_or(false);
    // What the row would play had no rule matched. A mention keeps its sound
    // whichever highlight the row shows.
    let own_sound = if highlighted {
        Some(SoundEventType::Mention)
    } else if signals.blacklisted_sender || is_similar_dim || rule_chose_highlight {
        None
    } else {
        sound_for_highlight_type(highlight_type.as_ref())
    };
    let highlight_sound = own_sound.or_else(|| rule_plays_sound.then_some(SoundEventType::Phrase));
    let rule_file_plays = rule_effects
        .as_ref()
        .is_some_and(|effects| effects.play_sound && effects.sound_path.is_some())
        && (own_sound.is_none() || SOUND_STORE.is_event_enabled(SoundEventType::Phrase));
    PrivmsgHighlightDecision {
        highlighted,
        highlight_type,
        is_similar_dim,
        rule_chose_highlight,
        rule_effects,
        highlight_sound,
        rule_file_plays,
    }
}

/// Whether the message joins Activity Mentions: every mention, participated
/// reply threads when that setting is on, and any matching custom rule with
/// Show in Mentions, whichever highlight the row shows.
pub fn privmsg_shows_in_mentions(
    highlighted: bool,
    highlight_type: Option<&HighlightType>,
    rule_effects: Option<&HighlightRuleEffects>,
) -> bool {
    let show_thread_reply_in_mentions = matches!(
        highlight_type,
        Some(HighlightType::ParticipatedReply { .. })
    ) && super::settings::get_thread_highlight_show_in_mentions(
    );
    highlighted
        || show_thread_reply_in_mentions
        || rule_effects.is_some_and(|effects| effects.show_in_mentions)
}

/// A sample message for the Highlights tester. It is evaluated only; it never
/// reaches chat, history, Activity or logs.
#[derive(Clone, Debug, Default)]
pub struct HighlightSample {
    pub message: String,
    pub sender_login: String,
    /// Twitch badge keys such as `moderator/1`; a bare name means version 1.
    pub badges: Vec<String>,
    pub channel: String,
    /// Evaluate as the signed-in account's own message.
    pub sent_by_me: bool,
    /// Rules to match instead of the saved ones (the saved rules with the
    /// rule editor's draft in place).
    pub rules: Option<Vec<super::settings::HighlightRule>>,
}

/// A sound the tester can play on request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HighlightTestSound {
    Event(SoundEventType),
    RuleFile(String),
}

/// What live chat would do with a [`HighlightSample`].
#[derive(Clone, Debug)]
pub struct HighlightTestOutcome {
    /// Login the sample was evaluated as.
    pub sender_login: String,
    pub hidden_by_filter: bool,
    pub highlight_type: Option<HighlightType>,
    pub in_mentions: bool,
    pub sound: Option<HighlightTestSound>,
    pub sound_summary: String,
    pub sound_note: Option<String>,
    pub alert_summary: String,
    pub alert_note: Option<String>,
    /// Caveats about the sample itself.
    pub notes: Vec<String>,
}

/// Evaluate `sample` through the same steps as `process_privmsg_message`,
/// without touching any chat state. Replies, cheers, first-message and
/// returning-chatter tags, Elevated/Hype Chat, similar-message hiding or
/// dimming, blocked senders and sub-month filter fields are not part of a
/// sample. Runs on the UI thread, so it never probes a network path and reads
/// streamer mode from cached detection.
pub fn test_highlight_sample(sample: &HighlightSample) -> HighlightTestOutcome {
    use super::settings::HighlightRuleSet;

    let username = super::settings::get_username_lowercase();
    let mut notes = Vec::new();
    let typed_sender = sample
        .sender_login
        .trim()
        .trim_start_matches('@')
        .to_lowercase();
    let sender_login = if sample.sent_by_me && !username.is_empty() {
        username.clone()
    } else {
        typed_sender
    };
    if sample.sent_by_me && username.is_empty() {
        notes.push("Sign in to test your own messages.".to_string());
    }
    let channel = sample.channel.trim().trim_start_matches('#').to_lowercase();

    let (clean_text, is_action) = super::irc::format::normalize_message_text(&sample.message);
    let contains_account_name = super::irc::contains_account_mention(&clean_text, &username);
    let own_sender = !username.is_empty() && sender_login.eq_ignore_ascii_case(&username);
    let blacklisted_sender = super::settings::is_highlight_blacklisted_user(&sender_login);
    let contains_account_name = contains_account_name && !own_sender;
    let highlighted = is_mention_highlight(blacklisted_sender, contains_account_name);

    let content = super::filters_replace::apply_ignore_replacements(
        &clean_text,
        &super::filters_replace::TwitchEmotePositionMap::default(),
    )
    .map_or(clean_text, |(text, _)| text);
    let badges: Vec<Arc<str>> = sample
        .badges
        .iter()
        .filter_map(|badge| sample_badge_key(badge))
        .map(Arc::from)
        .collect();
    let badge_names: Vec<&str> = badges
        .iter()
        .map(|badge| {
            badge
                .split_once('/')
                .map_or(badge.as_ref(), |(name, _)| name)
        })
        .collect();

    let rules = match sample.rules.as_deref() {
        Some(rules) => HighlightRuleSet::from_rules(rules),
        None => HighlightRuleSet::published(),
    };
    let rule_highlighted = !blacklisted_sender
        && custom_rule_highlights(|targets| {
            rules
                .match_for_targets(&content, &sender_login, &badges, targets, own_sender)
                .is_some()
        });

    let filter_ctx = super::filters::TestContext {
        content: content.clone(),
        author: sender_login.clone(),
        author_login: sender_login.clone(),
        badges: super::irc::badge_names_for_filter(badge_names.iter().copied()),
        channel_name: channel.clone(),
        is_sub: badge_names
            .iter()
            .any(|name| super::irc::is_subscriber_badge_name(name)),
        is_action,
        is_highlighted: highlighted || rule_highlighted,
        external_badges: super::badges::TWITCH_BADGE_CACHE.external_badges_for_filter(
            &channel,
            &sender_login,
            None,
        ),
        channel_watching: super::browser_watching::is_current_channel(&channel),
        channel_live: super::bridge::get_cached_channel_live_status(&channel),
        ..Default::default()
    };
    let filter_results = if super::settings::get_exclude_user_messages_from_filter() && own_sender {
        Vec::new()
    } else {
        super::filters::FILTER_STORE.test_message(&filter_ctx)
    };
    let filters = fold_privmsg_filter_results(&filter_results);
    if filters.hide {
        return HighlightTestOutcome {
            sender_login,
            hidden_by_filter: true,
            highlight_type: None,
            in_mentions: false,
            sound: None,
            sound_summary: "No sound".to_string(),
            sound_note: Some("A filter hides this message.".to_string()),
            alert_summary: "No desktop alert".to_string(),
            alert_note: Some("A filter hides this message.".to_string()),
            notes,
        };
    }

    let (configured, configured_badge) = if blacklisted_sender {
        (None, None)
    } else {
        (
            rules.match_for_targets_with_context(
                &content,
                &sender_login,
                &badges,
                &CUSTOM_RULE_TARGETS,
                own_sender,
                Some(&filter_ctx),
            ),
            rules.match_for_targets_with_context(
                &content,
                &sender_login,
                &badges,
                &CUSTOM_BADGE_TARGETS,
                own_sender,
                Some(&filter_ctx),
            ),
        )
    };
    let decision = decide_privmsg_highlight(
        PrivmsgHighlightSignals {
            blacklisted_sender,
            account_name_mention: contains_account_name,
            own_sender,
            participated_thread_username: None,
            filter_matched_text: filters.matched_text,
            filter_highlighted: filters.highlighted,
            cheer: false,
            first_message: false,
            returning_chatter: false,
            elevated: false,
            redeem_reward_id: None,
            redeemed_highlight: false,
            similar_dim_candidate: false,
        },
        configured.as_ref(),
        configured_badge.as_ref(),
        |targets| {
            rules.effects_for_targets_with_context(
                &content,
                &sender_login,
                &badges,
                targets,
                own_sender,
                Some(&filter_ctx),
            )
        },
    );
    let in_mentions = privmsg_shows_in_mentions(
        highlighted,
        decision.highlight_type.as_ref(),
        decision.rule_effects.as_ref(),
    );

    let (sound, sound_summary, sound_note) =
        describe_sound(&decision, blacklisted_sender, &channel);
    let (alert_summary, alert_note) = describe_alert(&decision, blacklisted_sender, &channel);
    HighlightTestOutcome {
        sender_login,
        hidden_by_filter: false,
        highlight_type: decision.highlight_type.clone(),
        in_mentions,
        sound,
        sound_summary,
        sound_note,
        alert_summary,
        alert_note,
        notes,
    }
}

/// A typed badge as the `name/version` key IRC ingress builds: lowercase,
/// `:` accepted as the separator, and version 1 when none is given.
fn sample_badge_key(badge: &str) -> Option<String> {
    let badge = badge.trim().to_lowercase();
    let (name, version) = badge
        .split_once('/')
        .or_else(|| badge.split_once(':'))
        .map_or((badge.as_str(), ""), |(name, version)| {
            (name.trim(), version.trim())
        });
    let version = if version.is_empty() { "1" } else { version };
    (!name.is_empty()).then(|| format!("{name}/{version}"))
}

const EXCLUDED_SENDER: &str = "The sender is on your highlight exclusion list.";

fn describe_sound(
    decision: &PrivmsgHighlightDecision,
    blacklisted_sender: bool,
    channel: &str,
) -> (Option<HighlightTestSound>, String, Option<String>) {
    let (sound, summary, event, mut notes) = match decision.sound() {
        Some(PrivmsgHighlightSound::Event(event)) => (
            HighlightTestSound::Event(event),
            format!("{} sound", event.display_name()),
            event,
            Vec::new(),
        ),
        Some(PrivmsgHighlightSound::RuleFile(path)) => {
            let trimmed = path.trim().trim_matches('"');
            let file = std::path::Path::new(trimmed)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| trimmed.to_string());
            let mut notes = Vec::new();
            // Probing a network share authenticates to its host, so it is
            // never touched from the tester.
            if super::settings::is_remote_or_device_path(trimmed) {
                notes.push(format!(
                    "The rule's sound file is on a network path, not checked. Play sound plays the {} sound instead.",
                    SoundEventType::Phrase.display_name()
                ));
            } else if !std::path::Path::new(trimmed).exists() {
                notes.push(format!(
                    "The rule's sound file is missing, so the {} sound plays instead.",
                    SoundEventType::Phrase.display_name()
                ));
            }
            (
                HighlightTestSound::RuleFile(path.to_string()),
                format!("Your rule's sound: {file}"),
                SoundEventType::Phrase,
                notes,
            )
        }
        None => {
            let reason = if blacklisted_sender {
                EXCLUDED_SENDER
            } else {
                silent_reason(decision)
            };
            return (None, "No sound".to_string(), Some(reason.to_string()));
        }
    };
    if let Some(blocked) = sound_blocked_reason(event, decision.sound_is_mention(), channel) {
        notes.push(blocked);
    }
    let note = (!notes.is_empty()).then(|| notes.join(" "));
    (Some(sound), summary, note)
}

fn silent_reason(decision: &PrivmsgHighlightDecision) -> &'static str {
    if decision.highlight_type.is_none() {
        "The message isn't highlighted."
    } else if decision.rule_chose_highlight
        && !decision
            .rule_effects
            .as_ref()
            .is_some_and(|effects| effects.play_sound)
    {
        "The matching rule has Play Sound off."
    } else if matches!(
        decision.highlight_type,
        Some(HighlightType::ParticipatedReply { .. })
    ) {
        "\"Play reply-thread sound\" is off."
    } else {
        "This kind of highlight doesn't play a sound."
    }
}

/// Why the sound store would not play `event` right now, in the order its
/// play paths check, or that it waits for Echo to lose focus. The tester has
/// focus itself, so that is worded as a condition. `is_mention` marks a sound that streamer mode treats as a
/// mention sound.
fn sound_blocked_reason(event: SoundEventType, is_mention: bool, channel: &str) -> Option<String> {
    let store = &super::sounds::SOUND_STORE;
    if store.is_channel_muted(channel) {
        return Some(format!("Muted: sounds are off for #{channel}."));
    }
    if is_mention && super::streamer_mode::should_mute_mentions_cached() {
        return Some("Muted: streamer mode is silencing mention sounds right now.".to_string());
    }
    let settings = store.settings();
    if !settings.global_enabled {
        return Some("Muted: sounds are turned off in Sounds.".to_string());
    }
    if !store.is_event_enabled(event) {
        return Some(format!(
            "Muted: the {} sound is turned off in Sounds.",
            event.display_name()
        ));
    }
    (!settings.play_sounds_while_focused)
        .then(|| "Plays only while Echo isn't focused.".to_string())
}

fn describe_alert(
    decision: &PrivmsgHighlightDecision,
    blacklisted_sender: bool,
    channel: &str,
) -> (String, Option<String>) {
    let (event, flashes) = match decision.alert() {
        PrivmsgHighlightAlert::Mention => (
            SoundEventType::Mention,
            super::settings::get_flash_on_mention(),
        ),
        PrivmsgHighlightAlert::Rule => (SoundEventType::Phrase, true),
        PrivmsgHighlightAlert::None => {
            let reason = if blacklisted_sender {
                EXCLUDED_SENDER
            } else if decision.rule_effects.is_some() {
                "The matching rule has Alert off."
            } else {
                "Only mentions and rules with Alert on send one."
            };
            return ("No desktop alert".to_string(), Some(reason.to_string()));
        }
    };
    let suppressed = super::streamer_mode::should_suppress_notifications_cached();
    let blocked = if !super::sounds::SOUND_STORE
        .settings()
        .desktop_notifications_enabled
    {
        Some("Desktop notifications are turned off in Notifications.".to_string())
    } else if !super::notifications::desktop_notifications_enabled_for_event(Some(event)) {
        Some(format!(
            "The {} sound is turned off, which also turns off its desktop alert.",
            event.display_name()
        ))
    } else if super::sounds::SOUND_STORE.is_channel_desktop_muted(channel) {
        Some(format!("Desktop alerts are muted for #{channel}."))
    } else {
        None
    };
    let mut notes: Vec<String> = Vec::new();
    let summary = match blocked {
        Some(blocked) => {
            notes.push(blocked);
            "No desktop alert"
        }
        None => {
            notes.push("Only while Echo isn't focused, and never in streamer mode.".to_string());
            if suppressed {
                notes.push("Streamer mode is suppressing it right now.".to_string());
            }
            "Desktop alert"
        }
    };
    // `flash_taskbar_for_attention` returns early under the same suppression.
    if flashes && !suppressed {
        notes.push("The taskbar flashes while Echo isn't focused.".to_string());
    }
    (summary.to_string(), Some(notes.join(" ")))
}

/// Held by tests that change or depend on the process-wide switches for custom
/// rules, custom badges and the Phrase sound.
#[cfg(test)]
pub(crate) static SWITCHES: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn filter(matched: bool, action: FilterAction, text: Option<&str>) -> FilterTestResult {
        FilterTestResult {
            matched,
            action,
            matched_text: text.map(str::to_string),
        }
    }

    fn decision(
        highlighted: bool,
        rule_effects: Option<HighlightRuleEffects>,
        highlight_sound: Option<SoundEventType>,
    ) -> PrivmsgHighlightDecision {
        PrivmsgHighlightDecision {
            highlighted,
            highlight_type: None,
            is_similar_dim: false,
            rule_chose_highlight: rule_effects.is_some(),
            rule_effects,
            highlight_sound,
            rule_file_plays: true,
        }
    }

    #[test]
    fn filter_results_fold_in_rule_order() {
        let highlighted = fold_privmsg_filter_results(&[
            filter(false, FilterAction::Hide, None),
            filter(true, FilterAction::Highlight, Some(" ")),
            filter(true, FilterAction::Highlight, Some("pog")),
        ]);
        assert!(!highlighted.hide);
        assert!(highlighted.highlighted);
        assert_eq!(highlighted.matched_text.as_deref(), Some("pog"));

        let allowed = fold_privmsg_filter_results(&[
            filter(true, FilterAction::Highlight, Some("pog")),
            filter(true, FilterAction::Allow, None),
            filter(true, FilterAction::Hide, None),
        ]);
        assert!(!allowed.hide);
        assert!(!allowed.highlighted);
        assert_eq!(allowed.matched_text, None);

        let hidden = fold_privmsg_filter_results(&[
            filter(true, FilterAction::Hide, None),
            filter(true, FilterAction::Allow, None),
        ]);
        assert!(hidden.hide);
    }

    #[test]
    fn sample_badges_use_the_ingress_key_format() {
        assert_eq!(
            sample_badge_key(" Subscriber:12 ").as_deref(),
            Some("subscriber/12")
        );
        assert_eq!(
            sample_badge_key("moderator/1").as_deref(),
            Some("moderator/1")
        );
        assert_eq!(sample_badge_key("VIP").as_deref(), Some("vip/1"));
        assert_eq!(sample_badge_key("vip/").as_deref(), Some("vip/1"));
        assert_eq!(sample_badge_key("  "), None);
        assert_eq!(sample_badge_key("/3"), None);
    }

    #[test]
    fn excluded_senders_are_never_mentions() {
        assert!(is_mention_highlight(false, true));
        assert!(!is_mention_highlight(true, true));
        assert!(!is_mention_highlight(false, false));
    }

    #[test]
    fn highlight_my_message_is_a_redeem_highlight_below_mentions() {
        assert!(is_redeemed_highlight(Some("highlighted-message")));
        assert!(is_redeemed_highlight(Some(
            "gigantified-emote-message;highlighted-message"
        )));
        assert!(!is_redeemed_highlight(Some("gigantified-emote-message")));
        assert!(!is_redeemed_highlight(None));

        let decide = |redeemed_highlight, redeem_reward_id, account_name_mention| {
            decide_privmsg_highlight(
                PrivmsgHighlightSignals {
                    blacklisted_sender: false,
                    account_name_mention,
                    own_sender: false,
                    participated_thread_username: None,
                    filter_matched_text: None,
                    filter_highlighted: false,
                    cheer: false,
                    first_message: false,
                    returning_chatter: false,
                    elevated: false,
                    redeem_reward_id,
                    redeemed_highlight,
                    similar_dim_candidate: false,
                },
                None,
                None,
                |_| None,
            )
            .highlight_type
        };
        assert_eq!(decide(false, None, false), None);
        assert_eq!(decide(true, None, false), Some(redeemed_highlight_type()));
        assert_eq!(decide(true, None, true), Some(HighlightType::Mention));
        assert!(matches!(
            decide(true, Some("reward-1"), false),
            Some(HighlightType::ChannelPointRedeem { reward_id, .. }) if reward_id == "reward-1"
        ));
    }

    #[test]
    fn a_rule_sound_file_replaces_the_mention_sound_while_it_can_play() {
        let effects = HighlightRuleEffects {
            show_in_mentions: false,
            play_sound: true,
            alert: true,
            sound_path: Some("ding.wav".to_string()),
        };
        let mut mention = decision(true, Some(effects.clone()), Some(SoundEventType::Mention));
        assert_eq!(
            mention.sound(),
            Some(PrivmsgHighlightSound::RuleFile("ding.wav"))
        );
        assert!(mention.sound_is_mention());
        assert_eq!(mention.alert(), PrivmsgHighlightAlert::Mention);
        mention.rule_file_plays = false;
        assert_eq!(
            mention.sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Mention))
        );

        let rule = decision(false, Some(effects), Some(SoundEventType::Phrase));
        assert_eq!(
            rule.sound(),
            Some(PrivmsgHighlightSound::RuleFile("ding.wav"))
        );
        assert!(!rule.sound_is_mention());
        assert_eq!(rule.alert(), PrivmsgHighlightAlert::Rule);
    }

    #[test]
    fn rule_sound_without_a_file_uses_the_highlight_sound() {
        let effects = HighlightRuleEffects {
            show_in_mentions: false,
            play_sound: true,
            alert: false,
            sound_path: None,
        };
        let rule = decision(false, Some(effects), Some(SoundEventType::Phrase));
        assert_eq!(
            rule.sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Phrase))
        );
        assert_eq!(rule.alert(), PrivmsgHighlightAlert::None);
        assert_eq!(decision(false, None, None).sound(), None);
    }

    fn highlight_rule(
        target: HighlightRuleTarget,
        pattern: &str,
    ) -> crate::backend::settings::HighlightRule {
        crate::backend::settings::HighlightRule {
            id: pattern.to_string(),
            target,
            pattern: pattern.to_string(),
            regex: false,
            case_sensitive: false,
            show_in_mentions: false,
            play_sound: false,
            alert: false,
            sound_path: None,
            enabled: true,
            color: None,
        }
    }

    fn signals(mention: bool) -> PrivmsgHighlightSignals<'static> {
        PrivmsgHighlightSignals {
            blacklisted_sender: false,
            account_name_mention: mention,
            own_sender: false,
            participated_thread_username: None,
            filter_matched_text: None,
            filter_highlighted: false,
            cheer: false,
            first_message: false,
            returning_chatter: false,
            elevated: false,
            redeem_reward_id: None,
            redeemed_highlight: false,
            similar_dim_candidate: false,
        }
    }

    /// Decide for a message from `friend` that says "hello", with `rules`
    /// matched the way ingress matches them.
    fn decide(
        rules: &[crate::backend::settings::HighlightRule],
        signals: PrivmsgHighlightSignals<'_>,
    ) -> PrivmsgHighlightDecision {
        let set = crate::backend::settings::HighlightRuleSet::from_rules(rules);
        let badges = [Arc::from("vip/1")];
        let matched = |targets: &[HighlightRuleTarget]| {
            set.match_for_targets("hello", "friend", &badges, targets, false)
        };
        decide_privmsg_highlight(
            signals,
            matched(&CUSTOM_RULE_TARGETS).as_ref(),
            matched(&CUSTOM_BADGE_TARGETS).as_ref(),
            |targets| set.effects_for_targets("hello", "friend", &badges, targets, false),
        )
    }

    fn in_mentions(decision: &PrivmsgHighlightDecision) -> bool {
        privmsg_shows_in_mentions(
            decision.highlighted,
            decision.highlight_type.as_ref(),
            decision.rule_effects.as_ref(),
        )
    }

    #[test]
    fn matching_rules_keep_their_effects_whichever_highlight_wins() {
        use crate::backend::settings::set_builtin_highlight_enabled;

        let _switches = SWITCHES.lock().unwrap_or_else(|error| error.into_inner());

        let phrase = highlight_rule(HighlightRuleTarget::Phrase, "hello");
        let mut friend = highlight_rule(HighlightRuleTarget::User, "friend");
        friend.show_in_mentions = true;
        friend.play_sound = true;
        friend.alert = true;
        friend.sound_path = Some("friend.wav".to_string());
        let rules = [phrase.clone(), friend.clone()];

        // The phrase rule colors the row; the user rule still sounds, alerts
        // and sends it to Activity.
        let decision = decide(&rules, signals(false));
        assert!(matches!(
            decision.highlight_type,
            Some(HighlightType::CustomPhrase { .. })
        ));
        assert!(in_mentions(&decision));
        assert_eq!(
            decision.sound(),
            Some(PrivmsgHighlightSound::RuleFile("friend.wav"))
        );
        assert_eq!(decision.alert(), PrivmsgHighlightAlert::Rule);
        assert!(!in_mentions(&decide(
            std::slice::from_ref(&phrase),
            signals(false)
        )));

        // A mention plays the friend's file only while the Phrase sound, which
        // rule files need, is on.
        SOUND_STORE.set_event_enabled(SoundEventType::Phrase, true);
        let decision = decide(&rules, signals(true));
        assert_eq!(decision.highlight_type, Some(HighlightType::Mention));
        assert_eq!(
            decision.sound(),
            Some(PrivmsgHighlightSound::RuleFile("friend.wav"))
        );
        assert_eq!(decision.alert(), PrivmsgHighlightAlert::Mention);
        SOUND_STORE.set_event_enabled(SoundEventType::Phrase, false);
        assert_eq!(
            decide(&rules, signals(true)).sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Mention))
        );

        // A rule that plays no file falls back to the Phrase sound when the
        // shown highlight has none, and a silent rule silences only itself.
        friend.sound_path = None;
        let mut elevated = signals(false);
        elevated.elevated = true;
        let decision = decide(&[friend.clone()], elevated);
        assert_eq!(decision.highlight_type, Some(HighlightType::Elevated));
        assert_eq!(
            decision.sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Phrase))
        );
        assert_eq!(decide(&[phrase], signals(false)).sound(), None);

        // A badge rule that lost to a phrase rule keeps its effects too.
        let mut badge = highlight_rule(HighlightRuleTarget::Badge, "vip");
        badge.alert = true;
        let with_badge = [rules[0].clone(), badge];
        assert_eq!(
            decide(&with_badge, signals(false)).alert(),
            PrivmsgHighlightAlert::Rule
        );
        let badge_only = |targets: &[HighlightRuleTarget]| targets == CUSTOM_BADGE_TARGETS;
        assert!(custom_rule_highlights(badge_only));
        assert!(!custom_rule_highlights(|_| false));
        set_builtin_highlight_enabled("custom_badge", false);
        assert!(!custom_rule_highlights(badge_only));
        assert_eq!(
            decide(&with_badge, signals(false)).alert(),
            PrivmsgHighlightAlert::None
        );
        set_builtin_highlight_enabled("custom_badge", true);

        // Switched-off custom rules have no effects either.
        set_builtin_highlight_enabled("custom_rule", false);
        let decision = decide(&rules, signals(true));
        assert_eq!(decision.rule_effects, None);
        assert_eq!(decision.alert(), PrivmsgHighlightAlert::Mention);
        assert_eq!(
            decision.sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Mention))
        );
        let decision = decide(&rules, signals(false));
        assert_eq!(decision.sound(), None);
        assert!(!in_mentions(&decision));
        set_builtin_highlight_enabled("custom_rule", true);
    }

    #[test]
    fn a_rule_file_never_silences_another_highlights_sound() {
        let _switches = SWITCHES.lock().unwrap_or_else(|error| error.into_inner());

        let mut badge = highlight_rule(HighlightRuleTarget::Badge, "vip");
        badge.play_sound = true;
        badge.sound_path = Some("vip.wav".to_string());
        let rules = [badge];
        let file = Some(PrivmsgHighlightSound::RuleFile("vip.wav"));
        let thread_reply = || PrivmsgHighlightSignals {
            participated_thread_username: Some("me"),
            ..signals(false)
        };
        let filtered = || PrivmsgHighlightSignals {
            filter_highlighted: true,
            ..signals(false)
        };

        // With the Phrase sound off the file cannot play, so a highlight that
        // beat the rule keeps its own sound.
        SOUND_STORE.set_event_enabled(SoundEventType::Phrase, false);
        let reply = decide(&rules, thread_reply());
        assert!(matches!(
            reply.highlight_type,
            Some(HighlightType::ParticipatedReply { .. })
        ));
        assert!(!reply.highlighted);
        assert_eq!(
            reply.sound(),
            Some(PrivmsgHighlightSound::Event(SoundEventType::Mention))
        );
        assert_eq!(
            decide(&rules, filtered()).sound(),
            Some(PrivmsgHighlightSound::Event(
                SoundEventType::HighlightedMessage
            ))
        );
        assert_eq!(decide(&rules, signals(false)).sound(), file);

        // With it on the file plays, and counts as a mention sound only where
        // it stands in for one.
        SOUND_STORE.set_event_enabled(SoundEventType::Phrase, true);
        let reply = decide(&rules, thread_reply());
        assert_eq!(reply.sound(), file);
        assert!(reply.sound_is_mention());
        let filtered = decide(&rules, filtered());
        assert_eq!(filtered.sound(), file);
        assert!(!filtered.sound_is_mention());
        assert!(!decide(&rules, signals(false)).sound_is_mention());
        SOUND_STORE.set_event_enabled(SoundEventType::Phrase, false);
    }

    /// The tester runs the draft rules it is given against one sample.
    #[test]
    fn a_filter_rule_reading_flags_highlighted_sees_the_other_rules() {
        let _switches = SWITCHES.lock().unwrap_or_else(|error| error.into_inner());
        let mut filter = highlight_rule(HighlightRuleTarget::Filter, "flags.highlighted");
        filter.alert = true;
        let mut badge = highlight_rule(HighlightRuleTarget::Badge, "vip");
        let sample = |rules: Vec<crate::backend::settings::HighlightRule>| HighlightSample {
            message: "unrelated".to_string(),
            sender_login: "someone".to_string(),
            badges: vec!["vip".to_string()],
            channel: "channel".to_string(),
            sent_by_me: false,
            rules: Some(rules),
        };
        let highlight = |rules| test_highlight_sample(&sample(rules)).highlight_type;

        assert_eq!(highlight(vec![filter.clone()]), None);
        badge.enabled = false;
        assert_eq!(highlight(vec![filter.clone(), badge.clone()]), None);
        badge.enabled = true;
        assert!(matches!(
            highlight(vec![filter, badge]),
            Some(HighlightType::CustomPhrase { .. })
        ));
    }
}
