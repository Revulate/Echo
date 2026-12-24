use crate::backend::mod_buttons::ModButtonContext;
use echo_core::commands::{TemplatePart, argument_index, match_trigger, template_parts};

/// The chat message a command from the message menu runs on. A typed command
/// has none, which leaves every value empty.
#[derive(Clone, Default)]
pub struct CommandMessage {
    pub sender: String,
    pub display_name: String,
    pub user_id: String,
    pub message_id: String,
    pub text: String,
    /// The selected chat text, which `{1}` and `{1+}` use in place of `text`.
    pub selection: Option<String>,
    /// The composer's draft at the time of the click.
    pub draft: String,
}

pub async fn expand_custom_command(channel: &str, input: &str) -> Option<String> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }

    if let Some(command_name) = input
        .strip_prefix('/')
        .and_then(|value| value.split_whitespace().next())
        && super::is_builtin_command(command_name)
    {
        return None;
    }

    let commands = crate::backend::settings::get_custom_commands();
    let command = commands
        .iter()
        .filter(|command| command.enabled)
        .find_map(|command| match_trigger(command, input).map(|args| (command, args)))?;

    let (text, _) = resolve_placeholders(
        command.0.response.as_str(),
        channel,
        command.1,
        &CommandMessage::default(),
    )
    .await;
    Some(text)
}

/// The text a command's `response` stands for on `message`, or why it cannot
/// be sent. The caller sends it without looking for custom commands again.
pub async fn expand_command_on_message(
    response: &str,
    channel: &str,
    message: &CommandMessage,
) -> Result<String, &'static str> {
    let args = message.selection.as_deref().unwrap_or(&message.text);
    let (text, first_word_filled_in) = resolve_placeholders(response, channel, args, message).await;
    if text.trim().is_empty() {
        return Err("The command has no text for this message.");
    }
    // Someone else wrote the message, so it may fill in a command but never
    // choose one. The response and the draft are the user's own.
    if text.trim_start().starts_with('/') && first_word_filled_in {
        return Err("Text filled in from chat would have run as a command.");
    }
    Ok(text)
}

/// The expanded template, and whether a value that is neither the user's draft
/// nor written in the template was added before the first word ended.
async fn resolve_placeholders(
    template: &str,
    channel: &str,
    args: &str,
    message: &CommandMessage,
) -> (String, bool) {
    let args: Vec<&str> = args.split_whitespace().collect();
    let mut output = String::with_capacity(template.len());
    let mut first_word_filled_in = false;
    for part in template_parts(template) {
        match part {
            TemplatePart::Text(text) => output.push_str(text),
            TemplatePart::Placeholder { raw, key, alt } => {
                match resolve_placeholder(key, alt, channel, &args, message).await {
                    Some(value) => {
                        let own_text = key == "input.text" || value == alt;
                        first_word_filled_in |= !own_text
                            && !value.is_empty()
                            && !output.trim_start().contains(char::is_whitespace);
                        output.push_str(&value);
                    }
                    None => output.push_str(raw),
                }
            }
        }
    }
    (output, first_word_filled_in)
}

async fn resolve_placeholder(
    key: &str,
    alt_text: &str,
    channel: &str,
    args: &[&str],
    message: &CommandMessage,
) -> Option<String> {
    let or_alt = |value: &str| {
        if value.is_empty() {
            alt_text.to_string()
        } else {
            value.replace(['\r', '\n'], " ")
        }
    };
    if let Some((index, to_end)) = argument_index(key) {
        let value = if to_end {
            args.get(index..).unwrap_or_default().join(" ")
        } else {
            args.get(index).copied().unwrap_or_default().to_string()
        };
        return Some(if value.is_empty() {
            alt_text.to_string()
        } else {
            value
        });
    }

    match key {
        "channel.name" => Some(channel.trim_start_matches('#').to_string()),
        "channel" => Some(channel.trim_start_matches('#').to_string()),
        "channel.id" => Some(
            channel_id(channel)
                .await
                .unwrap_or_else(|| alt_text.to_string()),
        ),
        "my.name" => {
            Some(crate::backend::settings::get_username().unwrap_or_else(|| alt_text.to_string()))
        }
        "my.id" => Some(
            current_user_id()
                .await
                .unwrap_or_else(|| alt_text.to_string()),
        ),
        "stream.title" => Some(
            crate::backend::get_stream_info_async(channel)
                .await
                .map(|info| info.title)
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| alt_text.to_string()),
        ),
        "stream.game" => Some(
            crate::backend::get_stream_info_async(channel)
                .await
                .and_then(|info| info.game_name)
                .filter(|game| !game.is_empty())
                .unwrap_or_else(|| alt_text.to_string()),
        ),
        "input.text" => Some(or_alt(&message.draft)),
        _ => ModButtonContext {
            username: &message.sender,
            user_display_name: &message.display_name,
            user_id: &message.user_id,
            message_id: &message.message_id,
            message_text: &message.text,
            channel: channel.trim_start_matches('#'),
            ..ModButtonContext::default()
        }
        .value(key)
        .map(or_alt),
    }
}

async fn channel_id(channel: &str) -> Option<String> {
    let channel = channel.trim_start_matches('#');
    if let Some(id) = crate::backend::twitch_api::get_cached_channel_id(channel) {
        return Some(id);
    }
    crate::backend::twitch_api::get_user_id_cached(channel)
        .await
        .ok()
}

async fn current_user_id() -> Option<String> {
    let username = crate::backend::settings::get_username()?;
    crate::backend::twitch_api::get_user_id_cached(&username)
        .await
        .ok()
}
