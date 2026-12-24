//! Normalization of what a user types into a channel chooser.

/// twitch.tv paths that come before the channel, alone or combined as in
/// `popout/moderator/<channel>`.
const CHANNEL_PATH_PREFIXES: &[&str] = &["popout/", "moderator/", "embed/", "subs/"];

/// First twitch.tv path segments that are site pages, not channels.
const NON_CHANNEL_PATHS: &[&str] = &[
    "bits",
    "clip",
    "collections",
    "directory",
    "downloads",
    "drops",
    "friends",
    "following",
    "inventory",
    "jobs",
    "login",
    "messages",
    "p",
    "prime",
    "products",
    "redeem",
    "search",
    "settings",
    "signup",
    "store",
    "subscriptions",
    "team",
    "turbo",
    "videos",
    "wallet",
];

/// Why a typed channel cannot be joined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelInputError {
    Invalid,
}

impl ChannelInputError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Invalid => "Twitch channel names use 1-25 letters, numbers, or underscores",
        }
    }
}

/// Turn `#name`, `@name`, `name`, or a `twitch.tv/name` URL into a Twitch login.
///
/// Empty input stays empty. Echo's own layout values (the Watching sentinel, the
/// Whispers channel and the Mentions feed) pass through unchanged.
pub fn normalize_channel_input(raw: &str) -> Result<String, ChannelInputError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    if echo_core::channel_identity::is_watching_channel(trimmed) {
        return Ok(trimmed.to_string());
    }
    if echo_core::channel_identity::is_mentions_channel(trimmed) {
        return Ok(echo_core::channel_identity::MENTIONS_CHANNEL.to_string());
    }
    if echo_core::channel_identity::is_whispers_channel(trimmed) {
        return Ok(echo_core::channel_identity::WHISPERS_CHANNEL.to_string());
    }

    let lower = trimmed.to_lowercase();
    let mut rest = lower.as_str();
    for scheme in ["https://", "http://"] {
        if let Some(stripped) = rest.strip_prefix(scheme) {
            rest = stripped;
            break;
        }
    }
    let mut from_url = false;
    for host in ["www.twitch.tv/", "m.twitch.tv/", "twitch.tv/"] {
        if let Some(stripped) = rest.strip_prefix(host) {
            rest = stripped;
            from_url = true;
            break;
        }
    }
    while let Some(channel_path) = CHANNEL_PATH_PREFIXES
        .iter()
        .find_map(|prefix| rest.strip_prefix(prefix))
    {
        rest = channel_path;
    }
    let segment = rest
        .split(['/', '?', '#'])
        .find(|part| !part.is_empty())
        .unwrap_or(rest);
    if from_url && NON_CHANNEL_PATHS.contains(&segment) {
        return Err(ChannelInputError::Invalid);
    }
    let login = segment.trim_start_matches(['#', '@']);
    let login = if login.is_empty() {
        lower.trim_start_matches(['#', '@'])
    } else {
        login
    };

    if is_valid_twitch_login(login) {
        Ok(login.to_string())
    } else {
        Err(ChannelInputError::Invalid)
    }
}

/// The channel a Twitch web address belongs to, or `None` for other sites and
/// for Twitch pages that are not about one channel.
pub fn twitch_channel_from_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let is_twitch = matches!(parsed.scheme(), "http" | "https")
        && matches!(
            parsed.host_str()?,
            "twitch.tv" | "www.twitch.tv" | "m.twitch.tv" | "go.twitch.tv"
        );
    if !is_twitch {
        return None;
    }
    normalize_channel_input(&format!("https://twitch.tv{}", parsed.path())).ok()
}

/// Twitch login charset: 1-25 of `[a-z0-9_]`. Safe as a file name or a URL
/// path segment as-is.
pub fn is_valid_twitch_login(login: &str) -> bool {
    (1..=25).contains(&login.len())
        && login
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn strips_prefixes_and_urls() {
        for input in [
            "xqc",
            "#xqc",
            "@XQC",
            "  xQc ",
            "twitch.tv/xqc",
            "https://www.twitch.tv/xqc",
            "https://twitch.tv/xqc/videos?filter=all",
            "https://www.twitch.tv/popout/xqc/chat?popout=",
            "m.twitch.tv/xqc",
            "https://www.twitch.tv/moderator/xqc",
            "twitch.tv/embed/xqc/chat",
        ] {
            assert_eq!(
                normalize_channel_input(input),
                Ok("xqc".to_string()),
                "{input}"
            );
        }
    }

    #[test]
    fn rejects_names_twitch_cannot_have() {
        for input in [
            "not a channel",
            "x.q.c",
            "a".repeat(26).as_str(),
            "ümlaut",
            "#",
            "https://www.twitch.tv/videos/123456",
            "twitch.tv/directory/category/just-chatting",
            "https://www.twitch.tv/settings/profile",
        ] {
            assert_eq!(
                normalize_channel_input(input),
                Err(ChannelInputError::Invalid),
                "{input}"
            );
        }
    }

    #[test]
    fn channel_links_name_their_channel() {
        for (url, channel) in [
            ("https://www.twitch.tv/xqc", Some("xqc")),
            ("https://twitch.tv/XQC/", Some("xqc")),
            ("http://m.twitch.tv/xqc?tt_medium=share#chat", Some("xqc")),
            ("https://go.twitch.tv/xqc", Some("xqc")),
            ("https://WWW.Twitch.TV/xqc/videos?filter=all", Some("xqc")),
            ("https://www.twitch.tv/popout/xqc/chat", Some("xqc")),
            (
                "https://www.twitch.tv/popout/moderator/xqc/chat",
                Some("xqc"),
            ),
            ("https://www.twitch.tv/xqc/clip/SomeSlug", Some("xqc")),
            ("https://m.twitch.tv/clip/SomeSlug", None),
            ("https://www.twitch.tv/popout/", None),
            ("https://www.twitch.tv/", None),
            ("https://www.twitch.tv/videos/123456", None),
            ("https://www.twitch.tv/directory/category/chess", None),
            ("https://www.twitch.tv/team/some_team", None),
            ("https://clips.twitch.tv/SomeClip", None),
            ("https://dashboard.twitch.tv/u/xqc", None),
            ("https://twitch.tv.example.com/xqc", None),
            ("https://example.com/twitch.tv/xqc", None),
            ("ftp://twitch.tv/xqc", None),
            ("xqc", None),
        ] {
            assert_eq!(twitch_channel_from_url(url).as_deref(), channel, "{url}");
        }
    }

    #[test]
    fn keeps_empty_and_special_channels() {
        assert_eq!(normalize_channel_input("   "), Ok(String::new()));
        assert_eq!(
            normalize_channel_input("#Whispers"),
            Ok("whispers".to_string())
        );
        assert_eq!(
            normalize_channel_input(echo_core::channel_identity::WATCHING_CHANNEL),
            Ok(echo_core::channel_identity::WATCHING_CHANNEL.to_string())
        );
        assert_eq!(
            normalize_channel_input(echo_core::channel_identity::MENTIONS_CHANNEL),
            Ok(echo_core::channel_identity::MENTIONS_CHANNEL.to_string())
        );
        // Someone's login, which is not the Mentions feed.
        assert_eq!(normalize_channel_input("mentions"), Ok("mentions".into()));
    }
}
