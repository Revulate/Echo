//! IRC/Chat commands and message retrieval
//!
//! Handles channel connections, message sending, and message queries.

use super::{ChatMessage, RUNTIME, StreamInfo, block_on_safe};
use crate::backend::commands::helix::{AppliedModeration, ModerationReport};
use crate::backend::ui_actions::{PendingFailedSend, SendDraftOrigin, push_pending_failed_send};
use dashmap::DashMap;
use futures_util::FutureExt;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

/// Connect to a Twitch channel
/// Uses immediate join when IRC is already connected (bypasses 5-second poll)
pub fn connect_channel(channel: &str) {
    if crate::backend::whispers::is_whispers_channel(channel) {
        crate::backend::irc::CHAT_MESSAGES
            .entry(crate::backend::whispers::WHISPERS_CHANNEL.to_string())
            .or_insert_with(|| {
                crate::state::MessageBuffer::new(crate::backend::whispers::MAX_WHISPER_MESSAGES)
            });
        return;
    }
    if echo_core::channel_identity::is_mentions_channel(channel) {
        return;
    }
    crate::backend::irc::note_channel_opened(channel);
    if crate::bench::network_lanes_suppressed() {
        crate::log_irc!(
            debug,
            "Offline benchmark suppressed channel connection for {}",
            channel
        );
        return;
    }
    let channel = channel.to_string();
    crate::backend::emotes::activate_channel_emotes(&channel);
    crate::backend::eventsub::retain_open_channel(&channel);

    let immediate_success = crate::backend::irc::join_channel_immediately(&channel);

    if immediate_success {
        crate::log_irc!(
            info,
            "Immediate join succeeded for {}, spawning history + EventSub in parallel",
            channel
        );
        let channel_for_history = channel.clone();
        let channel_for_eventsub = channel.clone();

        RUNTIME.spawn(async move {
            crate::backend::irc::spawn_history_load(channel_for_history).await;
        });
        RUNTIME.spawn(async move {
            setup_eventsub_for_channel(&channel_for_eventsub).await;
        });
        return;
    }

    crate::log_irc!(
        debug,
        "Immediate join not available, using async connection for {}",
        channel
    );
    RUNTIME.spawn(async move {
        crate::backend::irc::connect_and_listen(channel.clone()).await;

        setup_eventsub_for_channel(&channel).await;
    });
}

/// Set up EventSub subscription for a channel (extracted for reuse)
async fn setup_eventsub_for_channel(channel: &str) {
    if crate::backend::settings::get_token().is_some() {
        crate::backend::auth::wait_for_auth_initialization().await;
    }

    let token = crate::backend::settings::get_token();
    crate::log_net!(
        debug,
        "EventSub check for {}: token present = {}",
        channel,
        token.is_some()
    );

    if let Some(token) = token {
        crate::log_net!(debug, "Getting broadcaster ID for {}", channel);
        match crate::backend::twitch_api::get_user_id_helix(channel, &token).await {
            Ok(broadcaster_id) => {
                crate::log_net!(
                    info,
                    "Subscribing to EventSub for channel {} (id: {})",
                    channel,
                    broadcaster_id
                );
                crate::backend::eventsub::subscribe_channel(channel, &broadcaster_id);
            }
            Err(e) => {
                crate::log_net!(
                    warn,
                    "Failed to get channel ID for EventSub subscription: {}",
                    e
                );
            }
        }
    }
}

struct ComposerSendCompletion {
    channel: String,
    action: &'static str,
    origin: Option<SendDraftOrigin>,
}

impl ComposerSendCompletion {
    fn new(channel: &str, action: &'static str, origin: Option<SendDraftOrigin>) -> Self {
        Self {
            channel: channel.to_string(),
            action,
            origin,
        }
    }

    fn accepted(&mut self) {
        if let Some(origin) = self.origin.take() {
            crate::backend::ui_actions::push_pending_completed_send(
                crate::backend::ui_actions::PendingCompletedSend {
                    origin,
                    channel: self.channel.clone(),
                },
            );
        }
    }

    fn failed(&mut self, error: &crate::backend::irc::SendError) {
        report_send_failure(&self.channel, self.action, error, self.origin.take());
    }
}

impl Drop for ComposerSendCompletion {
    fn drop(&mut self) {
        if let Some(origin) = self.origin.take() {
            push_pending_failed_send(PendingFailedSend {
                origin,
                channel: self.channel.clone(),
                action: self.action,
                error: "The send ended without confirmation — check chat".to_string(),
                delivery_unknown: true,
            });
        }
    }
}

fn publish_send_failure(channel: &str, action: &str, error: &str, delivery_unknown: bool) {
    let outcome = if delivery_unknown {
        "not confirmed"
    } else {
        "not sent"
    };
    publish_command_error(channel, &format!("{action} {outcome}"), error);
}

/// Hand a rejected composer send back to its split, or post the error row
/// directly when the send did not come from a composer draft.
fn report_send_failure(
    channel: &str,
    action: &'static str,
    error: &crate::backend::irc::SendError,
    origin: Option<SendDraftOrigin>,
) {
    match origin {
        Some(origin) => push_pending_failed_send(PendingFailedSend {
            origin,
            channel: channel.to_string(),
            action,
            error: error.message.clone(),
            delivery_unknown: error.delivery_unknown,
        }),
        None => publish_send_failure(channel, action, &error.message, error.delivery_unknown),
    }
}

/// Error row for a rejected composer send; `recall_hint` points at input
/// history when the text could not go back into the draft.
pub fn publish_failed_send_row(
    channel: &str,
    action: &str,
    error: &str,
    recall_hint: bool,
    delivery_unknown: bool,
) {
    if recall_hint {
        let detail = trim_error_detail(error, 1024, "No error details were provided.");
        publish_command_error(
            channel,
            &format!(
                "{action} {}",
                if delivery_unknown {
                    "not confirmed"
                } else {
                    "not sent"
                }
            ),
            &format!("{detail} (\u{2191} to recall)"),
        );
    } else {
        publish_send_failure(channel, action, error, delivery_unknown);
    }
}

/// Keep command/send failures in the originating chat so they remain readable
/// after a transient notification would have disappeared.
pub(super) fn publish_command_error(channel: &str, action: &str, error: &str) {
    let text = format!(
        "{action}: {}",
        trim_error_detail(error, 1024, "No error details were provided.")
    );
    crate::backend::irc::add_system_message(
        channel.trim().trim_start_matches('#'),
        &text,
        crate::backend::models::SystemMessageType::Error {
            message: text.clone(),
        },
    );
}

fn push_command_success_feedback(channel: &str, status: &str) {
    let status = status.trim();
    if status.is_empty() {
        return;
    }

    let channel = channel.trim().trim_start_matches('#');
    if channel.is_empty() {
        crate::backend::push_ui_action(crate::backend::UiAction::ShowSuccessToast {
            message: status.to_string(),
            detail: None,
        });
        return;
    }

    crate::backend::irc::add_system_message(
        channel,
        status,
        crate::backend::models::SystemMessageType::Info,
    );
}

/// Typed-command moderation feedback: which mod-log action a slash command
/// maps to, the label used for synthesized success text, and the generic
/// message shown instead of details while streamer mode hides mod actions.
struct ModerationCommandFeedback {
    action_type: Option<crate::backend::components::mod_log::ModActionType>,
    action_label: &'static str,
    hidden_message: &'static str,
}

fn moderation_command_feedback(command: &str) -> Option<ModerationCommandFeedback> {
    use crate::backend::components::mod_log::ModActionType;

    let (action_type, action_label, hidden_message) = match command {
        "timeout" | "to" => (
            Some(ModActionType::Timeout),
            "Timed out",
            "Timed out a user.",
        ),
        "ban" | "banid" => (Some(ModActionType::Ban), "Banned", "Banned a user."),
        "unban" | "untimeout" => (
            Some(ModActionType::Unban),
            "Removed ban or timeout for",
            "Removed a ban or timeout.",
        ),
        "delete" => (
            Some(ModActionType::Delete),
            "Deleted message",
            "Deleted a message.",
        ),
        "clear" => (
            Some(ModActionType::Clear),
            "Cleared chat in",
            "Cleared chat.",
        ),
        "mod" => (
            Some(ModActionType::Mod),
            "Added moderator",
            "Added a moderator.",
        ),
        "unmod" => (
            Some(ModActionType::Unmod),
            "Removed moderator",
            "Removed a moderator.",
        ),
        "vip" => (Some(ModActionType::Vip), "Added VIP", "Added a VIP."),
        "unvip" => (Some(ModActionType::Unvip), "Removed VIP", "Removed a VIP."),
        "warn" => (Some(ModActionType::Warning), "Warned", "Warned a user."),
        "block" | "ignore" => (None, "Blocked", "Blocked a user."),
        "unblock" | "unignore" => (None, "Unblocked", "Unblocked a user."),
        _ => return None,
    };
    Some(ModerationCommandFeedback {
        action_type,
        action_label,
        hidden_message,
    })
}

/// Extract the lowercased slash-command token from an expanded input line.
fn slash_command_token(message: &str) -> Option<String> {
    let first = message.split_whitespace().next()?;
    let command = first.strip_prefix('/')?;
    if command.is_empty() {
        return None;
    }
    Some(command.to_ascii_lowercase())
}

/// First typed argument of the command, stripped of @ and leading #.
fn first_command_arg(message: &str) -> Option<&str> {
    let mut parts = message.split_whitespace();
    parts.next()?;
    parts
        .next()
        .map(|arg| arg.trim_start_matches('@').trim_start_matches('#'))
        .filter(|arg| !arg.is_empty())
}

/// Success text for one applied moderation command, preferring what the
/// command itself reported.
fn moderation_status_text(
    target: Option<&str>,
    applied: &AppliedModeration,
    feedback: &ModerationCommandFeedback,
) -> String {
    let status = applied.status.as_deref().map(str::trim);
    match (status.filter(|status| !status.is_empty()), target) {
        (Some(status), _) => status.to_string(),
        (None, Some(target)) => {
            format!("{} {target} in #{}", feedback.action_label, applied.channel)
        }
        (None, None) => format!("{} #{}", feedback.action_label, applied.channel),
    }
}

fn push_moderation_command_feedback(
    target: Option<&str>,
    applied: &[AppliedModeration],
    feedback: &ModerationCommandFeedback,
) {
    for applied in applied {
        let Some(action_type) = feedback.action_type else {
            break;
        };
        crate::backend::components::mod_log::record_local_mod_action(
            action_type,
            target.unwrap_or(&applied.channel).to_string(),
            applied.channel.clone(),
            moderation_status_text(target, applied, feedback),
        );
    }

    let visible = match applied {
        [] => return,
        [applied] => moderation_status_text(target, applied, feedback),
        several => {
            let channels: Vec<_> = several
                .iter()
                .map(|applied| format!("#{}", applied.channel))
                .collect();
            format!(
                "{} {} in {}",
                feedback.action_label,
                target.unwrap_or_default(),
                channels.join(", ")
            )
        }
    };
    super::moderation::push_moderation_success_toast(visible, feedback.hidden_message);
}

/// Trims `error`, caps it at `max_chars` characters (appending `...` when cut),
/// and returns `empty_fallback` when nothing remains.
pub(crate) fn trim_error_detail(error: &str, max_chars: usize, empty_fallback: &str) -> String {
    let error = error.trim();
    let mut detail: String = error.chars().take(max_chars).collect();
    if error.chars().count() > max_chars {
        detail.push_str("...");
    }
    if detail.is_empty() {
        empty_fallback.to_string()
    } else {
        detail
    }
}

/// Commands whose argument is data to pass on as typed, not text for chat.
const LITERAL_ARGUMENT_COMMANDS: &[&str] = &[
    "copy",
    "debug-enable-logfile",
    "debug-relaunch-with-logfile",
    "delete",
    "fakemsg",
    "openurl",
    "raw",
    "themefile",
    "themefile-export",
];

/// The text to send for a submission, with emoji shortcodes such as `:joy:`
/// replaced. A code that names an emote usable in `channel` stays that emote.
fn with_emoji_shortcodes(channel: &str, message: String) -> String {
    if slash_command_token(&message)
        .is_some_and(|command| LITERAL_ARGUMENT_COMMANDS.contains(&command.as_str()))
    {
        return message;
    }
    let is_emote =
        |name: &str| crate::backend::emotes::get_emote_fast_case_sensitive(channel, name).is_some();
    match crate::backend::emoji::replace_shortcodes(&message, is_emote) {
        Cow::Borrowed(_) => message,
        Cow::Owned(replaced) => replaced,
    }
}

/// Send a message to a channel (async-friendly, spawns task)
/// Returns immediately without blocking the UI thread
pub fn send_message_async(channel: String, message: String) {
    send_message_from_draft_async(channel, message, None);
}

/// [`send_message_async`] for a composer draft that goes back to `origin` on rejection.
pub fn send_message_from_draft_async(
    channel: String,
    message: String,
    origin: Option<SendDraftOrigin>,
) {
    let mut completion = ComposerSendCompletion::new(&channel, "Message", origin);
    if let Err(error) = crate::bench::reject_live_outbound_user_action("chat message") {
        crate::log_irc!(warn, "{error}");
        completion.failed(&error.into());
        return;
    }
    let send_auth = crate::backend::auth::capture_authenticated_user_resource();
    RUNTIME.spawn(async move {
        let message = with_emoji_shortcodes(&channel, message);
        let result = match send_auth {
            Some(auth) => crate::backend::irc::send_message_with_auth(&channel, &message, auth).await,
            None => Err("No authenticated Twitch account was ready when this message was submitted. Log in and try again.".into()),
        };
        if let Err(e) = result {
            crate::log_irc!(error, "Failed to send message to {}: {}", channel, e);
            completion.failed(&e);
        } else {
            completion.accepted();
            crate::backend::chat_color_cycler::on_chat_message_sent();
        }
    });
}

/// Send a message, trying command dispatch first
/// If input starts with /, route through command engine
/// Otherwise send as regular chat message
pub fn send_message_or_command_async(channel: String, message: String) {
    send_message_or_command_from_draft_async(channel, message, None);
}

/// Dispatch a composer submission with account-bound outcome feedback.
pub fn send_message_or_command_from_draft_async(
    channel: String,
    message: String,
    origin: Option<SendDraftOrigin>,
) {
    let command_channel = channel.clone();
    submit_message_or_command(channel, origin, async move {
        Ok(
            crate::backend::commands::expand_custom_command(&command_channel, &message)
                .await
                .unwrap_or(message),
        )
    });
}

/// Run a custom command's `response` on a chat message picked in its menu.
pub fn run_command_on_message(
    channel: String,
    response: String,
    message: crate::backend::commands::CommandMessage,
) {
    let command_channel = channel.clone();
    submit_message_or_command(channel, None, async move {
        crate::backend::commands::expand_command_on_message(&response, &command_channel, &message)
            .await
    });
}

/// Run `text` as a built-in command, or send it as a message. An `Err` is
/// reported instead of being sent.
fn submit_message_or_command(
    channel: String,
    origin: Option<SendDraftOrigin>,
    text: impl Future<Output = Result<String, &'static str>> + Send + 'static,
) {
    let mut completion = ComposerSendCompletion::new(&channel, "Command", origin);
    if echo_core::channel_identity::is_mentions_channel(&channel) {
        completion.failed(&"Mentions come from many channels. Open the one you mean first.".into());
        return;
    }
    if let Err(error) = crate::bench::reject_live_outbound_user_action("chat submission") {
        crate::log_irc!(warn, "{error}");
        completion.failed(&error.into());
        return;
    }
    let moderation_auth = crate::backend::auth::capture_authenticated_user_resource();
    let send_auth = moderation_auth.clone();
    RUNTIME.spawn(async move {
        let message = match text.await {
            Ok(message) => message,
            Err(error) => {
                completion.failed(&error.into());
                return;
            }
        };
        let message = with_emoji_shortcodes(&channel, message);
        let (result, moderation) = match crate::backend::commands::helix::execute_typed_moderation_command(
            &channel,
            &message,
            moderation_auth,
        )
        .await
        {
            Some(fenced) => match fenced.publication() {
                crate::backend::commands::helix::FencedModerationCommandPublication::Publish(result, report) => {
                    (result, Some(report))
                }
                crate::backend::commands::helix::FencedModerationCommandPublication::Suppress {
                    remote_request_reported_success,
                } => {
                    if remote_request_reported_success {
                        crate::log_auth!(
                            debug,
                            "Suppressed stale typed moderation success; Twitch may have applied the request for the previous account"
                        );
                    } else {
                        crate::log_auth!(
                            debug,
                            "Suppressed stale typed moderation result; it did not report success, but Twitch may have applied the prior-account request"
                        );
                    }
                    return;
                }
            },
            None => (
                crate::backend::commands::execute_command(&channel, &message).await,
                None,
            ),
        };
        match result {
            crate::backend::commands::CommandResult::NotACommand => {
                if crate::backend::whispers::is_whispers_channel(&channel) {
                    completion.failed(&"Use /w <user> <message> or /r <message> in the Whispers split.".into());
                    return;
                }
                let result = match send_auth {
                    Some(auth) => crate::backend::irc::send_message_with_auth(&channel, &message, auth).await,
                    None => Err("No authenticated Twitch account was ready when this message was submitted. Log in and try again.".into()),
                };
                if let Err(e) = result {
                    crate::log_irc!(error, "Failed to send message to {}: {}", channel, e);
                    completion.failed(&e);
                } else {
                    completion.accepted();
                    crate::backend::chat_color_cycler::on_chat_message_sent();
                }
            }
            crate::backend::commands::CommandResult::Success(status) => {
                let report = moderation.unwrap_or_else(|| ModerationReport {
                    target: first_command_arg(&message).map(str::to_string),
                    applied: vec![AppliedModeration {
                        channel: channel.trim().trim_start_matches('#').to_string(),
                        status: status.clone(),
                    }],
                    failures: None,
                    delivery_unknown: false,
                });
                if matches!(slash_command_token(&message).as_deref(), Some("unban" | "untimeout"))
                    && let Some(target) = report.target.as_deref()
                    && let Some(target_id) = target.strip_prefix("id:").map(str::to_string)
                        .or_else(|| crate::backend::twitch_api::get_cached_channel_id(target))
                    && let Some(auth) = send_auth.as_ref()
                {
                    auth.commit_if_current(|| {
                        for applied in &report.applied {
                            crate::backend::irc::room_state::clear_send_restriction_for_user(&applied.channel, &target_id);
                        }
                    });
                }
                completion.accepted();
                if let Some(failures) = report.failures.as_deref() {
                    let action = if report.delivery_unknown {
                        "Not confirmed in every channel"
                    } else {
                        "Not applied in every channel"
                    };
                    publish_command_error(&channel, action, failures);
                }
                if let Some(msg) = status.as_deref() {
                    crate::log_irc!(info, "Command success: {}", msg);
                }
                let moderation_feedback = slash_command_token(&message)
                    .as_deref()
                    .and_then(moderation_command_feedback);
                if let Some(feedback) = moderation_feedback {
                    push_moderation_command_feedback(
                        report.target.as_deref(),
                        &report.applied,
                        &feedback,
                    );
                } else if let Some(msg) = status
                    && !slash_command_token(&message).is_some_and(|command| {
                        crate::backend::irc::report_command(
                            channel.trim().trim_start_matches('#'),
                            &command,
                            msg.trim(),
                        )
                    })
                {
                    push_command_success_feedback(&channel, &msg);
                }
            }
            crate::backend::commands::CommandResult::Error(err) => {
                crate::log_irc!(error, "Command error: {}", err);
                completion.failed(&crate::backend::irc::SendError { message: err, delivery_unknown: false });
            }
            crate::backend::commands::CommandResult::DeliveryUnknown(err) => {
                crate::log_irc!(error, "Command outcome unknown: {}", err);
                completion.failed(&crate::backend::irc::SendError { message: err, delivery_unknown: true });
            }
        }
    });
}

/// Open the chatter list for a channel from UI affordances outside chat input.
pub fn open_chatter_list_async(channel: String) {
    let channel = channel.trim_start_matches('#').trim().to_lowercase();
    if channel.is_empty() {
        return;
    }

    crate::backend::push_ui_action(crate::backend::UiAction::OpenChatterListLoading {
        channel: channel.clone(),
    });
    crate::managers::frame_rate_controller::record_activity();

    RUNTIME.spawn(async move {
        match crate::backend::commands::helix::cmd_chatters(&channel).await {
            crate::backend::commands::CommandResult::Success(status) => {
                if let Some(message) = status {
                    crate::log_irc!(info, "Chatter list loaded: {}", message);
                }
            }
            crate::backend::commands::CommandResult::Error(error)
            | crate::backend::commands::CommandResult::DeliveryUnknown(error) => {
                crate::log_irc!(
                    warn,
                    "Failed to load chatter list for #{}: {}",
                    channel,
                    error
                );
                publish_command_error(&channel, "Failed to load chatter list", &error);
            }
            crate::backend::commands::CommandResult::NotACommand => {}
        }
        crate::managers::frame_rate_controller::record_activity();
    });
}

/// Send a reply to a message (async-friendly, spawns task)
/// Returns immediately without blocking the UI thread
pub fn send_reply_async(
    channel: String,
    message: String,
    reply_to_msg_id: String,
    reply_to_user: String,
) {
    send_reply_from_draft_async(channel, message, reply_to_msg_id, reply_to_user, None);
}

/// [`send_reply_async`] for a composer draft that goes back to `origin` on rejection.
pub fn send_reply_from_draft_async(
    channel: String,
    message: String,
    reply_to_msg_id: String,
    reply_to_user: String,
    origin: Option<SendDraftOrigin>,
) {
    let mut completion = ComposerSendCompletion::new(&channel, "Reply", origin);
    if let Err(error) = crate::bench::reject_live_outbound_user_action("chat reply") {
        crate::log_irc!(warn, "{error}");
        completion.failed(&error.into());
        return;
    }
    let send_auth = crate::backend::auth::capture_authenticated_user_resource();
    RUNTIME.spawn(async move {
        let message = with_emoji_shortcodes(&channel, message);
        let result = match send_auth {
            Some(auth) => crate::backend::irc::send_reply_with_auth(
                &channel, &message, &reply_to_msg_id, &reply_to_user, auth
            ).await,
            None => Err("No authenticated Twitch account was ready when this reply was submitted. Log in and try again.".into()),
        };
        if let Err(e) = result {
            crate::log_irc!(error, "Failed to send reply to {}: {}", channel, e);
            completion.failed(&e);
        } else { completion.accepted(); }
    });
}

/// Upload a pasted RGBA clipboard image using the configured image uploader.
///
/// Returns true when the paste was handled as an image upload. A false return
/// means the caller should fall back to normal text paste behavior.
pub fn upload_pasted_image_async(
    channel: String,
    split_id: crate::state::SplitId,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
) -> bool {
    let config = crate::backend::settings::get_image_uploader_config();
    if !config.enabled || !config.paste_upload_enabled {
        return false;
    }

    let channel = channel.trim_start_matches('#').to_lowercase();
    if channel.is_empty() {
        return false;
    }
    if let Err(error) = crate::bench::reject_live_outbound_user_action("image paste upload") {
        crate::log_irc!(warn, "{error}");
        add_upload_error(&channel, &error);
        return true;
    }

    let job = crate::backend::upload_coordinator::UploadJob {
        channel: channel.clone(),
        split_id,
        config: Arc::new(config),
        source: crate::backend::upload_coordinator::UploadSource::ClipboardRgba {
            width,
            height,
            rgba,
        },
    };
    match crate::backend::upload_coordinator::enqueue_batch(vec![job]) {
        Ok(worker_token) => start_upload_worker(worker_token),
        Err(reason) => {
            reject_upload_queue(&channel, reason);
        }
    }

    true
}

/// Upload dropped or pasted local image files using the configured image
/// uploader.
///
/// Returns the number of paths accepted for background processing. A zero
/// return means the files were not handled and callers can ignore them.
pub fn upload_image_files_async(
    channel: String,
    split_id: crate::state::SplitId,
    paths: Vec<PathBuf>,
    source: crate::backend::image_uploader::ImageFileSource,
) -> usize {
    let config = crate::backend::settings::get_image_uploader_config();
    if !source.upload_enabled(&config) || paths.is_empty() {
        return 0;
    }

    let channel = channel.trim_start_matches('#').to_lowercase();
    if channel.is_empty() {
        return 0;
    }
    if let Err(error) = crate::bench::reject_live_outbound_user_action("image file upload") {
        crate::log_irc!(warn, "{error}");
        add_upload_error(&channel, &error);
        return 0;
    }

    let count = paths.len();
    let config = Arc::new(config);
    let jobs = paths
        .into_iter()
        .map(|path| crate::backend::upload_coordinator::UploadJob {
            channel: channel.clone(),
            split_id,
            config: config.clone(),
            source: crate::backend::upload_coordinator::UploadSource::DroppedFile { path },
        })
        .collect();
    match crate::backend::upload_coordinator::enqueue_batch(jobs) {
        Ok(worker_token) => {
            start_upload_worker(worker_token);
            count
        }
        Err(reason) => {
            reject_upload_queue(&channel, reason);
            0
        }
    }
}

fn start_upload_worker(worker_token: Option<u64>) {
    if let Some(worker_token) = worker_token {
        RUNTIME.spawn(run_upload_worker(worker_token));
    }
}

fn reject_upload_queue(channel: &str, reason: crate::backend::upload_coordinator::AdmissionError) {
    crate::log_irc!(
        warn,
        channel,
        ?reason,
        max_items = crate::backend::upload_coordinator::MAX_UPLOAD_ITEMS,
        max_retained_bytes = crate::backend::upload_coordinator::MAX_RETAINED_UPLOAD_BYTES,
        "Image upload rejected by bounded coordinator"
    );
    add_upload_error(
        channel,
        &format!(
            "Image upload not queued: the {}-item / {} upload queue is full.",
            crate::backend::upload_coordinator::MAX_UPLOAD_ITEMS,
            crate::backend::image_uploader::format_upload_size(
                crate::backend::upload_coordinator::MAX_RETAINED_UPLOAD_BYTES as u64,
            )
        ),
    );
}

async fn run_upload_worker(worker_token: u64) {
    let _worker_lease = crate::backend::upload_coordinator::worker_lease(worker_token);
    while let Some(reservation) = crate::backend::upload_coordinator::take_next(worker_token) {
        let panic_channel = reservation.channel().to_string();
        let result = AssertUnwindSafe(process_reserved_upload(reservation))
            .catch_unwind()
            .await;
        if result.is_err() {
            crate::log_irc!(
                error,
                channel = %panic_channel,
                "Image upload job panicked; continuing bounded queue"
            );
            add_upload_error(
                &panic_channel,
                "Image upload failed unexpectedly; queued uploads will continue.",
            );
        }
    }
}

async fn process_reserved_upload(
    mut reservation: crate::backend::upload_coordinator::UploadReservation,
) {
    let Some(job) = reservation.take_job() else {
        return;
    };
    let crate::backend::upload_coordinator::UploadJob {
        channel,
        split_id,
        config,
        source,
    } = job;

    match source {
        crate::backend::upload_coordinator::UploadSource::ClipboardRgba {
            width,
            height,
            rgba,
        } => {
            upload_clipboard_image(
                &channel,
                split_id,
                &config,
                width,
                height,
                rgba,
                &mut reservation,
            )
            .await;
        }
        crate::backend::upload_coordinator::UploadSource::DroppedFile { path } => {
            upload_image_file_for_channel(&channel, split_id, &config, path, &mut reservation)
                .await;
        }
    }
}

async fn upload_clipboard_image(
    channel: &str,
    split_id: crate::state::SplitId,
    config: &crate::backend::image_uploader::ImageUploaderConfig,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
    reservation: &mut crate::backend::upload_coordinator::UploadReservation,
) {
    let source_size = rgba.len();
    let source_capacity = rgba.capacity();
    crate::backend::irc::add_system_message(
        channel,
        &format!(
            "Uploading pasted image ({}x{}, {})…",
            width,
            height,
            crate::backend::image_uploader::format_upload_size(source_size as u64)
        ),
        crate::backend::models::SystemMessageType::UploadStart,
    );

    let encoded = RUNTIME
        .spawn_blocking(move || {
            crate::backend::image_uploader::encode_rgba_png(width, height, rgba)
        })
        .await;
    let png = match encoded {
        Ok(Ok(png)) => png,
        Ok(Err(err)) => {
            add_upload_error(channel, &format!("Image upload failed: {err}"));
            return;
        }
        Err(err) => {
            add_upload_error(
                channel,
                &format!("Image upload failed while encoding clipboard data: {err}"),
            );
            return;
        }
    };

    if png.capacity() > source_capacity
        && !reservation.reserve_additional_bytes(png.capacity() - source_capacity)
    {
        add_upload_error(
            channel,
            "Image upload stopped: the encoded image exceeds the upload memory budget.",
        );
        return;
    }

    crate::backend::upload_coordinator::wait_for_provider_request_slot().await;
    let filename = format!("echo-paste-{}.png", chrono::Utc::now().timestamp_millis());
    match crate::backend::image_uploader::upload_image_bytes(config, &filename, "image/png", png)
        .await
    {
        Ok(result) => add_upload_success(channel, split_id, config, &filename, "image/png", result),
        Err(err) => add_upload_error(channel, &format!("Image upload failed: {err}")),
    }
}

async fn upload_image_file_for_channel(
    channel: &str,
    split_id: crate::state::SplitId,
    config: &crate::backend::image_uploader::ImageUploaderConfig,
    path: PathBuf,
    reservation: &mut crate::backend::upload_coordinator::UploadReservation,
) {
    let file_label = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string());

    let Some(mime_type) = crate::backend::image_uploader::mime_type_for_image_path(&path) else {
        add_upload_error(
            channel,
            &format!("Unsupported upload file type: {file_label}"),
        );
        return;
    };

    let metadata = match tokio::fs::metadata(&path).await {
        Ok(metadata) => metadata,
        Err(err) => {
            add_upload_error(
                channel,
                &format!("Could not read upload file metadata for {file_label}: {err}"),
            );
            return;
        }
    };
    if !metadata.is_file() {
        add_upload_error(channel, &format!("Upload path is not a file: {file_label}"));
        return;
    }
    if metadata.len() == 0 {
        add_upload_error(
            channel,
            &format!("Cannot upload an empty file: {file_label}"),
        );
        return;
    }
    if metadata.len() > config.max_upload_bytes {
        add_upload_error(
            channel,
            &format!(
                "{} is larger than the configured {} byte upload limit",
                file_label, config.max_upload_bytes
            ),
        );
        return;
    }

    let Ok(file_size) = usize::try_from(metadata.len()) else {
        add_upload_error(
            channel,
            &format!("Upload file is too large for this platform: {file_label}"),
        );
        return;
    };
    if !reservation.reserve_additional_bytes(file_size) {
        add_upload_error(
            channel,
            "Image upload not started: the upload memory budget is full.",
        );
        return;
    }

    crate::backend::irc::add_system_message(
        channel,
        &format!(
            "Uploading {} ({})…",
            file_label,
            crate::backend::image_uploader::format_upload_size(metadata.len())
        ),
        crate::backend::models::SystemMessageType::UploadStart,
    );

    let bytes = match tokio::fs::read(&path).await {
        Ok(bytes) => bytes,
        Err(err) => {
            add_upload_error(
                channel,
                &format!("Could not read upload file {file_label}: {err}"),
            );
            return;
        }
    };
    if bytes.capacity() > file_size
        && !reservation.reserve_additional_bytes(bytes.capacity() - file_size)
    {
        add_upload_error(
            channel,
            "Image upload stopped: the file exceeds the upload memory budget.",
        );
        return;
    }

    crate::backend::upload_coordinator::wait_for_provider_request_slot().await;
    match crate::backend::image_uploader::upload_image_bytes(config, &file_label, mime_type, bytes)
        .await
    {
        Ok(result) => add_upload_success(channel, split_id, config, &file_label, mime_type, result),
        Err(err) => add_upload_error(channel, &format!("Image upload failed: {err}")),
    }
}

fn add_upload_success(
    channel: &str,
    split_id: crate::state::SplitId,
    config: &crate::backend::image_uploader::ImageUploaderConfig,
    file_name: &str,
    mime_type: &str,
    result: crate::backend::image_uploader::UploadResult,
) {
    let copy_suffix = if config.copy_link_after_upload {
        match crate::utils::set_clipboard_text(&result.image_link) {
            Ok(()) => " and copied link".to_string(),
            Err(err) => {
                crate::log_ui!(warn, "Failed to copy uploaded image link: {err}");
                format!(" (copy failed: {err})")
            }
        }
    } else {
        String::new()
    };
    // Anyone holding the deletion link can remove the image, so it stays out
    // of chat while streamer mode is active; upload history still keeps it.
    let hide_deletion_link = crate::backend::streamer_mode::is_streamer_mode_active();
    let delete_suffix = match result.deletion_link.as_ref() {
        Some(_) if hide_deletion_link => " (delete link saved in upload history)".to_string(),
        Some(delete_url) => format!(" Delete: {delete_url}"),
        None => String::new(),
    };
    let shown_deletion_link = if hide_deletion_link {
        None
    } else {
        result.deletion_link.clone()
    };
    crate::backend::upload_history::record_upload(
        result.image_link.clone(),
        result.deletion_link.clone(),
        file_name,
        mime_type,
        channel,
    );
    crate::backend::push_ui_action(crate::backend::UiAction::InsertUploadedLink {
        split_id,
        channel: channel.to_string(),
        url: result.image_link.clone(),
    });
    crate::backend::irc::add_system_message(
        channel,
        &format!(
            "Uploaded image{}: {}{}",
            copy_suffix, result.image_link, delete_suffix
        ),
        crate::backend::models::SystemMessageType::UploadSuccess {
            url: result.image_link,
            delete_url: shown_deletion_link,
        },
    );
}

fn add_upload_error(channel: &str, message: &str) {
    crate::backend::irc::add_system_message(
        channel,
        message,
        crate::backend::models::SystemMessageType::UploadError {
            error: message.to_string(),
        },
    );
}

/// Local buffered context for a user in one channel.
#[derive(Clone, Debug, Default)]
pub struct UserMessageContext {
    pub recent_messages: Vec<ChatMessage>,
    pub buffered_message_count: usize,
    pub first_seen_timestamp: Option<i64>,
    pub last_seen_timestamp: Option<i64>,
    pub latest_display_name: Option<String>,
    pub latest_color: Option<String>,
    pub latest_badges: Vec<String>,
    pub latest_user_id: Option<String>,
}

/// Get messages for a channel
/// Clones only the requested visible tail under the short visibility gate.
pub fn get_messages(channel: &str, limit: u32) -> Vec<ChatMessage> {
    let result = crate::backend::irc::visible_channel_messages_tail(channel, limit as usize);

    for msg in &result {
        if let Some(ref color) = msg.color {
            crate::backend::irc::cache_user_color(&msg.sender, color);
        }
    }

    result
}

/// Get recent messages and local session metadata for a user.
///
/// This intentionally stays local and non-blocking for user cards. Followage,
/// subage, and other live account facts can be layered on later without making
/// the card wait on Helix.
pub fn get_user_message_context(channel: &str, username: &str, limit: u32) -> UserMessageContext {
    let limit = limit as usize;
    let username_lower = username.to_lowercase();
    let mut context = UserMessageContext::default();
    let mut recent_messages = VecDeque::with_capacity(limit.max(1));

    {
        let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
        if crate::backend::blocked_users::resident_visibility_revoked() {
            return context;
        }
        let channel = channel.to_lowercase();
        let pending_ids = crate::backend::blocked_users::pending_channel_row_ids_commit_held(
            &visibility_commit,
            &channel,
        );
        let Some(buffer) = crate::backend::irc::CHAT_MESSAGES.get(&channel) else {
            return context;
        };

        for msg in buffer.iter() {
            if pending_ids.contains(msg.id.as_ref()) {
                continue;
            }
            let sender_matches = msg.sender.as_ref().eq_ignore_ascii_case(&username_lower);
            let target_matches = msg
                .flags
                .target_user
                .as_deref()
                .is_some_and(|target| target.eq_ignore_ascii_case(&username_lower));
            if !sender_matches && !target_matches {
                continue;
            }

            if sender_matches && !msg.flags.is_system {
                context.buffered_message_count += 1;
                if context.first_seen_timestamp.is_none() {
                    context.first_seen_timestamp = Some(msg.timestamp);
                }
                context.last_seen_timestamp = Some(msg.timestamp);

                if !msg.display_name.is_empty() {
                    context.latest_display_name = Some(msg.display_name.to_string());
                }
                if let Some(color) = msg.color.as_ref() {
                    context.latest_color = Some(color.to_string());
                }
                if !msg.badges.is_empty() {
                    context.latest_badges = msg.badges.iter().map(ToString::to_string).collect();
                }
                if let Some(user_id) = msg.user_id.as_ref() {
                    context.latest_user_id = Some(user_id.to_string());
                }
            }

            if limit > 0 {
                if recent_messages.len() == limit {
                    recent_messages.pop_front();
                }
                recent_messages.push_back(msg.clone());
            }
        }
        drop(buffer);
        drop(visibility_commit);
    }

    context.recent_messages = recent_messages.into_iter().collect();
    context
}

/// Fingerprint of everything `get_user_message_context` would expose for a user.
///
/// Mirrors that function's visibility filter but hashes instead of cloning, so a
/// caller polling for updates can skip the rebuild while nothing it renders has
/// changed. Returns 0 for the cases that produce an empty context (revoked
/// visibility, no buffer); every other result is non-zero.
pub fn get_user_message_context_fingerprint(channel: &str, username: &str) -> u64 {
    use std::hash::{Hash, Hasher};

    let username_lower = username.to_lowercase();

    let visibility_commit = crate::backend::blocked_users::visibility_commit_guard();
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return 0;
    }
    let channel = channel.to_lowercase();
    let pending_ids = crate::backend::blocked_users::pending_channel_row_ids_commit_held(
        &visibility_commit,
        &channel,
    );
    let Some(buffer) = crate::backend::irc::CHAT_MESSAGES.get(&channel) else {
        return 0;
    };

    let mut hasher = rustc_hash::FxHasher::default();
    let mut matched: usize = 0;
    for msg in buffer.iter() {
        if pending_ids.contains(msg.id.as_ref()) {
            continue;
        }
        let sender_matches = msg.sender.as_ref().eq_ignore_ascii_case(&username_lower);
        let target_matches = msg
            .flags
            .target_user
            .as_deref()
            .is_some_and(|target| target.eq_ignore_ascii_case(&username_lower));
        if !sender_matches && !target_matches {
            continue;
        }

        matched += 1;
        msg.id.hash(&mut hasher);
        msg.timestamp.hash(&mut hasher);
        msg.structure_hash.hash(&mut hasher);
        msg.content.hash(&mut hasher);
        msg.flags.is_deleted.hash(&mut hasher);
        msg.display_name.hash(&mut hasher);
        msg.color.hash(&mut hasher);
        msg.badges.hash(&mut hasher);
        msg.user_id.hash(&mut hasher);
    }
    drop(buffer);
    drop(visibility_commit);

    matched.hash(&mut hasher);
    hasher.finish() | 1
}

/// Get recent chatters for autocomplete
pub fn get_recent_chatters(
    channel: &str,
    limit: usize,
) -> Vec<crate::backend::irc::ObservedChatter> {
    crate::backend::irc::get_recent_chatters(channel, limit)
}

/// Trim message buffers for inactive channels to reduce memory usage.
/// Active channels keep full capacity. Inactive channels keep a bounded history
/// large enough for smooth tab switching while reducing background RAM.
///
/// Call this periodically (e.g., every 30 seconds) to maintain memory efficiency.
pub fn trim_inactive_channels(active_channels: &[String]) {
    use std::collections::HashSet;

    let active_set: HashSet<String> = active_channels.iter().map(|c| c.to_lowercase()).collect();

    let full_capacity = crate::state::message_retention::active_channel_capacity();
    let inactive_capacity = crate::state::message_retention::inactive_channel_capacity();

    let mut active_restored = 0;
    let mut inactive_trimmed = 0;
    let mut rows_evicted = false;

    for mut entry in crate::backend::irc::CHAT_MESSAGES.iter_mut() {
        let channel = entry.key().clone();
        let buffer = entry.value_mut();

        if active_set.contains(&channel) {
            if buffer.capacity() != full_capacity {
                rows_evicted |= buffer.set_capacity(full_capacity);
                active_restored += 1;
            }
        } else if buffer.capacity() != inactive_capacity || buffer.len() > inactive_capacity {
            let contents_changed = buffer.set_capacity(inactive_capacity);
            if contents_changed {
                rows_evicted = true;
                inactive_trimmed += 1;
            }
        }
    }

    if rows_evicted {
        crate::backend::irc::bump_chat_version();
    }

    if active_restored > 0 || inactive_trimmed > 0 {
        crate::log_irc!(
            debug,
            active_restored,
            inactive_trimmed,
            full_capacity,
            inactive_capacity,
            "Rebalanced backend message buffers"
        );
    }
}

static STREAM_LIVE_STATUS: LazyLock<DashMap<String, bool>> = LazyLock::new(DashMap::new);
/// Twitch's stream id for each channel known to be live.
static STREAM_IDS: LazyLock<DashMap<String, Arc<str>>> = LazyLock::new(DashMap::new);
static LAST_STREAM_INFO: LazyLock<DashMap<String, StreamInfo>> = LazyLock::new(DashMap::new);
static PENDING_STREAM_INFO: LazyLock<DashMap<String, Option<StreamInfo>>> =
    LazyLock::new(DashMap::new);
static STREAM_INFO_DIRTY: AtomicBool = AtomicBool::new(false);
static STREAM_FETCH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
/// When a signed-in poll last asked Helix for each offline channel's title
/// and category.
static OFFLINE_METADATA_FETCHED_AT: LazyLock<DashMap<String, Instant>> =
    LazyLock::new(DashMap::new);
/// How often a signed-in poll refreshes offline channels' title and category.
/// Live status, and a live channel's title, category and viewers, come with
/// every poll's batched `/streams` request.
const OFFLINE_STREAM_METADATA_INTERVAL: Duration = Duration::from_secs(5 * 60);

struct StreamFetchInFlightGuard;

impl Drop for StreamFetchInFlightGuard {
    fn drop(&mut self) {
        STREAM_FETCH_IN_FLIGHT.store(false, Ordering::Release);
    }
}

fn normalize_stream_status_channel(channel: &str) -> String {
    channel.trim().trim_start_matches('#').to_lowercase()
}

pub fn set_cached_channel_live_status(channel: &str, is_live: bool) {
    let channel_key = normalize_stream_status_channel(channel);
    if !channel_key.is_empty() {
        if !is_live {
            STREAM_IDS.remove(&channel_key);
        }
        STREAM_LIVE_STATUS.insert(channel_key, is_live);
    }
}

/// Twitch stream ids are decimal numbers. They name log files, so nothing else
/// is accepted.
pub fn is_twitch_stream_id(value: &str) -> bool {
    (1..=32).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit())
}

/// Remember which stream an open, live channel is on. An offline status or
/// closing the channel forgets it. A channel that is not open is skipped:
/// nothing would say when that stream ended.
pub fn set_cached_channel_stream_id(channel: &str, stream_id: &str) {
    let channel_key = normalize_stream_status_channel(channel);
    if !is_twitch_stream_id(stream_id) || !crate::backend::irc::is_channel_desired(&channel_key) {
        return;
    }
    if STREAM_IDS
        .get(&channel_key)
        .is_some_and(|known| **known == *stream_id)
    {
        return;
    }
    STREAM_IDS.insert(channel_key, Arc::from(stream_id));
}

/// The id of the stream `channel` is live with, when known.
pub fn cached_channel_stream_id(channel: &str) -> Option<Arc<str>> {
    STREAM_IDS
        .get(&normalize_stream_status_channel(channel))
        .map(|stream_id| Arc::clone(&stream_id))
}

pub fn get_cached_channel_live_status(channel: &str) -> bool {
    let channel_key = normalize_stream_status_channel(channel);
    if channel_key.is_empty() {
        false
    } else {
        STREAM_LIVE_STATUS
            .get(&channel_key)
            .map(|status| *status)
            .unwrap_or(false)
    }
}

/// Whole minutes a live stream has been running, or 0 while offline. Split
/// headers print uptime at minute resolution, so this is their refresh key.
pub fn live_uptime_minutes(info: Option<&StreamInfo>) -> i64 {
    info.filter(|info| info.is_live && info.started_at > 0)
        .map_or(0, |info| {
            ((crate::utils::unix_now_secs() as i64 - info.started_at) / 60).max(0)
        })
}

/// Change key for stream info; it hashes the fields `StreamInfo`'s `Eq` compares.
pub fn stream_info_gate_hash(info: Option<&StreamInfo>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = ahash::AHasher::default();
    info.hash(&mut hasher);
    hasher.finish()
}

async fn fetch_stream_info(channel: &str) -> Option<StreamInfo> {
    match crate::backend::twitch_api::get_stream_info(channel).await {
        Ok(Some(result)) => {
            set_cached_channel_live_status(channel, result.is_live);
            if result.is_live
                && let Some(stream_id) = &result.stream_id
            {
                set_cached_channel_stream_id(channel, stream_id);
            }
            let info = StreamInfo {
                title: result.title,
                game_name: result.game_name,
                viewer_count: result.viewer_count,
                started_at: result.started_at,
                is_live: result.is_live,
            };
            LAST_STREAM_INFO.insert(normalize_stream_status_channel(channel), info.clone());
            Some(info)
        }
        Ok(None) => {
            set_cached_channel_live_status(channel, false);
            let info = StreamInfo {
                title: String::new(),
                game_name: None,
                viewer_count: 0,
                started_at: 0,
                is_live: false,
            };
            LAST_STREAM_INFO.insert(normalize_stream_status_channel(channel), info.clone());
            Some(info)
        }
        // A logged-out user of a build without the proxy hits this on every
        // poll; that is expected, so it stays out of the WARN log.
        Err(e) if e.is_proxy_not_configured() => {
            crate::log_net!(debug, "Skipped stream info for {}: {}", channel, e);
            None
        }
        Err(e) => {
            crate::log_net!(warn, "Failed to get stream info for {}: {}", channel, e);
            None
        }
    }
}

fn stream_info_from_result(result: crate::backend::twitch_api::StreamInfoResult) -> StreamInfo {
    StreamInfo {
        title: result.title,
        game_name: result.game_name,
        viewer_count: result.viewer_count,
        started_at: result.started_at,
        is_live: result.is_live,
    }
}

/// Whether a signed-in poll should refresh offline channels' title and
/// category: one of `offline` was never asked, or was asked longer than
/// [`OFFLINE_STREAM_METADATA_INTERVAL`] ago. The poll then asks for all of
/// them, so their refreshes stay in one batch.
fn offline_metadata_due(
    offline: &[String],
    fetched_at: &DashMap<String, Instant>,
    now: Instant,
) -> bool {
    offline.iter().any(|login| {
        fetched_at
            .get(login)
            .is_none_or(|at| now.saturating_duration_since(*at) >= OFFLINE_STREAM_METADATA_INTERVAL)
    })
}

/// An offline channel's info from a signed-in poll: the title and category
/// Helix returned, or else the last known ones (the previous offline refresh,
/// or the stream's own while it was live).
fn offline_stream_info(
    previous: Option<&StreamInfo>,
    metadata: Option<crate::backend::twitch_api::StreamInfoResult>,
) -> StreamInfo {
    let (title, game_name) = match metadata {
        Some(metadata) => (metadata.title, metadata.game_name),
        None => previous
            .map(|info| (info.title.clone(), info.game_name.clone()))
            .unwrap_or_default(),
    };
    StreamInfo {
        title,
        game_name,
        viewer_count: 0,
        started_at: 0,
        is_live: false,
    }
}

/// Stream info for `channels` from one batched Helix poll, keyed like
/// `channels`; `None` when there is no signed-in account or the batch
/// failed, and the caller looks the channels up one at a time instead.
async fn poll_stream_infos(channels: &[String]) -> Option<Vec<(String, StreamInfo)>> {
    let mut logins: Vec<String> = channels
        .iter()
        .map(|channel| normalize_stream_status_channel(channel))
        .filter(|login| !login.is_empty())
        .collect();
    logins.sort_unstable();
    logins.dedup();
    let states = crate::backend::twitch_api::poll_stream_states_helix(&logins, |offline| {
        offline_metadata_due(offline, &OFFLINE_METADATA_FETCHED_AT, Instant::now())
    })
    .await?;
    let states = match states {
        Ok(states) => states,
        Err(error) => {
            crate::log_net!(debug, "stream refresh batch failed: {error}");
            return None;
        }
    };
    let poll = stream_infos_from_poll(channels, states, |key| {
        LAST_STREAM_INFO.get(key).map(|info| info.clone())
    });
    let now = Instant::now();
    for login in poll.metadata_fetched {
        OFFLINE_METADATA_FETCHED_AT.insert(login, now);
    }
    for (key, info) in poll.by_login {
        set_cached_channel_live_status(&key, info.is_live);
        LAST_STREAM_INFO.insert(key, info);
    }
    for (key, stream_id) in poll.stream_ids {
        set_cached_channel_stream_id(&key, &stream_id);
    }
    Some(poll.by_channel)
}

/// What one batched poll found, before it is published.
struct PolledStreamInfos {
    /// Each polled channel's info, keyed like the channels passed in.
    by_channel: Vec<(String, StreamInfo)>,
    /// The same infos by normalized login.
    by_login: HashMap<String, StreamInfo>,
    /// Stream ids of the live logins.
    stream_ids: Vec<(String, String)>,
    /// Offline logins whose title and category this poll fetched. Only these
    /// count as refreshed, so a failed or partial `/channels` answer is asked
    /// again on the next poll.
    metadata_fetched: Vec<String>,
}

/// Turn a poll's states (by normalized login) into infos for `channels`.
/// Spellings of one login that normalize alike all get its info. `previous`
/// gives a login's last known info, for an offline channel whose title was
/// not fetched this time.
fn stream_infos_from_poll(
    channels: &[String],
    states: HashMap<String, crate::backend::twitch_api::PolledStreamState>,
    previous: impl Fn(&str) -> Option<StreamInfo>,
) -> PolledStreamInfos {
    let mut by_login = HashMap::with_capacity(states.len());
    let mut stream_ids = Vec::new();
    let mut metadata_fetched = Vec::new();
    for (login, state) in states {
        let info = match state {
            crate::backend::twitch_api::PolledStreamState::Live(mut result) => {
                if let Some(stream_id) = result.stream_id.take() {
                    stream_ids.push((login.clone(), stream_id));
                }
                stream_info_from_result(result)
            }
            crate::backend::twitch_api::PolledStreamState::Offline(metadata) => {
                if metadata.is_some() {
                    metadata_fetched.push(login.clone());
                }
                offline_stream_info(previous(&login).as_ref(), metadata)
            }
        };
        by_login.insert(login, info);
    }
    let by_channel = channels
        .iter()
        .filter_map(|channel| {
            by_login
                .get(&normalize_stream_status_channel(channel))
                .map(|info| (channel.clone(), info.clone()))
        })
        .collect();
    PolledStreamInfos {
        by_channel,
        by_login,
        stream_ids,
        metadata_fetched,
    }
}

/// Forget a closed channel's stream id and offline-metadata refresh time.
pub fn forget_channel_stream_metadata(channel: &str) {
    let channel_key = normalize_stream_status_channel(channel);
    STREAM_IDS.remove(&channel_key);
    OFFLINE_METADATA_FETCHED_AT.remove(&channel_key);
}

pub fn stage_eventsub_stream_info(channel: &str, is_live: bool, started_at: Option<i64>) -> u64 {
    let channel_key = normalize_stream_status_channel(channel);
    let previous_info = LAST_STREAM_INFO.get(&channel_key).map(|info| info.clone());
    let previous_hash = stream_info_gate_hash(previous_info.as_ref());
    let mut info = previous_info.unwrap_or(StreamInfo {
        title: String::new(),
        game_name: None,
        viewer_count: 0,
        started_at: 0,
        is_live,
    });

    info.is_live = is_live;
    if is_live {
        if let Some(started_at) = started_at.filter(|started_at| *started_at > 0) {
            info.started_at = started_at;
        }
    } else {
        info.viewer_count = 0;
    }

    let info_hash = stream_info_gate_hash(Some(&info));
    if info_hash == previous_hash {
        return info_hash;
    }

    LAST_STREAM_INFO.insert(channel_key.clone(), info.clone());
    PENDING_STREAM_INFO.insert(channel_key, Some(info));
    STREAM_INFO_DIRTY.store(true, Ordering::Release);
    crate::managers::frame_rate_controller::wakeup();
    info_hash
}

pub fn queue_stream_info_refresh(
    mut channels: Vec<String>,
    last_hashes: Vec<(String, u64)>,
) -> bool {
    if crate::bench::ui_fixture::disposable_workspace_enabled() {
        return false;
    }

    channels.sort_unstable();
    channels.dedup();
    if channels.is_empty() {
        return false;
    }
    if STREAM_FETCH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        crate::log_net!(debug, "stream refresh skipped: fetch already in flight");
        return false;
    }

    let channel_count = channels.len();
    let render_mode = crate::managers::frame_rate_controller::current_mode_cached();
    crate::log_net!(
        debug,
        "stream refresh: {} channels queued (mode={:?})",
        channel_count,
        render_mode
    );
    let last_hashes: HashMap<String, u64> = last_hashes.into_iter().collect();

    RUNTIME.spawn(async move {
        let _in_flight = StreamFetchInFlightGuard;
        let mut changed = 0usize;
        let mut stage = |channel: String, info: Option<StreamInfo>| {
            let previous_hash = last_hashes.get(&channel).copied();
            let should_stage = match info.as_ref() {
                Some(info) => previous_hash != Some(stream_info_gate_hash(Some(info))),
                None => previous_hash.is_none(),
            };
            if should_stage {
                PENDING_STREAM_INFO.insert(channel, info);
                changed += 1;
            }
        };

        // Signed in, one Helix request answers up to 100 channels; otherwise
        // (or if it fails) each channel is looked up on its own, through the
        // API proxy first.
        if let Some(infos) = poll_stream_infos(&channels).await {
            for (channel, info) in infos {
                stage(channel, Some(info));
            }
        } else {
            for channel in channels {
                let info = fetch_stream_info(&channel).await;
                stage(channel, info);
            }
        }

        crate::log_net!(
            debug,
            "stream refresh: {} fetched, {} changed",
            channel_count,
            changed
        );
        if changed > 0 {
            STREAM_INFO_DIRTY.store(true, Ordering::Release);
            crate::managers::frame_rate_controller::wakeup();
        }
    });

    true
}

pub fn drain_pending_stream_info() -> Option<Vec<(String, Option<StreamInfo>)>> {
    if !STREAM_INFO_DIRTY.swap(false, Ordering::AcqRel) {
        return None;
    }

    let mut pending = Vec::with_capacity(PENDING_STREAM_INFO.len());
    PENDING_STREAM_INFO.retain(|channel, info| {
        pending.push((channel.clone(), info.clone()));
        false
    });
    (!pending.is_empty()).then_some(pending)
}

/// Get stream info for a channel
pub fn get_stream_info(channel: &str) -> Option<StreamInfo> {
    let channel_owned = channel.to_string();
    let channel_for_log = channel_owned.clone();
    block_on_safe(async move { fetch_stream_info(&channel_owned).await }).unwrap_or_else(|e| {
        crate::log_net!(
            error,
            "Failed to get stream info for {}: {}",
            channel_for_log,
            e
        );
        None
    })
}

/// `get_stream_info` for async callers, which must not block a runtime worker.
pub async fn get_stream_info_async(channel: &str) -> Option<StreamInfo> {
    fetch_stream_info(channel).await
}

/// The command a moderation button runs on a message. The caller fills in the
/// message's own values; the channel, stream and account ones come from what
/// Echo already knows, so this never waits and may run on the UI thread.
pub fn resolve_mod_button(
    button: &crate::backend::mod_buttons::ModButtonConfig,
    message: crate::backend::mod_buttons::ModButtonContext<'_>,
) -> String {
    let channel_id = get_channel_id_cached(message.channel).unwrap_or_default();
    let my_name = crate::backend::settings::get_username().unwrap_or_default();
    let my_id = crate::backend::auth::active_authenticated_user_id().unwrap_or_default();
    let stream = LAST_STREAM_INFO
        .get(&normalize_stream_status_channel(message.channel))
        .map(|info| info.clone());
    let (stream_title, stream_game) = stream.as_ref().map_or(("", ""), |info| {
        (
            info.title.as_str(),
            info.game_name.as_deref().unwrap_or_default(),
        )
    });
    button.resolve_with_context(crate::backend::mod_buttons::ModButtonContext {
        channel_id: &channel_id,
        my_name: &my_name,
        my_id: &my_id,
        stream_title,
        stream_game,
        ..message
    })
}

/// Get channel ID from login name (checks cache first for O(1) lookup)
/// Non-blocking version for use on UI thread
pub fn get_channel_id_cached(channel: &str) -> Option<String> {
    crate::backend::twitch_api::get_cached_channel_id(channel)
}

/// Resolve a channel ID without blocking or creating a nested runtime.
pub(crate) async fn get_channel_id_async(channel: &str) -> Option<String> {
    match crate::backend::twitch_api::get_user_id_cached(channel).await {
        Ok(id) => Some(id),
        Err(error) => {
            crate::backend::twitch_api::log_lookup_failure("channel ID", channel, &error);
            None
        }
    }
}

/// Get channel ID from login name (checks cache first for O(1) lookup)
pub fn get_channel_id(channel: &str) -> Option<String> {
    if let Some(id) = get_channel_id_cached(channel) {
        return Some(id);
    }

    let channel = channel.to_string();
    let channel_for_log = channel.clone();
    block_on_safe(async move { get_channel_id_async(&channel).await }).unwrap_or_else(|error| {
        crate::log_net!(
            error,
            "Failed to resolve channel ID for {}: {}",
            channel_for_log,
            error
        );
        None
    })
}

/// Get whisper threads
pub fn get_whisper_threads() -> Vec<super::WhisperThread> {
    crate::backend::whispers::get_threads()
}

/// Mark a whisper thread as read.
pub fn mark_whisper_thread_read(username: &str) -> bool {
    crate::backend::whispers::mark_read(username)
}

/// Mark every whisper thread as read.
pub fn mark_all_whisper_threads_read() -> bool {
    crate::backend::whispers::mark_all_read()
}

/// Remove all retained Activity whisper summaries.
pub fn clear_all_whisper_threads() -> bool {
    crate::backend::whispers::clear_threads()
}

/// Get total unread whisper count.
pub fn get_unread_whisper_count() -> u32 {
    crate::backend::whispers::unread_count()
}

pub use crate::backend::commands::helix::{CommandAuthBlock, WhisperComposeBlock};

/// Return the current reason whisper compose/send should be treated as unavailable.
pub fn get_whisper_compose_block_reason() -> Option<WhisperComposeBlock> {
    crate::backend::commands::helix::whisper_compose_block_reason()
}

/// Get global mentions from O(1) ring buffer
/// Returns (channel, message) tuples sorted by timestamp descending (most recent first)
pub fn get_global_mentions(limit: u32) -> Vec<(String, ChatMessage)> {
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return Vec::new();
    }
    let mentions = crate::backend::irc::GLOBAL_MENTIONS.read();
    mentions
        .iter()
        .rev()
        .take(limit as usize)
        .map(|(ch, msg)| (ch.clone(), msg.clone()))
        .collect()
}

/// Get total mentions currently retained for the sidebar.
pub fn get_global_mention_count() -> usize {
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return 0;
    }
    crate::backend::irc::GLOBAL_MENTIONS.read().len()
}

/// Get the number of retained mentions that have not entered a visible canvas viewport.
pub fn get_unread_global_mention_count() -> usize {
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return 0;
    }
    crate::backend::irc::unread_global_mention_count()
}

/// Clear mention attention while preserving retained Activity history.
pub fn mark_all_global_mentions_read() -> bool {
    let changed = crate::backend::irc::clear_global_mention_unread();
    if changed {
        crate::state::ui_invalidation::request(
            crate::state::ui_invalidation::UiInvalidation::TopBarState,
        );
    }
    changed
}

/// Clear attention for mention message IDs actually painted in visible chat viewports.
///
/// Takes borrowed ids: this runs on the UI poll path, so the owned lowercased key
/// set is materialized only when there is unread attention that could clear.
pub fn mark_visible_global_mentions_read(visible: &[(&str, &str)]) -> bool {
    if visible.is_empty() || crate::backend::irc::unread_global_mention_count() == 0 {
        return false;
    }
    let visible: HashSet<_> = visible
        .iter()
        .map(|(channel, message_id)| {
            (
                channel.trim_start_matches('#').to_lowercase(),
                (*message_id).to_string(),
            )
        })
        .collect();
    let changed = crate::backend::irc::mark_visible_global_mentions_read(&visible);
    if changed {
        crate::state::ui_invalidation::request(
            crate::state::ui_invalidation::UiInvalidation::TopBarState,
        );
    }
    changed
}

/// Mark all unread global mentions for the given channels as read when the user
/// is viewing those channels live on screen.
pub fn mark_channel_global_mentions_read(channels: &[String]) -> bool {
    if channels.is_empty() || crate::backend::irc::unread_global_mention_count() == 0 {
        return false;
    }
    let channels: HashSet<_> = channels
        .iter()
        .map(|channel| channel.trim().trim_start_matches('#').to_lowercase())
        .filter(|channel| !channel.is_empty())
        .collect();
    let changed = crate::backend::irc::mark_channel_global_mentions_read(&channels);
    if changed {
        crate::state::ui_invalidation::request(
            crate::state::ui_invalidation::UiInvalidation::TopBarState,
        );
    }
    changed
}

/// Mark a single global mention read (e.g. when clicked from the Activity feed).
pub fn mark_global_mention_read(channel: &str, message_id: &str) -> bool {
    let changed = crate::backend::irc::remove_global_mention_unread(channel, message_id);
    if changed {
        crate::state::ui_invalidation::request(
            crate::state::ui_invalidation::UiInvalidation::TopBarState,
        );
    }
    changed
}

/// Snapshot of unread `(normalized_channel, message_id)` keys for Activity styling.
pub fn unread_global_mention_keys() -> HashSet<(String, String)> {
    if crate::backend::blocked_users::resident_visibility_revoked() {
        return HashSet::new();
    }
    crate::backend::irc::unread_global_mention_keys_snapshot()
}

/// Clear the retained Activity Mentions history.
pub fn clear_global_mentions() {
    crate::backend::irc::forget_history_mentions();
    crate::backend::irc::GLOBAL_MENTIONS.write().clear();
    crate::backend::irc::notify_mentions_changed();
    crate::backend::irc::clear_global_mention_unread();
    crate::state::ui_invalidation::request(
        crate::state::ui_invalidation::UiInvalidation::TopBarState,
    );
}

/// Remove one retained entry from Activity Mentions history.
pub fn remove_global_mention(channel: &str, message_id: &str) -> bool {
    let channel = channel.trim_start_matches('#').to_lowercase();
    let mut mentions = crate::backend::irc::GLOBAL_MENTIONS.write();
    let before = mentions.len();
    mentions.retain(|(mention_channel, msg)| {
        mention_channel.trim_start_matches('#').to_lowercase() != channel
            || msg.id.as_ref() != message_id
    });
    let changed = mentions.len() != before;
    drop(mentions);
    if changed {
        crate::backend::irc::notify_mentions_changed();
        crate::backend::irc::forget_history_mention(&channel, message_id);
        crate::backend::irc::remove_global_mention_unread(&channel, message_id);
        crate::state::ui_invalidation::request(
            crate::state::ui_invalidation::UiInvalidation::TopBarState,
        );
    }
    changed
}

/// Clear every Activity source's unread state while preserving history.
pub fn mark_all_activity_read() -> bool {
    let mentions = mark_all_global_mentions_read();
    let whispers = mark_all_whisper_threads_read();
    let events = crate::backend::components::event_notification::mark_all_recent_events_read();
    mentions || whispers || events
}

/// Remove all retained Activity sources after an explicit user action.
pub fn clear_all_activity() -> bool {
    let had_mentions = get_global_mention_count() > 0;
    clear_global_mentions();
    let whispers = clear_all_whisper_threads();
    let had_events = !crate::backend::components::event_notification::recent_events(1).is_empty();
    crate::backend::components::event_notification::clear_recent_events();
    had_mentions || whispers || had_events
}

#[cfg(test)]
mod emoji_shortcode_tests {
    use super::with_emoji_shortcodes;
    use core::prelude::v1::test;

    #[test]
    fn shortcodes_are_replaced_in_chat_text_but_not_in_literal_arguments() {
        let send = |text: &str| with_emoji_shortcodes("shortcode-channel", text.to_string());
        assert_eq!(send("nice :joy:"), "nice 😂");
        assert_eq!(send("/me :joy:"), "/me 😂");
        assert_eq!(send("/w viewer :joy:"), "/w viewer 😂");
        assert_eq!(send("/RAW PRIVMSG #a : :joy:"), "/RAW PRIVMSG #a : :joy:");
        assert_eq!(send("/copy :joy:"), "/copy :joy:");
    }
}

#[cfg(test)]
mod stream_poll_tests {
    use super::*;
    use crate::backend::twitch_api::StreamInfoResult;
    use core::prelude::v1::test;

    fn metadata(title: &str, game: Option<&str>) -> StreamInfoResult {
        StreamInfoResult {
            stream_id: None,
            title: title.to_string(),
            game_name: game.map(str::to_string),
            viewer_count: 0,
            started_at: 0,
            is_live: false,
            thumbnail_url: None,
        }
    }

    #[test]
    fn offline_metadata_is_refreshed_for_all_when_any_is_due() {
        let fetched_at = DashMap::new();
        let now = Instant::now();
        let offline = vec!["a".to_string(), "b".to_string()];
        assert!(offline_metadata_due(&offline, &fetched_at, now));

        fetched_at.insert("a".to_string(), now);
        fetched_at.insert("b".to_string(), now);
        assert!(!offline_metadata_due(&offline, &fetched_at, now));
        assert!(!offline_metadata_due(
            &offline,
            &fetched_at,
            now + OFFLINE_STREAM_METADATA_INTERVAL - Duration::from_secs(1)
        ));
        assert!(offline_metadata_due(
            &offline,
            &fetched_at,
            now + OFFLINE_STREAM_METADATA_INTERVAL
        ));

        let with_new_channel = vec!["a".to_string(), "b".to_string(), "c".to_string()];
        assert!(
            offline_metadata_due(&with_new_channel, &fetched_at, now),
            "a newly opened offline channel gets its title on the next poll"
        );
    }

    #[test]
    fn a_poll_serves_every_spelling_and_counts_only_fetched_metadata() {
        use crate::backend::twitch_api::PolledStreamState;
        let live = StreamInfoResult {
            stream_id: Some("317164503771".to_string()),
            title: "live title".to_string(),
            game_name: None,
            viewer_count: 5,
            started_at: 1_900_000_000,
            is_live: true,
            thumbnail_url: None,
        };
        let states = HashMap::from([
            ("livechan".to_string(), PolledStreamState::Live(live)),
            (
                "fetched".to_string(),
                PolledStreamState::Offline(Some(metadata("configured", Some("Chess")))),
            ),
            ("unfetched".to_string(), PolledStreamState::Offline(None)),
        ]);
        let channels = vec![
            "LiveChan".to_string(),
            "livechan".to_string(),
            "fetched".to_string(),
            "#Unfetched".to_string(),
        ];
        let poll = stream_infos_from_poll(&channels, states, |login| {
            (login == "unfetched").then(|| StreamInfo {
                title: "kept title".to_string(),
                game_name: None,
                viewer_count: 0,
                started_at: 0,
                is_live: false,
            })
        });

        let by_channel: HashMap<_, _> = poll.by_channel.into_iter().collect();
        assert_eq!(by_channel.len(), 4, "both spellings of livechan are served");
        assert!(by_channel["LiveChan"].is_live);
        assert_eq!(by_channel["livechan"], by_channel["LiveChan"]);
        assert_eq!(by_channel["fetched"].title, "configured");
        assert_eq!(by_channel["#Unfetched"].title, "kept title");
        assert_eq!(poll.by_login.len(), 3);
        assert_eq!(
            poll.stream_ids,
            [("livechan".to_string(), "317164503771".to_string())]
        );
        assert_eq!(
            poll.metadata_fetched,
            ["fetched"],
            "a login whose metadata did not come back is asked again next poll"
        );
    }

    #[test]
    fn a_stream_id_is_kept_until_the_channel_goes_offline_or_closes() {
        use crate::backend::irc::{add_desired_channel, remove_desired_channel};
        let channel = "#Stream_Id_Test";
        add_desired_channel("stream_id_test");
        set_cached_channel_live_status(channel, true);
        assert_eq!(cached_channel_stream_id(channel), None);

        set_cached_channel_stream_id(channel, "../evil");
        assert_eq!(cached_channel_stream_id(channel), None);

        set_cached_channel_stream_id(channel, "1001");
        set_cached_channel_live_status(channel, true);
        assert_eq!(
            cached_channel_stream_id("stream_id_test").as_deref(),
            Some("1001")
        );

        set_cached_channel_live_status(channel, false);
        assert_eq!(cached_channel_stream_id(channel), None);

        set_cached_channel_stream_id(channel, "1002");
        assert!(cached_channel_stream_id(channel).is_some());
        remove_desired_channel("stream_id_test");
        forget_channel_stream_metadata(channel);
        assert_eq!(cached_channel_stream_id(channel), None);

        // A lookup that was still running when the channel closed.
        set_cached_channel_stream_id(channel, "1002");
        add_desired_channel("stream_id_test");
        assert_eq!(cached_channel_stream_id(channel), None);
        remove_desired_channel("stream_id_test");
    }

    #[test]
    fn offline_info_keeps_the_last_title_between_metadata_refreshes() {
        let was_live = StreamInfo {
            title: "stream title".to_string(),
            game_name: Some("Chess".to_string()),
            viewer_count: 1_234,
            started_at: 1_900_000_000,
            is_live: true,
        };
        let offline = offline_stream_info(Some(&was_live), None);
        assert!(!offline.is_live);
        assert_eq!(offline.viewer_count, 0);
        assert_eq!(offline.started_at, 0);
        assert_eq!(offline.title, "stream title");
        assert_eq!(offline.game_name.as_deref(), Some("Chess"));

        let refreshed = offline_stream_info(Some(&was_live), Some(metadata("new title", None)));
        assert_eq!(refreshed.title, "new title");
        assert_eq!(refreshed.game_name, None);

        let unknown = offline_stream_info(None, None);
        assert!(unknown.title.is_empty());
        assert!(!unknown.is_live);
    }
}
