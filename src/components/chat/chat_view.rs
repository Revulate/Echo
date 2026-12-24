//! `ChatView`, the entity that renders one chat split: it owns the split's
//! `CanvasMessageList` and keeps it in sync with the channel's `ChatState`.

use crate::backend::ChatMessage;
use crate::backend::split_filters::SplitFilter;
use crate::components::chat::canvas_renderer::CanvasMessageList;
use crate::components::chat::scroll_map::{
    SCROLL_MAP_GUTTER_WIDTH, ScrollMapViewport, ScrollMarkerCache, render_scroll_map_from_markers,
};
use crate::state::{AppState, ChatState, ChatStateEvent, RowRemoval, SplitId};
use echo_core::filtered_rows::{FilteredRows, RemovedRows};
use echo_core::reveal_pacer::RevealPacer;
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::sync::Arc;

use crate::log::RENDER_TRACE_VERBOSE;
use crate::theme::colors;
use crate::theme::tokens::FontSize;

#[inline]
fn canvas_message_width(pane_width: f32) -> f32 {
    (pane_width - SCROLL_MAP_GUTTER_WIDTH).max(1.0)
}

#[derive(Clone, Copy, Debug)]
pub enum ChatViewDirtyReason {
    Initial,
    ChatStateEvent,
    DecorationEvent,
    RenderParams,
    CanvasStateSync,
    ManualScroll,
    SearchJump,
    SearchMarkers,
    ScrollMapJump,
}

impl ChatViewDirtyReason {
    const ALL: [Self; 9] = [
        Self::Initial,
        Self::ChatStateEvent,
        Self::DecorationEvent,
        Self::RenderParams,
        Self::CanvasStateSync,
        Self::ManualScroll,
        Self::SearchJump,
        Self::SearchMarkers,
        Self::ScrollMapJump,
    ];

    fn bit(self) -> u16 {
        1 << self as u16
    }

    fn label(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::ChatStateEvent => "chat_state_event",
            Self::DecorationEvent => "decoration_event",
            Self::RenderParams => "render_params",
            Self::CanvasStateSync => "canvas_state_sync",
            Self::ManualScroll => "manual_scroll",
            Self::SearchJump => "search_jump",
            Self::SearchMarkers => "search_markers",
            Self::ScrollMapJump => "scroll_map_jump",
        }
    }
}

/// The set of reasons a chat view was marked dirty since the last render.
#[derive(Clone, Copy, Debug, Default)]
pub struct ChatViewDirtyReasons(u16);

impl ChatViewDirtyReasons {
    fn insert(&mut self, reason: ChatViewDirtyReason) {
        self.0 |= reason.bit();
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The single reason's label, `"none"`, or `"multiple"`.
    pub fn labels(self) -> &'static str {
        if self.0 == 0 {
            return "none";
        }
        ChatViewDirtyReason::ALL
            .iter()
            .find(|reason| reason.bit() == self.0)
            .map_or("multiple", |reason| reason.label())
    }
}

/// The first `visible` messages of `source`, kept so repeated paced syncs of
/// the same snapshot reuse one prefix list.
struct RevealedPrefix {
    source: Arc<Vec<Arc<ChatMessage>>>,
    visible: usize,
    prefix: Arc<Vec<Arc<ChatMessage>>>,
}

/// A split's own filters and the rows it shows through them.
struct SplitFilterRows {
    filter: Arc<SplitFilter>,
    rows: FilteredRows,
    /// Something the filters read changed without the rows changing.
    retest: bool,
    /// The blocked users the rows the channel dropped were last pruned by.
    blocked: Option<crate::backend::blocked_users::BlockedVisibilityPolicy>,
}

impl SplitFilterRows {
    fn new(filter: Arc<SplitFilter>) -> Self {
        Self {
            filter,
            rows: FilteredRows::new(crate::state::message_retention::active_channel_capacity()),
            retest: false,
            blocked: None,
        }
    }

    fn show(
        &mut self,
        channel: &str,
        messages: &Arc<Vec<Arc<ChatMessage>>>,
    ) -> Arc<Vec<Arc<ChatMessage>>> {
        let filter = Arc::clone(&self.filter);
        let mut shows = |message: &ChatMessage| filter.shows(message);
        if std::mem::take(&mut self.retest) {
            self.rows.retest(&mut shows);
        }
        let striped = crate::backend::settings::get_alternate_message_backgrounds();
        let shown = self.rows.sync(messages, striped, &mut shows);
        if self.rows.keeps_rows() && self.prune_blocked(channel) {
            return self.rows.sync(messages, striped, &mut shows);
        }
        shown
    }

    /// The channel's buffer is pruned when the blocked users change; rows only
    /// this split still has are pruned here. Returns whether any were tested.
    fn prune_blocked(&mut self, channel: &str) -> bool {
        let policy = crate::backend::blocked_users::visibility_policy_snapshot();
        let unchanged = match (&policy, &self.blocked) {
            (Some(policy), Some(blocked)) => policy.is_same(blocked),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return false;
        }
        self.blocked = policy;
        let visibility = crate::backend::irc::blocked_channel_visibility_snapshot(channel);
        self.rows
            .retain_kept(&mut |message| visibility.allows_kept_row(message));
        true
    }
}

/// Whether the rows a split shows are exactly `visible`, row for row by
/// pointer, so a paced sync can keep showing them unchanged.
pub(crate) fn shown_rows_are_current(
    shown: &[Arc<ChatMessage>],
    visible: &[Arc<ChatMessage>],
) -> bool {
    shown.len() == visible.len()
        && shown
            .iter()
            .zip(visible)
            .all(|(shown, visible)| Arc::ptr_eq(shown, visible))
}

/// Entity for rendering a single chat pane with messages, input, and header
pub struct ChatView {
    /// Channel name for this chat view
    pub channel: String,
    /// App state reference for accessing messages and settings
    pub app_state: Entity<AppState>,
    /// Channel-local reactive state for this specific chat view.
    pub chat_state: Entity<ChatState>,
    /// Canvas message list entity for high-performance rendering
    pub canvas_list: Entity<CanvasMessageList>,
    /// Scroll-map markers, kept aligned with the rows they were computed for
    /// (recomputed when the rows, the login or the search results change).
    scroll_markers: ScrollMarkerCache,
    /// Stable identity used to route GPUI drag events to this split's scroll map.
    scroll_map_drag_id: SharedString,
    /// Last username used for mention detection in scroll-map cache
    last_scroll_map_username: Option<String>,
    /// Last active search marker version used for scroll-map cache
    last_scroll_map_search_version: u64,
    /// Last width assigned by the parent split/popup.
    message_width: f32,
    /// Last viewport height assigned by the parent split/popup.
    viewport_height: f32,
    /// Split-local highlight enablement assigned by the parent.
    highlights_enabled: bool,
    /// Split-local timestamp visibility after global/live-channel policy.
    show_timestamp: bool,
    /// Whether this split is the active/focused split in its tab.
    is_active_split: bool,
    /// Whether this view is the stream overlay's: read-only, see-through and
    /// without a scroll map.
    overlay: bool,
    /// Diagnostics for why this split requested a cached ChatView refresh.
    dirty_reasons: ChatViewDirtyReasons,
    /// The split's own filters, if it has any. Without them it shows the
    /// channel's row list itself.
    split_filter: Option<SplitFilterRows>,
    /// Whether the channel has rows and the split's own filters hide them all.
    nothing_matches: bool,
    /// Holds the newest live rows back and releases them at a steady pace.
    reveal_pacer: RevealPacer,
    /// Last paced prefix, reused while neither the source list nor the
    /// visible count changed.
    reveal_prefix: Option<RevealedPrefix>,
    /// When the pending reveal wake fires, if one is scheduled.
    reveal_wake_at: Option<std::time::Instant>,
    reveal_wake_task: Option<Task<()>>,
    /// Keeps channel-local subscriptions alive for split-scoped redraws.
    _subscriptions: Vec<Subscription>,
}

impl ChatView {
    pub fn new(
        channel: String,
        split_id: SplitId,
        app_state: Entity<AppState>,
        chat_state: Entity<ChatState>,
        container_width: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let canvas_key = format!("{}:split-{}", channel, split_id.as_u64());
        let scroll_map_drag_id: SharedString =
            format!("scroll-map:{}:split-{}", channel, split_id.as_u64()).into();

        let canvas_list = cx.new(|cx| {
            CanvasMessageList::new(
                canvas_key,
                split_id,
                canvas_message_width(container_width),
                cx,
            )
        });
        let chat_state_subscription = cx.subscribe(
            &chat_state,
            |this, entity, event: &ChatStateEvent, cx| match event {
                ChatStateEvent::Added | ChatStateEvent::Replaced | ChatStateEvent::Retokenized => {
                    // A split in a hidden tab takes the latest snapshot when
                    // it is shown, prewarmed or jumped in
                    // (`catch_up_hidden_split`), not on every drain. Its own
                    // filters still see every row, so none they match is
                    // dropped by a busy channel in between.
                    if !this.canvas_list.read(cx).is_tab_visible() {
                        if this.is_filtered() {
                            let messages = entity.read(cx).messages.clone();
                            this.filtered_messages(messages);
                        }
                        return;
                    }
                    let changed = this.sync_latest_messages(&entity, cx);
                    if changed {
                        this.mark_dirty_for(ChatViewDirtyReason::ChatStateEvent);
                        crate::backend::metrics::record_ui_notify_source(
                            "chat_view.chat_state_event",
                        );
                        cx.notify();
                    }
                }
                ChatStateEvent::RowsRemoved(RowRemoval { removed, later }) => {
                    this.drop_removed_quotes(removed, &entity, cx);
                    let marked = this
                        .split_filter
                        .as_mut()
                        .is_some_and(|split| split.rows.mark_removed(removed, later));
                    if marked
                        && this.canvas_list.read(cx).is_tab_visible()
                        && this.sync_latest_messages(&entity, cx)
                    {
                        this.mark_dirty_for(ChatViewDirtyReason::ChatStateEvent);
                        cx.notify();
                    }
                }
                ChatStateEvent::UserDecorationsChanged {
                    user_login,
                    user_id,
                } => {
                    this.retest_external_badges(cx);
                    let is_visible = this.canvas_list.read(cx).is_tab_visible();
                    let changed = this.canvas_list.update(cx, |list, cx| {
                        let affected = list.invalidate_user_decoration_layouts(
                            user_login.as_ref(),
                            user_id.as_deref(),
                        );
                        if affected && is_visible {
                            crate::backend::metrics::record_ui_notify_source(
                                "chat_view.user_decorations_changed",
                            );
                            cx.notify();
                        }
                        affected
                    });
                    if *RENDER_TRACE_VERBOSE {
                        crate::log_perf_render!(
                            debug,
                            channel = %this.channel,
                            user_login = %user_login,
                            user_id = ?user_id,
                            affected = changed,
                            "chat_view.user_decorations_changed"
                        );
                    }
                    if changed && is_visible {
                        this.mark_dirty_for(ChatViewDirtyReason::DecorationEvent);
                        cx.notify();
                    }
                }
                ChatStateEvent::BadgeDecorationsChanged => {
                    this.retest_external_badges(cx);
                    let is_visible = this.canvas_list.read(cx).is_tab_visible();
                    let changed = this.canvas_list.update(cx, |list, cx| {
                        let affected = list.invalidate_badge_decorations();
                        if affected && is_visible {
                            crate::backend::metrics::record_ui_notify_source(
                                "chat_view.badge_decorations_changed",
                            );
                            cx.notify();
                        }
                        affected
                    });
                    if changed && is_visible {
                        this.mark_dirty_for(ChatViewDirtyReason::DecorationEvent);
                        cx.notify();
                    }
                }
            },
        );

        // Each row of a Mentions split is a highlight: marking them all would
        // hide the search results among them.
        let scroll_markers = if echo_core::channel_identity::is_mentions_channel(&channel) {
            ScrollMarkerCache::for_search_results_only()
        } else {
            ScrollMarkerCache::default()
        };

        Self {
            channel,
            app_state,
            chat_state,
            canvas_list,
            scroll_markers,
            scroll_map_drag_id,
            last_scroll_map_username: None,
            last_scroll_map_search_version: 0,
            message_width: container_width,
            viewport_height: 600.0,
            highlights_enabled: true,
            show_timestamp: crate::backend::settings::get_show_message_timestamps(),
            is_active_split: true,
            overlay: false,
            dirty_reasons: {
                let mut reasons = ChatViewDirtyReasons::default();
                reasons.insert(ChatViewDirtyReason::Initial);
                reasons
            },
            split_filter: None,
            nothing_matches: false,
            reveal_pacer: RevealPacer::new(),
            reveal_prefix: None,
            reveal_wake_at: None,
            reveal_wake_task: None,
            _subscriptions: vec![chat_state_subscription],
        }
    }

    /// A see-through, read-only view that always follows live chat, for the
    /// stream overlay.
    pub fn new_overlay(
        channel: String,
        app_state: Entity<AppState>,
        chat_state: Entity<ChatState>,
        container_width: f32,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(
            channel,
            SplitId::new(),
            app_state,
            chat_state,
            container_width,
            cx,
        );
        view.overlay = true;
        view.canvas_list
            .update(cx, |list, _| list.set_overlay_surface());
        view
    }

    /// The overlay never shows removed text, so it also takes away the text of
    /// removed messages its rows only quote.
    fn drop_removed_quotes(
        &mut self,
        removed: &RemovedRows,
        chat_state: &Entity<ChatState>,
        cx: &mut Context<Self>,
    ) {
        if !self.overlay {
            return;
        }
        let quoted = removed.quoted_ids(&chat_state.read(cx).messages);
        let changed = self.canvas_list.update(cx, |list, cx| {
            let changed = list.note_removed_messages(quoted);
            if changed {
                cx.notify();
            }
            changed
        });
        if changed {
            self.mark_dirty_for(ChatViewDirtyReason::ChatStateEvent);
            cx.notify();
        }
    }

    /// Width of the message canvas inside a view `width` wide.
    fn canvas_width(&self, width: f32) -> f32 {
        if self.overlay {
            width.max(1.0)
        } else {
            canvas_message_width(width)
        }
    }

    /// Update render parameters owned by the parent split or popup.
    ///
    /// ChatView is mounted as its own entity so channel-local updates can repaint
    /// this split without requiring EchoApp to rebuild every split subtree.
    pub fn update_render_params(
        &mut self,
        message_width: f32,
        viewport_height: f32,
        highlights_enabled: bool,
        show_timestamp: bool,
        is_active_split: bool,
        cx: &mut Context<Self>,
    ) {
        let width_changed = (self.message_width - message_width).abs() > 0.5;
        let height_changed = (self.viewport_height - viewport_height).abs() > 0.5;
        let highlights_changed = self.highlights_enabled != highlights_enabled;
        let timestamp_changed = self.show_timestamp != show_timestamp;
        let active_changed = self.is_active_split != is_active_split;

        if width_changed
            || height_changed
            || highlights_changed
            || timestamp_changed
            || active_changed
        {
            self.message_width = message_width;
            self.viewport_height = viewport_height;
            self.highlights_enabled = highlights_enabled;
            self.show_timestamp = show_timestamp;
            self.is_active_split = is_active_split;
            let becoming_active = active_changed && is_active_split;
            self.canvas_list.update(cx, |list, cx| {
                list.set_active(is_active_split);
                if timestamp_changed {
                    list.show_timestamp = show_timestamp;
                    list.invalidate_local_layouts();
                }
                if becoming_active {
                    list.revalidate_on_show();
                    cx.notify();
                }
            });
            if width_changed
                || height_changed
                || highlights_changed
                || timestamp_changed
                || active_changed
            {
                self.mark_dirty_for(ChatViewDirtyReason::RenderParams);
                cx.notify();
            }
        }
    }

    /// Scroll by a page: -1 is up, 1 is down.
    pub fn page(&mut self, direction: i32, cx: &mut Context<Self>) {
        self.scroll_canvas(cx, |list| list.scroll_by_page(direction));
    }

    pub fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.scroll_canvas(cx, |list| list.scroll_to_top());
    }

    pub fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.scroll_canvas(cx, |list| list.scroll_to_bottom());
    }

    fn scroll_canvas(
        &mut self,
        cx: &mut Context<Self>,
        scroll: impl FnOnce(&mut CanvasMessageList),
    ) {
        self.canvas_list.update(cx, |list, cx| {
            scroll(list);
            cx.notify();
        });
        self.mark_dirty_for(ChatViewDirtyReason::ManualScroll);
        cx.notify();
    }

    /// Show or hide inline moderation buttons (moderation mode) for this split.
    pub fn set_mod_mode(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let changed = self
            .canvas_list
            .update(cx, |list, _| list.set_mod_mode(enabled));
        if changed {
            self.mark_dirty_for(ChatViewDirtyReason::RenderParams);
            self.canvas_list.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// Relayout a shown split in moderation mode when the right to moderate its
    /// channel arrives or goes: a saved mode is restored before Twitch says
    /// which roles the account has. Call this outside a draw; a notify made
    /// while the window draws schedules no frame.
    pub fn sync_mod_permission(&mut self, cx: &mut Context<Self>) {
        if self.canvas_list.read(cx).mod_buttons_outdated() {
            self.mark_dirty_for(ChatViewDirtyReason::RenderParams);
            self.canvas_list.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// Override how this split presents moderator-removed rows; `None` follows
    /// the global setting.
    pub fn set_deleted_mode(
        &mut self,
        mode: Option<crate::backend::settings::DeletedMessageMode>,
        cx: &mut Context<Self>,
    ) {
        let changed = self
            .canvas_list
            .update(cx, |list, _| list.set_deleted_mode_override(mode));
        if changed {
            self.mark_dirty_for(ChatViewDirtyReason::RenderParams);
            self.canvas_list.update(cx, |_, cx| cx.notify());
            cx.notify();
        }
    }

    /// Show only the rows `filter` matches, or every row without one. A split
    /// whose filters changed keeps the rows it still has that match them.
    pub fn set_split_filter(&mut self, filter: Option<Arc<SplitFilter>>, cx: &mut Context<Self>) {
        match (&mut self.split_filter, filter) {
            (None, None) => return,
            (Some(split), Some(filter)) => {
                if Arc::ptr_eq(&split.filter, &filter) {
                    return;
                }
                split.filter = filter;
                split.retest = true;
            }
            (split, filter) => *split = filter.map(SplitFilterRows::new),
        }
        if self.canvas_list.read(cx).is_tab_visible() {
            let messages = self.get_messages(cx);
            self.sync_messages(messages, cx);
        }
        self.mark_dirty_for(ChatViewDirtyReason::RenderParams);
        cx.notify();
    }

    /// Whether this split shows its channel through filters of its own.
    pub fn is_filtered(&self) -> bool {
        self.split_filter.is_some()
    }

    /// Names of the split's own filters; empty without any.
    pub fn split_filter_labels(&self) -> &[String] {
        self.split_filter
            .as_ref()
            .map_or(&[], |split| split.filter.labels())
    }

    /// Identifies the split's own filters while they stay the same.
    pub fn split_filter_key(&self) -> Option<usize> {
        self.split_filter
            .as_ref()
            .map(|split| Arc::as_ptr(&split.filter) as usize)
    }

    /// The rows the split's own filters show, or `None` without any.
    pub fn filtered_rows(&self) -> Option<Arc<Vec<Arc<ChatMessage>>>> {
        self.split_filter
            .as_ref()
            .map(|split| Arc::clone(split.rows.rows()))
    }

    /// Whether the channel holds a row that the split's own filters hide.
    pub fn filters_hide(&self, message_id: &str, cx: &App) -> bool {
        self.split_filter.as_ref().is_some_and(|split| {
            self.chat_state
                .read(cx)
                .messages
                .iter()
                .find(|message| message.id.as_ref() == message_id)
                .is_some_and(|message| !split.filter.shows(message))
        })
    }

    /// Third-party badges load after the messages of their wearers. Filters
    /// that read them look again at every row, also the hidden ones the canvas
    /// does not have. A shown split does so when it is next drawn, so the many
    /// changes of one badge batch cost one pass.
    fn retest_external_badges(&mut self, cx: &mut Context<Self>) {
        let Some(split) = self
            .split_filter
            .as_mut()
            .filter(|split| split.filter.reads_external_badges())
        else {
            return;
        };
        split.retest = true;
        if self.canvas_list.read(cx).is_tab_visible() {
            self.mark_dirty_for(ChatViewDirtyReason::DecorationEvent);
            crate::backend::metrics::record_ui_notify_source("chat_view.split_filter_badges");
            cx.notify();
        }
    }

    /// The rows of `messages` this split shows through its own filters, plus
    /// the ones it showed before that the channel has dropped.
    fn filtered_messages(
        &mut self,
        messages: Arc<Vec<Arc<ChatMessage>>>,
    ) -> Arc<Vec<Arc<ChatMessage>>> {
        match &mut self.split_filter {
            Some(split) => split.show(&self.channel, &messages),
            None => messages,
        }
    }

    /// Apply the channel's latest snapshot, as each drain does for a shown
    /// split; returns whether the canvas changed.
    fn sync_latest_messages(
        &mut self,
        chat_state: &Entity<ChatState>,
        cx: &mut Context<Self>,
    ) -> bool {
        let messages = chat_state.read(cx).messages.clone();
        self.sync_messages(messages, cx)
    }

    /// Sync the canvas to `messages`.
    fn sync_messages(
        &mut self,
        messages: Arc<Vec<Arc<ChatMessage>>>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_canvas_list_state(
            messages,
            self.canvas_width(self.message_width),
            self.viewport_height,
            self.highlights_enabled,
            self.show_timestamp,
            self.is_active_split,
            cx,
        )
    }

    /// Give a split in a hidden tab the snapshot it skipped while hidden, as
    /// one sync. Call it before the split is shown, before acting on its rows
    /// (a message jump), and from EchoApp's periodic hidden-split pass, which
    /// bounds how long a hidden canvas keeps rows the channel has evicted.
    /// Still hidden, the sync reveals every row instead of pacing them. It
    /// reads the rows as render does (`get_messages`, which honours a pending
    /// blocked-user reconcile and revoked visibility), so a jump cannot land
    /// on a row the next render removes. Returns whether the canvas changed.
    pub fn catch_up_hidden_split(&mut self, cx: &mut Context<Self>) -> bool {
        if self.canvas_list.read(cx).is_tab_visible() {
            return false;
        }
        let messages = self.get_messages(cx);
        self.sync_messages(messages, cx)
    }

    /// Scroll to `message_id`; returns whether this view has the message.
    pub fn jump_to_message(&mut self, message_id: &str, cx: &mut Context<Self>) -> bool {
        // The split may still be in a hidden tab, behind its snapshot.
        self.catch_up_hidden_split(cx);
        let found = self
            .canvas_list
            .update(cx, |list, cx| list.scroll_to_message(message_id, cx));
        self.mark_dirty_for(ChatViewDirtyReason::SearchJump);
        cx.notify();
        found
    }

    /// Rows this split's canvas holds while its tab is hidden, `None` when
    /// the tab is shown.
    pub fn hidden_canvas_rows(&self, cx: &App) -> Option<usize> {
        let canvas = self.canvas_list.read(cx);
        (!canvas.is_tab_visible()).then(|| canvas.source_messages().len())
    }

    /// Record the newest message as this split's last read position.
    pub fn mark_last_read(&mut self, cx: &mut Context<Self>) {
        self.canvas_list.update(cx, |list, _| list.mark_last_read());
    }

    /// Prime retained offscreen state before this split becomes visible again.
    ///
    /// Used by tab-hover prewarming so switching back to a retained tab can reuse
    /// already-requested layouts instead of waiting for the first activation frame.
    pub fn prewarm_for_activation(&mut self, cx: &mut Context<Self>) -> usize {
        let messages = self.get_messages(cx);
        self.sync_canvas_list_state(
            messages,
            self.canvas_width(self.message_width),
            self.viewport_height,
            self.highlights_enabled,
            self.show_timestamp,
            self.is_active_split,
            cx,
        );
        self.canvas_list
            .update(cx, |list, _cx| list.prewarm_visible_layouts())
    }

    pub fn mark_dirty_for(&mut self, reason: ChatViewDirtyReason) {
        self.dirty_reasons.insert(reason);
    }

    pub fn take_dirty_reasons(&mut self) -> ChatViewDirtyReasons {
        std::mem::take(&mut self.dirty_reasons)
    }

    /// Get the current message snapshot for this channel from app state.
    fn get_messages(&self, cx: &mut Context<Self>) -> Arc<Vec<Arc<ChatMessage>>> {
        if crate::backend::blocked_users::resident_visibility_revoked() {
            return Arc::new(Vec::new());
        }
        if crate::backend::blocked_users::chat_state_reconcile_pending(&self.channel) {
            return Arc::new(
                crate::backend::irc::visible_channel_messages(&self.channel)
                    .into_iter()
                    .map(Arc::new)
                    .collect(),
            );
        }
        self.chat_state.read(cx).messages.clone()
    }

    /// The part of `messages` this split shows now.
    ///
    /// Twitch can deliver a busy channel in bursts (dozens of messages every
    /// few seconds). While the split follows live chat, the pacer holds the
    /// newest rows back and releases them at the channel's arrival rate, so
    /// chat moves steadily; a wake is scheduled for the next release. The
    /// user's own messages and system rows show at once with everything
    /// before them. Scrolled-up, paused or hidden splits show everything.
    fn paced_messages(
        &mut self,
        messages: Arc<Vec<Arc<ChatMessage>>>,
        cx: &mut Context<Self>,
    ) -> Arc<Vec<Arc<ChatMessage>>> {
        let pace = crate::backend::settings::get_paced_chat_reveal() && {
            let canvas = self.canvas_list.read(cx);
            canvas.is_tab_visible() && canvas.is_following_live()
        };
        let visible = if pace {
            let own_login = self.app_state.read(cx).username.clone();
            let outcome = self.reveal_pacer.pace(
                messages.as_slice(),
                std::time::Instant::now(),
                |message| &message.id,
                |message| {
                    message.flags.is_system
                        || own_login
                            .as_deref()
                            .is_some_and(|login| message.sender.eq_ignore_ascii_case(login))
                },
            );
            if let Some(wake) = outcome.next_wake {
                self.schedule_reveal_wake(wake, cx);
            }
            outcome.visible
        } else {
            self.reveal_pacer
                .reveal_all(messages.as_slice(), |message| &message.id)
        };

        if visible >= messages.len() {
            self.reveal_prefix = None;
            return messages;
        }
        if let Some(revealed) = &self.reveal_prefix
            && Arc::ptr_eq(&revealed.source, &messages)
            && revealed.visible == visible
        {
            return revealed.prefix.clone();
        }
        // A new arrival that the pacer holds leaves the shown rows as they
        // were: keep the list the canvas already has, so nothing is rebuilt
        // or redrawn. Any row replaced in place (deleted, retokenized,
        // restriped) is a new Arc and fails the check.
        let shown = self.canvas_list.read(cx).source_messages().clone();
        if shown_rows_are_current(&shown, &messages[..visible]) {
            self.reveal_prefix = Some(RevealedPrefix {
                source: messages,
                visible,
                prefix: shown.clone(),
            });
            return shown;
        }
        let prefix = Arc::new(messages[..visible].to_vec());
        self.reveal_prefix = Some(RevealedPrefix {
            source: messages,
            visible,
            prefix: prefix.clone(),
        });
        prefix
    }

    /// Re-sync the canvas after `delay` so held rows keep releasing even when
    /// no new message arrives. An earlier pending wake is kept.
    fn schedule_reveal_wake(&mut self, delay: std::time::Duration, cx: &mut Context<Self>) {
        let due = std::time::Instant::now() + delay;
        if self.reveal_wake_at.is_some_and(|at| at <= due) {
            return;
        }
        self.reveal_wake_at = Some(due);
        self.reveal_wake_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.reveal_wake_at = None;
                let messages = this.get_messages(cx);
                let changed = this.sync_canvas_list_state(
                    messages,
                    this.canvas_width(this.message_width),
                    this.viewport_height,
                    this.highlights_enabled,
                    this.show_timestamp,
                    this.is_active_split,
                    cx,
                );
                if changed {
                    crate::backend::metrics::record_ui_notify_source("chat_view.paced_reveal");
                    cx.notify();
                }
            });
        }));
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_canvas_list_state(
        &mut self,
        messages: Arc<Vec<Arc<ChatMessage>>>,
        message_width: f32,
        viewport_height: f32,
        highlights_enabled: bool,
        show_timestamp: bool,
        is_active_split: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let channel_has_rows = !messages.is_empty();
        let channel_rows = (self.overlay && self.is_filtered()).then(|| Arc::clone(&messages));
        let messages = self.filtered_messages(messages);
        let messages = self.paced_messages(messages, cx);
        let changed = self.canvas_list.update(cx, |list, cx| {
            let quotes_changed = list.set_channel_rows(channel_rows);
            let old_q = crate::components::chat::canvas_renderer::layout::quantize_width(
                list.container_width,
            );
            let new_q =
                crate::components::chat::canvas_renderer::layout::quantize_width(message_width);
            let width_changed = old_q != new_q;
            let height_changed = (list.viewport_height - viewport_height).abs() > 5.0;
            let msg_changed = !Arc::ptr_eq(list.source_messages(), &messages);
            let highlights_changed = list.highlights_enabled != highlights_enabled;
            let timestamp_changed = list.show_timestamp != show_timestamp;
            let _active_changed = list.set_active(is_active_split);

            list.set_container_width(message_width);
            list.set_viewport_height(viewport_height);
            if msg_changed {
                list.set_messages(messages);
            }

            if highlights_changed {
                list.highlights_enabled = highlights_enabled;
                list.invalidate_local_layouts();
            }
            if timestamp_changed {
                list.show_timestamp = show_timestamp;
                list.invalidate_local_layouts();
            }

            let changed = msg_changed
                || quotes_changed
                || width_changed
                || height_changed
                || highlights_changed
                || timestamp_changed;
            if changed {
                crate::backend::metrics::record_ui_notify_source(
                    "chat_view.sync_canvas_list_state.changed",
                );
                cx.notify();
            }
            changed
        });
        // Rows that are all hidden leave the canvas as it was, but the notice
        // in place of them has to be drawn.
        let nothing_matches = channel_has_rows
            && self.is_filtered()
            && self.canvas_list.read(cx).messages().is_empty();
        let changed = changed || nothing_matches != self.nothing_matches;
        self.nothing_matches = nothing_matches;
        if changed {
            self.mark_dirty_for(ChatViewDirtyReason::CanvasStateSync);
        }
        changed
    }

    /// Repaint when the scroll map was drawn for an older set of search
    /// matches. Drawing is the only reader of the marker version, so an idle
    /// chat would keep the old marks until its next message.
    pub fn sync_search_markers(&mut self, cx: &mut Context<Self>) {
        if self.last_scroll_map_search_version
            != crate::backend::search::active_search_markers_version()
            && self.canvas_list.read(cx).is_tab_visible()
        {
            self.mark_dirty_for(ChatViewDirtyReason::SearchMarkers);
            cx.notify();
        }
    }

    /// Render just the message list (for use in render_chat_pane)
    ///
    /// Includes the scroll map on the right edge with:
    /// - Colored markers for mentions, subscriptions, first messages
    /// - Viewport position indicator
    /// - Click-to-navigate using the painted track's window-space bounds
    pub fn render_message_list_element(
        &mut self,
        message_width: f32,
        viewport_height: f32,
        highlights_enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let messages = self.get_messages(cx);
        let canvas_width = self.canvas_width(message_width);
        let message_list = self.render_messages(
            &messages,
            canvas_width,
            viewport_height,
            highlights_enabled,
            cx,
        );
        let scroll_map = (!self.overlay).then(|| self.render_scroll_map(viewport_height, cx));
        div()
            .id("chat-content-row")
            .relative()
            .flex()
            .flex_row()
            .w(px(message_width))
            .h(px(viewport_height))
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .child(message_list)
            .children(scroll_map)
            .when(self.nothing_matches, |row| {
                row.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .px_4()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_muted())
                        .text_center()
                        .child("No messages match this split's filters"),
                )
            })
            .into_any_element()
    }

    fn render_scroll_map(
        &mut self,
        viewport_height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        // The rail shares the canvas's index space, which leaves out rows this
        // split's filters and deleted-message mode hide.
        let (messages, (top_position, bottom_position), new_message_boundary_position) = {
            let canvas = self.canvas_list.read(cx);
            (
                Arc::clone(canvas.messages()),
                canvas.index_space_viewport(),
                canvas.new_message_boundary_position(),
            )
        };

        let our_username = self.app_state.read(cx).username.clone();
        let username_changed = self.last_scroll_map_username != our_username;
        let messages_changed = !Arc::ptr_eq(self.scroll_markers.rows(), &messages);
        let search_marker_version = crate::backend::search::active_search_markers_version();
        let search_markers_changed = self.last_scroll_map_search_version != search_marker_version;

        if messages_changed || username_changed || search_markers_changed {
            let search_result_ids = crate::backend::search::active_search_marker_ids(&self.channel);
            let search_result_ids = if search_result_ids.is_empty() {
                None
            } else {
                Some(search_result_ids)
            };

            let started = std::time::Instant::now();
            let classified = self.scroll_markers.update(
                &messages,
                our_username.as_deref(),
                search_result_ids.as_ref(),
                username_changed || search_markers_changed,
            );
            crate::backend::metrics::record_emote_stage(
                "scroll_map.markers",
                started.elapsed(),
                classified,
            );
            self.last_scroll_map_username = our_username.clone();
            self.last_scroll_map_search_version = search_marker_version;
        }

        let scroll_map_viewport = ScrollMapViewport {
            new_message_boundary_position,
            top_position,
            bottom_position,
            visible_height: viewport_height,
        };

        let chat_view = cx.entity();
        let on_jump = Some(
            Arc::new(move |position: f32, dragging: bool, cx: &mut App| {
                chat_view.update(cx, |view, cx| {
                    view.canvas_list.update(cx, |list, cx| {
                        list.scroll_to_index_position(position, !dragging);
                        crate::backend::metrics::record_ui_notify_source(if dragging {
                            "canvas.scroll_map_drag"
                        } else {
                            "canvas.scroll_map_jump"
                        });
                        cx.notify();
                    });
                    view.mark_dirty_for(ChatViewDirtyReason::ScrollMapJump);
                    cx.notify();
                });
            }) as Arc<dyn Fn(f32, bool, &mut App) + Send + Sync + 'static>,
        );

        render_scroll_map_from_markers(
            self.scroll_markers.markers(),
            messages.as_slice(),
            scroll_map_viewport,
            self.scroll_map_drag_id.clone(),
            on_jump,
        )
    }

    /// Render the message list using canvas renderer
    fn render_messages(
        &mut self,
        messages: &Arc<Vec<Arc<ChatMessage>>>,
        message_width: f32,
        viewport_height: f32,
        highlights_enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_canvas_list_state(
            messages.clone(),
            message_width,
            viewport_height,
            highlights_enabled,
            self.show_timestamp,
            self.is_active_split,
            cx,
        );

        AnyView::from(self.canvas_list.clone())
            .cached(
                StyleRefinement::default()
                    .flex_1()
                    .h_full()
                    .min_h_0()
                    .min_w_0(),
            )
            .into_any_element()
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if *RENDER_TRACE_VERBOSE {
            let dirty_reasons = self.take_dirty_reasons();
            crate::log_perf_render!(
                debug,
                channel = %self.channel,
                messages = self.chat_state.read(cx).messages.len(),
                message_width = self.message_width,
                viewport_height = self.viewport_height,
                dirty_reasons = %dirty_reasons.labels(),
                dirty = !dirty_reasons.is_empty(),
                "chat_view.render"
            );
        }
        if self.message_width <= 1.0 || self.viewport_height <= 1.0 {
            return div().size_full().min_h_0().min_w_0().into_any_element();
        }

        self.render_message_list_element(
            self.message_width,
            self.viewport_height,
            self.highlights_enabled,
            cx,
        )
    }
}
