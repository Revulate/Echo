//! Height updates that preserve viewport anchoring.

use super::*;
use echo_render_core::height_tree::HeightTree;

#[derive(Clone)]
pub(super) struct ViewportScrollAnchor {
    message_id: SharedString,
    row_fraction: f32,
}

/// The row at the top edge of a viewport scrolled to `offset`, and how much of
/// it is scrolled past. Rows laid out ahead above the edge do not count: they
/// cannot say where inside the edge's row it is.
fn row_at_viewport_top(tree: &HeightTree, offset: f32) -> (usize, f32) {
    let (index, _) = tree.visible_range(offset, 0.0, 0.0);
    let height = tree.height_at(index).unwrap_or(1.0).max(1.0);
    let fraction = (offset - tree.y_position(index)) / height;
    (index, fraction.clamp(0.0, 1.0))
}

/// How far to move a viewport scrolled to `offset` when the row at `row_y`
/// changes from `old_height` to `new_height`, so that the text at the top edge
/// stays there: by all of the change for a row above the edge, by the part
/// scrolled past for the row at the edge, and not at all below it.
fn shift_to_keep_viewport_top(offset: f32, row_y: f32, old_height: f32, new_height: f32) -> f32 {
    let scrolled_past = ((offset - row_y) / old_height.max(1.0)).clamp(0.0, 1.0);
    (new_height - old_height) * scrolled_past
}

/// The scroll offset and the scroll target after the row at `row_y` changes
/// height. Each keeps the text at its own top edge: while a view scrolls up,
/// its target lies above the rows measured on the way and does not move.
fn hold_viewport_and_target(
    offset: f32,
    target: f32,
    row_y: f32,
    old_height: f32,
    new_height: f32,
) -> (f32, f32) {
    let hold = |position: f32| {
        (position + shift_to_keep_viewport_top(position, row_y, old_height, new_height)).max(0.0)
    };
    (hold(offset), hold(target))
}

impl CanvasMessageList {
    /// Capture the first visible message and the relative position inside it.
    /// Pixel offsets and whole-buffer ratios both drift when a DPI/settings
    /// change rebuilds row heights; an identity anchor survives that rebuild.
    ///
    /// `None` for a view at the bottom, and for one with a scroll target still
    /// queued: that target is where the view belongs, not the offset it has
    /// before its first layout.
    pub(super) fn capture_viewport_scroll_anchor(&self) -> Option<ViewportScrollAnchor> {
        if self.message_model.height_tree.is_empty()
            || self.message_state.pending_scroll_to_bottom
            || self.message_state.pending_scroll_ratio.is_some()
            || self.is_at_bottom()
        {
            return None;
        }

        let (index, row_fraction) = row_at_viewport_top(
            &self.message_model.height_tree,
            self.scroll_controller.offset,
        );
        Some(ViewportScrollAnchor {
            message_id: self.message_model.message_order.get(index)?.clone(),
            row_fraction,
        })
    }

    /// Restore an identity-based viewport anchor after rebuilding the height
    /// tree. Cancel any old smooth-scroll target so it cannot immediately pull
    /// the newly restored viewport toward coordinates from the previous DPI.
    pub(super) fn restore_viewport_scroll_anchor(&mut self, anchor: ViewportScrollAnchor) -> bool {
        let Some(index) = self.get_message_index(anchor.message_id.as_ref()) else {
            return false;
        };
        let row_y = self.message_model.height_tree.y_position(index);
        let row_height = self
            .message_model
            .height_tree
            .height_at(index)
            .unwrap_or(1.0)
            .max(1.0);
        let max_scroll = (self.message_model.total_height - self.viewport_height).max(0.0);
        let target = (row_y + row_height * anchor.row_fraction).clamp(0.0, max_scroll);

        self.scroll_controller.offset = target;
        self.scroll_controller.state.prev_scroll_offset = target;
        self.scroll_controller.state.scroll_desired = target;
        self.scroll_controller.state.scroll_animating = false;
        self.scroll_controller.state.auto_scroll = false;
        self.viewport_state.cached_visible_render_range = None;
        self.interaction_state.hitbox_manager.invalidate_cache();
        true
    }

    pub(in crate::components::chat::canvas_renderer) fn update_height_preserving_viewport_anchor(
        &mut self,
        index: usize,
        new_height: f32,
        anchor_start_idx: usize,
        was_at_bottom: bool,
    ) -> bool {
        let Some(old_height) = self.message_model.height_tree.height_at(index) else {
            return false;
        };

        let row_y = self.message_model.height_tree.y_position(index);

        if !self.message_model.height_tree.update(index, new_height) {
            return false;
        }
        self.message_model.record_measured_height(new_height);

        if !was_at_bottom && index <= anchor_start_idx {
            let offset = self.scroll_controller.offset;
            let target = self.scroll_controller.state.scroll_desired;
            let held = hold_viewport_and_target(offset, target, row_y, old_height, new_height);
            if held != (offset, target) {
                self.scroll_controller.offset = held.0;
                self.scroll_controller.state.scroll_desired = held.1;
                self.render_perf_frame_stats.height_anchor_adjustments += 1;
            }
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HeightTree, hold_viewport_and_target, row_at_viewport_top, shift_to_keep_viewport_top,
    };
    use core::prelude::v1::test;

    #[test]
    fn measuring_a_row_keeps_the_text_at_the_viewport_top() {
        // Rebuilt with an estimate of 20 while three quarters scrolled past.
        assert_eq!(shift_to_keep_viewport_top(115.0, 100.0, 20.0, 60.0), 30.0);
        assert_eq!(shift_to_keep_viewport_top(145.0, 100.0, 60.0, 20.0), -30.0);
        // Above the edge and below it.
        assert_eq!(shift_to_keep_viewport_top(115.0, 80.0, 20.0, 60.0), 40.0);
        assert_eq!(shift_to_keep_viewport_top(115.0, 120.0, 20.0, 60.0), 0.0);
    }

    #[test]
    fn scrolling_to_the_top_past_unmeasured_rows_reaches_it() {
        let measured = |index: usize| [22.0, 42.0, 62.0][index * 7 % 3];
        let mut tree = HeightTree::new();
        for _ in 0..60 {
            tree.push(30.0);
        }
        let (mut offset, mut target) = (1700.0, 0.0);
        while offset - target > 0.5 {
            offset += (target - offset) * 0.1;
            let (index, _) = row_at_viewport_top(&tree, offset);
            let (row_y, old) = (tree.y_position(index), tree.height_at(index).unwrap());
            tree.update(index, measured(index));
            (offset, target) =
                hold_viewport_and_target(offset, target, row_y, old, measured(index));
        }
        assert_eq!(target, 0.0);
    }

    #[test]
    fn a_scroll_target_moves_only_with_the_rows_above_it() {
        // Rows of 20 px, the one at 100 growing to 60 with the edge halfway in.
        let held = |target| hold_viewport_and_target(110.0, target, 100.0, 20.0, 60.0);
        assert_eq!(held(40.0), (130.0, 40.0));
        assert_eq!(held(110.0), (130.0, 130.0));
        assert_eq!(held(300.0), (130.0, 340.0));
    }

    #[test]
    fn the_anchor_row_gives_the_same_offset_back() {
        let mut tree = HeightTree::new();
        for height in [20.0, 60.0, 20.0, 45.0, 20.0] {
            tree.push(height);
        }
        for (offset, row) in [(0.0, 0), (25.0, 1), (79.0, 1), (90.0, 2), (120.0, 3)] {
            let (index, fraction) = row_at_viewport_top(&tree, offset);
            assert_eq!(index, row, "{offset}");
            let restored = tree.y_position(index) + tree.height_at(index).unwrap() * fraction;
            assert!((restored - offset).abs() < 0.01, "{offset} -> {restored}");
        }
    }
}
