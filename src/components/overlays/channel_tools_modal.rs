//! Channel Tools Modal: Edit Stream Info (+ Commercials), Cross-Ban / Cross-Unban,
//! Custom Rewards Queue, and Prediction Creation — all backed by official Helix APIs.

use std::collections::HashSet;

use super::traits::OverlayPointerIsolation;
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::backend::channel_tools::{
    self, ChannelInfoPatch, EditableChannelInfo, ModeratedChannel, PendingRewardRedemption,
    TwitchCategory,
};
use crate::backend::ui_actions::ChannelToolsRequest;
use crate::components::ui::input::{Escape, Input, InputState};
use crate::components::ui::{ButtonExt, FocusNext, FocusPrev, cycle_focus_within};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActiveTool {
    EditStreamInfo,
    CrossBan,
    RewardsQueue,
    CreatePrediction,
}

struct ModalInputs {
    title: Entity<InputState>,
    category: Entity<InputState>,
    tags: Entity<InputState>,
    language: Entity<InputState>,
    cross_target: Entity<InputState>,
    cross_reason: Entity<InputState>,
    cross_filter: Entity<InputState>,
    pred_title: Entity<InputState>,
    pred_outcomes: Vec<Entity<InputState>>,
}

impl ModalInputs {
    /// Escape belongs to an IME composition while one is open.
    fn composing(&self, cx: &App) -> bool {
        [
            &self.title,
            &self.category,
            &self.tags,
            &self.language,
            &self.cross_target,
            &self.cross_reason,
            &self.cross_filter,
            &self.pred_title,
        ]
        .into_iter()
        .chain(&self.pred_outcomes)
        .any(|input| input.read(cx).marked_range().is_some())
    }
}

#[derive(Default)]
struct PendingInputSync {
    title: Option<String>,
    category: Option<String>,
    tags: Option<String>,
    language: Option<String>,
    cross_target: Option<String>,
    cross_reason: Option<String>,
    cross_filter: Option<String>,
    clear_prediction: bool,
}

pub struct ChannelToolsModal {
    pub is_open: bool,
    /// Bumped on every open, so answers to an earlier one can be told apart.
    open_generation: u64,
    active_tool: ActiveTool,
    channel: String,
    busy: bool,
    status_message: Option<String>,
    error_message: Option<String>,
    focus_handle: FocusHandle,
    focus_on_open: bool,
    /// Held while open: puts the keyboard back on the card when the control it
    /// was on goes away.
    focus_lost: Option<Subscription>,

    inputs: Option<ModalInputs>,
    pending_sync: PendingInputSync,

    // Edit Stream Info state
    stream_info: Option<EditableChannelInfo>,
    picked_category: Option<TwitchCategory>,
    category_results: Vec<TwitchCategory>,
    is_branded_content: bool,

    // Cross-Ban state
    cross_unban_mode: bool,
    moderated_channels: Vec<ModeratedChannel>,
    selected_channel_ids: HashSet<String>,

    // Rewards Queue state
    rewards_queue: Vec<PendingRewardRedemption>,

    // Prediction Creation state
    pred_duration_secs: u32,
}

impl ChannelToolsModal {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            is_open: false,
            open_generation: 0,
            active_tool: ActiveTool::EditStreamInfo,
            channel: String::new(),
            busy: false,
            status_message: None,
            error_message: None,
            focus_handle: cx.focus_handle(),
            focus_on_open: false,
            focus_lost: None,
            inputs: None,
            pending_sync: PendingInputSync::default(),
            stream_info: None,
            picked_category: None,
            category_results: Vec::new(),
            is_branded_content: false,
            cross_unban_mode: false,
            moderated_channels: Vec::new(),
            selected_channel_ids: HashSet::new(),
            rewards_queue: Vec::new(),
            pred_duration_secs: 120,
        }
    }

    fn ensure_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.inputs.is_none() {
            let make = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .with_placeholder(placeholder)
                        .as_tab_stop()
                })
            };
            self.inputs = Some(ModalInputs {
                title: make("Stream title…", window, cx),
                category: make("Search category…", window, cx),
                tags: make("Tags (comma separated)…", window, cx),
                language: make("Language (e.g. en)", window, cx),
                cross_target: make("Target Twitch username…", window, cx),
                cross_reason: make("Reason (optional)…", window, cx),
                cross_filter: make("Filter moderated channels…", window, cx),
                pred_title: make("Prediction question…", window, cx),
                pred_outcomes: vec![
                    make("Outcome 1…", window, cx),
                    make("Outcome 2…", window, cx),
                ],
            });
        }

        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        if let Some(v) = self.pending_sync.title.take() {
            inputs.title.update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.category.take() {
            inputs
                .category
                .update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.tags.take() {
            inputs.tags.update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.language.take() {
            inputs
                .language
                .update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.cross_target.take() {
            inputs
                .cross_target
                .update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.cross_reason.take() {
            inputs
                .cross_reason
                .update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if let Some(v) = self.pending_sync.cross_filter.take() {
            inputs
                .cross_filter
                .update(cx, |i, cx| i.set_value(v, window, cx));
        }
        if self.pending_sync.clear_prediction {
            self.pending_sync.clear_prediction = false;
            inputs
                .pred_title
                .update(cx, |i, cx| i.set_value(String::new(), window, cx));
            for outcome in &inputs.pred_outcomes {
                outcome.update(cx, |i, cx| i.set_value(String::new(), window, cx));
            }
        }
    }

    /// Take the keyboard on open, so typing does not reach the chat behind.
    fn focus_if_opened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.focus_on_open) {
            return;
        }
        let first_field = self
            .inputs
            .as_ref()
            .and_then(|inputs| match self.active_tool {
                ActiveTool::EditStreamInfo => Some(&inputs.title),
                ActiveTool::CrossBan => Some(&inputs.cross_target),
                ActiveTool::CreatePrediction => Some(&inputs.pred_title),
                ActiveTool::RewardsQueue => None,
            });
        let focus = first_field.map_or_else(
            || self.focus_handle.clone(),
            |input| input.read(cx).focus_handle().clone(),
        );
        window.focus(&focus, cx);
        self.focus_lost = Some(cx.on_focus_lost(window, |this, window, cx| {
            window.focus(&this.focus_handle, cx);
        }));
    }

    /// Close the dialog and give the keyboard back to the composer.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        if self.is_open {
            crate::backend::ui_actions::push_pending_refocus_active_input();
        }
        self.is_open = false;
        self.focus_lost = None;
        self.error_message = None;
        self.status_message = None;
        cx.notify();
    }

    pub fn open(&mut self, req: ChannelToolsRequest, cx: &mut Context<Self>) {
        self.is_open = true;
        self.open_generation = self.open_generation.wrapping_add(1);
        self.error_message = None;
        self.status_message = None;
        self.busy = false;
        self.focus_on_open = true;
        // Nothing loaded for the previous channel may stay behind: Save, Run
        // Commercial and Refund act on it, and the new load can fail.
        self.stream_info = None;
        self.picked_category = None;
        self.category_results.clear();
        self.is_branded_content = false;
        self.rewards_queue.clear();
        self.moderated_channels.clear();
        self.selected_channel_ids.clear();

        match req {
            ChannelToolsRequest::EditStreamInfo { channel } => {
                self.active_tool = ActiveTool::EditStreamInfo;
                self.channel = channel.trim().trim_start_matches('#').to_string();
                self.pending_sync.title = Some(String::new());
                self.pending_sync.category = Some(String::new());
                self.pending_sync.tags = Some(String::new());
                self.pending_sync.language = Some(String::new());
                self.load_stream_info(cx);
            }
            ChannelToolsRequest::CrossBan { target_user, unban } => {
                self.active_tool = ActiveTool::CrossBan;
                self.cross_unban_mode = unban;
                self.pending_sync.cross_target =
                    Some(target_user.trim().trim_start_matches('@').to_string());
                self.pending_sync.cross_reason = Some(String::new());
                self.pending_sync.cross_filter = Some(String::new());
                self.load_moderated_channels(cx);
            }
            ChannelToolsRequest::RewardsQueue { channel } => {
                self.active_tool = ActiveTool::RewardsQueue;
                self.channel = channel.trim().trim_start_matches('#').to_string();
                self.load_rewards_queue(cx);
            }
            ChannelToolsRequest::CreatePrediction { channel } => {
                self.active_tool = ActiveTool::CreatePrediction;
                self.channel = channel.trim().trim_start_matches('#').to_string();
                self.pending_sync.clear_prediction = true;
            }
        }
        cx.notify();
    }

    /// Run a request on the backend runtime and hand its value to `on_ok`. An
    /// answer that arrives after the modal was opened for something else is
    /// dropped, so it never shows up under another channel.
    fn run_request<R: Send + 'static>(
        &mut self,
        request: impl Future<Output = Result<R, String>> + Send + 'static,
        cx: &mut Context<Self>,
        on_ok: impl FnOnce(&mut Self, R) + 'static,
    ) {
        self.busy = true;
        self.error_message = None;
        self.status_message = None;
        cx.notify();

        let generation = self.open_generation;
        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(request.await);
        });
        cx.spawn(async move |this, cx| {
            let result = rx
                .await
                .unwrap_or_else(|_| Err("The request was interrupted.".to_string()));
            let _ = this.update(cx, |modal, cx| {
                if modal.open_generation != generation {
                    return;
                }
                modal.busy = false;
                match result {
                    Ok(value) => on_ok(modal, value),
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_stream_info(&mut self, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        self.run_request(
            async move { channel_tools::fetch_channel_info(&channel).await },
            cx,
            |modal, info| {
                modal.pending_sync.title = Some(info.title.clone());
                modal.pending_sync.category = Some(info.game_name.clone());
                modal.pending_sync.tags = Some(info.tags.join(", "));
                modal.pending_sync.language = Some(info.language.clone());
                modal.picked_category = (!info.game_id.is_empty()).then(|| TwitchCategory {
                    id: info.game_id.clone(),
                    name: info.game_name.clone(),
                });
                modal.is_branded_content = info.is_branded_content;
                modal.stream_info = Some(info);
            },
        );
    }

    fn search_categories_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let query = inputs.category.read(cx).value().to_string();
        self.run_request(
            async move { channel_tools::search_categories(&query).await },
            cx,
            |modal, list| modal.category_results = list,
        );
    }

    fn save_stream_info_action(&mut self, cx: &mut Context<Self>) {
        let (Some(inputs), Some(info)) = (self.inputs.as_ref(), self.stream_info.as_ref()) else {
            return;
        };
        let game_id = match category_game_id(
            inputs.category.read(cx).value(),
            self.picked_category.as_ref(),
        ) {
            Ok(game_id) => game_id,
            Err(message) => {
                self.status_message = None;
                self.error_message = Some(message.to_string());
                cx.notify();
                return;
            }
        };
        let broadcaster_id = info.broadcaster_id.clone();
        let patch = ChannelInfoPatch {
            title: inputs.title.read(cx).value().to_string(),
            game_id,
            language: inputs.language.read(cx).value().to_string(),
            tags: inputs
                .tags
                .read(cx)
                .value()
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect(),
            is_branded_content: self.is_branded_content,
        };
        self.run_request(
            async move { channel_tools::update_channel_info(&broadcaster_id, patch).await },
            cx,
            |modal, ()| modal.status_message = Some("Stream info updated.".to_string()),
        );
    }

    fn run_commercial_action(&mut self, length: u32, cx: &mut Context<Self>) {
        let Some(broadcaster_id) = self.stream_info.as_ref().map(|i| i.broadcaster_id.clone())
        else {
            return;
        };
        self.run_request(
            async move { channel_tools::run_commercial(&broadcaster_id, length).await },
            cx,
            |modal, message| modal.status_message = Some(message),
        );
    }

    fn load_moderated_channels(&mut self, cx: &mut Context<Self>) {
        self.run_request(
            channel_tools::fetch_moderated_channels(),
            cx,
            |modal, channels| {
                modal.moderated_channels = channels;
                modal.selected_channel_ids.clear();
            },
        );
    }

    /// Moderated channels the filter field leaves in the list.
    fn visible_moderated_channels(&self, cx: &App) -> Vec<&ModeratedChannel> {
        let filter = self
            .inputs
            .as_ref()
            .map(|inputs| inputs.cross_filter.read(cx).value().to_string())
            .unwrap_or_default();
        filter_moderated_channels(&self.moderated_channels, &filter)
    }

    fn select_visible_channels(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self
            .visible_moderated_channels(cx)
            .into_iter()
            .map(|channel| channel.broadcaster_id.clone())
            .collect();
        self.selected_channel_ids.extend(ids);
        cx.notify();
    }

    /// The username field without the `@` people paste with it.
    fn cross_target(&self, cx: &App) -> String {
        self.inputs
            .as_ref()
            .map(|inputs| {
                inputs
                    .cross_target
                    .read(cx)
                    .value()
                    .trim()
                    .trim_start_matches('@')
                    .to_string()
            })
            .unwrap_or_default()
    }

    fn execute_cross_ban_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let target = self.cross_target(cx);
        let reason = inputs.cross_reason.read(cx).value().to_string();
        let unban = self.cross_unban_mode;
        let selected: Vec<ModeratedChannel> = self
            .moderated_channels
            .iter()
            .filter(|ch| self.selected_channel_ids.contains(&ch.broadcaster_id))
            .cloned()
            .collect();
        self.run_request(
            async move {
                channel_tools::execute_cross_ban(
                    &target,
                    selected,
                    (!reason.trim().is_empty()).then_some(reason),
                    unban,
                )
                .await
            },
            cx,
            move |modal, summary| {
                let verb = if unban { "Unbanned" } else { "Banned" };
                modal.status_message = Some(format!(
                    "{verb} in {} channel(s); {} failed.",
                    summary.succeeded.len(),
                    summary.failed.len()
                ));
                if !summary.failed.is_empty() {
                    let details = summary
                        .failed
                        .iter()
                        .take(3)
                        .map(|(ch, err)| format!("#{ch}: {err}"))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    modal.error_message = Some(details);
                }
            },
        );
    }

    fn load_rewards_queue(&mut self, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        self.run_request(
            async move { channel_tools::fetch_custom_rewards_queue(&channel).await },
            cx,
            |modal, queue| modal.rewards_queue = queue,
        );
    }

    fn resolve_redemption_action(
        &mut self,
        broadcaster_id: String,
        reward_id: String,
        redemption_id: String,
        fulfill: bool,
        cx: &mut Context<Self>,
    ) {
        let resolved_id = redemption_id.clone();
        self.run_request(
            async move {
                channel_tools::update_redemption_status(
                    &broadcaster_id,
                    &reward_id,
                    &redemption_id,
                    fulfill,
                )
                .await
            },
            cx,
            move |modal, ()| {
                modal
                    .rewards_queue
                    .retain(|item| item.redemption_id != resolved_id);
                modal.status_message = Some(if fulfill {
                    "Redemption marked fulfilled.".to_string()
                } else {
                    "Redemption refunded.".to_string()
                });
            },
        );
    }

    fn create_prediction_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let channel = self.channel.clone();
        let title = inputs.pred_title.read(cx).value().to_string();
        let outcomes: Vec<String> = inputs
            .pred_outcomes
            .iter()
            .map(|inp| inp.read(cx).value().to_string())
            .collect();
        let duration = self.pred_duration_secs;
        self.run_request(
            async move {
                channel_tools::create_prediction(&channel, &title, outcomes, duration).await
            },
            cx,
            |modal, message| modal.status_message = Some(message),
        );
    }
}

impl Render for ChannelToolsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }
        self.ensure_inputs(window, cx);
        self.focus_if_opened(window, cx);
        let fit = crate::utils::fit_overlay_to_viewport(window.viewport_size(), 540.0, 620.0, 12.0);

        let heading = match self.active_tool {
            ActiveTool::EditStreamInfo => format!("Edit Stream Info — #{}", self.channel),
            ActiveTool::CrossBan => {
                if self.cross_unban_mode {
                    "Cross-Unban User".to_string()
                } else {
                    "Cross-Ban User".to_string()
                }
            }
            ActiveTool::RewardsQueue => format!("Channel Points Queue — #{}", self.channel),
            ActiveTool::CreatePrediction => format!("Create Prediction — #{}", self.channel),
        };

        let body = match self.active_tool {
            ActiveTool::EditStreamInfo => self.render_edit_stream_info(cx),
            ActiveTool::CrossBan => self.render_cross_ban(cx),
            ActiveTool::RewardsQueue => self.render_rewards_queue(cx),
            ActiveTool::CreatePrediction => self.render_create_prediction(cx),
        };

        div()
            .id("channel-tools-backdrop")
            .absolute()
            .inset_0()
            .bg(colors::backdrop())
            .flex()
            .items_center()
            .justify_center()
            .block_overlay_pointer_passthrough()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.close(cx);
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .id("channel-tools-card")
                    .role(Role::Dialog)
                    .aria_label(heading.clone())
                    .track_focus(&self.focus_handle)
                    .on_action(cx.listener(|this, _: &FocusNext, window, cx| {
                        cycle_focus_within(&this.focus_handle, true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &FocusPrev, window, cx| {
                        cycle_focus_within(&this.focus_handle, false, window, cx);
                    }))
                    .capture_action(cx.listener(|this, _: &Escape, _window, cx| {
                        if !this
                            .inputs
                            .as_ref()
                            .is_some_and(|inputs| inputs.composing(cx))
                        {
                            this.close(cx);
                            cx.stop_propagation();
                        }
                    }))
                    .w(px(fit.width))
                    .max_h(px(fit.height))
                    .rounded(Radii::lg())
                    .border_1()
                    .border_color(colors::border())
                    .bg(colors::bg_elevated())
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .block_overlay_pointer_passthrough()
                    .on_mouse_down(MouseButton::Left, |_ev, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_b_1()
                            .border_color(colors::border_subtle())
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(FontSize::MD))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(colors::text_primary())
                                    .child(heading),
                            )
                            .child(
                                div()
                                    .id("channel-tools-close")
                                    .role(Role::Button)
                                    .aria_label("Close channel tools")
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(Radii::sm())
                                    .hover(|s| s.bg(colors::bg_hover()))
                                    .text_size(px(FontSize::MD))
                                    .text_color(colors::text_muted())
                                    .on_accessible_activate(
                                        cx.listener(|this, _ev, _window, cx| this.close(cx)),
                                    )
                                    .child("✕"),
                            ),
                    )
                    .when_some(self.error_message.clone(), |el, err| {
                        el.child(
                            div()
                                .mx_4()
                                .mt_3()
                                .px_3()
                                .py_2()
                                .rounded(Radii::sm())
                                .border_1()
                                .border_color(colors::error().opacity(0.5))
                                .bg(colors::error().opacity(0.14))
                                .text_size(px(FontSize::SM))
                                .text_color(colors::error())
                                .child(err),
                        )
                    })
                    .when_some(self.status_message.clone(), |el, msg| {
                        el.child(
                            div()
                                .mx_4()
                                .mt_3()
                                .px_3()
                                .py_2()
                                .rounded(Radii::sm())
                                .border_1()
                                .border_color(colors::success().opacity(0.5))
                                .bg(colors::success().opacity(0.14))
                                .text_size(px(FontSize::SM))
                                .text_color(colors::success())
                                .child(msg),
                        )
                    })
                    .child(
                        div()
                            .id("channel-tools-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .p_4()
                            .child(body),
                    ),
            )
            .into_any_element()
    }
}

impl ChannelToolsModal {
    fn render_edit_stream_info(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(inputs) = self.inputs.as_ref() else {
            return div().into_any_element();
        };
        let busy = self.busy;
        let not_loaded = self.stream_info.is_none();
        let not_ready = busy || not_loaded;
        let branded = self.is_branded_content;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field_block(
                "Title",
                Input::new(&inputs.title).into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label("Category"))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&inputs.category)))
                            .child(action_btn(
                                "cat-search-btn",
                                "Search",
                                colors::accent(),
                                busy,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.search_categories_action(cx)
                                }),
                            )),
                    )
                    .when(!self.category_results.is_empty(), |el| {
                        el.child(div().flex().flex_wrap().gap_1().pt_1().children(
                            self.category_results.iter().enumerate().map(|(idx, cat)| {
                                let picked = cat.clone();
                                let selected = self
                                    .picked_category
                                    .as_ref()
                                    .is_some_and(|picked| picked.id == cat.id);
                                div()
                                    .id(("cat-pick", idx))
                                    .role(Role::Button)
                                    .aria_label(cat.name.clone())
                                    .aria_toggled(toggled(selected))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(Radii::sm())
                                    .border_1()
                                    .border_color(if selected {
                                        colors::accent()
                                    } else {
                                        colors::border_subtle()
                                    })
                                    .bg(if selected {
                                        colors::accent().opacity(0.18)
                                    } else {
                                        colors::bg_surface()
                                    })
                                    .text_size(px(FontSize::SM))
                                    .text_color(colors::text_primary())
                                    .on_accessible_activate(cx.listener(
                                        move |this, _ev, window, cx| {
                                            this.picked_category = Some(picked.clone());
                                            if let Some(inputs) = this.inputs.as_ref() {
                                                inputs.category.update(cx, |i, cx| {
                                                    i.set_value(picked.name.clone(), window, cx);
                                                });
                                                // The picked chip goes away with the list.
                                                let field =
                                                    inputs.category.read(cx).focus_handle().clone();
                                                window.focus(&field, cx);
                                            }
                                            this.category_results.clear();
                                            cx.notify();
                                        },
                                    ))
                                    .child(cat.name.clone())
                            }),
                        ))
                    }),
            )
            .child(field_block(
                "Tags (comma separated)",
                Input::new(&inputs.tags).into_any_element(),
            ))
            .child(field_block(
                "Language",
                Input::new(&inputs.language).into_any_element(),
            ))
            .child(
                div()
                    .id("branded-content-toggle")
                    .role(Role::CheckBox)
                    .aria_label("Branded content")
                    .aria_toggled(toggled(branded))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .on_accessible_activate(cx.listener(|this, _ev, _window, cx| {
                        this.is_branded_content = !this.is_branded_content;
                        cx.notify();
                    }))
                    .child(checkbox_box(branded))
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_secondary())
                            .child("Branded content"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pt_2()
                    .child(action_btn(
                        "save-stream-info-btn",
                        if busy && !not_loaded {
                            "Saving…"
                        } else {
                            "Save Stream Info"
                        },
                        colors::accent(),
                        not_ready,
                        cx.listener(|this, _ev, _window, cx| this.save_stream_info_action(cx)),
                    )),
            )
            .child(
                div()
                    .pt_2()
                    .border_t_1()
                    .border_color(colors::border_subtle())
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Run Commercial"))
                    .child(div().flex().flex_wrap().gap_1p5().children(
                        [30u32, 60, 90, 120, 150, 180].into_iter().map(|secs| {
                            action_btn(
                                SharedString::from(format!("commercial-{secs}")),
                                format!("{secs}s"),
                                colors::warning(),
                                not_ready,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.run_commercial_action(secs, cx);
                                }),
                            )
                        }),
                    )),
            )
            .into_any_element()
    }

    fn render_cross_ban(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(inputs) = self.inputs.as_ref() else {
            return div().into_any_element();
        };
        let busy = self.busy;
        let filtered = self.visible_moderated_channels(cx);
        let selected_count = self.selected_channel_ids.len();
        let hidden_count = selected_count
            - filtered
                .iter()
                .filter(|ch| self.selected_channel_ids.contains(&ch.broadcaster_id))
                .count();
        let target = self.cross_target(cx);
        let unban = self.cross_unban_mode;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(action_btn(
                        "cross-mode-ban",
                        "Cross-Ban",
                        if !unban {
                            colors::error()
                        } else {
                            colors::text_muted()
                        },
                        false,
                        cx.listener(|this, _ev, _window, cx| {
                            this.cross_unban_mode = false;
                            cx.notify();
                        }),
                    ))
                    .child(action_btn(
                        "cross-mode-unban",
                        "Cross-Unban",
                        if unban {
                            colors::success()
                        } else {
                            colors::text_muted()
                        },
                        false,
                        cx.listener(|this, _ev, _window, cx| {
                            this.cross_unban_mode = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(field_block(
                "Target username",
                Input::new(&inputs.cross_target).into_any_element(),
            ))
            .when(!unban, |el| {
                el.child(field_block(
                    "Ban reason (optional)",
                    Input::new(&inputs.cross_reason).into_any_element(),
                ))
            })
            .child(field_block(
                "Filter moderated channels",
                Input::new(&inputs.cross_filter).into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_secondary())
                            .child(cross_selection_text(
                                selected_count,
                                self.moderated_channels.len(),
                                hidden_count,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1p5()
                            .child(action_btn(
                                "cross-select-all",
                                "Select all",
                                colors::accent(),
                                false,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.select_visible_channels(cx)
                                }),
                            ))
                            .child(action_btn(
                                "cross-clear-all",
                                "Clear",
                                colors::text_secondary(),
                                false,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.selected_channel_ids.clear();
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .max_h(px(200.0))
                    .id("cross-ban-channels-list")
                    .overflow_y_scroll()
                    .rounded(Radii::sm())
                    .border_1()
                    .border_color(colors::border_subtle())
                    .bg(colors::bg_surface())
                    .p_1p5()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(filtered.is_empty(), |el| {
                        el.child(
                            div()
                                .p_2()
                                .text_size(px(FontSize::SM))
                                .text_color(colors::text_muted())
                                .child(if busy {
                                    "Loading moderated channels…"
                                } else {
                                    "No moderated channels found."
                                }),
                        )
                    })
                    .children(filtered.into_iter().map(|ch| {
                        let id = ch.broadcaster_id.clone();
                        let checked = self.selected_channel_ids.contains(&id);
                        div()
                            .id(SharedString::from(format!("cross-ch-row-{id}")))
                            .role(Role::CheckBox)
                            .aria_label(format!("#{}", ch.broadcaster_login))
                            .aria_toggled(toggled(checked))
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded(Radii::xs())
                            .hover(|s| s.bg(colors::bg_hover()))
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_accessible_activate(cx.listener(move |this, _ev, _window, cx| {
                                if !this.selected_channel_ids.remove(&id) {
                                    this.selected_channel_ids.insert(id.clone());
                                }
                                cx.notify();
                            }))
                            .child(checkbox_box(checked))
                            .child(
                                div()
                                    .text_size(px(FontSize::SM))
                                    .text_color(colors::text_primary())
                                    .child(format!("#{}", ch.broadcaster_login)),
                            )
                    })),
            )
            .child(action_btn(
                "cross-execute-btn",
                if busy && !self.moderated_channels.is_empty() {
                    "Running…".to_string()
                } else {
                    cross_action_label(unban, &target, selected_count)
                },
                if unban {
                    colors::success()
                } else {
                    colors::error()
                },
                busy || target.is_empty() || selected_count == 0,
                cx.listener(|this, _ev, _window, cx| this.execute_cross_ban_action(cx)),
            ))
            .into_any_element()
    }

    fn render_rewards_queue(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_secondary())
                            .child(format!(
                                "{} unfulfilled redemption(s)",
                                self.rewards_queue.len()
                            )),
                    )
                    .child(action_btn(
                        "rewards-refresh",
                        if busy { "Refreshing…" } else { "Refresh" },
                        colors::accent(),
                        busy,
                        cx.listener(|this, _ev, _window, cx| this.load_rewards_queue(cx)),
                    )),
            )
            .when(self.rewards_queue.is_empty(), |el| {
                el.child(
                    div()
                        .p_4()
                        .rounded(Radii::sm())
                        .bg(colors::bg_surface())
                        .text_size(px(FontSize::SM))
                        .text_color(colors::text_muted())
                        .child(if busy {
                            "Loading unfulfilled redemptions…"
                        } else {
                            "No unfulfilled channel point redemptions."
                        }),
                )
            })
            .children(self.rewards_queue.iter().map(|item| {
                let bid = item.broadcaster_id.clone();
                let rid = item.reward_id.clone();
                let red_id = item.redemption_id.clone();
                let bid2 = bid.clone();
                let rid2 = rid.clone();
                let red_id2 = red_id.clone();
                div()
                    .p_2p5()
                    .rounded(Radii::sm())
                    .border_1()
                    .border_color(colors::border_subtle())
                    .bg(colors::bg_surface())
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(colors::text_primary())
                            .child(format!(
                                "{} ({} pts) — {}",
                                item.reward_title, item.reward_cost, item.user_name
                            )),
                    )
                    .when(!item.user_input.trim().is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(px(FontSize::SM))
                                .text_color(colors::text_secondary())
                                .child(item.user_input.clone()),
                        )
                    })
                    .child(
                        div()
                            .pt_1()
                            .flex()
                            .gap_2()
                            .child(action_btn(
                                SharedString::from(format!("redeem-fulfill-{red_id}")),
                                "Fulfill",
                                colors::success(),
                                busy,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.resolve_redemption_action(
                                        bid.clone(),
                                        rid.clone(),
                                        red_id.clone(),
                                        true,
                                        cx,
                                    );
                                }),
                            ))
                            .child(action_btn(
                                SharedString::from(format!("redeem-refund-{red_id2}")),
                                "Refund",
                                colors::warning(),
                                busy,
                                cx.listener(move |this, _ev, _window, cx| {
                                    this.resolve_redemption_action(
                                        bid2.clone(),
                                        rid2.clone(),
                                        red_id2.clone(),
                                        false,
                                        cx,
                                    );
                                }),
                            )),
                    )
            }))
            .into_any_element()
    }

    fn render_create_prediction(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(inputs) = self.inputs.as_ref() else {
            return div().into_any_element();
        };
        let busy = self.busy;
        let duration = self.pred_duration_secs;
        let can_add = inputs.pred_outcomes.len() < 10;
        let can_remove = inputs.pred_outcomes.len() > 2;

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(field_block(
                "Prediction title",
                Input::new(&inputs.pred_title).into_any_element(),
            ))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(field_label("Submission window"))
                    .child(
                        div().flex().flex_wrap().gap_1p5().children(
                            [
                                (30u32, "30s"),
                                (60, "1m"),
                                (120, "2m"),
                                (300, "5m"),
                                (600, "10m"),
                            ]
                            .into_iter()
                            .map(|(secs, label)| {
                                let active = duration == secs;
                                div()
                                    .id(SharedString::from(format!("pred-dur-{secs}")))
                                    .role(Role::Button)
                                    .aria_label(label)
                                    .aria_toggled(toggled(active))
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(Radii::sm())
                                    .border_1()
                                    .border_color(if active {
                                        colors::accent()
                                    } else {
                                        colors::border_subtle()
                                    })
                                    .bg(if active {
                                        colors::accent().opacity(0.18)
                                    } else {
                                        colors::bg_surface()
                                    })
                                    .text_size(px(FontSize::SM))
                                    .text_color(colors::text_primary())
                                    .on_accessible_activate(cx.listener(
                                        move |this, _ev, _window, cx| {
                                            this.pred_duration_secs = secs;
                                            cx.notify();
                                        },
                                    ))
                                    .child(label)
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1p5()
                    .child(field_label("Outcomes (2–10)"))
                    .children(inputs.pred_outcomes.iter().enumerate().map(|(idx, inp)| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .child(div().flex_1().child(Input::new(inp)))
                            .when(can_remove, |el| {
                                el.child(
                                    action_btn(
                                        SharedString::from(format!("pred-rm-{idx}")),
                                        "✕",
                                        colors::text_muted(),
                                        false,
                                        cx.listener(move |this, _ev, _window, cx| {
                                            if let Some(inputs) = this.inputs.as_mut()
                                                && inputs.pred_outcomes.len() > 2
                                                && idx < inputs.pred_outcomes.len()
                                            {
                                                inputs.pred_outcomes.remove(idx);
                                                cx.notify();
                                            }
                                        }),
                                    )
                                    .aria_label(format!("Remove outcome {}", idx + 1)),
                                )
                            })
                    }))
                    .when(can_add, |el| {
                        el.child(action_btn(
                            "pred-add-outcome",
                            "+ Add outcome",
                            colors::accent(),
                            false,
                            cx.listener(|this, _ev, window, cx| {
                                let next_len = this
                                    .inputs
                                    .as_ref()
                                    .map_or(0, |i| i.pred_outcomes.len() + 1);
                                if next_len > 0 && next_len <= 10 {
                                    let placeholder = format!("Outcome {next_len}…");
                                    let next = cx.new(|cx| {
                                        InputState::new(window, cx)
                                            .with_placeholder(placeholder)
                                            .as_tab_stop()
                                    });
                                    if let Some(inputs) = this.inputs.as_mut() {
                                        inputs.pred_outcomes.push(next);
                                    }
                                    cx.notify();
                                }
                            }),
                        ))
                    }),
            )
            .child(action_btn(
                "pred-create-btn",
                if busy {
                    "Creating…"
                } else {
                    "Start Prediction"
                },
                colors::accent(),
                busy,
                cx.listener(|this, _ev, _window, cx| this.create_prediction_action(cx)),
            ))
            .into_any_element()
    }
}

/// The category id to save. Text that is not the picked or loaded category is
/// refused: Twitch takes an id, so it could only be dropped without a word.
fn category_game_id(
    typed: &str,
    picked: Option<&TwitchCategory>,
) -> Result<Option<String>, &'static str> {
    let typed = typed.trim();
    match picked {
        Some(category) if category.name.trim().eq_ignore_ascii_case(typed) => {
            Ok(Some(category.id.clone()))
        }
        None if typed.is_empty() => Ok(None),
        _ => Err("Search for the category and pick it from the results."),
    }
}

fn filter_moderated_channels<'a>(
    channels: &'a [ModeratedChannel],
    filter: &str,
) -> Vec<&'a ModeratedChannel> {
    let filter = filter.trim().to_lowercase();
    channels
        .iter()
        .filter(|channel| {
            filter.is_empty()
                || channel.broadcaster_login.to_lowercase().contains(&filter)
                || channel.broadcaster_name.to_lowercase().contains(&filter)
        })
        .collect()
}

fn cross_selection_text(selected: usize, total: usize, hidden: usize) -> String {
    let mut text = format!("Selected {selected} of {total} moderated channel(s)");
    if hidden > 0 {
        text.push_str(&format!(", {hidden} hidden by the filter"));
    }
    text
}

/// Says who is banned and in how many channels, since the selection can reach
/// past the rows in view.
fn cross_action_label(unban: bool, target: &str, channels: usize) -> String {
    let verb = if unban { "Unban" } else { "Ban" };
    let who = if target.is_empty() {
        "user".to_string()
    } else {
        format!("@{target}")
    };
    let noun = if channels == 1 { "channel" } else { "channels" };
    format!("{verb} {who} in {channels} {noun}")
}

fn field_label(label: &'static str) -> Div {
    div()
        .text_size(px(FontSize::SM))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors::text_secondary())
        .child(label)
}

fn field_block(label: &'static str, field: AnyElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(field_label(label))
        .child(field)
}

fn checkbox_box(checked: bool) -> Div {
    div()
        .size(px(14.0))
        .rounded(Radii::xs())
        .border_1()
        .border_color(if checked {
            colors::accent()
        } else {
            colors::border()
        })
        .bg(if checked {
            colors::accent()
        } else {
            colors::bg_surface()
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(FontSize::SM))
        .text_color(colors::text_primary())
        .child(if checked { "✓" } else { "" })
}

fn toggled(on: bool) -> accesskit::Toggled {
    if on {
        accesskit::Toggled::True
    } else {
        accesskit::Toggled::False
    }
}

fn action_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    accent: Hsla,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let label = label.into();
    let base = div()
        .id(id.into())
        .role(Role::Button)
        .aria_label(label.clone())
        .px_2p5()
        .py_1()
        .rounded(Radii::sm())
        .border_1()
        .border_color(accent.opacity(0.45))
        .bg(accent.opacity(0.14))
        .text_size(px(FontSize::SM))
        .font_weight(FontWeight::MEDIUM)
        .text_color(accent)
        .child(label);
    if disabled {
        base.disabled_tab_stop()
    } else {
        base.cursor_pointer()
            .hover(move |s| s.bg(accent.opacity(0.24)))
            .on_accessible_activate(on_click)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn channel(id: &str, login: &str, name: &str) -> ModeratedChannel {
        ModeratedChannel {
            broadcaster_id: id.to_string(),
            broadcaster_login: login.to_string(),
            broadcaster_name: name.to_string(),
        }
    }

    #[test]
    fn filter_leaves_only_matching_channels() {
        let channels = [
            channel("1", "alpha", "Alpha"),
            channel("2", "beta", "Beta"),
            channel("3", "gamma", "AlphaTwo"),
        ];
        let ids = |filter: &str| -> Vec<&str> {
            filter_moderated_channels(&channels, filter)
                .into_iter()
                .map(|channel| channel.broadcaster_id.as_str())
                .collect()
        };
        assert_eq!(ids(""), ["1", "2", "3"]);
        assert_eq!(ids(" ALPHA "), ["1", "3"]);
        assert!(ids("delta").is_empty());
    }

    #[test]
    fn typed_category_without_a_pick_is_refused() {
        let picked = TwitchCategory {
            id: "509658".to_string(),
            name: "Just Chatting".to_string(),
        };
        assert_eq!(
            category_game_id(" just chatting ", Some(&picked)),
            Ok(Some("509658".to_string()))
        );
        assert_eq!(category_game_id("", None), Ok(None));
        assert!(category_game_id("Chess", Some(&picked)).is_err());
        assert!(category_game_id("", Some(&picked)).is_err());
        assert!(category_game_id("Chess", None).is_err());
    }

    #[test]
    fn cross_ban_button_states_its_reach() {
        assert_eq!(
            cross_action_label(false, "someone", 12),
            "Ban @someone in 12 channels"
        );
        assert_eq!(
            cross_action_label(true, "someone", 1),
            "Unban @someone in 1 channel"
        );
        assert_eq!(cross_action_label(false, "", 0), "Ban user in 0 channels");
        assert_eq!(
            cross_selection_text(5, 9, 2),
            "Selected 5 of 9 moderated channel(s), 2 hidden by the filter"
        );
    }
}
