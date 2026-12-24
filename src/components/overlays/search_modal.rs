//! Search modal overlay for searching messages across channels
//! Accessible via Ctrl+F keyboard shortcut

use super::traits::{Openable, block_overlay_pointer_passthrough};
use crate::EchoApp;
use crate::backend::{self, ChatMessage};
use crate::components::chat::ChatView;
use crate::components::chat::chat_ui::header_channel_label;
use crate::components::ui::input::{Input, InputEvent, InputState};
use crate::components::ui::{Button, ButtonExt, ButtonVariant};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels};
use crate::utils::{format_date_time, parse_user_color_opt};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::sync::Arc;
use std::time::Duration;

const RESULTS_PER_PAGE: usize = 50;
/// Pause in typing before the query runs.
const SEARCH_DELAY: Duration = Duration::from_millis(60);
/// Longest piece of selected chat text put into the query box.
const PREFILL_MAX_CHARS: usize = 200;
/// Newest rows of each channel a search covers.
const SEARCHED_ROWS_PER_CHANNEL: usize = 2000;
pub const DOCKED_SEARCH_HEIGHT: f32 = 44.0;

/// Search modal state
#[derive(Clone, Default)]
pub struct SearchState {
    pub is_open: bool,
    pub query: String,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub channel_filter: Option<String>,
    pub results: Vec<ChatMessage>,
    pub current_page: usize,
    pub total_results: usize,
    pub selected_index: usize,
    pub error: Option<String>,
}

impl Openable for SearchState {
    fn set_open(&mut self, open: bool) {
        self.is_open = open;
    }
}

impl SearchState {
    pub fn total_pages(&self) -> usize {
        if self.total_results == 0 {
            1
        } else {
            self.total_results.div_ceil(RESULTS_PER_PAGE)
        }
    }
}

/// Pre-formatted text for one visible result row.
struct SearchResultRow {
    channel_label: SharedString,
    display_name: SharedString,
    timestamp: SharedString,
    preview: SharedString,
    user_color: Option<Hsla>,
    jump_channel: SharedString,
    message_id: SharedString,
}

impl SearchResultRow {
    fn from_message(msg: &ChatMessage) -> Self {
        Self {
            channel_label: SharedString::from(msg.channel.to_string()),
            display_name: SharedString::from(msg.display_name.clone()),
            timestamp: SharedString::from(format_date_time(msg.timestamp)),
            preview: SharedString::from(SearchModal::result_preview_text(msg)),
            user_color: msg.color.as_ref().and_then(|c| parse_user_color_opt(c)),
            jump_channel: SharedString::from(msg.channel.clone()),
            message_id: SharedString::from(msg.id.clone()),
        }
    }
}

/// Everything one search needs, so it can run away from the UI thread.
struct SearchRequest {
    query: String,
    use_regex: bool,
    case_sensitive: bool,
    channels: Vec<String>,
    /// The rows to search instead, for the docked bar of a split that shows
    /// its channel through filters of its own.
    split_rows: Option<Arc<Vec<Arc<ChatMessage>>>>,
}

struct SearchMatches {
    /// Newest first.
    messages: Vec<ChatMessage>,
    markers: backend::search::SearchMarkerIds,
}

struct SearchOutcome {
    query: String,
    /// The matches, or why the query does not compile.
    result: Result<SearchMatches, String>,
}

impl SearchRequest {
    fn run(self) -> SearchOutcome {
        let result = backend::search::compile_search_query_with_case(
            &self.query,
            self.use_regex,
            self.case_sensitive,
        )
        .map(|compiled| {
            if let Some(rows) = &self.split_rows {
                let messages: Vec<ChatMessage> = rows
                    .iter()
                    .rev()
                    .filter(|msg| msg.day_divider_date().is_none())
                    .filter(|msg| {
                        compiled.matches(&backend::search::ResolvedSearchMessage::new(msg))
                    })
                    .map(|msg| (**msg).clone())
                    .collect();
                let markers = backend::search::search_marker_ids(&messages);
                return SearchMatches { messages, markers };
            }
            let mut messages: Vec<ChatMessage> = Vec::new();
            let mut seen_ids: std::collections::HashSet<std::sync::Arc<str>> =
                std::collections::HashSet::new();
            for channel in &self.channels {
                for msg in
                    backend::irc::visible_channel_messages_tail(channel, SEARCHED_ROWS_PER_CHANNEL)
                {
                    if !msg.id.is_empty() && !seen_ids.insert(msg.id.clone()) {
                        continue;
                    }
                    if compiled.matches(&backend::search::ResolvedSearchMessage::new(&msg)) {
                        messages.push(msg);
                    }
                }
            }
            messages.sort_by_key(|msg| std::cmp::Reverse(msg.timestamp));
            let markers = backend::search::search_marker_ids(&messages);
            SearchMatches { messages, markers }
        })
        .map_err(|error| error.to_string());
        SearchOutcome {
            query: self.query,
            result,
        }
    }
}

/// Which result an Enter, next or previous press selects.
///
/// `visited` is whether the selected result was already jumped to or picked:
/// fresh results preselect the newest match without moving the chat, so the
/// first step forward lands on it instead of skipping it.
fn stepped_selection(selected: usize, len: usize, visited: bool, forward: bool) -> usize {
    match (forward, visited) {
        (true, false) => selected,
        (true, true) => (selected + 1) % len,
        (false, _) => selected.checked_sub(1).unwrap_or(len - 1),
    }
}

/// Whether the docked bar's rows changed with its split or that split's
/// filters. Splits without filters show the channel's own rows; two that share
/// a filter can still be of other channels or have kept other rows.
fn docked_rows_changed(
    last: (Option<EntityId>, Option<usize>),
    next: (Option<EntityId>, Option<usize>),
) -> bool {
    last.1 != next.1 || (next.1.is_some() && last.0 != next.0)
}

/// The query for a chat selection: its first line with text on it.
fn selection_query(selection: &str) -> Option<String> {
    let line = selection
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    Some(line.chars().take(PREFILL_MAX_CHARS).collect())
}

/// Search modal component
pub struct SearchModal {
    pub state: SearchState,
    pub channels: Vec<String>,
    expanded: bool,
    docked_channel: Option<String>,
    docked_owner: Option<WeakEntity<EchoApp>>,
    /// The split the bar is docked in, and the filters it showed its rows
    /// through when the results were asked for.
    docked_split: Option<WeakEntity<ChatView>>,
    docked_filter: Option<usize>,
    query_input: Option<Entity<InputState>>,
    focus_query_on_open: bool,
    /// Select the query when it takes focus, so typing replaces it.
    select_query_on_open: bool,
    /// Text the query box takes over when it is focused, from a chat selection.
    prefill: Option<String>,
    focus_return: Option<WeakFocusHandle>,
    subscriptions: Vec<Subscription>,
    /// Formatted rows for the visible page.
    page_rows: Vec<SearchResultRow>,
    /// `(results revision, page)` the cached rows were built from.
    page_rows_key: Option<(u64, usize)>,
    /// Scroll position of the dialog's result list.
    results_scroll: ScrollHandle,
    results_revision: u64,
    /// The search waiting for its delay or running. Replacing or dropping it
    /// cancels it, so an outdated search never publishes.
    search_task: Option<Task<()>>,
    /// The regex, case or channel choice changed since the results landed.
    results_outdated: bool,
    /// The selected result was jumped to or picked since the results landed.
    selection_visited: bool,
    /// Whether the quick filter chip panel is expanded in the modal.
    filters_panel_open: bool,
}

impl SearchModal {
    pub fn new(channels: Vec<String>) -> Self {
        Self {
            state: SearchState::default(),
            channels,
            expanded: false,
            docked_channel: None,
            docked_owner: None,
            docked_split: None,
            docked_filter: None,
            query_input: None,
            focus_query_on_open: false,
            select_query_on_open: false,
            prefill: None,
            focus_return: None,
            subscriptions: Vec::new(),
            page_rows: Vec::new(),
            page_rows_key: None,
            results_scroll: ScrollHandle::new(),
            results_revision: 0,
            search_task: None,
            results_outdated: false,
            selection_visited: false,
            filters_panel_open: false,
        }
    }

    pub fn is_expanded(&self) -> bool {
        self.state.is_open && self.expanded
    }

    pub fn is_docked_open(&self) -> bool {
        self.state.is_open && !self.expanded
    }

    /// `selection` is the selected chat text, which becomes the query.
    pub fn open_docked(
        &mut self,
        channel: String,
        split: Option<&Entity<ChatView>>,
        selection: &str,
        cx: &mut Context<Self>,
    ) {
        // The dialog searched the whole channel, not a filtered split's rows.
        self.results_outdated |= self.is_expanded() && self.docked_filter.is_some();
        self.expanded = false;
        self.dock_in(&channel, split, cx);
        self.open_with_query(selection, cx);
    }

    fn open_with_query(&mut self, selection: &str, cx: &mut Context<Self>) {
        self.state.open();
        self.focus_query_on_open = true;
        self.select_query_on_open = true;
        self.prefill = selection_query(selection);
        self.schedule_search(cx);
    }

    pub fn open_expanded_with_scope(
        &mut self,
        channels: Vec<String>,
        default_filter: Option<String>,
        selection: &str,
        cx: &mut Context<Self>,
    ) {
        let normalized_channels = normalized_channel_scope(&channels);
        self.set_channels(channels);
        let next_filter = default_filter
            .filter(|channel| normalized_channels.contains(&channel.to_ascii_lowercase()));
        if self.state.channel_filter != next_filter {
            self.state.channel_filter = next_filter;
            self.clear_results();
        }
        self.docked_channel = None;
        self.docked_owner = None;
        self.docked_split = None;
        // Results of a filtered split's rows do not answer for whole channels.
        self.results_outdated |= self.docked_filter.take().is_some();
        self.expanded = true;
        self.scroll_results_to_top();
        self.open_with_query(selection, cx);
    }

    /// Follow the split the bar is docked in, and search again if it shows
    /// other rows. A search reads both the channel and the split, so both are
    /// set before it starts.
    fn dock_in(&mut self, channel: &str, split: Option<&Entity<ChatView>>, cx: &mut Context<Self>) {
        let filter = split.and_then(|split| split.read(cx).split_filter_key());
        let rows_changed = docked_rows_changed(
            (
                self.docked_split.as_ref().map(|split| split.entity_id()),
                self.docked_filter,
            ),
            (split.map(Entity::entity_id), filter),
        );
        self.docked_split = split.map(Entity::downgrade);
        self.docked_filter = filter;
        let channel_changed = self.set_docked_channel(channel);
        self.results_outdated |= rows_changed;
        if channel_changed || rows_changed {
            self.schedule_search(cx);
        }
    }

    /// Returns whether the channel changed.
    fn set_docked_channel(&mut self, channel: &str) -> bool {
        let unchanged = self
            .docked_channel
            .as_ref()
            .is_some_and(|current| current.eq_ignore_ascii_case(channel));
        if unchanged {
            return false;
        }

        self.set_channels(vec![channel.to_string()]);
        let next_filter = Some(channel.to_string());
        if self.state.channel_filter != next_filter {
            self.state.channel_filter = next_filter;
            self.clear_results();
        }
        self.docked_channel = Some(channel.to_string());
        true
    }

    /// The rows of the split the bar is docked in, if it filters them. The
    /// dialog searches whole channels.
    fn docked_split_rows(&self, cx: &App) -> Option<Arc<Vec<Arc<ChatMessage>>>> {
        if !self.is_docked_open() {
            return None;
        }
        self.docked_split
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .and_then(|split| split.read(cx).filtered_rows())
    }

    fn expand(&mut self, cx: &mut Context<Self>) {
        if self.is_docked_open() {
            self.expanded = true;
            self.focus_query_on_open = true;
            self.scroll_results_to_top();
            self.refresh_split_results(cx);
        }
    }

    fn collapse(&mut self, cx: &mut Context<Self>) {
        if self.is_expanded() && self.docked_channel.is_some() {
            self.expanded = false;
            self.focus_query_on_open = true;
            self.refresh_split_results(cx);
        }
    }

    /// The bar of a filtered split and the dialog search different rows.
    fn refresh_split_results(&mut self, cx: &mut Context<Self>) {
        if self.docked_filter.is_some() {
            self.refresh_for_changed_filter(cx);
        }
    }

    fn notify_docked_owner(&self, cx: &mut App) {
        if let Some(owner) = self.docked_owner.as_ref().and_then(WeakEntity::upgrade) {
            owner.update(cx, |_app, cx| cx.notify());
        }
    }

    fn ensure_query_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.query_input.is_none() {
            let input =
                cx.new(|cx| InputState::new(window, cx).with_placeholder("Type to search…"));
            let subscription = cx.subscribe_in(
                &input,
                window,
                |this, _input, event, window, cx| match event {
                    InputEvent::Change => {
                        this.schedule_search(cx);
                        this.notify_docked_owner(cx);
                        cx.notify();
                    }
                    InputEvent::PressEnter => {
                        // The dialog lists its results as they arrive, so Enter
                        // opens one only after the arrow keys picked it.
                        if this.is_expanded() && this.selection_visited && this.results_current(cx)
                        {
                            this.open_selected_result(window, cx);
                        } else {
                            this.submit_query(cx);
                        }
                        this.notify_docked_owner(cx);
                        cx.notify();
                    }
                    InputEvent::Focus | InputEvent::Blur => {}
                },
            );
            // Cursor, selection and IME changes only notify the input, which is
            // not a mounted view: pass them on to whatever draws this modal.
            let repaint = cx.observe(&input, |_, _, cx| cx.notify());
            self.query_input = Some(input);
            self.subscriptions.extend([subscription, repaint]);
        }

        if self.focus_query_on_open {
            self.focus_query_on_open = false;
            if let Some(input) = self.query_input.as_ref() {
                let prefill = self.prefill.take();
                if std::mem::take(&mut self.select_query_on_open) {
                    input.update(cx, |input, cx| {
                        if let Some(query) = prefill {
                            input.set_value(query, window, cx);
                        }
                        input.select_all(cx);
                    });
                }
                let focus_handle = input.read(cx).focus_handle().clone();
                self.focus_return = window
                    .focused(cx)
                    .filter(|focused| focused != &focus_handle)
                    .map(|focused| focused.downgrade());
                window.focus(&focus_handle, cx);
            }
        }
    }

    pub(crate) fn close_and_restore_focus(&mut self, window: &mut Window, cx: &mut App) {
        self.state.close();
        // The scroll-map markers stay, so the matches remain findable in chat.
        self.reset_results();
        self.page_rows = Vec::new();
        self.expanded = false;
        self.docked_channel = None;
        self.docked_split = None;
        self.docked_filter = None;
        match self
            .focus_return
            .take()
            .and_then(|focus_handle| focus_handle.upgrade())
        {
            Some(focus_handle) => {
                window.focus(&focus_handle, cx);
            }
            _ => {
                window.blur(cx);
            }
        }
    }

    fn query_value_owned(&self, cx: &App) -> String {
        self.query_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_default()
    }

    fn query_edit_state(&self, cx: &App) -> (bool, bool) {
        self.query_input
            .as_ref()
            .map(|input| {
                let input = input.read(cx);
                let value = input.value();
                (value.trim().is_empty(), !value.is_empty())
            })
            .unwrap_or((true, false))
    }

    pub fn set_channels(&mut self, channels: Vec<String>) {
        let previous_scope = normalized_channel_scope(&self.channels);
        let normalized_channels = normalized_channel_scope(&channels);
        let filter_stale =
            self.state.channel_filter.as_ref().is_some_and(|channel| {
                !normalized_channels.contains(&channel.to_ascii_lowercase())
            });
        let scope_changed = previous_scope != normalized_channels;
        self.channels = channels;
        if filter_stale {
            self.state.channel_filter = None;
            self.clear_results();
        } else if scope_changed && self.state.channel_filter.is_none() {
            self.clear_results();
        }
    }

    /// The search for the current query and filters, unless the query is empty.
    fn search_request(&self, cx: &App) -> Option<SearchRequest> {
        let query = self.query_value_owned(cx).trim().to_string();
        (!query.is_empty()).then(|| SearchRequest {
            query,
            use_regex: self.state.use_regex,
            case_sensitive: self.state.case_sensitive,
            channels: match &self.state.channel_filter {
                Some(channel) => vec![channel.clone()],
                None => self.channels.clone(),
            },
            split_rows: self.docked_split_rows(cx),
        })
    }

    /// Search once typing pauses. The previous results stay up until then.
    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        if self.results_current(cx) {
            self.search_task = None;
            self.state.error = None;
        } else {
            self.start_search(SEARCH_DELAY, cx);
        }
    }

    /// Search again although the query itself did not change.
    fn refresh_for_changed_filter(&mut self, cx: &mut Context<Self>) {
        self.results_outdated = true;
        self.schedule_search(cx);
    }

    fn start_search(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(request) = self.search_request(cx) else {
            self.clear_results();
            return;
        };
        self.search_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let outcome = cx.background_spawn(async move { request.run() }).await;
            this.update(cx, |this, cx| {
                this.publish_search(outcome);
                this.notify_docked_owner(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    fn publish_search(&mut self, outcome: SearchOutcome) {
        let matches = match outcome.result {
            Ok(matches) => matches,
            Err(error) => {
                self.state.error = Some(error);
                return;
            }
        };
        self.reset_results();
        backend::search::set_active_search_markers(matches.markers);
        self.state.query = outcome.query;
        self.state.total_results = matches.messages.len();
        self.state.results = matches.messages;
    }

    /// Run the query now, or in the docked bar step to the next match when its
    /// results are already here.
    pub fn submit_query(&mut self, cx: &mut Context<Self>) {
        if !self.is_docked_open() {
            self.start_search(Duration::ZERO, cx);
            return;
        }

        if !self.results_current(cx) || self.state.results.is_empty() {
            // Enter goes to a match of what the box says, not of an earlier
            // query, so the one docked channel is searched before stepping.
            self.search_task = None;
            match self.search_request(cx) {
                Some(request) => self.publish_search(request.run()),
                None => self.clear_results(),
            }
        }
        if self.results_current(cx) {
            self.select_next_result_and_jump();
        }
    }

    fn toggle_query_filter_token(
        &mut self,
        token: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.query_input.clone() else {
            return;
        };
        let current = input.read(cx).value().to_string();
        let is_prefix_only = token.ends_with(':');
        let next_query = if !is_prefix_only {
            let parts: Vec<&str> = current.split_whitespace().collect();
            if parts.iter().any(|part| part.eq_ignore_ascii_case(token)) {
                parts
                    .into_iter()
                    .filter(|part| !part.eq_ignore_ascii_case(token))
                    .collect::<Vec<_>>()
                    .join(" ")
            } else if current.trim().is_empty() {
                token.to_string()
            } else {
                format!("{} {}", current.trim_end(), token)
            }
        } else if current.trim().is_empty() {
            token.to_string()
        } else {
            format!("{} {}", current.trim_end(), token)
        };

        input.update(cx, |input, cx| {
            input.set_value(next_query.clone(), window, cx);
        });
        let focus = input.read(cx).focus_handle().clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.query_input.clone()
            && !input.read(cx).value().is_empty()
        {
            input.update(cx, |input, cx| input.set_value("", window, cx));
            return;
        }

        if !self.state.query.is_empty()
            || !self.state.results.is_empty()
            || self.state.error.is_some()
        {
            self.clear_results();
        }
    }

    pub fn submit_or_open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.results_current(cx) && !self.state.results.is_empty() {
            self.open_selected_result(window, cx);
        } else {
            self.start_search(Duration::ZERO, cx);
        }
    }

    pub fn select_next_result(&mut self) {
        self.move_selection(1);
    }

    pub fn select_previous_result(&mut self) {
        self.move_selection(-1);
    }

    pub fn select_next_result_and_jump(&mut self) {
        self.step_selection(true);
        self.jump_to_selected_result();
    }

    pub fn select_previous_result_and_jump(&mut self) {
        self.step_selection(false);
        self.jump_to_selected_result();
    }

    fn step_selection(&mut self, forward: bool) {
        if self.state.results.is_empty() {
            return;
        }
        self.state.selected_index = stepped_selection(
            self.state.selected_index,
            self.state.results.len(),
            self.selection_visited,
            forward,
        );
        self.selection_visited = true;
        self.sync_page_to_selection();
    }

    pub fn select_next_page(&mut self) {
        self.move_selection(RESULTS_PER_PAGE as isize);
    }

    pub fn select_previous_page(&mut self) {
        self.move_selection(-(RESULTS_PER_PAGE as isize));
    }

    pub fn select_first_result(&mut self) {
        if !self.state.results.is_empty() {
            self.state.selected_index = 0;
            self.state.current_page = 0;
            self.selection_visited = true;
        }
    }

    pub fn select_last_result(&mut self) {
        if !self.state.results.is_empty() {
            self.state.selected_index = self.state.results.len() - 1;
            self.selection_visited = true;
            self.sync_page_to_selection();
        }
    }

    fn set_use_regex(&mut self, use_regex: bool, cx: &mut Context<Self>) {
        if self.state.use_regex != use_regex {
            self.state.use_regex = use_regex;
            self.refresh_for_changed_filter(cx);
        }
    }

    fn set_case_sensitive(&mut self, case_sensitive: bool, cx: &mut Context<Self>) {
        if self.state.case_sensitive != case_sensitive {
            self.state.case_sensitive = case_sensitive;
            self.refresh_for_changed_filter(cx);
        }
    }

    fn set_channel_filter(&mut self, channel_filter: Option<String>, cx: &mut Context<Self>) {
        if self.state.channel_filter != channel_filter {
            self.state.channel_filter = channel_filter;
            self.refresh_for_changed_filter(cx);
        }
    }

    /// Drop the results and any search on its way, and take the matches off the
    /// scroll maps.
    fn clear_results(&mut self) {
        self.reset_results();
        backend::search::clear_active_search_markers();
    }

    fn reset_results(&mut self) {
        self.mark_results_changed();
        self.search_task = None;
        self.results_outdated = false;
        self.selection_visited = false;
        self.state.query.clear();
        self.state.results = Vec::new();
        self.state.current_page = 0;
        self.state.total_results = 0;
        self.state.selected_index = 0;
        self.state.error = None;
    }

    /// Whether the results answer what the box and the filters say now.
    fn results_current(&self, cx: &App) -> bool {
        self.query_input
            .as_ref()
            .is_some_and(|input| self.results_answer(input.read(cx).value()))
    }

    fn results_answer(&self, query: &str) -> bool {
        !self.results_outdated && !self.state.query.is_empty() && self.state.query == query.trim()
    }

    fn move_selection(&mut self, delta: isize) {
        if self.state.results.is_empty() {
            return;
        }

        let max = self.state.results.len() as isize - 1;
        let next = (self.state.selected_index as isize + delta).clamp(0, max) as usize;
        self.state.selected_index = next;
        self.selection_visited = true;
        self.sync_page_to_selection();
    }

    fn select_page(&mut self, page: usize) {
        if self.state.results.is_empty() {
            self.state.current_page = page.min(self.state.total_pages().saturating_sub(1));
            return;
        }

        let page = page.min(self.state.total_pages().saturating_sub(1));
        self.state.current_page = page;
        self.state.selected_index =
            (page * RESULTS_PER_PAGE).min(self.state.results.len().saturating_sub(1));
    }

    fn sync_page_to_selection(&mut self) {
        self.state.current_page = self.state.selected_index / RESULTS_PER_PAGE;
    }

    fn open_selected_result(&mut self, window: &mut Window, cx: &mut App) -> bool {
        let Some(msg) = self.state.results.get(self.state.selected_index) else {
            return false;
        };

        backend::push_pending_search_jump(self.jump_channel(msg), msg.id.to_string());
        self.close_and_restore_focus(window, cx);
        true
    }

    fn jump_to_selected_result(&self) -> bool {
        let Some(msg) = self.state.results.get(self.state.selected_index) else {
            return false;
        };

        backend::push_pending_search_jump(self.jump_channel(msg), msg.id.to_string());
        true
    }

    /// Where to show a result: in its channel, or in the Mentions split the bar
    /// is docked in.
    fn jump_channel(&self, msg: &ChatMessage) -> String {
        self.docked_channel
            .as_deref()
            .filter(|channel| echo_core::channel_identity::is_mentions_channel(channel))
            .unwrap_or(&msg.channel)
            .to_string()
    }

    fn get_page_results(&self) -> &[ChatMessage] {
        let start = self.state.current_page * RESULTS_PER_PAGE;
        let end = (start + RESULTS_PER_PAGE).min(self.state.results.len());

        if start >= self.state.results.len() {
            &[]
        } else {
            &self.state.results[start..end]
        }
    }

    fn result_preview_text(msg: &ChatMessage) -> String {
        backend::search::resolved_search_text(msg)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| msg.content.to_string())
    }

    pub fn render_docked(
        &mut self,
        channel: &str,
        split: Option<&Entity<ChatView>>,
        pane_width: f32,
        owner: WeakEntity<EchoApp>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if !self.is_docked_open() {
            return div().into_any_element();
        }

        self.dock_in(channel, split, cx);
        self.docked_owner = Some(owner);
        self.ensure_query_input(window, cx);

        let query_input = self.query_input.clone();
        let (_, has_query) = self.query_edit_state(cx);
        let has_results = !self.state.results.is_empty();
        let status = if self.state.error.is_some() {
            Some("Invalid query".to_string())
        } else if !self.state.query.is_empty() {
            Some(if has_results {
                format!(
                    "{} / {}",
                    self.state.selected_index.saturating_add(1),
                    self.state.total_results
                )
            } else {
                "0 / 0".to_string()
            })
        } else {
            None
        };

        div()
            .id("docked-message-search")
            .role(Role::Group)
            .aria_label("Search messages in this channel")
            .w_full()
            .h(px(DOCKED_SEARCH_HEIGHT))
            .flex_shrink_0()
            .px_2()
            .py_1()
            .flex()
            .items_center()
            .gap_1()
            .bg(colors::bg_elevated())
            .border_b_1()
            .border_color(colors::border())
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .when(pane_width >= 680.0, |row| {
                row.child(
                    div()
                        .max_w(px(120.0))
                        .mr_1()
                        .text_size(px(FontSize::SM))
                        .text_color(colors::text_muted())
                        .overflow_hidden()
                        .child(header_channel_label(channel, false)),
                )
            })
            .child(
                div()
                    .id("docked-search-query-input")
                    .flex_1()
                    .min_w_0()
                    .text_size(px(FontSize::MD))
                    .child(if let Some(input) = query_input.as_ref() {
                        Input::new(input)
                            .accessibility_label("Search messages")
                            .escape_passes()
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            )
            .when(has_query, |row| {
                row.child(
                    div()
                        .id("docked-search-clear")
                        .px_2()
                        .py_1()
                        .rounded(Radii::sm())
                        .cursor_pointer()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_muted())
                        .hover(|style| style.bg(colors::bg_hover()))
                        .on_activate(cx.listener(|this, _, window, cx| {
                            this.clear_query(window, cx);
                            this.notify_docked_owner(cx);
                            cx.notify();
                        }))
                        .child("Clear"),
                )
            })
            .child(
                Button::new(
                    "docked-search-submit",
                    if pane_width >= 400.0 {
                        "Search"
                    } else {
                        "Find"
                    },
                )
                .variant(ButtonVariant::Primary)
                .on_accessible_activate(cx.listener(|this, _, _window, cx| {
                    this.submit_query(cx);
                    this.notify_docked_owner(cx);
                    cx.notify();
                })),
            )
            .when_some(
                (pane_width >= 460.0).then_some(status).flatten(),
                |row, status| {
                    row.child(
                        div()
                            .min_w(px(38.0))
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_muted())
                            .child(status),
                    )
                },
            )
            .when(has_results && pane_width >= 500.0, |row| {
                row.child(
                    div()
                        .id("docked-search-previous")
                        .px_2()
                        .py_1()
                        .rounded(Radii::sm())
                        .cursor_pointer()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_secondary())
                        .hover(|style| style.bg(colors::bg_hover()))
                        .on_activate(cx.listener(|this, _, _window, cx| {
                            this.select_previous_result_and_jump();
                            this.notify_docked_owner(cx);
                            cx.notify();
                        }))
                        .child("↑"),
                )
                .child(
                    div()
                        .id("docked-search-next")
                        .px_2()
                        .py_1()
                        .rounded(Radii::sm())
                        .cursor_pointer()
                        .text_size(px(FontSize::MD))
                        .text_color(colors::text_secondary())
                        .hover(|style| style.bg(colors::bg_hover()))
                        .on_activate(cx.listener(|this, _, _window, cx| {
                            this.select_next_result_and_jump();
                            this.notify_docked_owner(cx);
                            cx.notify();
                        }))
                        .child("↓"),
                )
            })
            .child(
                div()
                    .id("docked-search-expand")
                    .px_2()
                    .py_1()
                    .rounded(Radii::sm())
                    .cursor_pointer()
                    .text_size(px(FontSize::MD))
                    .text_color(colors::text_secondary())
                    .hover(|style| style.bg(colors::bg_hover()))
                    .on_activate(cx.listener(|this, _, _window, cx| {
                        this.expand(cx);
                        this.notify_docked_owner(cx);
                        cx.notify();
                    }))
                    .child(if pane_width >= 620.0 {
                        "Expand"
                    } else {
                        "Full"
                    }),
            )
            .child(
                div()
                    .id("docked-search-close")
                    .role(Role::Button)
                    .aria_label("Close search")
                    .on_hover(crate::components::overlays::text_tooltip_on_hover(
                        "docked-search-close".to_string(),
                        "Close search".to_string(),
                    ))
                    .px_2()
                    .py_1()
                    .rounded(Radii::sm())
                    .cursor_pointer()
                    .text_size(px(FontSize::MD))
                    .text_color(colors::text_muted())
                    .hover(|style| style.bg(colors::bg_hover()))
                    .on_activate(cx.listener(|this, _, window, cx| {
                        this.close_and_restore_focus(window, cx);
                        this.notify_docked_owner(cx);
                        cx.notify();
                    }))
                    .child(crate::icons::CLOSE_GLYPH),
            )
            .into_any_element()
    }

    /// Invalidate the cached page rows. Must be called before every write to
    /// `state.results`.
    fn mark_results_changed(&mut self) {
        self.results_revision = self.results_revision.wrapping_add(1);
    }

    fn scroll_results_to_top(&self) {
        self.results_scroll.set_offset(Point::default());
    }

    /// Format the visible page when the results or the page changed. New rows
    /// start at the top of the list.
    fn ensure_page_rows(&mut self) {
        let key = (self.results_revision, self.state.current_page);
        if self.page_rows_key == Some(key) {
            return;
        }

        let rows: Vec<SearchResultRow> = self
            .get_page_results()
            .iter()
            .map(SearchResultRow::from_message)
            .collect();
        self.page_rows = rows;
        self.page_rows_key = Some(key);
        self.scroll_results_to_top();
    }
}

fn normalized_channel_scope(channels: &[String]) -> Vec<String> {
    let mut normalized: Vec<String> = channels
        .iter()
        .map(|channel| channel.to_ascii_lowercase())
        .collect();
    normalized.sort_unstable();
    normalized.dedup();
    normalized
}

impl Render for SearchModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.is_expanded() {
            return div().into_any_element();
        }

        super::clear_global_tooltip();
        self.ensure_query_input(window, cx);
        self.ensure_page_rows();

        let current_page = self.state.current_page;
        let total_pages = self.state.total_pages();
        let use_regex = self.state.use_regex;
        let case_sensitive = self.state.case_sensitive;
        let page_start = current_page * RESULTS_PER_PAGE;
        let selected_index = self.state.selected_index;
        let (query_empty, has_query) = self.query_edit_state(cx);
        let search_has_run = !self.state.query.is_empty();
        let error = self.state.error.clone();
        let modal_fit =
            crate::utils::fit_overlay_to_viewport(window.viewport_size(), 700.0, 600.0, 12.0);
        let current_query = self
            .query_input
            .as_ref()
            .map(|input| input.read(cx).value().to_string())
            .unwrap_or_else(|| self.state.query.clone());
        let filters = Self::render_filters(
            use_regex,
            case_sensitive,
            self.filters_panel_open,
            &current_query,
            self.state.channel_filter.as_deref(),
            &self.channels,
            cx,
        );
        let results = Self::render_results(
            &self.page_rows,
            &self.results_scroll,
            query_empty,
            search_has_run,
            error,
            page_start,
            selected_index,
            cx,
        );

        block_overlay_pointer_passthrough(
            div()
                .id("search-modal-overlay")
                .absolute()
                .inset_0()
                .bg(colors::backdrop())
                .flex()
                .items_center()
                .justify_center(),
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                this.close_and_restore_focus(window, cx);
                cx.notify();
                cx.stop_propagation();
            }),
        )
        .child(
            block_overlay_pointer_passthrough(
                div()
                    .id("search-modal")
                    .role(Role::Dialog)
                    .aria_label("Search messages")
                    .w(px(modal_fit.width))
                    .h(px(modal_fit.height))
                    .flex()
                    .flex_col()
                    .bg(colors::bg_elevated())
                    .rounded(Radii::lg())
                    .border_1()
                    .border_color(colors::border())
                    .shadow_xl()
                    .overflow_hidden(),
            )
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(self.render_header(cx))
            .child(self.render_search_bar(has_query, cx))
            .child(filters)
            .child(results)
            .child(self.render_pagination(current_page, total_pages, cx)),
        )
        .into_any_element()
    }
}

impl SearchModal {
    fn render_header(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let can_collapse = self.docked_channel.is_some();
        let entity = cx.entity();

        div()
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(colors::border())
            .child(
                div()
                    .id("search-modal-title")
                    .role(Role::Heading)
                    .aria_level(1)
                    .aria_label("Search messages")
                    .text_size(px(FontSize::XL))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::text_primary())
                    .child("Search Messages"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .when(can_collapse, |actions| {
                        actions.child(
                            div()
                                .id("search-collapse-btn")
                                .role(Role::Button)
                                .aria_label("Collapse search to this channel")
                                .cursor_pointer()
                                .px_2()
                                .py_1()
                                .rounded(Radii::sm())
                                .text_size(px(FontSize::MD))
                                .text_color(colors::text_secondary())
                                .hover(|s| s.bg(colors::bg_hover()))
                                .on_activate(cx.listener(|this, _, _window, cx| {
                                    this.collapse(cx);
                                    this.notify_docked_owner(cx);
                                    cx.notify();
                                }))
                                .on_a11y_action(AccessibleAction::Click, {
                                    let entity = entity.clone();
                                    move |_data, _window, app| {
                                        entity.update(app, |this, cx| {
                                            this.collapse(cx);
                                            this.notify_docked_owner(cx);
                                            cx.notify();
                                        });
                                    }
                                })
                                .child("Collapse"),
                        )
                    })
                    .child(
                        div()
                            .id("search-close-btn")
                            .role(Role::Button)
                            .aria_label("Close search")
                            .cursor_pointer()
                            .px_2()
                            .py_1()
                            .rounded(Radii::sm())
                            .hover(|s| s.bg(colors::bg_hover()))
                            .on_activate(cx.listener(|this, _, window, cx| {
                                this.close_and_restore_focus(window, cx);
                                cx.notify();
                            }))
                            .on_a11y_action(AccessibleAction::Click, move |_data, window, app| {
                                entity.update(app, |this, cx| {
                                    this.close_and_restore_focus(window, cx);
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .text_color(colors::text_muted())
                                    .child(crate::icons::CLOSE_GLYPH),
                            ),
                    ),
            )
    }

    fn render_search_bar(
        &mut self,
        has_query: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let query_input = self.query_input.clone();

        div()
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("search-query-input")
                    .flex_1()
                    .min_w_0()
                    .text_size(px(FontSize::MD))
                    .child(if let Some(input) = query_input.as_ref() {
                        Input::new(input)
                            .accessibility_label("Search messages")
                            .escape_passes()
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            )
            .when(has_query, |el| {
                el.child(
                    Button::new("search-clear-btn", "Clear")
                        .aria_label("Clear search query")
                        .on_accessible_activate(cx.listener(|this, _, window, cx| {
                            this.clear_query(window, cx);
                            cx.notify();
                        })),
                )
            })
            .child(
                Button::new("search-btn", "Search")
                    .variant(ButtonVariant::Primary)
                    .aria_label("Search messages")
                    .on_accessible_activate(cx.listener(|this, _, _window, cx| {
                        this.submit_query(cx);
                        cx.notify();
                    })),
            )
    }

    fn render_filters(
        use_regex: bool,
        case_sensitive: bool,
        filters_panel_open: bool,
        current_query: &str,
        channel_filter: Option<&str>,
        channels: &[String],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        const QUICK_FILTERS: &[(&str, &str)] = &[
            ("has:link", "Links"),
            ("has:emote", "Emotes"),
            ("has:mention", "Mentions"),
            ("has:reply", "Replies"),
            ("is:highlight", "Highlights"),
            ("is:sub", "Subs"),
            ("is:first-msg", "First msg"),
            ("is:deleted", "Deleted"),
            ("badge:moderator", "Mods"),
            ("badge:vip", "VIPs"),
            ("client:web", "Web"),
            ("client:mobile", "Mobile"),
            ("client:android", "Android"),
            ("client:ios", "iOS"),
            ("from:", "from:"),
            ("in:", "in:"),
        ];
        let active_tokens: Vec<String> = current_query
            .split_whitespace()
            .map(|token| token.to_ascii_lowercase())
            .collect();

        div()
            .w_full()
            .flex_shrink_0()
            .border_b_1()
            .border_color(colors::border())
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px_4()
                    .py_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new("regex-toggle", "Regex")
                            .aria_label("Use regular expression")
                            .toggled(use_regex)
                            .on_accessible_activate(cx.listener(|this, _, _window, cx| {
                                this.set_use_regex(!this.state.use_regex, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("case-sensitive-toggle", "Match case")
                            .toggled(case_sensitive)
                            .on_accessible_activate(cx.listener(|this, _, _window, cx| {
                                this.set_case_sensitive(!this.state.case_sensitive, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(
                            "search-filters-panel-toggle",
                            if filters_panel_open {
                                "Filters ▴"
                            } else {
                                "Filters ▾"
                            },
                        )
                        .aria_label("Toggle search filters panel")
                        .expanded(filters_panel_open)
                        .on_accessible_activate(cx.listener(|this, _, _window, cx| {
                            this.filters_panel_open = !this.filters_panel_open;
                            cx.notify();
                        })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(FontSize::MD))
                                    .text_color(colors::text_secondary())
                                    .child("Channel:"),
                            )
                            .child(Self::render_channel_dropdown(channel_filter, channels, cx)),
                    ),
            )
            .when(filters_panel_open, |container| {
                container.child(
                    div()
                        .id("search-filters-panel")
                        .w_full()
                        .px_4()
                        .pb_2p5()
                        .pt_1()
                        .flex()
                        .flex_wrap()
                        .gap_1p5()
                        .children(
                            QUICK_FILTERS
                                .iter()
                                .enumerate()
                                .map(|(idx, (token, label))| {
                                    let is_active = !token.ends_with(':')
                                        && active_tokens.iter().any(|part| part == token);
                                    let token_owned = (*token).to_string();
                                    div()
                                        .id(("search-filter-chip", idx))
                                        .role(Role::Button)
                                        .px_2()
                                        .py_0p5()
                                        .rounded(Radii::full())
                                        .cursor_pointer()
                                        .border_1()
                                        .border_color(if is_active {
                                            colors::accent()
                                        } else {
                                            colors::border()
                                        })
                                        .bg(if is_active {
                                            colors::accent().opacity(0.22)
                                        } else {
                                            colors::bg_surface()
                                        })
                                        .hover(|s| s.border_color(colors::accent()))
                                        .text_size(px(FontSize::SM))
                                        .text_color(if is_active {
                                            colors::text_primary()
                                        } else {
                                            colors::text_secondary()
                                        })
                                        .on_activate(cx.listener(move |this, _, window, cx| {
                                            this.toggle_query_filter_token(
                                                &token_owned,
                                                window,
                                                cx,
                                            );
                                        }))
                                        .child(*label)
                                }),
                        ),
                )
            })
    }

    fn render_channel_dropdown(
        current: Option<&str>,
        channels: &[String],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id("search-channel-filter")
            .role(Role::TabList)
            .aria_label("Channel filter")
            .aria_orientation(Orientation::Horizontal)
            .flex_1()
            .min_w_0()
            .overflow_x_scroll()
            .flex()
            .gap_1()
            .child(
                Self::channel_tab(
                    "channel-all".into(),
                    "All channels".into(),
                    current.is_none(),
                )
                .on_activate(cx.listener(|this, _, _window, cx| {
                    this.set_channel_filter(None, cx);
                    cx.notify();
                }))
                .child("All"),
            )
            .children(channels.iter().map(|ch| {
                let ch_clone = ch.clone();
                let label = SharedString::from(header_channel_label(ch, false));
                Self::channel_tab(
                    format!("channel-{ch}").into(),
                    label.clone(),
                    current == Some(ch.as_str()),
                )
                .on_activate(cx.listener(move |this, _, _window, cx| {
                    this.set_channel_filter(Some(ch_clone.clone()), cx);
                    cx.notify();
                }))
                .child(label)
            }))
    }

    fn channel_tab(id: SharedString, label: SharedString, selected: bool) -> Stateful<Div> {
        let state = if selected {
            colors::selected_control()
        } else {
            colors::secondary_control()
        };
        div()
            .id(id)
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(selected)
            .flex_shrink_0()
            .whitespace_nowrap()
            .px_2()
            .py_1()
            .text_size(px(FontSize::SM))
            .rounded(Radii::sm())
            .cursor_pointer()
            .bg(state.fill)
            .text_color(state.foreground)
            .hover(move |s| s.bg(state.hover_fill))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_results(
        rows: &[SearchResultRow],
        scroll: &ScrollHandle,
        query_empty: bool,
        search_has_run: bool,
        error: Option<String>,
        page_start: usize,
        selected_index: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id("search-results")
            .role(Role::ListBox)
            .aria_label("Search results")
            .aria_size_of_set(rows.len())
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .child(if rows.is_empty() {
                div()
                    .w_full()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_color(colors::text_muted())
                            .child(error.unwrap_or_else(|| {
                                if query_empty {
                                    "Enter a search query".to_string()
                                } else if !search_has_run {
                                    "Searching…".to_string()
                                } else {
                                    "No results found".to_string()
                                }
                            })),
                    )
                    .into_any_element()
            } else {
                div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .children(rows.iter().enumerate().map(|(idx, row)| {
                        let global_idx = page_start + idx;
                        Self::render_result_item(
                            idx,
                            global_idx,
                            row,
                            global_idx == selected_index,
                            cx,
                        )
                    }))
                    .into_any_element()
            })
    }

    fn render_result_item(
        idx: usize,
        global_idx: usize,
        row: &SearchResultRow,
        is_selected: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let channel = row.jump_channel.clone();
        let message_id = row.message_id.clone();

        div()
            .id(("search-result", idx))
            .role(Role::ListBoxOption)
            .aria_label(SharedString::from(format!(
                "{} in {} at {}: {}",
                row.display_name, row.channel_label, row.timestamp, row.preview
            )))
            .aria_selected(is_selected)
            .aria_position_in_set(idx + 1)
            .w_full()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(colors::border())
            .cursor_pointer()
            .when(is_selected, |s| s.bg(colors::accent_transparent(0.15)))
            .hover(|s| s.bg(colors::bg_hover()))
            .on_activate_without_tab_stop(cx.listener(move |this, _, window, cx| {
                backend::push_pending_search_jump(channel.to_string(), message_id.to_string());
                this.state.selected_index = global_idx;
                this.close_and_restore_focus(window, cx);
                cx.notify();
            }))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_muted())
                            .child(row.channel_label.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(FontSize::MD))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(row.user_color.unwrap_or_else(colors::text_primary))
                            .child(row.display_name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_muted())
                            .child(row.timestamp.clone()),
                    ),
            )
            .child(
                div()
                    .text_size(px(FontSize::MD))
                    .text_color(colors::text_secondary())
                    .child(row.preview.clone()),
            )
    }

    fn render_pagination(
        &mut self,
        current_page: usize,
        total_pages: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .w_full()
            .flex_shrink_0()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .justify_between()
            .border_t_1()
            .border_color(colors::border())
            .child(
                div()
                    .text_size(px(FontSize::MD))
                    .text_color(colors::text_muted())
                    .child(if self.state.error.is_some() {
                        "Invalid query".to_string()
                    } else {
                        format!(
                            "{} results, page {} of {}",
                            self.state.total_results,
                            current_page + 1,
                            total_pages
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("page-prev")
                            .px_3()
                            .py_1()
                            .rounded(Radii::sm())
                            .cursor_pointer()
                            .bg(colors::bg_surface())
                            .text_size(px(FontSize::MD))
                            .text_color(if current_page > 0 {
                                colors::text_primary()
                            } else {
                                colors::text_muted()
                            })
                            .hover(|s| {
                                if current_page > 0 {
                                    s.bg(colors::bg_hover())
                                } else {
                                    s
                                }
                            })
                            .on_activate(cx.listener(|this, _, _window, cx| {
                                if this.state.current_page > 0 {
                                    this.select_page(this.state.current_page - 1);
                                    cx.notify();
                                }
                            }))
                            .child("← Prev"),
                    )
                    .child(
                        div()
                            .id("page-next")
                            .px_3()
                            .py_1()
                            .rounded(Radii::sm())
                            .cursor_pointer()
                            .bg(colors::bg_surface())
                            .text_size(px(FontSize::MD))
                            .text_color(if current_page + 1 < total_pages {
                                colors::text_primary()
                            } else {
                                colors::text_muted()
                            })
                            .hover(|s| {
                                if current_page + 1 < total_pages {
                                    s.bg(colors::bg_hover())
                                } else {
                                    s
                                }
                            })
                            .on_activate(cx.listener(move |this, _, _window, cx| {
                                if this.state.current_page + 1 < total_pages {
                                    this.select_page(this.state.current_page + 1);
                                    cx.notify();
                                }
                            }))
                            .child("Next →"),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn modal_with_results(query: &str, count: usize) -> SearchModal {
        let mut modal = SearchModal::new(vec!["chan".to_string()]);
        modal.state.query = query.to_string();
        modal.state.results = vec![ChatMessage::default(); count];
        modal.state.total_results = count;
        modal
    }

    #[test]
    fn first_step_lands_on_the_newest_match_and_later_ones_advance() {
        let mut modal = modal_with_results("kappa", 3);
        let mut visited = Vec::new();
        for _ in 0..4 {
            modal.step_selection(true);
            visited.push(modal.state.selected_index);
        }
        assert_eq!(visited, [0, 1, 2, 0]);
    }

    #[test]
    fn the_bar_of_a_filtered_split_searches_the_rows_it_shows() {
        let row = |id: &str, content: &str| {
            Arc::new(ChatMessage {
                id: id.into(),
                content: content.into(),
                ..ChatMessage::default()
            })
        };
        let request = SearchRequest {
            query: "game".to_string(),
            use_regex: false,
            case_sensitive: false,
            channels: vec!["search_split_rows".to_string()],
            split_rows: Some(Arc::new(vec![
                row("old", "good game"),
                row("other", "hello"),
                row("new", "next game"),
            ])),
        };
        let matches = request.run().result.expect("a valid query");
        let ids: Vec<&str> = matches.messages.iter().map(|msg| msg.id.as_ref()).collect();
        assert_eq!(ids, ["new", "old"], "newest first");
    }

    #[test]
    fn moving_the_bar_searches_again_when_the_split_shows_other_rows() {
        let split = |id: u64| Some(EntityId::from(id));
        let shared = Some(7);
        // Splits with the same saved filters share one compiled filter.
        assert!(docked_rows_changed((split(1), shared), (split(2), shared)));
        assert!(docked_rows_changed((split(1), shared), (split(1), Some(8))));
        assert!(docked_rows_changed((split(1), shared), (split(1), None)));
        assert!(docked_rows_changed((split(1), None), (split(2), shared)));
        assert!(!docked_rows_changed((split(1), shared), (split(1), shared)));
        assert!(!docked_rows_changed((split(1), None), (split(2), None)));
    }

    #[test]
    fn a_chat_selection_becomes_a_one_line_query() {
        assert_eq!(selection_query(""), None);
        assert_eq!(selection_query(" \n\t"), None);
        assert_eq!(
            selection_query("\n  good game \nsecond message").as_deref(),
            Some("good game")
        );
        let long = "é".repeat(PREFILL_MAX_CHARS + 1);
        assert_eq!(
            selection_query(&long).map(|query| query.chars().count()),
            Some(PREFILL_MAX_CHARS)
        );
    }

    #[test]
    fn stepping_back_from_fresh_results_wraps_to_the_oldest() {
        let mut modal = modal_with_results("kappa", 3);
        modal.step_selection(false);
        assert_eq!(modal.state.selected_index, 2);
        modal.step_selection(false);
        assert_eq!(modal.state.selected_index, 1);
        modal.step_selection(true);
        assert_eq!(modal.state.selected_index, 2);
    }

    #[test]
    fn a_result_picked_in_the_dialog_is_not_visited_twice() {
        let mut modal = modal_with_results("kappa", 3);
        modal.select_next_result();
        assert_eq!(modal.state.selected_index, 1);
        modal.step_selection(true);
        assert_eq!(modal.state.selected_index, 2);
    }

    #[test]
    fn results_answer_only_the_query_and_filters_they_were_found_with() {
        let mut modal = modal_with_results("kappa", 1);
        assert!(modal.results_answer(" kappa "));
        assert!(!modal.results_answer("kapp"));
        modal.results_outdated = true;
        assert!(!modal.results_answer("kappa"));
        modal.reset_results();
        assert!(!modal.results_answer(""));
    }

    #[test]
    fn new_results_and_pages_are_read_from_the_top() {
        let mut modal = modal_with_results("kappa", RESULTS_PER_PAGE + 1);
        let scrolled = point(px(0.0), px(-120.0));
        modal.ensure_page_rows();
        modal.results_scroll.set_offset(scrolled);
        modal.ensure_page_rows();
        assert_eq!(modal.results_scroll.offset(), scrolled);

        modal.select_page(1);
        modal.ensure_page_rows();
        assert_eq!(modal.results_scroll.offset(), Point::default());

        modal.results_scroll.set_offset(scrolled);
        let outcome = SearchRequest {
            query: "kapp".to_string(),
            use_regex: false,
            case_sensitive: false,
            channels: Vec::new(),
            split_rows: None,
        }
        .run();
        modal.publish_search(outcome);
        modal.ensure_page_rows();
        assert_eq!(modal.results_scroll.offset(), Point::default());
    }

    #[test]
    fn an_invalid_query_keeps_the_results_it_could_not_replace() {
        let mut modal = modal_with_results("kappa", 2);
        let outcome = SearchRequest {
            query: "(".to_string(),
            use_regex: true,
            case_sensitive: false,
            channels: Vec::new(),
            split_rows: None,
        }
        .run();
        modal.publish_search(outcome);
        assert!(modal.state.error.is_some());
        assert_eq!(modal.state.results.len(), 2);
        assert!(!modal.results_answer("("));
        assert!(modal.results_answer("kappa"));
    }
}
