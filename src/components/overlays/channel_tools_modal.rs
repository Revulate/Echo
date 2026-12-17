//! Channel Tools Modal: Edit Stream Info (+ Commercials), Cross-Ban / Cross-Unban,
//! Custom Rewards Queue, and Prediction Creation — all backed by official Helix APIs.

use std::collections::HashSet;

use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::backend::channel_tools::{
    self, ChannelInfoPatch, EditableChannelInfo, ModeratedChannel, PendingRewardRedemption,
    TwitchCategory,
};
use crate::backend::ui_actions::ChannelToolsRequest;
use crate::components::ui::input::{Input, InputState};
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

#[derive(Default)]
struct PendingInputSync {
    title: Option<String>,
    category: Option<String>,
    tags: Option<String>,
    language: Option<String>,
    cross_target: Option<String>,
    cross_reason: Option<String>,
    clear_prediction: bool,
}

pub struct ChannelToolsModal {
    pub is_open: bool,
    active_tool: ActiveTool,
    channel: String,
    busy: bool,
    status_message: Option<String>,
    error_message: Option<String>,

    inputs: Option<ModalInputs>,
    pending_sync: PendingInputSync,

    // Edit Stream Info state
    stream_info: Option<EditableChannelInfo>,
    selected_game_id: Option<String>,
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
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {
            is_open: false,
            active_tool: ActiveTool::EditStreamInfo,
            channel: String::new(),
            busy: false,
            status_message: None,
            error_message: None,
            inputs: None,
            pending_sync: PendingInputSync::default(),
            stream_info: None,
            selected_game_id: None,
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
                cx.new(|cx| InputState::new(window, cx).with_placeholder(placeholder))
            };
            self.inputs = Some(ModalInputs {
                title: make("Stream title...", window, cx),
                category: make("Search category...", window, cx),
                tags: make("Tags (comma separated)...", window, cx),
                language: make("Language (e.g. en)", window, cx),
                cross_target: make("Target Twitch username...", window, cx),
                cross_reason: make("Reason (optional)...", window, cx),
                cross_filter: make("Filter moderated channels...", window, cx),
                pred_title: make("Prediction question...", window, cx),
                pred_outcomes: vec![
                    make("Outcome 1...", window, cx),
                    make("Outcome 2...", window, cx),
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

    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.is_open = false;
        self.error_message = None;
        self.status_message = None;
        cx.notify();
    }

    pub fn open(&mut self, req: ChannelToolsRequest, cx: &mut Context<Self>) {
        self.is_open = true;
        self.error_message = None;
        self.status_message = None;
        self.busy = false;

        match req {
            ChannelToolsRequest::EditStreamInfo { channel } => {
                self.active_tool = ActiveTool::EditStreamInfo;
                self.channel = channel.trim().trim_start_matches('#').to_string();
                self.category_results.clear();
                self.load_stream_info(cx);
            }
            ChannelToolsRequest::CrossBan { target_user, unban } => {
                self.active_tool = ActiveTool::CrossBan;
                self.cross_unban_mode = unban;
                self.pending_sync.cross_target =
                    Some(target_user.trim().trim_start_matches('@').to_string());
                self.pending_sync.cross_reason = Some(String::new());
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

    fn load_stream_info(&mut self, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        self.busy = true;
        self.error_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::fetch_channel_info(&channel).await);
        });

        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(info) => {
                        modal.pending_sync.title = Some(info.title.clone());
                        modal.pending_sync.category = Some(info.game_name.clone());
                        modal.pending_sync.tags = Some(info.tags.join(", "));
                        modal.pending_sync.language = Some(info.language.clone());
                        modal.selected_game_id =
                            (!info.game_id.is_empty()).then(|| info.game_id.clone());
                        modal.is_branded_content = info.is_branded_content;
                        modal.stream_info = Some(info);
                    }
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn search_categories_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let query = inputs.category.read(cx).value().to_string();
        self.busy = true;
        self.error_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::search_categories(&query).await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(list) => modal.category_results = list,
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn save_stream_info_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let Some(broadcaster_id) = self.stream_info.as_ref().map(|i| i.broadcaster_id.clone())
        else {
            self.error_message = Some("Channel info is not loaded yet.".to_string());
            cx.notify();
            return;
        };
        let patch = ChannelInfoPatch {
            title: inputs.title.read(cx).value().to_string(),
            game_id: self.selected_game_id.clone(),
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
        self.busy = true;
        self.error_message = None;
        self.status_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::update_channel_info(&broadcaster_id, patch).await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(()) => modal.status_message = Some("Stream info updated.".to_string()),
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn run_commercial_action(&mut self, length: u32, cx: &mut Context<Self>) {
        let Some(broadcaster_id) = self.stream_info.as_ref().map(|i| i.broadcaster_id.clone())
        else {
            return;
        };
        self.busy = true;
        self.error_message = None;
        self.status_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::run_commercial(&broadcaster_id, length).await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(msg) => modal.status_message = Some(msg),
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_moderated_channels(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.error_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::fetch_moderated_channels().await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(channels) => {
                        modal.moderated_channels = channels;
                        modal.selected_channel_ids.clear();
                    }
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn execute_cross_ban_action(&mut self, cx: &mut Context<Self>) {
        let Some(inputs) = self.inputs.as_ref() else {
            return;
        };
        let target = inputs.cross_target.read(cx).value().to_string();
        let reason = inputs.cross_reason.read(cx).value().to_string();
        let unban = self.cross_unban_mode;
        let selected: Vec<ModeratedChannel> = self
            .moderated_channels
            .iter()
            .filter(|ch| self.selected_channel_ids.contains(&ch.broadcaster_id))
            .cloned()
            .collect();

        self.busy = true;
        self.error_message = None;
        self.status_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(
                channel_tools::execute_cross_ban(
                    &target,
                    selected,
                    (!reason.trim().is_empty()).then_some(reason),
                    unban,
                )
                .await,
            );
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(summary) => {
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
                    }
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_rewards_queue(&mut self, cx: &mut Context<Self>) {
        let channel = self.channel.clone();
        self.busy = true;
        self.error_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(channel_tools::fetch_custom_rewards_queue(&channel).await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(queue) => modal.rewards_queue = queue,
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn resolve_redemption_action(
        &mut self,
        broadcaster_id: String,
        reward_id: String,
        redemption_id: String,
        fulfill: bool,
        cx: &mut Context<Self>,
    ) {
        self.busy = true;
        self.error_message = None;
        cx.notify();

        let red_id_copy = redemption_id.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx.send(
                channel_tools::update_redemption_status(
                    &broadcaster_id,
                    &reward_id,
                    &redemption_id,
                    fulfill,
                )
                .await,
            );
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(()) => {
                        modal
                            .rewards_queue
                            .retain(|item| item.redemption_id != red_id_copy);
                        modal.status_message = Some(if fulfill {
                            "Redemption marked fulfilled.".to_string()
                        } else {
                            "Redemption refunded.".to_string()
                        });
                    }
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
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

        self.busy = true;
        self.error_message = None;
        self.status_message = None;
        cx.notify();

        let (tx, rx) = tokio::sync::oneshot::channel();
        crate::backend::bridge::get_runtime().spawn(async move {
            let _ = tx
                .send(channel_tools::create_prediction(&channel, &title, outcomes, duration).await);
        });
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.await else {
                return;
            };
            let _ = this.update(cx, |modal, cx| {
                modal.busy = false;
                match result {
                    Ok(msg) => modal.status_message = Some(msg),
                    Err(err) => modal.error_message = Some(err),
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for ChannelToolsModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_open {
            return div().into_any_element();
        }
        self.ensure_inputs(window, cx);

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
            .bg(hsla(0.0, 0.0, 0.0, 0.58))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _ev, _window, cx| {
                    this.close(cx);
                }),
            )
            .child(
                div()
                    .id("channel-tools-card")
                    .w(px(540.0))
                    .max_w(px(560.0))
                    .max_h(px(620.0))
                    .rounded(Radii::lg())
                    .border_1()
                    .border_color(colors::border())
                    .bg(colors::bg_elevated())
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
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
                                    .cursor_pointer()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(Radii::sm())
                                    .hover(|s| s.bg(colors::bg_hover()))
                                    .text_size(px(FontSize::MD))
                                    .text_color(colors::text_muted())
                                    .on_mouse_down(
                                        MouseButton::Left,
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
                                false,
                                cx.listener(|this, _ev, _window, cx| {
                                    this.search_categories_action(cx)
                                }),
                            )),
                    )
                    .when(!self.category_results.is_empty(), |el| {
                        el.child(div().flex().flex_wrap().gap_1().pt_1().children(
                            self.category_results.iter().enumerate().map(|(idx, cat)| {
                                let cat_id = cat.id.clone();
                                let cat_name = cat.name.clone();
                                let selected =
                                    self.selected_game_id.as_deref() == Some(cat.id.as_str());
                                div()
                                    .id(("cat-pick", idx))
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
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _ev, window, cx| {
                                            this.selected_game_id = Some(cat_id.clone());
                                            if let Some(inputs) = this.inputs.as_ref() {
                                                inputs.category.update(cx, |i, cx| {
                                                    i.set_value(cat_name.clone(), window, cx);
                                                });
                                            }
                                            this.category_results.clear();
                                            cx.notify();
                                        }),
                                    )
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
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap_2()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _ev, _window, cx| {
                            this.is_branded_content = !this.is_branded_content;
                            cx.notify();
                        }),
                    )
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
                        if busy {
                            "Saving..."
                        } else {
                            "Save Stream Info"
                        },
                        colors::accent(),
                        busy,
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
                                busy,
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
        let filter = inputs.cross_filter.read(cx).value().to_ascii_lowercase();
        let filtered: Vec<&ModeratedChannel> = self
            .moderated_channels
            .iter()
            .filter(|ch| {
                filter.is_empty()
                    || ch.broadcaster_login.to_ascii_lowercase().contains(&filter)
                    || ch.broadcaster_name.to_ascii_lowercase().contains(&filter)
            })
            .collect();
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
                            .child(format!(
                                "Selected {} of {} moderated channel(s)",
                                self.selected_channel_ids.len(),
                                self.moderated_channels.len()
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
                                    for ch in &this.moderated_channels {
                                        this.selected_channel_ids.insert(ch.broadcaster_id.clone());
                                    }
                                    cx.notify();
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
                                    "Loading moderated channels..."
                                } else {
                                    "No moderated channels found."
                                }),
                        )
                    })
                    .children(filtered.into_iter().enumerate().map(|(idx, ch)| {
                        let id = ch.broadcaster_id.clone();
                        let checked = self.selected_channel_ids.contains(&id);
                        div()
                            .id(("cross-ch-row", idx))
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded(Radii::xs())
                            .hover(|s| s.bg(colors::bg_hover()))
                            .flex()
                            .items_center()
                            .gap_2()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _ev, _window, cx| {
                                    if !this.selected_channel_ids.remove(&id) {
                                        this.selected_channel_ids.insert(id.clone());
                                    }
                                    cx.notify();
                                }),
                            )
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
                if busy {
                    "Running..."
                } else if unban {
                    "Execute Cross-Unban"
                } else {
                    "Execute Cross-Ban"
                },
                if unban {
                    colors::success()
                } else {
                    colors::error()
                },
                busy,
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
                        if busy { "Refreshing..." } else { "Refresh" },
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
                            "Loading unfulfilled redemptions..."
                        } else {
                            "No unfulfilled channel point redemptions."
                        }),
                )
            })
            .children(self.rewards_queue.iter().enumerate().map(|(idx, item)| {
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
                                SharedString::from(format!("redeem-fulfill-{idx}")),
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
                                SharedString::from(format!("redeem-refund-{idx}")),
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
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _ev, _window, cx| {
                                            this.pred_duration_secs = secs;
                                            cx.notify();
                                        }),
                                    )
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
                                el.child(action_btn(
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
                                ))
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
                                    let placeholder = format!("Outcome {next_len}...");
                                    let next = cx.new(|cx| {
                                        InputState::new(window, cx).with_placeholder(placeholder)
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
                    "Creating..."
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

fn action_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    accent: Hsla,
    disabled: bool,
    on_click: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let base = div()
        .id(id.into())
        .px_2p5()
        .py_1()
        .rounded(Radii::sm())
        .border_1()
        .border_color(accent.opacity(0.45))
        .bg(accent.opacity(0.14))
        .text_size(px(FontSize::SM))
        .font_weight(FontWeight::MEDIUM)
        .text_color(accent)
        .child(label.into());
    if disabled {
        base.opacity(0.5)
    } else {
        base.cursor_pointer()
            .hover(move |s| s.bg(accent.opacity(0.24)))
            .on_mouse_down(MouseButton::Left, on_click)
    }
}
