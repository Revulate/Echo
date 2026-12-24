use crate::badge_key::{badge_key_matches, badge_key_name, is_moderator_badge_key};
use crate::message::{ChatMessage, HighlightType, SystemMessageType};
use crate::search::SearchMessage;
use crate::slot::MessageSlot;
use std::borrow::Cow;

fn slot_search_text(message: &ChatMessage) -> Option<String> {
    if message.flags.is_system || message.slots.is_empty() {
        return None;
    }
    let text = message
        .slots
        .iter()
        .map(|slot| match slot {
            MessageSlot::Text(text) => text.to_string(),
            MessageSlot::Emote(emote) => emote.name.to_string(),
            MessageSlot::TwitchEmote { name, .. } => name.to_string(),
            MessageSlot::Url { url, .. } => url.to_string(),
            MessageSlot::Mention { username } => format!("@{username}"),
            MessageSlot::Emoji { emoji } => emoji.to_string(),
            MessageSlot::TwitchGif(gif) => gif.alt_text.to_string(),
            MessageSlot::Cheermote(cheer) => cheer.text.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ");
    (!text.trim().is_empty()).then_some(text)
}

impl SearchMessage for ChatMessage {
    fn content(&self) -> &str {
        &self.content
    }

    fn searchable_text(&self) -> Option<Cow<'_, str>> {
        slot_search_text(self).map(Cow::Owned)
    }

    fn sender(&self) -> &str {
        &self.sender
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn channel(&self) -> &str {
        &self.channel
    }

    fn has_link(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, MessageSlot::Url { .. }))
            || self.content.contains("http://")
            || self.content.contains("https://")
            || contains_ignore_ascii_case(&self.content, "www.")
    }

    fn has_emote(&self) -> bool {
        self.slots.iter().any(|slot| {
            matches!(
                slot,
                MessageSlot::Emote(_) | MessageSlot::TwitchEmote { .. }
            )
        })
    }

    fn has_emoji(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, MessageSlot::Emoji { .. }))
    }

    fn has_mention(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, MessageSlot::Mention { .. }))
    }

    fn has_any_badge(&self) -> bool {
        !self.badges.is_empty()
    }

    fn has_badge(&self, badge: &str) -> bool {
        self.badges
            .iter()
            .any(|stored| badge_key_matches(stored.as_ref(), badge))
    }

    fn client_origin(&self) -> Option<&str> {
        Some(self.flags.client_origin.as_str())
    }

    fn has_subtier(&self, tier: &str) -> bool {
        self.badges.iter().any(|stored| {
            let name = badge_key_name(stored.as_ref());
            let Some((_, value)) = stored.split_once('/').or_else(|| stored.split_once(':')) else {
                return false;
            };
            equals_ignore_ascii_case(name, "subscriber")
                && (equals_ignore_ascii_case(value, tier)
                    || match tier {
                        "1" => value.starts_with('1'),
                        "2" => value.starts_with('2'),
                        "3" => value.starts_with('3'),
                        _ => false,
                    })
        })
    }

    fn has_type(&self, value: &str) -> bool {
        match value {
            "action" => self.flags.is_action,
            "announcement" => {
                matches!(
                    self.flags.highlight_type,
                    Some(HighlightType::Announcement { .. })
                )
            }
            "automod" | "auto-mod" => {
                self.flags.is_automod
                    || (self.flags.is_system
                        && content_has_any(&self.content, &["automod", "auto mod"]))
            }
            "cheer-msg" | "cheer" | "bits" | "bits-badge" | "bitsbadgetier" => {
                self.flags.bits > 0
                    || matches!(self.flags.highlight_type, Some(HighlightType::BitsBadge))
                    || contains_cheer_token(&self.content)
            }
            "connection" | "connection-status" => matches!(
                self.flags.system_type,
                Some(SystemMessageType::ConnectionStatus { .. })
            ),
            "deleted" | "disabled" => {
                self.flags.is_deleted
                    || (self.flags.is_system
                        && contains_ignore_ascii_case(&self.content, "deleted"))
            }
            "error" => matches!(
                self.flags.system_type,
                Some(SystemMessageType::Error { .. })
            ),
            "first-msg" | "first-message" => {
                self.flags.is_first_message
                    || matches!(self.flags.highlight_type, Some(HighlightType::FirstMessage))
            }
            "highlight" | "highlighted" => is_highlighted_search_match(self),
            "elevated" | "elevated-msg" | "elevated-message" => self.flags.is_elevated_message,
            "hype-chat" | "hypechat" | "paid-pinned-chat" | "pinned-chat" => {
                self.flags.is_hype_chat
            }
            "hype-train" | "hypetrain" => {
                self.flags.is_system && contains_ignore_ascii_case(&self.content, "hype train")
            }
            "info" => matches!(self.flags.system_type, Some(SystemMessageType::Info)),
            "mention" => {
                self.has_mention()
                    || matches!(
                        self.flags.highlight_type,
                        Some(
                            HighlightType::Mention
                                | HighlightType::User { .. }
                                | HighlightType::CustomUser { .. }
                                | HighlightType::ParticipatedReply { .. }
                        )
                    )
            }
            "mod" | "moderator" => self
                .badges
                .iter()
                .any(|badge| is_moderator_badge_key(badge.as_ref())),
            "vip" => self.has_badge("vip"),
            "broadcaster" | "streamer" => self.has_badge("broadcaster"),
            "staff" | "admin" | "global-mod" => self.has_badge(value),
            "founder" => self.has_badge("founder"),
            "partner" => self.has_badge("partner"),
            "prime" | "premium" => self.has_badge("premium"),
            "turbo" => self.has_badge("turbo"),
            "artist" => self.has_badge("artist-badge") || self.has_badge("artist"),
            "reply" => self.reply.is_some(),
            "restricted" | "restricted-user" => self.flags.is_restricted,
            "raid" => {
                matches!(self.flags.highlight_type, Some(HighlightType::Raid))
                    || (self.flags.is_system && contains_ignore_ascii_case(&self.content, "raid"))
            }
            "phrase" | "phrase-highlight" => {
                matches!(
                    self.flags.highlight_type,
                    Some(HighlightType::Phrase { .. } | HighlightType::CustomPhrase { .. })
                )
            }
            "poll" => self.flags.is_system && contains_ignore_ascii_case(&self.content, "poll"),
            "prediction" => {
                self.flags.is_system && contains_ignore_ascii_case(&self.content, "prediction")
            }
            "redemption" | "redeem" | "reward" | "channel-point" | "channel-points" => matches!(
                self.flags.highlight_type,
                Some(HighlightType::ChannelPointRedeem { .. })
            ),
            "returning-chatter" => matches!(
                self.flags.highlight_type,
                Some(HighlightType::ReturningChatter)
            ),
            "shared" | "shared-chat" => self.flags.is_shared_chat,
            "shield" | "shield-mode" => {
                self.flags.is_system && contains_ignore_ascii_case(&self.content, "shield")
            }
            "suspicious" | "suspicious-user" | "low-trust" => {
                self.flags.is_suspicious_user
                    || self.flags.is_restricted
                    || self.flags.is_monitored
                    || (self.flags.is_system
                        && content_has_any(
                            &self.content,
                            &["suspicious-user", "suspicious user", "low trust"],
                        ))
            }
            "monitored" | "monitoring" => self.flags.is_monitored,
            "self" | "self-message" => {
                matches!(self.flags.highlight_type, Some(HighlightType::SelfMessage))
            }
            "sub" | "subscription" | "subscriber" => is_subscription_search_match(self),
            "system" => self.flags.is_system && !is_timeout_or_ban_system_message(self),
            "timeout" | "ban" => is_timeout_or_ban_system_message(self),
            "upload" => matches!(
                self.flags.system_type,
                Some(
                    SystemMessageType::UploadStart
                        | SystemMessageType::UploadSuccess { .. }
                        | SystemMessageType::UploadError { .. }
                )
            ),
            "warning" => {
                self.flags.is_system && contains_ignore_ascii_case(&self.content, "warning")
            }
            "watch-streak" | "watchstreak" => {
                matches!(self.flags.highlight_type, Some(HighlightType::WatchStreak))
                    || (self.flags.is_system
                        && contains_ignore_ascii_case(&self.content, "watch streak"))
            }
            "whisper" => matches!(self.flags.highlight_type, Some(HighlightType::Whisper)),
            _ => false,
        }
    }
}

#[inline]
fn contains_ignore_ascii_case(haystack: &str, needle_lower: &str) -> bool {
    crate::search::contains_ignore_ascii_case(haystack, needle_lower)
}

#[inline]
fn equals_ignore_ascii_case(left: &str, right: &str) -> bool {
    crate::search::equals_ignore_ascii_case(left, right)
}

#[inline]
fn content_has_any(content: &str, needles: &[&str]) -> bool {
    needles
        .iter()
        .any(|needle| contains_ignore_ascii_case(content, needle))
}

/// A `Cheer100` word. Rows from history caches of older versions do not know
/// their Bits, so their text is all there is to go on.
fn contains_cheer_token(content: &str) -> bool {
    content.split_whitespace().any(|word| {
        word.split_at_checked("cheer".len())
            .is_some_and(|(prefix, amount)| {
                prefix.eq_ignore_ascii_case("cheer")
                    && !amount.is_empty()
                    && amount.bytes().all(|byte| byte.is_ascii_digit())
            })
    })
}

/// Rows a mention, a highlight rule, a highlighting filter or a thread the
/// user took part in highlighted. Event highlights (subs, raids, first
/// messages and so on) have predicates of their own.
fn is_highlighted_search_match(msg: &ChatMessage) -> bool {
    matches!(
        msg.flags.highlight_type,
        Some(
            HighlightType::Mention
                | HighlightType::User { .. }
                | HighlightType::CustomUser { .. }
                | HighlightType::Badge { .. }
                | HighlightType::CustomBadge { .. }
                | HighlightType::Phrase { .. }
                | HighlightType::CustomPhrase { .. }
                | HighlightType::ParticipatedReply { .. }
                | HighlightType::HighlightedMessage
        )
    )
}

#[inline]
fn is_subscription_search_match(msg: &ChatMessage) -> bool {
    matches!(msg.flags.highlight_type, Some(HighlightType::Subscription))
        || (msg.flags.is_system && contains_ignore_ascii_case(&msg.content, "subscribed"))
}

#[inline]
fn is_timeout_or_ban_system_message(msg: &ChatMessage) -> bool {
    msg.flags.is_system && content_has_any(&msg.content, &["timed out", "timeout", "banned"])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(content: &str, highlight_type: Option<HighlightType>, bits: u32) -> ChatMessage {
        ChatMessage {
            content: content.into(),
            flags: crate::message::MessageFlags {
                highlight_type,
                bits,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn highlighted_matches_mentions_rules_filters_and_threads_only() {
        let text = || "x".to_string();
        for highlight in [
            HighlightType::Mention,
            HighlightType::User { username: text() },
            HighlightType::CustomUser {
                username: text(),
                color: None,
            },
            HighlightType::Badge { badge: text() },
            HighlightType::CustomBadge {
                badge: text(),
                color: None,
            },
            HighlightType::Phrase { pattern: text() },
            HighlightType::CustomPhrase {
                pattern: text(),
                color: None,
            },
            HighlightType::ParticipatedReply { username: text() },
            HighlightType::HighlightedMessage,
        ] {
            let message = row("hi", Some(highlight), 0);
            assert!(message.has_type("highlighted"), "{:?}", message.flags);
            assert!(message.has_type("highlight"));
        }

        for highlight in [
            HighlightType::Whisper,
            HighlightType::FirstMessage,
            HighlightType::ReturningChatter,
            HighlightType::Subscription,
            HighlightType::Raid,
            HighlightType::Announcement { color: None },
            HighlightType::BitsBadge,
            HighlightType::ChannelPointRedeem {
                reward_id: text(),
                reward_title: text(),
                reward_cost: 1,
            },
            HighlightType::WatchStreak,
            HighlightType::Elevated,
            HighlightType::SelfMessage,
        ] {
            let message = row("hi", Some(highlight), 0);
            assert!(!message.has_type("highlighted"), "{:?}", message.flags);
        }
        assert!(!row("hi", None, 0).has_type("highlighted"));
    }

    #[test]
    fn cheer_matches_the_cheer_flag_or_a_cheer_word() {
        assert!(row("nice", Some(HighlightType::Mention), 100).has_type("cheer-msg"));
        assert!(row("nice", Some(HighlightType::BitsBadge), 0).has_type("cheer-msg"));
        assert!(row("Cheer100 hi", None, 0).has_type("cheer-msg"));
        for text in ["cheers mate", "cheer", "cheer me up", "cheer1x", "", "чат"] {
            assert!(!row(text, None, 0).has_type("cheer-msg"), "{text}");
        }
    }
}
