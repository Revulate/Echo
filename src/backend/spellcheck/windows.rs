//! The Windows spell checking API, with the dictionaries of the languages the
//! user listed in Windows.

use super::Verdict;
use std::ops::Range;
use windows::System::UserProfile::GlobalizationPreferences;
use windows::Win32::Foundation::S_OK;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, ISpellChecker, ISpellCheckerFactory, LOCALE_SSCRIPTS, SpellCheckerFactory,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, IEnumString,
};
use windows::core::{HSTRING, PWSTR};

/// Suggestions kept for a misspelled word.
const MAX_SUGGESTIONS: usize = 5;
/// Dictionaries asked about a word. Each one keeps its word list in memory.
const MAX_LANGUAGES: usize = 4;

/// Lives on the thread that opened it.
pub(super) struct Checker {
    /// Dropped before `_com`.
    languages: Vec<Language>,
    _com: ComApartment,
}

struct Language {
    checker: ISpellChecker,
    /// ISO 15924 names of the scripts it is written in, such as `Latn;`.
    scripts: String,
}

struct ComApartment;

impl ComApartment {
    fn enter() -> Option<Self> {
        // SAFETY: called on a thread Echo created; a success is balanced by
        // the `CoUninitialize` in `drop` on the same thread.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .ok()?;
        // Made only after a success, because dropping one leaves COM.
        Some(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: balances the successful `CoInitializeEx` in `enter`.
        unsafe { CoUninitialize() }
    }
}

impl Checker {
    /// `None` when Windows has no dictionary for any of the user's languages.
    pub(super) fn open() -> Option<Self> {
        let com = ComApartment::enter()?;
        let languages: Vec<HSTRING> = GlobalizationPreferences::Languages()
            .ok()?
            .into_iter()
            .collect();
        Self::with_languages(com, &languages)
    }

    fn with_languages(com: ComApartment, languages: &[HSTRING]) -> Option<Self> {
        // SAFETY: COM is initialized on this thread, and the language tags
        // are NUL-terminated strings that outlive the calls.
        let languages: Vec<Language> = unsafe {
            let factory: ISpellCheckerFactory =
                CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            languages
                .iter()
                .filter(|tag| {
                    factory
                        .IsSupported(*tag)
                        .is_ok_and(|supported| supported.as_bool())
                })
                .take(MAX_LANGUAGES)
                .filter_map(|tag| {
                    Some(Language {
                        checker: factory.CreateSpellChecker(tag).ok()?,
                        scripts: scripts_of(tag),
                    })
                })
                .collect()
        };
        (!languages.is_empty()).then_some(Self {
            languages,
            _com: com,
        })
    }

    /// The checkers of the languages written in `word`'s script. The others
    /// would call every such word wrong.
    fn checkers_for(&self, word: &str) -> Vec<&ISpellChecker> {
        let Some(script) = script_of(word) else {
            return Vec::new();
        };
        self.languages
            .iter()
            .filter(|language| language.scripts.contains(script))
            .map(|language| &language.checker)
            .collect()
    }

    /// A word is wrong only when every language that could have it rejects it,
    /// because people mix languages in one message.
    pub(super) fn check(&self, word: &str) -> Verdict {
        let checkers = self.checkers_for(word);
        let asked = dictionary_form(word);
        let errors: Option<Vec<Range<usize>>> = checkers
            .iter()
            .map(|checker| first_error(checker, &asked))
            .collect();
        let Some(errors) = errors.filter(|errors| !errors.is_empty()) else {
            return Verdict::Correct;
        };
        let mut lists: Vec<Suggestions> = checkers
            .iter()
            .zip(errors)
            .filter_map(|(checker, error)| Suggestions::ask(checker, word, &asked, error))
            .collect();
        // Every language's best guess comes before any second guess.
        let mut suggestions: Vec<String> = Vec::new();
        while !lists.is_empty() && suggestions.len() < MAX_SUGGESTIONS {
            lists.retain(|list| {
                let Some(suggestion) = list.next() else {
                    return false;
                };
                if !suggestions.contains(&suggestion) {
                    suggestions.push(suggestion);
                }
                true
            });
        }
        suggestions.truncate(MAX_SUGGESTIONS);
        Verdict::Misspelled(suggestions.into())
    }

    /// Add `word` to the user dictionary of one language, which is enough for
    /// [`Self::check`].
    pub(super) fn learn(&self, word: &str) {
        let checkers = self.checkers_for(word);
        let Some(checker) = checkers.first() else {
            return;
        };
        // SAFETY: the word is NUL-terminated and outlives the call.
        let added = unsafe { checker.Add(&dictionary_form(word)) };
        if let Err(error) = added {
            crate::log_app!(
                warn,
                code = error.code().0,
                "Could not add a word to the dictionary"
            );
        }
    }
}

/// Replacements for a whole word in which one checker found an error.
struct Suggestions {
    /// Replacements for the wrong part, which is one side of the hyphen in a
    /// word like "well-knwon".
    parts: IEnumString,
    before: String,
    after: String,
}

impl Suggestions {
    /// `error` is where `asked`, the dictionary form of `word`, is wrong.
    fn ask(
        checker: &ISpellChecker,
        word: &str,
        asked: &HSTRING,
        error: Range<usize>,
    ) -> Option<Self> {
        let part = HSTRING::from_wide(asked.get(error.clone())?);
        // Offsets into `asked` hold for `word` too: the apostrophes that
        // differ are one UTF-16 unit each.
        let word: Vec<u16> = word.encode_utf16().collect();
        Some(Self {
            before: String::from_utf16(word.get(..error.start)?).ok()?,
            after: String::from_utf16(word.get(error.end..)?).ok()?,
            // SAFETY: `part` is NUL-terminated and outlives the call.
            parts: unsafe { checker.Suggest(&part) }.ok()?,
        })
    }

    fn next(&self) -> Option<String> {
        let part = next_string(&self.parts)?;
        Some(format!("{}{part}{}", self.before, self.after))
    }
}

/// The dictionaries hold contractions with the plain apostrophe.
fn dictionary_form(word: &str) -> HSTRING {
    HSTRING::from(word.replace('’', "'"))
}

/// The scripts Windows lists for a language, or none when it does not know.
fn scripts_of(tag: &HSTRING) -> String {
    let mut scripts = [0_u16; 128];
    // SAFETY: `tag` is NUL-terminated, and the buffer's length is passed.
    let written = unsafe { GetLocaleInfoEx(tag, LOCALE_SSCRIPTS, Some(&mut scripts)) };
    // The count includes the terminating NUL, and is 0 on failure.
    let end = usize::try_from(written).unwrap_or(0).saturating_sub(1);
    String::from_utf16_lossy(&scripts[..end])
}

/// The ISO 15924 name of the one script `word` is written in. `None` for a
/// mixture, or a script this does not tell apart.
fn script_of(word: &str) -> Option<&'static str> {
    let mut scripts = word
        .chars()
        .filter(|ch| ch.is_alphabetic())
        .map(|ch| match ch {
            '\u{0000}'..='\u{024F}' | '\u{1E00}'..='\u{1EFF}' => Some("Latn"),
            '\u{0370}'..='\u{03FF}' | '\u{1F00}'..='\u{1FFF}' => Some("Grek"),
            '\u{0400}'..='\u{052F}' => Some("Cyrl"),
            '\u{0530}'..='\u{058F}' => Some("Armn"),
            '\u{0590}'..='\u{05FF}' => Some("Hebr"),
            '\u{0600}'..='\u{06FF}' => Some("Arab"),
            '\u{10A0}'..='\u{10FF}' => Some("Geor"),
            '\u{AC00}'..='\u{D7AF}' => Some("Hang"),
            _ => None,
        });
    let script = scripts.next()??;
    scripts.all(|other| other == Some(script)).then_some(script)
}

/// The UTF-16 range of the first error `checker` finds in `word`. A failing
/// checker accepts everything.
fn first_error(checker: &ISpellChecker, word: &HSTRING) -> Option<Range<usize>> {
    // SAFETY: `word` is NUL-terminated and outlives the call; `error` is a
    // valid out pointer.
    let (start, length) = unsafe {
        let mut error = None;
        if checker.Check(word).ok()?.Next(&mut error) != S_OK {
            return None;
        }
        let error = error?;
        (error.StartIndex().ok()?, error.Length().ok()?)
    };
    let start = usize::try_from(start).ok()?;
    Some(start..start.checked_add(usize::try_from(length).ok()?)?)
}

fn next_string(strings: &IEnumString) -> Option<String> {
    let mut next = [PWSTR::null()];
    // SAFETY: the enumerator fills the one slot with a string this function
    // owns, which `CoTaskMemFree` releases after it was copied.
    unsafe {
        if strings.Next(&mut next, None) != S_OK || next[0].is_null() {
            return None;
        }
        let text = next[0].to_string().ok();
        CoTaskMemFree(Some(next[0].as_ptr().cast()));
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_language_is_asked_only_about_its_own_script() {
        assert_eq!(script_of("naïve-don't"), Some("Latn"));
        assert_eq!(script_of("привет"), Some("Cyrl"));
        assert_eq!(script_of("p\u{0430}ypal"), None, "one letter is Cyrillic");
        assert_eq!(script_of("नमसत"), None);
        assert!(scripts_of(&HSTRING::from("en-US")).contains("Latn"));
        assert!(scripts_of(&HSTRING::from("ru-RU")).contains("Cyrl"));
        assert!(scripts_of(&HSTRING::from("ko-KR")).contains("Hang"));
    }

    #[test]
    fn the_system_dictionary_tells_words_from_typos() {
        let com = ComApartment::enter().unwrap();
        // English dictionaries are part of Windows, but an install without
        // the English language feature has none to ask.
        let Some(checker) = Checker::with_languages(com, &[HSTRING::from("en-US")]) else {
            return;
        };
        for word in ["hello", "don't", "don’t", "well-known"] {
            assert_eq!(checker.check(word), Verdict::Correct, "{word}");
        }
        let Verdict::Misspelled(suggestions) = checker.check("recieve") else {
            panic!("\"recieve\" is a typo");
        };
        assert_eq!(suggestions.first().map(String::as_str), Some("receive"));
        assert!(suggestions.len() <= MAX_SUGGESTIONS);
        // Only one part of these is wrong, and the rest stays as it was typed.
        for (before, typo, after, fixed) in [
            ("well-", "knwon", "", "known"),
            ("", "wierd", "-looking", "weird"),
            ("don’t-", "recieve", "-it", "receive"),
        ] {
            let word = format!("{before}{typo}{after}");
            let Verdict::Misspelled(suggestions) = checker.check(&word) else {
                panic!("{word} has a typo");
            };
            assert!(
                suggestions.contains(&format!("{before}{fixed}{after}")),
                "{word}: {suggestions:?}"
            );
            assert!(
                suggestions
                    .iter()
                    .all(|whole| whole.starts_with(before) && whole.ends_with(after)),
                "{word}: {suggestions:?}"
            );
        }
        // Words in other scripts are not English typos.
        for word in ["привет", "γειά", "안녕"] {
            assert_eq!(checker.check(word), Verdict::Correct, "{word}");
        }
    }
}
