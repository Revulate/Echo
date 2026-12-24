//! Per-split presentation of moderator-removed rows.
//!
//! The backend keeps every removed row intact and only marks it deleted. Each
//! split projects the shared snapshot through its own [`DeletedMessageMode`]
//! (the global setting unless the split overrides it), so one channel can fade
//! its removed rows in one split and hide them in another without either
//! touching the other's layouts: a presentation change swaps in a derived row
//! whose content fingerprint differs, and the shared layout cache keeps the
//! two shapes apart.
//!
//! Rows the user opened past the message height limit go through the same
//! projection, so they too open in one split only.

use super::*;

use crate::backend::deleted_message_display::DELETED_MESSAGE_PLACEHOLDER;
use crate::backend::settings::DeletedMessageMode;
use crate::backend::slots::{MessageSlot, compute_structure_hash};
use echo_core::message::DeletedPresentation;
use rustc_hash::FxHashSet;
use std::collections::VecDeque;

/// Removed messages no channel row reports that are remembered at once.
const REMEMBERED_REMOVALS: usize = 512;

pub(super) struct DeletedDisplayState {
    mode_override: Option<DeletedMessageMode>,
    /// Leave out what must not appear on a stream: everything that quotes a
    /// deleted message (the notice about it and the parent text above a reply
    /// to it), whatever Twitch tells only moderators, and private rows.
    for_stream: bool,
    /// Deleted messages the shown rows reply to. Kept from one snapshot to the
    /// next, because the deleted row leaves the buffer before its replies do.
    removed_parents: FxHashSet<Arc<str>>,
    /// Messages a moderator removed lately, for replies that arrive or are
    /// revealed later. Unlike the rows, this also knows of messages the
    /// channel never held.
    reported_removals: VecDeque<Arc<str>>,
    /// The channel's whole list while a filter leaves rows out of `source`,
    /// so a hidden row still says that it was deleted.
    channel_rows: Option<Arc<Vec<Arc<ChatMessage>>>>,
    /// Collapsed rows the user expanded; they keep the original text.
    revealed: FxHashSet<Arc<str>>,
    /// Rows the user opened past the message height limit.
    height_expanded: FxHashSet<Arc<str>>,
    /// Bumped when either set above changes.
    reveal_epoch: u64,
    /// The shared snapshot as the split received it.
    source: Arc<Vec<Arc<ChatMessage>>>,
    applied: Option<AppliedProjection>,
    derived: FxHashMap<Arc<str>, DerivedRow>,
}

struct AppliedProjection {
    mode: DeletedMessageMode,
    reveal_epoch: u64,
    source: Arc<Vec<Arc<ChatMessage>>>,
    output: Arc<Vec<Arc<ChatMessage>>>,
}

/// A row as one split paints it when that differs from the stored one, kept so
/// an unchanged row keeps its pointer identity from frame to frame.
struct DerivedRow {
    original: Arc<ChatMessage>,
    display: RowDisplay,
    message: Arc<ChatMessage>,
}

/// How a painted row differs from the stored one.
#[derive(Clone, Copy, PartialEq)]
struct RowDisplay {
    removal: RemovalDisplay,
    height_expanded: bool,
    /// A reply without the text of its deleted parent.
    without_parent_text: bool,
    /// Without the mark of a chatter the moderators watch.
    without_watch_mark: bool,
}

impl RowDisplay {
    fn is_as_stored(self) -> bool {
        self.removal == RemovalDisplay::AsStored
            && !self.height_expanded
            && !self.without_parent_text
            && !self.without_watch_mark
    }
}

/// What a split makes of a row's removal.
#[derive(Clone, Copy, PartialEq)]
enum RemovalDisplay {
    /// The stored row already says it all.
    AsStored,
    Hidden,
    /// As if it were never removed.
    Ignored,
    Marked(DeletedPresentation),
}

impl DeletedDisplayState {
    pub(super) fn initial() -> Self {
        Self {
            mode_override: None,
            for_stream: false,
            removed_parents: FxHashSet::default(),
            reported_removals: VecDeque::new(),
            channel_rows: None,
            revealed: FxHashSet::default(),
            height_expanded: FxHashSet::default(),
            reveal_epoch: 0,
            source: Arc::new(Vec::new()),
            applied: None,
            derived: FxHashMap::default(),
        }
    }

    fn project(&mut self, mode: DeletedMessageMode) -> Arc<Vec<Arc<ChatMessage>>> {
        if let Some(applied) = &self.applied
            && applied.mode == mode
            && applied.reveal_epoch == self.reveal_epoch
            && Arc::ptr_eq(&applied.source, &self.source)
        {
            return Arc::clone(&applied.output);
        }

        self.collect_removed_parents();
        let presents_differently = |msg: &Arc<ChatMessage>| {
            (mode != DeletedMessageMode::Dim && msg.flags.is_deleted)
                || self.leaves_out(msg)
                || self.replies_to_removed(msg)
                || self.hides_watch_mark(msg)
        };
        let shows_rows_as_stored =
            self.height_expanded.is_empty() && !self.source.iter().any(presents_differently);
        let output = if shows_rows_as_stored {
            self.derived.clear();
            Arc::clone(&self.source)
        } else {
            self.project_rows(mode)
        };
        self.applied = Some(AppliedProjection {
            mode,
            reveal_epoch: self.reveal_epoch,
            source: Arc::clone(&self.source),
            output: Arc::clone(&output),
        });
        output
    }

    fn leaves_out(&self, msg: &ChatMessage) -> bool {
        self.for_stream
            && (msg.flags.is_private
                || msg.flags.is_moderators_only
                || msg.reported_deletion_id().is_some())
    }

    fn hides_watch_mark(&self, msg: &ChatMessage) -> bool {
        self.for_stream && is_marked_as_watched(msg)
    }

    fn replies_to_removed(&self, msg: &ChatMessage) -> bool {
        !self.removed_parents.is_empty()
            && msg
                .reply
                .as_ref()
                .is_some_and(|reply| self.removed_parents.contains(&reply.parent_msg_id))
    }

    fn collect_removed_parents(&mut self) {
        if !self.for_stream {
            return;
        }
        let channel_rows = self.channel_rows.iter().flat_map(|rows| rows.iter());
        let removed: FxHashSet<&str> = self
            .source
            .iter()
            .chain(channel_rows)
            .filter_map(|msg| {
                if msg.flags.is_deleted {
                    Some(msg.id.as_ref())
                } else {
                    msg.reported_deletion_id()
                }
            })
            .chain(self.reported_removals.iter().map(|id| id.as_ref()))
            .collect();
        if removed.is_empty() && self.removed_parents.is_empty() {
            return;
        }
        let known = std::mem::take(&mut self.removed_parents);
        self.removed_parents = self
            .source
            .iter()
            .filter_map(|msg| msg.reply.as_ref())
            .map(|reply| &reply.parent_msg_id)
            .filter(|parent| removed.contains(parent.as_ref()) || known.contains(*parent))
            .cloned()
            .collect();
    }

    fn remember_removals(&mut self, ids: Vec<Arc<str>>) {
        self.reported_removals.extend(ids);
        let excess = self
            .reported_removals
            .len()
            .saturating_sub(REMEMBERED_REMOVALS);
        self.reported_removals.drain(..excess);
    }

    /// Look for removed parents of the current rows again. Returns whether
    /// there are new ones, which the next projection then leaves out.
    fn recheck_removed_parents(&mut self) -> bool {
        // For the same rows the set only grows.
        let before = self.removed_parents.len();
        self.collect_removed_parents();
        let changed = self.removed_parents.len() != before;
        if changed {
            self.applied = None;
        }
        changed
    }

    fn removal_display(&self, mode: DeletedMessageMode, msg: &ChatMessage) -> RemovalDisplay {
        if self.leaves_out(msg) {
            return RemovalDisplay::Hidden;
        }
        if !msg.flags.is_deleted {
            return RemovalDisplay::AsStored;
        }
        match mode {
            DeletedMessageMode::Dim => RemovalDisplay::AsStored,
            DeletedMessageMode::Hide => RemovalDisplay::Hidden,
            DeletedMessageMode::Strikethrough => {
                RemovalDisplay::Marked(DeletedPresentation::Struck)
            }
            DeletedMessageMode::Disable => RemovalDisplay::Ignored,
            DeletedMessageMode::Replace if self.revealed.contains(&msg.id) => {
                RemovalDisplay::AsStored
            }
            DeletedMessageMode::Replace => RemovalDisplay::Marked(DeletedPresentation::Collapsed),
        }
    }

    fn project_rows(&mut self, mode: DeletedMessageMode) -> Arc<Vec<Arc<ChatMessage>>> {
        let mut previous = std::mem::take(&mut self.derived);
        let mut still_expanded = FxHashSet::default();
        let mut output = Vec::with_capacity(self.source.len());
        for msg in self.source.iter() {
            let height_expanded = self.height_expanded.contains(&msg.id);
            if height_expanded {
                still_expanded.insert(Arc::clone(&msg.id));
            }
            let display = RowDisplay {
                removal: self.removal_display(mode, msg),
                height_expanded,
                without_parent_text: self.replies_to_removed(msg),
                without_watch_mark: self.hides_watch_mark(msg),
            };
            if display.removal == RemovalDisplay::Hidden {
                continue;
            }
            if display.is_as_stored() {
                output.push(Arc::clone(msg));
                continue;
            }
            let row = match previous.remove(&msg.id) {
                Some(row) if Arc::ptr_eq(&row.original, msg) && row.display == display => row,
                _ => DerivedRow {
                    original: Arc::clone(msg),
                    display,
                    message: Arc::new(derive_row(msg, display)),
                },
            };
            output.push(Arc::clone(&row.message));
            self.derived.insert(Arc::clone(&msg.id), row);
        }
        // Rows that left the buffer take their expanded state with them.
        self.height_expanded = still_expanded;
        Arc::new(output)
    }
}

fn is_marked_as_watched(msg: &ChatMessage) -> bool {
    msg.flags.is_suspicious_user || msg.flags.is_monitored || msg.flags.is_restricted
}

/// The row a split paints for `msg` under `display`.
fn derive_row(msg: &ChatMessage, display: RowDisplay) -> ChatMessage {
    let mut row = msg.clone();
    row.flags.height_expanded = display.height_expanded;
    if display.without_parent_text
        && let Some(reply) = &mut row.reply
    {
        reply.parent_msg_body = None;
    }
    if display.without_watch_mark {
        row.flags.is_suspicious_user = false;
        row.flags.is_monitored = false;
        row.flags.is_restricted = false;
    }
    match display.removal {
        RemovalDisplay::AsStored | RemovalDisplay::Hidden => {}
        RemovalDisplay::Ignored => row.flags.is_deleted = false,
        RemovalDisplay::Marked(DeletedPresentation::Collapsed) => {
            let slots = vec![MessageSlot::text(DELETED_MESSAGE_PLACEHOLDER)];
            row.structure_hash = compute_structure_hash(&slots);
            row.slots = slots.into();
            row.content = Arc::from(DELETED_MESSAGE_PLACEHOLDER);
            row.twitch_emotes_tag = None;
            row.twitch_gifs_tag = None;
            row.reply_emote_offset = 0;
            row.flags.deleted_presentation = DeletedPresentation::Collapsed;
        }
        RemovalDisplay::Marked(presentation) => row.flags.deleted_presentation = presentation,
    }
    row
}

impl CanvasMessageList {
    /// The shared snapshot this split last received, before its deleted-row
    /// presentation was applied.
    #[inline]
    pub fn source_messages(&self) -> &Arc<Vec<Arc<ChatMessage>>> {
        &self.deleted_display.source
    }

    /// This split's own deleted-row mode, if it overrides the global setting.
    #[inline]
    pub fn deleted_mode_override(&self) -> Option<DeletedMessageMode> {
        self.deleted_display.mode_override
    }

    /// Override (or with `None`, follow) the global deleted-row mode for this
    /// split. Returns whether the effective presentation changed.
    pub fn set_deleted_mode_override(&mut self, mode: Option<DeletedMessageMode>) -> bool {
        if self.deleted_display.mode_override == mode {
            return false;
        }
        let before = self.effective_deleted_mode();
        self.deleted_display.mode_override = mode;
        // A new mode starts from collapsed rows again.
        if !self.deleted_display.revealed.is_empty() {
            self.deleted_display.revealed.clear();
            self.deleted_display.reveal_epoch += 1;
        }
        self.reproject_deleted_messages();
        before != self.effective_deleted_mode()
    }

    /// Keep out of this canvas what must not appear on a stream, whatever the
    /// settings are: every trace of removed text (the removed rows, the notices
    /// that quote them and the parent text above replies to them) and what
    /// Twitch tells only moderators.
    pub(super) fn show_for_stream(&mut self) {
        self.deleted_display.for_stream = true;
        self.set_deleted_mode_override(Some(DeletedMessageMode::Hide));
    }

    /// A moderator removed the messages `ids`, which the channel may not hold.
    /// Returns whether this canvas quoted one of them.
    pub fn note_removed_messages(&mut self, ids: Vec<Arc<str>>) -> bool {
        self.deleted_display.remember_removals(ids);
        self.recheck_removed_parents()
    }

    /// The channel's whole list, when the rows this canvas shows are only some
    /// of it. Returns whether that says that a quoted message was removed.
    pub fn set_channel_rows(&mut self, rows: Option<Arc<Vec<Arc<ChatMessage>>>>) -> bool {
        let unchanged = match (&self.deleted_display.channel_rows, &rows) {
            (Some(current), Some(rows)) => Arc::ptr_eq(current, rows),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return false;
        }
        self.deleted_display.channel_rows = rows;
        self.recheck_removed_parents()
    }

    fn recheck_removed_parents(&mut self) -> bool {
        let changed = self.deleted_display.recheck_removed_parents();
        if changed {
            self.reproject_deleted_messages();
        }
        changed
    }

    #[inline]
    pub(super) fn effective_deleted_mode(&self) -> DeletedMessageMode {
        self.deleted_display
            .mode_override
            .unwrap_or_else(settings::get_deleted_message_mode)
    }

    /// Project the stored snapshot again when the global setting moved under a
    /// split that follows it. Cheap enough for every frame.
    pub(super) fn sync_deleted_display(&mut self) {
        let mode = self.effective_deleted_mode();
        if self
            .deleted_display
            .applied
            .as_ref()
            .is_some_and(|applied| applied.mode != mode)
        {
            self.reproject_deleted_messages();
        }
    }

    pub(super) fn is_collapsed_deleted(&self, message_id: &str) -> bool {
        self.get_message(message_id).is_some_and(|msg| {
            msg.flags.is_deleted && msg.flags.deleted_presentation == DeletedPresentation::Collapsed
        })
    }

    /// Expand a collapsed deleted row to its original text.
    pub(super) fn reveal_deleted_message(&mut self, message_id: &str) -> bool {
        let Some(original) = self.original_message(message_id) else {
            return false;
        };
        if !self
            .deleted_display
            .revealed
            .insert(Arc::clone(&original.id))
        {
            return false;
        }
        self.deleted_display.reveal_epoch += 1;
        self.reproject_deleted_messages();
        true
    }

    /// Show the whole of a message the height limit cut short, in this split.
    pub(super) fn expand_message_height(&mut self, message_id: &str) -> bool {
        let Some(original) = self.original_message(message_id) else {
            return false;
        };
        if !self
            .deleted_display
            .height_expanded
            .insert(Arc::clone(&original.id))
        {
            return false;
        }
        self.deleted_display.reveal_epoch += 1;
        self.reproject_deleted_messages();
        true
    }

    /// Open a message a jump is about to land on, unless it is known to show
    /// in full already: what the jump looked for may be past the limit.
    pub(super) fn expand_jump_target(&mut self, message_id: &str) {
        if settings::get_message_line_limit() == 0 {
            return;
        }
        let shows_in_full = self
            .get_message(message_id)
            .and_then(|msg| self.find_any_layout_for_message(&SharedString::from(&msg.id)))
            .is_some_and(|layout| !layout.is_cut_short());
        if !shows_in_full {
            self.expand_message_height(message_id);
        }
    }

    /// The row as the backend stored it, for copy and reply actions that must
    /// not see a collapsed stand-in.
    pub(in crate::components::chat::canvas_renderer) fn original_message(
        &self,
        message_id: &str,
    ) -> Option<Arc<ChatMessage>> {
        match self.deleted_display.derived.get(message_id) {
            Some(row) => Some(Arc::clone(&row.original)),
            None => self
                .message_model
                .get_message_index(message_id)
                .and_then(|idx| self.message_model.messages.get(idx).cloned()),
        }
    }

    pub(super) fn set_source_messages(&mut self, source: Arc<Vec<Arc<ChatMessage>>>) {
        self.deleted_display.source = source;
        let projected = self.project_deleted_messages();
        self.apply_messages(projected);
    }

    fn project_deleted_messages(&mut self) -> Arc<Vec<Arc<ChatMessage>>> {
        let mode = self.effective_deleted_mode();
        self.deleted_display.project(mode)
    }

    fn reproject_deleted_messages(&mut self) {
        let projected = self.project_deleted_messages();
        if !Arc::ptr_eq(&projected, &self.message_model.messages) {
            self.apply_messages(projected);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use echo_core::message::{ReplyInfo, deletion_notice_id};

    fn row(id: &str, set: impl FnOnce(&mut ChatMessage)) -> Arc<ChatMessage> {
        let mut message = ChatMessage {
            id: Arc::from(id),
            ..Default::default()
        };
        set(&mut message);
        Arc::new(message)
    }

    fn shown(state: &mut DeletedDisplayState, mode: DeletedMessageMode) -> Vec<String> {
        state
            .project(mode)
            .iter()
            .map(|message| message.id.to_string())
            .collect()
    }

    #[test]
    fn a_canvas_that_hides_removed_text_also_leaves_out_the_quoting_notice() {
        let notice = deletion_notice_id("removed");
        let source = Arc::new(vec![
            row("kept", |_| {}),
            row("removed", |message| message.flags.is_deleted = true),
            row(&notice, |message| message.flags.is_system = true),
            // A chatter cannot pick a message id, but only system rows count.
            row("deletion-notice-user", |_| {}),
            row("ban", |message| message.flags.is_system = true),
        ]);

        let mut split = DeletedDisplayState::initial();
        split.source = Arc::clone(&source);
        assert_eq!(
            shown(&mut split, DeletedMessageMode::Hide),
            ["kept", notice.as_str(), "deletion-notice-user", "ban"]
        );

        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = source;
        assert_eq!(
            shown(&mut overlay, DeletedMessageMode::Hide),
            ["kept", "deletion-notice-user", "ban"]
        );
    }

    #[test]
    fn a_notice_is_left_out_before_its_message_is_marked() {
        let notice = deletion_notice_id("removed");
        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = Arc::new(vec![
            row("removed", |_| {}),
            row(&notice, |message| message.flags.is_system = true),
        ]);
        assert_eq!(shown(&mut overlay, DeletedMessageMode::Hide), ["removed"]);
    }

    #[test]
    fn what_viewers_must_not_learn_stays_off_the_stream() {
        let source = Arc::new(vec![
            row("ban", |message| {
                message.flags.is_system = true;
                message.flags.is_moderators_only = true;
            }),
            row("upload", |message| {
                message.flags.is_system = true;
                message.flags.is_private = true;
            }),
            row("whisper", |message| message.flags.is_private = true),
            row("raid", |message| message.flags.is_system = true),
            row("watched", |message| {
                message.flags.is_suspicious_user = true;
                message.flags.is_monitored = true;
            }),
        ]);

        let mut split = DeletedDisplayState::initial();
        split.source = Arc::clone(&source);
        assert!(Arc::ptr_eq(
            &split.project(DeletedMessageMode::Hide),
            &source
        ));

        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = source;
        let rows = overlay.project(DeletedMessageMode::Hide);
        assert_eq!(
            rows.iter().map(|row| row.id.as_ref()).collect::<Vec<_>>(),
            ["raid", "watched"]
        );
        assert!(!is_marked_as_watched(&rows[1]));
    }

    #[test]
    fn expanded_and_removed_rows_share_one_projection() {
        let mut state = DeletedDisplayState::initial();
        let source = Arc::new(vec![
            row("long", |_| {}),
            row("gone", |message| message.flags.is_deleted = true),
        ]);
        state.source = Arc::clone(&source);
        assert!(Arc::ptr_eq(
            &state.project(DeletedMessageMode::Dim),
            &source
        ));

        for id in ["long", "gone"] {
            state.height_expanded.insert(Arc::from(id));
        }
        state.reveal_epoch += 1;
        let rows = state.project(DeletedMessageMode::Strikethrough);
        assert!(rows.iter().all(|row| row.flags.height_expanded));
        assert!(!rows[0].flags.is_deleted);
        assert_eq!(
            rows[1].flags.deleted_presentation,
            DeletedPresentation::Struck
        );
        assert!(!source.iter().any(|row| row.flags.height_expanded));

        // A new message leaves the derived rows' identity alone, and a row that
        // left the buffer is forgotten.
        state.source = Arc::new(vec![Arc::clone(&source[1]), row("new", |_| {})]);
        let next = state.project(DeletedMessageMode::Strikethrough);
        assert!(Arc::ptr_eq(&next[0], &rows[1]));
        assert_eq!(state.height_expanded.len(), 1);
    }

    fn reply(id: &str, parent: &str) -> Arc<ChatMessage> {
        row(id, |message| {
            message.reply = Some(ReplyInfo {
                parent_msg_id: Arc::from(parent),
                parent_user_login: Arc::from("author"),
                parent_display_name: Arc::from("Author"),
                parent_user_id: None,
                parent_msg_body: Some(Arc::from("quoted")),
                thread_root_id: None,
            });
        })
    }

    fn quotes_parent(rows: &[Arc<ChatMessage>], id: &str) -> bool {
        let row = rows.iter().find(|row| row.id.as_ref() == id).unwrap();
        row.reply.as_ref().unwrap().parent_msg_body.is_some()
    }

    #[test]
    fn a_reply_loses_its_parent_text_once_the_parent_is_removed() {
        let kept = row("kept", |_| {});
        let removed = row("removed", |message| message.flags.is_deleted = true);
        let to_kept = reply("to-kept", "kept");
        let to_removed = reply("to-removed", "removed");
        let source = Arc::new(vec![
            kept.clone(),
            removed,
            to_kept.clone(),
            to_removed.clone(),
        ]);

        let mut split = DeletedDisplayState::initial();
        split.source = Arc::clone(&source);
        assert!(quotes_parent(
            &split.project(DeletedMessageMode::Hide),
            "to-removed"
        ));

        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = Arc::new(vec![
            kept.clone(),
            row("removed", |_| {}),
            to_removed.clone(),
        ]);
        assert!(quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "to-removed"
        ));

        // A timeout marks the row and adds a notice that names no message.
        overlay.source = source;
        let rows = overlay.project(DeletedMessageMode::Hide);
        assert!(quotes_parent(&rows, "to-kept"));
        assert!(!quotes_parent(&rows, "to-removed"));
        let stripped = Arc::clone(rows.last().unwrap());
        assert_ne!(
            message_content_fingerprint(&stripped),
            message_content_fingerprint(&to_removed),
            "the overlay must not share the split's layout of the full reply"
        );

        // The removed row leaves the buffer before the replies to it.
        overlay.source = Arc::new(vec![kept, to_kept, to_removed, reply("late", "removed")]);
        let rows = overlay.project(DeletedMessageMode::Hide);
        assert!(!quotes_parent(&rows, "late"));
        assert!(Arc::ptr_eq(&rows[2], &stripped));
    }

    #[test]
    fn a_deletion_notice_alone_strips_the_replies_to_its_message() {
        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = Arc::new(vec![
            reply("to-removed", "removed"),
            row(&deletion_notice_id("removed"), |message| {
                message.flags.is_system = true
            }),
        ]);
        let rows = overlay.project(DeletedMessageMode::Hide);
        assert_eq!(rows.len(), 1);
        assert!(!quotes_parent(&rows, "to-removed"));
    }

    #[test]
    fn a_removal_no_row_reports_strips_the_replies_to_its_message() {
        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        overlay.source = Arc::new(vec![reply("to-removed", "removed"), reply("other", "kept")]);
        assert!(quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "to-removed"
        ));

        // The channel holds neither the message nor a notice about it.
        overlay.remember_removals(vec![Arc::from("removed")]);
        assert!(overlay.recheck_removed_parents());
        let rows = overlay.project(DeletedMessageMode::Hide);
        assert!(!quotes_parent(&rows, "to-removed"));
        assert!(quotes_parent(&rows, "other"));
        assert!(!overlay.recheck_removed_parents());

        overlay.source = Arc::new(vec![reply("late", "removed")]);
        assert!(!quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "late"
        ));

        overlay.remember_removals(
            (0..REMEMBERED_REMOVALS)
                .map(|index| Arc::from(index.to_string()))
                .collect(),
        );
        assert_eq!(overlay.reported_removals.len(), REMEMBERED_REMOVALS);
        assert!(!quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "late"
        ));
    }

    #[test]
    fn a_removed_parent_a_filter_hides_still_strips_its_reply() {
        let mut overlay = DeletedDisplayState::initial();
        overlay.for_stream = true;
        let to_removed = reply("to-removed", "removed");
        overlay.source = Arc::new(vec![Arc::clone(&to_removed)]);
        assert!(quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "to-removed"
        ));

        overlay.channel_rows = Some(Arc::new(vec![
            row("removed", |message| message.flags.is_deleted = true),
            to_removed,
        ]));
        assert!(overlay.recheck_removed_parents());
        assert!(!quotes_parent(
            &overlay.project(DeletedMessageMode::Hide),
            "to-removed"
        ));
    }
}
