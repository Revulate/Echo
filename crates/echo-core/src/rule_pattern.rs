//! The compiled pattern behind highlight rules, filters, nicknames, Replace
//! rules and excluded users.
//!
//! A pattern runs on the linear-time `regex` engine whenever that engine
//! accepts it. Only a pattern with look-around or a backreference, which the
//! linear engine cannot express, runs on a backtracking engine. That one is
//! handed text any chatter can write, so every search stops after
//! [`MAX_BACKTRACKS`] steps and then counts as no match.

use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Backtracking steps one search may take. A pattern that visits each
/// character of a 500-character message a few times stays far below it.
const MAX_BACKTRACKS: usize = 50_000;
/// How long the searches for all matches in one text may take together, since
/// [`MAX_BACKTRACKS`] bounds each of them alone.
const MATCHES_TIME_LIMIT: Duration = Duration::from_millis(100);
/// Size a backtracking pattern may compile to; recursive group calls are
/// expanded while compiling, so the pattern's own length does not bound it.
const MAX_BACKTRACKING_PROGRAM: usize = 50_000;

/// A compiled rule pattern. Cloning shares the compiled program and its
/// matching caches.
#[derive(Clone, Debug)]
pub struct RulePattern(Arc<Engine>);

#[derive(Debug)]
enum Engine {
    Linear(Regex),
    Backtracking(BacktrackingPattern),
}

#[derive(Debug)]
struct BacktrackingPattern {
    regex: fancy_regex::Regex,
    limit_reported: AtomicBool,
}

/// Why a pattern does not compile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RulePatternError {
    TooLarge,
    /// The reason on one line, without the pattern.
    Invalid(String),
}

impl fmt::Display for RulePatternError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the pattern is too large"),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for RulePatternError {}

impl RulePattern {
    pub fn new(pattern: &str, case_sensitive: bool) -> Result<Self, RulePatternError> {
        let engine = match RegexBuilder::new(pattern)
            .case_insensitive(!case_sensitive)
            .build()
        {
            Ok(regex) => Engine::Linear(regex),
            Err(regex::Error::Syntax(message)) => {
                if !needs_backtracking(pattern, &message) {
                    return Err(RulePatternError::Invalid(last_reason(&message)));
                }
                Engine::Backtracking(BacktrackingPattern::new(pattern, case_sensitive)?)
            }
            Err(regex::Error::CompiledTooBig(_)) => return Err(RulePatternError::TooLarge),
            Err(error) => return Err(RulePatternError::Invalid(last_reason(&error.to_string()))),
        };
        Ok(Self(Arc::new(engine)))
    }

    pub fn as_str(&self) -> &str {
        match &*self.0 {
            Engine::Linear(regex) => regex.as_str(),
            Engine::Backtracking(pattern) => pattern.regex.as_str(),
        }
    }

    pub fn is_match(&self, text: &str) -> bool {
        match &*self.0 {
            Engine::Linear(regex) => regex.is_match(text),
            Engine::Backtracking(pattern) => pattern
                .finished(pattern.regex.is_match(text))
                .unwrap_or(false),
        }
    }

    /// The first match.
    pub fn find<'t>(&self, text: &'t str) -> Option<&'t str> {
        match &*self.0 {
            Engine::Linear(regex) => regex.find(text).map(|found| found.as_str()),
            Engine::Backtracking(pattern) => pattern
                .finished(pattern.regex.find(text))?
                .map(|found| found.as_str()),
        }
    }

    /// Capture group `group` of the first match, empty when that group took
    /// no part in it. `None` without a match.
    pub fn capture<'t>(&self, text: &'t str, group: usize) -> Option<&'t str> {
        match &*self.0 {
            Engine::Linear(regex) => regex
                .captures(text)
                .map(|captures| captures.get(group).map_or("", |found| found.as_str())),
            Engine::Backtracking(pattern) => pattern
                .finished(pattern.regex.captures(text))?
                .map(|captures| captures.get(group).map_or("", |found| found.as_str())),
        }
    }

    /// Byte ranges of the matches, which do not overlap. Ends early when a
    /// search is given up.
    pub fn match_ranges<'p>(&'p self, text: &'p str) -> impl Iterator<Item = Range<usize>> + 'p {
        let (linear, backtracking) = match &*self.0 {
            Engine::Linear(regex) => (Some(regex.find_iter(text)), None),
            Engine::Backtracking(pattern) => {
                let started = Instant::now();
                let found = pattern
                    .regex
                    .find_iter(text)
                    .take_while(move |_| started.elapsed() < MATCHES_TIME_LIMIT)
                    .map_while(|found| pattern.finished(found));
                (None, Some(found))
            }
        };
        linear
            .into_iter()
            .flatten()
            .map(|found| found.range())
            .chain(
                backtracking
                    .into_iter()
                    .flatten()
                    .map(|found| found.range()),
            )
    }

    /// Replace every match; `$1` and `${1}` in `replacement` insert capture
    /// groups. The text stays as it is when a search is given up.
    pub fn replace_all<'t>(&self, text: &'t str, replacement: &str) -> Cow<'t, str> {
        match &*self.0 {
            Engine::Linear(regex) => regex.replace_all(text, replacement),
            Engine::Backtracking(pattern) => pattern
                .finished(pattern.regex.try_replacen(text, 0, replacement))
                .unwrap_or(Cow::Borrowed(text)),
        }
    }
}

impl BacktrackingPattern {
    fn new(pattern: &str, case_sensitive: bool) -> Result<Self, RulePatternError> {
        let regex = fancy_regex::RegexBuilder::new(pattern)
            .case_insensitive(!case_sensitive)
            .backtrack_limit(MAX_BACKTRACKS)
            .max_prog_size(MAX_BACKTRACKING_PROGRAM)
            .build()
            .map_err(|error| RulePatternError::Invalid(last_reason(&error.to_string())))?;
        Ok(Self {
            regex,
            limit_reported: AtomicBool::new(false),
        })
    }

    /// The result of a search that ran to its end; `None` for one that was
    /// given up, which is logged once per pattern.
    fn finished<T>(&self, result: fancy_regex::Result<T>) -> Option<T> {
        result
            .inspect_err(|_| {
                if !self.limit_reported.swap(true, Ordering::Relaxed) {
                    crate::log_irc!(
                        warn,
                        "A rule pattern with look-around or a backreference took too many steps \
                         on a message and was counted as no match"
                    );
                }
            })
            .ok()
    }
}

/// Whether the linear engine turned `pattern` down for look-around or a
/// backreference. Its `error` names only the first thing it could not read,
/// and calls a named backreference an unknown escape or flag.
fn needs_backtracking(pattern: &str, error: &str) -> bool {
    error.contains("look-around")
        || error.contains("backreference")
        || pattern.contains(r"\k")
        || pattern.contains("(?P=")
}

/// The reason at the end of a compile error, without the echoed pattern and
/// caret lines above it.
fn last_reason(message: &str) -> String {
    let line = message
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("invalid pattern");
    line.strip_prefix("error:")
        .unwrap_or(line)
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(pattern: &str) -> RulePattern {
        RulePattern::new(pattern, false).unwrap()
    }

    fn backtracks(pattern: &RulePattern) -> bool {
        matches!(&*pattern.0, Engine::Backtracking(_))
    }

    #[test]
    fn only_look_around_and_backreferences_backtrack() {
        for linear in [
            "pog",
            r"\bname\b",
            r"(?i:a|b)+",
            r"^(\w+)_tv$",
            r"\p{L}{3,}",
        ] {
            assert!(!backtracks(&pattern(linear)), "{linear}");
        }
        for (backtracking, matching, other) in [
            (r"(?<!\w)name(?!\w)", "hey NAME!", "renamed"),
            (r"(.)\1{5,}", "noooooooo", "nooo"),
            (r"(?<c>.)\k<c>{5,}", "noooooooo", "nooo"),
            (r"(?P<c>.)(?P=c){5,}", "noooooooo", "nooo"),
            (r"(?<c>o)\k<c>(?!x)", "noo", "noox"),
            (r"^(?!.*https).*link", "a link", "a link https"),
            (r"(?<=@)echo", "@Echo hi", "echo"),
        ] {
            let compiled = pattern(backtracking);
            assert!(backtracks(&compiled), "{backtracking}");
            assert_eq!(compiled.as_str(), backtracking);
            assert!(compiled.is_match(matching), "{backtracking}");
            assert!(!compiled.is_match(other), "{backtracking}");
        }
        let exact = RulePattern::new(r"(?<!\w)name(?!\w)", true).unwrap();
        assert!(exact.is_match("name") && !exact.is_match("Name"));
    }

    #[test]
    fn both_engines_give_the_same_results() {
        for (linear, backtracking) in [
            (r"(b)(\d)?", r"(b)(\d)?(?!x)"),
            (r"(\w)(\d)", r"(\w)(\d)(?=)"),
        ] {
            let (linear, backtracking) = (pattern(linear), pattern(backtracking));
            assert!(!backtracks(&linear) && backtracks(&backtracking));
            for text in ["ab1 b2 b", "héb7é", "", "none"] {
                assert_eq!(linear.is_match(text), backtracking.is_match(text));
                assert_eq!(linear.find(text), backtracking.find(text));
                assert_eq!(
                    linear.match_ranges(text).collect::<Vec<_>>(),
                    backtracking.match_ranges(text).collect::<Vec<_>>()
                );
                for group in 0..4 {
                    assert_eq!(
                        linear.capture(text, group),
                        backtracking.capture(text, group)
                    );
                }
                for replacement in ["<$1>", "${2}x", "$$", "$9"] {
                    assert_eq!(
                        linear.replace_all(text, replacement),
                        backtracking.replace_all(text, replacement)
                    );
                }
            }
        }
    }

    #[test]
    fn a_catastrophic_pattern_is_given_up_as_no_match() {
        let compiled = pattern(r"^(?=(\w+\s?)+$)(\w+\s?)*\1!$");
        let text = "a".repeat(500);
        let started = Instant::now();
        assert!(!compiled.is_match(&text));
        assert_eq!(compiled.find(&text), None);
        assert_eq!(compiled.capture(&text, 0), None);
        assert_eq!(compiled.match_ranges(&text).count(), 0);
        assert_eq!(compiled.replace_all(&text, "x"), text);
        let Engine::Backtracking(backtracking) = &*compiled.0 else {
            panic!("expected the backtracking engine");
        };
        assert!(backtracking.limit_reported.load(Ordering::Relaxed));
        // Far above the bound, so a loaded machine does not fail the test.
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_bad_pattern_says_why_on_one_line() {
        for (bad, reason) in [
            ("(", "unclosed group"),
            (r"(?<!x)(", "Opening parenthesis"),
            (r"(?>a)", "unrecognized flag"),
            (r"a\k<missing>", "Invalid back reference"),
        ] {
            let error = RulePattern::new(bad, false).unwrap_err().to_string();
            assert!(error.contains(reason), "{bad}: {error}");
            assert_eq!(error.lines().count(), 1);
        }
        assert_eq!(
            RulePattern::new(r"\p{L}{9999}{99}", false).unwrap_err(),
            RulePatternError::TooLarge
        );
    }
}
