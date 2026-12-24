//! Chat pane rendering for active channel splits.
//!
//! This module handles the UI for rendering a chat pane with messages,
//! header, and optional input area.
#![allow(clippy::too_many_arguments)]

use crate::EchoApp;
use crate::backend::StreamInfo;
use crate::backend::irc::room_state::RoomState;
use crate::components::chat::chat_header_renderer::{PinnedHeaderToggle, main_split_header_height};
use crate::components::chat::composer_host::ComposerWindow;
use crate::components::chat::{ChatHeaderRenderer, ChatInputRenderer};
use crate::components::overlays::{
    clear_global_tooltip, clear_global_tooltip_if_source_in_window, show_text_tooltip,
};
use crate::components::ui::{Button, ButtonExt, ButtonSize, ButtonVariant};
use crate::managers::{OverlayManager, SplitLayoutManager};
use crate::state::{ReplyState, SplitId, is_placeholder};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

use crate::log::RENDER_TRACE_VERBOSE;

/// 14px scroll-map gutter plus an 8px trailing breathing margin. The pin
/// bubble never reaches into this interactive rail.
const PINNED_CHAT_BUBBLE_RIGHT_CLEARANCE_PX: f32 = 22.0;
const PINNED_CHAT_BUBBLE_LEFT_PX: f32 = 8.0;
const PINNED_CHAT_BUBBLE_MAX_WIDTH_PX: f32 = 420.0;
/// Narrower than this the bubble would be little more than its close button.
const PINNED_CHAT_BUBBLE_MIN_WIDTH_PX: f32 = 48.0;
const PINNED_CHAT_BUBBLE_BUTTON_PX: f32 = 24.0;
/// The bubble's border, its body padding and the close button, which is always
/// there.
const PINNED_CHAT_BUBBLE_FIXED_WIDTH_PX: f32 =
    2.0 * Spacing::HAIRLINE + 2.0 * Spacing::SM + PINNED_CHAT_BUBBLE_BUTTON_PX;
/// Room for the `PINNED` label, kept free before the unpin button is offered.
const PINNED_CHAT_BUBBLE_LABEL_WIDTH_PX: f32 = 40.0;
/// The collapsed-header capsule's `Show` and menu segments.
const COLLAPSED_HEADER_CAPSULE_WIDTH_PX: f32 = 60.0;
const COLLAPSED_HEADER_CAPSULE_RIGHT_PX: f32 = 8.0;
/// The capsule's pin segment: a small icon button and its divider.
const COLLAPSED_HEADER_PIN_SEGMENT_WIDTH_PX: f32 =
    ButtonSize::Sm.height() + 2.0 * Spacing::XXS + Spacing::HAIRLINE;
const PINNED_CHAT_BUBBLE_MAX_EXPANDED_HEIGHT_PX: f32 = 180.0;
/// The 28px collapsed pin plus its 2px top inset stays above the message viewport. An expanded pin may
/// intentionally overlay below this retained affordance strip.
pub(crate) const PINNED_CHAT_COLLAPSED_STRIP_HEIGHT_PX: f32 = 30.0;

/// The pinned bubble's maximum width in a split `pane_width` wide, or `None`
/// when the split is too narrow to show it. With the header collapsed the
/// bubble shares its row with the collapsed-header capsule and its pin
/// segment, so it stops short of them. `app.rs` reserves the pinned strip from
/// the same answer.
pub(crate) fn pinned_chat_bubble_max_width(pane_width: f32, header_collapsed: bool) -> Option<f32> {
    let right_clearance = if header_collapsed {
        COLLAPSED_HEADER_CAPSULE_WIDTH_PX
            + COLLAPSED_HEADER_PIN_SEGMENT_WIDTH_PX
            + COLLAPSED_HEADER_CAPSULE_RIGHT_PX
            + Spacing::XS
    } else {
        PINNED_CHAT_BUBBLE_RIGHT_CLEARANCE_PX
    };
    let max_width = (pane_width - PINNED_CHAT_BUBBLE_LEFT_PX - right_clearance)
        .min(PINNED_CHAT_BUBBLE_MAX_WIDTH_PX);
    (max_width >= PINNED_CHAT_BUBBLE_MIN_WIDTH_PX).then_some(max_width)
}

/// The buttons a bubble at most `max_width` wide has room for besides its close
/// button. The bubble clips what does not fit, so the button that hides it here
/// must never be pushed out by the one that unpins for the whole channel.
#[derive(Debug, PartialEq, Eq)]
struct PinnedBubbleButtons {
    expand: bool,
    unpin: bool,
}

impl PinnedBubbleButtons {
    fn for_width(max_width: f32) -> Self {
        let room = max_width - PINNED_CHAT_BUBBLE_FIXED_WIDTH_PX;
        Self {
            expand: room >= PINNED_CHAT_BUBBLE_BUTTON_PX,
            unpin: room >= 2.0 * PINNED_CHAT_BUBBLE_BUTTON_PX + PINNED_CHAT_BUBBLE_LABEL_WIDTH_PX,
        }
    }
}

#[derive(Clone)]
pub struct SplitLeafViewHandles {
    pub app: WeakEntity<EchoApp>,
    pub chat_input_renderer: Entity<ChatInputRenderer>,
    pub chat_header_renderer: Entity<ChatHeaderRenderer>,
    pub overlay_manager: Entity<OverlayManager>,
    pub chat_backend: Entity<crate::state::ChatBackend>,
}

#[derive(Clone)]
pub struct SplitLeafRenderParams {
    pub split_id: SplitId,
    pub channel: String,
    pub path: Vec<usize>,
    pub pane_width: f32,
    pub pane_height: f32,
    pub input_height: f32,
    pub search_height: f32,
    pub highlights_enabled: bool,
    pub show_split_input: bool,
    pub drag_mode: bool,
    pub is_active_split: bool,
    pub stream_info: Option<StreamInfo>,
    pub room_state: Option<RoomState>,
    pub split_settings_open: bool,
    pub compact_split_header: bool,
    pub header_collapsed: bool,
    /// The active tab's split layout is locked, so structure controls hide.
    pub layout_locked: bool,
    pub mod_mode: bool,
    /// Names of the split's own filters, when it has any.
    pub split_filters: Option<SharedString>,
    pub input_focus: FocusHandle,
    pub reply_state: Option<ReplyState>,
}

/// Cheap change key for everything that feeds [`SplitLeafRenderParams`].
///
/// Every field here is either a scalar the parent already has or a version /
/// entity identity, so the parent can decide whether a leaf moved *before*
/// materializing the owned snapshot (stream info clone, room-state lock,
/// channel/path clones). `room_state_version` is global rather than per-channel:
/// a bump for an unrelated channel only costs one extra reconcile, never a
/// missed one.
#[derive(Clone, Copy, PartialEq)]
pub struct SplitLeafParamsGate {
    pub pane_width: f32,
    pub pane_height: f32,
    pub input_height: f32,
    pub search_height: f32,
    pub highlights_enabled: bool,
    pub show_split_input: bool,
    pub drag_mode: bool,
    pub is_active_split: bool,
    pub split_settings_open: bool,
    pub compact_split_header: bool,
    pub header_collapsed: bool,
    pub layout_locked: bool,
    pub mod_mode: bool,
    pub split_filters_hash: u64,
    pub room_state_version: u64,
    pub stream_info_hash: u64,
    /// Whole minutes the stream has been live (0 while offline). The header
    /// prints uptime in minutes, so the retained leaf rebuilds exactly when
    /// that label changes even though the stream info itself did not.
    pub uptime_minutes: i64,
    /// Bumps only when an open channel's cached Twitch pin changes. The pinned
    /// bubble reads the snapshot itself, while this gate keeps the retained
    /// split from staying stale after an async Helix refresh completes.
    pub pinned_chat_version: u64,
    /// Split-local mutation key for a bubble dismissal or unpin reset. This
    /// makes the retained leaf rebuild immediately even though the pin cache
    /// itself has not changed.
    pub pinned_chat_dismissal_version: u64,
    /// Split-local mutation key for the expanded/collapsed pin bubble. This
    /// lets the chevron update a retained leaf immediately without waiting for
    /// a cache refresh.
    pub pinned_chat_expansion_version: u64,
    /// The bubble reads this privacy state while rendering, so retained leaves
    /// must invalidate when streamer mode toggles.
    pub streamer_mode_active: bool,
    pub reply_state_hash: u64,
    pub split_pane_id: Option<EntityId>,
}

/// The [`ReplyState`] fields a leaf renders. Both `reply_state_eq` and
/// `reply_state_gate_hash` go through it, so they cannot drift apart.
fn reply_state_key(state: &ReplyState) -> (&str, &str, &str) {
    (&state.message_id, &state.username, &state.preview)
}

/// The names of a split's own filters as one line, or `None` without any.
pub fn split_filters_label(labels: &[String]) -> Option<SharedString> {
    (!labels.is_empty()).then(|| labels.join(", ").into())
}

/// Change key for the reply state a leaf renders.
pub fn reply_state_gate_hash(state: Option<&ReplyState>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    state.map(reply_state_key).hash(&mut hasher);
    hasher.finish()
}

impl SplitLeafRenderParams {
    fn visible_eq(&self, other: &Self) -> bool {
        self.split_id == other.split_id
            && self.channel == other.channel
            && self.path == other.path
            && (self.pane_width - other.pane_width).abs() <= 0.5
            && (self.pane_height - other.pane_height).abs() <= 0.5
            && (self.input_height - other.input_height).abs() <= 0.5
            && (self.search_height - other.search_height).abs() <= 0.5
            && self.highlights_enabled == other.highlights_enabled
            && self.show_split_input == other.show_split_input
            && self.drag_mode == other.drag_mode
            && self.is_active_split == other.is_active_split
            && self.stream_info == other.stream_info
            && self.room_state == other.room_state
            && self.split_settings_open == other.split_settings_open
            && self.compact_split_header == other.compact_split_header
            && self.header_collapsed == other.header_collapsed
            && self.layout_locked == other.layout_locked
            && self.mod_mode == other.mod_mode
            && self.split_filters == other.split_filters
            && self.input_focus == other.input_focus
            && reply_state_eq(&self.reply_state, &other.reply_state)
    }
}

fn reply_state_eq(a: &Option<ReplyState>, b: &Option<ReplyState>) -> bool {
    a.as_ref().map(reply_state_key) == b.as_ref().map(reply_state_key)
}

/// Retained, SplitId-keyed render boundary for steady-state chat leaves.
///
/// Zed keeps pane contents behind cached retained view entities. Echo keeps
/// transient split affordances in `EchoApp` and renders the expensive chat leaf
/// shell here so parent split-tree refreshes can reuse GPUI prepaint/paint state.
pub struct SplitLeafView {
    handles: SplitLeafViewHandles,
    params: SplitLeafRenderParams,
    gate: SplitLeafParamsGate,
    empty_chat: Option<EmptyChatWatch>,
    _composer_observer: Subscription,
    _search_observer: Subscription,
}

/// What an empty chat pane says while its buffer has no rows yet.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EmptyChatState {
    Joining,
    Loading,
    /// Joined, but recent history is taking longer than a moment.
    LoadingSlow,
    NoMessages,
    /// Joined, and the recent-messages pass never reported back.
    HistoryUnavailable,
    NotFound,
    Suspended,
    /// A Mentions split without any, or whose mentions streamer mode hides.
    NoMentions,
}

/// Fallback for a joined channel whose recent-messages pass never reports
/// back: after this it reads as quiet instead of loading.
const EMPTY_CHAT_LOADING_GRACE: std::time::Duration = std::time::Duration::from_secs(20);
/// After this the pane says the channel is live rather than only "loading".
const EMPTY_CHAT_LOADING_SLOW: std::time::Duration = std::time::Duration::from_secs(3);
const EMPTY_CHAT_RECHECK: std::time::Duration = std::time::Duration::from_millis(500);
const EMPTY_CHAT_RECHECK_MAX: std::time::Duration = std::time::Duration::from_secs(5);
/// A not-found or suspended channel can come back, so it is still rechecked,
/// slowly.
const EMPTY_CHAT_RECHECK_UNAVAILABLE: std::time::Duration = std::time::Duration::from_secs(30);

/// Watches one empty channel buffer until its first row arrives.
struct EmptyChatWatch {
    channel: String,
    state: Option<EmptyChatState>,
    _observer: Option<Subscription>,
    _recheck: Task<()>,
}

fn chat_state_entity(
    handles: &SplitLeafViewHandles,
    channel: &str,
    cx: &App,
) -> Option<Entity<crate::state::ChatState>> {
    handles.chat_backend.read(cx).get_channel(channel)
}

fn empty_chat_state(
    channel: &str,
    chat: Option<&Entity<crate::state::ChatState>>,
    connected_at: &mut Option<std::time::Instant>,
    cx: &App,
) -> Option<EmptyChatState> {
    use crate::backend::twitch_api::{ChannelLookupState, channel_lookup_state};
    if chat.is_some_and(|chat| !chat.read(cx).messages.is_empty()) {
        return None;
    }
    match channel_lookup_state(channel) {
        ChannelLookupState::NotFound => return Some(EmptyChatState::NotFound),
        ChannelLookupState::Suspended => return Some(EmptyChatState::Suspended),
        ChannelLookupState::Unknown | ChannelLookupState::Found => {}
    }
    if !crate::backend::irc::is_channel_join_confirmed(channel) {
        *connected_at = None;
        return Some(EmptyChatState::Joining);
    }
    let elapsed = connected_at
        .get_or_insert_with(std::time::Instant::now)
        .elapsed();
    Some(if crate::backend::irc::is_history_loaded(channel) {
        EmptyChatState::NoMessages
    } else if elapsed >= EMPTY_CHAT_LOADING_GRACE {
        EmptyChatState::HistoryUnavailable
    } else if elapsed >= EMPTY_CHAT_LOADING_SLOW {
        EmptyChatState::LoadingSlow
    } else {
        EmptyChatState::Loading
    })
}

/// Whether an empty-pane status can no longer change without a new message,
/// so its recheck timer can stop.
fn empty_chat_state_settled(channel: &str, state: Option<EmptyChatState>, observed: bool) -> bool {
    match state {
        None => true,
        Some(EmptyChatState::NoMessages) => {
            observed
                && crate::backend::twitch_api::channel_lookup_state(channel)
                    == crate::backend::twitch_api::ChannelLookupState::Found
        }
        Some(
            EmptyChatState::Joining
            | EmptyChatState::Loading
            | EmptyChatState::LoadingSlow
            | EmptyChatState::HistoryUnavailable
            | EmptyChatState::NotFound
            | EmptyChatState::Suspended
            | EmptyChatState::NoMentions,
        ) => false,
    }
}

impl SplitLeafView {
    pub fn new(
        handles: SplitLeafViewHandles,
        gate: SplitLeafParamsGate,
        params: SplitLeafRenderParams,
        cx: &mut Context<Self>,
    ) -> Self {
        // The composer is drawn inside this cached leaf, but its state lives on
        // the shared, view-less `ChatInputRenderer`. Its notifies (history
        // recall, cursor keys, deletes, paste, caret blink) dirty no view, so
        // the leaf must repaint itself or the edit waits for an unrelated redraw.
        let composer_observer = cx.observe(&handles.chat_input_renderer, |view, _, cx| {
            if view.params.show_split_input && view.params.is_active_split {
                cx.notify();
            }
        });
        // The docked search bar is drawn inside this leaf too, and the modal is
        // not a mounted view while docked. `search_height` still holds the
        // previous state when the bar opens or closes, so ask the modal as well.
        let search_modal = handles.overlay_manager.read(cx).search_modal.clone();
        let search_observer = cx.observe(&search_modal, |view, search, cx| {
            if view.params.search_height > 0.0
                || (view.params.is_active_split && search.read(cx).is_docked_open())
            {
                cx.notify();
            }
        });
        let mut view = Self {
            handles,
            params,
            gate,
            empty_chat: None,
            _composer_observer: composer_observer,
            _search_observer: search_observer,
        };
        view.sync_empty_chat_watch(cx);
        view
    }

    /// Clears the empty-pane status when the channel's first rows arrive. Rows
    /// are announced by event only: appending them does not notify observers.
    fn observe_empty_chat(
        chat: &Entity<crate::state::ChatState>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe(chat, |view, chat, _: &crate::state::ChatStateEvent, cx| {
            if !chat.read(cx).messages.is_empty()
                && let Some(watch) = view.empty_chat.take()
                && watch.state.is_some()
            {
                cx.notify();
            }
        })
    }

    fn sync_empty_chat_watch(&mut self, cx: &mut Context<Self>) {
        let channel = self.params.channel.clone();
        if self
            .empty_chat
            .as_ref()
            .is_some_and(|watch| watch.channel == channel)
        {
            return;
        }
        self.empty_chat = None;
        if is_placeholder(&channel) || crate::backend::whispers::is_whispers_channel(&channel) {
            return;
        }
        let chat = chat_state_entity(&self.handles, &channel, cx);
        if echo_core::channel_identity::is_mentions_channel(&channel) {
            self.empty_chat = chat.map(|chat| Self::watch_mentions(channel, &chat, cx));
            return;
        }
        let mut connected_at = None;
        let Some(state) = empty_chat_state(&channel, chat.as_ref(), &mut connected_at, cx) else {
            return;
        };
        let observer = chat.as_ref().map(|chat| Self::observe_empty_chat(chat, cx));
        let recheck_channel = channel.clone();
        let recheck = cx.spawn(async move |this, cx| {
            let mut delay = EMPTY_CHAT_RECHECK;
            loop {
                cx.background_executor().timer(delay).await;
                let keep_watching = this
                    .update(cx, |view, cx| {
                        if view
                            .empty_chat
                            .as_ref()
                            .is_none_or(|watch| watch.channel != recheck_channel)
                        {
                            return false;
                        }
                        let chat = chat_state_entity(&view.handles, &recheck_channel, cx);
                        let next = empty_chat_state(
                            &recheck_channel,
                            chat.as_ref(),
                            &mut connected_at,
                            cx,
                        );
                        let Some(watch) = view.empty_chat.as_mut() else {
                            return false;
                        };
                        if watch._observer.is_none()
                            && let Some(chat) = chat.as_ref()
                        {
                            watch._observer = Some(Self::observe_empty_chat(chat, cx));
                        }
                        if next != watch.state {
                            watch.state = next;
                            delay = EMPTY_CHAT_RECHECK;
                            cx.notify();
                        } else if matches!(
                            next,
                            Some(EmptyChatState::NotFound | EmptyChatState::Suspended)
                        ) {
                            delay = EMPTY_CHAT_RECHECK_UNAVAILABLE;
                        } else {
                            delay = (delay * 2).min(EMPTY_CHAT_RECHECK_MAX);
                        }
                        !empty_chat_state_settled(&recheck_channel, next, watch._observer.is_some())
                    })
                    .unwrap_or(false);
                if !keep_watching {
                    return;
                }
            }
        });
        self.empty_chat = Some(EmptyChatWatch {
            channel,
            state: Some(state),
            _observer: observer,
            _recheck: recheck,
        });
    }

    /// Unlike a channel's rows the mentions can all go again, when they are
    /// cleared or streamer mode hides them, so a Mentions split is watched for
    /// as long as it is shown.
    fn watch_mentions(
        channel: String,
        chat: &Entity<crate::state::ChatState>,
        cx: &mut Context<Self>,
    ) -> EmptyChatWatch {
        let state = |chat: &Entity<crate::state::ChatState>, cx: &App| {
            chat.read(cx)
                .messages
                .is_empty()
                .then_some(EmptyChatState::NoMentions)
        };
        EmptyChatWatch {
            channel,
            state: state(chat, cx),
            _observer: Some(cx.subscribe(
                chat,
                move |view, chat, _: &crate::state::ChatStateEvent, cx| {
                    let next = state(&chat, cx);
                    if let Some(watch) = view.empty_chat.as_mut()
                        && watch.state != next
                    {
                        watch.state = next;
                        cx.notify();
                    }
                },
            )),
            _recheck: Task::ready(()),
        }
    }

    /// Whether the retained snapshot already reflects `gate`, so the parent can
    /// skip building a fresh [`SplitLeafRenderParams`] entirely. Channel and
    /// path are compared against the retained snapshot instead of being hashed
    /// into the gate: both are already borrowed at the call site.
    pub fn gate_matches(&self, gate: &SplitLeafParamsGate, channel: &str, path: &[usize]) -> bool {
        self.gate == *gate && self.params.channel == channel && self.params.path == path
    }

    pub fn update_params(
        &mut self,
        gate: SplitLeafParamsGate,
        params: SplitLeafRenderParams,
        cx: &mut Context<Self>,
    ) {
        let gate_changed = self.gate != gate;
        let resized =
            self.gate.pane_width != gate.pane_width || self.gate.pane_height != gate.pane_height;
        self.gate = gate;
        if self.params.visible_eq(&params) {
            if gate_changed {
                Self::notify_from_parent_draw(resized, cx);
            }
            return;
        }
        self.params = params;
        self.sync_empty_chat_watch(cx);
        Self::notify_from_parent_draw(resized, cx);
    }

    /// The parent calls [`Self::update_params`] while the window draws. A
    /// notify made then marks the leaf dirty for the next frame but schedules
    /// none, so the change would wait for an unrelated redraw; the deferred one
    /// asks for that frame. A resized leaf misses its view cache and already
    /// repaints in the current draw.
    fn notify_from_parent_draw(resized: bool, cx: &mut Context<Self>) {
        cx.notify();
        if !resized {
            let leaf = cx.entity_id();
            cx.defer(move |cx| cx.notify(leaf));
        }
    }
}

impl Render for SplitLeafView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if *RENDER_TRACE_VERBOSE {
            crate::log_perf_render!(
                debug,
                channel = %self.params.channel,
                path = ?self.params.path,
                split_id = %self.params.split_id,
                "split_leaf.render"
            );
        }
        let empty_chat = self.empty_chat.as_ref().and_then(|watch| watch.state);
        render_split_leaf_contents(&self.handles, &self.params, empty_chat, window, cx)
    }
}

fn render_split_leaf_contents<T: 'static>(
    handles: &SplitLeafViewHandles,
    params: &SplitLeafRenderParams,
    empty_chat: Option<EmptyChatState>,
    window: &mut Window,
    cx: &mut Context<T>,
) -> AnyElement {
    let Some(app_entity) = handles.app.upgrade() else {
        return div().size_full().into_any_element();
    };

    let input_height = if params.show_split_input {
        params.input_height
    } else {
        0.0
    };
    let header_height = if params.header_collapsed {
        0.0
    } else {
        main_split_header_height(params.compact_split_header)
    };
    let header_input_height = header_height + params.search_height + input_height;
    let docked_search = if params.search_height > 0.0 {
        let search = handles.overlay_manager.read(cx).search_modal.clone();
        let chat_view = app_entity
            .read(cx)
            .split_chat_view(params.split_id)
            .cloned();
        Some(search.update(cx, |search, cx| {
            search.render_docked(
                &params.channel,
                chat_view.as_ref(),
                params.pane_width,
                handles.app.clone(),
                window,
                cx,
            )
        }))
    } else {
        None
    };
    let split_pane = app_entity
        .read(cx)
        .split_panes
        .get(&params.split_id)
        .cloned();
    let pinned_chat_bubble = render_pinned_chat_bubble(
        &app_entity,
        split_pane.clone(),
        params.split_id,
        &params.channel,
        params.pane_width,
        params.pane_height,
        header_height,
        params.search_height,
        params.header_collapsed,
        cx,
    );
    let pinned_toggle = pinned_header_toggle(
        split_pane,
        &params.channel,
        params.pane_width,
        params.header_collapsed,
        cx,
    );
    let (pinned_header_toggle, pinned_capsule_toggle) = if params.header_collapsed {
        (None, pinned_toggle)
    } else {
        (pinned_toggle, None)
    };
    let pinned_chat_strip_height = if pinned_chat_bubble.is_some() {
        PINNED_CHAT_COLLAPSED_STRIP_HEIGHT_PX
    } else {
        0.0
    };
    let message_list_height =
        (params.pane_height - header_input_height - pinned_chat_strip_height).max(0.0);
    let empty_chat_notice = empty_chat
        .filter(|_| message_list_height > 40.0)
        .map(|state| {
            render_empty_chat_notice(
                &params.channel,
                state,
                header_height + params.search_height + pinned_chat_strip_height,
                message_list_height,
            )
        });

    div()
        .id("chat-pane")
        .w(px(params.pane_width))
        .h(px(params.pane_height))
        .min_h_0()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .relative()
        .when(!params.header_collapsed, |pane| {
            pane.child(div().h(px(header_height)).flex_shrink_0())
        })
        .children(docked_search)
        .when(pinned_chat_strip_height > 0.0, |pane| {
            pane.child(div().h(px(pinned_chat_strip_height)).flex_shrink_0())
        })
        .child(div().flex_1().min_h_0().min_w_0())
        .when(params.show_split_input, |s| {
            let completions = handles.overlay_manager.read(cx).autocomplete.clone();
            let input_elem = handles.chat_input_renderer.update(cx, |renderer, cx| {
                renderer.render(
                    &params.channel,
                    &params.input_focus,
                    params.is_active_split,
                    params.split_id,
                    params.reply_state.clone(),
                    params.room_state.as_ref(),
                    params.pane_width,
                    ComposerWindow::Main(app_entity.clone()),
                    completions,
                    window,
                    cx,
                )
            });
            s.child(input_elem)
        })
        .when(!params.header_collapsed, |pane| {
            pane.child({
                let header = handles
                    .chat_header_renderer
                    .update(cx, |renderer, header_cx| {
                        renderer.render_fast(
                            &params.channel,
                            &params.path,
                            params.pane_width,
                            params.stream_info.as_ref(),
                            false,
                            params.drag_mode,
                            params.split_settings_open,
                            params.compact_split_header,
                            params.is_active_split,
                            params.layout_locked,
                            params.mod_mode,
                            params.split_filters.clone(),
                            pinned_header_toggle,
                            app_entity.clone(),
                            handles.overlay_manager.clone(),
                            header_cx,
                        )
                    });

                div().absolute().top_0().left_0().right_0().child(header)
            })
        })
        .when(params.header_collapsed, |pane| {
            pane.child(collapsed_header_capsule(
                &app_entity,
                &handles.overlay_manager,
                &params.channel,
                &params.path,
                params.split_id,
                params.search_height,
                params.is_active_split,
                pinned_capsule_toggle,
            ))
        })
        .children(empty_chat_notice)
        .children(pinned_chat_bubble)
        .into_any_element()
}

/// Centered status over an empty message list: joining, loading recent
/// messages, a quiet channel, or a channel Twitch doesn't have. It has no
/// listeners, so clicks reach the chat.
fn render_empty_chat_notice(
    channel: &str,
    state: EmptyChatState,
    top: f32,
    height: f32,
) -> AnyElement {
    let (text, hint) = match state {
        EmptyChatState::Joining => (format!("Joining #{channel}\u{2026}"), None),
        EmptyChatState::Loading => ("Loading recent messages\u{2026}".to_string(), None),
        EmptyChatState::LoadingSlow => (
            "Connected \u{2014} waiting for messages\u{2026}".to_string(),
            Some("Recent messages are still loading.".to_string()),
        ),
        EmptyChatState::NoMessages => ("No messages yet".to_string(), None),
        EmptyChatState::HistoryUnavailable => (
            "No messages yet".to_string(),
            Some("Connected. Recent messages could not be loaded.".to_string()),
        ),
        EmptyChatState::NotFound => (
            "Channel not found".to_string(),
            Some(format!("Check that #{channel} is spelled correctly.")),
        ),
        EmptyChatState::Suspended => (
            "Channel suspended".to_string(),
            Some(format!(
                "Twitch has suspended #{channel}. Check the name if you meant another channel."
            )),
        ),
        EmptyChatState::NoMentions
            if crate::backend::streamer_mode::should_hide_mention_content() =>
        {
            ("Mentions are hidden in streamer mode".to_string(), None)
        }
        EmptyChatState::NoMentions => (
            "No mentions yet".to_string(),
            Some("Mentions from every open channel appear here.".to_string()),
        ),
    };
    div()
        .absolute()
        .top(px(top))
        .left_0()
        .right_0()
        .h(px(height))
        .flex()
        .items_center()
        .justify_center()
        .px_4()
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_muted())
                        .text_center()
                        .child(text),
                )
                .children(hint.map(|hint| {
                    div()
                        .text_size(px(FontSize::SM))
                        .text_color(colors::text_muted())
                        .text_center()
                        .child(hint)
                })),
        )
        .into_any_element()
}

/// Resolve the bounded pin cache from the chat-pane lifecycle and render its
/// split-local floating affordance. Header visibility never controls refresh:
/// a collapsed split can reopen with its current pin already cached.
fn render_pinned_chat_bubble<T: 'static>(
    app: &Entity<EchoApp>,
    split_pane: Option<Entity<crate::state::SplitPane>>,
    split_id: SplitId,
    channel: &str,
    pane_width: f32,
    pane_height: f32,
    header_height: f32,
    search_height: f32,
    header_collapsed: bool,
    cx: &mut Context<T>,
) -> Option<AnyElement> {
    if echo_core::channel_identity::is_feed_channel(channel) {
        return None;
    }

    crate::backend::pinned_chat::queue_refresh(channel);
    let pinned = crate::backend::pinned_chat::get_cached(channel);
    let split_pane = split_pane?;

    let Some(pinned) = pinned else {
        split_pane.update(cx, |pane, cx| {
            pane.clear_dismissed_pinned_chat(cx);
            if pane.clear_pinned_chat_expansion() {
                cx.notify();
            }
        });
        return None;
    };

    split_pane.update(cx, |pane, cx| {
        pane.sync_pinned_chat_expansion(
            &pinned.message_id,
            pinned.updated_at.as_deref(),
            &pinned.text,
            cx,
        );
    });

    if split_pane.read(cx).is_pinned_chat_dismissed(
        &pinned.message_id,
        pinned.updated_at.as_deref(),
        &pinned.text,
    ) {
        return None;
    }

    let max_width = pinned_chat_bubble_max_width(pane_width, header_collapsed)?;

    let redact = crate::backend::streamer_mode::is_streamer_mode_active();
    let buttons = PinnedBubbleButtons::for_width(max_width);
    let can_expand = !redact && buttons.expand;
    let expanded = can_expand
        && split_pane.read(cx).is_pinned_chat_expanded(
            &pinned.message_id,
            pinned.updated_at.as_deref(),
            &pinned.text,
        );
    let max_expanded_height = (pane_height - header_height - search_height - 24.0)
        .clamp(32.0, PINNED_CHAT_BUBBLE_MAX_EXPANDED_HEIGHT_PX);
    let visible_label = if redact {
        "Message hidden".to_string()
    } else if pinned.sender_name.is_empty() {
        pinned.text.clone()
    } else if pinned.text.is_empty() {
        pinned.sender_name.clone()
    } else {
        format!("{}: {}", pinned.sender_name, pinned.text)
    };
    let tooltip = if redact {
        "Pinned chat message. Activate to jump to it when it is loaded.".to_string()
    } else if pinned.sender_name.is_empty() {
        format!("Pinned message: {}", pinned.text)
    } else if pinned.text.is_empty() {
        format!("Pinned message from {}", pinned.sender_name)
    } else {
        format!(
            "Pinned message from {}: {}",
            pinned.sender_name, pinned.text
        )
    };
    let accessible_label = if redact || pinned.sender_name.is_empty() {
        "Pinned chat message. Activate to jump to it when it is loaded.".to_string()
    } else {
        format!(
            "Pinned message from {}. Activate to jump to it when it is loaded.",
            pinned.sender_name
        )
    };
    let channel = channel.to_string();
    let message_id = pinned.message_id.clone();
    let updated_at = pinned.updated_at.clone();
    let text = pinned.text.clone();
    let jump_channel = channel.clone();
    let jump_message_id = message_id.clone();
    let bubble_tooltip_source = format!("pinned-chat-bubble-{}", split_id.as_u64());
    let close_tooltip_source = format!("{}-close", bubble_tooltip_source);
    let expansion_tooltip_source = format!("{}-expand", bubble_tooltip_source);
    let bubble_tooltip_source_for_hover = bubble_tooltip_source.clone();
    let close_tooltip_source_for_hover = close_tooltip_source.clone();
    let expansion_tooltip_source_for_hover = expansion_tooltip_source.clone();
    let tooltip_for_hover = tooltip.clone();
    let split_pane_for_close = split_pane.clone();
    let split_pane_for_expansion = split_pane.clone();
    let app_for_dismiss = app.clone();
    let app_for_expansion = app.clone();
    let expansion_message_id = message_id.clone();
    let expansion_updated_at = updated_at.clone();
    let expansion_text = text.clone();
    let expansion_action_label = if expanded {
        "Collapse pinned message"
    } else {
        "Show full pinned message"
    };
    let expansion_action_label_for_hover = expansion_action_label.to_string();
    let unpin_button = (buttons.unpin && crate::backend::irc::can_moderate_channel(&channel))
        .then(|| unpin_bubble_button(split_id, channel.clone(), message_id.clone()));

    Some(
        div()
            .id(("pinned-chat-bubble", split_id.as_u64()))
            .absolute()
            .top(px(header_height + search_height + 2.0))
            .left(px(PINNED_CHAT_BUBBLE_LEFT_PX))
            .max_w(px(max_width))
            .min_w_0()
            .flex()
            .when(expanded, |bubble| {
                bubble
                    .max_h(px(max_expanded_height))
                    .items_start()
                    .overflow_hidden()
            })
            .when(!expanded, |bubble| {
                bubble.h(px(28.0)).items_center().overflow_hidden()
            })
            .overflow_hidden()
            .rounded(Radii::sm())
            .bg(colors::bg_elevated())
            .border_1()
            .border_color(colors::border_subtle())
            .child(
                div()
                    .id(("pinned-chat-bubble-body", split_id.as_u64()))
                    .when(!expanded, |body| body.h_full())
                    .min_h_0()
                    .min_w_0()
                    .flex_1()
                    .px(px(Spacing::SM))
                    .flex()
                    .gap(px(Spacing::XS_PLUS))
                    .when(expanded, |body| {
                        body.py(px(Spacing::SM)).items_start().overflow_y_scroll()
                    })
                    .when(!expanded, |body| body.items_center())
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(accessible_label)
                    .on_activate(move |_event, _window, cx| {
                        cx.stop_propagation();
                        crate::backend::push_ui_action(
                            crate::backend::UiAction::JumpToMessageInSplit {
                                split_id,
                                channel: jump_channel.clone(),
                                message_id: jump_message_id.clone(),
                            },
                        );
                    })
                    .on_hover(move |hovered, window, _app| {
                        if *hovered {
                            show_text_tooltip(
                                window.window_handle(),
                                bubble_tooltip_source_for_hover.clone(),
                                tooltip_for_hover.clone(),
                                window.mouse_position(),
                            );
                        } else {
                            clear_global_tooltip_if_source_in_window(
                                window.window_handle(),
                                &bubble_tooltip_source_for_hover,
                            );
                        }
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(FontSize::XS))
                            .text_color(colors::text_muted())
                            .child("PINNED"),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_secondary())
                            .when(expanded, |text| text.whitespace_normal())
                            .when(!expanded, |text| text.truncate().whitespace_nowrap())
                            .child(visible_label),
                    ),
            )
            .children(unpin_button)
            .when(can_expand, move |bubble| {
                bubble.child(
                    div()
                        .id(("pinned-chat-bubble-expand", split_id.as_u64()))
                        .size(px(PINNED_CHAT_BUBBLE_BUTTON_PX))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .role(Role::Button)
                        .aria_label(expansion_action_label)
                        .hover(|style| style.bg(colors::bg_hover()))
                        .on_activate(move |_event, _window, cx| {
                            cx.stop_propagation();
                            clear_global_tooltip();
                            split_pane_for_expansion.update(cx, |pane, pane_cx| {
                                pane.toggle_pinned_chat_expansion(
                                    &expansion_message_id,
                                    expansion_updated_at.as_deref(),
                                    &expansion_text,
                                    pane_cx,
                                );
                            });
                            app_for_expansion.update(cx, |_app, app_cx| app_cx.notify());
                        })
                        .on_hover(move |hovered, window, _app| {
                            if *hovered {
                                show_text_tooltip(
                                    window.window_handle(),
                                    expansion_tooltip_source_for_hover.clone(),
                                    expansion_action_label_for_hover.clone(),
                                    window.mouse_position(),
                                );
                            } else {
                                clear_global_tooltip_if_source_in_window(
                                    window.window_handle(),
                                    &expansion_tooltip_source_for_hover,
                                );
                            }
                        })
                        .child(
                            svg()
                                .path(if expanded {
                                    "icons/chevron-up.svg"
                                } else {
                                    "icons/chevron-down.svg"
                                })
                                .size(px(14.0))
                                .text_color(colors::text_muted()),
                        ),
                )
            })
            .child(
                div()
                    .id(("pinned-chat-bubble-close", split_id.as_u64()))
                    .size(px(PINNED_CHAT_BUBBLE_BUTTON_PX))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label("Hide pinned message")
                    .hover(|style| style.bg(colors::bg_hover()))
                    .on_activate(move |_event, _window, cx| {
                        cx.stop_propagation();
                        clear_global_tooltip();
                        split_pane_for_close.update(cx, |pane, pane_cx| {
                            pane.dismiss_pinned_chat(
                                &message_id,
                                updated_at.as_deref(),
                                &text,
                                pane_cx,
                            );
                        });
                        app_for_dismiss.update(cx, |_app, app_cx| app_cx.notify());
                    })
                    .on_hover(move |hovered, window, _app| {
                        if *hovered {
                            show_text_tooltip(
                                window.window_handle(),
                                close_tooltip_source_for_hover.clone(),
                                "Hide pinned message".to_string(),
                                window.mouse_position(),
                            );
                        } else {
                            clear_global_tooltip_if_source_in_window(
                                window.window_handle(),
                                &close_tooltip_source_for_hover,
                            );
                        }
                    })
                    .child(
                        div()
                            .text_size(px(FontSize::XL))
                            .text_color(colors::text_muted())
                            .child(crate::icons::CLOSE_GLYPH),
                    ),
            )
            .into_any_element(),
    )
}

/// The bubble's control that removes the pin for the whole channel, unlike the
/// close button beside it, which hides the bubble in this split only.
fn unpin_bubble_button(split_id: SplitId, channel: String, message_id: String) -> AnyElement {
    const LABEL: &str = "Unpin for everyone";
    let tooltip_source = format!("pinned-chat-bubble-{}-unpin", split_id.as_u64());
    div()
        .id(("pinned-chat-bubble-unpin", split_id.as_u64()))
        .size(px(PINNED_CHAT_BUBBLE_BUTTON_PX))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .role(Role::Button)
        .aria_label(LABEL)
        .hover(|style| style.bg(colors::bg_hover()))
        .on_activate(move |_event, _window, cx| {
            cx.stop_propagation();
            clear_global_tooltip();
            crate::backend::unpin_message(&channel, &message_id);
        })
        .on_hover(move |hovered, window, _app| {
            if *hovered {
                show_text_tooltip(
                    window.window_handle(),
                    tooltip_source.clone(),
                    LABEL.to_string(),
                    window.mouse_position(),
                );
            } else {
                clear_global_tooltip_if_source_in_window(window.window_handle(), &tooltip_source);
            }
        })
        .child(
            svg()
                .path("icons/pin-off.svg")
                .size(px(14.0))
                .text_color(colors::text_muted()),
        )
        .into_any_element()
}

/// The pin toggle for this split's header (or, while the header is collapsed,
/// its capsule), when the channel has a cached pin. Call after
/// [`render_pinned_chat_bubble`], which forgets a stale dismissal once Twitch
/// reports no pin.
fn pinned_header_toggle<T: 'static>(
    split_pane: Option<Entity<crate::state::SplitPane>>,
    channel: &str,
    pane_width: f32,
    header_collapsed: bool,
    cx: &Context<T>,
) -> Option<PinnedHeaderToggle> {
    if echo_core::channel_identity::is_feed_channel(channel)
        || is_placeholder(channel)
        || crate::backend::browser_watching::is_watching_channel(channel)
    {
        return None;
    }
    let split_pane = split_pane?;
    let message = crate::backend::pinned_chat::get_cached(channel)?;
    let dismissed = split_pane.read(cx).is_pinned_chat_dismissed(
        &message.message_id,
        message.updated_at.as_deref(),
        &message.text,
    );
    Some(PinnedHeaderToggle {
        split_pane,
        message,
        dismissed,
        bubble_fits: pinned_chat_bubble_max_width(pane_width, header_collapsed).is_some(),
    })
}

/// A small, always-reachable control for a leaf whose full channel header is
/// hidden. It is deliberately absolute: it takes no chat viewport space of its
/// own (a shown pinned bubble reserves the strip it shares with the capsule)
/// and it never forwards a click to the composer/send path.
///
/// `search_height` is the reserved height of the docked search row (the same
/// value used to size that row). When the header is collapsed the docked search
/// occupies the top of the pane, so the capsule is pushed down by that amount to
/// sit at the top-right of the chat area instead of overlapping the search bar.
pub(crate) fn render_collapsed_header_capsule<T: 'static>(
    app: &Entity<EchoApp>,
    overlay_manager: &Entity<OverlayManager>,
    channel: &str,
    path: &[usize],
    split_id: SplitId,
    search_height: f32,
    is_active: bool,
    _cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    collapsed_header_capsule(
        app,
        overlay_manager,
        channel,
        path,
        split_id,
        search_height,
        is_active,
        None,
    )
}

/// [`render_collapsed_header_capsule`] for a channel split. While the channel
/// has a pin, a pin toggle sits between `Show` and the menu: the collapsed
/// header's stand-in for the title bar's pin button.
fn collapsed_header_capsule(
    app: &Entity<EchoApp>,
    overlay_manager: &Entity<OverlayManager>,
    channel: &str,
    path: &[usize],
    split_id: SplitId,
    search_height: f32,
    is_active: bool,
    pinned: Option<PinnedHeaderToggle>,
) -> Stateful<Div> {
    let capsule_width = COLLAPSED_HEADER_CAPSULE_WIDTH_PX
        + if pinned.is_some() {
            COLLAPSED_HEADER_PIN_SEGMENT_WIDTH_PX
        } else {
            0.0
        };
    let pin_tooltip = format!("collapsed-header-pin-{}", split_id.as_u64());
    let app_for_pin = app.clone();
    let path_key = SplitLayoutManager::path_key(path);
    let path: std::sync::Arc<[usize]> = path.into();
    let restore_path = path.clone();
    let menu_path = path;
    let app_for_restore = app.clone();
    let app_for_menu = app.clone();
    let overlay_for_menu = overlay_manager.clone();
    let channel: std::sync::Arc<str> = channel.into();
    let menu_channel = channel.clone();
    let restore_tooltip = format!("collapsed-header-restore-{}", split_id.as_u64());
    let menu_tooltip = format!("collapsed-header-actions-{}", split_id.as_u64());

    div()
        .id(("collapsed-header-capsule", split_id.as_u64()))
        .absolute()
        .top(px(search_height + 6.0))
        .right(px(COLLAPSED_HEADER_CAPSULE_RIGHT_PX))
        .h(px(28.0))
        .w(px(capsule_width))
        .flex()
        .items_center()
        .overflow_hidden()
        .rounded(Radii::full())
        .bg(colors::bg_elevated())
        .border_1()
        .border_color(if is_active {
            colors::active_split_outline(colors::bg_elevated())
        } else {
            colors::border()
        })
        .shadow_sm()
        .child(
            div()
                .id(("restore-split-header", split_id.as_u64()))
                .h_full()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .role(Role::Button)
                .aria_label("Show header")
                .hover(|style| style.bg(colors::bg_hover()))
                .on_accessible_activate(move |_event, _window, cx| {
                    clear_global_tooltip();
                    app_for_restore.update(cx, |app, app_cx| {
                        app.set_split_header_collapsed(restore_path.to_vec(), false, app_cx);
                    });
                    cx.stop_propagation();
                })
                .on_hover({
                    let source = restore_tooltip.clone();
                    move |hovered, window, _app| {
                        if *hovered {
                            show_text_tooltip(
                                window.window_handle(),
                                source.clone(),
                                "Show header".to_string(),
                                window.mouse_position(),
                            );
                        } else {
                            clear_global_tooltip_if_source_in_window(
                                window.window_handle(),
                                &source,
                            );
                        }
                    }
                })
                .child(
                    div()
                        .text_size(px(FontSize::XS))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Show"),
                ),
        )
        .when_some(pinned, |capsule, pinned| {
            let tooltip = pinned.tooltip();
            let shown = pinned.shown();
            capsule.child(
                div()
                    .h_full()
                    .w(px(COLLAPSED_HEADER_PIN_SEGMENT_WIDTH_PX))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_l_1()
                    .border_color(colors::border_subtle())
                    .child(
                        Button::icon_only(
                            ("collapsed-header-pin", split_id.as_u64()),
                            "icons/pin.svg",
                            pinned.label(),
                        )
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .surface(colors::bg_elevated())
                        .text_color(if shown {
                            colors::text_secondary()
                        } else {
                            colors::accent_text()
                        })
                        .toggled(shown)
                        .on_accessible_activate(move |_event, _window, cx| {
                            clear_global_tooltip();
                            pinned.toggle(cx);
                            app_for_pin.update(cx, |_app, app_cx| app_cx.notify());
                            cx.stop_propagation();
                        })
                        .on_hover(move |hovered, window, _app| {
                            if *hovered {
                                show_text_tooltip(
                                    window.window_handle(),
                                    pin_tooltip.clone(),
                                    tooltip.clone(),
                                    window.mouse_position(),
                                );
                            } else {
                                clear_global_tooltip_if_source_in_window(
                                    window.window_handle(),
                                    &pin_tooltip,
                                );
                            }
                        }),
                    ),
            )
        })
        .child(
            div()
                .id(("collapsed-header-actions", split_id.as_u64()))
                .h_full()
                .w(px(24.0))
                .flex()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(colors::border_subtle())
                .cursor_pointer()
                .role(Role::Button)
                .aria_label("Split actions")
                .hover(|style| style.bg(colors::bg_hover()))
                .on_accessible_activate(move |_event, _window, cx| {
                    clear_global_tooltip();
                    app_for_menu.update(cx, |app, app_cx| {
                        app.set_active_split(menu_path.to_vec(), app_cx);
                    });
                    overlay_for_menu.update(cx, |overlays, _| {
                        overlays.toggle_split_settings(path_key.clone(), menu_channel.to_string());
                    });
                    app_for_menu.update(cx, |_, app_cx| app_cx.notify());
                    cx.stop_propagation();
                })
                .on_hover({
                    let source = menu_tooltip.clone();
                    move |hovered, window, _app| {
                        if *hovered {
                            show_text_tooltip(
                                window.window_handle(),
                                source.clone(),
                                "Split actions".to_string(),
                                window.mouse_position(),
                            );
                        } else {
                            clear_global_tooltip_if_source_in_window(
                                window.window_handle(),
                                &source,
                            );
                        }
                    }
                })
                .child(div().text_size(px(FontSize::MD)).child("⋯")),
        )
}

/// Render a chat pane for a given channel.
///
/// This includes the header, message list, and optional input area.
pub fn render_chat_pane(
    app: &mut EchoApp,
    channel: &str,
    path: Vec<usize>,
    available_width: f32,
    available_height: f32,
    highlights_enabled: bool,
    header_collapsed: bool,
    window: &mut Window,
    cx: &mut Context<EchoApp>,
) -> AnyElement {
    let pane_width = available_width.max(0.0);
    let pane_height = available_height.max(0.0);

    if is_placeholder(channel) {
        return crate::components::splits::render_placeholder_pane(
            app,
            path,
            pane_width,
            pane_height,
            window,
            cx,
        );
    }

    let stream_info = app
        .app_state
        .read(cx)
        .stream_info
        .get(channel)
        .cloned()
        .flatten();
    let show_timestamp = crate::backend::settings::should_show_message_timestamps(
        stream_info.as_ref().is_some_and(|info| info.is_live),
    );

    let _channel_key = channel;

    let path_key = SplitLayoutManager::path_key(&path);
    let room_state = crate::backend::irc::room_state::get_room_state(channel);

    let (show_split_input, is_active, drag_mode) = {
        let split_layout = app.split_layout.read(cx);
        (
            !split_layout.is_unified_input_mode() && crate::app::has_split_input(channel),
            split_layout.get_active_split_path() == path,
            split_layout.is_drag_mode_active(),
        )
    };

    let Some(split_id) = app
        .app_state
        .read(cx)
        .active_tab()
        .layout
        .split_id_at_path(&path)
    else {
        return div().flex_1().min_h_0().min_w_0().into_any_element();
    };

    let (input_focus, reply_state) = app
        .split_panes
        .get(&split_id)
        .map(|pane| {
            let pane_data = pane.read(cx);
            (pane_data.focus_handle.clone(), pane_data.reply_to.clone())
        })
        .unwrap_or_else(|| (app.input_focus.clone(), None));

    let input_height = if show_split_input {
        app.chat_input_renderer
            .read(cx)
            .input_surface_metrics_for_split(split_id, reply_state.is_some())
            .total_height
    } else {
        0.0
    };
    let compact_split_header = crate::backend::settings::get_compact_split_header();
    let header_height = if header_collapsed {
        0.0
    } else {
        main_split_header_height(compact_split_header)
    };
    let search = app.overlay_manager.read(cx).search_modal.clone();
    let search_height = if is_active && search.read(cx).is_docked_open() {
        crate::components::overlays::DOCKED_SEARCH_HEIGHT
    } else {
        0.0
    };
    let header_input_height = header_height + search_height + input_height;
    let docked_search = if search_height > 0.0 {
        let owner = cx.entity().downgrade();
        let chat_view = app.split_chat_view(split_id).cloned();
        Some(search.update(cx, |search, cx| {
            search.render_docked(channel, chat_view.as_ref(), pane_width, owner, window, cx)
        }))
    } else {
        None
    };
    let pinned_chat_bubble = render_pinned_chat_bubble(
        &cx.entity(),
        app.split_panes.get(&split_id).cloned(),
        split_id,
        channel,
        pane_width,
        pane_height,
        header_height,
        search_height,
        header_collapsed,
        cx,
    );
    let pinned_toggle = pinned_header_toggle(
        app.split_panes.get(&split_id).cloned(),
        channel,
        pane_width,
        header_collapsed,
        cx,
    );
    let (pinned_header_toggle, pinned_capsule_toggle) = if header_collapsed {
        (None, pinned_toggle)
    } else {
        (pinned_toggle, None)
    };
    let pinned_chat_strip_height = if pinned_chat_bubble.is_some() {
        PINNED_CHAT_COLLAPSED_STRIP_HEIGHT_PX
    } else {
        0.0
    };
    let message_list_height =
        (pane_height - header_input_height - pinned_chat_strip_height).max(0.0);

    let click_path = path.clone();
    let click_split_id = split_id;

    div()
        .id("chat-pane")
        .w(px(pane_width))
        .h(px(pane_height))
        .min_h_0()
        .min_w_0()
        .flex_shrink_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .relative()
        .bg(colors::bg_void())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _event: &MouseDownEvent, window, cx| {
                this.set_active_split(click_path.clone(), cx);

                if let Some(pane) = this.split_panes.get(&click_split_id) {
                    let focus_handle = pane.read(cx).focus_handle.clone();
                    window.focus(&focus_handle, cx);
                }
            }),
        )
        .when(!header_collapsed, |pane| {
            pane.child(div().h(px(header_height)).flex_shrink_0())
        })
        .children(docked_search)
        .when(pinned_chat_strip_height > 0.0, |pane| {
            pane.child(div().h(px(pinned_chat_strip_height)).flex_shrink_0())
        })
        .child({
            if pane_width > 1.0 && message_list_height > 1.0 {
                let chat_view = app.get_or_create_chat_view(split_id, channel, pane_width, cx);
                chat_view.update(cx, |view, cx| {
                    view.update_render_params(
                        pane_width,
                        message_list_height,
                        highlights_enabled,
                        show_timestamp,
                        is_active,
                        cx,
                    );
                });

                if *RENDER_TRACE_VERBOSE {
                    crate::log_perf_render!(
                        debug,
                        channel = %channel,
                        path = ?path,
                        cached = true,
                        uncached_refresh = false,
                        dirty_reasons = "owned_by_chat_view",
                        dirty = false,
                        "chat_pane.render_chat_view"
                    );
                }
                let chat_view_element = AnyView::from(chat_view)
                    .cached(StyleRefinement::default().size_full())
                    .into_any_element();

                div()
                    .w_full()
                    .h(px(message_list_height))
                    .min_h_0()
                    .min_w_0()
                    .flex_shrink_0()
                    .relative()
                    .child(chat_view_element)
                    .into_any_element()
            } else {
                div().flex_1().min_h_0().min_w_0().into_any_element()
            }
        })
        .when(show_split_input, |s| {
            let host = ComposerWindow::Main(cx.entity());
            let completions = app.overlay_manager.read(cx).autocomplete.clone();
            let pane_width = app.split_layout.read(cx).pane_width_for_path(&path);

            let input_elem = app.chat_input_renderer.update(cx, |renderer, cx| {
                renderer.render(
                    channel,
                    &input_focus,
                    is_active,
                    split_id,
                    reply_state,
                    room_state.as_ref(),
                    pane_width,
                    host,
                    completions,
                    window,
                    cx,
                )
            });
            s.child(input_elem)
        })
        .when(!header_collapsed, |pane| {
            pane.child({
                let settings_open = app
                    .overlay_manager
                    .read(cx)
                    .is_split_settings_open(path_key);
                let overlay_mgr = app.overlay_manager.clone();
                let app_entity = cx.entity().clone();
                let layout_locked = app.app_state.read(cx).active_tab().is_locked;
                let mod_mode = app.split_mod_mode(split_id, cx);
                let split_filters = app
                    .split_chat_view(split_id)
                    .and_then(|view| split_filters_label(view.read(cx).split_filter_labels()));

                let header = app.chat_header_renderer.update(cx, |renderer, header_cx| {
                    renderer.render_fast(
                        channel,
                        &path,
                        pane_width,
                        stream_info.as_ref(),
                        false,
                        drag_mode,
                        settings_open,
                        compact_split_header,
                        is_active,
                        layout_locked,
                        mod_mode,
                        split_filters,
                        pinned_header_toggle,
                        app_entity,
                        overlay_mgr,
                        header_cx,
                    )
                });

                div().absolute().top_0().left_0().right_0().child(header)
            })
        })
        .when(header_collapsed, |pane| {
            pane.child(collapsed_header_capsule(
                &cx.entity(),
                &app.overlay_manager,
                channel,
                &path,
                split_id,
                search_height,
                is_active,
                pinned_capsule_toggle,
            ))
        })
        .children(pinned_chat_bubble)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn a_narrow_pinned_bubble_drops_unpin_first_and_never_clips_its_buttons() {
        for pane_width in 100..=700 {
            for header_collapsed in [false, true] {
                let Some(max_width) =
                    pinned_chat_bubble_max_width(pane_width as f32, header_collapsed)
                else {
                    continue;
                };
                let buttons = PinnedBubbleButtons::for_width(max_width);
                let extra = usize::from(buttons.expand) + usize::from(buttons.unpin);
                assert!(
                    PINNED_CHAT_BUBBLE_FIXED_WIDTH_PX + extra as f32 * PINNED_CHAT_BUBBLE_BUTTON_PX
                        <= max_width,
                    "{pane_width} px split, collapsed header: {header_collapsed}"
                );
                assert!(buttons.expand || !buttons.unpin);
            }
        }

        let buttons_in = |pane_width| {
            PinnedBubbleButtons::for_width(
                pinned_chat_bubble_max_width(pane_width, true).expect("the bubble fits"),
            )
        };
        let close_only = PinnedBubbleButtons {
            expand: false,
            unpin: false,
        };
        assert_eq!(buttons_in(170.0), close_only);
        assert!(buttons_in(300.0).unpin);
    }
}
