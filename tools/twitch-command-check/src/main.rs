//! Contract: argument parsing and usage errors for the `/banid`, `/block`,
//! `/delete` and timeout-duration commands in `src/backend/commands/twitch_core.rs`.

#[path = "../../../src/backend/commands/twitch_core.rs"]
mod twitch_core;

use check_support::{FIXTURE_HEADER, assert_fixture};

const BLOCK_USAGE: &str = "Usage: /block <user>";

fn main() {
    let valid_cases = [
        (
            "banid",
            twitch_core::parse_banid_args("123456").unwrap().0,
            "123456",
        ),
        (
            "block",
            twitch_core::parse_single_username("@someviewer", BLOCK_USAGE).unwrap(),
            "someviewer",
        ),
        (
            "delete",
            twitch_core::parse_delete_args("abc-123-def").unwrap(),
            "abc-123-def",
        ),
    ];

    for (name, actual, expected) in valid_cases {
        assert_eq!(actual, expected, "{name} arguments parsed incorrectly");
    }

    assert!(twitch_core::parse_banid_args("").is_err());
    assert_eq!(twitch_core::parse_banid_args("123").unwrap(), ("123", None));
    assert_eq!(
        twitch_core::parse_banid_args(" 123  ban evasion ").unwrap(),
        ("123", Some("ban evasion"))
    );
    assert!(twitch_core::parse_single_username("@", BLOCK_USAGE).is_err());
    assert!(twitch_core::parse_single_username("someviewer extra", BLOCK_USAGE).is_err());
    assert!(twitch_core::parse_single_username("", BLOCK_USAGE).is_err());
    for (args, channels, rest) in [
        ("viewer 10m", &[][..], "viewer 10m"),
        ("--channel One viewer spam", &["One"], "viewer spam"),
        (
            "--channel one --channel=#two  --channel ONE --channel id:12 viewer --channel x",
            &["one", "two", "id:12"],
            "viewer --channel x",
        ),
        ("--channel one", &["one"], ""),
    ] {
        assert_eq!(
            twitch_core::split_channel_options(args).unwrap(),
            (channels.to_vec(), rest),
            "{args}"
        );
    }
    for args in [
        "--channel",
        "--channel=",
        "--channel id: viewer",
        "--channel --channel a",
    ] {
        assert!(twitch_core::split_channel_options(args).is_err(), "{args}");
    }
    assert!(twitch_core::parse_delete_args("").is_err());
    assert!(twitch_core::parse_delete_args("id extra").is_err());
    assert_eq!(
        twitch_core::parse_timeout_duration_token("1s").unwrap(),
        Some(1)
    );
    assert_eq!(
        twitch_core::parse_timeout_duration_token("2m").unwrap(),
        Some(120)
    );
    assert_eq!(
        twitch_core::parse_timeout_duration_token("1h").unwrap(),
        Some(3600)
    );
    assert_eq!(
        twitch_core::parse_timeout_duration_token("1d").unwrap(),
        Some(86400)
    );
    for (input, seconds) in [("1w", 604_800), ("1d2h", 93_600), ("2w", 1_209_600)] {
        assert_eq!(
            twitch_core::parse_timeout_duration_token(input).unwrap(),
            Some(seconds),
            "{input}"
        );
    }
    assert_eq!(
        twitch_core::parse_timeout_duration_token("spam").unwrap(),
        None
    );
    for (input, bare_unit, expected) in [
        ("90", 1, Some(90)),
        ("90", 60, Some(5400)),
        ("0", 60, Some(0)),
        ("30S", 60, Some(30)),
        ("1h 30 m", 1, Some(5400)),
        ("2 minutes", 1, Some(120)),
        ("1w1d1h1m1s", 1, Some(694_861)),
        ("", 1, None),
        ("h", 1, None),
        ("1w 70", 1, None),
        ("1.5h", 1, None),
        ("5x", 1, None),
        ("18446744073709551615w", 1, None),
    ] {
        assert_eq!(
            twitch_core::parse_duration_seconds(input, bare_unit),
            expected,
            "{input}"
        );
    }
    assert!(twitch_core::parse_timeout_duration_token("1x").is_err());
    for invalid in [
        "-1",
        "+1",
        ".5s",
        "1.5s",
        "0",
        "1d2",
        "15d",
        "2w1s",
        "18446744073709551615d",
    ] {
        assert!(
            twitch_core::parse_timeout_duration_token(invalid).is_err(),
            "{invalid}"
        );
    }

    println!("{FIXTURE_HEADER}");
    print_smoke_rows();
}

fn print_smoke_rows() {
    assert_fixture(
        "twitch_command_banid",
        twitch_core::parse_banid_args("123456").unwrap().0,
        "123456",
    );
    assert_fixture(
        "twitch_command_block_strips_at",
        twitch_core::parse_single_username("@someviewer", BLOCK_USAGE).unwrap(),
        "someviewer",
    );
    assert_fixture(
        "twitch_command_delete",
        twitch_core::parse_delete_args("abc-123-def").unwrap(),
        "abc-123-def",
    );

    assert_fixture(
        "twitch_command_banid_empty_rejected",
        twitch_core::parse_banid_args("").unwrap_err(),
        "Usage: /banid <userID> [reason]",
    );
    assert_fixture(
        "twitch_command_banid_reason",
        twitch_core::parse_banid_args("123 extra")
            .unwrap()
            .1
            .unwrap_or("none"),
        "extra",
    );
    assert_fixture(
        "twitch_command_block_empty_rejected",
        twitch_core::parse_single_username("@", BLOCK_USAGE).unwrap_err(),
        BLOCK_USAGE,
    );
    assert_fixture(
        "twitch_command_block_extra_rejected",
        twitch_core::parse_single_username("someviewer extra", BLOCK_USAGE).unwrap_err(),
        BLOCK_USAGE,
    );
    assert_fixture(
        "twitch_command_delete_empty_rejected",
        twitch_core::parse_delete_args("").unwrap_err(),
        "Usage: /delete <message_id>",
    );
}
