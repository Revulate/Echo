//! Sending chat messages through Helix and publishing the confirmed rows.

use super::*;
use std::borrow::Cow;
use std::time::{Duration, Instant};

/// Sending chat through Helix is serialized per account/channel, and bounded so
/// repeated Ctrl+Enter cannot accumulate an unbounded backlog behind Twitch.
pub(super) const MAX_PENDING_CONFIRMED_SENDS_PER_LANE: usize = 8;

pub(super) struct ConfirmedSendLane {
    pub(super) capacity: Arc<tokio::sync::Semaphore>,
    pub(super) serial: tokio::sync::Mutex<()>,
    /// The text Twitch last received from this account in this channel. Read
    /// and written while `serial` is held, so a queued send sees its
    /// predecessor.
    last_sent: Mutex<Option<(String, Instant)>>,
}

/// Twitch drops a message identical to the sender's previous one for 30
/// seconds; the margin covers the time until Twitch handles the next request.
const DUPLICATE_MESSAGE_WINDOW: Duration = Duration::from_secs(35);

impl ConfirmedSendLane {
    /// Take one of the lane's places for a message Twitch has not answered yet.
    fn acquire(&self, channel_key: &str) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        self.capacity.clone().try_acquire_owned().map_err(|_| {
            format!(
                "Too many messages are waiting to be confirmed for #{channel_key}; wait for Twitch before sending more."
            )
        })
    }

    /// `text` as it should go to Twitch: varied when it repeats the previous
    /// message closely enough to be dropped as a duplicate.
    fn wire_text<'a>(&self, account: &str, channel: &str, text: &'a str) -> Cow<'a, str> {
        if !crate::backend::settings::get_allow_duplicate_messages()
            || crate::backend::irc::room_state::is_send_exempt(account, channel)
        {
            return Cow::Borrowed(text);
        }
        match self.last_sent.lock().as_ref() {
            Some((last, sent_at))
                if last == text && sent_at.elapsed() < DUPLICATE_MESSAGE_WINDOW =>
            {
                vary_duplicate(text)
            }
            _ => Cow::Borrowed(text),
        }
    }

    /// Remember what was sent rather than what was typed: a third identical
    /// message then differs from the varied second one and goes out unchanged.
    fn note_sent(&self, wire_text: &str) {
        *self.last_sent.lock() = Some((wire_text.to_string(), Instant::now()));
    }
}

/// Change `text` invisibly so Twitch does not take it for a repeat: double its
/// first space, or append a zero-width character when it has none. Twitch drops
/// the first space of text starting with `/` or `.`, so the second one is used
/// there. Text without room for the extra characters is returned unchanged.
fn vary_duplicate(text: &str) -> Cow<'_, str> {
    const SUFFIX: &str = " \u{034F}";

    let skipped_spaces = usize::from(text.starts_with(['/', '.']));
    let varied = match text.match_indices(' ').nth(skipped_spaces) {
        Some((space, _)) => format!("{} {}", &text[..space], &text[space..]),
        None => format!("{text}{SUFFIX}"),
    };
    if varied.chars().count() > crate::config::TWITCH_MESSAGE_CHAR_LIMIT {
        return Cow::Borrowed(text);
    }
    Cow::Owned(varied)
}

pub(super) static CONFIRMED_SEND_LANES: LazyLock<
    DashMap<(String, String), Arc<ConfirmedSendLane>>,
> = LazyLock::new(DashMap::new);

/// Accepted Helix sends whose IRC echo has not yet supplied final Twitch tags.
/// This is bounded and keyed by the actual Twitch id, never message text.
pub(super) const MAX_CONFIRMED_LOCAL_ECHOES: usize = 2_048;
pub(super) static CONFIRMED_LOCAL_ECHOES: LazyLock<Mutex<LruCache<(String, String), ()>>> =
    LazyLock::new(|| {
        Mutex::new(LruCache::new(
            NonZeroUsize::new(MAX_CONFIRMED_LOCAL_ECHOES).unwrap(),
        ))
    });

/// Return the action body for a `/me <text>` submission.
///
/// Command dispatch is ASCII case-insensitive, so the wire path must accept
/// `/ME` the same way instead of sending it as ordinary text.
pub(super) fn action_message_body(message: &str) -> Option<&str> {
    let prefix = message.get(..4)?;
    prefix.eq_ignore_ascii_case("/me ").then(|| &message[4..])
}

#[derive(Debug, Deserialize)]
pub(super) struct HelixChatSendResponse {
    #[serde(default)]
    pub(super) data: Vec<HelixChatSendResult>,
}

#[derive(Debug, Deserialize)]
pub(super) struct HelixChatSendResult {
    #[serde(default)]
    pub(super) message_id: String,
    pub(super) is_sent: bool,
    #[serde(default)]
    pub(super) drop_reason: Option<HelixChatDropReason>,
}

#[derive(Debug, Deserialize)]
pub(super) struct HelixChatDropReason {
    #[serde(default)]
    pub(super) code: String,
    #[serde(default)]
    pub(super) message: String,
}

/// Strictly classify the authoritative Helix response. A local chat row is
/// allowed only for a positive `is_sent` result with Twitch's real message ID.
/// A failed chat send. `delivery_unknown` marks failures after which Twitch
/// may still have posted the message (network error, 5xx, an unreadable or
/// inconsistent send result, an account switch mid-request, an IRC `/me`
/// Twitch did not answer), so the text must not go back into the draft where
/// a second Enter repeats it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SendError {
    pub message: String,
    pub delivery_unknown: bool,
}

impl SendError {
    pub(super) fn delivery_unknown(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            delivery_unknown: true,
        }
    }
}

impl From<String> for SendError {
    fn from(message: String) -> Self {
        Self {
            message,
            delivery_unknown: false,
        }
    }
}

impl From<&str> for SendError {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(super) fn accepted_helix_chat_message_id(
    response: HelixChatSendResponse,
) -> Result<String, SendError> {
    let [result] = response.data.as_slice() else {
        return Err(SendError::delivery_unknown(
            "Twitch returned a malformed chat-send result; the message was not shown locally.",
        ));
    };
    if result.is_sent && result.drop_reason.is_some() {
        return Err(SendError::delivery_unknown(
            "Twitch returned an inconsistent chat-send result; the message was not shown locally.",
        ));
    }
    if !result.is_sent {
        let reason = result
            .drop_reason
            .as_ref()
            .map(|reason| {
                crate::backend::ui_actions::composer_send::rejection_reason(
                    &reason.code,
                    &reason.message,
                )
            })
            .unwrap_or_else(|| "Twitch declined the message without a reason".to_string());
        return Err(reason.into());
    }
    let message_id = result.message_id.trim();
    if message_id.is_empty() {
        return Err(SendError::delivery_unknown(
            "Twitch accepted the request without a message ID; the message was not shown locally.",
        ));
    }
    Ok(message_id.to_string())
}

pub(super) fn confirmed_send_lane(account_user_id: &str, channel: &str) -> Arc<ConfirmedSendLane> {
    if CONFIRMED_SEND_LANES.len() > DEDUP_MAX_CHANNELS {
        let connected = CONNECTED_CHANNELS.read();
        CONFIRMED_SEND_LANES.retain(|(lane_account, lane_channel), lane| {
            (lane_account == account_user_id && connected.contains(lane_channel))
                || Arc::strong_count(lane) > 1
        });
    }
    let key = (account_user_id.to_string(), channel.to_lowercase());
    CONFIRMED_SEND_LANES
        .entry(key)
        .or_insert_with(|| {
            Arc::new(ConfirmedSendLane {
                capacity: Arc::new(tokio::sync::Semaphore::new(
                    MAX_PENDING_CONFIRMED_SENDS_PER_LANE,
                )),
                serial: tokio::sync::Mutex::new(()),
                last_sent: Mutex::new(None),
            })
        })
        .clone()
}

pub(super) async fn send_confirmed_helix_message(
    channel: &str,
    message: &str,
    reply_parent_message_id: Option<&str>,
    local_reply: Option<ReplyInfo>,
    pin: bool,
    auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<String, SendError> {
    ensure_authenticated_send_ready()?;
    let channel_key = ensure_channel_send_ready(channel)?;
    if !auth.is_current() {
        return Err("The active Twitch account changed before the message was sent.".into());
    }

    let lane = confirmed_send_lane(&auth.user_id, &channel_key);
    let _pending_permit = lane.acquire(&channel_key)?;
    let _serial = lane.serial.lock().await;
    ensure_authenticated_send_ready()?;
    ensure_channel_send_ready(&channel_key)?;

    if !auth.is_current() {
        return Err("The active Twitch account changed before the message was sent.".into());
    }
    let message = lane.wire_text(&auth.user_id, &channel_key, message);
    let result = post_confirmed_helix_message(
        &channel_key,
        &message,
        reply_parent_message_id,
        local_reply,
        pin,
        auth,
    )
    .await;
    if result
        .as_ref()
        .err()
        .is_none_or(|error| error.delivery_unknown)
    {
        lane.note_sent(&message);
    }
    result
}

/// Send a `/me` message, which Helix does not take, over IRC. Like a Helix
/// send, it returns once Twitch has accepted or refused the message, and holds
/// the lane until then so the next message cannot overtake it.
async fn send_confirmed_action(
    channel: &str,
    action_body: &str,
    reply: Option<ReplyInfo>,
    auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<(), SendError> {
    ensure_authenticated_send_ready()?;
    let channel_key = ensure_channel_send_ready(channel)?;
    let lane = confirmed_send_lane(&auth.user_id, &channel_key);
    let _pending_permit = lane.acquire(&channel_key)?;
    let _serial = lane.serial.lock().await;
    ensure_authenticated_send_ready()?;
    ensure_channel_send_ready(&channel_key)?;
    if !auth.is_current() {
        return Err("The active Twitch account changed before the message was sent.".into());
    }
    let client = get_irc_client().ok_or("IRC client not connected")?;
    let wire_text = lane.wire_text(&auth.user_id, &channel_key, action_body);

    let receipt = expect_action_receipt(&channel_key);
    match &reply {
        Some(reply) => {
            let target = (channel_key.as_str(), reply.parent_msg_id.as_ref());
            client.me_in_reply_to(&target, wire_text.to_string()).await
        }
        None => client.me(channel_key.clone(), wire_text.to_string()).await,
    }
    .map_err(|error| {
        SendError::delivery_unknown(format!("Failed to send action message: {error}"))
    })?;
    let result = receipt.wait(ACTION_RECEIPT_TIMEOUT).await;
    if result
        .as_ref()
        .err()
        .is_none_or(|error| error.delivery_unknown)
    {
        lane.note_sent(&wire_text);
    }
    commit_confirmed_send(
        &channel_key,
        &format!("/me {wire_text}"),
        &result?,
        reply,
        &auth,
    )
}

/// Post one message to Helix, publish its row and return its id. The caller
/// holds the lane.
async fn post_confirmed_helix_message(
    channel_key: &str,
    message: &str,
    reply_parent_message_id: Option<&str>,
    local_reply: Option<ReplyInfo>,
    pin: bool,
    mut auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<String, SendError> {
    let broadcaster_id = get_user_id_cached(channel_key)
        .await
        .map_err(|error| format!("Could not resolve #{channel_key} for Twitch chat: {error}"))?;
    if !auth.is_current() {
        return Err("The active Twitch account changed before the message was sent.".into());
    }

    let mut body = serde_json::json!({
        "broadcaster_id": broadcaster_id,
        "sender_id": auth.user_id.clone(),
        "message": message,
    });
    if let Some(parent_id) = reply_parent_message_id
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        body["reply_parent_message_id"] = serde_json::Value::String(parent_id.to_string());
    }
    if pin {
        body["pin"] = serde_json::Value::Bool(true);
    }

    let mut refreshed_after_unauthorized = false;
    let response = loop {
        let response = TWITCH_HTTP_CLIENT
            .post("https://api.twitch.tv/helix/chat/messages")
            .helix_auth(&auth.access_token)
            .json(&body)
            .send()
            .await
            .map_err(|error| {
                SendError::delivery_unknown(format!(
                    "Twitch could not confirm whether the message was sent: {error}"
                ))
            })?;
        if !auth.is_current() {
            return Err(SendError::delivery_unknown(
                "The active Twitch account changed while Twitch processed the message; it was not shown locally.",
            ));
        }
        if response.status() != reqwest::StatusCode::UNAUTHORIZED || refreshed_after_unauthorized {
            break response;
        }
        refreshed_after_unauthorized = true;
        let detail = crate::backend::http::error_body(response).await;
        let refreshed =
            match crate::backend::auth::recover_helix_unauthorized(&auth.access_token, &detail)
                .await
            {
                Some(_) => crate::backend::auth::capture_authenticated_user_resource()
                    .filter(|refreshed| refreshed.user_id == auth.user_id),
                None => None,
            };
        let Some(refreshed) = refreshed else {
            return Err(format!(
                "Twitch rejected the message ({}): {}",
                reqwest::StatusCode::UNAUTHORIZED,
                crate::backend::bridge::trim_error_detail(&detail, 180, "Unknown network error")
            )
            .into());
        };
        auth = refreshed;
    };
    if !response.status().is_success() {
        let status = response.status();
        let detail = crate::backend::http::error_body(response).await;
        let payload = serde_json::from_str::<serde_json::Value>(&detail).ok();
        let reason = payload
            .as_ref()
            .and_then(|value| value.get("message"))
            .and_then(|value| value.as_str())
            .unwrap_or(&detail)
            .to_string();
        if !status.is_server_error() {
            let account_id = auth.user_id.clone();
            let _ = auth.commit_if_current(|| {
                crate::backend::irc::room_state::note_send_rejection(
                    &account_id,
                    channel_key,
                    "",
                    &reason,
                );
            });
        }
        return Err(SendError {
            message: match status {
                reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    "Sending too quickly — try again shortly".to_string()
                }
                reqwest::StatusCode::UNPROCESSABLE_ENTITY => {
                    "Message is too long for Twitch".to_string()
                }
                _ => crate::backend::ui_actions::composer_send::rejection_reason("", &reason),
            },
            delivery_unknown: status.is_server_error(),
        });
    }
    let response = response.json::<HelixChatSendResponse>().await.map_err(|error| {
        SendError::delivery_unknown(format!("Twitch returned an invalid chat-send result; the message was not shown locally: {error}"))
    })?;
    if !auth.is_current() {
        return Err(SendError::delivery_unknown(
            "The active Twitch account changed while Twitch processed the message; it was not shown locally.",
        ));
    }
    if let Some(drop_reason) = response
        .data
        .iter()
        .find(|result| !result.is_sent)
        .and_then(|result| result.drop_reason.as_ref())
    {
        let account_id = auth.user_id.clone();
        let code = drop_reason.code.clone();
        let text = drop_reason.message.clone();
        let _ = auth.commit_if_current(|| {
            crate::backend::irc::room_state::note_send_rejection(
                &account_id,
                channel_key,
                &code,
                &text,
            );
            if crate::backend::ui_actions::composer_send::is_held_for_review(&code) {
                crate::backend::eventsub::watch_held_message(channel_key);
            }
        });
    }
    let message_id = accepted_helix_chat_message_id(response)?;
    commit_confirmed_send(channel_key, message, &message_id, local_reply, &auth)?;
    Ok(message_id)
}

/// Publish the row of a message Twitch accepted as `message_id`.
fn commit_confirmed_send(
    channel_key: &str,
    message: &str,
    message_id: &str,
    local_reply: Option<ReplyInfo>,
    auth: &crate::backend::auth::AuthenticatedUserResource,
) -> Result<(), SendError> {
    let authenticated_user_id = auth.user_id.clone();
    auth.commit_if_current(|| {
        publish_confirmed_message(
            channel_key,
            message,
            message_id,
            local_reply,
            &authenticated_user_id,
        );
        crate::backend::irc::room_state::record_confirmed_send(
            &authenticated_user_id,
            channel_key,
        );
    })
    .ok_or_else(|| {
        SendError::delivery_unknown(
            "The active Twitch account changed while Twitch processed the message; it was not shown locally.",
        )
    })
}

/// Send a message bound to the account that owned the composer submission.
/// The bridge captures this resource before spawning its asynchronous task.
pub(crate) async fn send_message_with_auth(
    channel: &str,
    message: &str,
    auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<(), SendError> {
    crate::bench::reject_live_outbound_user_action("chat message")?;
    if !auth.is_current() {
        return Err("The active Twitch account changed before the message was sent.".into());
    }
    if let Some(action_body) = action_message_body(message) {
        return send_confirmed_action(channel, action_body, None, auth).await;
    }

    let channel_key = ensure_channel_send_ready(channel)?;
    send_confirmed_helix_message(&channel_key, message, None, None, false, auth)
        .await
        .map(|_| ())
}

/// Send a message that Twitch pins for 20 minutes, returning its id. Twitch
/// does not post the message when it cannot pin it.
pub(crate) async fn send_pinned_message_with_auth(
    channel: &str,
    message: &str,
    auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<String, SendError> {
    crate::bench::reject_live_outbound_user_action("pinned chat message")?;
    let channel_key = ensure_channel_send_ready(channel)?;
    send_confirmed_helix_message(&channel_key, message, None, None, true, auth).await
}

/// Why the active account cannot send Twitch chat right now. Callers that
/// show a short status match on the variant; `Display` is the full
/// explanation for toasts and command errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendBlock {
    Anonymous,
    NeedsReauth,
    NoAccount,
    NoChatToken { username: String },
    Reconnecting,
    Disconnected,
    ClientNotReady,
}

impl std::fmt::Display for SendBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Anonymous => f.write_str(
                "Cannot send Twitch chat while Echo is connected anonymously. Turn off Anonymous in the account switcher, re-authenticate the active Twitch account, or wait for the authenticated reconnect to finish.",
            ),
            Self::NeedsReauth => f.write_str(
                "Cannot send Twitch chat until the active Twitch account is re-authenticated.",
            ),
            Self::NoAccount => f.write_str("Cannot send Twitch chat without an active Twitch account."),
            Self::NoChatToken { username } => write!(
                f,
                "Cannot send Twitch chat as {username}; the active account has no chat token. Re-authenticate the account."
            ),
            Self::Reconnecting => f.write_str(
                "Cannot send Twitch chat while Echo is still connecting or reconnecting to Twitch IRC.",
            ),
            Self::Disconnected => f.write_str(
                "Cannot send Twitch chat while Twitch IRC is disconnected. Wait for Echo to reconnect.",
            ),
            Self::ClientNotReady => {
                f.write_str("Cannot send Twitch chat until the Twitch IRC connection is ready.")
            }
        }
    }
}

impl From<SendBlock> for String {
    fn from(block: SendBlock) -> Self {
        block.to_string()
    }
}

impl From<SendBlock> for SendError {
    fn from(block: SendBlock) -> Self {
        block.to_string().into()
    }
}

pub fn ensure_authenticated_send_ready() -> Result<(), SendBlock> {
    if is_anonymous_mode() {
        return Err(SendBlock::Anonymous);
    }

    if crate::backend::auth::get_needs_reauth() {
        return Err(SendBlock::NeedsReauth);
    }

    let Some(username) = get_username().filter(|username| !username.trim().is_empty()) else {
        return Err(SendBlock::NoAccount);
    };

    if get_token()
        .as_deref()
        .is_none_or(|token| token.trim().is_empty())
    {
        return Err(SendBlock::NoChatToken { username });
    }

    match get_connection_status() {
        ConnectionStatus::Connected => {}
        ConnectionStatus::Reconnecting => return Err(SendBlock::Reconnecting),
        ConnectionStatus::Disconnected => return Err(SendBlock::Disconnected),
    }

    if get_irc_client().is_none() {
        return Err(SendBlock::ClientNotReady);
    }

    Ok(())
}

pub fn ensure_channel_send_ready(channel: &str) -> Result<String, String> {
    let channel_key = channel.trim_start_matches('#').trim().to_lowercase();
    if channel_key.is_empty() {
        return Err("Cannot send Twitch chat without a channel.".to_string());
    }

    if !is_channel_join_confirmed(&channel_key) {
        return Err(format!("Joining #{channel_key} — try again in a moment"));
    }

    if let Some(status) = crate::backend::irc::room_state::current_send_eligibility(&channel_key) {
        return Err(status.block.text(&channel_key));
    }

    Ok(channel_key)
}

pub(super) fn reply_info_for_confirmed_message(
    channel: &str,
    reply_to_msg_id: &str,
    reply_to_user: &str,
    reply_to_display_name: &str,
) -> ReplyInfo {
    let parent = CHAT_MESSAGES
        .get(&channel.to_lowercase())
        .and_then(|buffer| {
            buffer
                .iter()
                .find(|m| m.id.as_ref() == reply_to_msg_id)
                .map(|m| {
                    let root_id = m.reply.as_ref().map(|reply| Arc::from(reply.root_id()));
                    (Arc::clone(&m.content), root_id)
                })
        });
    let (parent_msg_body, thread_root_id) =
        parent.map_or((None, None), |(content, root_id)| (Some(content), root_id));

    ReplyInfo {
        parent_msg_id: Arc::from(reply_to_msg_id),
        parent_user_login: Arc::from(reply_to_user.to_lowercase()),
        parent_display_name: Arc::from(reply_to_display_name),
        parent_user_id: None,
        parent_msg_body,
        thread_root_id,
    }
}

/// Build a local row only after Twitch has assigned its canonical ID.
pub(super) fn build_confirmed_message(
    channel: &str,
    message: &str,
    message_id: &str,
    reply: Option<ReplyInfo>,
    authenticated_user_id: &str,
) -> Option<ChatMessage> {
    let username = get_username()?;

    let display_name = crate::backend::settings::get_active_account()
        .and_then(|a| a.display_name)
        .unwrap_or_else(|| username.clone());

    let SelfChannelState { color, badges } = get_self_state(channel).unwrap_or_default();

    let (clean_text, is_action) = if let Some(stripped) = action_message_body(message) {
        (stripped.to_string(), true)
    } else {
        (message.to_string(), false)
    };

    let slots: Vec<_> = parse_to_slots(
        &clean_text,
        channel,
        crate::backend::emotes::EmoteSender::new(Some(authenticated_user_id), &username),
        &FxHashMap::default(),
    );
    let structure_hash = compute_structure_hash(&slots);
    let slots: std::sync::Arc<[_]> = slots.into();

    let chat_msg = ChatMessage {
        id: Arc::from(message_id),
        channel: Arc::from(channel.to_lowercase().as_str()),
        emote_lookup_channel: None,
        emote_lookup_source_id: None,
        sender: Arc::from(username.to_lowercase().as_str()),
        display_name: display_name.into(),
        content: clean_text.clone().into(),
        color: color.map(|c| Arc::from(c.as_str())),
        badges: badges.into_iter().map(|b| Arc::from(b.as_str())).collect(),
        timestamp: Utc::now().timestamp_millis(),
        slots,
        structure_hash,
        reply,
        flags: crate::backend::models::MessageFlags {
            is_action,
            ..Default::default()
        },
        twitch_gifs_tag: None,
        twitch_emotes_tag: None,
        user_id: Some(Arc::from(authenticated_user_id)),
        reply_emote_offset: 0,
    };
    Some(chat_msg)
}

pub(super) fn publish_confirmed_message(
    channel: &str,
    message: &str,
    message_id: &str,
    reply: Option<ReplyInfo>,
    authenticated_user_id: &str,
) {
    let channel_key = channel.trim_start_matches('#').trim().to_lowercase();
    let message_id = message_id.trim();
    if channel_key.is_empty() || message_id.is_empty() {
        return;
    }
    if CHAT_MESSAGES
        .get(&channel_key)
        .is_some_and(|buffer| buffer.contains_id(message_id))
    {
        return;
    }
    let Some(mut chat_msg) = build_confirmed_message(
        &channel_key,
        message,
        message_id,
        reply,
        authenticated_user_id,
    ) else {
        return;
    };
    let mut receipts = CONFIRMED_LOCAL_ECHOES.lock();
    if !mark_message_seen(&channel_key, message_id) {
        return;
    }
    receipts.put((channel_key.clone(), message_id.to_string()), ());
    if let Some(reply) = &chat_msg.reply {
        follow_joined_thread(&channel_key, reply.root_id());
    }
    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    let inserted = {
        let mut buffer = CHAT_MESSAGES
            .entry(channel_key.clone())
            .or_insert_with(MessageBuffer::with_default_capacity);
        insert_confirmed_local_row(&mut buffer, &mut chat_msg)
    };
    if !inserted {
        drop(visibility_commit);
        receipts.pop(&(channel_key, message_id.to_string()));
        return;
    }
    crate::backend::history_cache::record_live_chat_message(channel, &chat_msg);
    bump_chat_version();
    // Notify under the gate, like received rows, so the UI appends rows in
    // buffer order and each keeps the zebra parity it was stored with.
    crate::backend::observers::get_observer_registry().notify(
        channel,
        crate::backend::observers::ChannelEvent::NewMessage(chat_msg),
    );
    drop(visibility_commit);
    drop(receipts);
}

/// Send a reply using Helix's reply-parent field. The local row appears only
/// after Twitch returns the reply's real message ID.
pub async fn send_reply(
    channel: &str,
    message: &str,
    reply_to_msg_id: &str,
    reply_to_user: &str,
) -> Result<(), String> {
    let auth = crate::backend::auth::capture_authenticated_user_resource().ok_or(
        "Cannot send Twitch chat until Echo has the active account identity. Re-authenticate the account.",
    )?;
    send_reply_with_auth(channel, message, reply_to_msg_id, reply_to_user, auth)
        .await
        .map_err(|error| error.message)
}

/// Send a reply bound to the account that owned the composer submission.
pub(crate) async fn send_reply_with_auth(
    channel: &str,
    message: &str,
    reply_to_msg_id: &str,
    reply_to_user: &str,
    auth: crate::backend::auth::AuthenticatedUserResource,
) -> Result<(), SendError> {
    crate::bench::reject_live_outbound_user_action("chat reply")?;
    if !auth.is_current() {
        return Err("The active Twitch account changed before the reply was sent.".into());
    }
    let channel_key = ensure_channel_send_ready(channel)?;
    let reply = reply_info_for_confirmed_message(
        &channel_key,
        reply_to_msg_id,
        reply_to_user,
        reply_to_user,
    );
    if let Some(action_body) = action_message_body(message) {
        return send_confirmed_action(&channel_key, action_body, Some(reply), auth).await;
    }
    send_confirmed_helix_message(
        &channel_key,
        message,
        Some(reply_to_msg_id),
        Some(reply),
        false,
        auth,
    )
    .await
    .map(|_| ())
}

#[cfg(test)]
mod duplicate_message_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_repeat_is_varied_by_its_first_usable_space() {
        for (text, expected) in [
            ("one two three", "one  two three"),
            ("KEKW", "KEKW \u{034F}"),
            ("/me one two", "/me one  two"),
            (". .a b", ". .a  b"),
            (".command arg", ".command arg \u{034F}"),
        ] {
            assert_eq!(vary_duplicate(text), expected, "{text}");
        }
    }

    #[test]
    fn a_repeat_with_no_room_left_is_sent_unchanged() {
        let limit = crate::config::TWITCH_MESSAGE_CHAR_LIMIT;
        let without_space = "a".repeat(limit - 1);
        assert_eq!(vary_duplicate(&without_space), without_space);
        assert_ne!(vary_duplicate(&without_space[1..]), without_space[1..]);
        let with_space = format!("a {}", "b".repeat(limit - 2));
        assert_eq!(vary_duplicate(&with_space), with_space);
    }

    #[test]
    fn every_repeat_differs_from_the_message_before_it() {
        let lane = ConfirmedSendLane {
            capacity: Arc::new(tokio::sync::Semaphore::new(1)),
            serial: tokio::sync::Mutex::new(()),
            last_sent: Mutex::new(None),
        };
        let send = |text: &str| {
            let wire = lane
                .wire_text("duplicate-account", "duplicate-channel", text)
                .into_owned();
            lane.note_sent(&wire);
            wire
        };
        assert_eq!(send("a b"), "a b");
        assert_eq!(send("a b"), "a  b");
        assert_eq!(send("a b"), "a b");
        assert_eq!(send("other"), "other");
        assert_eq!(send("a b"), "a b");

        *lane.last_sent.lock() = Instant::now()
            .checked_sub(DUPLICATE_MESSAGE_WINDOW)
            .map(|sent_at| ("a b".to_string(), sent_at));
        assert_eq!(send("a b"), "a b");
    }
}
