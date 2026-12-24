//! The main window as a [`ComposerHost`]: composers live in the splits of its
//! tabs, and their overlays in the overlay manager.

use super::{EchoApp, find_open_split_channel_target};
use crate::backend;
use crate::components::chat::{ChatInputRenderer, ComposerHost};
use crate::components::overlays::{Autocomplete, ConfirmationModal, Toast};
use crate::state::{ReplyState, SplitId};
use gpui::*;
use std::sync::Arc;

impl ComposerHost for EchoApp {
    fn composer(&self) -> &Entity<ChatInputRenderer> {
        &self.chat_input_renderer
    }

    fn composer_completions(&self, cx: &App) -> Entity<Autocomplete> {
        self.overlay_manager.read(cx).autocomplete.clone()
    }

    fn composer_confirmation(&self, cx: &App) -> Entity<ConfirmationModal> {
        self.overlay_manager.read(cx).confirmation_modal.clone()
    }

    fn composer_channel(&self, split_id: SplitId, cx: &App) -> Option<String> {
        find_open_split_channel_target(self.app_state.read(cx), split_id, "")
            .map(|(_, _, channel)| channel)
    }

    fn composer_is_active(&self, split_id: SplitId, cx: &App) -> bool {
        self.app_state
            .read(cx)
            .active_tab()
            .split_path_for_id(split_id)
            .is_some_and(|path| self.split_layout.read(cx).get_active_split_path() == path)
    }

    fn composer_focus(&self, split_id: SplitId, cx: &App) -> Option<FocusHandle> {
        self.composer_focus_handle(split_id, cx)
    }

    fn focus_composer(&mut self, split_id: SplitId, cx: &mut Context<Self>) -> bool {
        self.focus_split_input(split_id, cx)
    }

    fn reply_target(&self, split_id: SplitId, cx: &App) -> Option<ReplyState> {
        self.split_panes.get(&split_id)?.read(cx).reply_to.clone()
    }

    fn set_reply_target(
        &mut self,
        split_id: SplitId,
        reply: Option<ReplyState>,
        cx: &mut Context<Self>,
    ) {
        if let Some(pane) = self.split_panes.get(&split_id) {
            pane.update(cx, |pane, _| pane.reply_to = reply);
        }
    }

    fn composer_filtered_rows(
        &self,
        split_id: SplitId,
        channel: &str,
        cx: &App,
    ) -> Option<Vec<Arc<backend::ChatMessage>>> {
        let view = self.chat_views.get(&split_id)?.read(cx);
        if !view.channel.eq_ignore_ascii_case(channel) {
            return None;
        }
        view.filtered_rows().map(|rows| rows.to_vec())
    }

    fn repaint_composer(&mut self, split_id: SplitId, cx: &mut Context<Self>) {
        self.notify_split_leaf(split_id, cx);
    }

    fn warn_from_composer(
        &mut self,
        message: &'static str,
        detail: String,
        cx: &mut Context<Self>,
    ) {
        self.overlay_manager.update(cx, |manager, cx| {
            manager.push_toast(Toast::warning(message).with_detail(detail), cx);
        });
    }
}
