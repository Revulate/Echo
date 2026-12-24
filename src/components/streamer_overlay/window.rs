//! Transparent Streamer Overlay Window
//!
//! A borderless, transparent window for streamers to monitor chat while gaming.
//! It hosts a read-only [`ChatView`], so emotes, badges, highlights and filters
//! look as they do in a split. Closing it drops the view and its channel hold,
//! so a closed overlay has no task, timer or subscription left.

use crate::backend::browser_watching;
use crate::backend::hotkeys::{self, HotkeyAction, HotkeyMatchContext, MatchedHotkey};
use crate::backend::settings::{self, SettingsEvent};
use crate::backend::split_filters;
use crate::components::chat::ChatView;
use crate::components::ui::{Button, ButtonSize, ButtonVariant, Retarget, SingletonWindow};
use crate::managers::animation_focus;
use crate::state::{AppState, ChatStateEvent, is_placeholder};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use crate::utils::persist_window_bounds;
use echo_core::channel_identity::normalize_channel_key;
use echo_core::message::ChatMessage;
use gpui::prelude::FluentBuilder;
use gpui::*;
#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowLongW, SetWindowPos, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

/// The window keeps its payload set after applying it, so it also answers what
/// the open overlay shows.
static OVERLAY: SingletonWindow<OverlayTarget> = SingletonWindow::new();

const IDLE_FADE_DURATION: Duration = Duration::from_secs(5);
const IDLE_FADE_TICK: Duration = Duration::from_millis(100);

/// Share of the background opacity setting that ghost mode keeps.
const GHOST_BACKGROUND_SHARE: f32 = 0.36;
const HEADER_HEIGHT: f32 = 24.0;
/// How close to an edge a press resizes the overlay instead of moving it.
const RESIZE_BORDER: f32 = 8.0;

/// What the overlay shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverlayTarget {
    /// Lowercase login, never a layout placeholder.
    channel: String,
    /// Opened from a Watching split, so it moves on with the watched channel.
    follows_watching: bool,
    /// Ids of the filters of the split it was opened from, which it shows the
    /// channel through as well.
    filters: Vec<String>,
}

impl OverlayTarget {
    /// The target for a split whose layout value is `stored` and that has
    /// `filters` attached. `None` for an empty split, for Whispers and Mentions,
    /// which are not the stream's chat, and for a Watching split with nothing to
    /// show yet.
    pub fn for_split(stored: &str, filters: &[String]) -> Option<Self> {
        Self::resolve(stored, filters, browser_watching::current_channel)
    }

    fn resolve(
        stored: &str,
        filters: &[String],
        watched: impl FnOnce() -> Option<String>,
    ) -> Option<Self> {
        if is_placeholder(stored) || echo_core::channel_identity::is_feed_channel(stored) {
            return None;
        }
        let follows_watching = browser_watching::is_watching_channel(stored);
        let channel = if follows_watching {
            normalize_channel_key(&watched()?)
        } else {
            normalize_channel_key(stored)
        };
        (!channel.is_empty()).then_some(Self {
            channel,
            follows_watching,
            filters: filters.to_vec(),
        })
    }

    /// Whether an overlay on `self` shows the same rows as one on `other`.
    fn shows_same_as(&self, other: &Self) -> bool {
        self.channel == other.channel && self.filters == other.filters
    }

    /// The target after the watched channel became `watched`, if that moves it.
    fn moved_to(&self, watched: &str) -> Option<Self> {
        let channel = normalize_channel_key(watched);
        (self.follows_watching && !channel.is_empty() && channel != self.channel).then_some(Self {
            channel,
            follows_watching: true,
            filters: self.filters.clone(),
        })
    }

    /// Detach the filters `is_saved` does not know, as the splits do.
    fn detach_deleted_filters(&mut self, is_saved: impl Fn(&str) -> bool) {
        self.filters.retain(|id| is_saved(id));
    }
}

pub fn overlay_is_open() -> bool {
    OVERLAY.is_open()
}

/// Whether the overlay is open and shows the rows `target` asks for.
pub fn overlay_shows(target: &OverlayTarget) -> bool {
    OVERLAY.is_open()
        && OVERLAY
            .with_pending(|current| current.is_some_and(|current| current.shows_same_as(target)))
}

/// Open the overlay on `target`, or close it when it already shows that.
pub fn toggle_overlay_window(target: OverlayTarget, app_state: Entity<AppState>, cx: &mut App) {
    if !overlay_shows(&target) {
        open_overlay_window(target, app_state, cx);
    } else if !OVERLAY.close(cx) {
        release_overlay(&app_state, cx);
    }
}

/// Move an overlay opened from a Watching split to the newly watched channel.
/// It stays where it is while nothing is watched, and is not activated: the
/// user is in another window.
pub fn follow_watching_channel(watched: &str, app_state: &Entity<AppState>, cx: &mut App) {
    let Some(target) =
        OVERLAY.with_pending(|current| current.and_then(|current| current.moved_to(watched)))
    else {
        return;
    };
    app_state.update(cx, |state, cx| {
        state.set_overlay_channel(Some(target.channel.clone()), cx);
    });
    OVERLAY.set_pending(target);
    OVERLAY.refresh(cx);
}

/// Turn click-through on or off, for an open overlay and the next one.
/// Returns whether it is on now.
pub fn toggle_overlay_click_through() -> bool {
    let enabled = !settings::get_overlay_click_through();
    settings::set_overlay_click_through(enabled);
    enabled
}

/// The user's overlay settings, read again when they change.
#[derive(Clone, Copy, Debug)]
struct OverlayConfig {
    /// Idle fade timeout (seconds)
    idle_fade_secs: u64,
    /// Minimum opacity when faded
    min_opacity: f32,
    /// Whether the overlay should ignore mouse input
    click_through: bool,
    /// Whether to render a reduced "ghost" presentation
    ghost_mode: bool,
    /// Row size relative to chat's (percent)
    text_scale_percent: u16,
    background_opacity: f32,
}

impl OverlayConfig {
    fn from_settings() -> Self {
        Self {
            idle_fade_secs: settings::get_overlay_idle_fade_secs(),
            min_opacity: settings::get_overlay_min_opacity(),
            click_through: settings::get_overlay_click_through(),
            ghost_mode: settings::get_overlay_ghost_mode(),
            text_scale_percent: settings::get_overlay_text_scale_percent(),
            background_opacity: f32::from(settings::get_overlay_background_opacity_percent())
                / 100.0,
        }
    }
}

fn open_overlay_window(target: OverlayTarget, app_state: Entity<AppState>, cx: &mut App) {
    app_state.update(cx, |state, cx| {
        state.set_overlay_channel(Some(target.channel.clone()), cx);
    });

    let target = match OVERLAY.retarget(target, cx) {
        Retarget::Retargeted => return,
        Retarget::NotOpen(target) => target,
        Retarget::Stale(target) => {
            OVERLAY.mark_closed();
            target
        }
    };

    let (width, height) = settings::get_overlay_window_size();
    let (bounds, display_id) = crate::utils::free_window_placement(
        settings::get_overlay_window_position(),
        size(px(width), px(height)),
        cx,
    );

    let view_app_state = app_state.clone();
    let opened = crate::components::ui::open_native_window(
        cx,
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(format!("Chat - {}", target.channel).into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: true,
            display_id,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some(crate::identity::APP_ID.to_string()),
            window_min_size: Some(size(px(200.0), px(150.0))),
            ..Default::default()
        },
        move |window, cx| {
            crate::components::chat::canvas_renderer::initialize_font_metrics(window, cx);
            let handle = gpui::Window::window_handle(window);
            let close_app_state = view_app_state.clone();
            let closed = cx.on_window_closed(move |cx, window_id| {
                // A newer overlay may already have taken this one's place.
                if window_id == handle.window_id() && OVERLAY.handle() == Some(handle) {
                    release_overlay(&close_app_state, cx);
                }
            });
            OVERLAY.set_handle(handle);
            OVERLAY.set_pending(target.clone());
            OVERLAY.mark_open();
            cx.new(|cx| StreamerOverlay::new(target, view_app_state, closed, window, cx))
        },
    );
    match opened {
        // An open overlay lets animations run while Echo is out of focus.
        Ok(_) => animation_focus::sync(cx),
        Err(error) => {
            crate::log_ui!(warn, "Failed to open the stream overlay: {error}");
            release_overlay(&app_state, cx);
        }
    }
}

/// Forget the closed overlay and let its channel go.
fn release_overlay(app_state: &Entity<AppState>, cx: &mut App) {
    OVERLAY.mark_closed();
    if !crate::backend::is_shutdown_started() {
        app_state.update(cx, |state, cx| state.set_overlay_channel(None, cx));
        animation_focus::sync(cx);
    }
}

/// Tells arrivals the overlay draws from those it leaves out.
#[derive(Default)]
struct NewestRow {
    /// Id of the newest row that does not stay off the stream. It may have
    /// been deleted since.
    id: Option<Arc<str>>,
}

impl NewestRow {
    /// Move on to the end of `rows`. Returns whether the overlay draws any of
    /// the rows after the one known so far. When that one is gone, only an
    /// `appended` list has new rows for certain.
    fn advance(&mut self, rows: &[Arc<ChatMessage>], appended: bool) -> bool {
        let mut newest = None;
        let mut draws_new = false;
        for row in rows.iter().rev().filter(|row| !row.stays_off_stream()) {
            if self.id.as_ref() == Some(&row.id) {
                self.id = newest.or(self.id.take());
                return draws_new;
            }
            newest.get_or_insert_with(|| Arc::clone(&row.id));
            draws_new |= !row.flags.is_deleted;
        }
        let known = std::mem::replace(&mut self.id, newest);
        draws_new && (appended || known.is_none())
    }
}

/// Streamer overlay window component
pub struct StreamerOverlay {
    app_state: Entity<AppState>,
    /// The channel's chat, drawn by the same renderer as a split.
    chat_view: Entity<ChatView>,
    /// Restarts the idle fade when the overlay gets a message to show.
    _chat_activity: Subscription,
    /// What `chat_view` shows.
    target: OverlayTarget,
    /// Holds the keyboard while the overlay is the active window, so its own
    /// hotkeys work there too.
    focus_handle: FocusHandle,
    config: OverlayConfig,
    /// Whether the native window title still lags the active channel
    title_dirty: bool,
    /// Applies settings edits as they happen.
    _settings_task: Option<Task<()>>,
    _window_closed: Subscription,
    /// Whether the pointer is over the overlay.
    hovered: bool,
    /// The edge under the pointer, for its resize cursor.
    hovered_edge: Option<ResizeEdge>,
    /// Last activity time (for idle fade)
    last_activity: Instant,
    /// Current opacity
    opacity: f32,
    /// Whether decorative overlay motion currently follows the static policy.
    reduced_motion: bool,
    /// Last persisted window position
    last_persisted_position: Option<(f32, f32)>,
    /// Last persisted window size
    last_persisted_size: (f32, f32),
    /// Last click-through state applied to the native window
    last_click_through: Option<bool>,
    /// Replaces the previous bounded idle-fade task when new activity arrives.
    idle_fade_generation: u64,
    /// One-shot wake sequence: sleep until fading starts, repaint through the
    /// five-second transition only when decorative motion is enabled, then stop
    /// at terminal opacity.
    idle_fade_task: Option<Task<()>>,
}

impl StreamerOverlay {
    fn new(
        target: OverlayTarget,
        app_state: Entity<AppState>,
        window_closed: Subscription,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let last_persisted_size = settings::get_overlay_window_size();
        let (chat_view, chat_activity) =
            Self::open_chat(&target, &app_state, last_persisted_size.0, cx);
        let mut overlay = Self {
            app_state,
            chat_view,
            _chat_activity: chat_activity,
            target,
            focus_handle,
            config: OverlayConfig::from_settings(),
            title_dirty: true,
            _settings_task: Self::listen_for_settings(window, cx),
            _window_closed: window_closed,
            hovered: false,
            hovered_edge: None,
            last_activity: Instant::now(),
            opacity: 1.0,
            reduced_motion: Self::reduced_motion_policy(cx),
            last_persisted_position: settings::get_overlay_window_position(),
            last_persisted_size,
            last_click_through: None,
            idle_fade_generation: 0,
            idle_fade_task: None,
        };
        overlay.schedule_idle_fade_waker(cx);
        overlay
    }

    fn open_chat(
        target: &OverlayTarget,
        app_state: &Entity<AppState>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> (Entity<ChatView>, Subscription) {
        let chat_backend = app_state.read(cx).chat_backend.clone();
        let chat_state = chat_backend.update(cx, |backend, cx| {
            backend.get_or_create_channel(&target.channel, cx)
        });
        let chat_view = cx.new(|cx| {
            let mut view = ChatView::new_overlay(
                target.channel.clone(),
                app_state.clone(),
                chat_state.clone(),
                width,
                cx,
            );
            view.set_split_filter(split_filters::resolve(&target.filters), cx);
            view
        });
        let mut newest = NewestRow::default();
        newest.advance(&Self::rows(&chat_view, cx), false);
        // After the view, which has then filtered the new messages.
        let activity = cx.subscribe(&chat_state, move |this, _, event: &ChatStateEvent, cx| {
            let appended = match event {
                ChatStateEvent::Added => true,
                // A row left out so far may be one for viewers now.
                ChatStateEvent::Replaced | ChatStateEvent::Retokenized => false,
                ChatStateEvent::RowsRemoved(_)
                | ChatStateEvent::UserDecorationsChanged { .. }
                | ChatStateEvent::BadgeDecorationsChanged => return,
            };
            if newest.advance(&Self::rows(&this.chat_view, cx), appended) {
                this.note_activity(cx);
                cx.notify();
            }
        });
        (chat_view, activity)
    }

    /// The channel's rows as the split's filters let them through, before the
    /// canvas leaves out what must not appear on a stream.
    fn rows(chat_view: &Entity<ChatView>, cx: &App) -> Arc<Vec<Arc<ChatMessage>>> {
        let view = chat_view.read(cx);
        view.filtered_rows()
            .unwrap_or_else(|| Arc::clone(&view.chat_state.read(cx).messages))
    }

    /// Apply edited filter rules and detach deleted ones, as
    /// `EchoApp::sync_split_filters` does for the splits.
    fn sync_filters(&mut self, cx: &mut Context<Self>) {
        let saved = settings::get_split_filters();
        let is_saved = |id: &str| saved.iter().any(|filter| filter.id == id);
        self.target.detach_deleted_filters(is_saved);
        if let Some(mut current) = OVERLAY.take_pending() {
            current.detach_deleted_filters(is_saved);
            OVERLAY.set_pending(current);
        }
        let filter = split_filters::resolve(&self.target.filters);
        self.chat_view
            .update(cx, |view, cx| view.set_split_filter(filter, cx));
    }

    /// A settings edit reaches this window at once: nothing else redraws it
    /// while the channel is quiet.
    fn listen_for_settings(window: &Window, cx: &mut Context<Self>) -> Option<Task<()>> {
        let mut events = settings::subscribe_settings()?;
        Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                let (overlay_changed, filters_changed) = match events.recv().await {
                    Ok(event) => (
                        matches!(
                            event,
                            SettingsEvent::OverlaySettingsChanged
                                | SettingsEvent::AnimationPerformanceChanged
                        ),
                        matches!(event, SettingsEvent::FiltersChanged),
                    ),
                    Err(RecvError::Lagged(_)) => (true, true),
                    Err(RecvError::Closed) => break,
                };
                if this
                    .update_in(cx, |overlay, window, cx| {
                        overlay.apply_settings(overlay_changed, filters_changed, window, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }))
    }

    fn apply_settings(
        &mut self,
        overlay_changed: bool,
        filters_changed: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if overlay_changed {
            self.config = OverlayConfig::from_settings();
            if self.config.click_through {
                self.hovered = false;
                self.hovered_edge = None;
            }
            // Not left to the next frame: the window must catch the mouse again
            // even while something covers it.
            self.sync_click_through(window);
            self.sync_reduced_motion(cx);
            self.schedule_idle_fade_waker(cx);
        }
        if filters_changed {
            self.sync_filters(cx);
        }
        // The message canvas is a cached view, so it needs its own notify to
        // pick up a new theme, font size or timestamp setting.
        crate::components::chat::canvas_renderer::global_layout_cache::maybe_invalidate_for_settings_change();
        let canvas = self.chat_view.read(cx).canvas_list.clone();
        canvas.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn sync_window_title(&mut self, window: &mut Window) {
        if !self.title_dirty {
            return;
        }

        window.set_window_title(&format!("Chat - {}", self.target.channel));
        self.title_dirty = false;
    }

    fn reduced_motion_policy(cx: &App) -> bool {
        cx.reduce_motion() || settings::get_reduce_decorative_motion()
    }

    /// Synchronize the explicit Echo setting with GPUI's app-wide motion policy.
    fn sync_reduced_motion(&mut self, cx: &App) -> bool {
        let reduced_motion = Self::reduced_motion_policy(cx);
        let changed = self.reduced_motion != reduced_motion;
        self.reduced_motion = reduced_motion;
        changed
    }

    /// Update idle fade.
    fn update_opacity(&mut self) -> bool {
        let previous = self.opacity;
        if self.config.idle_fade_secs == 0 {
            self.opacity = 1.0;
            return self.opacity != previous;
        }

        let idle_duration = self.last_activity.elapsed();
        let fade_start = Duration::from_secs(self.config.idle_fade_secs);
        let fade_duration = IDLE_FADE_DURATION;

        if (self.reduced_motion && idle_duration >= fade_start)
            || idle_duration > fade_start + fade_duration
        {
            self.opacity = self.config.min_opacity;
        } else if idle_duration > fade_start {
            let fade_progress =
                (idle_duration - fade_start).as_secs_f32() / fade_duration.as_secs_f32();
            self.opacity = 1.0 - (1.0 - self.config.min_opacity) * fade_progress;
        } else {
            self.opacity = 1.0;
        }

        self.opacity != previous
    }

    fn note_activity(&mut self, cx: &mut Context<Self>) {
        self.last_activity = Instant::now();
        self.opacity = 1.0;
        self.schedule_idle_fade_waker(cx);
    }

    fn next_idle_fade_wake(&self) -> Option<Duration> {
        if self.config.idle_fade_secs == 0 || self.config.min_opacity >= 1.0 {
            return None;
        }

        let fade_start = Duration::from_secs(self.config.idle_fade_secs);
        let elapsed = self.last_activity.elapsed();
        if elapsed < fade_start {
            return Some(fade_start - elapsed);
        }

        if self.reduced_motion {
            return None;
        }

        (elapsed < fade_start + IDLE_FADE_DURATION).then_some(IDLE_FADE_TICK)
    }

    fn schedule_idle_fade_waker(&mut self, cx: &mut Context<Self>) {
        self.idle_fade_generation = self.idle_fade_generation.wrapping_add(1);
        self.idle_fade_task.take();

        let Some(initial_delay) = self.next_idle_fade_wake() else {
            return;
        };
        let generation = self.idle_fade_generation;
        self.idle_fade_task = Some(cx.spawn(async move |this, cx| {
            let mut delay = initial_delay;
            loop {
                cx.background_executor().timer(delay).await;

                let next_delay = this
                    .update(cx, |overlay, cx| {
                        if overlay.idle_fade_generation != generation {
                            return None;
                        }

                        if overlay.update_opacity() {
                            crate::backend::metrics::record_ui_notify_source(
                                "streamer_overlay.idle_fade_waker",
                            );
                            cx.notify();
                        }
                        overlay.next_idle_fade_wake()
                    })
                    .ok()
                    .flatten();

                let Some(next_delay) = next_delay else {
                    break;
                };
                delay = next_delay;
            }
        }));
    }

    fn persist_window_bounds(&mut self, window: &Window) {
        persist_window_bounds(
            window,
            &mut self.last_persisted_position,
            &mut self.last_persisted_size,
            settings::set_overlay_window_position,
            settings::set_overlay_window_size,
        );
    }

    fn sync_click_through(&mut self, window: &Window) {
        if self.last_click_through == Some(self.config.click_through) {
            return;
        }

        apply_overlay_click_through(window, self.config.click_through);
        self.last_click_through = Some(self.config.click_through);
    }

    fn apply_pending_target(&mut self, cx: &mut Context<Self>) {
        let Some(target) = OVERLAY.take_pending() else {
            return;
        };
        if !target.shows_same_as(&self.target) {
            (self.chat_view, self._chat_activity) =
                Self::open_chat(&target, &self.app_state, self.last_persisted_size.0, cx);
            self.target = target.clone();
            self.title_dirty = true;
            self.note_activity(cx);
        }
        OVERLAY.set_pending(target);
    }

    /// The pointer shows the close button and brings a faded overlay back.
    fn on_hover(&mut self, hovered: &bool, _window: &mut Window, cx: &mut Context<Self>) {
        self.hovered = *hovered;
        self.note_activity(cx);
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edge = resize_edge_at(event.position, window.viewport_size());
        if self.hovered_edge != edge {
            self.hovered_edge = edge;
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.is_held {
            return;
        }
        let context = HotkeyMatchContext {
            allow_global: true,
            has_active_split: true,
            ..Default::default()
        };
        match hotkeys::match_key_event(event, context, false) {
            Some(MatchedHotkey::Builtin(HotkeyAction::ToggleOverlayClickThrough)) => {
                toggle_overlay_click_through();
            }
            Some(MatchedHotkey::Builtin(HotkeyAction::ToggleStreamerOverlay)) => {
                window.remove_window();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn render_close_button(&self, padding: f32) -> impl IntoElement + use<> {
        div().absolute().top(px(padding)).right(px(padding)).child(
            Button::icon_only("streamer-overlay-close", "icons/x.svg", "Close overlay")
                .size(ButtonSize::Xs)
                .variant(ButtonVariant::Ghost)
                .on_accessible_activate(|_, window, _| window.remove_window()),
        )
    }
}

/// A press anywhere on the overlay moves it, or resizes it near an edge.
fn start_move_or_resize(event: &MouseDownEvent, window: &mut Window, _cx: &mut App) {
    match resize_edge_at(event.position, window.viewport_size()) {
        Some(edge) => window.start_window_resize(edge),
        None => window.start_window_move(),
    }
}

fn resize_edge_at(position: Point<Pixels>, window: Size<Pixels>) -> Option<ResizeEdge> {
    let border = px(RESIZE_BORDER);
    let left = position.x < border;
    let right = position.x >= window.width - border;
    let top = position.y < border;
    let bottom = position.y >= window.height - border;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => ResizeEdge::TopLeft,
        (true, _, _, true) => ResizeEdge::BottomLeft,
        (_, true, true, _) => ResizeEdge::TopRight,
        (_, true, _, true) => ResizeEdge::BottomRight,
        (true, ..) => ResizeEdge::Left,
        (_, true, ..) => ResizeEdge::Right,
        (_, _, true, _) => ResizeEdge::Top,
        (_, _, _, true) => ResizeEdge::Bottom,
        _ => return None,
    })
}

fn resize_cursor(edge: ResizeEdge) -> CursorStyle {
    match edge {
        ResizeEdge::Left | ResizeEdge::Right => CursorStyle::ResizeLeftRight,
        ResizeEdge::Top | ResizeEdge::Bottom => CursorStyle::ResizeUpDown,
        ResizeEdge::TopLeft | ResizeEdge::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeEdge::TopRight | ResizeEdge::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
    }
}

impl Render for StreamerOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending_target(cx);
        if self.sync_reduced_motion(cx) {
            self.schedule_idle_fade_waker(cx);
        }
        self.sync_window_title(window);
        self.update_opacity();
        self.persist_window_bounds(window);
        self.sync_click_through(window);

        let background_opacity = self.config.background_opacity;
        let (background_opacity, padding, header_height) = if self.config.ghost_mode {
            (
                background_opacity * GHOST_BACKGROUND_SHARE,
                Spacing::XS_PLUS,
                0.0,
            )
        } else {
            (background_opacity, Spacing::SM, HEADER_HEIGHT)
        };
        let viewport = window.viewport_size();
        let inset = 2.0 * (padding + Spacing::HAIRLINE);
        let chat_width = (f32::from(viewport.width) - inset).max(1.0);
        let chat_height = (f32::from(viewport.height) - inset - header_height).max(1.0);
        let is_live = self
            .app_state
            .read(cx)
            .stream_info
            .get(&self.target.channel)
            .and_then(Option::as_ref)
            .is_some_and(|info| info.is_live);
        let text_scale_percent = self.config.text_scale_percent;
        self.chat_view.update(cx, |view, cx| {
            view.canvas_list.update(cx, |list, _| {
                list.set_text_scale_percent(text_scale_percent)
            });
            view.update_render_params(
                chat_width,
                chat_height,
                true,
                settings::should_show_message_timestamps(is_live),
                true,
                cx,
            );
        });

        // The opacity applies to everything inside, emote images included.
        div()
            .id("streamer-overlay")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .relative()
            .size_full()
            .opacity(self.opacity)
            .bg(colors::bg_void().opacity(background_opacity))
            .rounded(Radii::lg())
            .border_1()
            .border_color(colors::text_primary().opacity(0.12))
            .p(px(padding))
            .flex()
            .flex_col()
            .overflow_hidden()
            .when(!self.config.click_through, |panel| {
                panel
                    .cursor(self.hovered_edge.map_or(CursorStyle::Arrow, resize_cursor))
                    .on_hover(cx.listener(Self::on_hover))
                    .on_mouse_move(cx.listener(Self::on_mouse_move))
                    .on_mouse_down(MouseButton::Left, start_move_or_resize)
            })
            .when(!self.config.ghost_mode, |panel| {
                panel.child(
                    div()
                        .h(px(header_height))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .text_size(px(FontSize::SM))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors::text_primary())
                        .child(SharedString::from(&self.target.channel)),
                )
            })
            .child(self.chat_view.clone())
            .when(self.hovered && !self.config.ghost_mode, |panel| {
                panel.child(self.render_close_button(padding))
            })
    }
}

#[cfg(target_os = "windows")]
fn overlay_hwnd(window: &Window) -> Option<HWND> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(HWND(win32.hwnd.get() as *mut core::ffi::c_void)),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn apply_overlay_click_through(window: &Window, enabled: bool) {
    let Some(hwnd) = overlay_hwnd(window) else {
        return;
    };

    // SAFETY: `hwnd` is this overlay's live window handle; only its extended style bits are read and written.
    unsafe {
        let mut exstyle = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        exstyle |= WS_EX_LAYERED.0;
        if enabled {
            exstyle |= WS_EX_TRANSPARENT.0;
        } else {
            exstyle &= !WS_EX_TRANSPARENT.0;
        }

        let _ = SetWindowLongW(hwnd, GWL_EXSTYLE, exstyle as i32);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn apply_overlay_click_through(_window: &Window, _enabled: bool) {}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn target(channel: &str, follows_watching: bool) -> OverlayTarget {
        OverlayTarget {
            channel: channel.to_string(),
            follows_watching,
            filters: Vec::new(),
        }
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn an_overlay_never_targets_a_layout_placeholder() {
        let watching = browser_watching::WATCHING_CHANNEL;
        let resolve = |stored: &str, watched: Option<&str>| {
            OverlayTarget::resolve(stored, &[], || watched.map(str::to_string))
        };

        assert_eq!(resolve("__empty_0__", Some("beta")), None);
        for feed in [
            echo_core::channel_identity::MENTIONS_CHANNEL,
            echo_core::channel_identity::WHISPERS_CHANNEL,
        ] {
            assert_eq!(resolve(feed, None), None, "{feed}");
        }
        assert_eq!(resolve(watching, None), None);
        assert_eq!(resolve("#", None), None);
        assert_eq!(resolve(watching, Some("beta")), Some(target("beta", true)));
        assert_eq!(
            resolve("#Alpha", Some("beta")),
            Some(target("alpha", false))
        );
    }

    #[test]
    fn only_an_overlay_opened_from_a_watching_split_follows_it() {
        assert_eq!(
            target("alpha", true).moved_to("beta"),
            Some(target("beta", true))
        );
        assert_eq!(target("alpha", true).moved_to("Alpha"), None);
        assert_eq!(target("alpha", false).moved_to("beta"), None);
    }

    #[test]
    fn an_overlay_shows_what_its_split_lets_through() {
        let from_split = |filters: &[&str]| {
            OverlayTarget::resolve("alpha", &ids(filters), || None).expect("a channel")
        };
        let filtered = from_split(&["mods", "subs"]);
        assert_eq!(filtered.filters, ids(&["mods", "subs"]));
        assert!(filtered.shows_same_as(&from_split(&["mods", "subs"])));
        // The same channel through other filters is something else to show.
        assert!(!filtered.shows_same_as(&from_split(&[])));

        let watching = browser_watching::WATCHING_CHANNEL;
        let mut target = OverlayTarget::resolve(watching, &ids(&["mods", "subs"]), || {
            Some("beta".to_string())
        })
        .and_then(|target| target.moved_to("gamma"))
        .expect("the watched channel");
        assert_eq!(target.filters, ids(&["mods", "subs"]));
        target.detach_deleted_filters(|id| id == "subs");
        assert_eq!(target.filters, ids(&["subs"]));
    }

    fn row(id: &str, set: impl FnOnce(&mut ChatMessage)) -> Arc<ChatMessage> {
        let mut message = ChatMessage {
            id: Arc::from(id),
            ..Default::default()
        };
        set(&mut message);
        Arc::new(message)
    }

    #[test]
    fn only_a_row_the_overlay_draws_counts_as_activity() {
        let private = |id: &str| row(id, |message| message.flags.is_private = true);
        let mut newest = NewestRow::default();
        let mut rows = vec![row("old", |_| {})];
        newest.advance(&rows, false);

        rows.push(private("whisper"));
        assert!(!newest.advance(&rows, true));
        rows.push(row("ban", |message| {
            message.flags.is_moderators_only = true;
        }));
        assert!(!newest.advance(&rows, true));
        rows.push(row(
            &echo_core::message::deletion_notice_id("gone"),
            |message| message.flags.is_system = true,
        ));
        assert!(!newest.advance(&rows, true));

        // Also when something left out arrives after it.
        rows.push(row("chat", |_| {}));
        rows.push(private("upload"));
        assert!(newest.advance(&rows, true));
        rows.push(private("connected"));
        assert!(!newest.advance(&rows, true));
        // The buffer dropped its oldest rows.
        rows.drain(..4);
        rows.push(row("next", |_| {}));
        assert!(newest.advance(&rows, true));
    }

    #[test]
    fn a_first_message_is_activity_and_a_private_one_is_not() {
        let mut newest = NewestRow::default();
        let mut rows = vec![row("connected", |message| message.flags.is_private = true)];
        assert!(!newest.advance(&rows, true));
        rows.push(row("first", |_| {}));
        assert!(newest.advance(&rows, true));
    }

    #[test]
    fn a_row_that_becomes_public_is_activity_and_a_removal_is_not() {
        let mut newest = NewestRow::default();
        let mut rows = vec![
            row("old", |_| {}),
            row("chat", |_| {}),
            row("slow mode", |message| message.flags.is_private = true),
        ];
        newest.advance(&rows, false);

        rows[2] = row("slow mode", |_| {});
        assert!(newest.advance(&rows, false));
        assert!(!newest.advance(&rows, false));

        // Neither a deleted row nor one that leaves the list brings older
        // rows back as new ones.
        rows[2] = row("slow mode", |message| message.flags.is_deleted = true);
        assert!(!newest.advance(&rows, false));
        rows.pop();
        assert!(!newest.advance(&rows, false));
        rows.push(row("whisper", |message| message.flags.is_private = true));
        assert!(!newest.advance(&rows, true));
    }

    #[test]
    fn a_press_resizes_at_every_edge_and_moves_inside() {
        let window = size(px(400.0), px(300.0));
        let at = |x: f32, y: f32| resize_edge_at(point(px(x), px(y)), window);

        assert_eq!(at(200.0, 150.0), None);
        assert_eq!(at(RESIZE_BORDER, RESIZE_BORDER), None);
        assert_eq!(at(2.0, 150.0), Some(ResizeEdge::Left));
        assert_eq!(at(398.0, 150.0), Some(ResizeEdge::Right));
        assert_eq!(at(200.0, 2.0), Some(ResizeEdge::Top));
        assert_eq!(at(200.0, 298.0), Some(ResizeEdge::Bottom));
        assert_eq!(at(2.0, 2.0), Some(ResizeEdge::TopLeft));
        assert_eq!(at(398.0, 2.0), Some(ResizeEdge::TopRight));
        assert_eq!(at(2.0, 298.0), Some(ResizeEdge::BottomLeft));
        assert_eq!(at(398.0, 298.0), Some(ResizeEdge::BottomRight));
    }
}
