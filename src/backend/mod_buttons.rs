//! Moderation button configuration
//! Configurable buttons that appear on message hover when user is a moderator

use echo_core::commands::{TemplatePart, argument_index, template_parts};
use serde::{Deserialize, Serialize};

const MESSAGE_ID_KEYS: &[&str] = &["msg.id", "msg-id", "msg_id", "message.id"];
const MESSAGE_TEXT_KEYS: &[&str] = &["msg.text", "message", "message.text"];

/// The values a button can use. Unknown ones are empty, which gives the
/// placeholder's alternative text.
#[derive(Debug, Clone, Copy, Default)]
pub struct ModButtonContext<'a> {
    pub username: &'a str,
    pub user_display_name: &'a str,
    pub user_id: &'a str,
    pub message_id: &'a str,
    pub message_text: &'a str,
    pub channel: &'a str,
    pub channel_id: &'a str,
    pub my_name: &'a str,
    pub my_id: &'a str,
    pub stream_title: &'a str,
    pub stream_game: &'a str,
}

impl<'a> ModButtonContext<'a> {
    /// The value of placeholder `key`, or `None` when no variable has that name.
    pub fn value(&self, key: &str) -> Option<&'a str> {
        Some(match key {
            "user.name" | "user.login" | "user" => self.username,
            "user.display_name" => self.user_display_name,
            "user.id" => self.user_id,
            key if MESSAGE_ID_KEYS.contains(&key) => self.message_id,
            key if MESSAGE_TEXT_KEYS.contains(&key) => self.message_text,
            "channel.name" | "channel.login" | "channel" => self.channel,
            "channel.id" => self.channel_id,
            "my.name" => self.my_name,
            "my.id" => self.my_id,
            "stream.title" => self.stream_title,
            "stream.game" => self.stream_game,
            // A button is clicked, not typed, so it has no arguments.
            key if argument_index(key).is_some() => "",
            _ => return None,
        })
    }
}

/// A configurable moderation button
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModButtonConfig {
    /// Display label (shown on hover tooltip)
    pub label: String,
    /// The command to execute (e.g., "/timeout {user} 60", "/ban {user}")
    /// Supports the placeholders of [`ModButtonContext`], such as {user.name},
    /// {msg.id}, {msg.text} and {channel.name}, each with an optional
    /// alternative text as in {stream.game;no category}.
    pub command: String,
    /// Optional custom icon path (if None, uses default icon)
    pub icon: Option<String>,
    /// Whether this is a destructive action (shown in red)
    pub is_destructive: bool,
}

impl ModButtonConfig {
    /// Resolve the command by replacing placeholders
    pub fn resolve_command(&self, username: &str, message_id: &str) -> String {
        self.resolve_with_context(ModButtonContext {
            username,
            message_id,
            ..ModButtonContext::default()
        })
    }

    /// Resolve the command in one pass, so chat text that contains `{…}` is
    /// passed on as it was written.
    pub fn resolve_with_context(&self, context: ModButtonContext<'_>) -> String {
        let mut output = String::with_capacity(self.command.len());
        for part in template_parts(&self.command) {
            output.push_str(match part {
                TemplatePart::Text(text) => text,
                TemplatePart::Placeholder { raw, key, alt } => match context.value(key) {
                    Some("") => alt,
                    Some(value) => value,
                    None => raw,
                },
            });
        }
        output
    }

    /// Return true when this button requires message-specific context that is
    /// unavailable from a plain user card.
    pub fn requires_message_context(&self) -> bool {
        template_parts(&self.command).any(|part| {
            matches!(
                part,
                TemplatePart::Placeholder { key, .. }
                    if MESSAGE_ID_KEYS.contains(&key) || MESSAGE_TEXT_KEYS.contains(&key)
            )
        })
    }
}

/// Default mod button configuration
pub fn default_mod_buttons() -> Vec<ModButtonConfig> {
    let mut buttons = vec![ModButtonConfig {
        label: "Delete".to_string(),
        command: "/delete {msg.id}".to_string(),
        icon: None,
        is_destructive: false,
    }];

    buttons.extend(
        [
            ("1s", 1),
            ("10s", 10),
            ("30s", 30),
            ("1m", 60),
            ("5m", 300),
            ("10m", 600),
            ("1h", 3600),
            ("1d", 86400),
        ]
        .into_iter()
        .map(|(label, seconds)| ModButtonConfig {
            label: label.to_string(),
            command: format!("/timeout {{user.name}} {seconds}"),
            icon: None,
            is_destructive: false,
        }),
    );

    buttons.push(ModButtonConfig {
        label: "Ban".to_string(),
        command: "/ban {user.name}".to_string(),
        icon: None,
        is_destructive: true,
    });

    buttons
}
