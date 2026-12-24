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

        if !self.message_model.height_tree.update(index, new_height) {
            return false;
        }
        self.message_model.record_measured_height(new_height);

        if !was_at_bottom && index < anchor_start_idx {
            let delta = new_height - old_height;
            self.scroll_controller.offset = (self.scroll_controller.offset + delta).max(0.0);
            self.scroll_controller.state.scroll_desired =
                (self.scroll_controller.state.scroll_desired + delta).max(0.0);
            self.render_perf_frame_stats.height_anchor_adjustments += 1;
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use super::{HeightTree, row_at_viewport_top};
    use core::prelude::v1::test;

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
