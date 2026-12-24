//! Misspelled words of composer drafts.
//!
//! A draft is looked over when it changes. Words the checker already judged
//! are marked at once, so underlines follow the text as it moves; new words
//! are asked about after a pause in typing.

use super::*;
use crate::backend::spellcheck::{self, Verdict};
use crate::components::overlays::ComposerMisspelling;
use echo_text_core::spelling::{DraftWord, draft_words};

/// Pause in typing before new words are checked.
const CHECK_PAUSE: Duration = Duration::from_millis(300);
/// Words of one draft that are looked at. The verdict cache holds several
/// times as many, so checking a draft never pushes out its own answers.
const MAX_WORDS: usize = 512;

pub(super) struct MisspelledWord {
    pub(super) range: Range<usize>,
    suggestions: Arc<[String]>,
}

/// The spelling of one split's draft.
pub(super) struct ComposerSpelling {
    text: String,
    /// The preview resolved for the draft. A new one stands for new text,
    /// another channel, other emotes or another layout.
    draft: Arc<DraftPreview>,
    /// Where the last edit left the caret, until it moves. The word there is
    /// still being typed.
    typing_at: Option<usize>,
    /// [`spellcheck::revision`] the words were looked up at.
    revision: u64,
    misspelled: Option<Arc<[MisspelledWord]>>,
    /// Asks about the words without a verdict. Dropping it cancels the wait.
    _check: Option<Task<()>>,
}

impl ComposerSpelling {
    /// [`Self::typing_at`] once the draft is `text` with the caret at
    /// `cursor`.
    fn typing_at(&self, text: &str, cursor: usize) -> Option<usize> {
        if self.text == text {
            self.typing_at.filter(|typing_at| *typing_at == cursor)
        } else {
            Some(cursor)
        }
    }
}

impl ChatInputRenderer {
    /// The words to underline in `split_id`'s draft, asking the checker about
    /// the ones it has not seen.
    pub(super) fn sync_spelling(
        &mut self,
        split_id: SplitId,
        text: &str,
        cursor: usize,
        draft: &Arc<DraftPreview>,
        host: &ComposerWindow,
        cx: &mut Context<Self>,
    ) -> Option<Arc<[MisspelledWord]>> {
        if text.is_empty() || !backend::settings::get_check_spelling() {
            self.spelling.remove(&split_id);
            return None;
        }

        let revision = spellcheck::revision();
        let previous = self.spelling.get(&split_id);
        let typing_at = previous.and_then(|spelling| spelling.typing_at(text, cursor));
        if let Some(spelling) = previous
            && Arc::ptr_eq(&spelling.draft, draft)
            && spelling.revision == revision
            && spelling.typing_at == typing_at
        {
            return spelling.misspelled.clone();
        }

        let channel = self
            .draft_preview_cache
            .get(&split_id)
            .map_or("", |entry| entry.key.channel_key.as_str());
        let (misspelled, unknown) = review_draft(channel, text, typing_at);
        let check =
            (!unknown.is_empty()).then(|| Self::check_spelling(split_id, unknown, host, cx));
        let misspelled = (!misspelled.is_empty()).then(|| Arc::from(misspelled));
        self.spelling.insert(
            split_id,
            ComposerSpelling {
                text: text.to_string(),
                draft: Arc::clone(draft),
                typing_at,
                revision,
                misspelled: misspelled.clone(),
                _check: check,
            },
        );
        misspelled
    }

    /// Have `words` checked after a pause, then repaint the composer.
    fn check_spelling(
        split_id: SplitId,
        words: Vec<String>,
        host: &ComposerWindow,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let host = host.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHECK_PAUSE).await;
            if spellcheck::check(words).await.is_err() {
                return;
            }
            let _ = this.update(cx, |_, cx| cx.notify());
            cx.update(|cx| {
                update_composer_host!(&host, cx, |host, cx| host.repaint_composer(split_id, cx));
            });
        })
    }

    /// The underlined word at `offset`, for the composer's menu.
    pub(super) fn misspelling_at(
        &self,
        split_id: SplitId,
        offset: usize,
    ) -> Option<ComposerMisspelling> {
        let text = self.input_manager.draft(split_id)?;
        let word = self
            .spelling
            .get(&split_id)?
            .misspelled
            .as_deref()?
            .iter()
            .find(|word| word.range.start <= offset && offset <= word.range.end)?;
        Some(ComposerMisspelling {
            range: word.range.clone(),
            word: text.get(word.range.clone())?.to_string(),
            suggestions: Arc::clone(&word.suggestions),
        })
    }
}

/// The misspelled words of `text`, and the words the checker has to be asked
/// about.
fn review_draft(
    channel: &str,
    text: &str,
    typing_at: Option<usize>,
) -> (Vec<MisspelledWord>, Vec<String>) {
    let words: Vec<DraftWord> = draft_words(text)
        .filter(|word| typing_at.is_none_or(|at| at < word.range.start || word.range.end < at))
        .take(MAX_WORDS)
        .collect();
    let verdicts = spellcheck::look_up(words.iter().map(|word| &text[word.range.clone()]));
    let mut misspelled = Vec::new();
    let mut unknown = Vec::new();
    for (word, verdict) in words.into_iter().zip(verdicts) {
        if verdict == Some(Verdict::Correct) || is_name(channel, text, &word) {
            continue;
        }
        match verdict {
            Some(Verdict::Misspelled(suggestions)) => misspelled.push(MisspelledWord {
                range: word.range,
                suggestions,
            }),
            _ => unknown.push(text[word.range].to_string()),
        }
    }
    (misspelled, unknown)
}

/// Whether `word` names an emote, a chatter or the channel instead of being
/// prose.
fn is_name(channel: &str, text: &str, word: &DraftWord) -> bool {
    let name = &text[word.range.clone()];
    let is_emote =
        |token: &str| backend::slots::resolve_input_emote_token(channel, token).is_some();
    is_emote(&text[word.token.clone()])
        || (word.token != word.range && is_emote(name))
        || name.eq_ignore_ascii_case(channel)
        || backend::irc::is_recent_chatter(channel, name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn only_an_edit_makes_the_word_at_the_caret_one_being_typed() {
        let spelling = |typing_at| ComposerSpelling {
            text: "i recieve it".to_string(),
            draft: Arc::new(DraftPreview {
                items: Vec::new(),
                overflow_count: 0,
            }),
            typing_at,
            revision: 0,
            misspelled: None,
            _check: None,
        };
        // The caret rests in a word. A review for other emotes or another
        // layout brings the same text.
        assert_eq!(spelling(None).typing_at("i recieve it", 5), None);
        assert_eq!(spelling(None).typing_at("i recieves it", 9), Some(9));
        // The word stays the one being typed until the caret moves.
        assert_eq!(spelling(Some(9)).typing_at("i recieve it", 9), Some(9));
        assert_eq!(spelling(Some(9)).typing_at("i recieve it", 5), None);
    }

    #[test]
    fn the_word_being_typed_and_names_are_not_asked_about() {
        let channel = "spellreviewchannel";
        backend::irc::track_chatter(channel, "spellreviewchatter", "SpellReviewChatter", None);
        let unknown = |text: &str, typing_at| review_draft(channel, text, typing_at).1;

        let text = "spellreviewone spellreviewtwo";
        assert_eq!(unknown(text, Some(text.len())), ["spellreviewone"]);
        assert_eq!(unknown(text, None), ["spellreviewone", "spellreviewtwo"]);
        // A space or a punctuation mark ends the word.
        let text = "spellreviewone,";
        assert_eq!(unknown(text, Some(text.len())), ["spellreviewone"]);

        assert_eq!(
            unknown(
                "Spellreviewchatter, spellreviewchannel :) @spellreviewone",
                None
            ),
            [""; 0]
        );
    }
}
