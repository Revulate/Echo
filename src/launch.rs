//! Echo's command line, and what a second launch asks the running Echo to do.

use crate::utils::channel_input::{is_valid_twitch_login, normalize_channel_input};
use std::ffi::OsString;

pub const HELP: &str = "\
Usage: echo [options]

Options:
  -a, --activate <channel>  Open a channel, or show it if it is already open.
                            A running Echo is used instead of starting another.
      --safe-mode           Start without EventSub and 7TV real-time services.
  -V, --version             Print the version.
  -h, --help                Print this help.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchOptions {
    Run {
        /// The channel to show, as a Twitch login.
        activate: Option<String>,
    },
    Help,
    /// An option Echo knows but cannot follow, with the reason.
    Invalid(String),
}

/// Read the options that concern a normal start. Arguments Echo does not know
/// are ignored, as other parts of the start-up read their own.
pub fn parse_options(args: &[String]) -> LaunchOptions {
    let mut activate = None;
    let mut args = args.iter().map(String::as_str);
    while let Some(argument) = args.next() {
        let value = match argument {
            "-h" | "--help" => return LaunchOptions::Help,
            "-a" | "--activate" => args.next(),
            _ => match argument.strip_prefix("--activate=") {
                Some(value) => Some(value),
                None => continue,
            },
        };
        match value.and_then(channel_argument) {
            Some(login) => activate = Some(login),
            None => {
                return LaunchOptions::Invalid(
                    "--activate needs a Twitch channel name, for example: --activate twitch"
                        .to_string(),
                );
            }
        }
    }
    LaunchOptions::Run { activate }
}

/// The arguments for an Echo that takes over from this one: all of `args`
/// except those that were about this start only, which are the channel to
/// open and that Windows made it after a crash.
pub fn arguments_for_relaunch(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut kept = Vec::new();
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        match argument.to_str() {
            Some("-a" | "--activate") => {
                args.next();
            }
            Some(crate::backend::crash_restart::RECOVERY_FLAG) => {}
            Some(text) if text.starts_with("--activate=") => {}
            _ => kept.push(argument),
        }
    }
    kept
}

/// A channel as typed (`name`, `#name`, `t:name` or its web address), or
/// `None` for anything that is not one Twitch channel.
fn channel_argument(value: &str) -> Option<String> {
    let value = value.trim();
    let login = normalize_channel_input(value.strip_prefix("t:").unwrap_or(value)).ok()?;
    is_channel(&login).then_some(login)
}

/// A Twitch login that is not one of the names Echo's own views use.
fn is_channel(login: &str) -> bool {
    is_valid_twitch_login(login)
        && !echo_core::channel_identity::is_whispers_channel(login)
        && !echo_core::channel_identity::is_watching_channel(login)
}

/// The most a running Echo reads of one request.
pub const MAX_ACTIVATION_REQUEST_BYTES: usize = 4096;
const ACTIVATE_REQUEST: &str = "activate";
const CHANNEL_PREFIX: &str = "channel ";

/// What a second launch hands to the running Echo before it exits.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivationRequest {
    /// The launcher's `XDG_ACTIVATION_TOKEN` (Linux only).
    pub token: Option<String>,
    /// The channel from `--activate`, as a Twitch login.
    pub channel: Option<String>,
}

impl ActivationRequest {
    pub fn encode(&self) -> String {
        let mut request = format!("{ACTIVATE_REQUEST}\n");
        if let Some(token) = &self.token {
            request.push_str(token);
            request.push('\n');
        }
        if let Some(channel) = &self.channel {
            request.push_str(CHANNEL_PREFIX);
            request.push_str(channel);
            request.push('\n');
        }
        request
    }

    /// Read a request from another process. Lines that are neither a token nor
    /// a channel are dropped; `None` when it is not an activation request.
    pub fn decode(request: &[u8]) -> Option<Self> {
        if request.len() > MAX_ACTIVATION_REQUEST_BYTES {
            return None;
        }
        let mut lines = std::str::from_utf8(request).ok()?.lines();
        if lines.next() != Some(ACTIVATE_REQUEST) {
            return None;
        }
        let mut decoded = Self::default();
        for line in lines {
            if let Some(channel) = line.strip_prefix(CHANNEL_PREFIX) {
                decoded.channel = Some(channel.to_string()).filter(|login| is_channel(login));
            } else if is_activation_token(line) {
                decoded.token = Some(line.to_string());
            }
        }
        Some(decoded)
    }
}

/// Activation tokens are opaque, but every compositor issues short printable
/// ASCII; anything else is not forwarded to the compositor.
pub fn is_activation_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 512 && token.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Show `login` in the main window: where it is open already, else in a new tab.
pub fn open_channel(login: String) {
    use crate::backend::ui_actions::NotificationTarget;

    crate::backend::push_ui_action(crate::backend::UiAction::OpenNotificationTarget(
        NotificationTarget::Channel { channel: login },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn parse(args: &[&str]) -> LaunchOptions {
        parse_options(&args.iter().map(ToString::to_string).collect::<Vec<_>>())
    }

    fn run(channel: Option<&str>) -> LaunchOptions {
        LaunchOptions::Run {
            activate: channel.map(str::to_string),
        }
    }

    #[test]
    fn a_channel_is_accepted_in_the_usual_spellings() {
        for args in [
            &["--activate", "xqc"][..],
            &["-a", "#XQC"],
            &["-a", "t:xqc"],
            &["--activate=xqc"],
            &["--safe-mode", "--activate", "https://www.twitch.tv/xqc"],
            &["-a", "other", "-a", "xqc"],
        ] {
            assert_eq!(parse(args), run(Some("xqc")), "{args:?}");
        }
    }

    #[test]
    fn anything_but_one_channel_is_refused() {
        for args in [
            &["--activate"][..],
            &["--activate="],
            &["-a", ""],
            &["-a", "two words"],
            &["-a", "--safe-mode"],
            &["-a", "t:a;t:b"],
            &["-a", "whispers"],
            &["-a", echo_core::channel_identity::WATCHING_CHANNEL],
        ] {
            assert!(matches!(parse(args), LaunchOptions::Invalid(_)), "{args:?}");
        }
    }

    #[test]
    fn unknown_arguments_do_not_stop_a_start() {
        assert_eq!(parse(&[]), run(None));
        assert_eq!(parse(&["--safe-mode", "--demo", "xqc"]), run(None));
        assert_eq!(parse(&["--help"]), LaunchOptions::Help);
        assert_eq!(parse(&["-a", "xqc", "-h"]), LaunchOptions::Help);
    }

    #[test]
    fn a_relaunch_keeps_only_what_was_not_about_one_start() {
        for (args, kept) in [
            (&[][..], &[][..]),
            (&["--crash-recovery"], &[]),
            (&["--crash-recovery", "--safe-mode"], &["--safe-mode"]),
            (
                &["--safe-mode", "-a", "xqc", "--demo"],
                &["--safe-mode", "--demo"],
            ),
            (&["--activate", "xqc", "--activate=xqc"], &[]),
        ] {
            let args = args.iter().map(OsString::from);
            assert_eq!(arguments_for_relaunch(args), kept);
        }
    }

    #[test]
    fn a_request_survives_the_trip_to_the_running_echo() {
        for (token, channel) in [
            (None, None),
            (Some("kwin-1234"), None),
            (None, Some("xqc")),
            (Some("kwin-1234"), Some("xqc")),
        ] {
            let request = ActivationRequest {
                token: token.map(str::to_string),
                channel: channel.map(str::to_string),
            };
            assert_eq!(
                ActivationRequest::decode(request.encode().as_bytes()),
                Some(request)
            );
        }
    }

    #[test]
    fn a_request_from_elsewhere_is_checked_again() {
        assert_eq!(ActivationRequest::decode(b""), None);
        assert_eq!(ActivationRequest::decode(b"other\nchannel xqc\n"), None);
        assert_eq!(ActivationRequest::decode(b"activate\n\xff"), None);
        let long = format!("activate\n{}", "a\n".repeat(MAX_ACTIVATION_REQUEST_BYTES));
        assert_eq!(ActivationRequest::decode(long.as_bytes()), None);
        for request in [
            &b"activate\nchannel Not A Login\n"[..],
            b"activate\nchannel whispers\n",
            b"activate\nchannel \n",
            b"activate\nnot a token\n",
        ] {
            assert_eq!(
                ActivationRequest::decode(request),
                Some(ActivationRequest::default())
            );
        }
    }
}
