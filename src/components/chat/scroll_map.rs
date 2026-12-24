//! Scroll map (mini-map) component for chat visualization
//!
//! Scroll map that shows:
//! - Message density visualization
//! - Color-coded markers for search results, mentions, subscriptions, first messages, raids
//! - Click-to-jump navigation with viewport indicator
//! - Hover expansion for better visibility

use crate::backend::ChatMessage;
use crate::backend::scroll_markers::ScrollMarkerPriority as MarkerPriority;
use crate::backend::scroll_markers::{
    ScrollMarkerDecision, ScrollMarkerInput, ScrollMarkerKind, classify_scroll_marker,
};
use crate::theme::colors;
use crate::theme::tokens::{Radii, RadiiPixels};
use gpui::prelude::FluentBuilder;
use gpui::*;
use rustc_hash::FxHashSet;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

/// Fixed gutter reserved beside the message canvas. Hover changes only the rail inside it.
pub(super) const SCROLL_MAP_GUTTER_WIDTH: f32 = 14.0;
/// Width of the visible scroll-map rail while inactive.
const SCROLL_MAP_RAIL_WIDTH: f32 = 8.0;
/// Marker height in pixels
const MARKER_HEIGHT: f32 = 2.0;
/// Minimum viewport indicator height
const MIN_VIEWPORT_HEIGHT: f32 = 10.0;
/// Horizontal inset so the rail reads more like a minimap gutter than a full solid bar.
const SCROLL_MAP_TRACK_INSET: f32 = 1.0;
/// Vertical breathing room around the marker track.
const SCROLL_MAP_TRACK_VERTICAL_INSET: f32 = 4.0;

type ScrollMapJumpCallback = Arc<dyn Fn(f32, bool, &mut App) + Send + Sync + 'static>;

#[derive(Clone)]
struct ScrollMapDrag {
    rail_id: SharedString,
    /// Distance from the thumb's top edge to the cursor, in track space.
    ///
    /// GPUI hands the drag payload to `on_drag_move` through the same `Arc` it
    /// was constructed with, so this is filled in from the constructor's cursor
    /// offset at drag-start rather than at mouse-down: the rail re-renders
    /// between press and drag threshold in a live chat pane, and a cell shared
    /// only within one frame's closures would always be read back at its
    /// default.
    grab_offset_y: Cell<f32>,
}

impl Render for ScrollMapDrag {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

/// Precomputed marker entry for the scroll map.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollMarker {
    pub position: f32,
    pub color: Hsla,
    pub priority: MarkerPriority,
}

/// Geometry shared by the chat viewport and its scroll-map rail.
///
/// Markers, thumb and jumps all use message-index space (row index over row
/// count), so a marker click lands on its message whatever the row heights.
#[derive(Clone, Copy, Debug)]
pub struct ScrollMapViewport {
    pub new_message_boundary_position: Option<f32>,
    /// Viewport top edge in index space.
    pub top_position: f32,
    /// Viewport bottom edge in index space.
    pub bottom_position: f32,
    pub visible_height: f32,
}

/// Resolve a scroll-map mark's color from the message's own highlight color,
/// forced opaque (the exact highlight color with alpha 255).
///
/// Returns `None` for messages with no highlight type (search/moderation/plain
/// content mentions), which fall back to the per-kind palette.
fn highlight_marker_color(highlight_type: Option<&crate::backend::HighlightType>) -> Option<Hsla> {
    use crate::components::chat::canvas_renderer::layout::HighlightColors;
    use crate::components::chat::canvas_renderer::layout::HighlightType as RenderHighlight;
    highlight_type
        .map(RenderHighlight::from)
        .and_then(|h| h.border_color())
}

fn marker_color(kind: ScrollMarkerKind) -> Hsla {
    match kind {
        ScrollMarkerKind::SearchResult
        | ScrollMarkerKind::HighlightedMessage
        | ScrollMarkerKind::ChannelPointRedeem
        | ScrollMarkerKind::BitsBadge => colors::accent(),
        ScrollMarkerKind::Moderation => colors::signal_red(),
        ScrollMarkerKind::Mention => colors::highlight_mention(),
        ScrollMarkerKind::Whisper => colors::highlight_whisper(),
        ScrollMarkerKind::Raid => colors::highlight_raid(),
        ScrollMarkerKind::Subscription => colors::highlight_subscription(),
        ScrollMarkerKind::Announcement => colors::highlight_announcement(),
        ScrollMarkerKind::WatchStreak => colors::highlight_watchstreak(),
        ScrollMarkerKind::FirstMessage | ScrollMarkerKind::ReturningChatter => {
            colors::highlight_first_message()
        }
    }
}

/// Whether `msg` gets a scroll-map marker, and which. It depends only on the
/// row itself, the user's login and the active search results, or on the latter
/// alone with `search_results_only`.
fn classify_row(
    msg: &ChatMessage,
    our_username: Option<&str>,
    search_result_ids: Option<&FxHashSet<String>>,
    search_results_only: bool,
) -> Option<ScrollMarkerDecision> {
    let is_search_result = search_result_ids.is_some_and(|ids| ids.contains(msg.id.as_ref()));
    if search_results_only {
        return classify_scroll_marker(ScrollMarkerInput {
            is_search_result,
            ..Default::default()
        });
    }
    classify_scroll_marker(ScrollMarkerInput {
        content: &msg.content,
        is_system: msg.flags.is_system,
        is_first_message: msg.flags.is_first_message,
        highlight_type: msg.flags.highlight_type.as_ref(),
        our_username,
        is_search_result,
    })
}

/// The markers for `messages` given each row's decision, at the row's index
/// over the row count, sorted by ascending priority (stable, so rows of one
/// priority stay in list order). Colors are resolved here, from the current
/// theme; with `search_results_only` a row's own highlight color is left out.
fn markers_from_decisions(
    messages: &[Arc<ChatMessage>],
    decisions: &[Option<ScrollMarkerDecision>],
    search_results_only: bool,
) -> Vec<ScrollMarker> {
    let total = messages.len();
    let mut markers: Vec<ScrollMarker> = Vec::with_capacity(32);
    for (idx, (msg, decision)) in messages.iter().zip(decisions).enumerate() {
        if let Some(decision) = decision {
            let highlight_type = msg.flags.highlight_type.as_ref();
            let color = highlight_marker_color(highlight_type.filter(|_| !search_results_only))
                .unwrap_or_else(|| marker_color(decision.kind));
            markers.push(ScrollMarker {
                position: idx as f32 / total as f32,
                color,
                priority: decision.priority,
            });
        }
    }
    markers.sort_by_key(|a| a.priority);
    markers
}

/// Where the rows of `old` sit in `new`: `Some(offset)` when `new[i]` lines
/// up with `old[i + offset]`, found from `new`'s first row inside `old` (rows
/// dropped from the front) or `old`'s first row inside `new` (rows added in
/// front). Rows are matched by pointer.
fn row_offset(old: &[Arc<ChatMessage>], new: &[Arc<ChatMessage>]) -> Option<isize> {
    let (old_first, new_first) = (old.first()?, new.first()?);
    if let Some(dropped) = old.iter().position(|row| Arc::ptr_eq(row, new_first)) {
        return isize::try_from(dropped).ok();
    }
    let added = new.iter().position(|row| Arc::ptr_eq(row, old_first))?;
    isize::try_from(added).ok().map(|added| -added)
}

/// Scroll-map markers for one split's rows, with each row's marker decision
/// kept aligned with the list as it changes: a list that keeps rows (an
/// append, a rotation at the cap, a front drop, a prepend) reuses the
/// decisions of rows it kept by pointer and classifies only the others, then
/// recomputes every position.
#[derive(Default)]
pub struct ScrollMarkerCache {
    rows: Arc<Vec<Arc<ChatMessage>>>,
    decisions: Vec<Option<ScrollMarkerDecision>>,
    markers: Rc<[ScrollMarker]>,
    search_results_only: bool,
}

impl ScrollMarkerCache {
    /// Markers for search results and nothing else, for a list whose every row
    /// is a highlight already.
    pub fn for_search_results_only() -> Self {
        Self {
            search_results_only: true,
            ..Default::default()
        }
    }

    /// The list the markers were computed for.
    pub fn rows(&self) -> &Arc<Vec<Arc<ChatMessage>>> {
        &self.rows
    }

    pub fn markers(&self) -> Rc<[ScrollMarker]> {
        Rc::clone(&self.markers)
    }

    /// Bring the markers up to date for `messages`. `reclassify_all` when the
    /// login or the search results changed, which every decision depends
    /// on. Returns how many rows were classified.
    pub fn update(
        &mut self,
        messages: &Arc<Vec<Arc<ChatMessage>>>,
        our_username: Option<&str>,
        search_result_ids: Option<&FxHashSet<String>>,
        reclassify_all: bool,
    ) -> usize {
        let offset = if reclassify_all {
            None
        } else {
            row_offset(&self.rows, messages)
        };
        let mut classified = 0usize;
        let decisions: Vec<Option<ScrollMarkerDecision>> = messages
            .iter()
            .enumerate()
            .map(|(index, msg)| {
                let kept = offset
                    .and_then(|offset| usize::try_from(index as isize + offset).ok())
                    .filter(|&old| self.rows.get(old).is_some_and(|row| Arc::ptr_eq(row, msg)));
                match kept {
                    Some(old) => self.decisions[old],
                    None => {
                        classified += 1;
                        classify_row(
                            msg,
                            our_username,
                            search_result_ids,
                            self.search_results_only,
                        )
                    }
                }
            })
            .collect();
        self.markers =
            markers_from_decisions(messages, &decisions, self.search_results_only).into();
        self.decisions = decisions;
        self.rows = Arc::clone(messages);
        classified
    }
}

fn marker_top_px(position: f32, track_height: f32) -> f32 {
    (position * track_height).min((track_height - MARKER_HEIGHT).max(0.0))
}

/// Keeps one marker per `MARKER_HEIGHT` track row: the one that would paint
/// last (markers arrive sorted by ascending priority), so the element count is
/// bounded by the track height instead of the marker count. Survivors keep
/// their original paint order.
fn bucket_markers_per_row(
    markers: &[ScrollMarker],
    track_height: f32,
) -> impl Iterator<Item = (f32, &ScrollMarker)> {
    let row_count = (track_height / MARKER_HEIGHT).ceil().max(1.0) as usize;
    let mut winners: Vec<Option<usize>> = vec![None; row_count];
    for (index, marker) in markers.iter().enumerate() {
        let top_px = marker_top_px(marker.position, track_height);
        let row = ((top_px.max(0.0) / MARKER_HEIGHT) as usize).min(row_count - 1);
        winners[row] = Some(index);
    }
    let mut survivors: Vec<usize> = winners.into_iter().flatten().collect();
    survivors.sort_unstable();
    survivors.into_iter().map(move |index| {
        let marker = &markers[index];
        (marker_top_px(marker.position, track_height), marker)
    })
}

/// Paint the markers, one per `MARKER_HEIGHT` track row, into `track`: the
/// same quads the per-marker divs painted (inset by `SCROLL_MAP_TRACK_INSET`
/// on both sides, `MARKER_HEIGHT` tall, `Radii::xs` corners), from one
/// element instead of one per marker.
fn paint_markers(
    markers: &[ScrollMarker],
    track_height: f32,
    track: Bounds<Pixels>,
    window: &mut Window,
) {
    let width = (track.size.width - px(SCROLL_MAP_TRACK_INSET * 2.0)).max(px(0.0));
    for (top_px, marker) in bucket_markers_per_row(markers, track_height) {
        let bounds = Bounds::new(
            point(
                track.origin.x + px(SCROLL_MAP_TRACK_INSET),
                track.origin.y + px(top_px),
            ),
            size(width, px(MARKER_HEIGHT)),
        );
        let mut transparent = marker.color;
        transparent.a = 0.0;
        window.paint_quad(quad(
            bounds,
            Corners::all(Radii::xs()).clamp_radii_for_quad_size(bounds.size),
            marker.color,
            Edges::default(),
            transparent,
            BorderStyle::default(),
        ));
    }
}

/// Render scroll map from precomputed markers.
///
/// `on_jump`: optional callback receiving the index-space viewport top (1.0 means
/// the bottom) plus whether the pointer is actively dragging. Track clicks stay
/// animated; drag updates are immediate.
pub fn render_scroll_map_from_markers(
    markers: Rc<[ScrollMarker]>,
    messages: &[Arc<ChatMessage>],
    viewport: ScrollMapViewport,
    drag_id: SharedString,
    on_jump: Option<ScrollMapJumpCallback>,
) -> impl IntoElement + use<> {
    let total = messages.len();
    if total == 0 {
        return div()
            .w(px(SCROLL_MAP_GUTTER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .into_any_element();
    }

    let top_position = viewport.top_position.clamp(0.0, 1.0);
    let visible_portion = (viewport.bottom_position - top_position).clamp(0.0, 1.0);
    let free_portion = 1.0 - visible_portion;

    let track_height = (viewport.visible_height - SCROLL_MAP_TRACK_VERTICAL_INSET * 2.0).max(1.0);
    let viewport_height = (visible_portion * track_height)
        .max(MIN_VIEWPORT_HEIGHT)
        .min(track_height);
    let viewport_travel = (track_height - viewport_height).max(0.0);
    let viewport_top = if free_portion > 0.0 {
        (top_position / free_portion).clamp(0.0, 1.0) * viewport_travel
    } else {
        0.0
    };
    let thumb_top_to_position = move |thumb_top: f32| {
        if viewport_travel <= 0.0 || thumb_top >= viewport_travel - 0.5 {
            1.0
        } else {
            thumb_top / viewport_travel * free_portion
        }
    };

    let inner = div()
        .id("scroll-map-inline")
        .w_full()
        .h_full()
        .bg(colors::bg_void().opacity(0.28))
        .relative()
        .child(
            canvas(
                |_, _, _| {},
                move |track, (), window, _| paint_markers(&markers, track_height, track, window),
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .when_some(viewport.new_message_boundary_position, |track, position| {
            let top_px = marker_top_px(position, track_height);
            track.child(
                div()
                    .absolute()
                    .left(px(SCROLL_MAP_TRACK_INSET))
                    .right(px(SCROLL_MAP_TRACK_INSET))
                    .h(px(MARKER_HEIGHT + 1.0))
                    .top(px(top_px))
                    .bg(colors::accent())
                    .rounded(Radii::xs()),
            )
        })
        .child(
            div()
                .absolute()
                .left(px(SCROLL_MAP_TRACK_INSET))
                .right(px(SCROLL_MAP_TRACK_INSET))
                .top(px(viewport_top))
                .h(px(viewport_height))
                .rounded(Radii::xs())
                .bg(colors::accent().opacity(0.13))
                .border_1()
                .border_color(colors::accent().opacity(0.46))
                .group_hover("scroll-map-inline", |style| {
                    style
                        .bg(colors::accent().opacity(0.2))
                        .border_color(colors::accent().opacity(0.72))
                }),
        );

    let track_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let prepaint_track_bounds = Rc::clone(&track_bounds);

    div()
        .group("scroll-map-inline")
        .w(px(SCROLL_MAP_GUTTER_WIDTH))
        .h_full()
        .py(px(SCROLL_MAP_TRACK_VERTICAL_INSET))
        .flex()
        .justify_end()
        .flex_shrink_0()
        .rounded(Radii::sm())
        .hover(|style| style.bg(colors::hover_surface()))
        .on_children_prepainted(move |bounds, _window, _cx| {
            prepaint_track_bounds.set(bounds.first().copied());
        })
        .id(drag_id.clone())
        .when_some(on_jump, move |el, cb| {
            let click_track_bounds = Rc::clone(&track_bounds);
            let click_cb = Arc::clone(&cb);
            let drag_cb = Arc::clone(&cb);
            let drag_id_for_check = drag_id.clone();
            el.cursor(CursorStyle::OpenHand)
                .on_drag(
                    ScrollMapDrag {
                        rail_id: drag_id,
                        grab_offset_y: Cell::new(viewport_height / 2.0),
                    },
                    move |drag, cursor_offset, _, cx| {
                        let cursor_y: f32 = cursor_offset.y.into();
                        let track_y = cursor_y - SCROLL_MAP_TRACK_VERTICAL_INSET;
                        let inside_thumb =
                            track_y >= viewport_top && track_y <= viewport_top + viewport_height;
                        drag.grab_offset_y.set(if inside_thumb {
                            (track_y - viewport_top).clamp(0.0, viewport_height)
                        } else {
                            viewport_height / 2.0
                        });
                        cx.stop_propagation();
                        cx.new(|_| drag.clone())
                    },
                )
                .on_drag_move(
                    move |event: &DragMoveEvent<ScrollMapDrag>, _window, cx: &mut App| {
                        let drag = event.drag(cx);
                        if drag.rail_id != drag_id_for_check {
                            return;
                        }
                        let relative_y: f32 =
                            (event.event.position.y - event.bounds.origin.y).into();
                        let thumb_top = (relative_y
                            - SCROLL_MAP_TRACK_VERTICAL_INSET
                            - drag.grab_offset_y.get())
                        .clamp(0.0, viewport_travel);
                        cx.stop_propagation();
                        drag_cb(thumb_top_to_position(thumb_top), true, cx);
                    },
                )
                .on_mouse_down(
                    MouseButton::Left,
                    move |event: &MouseDownEvent, _window, cx| {
                        cx.stop_propagation();
                        let Some(bounds) = click_track_bounds.get() else {
                            return;
                        };
                        let relative_y: f32 = (event.position.y - bounds.origin.y).into();
                        if relative_y >= viewport_top
                            && relative_y <= viewport_top + viewport_height
                        {
                            return;
                        }
                        let clicked_position = (relative_y / track_height).clamp(0.0, 1.0);
                        let position = clicked_position - visible_portion / 2.0;
                        let position = if position >= free_portion {
                            1.0
                        } else {
                            position.max(0.0)
                        };
                        click_cb(position, false, cx);
                    },
                )
        })
        .child(
            inner
                .w(px(SCROLL_MAP_RAIL_WIDTH))
                .group_hover("scroll-map-inline", |style| {
                    style.w(px(SCROLL_MAP_GUTTER_WIDTH))
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::HighlightType;
    use core::prelude::v1::test;

    /// The markers computed from scratch, as the scroll map did on every
    /// change of rows.
    fn reference(
        messages: &[Arc<ChatMessage>],
        our_username: Option<&str>,
        search_result_ids: Option<&FxHashSet<String>>,
    ) -> Vec<ScrollMarker> {
        let decisions: Vec<_> = messages
            .iter()
            .map(|msg| classify_row(msg, our_username, search_result_ids, false))
            .collect();
        markers_from_decisions(messages, &decisions, false)
    }

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, bound: u64) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (z ^ (z >> 31)) % bound.max(1)
        }
    }

    fn row(rng: &mut Rng, id: u64) -> Arc<ChatMessage> {
        let mut msg = ChatMessage {
            id: Arc::from(format!("r{id}")),
            content: Arc::from(match rng.below(6) {
                0 => "hey rev, look",
                1 => "Message from someone was deleted",
                _ => "plain words",
            }),
            ..Default::default()
        };
        match rng.below(8) {
            0 => msg.flags.is_first_message = true,
            1 => msg.flags.is_system = true,
            2 => msg.flags.highlight_type = Some(HighlightType::Subscription),
            3 => msg.flags.highlight_type = Some(HighlightType::Mention),
            _ => {}
        }
        Arc::new(msg)
    }

    #[test]
    fn kept_marker_decisions_match_a_full_recompute_for_every_change_of_rows() {
        let _live_colors = crate::theme::colors::live_color_test_lock();
        let mut classified_incrementally = 0usize;
        let mut rows_seen = 0usize;
        for seed in 0..30 {
            let mut rng = Rng(seed);
            let mut next_id = 0u64;
            let mut rows: Vec<Arc<ChatMessage>> = (0..60)
                .map(|_| {
                    next_id += 1;
                    row(&mut rng, next_id)
                })
                .collect();
            let mut cache = ScrollMarkerCache::default();
            let mut username = Some("rev");
            let mut search: Option<FxHashSet<String>> = None;
            for step in 0..300 {
                let mut reclassify_all = false;
                match rng.below(12) {
                    0..=3 => {
                        // Append, and at the cap of 80 rotate.
                        for _ in 0..1 + rng.below(4) {
                            next_id += 1;
                            rows.push(row(&mut rng, next_id));
                        }
                        let excess = rows.len().saturating_sub(80);
                        rows.drain(..excess);
                    }
                    4 => {
                        let dropped = (1 + rng.below(5) as usize).min(rows.len());
                        rows.drain(..dropped);
                    }
                    5 => {
                        for _ in 0..1 + rng.below(3) {
                            next_id += 1;
                            rows.insert(0, row(&mut rng, next_id));
                        }
                    }
                    6 if !rows.is_empty() => {
                        let index = rng.below(rows.len() as u64) as usize;
                        rows.remove(index);
                    }
                    7 if !rows.is_empty() => {
                        // Replaced in place: same id, new row.
                        let index = rng.below(rows.len() as u64) as usize;
                        let mut changed = (*rows[index]).clone();
                        changed.flags.highlight_type = Some(HighlightType::Mention);
                        rows[index] = Arc::new(changed);
                    }
                    8 => {
                        username = if username.is_some() {
                            None
                        } else {
                            Some("rev")
                        };
                        reclassify_all = true;
                    }
                    9 => {
                        search = rows
                            .first()
                            .map(|first| std::iter::once(first.id.to_string()).collect());
                        reclassify_all = true;
                    }
                    10 if step % 50 == 0 => rows.clear(),
                    _ => {}
                }
                let list = Arc::new(rows.clone());
                classified_incrementally +=
                    cache.update(&list, username, search.as_ref(), reclassify_all);
                rows_seen += list.len();
                assert_eq!(
                    &*cache.markers(),
                    reference(&list, username, search.as_ref()).as_slice(),
                    "seed {seed} step {step}"
                );
            }
        }
        assert!(
            classified_incrementally * 4 < rows_seen,
            "{classified_incrementally} of {rows_seen}"
        );
    }

    #[test]
    fn a_list_of_mentions_marks_only_search_results() {
        let _live_colors = crate::theme::colors::live_color_test_lock();
        let rows: Arc<Vec<Arc<ChatMessage>>> = Arc::new(
            (0..4)
                .map(|id| {
                    let mut msg = ChatMessage {
                        id: Arc::from(format!("r{id}")),
                        content: Arc::from("hey rev, look"),
                        ..Default::default()
                    };
                    msg.flags.highlight_type = Some(HighlightType::Mention);
                    msg.flags.is_first_message = true;
                    Arc::new(msg)
                })
                .collect(),
        );
        let mut cache = ScrollMarkerCache::for_search_results_only();
        cache.update(&rows, Some("rev"), None, true);
        assert!(cache.markers().is_empty());

        let search = std::iter::once("r1".to_string()).collect();
        cache.update(&rows, Some("rev"), Some(&search), true);
        assert_eq!(
            &*cache.markers(),
            [ScrollMarker {
                position: 0.25,
                color: marker_color(ScrollMarkerKind::SearchResult),
                priority: MarkerPriority::High,
            }]
        );
    }

    #[test]
    fn row_offset_lines_up_kept_rows_by_pointer() {
        let rows: Vec<Arc<ChatMessage>> = (0..5)
            .map(|id| {
                Arc::new(ChatMessage {
                    id: Arc::from(format!("r{id}")),
                    ..Default::default()
                })
            })
            .collect();
        let fresh = Arc::new(ChatMessage::default());
        assert_eq!(row_offset(&rows, &rows[2..]), Some(2), "front drop");
        let mut prepended = vec![Arc::clone(&fresh)];
        prepended.extend(rows.iter().cloned());
        assert_eq!(row_offset(&rows, &prepended), Some(-1), "prepend");
        assert_eq!(row_offset(&rows, &rows), Some(0), "same rows");
        assert_eq!(row_offset(&rows, &[fresh]), None, "nothing kept");
        assert_eq!(row_offset(&[], &rows), None);
        assert_eq!(row_offset(&rows, &[]), None);
    }
}
