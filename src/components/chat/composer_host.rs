//! What a chat composer does through the window it sits in: send the draft,
//! work through a pasted batch, upload images, complete words and pick reply
//! targets.
//!
//! [`ChatInputRenderer`] draws composers and holds their drafts. The host says
//! which channel a composer sends to and where its reply, focus and prompts
//! live, and takes everything else from the methods provided here.

use super::ChatInputRenderer;
use super::channel_popup::ChannelPopup;
use super::chat_input_renderer::{MultilinePasteAction, MultilineSend};
use crate::app::EchoApp;
use crate::backend;
use crate::backend::image_uploader::{self, ImageFileSource};
use crate::backend::lock_utils::MutexExt;
use crate::backend::ui_actions::{
    ComposerEditAction, PendingCompletedSend, PendingComposerEdit, PendingConfirmedFileUpload,
    PendingFailedSend, PendingUploadedLinkInsert, SendDraftOrigin, composer_account,
};
use crate::components::overlays::{
    Autocomplete, AutocompleteHelper, AutocompleteState, AutocompleteType, CompletionContext,
    InlineTabCompletionSession,
};
use crate::config;
use crate::state::{ReplyState, SplitId};
use gpui::*;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// A clipboard image about to be uploaded: its size, RGBA pixels, and the byte
/// count the upload-confirmation threshold is checked against.
pub(crate) struct PastedImage {
    pub(crate) width: usize,
    pub(crate) height: usize,
    pub(crate) rgba: Vec<u8>,
    pub(crate) source_bytes: u64,
}

/// The window a composer is in, as its listeners and timers hold it. A popup is
/// held weakly: it owns its composer, and must be free to close.
#[derive(Clone)]
pub(crate) enum ComposerWindow {
    Main(Entity<EchoApp>),
    Popup(WeakEntity<ChannelPopup>),
}

/// Update the [`ComposerHost`] behind a [`ComposerWindow`]. Does nothing when
/// the window has closed.
macro_rules! update_composer_host {
    ($window:expr, $cx:expr, |$host:ident, $host_cx:ident| $body:expr) => {
        match $window {
            $crate::components::chat::composer_host::ComposerWindow::Main(app) => {
                app.update($cx, |$host, $host_cx| $body);
            }
            $crate::components::chat::composer_host::ComposerWindow::Popup(popup) => {
                let _ = popup.update($cx, |$host, $host_cx| $body);
            }
        }
    };
}
pub(crate) use update_composer_host;

/// Read the [`ComposerHost`] behind a [`ComposerWindow`], `None` when the
/// window has closed.
macro_rules! read_composer_host {
    ($window:expr, $cx:expr, |$host:ident| $body:expr) => {
        match $window {
            ComposerWindow::Main(app) => {
                let $host = app.read($cx);
                Some($body)
            }
            ComposerWindow::Popup(popup) => popup.upgrade().map(|popup| {
                let $host = popup.read($cx);
                $body
            }),
        }
    };
}

impl ComposerWindow {
    /// Whether one composer serves every split of the window.
    pub(crate) fn shares_one_composer(&self) -> bool {
        match self {
            Self::Main(_) => backend::settings::get_unified_input_mode(),
            Self::Popup(_) => false,
        }
    }

    pub(crate) fn is_active(&self, split_id: SplitId, cx: &App) -> bool {
        read_composer_host!(self, cx, |host| host.composer_is_active(split_id, cx)).unwrap_or(false)
    }

    pub(crate) fn overlay_takes_keys(&self, cx: &App) -> bool {
        read_composer_host!(self, cx, |host| host.overlay_takes_composer_keys(cx)).unwrap_or(true)
    }

    pub(crate) fn completions(&self, cx: &App) -> Option<Entity<Autocomplete>> {
        read_composer_host!(self, cx, |host| host.composer_completions(cx))
    }

    pub(crate) fn emote_picker_is_open(&self, cx: &App) -> bool {
        read_composer_host!(self, cx, |host| host.composer_emote_picker_is_open(cx))
            .unwrap_or(false)
    }

    pub(crate) fn painted_split_ids(&self, cx: &App) -> HashSet<SplitId> {
        read_composer_host!(self, cx, |host| host.painted_composer_splits(cx)).unwrap_or_default()
    }
}

fn same_channel(a: &str, b: &str) -> bool {
    a.trim_start_matches('#')
        .eq_ignore_ascii_case(b.trim_start_matches('#'))
}

pub(crate) trait ComposerHost: Sized + 'static {
    fn composer(&self) -> &Entity<ChatInputRenderer>;

    fn composer_completions(&self, cx: &App) -> Entity<Autocomplete>;

    /// Ask before an upload leaves the machine.
    fn confirm_upload(
        &mut self,
        title: &str,
        message: String,
        on_confirm: Arc<dyn Fn() + Send + Sync + 'static>,
        cx: &mut Context<Self>,
    );

    /// The channel `split_id` sends to now, `None` once it is gone.
    fn composer_channel(&self, split_id: SplitId, cx: &App) -> Option<String>;

    /// Whether `split_id` is the composer keys go to.
    fn composer_is_active(&self, split_id: SplitId, cx: &App) -> bool;

    /// Whether an open overlay gets the keys the focused composer would.
    fn overlay_takes_composer_keys(&self, cx: &App) -> bool;

    /// The splits whose composers the window paints.
    fn painted_composer_splits(&self, cx: &App) -> HashSet<SplitId>;

    /// Make `split_id`, clicked while it sent to `channel`, the active
    /// composer. Returns false when it is gone or sends elsewhere now.
    fn activate_composer(
        &mut self,
        split_id: SplitId,
        channel: &str,
        cx: &mut Context<Self>,
    ) -> bool;

    /// Whether an emote picker covers the window's composers.
    fn composer_emote_picker_is_open(&self, cx: &App) -> bool;

    fn toggle_composer_emote_picker(
        &mut self,
        split_id: SplitId,
        window: &Window,
        cx: &mut Context<Self>,
    );

    fn close_composer_emote_picker(&mut self, cx: &mut Context<Self>);

    fn composer_focus(&self, split_id: SplitId, cx: &App) -> Option<FocusHandle>;

    fn reply_target(&self, split_id: SplitId, cx: &App) -> Option<ReplyState>;

    fn set_reply_target(
        &mut self,
        split_id: SplitId,
        reply: Option<ReplyState>,
        cx: &mut Context<Self>,
    );

    /// The rows `split_id` shows when its own filters hide some of the channel.
    fn composer_filtered_rows(
        &self,
        split_id: SplitId,
        channel: &str,
        cx: &App,
    ) -> Option<Vec<Arc<backend::ChatMessage>>>;

    /// Redraw the view that paints `split_id`'s composer.
    fn repaint_composer(&mut self, split_id: SplitId, cx: &mut Context<Self>);

    fn warn_from_composer(&mut self, message: &'static str, detail: String, cx: &mut Context<Self>);

    fn focus_composer(&mut self, split_id: SplitId, cx: &mut Context<Self>) -> bool {
        let Some(focus) = self.composer_focus(split_id, cx) else {
            return false;
        };
        cx.with_window(cx.entity_id(), |window, app| window.focus(&focus, app))
            .is_some()
    }

    fn composer_target_is_current(&self, split_id: SplitId, channel: &str, cx: &App) -> bool {
        self.composer_channel(split_id, cx)
            .is_some_and(|current| same_channel(&current, channel))
    }

    /// Apply `edit` to a split's draft. When it reports a change, reset the
    /// composer's completion affinity and history navigation and return the
    /// new draft text.
    fn edit_composer(
        &mut self,
        split_id: SplitId,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut ChatInputRenderer, &mut Context<ChatInputRenderer>) -> bool,
    ) -> Option<String> {
        self.composer().update(cx, |renderer, cx| {
            if !edit(renderer, cx) {
                return None;
            }
            renderer.reset_composer_affinity(split_id);
            renderer.input_manager.end_history_navigation(split_id);
            renderer.input_manager.draft(split_id).cloned()
        })
    }

    /// Send the draft of `split_id`, or insert the pasted lines still waiting
    /// for a choice.
    fn send_composer_draft(&mut self, split_id: SplitId, cx: &mut Context<Self>) {
        let Some(channel) = self.composer_channel(split_id, cx) else {
            return;
        };
        if self
            .composer()
            .read(cx)
            .multiline_pastes
            .contains_key(&split_id)
        {
            self.resolve_multiline_paste(split_id, None, MultilinePasteAction::OneLine, cx);
            return;
        }
        let input_text = self
            .composer()
            .read(cx)
            .input_manager
            .text_for_split(split_id)
            .to_string();
        let reply = self.reply_target(split_id, cx);
        self.submit_composer_message(channel, split_id, input_text, reply, true, cx);
    }

    /// Send the draft and put it back, caret included, for another send.
    fn send_composer_draft_keeping_it(&mut self, split_id: SplitId, cx: &mut Context<Self>) {
        let (preserved_text, preserved_cursor) = {
            let input = &self.composer().read(cx).input_manager;
            (
                input.text_for_split(split_id).to_string(),
                input.cursor_for_split(split_id),
            )
        };
        if preserved_text.trim().is_empty() {
            return;
        }

        self.send_composer_draft(split_id, cx);

        if self.composer().read(cx).input_manager.has_draft(split_id) {
            return;
        }
        self.composer().update(cx, |renderer, _| {
            renderer
                .input_manager
                .set_draft_text(split_id, preserved_text.clone());
            renderer
                .input_manager
                .set_cursor_for_split(split_id, preserved_cursor);
            renderer.reset_composer_affinity(split_id);
            renderer.input_manager.drop_history_stash(split_id);
        });
        self.refresh_completions(split_id, Some(&preserved_text), cx);
        cx.notify();
    }

    fn submit_composer_message(
        &mut self,
        channel: String,
        split_id: SplitId,
        input_text: String,
        reply: Option<ReplyState>,
        clear_draft: bool,
        cx: &mut Context<Self>,
    ) -> Option<u64> {
        if !self.composer_target_is_current(split_id, &channel, cx) {
            return None;
        }
        if input_text.trim().is_empty() {
            return None;
        }

        let action_message = input_text
            .get(..4)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("/me "));
        let sends_chat_payload = !input_text.starts_with('/')
            || action_message
            || !backend::settings::get_slash_commands_enabled();
        if sends_chat_payload && backend::whispers::is_whispers_channel(&channel) {
            self.warn_from_composer(
                "Choose a whisper recipient",
                "Use /w <user> <message>, /r <message>, or a Reply action. Your draft was kept."
                    .to_string(),
                cx,
            );
            cx.notify();
            return None;
        }
        if sends_chat_payload {
            let input_char_count = input_text.chars().count();
            if input_char_count > config::TWITCH_MESSAGE_CHAR_LIMIT {
                self.composer().update(cx, |renderer, cx| {
                    renderer.set_send_notice(
                        split_id,
                        &channel,
                        format!(
                            "Message too long — {input_char_count}/{} characters",
                            config::TWITCH_MESSAGE_CHAR_LIMIT
                        ),
                        cx,
                    )
                });
                self.repaint_composer(split_id, cx);
                self.warn_from_composer(
                    "Message too long",
                    format!(
                        "{} / {} characters",
                        input_char_count,
                        config::TWITCH_MESSAGE_CHAR_LIMIT
                    ),
                    cx,
                );
                cx.notify();
                return None;
            }

            if let Err(error) = backend::irc::ensure_authenticated_send_ready()
                .map_err(String::from)
                .and_then(|_| backend::irc::ensure_channel_send_ready(&channel).map(|_| ()))
            {
                self.composer().update(cx, |renderer, cx| {
                    renderer.set_send_notice(split_id, &channel, error.clone(), cx)
                });
                self.repaint_composer(split_id, cx);
                self.warn_from_composer("Message not sent", error.trim().to_string(), cx);
                cx.notify();
                return None;
            }
        }

        let submission_id = self.composer().update(cx, |renderer, cx| {
            renderer.begin_send(split_id, &channel, cx)
        });
        self.repaint_composer(split_id, cx);
        let submission_id = submission_id?;
        self.composer().update(cx, |renderer, _cx| {
            renderer
                .input_manager
                .sent_messages
                .record(&channel, &input_text);
            if clear_draft {
                renderer.input_manager.clear_draft_for_split(split_id);
                renderer.reset_composer_affinity(split_id);
            }
        });

        let origin = SendDraftOrigin {
            submission_id,
            account: composer_account(),
            split_id,
            text: input_text.clone(),
            reply: reply.clone(),
        };
        if input_text.starts_with('/') && !action_message {
            backend::bridge::send_message_or_command_from_draft_async(
                channel.clone(),
                input_text.clone(),
                Some(origin),
            );
            if clear_draft {
                self.set_reply_target(split_id, None, cx);
            }
        } else if let Some(reply) = reply {
            backend::bridge::send_reply_from_draft_async(
                channel.clone(),
                input_text.clone(),
                reply.message_id.clone(),
                reply.username.clone(),
                Some(origin),
            );
            if clear_draft {
                self.set_reply_target(split_id, None, cx);
            }
        } else {
            backend::bridge::send_message_from_draft_async(
                channel.clone(),
                input_text.clone(),
                Some(origin),
            );
        }

        cx.notify();
        Some(submission_id)
    }

    fn resolve_multiline_paste(
        &mut self,
        split_id: SplitId,
        expected_id: Option<u64>,
        action: MultilinePasteAction,
        cx: &mut Context<Self>,
    ) {
        let choice = self.composer().update(cx, |renderer, cx| {
            if expected_id.is_some_and(|id| {
                renderer
                    .multiline_pastes
                    .get(&split_id)
                    .is_none_or(|choice| choice.id != id)
            }) {
                return None;
            }
            let choice = renderer.multiline_pastes.remove(&split_id);
            cx.notify();
            choice
        });
        self.repaint_composer(split_id, cx);
        let Some(choice) = choice else {
            return;
        };
        if matches!(action, MultilinePasteAction::Cancel) {
            return;
        }
        if !self.composer_target_is_current(split_id, &choice.channel, cx)
            || choice.account != composer_account()
        {
            return;
        }
        match action {
            MultilinePasteAction::OneLine => {
                let applied = self.composer().update(cx, |renderer, cx| {
                    if renderer.input_manager.text_for_split(split_id) != choice.draft
                        || renderer.input_manager.cursor_for_split(split_id) != choice.cursor
                        || renderer.input_manager.selection_for_split(split_id) != choice.selection
                    {
                        renderer.set_send_notice(
                            split_id,
                            &choice.channel,
                            "Draft changed — paste again at the intended position".to_string(),
                            cx,
                        );
                        return false;
                    }
                    renderer.insert_composer_paste(split_id, &choice.channel, &choice.raw, cx)
                });
                if applied {
                    self.refresh_completions(split_id, None, cx);
                }
            }
            MultilinePasteAction::SendLines => {
                if let Some((index, length)) = choice
                    .lines
                    .iter()
                    .enumerate()
                    .map(|(index, line)| (index, line.chars().count()))
                    .find(|(_, length)| *length > config::TWITCH_MESSAGE_CHAR_LIMIT)
                {
                    self.composer().update(cx, |renderer, cx| {
                        renderer.set_send_notice(
                            split_id,
                            &choice.channel,
                            format!(
                                "Nothing sent — message {} is {length}/{} characters",
                                index + 1,
                                config::TWITCH_MESSAGE_CHAR_LIMIT
                            ),
                            cx,
                        );
                        renderer.multiline_pastes.insert(split_id, choice);
                    });
                    return;
                }
                if self
                    .composer()
                    .read(cx)
                    .multiline_sends
                    .contains_key(&split_id)
                {
                    self.composer().update(cx, |renderer, cx| {
                        renderer.set_send_notice(
                            split_id,
                            &choice.channel,
                            "A pasted send is already in progress".to_string(),
                            cx,
                        )
                    });
                    return;
                }
                let mut batch = MultilineSend {
                    channel: choice.channel,
                    account: choice.account,
                    total: choice.lines.len(),
                    remaining: choice.lines,
                    submitted: 0,
                    in_flight: 0,
                    reply: self.reply_target(split_id, cx),
                };
                self.submit_next_pasted_line(split_id, &mut batch, cx);
                if batch.in_flight != 0 {
                    self.composer().update(cx, |renderer, _| {
                        renderer.multiline_sends.insert(split_id, batch);
                    });
                }
            }
            MultilinePasteAction::Cancel => {}
        }
        self.repaint_composer(split_id, cx);
        cx.notify();
    }

    fn submit_next_pasted_line(
        &mut self,
        split_id: SplitId,
        batch: &mut MultilineSend,
        cx: &mut Context<Self>,
    ) {
        batch.in_flight = 0;
        if batch.account != composer_account()
            || !self.composer_target_is_current(split_id, &batch.channel, cx)
        {
            return;
        }
        let Some(line) = batch.remaining.pop_front() else {
            return;
        };
        if let Some(id) = self.submit_composer_message(
            batch.channel.clone(),
            split_id,
            line,
            batch.reply.clone(),
            false,
            cx,
        ) {
            batch.submitted += 1;
            batch.in_flight = id;
        }
    }

    fn advance_pasted_send(
        &mut self,
        origin: &SendDraftOrigin,
        accepted: bool,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let batch = self.composer().update(cx, |renderer, _| {
            if renderer
                .multiline_sends
                .get(&origin.split_id)
                .is_some_and(|batch| batch.in_flight == origin.submission_id)
            {
                renderer.multiline_sends.remove(&origin.split_id)
            } else {
                None
            }
        });
        let Some(mut batch) = batch else {
            return;
        };
        if accepted {
            self.submit_next_pasted_line(origin.split_id, &mut batch, cx);
            if batch.in_flight != 0 {
                self.composer().update(cx, |renderer, _| {
                    renderer.multiline_sends.insert(origin.split_id, batch);
                });
            }
        } else if batch.account == composer_account()
            && self.composer_target_is_current(origin.split_id, &batch.channel, cx)
        {
            self.composer().update(cx, |renderer, cx| {
                renderer.set_send_notice(
                    origin.split_id,
                    &batch.channel,
                    format!("Stopped at {}/{} — {reason}", batch.submitted, batch.total),
                    cx,
                )
            });
        }
        self.repaint_composer(origin.split_id, cx);
        cx.notify();
    }

    /// Finish a send the backend delivered.
    fn finish_completed_send(&mut self, completed: PendingCompletedSend, cx: &mut Context<Self>) {
        let split_id = completed.origin.split_id;
        let still_open = self.composer_target_is_current(split_id, &completed.channel, cx);
        let matched = self.composer().update(cx, |renderer, cx| {
            renderer.finish_send(&completed.origin, &completed.channel, None, cx)
        });
        if matched && still_open {
            self.repaint_composer(split_id, cx);
        }
        self.advance_pasted_send(
            &completed.origin,
            matched && still_open,
            "Target changed",
            cx,
        );
    }

    /// Report a failed send and restore its text into an empty draft.
    fn finish_failed_send(&mut self, failed: PendingFailedSend, cx: &mut Context<Self>) {
        let split_id = failed.origin.split_id;
        let notice = if failed.delivery_unknown {
            "Not confirmed — check chat".to_string()
        } else {
            backend::ui_actions::composer_send::rejection_reason("", &failed.error)
        };
        let matched = self.composer().update(cx, |renderer, cx| {
            renderer.finish_send(&failed.origin, &failed.channel, Some(notice), cx)
        });
        let still_open = self.composer_target_is_current(split_id, &failed.channel, cx);
        if !matched || !still_open {
            if failed.origin.account != composer_account() {
                let title = if failed.delivery_unknown {
                    "Previous-account send not confirmed"
                } else {
                    "Previous-account message was not sent"
                };
                self.warn_from_composer(
                    title,
                    format!(
                        "To #{}: {}. The text remains in that channel’s input history.",
                        failed.channel,
                        backend::ui_actions::composer_send::rejection_reason("", &failed.error)
                    ),
                    cx,
                );
                if still_open {
                    backend::bridge::publish_failed_send_row(
                        &failed.channel,
                        "Previous-account submission",
                        &failed.error,
                        true,
                        failed.delivery_unknown,
                    );
                }
            } else {
                // The composer closed or moved to another channel meanwhile.
                // The channel may still be open elsewhere.
                backend::bridge::publish_failed_send_row(
                    &failed.channel,
                    failed.action,
                    &failed.error,
                    true,
                    failed.delivery_unknown,
                );
            }
            self.advance_pasted_send(&failed.origin, false, "Target changed", cx);
            return;
        }
        let origin = failed.origin.clone();
        self.repaint_composer(split_id, cx);
        let restored = !failed.delivery_unknown
            && self.composer().update(cx, |renderer, _| {
                let draft_empty = renderer
                    .input_manager
                    .draft(split_id)
                    .is_none_or(|text| text.is_empty());
                if !draft_empty {
                    return false;
                }
                let restored = renderer
                    .input_manager
                    .insert_text_at_cursor(split_id, &failed.origin.text);
                if restored {
                    renderer.reset_composer_affinity(split_id);
                }
                restored
            });
        if restored {
            if failed.origin.reply.is_some() && self.reply_target(split_id, cx).is_none() {
                self.set_reply_target(split_id, failed.origin.reply, cx);
            }
            self.repaint_composer(split_id, cx);
        }
        backend::bridge::publish_failed_send_row(
            &failed.channel,
            failed.action,
            &failed.error,
            !restored,
            failed.delivery_unknown,
        );
        self.advance_pasted_send(
            &origin,
            false,
            if failed.delivery_unknown {
                "Not confirmed — check chat"
            } else {
                &failed.error
            },
            cx,
        );
    }

    /// Apply a composer context-menu edit (undo, redo, paste, cut, select
    /// all). Returns whether its composer is still open.
    fn apply_composer_edit(&mut self, edit: PendingComposerEdit, cx: &mut Context<Self>) -> bool {
        let split_id = edit.split_id;
        let Some(channel) = self.composer_channel(split_id, cx) else {
            return false;
        };
        if let ComposerEditAction::AddToDictionary(word) = &edit.action {
            backend::spellcheck::learn(word);
            self.repaint_composer(split_id, cx);
            return true;
        }
        let is_paste = matches!(&edit.action, ComposerEditAction::Paste(_));
        if let ComposerEditAction::Paste(text) = &edit.action {
            let offered = self.composer().update(cx, |renderer, cx| {
                renderer.offer_multiline_paste(split_id, &channel, text, cx)
            });
            if offered {
                self.repaint_composer(split_id, cx);
                return true;
            }
        }

        let mut copied_text = None;
        let current_text = self.edit_composer(split_id, cx, |renderer, cx| match edit.action {
            ComposerEditAction::Undo => renderer.input_manager.undo(split_id),
            ComposerEditAction::Redo => renderer.input_manager.redo(split_id),
            ComposerEditAction::Paste(text) => {
                renderer.insert_composer_paste(split_id, &channel, &text, cx)
            }
            // Resolved into `Paste` when the edit was drained.
            ComposerEditAction::PasteClipboard => false,
            // Needs no draft, handled above.
            ComposerEditAction::AddToDictionary(_) => false,
            ComposerEditAction::DeleteSelection {
                range,
                expected_text,
                copy,
            } => {
                let removed =
                    renderer
                        .input_manager
                        .delete_exact_selection(split_id, range, &expected_text);
                if copy {
                    copied_text = removed.clone();
                }
                removed.is_some()
            }
            ComposerEditAction::SelectAll => renderer.input_manager.select_all(split_id),
            ComposerEditAction::CorrectSpelling {
                range,
                word,
                replacement,
            } => renderer
                .input_manager
                .replace_exact_text(split_id, range, &word, &replacement),
        });
        if let Some(copied_text) = copied_text {
            crate::utils::copy_text(&copied_text);
        }
        if let Some(current_text) = current_text {
            self.repaint_composer(split_id, cx);
            if self.composer_is_active(split_id, cx) {
                self.refresh_completions(split_id, Some(&current_text), cx);
            }
        } else if is_paste {
            self.repaint_composer(split_id, cx);
        }
        true
    }

    /// Insert a finished image upload's link into the draft it was started
    /// from.
    fn insert_uploaded_link(&mut self, upload: PendingUploadedLinkInsert, cx: &mut Context<Self>) {
        let split_id = upload.split_id;
        let Some(channel) = self
            .composer_channel(split_id, cx)
            .filter(|channel| upload.channel.is_empty() || same_channel(channel, &upload.channel))
        else {
            crate::log_ui!(
                info,
                split_id = %split_id,
                channel = %upload.channel,
                "Skipped uploaded-link insertion because the originating split no longer matches"
            );
            return;
        };

        if !ChatInputRenderer::composer_accepts_input(&channel) {
            return;
        }
        let inserted_text = format!("{} ", upload.url);
        let current_text = self.edit_composer(split_id, cx, |renderer, _| {
            renderer
                .input_manager
                .insert_text_at_cursor(split_id, &inserted_text)
        });

        if current_text.is_some() {
            if self.composer_is_active(split_id, cx) {
                self.focus_composer(split_id, cx);
                self.repaint_composer(split_id, cx);
                self.refresh_completions(split_id, current_text.as_deref(), cx);
            }
            crate::log_ui!(
                debug,
                split_id = %split_id,
                channel = %channel,
                "Inserted uploaded image link into originating split draft"
            );
        }
    }

    fn confirm_or_upload_pasted_image(
        &mut self,
        channel: String,
        split_id: SplitId,
        image: PastedImage,
        cx: &mut Context<Self>,
    ) {
        let PastedImage {
            width,
            height,
            rgba,
            source_bytes,
        } = image;
        let config = backend::settings::get_image_uploader_config();
        if !config.enabled || !config.paste_upload_enabled {
            return;
        }

        if !image_uploader::should_confirm_paste_upload(&config, source_bytes) {
            backend::upload_pasted_image_async(channel, split_id, width, height, rgba);
            return;
        }
        let payload = Mutex::new(Some((channel, split_id, width, height, rgba)));
        let size = image_uploader::format_upload_size(source_bytes);
        let (title, message) = if image_uploader::should_confirm_upload_size(&config, source_bytes)
        {
            let threshold = image_uploader::format_upload_size(
                image_uploader::large_upload_confirmation_threshold(&config),
            );
            (
                "Upload large image?",
                format!(
                    "The pasted image is {width}x{height} and uses {size} of raw clipboard data. Echo asks for confirmation at {threshold} and above."
                ),
            )
        } else {
            (
                "Upload image?",
                format!(
                    "The pasted {width}x{height} image will be uploaded to a third-party image host. You may not be able to remove it later."
                ),
            )
        };
        self.confirm_upload(
            title,
            message,
            Arc::new(move || {
                let payload = payload.lock_or_recover().take();
                if let Some((channel, split_id, width, height, rgba)) = payload {
                    backend::upload_pasted_image_async(channel, split_id, width, height, rgba);
                }
            }),
            cx,
        );
    }

    fn confirm_or_upload_image_files(
        &mut self,
        channel: String,
        split_id: SplitId,
        paths: Vec<PathBuf>,
        source: ImageFileSource,
        cx: &mut Context<Self>,
    ) {
        if !self.composer_target_is_current(split_id, &channel, cx) {
            self.cancelled_upload_target(cx);
            return;
        }
        let config = backend::settings::get_image_uploader_config();
        if !source.upload_enabled(&config) || paths.is_empty() {
            return;
        }

        let threshold = image_uploader::large_upload_confirmation_threshold(&config);
        let mut large_count = 0usize;
        let mut known_bytes = 0u64;
        for path in &paths {
            if image_uploader::mime_type_for_image_path(path).is_none() {
                continue;
            }
            if let Ok(metadata) = std::fs::metadata(path)
                && metadata.is_file()
            {
                known_bytes = known_bytes.saturating_add(metadata.len());
                if image_uploader::should_confirm_upload_size(&config, metadata.len()) {
                    large_count += 1;
                }
            }
        }

        let ask_every_paste =
            source == ImageFileSource::Pasted && backend::settings::get_ask_before_paste_upload();
        if large_count == 0 && !ask_every_paste {
            backend::upload_image_files_async(channel, split_id, paths, source);
            return;
        }

        let (title, message) = if large_count > 0 {
            let file_word = if large_count == 1 { "file" } else { "files" };
            (
                "Upload large images?",
                format!(
                    "{} {} image {} meet or exceed the {} confirmation threshold. Known {} image size is {}.",
                    large_count,
                    source.verb(),
                    file_word,
                    image_uploader::format_upload_size(threshold),
                    source.verb(),
                    image_uploader::format_upload_size(known_bytes)
                ),
            )
        } else if paths.len() == 1 {
            (
                "Upload image?",
                format!(
                    "The {} image will be uploaded to a third-party image host. You may not be able to remove it later.",
                    source.verb()
                ),
            )
        } else {
            (
                "Upload images?",
                format!(
                    "The {} {} images will be uploaded to a third-party image host. You may not be able to remove them later.",
                    paths.len(),
                    source.verb()
                ),
            )
        };
        let message = format!("After upload, insert the link into #{channel}.\n\n{message}");
        let payload = Mutex::new(Some(PendingConfirmedFileUpload {
            channel,
            split_id,
            paths,
            source,
            account: composer_account(),
        }));
        self.confirm_upload(
            title,
            message,
            Arc::new(move || {
                if let Some(upload) = payload.lock_or_recover().take() {
                    backend::ui_actions::push_confirmed_file_upload(upload);
                }
            }),
            cx,
        );
    }

    /// Start an upload the user confirmed, unless its composer changed since.
    fn start_confirmed_upload(
        &mut self,
        upload: PendingConfirmedFileUpload,
        cx: &mut Context<Self>,
    ) {
        if upload.account == composer_account()
            && self.composer_target_is_current(upload.split_id, &upload.channel, cx)
        {
            backend::upload_image_files_async(
                upload.channel,
                upload.split_id,
                upload.paths,
                upload.source,
            );
        } else {
            self.cancelled_upload_target(cx);
        }
    }

    fn cancelled_upload_target(&mut self, cx: &mut Context<Self>) {
        self.warn_from_composer(
            "Upload cancelled",
            "The destination split or account changed. Drop the files again.".to_string(),
            cx,
        );
        cx.notify();
    }

    fn close_completions(&mut self, cx: &mut Context<Self>) {
        self.composer_completions(cx).update(cx, |completions, cx| {
            completions.state.close();
            cx.notify();
        });
    }

    /// Close the suggestions on Escape and drop what they were built from.
    fn dismiss_completions(&mut self, cx: &mut Context<Self>) {
        self.composer_completions(cx).update(cx, |completions, cx| {
            completions.release_closed_caches();
            cx.notify();
        });
    }

    /// Insert an emote picked for `split_id`'s draft.
    fn insert_picked_emote(&mut self, split_id: SplitId, name: &str, cx: &mut Context<Self>) {
        self.composer().update(cx, |renderer, cx| {
            renderer.input_manager.insert_emote(split_id, name);
            renderer.reset_composer_affinity(split_id);
            cx.notify();
        });
        self.repaint_composer(split_id, cx);
    }

    /// Open, update or close the `:`/`@`/command suggestions for the draft of
    /// `split_id`.
    ///
    /// Note: `input_text` is passed as parameter to avoid re-entrancy issues when
    /// this is called from within ChatInputRenderer's event handlers.
    fn refresh_completions(
        &mut self,
        split_id: SplitId,
        input_text: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        let Some(channel) = self.composer_channel(split_id, cx) else {
            return;
        };

        let input_text = input_text.map(|s| s.to_string()).unwrap_or_else(|| {
            self.composer()
                .read(cx)
                .input_manager
                .text_for_split(split_id)
                .to_string()
        });
        let input_len = {
            let renderer = self.composer().read(cx);
            let candidate = if renderer.input_manager.has_draft(split_id) {
                renderer
                    .input_manager
                    .cursor_for_split(split_id)
                    .min(input_text.len())
            } else {
                input_text.len()
            };

            if input_text.is_char_boundary(candidate) {
                candidate
            } else {
                input_text
                    .char_indices()
                    .map(|(idx, _)| idx)
                    .take_while(|idx| *idx < candidate)
                    .last()
                    .unwrap_or(0)
            }
        };

        let completions = self.composer_completions(cx);
        if let Some(context) = AutocompleteHelper::detect_trigger(&input_text, input_len) {
            let min_len = match context.ac_type {
                AutocompleteType::Emote | AutocompleteType::Mention => 0,
                AutocompleteType::Command | AutocompleteType::Tab => 1,
            };

            if context.query.len() >= min_len {
                let new_state = AutocompleteState::open(0.0, 0.0, channel, split_id, context);
                let changed = completions.update(cx, |ac, cx| {
                    let was_open = ac.state.is_open;
                    let prev_revision = ac.suggestion_revision();
                    ac.update_state(new_state);
                    let changed = !was_open || ac.suggestion_revision() != prev_revision;
                    if changed {
                        cx.notify();
                    }
                    changed
                });
                if changed {
                    self.composer().update(cx, |_, cx| cx.notify());
                    cx.notify();
                }
                return;
            }
        }

        if completions.read(cx).state.is_open {
            completions.update(cx, |ac, cx| {
                ac.state.close();
                cx.notify();
            });
            self.composer().update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// Build one uncapped, frozen candidate set for bare-token Tab completion
    /// and apply its first row immediately. The compact `:`/`@` suggestion bar
    /// remains independently available while typing.
    fn begin_inline_tab_completion(
        &mut self,
        channel: &str,
        split_id: SplitId,
        context: CompletionContext,
        reverse: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if context.ac_type != AutocompleteType::Tab {
            return false;
        }

        let Some(focus_handle) = self.composer_focus(split_id, cx) else {
            return false;
        };
        let Some(target_channel) = self
            .composer_channel(split_id, cx)
            .filter(|current| current.eq_ignore_ascii_case(channel))
        else {
            return false;
        };

        let candidates = self
            .composer_completions(cx)
            .update(cx, |autocomplete, _cx| {
                autocomplete.tab_candidates(&target_channel, &context)
            });

        let applied = self.composer().update(cx, |renderer, cx| {
            let applied = renderer
                .begin_inline_tab_completion(split_id, context, candidates, reverse)
                .is_some();
            if applied {
                cx.notify();
            }
            applied
        });
        if applied {
            self.repaint_composer(split_id, cx);
            let _ = cx.with_window(cx.entity_id(), |window, app| {
                window.focus(&focus_handle, app);
            });
            cx.notify();
        }
        applied
    }

    /// Commit the currently rendered autocomplete selection through one stale-safe path.
    ///
    /// Keyboard and mouse callers defer here so the chat-input renderer is never updated
    /// re-entrantly from inside one of its own event listeners.
    fn accept_autocomplete(
        &mut self,
        expected_revision: u64,
        index: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let autocomplete = self.composer_completions(cx);
        let Some(selection) = autocomplete.read(cx).selection_at(expected_revision, index) else {
            return false;
        };

        let focus_handle = self
            .composer_channel(selection.split_id, cx)
            .filter(|channel| channel.eq_ignore_ascii_case(&selection.channel))
            .and_then(|_| self.composer_focus(selection.split_id, cx));
        let Some(focus_handle) = focus_handle else {
            autocomplete.update(cx, |autocomplete, cx| {
                autocomplete.state.close();
                cx.notify();
            });
            cx.notify();
            return false;
        };

        let popup_candidates = autocomplete.read(cx).popup_inline_candidates();
        let applied = self.composer().update(cx, |renderer, cx| {
            let applied = renderer.input_manager.replace_range_with_token(
                selection.split_id,
                selection.context.replacement_range.clone(),
                &selection.context.expected_fragment,
                &selection.text,
            );
            if applied {
                renderer
                    .input_manager
                    .end_history_navigation(selection.split_id);
                renderer.reset_composer_affinity(selection.split_id);
                let cursor = renderer.input_manager.cursor_for_split(selection.split_id);
                let selected_idx = popup_candidates
                    .iter()
                    .position(|candidate| candidate.text == selection.text)
                    .unwrap_or(index);
                let session = InlineTabCompletionSession::from_popup_acceptance(
                    selection.context.replacement_range.start,
                    selection.text.clone(),
                    popup_candidates,
                    selected_idx,
                    cursor,
                );
                renderer.seed_inline_tab_completion(selection.split_id, session);
                cx.notify();
            }
            applied
        });

        if applied
            && selection.is_emote
            && let Some(emote) = autocomplete.read(cx).accepted_emote(
                &selection.channel,
                &selection.text,
                selection.emote_image_url.as_deref(),
            )
        {
            crate::components::overlays::record_emote_usage(&emote);
        }

        autocomplete.update(cx, |autocomplete, cx| {
            autocomplete.state.close();
            cx.notify();
        });

        self.repaint_composer(selection.split_id, cx);
        let _ = cx.with_window(cx.entity_id(), |window, app| {
            window.focus(&focus_handle, app);
        });
        cx.notify();
        applied
    }

    /// Move the reply target of `split_id` to an older or newer replyable chat
    /// message (`Ctrl+Up` / `Ctrl+Down` by default).
    fn step_reply_target(&mut self, split_id: SplitId, older: bool, cx: &mut Context<Self>) {
        let Some(channel) = self.composer_channel(split_id, cx) else {
            return;
        };
        if channel.is_empty() || echo_core::channel_identity::is_feed_channel(&channel) {
            return;
        }
        // A split with filters of its own offers the rows it shows.
        let mut replyable = self
            .composer_filtered_rows(split_id, &channel, cx)
            .unwrap_or_else(|| {
                backend::get_messages(&channel, 250)
                    .into_iter()
                    .map(Arc::new)
                    .collect()
            });
        replyable.retain(|msg| {
            !msg.id.is_empty()
                && !msg.flags.is_system
                && !msg.flags.is_deleted
                && !msg.sender.is_empty()
        });
        if replyable.is_empty() {
            return;
        }
        let current = self.reply_target(split_id, cx);
        let next = stepped_reply_index(
            replyable.len(),
            current.map(|reply| {
                replyable
                    .iter()
                    .position(|msg| msg.id.as_ref() == reply.message_id.as_str())
            }),
            older,
        );
        let next_reply = next.map(|index| {
            let msg = &replyable[index];
            ReplyState {
                message_id: msg.id.to_string(),
                username: msg.sender.to_string(),
                preview: msg.content.to_string(),
            }
        });
        self.set_reply_target(split_id, next_reply, cx);
        self.focus_composer(split_id, cx);
        self.repaint_composer(split_id, cx);
        cx.notify();
    }

    /// Start or step incremental reverse search through the sent messages of
    /// `split_id`'s channel.
    fn search_input_history(&mut self, split_id: SplitId, cx: &mut Context<Self>) {
        let Some(channel) = self
            .composer_channel(split_id, cx)
            .filter(|channel| !channel.is_empty())
        else {
            return;
        };
        self.composer().update(cx, |renderer, cx| {
            renderer.start_or_step_isearch(split_id, &channel, cx);
        });
        self.focus_composer(split_id, cx);
        self.repaint_composer(split_id, cx);
        cx.notify();
    }
}

/// Where the reply target goes among `len` replyable rows, oldest first.
/// `current` is `None` without a target, and `Some(None)` when its message is
/// no longer among the rows. Stepping past the newest row ends the reply.
fn stepped_reply_index(len: usize, current: Option<Option<usize>>, older: bool) -> Option<usize> {
    match current {
        Some(Some(index)) if older => Some(index.saturating_sub(1)),
        Some(Some(index)) => (index + 1 < len).then_some(index + 1),
        None | Some(None) => older.then(|| len.saturating_sub(1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn reply_target_steps_through_rows_and_ends_past_the_newest() {
        assert_eq!(stepped_reply_index(3, None, true), Some(2));
        assert_eq!(stepped_reply_index(3, None, false), None);
        assert_eq!(stepped_reply_index(3, Some(Some(2)), true), Some(1));
        assert_eq!(stepped_reply_index(3, Some(Some(0)), true), Some(0));
        assert_eq!(stepped_reply_index(3, Some(Some(1)), false), Some(2));
        assert_eq!(stepped_reply_index(3, Some(Some(2)), false), None);
        assert_eq!(
            stepped_reply_index(3, Some(None), true),
            Some(2),
            "gone message"
        );
        assert_eq!(stepped_reply_index(3, Some(None), false), None);
    }
}
