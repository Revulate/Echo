//! Confirming `/me` messages, which Twitch only accepts over IRC.
//!
//! Twitch does not echo a connection's own message back. It answers with a
//! USERSTATE whose `id` tag names the sent message, or with a NOTICE when it
//! refused it, so the sender waits for whichever comes first.

use super::*;
use std::time::Duration;
use tokio::sync::oneshot;

/// How long Twitch gets to answer an action message.
pub(super) const ACTION_RECEIPT_TIMEOUT: Duration = Duration::from_secs(10);

/// The answer to one action message: its Twitch id, or why it was refused.
type ActionAnswer = Result<String, String>;

struct WaitingAction {
    token: u64,
    answer: oneshot::Sender<ActionAnswer>,
}

/// The action message awaiting its answer in each lowercase channel. Sends are
/// serialized per account and channel and one account is connected at a time,
/// so a channel has at most one.
static WAITING_ACTIONS: LazyLock<Mutex<HashMap<String, WaitingAction>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_ACTION_TOKEN: AtomicU64 = AtomicU64::new(0);

/// The wait for one action message. Dropping it ends the wait.
pub(super) struct ActionReceipt {
    channel: String,
    token: u64,
    answer: oneshot::Receiver<ActionAnswer>,
}

/// Expect an answer in `channel_key`. Call before sending: the answer can be
/// handled before the send call returns.
pub(super) fn expect_action_receipt(channel_key: &str) -> ActionReceipt {
    let token = NEXT_ACTION_TOKEN.fetch_add(1, Ordering::Relaxed);
    let (sender, receiver) = oneshot::channel();
    WAITING_ACTIONS.lock().insert(
        channel_key.to_string(),
        WaitingAction {
            token,
            answer: sender,
        },
    );
    ActionReceipt {
        channel: channel_key.to_string(),
        token,
        answer: receiver,
    }
}

impl ActionReceipt {
    /// The sent message's id. Fails with the refusal, or as delivery-unknown
    /// when `timeout` passes or the IRC session ends without an answer.
    pub(super) async fn wait(mut self, timeout: Duration) -> Result<String, SendError> {
        match tokio::time::timeout(timeout, &mut self.answer).await {
            Ok(Ok(Ok(message_id))) => Ok(message_id),
            Ok(Ok(Err(refusal))) => Err(refusal.into()),
            Ok(Err(_)) => Err(SendError::delivery_unknown(
                "The chat connection was reset before Twitch confirmed the message.",
            )),
            Err(_) => Err(SendError::delivery_unknown(
                "Twitch did not confirm the message.",
            )),
        }
    }
}

impl Drop for ActionReceipt {
    fn drop(&mut self) {
        let mut waiting = WAITING_ACTIONS.lock();
        if waiting
            .get(&self.channel)
            .is_some_and(|action| action.token == self.token)
        {
            waiting.remove(&self.channel);
        }
    }
}

fn answer_action(channel: &str, answer: ActionAnswer) -> bool {
    let waiting = WAITING_ACTIONS.lock().remove(&channel.to_lowercase());
    waiting.is_some_and(|action| action.answer.send(answer).is_ok())
}

/// Twitch accepted the action waiting in `channel` as `message_id`. A
/// USERSTATE without an id only reports the joined channel's state.
pub(super) fn confirm_action(channel: &str, message_id: Option<&str>) {
    if let Some(message_id) = message_id.map(str::trim).filter(|id| !id.is_empty()) {
        answer_action(channel, Ok(message_id.to_string()));
    }
}

/// Fail the action waiting in `channel` when NOTICE `code` refuses a message.
/// Returns whether one was waiting; its sender then reports `text`.
pub(super) fn refuse_action(channel: &str, code: &str, text: &str) -> bool {
    code.starts_with("msg_")
        && answer_action(
            channel,
            Err(crate::backend::ui_actions::composer_send::rejection_reason(
                code, text,
            )),
        )
}

/// End every wait at an IRC session boundary.
pub(super) fn clear_waiting_actions() {
    WAITING_ACTIONS.lock().clear();
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    const LONG: Duration = Duration::from_secs(30);

    fn userstate(channel: &str, id_tag: &str) {
        let line = twitch_irc::message::IRCMessage::parse(&format!(
            "@badge-info=;badges=;color=#112233;display-name=Me;emote-sets=0;{id_tag}mod=0;subscriber=0;user-type= :tmi.twitch.tv USERSTATE #{channel}"
        ))
        .expect("valid IRC line");
        let msg = twitch_irc::message::UserStateMessage::try_from(line).expect("valid USERSTATE");
        process_userstate_message(msg, "me");
    }

    #[test]
    fn a_userstate_id_confirms_the_waiting_action() {
        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let channel = "action_receipt_ok";
        userstate(channel, "id=early;");
        let receipt = expect_action_receipt(channel);
        userstate(channel, "");
        userstate(channel, "id=first;");
        userstate(channel, "id=second;");
        assert_eq!(runtime.block_on(receipt.wait(LONG)).as_deref(), Ok("first"));

        let receipt = expect_action_receipt(channel);
        userstate(channel, "id=third;");
        assert_eq!(runtime.block_on(receipt.wait(LONG)).as_deref(), Ok("third"));
    }

    #[tokio::test]
    async fn a_refusal_notice_fails_only_the_action_it_answers() {
        let channel = "action_receipt_refused";
        assert!(!refuse_action(channel, "msg_banned", "nothing waits"));

        let refused = expect_action_receipt(channel);
        assert!(!refuse_action(channel, "slow_on", "not about a message"));
        assert!(refuse_action(channel, "msg_duplicate", "Too similar."));
        assert_eq!(refused.wait(LONG).await, Err("Too similar.".into()));

        let sent = expect_action_receipt(channel);
        confirm_action("Action_Receipt_Refused", Some("next"));
        assert_eq!(sent.wait(LONG).await.as_deref(), Ok("next"));
    }

    #[tokio::test]
    async fn an_unanswered_action_is_not_confirmed_and_stops_waiting() {
        let channel = "action_receipt_silent";
        let receipt = expect_action_receipt(channel);
        let error = receipt.wait(Duration::from_millis(5)).await.unwrap_err();
        assert!(error.delivery_unknown);
        assert!(!WAITING_ACTIONS.lock().contains_key(channel));

        let replaced = expect_action_receipt(channel);
        let current = expect_action_receipt(channel);
        assert!(replaced.wait(LONG).await.unwrap_err().delivery_unknown);
        confirm_action(channel, Some("current"));
        assert_eq!(current.wait(LONG).await.as_deref(), Ok("current"));
    }
}
