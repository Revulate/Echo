//! Transparent Streamer Overlay Window
//!
//! A borderless, transparent window for streamers to monitor chat while gaming.
//! It hosts a read-only [`ChatView`], so emotes, badges, highlights and filters
//! look as they do in a split. Closing it drops the view and its channel hold,
//! so a closed overlay has no task, timer or subscription left.

use crate::backend::settings::{self, SettingsEvent};
use crate::components::chat::ChatView;
use crate::components::ui::{Retarget, SingletonWindow};
use crate::state::{AppState, ChatStateEvent};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Spacing};
use crate::utils::persist_window_bounds;
use gpui::prelude::FluentBuilder;
use gpui::*;
#[cfg(target_os = "windows")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::error::RecvError;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::HWND;
#[cfg(target_os = "windows")]
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongW, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SetWindowLongW, SetWindowPos, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

/// Payload: the overlay's channel. The window keeps it set after applying it,
/// so it also answers which channel the open overlay shows.
static OVERLAY: SingletonWindow<String> = SingletonWindow::new();

const IDLE_FADE_DURATION: Duration = Duration::from_secs(5);
const IDLE_FADE_TICK: Duration = Duration::from_millis(100);

/// Background opacity, and what ghost mode lowers it to.
const BACKGROUND_OPACITY: f32 = 0.5;
const GHOST_BACKGROUND_OPACITY: f32 = 0.18;
const HEADER_HEIGHT: f32 = 24.0;

/// Open the overlay on `channel`, or close it when it already shows it.
pub fn toggle_overlay_window(channel: String, app_state: Entity<AppState>, cx: &mut App) {
    let channel = channel.trim_start_matches('#').to_lowercase();
    if channel.is_empty() {
        return;
    }

    let shows_channel = OVERLAY.with_pending(|current| current == Some(&channel));

    if !(OVERLAY.is_open() && shows_channel) {
        open_overlay_window(channel, app_state, cx);
    } else if !OVERLAY.close(cx) {
        release_overlay(&app_state, cx);
    }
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
}

impl OverlayConfig {
    fn from_settings() -> Self {
        Self {
            idle_fade_secs: settings::get_overlay_idle_fade_secs(),
            min_opacity: settings::get_overlay_min_opacity(),
            click_through: settings::get_overlay_click_through(),
            ghost_mode: settings::get_overlay_ghost_mode(),
        }
    }
}

fn open_overlay_window(channel: String, app_state: Entity<AppState>, cx: &mut App) {
    app_state.update(cx, |state, cx| {
        state.set_overlay_channel(Some(channel.clone()), cx);
    });

    let channel = match OVERLAY.retarget(channel, cx) {
        Retarget::Retargeted => return,
        Retarget::NotOpen(channel) => channel,
        Retarget::Stale(channel) => {
            OVERLAY.mark_closed();
            channel
        }
    };

    let (width, height) = settings::get_overlay_window_size();
    let (bounds, display_id) = crate::utils::popup_window_placement(
        settings::get_overlay_window_position(),
        size(px(width), px(height)),
        cx,
    );

    let view_app_state = app_state.clone();
    let opened = crate::components::ui::open_native_window(
        cx,
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some(format!("Chat - {}", channel).into()),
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
            OVERLAY.set_pending(channel.clone());
            OVERLAY.mark_open();
            cx.new(|cx| StreamerOverlay::new(channel, view_app_state, closed, cx))
        },
    );
    if let Err(error) = opened {
        crate::log_ui!(warn, "Failed to open the stream overlay: {error}");
        release_overlay(&app_state, cx);
    }
}

/// Forget the closed overlay and let its channel go.
fn release_overlay(app_state: &Entity<AppState>, cx: &mut App) {
    OVERLAY.mark_closed();
    if !crate::backend::is_shutdown_started() {
        app_state.update(cx, |state, cx| state.set_overlay_channel(None, cx));
    }
}

/// Streamer overlay window component
pub struct StreamerOverlay {
    app_state: Entity<AppState>,
    /// The channel's chat, drawn by the same renderer as a split.
    chat_view: Entity<ChatView>,
    /// Restarts the idle fade when the channel gets a message.
    _chat_activity: Subscription,
    channel: SharedString,
    config: OverlayConfig,
    /// Whether the native window title still lags the active channel
    title_dirty: bool,
    /// Applies settings edits as they happen.
    _settings_task: Option<Task<()>>,
    _window_closed: Subscription,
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
        channel: String,
        app_state: Entity<AppState>,
        window_closed: Subscription,
        cx: &mut Context<Self>,
    ) -> Self {
        let last_persisted_size = settings::get_overlay_window_size();
        let (chat_view, chat_activity) =
            Self::open_chat(&channel, &app_state, last_persisted_size.0, cx);
        let mut overlay = Self {
            app_state,
            chat_view,
            _chat_activity: chat_activity,
            channel: channel.into(),
            config: OverlayConfig::from_settings(),
            title_dirty: true,
            _settings_task: Self::listen_for_settings(cx),
            _window_closed: window_closed,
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
        channel: &str,
        app_state: &Entity<AppState>,
        width: f32,
        cx: &mut Context<Self>,
    ) -> (Entity<ChatView>, Subscription) {
        let chat_backend = app_state.read(cx).chat_backend.clone();
        let chat_state =
            chat_backend.update(cx, |backend, cx| backend.get_or_create_channel(channel, cx));
        let activity = cx.subscribe(&chat_state, |this, _, event: &ChatStateEvent, cx| {
            if matches!(event, ChatStateEvent::Added) {
                this.note_activity(cx);
                cx.notify();
            }
        });
        let chat_view = cx.new(|cx| {
            ChatView::new_overlay(
                channel.to_string(),
                app_state.clone(),
                chat_state,
                width,
                cx,
            )
        });
        (chat_view, activity)
    }

    /// A settings edit reaches this window at once: nothing else redraws it
    /// while the channel is quiet.
    fn listen_for_settings(cx: &mut Context<Self>) -> Option<Task<()>> {
        let mut events = settings::subscribe_settings()?;
        Some(cx.spawn(async move |this, cx| {
            loop {
                let overlay_changed = match events.recv().await {
                    Ok(event) => matches!(
                        event,
                        SettingsEvent::OverlaySettingsChanged
                            | SettingsEvent::AnimationPerformanceChanged
                    ),
                    Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => break,
                };
                if this
                    .update(cx, |overlay, cx| {
                        overlay.apply_settings(overlay_changed, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        }))
    }

    fn apply_settings(&mut self, overlay_changed: bool, cx: &mut Context<Self>) {
        if overlay_changed {
            self.config = OverlayConfig::from_settings();
            self.sync_reduced_motion(cx);
            self.schedule_idle_fade_waker(cx);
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

        window.set_window_title(&format!("Chat - {}", self.channel));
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

    fn apply_pending_channel_switch(&mut self, cx: &mut Context<Self>) {
        let Some(channel) = OVERLAY.take_pending() else {
            return;
        };
        if channel != self.channel.as_ref() {
            (self.chat_view, self._chat_activity) =
                Self::open_chat(&channel, &self.app_state, self.last_persisted_size.0, cx);
            self.channel = channel.clone().into();
            self.title_dirty = true;
            self.note_activity(cx);
        }
        OVERLAY.set_pending(channel);
    }
}

impl Render for StreamerOverlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.apply_pending_channel_switch(cx);
        if self.sync_reduced_motion(cx) {
            self.schedule_idle_fade_waker(cx);
        }
        self.sync_window_title(window);
        self.update_opacity();
        self.persist_window_bounds(window);
        self.sync_click_through(window);

        let (background_opacity, padding, header_height) = if self.config.ghost_mode {
            (GHOST_BACKGROUND_OPACITY, Spacing::XS_PLUS, 0.0)
        } else {
            (BACKGROUND_OPACITY, Spacing::SM, HEADER_HEIGHT)
        };
        let viewport = window.viewport_size();
        let inset = 2.0 * (padding + Spacing::HAIRLINE);
        let chat_width = (f32::from(viewport.width) - inset).max(1.0);
        let chat_height = (f32::from(viewport.height) - inset - header_height).max(1.0);
        let is_live = self
            .app_state
            .read(cx)
            .stream_info
            .get(self.channel.as_ref())
            .and_then(Option::as_ref)
            .is_some_and(|info| info.is_live);
        self.chat_view.update(cx, |view, cx| {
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
                        .child(self.channel.clone()),
                )
            })
            .child(self.chat_view.clone())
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
