//! Dedicated native popout window listing live followed Twitch channels.
//!
//! Opened through [`crate::components::ui::open_native_window`] so the shared
//! bounded URI image-cache provider is installed at the window root.

use crate::backend::followed_live::{self, FollowedLiveStatus, FollowedLiveStream};
use crate::components::ui::input::{Input, InputEvent, InputState};
use crate::components::ui::{Retarget, SingletonWindow};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels};
use gpui::prelude::FluentBuilder;
use gpui::*;
use std::sync::Arc;
use std::time::Duration;

static FOLLOWED_WINDOW: SingletonWindow<()> = SingletonWindow::new();

/// Open the dedicated Followed Channels window, or refocus it if already open.
pub fn open_followed_channels_window(cx: &mut App) {
    followed_live::refresh_if_stale();
    match FOLLOWED_WINDOW.retarget((), cx) {
        Retarget::Retargeted => return,
        Retarget::NotOpen(()) => {}
        Retarget::Stale(()) => {
            FOLLOWED_WINDOW.mark_closed();
        }
    }

    FOLLOWED_WINDOW.mark_open();

    let window_size = size(px(520.0), px(620.0));
    let (bounds, display_id) = crate::utils::popup_window_placement(None, window_size, cx);

    let open_result = crate::components::ui::open_native_window(
        cx,
        WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Followed Channels — Live".into()),
                appears_transparent: false,
                ..Default::default()
            }),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            focus: true,
            show: true,
            kind: WindowKind::Normal,
            is_movable: true,
            is_minimizable: true,
            display_id,
            window_background: WindowBackgroundAppearance::Opaque,
            app_id: Some(crate::identity::APP_ID.to_string()),
            window_min_size: Some(size(px(360.0), px(380.0))),
            ..Default::default()
        },
        |window, cx| {
            FOLLOWED_WINDOW.set_handle(window.window_handle());
            cx.new(FollowedChannelsWindow::new)
        },
    );

    if open_result.is_err() {
        FOLLOWED_WINDOW.mark_closed();
    }
}

struct FollowedChannelsWindow {
    focus_handle: FocusHandle,
    search_input: Option<Entity<InputState>>,
    _search_sub: Option<Subscription>,
    query: String,
    streams: Arc<Vec<FollowedLiveStream>>,
    status: FollowedLiveStatus,
    seen_version: u64,
    always_on_top: crate::components::ui::AlwaysOnTopFollower,
}

impl Drop for FollowedChannelsWindow {
    fn drop(&mut self) {
        FOLLOWED_WINDOW.mark_closed();
    }
}

impl FollowedChannelsWindow {
    fn new(cx: &mut Context<Self>) -> Self {
        let snapshot = followed_live::snapshot();
        let seen_version = followed_live::version();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let keep_going = this
                    .update(cx, |window, cx| {
                        let version = followed_live::version();
                        if version != window.seen_version {
                            window.reload_snapshot();
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !keep_going {
                    break;
                }
            }
        })
        .detach();

        Self {
            focus_handle: cx.focus_handle(),
            search_input: None,
            _search_sub: None,
            query: String::new(),
            streams: snapshot.streams,
            status: snapshot.status,
            seen_version,
            always_on_top: Default::default(),
        }
    }

    fn reload_snapshot(&mut self) {
        self.seen_version = followed_live::version();
        let snapshot = followed_live::snapshot();
        self.streams = snapshot.streams;
        self.status = snapshot.status;
    }

    fn ensure_search_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.search_input {
            return input.clone();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).with_placeholder("Filter live channels, game, or title…")
        });
        let sub = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        self.search_input = Some(input.clone());
        self._search_sub = Some(sub);
        input
    }
}

fn format_viewers(count: u32) -> String {
    if count >= 1_000_000 {
        format!("{:.1}M", count as f64 / 1_000_000.0)
    } else if count >= 1_000 {
        format!("{:.1}K", count as f64 / 1_000.0)
    } else {
        count.to_string()
    }
}

fn format_uptime(started_at_secs: i64) -> String {
    let now = chrono::Utc::now().timestamp();
    let elapsed = (now - started_at_secs).max(0);
    let hours = elapsed / 3600;
    let mins = (elapsed % 3600) / 60;
    if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

impl Render for FollowedChannelsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.always_on_top.sync(window);
        let search_input = self.ensure_search_input(window, cx);
        let hide_viewers = crate::backend::streamer_mode::should_hide_viewer_count();
        let q = self.query.trim().to_ascii_lowercase();
        let filtered: Vec<&FollowedLiveStream> = self
            .streams
            .iter()
            .filter(|stream| {
                if q.is_empty() {
                    return true;
                }
                stream.login.to_ascii_lowercase().contains(&q)
                    || stream.display_name.to_ascii_lowercase().contains(&q)
                    || stream.category.to_ascii_lowercase().contains(&q)
                    || stream.title.to_ascii_lowercase().contains(&q)
            })
            .collect();

        let status_note = match &self.status {
            FollowedLiveStatus::SignedOut => {
                Some("Sign in with Twitch to see live followed channels.".to_string())
            }
            FollowedLiveStatus::Loading => Some("Loading followed channels…".to_string()),
            FollowedLiveStatus::NeedsPermission => Some(
                "Reconnect your Twitch account to grant the followed-channels scope.".to_string(),
            ),
            FollowedLiveStatus::Unavailable => {
                Some("Followed channels are temporarily unavailable.".to_string())
            }
            FollowedLiveStatus::Ready if self.streams.is_empty() => {
                Some("None of your followed channels are live right now.".to_string())
            }
            FollowedLiveStatus::Ready if filtered.is_empty() => {
                Some("No live followed channels match your filter.".to_string())
            }
            FollowedLiveStatus::Ready => None,
        };

        let mut list = div()
            .id("followed-channels-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_1()
            .p_2();

        if let Some(note) = status_note {
            list = list.child(
                div()
                    .p_4()
                    .text_size(px(FontSize::MD))
                    .text_color(colors::text_muted())
                    .child(note),
            );
        } else {
            for stream in filtered {
                let login_for_tab = stream.login.clone();
                let login_for_popup = stream.login.clone();
                let login_for_browser = stream.login.clone();
                let display = stream.display_name.clone();
                let login_differs = !display.eq_ignore_ascii_case(&stream.login);
                let viewers_str = (!hide_viewers).then(|| format_viewers(stream.viewer_count));
                let uptime_str = (stream.started_at > 0).then(|| format_uptime(stream.started_at));

                list = list.child(
                    div()
                        .id(SharedString::from(format!("followed-row-{}", stream.login)))
                        .w_full()
                        .px_3()
                        .py_2()
                        .rounded(Radii::sm())
                        .bg(colors::bg_surface())
                        .border_1()
                        .border_color(colors::border())
                        .hover(|s| s.bg(colors::bg_hover()))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .w(px(8.0))
                                                .h(px(8.0))
                                                .rounded(Radii::full())
                                                .bg(colors::signal_red()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(FontSize::MD))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(colors::text_primary())
                                                .child(display),
                                        )
                                        .when(login_differs, |row| {
                                            row.child(
                                                div()
                                                    .text_size(px(FontSize::SM))
                                                    .text_color(colors::text_muted())
                                                    .child(format!("({})", stream.login)),
                                            )
                                        })
                                        .when_some(viewers_str, |row, viewers| {
                                            row.child(
                                                div()
                                                    .text_size(px(FontSize::SM))
                                                    .text_color(colors::signal_red())
                                                    .child(viewers),
                                            )
                                        })
                                        .when_some(uptime_str, |row, uptime| {
                                            row.child(
                                                div()
                                                    .text_size(px(FontSize::SM))
                                                    .text_color(colors::text_muted())
                                                    .child(uptime),
                                            )
                                        }),
                                )
                                .when(!stream.category.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(px(FontSize::SM))
                                            .text_color(colors::accent_text())
                                            .truncate()
                                            .child(stream.category.clone()),
                                    )
                                })
                                .when(!stream.title.is_empty(), |col| {
                                    col.child(
                                        div()
                                            .text_size(px(FontSize::SM))
                                            .text_color(colors::text_secondary())
                                            .truncate()
                                            .child(stream.title.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap_1()
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "followed-open-tab-{}",
                                            stream.login
                                        )))
                                        .px_2()
                                        .py_1()
                                        .rounded(Radii::xs())
                                        .bg(colors::accent().opacity(0.18))
                                        .hover(|s| s.bg(colors::accent().opacity(0.3)))
                                        .cursor_pointer()
                                        .text_size(px(FontSize::SM))
                                        .text_color(colors::accent_text())
                                        .child("Open")
                                        .on_click(move |_, _, _| {
                                            crate::backend::push_ui_action(
                                                crate::backend::UiAction::OpenChannelInNewTab {
                                                    channel: login_for_tab.clone(),
                                                },
                                            );
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "followed-popup-{}",
                                            stream.login
                                        )))
                                        .px_2()
                                        .py_1()
                                        .rounded(Radii::xs())
                                        .bg(colors::bg_elevated())
                                        .hover(|s| s.bg(colors::bg_hover()))
                                        .cursor_pointer()
                                        .text_size(px(FontSize::SM))
                                        .text_color(colors::text_primary())
                                        .child("Popup")
                                        .on_click(move |_, _, _| {
                                            crate::backend::push_ui_action(
                                                crate::backend::UiAction::OpenChannelPopup {
                                                    channel: login_for_popup.clone(),
                                                },
                                            );
                                        }),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "followed-web-{}",
                                            stream.login
                                        )))
                                        .px_2()
                                        .py_1()
                                        .rounded(Radii::xs())
                                        .bg(colors::bg_elevated())
                                        .hover(|s| s.bg(colors::bg_hover()))
                                        .cursor_pointer()
                                        .text_size(px(FontSize::SM))
                                        .text_color(colors::text_muted())
                                        .child("Web")
                                        .on_click(move |_, _, _| {
                                            crate::utils::open_url(&format!(
                                                "https://twitch.tv/{login_for_browser}"
                                            ));
                                        }),
                                ),
                        ),
                );
            }
        }

        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(colors::bg_elevated())
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(colors::border())
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&search_input)))
                    .child(
                        div()
                            .id("followed-window-refresh")
                            .px_2()
                            .py_1()
                            .rounded(Radii::xs())
                            .bg(colors::bg_surface())
                            .border_1()
                            .border_color(colors::border())
                            .hover(|s| s.bg(colors::bg_hover()))
                            .cursor_pointer()
                            .text_size(px(FontSize::SM))
                            .text_color(colors::text_primary())
                            .child("Refresh")
                            .on_click(cx.listener(|this, _, _, cx| {
                                followed_live::refresh_if_stale();
                                this.reload_snapshot();
                                cx.notify();
                            })),
                    ),
            )
            .child(list)
    }
}
