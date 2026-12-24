//! The reply threads the signed-in account follows or muted, for this session.
//! A followed thread's replies get the reply-thread highlight; a muted one's
//! do not, though a message that mentions the account still does.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadState {
    Followed,
    Muted,
}

/// Threads remembered per channel; the least recently active one goes first.
const MAX_THREADS_PER_CHANNEL: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// State by thread root id.
type ChannelThreads = LruCache<Arc<str>, ThreadState>;

/// Threads by channel login. A thread missing here is followed when the
/// account shows up in it (see [`thread_reply_is_followed`]).
static THREAD_STATES: LazyLock<Mutex<HashMap<String, ChannelThreads>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn channel_key(channel: &str) -> String {
    channel.trim().trim_start_matches('#').to_lowercase()
}

pub fn thread_state(channel: &str, root_id: &str) -> Option<ThreadState> {
    THREAD_STATES
        .lock()
        .get_mut(&channel_key(channel))?
        .get(root_id)
        .copied()
}

pub fn set_thread_state(channel: &str, root_id: &str, state: ThreadState) {
    THREAD_STATES
        .lock()
        .entry(channel_key(channel))
        .or_insert_with(|| LruCache::new(MAX_THREADS_PER_CHANNEL))
        .put(Arc::from(root_id), state);
}

/// Follow a thread the account posted in or was answered in, unless the user
/// already decided about it.
pub(super) fn follow_joined_thread(channel: &str, root_id: &str) {
    if thread_state(channel, root_id).is_none() {
        set_thread_state(channel, root_id, ThreadState::Followed);
    }
}

/// Whether a reply that does not mention the account belongs to a thread it
/// follows. `participated` looks for the account in the thread; it runs only
/// for a thread without a state, and what it finds is remembered, so the
/// thread stays followed after those rows are evicted.
pub(super) fn thread_reply_is_followed(
    channel: &str,
    root_id: &str,
    participated: impl FnOnce() -> bool,
) -> bool {
    if let Some(state) = thread_state(channel, root_id) {
        return state == ThreadState::Followed;
    }
    let followed = participated();
    if followed {
        set_thread_state(channel, root_id, ThreadState::Followed);
    }
    followed
}

pub(super) fn forget_channel_threads(channel: &str) {
    THREAD_STATES.lock().remove(&channel_key(channel));
}

/// Threads belong to the account that joined them.
pub(crate) fn forget_all_threads() {
    THREAD_STATES.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn relation(sender: &str, text: &str, reply_to: (&str, &str), root: &str) -> AccountRelation {
        let raw = format!(
            "@reply-parent-msg-id={};reply-parent-user-login={};\
             reply-thread-parent-msg-id={root} :x!x@x.tmi.twitch.tv PRIVMSG #c :hi",
            reply_to.0, reply_to.1
        );
        let message = twitch_irc::message::IRCMessage::parse(&raw).expect("valid IRC line");
        AccountRelation::read(
            "thread_follow_test",
            text,
            sender,
            reply_info_from_tags(&message.tags).as_ref(),
            &message.tags,
            "me",
        )
    }

    #[test]
    fn joined_threads_are_followed_until_muted() {
        let channel = "thread_follow_test";
        // Nothing is buffered, so only the remembered state can answer.
        assert!(!relation("carol", "hi", ("bob-1", "bob"), "root").participated_thread);

        let answered = relation("bob", "hi", ("root", "me"), "root");
        assert!(answered.mentions_user && !answered.participated_thread);
        assert!(relation("carol", "hi", ("bob-1", "bob"), "root").participated_thread);
        assert!(!relation("carol", "hi", ("x", "x"), "elsewhere").participated_thread);

        assert!(relation("me", "hi", ("eve-1", "eve"), "eve-1").own_sender);
        assert!(relation("eve", "hi", ("dan-1", "dan"), "eve-1").participated_thread);

        set_thread_state(channel, "root", ThreadState::Muted);
        assert!(!relation("carol", "hi", ("bob-1", "bob"), "root").participated_thread);
        // Neither another answer nor posting again undoes the choice, and a
        // mention still is one.
        assert!(relation("bob", "hi", ("mine", "me"), "root").mentions_user);
        assert!(relation("me", "hi", ("bob-1", "bob"), "root").own_sender);
        assert!(relation("carol", "hello me", ("bob-1", "bob"), "root").mentions_user);
        assert!(!relation("carol", "hi", ("bob-1", "bob"), "root").participated_thread);

        forget_channel_threads("#Thread_Follow_Test");
        assert_eq!(thread_state(channel, "root"), None);
    }

    #[test]
    fn a_channel_remembers_a_bounded_number_of_threads() {
        let channel = "thread_follow_bound";
        for index in 0..=MAX_THREADS_PER_CHANNEL.get() {
            follow_joined_thread(channel, &index.to_string());
        }
        assert_eq!(thread_state(channel, "0"), None);
        assert_eq!(thread_state(channel, "1"), Some(ThreadState::Followed));
        forget_channel_threads(channel);
    }
}
