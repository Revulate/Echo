//! Filter and highlight evaluation of a chat message, shared by live chat and
//! message history so the same message gets the same answer on both paths.

use super::*;
use echo_core::message::{FilterFacts, NoticeKind, RareFilterFacts};
use twitch_irc::message::IRCTags;

/// Where a message under evaluation came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MessageSource {
    Live,
    /// A row of the recent-messages service. What only live chat knows (see
    /// [`history_knows_variable`]) never hides it.
    History,
    /// Typed into `/fakemsg`: always shown.
    Fake,
}

/// Whether a filter variable is known for a row of the recent-messages
/// service. The others depend on the moment the message was sent: similarity
/// to the rows around it, a monitoring notice, the stream and the browser.
/// Third-party badge catalogs may still be loading when a channel opens.
fn history_knows_variable(name: &str) -> bool {
    !matches!(
        name,
        "flags.similar"
            | "flags.monitored"
            | "channel.live"
            | "channel.watching"
            | "author.external_badges"
            | "author.external_badge"
    )
}

/// Badges as `name/version` keys.
type BadgeKeys = smallvec::SmallVec<[Arc<str>; 4]>;

/// The Twitch badges of a sender, from the `badges`, `source-badges` and
/// `badge-info` tags.
pub(crate) struct SenderBadges<'a> {
    own: smallvec::SmallVec<[(&'a str, &'a str); 4]>,
    source: smallvec::SmallVec<[(&'a str, &'a str); 4]>,
    /// Months subscribed.
    sub_length: Option<u32>,
}

impl<'a> SenderBadges<'a> {
    pub(crate) fn read(tags: &'a IRCTags) -> Self {
        let pairs = |key: &str| -> smallvec::SmallVec<[(&'a str, &'a str); 4]> {
            tag(tags, key)
                .into_iter()
                .flat_map(|raw| raw.split(','))
                .filter_map(|entry| {
                    let (name, version) = entry.split_once('/')?;
                    let name = name.trim();
                    (!name.is_empty()).then_some((name, version.trim()))
                })
                .collect()
        };
        let badge_info = pairs("badge-info");
        Self {
            own: pairs("badges"),
            source: pairs("source-badges"),
            sub_length: ["subscriber", "founder"]
                .iter()
                .find_map(|wanted| badge_info.iter().find(|(name, _)| name == wanted))
                .and_then(|(_, months)| months.parse().ok()),
        }
    }

    /// The sender's badges in this channel as `name/version` keys.
    fn keys(&self) -> BadgeKeys {
        self.own
            .iter()
            .map(|(name, version)| format_badge(name, version))
            .collect()
    }

    /// Every `name/version` key a badge highlight rule can match: the sender's
    /// `own` keys, as [`Self::keys`] built them, and the source channel's.
    fn highlight_keys(&self, own: &BadgeKeys) -> BadgeKeys {
        let mut keys = own.clone();
        for (name, version) in &self.source {
            if !self.own.contains(&(*name, *version)) {
                keys.push(format_badge(name, version));
            }
        }
        keys
    }

    fn names(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.own.iter().chain(&self.source).map(|&(name, _)| name)
    }

    fn sub_months(&self) -> u16 {
        self.sub_length
            .map_or(0, |months| months.try_into().unwrap_or(u16::MAX))
    }

    /// The badges only a Shared Chat partner's channel gave the sender.
    fn source_names(&self) -> Vec<String> {
        self.source
            .iter()
            .filter(|(name, _)| !self.own.iter().any(|(own, _)| own == name))
            .map(|(name, _)| name.to_string())
            .collect()
    }
}

/// What the tags of a PRIVMSG say about it.
pub(crate) struct PrivmsgTagFacts<'a> {
    pub(crate) badges: SenderBadges<'a>,
    /// The keys of `badges` in this channel, which the row shows.
    pub(crate) badge_keys: BadgeKeys,
    pub(crate) bits_amount: u32,
    /// Channel point custom reward attached to the message, or empty.
    pub(crate) reward_id: &'a str,
    /// Sent with Twitch's built-in "Highlight My Message" redemption.
    pub(crate) redeemed_highlight: bool,
    pub(crate) is_first_msg: bool,
    pub(crate) is_returning_chatter: bool,
    pub(crate) is_elevated_message: bool,
    pub(crate) is_hype_chat: bool,
    pub(crate) is_shared_chat: bool,
}

impl<'a> PrivmsgTagFacts<'a> {
    pub(crate) fn read(tags: &'a IRCTags) -> Self {
        let badges = SenderBadges::read(tags);
        Self {
            badge_keys: badges.keys(),
            badges,
            bits_amount: tag(tags, "bits")
                .and_then(|value| value.parse().ok())
                .unwrap_or(0),
            reward_id: tag(tags, "custom-reward-id").unwrap_or_default(),
            redeemed_highlight: is_redeemed_highlight(tag(tags, "msg-id")),
            is_first_msg: tag(tags, "first-msg") == Some("1"),
            is_returning_chatter: tag(tags, "returning-chatter") == Some("1"),
            is_elevated_message: tag(tags, "elevated-msg")
                .or_else(|| tag(tags, "elevated-message"))
                .or_else(|| tag(tags, "elevated"))
                .is_some_and(|value| matches!(value, "1" | "true" | "TRUE")),
            is_hype_chat: tags
                .0
                .keys()
                .any(|key| key.starts_with("pinned-chat-paid-")),
            is_shared_chat: tag(tags, "source-room-id")
                .is_some_and(|source_id| Some(source_id) != tag(tags, "room-id")),
        }
    }
}

/// How a message relates to the signed-in account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AccountRelation {
    pub(crate) own_sender: bool,
    /// Names the account, or replies to one of its messages. Your own messages
    /// never mention you.
    pub(crate) mentions_user: bool,
    /// Replies to someone else in a thread the account follows.
    pub(crate) participated_thread: bool,
}

impl AccountRelation {
    /// `text` is the message before Replace rules, without the reply mention.
    /// A thread the account joins with this message, or is answered in, is
    /// followed from here on.
    pub(crate) fn read(
        channel: &str,
        text: &str,
        sender_login: &str,
        reply: Option<&ReplyInfo>,
        tags: &IRCTags,
        username: &str,
    ) -> Self {
        if username.is_empty() {
            return Self::default();
        }
        let own_sender = sender_login.eq_ignore_ascii_case(username);
        let replies_to_user =
            reply.is_some_and(|reply| reply.parent_user_login.eq_ignore_ascii_case(username));
        if let Some(reply) = reply.filter(|_| own_sender || replies_to_user) {
            follow_joined_thread(channel, reply.root_id());
        }
        if own_sender {
            return Self {
                own_sender,
                ..Self::default()
            };
        }
        let participated_thread = !replies_to_user
            && reply.is_some_and(|reply| {
                thread_reply_is_followed(channel, reply.root_id(), || {
                    tag(tags, "reply-thread-parent-user-login")
                        .is_some_and(|login| login.eq_ignore_ascii_case(username))
                        || reply_thread_has_current_user_participation(channel, reply, username)
                })
            });
        Self {
            own_sender,
            mentions_user: replies_to_user || contains_account_mention(text, username),
            participated_thread,
        }
    }
}

/// A PRIVMSG as the filters and highlight rules see it.
pub(crate) struct PrivmsgFacts<'a, 't> {
    pub(crate) source: MessageSource,
    pub(crate) tags: &'a PrivmsgTagFacts<'t>,
    pub(crate) channel: &'a str,
    pub(crate) sender_login: &'a str,
    pub(crate) sender_user_id: &'a str,
    /// The text shown, after Replace rules.
    pub(crate) content: &'a str,
    pub(crate) color: Option<&'a str>,
    pub(crate) username: &'a str,
    pub(crate) relation: AccountRelation,
    pub(crate) is_action: bool,
    pub(crate) is_reply: bool,
    pub(crate) is_similar: bool,
    pub(crate) is_monitored: bool,
}

/// What the filters and highlight rules decided about a message they show.
pub(crate) struct PrivmsgOutcome {
    pub(crate) highlight: PrivmsgHighlightDecision,
    /// The message joins Activity Mentions.
    pub(crate) in_mentions: bool,
    /// What the row keeps for the filters of a split.
    pub(crate) filter_facts: FilterFacts,
}

/// A PRIVMSG with its filters evaluated, ready for the highlight decision.
pub(crate) struct PrivmsgRules<'a, 't> {
    facts: PrivmsgFacts<'a, 't>,
    blacklisted_sender: bool,
    badge_keys: BadgeKeys,
    /// Built only when a filter or a filter highlight rule reads it.
    filter_ctx: Option<TestContext>,
    filters: PrivmsgFilterOutcome,
}

impl<'a, 't> PrivmsgRules<'a, 't> {
    pub(crate) fn run_filters(facts: PrivmsgFacts<'a, 't>) -> Self {
        let blacklisted_sender =
            crate::backend::settings::is_highlight_blacklisted_user(facts.sender_login);
        let badge_keys = if blacklisted_sender {
            BadgeKeys::new()
        } else {
            facts.tags.badges.highlight_keys(&facts.tags.badge_keys)
        };
        let exclude_from_filters = facts.relation.own_sender
            && crate::backend::settings::get_exclude_user_messages_from_filter();
        let run_filters = !exclude_from_filters && FILTER_STORE.has_enabled_rules();
        let rule_variables = (!blacklisted_sender)
            .then(crate::backend::settings::filter_highlight_variables)
            .flatten();
        let filter_ctx = (run_filters || rule_variables.is_some()).then(|| {
            let mut costly = rule_variables.unwrap_or_default();
            if run_filters {
                costly = costly.union(FILTER_STORE.costly_variables());
            }
            privmsg_filter_context(&facts, blacklisted_sender, &badge_keys, costly)
        });
        let filters = match filter_ctx.as_ref().filter(|_| run_filters) {
            Some(ctx) => fold_privmsg_filter_results(&if facts.source == MessageSource::History {
                FILTER_STORE.test_message_knowing(ctx, history_knows_variable)
            } else {
                FILTER_STORE.test_message(ctx)
            }),
            None => PrivmsgFilterOutcome::default(),
        };
        Self {
            facts,
            blacklisted_sender,
            badge_keys,
            filter_ctx,
            filters,
        }
    }

    /// A filter hides the message.
    pub(crate) fn hidden(&self) -> bool {
        self.filters.hide && self.facts.source != MessageSource::Fake
    }

    /// The highlight and what follows from it.
    pub(crate) fn decide_highlight(self, dim_similar_messages: bool) -> PrivmsgOutcome {
        let facts = &self.facts;
        let matched_rule = |targets: &[HighlightRuleTarget]| {
            (!self.blacklisted_sender)
                .then(|| {
                    crate::backend::settings::match_highlight_rule_for_targets_with_context(
                        facts.content,
                        facts.sender_login,
                        &self.badge_keys,
                        targets,
                        self.filter_ctx.as_ref(),
                    )
                })
                .flatten()
        };
        let matched_configured_highlight = matched_rule(&CUSTOM_RULE_TARGETS);
        let matched_configured_badge_highlight = matched_rule(&CUSTOM_BADGE_TARGETS);
        let decision = decide_privmsg_highlight(
            PrivmsgHighlightSignals {
                blacklisted_sender: self.blacklisted_sender,
                account_name_mention: facts.relation.mentions_user,
                own_sender: facts.relation.own_sender,
                participated_thread_username: facts
                    .relation
                    .participated_thread
                    .then_some(facts.username),
                filter_matched_text: self.filters.matched_text,
                filter_highlighted: self.filters.highlighted,
                cheer: facts.tags.bits_amount > 0,
                first_message: facts.tags.is_first_msg,
                returning_chatter: facts.tags.is_returning_chatter,
                elevated: facts.tags.is_elevated_message || facts.tags.is_hype_chat,
                redeem_reward_id: (!facts.tags.reward_id.is_empty())
                    .then_some(facts.tags.reward_id),
                redeemed_highlight: facts.tags.redeemed_highlight,
                similar_dim_candidate: facts.is_similar && dim_similar_messages,
            },
            matched_configured_highlight.as_ref(),
            matched_configured_badge_highlight.as_ref(),
            |targets| {
                crate::backend::settings::match_highlight_rule_effects_for_targets_with_context(
                    facts.content,
                    facts.sender_login,
                    &self.badge_keys,
                    targets,
                    self.filter_ctx.as_ref(),
                )
            },
        );
        let in_mentions = privmsg_shows_in_mentions(
            is_mention_highlight(self.blacklisted_sender, facts.relation.mentions_user),
            decision.highlight_type.as_ref(),
            decision.rule_effects.as_ref(),
        );
        let is_builtin_on = crate::backend::settings::is_builtin_highlight_enabled;
        let is_highlighted =
            is_mention_highlight(self.blacklisted_sender, facts.relation.mentions_user)
                || (!self.blacklisted_sender
                    && facts.relation.participated_thread
                    && is_builtin_on("thread"))
                || (matched_configured_highlight.is_some() && is_builtin_on("custom_rule"))
                || (matched_configured_badge_highlight.is_some() && is_builtin_on("custom_badge"));
        let filter_facts = FilterFacts {
            notice_bits: 0,
            sub_months: facts.tags.badges.sub_months(),
            notice: NoticeKind::None,
            is_highlighted,
            is_similar: facts.is_similar,
            is_returning_chatter: facts.tags.is_returning_chatter,
            is_points_redeemed: facts.tags.redeemed_highlight || !facts.tags.reward_id.is_empty(),
            rare: RareFilterFacts {
                reward_id: facts.tags.reward_id.to_string(),
                hidden_badges: facts.tags.badges.source_names(),
            }
            .stored(),
        };
        PrivmsgOutcome {
            highlight: decision,
            in_mentions,
            filter_facts,
        }
    }
}

fn privmsg_filter_context(
    facts: &PrivmsgFacts<'_, '_>,
    blacklisted_sender: bool,
    badge_keys: &[Arc<str>],
    costly: crate::backend::filters::CostlyVariables,
) -> TestContext {
    let tags = facts.tags;
    let is_highlighted = is_mention_highlight(blacklisted_sender, facts.relation.mentions_user)
        || (costly.highlighted
            && !blacklisted_sender
            && ((facts.relation.participated_thread
                && crate::backend::settings::is_builtin_highlight_enabled("thread"))
                || custom_rule_highlights(|targets| {
                    crate::backend::settings::match_highlight_rule_for_targets(
                        facts.content,
                        facts.sender_login,
                        badge_keys,
                        targets,
                    )
                    .is_some()
                })));
    let external_badges = if costly.external_badges {
        TWITCH_BADGE_CACHE.external_badges_for_filter(
            facts.channel,
            facts.sender_login,
            Some(facts.sender_user_id),
        )
    } else {
        Vec::new()
    };
    let is_reward_message = !tags.reward_id.is_empty();
    TestContext {
        content: facts.content.to_string(),
        author: facts.sender_login.to_string(),
        author_login: facts.sender_login.to_string(),
        author_user_id: facts.sender_user_id.to_string(),
        author_color: facts.color.map(str::to_string),
        badges: badge_names_for_filter(tags.badges.names()),
        external_badges,
        channel_name: facts.channel.to_string(),
        bits_amount: tags.bits_amount,
        reward_id: tags.reward_id.to_string(),
        sub_length: tags.badges.sub_length,
        is_sub: tags.badges.names().any(is_subscriber_badge_name),
        is_first_msg: tags.is_first_msg,
        is_returning_chatter: tags.is_returning_chatter,
        is_action: facts.is_action,
        is_reply: facts.is_reply,
        is_highlighted,
        is_cheer: tags.bits_amount > 0,
        is_shared_chat: tags.is_shared_chat,
        is_similar: facts.is_similar,
        is_points_redeemed: is_reward_message || tags.redeemed_highlight,
        is_reward_message,
        is_elevated_message: tags.is_elevated_message,
        is_hype_chat: tags.is_hype_chat,
        is_monitored: facts.is_monitored,
        channel_watching: crate::backend::browser_watching::is_current_channel(facts.channel),
        channel_live: crate::backend::bridge::get_cached_channel_live_status(facts.channel),
        ..Default::default()
    }
}

/// A USERNOTICE as the filters see it.
pub(crate) struct UsernoticeFacts<'a> {
    pub(crate) source: MessageSource,
    pub(crate) tags: &'a IRCTags,
    pub(crate) channel: &'a str,
    pub(crate) sender_login: &'a str,
    pub(crate) sender_user_id: &'a str,
    pub(crate) color: Option<&'a str>,
    /// Twitch's notice text.
    pub(crate) system_text: Option<&'a str>,
    /// What the user wrote with it.
    pub(crate) authored_text: Option<&'a str>,
    pub(crate) highlight_type: Option<&'a HighlightType>,
    /// Mirrored from a Shared Chat partner's channel.
    pub(crate) is_shared_chat: bool,
}

/// Twitch's notice text of a USERNOTICE. `notice_id` is its resolved id, since
/// a notice mirrored by Shared Chat carries another `msg-id`.
pub(crate) fn usernotice_system_text<'a>(notice_id: &str, tags: &'a IRCTags) -> Option<&'a str> {
    tag(tags, "system-msg")
        .filter(|text| !text.trim().is_empty())
        .or_else(|| (notice_id == "announcement").then_some("Announcement"))
}

pub(crate) fn run_usernotice_filters(facts: &UsernoticeFacts<'_>) -> PrivmsgFilterOutcome {
    if !FILTER_STORE.has_enabled_rules() {
        return PrivmsgFilterOutcome::default();
    }
    let badges = SenderBadges::read(facts.tags);
    let external_badges = if FILTER_STORE.costly_variables().external_badges {
        TWITCH_BADGE_CACHE.external_badges_for_filter(
            facts.channel,
            facts.sender_login,
            Some(facts.sender_user_id),
        )
    } else {
        Vec::new()
    };
    let highlight_type = facts.highlight_type;
    let ctx = TestContext {
        content: [facts.system_text, facts.authored_text]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" "),
        author: facts.sender_login.to_string(),
        author_login: facts.sender_login.to_string(),
        author_user_id: facts.sender_user_id.to_string(),
        author_color: facts.color.map(str::to_string),
        badges: badge_names_for_filter(badges.names()),
        external_badges,
        channel_name: facts.channel.to_string(),
        bits_amount: tag(facts.tags, "msg-param-threshold")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        sub_length: badges.sub_length,
        is_sub: badges.names().any(is_subscriber_badge_name),
        is_announcement: matches!(highlight_type, Some(HighlightType::Announcement { .. })),
        is_system: facts.authored_text.is_none(),
        is_highlighted: highlight_type.is_some(),
        is_cheer: matches!(highlight_type, Some(HighlightType::BitsBadge)),
        is_sub_message: matches!(highlight_type, Some(HighlightType::Subscription)),
        is_watch_streak: matches!(highlight_type, Some(HighlightType::WatchStreak)),
        is_shared_chat: facts.is_shared_chat,
        channel_watching: crate::backend::browser_watching::is_current_channel(facts.channel),
        channel_live: crate::backend::bridge::get_cached_channel_live_status(facts.channel),
        ..Default::default()
    };
    fold_privmsg_filter_results(&if facts.source == MessageSource::History {
        FILTER_STORE.test_message_knowing(&ctx, history_knows_variable)
    } else {
        FILTER_STORE.test_message(&ctx)
    })
}

/// What the rows of a USERNOTICE keep for the filters of a split. The row with
/// Twitch's notice text shows no badges, so it keeps all their names.
pub(crate) fn usernotice_filter_facts(
    facts: &UsernoticeFacts<'_>,
    row_shows_badges: bool,
) -> FilterFacts {
    let badges = SenderBadges::read(facts.tags);
    FilterFacts {
        notice_bits: tag(facts.tags, "msg-param-threshold")
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
        sub_months: badges.sub_months(),
        notice: match facts.highlight_type {
            Some(HighlightType::Subscription) => NoticeKind::Subscription,
            Some(HighlightType::WatchStreak) => NoticeKind::WatchStreak,
            Some(HighlightType::Announcement { .. }) => NoticeKind::Announcement,
            Some(HighlightType::BitsBadge) => NoticeKind::BitsBadge,
            _ => NoticeKind::Other,
        },
        is_highlighted: facts.highlight_type.is_some(),
        rare: RareFilterFacts {
            reward_id: String::new(),
            hidden_badges: if row_shows_badges {
                badges.source_names()
            } else {
                badges.names().map(str::to_string).collect()
            },
        }
        .stored(),
        ..Default::default()
    }
}

/// The highlight a USERNOTICE row shows: its own when that kind is on, else a
/// highlighting filter's.
pub(crate) fn shown_usernotice_highlight(
    highlight_type: Option<HighlightType>,
    filters: PrivmsgFilterOutcome,
) -> Option<HighlightType> {
    use crate::backend::settings::is_builtin_highlight_enabled;

    let enabled = highlight_type.filter(|highlight| {
        is_builtin_highlight_enabled(crate::backend::highlight_decision::highlight_switch(
            highlight,
        ))
    });
    if enabled.is_some() || !is_builtin_highlight_enabled("filter") {
        return enabled;
    }
    filters
        .matched_text
        .map(|pattern| HighlightType::Phrase { pattern })
        .or_else(|| {
            filters
                .highlighted
                .then_some(HighlightType::HighlightedMessage)
        })
}

/// A stored row as the filters of a split see it: the answer
/// [`privmsg_filter_context`] and [`run_usernotice_filters`] had when the
/// message arrived, except for what depends on the moment (the stream and the
/// browser). Rows read back from the disk cache lack their [`FilterFacts`].
pub(crate) fn row_filter_context(
    message: &ChatMessage,
    costly: crate::backend::filters::CostlyVariables,
) -> TestContext {
    let flags = &message.flags;
    let facts = &flags.filter_facts;
    let rare = facts.rare.as_deref();
    let channel = message.channel.trim_start_matches('#');
    let shown = flags.highlight_type.as_ref();
    let external_badges = if costly.external_badges && !flags.is_system {
        TWITCH_BADGE_CACHE.external_badges_for_filter(
            channel,
            &message.sender,
            message.user_id.as_deref(),
        )
    } else {
        Vec::new()
    };
    let badges = badge_names_for_filter(
        message
            .badges
            .iter()
            .map(|badge| {
                badge
                    .split_once('/')
                    .map_or(badge.as_ref(), |(name, _)| name)
            })
            .chain(
                rare.iter()
                    .flat_map(|rare| rare.hidden_badges.iter().map(String::as_str)),
            ),
    );
    let redeemed = matches!(shown, Some(HighlightType::ChannelPointRedeem { .. }));
    let reward_id = rare
        .map(|rare| rare.reward_id.as_str())
        .filter(|id| !id.is_empty())
        .or(match shown {
            Some(HighlightType::ChannelPointRedeem { reward_id, .. }) if flags.is_system => {
                Some(reward_id.as_str())
            }
            _ => None,
        })
        .unwrap_or_default();
    TestContext {
        content: message.content.to_string(),
        author: message.sender.to_string(),
        author_login: message.sender.to_string(),
        author_user_id: message.user_id.as_deref().unwrap_or_default().to_string(),
        author_color: message.color.as_deref().map(str::to_string),
        is_sub: badges.iter().any(|name| is_subscriber_badge_name(name)),
        badges,
        external_badges,
        channel_name: channel.to_string(),
        bits_amount: flags.bits.max(facts.notice_bits),
        reward_id: reward_id.to_string(),
        sub_length: (facts.sub_months > 0).then_some(facts.sub_months.into()),
        is_first_msg: flags.is_first_message,
        is_returning_chatter: facts.is_returning_chatter
            || matches!(shown, Some(HighlightType::ReturningChatter)),
        is_action: flags.is_action,
        is_reply: message.reply.is_some(),
        is_whisper: crate::backend::whispers::is_whispers_channel(channel),
        is_announcement: facts.notice == NoticeKind::Announcement
            || matches!(shown, Some(HighlightType::Announcement { .. })),
        is_system: flags.is_system,
        is_highlighted: facts.is_highlighted || shown.is_some_and(shows_rule_highlight),
        is_cheer: flags.bits > 0 || facts.notice == NoticeKind::BitsBadge,
        is_shared_chat: flags.is_shared_chat,
        is_automod: flags.is_automod,
        is_points_redeemed: facts.is_points_redeemed || redeemed,
        is_reward_message: !reward_id.is_empty() && !flags.is_system,
        is_restricted: flags.is_restricted,
        is_monitored: flags.is_monitored,
        is_sub_message: facts.notice == NoticeKind::Subscription
            || matches!(shown, Some(HighlightType::Subscription)),
        is_elevated_message: flags.is_elevated_message,
        is_hype_chat: flags.is_hype_chat,
        is_similar: facts.is_similar || flags.is_similar,
        is_watch_streak: facts.notice == NoticeKind::WatchStreak
            || matches!(shown, Some(HighlightType::WatchStreak)),
        channel_watching: crate::backend::browser_watching::is_current_channel(channel),
        channel_live: crate::backend::bridge::get_cached_channel_live_status(channel),
        ..Default::default()
    }
}

/// Whether a row's highlight comes from a mention or a highlight rule, for
/// rows without [`FilterFacts`].
fn shows_rule_highlight(highlight: &HighlightType) -> bool {
    matches!(
        highlight,
        HighlightType::Whisper
            | HighlightType::Mention
            | HighlightType::User { .. }
            | HighlightType::ParticipatedReply { .. }
            | HighlightType::Badge { .. }
            | HighlightType::Phrase { .. }
            | HighlightType::HighlightedMessage
            | HighlightType::CustomPhrase { .. }
            | HighlightType::CustomUser { .. }
            | HighlightType::CustomBadge { .. }
    )
}

/// Drop rows of the disk cache that a filter hides. Rows are filtered before
/// they are saved, so this catches those saved before the rule existed. The
/// cache keeps only part of what a filter can read; a rule that reads anything
/// else never hides a row.
pub(crate) fn retain_cached_rows_filters_show(messages: &mut Vec<ChatMessage>, channel: &str) {
    if !FILTER_STORE.has_enabled_rules() {
        return;
    }
    let username = get_username_lowercase();
    let exclude_self =
        !username.is_empty() && crate::backend::settings::get_exclude_user_messages_from_filter();
    messages.retain(|message| {
        if message.flags.is_usernotice
            || (exclude_self && message.sender.eq_ignore_ascii_case(&username))
        {
            return true;
        }
        let results = FILTER_STORE
            .test_message_knowing(&cached_row_filter_context(message, channel), |name| {
                cached_row_knows_variable(message, name)
            });
        !fold_privmsg_filter_results(&results).hide
    });
}

fn cached_row_filter_context(message: &ChatMessage, channel: &str) -> TestContext {
    TestContext {
        content: message.content.to_string(),
        author: message.sender.to_string(),
        author_login: message.sender.to_string(),
        author_user_id: message
            .user_id
            .as_deref()
            .map(str::to_string)
            .unwrap_or_default(),
        author_color: message.color.as_deref().map(str::to_string),
        badges: badge_names_for_filter(message.badges.iter().map(|badge| {
            badge
                .split_once('/')
                .map_or(badge.as_ref(), |(name, _)| name)
        })),
        channel_name: channel.to_string(),
        is_action: message.flags.is_action,
        is_reply: message.reply.is_some(),
        ..Default::default()
    }
}

fn cached_row_knows_variable(message: &ChatMessage, name: &str) -> bool {
    match name {
        "message.content" | "message.text" | "message.length" | "author.user_id" | "author.id"
        | "author.color" | "author.no_color" | "channel.name" | "channel" | "flags.action"
        | "flags.reply" => true,
        // Rows saved by older versions hold the display name as the sender,
        // which is the login except for a localized name.
        "author.name" | "author.display_name" | "author.login" | "author.username" => {
            message.sender.is_ascii()
        }
        // The badges from a shared chat's source channel are not saved.
        "author.badges" | "author.badge" => message.emote_lookup_channel.is_none(),
        _ => false,
    }
}

fn tag<'a>(tags: &'a IRCTags, key: &str) -> Option<&'a str> {
    tags.0.get(key).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    /// The filters of a split read the row; it has to answer like the tags did
    /// when the message arrived.
    #[test]
    fn a_row_answers_filters_like_the_message_it_came_from() {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let channel = "row_filter_context";
        let line = |tags: &str, text: &str| {
            format!(
                "@color=#FF0000;display-name=Viewer;emotes=;id=m1;room-id=1;tmi-sent-ts=1700000000000;user-id=7;{tags} :viewer!viewer@viewer.tmi.twitch.tv PRIVMSG #{channel} :{text}"
            )
        };
        for (tags, text) in [
            (
                "badge-info=subscriber/14;badges=subscriber/12,vip/1;bits=250;first-msg=0;returning-chatter=1",
                "Cheer250 hi",
            ),
            (
                "badge-info=;badges=;custom-reward-id=reward-1;first-msg=1;returning-chatter=0",
                "my reward",
            ),
            (
                "badge-info=;badges=;msg-id=highlighted-message;source-room-id=2;source-badges=moderator/1",
                "from next door",
            ),
        ] {
            let raw = line(tags, text);
            let message = twitch_irc::message::IRCMessage::parse(&raw).expect("valid IRC line");
            let tag_facts = PrivmsgTagFacts::read(&message.tags);
            let facts = PrivmsgFacts {
                source: MessageSource::Fake,
                tags: &tag_facts,
                channel,
                sender_login: "viewer",
                sender_user_id: "7",
                content: text,
                color: Some("#FF0000"),
                username: "",
                relation: AccountRelation::default(),
                is_action: false,
                is_reply: false,
                is_similar: false,
                is_monitored: false,
            };
            let arrived = privmsg_filter_context(&facts, false, &[], Default::default());
            let row = runtime
                .block_on(crate::backend::history::parse_raw_irc_message_for_channel(
                    &raw, channel,
                ))
                .expect("a chat row");
            assert_eq!(
                format!("{:?}", row_filter_context(&row, Default::default())),
                format!("{arrived:?}"),
                "{tags}"
            );
        }
    }

    #[test]
    fn the_notice_text_row_keeps_the_badges_it_does_not_show() {
        let raw = "@badge-info=subscriber/7;badges=subscriber/6;id=n1;login=viewer;msg-id=resub;system-msg=resub;source-badges=moderator/1 :tmi.twitch.tv USERNOTICE #alpha";
        let message = twitch_irc::message::IRCMessage::parse(raw).expect("valid IRC line");
        let facts = UsernoticeFacts {
            source: MessageSource::Live,
            tags: &message.tags,
            channel: "alpha",
            sender_login: "viewer",
            sender_user_id: "7",
            color: None,
            system_text: Some("resub"),
            authored_text: None,
            highlight_type: Some(&HighlightType::Subscription),
            is_shared_chat: false,
        };
        let hidden = |shows_badges| {
            let facts = usernotice_filter_facts(&facts, shows_badges);
            assert_eq!(facts.sub_months, 7);
            assert_eq!(facts.notice, NoticeKind::Subscription);
            facts.rare.expect("hidden badges").hidden_badges.clone()
        };
        assert_eq!(hidden(true), ["moderator"]);
        assert_eq!(hidden(false), ["subscriber", "moderator"]);
    }

    #[test]
    fn founders_count_as_subscribers_with_their_months() {
        let read = |badge_info: &str, badges: &str| {
            let tags = IRCTags(
                [("badge-info", badge_info), ("badges", badges)]
                    .into_iter()
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect(),
            );
            let badges = SenderBadges::read(&tags);
            (
                badges.sub_length,
                badges.names().any(is_subscriber_badge_name),
            )
        };
        assert_eq!(read("founder/14", "founder/0,premium/1"), (Some(14), true));
        assert_eq!(
            read("subscriber/7", "moderator/1,subscriber/6"),
            (Some(7), true)
        );
        assert_eq!(read("", "vip/1"), (None, false));
    }

    #[test]
    fn badge_rules_match_source_badges_the_row_does_not_show() {
        let tags = IRCTags(
            [
                ("badges", "vip/1,,broken"),
                ("source-badges", "vip/1, moderator/1"),
            ]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        );
        let badges = SenderBadges::read(&tags);
        let own = badges.keys();
        assert_eq!(own.as_slice(), ["vip/1".into()]);
        let keys = badges.highlight_keys(&own);
        assert_eq!(keys.as_slice(), ["vip/1".into(), "moderator/1".into()]);
        assert!(Arc::ptr_eq(&keys[0], &own[0]), "built once per message");
    }
}
