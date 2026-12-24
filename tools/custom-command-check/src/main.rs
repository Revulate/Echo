//! Contract: custom-command expansion in `src/backend/commands/custom.rs`: argument
//! and channel/stream placeholders, fallbacks, disabled commands, built-in command
//! protection and word-boundary matching.

#[allow(dead_code)] // commands only read placeholder values from it
#[path = "../../../src/backend/mod_buttons.rs"]
mod mod_buttons;

mod backend {
    pub(crate) use crate::mod_buttons;

    #[derive(Clone)]
    pub struct StreamInfo {
        pub title: String,
        pub game_name: Option<String>,
    }

    pub fn get_stream_info(channel: &str) -> Option<StreamInfo> {
        if channel
            .trim_start_matches('#')
            .eq_ignore_ascii_case("missing")
        {
            return None;
        }

        Some(StreamInfo {
            title: "Fixture Stream".to_string(),
            game_name: Some("Fixture Game".to_string()),
        })
    }

    pub async fn get_stream_info_async(channel: &str) -> Option<StreamInfo> {
        get_stream_info(channel)
    }

    pub mod settings {
        use std::sync::{LazyLock, Mutex};

        pub use echo_core::commands::CustomCommand;

        static COMMANDS: LazyLock<Mutex<Vec<CustomCommand>>> =
            LazyLock::new(|| Mutex::new(Vec::new()));

        pub fn get_custom_commands() -> Vec<CustomCommand> {
            COMMANDS
                .lock()
                .map(|commands| commands.clone())
                .unwrap_or_default()
        }

        pub fn set_custom_commands(commands: Vec<CustomCommand>) {
            if let Ok(mut stored) = COMMANDS.lock() {
                *stored = commands;
            }
        }

        pub fn get_username() -> Option<String> {
            Some("echo_user".to_string())
        }
    }

    pub mod twitch_api {
        pub fn get_cached_channel_id(channel: &str) -> Option<String> {
            if channel.eq_ignore_ascii_case("missing") {
                return None;
            }

            Some(format!("{channel}-cached-id"))
        }

        pub async fn get_user_id_cached(user: &str) -> Result<String, String> {
            if user.eq_ignore_ascii_case("missing") {
                return Err("missing user".to_string());
            }

            Ok(format!("{user}-id"))
        }
    }

    pub mod commands {
        pub fn is_builtin_command(command: &str) -> bool {
            matches!(
                command.to_ascii_lowercase().as_str(),
                "ban" | "timeout" | "me"
            )
        }

        pub mod custom {
            include!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../src/backend/commands/custom.rs"
            ));
        }
    }
}

use check_support::{FIXTURE_HEADER, assert_fixture, bool_text};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

fn main() {
    backend::settings::set_custom_commands(vec![
        backend::settings::CustomCommand {
            id: "hello".to_string(),
            name: "/hello".to_string(),
            response: "Hello {1+} from {channel.name}".to_string(),
            enabled: true,
            show_in_message_menu: false,
        },
        backend::settings::CustomCommand {
            id: "disabled".to_string(),
            name: "/disabled".to_string(),
            response: "hidden".to_string(),
            enabled: false,
            show_in_message_menu: false,
        },
        backend::settings::CustomCommand {
            id: "builtin".to_string(),
            name: "/ban".to_string(),
            response: "must not expand".to_string(),
            enabled: true,
            show_in_message_menu: false,
        },
        backend::settings::CustomCommand {
            id: "dynamic".to_string(),
            name: "!info".to_string(),
            response: "{my.name}:{channel.id}:{stream.title}:{stream.game}:{{:{9}".to_string(),
            enabled: true,
            show_in_message_menu: false,
        },
        backend::settings::CustomCommand {
            id: "fallback".to_string(),
            name: "!fallback".to_string(),
            response: "{channel}:{channel.id;no-id}:{stream.title;offline}:{stream.game;no-game}:{user.name;no-user}{input.text}:{unknown;literal}".to_string(),
            enabled: true,
            show_in_message_menu: false,
        },
    ]);

    let hello = block_on(backend::commands::custom::expand_custom_command(
        "#SomeChannel",
        "/hello one two",
    ));
    assert_eq!(hello.as_deref(), Some("Hello one two from SomeChannel"));
    let disabled = block_on(backend::commands::custom::expand_custom_command(
        "#SomeChannel",
        "/disabled",
    ));
    assert_eq!(disabled, None);
    let builtin = block_on(backend::commands::custom::expand_custom_command(
        "#SomeChannel",
        "/ban someone",
    ));
    assert_eq!(builtin, None);
    let word_boundary = block_on(backend::commands::custom::expand_custom_command(
        "#SomeChannel",
        "/hellothere",
    ));
    assert_eq!(word_boundary, None);
    let dynamic = block_on(backend::commands::custom::expand_custom_command(
        "#SomeChannel",
        "!info",
    ));
    assert_eq!(
        dynamic.as_deref(),
        Some("echo_user:SomeChannel-cached-id:Fixture Stream:Fixture Game:{:")
    );
    let fallback = block_on(backend::commands::custom::expand_custom_command(
        "#missing",
        "!fallback",
    ));
    assert_eq!(
        fallback.as_deref(),
        Some("missing:no-id:offline:no-game:no-user:{unknown;literal}")
    );

    let on_message = |response: &str, text: &str, selection: Option<&str>, draft: &str| {
        block_on(backend::commands::custom::expand_command_on_message(
            response,
            "#SomeChannel",
            &backend::commands::custom::CommandMessage {
                sender: "viewer".to_string(),
                display_name: "Viewer".to_string(),
                user_id: "42".to_string(),
                message_id: "m1".to_string(),
                text: text.to_string(),
                selection: selection.map(str::to_string),
                draft: draft.to_string(),
            },
        ))
    };
    for (response, text, selection, expected) in [
        (
            "/w {user.name} {msg.id} {input.text}",
            "hi",
            None,
            Ok("/w viewer m1 my draft"),
        ),
        ("!quote {1+}", "one two", None, Ok("!quote one two")),
        ("!quote {1+}", "one two", Some("two"), Ok("!quote two")),
        // Placeholders and line breaks in chat text stay text.
        (
            "!quote {msg.text}",
            "{channel.name}\n{1}",
            None,
            Ok("!quote {channel.name} {1}"),
        ),
        ("{1+}", "/ban viewer", None, Err(())),
        ("/{1+}", "ban viewer", None, Err(())),
        ("/ban{msg.text}", "id viewer", None, Err(())),
        ("{msg.text}", "", None, Err(())),
        ("{1+;/help}", "", None, Ok("/help")),
    ] {
        assert_eq!(
            on_message(response, text, selection, "my draft")
                .as_deref()
                .map_err(|_| ()),
            expected,
            "{response} on {text}"
        );
    }

    // The draft is the user's own text, so it may choose the command.
    for (response, draft, expected) in [
        (
            "{input.text} @{user.name}",
            "/me waves at",
            Ok("/me waves at @viewer"),
        ),
        ("{input.text}{1}", "/", Err(())),
        ("{input.text} {1+}", "", Err(())),
    ] {
        assert_eq!(
            on_message(response, "/ban viewer", None, draft)
                .as_deref()
                .map_err(|_| ()),
            expected,
            "{response} with the draft {draft:?}"
        );
    }

    println!("{FIXTURE_HEADER}");
    print_smoke_rows(
        hello.as_deref(),
        disabled.as_deref(),
        builtin.as_deref(),
        word_boundary.as_deref(),
        dynamic.as_deref(),
        fallback.as_deref(),
    );
}

fn print_smoke_rows(
    hello: Option<&str>,
    disabled: Option<&str>,
    builtin: Option<&str>,
    word_boundary: Option<&str>,
    dynamic: Option<&str>,
    fallback: Option<&str>,
) {
    assert_fixture(
        "custom_command_arg_tail",
        hello.unwrap_or("none"),
        "Hello one two from SomeChannel",
    );
    assert_fixture(
        "custom_command_disabled_skipped",
        bool_text(disabled.is_none()),
        "true",
    );
    assert_fixture(
        "custom_command_builtin_protected",
        bool_text(builtin.is_none()),
        "true",
    );
    assert_fixture(
        "custom_command_word_boundary",
        bool_text(word_boundary.is_none()),
        "true",
    );
    assert_fixture(
        "custom_command_dynamic_placeholders",
        dynamic.unwrap_or("none"),
        "echo_user:SomeChannel-cached-id:Fixture Stream:Fixture Game:{:",
    );
    assert_fixture(
        "custom_command_fallback_placeholders",
        fallback.unwrap_or("none"),
        "missing:no-id:offline:no-game:no-user:{unknown;literal}",
    );
}

fn block_on<F: Future>(future: F) -> F::Output {
    let mut cx = Context::from_waker(Waker::noop());
    let mut future = Box::pin(future);
    loop {
        match Pin::new(&mut future).poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
