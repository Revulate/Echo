//! The unified header of a chat split:
//! - Channel name and stream status
//! - Stream title (when live)
//! - Metadata: game, uptime, viewer count
//! - Settings dropdown and close button
//! - Drag-to-split gesture support
#![allow(clippy::too_many_arguments)]

use super::chat_settings_bar::{active_room_state_label_count, render_chat_settings_tags_inline};
use super::chat_ui::{
    HEADER_STATUS_DOT_SIZE_PX, HeaderMetadataPlan, estimate_header_text_width,
    header_channel_label, header_stream_status_label, render_header_metadata,
    render_header_metadata_compact, render_header_metadata_planned, render_header_stream_status,
    render_header_title,
};
use crate::backend::irc::room_state::RoomState;
use crate::backend::{self, StreamInfo};
use crate::components::overlays::{
    clear_global_tooltip, clear_global_tooltip_if_source_in_window, show_stream_header_tooltip,
    show_text_tooltip,
};
use crate::components::ui::{
    Button, ButtonExt, ButtonSize, ButtonVariant, ChipSize, ChipTone, chip_button,
};
use crate::config;
use crate::managers::split_layout_manager::PathKey;
use crate::managers::{OverlayManager, SplitLayoutManager};
use crate::theme::colors;
use crate::theme::tokens::{FontSize, Radii, RadiiPixels, Sizes, Spacing};
use gpui::prelude::FluentBuilder;
use gpui::*;

/// Layouts used by the *native channel popup*, which stays independently
/// adaptive: it has no composer rail of its own, so it keeps the inline
/// room-state tags and gains an extra row when they would crowd the context.
///
/// Main split headers don't use this enum. They are a fixed 28px or 40px
/// row whose contents follow [`HeaderWidthBand`], and their ROOMSTATE lives in
/// the composer's `RoomStateIndicator` rail instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelHeaderLayout {
    Standard,
    ExpandedNarrow,
}

impl ChannelHeaderLayout {
    pub const STANDARD_HEIGHT: f32 = 48.0;
    pub const EXPANDED_NARROW_HEIGHT: f32 = 68.0;
    pub const ONE_LINE_HEIGHT: f32 = 28.0;

    pub fn for_popup_width(width: f32, room_state: Option<&RoomState>) -> Self {
        if width < 620.0 && active_room_state_label_count(room_state) > 0 {
            Self::ExpandedNarrow
        } else {
            Self::Standard
        }
    }

    pub fn height(self) -> f32 {
        match self {
            Self::Standard => Self::STANDARD_HEIGHT,
            Self::ExpandedNarrow => Self::EXPANDED_NARROW_HEIGHT,
        }
    }

    pub fn is_expanded(self) -> bool {
        self == Self::ExpandedNarrow
    }
}

/// Split-width bands for the main header.
///
/// The header's contents depend only on how wide *this* split is, never on how
/// many chat modes the channel happens to have active. Stream information is
/// never dropped by band: while live, every band from `Tiny` up shows the title,
/// category, live duration, and viewer count. The title takes only the space
/// the short metadata leaves and truncates first; the category truncates next.
///
/// | Band | Width | Persistent content |
/// |---|---|---|
/// | `Wide` | `>=720` | dot, channel, title, LIVE/OFFLINE chip, category, uptime, viewers, chatters, add split, pin, hide header, menu, close |
/// | `Medium` | `480-719` | as `Wide` without chatters |
/// | `Narrow` | `320-479` | as `Medium` with compact metadata labels, without add split (and without the chip in one-line mode) |
/// | `Tiny` | `240-319` | as `Narrow` |
/// | `Micro` | `<240` | channel, compact uptime and viewers, pin, hide header, menu (close moves into the menu) |
///
/// The pin toggle is in every band whenever the channel has a pinned message,
/// and never moves into the menu. It sits just left of hide header, so the
/// band-gated buttons come and go to its left. The `Edit` and `Shared N`
/// buttons, the MOD chip and the mark of a filtered split are not band-gated:
/// they stay while the row has room for them and give way before anything else
/// ([`HeaderActionPlan`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum HeaderWidthBand {
    Micro,
    Tiny,
    Narrow,
    Medium,
    Wide,
}

impl HeaderWidthBand {
    pub fn for_width(width: f32) -> Self {
        if width >= 720.0 {
            Self::Wide
        } else if width >= 480.0 {
            Self::Medium
        } else if width >= 320.0 {
            Self::Narrow
        } else if width >= 240.0 {
            Self::Tiny
        } else {
            Self::Micro
        }
    }

    /// The narrowest band spends its width on the channel name.
    pub fn shows_status_dot(self) -> bool {
        self >= Self::Tiny
    }

    /// The title always renders from `Tiny` up; it is the flexible item that
    /// truncates, never the metadata beside it.
    pub fn shows_title(self) -> bool {
        self >= Self::Tiny
    }

    /// The LIVE/OFFLINE chip duplicates the status dot, so it is the first
    /// thing a crowded row gives up.
    pub fn shows_status_chip(self, one_line: bool) -> bool {
        if one_line {
            self >= Self::Medium
        } else {
            self >= Self::Tiny
        }
    }

    /// Every band keeps the live statistics; only `Micro` drops the category.
    pub fn metadata_plan(self) -> HeaderMetadataPlan {
        if self == Self::Micro {
            HeaderMetadataPlan::LIVE_STATS
        } else {
            HeaderMetadataPlan::ALL
        }
    }

    /// `Live for 2h5m` / `1.2K viewers` from `Medium` up; `2h5m` / `1.2K`
    /// below it and in one-line headers.
    pub fn compact_metadata(self, one_line: bool) -> bool {
        one_line || self <= Self::Narrow
    }

    /// The first action to move into the ellipsis menu.
    pub fn shows_chatters_button(self) -> bool {
        self == Self::Wide
    }

    /// Add split stays visible while a medium-width header still has room for
    /// the channel context and its persistent actions.
    pub fn shows_add_split_button(self) -> bool {
        self >= Self::Medium
    }

    /// Below 240px the close action lives in the menu instead.
    pub fn shows_close_button(self) -> bool {
        self >= Self::Tiny
    }

    /// Fraction of the header the channel name may occupy.
    fn channel_width_fraction(self) -> f32 {
        match self {
            Self::Wide | Self::Medium => 0.32,
            _ => 0.42,
        }
    }
}

pub fn main_split_header_height(compact_one_line: bool) -> f32 {
    if compact_one_line {
        ChannelHeaderLayout::ONE_LINE_HEIGHT
    } else {
        config::MAIN_SPLIT_HEADER_STANDARD_HEIGHT_PX
    }
}

/// Attach the shared rich channel tooltip to a header context region.
///
/// The tooltip covers the channel/title/status region only - action buttons are
/// siblings with their own text tooltips - and it always carries the complete
/// information, including the untruncated title and category.
/// Streamer-mode suppression of viewer count and duration is preserved by the
/// tooltip renderer itself.
fn with_header_stream_tooltip(
    element: Stateful<Div>,
    tooltip_source: String,
    channel: &str,
    stream_info: Option<&StreamInfo>,
    is_placeholder: bool,
    hide_viewer_stats: bool,
) -> Stateful<Div> {
    if is_placeholder {
        return element;
    }
    let channel = channel.to_string();
    let stream_info = stream_info.cloned();
    element.on_hover(move |hovered, window, _app| {
        if *hovered {
            show_stream_header_tooltip(
                window.window_handle(),
                tooltip_source.clone(),
                channel.clone(),
                stream_info.clone(),
                hide_viewer_stats,
                window.mouse_position(),
            );
        } else {
            clear_global_tooltip_if_source_in_window(window.window_handle(), &tooltip_source);
        }
    })
}

/// Channel-context surface for the *native channel popup*.
///
/// Narrow popups get one extra row rather than clipping metadata into
/// room-state labels. The popup has no composer rail, so it is the one surface
/// that still paints ROOMSTATE inline.
pub fn render_channel_header_context(
    channel: &str,
    available_width: f32,
    stream_info: Option<&StreamInfo>,
    room_state: Option<&RoomState>,
    is_placeholder: bool,
    layout: ChannelHeaderLayout,
    tooltip_source: String,
    tooltip_scope: u64,
) -> AnyElement {
    let is_live = stream_info.is_some_and(|info| info.is_live);
    let viewer_count = stream_info.map_or(0, |info| info.viewer_count);
    let game_name = stream_info.and_then(|info| info.game_name.clone());
    let stream_title = stream_info.map(|info| info.title.clone());
    let started_at = stream_info.map(|info| info.started_at);
    let hide_viewer_stats = backend::streamer_mode::should_hide_viewer_count();
    let channel_label_max_width = match layout {
        ChannelHeaderLayout::Standard => (available_width * 0.32).clamp(120.0, 220.0),
        ChannelHeaderLayout::ExpandedNarrow => (available_width * 0.42).clamp(96.0, 160.0),
    };

    let context = div()
        .id(tooltip_source.clone())
        .flex()
        .justify_center()
        .flex_col()
        .gap(px(if layout.is_expanded() {
            Spacing::XXS
        } else {
            Spacing::XS
        }))
        .flex_1()
        .min_w_0()
        .overflow_hidden();
    let context = with_header_stream_tooltip(
        context,
        tooltip_source,
        channel,
        stream_info,
        is_placeholder,
        hide_viewer_stats,
    )
    .child(
        div()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .child(render_header_title(
                channel,
                is_live,
                stream_title,
                is_placeholder,
                channel_label_max_width,
                true,
                colors::text_primary(),
            )),
    );

    match layout {
        ChannelHeaderLayout::ExpandedNarrow => context
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::XS_PLUS))
                    .min_w_0()
                    .overflow_hidden()
                    .when_some(
                        render_header_stream_status(stream_info, is_placeholder),
                        |element, status| element.child(status),
                    )
                    .child(render_header_metadata_compact(
                        game_name,
                        started_at,
                        viewer_count,
                        hide_viewer_stats,
                        is_live,
                    )),
            )
            .child(render_chat_settings_tags_inline(room_state, tooltip_scope))
            .into_any_element(),
        ChannelHeaderLayout::Standard => context
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::XS_PLUS))
                    .min_w_0()
                    .overflow_hidden()
                    .when_some(
                        render_header_stream_status(stream_info, is_placeholder),
                        |element, status| element.child(status),
                    )
                    .child(render_header_metadata(
                        game_name,
                        started_at,
                        viewer_count,
                        hide_viewer_stats,
                        is_live,
                    ))
                    .child(render_chat_settings_tags_inline(room_state, tooltip_scope)),
            )
            .into_any_element(),
    }
}

/// Channel-context surface for a main split header.
///
/// `info_width` is the width the context row actually receives (the split width
/// minus header padding and the action cluster), while `band` was resolved from
/// the split width itself. The standard header is two rows (channel and title,
/// then status chip and metadata); the one-line header puts them side by side
/// with the title taking only the width the metadata leaves. Contents never
/// depend on room state - active chat modes live in the composer rail.
pub fn render_split_header_context(
    channel: &str,
    band: HeaderWidthBand,
    info_width: f32,
    one_line: bool,
    stream_info: Option<&StreamInfo>,
    is_placeholder: bool,
    is_active_split: bool,
    tooltip_source: String,
) -> AnyElement {
    let is_feed = echo_core::channel_identity::is_feed_channel(channel);
    let is_live = stream_info.is_some_and(|info| info.is_live);
    let viewer_count = stream_info.map_or(0, |info| info.viewer_count);
    let game_name = stream_info.and_then(|info| info.game_name.clone());
    let started_at = stream_info.map(|info| info.started_at);
    let hide_viewer_stats = backend::streamer_mode::should_hide_viewer_count();
    let shows_status_dot = band.shows_status_dot() && !is_feed;

    let channel_label = header_channel_label(channel, is_placeholder);
    let channel_label_max_width = (info_width * band.channel_width_fraction()).clamp(72.0, 220.0);
    let channel_min_width = estimate_header_text_width(&channel_label, FontSize::MD)
        .min(channel_label_max_width)
        + if shows_status_dot {
            HEADER_STATUS_DOT_SIZE_PX + Spacing::SM
        } else {
            0.0
        };

    let stream_title = stream_info
        .map(|info| info.title.clone())
        .filter(|_| band.shows_title() && !is_placeholder);
    let show_metadata = !is_placeholder
        && !is_feed
        && stream_info.is_some_and(|info| {
            header_metadata_has_content(
                info.game_name.as_deref(),
                info.started_at,
                info.is_live,
                hide_viewer_stats,
                band.metadata_plan(),
            )
        });
    let metadata = show_metadata.then(|| {
        render_header_metadata_planned(
            game_name,
            started_at,
            viewer_count,
            hide_viewer_stats,
            is_live,
            band.compact_metadata(one_line),
            band.metadata_plan(),
        )
    });
    let chip_allowed = band.shows_status_chip(one_line) && !is_feed;
    // A status chip with nothing beside it shares the channel row instead of
    // spending a second row on what the status dot already says.
    let one_line = one_line || metadata.is_none();
    let beside_chip = if one_line {
        channel_min_width + Spacing::XS_PLUS
    } else {
        0.0
    };
    let status_chip = (chip_allowed && status_chip_fits(is_live, info_width - beside_chip))
        .then(|| render_header_stream_status(stream_info, is_placeholder))
        .flatten();

    let context = div()
        .id(tooltip_source.clone())
        .flex()
        .when(one_line, |element| {
            element.flex_row().items_center().gap(px(Spacing::XS_PLUS))
        })
        .when(!one_line, |element| {
            element
                .flex_col()
                .justify_center()
                .gap(px(Spacing::HAIRLINE))
        })
        .flex_1()
        .min_w_0()
        .overflow_hidden();
    let context = if is_feed {
        context
    } else {
        with_header_stream_tooltip(
            context,
            tooltip_source.clone(),
            channel,
            stream_info,
            is_placeholder,
            hide_viewer_stats,
        )
    }
    .child(
        div()
            .flex_1()
            .min_w_0()
            .when(one_line, |title| {
                title.min_w(px(channel_min_width.min(info_width)))
            })
            .overflow_hidden()
            .child(render_header_title(
                channel,
                is_live,
                stream_title,
                is_placeholder,
                channel_label_max_width,
                shows_status_dot,
                if is_active_split {
                    colors::active_split_label(colors::active_split_header_bg())
                } else {
                    colors::text_primary()
                },
            )),
    );

    if one_line {
        return context
            .when_some(status_chip, |element, status| element.child(status))
            .when_some(metadata, |element, metadata| element.child(metadata))
            .into_any_element();
    }

    context
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(Spacing::XS_PLUS))
                .min_w_0()
                .overflow_hidden()
                .when_some(status_chip, |row, status| row.child(status))
                .when_some(metadata, |row, metadata| row.child(metadata)),
        )
        .into_any_element()
}

/// Whether the header metadata would paint anything. An offline channel only
/// ever shows its last category; uptime and viewers need a visible live stream.
fn header_metadata_has_content(
    game_name: Option<&str>,
    started_at: i64,
    is_live: bool,
    hide_viewer_stats: bool,
    plan: HeaderMetadataPlan,
) -> bool {
    let has_category = plan.category && game_name.is_some_and(|game| !game.trim().is_empty());
    let has_live_stats =
        is_live && !hide_viewer_stats && (plan.viewers || (plan.uptime && started_at > 0));
    has_category || has_live_stats
}

/// Whether the whole LIVE/OFFLINE chip fits in `width`. It repeats the status
/// dot, so a header too narrow for all of it goes without.
fn status_chip_fits(is_live: bool, width: f32) -> bool {
    /// The chip's font is semibold and its label all capitals.
    const CAPITALS_PER_ESTIMATE: f32 = 1.15;
    let label = estimate_header_text_width(header_stream_status_label(is_live), FontSize::XS);
    label * CAPITALS_PER_ESTIMATE + HEADER_TEXT_BUTTON_CHROME_PX <= width
}

/// The MOD chip and the gap after it.
const MOD_MODE_CHIP_WIDTH_PX: f32 = 48.0;

/// Marks a split whose inline moderation buttons are on; a click turns them
/// off.
fn render_mod_mode_chip(path_key: &PathKey, app: Entity<crate::app::EchoApp>) -> AnyElement {
    let path = path_key.as_slice().to_vec();
    let tooltip_source = format!("header-mod-mode-{}", path_key.stable_hash());
    chip_button(
        ("mod-mode-chip", path_key.stable_hash()),
        "MOD",
        ChipTone::Success,
        ChipSize::Sm,
        move |_, _, cx| {
            clear_global_tooltip();
            app.update(cx, |app, cx| {
                app.set_split_mod_mode(path.clone(), false, cx);
            });
            cx.stop_propagation();
        },
    )
    .aria_label("Moderation buttons are on: turn them off")
    .w(px(MOD_MODE_CHIP_WIDTH_PX - Spacing::XS))
    .justify_center()
    .on_hover(move |hovered, window, _app| {
        if *hovered {
            show_text_tooltip(
                window.window_handle(),
                tooltip_source.clone(),
                "Moderation buttons are on. Click to turn them off.".to_string(),
                window.mouse_position(),
            );
        } else {
            clear_global_tooltip_if_source_in_window(window.window_handle(), &tooltip_source);
        }
    })
    .into_any_element()
}

/// The channel's current Twitch pin, as the split header's pin toggle sees it.
///
/// `dismissed` mirrors the split-local dismissal the floating pinned bubble
/// honors, so the header button re-opens a dismissed bubble and hides an open
/// one through the same `SplitPane` state. `bubble_fits` is false in a split
/// too narrow for the bubble: the button stays, as the sign that a pin exists
/// and with the pin in its tooltip, but it has nothing to show or hide.
pub struct PinnedHeaderToggle {
    pub split_pane: Entity<crate::state::SplitPane>,
    pub message: std::sync::Arc<crate::backend::pinned_chat::PinnedChatMessage>,
    pub dismissed: bool,
    pub bubble_fits: bool,
}

impl PinnedHeaderToggle {
    /// Whether the floating pinned bubble is on in this split.
    pub fn shown(&self) -> bool {
        self.bubble_fits && !self.dismissed
    }

    pub fn label(&self) -> &'static str {
        if !self.bubble_fits {
            "Pinned message (widen the split to show it)"
        } else if self.dismissed {
            "Show pinned message"
        } else {
            "Hide pinned message"
        }
    }

    /// Hide the pinned bubble in this split, or show it again.
    pub fn toggle(&self, cx: &mut App) {
        if !self.bubble_fits {
            return;
        }
        let message = &self.message;
        self.split_pane.update(cx, |pane, pane_cx| {
            if self.dismissed {
                pane.clear_dismissed_pinned_chat(pane_cx);
            } else {
                pane.dismiss_pinned_chat(
                    &message.message_id,
                    message.updated_at.as_deref(),
                    &message.text,
                    pane_cx,
                );
            }
        });
    }

    pub fn tooltip(&self) -> String {
        const PREVIEW_CHARS: usize = 120;
        let action = self.label();
        if crate::backend::streamer_mode::is_streamer_mode_active() {
            return action.to_string();
        }
        let message = &self.message;
        let mut preview: String = message.text.chars().take(PREVIEW_CHARS).collect();
        if message.text.chars().count() > PREVIEW_CHARS {
            preview.push('\u{2026}');
        }
        match (message.sender_name.is_empty(), preview.is_empty()) {
            (true, true) => action.to_string(),
            (true, false) => format!("{action} - {preview}"),
            (false, true) => format!("{action} - {}", message.sender_name),
            (false, false) => format!("{action} - {}: {preview}", message.sender_name),
        }
    }
}

/// Stateless entity whose context the header's listeners are created in.
pub struct ChatHeaderRenderer {}

impl ChatHeaderRenderer {
    pub fn new(_cx: &mut Context<Self>) -> Self {
        Self {}
    }

    /// Render the unified header for a chat split from already-fetched
    /// stream info; it never waits on the network.
    pub fn render_fast(
        &mut self,
        channel: &str,
        path: &[usize],
        available_width: f32,
        stream_info: Option<&StreamInfo>,
        is_placeholder: bool,
        drag_mode_active: bool,
        split_settings_open: bool,
        compact_one_line: bool,
        is_active_split: bool,
        layout_locked: bool,
        mod_mode: bool,
        split_filters: Option<SharedString>,
        pinned: Option<PinnedHeaderToggle>,
        app: Entity<crate::app::EchoApp>,
        overlay_manager: Entity<OverlayManager>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let path_key = SplitLayoutManager::path_key(path);
        let path_key_for_chatters = path_key.clone();
        let path_key_for_add_split = path_key.clone();
        let path_key_for_settings = path_key.clone();
        let path_key_for_hide = path_key.clone();
        let path_key_for_context_menu = path_key.clone();
        let shared_channel: std::sync::Arc<str> = channel.into();
        let channel_for_chatters = std::sync::Arc::clone(&shared_channel);
        let channel_for_settings = std::sync::Arc::clone(&shared_channel);
        let channel_for_context_menu = std::sync::Arc::clone(&shared_channel);
        let chatters_tooltip_source = format!("header-chatters-{}", path_key.stable_hash());
        let add_split_tooltip_source = format!("header-add-split-{}", path_key.stable_hash());
        let settings_tooltip_source = format!("header-actions-{}", path_key.stable_hash());
        let hide_tooltip_source = format!("header-hide-{}", path_key.stable_hash());
        let close_tooltip_source = format!("header-close-{}", path_key.stable_hash());
        let shared_path: std::sync::Arc<[usize]> = path.into();
        let path_for_drag = std::sync::Arc::clone(&shared_path);
        let path_for_add_split = std::sync::Arc::clone(&shared_path);
        let path_for_close = std::sync::Arc::clone(&shared_path);
        let path_for_hide = std::sync::Arc::clone(&shared_path);
        let path_for_context_menu = std::sync::Arc::clone(&shared_path);
        let channel_for_drag = shared_channel;

        let app_for_drag = app.clone();
        let app_for_add_split = app.clone();
        let app_for_close = app.clone();
        let app_for_hide = app.clone();
        let app_for_context_menu = app.clone();
        let overlay_manager_for_context_menu = overlay_manager.clone();

        let header_tooltip_source = format!("header-stream-info-{}", path_key.stable_hash());
        let band = HeaderWidthBand::for_width(available_width);
        let pin_tooltip_source = format!("header-pin-{}", path_key.stable_hash());
        let header_height = main_split_header_height(compact_one_line);
        let header_surface = if is_active_split {
            colors::active_split_header_bg()
        } else {
            colors::bg_surface()
        };
        // Only the broadcaster's own token may edit stream info, as in the
        // split menu.
        let show_edit_button = !is_placeholder
            && backend::settings::get_show_edit_stream_info_button_in_split_header()
            && backend::settings::is_signed_in_username(channel.trim().trim_start_matches('#'));
        let shared_participants = (!is_placeholder)
            .then(|| backend::eventsub::get_shared_chat_participants(channel))
            .filter(|participants| participants.len() > 1);
        let shared_label = shared_participants
            .as_ref()
            .map(|participants| format!("Shared {}", participants.len()));
        let plan = HeaderActionPlan::new(HeaderActionInputs {
            width: available_width,
            compact: compact_one_line,
            is_placeholder,
            is_feed: echo_core::channel_identity::is_feed_channel(channel),
            layout_locked,
            has_pin: pinned.is_some(),
            wants_edit: show_edit_button,
            shared_width: shared_label
                .as_deref()
                .map(|label| header_text_button_width(label) + Spacing::XS),
            mod_mode,
            filtered: split_filters.is_some(),
        });
        let split_filters = split_filters.filter(|_| plan.filter_mark);
        let app_for_filters = app.clone();
        let path_for_filters = std::sync::Arc::clone(&shared_path);
        let pinned = pinned.filter(|_| plan.pin);
        let shared_chat = shared_participants
            .zip(shared_label)
            .filter(|_| plan.shared);
        let feedback_path_key = path_key.stable_hash();
        let feedback_header_enabled = crate::bench::ui_fixture::feedback_ui_enabled();

        div()
            .on_children_prepainted(move |child_bounds, _window, _cx| {
                if !feedback_header_enabled {
                    return;
                }
                let overlap =
                    child_bounds
                        .first()
                        .zip(child_bounds.get(1))
                        .is_none_or(|(info, actions)| {
                            let info_right: f32 = (info.origin.x + info.size.width).into();
                            let actions_left: f32 = actions.origin.x.into();
                            info_right > actions_left + 0.5
                        });
                crate::bench::ui_fixture::publish_feedback_header(feedback_path_key, overlap);
            })
            .id(ElementId::Name(
                format!("unified-header-{}", path_key).into(),
            ))
            .relative()
            .h(px(header_height))
            .flex_shrink_0()
            .w_full()
            .px(px(header_inset(compact_one_line)))
            .flex()
            .items_center()
            .gap(px(header_inset(compact_one_line)))
            .bg(header_surface)
            .border_b_1()
            .border_color(colors::border_subtle())
            .when(is_active_split, |header| {
                header.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.0))
                        .bg(colors::accent()),
                )
            })
            .when(drag_mode_active && !is_placeholder, |div| {
                div.cursor(CursorStyle::PointingHand)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |_this, event: &MouseDownEvent, window, cx| {
                    if is_placeholder {
                        return;
                    }
                    let path = path_for_drag.clone();
                    let channel = channel_for_drag.clone();
                    let ctrl = window.modifiers().control;
                    app_for_drag.update(cx, |app, app_cx| {
                        if event.click_count >= 2 {
                            app.split_layout
                                .update(app_cx, |layout, _| layout.clear_pending_pane_drag());
                            app.set_active_split(path.to_vec(), app_cx);
                            app.start_change_active_split_channel(app_cx);
                            return;
                        }
                        if ctrl {
                            app.start_pane_drag(path.to_vec(), channel.to_string(), true, app_cx);
                        } else {
                            app.arm_pane_drag(
                                path.to_vec(),
                                channel.to_string(),
                                event.position,
                                app_cx,
                            );
                        }
                    });
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |_this, _event: &MouseDownEvent, _window, cx| {
                    if is_placeholder {
                        return;
                    }
                    clear_global_tooltip();
                    app_for_context_menu.update(cx, |app, app_cx| {
                        app.set_active_split(path_for_context_menu.to_vec(), app_cx);
                    });
                    overlay_manager_for_context_menu.update(cx, |overlays, _| {
                        overlays.toggle_split_settings(
                            path_key_for_context_menu.clone(),
                            channel_for_context_menu.to_string(),
                        );
                    });
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .child(
                div()
                    .id(("header-info-row", path_key.stable_hash()))
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::XS))
                    .when_some(split_filters, |row, names| {
                        let tooltip_source = format!("header-filters-{}", path_key.stable_hash());
                        row.child(
                            header_icon_button(
                                ("split-filters-btn", path_key.stable_hash()),
                                "icons/filter.svg",
                                "Choose split filters",
                                compact_one_line,
                                header_surface,
                            )
                            .text_color(colors::accent_text())
                            .on_accessible_activate(cx.listener(move |_this, _, _, cx| {
                                clear_global_tooltip();
                                app_for_filters.update(cx, |app, app_cx| {
                                    app.set_active_split(path_for_filters.to_vec(), app_cx);
                                    app.open_active_split_filters(app_cx);
                                });
                                cx.stop_propagation();
                            }))
                            .on_hover(move |hovered, window, _app| {
                                if *hovered {
                                    show_text_tooltip(
                                        window.window_handle(),
                                        tooltip_source.clone(),
                                        format!("Shows only messages matching: {names}"),
                                        window.mouse_position(),
                                    );
                                } else {
                                    clear_global_tooltip_if_source_in_window(
                                        window.window_handle(),
                                        &tooltip_source,
                                    );
                                }
                            }),
                        )
                    })
                    .when(plan.mod_chip, |row| {
                        row.child(render_mod_mode_chip(&path_key, app.clone()))
                    })
                    .child(div().flex_1().min_w_0().child(render_split_header_context(
                        channel,
                        band,
                        plan.info_width.max(0.0),
                        compact_one_line,
                        stream_info,
                        is_placeholder,
                        is_active_split,
                        header_tooltip_source,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(Spacing::XS))
                    .flex_shrink_0()
                    .when(plan.edit, |actions| {
                        let ch_edit = channel.to_string();
                        actions.child(
                            Button::new(("edit-stream-info-btn", path_key.stable_hash()), "Edit")
                                .size(ButtonSize::Xs)
                                .surface(header_surface)
                                .aria_label("Edit stream info")
                                .text_color(colors::text_secondary())
                                .on_accessible_activate(cx.listener(move |_this, _, _, cx| {
                                    clear_global_tooltip();
                                    backend::push_ui_action(backend::UiAction::OpenChannelTools(
                                        backend::ui_actions::ChannelToolsRequest::EditStreamInfo {
                                            channel: ch_edit.clone(),
                                        },
                                    ));
                                    cx.stop_propagation();
                                })),
                        )
                    })
                    .when_some(shared_chat, |actions, (participants, label)| {
                        let current_lower =
                            channel.trim().trim_start_matches('#').to_ascii_lowercase();
                        let others: Vec<_> = participants
                            .iter()
                            .filter(|p| !p.broadcaster_login.eq_ignore_ascii_case(&current_lower))
                            .collect();
                        let next_target = others
                            .first()
                            .map(|p| p.broadcaster_login.clone())
                            .unwrap_or_else(|| participants[0].broadcaster_login.clone());
                        let names_list = participants
                            .iter()
                            .map(|p| {
                                if p.broadcaster_name.is_empty() {
                                    p.broadcaster_login.as_str()
                                } else {
                                    p.broadcaster_name.as_str()
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        let tooltip = format!(
                            "Shared Chat ({}): {names_list} — click to switch to #{next_target}",
                            participants.len()
                        );
                        let shared_tooltip_source =
                            format!("header-shared-chat-{}", path_key.stable_hash());
                        let app = app.clone();
                        let path_for_shared = path_key.as_slice().to_vec();
                        let aria_label = format!("Shared chat: switch to #{next_target}");
                        actions.child(
                            chip_button(
                                ("shared-chat-btn", path_key.stable_hash()),
                                label,
                                ChipTone::Accent,
                                ChipSize::Md,
                                cx.listener(move |_this, _, _, cx| {
                                    clear_global_tooltip();
                                    app.update(cx, |app, app_cx| {
                                        app.set_channel_for_path(
                                            path_for_shared.clone(),
                                            next_target.clone(),
                                            app_cx,
                                        );
                                    });
                                    cx.stop_propagation();
                                }),
                            )
                            .aria_label(aria_label)
                            .on_hover(move |hovered, window, _app| {
                                if *hovered {
                                    show_text_tooltip(
                                        window.window_handle(),
                                        shared_tooltip_source.clone(),
                                        tooltip.clone(),
                                        window.mouse_position(),
                                    );
                                } else {
                                    clear_global_tooltip_if_source_in_window(
                                        window.window_handle(),
                                        &shared_tooltip_source,
                                    );
                                }
                            }),
                        )
                    })
                    .when(plan.chatters, |actions| {
                        actions.child(
                            header_icon_button(
                                ("chatters-btn", path_key_for_chatters.stable_hash()),
                                "icons/user.svg",
                                "Open chatters",
                                compact_one_line,
                                header_surface,
                            )
                            .on_accessible_activate({
                                let channel = channel_for_chatters.clone();
                                cx.listener(move |_this, _, _, cx| {
                                    clear_global_tooltip();
                                    backend::open_chatter_list_async(channel.to_string());
                                    cx.notify();
                                    cx.stop_propagation();
                                })
                            })
                            .on_hover({
                                let source = chatters_tooltip_source.clone();
                                move |hovered, window, _app| {
                                    if *hovered {
                                        show_text_tooltip(
                                            window.window_handle(),
                                            source.clone(),
                                            "Open chatters".to_string(),
                                            window.mouse_position(),
                                        );
                                    } else {
                                        clear_global_tooltip_if_source_in_window(
                                            window.window_handle(),
                                            &source,
                                        );
                                    }
                                }
                            }),
                        )
                    })
                    .when(plan.add_split, |actions| {
                        actions.child(
                            header_icon_button(
                                ("add-split-btn", path_key_for_add_split.stable_hash()),
                                "icons/columns.svg",
                                "Add split to right",
                                compact_one_line,
                                header_surface,
                            )
                            .on_accessible_activate({
                                let path = path_for_add_split.clone();
                                let app = app_for_add_split.clone();
                                cx.listener(move |_this, _, _, cx| {
                                    clear_global_tooltip();
                                    app.update(cx, |app, app_cx| {
                                        app.add_empty_split(
                                            path.to_vec(),
                                            crate::state::AddSplitDirection::Right,
                                            app_cx,
                                        );
                                    });
                                    cx.stop_propagation();
                                })
                            })
                            .on_hover({
                                let source = add_split_tooltip_source.clone();
                                move |hovered, window, _app| {
                                    if *hovered {
                                        show_text_tooltip(
                                            window.window_handle(),
                                            source.clone(),
                                            "Add split to right".to_string(),
                                            window.mouse_position(),
                                        );
                                    } else {
                                        clear_global_tooltip_if_source_in_window(
                                            window.window_handle(),
                                            &source,
                                        );
                                    }
                                }
                            }),
                        )
                    })
                    .when_some(pinned, |actions, pinned| {
                        let tooltip = pinned.tooltip();
                        let shown = pinned.shown();
                        let app = app.clone();
                        actions.child(
                            header_icon_button(
                                ("pinned-chat-btn", path_key.stable_hash()),
                                "icons/pin.svg",
                                pinned.label(),
                                compact_one_line,
                                header_surface,
                            )
                            .when(!shown, |button| button.text_color(colors::accent_text()))
                            .toggled(shown)
                            .on_accessible_activate(cx.listener(move |_this, _, _, cx| {
                                clear_global_tooltip();
                                pinned.toggle(cx);
                                app.update(cx, |_app, app_cx| app_cx.notify());
                                cx.stop_propagation();
                            }))
                            .on_hover({
                                let source = pin_tooltip_source.clone();
                                move |hovered, window, _app| {
                                    if *hovered {
                                        show_text_tooltip(
                                            window.window_handle(),
                                            source.clone(),
                                            tooltip.clone(),
                                            window.mouse_position(),
                                        );
                                    } else {
                                        clear_global_tooltip_if_source_in_window(
                                            window.window_handle(),
                                            &source,
                                        );
                                    }
                                }
                            }),
                        )
                    })
                    .child(
                        header_icon_button(
                            ("hide-header-btn", path_key_for_hide.stable_hash()),
                            "icons/chevron-up.svg",
                            "Hide header",
                            compact_one_line,
                            header_surface,
                        )
                        .on_accessible_activate({
                            let path = path_for_hide.clone();
                            cx.listener(move |_this, _, _, cx| {
                                clear_global_tooltip();
                                app_for_hide.update(cx, |app, app_cx| {
                                    app.set_split_header_collapsed(path.to_vec(), true, app_cx);
                                });
                                cx.stop_propagation();
                            })
                        })
                        .on_hover({
                            let source = hide_tooltip_source.clone();
                            move |hovered, window, _app| {
                                if *hovered {
                                    show_text_tooltip(
                                        window.window_handle(),
                                        source.clone(),
                                        "Hide header".to_string(),
                                        window.mouse_position(),
                                    );
                                } else {
                                    clear_global_tooltip_if_source_in_window(
                                        window.window_handle(),
                                        &source,
                                    );
                                }
                            }
                        }),
                    )
                    .child(
                        header_icon_button(
                            ("settings-btn", path_key_for_settings.stable_hash()),
                            "icons/more-horizontal.svg",
                            "Split actions",
                            compact_one_line,
                            header_surface,
                        )
                        .expanded(split_settings_open)
                        .on_accessible_activate({
                            let pk = path_key_for_settings;
                            let ch = channel_for_settings.clone();
                            cx.listener(move |_this, _, _, cx| {
                                clear_global_tooltip();
                                overlay_manager.update(cx, |o, _| {
                                    o.toggle_split_settings(pk.clone(), ch.to_string());
                                });
                                cx.notify();
                                cx.stop_propagation();
                            })
                        })
                        .on_hover({
                            let source = settings_tooltip_source.clone();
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
                        }),
                    )
                    .when(plan.close, |actions| {
                        actions.child(
                            close_split_button_style(compact_one_line)
                                .id(("close-split-btn", path_key.stable_hash()))
                                .group(CLOSE_SPLIT_BUTTON_GROUP)
                                .role(Role::Button)
                                .aria_label("Close split")
                                .hover(|style| {
                                    style
                                        .bg(colors::hover_surface())
                                        .border_color(colors::signal_red())
                                })
                                .on_accessible_activate({
                                    let path = path_for_close.clone();
                                    cx.listener(move |_this, _, _, cx| {
                                        clear_global_tooltip();
                                        app_for_close.update(cx, |app, app_cx| {
                                            app.close_pane(path.to_vec(), app_cx);
                                        });
                                        cx.stop_propagation();
                                    })
                                })
                                .on_hover({
                                    let source = close_tooltip_source.clone();
                                    move |hovered, window, _app| {
                                        if *hovered {
                                            show_text_tooltip(
                                                window.window_handle(),
                                                source.clone(),
                                                "Close split".to_string(),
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
                                    svg()
                                        .path("icons/x.svg")
                                        .size(px(Sizes::ICON_SM))
                                        .flex_shrink_0()
                                        .text_color(colors::text_secondary())
                                        .group_hover(CLOSE_SPLIT_BUTTON_GROUP, |style| {
                                            style.text_color(colors::signal_red())
                                        }),
                                ),
                        )
                    }),
            )
    }
}

const CLOSE_SPLIT_BUTTON_GROUP: &str = "header-close-split";
/// Horizontal padding plus border of the header's text buttons
/// (`ButtonSize::Xs` and `ChipSize::Md` share both).
const HEADER_TEXT_BUTTON_CHROME_PX: f32 = 2.0 * Spacing::XS_PLUS + 2.0;

/// Width the `Edit` and `Shared N` text buttons take in the action cluster.
fn header_text_button_width(label: &str) -> f32 {
    estimate_header_text_width(label, FontSize::SM) + HEADER_TEXT_BUTTON_CHROME_PX
}

fn header_action_size(compact: bool) -> ButtonSize {
    if compact {
        ButtonSize::Sm
    } else {
        ButtonSize::Md
    }
}

/// The header's horizontal padding, which is also the gap between the channel
/// context and the action cluster.
fn header_inset(compact: bool) -> f32 {
    if compact { Spacing::XS } else { Spacing::SM }
}

/// What [`HeaderActionPlan::new`] decides from.
#[derive(Clone, Copy, Debug)]
struct HeaderActionInputs {
    /// The split's width.
    width: f32,
    compact: bool,
    is_placeholder: bool,
    is_feed: bool,
    layout_locked: bool,
    /// The channel has a pinned message.
    has_pin: bool,
    /// The `Edit` stream-info button applies to this channel.
    wants_edit: bool,
    /// Width of the `Shared N` chip and its gap, while the channel is in a
    /// shared chat.
    shared_width: Option<f32>,
    mod_mode: bool,
    /// The split shows its channel through filters of its own.
    filtered: bool,
}

/// The split header's actions at one width, and the width left for the
/// channel context.
///
/// This is the one place the header's action rule lives:
/// - the pin toggle is shown in every band whenever a channel chat (not a
///   placeholder or one of Echo's own feeds) has a pinned message, and gives way to nothing;
/// - chatters, add split and close move into the ellipsis menu by band;
/// - the filter mark, the MOD chip, `Shared N` and `Edit` are kept while the
///   row has room for them, claimed in that order, so `Edit` (also in the split menu) is the
///   first to give way. Only then does the channel context shrink, down to
///   nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
struct HeaderActionPlan {
    pin: bool,
    chatters: bool,
    add_split: bool,
    close: bool,
    edit: bool,
    shared: bool,
    mod_chip: bool,
    filter_mark: bool,
    /// The width left for the channel context once padding, the MOD chip and
    /// every action are placed. Negative means the row overflows the split.
    info_width: f32,
}

impl HeaderActionPlan {
    fn new(inputs: HeaderActionInputs) -> Self {
        let band = HeaderWidthBand::for_width(inputs.width);
        let channel_chat = !inputs.is_placeholder && !inputs.is_feed;
        let pin = inputs.has_pin && channel_chat;
        let chatters = band.shows_chatters_button() && channel_chat;
        let add_split =
            band.shows_add_split_button() && !inputs.is_placeholder && !inputs.layout_locked;
        let close = band.shows_close_button() && !inputs.layout_locked;
        // Hide header and the ellipsis menu are always there.
        let icons = 2 + [pin, chatters, add_split, close]
            .into_iter()
            .filter(|shown| *shown)
            .count();
        let icons_width = icons as f32 * header_action_size(inputs.compact).height()
            + (icons - 1) as f32 * Spacing::XS;
        // Padding on both sides plus the gap between context and actions.
        let mut spare = inputs.width - 3.0 * header_inset(inputs.compact) - icons_width;
        let mut keep = |wanted: bool, width: f32| {
            let kept = wanted && width <= spare;
            if kept {
                spare -= width;
            }
            kept
        };
        let filter_mark = keep(
            inputs.filtered && !inputs.is_placeholder,
            header_action_size(inputs.compact).height() + Spacing::XS,
        );
        let mod_chip = keep(inputs.mod_mode && channel_chat, MOD_MODE_CHIP_WIDTH_PX);
        let shared_width = inputs.shared_width.unwrap_or(0.0);
        let shared = keep(inputs.shared_width.is_some(), shared_width);
        let edit_width = header_text_button_width("Edit") + Spacing::XS;
        let edit = keep(inputs.wants_edit, edit_width);
        Self {
            pin,
            chatters,
            add_split,
            close,
            edit,
            shared,
            mod_chip,
            filter_mark,
            info_width: spare,
        }
    }
}

/// A header action: a ghost icon button at the header's action size, its
/// glyph in the header's quieter secondary colour.
fn header_icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: &'static str,
    compact: bool,
    surface: Hsla,
) -> Button {
    Button::icon_only(id, icon, label)
        .variant(ButtonVariant::Ghost)
        .size(header_action_size(compact))
        .surface(surface)
        .text_color(colors::text_secondary())
}

/// The close-split button's frame. It stays hand-built because its red
/// border and glyph on hover warn of a destructive action, which no shared
/// button variant draws; its size and radius follow [`header_icon_button`].
fn close_split_button_style(compact: bool) -> Div {
    div()
        .size(px(header_action_size(compact).height()))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .rounded(Radii::sm())
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn offline_header_metadata_has_content_only_with_a_category() {
        let plan = HeaderMetadataPlan::ALL;
        assert!(!header_metadata_has_content(None, 0, false, false, plan));
        assert!(!header_metadata_has_content(
            Some("  "),
            0,
            false,
            false,
            plan
        ));
        assert!(header_metadata_has_content(
            Some("Just Chatting"),
            0,
            false,
            false,
            plan
        ));
        assert!(!header_metadata_has_content(
            Some("Just Chatting"),
            0,
            false,
            false,
            HeaderMetadataPlan::LIVE_STATS,
        ));
    }

    /// The narrowest split leaf (`update_split_minimums` in `app.rs`).
    const MIN_SPLIT_WIDTH_PX: f32 = 120.0;

    const BANDS: [HeaderWidthBand; 5] = [
        HeaderWidthBand::Micro,
        HeaderWidthBand::Tiny,
        HeaderWidthBand::Narrow,
        HeaderWidthBand::Medium,
        HeaderWidthBand::Wide,
    ];

    fn band_min_width(band: HeaderWidthBand) -> f32 {
        match band {
            HeaderWidthBand::Micro => MIN_SPLIT_WIDTH_PX,
            HeaderWidthBand::Tiny => 240.0,
            HeaderWidthBand::Narrow => 320.0,
            HeaderWidthBand::Medium => 480.0,
            HeaderWidthBand::Wide => 720.0,
        }
    }

    /// A pinned channel chat with every optional header item asked for.
    fn crowded(width: f32, compact: bool) -> HeaderActionInputs {
        HeaderActionInputs {
            width,
            compact,
            is_placeholder: false,
            is_feed: false,
            layout_locked: false,
            has_pin: true,
            wants_edit: true,
            shared_width: Some(header_text_button_width("Shared 12") + Spacing::XS),
            mod_mode: true,
            filtered: true,
        }
    }

    #[test]
    fn pin_stays_in_the_title_bar_at_every_band_minimum() {
        for band in BANDS {
            let width = band_min_width(band);
            assert_eq!(HeaderWidthBand::for_width(width), band);
            for compact in [false, true] {
                for layout_locked in [false, true] {
                    let plan = HeaderActionPlan::new(HeaderActionInputs {
                        layout_locked,
                        ..crowded(width, compact)
                    });
                    assert!(
                        plan.pin,
                        "{band:?} compact={compact} locked={layout_locked}"
                    );
                    assert!(
                        plan.info_width >= 0.0,
                        "{band:?} compact={compact} locked={layout_locked} overflows by {}",
                        -plan.info_width
                    );
                }
            }
        }
    }

    #[test]
    fn header_row_fits_with_the_pin_at_every_split_width() {
        for compact in [false, true] {
            let mut width = MIN_SPLIT_WIDTH_PX;
            while width <= 1200.0 {
                let sparse = HeaderActionInputs {
                    wants_edit: false,
                    shared_width: None,
                    mod_mode: false,
                    filtered: false,
                    ..crowded(width, compact)
                };
                for inputs in [crowded(width, compact), sparse] {
                    let plan = HeaderActionPlan::new(inputs);
                    assert!(plan.pin, "width={width} compact={compact}");
                    assert!(plan.info_width >= 0.0, "width={width} compact={compact}");
                }
                width += 1.0;
            }
        }
    }

    #[test]
    fn pin_needs_a_pin_in_a_channel_chat() {
        for band in BANDS {
            for compact in [false, true] {
                let inputs = crowded(band_min_width(band), compact);
                let without = |inputs| !HeaderActionPlan::new(inputs).pin;
                assert!(without(HeaderActionInputs {
                    has_pin: false,
                    ..inputs
                }));
                assert!(without(HeaderActionInputs {
                    is_feed: true,
                    ..inputs
                }));
                assert!(without(HeaderActionInputs {
                    is_placeholder: true,
                    ..inputs
                }));
            }
        }
    }

    #[test]
    fn a_feed_shows_no_moderation_chip() {
        let shows = |is_feed| {
            HeaderActionPlan::new(HeaderActionInputs {
                is_feed,
                ..crowded(1200.0, false)
            })
            .mod_chip
        };
        assert!(shows(false));
        assert!(!shows(true), "its rows have no moderation buttons");
    }

    #[test]
    fn a_status_chip_is_whole_or_absent() {
        // `ChipSize::Sm` draws OFFLINE about 56px wide and LIVE about 35px.
        for (is_live, drawn) in [(false, 56.0), (true, 35.0)] {
            assert!(!status_chip_fits(is_live, drawn));
            assert!(status_chip_fits(is_live, drawn + 16.0));
        }
    }

    #[test]
    fn optional_header_items_give_way_before_the_pin() {
        let roomy = HeaderActionPlan::new(crowded(1200.0, false));
        assert!(roomy.pin && roomy.mod_chip && roomy.shared && roomy.edit);
        assert!(roomy.filter_mark);
        assert!(roomy.chatters && roomy.add_split && roomy.close);

        let narrowest = HeaderActionPlan::new(crowded(MIN_SPLIT_WIDTH_PX, false));
        assert!(narrowest.pin);
        assert!(!narrowest.mod_chip && !narrowest.shared && !narrowest.edit);
        assert!(!narrowest.filter_mark);

        // Room for the MOD chip alone beside the Micro band's three icons.
        let micro_icons = 3.0 * header_action_size(false).height() + 2.0 * Spacing::XS;
        let width = 3.0 * header_inset(false) + micro_icons + MOD_MODE_CHIP_WIDTH_PX + 1.0;
        assert_eq!(HeaderWidthBand::for_width(width), HeaderWidthBand::Micro);
        let plan = HeaderActionPlan::new(HeaderActionInputs {
            filtered: false,
            ..crowded(width, false)
        });
        assert!(plan.pin && plan.mod_chip && !plan.shared && !plan.edit);

        // A filtered split says so before it says anything else.
        let plan = HeaderActionPlan::new(crowded(width, false));
        assert!(plan.pin && plan.filter_mark && !plan.mod_chip);
    }

    #[test]
    fn live_header_metadata_hides_with_streamer_mode_stats() {
        let plan = HeaderMetadataPlan::LIVE_STATS;
        assert!(header_metadata_has_content(
            None,
            1_700_000_000,
            true,
            false,
            plan
        ));
        assert!(!header_metadata_has_content(
            None,
            1_700_000_000,
            true,
            true,
            plan
        ));
    }
}
