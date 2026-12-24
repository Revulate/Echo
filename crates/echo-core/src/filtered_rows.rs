//! The rows of a channel one split shows through its own filters.
//!
//! A channel's bounded buffer drops its oldest rows as new ones arrive. A
//! split that shows only a few of them would soon be nearly empty, so it keeps
//! the rows it showed after the channel has dropped them, up to the same
//! number of rows. Rows that left the channel for another reason (a cleared
//! chat, a blocked sender) leave the split too.

use crate::message::ChatMessage;
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::VecDeque;
use std::sync::Arc;

/// A channel's row list, as its snapshot publishes it.
pub type Rows = Arc<Vec<Arc<ChatMessage>>>;

/// How far ahead of the expected row to look before indexing every row held.
/// A buffer rotation moves rows by as many as arrived, usually a few.
const NEARBY_ROWS: usize = 32;

/// Which rows a moderator removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovedRows {
    /// The message with this id.
    Message(Arc<str>),
    /// Every message of this login.
    Sender(Arc<str>),
    /// Every message in the chat.
    All,
}

impl RemovedRows {
    pub fn includes(&self, message: &ChatMessage) -> bool {
        match self {
            Self::Message(id) => message.id == *id,
            Self::Sender(login) => {
                !message.flags.is_system && message.sender.eq_ignore_ascii_case(login)
            }
            Self::All => !message.flags.is_system,
        }
    }

    /// Ids of the removed messages a reply may quote, going by the replies in
    /// the channel's list `rows`: the list may never have held the messages
    /// themselves, so none of its rows says that they were removed.
    pub fn quoted_ids(&self, rows: &[Arc<ChatMessage>]) -> Vec<Arc<str>> {
        let sender = match self {
            // Known without a reply, and one may still be on its way.
            Self::Message(id) => return vec![Arc::clone(id)],
            Self::Sender(login) => Some(login),
            Self::All => None,
        };
        rows.iter()
            .filter_map(|row| row.reply.as_ref())
            .filter(|reply| {
                sender.is_none_or(|login| reply.parent_user_login.eq_ignore_ascii_case(login))
            })
            .map(|reply| Arc::clone(&reply.parent_msg_id))
            .collect()
    }
}

/// The filtered projection of one channel's row list, kept from one list to
/// the next so only rows not seen before are tested.
///
/// Day dividers are not tested: one shows when the split has rows on both
/// sides of it.
pub struct FilteredRows {
    capacity: usize,
    source: Rows,
    /// For each row of `source`, the row the split shows for it, if any.
    shown: Vec<Option<Arc<ChatMessage>>>,
    /// The previous `shown`, kept for its allocation.
    spare: Vec<Option<Arc<ChatMessage>>>,
    /// Rows the split shows that `source` no longer holds, oldest first.
    kept: VecDeque<Arc<ChatMessage>>,
    /// Whether shown rows alternate their zebra stripe among themselves.
    striped: bool,
    output: Rows,
    /// `output` does not reflect the fields above yet.
    stale: bool,
}

impl FilteredRows {
    /// `capacity` is how many rows the channel's buffer holds when full.
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            source: Arc::default(),
            shown: Vec::new(),
            spare: Vec::new(),
            kept: VecDeque::new(),
            striped: false,
            output: Arc::default(),
            stale: false,
        }
    }

    /// The rows to show for the channel's list `source`. Returns the same list
    /// while it would hold the same rows, so a hidden arrival changes nothing
    /// downstream.
    pub fn sync(
        &mut self,
        source: &Rows,
        striped: bool,
        shows: &mut dyn FnMut(&ChatMessage) -> bool,
    ) -> Rows {
        if self.striped != striped {
            self.striped = striped;
            self.stale = true;
        }
        if !Arc::ptr_eq(&self.source, source) {
            self.take_source(source, shows);
        }
        if self.stale {
            self.publish();
        }
        Arc::clone(&self.output)
    }

    /// Test every row again: the filters, or what they read, changed.
    pub fn retest(&mut self, shows: &mut dyn FnMut(&ChatMessage) -> bool) {
        self.kept.retain(|row| is_divider(row) || shows(row));
        for (row, shown) in self.source.iter().zip(&mut self.shown) {
            *shown = (is_divider(row) || shows(row)).then(|| Arc::clone(row));
        }
        self.stale = true;
    }

    /// The rows the last [`Self::sync`] returned.
    pub fn rows(&self) -> &Rows {
        &self.output
    }

    /// Whether the split still shows rows the channel dropped.
    pub fn keeps_rows(&self) -> bool {
        !self.kept.is_empty()
    }

    /// Drop the rows only this split still holds that `keep` refuses.
    pub fn retain_kept(&mut self, keep: &mut dyn FnMut(&ChatMessage) -> bool) {
        let before = self.kept.len();
        self.kept.retain(|row| is_divider(row) || keep(row));
        self.stale |= self.kept.len() != before;
    }

    /// Mark the rows a moderator removed. Those the channel's buffer holds
    /// arrive marked with its next list; the others, which may still be in the
    /// list this split has, never do. `later` are the ids of rows that arrived
    /// after the removal, which it does not cover.
    pub fn mark_removed(&mut self, removed: &RemovedRows, later: &FxHashSet<Arc<str>>) -> bool {
        let mut changed = false;
        for row in self.kept.iter_mut().chain(self.shown.iter_mut().flatten()) {
            if !row.flags.is_deleted && removed.includes(row) && !later.contains(&row.id) {
                Arc::make_mut(row).flags.is_deleted = true;
                changed = true;
            }
        }
        self.stale |= changed;
        changed
    }

    fn take_source(&mut self, source: &Rows, shows: &mut dyn FnMut(&ChatMessage) -> bool) {
        let previous = std::mem::replace(&mut self.source, Arc::clone(source));
        let old = std::mem::take(&mut self.shown);
        let mut shown = std::mem::take(&mut self.spare);
        shown.reserve(source.len());

        let mut held = HeldRows::new(&previous);
        // Where the first row both lists hold is in each of them.
        let mut first_common = None;
        for (index, row) in source.iter().enumerate() {
            let next = held.next;
            let found = held.find(row);
            if let Some(at) = found {
                if first_common.is_none() {
                    first_common = Some((at, index));
                } else {
                    // Rows between two that stayed were removed.
                    self.stale |= old[next..at].iter().any(Option::is_some);
                }
            }
            let unchanged = found.filter(|&at| Arc::ptr_eq(&previous[at], row));
            shown.push(match unchanged {
                Some(at) => old[at].clone(),
                None => {
                    let shows = is_divider(row) || shows(row);
                    self.stale |= shows || found.is_some_and(|at| old[at].is_some());
                    shows.then(|| Arc::clone(row))
                }
            });
        }

        let (left, inserted) = first_common.unwrap_or((previous.len(), source.len()));
        if first_common.is_some() {
            self.stale |= old[held.next..].iter().any(Option::is_some);
        }
        if source.len() >= self.capacity {
            // A full buffer drops its oldest rows; the split keeps its own.
            self.forget_kept_again_in(&source[..inserted]);
            self.kept.extend(old[..left].iter().flatten().cloned());
        } else {
            self.stale |= old[..left].iter().any(Option::is_some);
            if first_common.is_none() && self.keeps_rows() {
                // Cleared or replaced: nothing of the old chat remains.
                self.kept.clear();
                self.stale = true;
            } else {
                self.forget_kept_again_in(&source[..inserted]);
            }
        }
        self.shown = shown;
        self.spare = old;
        self.spare.clear();

        self.trim_kept();
    }

    /// Bound the messages shown like the channel's buffer bounds its own.
    fn trim_kept(&mut self) {
        let messages = |row: &&Arc<ChatMessage>| !is_divider(row);
        let from_source = self.shown.iter().flatten().filter(messages).count();
        let room = self.capacity.saturating_sub(from_source);
        if self.kept.len() <= room {
            return;
        }
        let mut excess = self
            .kept
            .iter()
            .filter(messages)
            .count()
            .saturating_sub(room);
        while excess > 0
            && let Some(row) = self.kept.pop_front()
        {
            excess -= usize::from(!is_divider(&row));
            self.stale = true;
        }
    }

    /// The channel's list holds older rows again (history, a refresh): show
    /// those instead of the split's own copies.
    fn forget_kept_again_in(&mut self, rows: &[Arc<ChatMessage>]) {
        if self.kept.is_empty() || rows.is_empty() {
            return;
        }
        let ids: FxHashSet<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
        let before = self.kept.len();
        self.kept.retain(|row| !ids.contains(row.id.as_ref()));
        self.stale |= self.kept.len() != before;
    }

    fn publish(&mut self) {
        self.stale = false;
        let mut rows: Vec<Arc<ChatMessage>> = Vec::with_capacity(self.output.len() + 1);
        let mut divider = None;
        let mut stripe = None;
        let striped = self.striped;
        for row in self.kept.iter_mut().chain(self.shown.iter_mut().flatten()) {
            if is_divider(row) {
                divider = Some(Arc::clone(row));
                continue;
            }
            if let Some(divider) = divider.take().filter(|_| !rows.is_empty()) {
                rows.push(divider);
            }
            if striped {
                let wanted = stripe.map_or(row.flags.is_alternate_row, |last: bool| !last);
                if row.flags.is_alternate_row != wanted {
                    Arc::make_mut(row).flags.is_alternate_row = wanted;
                }
                stripe = Some(wanted);
            }
            rows.push(Arc::clone(row));
        }
        let same = rows.len() == self.output.len()
            && rows
                .iter()
                .zip(self.output.iter())
                .all(|(new, old)| Arc::ptr_eq(new, old));
        if !same {
            self.output = Arc::new(rows);
        }
    }
}

fn is_divider(row: &ChatMessage) -> bool {
    row.day_divider_date().is_some()
}

/// The previous list, walked in step with the next one.
struct HeldRows<'a> {
    rows: &'a [Arc<ChatMessage>],
    /// The row after the last one found.
    next: usize,
    index: Option<FxHashMap<&'a str, usize>>,
}

impl<'a> HeldRows<'a> {
    fn new(rows: &'a [Arc<ChatMessage>]) -> Self {
        Self {
            rows,
            next: 0,
            index: None,
        }
    }

    /// Where `row` was, by id, at or after the last row found.
    fn find(&mut self, row: &ChatMessage) -> Option<usize> {
        let ahead = self.rows.get(self.next..).filter(|rows| !rows.is_empty())?;
        let at = match ahead
            .iter()
            .take(NEARBY_ROWS)
            .position(|held| held.id == row.id)
        {
            Some(offset) => self.next + offset,
            None if ahead.len() <= NEARBY_ROWS => return None,
            None => {
                let rows = self.rows;
                let index = self.index.get_or_insert_with(|| {
                    rows.iter()
                        .enumerate()
                        .map(|(at, row)| (row.id.as_ref(), at))
                        .collect()
                });
                *index.get(row.id.as_ref()).filter(|&&at| at >= self.next)?
            }
        };
        self.next = at + 1;
        Some(at)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat_snapshot::ChatSnapshot;

    const DAY_MS: i64 = 86_400_000;
    const BASE_MS: i64 = 1_700_000_000_000;

    /// A row the split shows when its id starts with `+`.
    fn row(id: &str) -> ChatMessage {
        ChatMessage {
            id: id.into(),
            sender: "viewer".into(),
            timestamp: BASE_MS,
            ..Default::default()
        }
    }

    fn ids(rows: &[Arc<ChatMessage>]) -> Vec<&str> {
        rows.iter()
            .map(|row| {
                if is_divider(row) {
                    "--"
                } else {
                    row.id.as_ref()
                }
            })
            .collect()
    }

    /// A channel and one filtered split of it.
    struct Split {
        channel: ChatSnapshot,
        rows: FilteredRows,
        tested: usize,
    }

    impl Split {
        fn new(capacity: usize) -> Self {
            let mut channel = ChatSnapshot::new("alpha".to_string(), capacity);
            channel.set_message_capacity(capacity);
            Self {
                channel,
                rows: FilteredRows::new(capacity),
                tested: 0,
            }
        }

        fn receive(&mut self, ids: &[&str]) -> Rows {
            self.channel
                .append_messages_to_snapshot(ids.iter().map(|id| row(id)).collect());
            self.show()
        }

        fn show(&mut self) -> Rows {
            let tested = &mut self.tested;
            self.rows
                .sync(&self.channel.messages, false, &mut |message| {
                    *tested += 1;
                    message.id.starts_with('+')
                })
        }
    }

    #[test]
    fn a_hidden_arrival_keeps_the_shown_list() {
        let mut split = Split::new(100);
        let shown = split.receive(&["+a", "b", "+c"]);
        assert_eq!(ids(&shown), ["+a", "+c"]);
        assert_eq!(split.tested, 3);

        let after = split.receive(&["d"]);
        assert!(Arc::ptr_eq(&after, &shown), "nothing to redraw");
        assert_eq!(split.tested, 4, "only the new row is tested");

        assert_eq!(ids(&split.receive(&["+e", "f"])), ["+a", "+c", "+e"]);
        assert_eq!(split.tested, 6);
    }

    #[test]
    fn shown_rows_outlive_the_channel_buffer() {
        let mut split = Split::new(3);
        let shown = split.receive(&["+a", "b", "+c"]);
        let after = split.receive(&["d", "e", "f"]);
        assert_eq!(ids(&split.channel.messages), ["d", "e", "f"]);
        assert!(Arc::ptr_eq(&after, &shown));
        assert!(split.rows.keeps_rows());

        assert_eq!(ids(&split.receive(&["+g"])), ["+a", "+c", "+g"]);
        // The split is bounded like the channel is.
        assert_eq!(ids(&split.receive(&["+h", "+i"])), ["+g", "+h", "+i"]);
        assert_eq!(ids(&split.receive(&["j", "+k"])), ["+h", "+i", "+k"]);
    }

    #[test]
    fn a_long_rotation_in_one_step_keeps_the_shown_rows() {
        let mut split = Split::new(200);
        let first: Vec<String> = (0..200)
            .map(|n| format!("{}{n}", if n % 50 == 0 { "+" } else { "x" }))
            .collect();
        split.receive(&first.iter().map(String::as_str).collect::<Vec<_>>());
        let next: Vec<String> = (200..350).map(|n| format!("x{n}")).collect();
        let shown = split.receive(&next.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(ids(&shown), ["+0", "+50", "+100", "+150"]);
        assert_eq!(split.tested, 350);
    }

    #[test]
    fn clearing_the_chat_clears_the_kept_rows() {
        let mut split = Split::new(3);
        split.receive(&["+a", "b", "c"]);
        split.receive(&["d", "+e"]);
        assert!(split.rows.keeps_rows());
        split.channel.merge_history_into_snapshot(&[]);
        assert!(split.show().is_empty());
        assert_eq!(ids(&split.receive(&["+f"])), ["+f"]);
        assert!(!split.rows.keeps_rows());
    }

    #[test]
    fn removed_and_replaced_rows_follow_the_channel() {
        let mut split = Split::new(100);
        split.receive(&["+a", "+b", "c", "+d"]);
        let without_b = split
            .channel
            .messages
            .iter()
            .filter(|row| row.id.as_ref() != "+b")
            .map(|row| (**row).clone())
            .collect();
        split.channel.replace_snapshot_from_backend(without_b);
        assert_eq!(ids(&split.show()), ["+a", "+d"]);

        let mut rows: Vec<ChatMessage> = split
            .channel
            .messages
            .iter()
            .map(|row| (**row).clone())
            .collect();
        rows[0].flags.is_deleted = true;
        split.channel.replace_snapshot_from_backend(rows.clone());
        let shown = split.show();
        assert_eq!(ids(&shown), ["+a", "+d"]);
        assert!(shown[0].flags.is_deleted);

        // The newest and the oldest shown rows go, below the buffer's cap.
        rows.pop();
        rows.remove(0);
        split.channel.replace_snapshot_from_backend(rows);
        assert!(split.show().is_empty());
        assert!(!split.rows.keeps_rows());
    }

    #[test]
    fn older_history_is_filtered_in_place() {
        let mut split = Split::new(100);
        split.receive(&["+d", "e"]);
        let older: Vec<ChatMessage> = ["+a", "b", "+c"]
            .iter()
            .enumerate()
            .map(|(n, id)| ChatMessage {
                timestamp: BASE_MS - 10 + n as i64,
                ..row(id)
            })
            .collect();
        split.channel.merge_history_into_snapshot(&older);
        assert_eq!(ids(&split.show()), ["+a", "+c", "+d"]);
    }

    #[test]
    fn a_day_divider_needs_shown_rows_on_both_sides() {
        let mut split = Split::new(3);
        let next_day = |id: &str, days: i64| ChatMessage {
            timestamp: BASE_MS + days * DAY_MS,
            ..row(id)
        };
        let mut add = |rows: Vec<ChatMessage>| {
            split.channel.append_messages_to_snapshot(rows);
            let shown = split.show();
            ids(&shown)
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(add(vec![row("+a"), next_day("b", 1)]), ["+a"]);
        assert_eq!(add(vec![next_day("+c", 1)]), ["+a", "--", "+c"]);
        // Every row of the first day has left the channel, and its divider too.
        assert_eq!(
            add(vec![next_day("d", 1), next_day("+e", 1)]),
            ["+a", "--", "+c", "+e"]
        );
        // A day without shown rows leaves one divider, not two.
        assert_eq!(
            add(vec![next_day("f", 2), next_day("g", 3)]),
            ["+a", "--", "+c", "+e"]
        );
        // The oldest row goes, and a divider with nothing before it.
        assert_eq!(add(vec![next_day("+h", 3)]), ["+c", "+e", "--", "+h"]);
    }

    #[test]
    fn a_removal_names_the_messages_replies_quote() {
        let reply = |id: &str, parent: &str, author: &str| {
            Arc::new(ChatMessage {
                reply: Some(crate::message::ReplyInfo {
                    parent_msg_id: parent.into(),
                    parent_user_login: author.into(),
                    parent_display_name: author.into(),
                    parent_user_id: None,
                    parent_msg_body: Some("quoted".into()),
                    thread_root_id: None,
                }),
                ..row(id)
            })
        };
        let rows = [
            Arc::new(row("plain")),
            reply("a", "of-alice", "Alice"),
            reply("b", "of-bob", "bob"),
        ];
        let quoted = |removed: RemovedRows| {
            removed
                .quoted_ids(&rows)
                .iter()
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            quoted(RemovedRows::Message("unseen".into())),
            ["unseen"],
            "a reply to it may still arrive"
        );
        assert_eq!(quoted(RemovedRows::Sender("alice".into())), ["of-alice"]);
        assert_eq!(quoted(RemovedRows::All), ["of-alice", "of-bob"]);
    }

    #[test]
    fn moderation_and_blocks_reach_kept_rows() {
        let mut split = Split::new(2);
        split.receive(&["+a", "+b"]);
        split.receive(&["c"]);
        split.receive(&["d"]);
        assert_eq!(ids(&split.show()), ["+a", "+b"]);

        let marked = |split: &mut Split| {
            split
                .show()
                .iter()
                .map(|row| row.flags.is_deleted)
                .collect::<Vec<_>>()
        };
        let mark = |split: &mut Split, removed: RemovedRows| {
            split.rows.mark_removed(&removed, &FxHashSet::default())
        };
        assert!(mark(&mut split, RemovedRows::Message("+a".into())));
        assert_eq!(marked(&mut split), [true, false]);
        assert!(!mark(&mut split, RemovedRows::Sender("other".into())));
        assert!(mark(&mut split, RemovedRows::Sender("Viewer".into())));
        assert_eq!(marked(&mut split), [true, true]);

        split.rows.retain_kept(&mut |row| row.id.as_ref() != "+a");
        assert_eq!(ids(&split.show()), ["+b"]);

        // Still in the split's list when the notice comes, gone from the
        // channel's by the next one.
        split.receive(&["+e"]);
        assert!(mark(&mut split, RemovedRows::Message("+e".into())));
        let shown = split.receive(&["f", "g"]);
        assert_eq!(ids(&shown), ["+b", "+e"]);
        assert!(shown[1].flags.is_deleted);
    }

    #[test]
    fn rows_that_came_after_a_removal_are_not_marked() {
        let mut split = Split::new(4);
        split.receive(&["+a", "+b"]);
        let later = FxHashSet::from_iter(["+b".into()]);
        assert!(split.rows.mark_removed(&RemovedRows::All, &later));
        let marked: Vec<bool> = split
            .show()
            .iter()
            .map(|row| row.flags.is_deleted)
            .collect();
        assert_eq!(marked, [true, false]);
    }

    #[test]
    fn changed_filters_test_every_row_again() {
        let mut split = Split::new(3);
        split.receive(&["+a", "b", "+c"]);
        split.receive(&["d"]);
        split.rows.retest(&mut |row| row.id.as_ref() != "+a");
        let shown = split
            .rows
            .sync(&split.channel.messages, false, &mut |_| unreachable!());
        assert_eq!(ids(&shown), ["b", "+c", "d"]);
    }

    #[test]
    fn shown_rows_alternate_their_stripe() {
        let mut split = Split::new(100);
        let mut rows: Vec<ChatMessage> = ["+a", "b", "+c", "d", "+e"].map(row).into();
        for (n, row) in rows.iter_mut().enumerate() {
            row.flags.is_alternate_row = n % 2 == 1;
        }
        split.channel.append_messages_to_snapshot(rows);
        let source = Arc::clone(&split.channel.messages);
        let stripes = |shown: &Rows| {
            shown
                .iter()
                .map(|row| row.flags.is_alternate_row)
                .collect::<Vec<_>>()
        };
        let mut shows = |row: &ChatMessage| row.id.starts_with('+');
        assert_eq!(
            stripes(&split.rows.sync(&source, false, &mut shows)),
            [false, false, false]
        );
        let striped = split.rows.sync(&source, true, &mut shows);
        assert_eq!(stripes(&striped), [false, true, false]);
        assert!(!source[2].flags.is_alternate_row, "the channel's row stays");

        let mut next = row("+f");
        next.flags.is_alternate_row = false;
        split.channel.append_messages_to_snapshot(vec![next]);
        let after = split.rows.sync(&split.channel.messages, true, &mut shows);
        assert_eq!(stripes(&after), [false, true, false, true]);
        assert!(Arc::ptr_eq(&after[1], &striped[1]), "a settled row stays");
    }
}
