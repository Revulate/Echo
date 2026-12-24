//! USERNOTICE ingestion (subs, raids, announcements and other notices).

use super::*;

/// Process a USERNOTICE message (sub/raid/etc)
pub(super) fn process_usernotice_message(msg: twitch_irc::message::UserNoticeMessage) {
    let tag = |key: &str| msg.source.tags.0.get(key).map(String::as_str);
    let (notice_id, mirrored) = usernotice_core::resolve_notice(
        tag("msg-id").unwrap_or_default(),
        tag("source-msg-id"),
        Some(&msg.channel_id),
        tag("source-room-id"),
    );
    if !usernotice_core::shows_in_channel(notice_id, mirrored) {
        crate::log_irc!(
            debug,
            "Skipping {} notice mirrored into #{} by Shared Chat",
            usernotice_core::event_type_label(notice_id),
            msg.channel_login
        );
        return;
    }
    let msg_id = notice_id.to_string();

    if should_hide_blocked_channel_message(
        Some(&msg.sender.id),
        &msg.sender.login,
        &msg.channel_login,
    ) {
        crate::log_irc!(
            debug,
            "Blocked users: Hiding USERNOTICE from {} in #{}",
            msg.sender.login,
            msg.channel_login
        );
        return;
    }

    let tag_value = |key: &str| msg.source.tags.0.get(key).cloned();
    let tags = UsernoticeTags {
        msg_id: msg_id.clone(),
        ritual_name: tag_value("ritual-name"),
        watch_streak_months: tag_value("watch-streak-months").and_then(|v| v.parse().ok()),
        watch_streak: tag_value("watch-streak"),
        milestone_category: tag_value("msg-param-category"),
        milestone_value: tag_value("msg-param-value").and_then(|value| value.parse().ok()),
        modiversary_months: tag_value("msg-param-months").and_then(|value| value.parse().ok()),
    };
    let mut highlight_type = usernotice_core::highlight_kind(&tags).map(usernotice_highlight_type);
    if matches!(highlight_type, Some(HighlightType::Announcement { .. })) {
        let color = tag_value("msg-param-color").filter(|value| !value.trim().is_empty());
        highlight_type = Some(HighlightType::Announcement { color });
    }
    let event_type = usernotice_core::event_type_label(&msg_id);
    let authored_text = msg
        .message_text
        .as_deref()
        .filter(|text| !text.trim().is_empty());
    let system_text = usernotice_system_text(&msg_id, &msg.source.tags);
    if authored_text.is_none() && system_text.is_none() {
        return;
    }

    let color = msg
        .name_color
        .map(|color| format_color_rgb(color.r, color.g, color.b).to_string());
    let facts = UsernoticeFacts {
        source: MessageSource::Live,
        tags: &msg.source.tags,
        channel: &msg.channel_login,
        sender_login: &msg.sender.login,
        sender_user_id: &msg.sender.id,
        color: color.as_deref(),
        system_text,
        authored_text,
        highlight_type: highlight_type.as_ref(),
        is_shared_chat: mirrored,
    };
    let filters = run_usernotice_filters(&facts);
    if filters.hide {
        crate::log_irc!(
            debug,
            "Filter: Hiding {} USERNOTICE in {}",
            event_type,
            msg.channel_login
        );
        return;
    }
    let filter_facts = [true, false].map(|badges| usernotice_filter_facts(&facts, badges));
    highlight_type = shown_usernotice_highlight(highlight_type, filters);

    let display_name = msg
        .source
        .tags
        .0
        .get("display-name")
        .cloned()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| msg.sender.name.clone());
    let base_id = if msg.message_id.trim().is_empty() {
        Uuid::new_v4().to_string()
    } else {
        msg.message_id.clone()
    };
    let timestamp = msg
        .source
        .tags
        .0
        .get("tmi-sent-ts")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or_else(|| msg.server_timestamp.timestamp_millis());

    let mut rows = Vec::with_capacity(2);
    if let Some(content) = authored_text {
        rows.push(build_usernotice_content_row(
            &msg,
            content,
            &display_name,
            &format!("{base_id}:content"),
            timestamp,
            highlight_type.clone(),
            mirrored,
        ));
    }
    if let Some(system) = system_text {
        let system_id = base_id.clone();
        rows.push(build_usernotice_system_row(
            &msg,
            system,
            &display_name,
            system_id,
            timestamp,
            highlight_type.clone(),
            mirrored,
        ));
    }

    let [content_facts, system_facts] = filter_facts;
    for row in &mut rows {
        row.flags.filter_facts = if row.flags.is_system {
            system_facts.clone()
        } else {
            content_facts.clone()
        };
    }

    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let blocked_visibility = blocked_channel_visibility_snapshot(&msg.channel_login);
    if blocked_visibility.should_hide_sender(Some(&msg.sender.id), &msg.sender.login) {
        crate::log_irc!(
            debug,
            "Blocked users: Hiding USERNOTICE from {} after final visibility recheck in #{}",
            msg.sender.login,
            msg.channel_login
        );
        return;
    }
    let initial_visibility_pending = crate::backend::blocked_users::initial_visibility_pending();
    let inserted = {
        let mut buffer = CHAT_MESSAGES
            .entry(msg.channel_login.clone())
            .or_insert_with(MessageBuffer::with_default_capacity);
        rows.retain(|row| !buffer.contains_id(row.id.as_ref()));
        if initial_visibility_pending
            && crate::backend::blocked_users::pending_channel_capacity_remaining_commit_held(
                &visibility_commit,
            ) < rows.len()
        {
            pending_channel_row_capacity_available_commit_held(&visibility_commit);
            return;
        }
        for row in &mut rows {
            buffer.push_stamped(row);
        }
        rows
    };
    if inserted.is_empty() {
        return;
    }
    for row in &inserted {
        apply_pending_message_emote_scope(&msg.channel_login, row.id.as_ref());
    }

    if initial_visibility_pending {
        for row in &inserted {
            defer_buffered_row_visibility_commit_held(
                &visibility_commit,
                &msg.channel_login,
                row.id.as_ref(),
            );
        }
        drop(visibility_commit);
        return;
    }

    crate::log_irc!(info, "Event: {} in {}", event_type, msg.channel_login);
    if let Some(sound) = sound_for_highlight_type(highlight_type.as_ref())
        && !crate::backend::chat_replay::suppresses_alerts()
        && SOUND_STORE.highlight_sounds_allowed_now()
    {
        SOUND_STORE.play_sound_for_channel(sound, &msg.channel_login);
    }
    if authored_text.is_some() {
        if let Some(color) = color.as_deref() {
            cache_user_color(&msg.sender.login, color);
        }
        track_chatter(&msg.channel_login, &msg.sender.login, &display_name, color);
    }
    for row in &inserted {
        crate::backend::history_cache::record_live_chat_message(&msg.channel_login, row);
    }
    bump_chat_version();
    for row in inserted {
        crate::backend::observers::get_observer_registry().notify(
            &msg.channel_login,
            crate::backend::observers::ChannelEvent::NewMessage(row),
        );
    }
    drop(visibility_commit);
}

pub(super) fn build_usernotice_content_row(
    msg: &twitch_irc::message::UserNoticeMessage,
    raw_content: &str,
    display_name: &str,
    id: &str,
    timestamp: i64,
    highlight_type: Option<HighlightType>,
    is_shared_chat: bool,
) -> ChatMessage {
    let (content, is_action) = normalize_message_text(raw_content);
    let action_prefix_chars = if is_action {
        CTCP_ACTION_PREFIX_CHARS
    } else {
        0
    };
    let twitch_emotes: FxHashMap<usize, (String, usize)> = msg
        .emotes
        .iter()
        .filter_map(|emote| {
            if emote.char_range.end <= action_prefix_chars {
                return None;
            }
            Some((
                emote.char_range.start.saturating_sub(action_prefix_chars),
                (
                    emote.id.clone(),
                    emote.char_range.end.saturating_sub(action_prefix_chars),
                ),
            ))
        })
        .collect();
    let emote_scope =
        resolve_live_emote_scope(&msg.channel_login, &msg.channel_id, id, &msg.source.tags);
    let slots: Vec<_> = parse_to_slots(
        &content,
        &emote_scope.channel_key,
        crate::backend::emotes::EmoteSender::new(Some(&msg.sender.id), &msg.sender.login),
        &twitch_emotes,
    );
    let structure_hash = compute_structure_hash(&slots);

    ChatMessage {
        id: Arc::from(id),
        channel: Arc::from(msg.channel_login.as_str()),
        emote_lookup_channel: (emote_scope.channel_key != msg.channel_login)
            .then(|| Arc::from(emote_scope.channel_key.as_str())),
        emote_lookup_source_id: emote_scope.unresolved_source_room_id.map(Arc::from),
        sender: Arc::from(msg.sender.login.as_str()),
        display_name: Arc::from(display_name),
        content: Arc::from(content),
        color: msg
            .name_color
            .map(|color| format_color_rgb(color.r, color.g, color.b)),
        badges: msg
            .badges
            .iter()
            .map(|badge| format_badge(&badge.name, &badge.version))
            .collect(),
        timestamp,
        slots: slots.into(),
        structure_hash,
        reply: None,
        flags: crate::backend::models::MessageFlags {
            is_action,
            highlight_type,
            is_usernotice: true,
            is_shared_chat,
            ..Default::default()
        },
        twitch_gifs_tag: None,
        twitch_emotes_tag: msg
            .source
            .tags
            .0
            .get("emotes")
            .map(|tag| Arc::from(tag.as_str())),
        user_id: Some(Arc::from(msg.sender.id.as_str())),
        reply_emote_offset: action_prefix_chars,
    }
}

pub(super) fn build_usernotice_system_row(
    msg: &twitch_irc::message::UserNoticeMessage,
    text: &str,
    display_name: &str,
    id: String,
    timestamp: i64,
    highlight_type: Option<HighlightType>,
    is_shared_chat: bool,
) -> ChatMessage {
    let recipient_display_name = msg
        .source
        .tags
        .0
        .get("msg-param-recipient-display-name")
        .filter(|name| !name.is_empty())
        .or_else(|| {
            msg.source
                .tags
                .0
                .get("msg-param-recipient-user-name")
                .filter(|name| !name.is_empty())
        });
    let mut names = Vec::with_capacity(2);
    if !display_name.is_empty() {
        names.push(display_name);
    }
    if let Some(recipient_display_name) = recipient_display_name {
        names.push(recipient_display_name.as_str());
    }
    let slots = usernotice_core::usernotice_system_slots(text, &names);
    let structure_hash = compute_structure_hash(&slots);
    ChatMessage {
        id: Arc::from(id),
        channel: Arc::from(msg.channel_login.as_str()),
        emote_lookup_channel: None,
        emote_lookup_source_id: None,
        sender: Arc::from(msg.sender.login.as_str()),
        display_name: Arc::from(display_name),
        content: Arc::from(text),
        color: msg
            .name_color
            .map(|color| format_color_rgb(color.r, color.g, color.b)),
        badges: smallvec::SmallVec::new(),
        timestamp,
        slots: slots.into(),
        structure_hash,
        reply: None,
        flags: crate::backend::models::MessageFlags {
            highlight_type,
            is_system: true,
            is_usernotice: true,
            is_shared_chat,
            system_type: Some(SystemMessageType::Info),
            target_user: msg
                .source
                .tags
                .0
                .get("msg-param-recipient-user-name")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(Arc::from),
            ..Default::default()
        },
        twitch_gifs_tag: None,
        twitch_emotes_tag: None,
        user_id: Some(Arc::from(msg.sender.id.as_str())),
        reply_emote_offset: 0,
    }
}

pub(super) fn usernotice_highlight_type(kind: UsernoticeHighlightKind) -> HighlightType {
    match kind {
        UsernoticeHighlightKind::Subscription => HighlightType::Subscription,
        UsernoticeHighlightKind::Raid => HighlightType::Raid,
        UsernoticeHighlightKind::Announcement => HighlightType::Announcement { color: None },
        UsernoticeHighlightKind::BitsBadge => HighlightType::BitsBadge,
        UsernoticeHighlightKind::WatchStreak => HighlightType::WatchStreak,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn receive(raw: &str) {
        let line = twitch_irc::message::IRCMessage::parse(raw).expect("valid IRC line");
        let msg = twitch_irc::message::UserNoticeMessage::try_from(line).expect("valid notice");
        process_usernotice_message(msg);
    }

    #[test]
    fn notices_mirrored_from_a_shared_chat_partner_stay_out_except_announcements() {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let _guard = runtime.enter();
        let channel = "usernotice_shared_host";
        crate::backend::twitch_api::cache_channel_id("partner", "live-partner-room");
        let notice = |id: &str, tags: &str, text: &str| {
            receive(&format!(
                "@badge-info=;badges=;color=#112233;display-name=Alice;emotes=;id={id};login=alice;mod=0;room-id=1;subscriber=0;tmi-sent-ts=1700000000000;user-id=7;user-type=;{tags} :tmi.twitch.tv USERNOTICE #{channel}{text}"
            ));
        };
        let mirrored = "msg-id=sharedchatnotice;source-room-id=live-partner-room";
        let resub = "msg-id=resub;msg-param-cumulative-months=3;msg-param-should-share-streak=0;msg-param-sub-plan=1000;msg-param-sub-plan-name=Tier;system-msg=resub";
        notice(
            "raid",
            &format!("{mirrored};source-msg-id=raid;system-msg=raid"),
            "",
        );
        notice("other", &format!("{resub};source-room-id=2"), "");
        notice("own", &format!("{resub};source-room-id=1"), "");
        notice(
            "both",
            &format!("{mirrored};source-msg-id=announcement;system-msg="),
            " :hello both",
        );

        let (_, buffer) = CHAT_MESSAGES.remove(channel).expect("rows were added");
        let rows: Vec<_> = buffer.iter().collect();
        let ids: Vec<_> = rows.iter().map(|row| row.id.as_ref()).collect();
        assert_eq!(ids, ["own", "both:content", "both"]);
        assert!(!rows[0].flags.is_shared_chat);
        assert_eq!(
            rows[0].flags.highlight_type,
            Some(HighlightType::Subscription)
        );
        for row in &rows[1..] {
            assert!(row.flags.is_shared_chat);
            assert!(matches!(
                row.flags.highlight_type,
                Some(HighlightType::Announcement { .. })
            ));
        }
        assert_eq!(rows[1].emote_lookup_channel.as_deref(), Some("partner"));
        assert_eq!(rows[2].content.as_ref(), "Announcement");
    }
}
