//! Pure helpers for Twitch command argument parsing.

/// The user ID and optional reason of `/banid`.
pub fn parse_banid_args(args: &str) -> Result<(&str, Option<&str>), &'static str> {
    let args = args.trim();
    if args.is_empty() {
        return Err("Usage: /banid <userID> [reason]");
    }
    let (user_id, reason) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
    let reason = reason.trim();
    Ok((user_id, (!reason.is_empty()).then_some(reason)))
}

pub fn parse_delete_args(args: &str) -> Result<&str, &'static str> {
    single_token(args, "Usage: /delete <message_id>")
}

const MAX_TIMEOUT_SECONDS: u64 = 1_209_600;

/// Parse a duration such as `600`, `10m`, `1d2h` or `1h 30m` into seconds.
/// A number without a unit must stand alone and counts in `bare_unit` seconds.
pub fn parse_duration_seconds(value: &str, bare_unit: u64) -> Option<u64> {
    let mut rest = value.trim();
    if !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()) {
        return rest.parse::<u64>().ok()?.checked_mul(bare_unit);
    }

    let mut total: Option<u64> = None;
    while !rest.is_empty() {
        let digits = rest.len()
            - rest
                .trim_start_matches(|ch: char| ch.is_ascii_digit())
                .len();
        let (amount, tail) = rest.split_at(digits);
        let tail = tail.trim_start();
        let letters = tail.len()
            - tail
                .trim_start_matches(|ch: char| ch.is_ascii_alphabetic())
                .len();
        let (unit, tail) = tail.split_at(letters);
        let seconds = amount
            .parse::<u64>()
            .ok()?
            .checked_mul(duration_unit_seconds(unit)?)?;
        total = Some(total.unwrap_or(0).checked_add(seconds)?);
        rest = tail.trim_start();
    }
    total
}

fn duration_unit_seconds(unit: &str) -> Option<u64> {
    match unit.to_ascii_lowercase().as_str() {
        "s" | "sec" | "secs" | "second" | "seconds" => Some(1),
        "m" | "min" | "mins" | "minute" | "minutes" => Some(60),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some(60 * 60),
        "d" | "day" | "days" => Some(24 * 60 * 60),
        "w" | "week" | "weeks" => Some(7 * 24 * 60 * 60),
        _ => None,
    }
}

/// Parse the optional timeout duration token. `Ok(None)` means the token is
/// ordinary reason text; numeric-looking malformed tokens fail instead of
/// silently becoming a default-duration reason.
pub fn parse_timeout_duration_token(value: &str) -> Result<Option<u64>, &'static str> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if matches!(value.as_bytes()[0], b'-' | b'+' | b'.')
        && value.as_bytes().get(1).is_some_and(u8::is_ascii_digit)
    {
        return Err("Timeout duration must be a positive whole number");
    }

    if !value.as_bytes()[0].is_ascii_digit() {
        return Ok(None);
    }

    parse_duration_seconds(value, 1)
        .ok_or(
            "Timeout duration must be whole numbers with s, m, h, d or w units, like 10m or 1d2h",
        )
        .and_then(|seconds| {
            (1..=MAX_TIMEOUT_SECONDS)
                .contains(&seconds)
                .then_some(Some(seconds))
                .ok_or("Timeout duration must be between 1 second and 14 days")
        })
}

/// Split the leading `--channel <login|id:channelID>` options off the arguments
/// of a moderation command. Repeating the option acts in several channels; an
/// option after the user belongs to the reason.
pub fn split_channel_options(args: &str) -> Result<(Vec<&str>, &str), &'static str> {
    let mut channels: Vec<&str> = Vec::new();
    let mut rest = args.trim();
    loop {
        let (word, after_word) = split_first_word(rest);
        let (value, tail) = if word == "--channel" {
            split_first_word(after_word)
        } else if let Some(value) = word.strip_prefix("--channel=") {
            (value, after_word)
        } else {
            return Ok((channels, rest));
        };
        let channel = value.trim_start_matches(['#', '@']);
        if channel.is_empty() || channel == "id:" || channel.starts_with('-') {
            return Err("--channel needs a channel name or id:<channelID>");
        }
        if !channels
            .iter()
            .any(|known| known.eq_ignore_ascii_case(channel))
        {
            channels.push(channel);
        }
        rest = tail;
    }
}

fn split_first_word(text: &str) -> (&str, &str) {
    let (word, rest) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (word, rest.trim_start())
}

pub fn parse_single_username<'a>(
    args: &'a str,
    usage: &'static str,
) -> Result<&'a str, &'static str> {
    let username = single_token(args, usage)?.trim_start_matches('@');
    if username.is_empty() {
        return Err(usage);
    }
    Ok(username)
}

fn single_token<'a>(args: &'a str, usage: &'static str) -> Result<&'a str, &'static str> {
    let mut parts = args.split_whitespace();
    let Some(value) = parts.next() else {
        return Err(usage);
    };
    if parts.next().is_some() {
        return Err(usage);
    }
    Ok(value)
}
