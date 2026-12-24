//! The main window as a [`ComposerHost`]: composers live in the splits of its
//! tabs, and their overlays in the overlay manager.

use super::{EchoApp, find_open_split_channel_target};
use crate::backend;
use crate::components::chat::{ChatInputRenderer, ComposerHost};
use crate::components::overlays::{Autocomplete, Toast};
use crate::state::{ReplyState, SplitId};
use gpui::*;
use std::collections::HashSet;
use std::sync::Arc;

impl ComposerHost for EchoApp {
    fn composer(&self) -> &Entity<ChatInputRenderer> {
        &self.chat_input_renderer
    }

    fn composer_completions(&self, cx: &App) -> Entity<Autocomplete> {
        self.overlay_manager.read(cx).autocomplete.clone()
    }

    fn confirm_upload(
        &mut self,
        title: &str,
        message: String,
        on_confirm: Arc<dyn Fn() + Send + Sync + 'static>,
        cx: &mut Context<Self>,
    ) {
        let modal = self.overlay_manager.read(cx).confirmation_modal.clone();
        modal.update(cx, |modal, cx| {
            modal.open_simple(
                title.to_string(),
                message,
                "Upload".to_string(),
                false,
                on_confirm,
                cx,
            );
        });
        cx.notify();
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

    fn overlay_takes_composer_keys(&self, cx: &App) -> bool {
        let overlays = self.overlay_manager.read(cx);
        overlays.context_menu.read(cx).is_open()
            || overlays.quick_switcher.read(cx).is_open
            || overlays.confirmation_modal.read(cx).state.is_open
    }

    fn painted_composer_splits(&self, cx: &App) -> HashSet<SplitId> {
        let layout = self.split_layout.read(cx);
        let tab_layout = &self.app_state.read(cx).active_tab().layout;
        if layout.is_unified_input_mode() {
            return tab_layout
                .split_id_at_path(layout.get_active_split_path())
                .into_iter()
                .collect();
        }
        tab_layout.collect_split_ids().into_iter().collect()
    }

    fn activate_composer(
        &mut self,
        split_id: SplitId,
        channel: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.composer_target_is_current(split_id, channel, cx) {
            return false;
        }
        let Some(path) = self
            .app_state
            .read(cx)
            .active_tab()
            .split_path_for_id(split_id)
        else {
            return false;
        };
        self.set_active_split(path, cx);
        true
    }

    fn composer_emote_picker_is_open(&self, cx: &App) -> bool {
        self.overlay_manager
            .read(cx)
            .emote_picker
            .read(cx)
            .state
            .is_open
    }

    fn toggle_composer_emote_picker(
        &mut self,
        split_id: SplitId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let path = self
            .app_state
            .read(cx)
            .active_tab()
            .split_path_for_id(split_id);
        if let Some(path) = path {
            self.toggle_emote_picker(&path, window, cx);
        }
    }

    fn close_composer_emote_picker(&mut self, cx: &mut Context<Self>) {
        self.overlay_manager.update(cx, |overlays, cx| {
            overlays.close_emote_picker(cx);
            cx.notify();
        });
    }

    fn dismiss_completions(&mut self, cx: &mut Context<Self>) {
        self.overlay_manager.update(cx, |overlays, cx| {
            overlays.close_autocomplete(cx);
            cx.notify();
        });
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
        // The one shared composer is drawn by the app, not by a split.
        if self.split_layout.read(cx).is_unified_input_mode() {
            cx.notify();
        } else {
            self.notify_split_leaf(split_id, cx);
        }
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
