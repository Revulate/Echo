//! Keys pressed in a channel popup.
//!
//! The composer sees a key first. What it leaves runs a hotkey on the popup's
//! own chat and composer, or is typed into the composer when the chat has the
//! keyboard. Hotkeys for tabs, splits, panels and dialogs belong to the main
//! window and do nothing here.

use super::ChannelPopup;
use crate::backend;
use crate::backend::hotkeys::{HotkeyAction, HotkeyMatchContext, MatchedHotkey};
use crate::components::chat::chat_input_renderer::MultilinePasteAction;
use crate::components::chat::{ChatInputRenderer, ComposerHost};
use crate::event_handlers::{
    ChannelPage, is_dead_key, is_typed_text, open_channel_page, run_custom_hotkey,
};
use crate::managers::frame_rate_controller;
use gpui::*;

impl ChannelPopup {
    pub(super) fn on_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        frame_rate_controller::record_interaction();
        if self.overlay_takes_composer_keys(cx) {
            return;
        }

        let split_id = self.split_id;
        if event.keystroke.key == "escape"
            && self
                .composer
                .read(cx)
                .multiline_pastes
                .contains_key(&split_id)
        {
            self.resolve_multiline_paste(split_id, None, MultilinePasteAction::Cancel, cx);
            cx.stop_propagation();
            return;
        }

        let composer_focused = self.input_focus.is_focused(window);
        if is_typed_text(event) && (composer_focused || self.type_into_composer(event, window, cx))
        {
            return;
        }

        let context = HotkeyMatchContext {
            allow_global: true,
            has_active_split: true,
            ..Default::default()
        };
        match backend::hotkeys::match_key_event(event, context, composer_focused) {
            Some(MatchedHotkey::Builtin(
                HotkeyAction::SendMessage | HotkeyAction::SendMessageKeepInput,
            )) if event.is_held => {}
            Some(MatchedHotkey::Builtin(action)) => self.run_hotkey(action, window, cx),
            Some(MatchedHotkey::CustomCommand(action)) => {
                let draft = self
                    .composer
                    .read(cx)
                    .input_manager
                    .text_for_split(split_id)
                    .to_string();
                run_custom_hotkey(self.channel.clone(), &action.command, &draft);
            }
            None => {}
        }
    }

    /// Move a printable key pressed over the chat into the composer. Returns
    /// false when there is no composer to type in.
    fn type_into_composer(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !ChatInputRenderer::composer_accepts_input(&self.channel) {
            return false;
        }
        window.focus(&self.input_focus, cx);
        // Left alone, a dead key composes with the next one in the composer.
        if let Some(text) = event
            .keystroke
            .key_char
            .as_deref()
            .filter(|_| !is_dead_key(event))
        {
            let split_id = self.split_id;
            let draft = self.composer.update(cx, |composer, cx| {
                composer.insert_typed_text(split_id, text, false, cx)
            });
            self.refresh_completions(split_id, draft.as_deref(), cx);
            cx.stop_propagation();
        }
        true
    }

    fn run_hotkey(&mut self, action: HotkeyAction, window: &mut Window, cx: &mut Context<Self>) {
        let split_id = self.split_id;
        match action {
            HotkeyAction::FocusInput => self.focus_input(window, cx),
            HotkeyAction::SendMessage => self.send_composer_draft(split_id, cx),
            HotkeyAction::SendMessageKeepInput => {
                self.send_composer_draft_keeping_it(split_id, cx);
            }
            HotkeyAction::OpenEmotePicker => {
                self.toggle_composer_emote_picker(split_id, window, cx);
            }
            HotkeyAction::SelectOlderReplyTarget | HotkeyAction::SelectNewerReplyTarget => {
                let older = matches!(action, HotkeyAction::SelectOlderReplyTarget);
                self.step_reply_target(split_id, older, cx);
                self.focus_input(window, cx);
            }
            HotkeyAction::SearchInputHistory => {
                self.search_input_history(split_id, cx);
                self.focus_input(window, cx);
            }
            HotkeyAction::ScrollUp => self.chat_view.update(cx, |view, cx| view.page(-1, cx)),
            HotkeyAction::ScrollDown => self.chat_view.update(cx, |view, cx| view.page(1, cx)),
            HotkeyAction::ScrollToTop => {
                self.chat_view.update(cx, |view, cx| view.scroll_to_top(cx));
            }
            HotkeyAction::ScrollToBottom => {
                self.chat_view
                    .update(cx, |view, cx| view.scroll_to_bottom(cx));
            }
            HotkeyAction::CopyMessage => {
                self.chat_view.update(cx, |view, cx| {
                    view.canvas_list
                        .update(cx, |list, _| list.copy_selection_to_clipboard())
                });
            }
            // Whispers has no Twitch channel behind it for these to act on.
            HotkeyAction::ClearChat
            | HotkeyAction::ReloadEmotes
            | HotkeyAction::OpenChannelInBrowser
            | HotkeyAction::OpenPlayerInBrowser
            | HotkeyAction::OpenModViewInBrowser
            | HotkeyAction::OpenSubscriptionPage
                if echo_core::channel_identity::is_feed_channel(&self.channel) => {}
            HotkeyAction::ClearChat => backend::clear_chat(&self.channel),
            HotkeyAction::ReloadEmotes => backend::bridge::reload_channel_emotes(&self.channel),
            HotkeyAction::ReconnectActiveChannel => {
                crate::app::reconnect_channel(&self.channel, self.app_state.read(cx));
            }
            HotkeyAction::OpenChannelInBrowser => {
                open_channel_page(&self.channel, ChannelPage::Channel);
            }
            HotkeyAction::OpenPlayerInBrowser => {
                open_channel_page(&self.channel, ChannelPage::Player);
            }
            HotkeyAction::OpenModViewInBrowser => {
                open_channel_page(&self.channel, ChannelPage::ModView);
            }
            HotkeyAction::OpenSubscriptionPage => {
                open_channel_page(&self.channel, ChannelPage::Subscribe);
            }
            HotkeyAction::ToggleFullscreen => window.toggle_fullscreen(),
            _ => {}
        }
    }

    fn focus_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if ChatInputRenderer::composer_accepts_input(&self.channel) {
            window.focus(&self.input_focus, cx);
        }
    }
}
