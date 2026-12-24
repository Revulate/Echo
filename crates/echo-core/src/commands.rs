//! Custom chat command model, trigger matching and the template syntax that
//! custom commands and moderation buttons share.

use serde::{Deserialize, Serialize};

/// Custom chat command
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomCommand {
    pub id: String,
    pub name: String,
    pub response: String,
    #[serde(default = "crate::default_true")]
    pub enabled: bool,
    /// Offered on a right-clicked message under "Execute command".
    #[serde(default)]
    pub show_in_message_menu: bool,
}

/// Match a command trigger against raw input, returning the argument tail.
///
/// A custom command only fires when the trigger ends on a word boundary, so
/// `/high` must not run a `/hi` command.
pub fn match_trigger<'a>(command: &CustomCommand, input: &'a str) -> Option<&'a str> {
    let trigger = command.name.trim();
    if trigger.is_empty() || !input.starts_with(trigger) {
        return None;
    }

    let rest = &input[trigger.len()..];
    if rest.is_empty() {
        return Some("");
    }
    if rest.chars().next().is_some_and(char::is_whitespace) {
        return Some(rest.trim_start());
    }
    None
}

/// One piece of a command template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplatePart<'a> {
    Text(&'a str),
    /// `{key}` or `{key;alt}`. `alt` replaces a value that is empty, and `raw`
    /// is the whole placeholder for callers that do not know `key`.
    Placeholder {
        raw: &'a str,
        key: &'a str,
        alt: &'a str,
    },
}

/// Split a template into text and placeholders in one pass, so a value that
/// itself contains `{…}` is never expanded again. `{{` stands for one `{`.
pub fn template_parts(template: &str) -> TemplateParts<'_> {
    TemplateParts { rest: template }
}

pub struct TemplateParts<'a> {
    rest: &'a str,
}

impl<'a> TemplateParts<'a> {
    fn take_bytes(&mut self, len: usize) -> &'a str {
        let (part, rest) = self.rest.split_at(len);
        self.rest = rest;
        part
    }
}

impl<'a> Iterator for TemplateParts<'a> {
    type Item = TemplatePart<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        match self.rest.find('{').unwrap_or(self.rest.len()) {
            0 if self.rest.starts_with("{{") => {
                let brace = &self.take_bytes(2)[..1];
                Some(TemplatePart::Text(brace))
            }
            0 => {
                let Some(end) = self.rest.find('}') else {
                    let len = self.rest.len();
                    return Some(TemplatePart::Text(self.take_bytes(len)));
                };
                let raw = self.take_bytes(end + 1);
                let inner = &raw[1..end];
                let (key, alt) = inner.split_once(';').unwrap_or((inner, ""));
                Some(TemplatePart::Placeholder { raw, key, alt })
            }
            start => Some(TemplatePart::Text(self.take_bytes(start))),
        }
    }
}

/// The zero-based argument a `{1}` or `{1+}` placeholder names, and whether it
/// takes every argument from there on.
pub fn argument_index(key: &str) -> Option<(usize, bool)> {
    let (number, to_end) = match key.strip_suffix('+') {
        Some(number) => (number, true),
        None => (key, false),
    };
    let index = number.parse::<usize>().ok()?.checked_sub(1)?;
    Some((index, to_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_split_into_text_and_placeholders() {
        let placeholder = |raw, key, alt| TemplatePart::Placeholder { raw, key, alt };
        for (template, parts) in [
            ("", vec![]),
            ("plain }", vec![TemplatePart::Text("plain }")]),
            (
                "/w {user.name} {1+;hi there}!",
                vec![
                    TemplatePart::Text("/w "),
                    placeholder("{user.name}", "user.name", ""),
                    TemplatePart::Text(" "),
                    placeholder("{1+;hi there}", "1+", "hi there"),
                    TemplatePart::Text("!"),
                ],
            ),
            (
                "{{user} {",
                vec![
                    TemplatePart::Text("{"),
                    TemplatePart::Text("user} "),
                    TemplatePart::Text("{"),
                ],
            ),
        ] {
            assert_eq!(template_parts(template).collect::<Vec<_>>(), parts);
        }
    }

    #[test]
    fn argument_placeholders_count_from_one() {
        assert_eq!(argument_index("1"), Some((0, false)));
        assert_eq!(argument_index("2+"), Some((1, true)));
        for key in ["0", "0+", "+", "user", "1.5", ""] {
            assert_eq!(argument_index(key), None, "{key}");
        }
    }

    #[test]
    fn commands_saved_before_the_message_menu_stay_out_of_it() {
        let command: CustomCommand =
            serde_json::from_str(r#"{"id":"1","name":"/hi","response":"hello"}"#).unwrap();
        assert!(command.enabled);
        assert!(!command.show_in_message_menu);
    }

    #[test]
    fn trigger_requires_word_boundary() {
        let command = CustomCommand {
            id: "1".to_string(),
            name: "/hi".to_string(),
            response: "hello".to_string(),
            enabled: true,
            show_in_message_menu: false,
        };

        assert_eq!(match_trigger(&command, "/hi there"), Some("there"));
        assert_eq!(match_trigger(&command, "/high"), None);
    }
}
