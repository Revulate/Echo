//! Which words of a chat draft a spell checker should look at.
//!
//! Chat drafts are full of tokens no dictionary knows: links, mentions, emoji
//! codes, bot commands, emote codes. Only plain words are returned, because a
//! missed typo costs less than an underline below something that is right.

use std::ops::Range;

/// A plain word of a draft and the whitespace-separated token it is part of,
/// as byte ranges into the draft.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftWord {
    pub token: Range<usize>,
    pub range: Range<usize>,
}

/// The plain words of `draft` in order. A command's name and arguments are
/// left out, except the text of commands that send a message.
pub fn draft_words(draft: &str) -> impl Iterator<Item = DraftWord> + '_ {
    let start = message_start(draft).unwrap_or(draft.len());
    tokens(&draft[start..]).filter_map(move |token| {
        let token = token.start + start..token.end + start;
        let word = plain_word(&draft[token.clone()])?;
        Some(DraftWord {
            range: token.start + word.start..token.start + word.end,
            token,
        })
    })
}

fn tokens(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    text.split_whitespace().map(|token| {
        let start = token.as_ptr() as usize - text.as_ptr() as usize;
        start..start + token.len()
    })
}

/// Where the text other people read starts, or `None` when the draft is a
/// command that sends no such text.
fn message_start(draft: &str) -> Option<usize> {
    let mut tokens = tokens(draft);
    let Some(first) = tokens.next() else {
        return Some(0);
    };
    let Some(command) = draft[first.clone()].strip_prefix('/') else {
        return Some(0);
    };
    let command = command.to_ascii_lowercase();
    match command.as_str() {
        "me" | "r" | "settitle" => Some(first.end),
        "w" | "whisper" | "reply" => tokens.next().map(|user| user.end),
        _ if command.starts_with("announce") => Some(first.end),
        _ => None,
    }
}

/// The word in `token` once the punctuation around it is gone, or `None` when
/// what remains is not a plain word.
fn plain_word(token: &str) -> Option<Range<usize>> {
    let core = token.trim_start_matches([
        '"', '\'', '(', '[', '{', '*', '~', '-', '“', '”', '„', '‘', '’', '«', '»', '¿', '¡', '…',
    ]);
    let start = token.len() - core.len();
    let core = core.trim_end_matches(|ch: char| {
        // These belong to links, names, codes and expressions.
        !ch.is_alphanumeric() && !"/\\@#_=&%$<>|".contains(ch)
    });

    let mut previous = '\'';
    let mut letters = 0;
    for ch in core.chars() {
        if is_joiner(ch) {
            if is_joiner(previous) {
                return None;
            }
        } else if !ch.is_alphabetic()
            || is_unspaced_script(ch)
            // A capital inside a word is an emote code or a name.
            || (ch.is_uppercase() && previous.is_lowercase())
        {
            return None;
        } else {
            letters += 1;
        }
        previous = ch;
    }
    (letters > 1).then(|| start..start + core.len())
}

fn is_joiner(ch: char) -> bool {
    matches!(ch, '\'' | '’' | '-')
}

/// Scripts written without spaces between words, where a token is not a word.
fn is_unspaced_script(ch: char) -> bool {
    matches!(
        ch,
        '\u{0E00}'..='\u{0EFF}'      // Thai, Lao
        | '\u{1000}'..='\u{109F}'    // Myanmar
        | '\u{1780}'..='\u{17FF}'    // Khmer
        | '\u{3040}'..='\u{30FF}'    // Hiragana, Katakana
        | '\u{3400}'..='\u{4DBF}'    // Han
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{20000}'..='\u{3FFFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(draft: &str) -> Vec<&str> {
        draft_words(draft).map(|word| &draft[word.range]).collect()
    }

    #[test]
    fn punctuation_around_a_word_is_left_out() {
        assert_eq!(
            words("Hello, (world)! \"quoted\" *stars* it's well-known… ok?"),
            [
                "Hello",
                "world",
                "quoted",
                "stars",
                "it's",
                "well-known",
                "ok"
            ]
        );
        assert_eq!(words("naïve übung привет"), ["naïve", "übung", "привет"]);
        assert_eq!(words("nice😀 word:)"), ["nice", "word"]);
    }

    #[test]
    fn links_names_codes_and_numbers_are_not_words() {
        for draft in [
            "https://example.com/path https:// example.com www.x.y/z",
            "@someone #channel :smile: !so $5 50k 2nd h4x0r",
            "some_name name_ a/b C:\\dir key=value",
            "monkaS PogChamp xD :D D: <3 a I",
            "a--b don''t 日本語 ภาษาไทย",
            "",
            "   ",
        ] {
            assert_eq!(words(draft), [""; 0], "{draft}");
        }
    }

    #[test]
    fn a_word_keeps_the_token_it_came_from() {
        let draft = " so (helo), ok";
        let word = draft_words(draft).nth(1).unwrap();
        assert_eq!(&draft[word.range], "helo");
        assert_eq!(&draft[word.token], "(helo),");
    }

    #[test]
    fn only_the_message_of_a_command_is_checked() {
        assert_eq!(words("/me waves back"), ["waves", "back"]);
        assert_eq!(words(" /AnnounceBlue hi all"), ["hi", "all"]);
        assert_eq!(words("/w somebody hi there"), ["hi", "there"]);
        assert_eq!(words("/w somebody"), [""; 0]);
        assert_eq!(words("/timeout somebody 10 being rude"), [""; 0]);
        assert_eq!(words("/mycommand some text"), [""; 0]);
        assert_eq!(words("not /me a command"), ["not", "command"]);
    }
}
