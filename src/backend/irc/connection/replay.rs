//! Raw IRC lines from a chat replay file (`backend::chat_replay`), fed through
//! the handlers live messages use.

use super::*;
use twitch_irc::message::IRCMessage;

/// A recorded line a replay can feed to the live handlers.
pub(crate) enum ReplayLine {
    /// A CLEARMSG or CLEARCHAT.
    Moderation(ServerMessage),
    /// A PRIVMSG or USERNOTICE in a channel this session has open.
    Chat {
        channel: String,
        message: ServerMessage,
    },
}

impl ReplayLine {
    /// Parse a recorded line. A chat line goes to `channel` when given, and
    /// gets `sent_at_ms` as its send time when given.
    ///
    /// `None` for anything a replay cannot reproduce: a malformed line, another
    /// command, a chat line for a channel that is not open (ingestion drops
    /// those), or one relayed from a shared chat, whose source channel would
    /// be looked up over the network.
    pub(crate) fn parse(raw: &str, channel: Option<&str>, sent_at_ms: Option<i64>) -> Option<Self> {
        let mut irc = IRCMessage::parse(raw).ok()?;
        match irc.command.as_str() {
            "CLEARMSG" | "CLEARCHAT" => {
                return ServerMessage::try_from(irc).ok().map(Self::Moderation);
            }
            "PRIVMSG" | "USERNOTICE" => {}
            _ => return None,
        }
        if irc.tags.0.contains_key("source-room-id") {
            return None;
        }
        if let Some(sent_at_ms) = sent_at_ms {
            irc.tags
                .0
                .insert("tmi-sent-ts".to_string(), sent_at_ms.max(0).to_string());
        }
        let target = irc.params.first_mut()?;
        if let Some(channel) = channel {
            *target = format!("#{channel}");
        }
        let channel = target.trim_start_matches('#').to_lowercase();
        if !DESIRED_CHANNELS.read().contains(&channel) {
            return None;
        }
        let message = ServerMessage::try_from(irc).ok()?;
        Some(Self::Chat { channel, message })
    }

    /// The channel a chat line is for; `None` for a moderation line.
    pub(crate) fn chat_channel(&self) -> Option<&str> {
        match self {
            Self::Moderation(_) => None,
            Self::Chat { channel, .. } => Some(channel),
        }
    }

    /// Run the line's live handler. Returns whether it took effect: a
    /// moderation line always does, a chat line when it put a row in the
    /// channel's buffer rather than being hidden by a rule or the block list or
    /// dropped as a duplicate.
    pub(crate) async fn replay(self) -> bool {
        let (channel, message) = match self {
            Self::Moderation(message) => {
                match message {
                    ServerMessage::ClearMsg(msg) => process_clearmsg_message(msg),
                    ServerMessage::ClearChat(msg) => process_clearchat_message(msg),
                    _ => {}
                }
                return true;
            }
            Self::Chat { channel, message } => (channel, message),
        };
        // The first message of a channel loads its badges and emotes; the ids
        // in a recording belong to no real channel.
        BADGE_LOADED_CHANNELS.lock().insert(channel.clone());
        EMOTE_LOADED_CHANNELS.lock().insert(channel.clone());

        let id = match &message {
            ServerMessage::Privmsg(msg) => msg.message_id.clone(),
            ServerMessage::UserNotice(msg) => msg.message_id.clone(),
            _ => return false,
        };
        let content_id = format!("{id}:content");
        let buffered = || {
            CHAT_MESSAGES
                .get(&channel)
                .is_some_and(|buffer| buffer.contains_id(&id) || buffer.contains_id(&content_id))
        };
        let already_buffered = buffered();
        match message {
            ServerMessage::Privmsg(msg) => process_privmsg_message(msg).await,
            ServerMessage::UserNotice(msg) => process_usernotice_message(msg),
            _ => {}
        }
        !already_buffered && buffered()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn privmsg(channel: &str, id: &str, extra_tags: &str) -> String {
        format!(
            "@badge-info=;badges=subscriber/12;color=#8c564b;display-name=BenchUser;emotes=;\
             id={id};room-id=1;tmi-sent-ts=5;user-id=2{extra_tags} \
             :benchuser!benchuser@benchuser.tmi.twitch.tv PRIVMSG #{channel} :hello {id}"
        )
    }

    #[test]
    fn recorded_chat_lines_reach_the_buffer_through_live_ingestion() {
        let channel = format!("replay-open-{}", std::process::id());
        DESIRED_CHANNELS.write().insert(channel.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let replay = |raw: &str| {
            let line = ReplayLine::parse(raw, Some(&channel), Some(1_700_000_000_000)).unwrap();
            assert_eq!(line.chat_channel(), Some(channel.as_str()));
            runtime.block_on(line.replay())
        };

        assert!(replay(&privmsg("recorded", "a", "")));
        assert!(!replay(&privmsg("recorded", "a", "")), "a repeated id");
        assert!(replay(
            "@badge-info=;badges=;color=;display-name=BenchUser;emotes=;id=b;login=benchuser;\
             msg-id=announcement;room-id=1;system-msg=;tmi-sent-ts=5;user-id=2 \
             :tmi.twitch.tv USERNOTICE #recorded :read this"
        ));

        {
            let buffer = CHAT_MESSAGES.get(&channel).unwrap();
            let row = buffer
                .iter_recent(10)
                .find(|row| row.id.as_ref() == "a")
                .unwrap();
            assert_eq!(row.content.as_ref(), "hello a");
            assert_eq!(row.timestamp, 1_700_000_000_000);
        }
        CHAT_MESSAGES.remove(&channel);
        DESIRED_CHANNELS.write().remove(&channel);
        BADGE_LOADED_CHANNELS.lock().remove(&channel);
        EMOTE_LOADED_CHANNELS.lock().remove(&channel);
    }

    #[test]
    fn lines_a_replay_cannot_reproduce_are_refused() {
        let open = format!("replay-refused-{}", std::process::id());
        DESIRED_CHANNELS.write().insert(open.clone());
        let accepts = |raw: &str| ReplayLine::parse(raw, None, None).is_some();

        assert!(accepts(&privmsg(&open, "a", "")));
        assert!(!accepts(&privmsg("replay-closed", "a", "")));
        assert!(!accepts(&privmsg(&open, "a", ";source-room-id=3")));
        assert!(!accepts("PING :tmi.twitch.tv"));
        assert!(!accepts("not an irc line"));
        let clear = "@room-id=1;tmi-sent-ts=5 :tmi.twitch.tv CLEARCHAT #replay-closed";
        assert!(matches!(
            ReplayLine::parse(clear, None, None),
            Some(ReplayLine::Moderation(_))
        ));
        DESIRED_CHANNELS.write().remove(&open);
    }
}
