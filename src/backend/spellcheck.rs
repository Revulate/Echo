//! Spelling of draft words, answered by the operating system's checker.
//!
//! Checking is off the UI thread: [`check`] hands words to one worker thread,
//! which owns the system checker and leaves its verdicts in a bounded cache
//! that [`look_up`] reads. The thread starts with the first words and ends
//! after [`WORKER_IDLE`] without any, so a session with spell checking off
//! never has one. Words come from private drafts and are never logged.

use crate::backend::lock_utils::MutexExt;
use lru::LruCache;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::time::Duration;
use tokio::sync::oneshot;

#[cfg(target_os = "windows")]
#[path = "spellcheck/windows.rs"]
mod system;

/// Stands in where Echo has no system checker to ask. [`SUPPORTED`] keeps the
/// setting hidden and off there.
#[cfg(not(target_os = "windows"))]
mod system {
    pub(super) struct Checker;

    impl Checker {
        pub(super) fn open() -> Option<Self> {
            None
        }

        pub(super) fn check(&self, _word: &str) -> super::Verdict {
            super::Verdict::Correct
        }

        pub(super) fn learn(&self, _word: &str) {}
    }
}

/// Whether this platform has a checker Echo can use.
pub const SUPPORTED: bool = cfg!(target_os = "windows");

/// Verdicts kept, several times what the longest draft can hold.
const CACHE_CAPACITY: NonZeroUsize = NonZeroUsize::new(2048).unwrap();
/// The checker's dictionaries are released after this long without a request.
const WORKER_IDLE: Duration = Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Correct,
    /// With the replacements the checker suggests, best first.
    Misspelled(Arc<[String]>),
}

enum Request {
    Check {
        words: Vec<String>,
        done: oneshot::Sender<()>,
    },
    Learn(String),
}

static VERDICTS: LazyLock<Mutex<LruCache<String, Verdict>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(CACHE_CAPACITY)));
static REVISION: AtomicU64 = AtomicU64::new(0);
/// Requests to the running worker. Sent to and cleared only under the lock,
/// so none can reach a worker that has decided to stop.
static WORKER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);

/// Changes whenever a verdict does.
pub fn revision() -> u64 {
    REVISION.load(Ordering::Acquire)
}

/// The known verdict on each word; `None` for one to [`check`].
pub fn look_up<'a>(words: impl Iterator<Item = &'a str>) -> Vec<Option<Verdict>> {
    let mut verdicts = VERDICTS.lock_or_recover();
    words.map(|word| verdicts.get(word).cloned()).collect()
}

/// Have the worker judge `words`. Resolves once [`look_up`] knows them.
pub fn check(words: Vec<String>) -> oneshot::Receiver<()> {
    let (done, answered) = oneshot::channel();
    submit(Request::Check { words, done });
    answered
}

/// Add `word` to the user's system dictionary.
pub fn learn(word: &str) {
    forget_misspelling(&mut VERDICTS.lock_or_recover(), word);
    REVISION.fetch_add(1, Ordering::Release);
    submit(Request::Learn(word.to_string()));
}

/// Record `word` as correct, and drop the verdicts on its other
/// capitalizations, which the dictionary entry may cover too.
fn forget_misspelling(verdicts: &mut LruCache<String, Verdict>, word: &str) {
    let folded = word.to_lowercase();
    let variants: Vec<String> = verdicts
        .iter()
        .filter(|(known, verdict)| **verdict != Verdict::Correct && known.to_lowercase() == folded)
        .map(|(known, _)| known.clone())
        .collect();
    for variant in variants {
        verdicts.pop(&variant);
    }
    verdicts.put(word.to_string(), Verdict::Correct);
}

fn submit(request: Request) {
    let mut worker = WORKER.lock_or_recover();
    let request = match worker.as_ref() {
        Some(sender) => match sender.send(request) {
            Ok(()) => return,
            Err(mpsc::SendError(request)) => request,
        },
        None => request,
    };
    let (sender, requests) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("echo-spellcheck".to_string())
        .spawn(move || run_worker(&requests));
    match spawned {
        Ok(_) => {
            // The worker holds the receiver until it clears `WORKER`.
            let _ = sender.send(request);
            *worker = Some(sender);
        }
        Err(error) => {
            *worker = None;
            crate::log_app!(warn, %error, "Could not start the spell check thread");
        }
    }
}

fn run_worker(requests: &mpsc::Receiver<Request>) {
    let checker = system::Checker::open();
    if checker.is_none() {
        crate::log_app!(
            warn,
            "Spell checking is on, but the system has no dictionary for the user's languages"
        );
    }
    while let Some(request) = next_request(requests) {
        match request {
            Request::Check { words, done } => {
                for word in words {
                    // Without a dictionary nothing can be called wrong.
                    let verdict = checker
                        .as_ref()
                        .map_or(Verdict::Correct, |checker| checker.check(&word));
                    VERDICTS.lock_or_recover().put(word, verdict);
                }
                REVISION.fetch_add(1, Ordering::Release);
                // The composer may have asked again or closed since.
                let _ = done.send(());
            }
            Request::Learn(word) => {
                if let Some(checker) = &checker {
                    checker.learn(&word);
                }
            }
        }
    }
}

/// Wait for a request, or `None` when the worker should stop.
fn next_request(requests: &mpsc::Receiver<Request>) -> Option<Request> {
    if let Ok(request) = requests.recv_timeout(WORKER_IDLE) {
        return Some(request);
    }
    let mut worker = WORKER.lock_or_recover();
    // One may have been sent between the timeout and the lock.
    let request = requests.try_recv().ok();
    if request.is_none() {
        *worker = None;
    }
    request
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn misspelled(suggestions: &[&str]) -> Verdict {
        Verdict::Misspelled(suggestions.iter().map(ToString::to_string).collect())
    }

    #[test]
    fn a_learned_word_is_correct_and_its_other_capitalizations_are_asked_again() {
        let mut verdicts = LruCache::new(NonZeroUsize::new(8).unwrap());
        verdicts.put("echoo".to_string(), misspelled(&["echo"]));
        verdicts.put("Echoo".to_string(), misspelled(&["Echo"]));
        verdicts.put("helo".to_string(), misspelled(&["hello"]));
        verdicts.put("fine".to_string(), Verdict::Correct);

        forget_misspelling(&mut verdicts, "echoo");

        assert_eq!(verdicts.peek("echoo"), Some(&Verdict::Correct));
        assert_eq!(verdicts.peek("Echoo"), None);
        assert_eq!(verdicts.peek("helo"), Some(&misspelled(&["hello"])));
        assert_eq!(verdicts.peek("fine"), Some(&Verdict::Correct));
    }

    #[test]
    fn asked_words_are_known_once_the_answer_arrives() {
        let words = ["spellcheckasked", "spellcheckother"];
        assert_eq!(look_up(words.into_iter()), [None, None]);
        let before = revision();

        check(vec![words[0].to_string()]).blocking_recv().unwrap();

        let known = look_up(words.into_iter());
        assert!(known[0].is_some());
        assert_eq!(known[1], None);
        assert_ne!(revision(), before);
    }
}
