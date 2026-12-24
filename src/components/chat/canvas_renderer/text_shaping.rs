//! Text shaping and layout building.
//!
//! Converts message tokens into pre-shaped text lines and layout segments.
//! Text around emotes is split into separate runs with appropriate styling.
//! Emoji characters are rendered as images in the selected emoji style.

mod badges;
mod builder;
mod day_divider;
mod embeds;
mod emotes;
mod trace;

pub use self::badges::clear_badge_render_caches;
use self::badges::{get_cached_badge_info, get_cached_badge_url};
use self::builder::{LastTokenType, LayoutBuilder};
use self::day_divider::build_day_divider_layout;
use self::embeds::{embed_platform_for, preview_source_dimensions, shape_embed_preview_geometry};
use self::emotes::{
    EmoteSlotSource, add_cheermote, add_emote_render_unit, add_emote_render_unit_with_rules,
};
use self::trace::LayoutTraceGuard;
use gpui::*;
use smallvec::SmallVec;
use unicode_linebreak::{BreakOpportunity, linebreaks};
use unicode_segmentation::UnicodeSegmentation;

use crate::backend::emoji::{TextSegment, parse_emoji};
use crate::backend::emotes::chat_display_url_shared_for_scale;
use crate::backend::irc::{get_user_color, resolve_user_color};
use crate::backend::settings;
use crate::backend::slots::render_units::{EmoteRenderUnit, SlotRenderUnit, resolve_render_units};
use crate::backend::slots::resolver::SlotResolver;
use crate::backend::{ChatMessage, ReplyInfo};
use crate::theme::colors;
use echo_chat_render::native_emote_dimensions::logical_native_dimensions;
use echo_emote_core::EmoteProvider;

use super::bounded_map::ClearOnFullMap;
use super::layout::{
    BadgeTooltipMeta, CanvasMessageLayout, EMBED_ACCENT_WIDTH, EMBED_MIN_HEIGHT, EMBED_PADDING,
    EMBED_TEXT_THUMBNAIL_GAP, EMBED_TITLE_DESC_GAP, EmbedPreviewGeometry, EmoteTooltipMeta,
    HighlightType, HitboxKind, HitboxRegion, ImageType, LayeredEmote, LayeredTooltipEmote,
    LayoutSegment, MESSAGE_PADDING_LEFT, MESSAGE_PADDING_RIGHT, MESSAGE_PADDING_VERTICAL,
    REPLY_CONNECTOR_ARM, REPLY_CONNECTOR_GAP, REPLY_CONNECTOR_LEFT, REPLY_PREVIEW_MAX_CHARS,
    ShapedLineData, TIMESTAMP_GAP, TextRunData, badge_gap, badge_margin_right, badge_size,
    calculate_emote_dimensions, emoji_size, emote_size, get_cached_color, get_cached_timestamp,
    hash_gpui_text_runs, is_animated_url, is_svg_image_url, line_height, reply_indicator_height,
    reply_indicator_top_gap, timestamp_width,
};
use super::seventv_paint::SevenTvLinePaint;
use super::trace_span::{TRACE_SLOW_MS, TraceSpan, trace_switches};
use crate::backend;
use echo_chat_render::font_metrics::{font_metrics, scaled_font_size};
use echo_chat_render::line_buffer::LineBuffer;
use echo_chat_render::text_run_intern;
use echo_render_core::bidi::BidiAnalysis;
use std::{cell::Cell, sync::LazyLock};

#[cfg(test)]
use crate::backend::slots::MessageSlot;

/// Content width a wrapped line must keep to the right of its indent.
///
/// The wrapped-line indent comes from the message header (timestamp column, or
/// badges + username), which does not shrink with the pane. Without a floor the
/// indent can pass the right boundary in a narrow pane and every grapheme wraps
/// onto its own line. Roughly two average glyphs.
const MIN_WRAPPED_CONTENT_WIDTH: f32 = 24.0;

/// Width an embed card takes when the split has room; a wider thumbnail
/// widens it further.
const EMBED_PREFERRED_WIDTH: f32 = 420.0;
/// Vertical gap after each trailing embed or upload block, and above embeds.
const TRAILING_BLOCK_GAP: f32 = 8.0;
/// Vertical gap above an upload preview.
const UPLOAD_PREVIEW_GAP_ABOVE: f32 = 6.0;
/// Height of an upload preview; thumbnails with no known size are square.
const UPLOAD_PREVIEW_HEIGHT: f32 = 56.0;
/// Upload label width cap, in pixels and as a share of the available width.
const UPLOAD_LABEL_MAX_WIDTH: f32 = 144.0;
const UPLOAD_LABEL_MAX_SHARE: f32 = 0.4;
/// Gap between an upload thumbnail and its label.
const UPLOAD_LABEL_GAP: f32 = 8.0;
/// Content opacity applied to messages flagged as similar/repeated: such rows
/// dim toward the background instead of being highlighted.
const SIMILAR_MESSAGE_DIM_OPACITY: f32 = 0.55;

/// Find break opportunities in text using UAX #14 Unicode Line Breaking Algorithm
/// Returns a vector of byte positions where the text can be broken
///
/// This is more sophisticated than simple whitespace splitting - it handles:
/// - URLs (breaks after `/`, `-`, `_`, etc.)
/// - CJK text (breaks between characters)
/// - Punctuation (breaks after certain punctuation marks)
#[inline]
fn find_break_opportunities(text: &str) -> Vec<usize> {
    let mut breaks = Vec::with_capacity(text.len() / 4 + 1);
    for (byte_pos, opportunity) in linebreaks(text) {
        match opportunity {
            BreakOpportunity::Mandatory => breaks.push(byte_pos),
            BreakOpportunity::Allowed => breaks.push(byte_pos),
        }
    }
    breaks
}

#[inline]
fn literal_space_width(builder: &mut LayoutBuilder<'_>) -> f32 {
    builder.measure_text_width(" ", false).max(2.0)
}

#[inline]
fn scaled_media_gap_for_height(media_height: f32) -> f32 {
    (media_height.max(emote_size()) * 0.16).ceil()
}

#[inline]
fn media_boundary_gap_for_height(builder: &mut LayoutBuilder<'_>, media_height: f32) -> f32 {
    literal_space_width(builder).max(scaled_media_gap_for_height(media_height))
}

#[inline]
fn previous_media_boundary_gap(builder: &mut LayoutBuilder<'_>) -> f32 {
    let media_height = builder.last_media_height.unwrap_or_else(emote_size);
    media_boundary_gap_for_height(builder, media_height)
}

/// Add spacing before text-like content based on the previous token.
///
/// This preserves the "no space between emotes" option while still guaranteeing
/// readable separation between emotes and text.
#[inline]
fn advance_before_text_like(builder: &mut LayoutBuilder<'_>) {
    if builder.at_line_start() {
        return;
    }

    let literal_space_width = literal_space_width(builder);
    let state = boundary_spacing_state(builder, literal_space_width);
    let advance = echo_render_core::spacing::advance_before_text_like(state);
    if advance > 0.0 {
        builder.advance_by(advance);
    }
}

/// Whether a link claims `picture` for its message: its provider is enabled
/// and its card, pending or resolved, shows that picture
/// (`link_keeps_picture_claim`).
fn link_claims_card_picture(
    url: &str,
    picture: &str,
    metadata: Option<&crate::backend::link_types::EmbedMetadata>,
) -> bool {
    let classified = crate::backend::link_types::classify_link(url);
    crate::backend::settings::is_embed_classification_enabled(
        classified.provider,
        classified.content_kind,
    ) && crate::backend::link_types::link_keeps_picture_claim(
        picture,
        metadata.map(|metadata| metadata.thumbnail_url.as_deref()),
    )
}

/// Add spacing before link-like content (URL / mention) so it behaves like text boundaries.
#[inline]
fn advance_before_link_like(builder: &mut LayoutBuilder<'_>) {
    if builder.at_line_start() {
        return;
    }

    let space = literal_space_width(builder);
    match builder.last_token_type {
        LastTokenType::Text if !builder.last_text_ended_with_whitespace => {
            builder.advance_by(space);
        }
        LastTokenType::Link => builder.advance_by(space),
        LastTokenType::Emote => {
            let gap = previous_media_boundary_gap(builder);
            builder.advance_by(gap);
        }
        _ => {}
    }
}

/// Add spacing before emote-like content (emote / emoji).
///
/// Policy:
/// - text/link -> emote: media-aware gap unless text already ended with whitespace
/// - emote -> emote: media-aware gap controlled by remove_emote_spacing setting
#[inline]
fn advance_before_emote_like(
    builder: &mut LayoutBuilder<'_>,
    remove_emote_spacing: bool,
    incoming_media_height: f32,
) {
    if builder.at_line_start() {
        return;
    }

    let literal_space_width = literal_space_width(builder);
    let state = boundary_spacing_state(builder, literal_space_width);
    let advance = echo_render_core::spacing::advance_before_emote_like(
        state,
        remove_emote_spacing,
        incoming_media_height,
    );
    if advance > 0.0 {
        builder.advance_by(advance);
    }
}

#[inline]
fn boundary_spacing_state(
    builder: &LayoutBuilder<'_>,
    literal_space_width: f32,
) -> echo_render_core::spacing::BoundarySpacingState {
    let prior_kind = match builder.last_token_type {
        LastTokenType::None => echo_render_core::spacing::PriorContentKind::None,
        LastTokenType::Text => echo_render_core::spacing::PriorContentKind::Text,
        LastTokenType::Link => echo_render_core::spacing::PriorContentKind::Link,
        LastTokenType::Emote => echo_render_core::spacing::PriorContentKind::Emote,
    };
    echo_render_core::spacing::BoundarySpacingState {
        at_line_start: builder.at_line_start(),
        prior_kind,
        authored_whitespace: builder.last_text_ended_with_whitespace,
        previous_media_height: builder.last_media_height,
        literal_space_width,
        base_emote_size: emote_size(),
    }
}

#[inline]
fn contains_url(text: &str) -> bool {
    text.contains("http://") || text.contains("https://")
}

#[inline]
fn push_wrapped_non_whitespace_run(builder: &mut LayoutBuilder<'_>, run: &str, color: Hsla) {
    push_wrapped_run(builder, run, color, false, None);
}

/// Append a run without whitespace. One that is wider than a line is broken at
/// its break opportunities, and a stretch between two of them that is itself
/// wider than a line at grapheme boundaries. With `link`, every line's share
/// of the run gets its own hitbox of that kind.
fn push_wrapped_run(
    builder: &mut LayoutBuilder<'_>,
    run: &str,
    color: Hsla,
    underline: bool,
    link: Option<&HitboxKind>,
) {
    let run_width = builder.measure_text_width(run, false);
    builder.wrap_unless_fits(run_width);

    let line_width = builder.right_boundary - builder.line_start_x;
    if run_width > line_width {
        let mut start = 0;
        // The end of the text is always the last opportunity.
        for end in find_break_opportunities(run) {
            let segment = &run[start..end];
            start = end;
            if builder.measure_text_width(segment, false) > line_width {
                for grapheme in segment.graphemes(true) {
                    push_run_piece(builder, grapheme, color, underline, link);
                }
            } else {
                push_run_piece(builder, segment, color, underline, link);
            }
        }
    } else {
        builder.add_text_run(run, color, false, underline);
    }
    if let Some(link) = link {
        builder.flush_text_with_hitbox(link);
    }
}

/// Append one unbreakable piece of a run, on a new line if it does not fit.
fn push_run_piece(
    builder: &mut LayoutBuilder<'_>,
    piece: &str,
    color: Hsla,
    underline: bool,
    link: Option<&HitboxKind>,
) {
    let width = builder.measure_text_width(piece, false);
    if builder.current_x + width > builder.right_boundary
        && let Some(link) = link
    {
        builder.flush_text_with_hitbox(link);
    }
    builder.wrap_unless_fits(width);
    builder.add_text_run(piece, color, false, underline);
}

/// Append a link, wrapped like any long run, with a hitbox for the whole URL
/// over its part of every line.
fn add_link(builder: &mut LayoutBuilder<'_>, url: &str, embed_id: u32) {
    builder.flush_text_segment();
    advance_before_link_like(builder);

    let color = if crate::utils::is_url_opened(url) {
        colors::opened_link()
    } else {
        colors::link()
    };
    let target = SharedString::from(url.to_string());
    let link = HitboxKind::Url {
        url: target.clone(),
        display_text: target,
        embed_id,
    };
    push_wrapped_run(builder, url, color, true, Some(&link));
    builder.last_token_type = LastTokenType::Link;
}

/// Append one text fragment while preserving authored horizontal whitespace.
/// Hard line breaks are handled by `push_wrapped_text_preserving_breaks` so
/// they never get measured as an ordinary space or folded into the next run.
fn push_wrapped_text_fragment(builder: &mut LayoutBuilder<'_>, text: &str, color: Hsla) {
    let mut run_start = 0usize;
    let mut current_kind_is_whitespace: Option<bool> = None;

    for (idx, ch) in text.char_indices() {
        let is_ws = ch.is_whitespace();
        match current_kind_is_whitespace {
            None => current_kind_is_whitespace = Some(is_ws),
            Some(kind) if kind != is_ws => {
                let run = &text[run_start..idx];
                if kind {
                    let ws_width = builder.measure_text_width(run, false);
                    if builder.current_x + ws_width > builder.right_boundary
                        && builder.current_x > MESSAGE_PADDING_LEFT
                    {
                        builder.wrap_at_whitespace(run);
                    } else {
                        builder.add_text_run(run, color, false, false);
                        builder.last_token_type = LastTokenType::Text;
                    }
                } else {
                    advance_before_text_like(builder);
                    push_wrapped_non_whitespace_run(builder, run, color);
                    builder.last_token_type = LastTokenType::Text;
                }
                run_start = idx;
                current_kind_is_whitespace = Some(is_ws);
            }
            _ => {}
        }
    }

    if let Some(kind) = current_kind_is_whitespace {
        let run = &text[run_start..];
        if !run.is_empty() {
            if !kind {
                advance_before_text_like(builder);
            }
            if kind {
                let ws_width = builder.measure_text_width(run, false);
                if builder.current_x + ws_width > builder.right_boundary
                    && builder.current_x > MESSAGE_PADDING_LEFT
                {
                    builder.wrap_at_whitespace(run);
                } else {
                    builder.add_text_run(run, color, false, false);
                    builder.last_token_type = LastTokenType::Text;
                }
            } else {
                push_wrapped_non_whitespace_run(builder, run, color);
                builder.last_token_type = LastTokenType::Text;
            }
        }
    }
}

/// Preserve authored LF, CRLF, and CR line structure before applying the
/// width-aware wrapping used for each hard line. This is especially important
/// for ASCII art: treating a newline as a measured whitespace glyph destroys
/// both its rows and its alignment as the chat width changes.
fn push_wrapped_text_preserving_breaks(builder: &mut LayoutBuilder<'_>, text: &str, color: Hsla) {
    let bytes = text.as_bytes();
    let mut fragment_start = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        if bytes[index] != b'\r' && bytes[index] != b'\n' {
            index += 1;
            continue;
        }

        push_wrapped_text_fragment(builder, &text[fragment_start..index], color);
        let break_start = index;
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            index += 2;
        } else {
            index += 1;
        }
        builder.hard_break(&text[break_start..index]);
        fragment_start = index;
    }

    push_wrapped_text_fragment(builder, &text[fragment_start..], color);
}

/// Add a text segment after an inline media element.
///
/// Emoji parsing splits a source text slot around each emoji, but ordinary
/// ASCII slots already are a single text segment. Keeping their shared
/// handling here lets the ASCII fast path bypass emoji parsing without
/// changing the media-boundary spacing or clipboard-source behavior.
fn push_text_segment(builder: &mut LayoutBuilder<'_>, text: &str, color: Hsla) {
    let display_text = if matches!(builder.last_token_type, LastTokenType::Emote) {
        let trimmed = text.trim_start_matches(char::is_whitespace);
        let stripped_len = text.len().saturating_sub(trimmed.len());
        if stripped_len > 0 {
            builder.append_source_text_at_current_x(&text[..stripped_len]);
        }
        trimmed
    } else {
        text
    };
    if display_text.is_empty() {
        return;
    }

    push_wrapped_text_preserving_breaks(builder, display_text, color);
}

/// Finds a message's emoji in its text, in order, to tell which of them stand
/// apart from what is beside them: slots do not keep the whitespace between.
struct EmojiSpacing<'a> {
    content: &'a str,
    /// End of the last emoji found, or `None` when it was not in the text.
    end: Option<usize>,
    from: usize,
}

impl<'a> EmojiSpacing<'a> {
    fn new(content: &'a str) -> Self {
        Self {
            content,
            end: None,
            from: 0,
        }
    }

    /// Move to the next `emoji` and tell whether a space precedes it. One that
    /// is not in the text counts as standing apart, as emotes do.
    fn space_before(&mut self, emoji: &str) -> bool {
        let Some(at) = self.content[self.from..].find(emoji) else {
            self.end = None;
            return true;
        };
        let start = self.from + at;
        self.from = start + emoji.len();
        self.end = Some(self.from);
        self.content[..start].ends_with(char::is_whitespace)
    }

    /// Whether a space follows the emoji `space_before` last moved to.
    fn space_after(&self) -> bool {
        self.end
            .is_none_or(|end| self.content[end..].starts_with(char::is_whitespace))
    }
}

/// Build a complete layout for a message
///
/// When `window` is provided, uses accurate GPUI text measurement (pixel-perfect).
/// When `window` is None, uses cached character widths with 4px buffer for variance.
/// Text shown instead of a collapsed ASCII-art message.
const ASCII_ART_PLACEHOLDER: &str = "[ASCII Art]";
/// Width of the placeholder's text segment.
const ASCII_ART_PLACEHOLDER_WIDTH: f32 = 80.0;

/// A one-line muted "[ASCII Art]" row in place of a collapsed ASCII-art message.
fn build_ascii_art_placeholder_layout(layout: &mut CanvasMessageLayout) {
    let lh = line_height();
    layout.height = lh + MESSAGE_PADDING_VERTICAL * 2.0;
    let placeholder = ASCII_ART_PLACEHOLDER;
    let run = TextRunData::new(placeholder.len(), colors::text_muted());
    let gpui_run = TextRun {
        len: placeholder.len(),
        font: Font {
            family: text_run_intern::system_font_family(),
            features: FontFeatures::default(),
            fallbacks: None,
            weight: run.font_weight,
            style: FontStyle::Normal,
        },
        color: run.color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    layout.shaped_lines.push(ShapedLineData {
        text: placeholder.into(),
        gpui_runs: SmallVec::from_elem(gpui_run.clone(), 1),
        gpui_runs_hash: hash_gpui_text_runs(std::slice::from_ref(&gpui_run)),
        char_positions: SmallVec::new(),
        visual_char_positions: Vec::new(),
        visual_to_logical: Vec::new(),
        source_start_char: 0,
        source_len_chars: placeholder.chars().count(),
        seventv_paint: None,
    });
    layout.segments.push(LayoutSegment::Text {
        line_idx: 0,
        x: MESSAGE_PADDING_LEFT,
        y: MESSAGE_PADDING_VERTICAL,
        width: ASCII_ART_PLACEHOLDER_WIDTH,
        height: lh,
    });
    layout.source_text = placeholder.to_string();
    layout.line_count = 1;
    layout.rebuild_paint_commands();
}

pub fn build_message_layout(
    msg: &ChatMessage,
    channel_id: &str,
    container_width: f32,
    show_timestamp: bool,
    window: Option<&mut Window>,
) -> CanvasMessageLayout {
    let uses_window_text_metrics = window.is_some();
    let mut trace_guard = LayoutTraceGuard::enter(
        msg,
        channel_id,
        container_width,
        show_timestamp,
        uses_window_text_metrics,
    );
    let mut layout = CanvasMessageLayout::new(msg.id.clone(), channel_id);
    layout.uses_window_text_metrics = uses_window_text_metrics;
    layout.content_fingerprint = super::layout::message_content_fingerprint(msg);
    layout.scale_bits = super::layout_scale::current_bits();
    layout.mode = super::layout_mode::current();

    if let Some(date_iso) = msg.day_divider_date() {
        build_day_divider_layout(&mut layout, date_iso, container_width, window);
        trace_guard.finish(&layout);
        return layout;
    }

    let ascii_art = crate::backend::ascii_art::classify(&msg.content);
    let collapse_ascii = ascii_art.is_collapsible() && settings::get_collapse_ascii_art();

    if collapse_ascii {
        build_ascii_art_placeholder_layout(&mut layout);
        trace_guard.finish(&layout);
        return layout;
    }

    // Every row of a list of mentions is highlighted, so a tint would say nothing.
    layout.highlight_type = (msg.flags.highlight_type.as_ref())
        .filter(|_| !layout.mode.channel_names)
        .map(HighlightType::from);

    layout.low_trust = if msg.flags.is_automod {
        super::layout::LowTrustTreatment::AutoMod
    } else if msg.flags.is_restricted {
        super::layout::LowTrustTreatment::Restricted
    } else if msg.flags.is_monitored || msg.flags.is_suspicious_user {
        super::layout::LowTrustTreatment::Monitored
    } else {
        super::layout::LowTrustTreatment::None
    };

    let (reply_context, hidden_reply_context) = if settings::get_show_reply_context() {
        (msg.reply.as_ref(), None)
    } else {
        (None, msg.reply.as_ref())
    };
    layout.has_reply_indicator = reply_context.is_some();

    let content_y_offset = if let Some(reply) = reply_context {
        crate::log_ui!(
            debug,
            "Building reply indicator for msg {} -> replying to @{} (parent: {})",
            msg.id,
            reply.parent_display_name,
            reply.parent_msg_id
        );
        build_reply_indicator(&mut layout, reply, container_width);
        reply_indicator_top_gap() + reply_indicator_height()
    } else {
        0.0
    };

    let username_color =
        resolve_user_color(msg.user_id.as_deref(), &msg.sender, msg.color.as_deref())
            .as_deref()
            .map(get_cached_color)
            .unwrap_or(colors::text_primary());
    let show_7tv_paints = settings::get_show_seventv_name_paints();
    let show_7tv_badges = settings::get_show_seventv_cosmetic_badges();
    let show_7tv_shadows = settings::get_show_seventv_paint_shadows();
    let seven_tv_cosmetics = if show_7tv_paints || show_7tv_badges {
        msg.user_id
            .as_deref()
            .and_then(crate::backend::cosmetics::get_cached_user_cosmetics)
    } else {
        None
    };
    let mut effective_username_color = username_color;

    let is_action = msg.flags.is_action;
    let is_first_message = msg.flags.is_first_message;
    let is_returning_chatter =
        matches!(layout.highlight_type, Some(HighlightType::ReturningChatter));

    let text_layout_width = ascii_art.layout_width(container_width);
    let right_boundary = text_layout_width - MESSAGE_PADDING_RIGHT;

    let strike_deleted_content = msg.flags.is_deleted
        && msg.flags.deleted_presentation == echo_core::message::DeletedPresentation::Struck;
    let mut builder = LayoutBuilder::new_with_y_offset(
        right_boundary,
        show_timestamp,
        content_y_offset,
        window,
        strike_deleted_content,
    );

    if layout.mode.mod_buttons && message_takes_mod_buttons(msg) {
        for button in settings::get_mod_buttons() {
            let label = button.label.trim();
            if label.is_empty() || button.command.trim().is_empty() {
                continue;
            }
            builder.add_mod_button(label, button.command.as_str(), button.is_destructive);
        }
    }

    if show_timestamp {
        let timestamp_x = builder.current_x;
        let timestamp_str = get_cached_timestamp(msg.timestamp);
        builder.add_text_run(&timestamp_str, colors::text_muted(), false, false);
        builder.flush_text_segment();
        builder.timestamp_column_end_x = timestamp_x + timestamp_width() + TIMESTAMP_GAP;
        builder.set_x(builder.timestamp_column_end_x);
    }

    // A system row says itself which channel it is about.
    if layout.mode.channel_names && !msg.flags.is_system {
        builder.add_channel_name(msg.channel.trim_start_matches('#'));
    }

    if msg.flags.is_system {
        builder.mark_content_start();
    } else {
        backend::queue_bttv_pro_badge_lookup(&msg.channel, &msg.sender, msg.user_id.as_deref());

        if settings::get_show_live_chatter_indicator()
            && backend::twitch_api::get_cached_user_live_status(&msg.sender) == Some(true)
        {
            builder.add_inline_box("LIVE", colors::error(), px(3.0), px(1.0));
        }
        if is_first_message {
            builder.add_inline_box("NEW", colors::success(), px(3.0), px(1.0));
        }
        if is_returning_chatter {
            builder.add_inline_box("👋", colors::info(), px(2.0), px(1.0));
        }
        if settings::get_show_client_detection_icons()
            && let Some(label) = msg.flags.client_origin.badge_label()
        {
            let badge_color = match msg.flags.client_origin {
                echo_core::message::ClientOrigin::Web => colors::warning(),
                echo_core::message::ClientOrigin::Android
                | echo_core::message::ClientOrigin::Mobile => colors::success(),
                echo_core::message::ClientOrigin::Ios => colors::accent(),
                echo_core::message::ClientOrigin::Abnormal => colors::error(),
                echo_core::message::ClientOrigin::Unknown => colors::text_muted(),
            };
            builder.add_inline_box(label, badge_color, px(3.0), px(1.0));
        }

        let mut has_visible_badges = false;
        for badge_key in msg.badges.iter() {
            if !settings::should_show_chat_badge(badge_key) {
                continue;
            }

            if let Some(url) = get_cached_badge_url(badge_key, &msg.channel) {
                let info = get_cached_badge_info(badge_key, &msg.channel);
                has_visible_badges = true;
                builder.place_badge(&url, false, info.image_type());
            } else if echo_chat_render::ports::badge_set_pending(&msg.channel) {
                let bs = badge_size();
                has_visible_badges = true;
                builder.reserved_badge_channel = Some(std::sync::Arc::clone(&msg.channel));
                builder.wrap_unless_fits(bs);
                builder.advance(bs + badge_gap());
            }
        }

        for badge_key in
            backend::get_external_badge_keys(&msg.channel, &msg.sender, msg.user_id.as_deref())
        {
            if msg
                .badges
                .iter()
                .any(|existing| crate::backend::badges::badge_key_matches(existing, &badge_key))
            {
                continue;
            }
            if !settings::should_render_badge_key(&badge_key) {
                continue;
            }

            if let Some(url) = get_cached_badge_url(&badge_key, &msg.channel) {
                let info = get_cached_badge_info(&badge_key, &msg.channel);
                has_visible_badges = true;
                builder.place_badge(&url, false, info.image_type());
            }
        }

        let has_7tv_badge = if show_7tv_badges {
            seven_tv_cosmetics
                .as_ref()
                .and_then(|cosmetics| cosmetics.badge.as_ref())
                .map(|badge| {
                    let description = badge.tooltip.trim();
                    builder.place_badge(
                        &badge.url,
                        badge.is_animated,
                        ImageType::Badge {
                            name: badge.name.clone().into(),
                            description: (!description.is_empty())
                                .then(|| SharedString::from(description)),
                            tooltip_meta: Some(std::sync::Arc::new(BadgeTooltipMeta {
                                source_label: "7TV Badge".into(),
                                type_label: badge.name.clone().into(),
                                tier_label: None,
                                is_animated: badge.is_animated,
                            })),
                            background: None,
                        },
                    );
                    true
                })
                .unwrap_or(false)
        } else {
            false
        };

        if has_visible_badges || has_7tv_badge {
            builder.advance(badge_margin_right() - badge_gap());
        }

        let raw_display_name = msg.display_name.trim();
        let presented_display_name =
            settings::format_username_for_display(msg.sender.as_ref(), raw_display_name);

        let nickname = crate::backend::settings::apply_nickname_rules(
            msg.sender.as_ref(),
            raw_display_name,
            msg.user_id.as_deref(),
        );
        let base_display_name: &str = nickname.as_deref().unwrap_or(&presented_display_name);

        let maybe_paint = seven_tv_cosmetics
            .as_ref()
            .and_then(|cosmetics| cosmetics.paint.as_ref())
            .filter(|paint| show_7tv_paints && !settings::is_seventv_paint_hidden(&paint.id));
        let display_name = maybe_paint
            .map(|paint| paint.transformed_display_name(base_display_name))
            .unwrap_or_else(|| base_display_name.to_string());

        let username_width = builder.measure_text_width(&display_name, true);
        builder.wrap_unless_fits(username_width);

        let username_start_x = builder.current_x;
        builder.mark_author_start();

        if let Some(color) = maybe_paint.and_then(|paint| {
            add_7tv_painted_username(
                &mut builder,
                &display_name,
                paint,
                username_color,
                show_7tv_shadows,
            )
        }) {
            effective_username_color = color;
        } else {
            builder.add_text_run(&display_name, username_color, true, false);
        }

        debug_assert!(
            builder.current_x > username_start_x || msg.display_name.is_empty(),
            "Username '{}' has zero width - hitbox will not be clickable!",
            msg.display_name
        );

        builder.add_hitbox_guaranteed(HitboxKind::Username {
            login: SharedString::from(msg.sender.clone()),
            display_name: if raw_display_name.is_empty() {
                SharedString::from(msg.sender.clone())
            } else if raw_display_name == msg.display_name.as_ref() {
                SharedString::from(msg.display_name.clone())
            } else {
                SharedString::from(raw_display_name)
            },
            user_id: msg
                .user_id
                .as_ref()
                .map(|id| SharedString::from(id.clone())),
            color: Some(effective_username_color),
        });

        if is_action {
            builder.add_text_run(" ", effective_username_color, false, false);
        } else {
            builder.add_text_run(": ", colors::text_muted(), false, false);
        }
        builder.flush_text_segment();

        builder.mark_content_start();
    }

    let mut message_color = if msg.flags.is_system {
        colors::text_secondary()
    } else if is_action {
        // `/me` bodies take the Twitch username color, never a 7TV paint's
        // first stop, as SevenTV's UserMessage does.
        username_color
    } else {
        colors::text_primary()
    };
    if msg.flags.is_similar {
        message_color = message_color.opacity(SIMILAR_MESSAGE_DIM_OPACITY);
    }
    let is_deleted_placeholder = msg.flags.is_deleted
        && msg.flags.deleted_presentation == echo_core::message::DeletedPresentation::Collapsed;
    if is_deleted_placeholder {
        message_color = colors::text_muted();
    }

    let resolver = SlotResolver::new(msg.channel.as_ref());
    let remove_emote_spacing = settings::get_remove_emote_spacing();
    let current_user = settings::get_username();
    let mut emoji_style = None;
    let has_message_mention_highlight =
        matches!(layout.highlight_type.as_ref(), Some(HighlightType::Mention));

    // The message's own mention highlight already covers the row.
    let marks_current_user = |login: &str| {
        !has_message_mention_highlight
            && !msg.flags.is_system
            && current_user
                .as_ref()
                .is_some_and(|user| user.eq_ignore_ascii_case(login))
    };

    if let Some(reply) = hidden_reply_context
        && !msg.flags.is_system
        && !is_deleted_placeholder
        && !opens_with_reply_mention(&msg.content, reply)
    {
        let login = reply.parent_user_login.as_ref();
        add_mention(
            &mut builder,
            msg,
            login,
            &format!("@{}", reply.parent_display_name),
            marks_current_user(login),
        );
        push_wrapped_text_fragment(&mut builder, " ", message_color);
    }

    let render_units =
        resolve_render_units(&msg.slots, &resolver, settings::get_zero_width_enabled());
    let emote_display_rules = settings::emote_display_rules_snapshot();
    // Walks `msg.slots` beside the render units so a text-shown emote can use
    // the text that was typed. Only the rule path advances it.
    let mut emote_slot_cursor = 0usize;
    let mut emoji_spacing = EmojiSpacing::new(&msg.content);
    if let Some(lines) = content_line_limit(
        settings::get_message_line_limit(),
        msg,
        layout.mode.mod_buttons,
    ) {
        builder.limit_content_lines(lines);
    }
    builder.monospace_text = ascii_art.uses_art_layout();
    const MAX_EMBEDS_PER_MESSAGE: usize = 2;
    let mut deferred_embeds: Vec<(
        std::sync::Arc<str>,
        u32,
        crate::backend::link_types::EmbedMetadata,
    )> = Vec::new();
    // Pictures an earlier link of this message shows, or will show once its
    // metadata arrives: a later link to the same picture gets no card.
    let mut claimed_card_pictures: Vec<String> = Vec::new();
    let upload_success_url = match msg.flags.system_type.as_ref() {
        Some(crate::backend::models::SystemMessageType::UploadSuccess { url, .. }) => {
            Some(url.as_str())
        }
        _ => None,
    };
    let hide_link_urls = crate::backend::streamer_mode::should_hide_link_urls();
    let upload_preview = upload_success_url.filter(|_| !hide_link_urls).map(|url| {
        let thumbnail_url = (!crate::backend::streamer_mode::should_hide_link_thumbnails())
            .then(|| crate::backend::upload_history::lookup_known_upload_url(url))
            .flatten()
            .and_then(|known| known.is_share_url.then_some(known.thumbnail_url))
            .flatten()
            .map(SharedString::from);
        (SharedString::from(url), thumbnail_url)
    });

    let giant_emote_unit_index = if msg.flags.is_gigantified_emote || msg.flags.is_ffz_giant_emote {
        render_units
            .iter()
            .rposition(|unit| matches!(unit, SlotRenderUnit::Emote(_)))
    } else {
        None
    };
    let giant_emote_scale = if giant_emote_unit_index.is_some() {
        settings::get_giant_emote_scale()
    } else {
        1.0
    };
    let twitch_gif_scale = settings::get_twitch_gif_scale();

    for (unit_index, unit) in render_units.iter().enumerate() {
        match unit {
            SlotRenderUnit::Text(text) => {
                builder.flush_layered_emote();

                let after_emote = matches!(builder.last_token_type, LastTokenType::Emote);
                let text = if after_emote {
                    text.trim_start_matches(char::is_whitespace)
                } else {
                    text.as_ref()
                };
                if text.is_empty() {
                    continue;
                }

                let glued_to_emoji = unit_index > 0
                    && matches!(render_units[unit_index - 1], SlotRenderUnit::Emoji { .. })
                    && !emoji_spacing.space_after();
                if after_emote && !glued_to_emoji {
                    builder.ensure_source_separator();
                }

                if text.is_ascii() {
                    push_text_segment(&mut builder, text, message_color);
                    continue;
                }

                let emoji_style = emoji_style.get_or_insert_with(settings::get_emoji_style);
                let segments = parse_emoji(text, &*emoji_style);

                for segment in segments {
                    match segment {
                        TextSegment::Text(text_part) => {
                            push_text_segment(&mut builder, &text_part, message_color);
                        }
                        TextSegment::Emoji {
                            char: emoji_char,
                            url,
                            name,
                        } => {
                            let had_text = builder.flush_text_segment();

                            if had_text {
                                builder.last_token_type = LastTokenType::Text;
                            }
                            let size = emoji_size();
                            advance_before_emote_like(&mut builder, remove_emote_spacing, size);

                            builder.wrap_unless_fits(size);

                            let source_range = builder.append_source_text_at_current_x(&emoji_char);

                            builder.add_image(
                                &url,
                                size,
                                size,
                                false,
                                ImageType::Emote {
                                    name: name.into(),
                                    tooltip_meta: None,
                                },
                                Some(source_range),
                            );
                            builder.advance(size);
                            builder.last_token_type = LastTokenType::Emote;
                        }
                    }
                }
            }
            SlotRenderUnit::Emote(emote_unit) => {
                let scale_multiplier = if giant_emote_unit_index == Some(unit_index) {
                    giant_emote_scale
                } else {
                    1.0
                };
                match emote_display_rules.as_deref() {
                    None => add_emote_render_unit(
                        &mut builder,
                        &emote_unit.base,
                        &emote_unit.overlays,
                        &[],
                        remove_emote_spacing,
                        scale_multiplier,
                        emote_unit.modifier_flags,
                    ),
                    Some(rules) => add_emote_render_unit_with_rules(
                        &mut builder,
                        emote_unit,
                        EmoteSlotSource {
                            slots: &msg.slots,
                            cursor: &mut emote_slot_cursor,
                        },
                        rules,
                        msg.channel.as_ref(),
                        message_color,
                        remove_emote_spacing,
                        scale_multiplier,
                    ),
                }
            }
            SlotRenderUnit::TwitchGif {
                id: _,
                url,
                alt_text,
            } => {
                builder.flush_text_segment();
                builder.flush_layered_emote();
                if builder.current_x > MESSAGE_PADDING_LEFT {
                    builder.wrap_line();
                }

                let available_width = (builder.right_boundary - builder.current_x).max(1.0);
                let max_height = 100.0 * twitch_gif_scale * emote_size()
                    / echo_chat_render::layout::EMOTE_SIZE_BASE;
                let (gif_width, gif_height) = if let Some((width, height)) =
                    echo_chat_render::ports::decoded_image_size(url)
                {
                    let scale = (available_width / width as f32).min(max_height / height as f32);
                    (width as f32 * scale, height as f32 * scale)
                } else {
                    builder.track_native_dimension_url(url);
                    let size = max_height.min(available_width);
                    (size, size)
                };
                if !alt_text.starts_with(char::is_whitespace) {
                    builder.ensure_source_separator();
                }
                let source_range = builder.append_source_text_at_current_x(alt_text);
                builder.add_image(
                    url,
                    gif_width,
                    gif_height,
                    true,
                    ImageType::TwitchGif {
                        alt_text: SharedString::from(alt_text.clone()),
                    },
                    Some(source_range),
                );
                builder.advance(gif_width);
                builder.last_token_type = LastTokenType::Emote;
                if unit_index + 1 < render_units.len() {
                    builder.wrap_line();
                }
            }
            SlotRenderUnit::Cheermote(cheer) => {
                let mut color = get_cached_color(&cheer.color);
                if msg.flags.is_similar {
                    color = color.opacity(SIMILAR_MESSAGE_DIM_OPACITY);
                }
                add_cheermote(&mut builder, cheer, color, remove_emote_spacing);
            }
            SlotRenderUnit::Url { url, embed_id } => {
                let embed_id = *embed_id;
                use crate::backend::bridge::{get_embed_metadata, is_embed_expanded_state};
                use crate::backend::settings::get_embed_display_mode;

                builder.flush_layered_emote();

                let hide_link_url = hide_link_urls;
                let suppress_rich_preview = upload_success_url.is_some()
                    || crate::backend::upload_history::is_known_upload_deletion_url(url);

                let embed_mode = get_embed_display_mode();
                let metadata_opt = if hide_link_url || suppress_rich_preview {
                    None
                } else {
                    get_embed_metadata(url)
                };

                let should_show_preview = !suppress_rich_preview
                    && match embed_mode {
                        crate::backend::settings::EmbedDisplayMode::None => false,
                        crate::backend::settings::EmbedDisplayMode::Click => {
                            is_embed_expanded_state(&msg.id, embed_id, url)
                        }
                        crate::backend::settings::EmbedDisplayMode::Always => {
                            metadata_opt.is_some()
                        }
                    };
                // One card per picture: a later link to a picture an earlier
                // link's card shows (the bot's `-p` line names the channel
                // and then its stream preview) stays a plain link. The
                // decision uses the URLs, not which metadata arrived first,
                // so the kept card never changes; an earlier link claims its
                // picture while its metadata is pending and releases it only
                // if its card turns out not to show it. That release arrives
                // with the link's metadata, which rebuilds the row.
                let card_picture = crate::backend::link_types::card_picture_key(url);
                let duplicate_picture = claimed_card_pictures.contains(&card_picture);
                if !duplicate_picture
                    && !hide_link_url
                    && !suppress_rich_preview
                    && match embed_mode {
                        crate::backend::settings::EmbedDisplayMode::None => false,
                        crate::backend::settings::EmbedDisplayMode::Click => {
                            is_embed_expanded_state(&msg.id, embed_id, url)
                        }
                        crate::backend::settings::EmbedDisplayMode::Always => true,
                    }
                    && link_claims_card_picture(url, &card_picture, metadata_opt.as_ref())
                {
                    claimed_card_pictures.push(card_picture);
                }
                if should_show_preview
                    && !duplicate_picture
                    && deferred_embeds.len() < MAX_EMBEDS_PER_MESSAGE
                    && let Some(metadata) = metadata_opt
                {
                    deferred_embeds.push((url.clone(), embed_id, metadata));
                }

                if hide_link_url {
                    builder.flush_text_segment();

                    advance_before_link_like(&mut builder);

                    let display = "[link hidden]";
                    let url_width = builder.measure_text_width(display, false);

                    builder.wrap_unless_fits(url_width);

                    builder.add_text_run(display, colors::text_muted(), false, false);
                    builder.flush_text_segment();
                    builder.last_token_type = LastTokenType::Link;
                } else {
                    let embed_id = if upload_success_url.is_some() {
                        crate::backend::upload_history::UPLOAD_LINK_NO_PREVIEW
                    } else {
                        embed_id
                    };
                    add_link(&mut builder, url, embed_id);
                }
            }
            SlotRenderUnit::Mention(username) => {
                let mention_text = if msg.flags.is_system {
                    username.to_string()
                } else {
                    format!("@{}", username)
                };
                add_mention(
                    &mut builder,
                    msg,
                    username,
                    &mention_text,
                    marks_current_user(username),
                );
            }

            SlotRenderUnit::Emoji { emoji, url } => {
                builder.flush_text_segment();
                builder.flush_layered_emote();

                let emoji_size = emoji_size();
                let emoji_width = emoji_size;
                advance_before_emote_like(&mut builder, remove_emote_spacing, emoji_size);

                builder.wrap_unless_fits(emoji_width);

                if emoji_spacing.space_before(emoji) {
                    builder.ensure_source_separator();
                }
                let source_range = builder.append_source_text_at_current_x(emoji);

                let emoji_label = SharedString::from(emoji.as_ref());
                builder.add_image(
                    url,
                    emoji_width,
                    emoji_size,
                    false,
                    ImageType::Emote {
                        name: emoji_label.clone(),
                        tooltip_meta: None,
                    },
                    Some(source_range),
                );

                builder.add_hitbox(HitboxKind::Emoji { emoji: emoji_label });

                builder.advance_by(emoji_width);
                builder.last_token_type = LastTokenType::Emote;
            }
        }
    }

    if builder.finish_line_limit() {
        // The cards belong to links that may be past the cut; the opened
        // message shows them.
        deferred_embeds.clear();
    }

    if msg.flags.is_automod && msg.flags.is_automod_pending {
        builder.flush_text_segment();
        let actions_width = builder.measure_text_width("  Allow    Deny", true);
        builder.wrap_unless_fits(actions_width);
        builder.add_text_run("  ", colors::text_muted(), false, false);
        builder.flush_text_segment();
        builder.add_text_run("Allow", colors::success(), true, true);
        builder.add_hitbox(HitboxKind::AutomodAction { allow: true });
        builder.flush_text_segment();
        builder.add_text_run("    ", colors::text_muted(), false, false);
        builder.flush_text_segment();
        builder.add_text_run("Deny", colors::error(), true, true);
        builder.add_hitbox(HitboxKind::AutomodAction { allow: false });
        builder.flush_text_segment();
    }

    if !deferred_embeds.is_empty() {
        use super::layout::{EmbedPlatform, LayoutSegment};
        use crate::backend::bridge::is_embed_expanded_state;
        use crate::backend::link_types::MediaKind;

        builder.break_to_block();

        for (url, embed_id, metadata) in deferred_embeds {
            builder.current_y += TRAILING_BLOCK_GAP;

            let platform = match metadata.media.as_ref().map(|media| media.kind) {
                Some(MediaKind::Video) => EmbedPlatform::Video,
                Some(MediaKind::Image) | None => embed_platform_for(&metadata.link_info.link_type),
            };

            let available_width = (builder.right_boundary - MESSAGE_PADDING_LEFT).max(0.0);
            let thumbnail_mode = settings::get_embed_thumbnail_mode();
            let image_width = if !crate::backend::streamer_mode::should_hide_link_thumbnails()
                && crate::backend::embed_thumbnails::should_render_thumbnail(
                    thumbnail_mode,
                    metadata.thumbnail_url.as_deref(),
                )
                && let Some((_, height_cap)) =
                    crate::backend::embed_thumbnails::thumbnail_dimensions(thumbnail_mode)
                && let Some((width, height)) = metadata
                    .thumbnail_url
                    .as_deref()
                    .and_then(super::native_dimensions::decoded_image_size)
            {
                width as f32 / height as f32 * height_cap
            } else {
                0.0
            };
            let preview_width = available_width.min(
                EMBED_PREFERRED_WIDTH.max(image_width + EMBED_ACCENT_WIDTH + EMBED_PADDING * 2.0),
            );
            let (geometry, preview_height) =
                shape_embed_preview_geometry(&mut builder, preview_width, &metadata);

            builder.segments.push(LayoutSegment::EmbedPreview {
                url: SharedString::from(url.clone()),
                platform,
                thumbnail_url: (geometry.thumbnail_width > 0.0)
                    .then(|| metadata.thumbnail_url.map(Into::into))
                    .flatten(),
                title: metadata.title.map(Into::into),
                description: metadata.description.map(Into::into),
                subtitle: metadata.subtitle.map(Into::into),
                duration: metadata.duration.map(Into::into),
                x: MESSAGE_PADDING_LEFT,
                y: builder.current_y,
                width: preview_width,
                height: preview_height,
                geometry,
                is_expanded: is_embed_expanded_state(&msg.id, embed_id, &url),
                is_loading: false,
            });

            builder.hitboxes.push(HitboxRegion {
                bounds: Bounds::new(
                    point(px(MESSAGE_PADDING_LEFT), px(builder.current_y)),
                    size(px(preview_width), px(preview_height)),
                ),
                kind: HitboxKind::EmbedPreview {
                    url: SharedString::from(url.clone()),
                    embed_id,
                    is_expanded: is_embed_expanded_state(&msg.id, embed_id, &url),
                },
            });

            if let Some(source_url) = metadata.media.as_ref().and_then(|media| {
                (media.kind == MediaKind::Image && !media.source_url.is_empty())
                    .then_some(media.source_url.as_str())
            }) && geometry.thumbnail_width > 0.0
                && geometry.thumbnail_height > 0.0
            {
                builder.hitboxes.push(HitboxRegion {
                    bounds: Bounds::new(
                        point(
                            px(MESSAGE_PADDING_LEFT + EMBED_ACCENT_WIDTH + EMBED_PADDING),
                            px(builder.current_y + EMBED_PADDING),
                        ),
                        size(px(geometry.thumbnail_width), px(geometry.thumbnail_height)),
                    ),
                    kind: HitboxKind::MediaInspector {
                        source_url: SharedString::from(source_url),
                        url: SharedString::from(url.clone()),
                        embed_id,
                    },
                });
            }

            builder.current_y += preview_height + TRAILING_BLOCK_GAP;
            builder.start_line_at(builder.content_start_x);
            builder.last_token_type = LastTokenType::None;
        }
    }

    if let Some((url, thumbnail_url)) = upload_preview {
        builder.break_to_block();

        const SQUARE: (f32, f32) = (UPLOAD_PREVIEW_HEIGHT, UPLOAD_PREVIEW_HEIGHT);
        builder.current_y += UPLOAD_PREVIEW_GAP_ABOVE;
        let available_width = (builder.right_boundary - MESSAGE_PADDING_LEFT).max(0.0);
        let label_width = UPLOAD_LABEL_MAX_WIDTH.min(available_width * UPLOAD_LABEL_MAX_SHARE);
        let max_thumbnail_width = (available_width - label_width - UPLOAD_LABEL_GAP).max(0.0);
        let (source_width, source_height) = thumbnail_url
            .as_ref()
            .map(|url| preview_source_dimensions(&mut builder, url.as_ref(), SQUARE))
            .unwrap_or(SQUARE);
        let (thumbnail_width, _) = crate::backend::embed_thumbnails::fit_thumbnail_to_height(
            source_width,
            source_height,
            max_thumbnail_width,
            UPLOAD_PREVIEW_HEIGHT,
        );
        let preview_width = (thumbnail_width + UPLOAD_LABEL_GAP + label_width).min(available_width);
        builder.segments.push(LayoutSegment::UploadPreview {
            url,
            thumbnail_url,
            thumbnail_width,
            x: MESSAGE_PADDING_LEFT,
            y: builder.current_y,
            width: preview_width,
            height: UPLOAD_PREVIEW_HEIGHT,
        });
        builder.current_y += UPLOAD_PREVIEW_HEIGHT + TRAILING_BLOCK_GAP;
        builder.start_line_at(builder.content_start_x);
        builder.last_token_type = LastTokenType::None;
    }

    builder.finalize(&mut layout);

    layout.hitbox_regions.push(HitboxRegion {
        bounds: Bounds::new(
            point(px(0.0), px(0.0)),
            size(px(container_width), px(layout.height)),
        ),
        kind: HitboxKind::MessageBackground {
            message_id: SharedString::from(msg.id.clone()),
        },
    });

    layout.rebuild_paint_commands();

    layout.has_element_segments = layout.segments.iter().any(|segment| match segment {
        LayoutSegment::InlineBox { .. }
        | LayoutSegment::EmbedPreview { .. }
        | LayoutSegment::UploadPreview { .. }
        | LayoutSegment::ReplyIndicator { .. } => true,
        LayoutSegment::Image {
            url,
            is_animated,
            overlays,
            ..
        } => {
            *is_animated
                || is_svg_image_url(url.as_ref())
                || overlays
                    .iter()
                    .any(|overlay| overlay.is_animated || is_svg_image_url(overlay.url.as_ref()))
        }
        LayoutSegment::LayeredImage { layers, .. } => layers
            .iter()
            .any(|layer| layer.is_animated || is_svg_image_url(layer.url.as_ref())),
        LayoutSegment::Text { .. } => false,
    });

    trace_guard.finish(&layout);
    layout
}

/// Lines of content `msg` may show under the height limit setting `limit`.
/// Notices, held messages, rows with moderation buttons and rows the user
/// opened show in full.
fn content_line_limit(limit: u8, msg: &ChatMessage, mod_buttons: bool) -> Option<u32> {
    let flags = &msg.flags;
    let shows_in_full = limit == 0
        || mod_buttons
        || flags.height_expanded
        || flags.is_system
        || flags.is_usernotice
        || flags.is_automod;
    (!shows_in_full).then_some(u32::from(limit))
}

/// Whether a reply's text already names its parent, which happens when the
/// mention was all it said.
fn opens_with_reply_mention(content: &str, reply: &ReplyInfo) -> bool {
    content.strip_prefix('@').is_some_and(|rest| {
        [&reply.parent_user_login, &reply.parent_display_name]
            .into_iter()
            .any(|name| {
                !name.is_empty()
                    && rest
                        .get(..name.len())
                        .is_some_and(|head| head.eq_ignore_ascii_case(name))
                    && !rest[name.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
            })
    })
}

/// Append a mention of `login`, shown as `text`, in that chatter's colour.
fn add_mention(
    builder: &mut LayoutBuilder<'_>,
    msg: &ChatMessage,
    login: &str,
    text: &str,
    highlight: bool,
) {
    builder.flush_text_segment();
    builder.flush_layered_emote();

    advance_before_link_like(builder);

    let mention_width = builder.measure_text_width(text, true);
    builder.wrap_unless_fits(mention_width);

    let mention_start_x = builder.current_x;
    let mention_y = builder.current_y;

    let mention_color = if login.eq_ignore_ascii_case(&msg.sender) {
        msg.color
            .as_ref()
            .map(|c| get_cached_color(c))
            .unwrap_or_else(colors::text_primary)
    } else {
        get_user_color(login)
            .map(|hex| get_cached_color(&hex))
            .unwrap_or_else(colors::text_primary)
    };

    builder.add_text_run(text, mention_color, true, false);

    debug_assert!(
        builder.current_x > mention_start_x,
        "Mention '{text}' has zero width - hitbox will not be clickable!"
    );

    builder.add_hitbox_guaranteed(HitboxKind::Mention {
        username: SharedString::from(login.to_string()),
    });

    if highlight {
        builder.add_mention_highlight(mention_start_x, mention_y, mention_width);
    }

    builder.flush_text_segment();
    builder.last_token_type = if msg.flags.is_system {
        LastTokenType::Text
    } else {
        LastTokenType::Link
    };
}

/// Build reply indicator segments (L-shaped connector + @user + preview)
fn build_reply_indicator(
    layout: &mut CanvasMessageLayout,
    reply: &ReplyInfo,
    container_width: f32,
) {
    let parent_color = get_user_color(&reply.parent_user_login)
        .map(|hex| get_cached_color(&hex))
        .unwrap_or(colors::text_secondary());
    let presented_parent_name =
        settings::format_username_for_display(&reply.parent_user_login, &reply.parent_display_name);
    let nickname = settings::apply_nickname_rules(
        &reply.parent_user_login,
        &reply.parent_display_name,
        reply.parent_user_id.as_deref(),
    );
    let presented_parent_name = nickname.as_deref().unwrap_or(&presented_parent_name);

    let preview = reply
        .parent_msg_body
        .as_ref()
        .map(|body| {
            let body = body.trim();
            if contains_url(body) {
                body.to_string()
            } else if body.chars().count() > REPLY_PREVIEW_MAX_CHARS {
                let truncated: String = body
                    .chars()
                    .take(REPLY_PREVIEW_MAX_CHARS.saturating_sub(3))
                    .collect();
                format!("{}...", truncated)
            } else {
                body.to_string()
            }
        })
        .unwrap_or_default();

    let connector_x = MESSAGE_PADDING_LEFT + REPLY_CONNECTOR_LEFT;
    let text_x = connector_x + REPLY_CONNECTOR_ARM + REPLY_CONNECTOR_GAP;
    let available_width = container_width - text_x - MESSAGE_PADDING_RIGHT;
    let parent_display_name = SharedString::from(presented_parent_name);
    let indicator_y = MESSAGE_PADDING_VERTICAL + reply_indicator_top_gap();

    layout.segments.push(LayoutSegment::ReplyIndicator {
        connector_x,
        connector_y: indicator_y,
        connector_height: reply_indicator_height() - 4.0,
        parent_display_name: parent_display_name.clone(),
        parent_color,
        preview_text: preview.into(),
        text_x,
        width: available_width,
    });

    layout.hitbox_regions.push(HitboxRegion {
        bounds: Bounds::new(
            point(px(MESSAGE_PADDING_LEFT), px(indicator_y)),
            size(
                px(container_width - MESSAGE_PADDING_LEFT - MESSAGE_PADDING_RIGHT),
                px(reply_indicator_height()),
            ),
        ),
        kind: HitboxKind::ReplyIndicator {
            parent_msg_id: SharedString::from(reply.parent_msg_id.clone()),
            parent_display_name,
            parent_preview: reply
                .parent_msg_body
                .as_ref()
                .map(|body| SharedString::from(body.clone())),
        },
    });
}

fn rgba_to_hsla(color: crate::backend::cosmetics_core::RgbaColor) -> Hsla {
    let r = color.r as f32 / 255.0;
    let g = color.g as f32 / 255.0;
    let b = color.b as f32 / 255.0;
    let alpha = color.a as f32 / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;

    if (max - min).abs() <= f32::EPSILON {
        return hsla(0.0, 0.0, lightness, alpha);
    }

    let delta = max - min;
    let saturation = if lightness > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    let hue = if (max - r).abs() <= f32::EPSILON {
        ((g - b) / delta + if g < b { 6.0 } else { 0.0 }) / 6.0
    } else if (max - g).abs() <= f32::EPSILON {
        ((b - r) / delta + 2.0) / 6.0
    } else {
        ((r - g) / delta + 4.0) / 6.0
    };

    hsla(hue, saturation, lightness, alpha)
}

fn add_7tv_painted_username(
    builder: &mut LayoutBuilder<'_>,
    display_name: &str,
    paint: &crate::backend::cosmetics_core::SevenTvNamePaint,
    fallback_color: Hsla,
    show_shadows: bool,
) -> Option<Hsla> {
    if display_name.is_empty() {
        return None;
    }

    let has_image_layer = paint
        .gradients
        .iter()
        .any(|layer| layer.image_url.is_some());
    let base_color = if has_image_layer {
        fallback_color
    } else {
        paint
            .representative_color()
            .map(rgba_to_hsla)
            .unwrap_or(fallback_color)
    };
    let current_color = hsla_to_rgba(fallback_color);
    let font_weight = font_weight_for_7tv_paint(paint);
    let byte_start = builder.pending_text.len();
    builder.add_text_run_weighted(
        display_name,
        base_color.alpha(0.0),
        true,
        false,
        font_weight,
    );
    let byte_end = builder.pending_text.len();

    builder.pending_seventv_paint = Some(std::sync::Arc::new(SevenTvLinePaint::new(
        paint.clone(),
        current_color,
        byte_start..byte_end,
        show_shadows,
    )));

    Some(base_color)
}

fn hsla_to_rgba(color: Hsla) -> crate::backend::cosmetics_core::RgbaColor {
    let rgb = color.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    crate::backend::cosmetics_core::RgbaColor {
        r: channel(rgb.r),
        g: channel(rgb.g),
        b: channel(rgb.b),
        a: channel(rgb.a),
    }
}

fn font_weight_for_7tv_paint(
    paint: &crate::backend::cosmetics_core::SevenTvNamePaint,
) -> Option<FontWeight> {
    paint.text.weight.map(|weight| match weight {
        0..=450 => FontWeight::NORMAL,
        451..=550 => FontWeight::MEDIUM,
        551..=750 => FontWeight::SEMIBOLD,
        _ => FontWeight::BOLD,
    })
}

fn uses_bold_metrics(font_weight: Option<FontWeight>) -> bool {
    matches!(font_weight, Some(w) if w == FontWeight::SEMIBOLD || w == FontWeight::BOLD)
}

/// Moderation buttons act on a chatter: skip system rows, the viewer's own
/// messages and the broadcaster's.
fn message_takes_mod_buttons(msg: &ChatMessage) -> bool {
    if msg.flags.is_system || msg.sender.is_empty() {
        return false;
    }
    let channel = msg.channel.trim_start_matches('#');
    !msg.sender.eq_ignore_ascii_case(channel)
        && !msg
            .sender
            .eq_ignore_ascii_case(&settings::get_username_lowercase())
}

#[cfg(test)]
mod tests {
    use super::builder::PendingLayeredImage;
    use super::*;
    use core::prelude::v1::test;
    use std::sync::Arc;

    /// Builder fixture for the boundary-spacing tests.
    fn spacing_test_builder() -> LayoutBuilder<'static> {
        let mut builder = LayoutBuilder::new_with_y_offset(1000.0, false, 0.0, None, false);
        builder.content_start_x = MESSAGE_PADDING_LEFT;
        builder.current_x = MESSAGE_PADDING_LEFT + 120.0;
        builder
    }

    /// A link card whose thumbnail failed used to be stale again the moment it
    /// was rebuilt, so the canvas redrew it every frame until the settle cap.
    #[test]
    fn a_failed_preview_image_is_stale_once_and_again_when_a_retry_decodes_it() {
        use std::sync::atomic::{AtomicBool, Ordering};

        const URL: &str = "https://example.invalid/failed-preview.jpg";
        static FAILED: AtomicBool = AtomicBool::new(false);
        static DECODED: AtomicBool = AtomicBool::new(false);
        echo_chat_render::ports::install_image_failed(|url| {
            url == URL && FAILED.load(Ordering::Relaxed)
        });
        echo_chat_render::ports::install_decoded_image_size(|url| {
            (url == URL && DECODED.load(Ordering::Relaxed)).then_some((320, 180))
        });
        let layout_with_preview = || {
            let mut builder = spacing_test_builder();
            builder.track_native_dimension_url(URL);
            builder.track_native_dimension_url(URL);
            let mut layout = CanvasMessageLayout::new("preview".to_string(), "test-channel");
            builder.finalize(&mut layout);
            assert!(layout.awaits_native_dimensions());
            layout
        };

        let loading = layout_with_preview();
        assert_eq!(loading.pending_native_dimension_urls.len(), 1);
        assert!(!loading.is_stale_for_channel());

        FAILED.store(true, Ordering::Relaxed);
        assert!(loading.is_stale_for_channel());
        let failed = layout_with_preview();
        assert_eq!(failed.failed_native_dimension_urls.len(), 1);
        assert!(!failed.is_stale_for_channel());

        // A retry clears the failure while it loads, then decodes.
        FAILED.store(false, Ordering::Relaxed);
        assert!(!failed.is_stale_for_channel());
        DECODED.store(true, Ordering::Relaxed);
        assert!(failed.is_stale_for_channel());
    }

    #[test]
    fn whitespace_at_a_wrap_point_stays_in_source_text() {
        let mut builder = spacing_test_builder();
        builder.mark_content_start();
        builder.add_text_run("foo", colors::text_primary(), false, false);
        builder.last_token_type = LastTokenType::Text;
        builder.right_boundary = builder.current_x;

        push_wrapped_text_fragment(&mut builder, " bar", colors::text_primary());

        let mut layout = CanvasMessageLayout::new("wrap-space".to_string(), "test-channel");
        builder.finalize(&mut layout);
        assert_eq!(layout.source_text, "foo bar");
        assert_eq!(layout.shaped_lines.len(), 2);
        assert_eq!(layout.shaped_lines[1].source_start_char, 4);
    }

    #[test]
    fn rtl_text_keeps_logical_order_in_source_text() {
        let rtl_text = "שלום עולם";
        let msg = ChatMessage {
            id: Arc::from("rtl-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("tester"),
            display_name: Arc::from("Tester"),
            content: Arc::from(rtl_text),
            slots: vec![MessageSlot::text(rtl_text)].into(),
            ..ChatMessage::default()
        };

        let layout = build_message_layout(&msg, "test-channel", 900.0, false, None);
        assert!(
            layout.source_text.contains(rtl_text),
            "source_text should preserve logical RTL order"
        );
    }

    #[test]
    fn the_layout_knows_where_the_author_and_the_message_start_in_source_text() {
        let body = "hello there";
        let mut msg = ChatMessage {
            id: Arc::from("prefix-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("tester"),
            display_name: Arc::from("Tester"),
            content: Arc::from(body),
            slots: vec![MessageSlot::text(body)].into(),
            ..ChatMessage::default()
        };
        let parts = |msg: &ChatMessage| {
            let layout = build_message_layout(msg, "test-channel", 900.0, true, None);
            let chars: Vec<char> = layout.source_text.chars().collect();
            let author = layout.source_author_start..layout.source_content_start;
            (
                chars[..author.start].iter().collect::<String>(),
                chars[author.clone()].iter().collect::<String>(),
                chars[author.end..].iter().collect::<String>(),
            )
        };

        let timestamp = get_cached_timestamp(msg.timestamp).to_string();
        assert_eq!(
            parts(&msg),
            (timestamp.clone(), "Tester: ".to_string(), body.to_string())
        );
        msg.flags.is_system = true;
        assert_eq!(parts(&msg), (timestamp, String::new(), body.to_string()));
    }

    #[test]
    fn ascii_text_slot_preserves_hard_breaks_and_source_text() {
        let body = "first row\r\nsecond row\nthird row\rfourth row";
        let msg = ChatMessage {
            id: Arc::from("ascii-breaks-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("tester"),
            display_name: Arc::from("Tester"),
            content: Arc::from(body),
            slots: vec![MessageSlot::text(body)].into(),
            ..ChatMessage::default()
        };

        let layout = build_message_layout(&msg, "test-channel", 900.0, false, None);

        assert!(
            layout.source_text.ends_with(body),
            "ASCII text must retain its original line endings for copy/selection"
        );
        assert_eq!(
            layout.line_count, 4,
            "each authored ASCII hard break should start the next layout line"
        );
    }

    #[test]
    fn text_after_unicode_emoji_gets_boundary_space() {
        let msg = ChatMessage {
            id: Arc::from("emoji-spacing-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("tester"),
            display_name: Arc::from("Tester"),
            content: Arc::from("a😀b"),
            slots: vec![MessageSlot::text("a😀b")].into(),
            ..ChatMessage::default()
        };

        let layout = build_message_layout(&msg, "test-channel", 900.0, false, None);
        let (emoji_x, emoji_width) = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::Image { x, width, .. } => Some((*x, *width)),
                _ => None,
            })
            .expect("expected unicode emoji image segment");

        let text_after_x = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::Text { line_idx, x, .. }
                    if layout
                        .shaped_lines
                        .get(*line_idx)
                        .is_some_and(|line| line.text.as_ref() == "b") =>
                {
                    Some(*x)
                }
                _ => None,
            })
            .expect("expected text segment after emoji");

        assert!(
            text_after_x > emoji_x + emoji_width,
            "text after emoji should start after a boundary gap"
        );
    }

    #[test]
    fn a_cheermote_is_an_image_with_its_amount_on_the_same_line() {
        let channel = "cheer-layout";
        crate::backend::cheermotes::install_test_set(channel);
        let slots = |text: &str| {
            crate::backend::cheermotes::apply(vec![MessageSlot::text(text)], channel, 300)
        };
        let layout = |text: &str, width: f32| {
            let msg = ChatMessage {
                id: Arc::from("cheer-msg"),
                channel: Arc::from(channel),
                sender: Arc::from("tester"),
                display_name: Arc::from("Tester"),
                content: Arc::from(text),
                slots: slots(text).into(),
                ..ChatMessage::default()
            };
            build_message_layout(&msg, channel, width, false, None)
        };

        let row = layout("gg cheer100 nice cheer200", 900.0);
        assert!(row.source_text.ends_with("gg cheer100 nice cheer200"));
        assert_eq!(row.animated_emote_count, 2);
        let names: Vec<_> = row
            .hitbox_regions
            .iter()
            .filter_map(|hitbox| match &hitbox.kind {
                HitboxKind::Emote { name, meta, .. } => {
                    let meta = meta.as_ref().expect("a cheermote has a tooltip");
                    assert_eq!(meta.source_label.as_ref(), "Twitch Cheermote");
                    // Without an id there is nothing to make a display rule for.
                    assert!(meta.emote_id.is_empty());
                    Some(name.to_string())
                }
                _ => None,
            })
            .collect();
        assert_eq!(names, ["cheer100", "cheer200"]);
        let amount = |layout: &CanvasMessageLayout| {
            layout
                .segments
                .iter()
                .find_map(|segment| match segment {
                    LayoutSegment::Text { line_idx, x, y, .. } => {
                        let line = &layout.shaped_lines[*line_idx];
                        line.text
                            .starts_with("100")
                            .then(|| (*x, *y, line.gpui_runs[0].color))
                    }
                    _ => None,
                })
                .expect("the amount is text")
        };
        assert_eq!(amount(&row).2, get_cached_color("#9c3ee8"));

        // Wherever the row wraps, the amount directly follows its image.
        for width in 60..200 {
            let row = layout("gg cheer100", width as f32);
            let (image_end, image_bottom) = row
                .segments
                .iter()
                .find_map(|segment| match segment {
                    LayoutSegment::Image {
                        x,
                        y,
                        width,
                        height,
                        ..
                    } => Some((x + width, y + height)),
                    _ => None,
                })
                .expect("the image");
            let (x, y, _) = amount(&row);
            assert!((x - image_end).abs() < 0.01, "{width}");
            assert!(y < image_bottom, "{width}");
        }
    }

    #[test]
    fn text_after_unicode_emoji_with_authored_space_uses_boundary_gap() {
        let msg = ChatMessage {
            id: Arc::from("emoji-authored-space-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("tester"),
            display_name: Arc::from("Tester"),
            content: Arc::from("a😀 b"),
            slots: vec![MessageSlot::text("a😀 b")].into(),
            ..ChatMessage::default()
        };

        let layout = build_message_layout(&msg, "test-channel", 900.0, false, None);
        let (emoji_x, emoji_width) = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::Image { x, width, .. } => Some((*x, *width)),
                _ => None,
            })
            .expect("expected unicode emoji image segment");

        let text_after_x = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::Text { line_idx, x, .. }
                    if layout
                        .shaped_lines
                        .get(*line_idx)
                        .is_some_and(|line| line.text.as_ref() == "b") =>
                {
                    Some(*x)
                }
                _ => None,
            })
            .expect("expected text segment after emoji");

        assert!(
            text_after_x > emoji_x + emoji_width,
            "authored whitespace after emoji should not reduce the media boundary gap"
        );
    }

    #[test]
    fn copied_text_keeps_the_spaces_around_emoji() {
        for (content, slots) in [
            ("charlie 😂 delta", ["charlie", "😂", "delta"].as_slice()),
            ("wow😂😂 ok", ["wow", "😂", "😂", "ok"].as_slice()),
            ("so 😂 😂good", ["so", "😂", "😂", "good"].as_slice()),
        ] {
            let slots: Vec<_> = slots
                .iter()
                .map(|part| match *part {
                    "😂" => MessageSlot::Emoji {
                        emoji: Arc::from("😂"),
                    },
                    text => MessageSlot::text(text),
                })
                .collect();
            let msg = ChatMessage {
                id: Arc::from("emoji-copy"),
                channel: Arc::from("test-channel"),
                sender: Arc::from("tester"),
                display_name: Arc::from("Tester"),
                content: Arc::from(content),
                slots: slots.into(),
                ..ChatMessage::default()
            };
            let layout = build_message_layout(&msg, "test-channel", 900.0, false, None);
            assert_eq!(layout.source_text, format!("Tester: {content}"));
        }
    }

    #[test]
    fn a_reply_without_its_context_line_opens_with_one_mention() {
        let reply = ReplyInfo {
            parent_msg_id: Arc::from("parent"),
            parent_user_login: Arc::from("alice"),
            parent_display_name: Arc::from("アリス"),
            parent_user_id: None,
            parent_msg_body: Some(Arc::from("original")),
            thread_root_id: None,
        };
        let layout = |body: &str, reply: Option<&ReplyInfo>| {
            let msg = ChatMessage {
                id: Arc::from("reply-msg"),
                channel: Arc::from("test-channel"),
                sender: Arc::from("tester"),
                display_name: Arc::from("Tester"),
                content: Arc::from(body),
                slots: vec![MessageSlot::text(body)].into(),
                reply: reply.cloned(),
                ..ChatMessage::default()
            };
            build_message_layout(&msg, "test-channel", 900.0, false, None)
        };

        let plain = layout("hello", None);
        let quoted = layout("hello", Some(&reply));
        settings::set_show_reply_context(false);
        let hidden = layout("hello", Some(&reply));
        let only_mention = layout("@Alice", Some(&reply));
        let other_name = layout("@alicent hi", Some(&reply));
        settings::set_show_reply_context(true);

        assert!(quoted.has_reply_indicator && quoted.height > plain.height);
        assert_eq!(quoted.source_text, "Tester: hello");
        assert!(!hidden.has_reply_indicator && !hidden.has_element_segments);
        assert_eq!(hidden.height, plain.height);
        assert_eq!(hidden.source_text, "Tester: @アリス hello");
        assert!(hidden.hitbox_regions.iter().any(|region| matches!(
            &region.kind,
            HitboxKind::Mention { username } if username.as_ref() == "alice"
        )));
        assert_eq!(only_mention.source_text, "Tester: @Alice");
        assert_eq!(other_name.source_text, "Tester: @アリス @alicent hi");
    }

    #[test]
    fn the_height_limit_cuts_long_content_and_keeps_its_text() {
        let layout = |body: &str, width: f32, limit: Option<u32>| {
            let right_boundary = width - MESSAGE_PADDING_RIGHT;
            let mut builder =
                LayoutBuilder::new_with_y_offset(right_boundary, true, 0.0, None, false);
            builder.add_text_run("Tester: ", colors::text_primary(), true, false);
            builder.flush_text_segment();
            builder.mark_content_start();
            if let Some(limit) = limit {
                builder.limit_content_lines(limit);
            }
            for (index, part) in body.split('😀').enumerate() {
                if index > 0 {
                    builder.flush_text_segment();
                    advance_before_emote_like(&mut builder, false, 40.0);
                    builder.wrap_unless_fits(40.0);
                    let source = builder.append_source_text_at_current_x("😀");
                    let kind = ImageType::Emote {
                        name: "wide".into(),
                        tooltip_meta: None,
                    };
                    builder.add_image("wide", 40.0, 40.0, false, kind, Some(source));
                    builder.advance(40.0);
                    builder.last_token_type = LastTokenType::Emote;
                }
                push_wrapped_text_preserving_breaks(&mut builder, part, colors::text_primary());
            }
            let cut = builder.finish_line_limit();
            let mut layout = CanvasMessageLayout::new("limited".to_string(), "test-channel");
            assert_eq!(builder.right_boundary, right_boundary);
            builder.finalize(&mut layout);
            assert_eq!(layout.is_cut_short(), cut);
            layout
        };

        let words = "several words of text 😀 ".repeat(30);
        for (width, limit) in [(400.0, 2), (400.0, 5), (120.0, 2)] {
            let full = layout(&words, width, None);
            let cut = layout(&words, width, Some(limit));
            assert!(full.line_count > limit && !full.is_cut_short());
            assert!(cut.is_cut_short());
            assert_eq!(cut.line_count, limit);
            assert_eq!(cut.source_text, full.source_text);
            assert!(cut.height < full.height);
            let mark = cut.shaped_lines.last().expect("an ellipsis");
            assert_eq!((mark.text.as_ref(), mark.source_len_chars), ("…", 0));
            for segment in &cut.segments {
                let (LayoutSegment::Text { x, y, width: w, .. }
                | LayoutSegment::Image { x, y, width: w, .. }) = segment
                else {
                    panic!("unexpected segment {segment:?}");
                };
                assert!(x + w <= width - MESSAGE_PADDING_RIGHT + 0.5, "{segment:?}");
                assert!(*y < cut.height, "{segment:?}");
            }
        }

        // Content that ends on the last allowed line is not cut.
        let fits = layout("first\nsecond", 400.0, Some(2));
        assert_eq!(fits.line_count, 2);
        assert!(!fits.is_cut_short());
        assert_eq!(fits.source_text, "Tester: first\nsecond");
    }

    #[test]
    fn only_closed_chat_messages_are_height_limited() {
        let mut msg = ChatMessage::default();
        assert_eq!(content_line_limit(0, &msg, false), None);
        assert_eq!(content_line_limit(3, &msg, false), Some(3));
        assert_eq!(content_line_limit(3, &msg, true), None);
        msg.flags.height_expanded = true;
        assert_eq!(content_line_limit(3, &msg, false), None);
        msg.flags = Default::default();
        msg.flags.is_system = true;
        assert_eq!(content_line_limit(3, &msg, false), None);
    }

    /// A message under a long username with timestamps on, so wrapped lines
    /// start well left of where the first line's content does.
    fn long_name_layout(slots: Vec<MessageSlot>, width: f32) -> CanvasMessageLayout {
        let msg = ChatMessage {
            id: Arc::from("long-name-msg"),
            channel: Arc::from("test-channel"),
            sender: Arc::from("a_rather_long_username_25"),
            display_name: Arc::from("A_Rather_Long_Username_25"),
            slots: slots.into(),
            ..ChatMessage::default()
        };
        build_message_layout(&msg, "test-channel", width, true, None)
    }

    /// `(x, width, is_image)` of each text and image segment, split by line.
    /// Segments are stored in reading order, so a line starts where x falls.
    fn segments_by_line(layout: &CanvasMessageLayout) -> Vec<Vec<(f32, f32, bool)>> {
        let mut lines: Vec<Vec<(f32, f32, bool)>> = vec![Vec::new()];
        for segment in &layout.segments {
            let item = match segment {
                LayoutSegment::Text { x, width, .. } => (*x, *width, false),
                LayoutSegment::Image { x, width, .. } => (*x, *width, true),
                _ => continue,
            };
            if let Some(last) = lines.last().and_then(|line| line.last())
                && item.0 <= last.0
            {
                lines.push(Vec::new());
            }
            if let Some(line) = lines.last_mut() {
                line.push(item);
            }
        }
        lines
    }

    #[test]
    fn emote_gaps_are_the_same_on_wrapped_lines() {
        let layout = long_name_layout(vec![MessageSlot::text("😀".repeat(30))], 400.0);
        let lines = segments_by_line(&layout);
        assert!(lines.len() >= 3, "expected wrapped lines, got {lines:?}");

        let mut steps = Vec::new();
        for line in &lines {
            let images: Vec<_> = line.iter().filter(|item| item.2).collect();
            steps.extend(
                images
                    .windows(2)
                    .map(|pair| pair[1].0 - pair[0].0 - pair[0].1),
            );
        }
        assert!(steps[0] > 0.0);
        for step in &steps {
            assert!((step - steps[0]).abs() < 0.01, "uneven gaps: {steps:?}");
        }

        let indent = MESSAGE_PADDING_LEFT + timestamp_width() + TIMESTAMP_GAP;
        for line in &lines[1..] {
            assert!(
                (line[0].0 - indent).abs() < 0.01,
                "gap before a line's start"
            );
        }
    }

    #[test]
    fn text_and_emotes_keep_a_gap_on_wrapped_lines() {
        let layout = long_name_layout(vec![MessageSlot::text("text😀".repeat(16))], 400.0);
        let lines = segments_by_line(&layout);
        assert!(lines.len() >= 3, "expected wrapped lines, got {lines:?}");
        for line in &lines[1..] {
            for pair in line.windows(2) {
                assert!(
                    pair[1].0 > pair[0].0 + pair[0].1 + 0.5,
                    "items touch on a wrapped line: {line:?}"
                );
            }
        }
    }

    #[test]
    fn remove_emote_spacing_holds_on_wrapped_lines() {
        let mut builder = LayoutBuilder::new_with_y_offset(400.0, true, 0.0, None, false);
        builder.set_x(200.0);
        builder.mark_content_start();
        builder.wrap_line();
        assert!(builder.at_line_start());
        assert!(builder.current_x < builder.content_start_x);

        builder.advance_by(28.0);
        builder.last_token_type = LastTokenType::Emote;
        let after_emote = builder.current_x;
        advance_before_emote_like(&mut builder, true, 28.0);
        assert_eq!(builder.current_x, after_emote);
        advance_before_emote_like(&mut builder, false, 28.0);
        assert!(builder.current_x > after_emote);
    }

    #[test]
    fn zero_width_overlay_reserves_layered_box_before_following_text() {
        let mut builder = spacing_test_builder();
        builder.mark_content_start();
        let base_x = builder.current_x;
        let mut emote = LayeredEmote::new("base".into(), "base".into(), 24.0, 24.0, false, None);
        emote.add_overlay("overlay".into(), "overlay".into(), 48.0, 24.0, false, None);
        builder.pending_layered_emote = Some(PendingLayeredImage {
            emote,
            x: base_x,
            image_type: ImageType::Emote {
                name: "base".into(),
                tooltip_meta: None,
            },
        });
        builder.advance_by(24.0);
        builder.last_token_type = LastTokenType::Emote;

        builder.flush_layered_emote();
        advance_before_text_like(&mut builder);
        builder.add_text_run("after", colors::text_primary(), false, false);

        let mut layout = CanvasMessageLayout::new("layered-spacing".to_string(), "test-channel");
        builder.finalize(&mut layout);

        let (layered_x, layered_width, layers) = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::LayeredImage {
                    x, width, layers, ..
                } => Some((*x, *width, layers)),
                _ => None,
            })
            .expect("expected layered emote segment");

        let text_after_x = layout
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::Text { line_idx, x, .. }
                    if layout
                        .shaped_lines
                        .get(*line_idx)
                        .is_some_and(|line| line.text.as_ref() == "after") =>
                {
                    Some(*x)
                }
                _ => None,
            })
            .expect("expected text segment after layered emote");

        assert_eq!(layers.len(), 2);
        assert!((layered_x - base_x).abs() < 0.001);
        assert!((layered_width - 48.0).abs() < 0.001);
        assert!(
            text_after_x > layered_x + layered_width,
            "following text must reserve the whole zero-width overlay box"
        );
    }

    #[test]
    fn a_still_image_rule_holds_the_modifier_of_the_emote_too() {
        use crate::backend::emotes::{Emote, EmoteProvider};
        use echo_core::emote_display_rules::{
            CompiledEmoteDisplayRules, EmoteDisplayRule, EmoteRuleScope,
        };
        use echo_core::emote_preferences::EmoteRef;
        use echo_emote_core::emote_modifiers::{SPIN, animates};

        let emote = |id: &str| {
            Arc::new(Emote {
                id: Arc::from(id),
                name: Arc::from(id),
                url: Arc::from(format!("https://example.invalid/{id}.png")),
                provider: EmoteProvider::FFZ,
                channel: None,
                original_name: None,
                creator_name: None,
                twitch_owner_login: None,
                twitch_owner_id: None,
                twitch_emote_type: None,
                url_1x: None,
                url_2x: None,
                url_4x: None,
                zero_width: false,
                is_animated: false,
                width: Some(28),
                height: Some(28),
                modifier_flags: 0,
                modifier_placement: Default::default(),
                modifier_source: Default::default(),
            })
        };
        let layout_with_still = |id: &str, modifier_flags| {
            let unit = EmoteRenderUnit {
                base: emote("base"),
                overlays: std::iter::once(emote("overlay")).collect(),
                modifier_flags,
                modifiers: Default::default(),
            };
            let rules = CompiledEmoteDisplayRules::from_rules(&[EmoteDisplayRule {
                emote: EmoteRef::new(id, "FFZ", id),
                scope: EmoteRuleScope::Everywhere,
                show_as_text: false,
                still_image: true,
            }]);
            let mut builder = spacing_test_builder();
            add_emote_render_unit_with_rules(
                &mut builder,
                &unit,
                EmoteSlotSource {
                    slots: &[],
                    cursor: &mut 0,
                },
                &rules,
                "test-channel",
                colors::text_primary(),
                false,
                1.0,
            );
            let mut layout = CanvasMessageLayout::new("still".to_string(), "test-channel");
            builder.finalize(&mut layout);
            layout.rebuild_paint_commands();
            assert_eq!(layout.image_paint_commands.len(), 2);
            layout
        };
        let moving = |layout: &CanvasMessageLayout| {
            layout
                .image_paint_commands
                .iter()
                .filter(|command| animates(command.modifier_flags))
                .count()
        };

        let still = layout_with_still("base", SPIN);
        assert_eq!((still.animated_emote_count, moving(&still)), (0, 0));
        // The modifier is held still, not dropped: some of them have a tint.
        assert_ne!(still.image_paint_commands[0].modifier_flags & SPIN, 0);
        // An unmodified still emote stays on the unmodified paint path.
        let plain = layout_with_still("base", 0);
        assert_eq!(plain.image_paint_commands[0].modifier_flags, 0);
        // The rule of an overlay, or of another emote, leaves the stack moving.
        for id in ["overlay", "other"] {
            let layout = layout_with_still(id, SPIN);
            assert_eq!((layout.animated_emote_count, moving(&layout)), (2, 2));
        }
    }

    fn layout_for_wrapped_run(run: &str, right_boundary: f32) -> CanvasMessageLayout {
        let mut layout = CanvasMessageLayout::new("wrap-test".to_string(), "test-channel");
        let mut builder = LayoutBuilder::new_with_y_offset(right_boundary, false, 0.0, None, false);
        builder.mark_content_start();
        push_wrapped_non_whitespace_run(&mut builder, run, colors::text_primary());
        builder.finalize(&mut layout);
        layout
    }

    #[test]
    fn a_long_text_run_wraps_and_preserves_source_text() {
        let run =
            "https://example.com/very/long/path/with-many-segments-and-query?abcdef=1234567890";
        let layout = layout_for_wrapped_run(run, MESSAGE_PADDING_LEFT + 72.0);

        assert!(
            layout.line_count > 1,
            "expected the run to wrap onto multiple lines"
        );
        assert_eq!(layout.source_text, run);
        assert_eq!(layout.source_char_len(), run.chars().count());
    }

    #[test]
    fn a_stretch_wider_than_the_line_breaks_between_its_neighbours() {
        let run = format!("ab-{}-cd", "x".repeat(60));
        let layout = layout_for_wrapped_run(&run, MESSAGE_PADDING_LEFT + 90.0);

        assert_eq!(layout.source_text, run);
        assert!(layout.shaped_lines.len() > 2);
        for segment in &layout.segments {
            if let LayoutSegment::Text { x, width, .. } = segment {
                assert!(x + width <= MESSAGE_PADDING_LEFT + 90.0);
            }
        }
    }

    /// How far text sits below the top of a hitbox over it.
    fn text_inset() -> f32 {
        line_height() - crate::components::chat::canvas_renderer::layout::text_height()
    }

    /// Lay out `before`, a link to `url` and a trailing word, then check that
    /// the link is whole in the copied text and that each of its lines stays
    /// inside the split under a hitbox of its own. Returns the lines' count.
    fn check_link_lines(before: &str, url: &str, width: f32) -> usize {
        let right_boundary = width - MESSAGE_PADDING_RIGHT;
        let mut builder = LayoutBuilder::new_with_y_offset(right_boundary, true, 0.0, None, false);
        builder.set_x(150.0);
        builder.mark_content_start();
        push_text_segment(&mut builder, before, colors::text_primary());
        add_link(&mut builder, url, 7);
        push_text_segment(&mut builder, " after", colors::text_primary());
        let mut layout = CanvasMessageLayout::new("link".to_string(), "test-channel");
        builder.finalize(&mut layout);
        assert_eq!(layout.source_text, format!("{before}{url} after"));

        let hitboxes: Vec<_> = layout
            .hitbox_regions
            .iter()
            .filter_map(|region| match &region.kind {
                HitboxKind::Url {
                    url: link,
                    display_text,
                    embed_id,
                } => {
                    assert_eq!(link.as_ref(), url);
                    assert_eq!(display_text.as_ref(), url);
                    assert_eq!(*embed_id, 7);
                    Some(region.bounds)
                }
                _ => None,
            })
            .collect();
        let mut fragments = Vec::new();
        for segment in &layout.segments {
            let LayoutSegment::Text {
                line_idx,
                x,
                y,
                width: text_width,
                ..
            } = segment
            else {
                continue;
            };
            assert!(x + text_width <= right_boundary + 0.01);
            let line = &layout.shaped_lines[*line_idx];
            if line.gpui_runs.iter().any(|run| run.underline.is_some()) {
                fragments.push((line.text.clone(), *x, *y, *text_width));
            }
        }
        assert_eq!(hitboxes.len(), fragments.len());
        for (bounds, (_, x, y, text_width)) in hitboxes.iter().zip(&fragments) {
            assert!((bounds.origin.x.as_f32() - x).abs() < 0.01);
            assert!((bounds.size.width.as_f32() - text_width).abs() < 0.01);
            assert!((bounds.origin.y.as_f32() + text_inset() - y).abs() < 0.01);
        }
        let joined: String = fragments.iter().map(|(text, ..)| text.as_ref()).collect();
        assert_eq!(joined, url);
        fragments.len()
    }

    #[test]
    fn a_long_link_wraps_with_a_hitbox_on_every_line() {
        let playlist = "https://www.example.com/watch?v=abcdefghijk&list=PLabcdefghijklmnopqrstuvwxyz0123456789&index=12&pp=abcdef";
        assert!(check_link_lines("look ", playlist, 300.0) > 2);

        let token = format!("https://example.com/{}", "a1".repeat(100));
        assert!(check_link_lines("look ", &token, 300.0) > 2);
    }

    #[test]
    fn a_short_link_is_one_run_with_one_hitbox() {
        assert_eq!(check_link_lines("", "https://example.com/a", 900.0), 1);
    }

    #[test]
    fn a_wrapped_link_keeps_its_hitboxes_beside_tall_media() {
        let url = format!("https://example.com/{}", "path/".repeat(20));
        let mut layout = CanvasMessageLayout::new("tall-link".to_string(), "test-channel");
        let mut builder = LayoutBuilder::new_with_y_offset(300.0, true, 0.0, None, false);
        builder.set_x(200.0);
        builder.mark_content_start();
        let link = HitboxKind::Url {
            url: url.clone().into(),
            display_text: url.clone().into(),
            embed_id: 0,
        };
        push_wrapped_run(&mut builder, &url, colors::link(), true, Some(&link));
        let tall = builder.cached_line_height + 30.0;
        builder.add_image(
            "https://example.com/tall.png",
            10.0,
            tall,
            false,
            ImageType::Emote {
                name: "tall".into(),
                tooltip_meta: None,
            },
            None,
        );
        builder.finalize(&mut layout);

        let text_y: Vec<f32> = layout
            .segments
            .iter()
            .filter_map(|segment| match segment {
                LayoutSegment::Text { y, .. } => Some(*y),
                _ => None,
            })
            .collect();
        let hitbox_y: Vec<f32> = layout
            .hitbox_regions
            .iter()
            .filter(|region| matches!(region.kind, HitboxKind::Url { .. }))
            .map(|region| region.bounds.origin.y.as_f32() + text_inset())
            .collect();
        assert!(text_y.len() > 2);
        assert_eq!(text_y.len(), hitbox_y.len());
        for (text, hitbox) in text_y.iter().zip(&hitbox_y) {
            assert!((text - hitbox).abs() < 0.01, "{text_y:?} {hitbox_y:?}");
        }
    }

    #[test]
    fn cjk_text_wraps_without_whitespace() {
        let run = "漢字かな交じり文漢字かな交じり文漢字かな交じり文";
        let layout = layout_for_wrapped_run(run, MESSAGE_PADDING_LEFT + 52.0);

        assert!(
            layout.line_count > 1,
            "expected CJK text to wrap without ASCII whitespace"
        );
        assert_eq!(layout.source_text, run);
        assert_eq!(layout.source_char_len(), run.chars().count());
    }

    #[test]
    fn emoji_zwj_clusters_wrap_without_split_artifacts() {
        let run = "👨‍👩‍👧‍👦👨‍👩‍👧‍👦👨‍👩‍👧‍👦👨‍👩‍👧‍👦👨‍👩‍👧‍👦";
        let layout = layout_for_wrapped_run(run, MESSAGE_PADDING_LEFT + 64.0);

        assert!(
            layout.line_count > 1,
            "expected repeated emoji clusters to wrap"
        );
        assert_eq!(layout.source_text, run);

        for line in &layout.shaped_lines {
            let text = line.text.as_ref();
            assert!(
                !text.starts_with('\u{200D}') && !text.ends_with('\u{200D}'),
                "line split should not strand ZWJ at boundaries: {text:?}"
            );
        }
    }

    #[test]
    fn a_row_of_a_list_of_channels_opens_with_its_own() {
        let msg = ChatMessage {
            id: "one".into(),
            channel: "#luna".into(),
            sender: "alice".into(),
            display_name: "Alice".into(),
            content: "hi".into(),
            slots: vec![crate::backend::slots::MessageSlot::text("hi")].into(),
            flags: crate::backend::models::MessageFlags {
                highlight_type: Some(crate::backend::HighlightType::Mention),
                ..Default::default()
            },
            ..Default::default()
        };
        let layout = |channel_names: bool| {
            let _mode = crate::components::chat::canvas_renderer::layout_mode::enter(
                echo_chat_render::layout::LayoutMode {
                    channel_names,
                    ..Default::default()
                },
            );
            build_message_layout(&msg, "list", 400.0, false, None)
        };
        let source = |layout: &CanvasMessageLayout| {
            layout.hitbox_regions.iter().find_map(|region| {
                let HitboxKind::SourceChannel { channel } = &region.kind else {
                    return None;
                };
                Some((channel.to_string(), region.bounds.right()))
            })
        };

        let own_channel = layout(false);
        assert_eq!(own_channel.source_text, "Alice: hi");
        assert_eq!(source(&own_channel), None);
        assert!(own_channel.highlight_type.is_some());

        let listed = layout(true);
        assert_eq!(listed.source_text, "#luna Alice: hi");
        assert_eq!(listed.highlight_type, None);
        let (channel, name_end) = source(&listed).expect("the channel can be clicked");
        assert_eq!(channel, "luna");
        let author = listed
            .hitbox_regions
            .iter()
            .find(|region| matches!(region.kind, HitboxKind::Username { .. }))
            .expect("the author can be clicked");
        assert!(name_end <= author.bounds.left());
    }

    #[test]
    fn mod_button_hitbox_covers_its_chip_on_a_tall_line() {
        let mut builder = spacing_test_builder();
        let line_top = builder.current_y;
        let tall = builder.cached_line_height + 10.0;
        builder.add_mod_button("Ban", "/ban someone", true);
        builder.add_image(
            "https://example.com/tall.png",
            tall,
            tall,
            false,
            ImageType::Emote {
                name: "tall".into(),
                tooltip_meta: None,
            },
            None,
        );
        builder.commit_line();

        let (chip_y, chip_height) = builder
            .segments
            .iter()
            .find_map(|segment| match segment {
                LayoutSegment::InlineBox { y, height, .. } => Some((*y, *height)),
                _ => None,
            })
            .expect("chip segment");
        let hitbox = builder
            .hitboxes
            .iter()
            .find(|hitbox| matches!(hitbox.kind, HitboxKind::ModAction { .. }))
            .expect("mod action hitbox");
        let top: f32 = hitbox.bounds.origin.y.into();
        let height: f32 = hitbox.bounds.size.height.into();
        assert!((top + height - (line_top + tall)).abs() < 1e-3);
        assert!(top <= chip_y && top + height >= chip_y + chip_height);
    }
}
