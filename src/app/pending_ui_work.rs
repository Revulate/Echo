//! The pending-UI-work pass: each backend queue that needs EchoApp-owned
//! entities is drained by its own step, and [`EchoApp::process_pending_ui_work`]
//! runs the steps in a fixed order.

use super::{
    EchoApp, TabCloseScope, find_open_split_channel_target, find_open_split_showing,
    find_open_tab_showing,
};
use crate::backend;
use crate::backend::lock_utils::MutexExt;
use crate::components::chat::channel_popup::{
    ComposerRequest, clear_held_notices_in_popups, popup_draft, popup_with_composer,
    send_to_popup_input, show_in_open_popup,
};
use crate::components::chat::{ChatInputRenderer, ComposerHost};
use crate::state::SplitId;
use gpui::*;

/// What a search result says when nothing shows its channel any more.
fn closed_channel_notice(channel: &str) -> String {
    match echo_core::channel_identity::special_channel_label(channel) {
        Some(label) => format!("{label} is no longer open"),
        None => format!("#{} is no longer open", channel.trim_start_matches('#')),
    }
}

impl EchoApp {
    /// Drain every pending UI queue that needs EchoApp-owned entities, in a
    /// fixed order. Returns whether any of them did work.
    pub(super) fn process_pending_ui_work(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        processed |= self.drain_open_login_request(cx);
        processed |= self.drain_composer_edits(cx);
        processed |= self.drain_message_composer_inserts(cx);
        processed |= self.drain_message_commands(cx);
        processed |= self.process_picker_actions(cx);
        processed |= self.drain_confirmed_file_uploads(cx);
        processed |= self.drain_completed_sends(cx);
        processed |= self.drain_failed_sends(cx);
        processed |= self.drain_held_message_decisions(cx);
        processed |= self.drain_uploaded_links(cx);
        processed |= self.drain_mentions(cx);
        processed |= self.drain_open_new_tab_request(cx);
        processed |= self.drain_channel_opens(cx);
        processed |= self.process_pending_chatterino_import(cx);
        processed |= self.drain_bulk_tab_closes(cx);
        processed |= self.offer_closed_tab_undo(cx);
        processed |= self.drain_reopen_closed_tab_requests(cx);
        processed |= self.drain_open_whispers_split_request(cx);
        processed |= self.drain_refocus_active_input_request(cx);
        processed |= self.drain_whisper_composes(cx);
        processed |= self.drain_quick_switches(cx);
        processed |= self.drain_replies(cx);
        processed |= self.drain_thread_views(cx);
        processed |= self.drain_split_message_jumps(cx);
        processed |= self.drain_search_jumps(cx);
        processed
    }

    /// Open the login overlay when a toast or command asked for it.
    fn drain_open_login_request(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        if backend::ui_actions::take_pending_open_login() {
            self.overlay_manager.update(cx, |overlays, cx| {
                overlays.open_login(cx);
            });
            // Popouts ask for it too, and it opens in here.
            crate::components::ui::bring_main_window_forward(cx);
            processed = true;
        }

        processed
    }

    /// Apply context-menu composer edits (undo, redo, paste, cut, select all).
    fn drain_composer_edits(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for mut edit in backend::ui_actions::drain_pending_composer_edits() {
            if matches!(
                edit.action,
                backend::ui_actions::ComposerEditAction::PasteClipboard
            ) {
                match crate::utils::read_text(cx) {
                    Some(text) if !text.is_empty() => {
                        edit.action = backend::ui_actions::ComposerEditAction::Paste(text);
                    }
                    _ => continue,
                }
            }
            processed |= match popup_with_composer(edit.split_id) {
                Some(popup) => popup.update(cx, |popup, cx| popup.apply_composer_edit(edit, cx)),
                None => self.apply_composer_edit(edit, cx),
            };
        }

        processed
    }

    /// Insert message text into the composer of its source split or channel.
    fn drain_message_composer_inserts(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for insertion in backend::drain_pending_message_composer_inserts() {
            processed = true;
            let target = {
                let app_state = self.app_state.read(cx);
                insertion.source_split_id.map_or_else(
                    || find_open_tab_showing(app_state, &insertion.channel),
                    |split_id| {
                        find_open_split_channel_target(app_state, split_id, &insertion.channel)
                    },
                )
            };
            let Some((tab_index, path, channel)) = target else {
                self.pass_to_popup_input(
                    insertion.source_split_id,
                    &insertion.channel,
                    ComposerRequest::Text(insertion.text),
                    cx,
                );
                continue;
            };
            if !ChatInputRenderer::composer_accepts_input(&channel) {
                continue;
            }

            self.activate_tab_split(tab_index, path.clone(), cx);
            let Some((_resolved_channel, split_id)) = self.split_target_for_path(&path, cx) else {
                continue;
            };

            let current_text = self.edit_composer(split_id, cx, |renderer, _| {
                renderer
                    .input_manager
                    .insert_text_at_cursor(split_id, &insertion.text)
            });

            if let Some(current_text) = current_text {
                self.focus_split_input(split_id, cx);
                self.update_autocomplete(&path, Some(&current_text), cx);
                crate::log_ui!(
                    debug,
                    split_id = %split_id,
                    channel = %channel,
                    "Inserted message text into matching composer draft"
                );
            }
        }

        processed
    }

    /// Run custom commands picked in a message menu, with the draft of the
    /// composer next to that message.
    fn drain_message_commands(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for mut command in backend::ui_actions::drain_pending_message_commands() {
            processed = true;
            let split_id = command.source_split_id.or_else(|| {
                let app_state = self.app_state.read(cx);
                let (tab_index, path, _) = find_open_tab_showing(app_state, &command.channel)?;
                app_state.tabs[tab_index].layout.split_id_at_path(&path)
            });
            let draft = split_id.and_then(|split_id| {
                self.chat_input_renderer
                    .read(cx)
                    .input_manager
                    .draft(split_id)
                    .cloned()
            });
            command.message.draft = draft
                .or_else(|| popup_draft(command.source_split_id, &command.channel, cx))
                .unwrap_or_default();
            backend::run_command_on_message(command.channel, command.response, command.message);
        }

        processed
    }

    /// Start uploads the user confirmed, unless their composer target changed.
    fn drain_confirmed_file_uploads(&mut self, cx: &mut Context<Self>) -> bool {
        let uploads = backend::ui_actions::drain_confirmed_file_uploads();
        let processed = !uploads.is_empty();
        for upload in uploads {
            match popup_with_composer(upload.split_id) {
                Some(popup) => {
                    popup.update(cx, |popup, cx| popup.start_confirmed_upload(upload, cx))
                }
                None => self.start_confirmed_upload(upload, cx),
            }
        }

        processed
    }

    /// Finish composer sends the backend delivered.
    fn drain_completed_sends(&mut self, cx: &mut Context<Self>) -> bool {
        let completed = backend::ui_actions::drain_pending_completed_sends();
        let processed = !completed.is_empty();
        for completed in completed {
            match popup_with_composer(completed.origin.split_id) {
                Some(popup) => {
                    popup.update(cx, |popup, cx| popup.finish_completed_send(completed, cx))
                }
                None => self.finish_completed_send(completed, cx),
            }
        }

        processed
    }

    /// Take back the hold notice of composers whose message was decided on.
    fn drain_held_message_decisions(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for channel in backend::ui_actions::drain_pending_held_message_decisions() {
            processed = true;
            let cleared = self
                .chat_input_renderer
                .update(cx, |renderer, cx| renderer.clear_held_notices(&channel, cx));
            for split_id in cleared {
                self.notify_split_leaf(split_id, cx);
            }
            clear_held_notices_in_popups(&channel, cx);
        }

        processed
    }

    /// Report failed sends and restore the text into an empty draft.
    fn drain_failed_sends(&mut self, cx: &mut Context<Self>) -> bool {
        let failed = backend::ui_actions::drain_pending_failed_sends();
        let processed = !failed.is_empty();
        for failed in failed {
            match popup_with_composer(failed.origin.split_id) {
                Some(popup) => popup.update(cx, |popup, cx| popup.finish_failed_send(failed, cx)),
                None => self.finish_failed_send(failed, cx),
            }
        }

        processed
    }

    /// Insert finished image-upload links into the originating split draft.
    fn drain_uploaded_links(&mut self, cx: &mut Context<Self>) -> bool {
        let uploads = backend::drain_pending_uploaded_links();
        let processed = !uploads.is_empty();
        for upload in uploads {
            match popup_with_composer(upload.split_id) {
                Some(popup) => popup.update(cx, |popup, cx| popup.insert_uploaded_link(upload, cx)),
                None => self.insert_uploaded_link(upload, cx),
            }
        }

        processed
    }

    /// Give a request no tab's composer can take to the channel popup it came
    /// from. When that is gone too, say so instead of dropping the click.
    fn pass_to_popup_input(
        &mut self,
        source_split_id: Option<SplitId>,
        channel: &str,
        request: ComposerRequest,
        cx: &mut Context<Self>,
    ) {
        if send_to_popup_input(source_split_id, channel, request, cx) {
            return;
        }
        crate::log_ui!(
            info,
            source_split_id = ?source_split_id,
            channel = %channel,
            "No open composer for a chat action; its split or popup is gone"
        );
        let toast = crate::components::overlays::Toast::warning("No chat input to use")
            .with_detail("The chat this came from is no longer open.");
        self.overlay_manager.update(cx, |manager, cx| {
            manager.push_toast(toast, cx);
        });
    }

    /// Insert @mentions into the source split, or the active one.
    fn drain_mentions(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for mention in backend::drain_pending_mentions() {
            processed = true;
            let active_path = self.split_layout.read(cx).get_active_split_path().to_vec();
            let fallback_channel = self
                .app_state
                .read(cx)
                .active_tab()
                .layout
                .channel_at_path(&active_path)
                .map(|s| s.to_string())
                .unwrap_or_else(|| mention.channel.clone());
            let target = {
                let app_state = self.app_state.read(cx);
                mention.source_split_id.map_or_else(
                    || find_open_tab_showing(app_state, &mention.channel),
                    |split_id| {
                        find_open_split_channel_target(app_state, split_id, &mention.channel)
                    },
                )
            };
            if target.is_none()
                && (mention.source_split_id.is_some() || !mention.channel.trim().is_empty())
            {
                self.pass_to_popup_input(
                    mention.source_split_id,
                    &mention.channel,
                    ComposerRequest::Mention(mention.username),
                    cx,
                );
                continue;
            }
            let (target_channel, target_path) = if let Some((tab_index, path, channel)) = target {
                self.activate_tab_split(tab_index, path.clone(), cx);
                (channel, path)
            } else {
                (fallback_channel, active_path)
            };

            if ChatInputRenderer::composer_accepts_input(&target_channel)
                && !target_channel.is_empty()
            {
                let Some((_resolved_channel, split_id)) =
                    self.split_target_for_path(&target_path, cx)
                else {
                    continue;
                };
                let inserted = self.chat_input_renderer.update(cx, |renderer, _| {
                    let before = renderer.input_manager.draft(split_id).cloned();
                    renderer
                        .input_manager
                        .insert_mention(split_id, &mention.username);
                    renderer.reset_composer_affinity(split_id);
                    renderer.input_manager.draft(split_id).cloned() != before
                });
                if inserted {
                    self.focus_split_input(split_id, cx);
                    let current_text = self
                        .chat_input_renderer
                        .read(cx)
                        .input_manager
                        .draft(split_id)
                        .cloned();
                    self.update_autocomplete(&target_path, current_text.as_deref(), cx);
                    self.notify_split_leaf(split_id, cx);
                }
                crate::log_ui!(
                    debug,
                    "Inserted @mention '{}' into channel '{}'",
                    mention.username,
                    target_channel
                );
            }
        }

        processed
    }

    /// Open a new tab when a command asked for one.
    fn drain_open_new_tab_request(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        if backend::take_pending_open_new_tab() {
            processed = true;
            self.create_new_tab(cx);
        }

        processed
    }

    /// Open channels picked in the quick switcher or a context menu, or the
    /// channel of a live alert.
    fn drain_channel_opens(&mut self, cx: &mut Context<Self>) -> bool {
        use backend::ui_actions::ChannelPlacement;

        let mut processed = false;
        for open in backend::ui_actions::drain_pending_channel_opens() {
            processed = true;
            match open.placement {
                ChannelPlacement::Tab { fill_split } => {
                    self.open_channel_in_tab(open.login, fill_split, cx);
                }
                ChannelPlacement::SplitBeside(split_id) => {
                    self.open_channel_in_new_split(open.login, split_id, cx);
                }
            }
        }

        processed
    }

    /// Close the tabs to the right of, or other than, a tab.
    fn drain_bulk_tab_closes(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for close in backend::ui_actions::drain_pending_bulk_tab_closes() {
            let scope = if close.to_right {
                TabCloseScope::ToRight
            } else {
                TabCloseScope::Others
            };
            processed |= self.close_tabs_by_id(&close.tab_id, scope, cx);
        }

        processed
    }

    /// Show an Undo toast after tabs were closed.
    fn offer_closed_tab_undo(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        let closed_tab_generation = self.app_state.read(cx).closed_tab_generation();
        if closed_tab_generation != self.seen_closed_tab_generation {
            self.seen_closed_tab_generation = closed_tab_generation;
            processed = true;
            let count = self.app_state.read(cx).last_closed_tab_count();
            if count > 0 {
                let message = if count == 1 {
                    "Tab closed".to_string()
                } else {
                    format!("{count} tabs closed")
                };
                let requests = self.undo_closed_tab_requests.clone();
                let toast = crate::components::overlays::Toast::info(message).with_action(
                    "Undo",
                    move || {
                        requests.lock_or_recover().push(closed_tab_generation);
                        backend::ui_actions::push_pending_reopen_closed_tab();
                    },
                );
                self.overlay_manager.update(cx, |manager, cx| {
                    manager.push_toast(toast, cx);
                });
            }
        }

        processed
    }

    /// Reopen the tab batches whose Undo was clicked.
    fn drain_reopen_closed_tab_requests(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        if backend::ui_actions::take_pending_reopen_closed_tab() {
            processed = true;
            let generations = std::mem::take(&mut *self.undo_closed_tab_requests.lock_or_recover());
            for generation in generations {
                let reopened = self.app_state.update(cx, |state, cx| {
                    state.reopen_closed_tab_batch(generation, cx)
                });
                self.finish_reopen_closed_tabs(reopened, cx);
            }
        }

        processed
    }

    /// Open or focus the Whispers split when asked.
    fn drain_open_whispers_split_request(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        if backend::take_pending_open_whispers_split() {
            processed = true;
            let _ = self.open_or_focus_whispers_split(cx);
        }

        processed
    }

    /// Return keyboard focus to the active composer when asked.
    fn drain_refocus_active_input_request(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        if backend::ui_actions::take_pending_refocus_active_input() {
            processed = true;
            self.refocus_active_input(cx);
        }

        processed
    }

    /// Prepare whisper drafts in the Whispers split.
    fn drain_whisper_composes(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for compose in backend::drain_pending_whisper_composes() {
            processed = true;
            let Some(target_path) = self.open_or_focus_whispers_split(cx) else {
                continue;
            };
            crate::components::ui::bring_main_window_forward(cx);
            let Some((_resolved_channel, split_id)) = self.split_target_for_path(&target_path, cx)
            else {
                continue;
            };

            let inserted = self.chat_input_renderer.update(cx, |renderer, _| {
                let inserted = renderer
                    .input_manager
                    .compose_whisper(split_id, &compose.username);
                if inserted {
                    renderer.reset_composer_affinity(split_id);
                }
                inserted
            });

            if inserted {
                backend::mark_whisper_thread_read(&compose.username);
                self.app_state.update(cx, |state, _| {
                    state.refresh_sidebar_caches();
                });
                crate::log_ui!(
                    debug,
                    "Prepared whisper draft for '{}' in the Whispers split (requested from {:?})",
                    compose.username,
                    compose.channel
                );
            } else {
                let toast =
                    crate::components::overlays::Toast::warning("Whisper draft not inserted")
                        .with_detail("Clear the target input or existing whisper draft first.");
                self.overlay_manager.update(cx, |manager, cx| {
                    manager.push_toast(toast, cx);
                });
            }
        }

        processed
    }

    /// Activate the splits picked in the quick switcher.
    fn drain_quick_switches(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for selection in backend::drain_pending_quick_switches() {
            processed = true;
            if self
                .app_state
                .read(cx)
                .tabs
                .get(selection.tab_index)
                .is_some()
            {
                self.activate_tab_split(selection.tab_index, selection.split_path, cx);
                self.refocus_active_input(cx);
            }
        }

        processed
    }

    /// Start replies in the source split, or the active one.
    fn drain_replies(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for reply in backend::drain_pending_replies() {
            processed = true;
            let active_path = self.split_layout.read(cx).get_active_split_path().to_vec();
            let target = {
                let app_state = self.app_state.read(cx);
                reply.source_split_id.map_or_else(
                    || {
                        find_open_tab_showing(app_state, &reply.channel)
                            .map(|(tab_index, path, _)| (tab_index, path))
                    },
                    |split_id| {
                        find_open_split_channel_target(app_state, split_id, &reply.channel)
                            .map(|(tab_index, path, _)| (tab_index, path))
                    },
                )
            };
            if target.is_none()
                && (reply.source_split_id.is_some() || !reply.channel.trim().is_empty())
            {
                self.pass_to_popup_input(
                    reply.source_split_id,
                    &reply.channel,
                    ComposerRequest::Reply(crate::state::ReplyState {
                        message_id: reply.message_id,
                        username: reply.sender,
                        preview: reply.content,
                    }),
                    cx,
                );
                continue;
            }
            let target_path = if let Some((tab_index, path)) = target {
                self.activate_tab_split(tab_index, path.clone(), cx);
                path
            } else {
                active_path
            };
            let split_id = self
                .app_state
                .read(cx)
                .active_tab()
                .layout
                .split_id_at_path(&target_path);

            if let Some(split_id) = split_id {
                if let Some(pane) = self.split_panes.get(&split_id) {
                    pane.update(cx, |p, _| {
                        p.reply_to = Some(crate::state::ReplyState {
                            message_id: reply.message_id.clone(),
                            username: reply.sender.clone(),
                            preview: reply.content.clone(),
                        });
                    });
                }

                self.focus_split_input(split_id, cx);
                self.notify_split_leaf(split_id, cx);

                crate::log_ui!(
                    debug,
                    "Activated reply in split: channel='{}' msg_id='{}' display_name='{}'",
                    reply.channel,
                    reply.message_id,
                    reply.display_name
                );
            }
        }

        processed
    }

    /// Open the thread viewer for requested messages.
    fn drain_thread_views(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for view in backend::drain_pending_thread_views() {
            processed = true;
            self.overlay_manager.update(cx, |manager, cx| {
                manager.open_thread_viewer(
                    view.message_id.clone(),
                    view.channel.clone(),
                    view.x,
                    view.y,
                    cx,
                );
                cx.notify();
            });
            // A channel popup asks for threads too, and they open in here.
            crate::components::ui::bring_main_window_forward(cx);
        }

        processed
    }

    /// Scroll a split to a message, waiting for its chat view if needed.
    fn drain_split_message_jumps(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for jump in backend::drain_pending_split_message_jumps() {
            processed = true;
            let target = {
                let app_state = self.app_state.read(cx);
                find_open_split_channel_target(app_state, jump.split_id, &jump.channel)
            };

            let Some((tab_index, path, channel)) = target else {
                crate::log_ui!(
                    debug,
                    "Split-local message jump dropped because its source split is gone: split_id={} channel={}",
                    jump.split_id,
                    jump.channel
                );
                continue;
            };

            self.activate_tab_split(tab_index, path, cx);

            if let Some(chat_view) = self.chat_views.get(&jump.split_id).filter(|chat_view| {
                chat_view
                    .read(cx)
                    .channel
                    .trim_start_matches('#')
                    .eq_ignore_ascii_case(channel.trim_start_matches('#'))
            }) {
                let found =
                    chat_view.update(cx, |view, cx| view.jump_to_message(&jump.message_id, cx));
                if !found {
                    self.report_missing_jump_target(jump.split_id, &channel, &jump.message_id, cx);
                }
            } else {
                crate::log_ui!(
                    debug,
                    "Split-local message jump waiting for a matching ChatView: split_id={} channel={}",
                    jump.split_id,
                    channel
                );
                backend::ui_actions::requeue_pending_split_message_jump(
                    jump.split_id,
                    jump.channel,
                    jump.message_id,
                );
            }
        }

        processed
    }

    /// Scroll to search results in the first open split for their channel that
    /// shows them, else in the channel's popup window.
    fn drain_search_jumps(&mut self, cx: &mut Context<Self>) -> bool {
        let mut processed = false;
        for jump in backend::drain_pending_search_jumps() {
            processed = true;
            let shown = find_open_split_showing(
                self.app_state.read(cx),
                &jump.channel,
                &jump.message_id,
                cx,
            );
            if shown.is_none() && show_in_open_popup(&jump.channel, Some(&jump.message_id), cx) {
                continue;
            }
            // Hidden everywhere: the split says so.
            let target =
                shown.or_else(|| find_open_tab_showing(self.app_state.read(cx), &jump.channel));

            let Some((tab_index, path, channel)) = target else {
                crate::log_ui!(
                    warn,
                    "Search result target channel is not visible in any open tab or popup: {}",
                    jump.channel
                );
                self.overlay_manager.update(cx, |overlays, cx| {
                    overlays.toast_info(closed_channel_notice(&jump.channel), cx);
                });
                continue;
            };

            self.activate_tab_split(tab_index, path.clone(), cx);

            let Some((_resolved_channel, split_id)) = self.split_target_for_path(&path, cx) else {
                backend::ui_actions::requeue_pending_search_jump(
                    channel.clone(),
                    jump.message_id.clone(),
                );
                continue;
            };

            if let Some(chat_view) = self.chat_views.get(&split_id) {
                let found =
                    chat_view.update(cx, |view, cx| view.jump_to_message(&jump.message_id, cx));
                if !found {
                    self.report_missing_jump_target(split_id, &channel, &jump.message_id, cx);
                }
            } else {
                crate::log_ui!(
                    debug,
                    "Search result target split has no chat view yet, retrying after tab/split activation: channel='{}' path={:?}",
                    channel,
                    path
                );
                backend::ui_actions::requeue_pending_search_jump(
                    channel.clone(),
                    jump.message_id.clone(),
                );
            }
        }

        processed
    }
}

#[cfg(test)]
mod tests {
    use super::closed_channel_notice;
    use core::prelude::v1::test;
    use echo_core::channel_identity::MENTIONS_CHANNEL;

    #[test]
    fn a_closed_channel_is_named_as_its_split_was() {
        assert_eq!(closed_channel_notice("#alice"), "#alice is no longer open");
        assert_eq!(
            closed_channel_notice(MENTIONS_CHANNEL),
            "Mentions is no longer open"
        );
    }
}
