//! Pure helpers for Twitch Helix command request construction.

use serde_json::{Value, json};

const MARKER_DESCRIPTION_MAX_CHARS: usize = 140;

pub fn announcement_color(command: &str) -> &'static str {
    match command {
        "announceblue" => "blue",
        "announcegreen" => "green",
        "announceorange" => "orange",
        "announcepurple" => "purple",
        _ => "primary",
    }
}

pub fn announcement_url(broadcaster_id: &str, moderator_id: &str) -> String {
    format!(
        "https://api.twitch.tv/helix/chat/announcements?broadcaster_id={broadcaster_id}&moderator_id={moderator_id}"
    )
}

pub fn marker_body(user_id: &str, description: &str) -> Result<Value, String> {
    let description = description.trim();
    if description.chars().count() > MARKER_DESCRIPTION_MAX_CHARS {
        return Err("Usage: /marker [description up to 140 chars]".to_string());
    }

    let mut body = json!({ "user_id": user_id });
    if !description.is_empty() {
        body["description"] = Value::String(description.to_string());
    }
    Ok(body)
}

const CLIP_USAGE: &str = "Usage: /clip [-d|--duration <5-60 seconds>] [title]";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ClipOptions<'a> {
    pub duration_seconds: Option<u8>,
    pub title: &'a str,
}

/// Parse `/clip` arguments. Options count only before the title, so a title may
/// contain anything after its first word.
pub fn parse_clip_args(args: &str) -> Result<ClipOptions<'_>, &'static str> {
    let mut options = ClipOptions {
        duration_seconds: None,
        title: args.trim(),
    };
    while let Some((option, rest)) = split_word(options.title) {
        let (value, rest) = match option.strip_prefix("--duration=") {
            Some(value) => (value, rest),
            None if matches!(option, "-d" | "--duration") => split_word(rest).ok_or(CLIP_USAGE)?,
            None => break,
        };
        options.duration_seconds = Some(
            value
                .parse::<u8>()
                .ok()
                .filter(|seconds| (5..=60).contains(seconds))
                .ok_or(CLIP_USAGE)?,
        );
        options.title = rest;
    }
    Ok(options)
}

fn split_word(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!word.is_empty()).then(|| (word, rest.trim()))
}

pub fn clip_url(broadcaster_id: &str, options: &ClipOptions<'_>) -> String {
    let mut url = format!("https://api.twitch.tv/helix/clips?broadcaster_id={broadcaster_id}");
    if !options.title.is_empty() {
        url.push_str("&title=");
        url.push_str(&urlencoding::encode(options.title));
    }
    if let Some(duration) = options.duration_seconds {
        url.push_str(&format!("&duration={duration}"));
    }
    url
}

pub const PIN_USAGE: &str = "Usage: /pin [-d|--duration <30s-30m|until-end>] <message> or /pin --id <message-id> [-d|--duration <30s-30m|until-end>]";

/// How long Twitch pins a message that is sent and pinned in one request.
pub const SENT_PIN_SECONDS: u32 = 20 * 60;

#[derive(Debug, PartialEq, Eq)]
pub enum PinRequest<'a> {
    /// Show the message that is pinned now.
    ShowCurrent,
    /// Pin a message already in chat. No duration means until the stream ends.
    Existing {
        message_id: &'a str,
        duration_seconds: Option<u32>,
    },
    /// Send `text` and pin it.
    Send {
        text: &'a str,
        duration_seconds: Option<u32>,
    },
}

/// Parse `/pin` arguments. Options count only before the message, so a message
/// may contain anything after its first word.
pub fn parse_pin_args(args: &str) -> Result<PinRequest<'_>, &'static str> {
    let mut text = args.trim();
    if text.is_empty() {
        return Ok(PinRequest::ShowCurrent);
    }
    let mut message_id = None;
    let mut duration = None;
    while let Some((word, rest)) = split_word(text) {
        let (option, value) = match word.split_once('=') {
            Some((option @ ("--duration" | "--id"), value)) => (option, Some(value)),
            _ => (word, None),
        };
        if !matches!(option, "-d" | "--duration" | "--id") {
            break;
        }
        let (value, rest) = match value {
            Some(value) => (value, rest),
            None => split_word(rest).ok_or(PIN_USAGE)?,
        };
        if option == "--id" {
            message_id = Some(value);
        } else {
            duration = Some(parse_pin_duration(value)?);
        }
        text = rest;
    }
    match message_id {
        Some(id) if id.is_empty() || !text.is_empty() => Err(PIN_USAGE),
        Some(message_id) => Ok(PinRequest::Existing {
            message_id,
            duration_seconds: duration.flatten(),
        }),
        None if text.is_empty() => Err(PIN_USAGE),
        None => Ok(PinRequest::Send {
            text,
            duration_seconds: duration.unwrap_or(Some(SENT_PIN_SECONDS)),
        }),
    }
}

/// A pin duration in Twitch's 30 second to 30 minute range, or `None` for
/// until the stream ends.
fn parse_pin_duration(value: &str) -> Result<Option<u32>, &'static str> {
    if matches!(value, "until-end" | "none") {
        return Ok(None);
    }
    super::twitch_core::parse_duration_seconds(value, 1)
        .and_then(|seconds| u32::try_from(seconds).ok())
        .filter(|seconds| (30..=1800).contains(seconds))
        .map(Some)
        .ok_or("A pin lasts between 30 seconds and 30 minutes, or until-end.")
}

/// The `chat/pins` URL for pinning, updating or unpinning `message_id`.
pub fn pin_url(
    broadcaster_id: &str,
    moderator_id: &str,
    message_id: &str,
    duration_seconds: Option<u32>,
) -> String {
    let mut url = format!(
        "https://api.twitch.tv/helix/chat/pins?broadcaster_id={}&moderator_id={}&message_id={}",
        urlencoding::encode(broadcaster_id),
        urlencoding::encode(moderator_id),
        urlencoding::encode(message_id)
    );
    if let Some(seconds) = duration_seconds {
        url.push_str(&format!("&duration_seconds={seconds}"));
    }
    url
}

pub fn channel_info_url(broadcaster_id: &str) -> String {
    format!("https://api.twitch.tv/helix/channels?broadcaster_id={broadcaster_id}")
}

pub fn channel_title_body(title: &str) -> Result<Value, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Usage: /settitle <title>".to_string());
    }
    Ok(json!({ "title": title }))
}

pub fn channel_game_body(game_id: &str) -> Result<Value, String> {
    let game_id = game_id.trim();
    if game_id.is_empty() {
        return Err("Usage: /setgame <game>".to_string());
    }
    Ok(json!({ "game_id": game_id }))
}

pub fn category_search_url(query: &str) -> Result<String, String> {
    let query = query.trim();
    if query.is_empty() {
        return Err("Usage: /setgame <game>".to_string());
    }

    Ok(format!(
        "https://api.twitch.tv/helix/search/categories?query={}&first=1",
        urlencoding::encode(query)
    ))
}
