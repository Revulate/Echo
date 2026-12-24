//! Split Layout Manager
//!
//! Handles:
//! - Split tree rendering (recursive binary tree)
//! - Resize drag operations (divider drag)
//! - Pane drag-drop (Ctrl+drag to reorder)
//! - Drop zone visualization
//! - Container edge bands (Ctrl+Alt add-split and drag drop targets)
//! - Active split tracking
//! - Hit testing and bounds tracking

use crate::state::{
    AddSplitDirection, DragDropState, DropZone, SplitMoveTarget, SplitNode, SplitOrientation,
};
use crate::theme::tokens::FontSize;
use gpui::*;
use smallvec::SmallVec;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

pub use echo_core::workspace::DividerResize;

/// A compact key for identifying split paths.
/// Uses inline storage for up to 8 levels without heap allocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct PathKey {
    path: SmallVec<[usize; 8]>,
}

impl PathKey {
    /// Create a PathKey from a slice of usize indices
    pub fn from_path(path: &[usize]) -> Self {
        Self {
            path: path.iter().copied().collect(),
        }
    }

    pub fn as_slice(&self) -> &[usize] {
        &self.path
    }

    pub fn to_vec(&self) -> Vec<usize> {
        self.path.to_vec()
    }

    /// A hash of the path that is stable within the process, for GPUI element IDs.
    #[inline]
    pub fn stable_hash(&self) -> u64 {
        let mut hasher = ahash::AHasher::default();
        self.path.len().hash(&mut hasher);
        self.path.hash(&mut hasher);
        hasher.finish()
    }
}

impl std::fmt::Display for PathKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (i, idx) in self.path.iter().enumerate() {
            if i > 0 {
                write!(f, "-")?;
            }
            write!(f, "{idx}")?;
        }
        Ok(())
    }
}

/// Visual size of the split handle/divider (the thin line)
pub const HANDLE_VISUAL_SIZE: f32 = 1.0;

/// Extra padding on each side for easier hit detection
pub const HANDLE_HIT_PADDING: f32 = 12.0;

/// Total hit area size for the handle
pub const HANDLE_HIT_SIZE: f32 = HANDLE_VISUAL_SIZE + (HANDLE_HIT_PADDING * 2.0);

/// The keyboard and accessibility-facing state of one divider.
#[derive(Clone, Debug, PartialEq)]
pub struct DividerState {
    pub orientation: SplitOrientation,
    /// Position of the first child in the adjacent pair, from 0 through 100.
    pub value_percent: f32,
    pub min_percent: f32,
    pub max_percent: f32,
}

struct GridBandGeometry {
    orientation: SplitOrientation,
    parent_extent: f32,
    value: f32,
    minimum: f32,
    maximum: f32,
    band_minimums: [f32; 2],
    displayed_grid: SplitNode,
}

/// Drag state for split resizing
#[derive(Clone)]
pub struct SplitDragState {
    pub tab_id: String,
    /// Path to the parent split node being resized
    pub path: Vec<usize>,
    /// Index of the child whose right/bottom edge is being dragged
    pub child_idx: usize,
    /// Orientation of the split (determines drag direction)
    pub orientation: SplitOrientation,
    /// Pointer anchor, advanced only by movement the divider actually applied.
    pub start_pos: Point<Pixels>,
    /// Container size for ratio calculation
    pub container_size: f32,
}

/// State for dragging a split pane to reorder/move
#[derive(Clone)]
pub struct SplitPaneDrag {
    pub tab_id: String,
    /// Path to the split being dragged
    pub source_path: Vec<usize>,
    /// Channel name of the dragged split
    pub channel: String,
    /// Whether the drag was started by the Ctrl+drag shortcut.
    ///
    /// A move also starts by simply dragging the split header past a
    /// threshold, and such a drag must survive the modifier being released.
    pub ctrl_initiated: bool,
    /// Whether the pointer has left the dragged split since the drag began.
    /// Edge bands lie over the panes, the source's own header included, so
    /// until then a release must stay the no-op it is over the source.
    pub left_source: bool,
}

/// A header press that becomes a pane drag once the pointer moves far enough.
///
/// A press only becomes a drag after the pointer travels more than
/// [`PANE_DRAG_THRESHOLD_PX`].
#[derive(Clone)]
pub struct PendingPaneDrag {
    pub tab_id: String,
    pub source_path: Vec<usize>,
    pub channel: String,
    pub start_pos: Point<Pixels>,
}

/// Pointer travel required before a header press turns into a pane drag.
pub const PANE_DRAG_THRESHOLD_PX: f32 = 15.0;

/// Thickest an edge band grows.
const EDGE_BAND_MAX_PX: f32 = 24.0;

/// Share of a container's free cross size that one of its edge bands takes
/// below [`EDGE_BAND_MAX_PX`].
const EDGE_BAND_FRACTION: f32 = 0.1;

/// Thinnest edge band still offered. A container too small for one shows no
/// bands of its own and leaves the room to the containers inside it.
const EDGE_BAND_MIN_PX: f32 = 8.0;

/// Shortest edge band still offered, measured along its edge.
const EDGE_BAND_MIN_LENGTH_PX: f32 = 32.0;

/// Drop target when dragging a split
#[derive(Clone)]
pub struct SplitDropTarget {
    /// Path to the target split, or to the container for an edge drop.
    pub target_path: Vec<usize>,
    /// Drop zone within the target
    pub zone: DropZone,
    /// The drop spans the whole container at `target_path` along `zone` (an
    /// edge band drop) instead of landing beside one split.
    pub container_edge: bool,
}

/// A tab bar position a dragged split can be dropped on.
#[derive(Clone, Debug, PartialEq)]
pub struct TabBarDrop {
    pub target: SplitMoveTarget,
    /// Window-space rect of the tab or new-tab button.
    pub bounds: Bounds<Pixels>,
}

/// One "+" band along an edge of a split container (or of a tab holding a
/// single split). Clicking it in add-split mode inserts a new split spanning
/// that edge; dropping a dragged split on it moves the split there.
#[derive(Clone, Debug, PartialEq)]
pub struct EdgeBand {
    /// Container whose edge the band lies on; empty for the whole tab.
    pub container_path: Vec<usize>,
    pub direction: AddSplitDirection,
    /// Window-space rect that paints the band and takes its clicks and drops.
    pub bounds: Bounds<Pixels>,
    /// Window-space area the inserted split will occupy.
    pub preview: Bounds<Pixels>,
    /// Window-space rect of the container the band belongs to.
    pub container_bounds: Bounds<Pixels>,
    /// Children the container already stacks along `direction`, when the
    /// inserted split joins them with an equal share instead of taking half.
    pub stacked_children: Option<usize>,
}

impl EdgeBand {
    pub fn drop_zone(&self) -> DropZone {
        match self.direction {
            AddSplitDirection::Top => DropZone::Top,
            AddSplitDirection::Bottom => DropZone::Bottom,
            AddSplitDirection::Left => DropZone::Left,
            AddSplitDirection::Right => DropZone::Right,
        }
    }

    /// Area a split dragged from `source_path` takes when dropped here. A
    /// split dragged out of this container's own stack leaves it first, so
    /// the stack it rejoins is one shorter than the one a new split joins.
    pub fn drop_preview(&self, source_path: &[usize]) -> Bounds<Pixels> {
        let leaves_this_stack = source_path
            .split_last()
            .is_some_and(|(_, parent)| parent == self.container_path.as_slice());
        match self.stacked_children {
            Some(children) if leaves_this_stack && children > 0 => edge_share_rect(
                EdgeRect::from_bounds(self.container_bounds),
                self.direction,
                1.0 / children as f32,
            )
            .to_bounds(),
            _ => self.preview,
        }
    }

    /// Accessible name and tooltip. Below the tab level only a row (splits
    /// side by side) has top and bottom bands and only a column has left and
    /// right ones.
    pub fn label(&self) -> &'static str {
        match (self.container_path.is_empty(), self.direction) {
            (true, AddSplitDirection::Top) => "Add split across the top of the tab",
            (true, AddSplitDirection::Bottom) => "Add split across the bottom of the tab",
            (true, AddSplitDirection::Left) => "Add split along the left of the tab",
            (true, AddSplitDirection::Right) => "Add split along the right of the tab",
            (false, AddSplitDirection::Top) => "Add split above this row",
            (false, AddSplitDirection::Bottom) => "Add split below this row",
            (false, AddSplitDirection::Left) => "Add split left of this column",
            (false, AddSplitDirection::Right) => "Add split right of this column",
        }
    }

    /// Global-tooltip source id, unique per band.
    pub fn tooltip_source(container_path: &[usize], direction: AddSplitDirection) -> String {
        format!(
            "edge-band-{direction:?}-{}",
            PathKey::from_path(container_path)
        )
    }
}

/// Room edge bands take from each side of a leaf, so the leaf's own Ctrl+Alt
/// buttons stay clear of them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EdgeInsets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

/// Every edge band of one split tree, laid out by [`layout_edge_bands`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdgeBands {
    /// Window-space bounds of the whole split area.
    pub area: Option<Bounds<Pixels>>,
    /// Bands in tree order, outer containers first. No two overlap.
    pub bands: Vec<EdgeBand>,
    pub leaf_insets: HashMap<PathKey, EdgeInsets>,
}

impl EdgeBands {
    pub fn band_at(&self, pos: Point<Pixels>) -> Option<&EdgeBand> {
        self.bands.iter().find(|band| band.bounds.contains(&pos))
    }

    pub fn band(
        &self,
        container_path: &[usize],
        direction: AddSplitDirection,
    ) -> Option<&EdgeBand> {
        self.bands
            .iter()
            .find(|band| band.direction == direction && band.container_path == container_path)
    }

    pub fn leaf_insets(&self, leaf: &PathKey) -> EdgeInsets {
        self.leaf_insets.get(leaf).copied().unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct EdgeRect {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl EdgeRect {
    fn from_bounds(bounds: Bounds<Pixels>) -> Self {
        Self {
            left: bounds.origin.x.into(),
            top: bounds.origin.y.into(),
            right: bounds.right().into(),
            bottom: bounds.bottom().into(),
        }
    }

    fn width(self) -> f32 {
        (self.right - self.left).max(0.0)
    }

    fn height(self) -> f32 {
        (self.bottom - self.top).max(0.0)
    }

    fn union(self, other: Self) -> Self {
        Self {
            left: self.left.min(other.left),
            top: self.top.min(other.top),
            right: self.right.max(other.right),
            bottom: self.bottom.max(other.bottom),
        }
    }

    fn to_bounds(self) -> Bounds<Pixels> {
        Bounds::new(
            point(px(self.left), px(self.top)),
            size(px(self.width()), px(self.height())),
        )
    }
}

/// Lay out the edge bands of `root` from its painted leaf bounds.
///
/// Every container gets a band along both edges of its cross axis (a row
/// above and below, a column left and right), and the tab itself along all
/// four, so a single split can be flanked on every side. A container's
/// bands sit inside its own bounds, below any band of an ancestor that runs
/// along the same edge, so bands nest inward level by level and never
/// overlap. A band is `EDGE_BAND_FRACTION` of the container's free cross
/// size, at most [`EDGE_BAND_MAX_PX`]; a container left with less room than
/// [`EDGE_BAND_MIN_PX`] or `EDGE_BAND_MIN_LENGTH_PX` gets no band on that
/// edge. Nothing is laid out for a locked tab or while any leaf of the tree
/// has no painted bounds.
pub fn layout_edge_bands(
    root: &SplitNode,
    locked: bool,
    leaf_bounds: impl Fn(&[usize]) -> Option<Bounds<Pixels>>,
) -> EdgeBands {
    if locked {
        return EdgeBands::default();
    }
    let mut rects = HashMap::new();
    let Some(area) = collect_node_rects(root, &mut Vec::new(), &leaf_bounds, &mut rects) else {
        return EdgeBands::default();
    };
    let mut result = EdgeBands {
        area: Some(area.to_bounds()),
        ..EdgeBands::default()
    };
    place_edge_bands(
        root,
        &mut Vec::new(),
        &rects,
        EdgeInsets::default(),
        &mut result,
    );
    result
}

fn collect_node_rects(
    node: &SplitNode,
    path: &mut Vec<usize>,
    leaf_bounds: &impl Fn(&[usize]) -> Option<Bounds<Pixels>>,
    rects: &mut HashMap<PathKey, EdgeRect>,
) -> Option<EdgeRect> {
    let rect = match node {
        SplitNode::Leaf { .. } => EdgeRect::from_bounds(leaf_bounds(path.as_slice())?),
        SplitNode::Split { children, .. } => {
            let mut union: Option<EdgeRect> = None;
            for (idx, child) in children.iter().enumerate() {
                path.push(idx);
                let child_rect = collect_node_rects(child, path, leaf_bounds, rects);
                path.pop();
                let child_rect = child_rect?;
                union = Some(match union {
                    Some(union) => union.union(child_rect),
                    None => child_rect,
                });
            }
            union?
        }
    };
    rects.insert(PathKey::from_path(path), rect);
    Some(rect)
}

fn edge_band_thickness(free_extent: f32) -> Option<f32> {
    let thickness = (free_extent * EDGE_BAND_FRACTION).min(EDGE_BAND_MAX_PX);
    (thickness >= EDGE_BAND_MIN_PX).then_some(thickness)
}

/// Children `node` already stacks along `direction`, when a split inserted
/// on that edge joins them with an equal share. Mirrors
/// `SplitNode::insert_node_at_container_edge`, which otherwise gives the new
/// split half of the node.
fn edge_stacked_children(node: &SplitNode, direction: AddSplitDirection) -> Option<usize> {
    let stacked = match direction {
        AddSplitDirection::Left | AddSplitDirection::Right => SplitOrientation::Vertical,
        AddSplitDirection::Top | AddSplitDirection::Bottom => SplitOrientation::Horizontal,
    };
    match node {
        SplitNode::Split {
            orientation,
            children,
            ..
        } if *orientation == stacked => Some(children.len()),
        _ => None,
    }
}

/// Area a split inserted on `direction`'s edge of `node` takes.
fn edge_band_preview(node: &SplitNode, rect: EdgeRect, direction: AddSplitDirection) -> EdgeRect {
    let share =
        edge_stacked_children(node, direction).map_or(0.5, |children| 1.0 / (children + 1) as f32);
    edge_share_rect(rect, direction, share)
}

/// The `share` of `rect` that lies against its `direction` edge.
fn edge_share_rect(rect: EdgeRect, direction: AddSplitDirection, share: f32) -> EdgeRect {
    match direction {
        AddSplitDirection::Top => EdgeRect {
            bottom: rect.top + rect.height() * share,
            ..rect
        },
        AddSplitDirection::Bottom => EdgeRect {
            top: rect.bottom - rect.height() * share,
            ..rect
        },
        AddSplitDirection::Left => EdgeRect {
            right: rect.left + rect.width() * share,
            ..rect
        },
        AddSplitDirection::Right => EdgeRect {
            left: rect.right - rect.width() * share,
            ..rect
        },
    }
}

fn place_edge_bands(
    node: &SplitNode,
    path: &mut Vec<usize>,
    rects: &HashMap<PathKey, EdgeRect>,
    inherited: EdgeInsets,
    out: &mut EdgeBands,
) {
    let Some(&rect) = rects.get(&PathKey::from_path(path)) else {
        return;
    };
    let (rows, columns) = match node {
        _ if path.is_empty() => (true, true),
        SplitNode::Split {
            orientation: SplitOrientation::Vertical,
            ..
        } => (true, false),
        SplitNode::Split {
            orientation: SplitOrientation::Horizontal,
            ..
        } => (false, true),
        SplitNode::Leaf { .. } => (false, false),
    };

    let free = EdgeRect {
        left: rect.left + inherited.left,
        top: rect.top + inherited.top,
        right: rect.right - inherited.right,
        bottom: rect.bottom - inherited.bottom,
    };
    let across = if rows && free.width() >= EDGE_BAND_MIN_LENGTH_PX {
        edge_band_thickness(free.height())
    } else {
        None
    };
    let top = across.unwrap_or(0.0);
    let bottom = top;
    let along = if columns && free.height() - top - bottom >= EDGE_BAND_MIN_LENGTH_PX {
        edge_band_thickness(free.width())
    } else {
        None
    };
    let left = along.unwrap_or(0.0);
    let right = left;

    let mut push = |direction: AddSplitDirection, band: EdgeRect| {
        out.bands.push(EdgeBand {
            container_path: path.clone(),
            direction,
            bounds: band.to_bounds(),
            preview: edge_band_preview(node, rect, direction).to_bounds(),
            container_bounds: rect.to_bounds(),
            stacked_children: edge_stacked_children(node, direction),
        });
    };
    if across.is_some() {
        push(
            AddSplitDirection::Top,
            EdgeRect {
                bottom: free.top + top,
                ..free
            },
        );
        push(
            AddSplitDirection::Bottom,
            EdgeRect {
                top: free.bottom - bottom,
                ..free
            },
        );
    }
    if along.is_some() {
        let span = EdgeRect {
            top: free.top + top,
            bottom: free.bottom - bottom,
            ..free
        };
        push(
            AddSplitDirection::Left,
            EdgeRect {
                right: span.left + left,
                ..span
            },
        );
        push(
            AddSplitDirection::Right,
            EdgeRect {
                left: span.right - right,
                ..span
            },
        );
    }

    let inner = EdgeRect {
        left: free.left + left,
        top: free.top + top,
        right: free.right - right,
        bottom: free.bottom - bottom,
    };
    let insets_within = |outer: EdgeRect| EdgeInsets {
        top: (inner.top - outer.top).max(0.0),
        right: (outer.right - inner.right).max(0.0),
        bottom: (outer.bottom - inner.bottom).max(0.0),
        left: (inner.left - outer.left).max(0.0),
    };
    match node {
        SplitNode::Leaf { .. } => {
            out.leaf_insets
                .insert(PathKey::from_path(path), insets_within(rect));
        }
        SplitNode::Split { children, .. } => {
            for (idx, child) in children.iter().enumerate() {
                path.push(idx);
                if let Some(&child_rect) = rects.get(&PathKey::from_path(path)) {
                    place_edge_bands(child, path, rects, insets_within(child_rect), out);
                }
                path.pop();
            }
        }
    }
}

/// Manager entity for split layout state and behavior
pub struct SplitLayoutManager {
    pub active_split_path: Vec<usize>,

    pub resize_drag: Option<SplitDragState>,

    pub pane_drag: Option<SplitPaneDrag>,
    pub pending_pane_drag: Option<PendingPaneDrag>,
    /// Where in the tab bar the pane drag hovers, instead of a `drop_target`
    /// among the splits.
    tab_drop: Option<TabBarDrop>,
    pub drop_target: Option<SplitDropTarget>,

    pub drag_drop: DragDropState,

    pub drag_mode_active: bool,
    pub add_split_mode_active: bool,
    /// Keep the add overlay hidden after it performs an action until Ctrl or
    /// Alt is physically released.
    add_split_mode_suppressed_until_release: bool,

    pub unified_input_mode: bool,

    pub cursor_position: Point<Pixels>,
    /// Window-space bounds per split, tagged with the render pass that wrote
    /// them. Bounds are keyed by tree path, so a closed or moved split would
    /// otherwise leave an entry that still answers hit tests from a position it
    /// no longer occupies.
    pub split_hit_areas: HashMap<PathKey, (Bounds<Pixels>, u64)>,
    painted_leaves: HashMap<crate::state::SplitId, (PathKey, Bounds<Pixels>, u64)>,
    divider_focus_handles: HashMap<(crate::state::SplitId, crate::state::SplitId), FocusHandle>,
    /// Current split-tree render pass.
    pub hit_area_generation: u64,

    /// Split currently under the pointer.
    ///
    /// The add/move overlay shows only on the split the mouse is over, never
    /// on every split at once.
    pub hovered_split: Option<PathKey>,

    /// Add-split button currently hovered inside that overlay, which drives the
    /// half-pane drop preview.
    pub hovered_add_direction: Option<AddSplitDirection>,

    /// Edge bands of the active tab, laid out while add-split mode or a pane
    /// drag needs them and empty otherwise.
    edge_bands: EdgeBands,
    /// Edge band under the pointer in add-split mode, which drives its
    /// preview, as its container path and direction.
    hovered_edge_band: Option<(Vec<usize>, AddSplitDirection)>,

    pub split_bounds: HashMap<PathKey, (f32, f32)>,
    split_minimums: HashMap<PathKey, (f32, f32)>,

    pub last_window_width: f32,
    pub last_split_count: usize,
}

impl SplitLayoutManager {
    pub fn new() -> Self {
        Self {
            active_split_path: vec![],
            resize_drag: None,
            pane_drag: None,
            pending_pane_drag: None,
            tab_drop: None,
            drop_target: None,
            drag_drop: DragDropState::default(),
            drag_mode_active: false,
            add_split_mode_active: false,
            add_split_mode_suppressed_until_release: false,
            unified_input_mode: crate::backend::settings::get_unified_input_mode(),
            cursor_position: Point::default(),
            split_hit_areas: HashMap::new(),
            painted_leaves: HashMap::new(),
            divider_focus_handles: HashMap::new(),
            hit_area_generation: 0,
            hovered_split: None,
            hovered_add_direction: None,
            edge_bands: EdgeBands::default(),
            hovered_edge_band: None,
            split_bounds: HashMap::new(),
            split_minimums: HashMap::new(),
            last_window_width: 1280.0,
            last_split_count: 1,
        }
    }

    pub fn get_active_split_path(&self) -> &[usize] {
        &self.active_split_path
    }

    pub fn set_active_split(&mut self, path: Vec<usize>) {
        self.active_split_path = path;
    }

    /// Keep keyboard focus attached to the two panes a divider separates,
    /// rather than its transient tree path.
    pub fn divider_focus(
        &mut self,
        first: crate::state::SplitId,
        second: crate::state::SplitId,
        cx: &mut Context<Self>,
    ) -> FocusHandle {
        self.divider_focus_handles
            .entry((first, second))
            .or_insert_with(|| cx.focus_handle())
            .clone()
    }

    /// Rewrite every cached path after the 2x2 block at `block_path` rotated.
    ///
    /// Rotation maps the pane at `[i][j]` to `[j][i]` and touches nothing
    /// outside the block, so this is a permutation of the block's own paths:
    /// each key stays valid, it just describes the other pane now. Measured
    /// sizes and bounds are carried across with their pane because a rotation
    /// only runs when it leaves every pane exactly where it was painted.
    pub fn remap_after_grid_transpose(&mut self, block_path: &[usize]) {
        Self::remap_grid_path(block_path, &mut self.active_split_path);
        Self::remap_grid_keys(&mut self.split_bounds, block_path);
        Self::remap_grid_keys(&mut self.split_minimums, block_path);
        Self::remap_grid_keys(&mut self.split_hit_areas, block_path);
        for (path, _, _) in self.painted_leaves.values_mut() {
            *path = Self::remap_grid_key(block_path, path);
        }
        if let Some(hovered) = self.hovered_split.take() {
            self.hovered_split = Some(Self::remap_grid_key(block_path, &hovered));
        }
        if let Some(drag) = self.resize_drag.as_mut() {
            Self::remap_grid_path(block_path, &mut drag.path);
        }
    }

    /// Swap the two path components that address a pane inside the rotated
    /// block. Paths outside the block are left alone.
    fn remap_grid_path(block_path: &[usize], path: &mut [usize]) -> bool {
        let band = block_path.len();
        if path.len() < band + 2 || !path.starts_with(block_path) {
            return false;
        }
        path.swap(band, band + 1);
        true
    }

    fn remap_grid_key(block_path: &[usize], key: &PathKey) -> PathKey {
        let mut path = key.to_vec();
        Self::remap_grid_path(block_path, &mut path);
        PathKey::from_path(&path)
    }

    fn remap_grid_keys<V>(map: &mut HashMap<PathKey, V>, block_path: &[usize]) {
        let remapped: Vec<(PathKey, V)> = map
            .drain()
            .map(|(key, value)| (Self::remap_grid_key(block_path, &key), value))
            .collect();
        map.extend(remapped);
    }

    pub fn resize_drag(&self) -> Option<&SplitDragState> {
        self.resize_drag.as_ref()
    }

    pub fn pane_drag(&self) -> Option<&SplitPaneDrag> {
        self.pane_drag.as_ref()
    }

    pub fn drop_target(&self) -> Option<&SplitDropTarget> {
        self.drop_target.as_ref()
    }

    pub fn is_unified_input_mode(&self) -> bool {
        self.unified_input_mode
    }

    /// Update unified input mode from runtime settings.
    /// Returns true when the value actually changed.
    pub fn set_unified_input_mode(&mut self, enabled: bool) -> bool {
        if self.unified_input_mode != enabled {
            self.unified_input_mode = enabled;
            true
        } else {
            false
        }
    }

    /// Bounds for a split, provided the current or previous render pass wrote
    /// them. Anything older belongs to a layout that no longer exists.
    pub fn hit_area_for(&self, path_key: &PathKey) -> Option<Bounds<Pixels>> {
        self.split_hit_areas
            .get(path_key)
            .filter(|(_, generation)| self.is_live_generation(*generation))
            .map(|(bounds, _)| *bounds)
    }

    /// The bounds-registration pass runs while the map is being refilled, so the
    /// previous pass stays valid until the current one replaces it.
    fn is_live_generation(&self, generation: u64) -> bool {
        generation + 1 >= self.hit_area_generation
    }

    pub fn cursor_position(&self) -> Point<Pixels> {
        self.cursor_position
    }

    pub fn last_window_width(&self) -> f32 {
        self.last_window_width
    }

    /// Update modifier state and return true if it changed
    pub fn update_modifiers(&mut self, ctrl: bool, alt: bool) -> bool {
        let add_split_chord = ctrl && alt;
        if !add_split_chord {
            self.add_split_mode_suppressed_until_release = false;
        }
        let new_drag_mode = ctrl && !alt;
        let new_add_split_mode = add_split_chord && !self.add_split_mode_suppressed_until_release;

        let changed = self.drag_mode_active != new_drag_mode
            || self.add_split_mode_active != new_add_split_mode;

        self.drag_mode_active = new_drag_mode;
        self.add_split_mode_active = new_add_split_mode;

        if !new_add_split_mode {
            self.hovered_add_direction = None;
        }

        changed
    }

    /// Dismiss the Ctrl+Alt overlay after an action and prevent mouse movement
    /// from re-arming it before the initiating chord is released.
    pub fn dismiss_add_split_overlay_until_release(&mut self) -> bool {
        let changed = self.add_split_mode_active || self.hovered_add_direction.is_some();
        self.add_split_mode_suppressed_until_release = true;
        self.add_split_mode_active = false;
        self.hovered_add_direction = None;
        changed
    }

    pub fn is_drag_mode_active(&self) -> bool {
        self.drag_mode_active
    }

    pub fn is_add_split_mode_active(&self) -> bool {
        self.add_split_mode_active
    }

    pub fn start_resize_drag(&mut self, drag: SplitDragState) {
        self.resize_drag = Some(drag);
    }

    pub fn is_resizing(&self) -> bool {
        self.resize_drag.is_some()
    }

    pub fn start_pane_drag(
        &mut self,
        tab_id: String,
        source_path: Vec<usize>,
        channel: String,
        ctrl: bool,
    ) {
        self.pending_pane_drag = None;
        self.tab_drop = None;
        self.pane_drag = Some(SplitPaneDrag {
            tab_id,
            source_path: source_path.clone(),
            channel,
            ctrl_initiated: ctrl,
            left_source: false,
        });
        self.drag_drop.is_dragging = true;
        self.drag_drop.source_path = Some(source_path);
        self.drag_drop.hover_target = None;
    }

    /// Arm a header press so pointer travel can promote it into a pane drag.
    pub fn arm_pane_drag(
        &mut self,
        tab_id: String,
        source_path: Vec<usize>,
        channel: String,
        start_pos: Point<Pixels>,
    ) {
        self.pending_pane_drag = Some(PendingPaneDrag {
            tab_id,
            source_path,
            channel,
            start_pos,
        });
    }

    pub fn clear_pending_pane_drag(&mut self) {
        self.pending_pane_drag = None;
    }

    /// Promote an armed header press once the pointer passes the 15px travel
    /// threshold. Returns true when a drag actually started.
    pub fn promote_pending_pane_drag(&mut self, pos: Point<Pixels>) -> bool {
        let Some(pending) = self.pending_pane_drag.as_ref() else {
            return false;
        };

        let dx: f32 = (pos.x - pending.start_pos.x).into();
        let dy: f32 = (pos.y - pending.start_pos.y).into();
        if dx.hypot(dy) <= PANE_DRAG_THRESHOLD_PX {
            return false;
        }

        let pending = self
            .pending_pane_drag
            .take()
            .expect("pending drag checked above");
        self.start_pane_drag(pending.tab_id, pending.source_path, pending.channel, false);
        true
    }

    /// Whether a running pane drag should end when Ctrl is released.
    ///
    /// Only Ctrl+drag is modifier-scoped; a header drag keeps running until
    /// the button is released.
    pub fn pane_drag_needs_ctrl(&self) -> bool {
        self.pane_drag
            .as_ref()
            .is_some_and(|drag| drag.ctrl_initiated)
    }

    pub fn update_pane_drop_target(&mut self, pos: Point<Pixels>) {
        self.cursor_position = pos;

        let over_source = self.pane_drag.as_ref().is_some_and(|drag| {
            self.hit_area_for(&PathKey::from_path(&drag.source_path))
                .is_some_and(|bounds| bounds.contains(&pos))
        });
        if !over_source && let Some(drag) = self.pane_drag.as_mut() {
            drag.left_source = true;
        }

        let edge_target = self
            .edge_drop_band_at(pos)
            .map(|band| (band.container_path.clone(), band.drop_zone()));
        if let Some((target_path, zone)) = edge_target {
            self.drag_drop.hover_target = Some((target_path.clone(), zone));
            self.drop_target = Some(SplitDropTarget {
                target_path,
                zone,
                container_edge: true,
            });
            return;
        }

        for (path_key, (bounds, generation)) in &self.split_hit_areas {
            if self.is_live_generation(*generation) && bounds.contains(&pos) {
                let target_path = path_key.to_vec();

                if let Some(ref drag) = self.pane_drag
                    && drag.source_path == target_path
                {
                    continue;
                }

                let zone = Self::calculate_drop_zone(pos, bounds);

                self.drop_target = Some(SplitDropTarget {
                    target_path,
                    zone,
                    container_edge: false,
                });
                self.drag_drop.hover_target = self
                    .drop_target
                    .as_ref()
                    .map(|t| (t.target_path.clone(), t.zone));
                return;
            }
        }

        self.drop_target = None;
    }

    /// Lay out the active tab's edge bands from the live pane bounds, or drop
    /// them when neither add-split mode nor a pane drag needs them.
    pub fn refresh_edge_bands(&mut self, root: &SplitNode, locked: bool, needed: bool) {
        self.edge_bands = if needed {
            layout_edge_bands(root, locked, |path| {
                self.hit_area_for(&PathKey::from_path(path))
            })
        } else {
            EdgeBands::default()
        };
    }

    pub fn edge_bands(&self) -> &EdgeBands {
        &self.edge_bands
    }

    pub fn hovered_edge_band(&self) -> Option<&(Vec<usize>, AddSplitDirection)> {
        self.hovered_edge_band.as_ref()
    }

    /// Record which edge band is hovered. Returns true when it changed.
    pub fn set_hovered_edge_band(&mut self, band: Option<(Vec<usize>, AddSplitDirection)>) -> bool {
        if self.hovered_edge_band == band {
            return false;
        }
        self.hovered_edge_band = band;
        true
    }

    /// Forget the hovered edge band once its layer is gone; a removed element
    /// never reports that the pointer left it.
    pub fn take_hovered_edge_band(&mut self) -> Option<(Vec<usize>, AddSplitDirection)> {
        self.hovered_edge_band.take()
    }

    /// The edge band under `pos` that a live pane drag can drop on: none
    /// until the pointer has left the dragged split once, and none while the
    /// tab holds a single split.
    fn edge_drop_band_at(&self, pos: Point<Pixels>) -> Option<&EdgeBand> {
        let drag = self.pane_drag.as_ref()?;
        if drag.source_path.is_empty() || !drag.left_source {
            return None;
        }
        self.edge_bands.band_at(pos)
    }

    /// Where the current edge-band drop would land, in window coordinates.
    pub fn edge_drop_preview(&self) -> Option<Bounds<Pixels>> {
        let target = self.drop_target.as_ref().filter(|t| t.container_edge)?;
        let drag = self.pane_drag.as_ref()?;
        let direction = match target.zone {
            DropZone::Top => AddSplitDirection::Top,
            DropZone::Bottom => AddSplitDirection::Bottom,
            DropZone::Left => AddSplitDirection::Left,
            DropZone::Right => AddSplitDirection::Right,
            DropZone::Center => return None,
        };
        self.edge_bands
            .band(&target.target_path, direction)
            .map(|band| band.drop_preview(&drag.source_path))
    }

    pub fn end_pane_drag(&mut self) -> Option<(SplitPaneDrag, SplitDropTarget)> {
        let drag = self.pane_drag.take()?;
        self.drag_drop = DragDropState::default();
        let target = self.drop_target.take()?;
        Some((drag, target))
    }

    /// Aim the pane drag at the tab bar, or back at the splits.
    pub fn set_tab_drop(&mut self, drop: Option<TabBarDrop>) {
        if drop.is_some() {
            self.drop_target = None;
        }
        self.tab_drop = drop;
    }

    /// The painted bounds of the tab or new-tab button the drag hovers.
    pub fn tab_drop_bounds(&self) -> Option<Bounds<Pixels>> {
        self.tab_drop.as_ref().map(|drop| drop.bounds)
    }

    /// End the pane drag when it hovers the tab bar; `None` leaves it running.
    pub fn take_tab_drop(&mut self) -> Option<(SplitPaneDrag, SplitMoveTarget)> {
        let drop = self.tab_drop.take()?;
        let drag = self.pane_drag.take()?;
        self.drag_drop = DragDropState::default();
        Some((drag, drop.target))
    }

    pub fn cancel_pane_drag(&mut self) {
        self.pane_drag = None;
        self.tab_drop = None;
        self.pending_pane_drag = None;
        self.drop_target = None;
        self.drag_drop = DragDropState::default();
    }

    pub fn is_dragging_pane(&self) -> bool {
        self.pane_drag.is_some()
    }

    /// Returns true when the split's bounds differ from the ones it last
    /// registered.
    pub fn register_split_bounds(&mut self, path_key: PathKey, bounds: Bounds<Pixels>) -> bool {
        self.split_hit_areas
            .insert(path_key, (bounds, self.hit_area_generation))
            .is_none_or(|(previous, _)| previous != bounds)
    }

    /// Returns true when the leaf's bounds differ from the ones it last
    /// registered.
    pub fn register_leaf_bounds(
        &mut self,
        split_id: Option<crate::state::SplitId>,
        path: PathKey,
        bounds: Bounds<Pixels>,
    ) -> bool {
        if let Some(split_id) = split_id {
            self.painted_leaves
                .insert(split_id, (path.clone(), bounds, self.hit_area_generation));
        }
        self.register_split_bounds(path, bounds)
    }

    pub fn painted_leaf_bounds(&self, root: &SplitNode) -> Option<Vec<(Vec<usize>, [f32; 4])>> {
        fn collect(
            manager: &SplitLayoutManager,
            node: &SplitNode,
            path: &mut Vec<usize>,
            result: &mut Vec<(Vec<usize>, [f32; 4])>,
        ) -> Option<()> {
            match node {
                SplitNode::Leaf { split_id, .. } => {
                    let (painted_path, bounds, generation) =
                        manager.painted_leaves.get(&(*split_id)?)?;
                    if painted_path.path.as_slice() != path.as_slice()
                        || *generation != manager.hit_area_generation
                    {
                        return None;
                    }
                    result.push((
                        path.clone(),
                        [
                            bounds.origin.x.into(),
                            bounds.origin.y.into(),
                            bounds.right().into(),
                            bounds.bottom().into(),
                        ],
                    ));
                }
                SplitNode::Split { children, .. } => {
                    for (idx, child) in children.iter().enumerate() {
                        path.push(idx);
                        collect(manager, child, path, result)?;
                        path.pop();
                    }
                }
            }
            Some(())
        }
        let mut result = Vec::new();
        collect(self, root, &mut Vec::new(), &mut result)?;
        Some(result)
    }

    /// Open a new bounds-registration pass and expire anything that missed the
    /// previous one, so a closed or moved split stops answering hit tests.
    ///
    /// The map is deliberately not cleared: hover has to stay stable while the
    /// pass is refilling it, or the transient miss would drop overlay state.
    pub fn begin_hit_area_pass(&mut self) {
        self.hit_area_generation = self.hit_area_generation.wrapping_add(1);
        let generation = self.hit_area_generation;
        self.split_hit_areas
            .retain(|_, (_, written)| *written + 1 >= generation);
        self.painted_leaves
            .retain(|_, (_, _, written)| written.wrapping_add(1) >= generation);
        let painted_leaves = &self.painted_leaves;
        self.divider_focus_handles.retain(|(first, second), _| {
            painted_leaves.contains_key(first) && painted_leaves.contains_key(second)
        });
    }

    /// Resolve which split the pointer is over from the registered hit areas.
    /// Returns true when the hovered split changed, so callers can redraw.
    pub fn recompute_hovered_split(&mut self) -> bool {
        let pos = self.cursor_position;
        let hovered = self
            .split_hit_areas
            .iter()
            .find(|(_, (bounds, generation))| {
                self.is_live_generation(*generation) && bounds.contains(&pos)
            })
            .map(|(path_key, _)| path_key.clone());

        if self.hovered_split == hovered {
            return false;
        }
        self.hovered_split = hovered;
        self.hovered_add_direction = None;
        true
    }

    pub fn hovered_split(&self) -> Option<&PathKey> {
        self.hovered_split.as_ref()
    }

    pub fn hovered_add_direction(&self) -> Option<AddSplitDirection> {
        self.hovered_add_direction
    }

    /// Record which add-split button is hovered. Returns true when it changed.
    pub fn set_hovered_add_direction(&mut self, direction: Option<AddSplitDirection>) -> bool {
        if self.hovered_add_direction == direction {
            return false;
        }
        self.hovered_add_direction = direction;
        true
    }

    /// Drop a stale hit area (a closed or moved split must stop being hovered).
    pub fn forget_split_bounds(&mut self, path_key: &PathKey) {
        self.split_hit_areas.remove(path_key);
        self.painted_leaves
            .retain(|_, (path, _, _)| path != path_key);
        if self.hovered_split.as_ref() == Some(path_key) {
            self.hovered_split = None;
        }
    }

    pub fn register_split_size(&mut self, path_key: PathKey, width: f32, height: f32) {
        const EPS: f32 = 0.5;
        if let Some((prev_w, prev_h)) = self.split_bounds.get(&path_key).copied()
            && (prev_w - width).abs() < EPS
            && (prev_h - height).abs() < EPS
        {
            return;
        }
        self.split_bounds.insert(path_key, (width, height));
    }

    pub fn update_split_minimums(
        &mut self,
        root: &SplitNode,
        mut leaf_size: impl FnMut(Option<crate::state::SplitId>, &str, bool) -> (f32, f32),
    ) {
        fn collect(
            node: &SplitNode,
            path: &mut Vec<usize>,
            minimums: &mut HashMap<PathKey, (f32, f32)>,
            leaf_size: &mut impl FnMut(Option<crate::state::SplitId>, &str, bool) -> (f32, f32),
        ) -> (f32, f32) {
            let size = match node {
                SplitNode::Leaf {
                    split_id,
                    channel,
                    header_collapsed,
                    ..
                } => leaf_size(*split_id, channel, *header_collapsed),
                SplitNode::Split {
                    orientation,
                    children,
                    ..
                } => {
                    let mut size = (0.0_f32, 0.0_f32);
                    for (idx, child) in children.iter().enumerate() {
                        path.push(idx);
                        let child_size = collect(child, path, minimums, leaf_size);
                        path.pop();
                        match orientation {
                            SplitOrientation::Vertical => {
                                size.0 += child_size.0;
                                size.1 = size.1.max(child_size.1);
                            }
                            SplitOrientation::Horizontal => {
                                size.0 = size.0.max(child_size.0);
                                size.1 += child_size.1;
                            }
                        }
                    }
                    let dividers = children.len().saturating_sub(1) as f32 * HANDLE_VISUAL_SIZE;
                    match orientation {
                        SplitOrientation::Vertical => size.0 += dividers,
                        SplitOrientation::Horizontal => size.1 += dividers,
                    }
                    size
                }
            };
            minimums.insert(PathKey::from_path(path), size);
            size
        }

        self.split_minimums.clear();
        collect(
            root,
            &mut Vec::new(),
            &mut self.split_minimums,
            &mut leaf_size,
        );
    }

    pub fn child_minimum_extents(
        &self,
        path: &[usize],
        child_count: usize,
        orientation: &SplitOrientation,
    ) -> Vec<f32> {
        let mut child_path = PathKey::from_path(path);
        child_path.path.push(0);
        (0..child_count)
            .map(|idx| {
                *child_path.path.last_mut().unwrap() = idx;
                let size = self
                    .split_minimums
                    .get(&child_path)
                    .copied()
                    .unwrap_or_default();
                match orientation {
                    SplitOrientation::Vertical => size.0,
                    SplitOrientation::Horizontal => size.1,
                }
            })
            .collect()
    }

    fn divider_inputs(
        &self,
        root: &SplitNode,
        path: &[usize],
        child_idx: usize,
    ) -> Option<(SplitOrientation, f32, Vec<f32>)> {
        let SplitNode::Split {
            orientation,
            children,
            ..
        } = root.node_at_path(path)?
        else {
            return None;
        };
        if child_idx >= children.len().saturating_sub(1) {
            return None;
        }

        let (width, height) = self.split_bounds.get(&Self::path_key(path)).copied()?;
        let full_extent = match orientation {
            SplitOrientation::Vertical => width,
            SplitOrientation::Horizontal => height,
        };
        let extent = full_extent - children.len().saturating_sub(1) as f32 * HANDLE_VISUAL_SIZE;
        if !extent.is_finite() || extent <= 0.0 {
            return None;
        }

        let minimums = self.child_minimum_extents(path, children.len(), orientation);
        Some((orientation.clone(), extent, minimums))
    }

    /// Return the current accessible range for one divider, including the
    /// pixel floors already used by pointer resizing.
    pub fn divider_state(
        &self,
        root: &SplitNode,
        path: &[usize],
        child_idx: usize,
    ) -> Option<DividerState> {
        let (orientation, extent, minimums) = self.divider_inputs(root, path, child_idx)?;
        let bounds = root.divider_ratio_bounds_with_minimums(path, child_idx, extent, &minimums)?;
        Some(DividerState {
            orientation,
            value_percent: bounds.value * 100.0,
            min_percent: bounds.minimum * 100.0,
            max_percent: bounds.maximum * 100.0,
        })
    }

    /// Apply a keyboard divider operation using the currently painted extent.
    /// Returns false for stale paths, unavailable geometry, or a no-op clamp.
    pub fn resize_divider(
        &self,
        root: &mut SplitNode,
        path: &[usize],
        child_idx: usize,
        action: DividerResize,
    ) -> bool {
        let (_, extent, minimums) = match self.divider_inputs(root, path, child_idx) {
            Some(inputs) => inputs,
            None => return false,
        };
        root.resize_divider_with_minimums(path, child_idx, action, extent, &minimums)
    }

    fn grid_band_geometry(
        &self,
        root: &SplitNode,
        path: &[usize],
        band_idx: usize,
    ) -> Option<GridBandGeometry> {
        let (orientation, parent_extent, parent_minimums) = self.divider_inputs(root, path, 0)?;
        let node = root.node_at_path(path)?;
        if band_idx >= 2 || node.grid_band_split_ratio().is_none() {
            return None;
        }
        let SplitNode::Split { children, .. } = node else {
            return None;
        };
        if children.len() != 2 {
            return None;
        }

        let (width, height) = self.split_bounds.get(&Self::path_key(path)).copied()?;
        let displayed_parent = node.ratios_with_minimums(parent_extent, &parent_minimums);
        if displayed_parent.len() != 2 {
            return None;
        }

        let mut displayed_children = Vec::with_capacity(2);
        for (side, child) in children.iter().enumerate() {
            let SplitNode::Split {
                orientation: child_orientation,
                children: grandchildren,
                ..
            } = child
            else {
                return None;
            };
            if grandchildren.len() != 2 {
                return None;
            }

            let child_extent = match child_orientation {
                SplitOrientation::Vertical => width,
                SplitOrientation::Horizontal => height,
            } - HANDLE_VISUAL_SIZE;
            if !child_extent.is_finite() || child_extent <= 0.0 {
                return None;
            }
            let mut child_path = path.to_vec();
            child_path.push(side);
            let minimums = self.child_minimum_extents(&child_path, 2, child_orientation);
            let displayed = child.ratios_with_minimums(child_extent, &minimums);
            if displayed.len() != 2 {
                return None;
            }
            displayed_children.push(displayed);
        }
        if (displayed_children[0][0] - displayed_children[1][0]).abs() >= 0.004 {
            return None;
        }

        let mut first_leaf_path = path.to_vec();
        first_leaf_path.extend([0, band_idx]);
        let mut second_leaf_path = path.to_vec();
        second_leaf_path.extend([1, band_idx]);
        let band_minimums = [
            self.minimum_extent(&first_leaf_path, &orientation),
            self.minimum_extent(&second_leaf_path, &orientation),
        ];
        if band_minimums
            .iter()
            .any(|minimum| !minimum.is_finite() || *minimum < 0.0)
        {
            return None;
        }

        let value = displayed_parent[0].clamp(0.0, 1.0);
        let parent_minimum_total: f32 = parent_minimums.iter().sum();
        let band_minimum_total = band_minimums.iter().sum::<f32>();
        if !parent_minimum_total.is_finite() || !band_minimum_total.is_finite() {
            return None;
        }
        let (minimum, maximum) =
            if parent_minimum_total >= parent_extent || band_minimum_total >= parent_extent {
                (value, value)
            } else {
                (
                    (band_minimums[0] / parent_extent).clamp(0.0, 1.0),
                    (1.0 - band_minimums[1] / parent_extent).clamp(0.0, 1.0),
                )
            };
        if maximum < minimum {
            return None;
        }

        let mut displayed_grid = node.clone();
        let SplitNode::Split {
            ratios, children, ..
        } = &mut displayed_grid
        else {
            return None;
        };
        *ratios = displayed_parent;
        for (child, displayed_ratios) in children.iter_mut().zip(displayed_children) {
            let SplitNode::Split { ratios, .. } = child else {
                return None;
            };
            *ratios = displayed_ratios;
        }

        Some(GridBandGeometry {
            orientation,
            parent_extent,
            value: value.clamp(minimum, maximum),
            minimum,
            maximum,
            band_minimums,
            displayed_grid,
        })
    }

    fn minimum_extent(&self, path: &[usize], orientation: &SplitOrientation) -> f32 {
        let (width, height) = self
            .split_minimums
            .get(&Self::path_key(path))
            .copied()
            .unwrap_or_default();
        match orientation {
            SplitOrientation::Vertical => width,
            SplitOrientation::Horizontal => height,
        }
    }

    /// State for one row or column band of a 2x2 grid's shared divider.
    pub fn divider_band_state(
        &self,
        root: &SplitNode,
        path: &[usize],
        band_idx: usize,
    ) -> Option<DividerState> {
        let geometry = self.grid_band_geometry(root, path, band_idx)?;
        Some(DividerState {
            orientation: geometry.orientation,
            value_percent: geometry.value * 100.0,
            min_percent: geometry.minimum * 100.0,
            max_percent: geometry.maximum * 100.0,
        })
    }

    /// Painted cross-axis extents for the two independently resizable bands
    /// of an aligned 2x2 grid divider.
    pub fn divider_band_extents(
        &self,
        root: &SplitNode,
        path: &[usize],
    ) -> Option<(SplitOrientation, [f32; 2])> {
        let geometry = self.grid_band_geometry(root, path, 0)?;
        let ratio = geometry.displayed_grid.grid_band_split_ratio()?;
        let (width, height) = self.split_bounds.get(&Self::path_key(path)).copied()?;
        let extent = match &geometry.orientation {
            SplitOrientation::Vertical => height,
            SplitOrientation::Horizontal => width,
        };
        if !extent.is_finite() || extent <= 0.0 {
            return None;
        }
        let first = (extent * ratio).clamp(0.0, extent);
        Some((geometry.orientation, [first, extent - first]))
    }

    /// Resize one band of a 2x2 grid by rotating it into an ordinary split.
    ///
    /// The probe prevents a no-op action from changing the grid's orientation.
    pub fn resize_grid_band(
        &mut self,
        tab: &mut crate::state::TabState,
        path: &[usize],
        band_idx: usize,
        action: DividerResize,
    ) -> bool {
        if tab.is_locked {
            return false;
        }
        let Some(geometry) = self.grid_band_geometry(&tab.layout, path, band_idx) else {
            return false;
        };
        if geometry.maximum <= geometry.minimum {
            return false;
        }
        let mut divider_path = path.to_vec();
        divider_path.push(band_idx);

        let mut probe = (*tab.layout).clone();
        if !probe.set_node_at_path(path, geometry.displayed_grid.clone())
            || !probe.transpose_2x2_at_path(path)
            || !probe.resize_divider_with_minimums(
                &divider_path,
                0,
                action,
                geometry.parent_extent,
                &geometry.band_minimums,
            )
        {
            return false;
        }

        if !std::sync::Arc::make_mut(&mut tab.layout)
            .set_node_at_path(path, geometry.displayed_grid)
        {
            return false;
        }
        if !tab.transpose_grid_block(path) {
            return false;
        }
        self.remap_after_grid_transpose(path);
        std::sync::Arc::make_mut(&mut tab.layout).resize_divider_with_minimums(
            &divider_path,
            0,
            action,
            geometry.parent_extent,
            &geometry.band_minimums,
        )
    }

    /// Width most recently laid out for the split at `path`, falling back to an
    /// even share of the window when the pane has not registered a size yet.
    ///
    /// Callers that already know the width they are laying a pane out at should
    /// use that directly; this exists for the composer paths that render outside
    /// a split leaf and therefore have no width in hand.
    pub fn pane_width_for_path(&self, path: &[usize]) -> f32 {
        self.split_bounds
            .get(&Self::path_key(path))
            .map(|(width, _)| *width)
            .unwrap_or_else(|| self.last_window_width / self.last_split_count.max(1) as f32)
    }

    pub fn update_cursor_position(&mut self, pos: Point<Pixels>) {
        self.cursor_position = pos;
    }

    /// Record the current window width and split count.
    ///
    /// Resize and split-count changes deliberately do NOT invalidate layout
    /// caches: `LayoutCacheKey` includes the quantized container width, so
    /// entries built for other widths are simply never hit again and age out
    /// via the global cache's eviction. Clearing here would cold-start every
    /// split's layouts on each 10px resize tick.
    pub fn track_window_layout(&mut self, window_width: f32, split_count: usize) {
        self.last_window_width = window_width;
        self.last_split_count = split_count;
    }

    /// Create a PathKey from a path slice (zero-allocation)
    pub fn path_key(path: &[usize]) -> PathKey {
        PathKey::from_path(path)
    }

    pub fn calculate_drop_zone(pos: Point<Pixels>, bounds: &Bounds<Pixels>) -> DropZone {
        let relative_x: f32 = (pos.x - bounds.origin.x).into();
        let relative_y: f32 = (pos.y - bounds.origin.y).into();
        let width: f32 = bounds.size.width.into();
        let height: f32 = bounds.size.height.into();

        if width == 0.0 || height == 0.0 {
            return DropZone::Center;
        }

        let left_pct = relative_x / width;
        let right_pct = 1.0 - left_pct;
        let top_pct = relative_y / height;
        let bottom_pct = 1.0 - top_pct;

        let edge_threshold = 0.25;

        if left_pct < edge_threshold && left_pct <= top_pct && left_pct <= bottom_pct {
            DropZone::Left
        } else if right_pct < edge_threshold && right_pct <= top_pct && right_pct <= bottom_pct {
            DropZone::Right
        } else if top_pct < edge_threshold {
            DropZone::Top
        } else if bottom_pct < edge_threshold {
            DropZone::Bottom
        } else {
            DropZone::Center
        }
    }

    /// Render drop zone overlay when dragging over a split
    ///
    /// Creates a visual overlay showing where content will be placed.
    /// Includes directional arrows and clear zone indicators.
    pub fn render_drop_zone_overlay(
        zone: Option<DropZone>,
        width: f32,
        height: f32,
    ) -> impl IntoElement {
        use crate::theme::colors;

        let zone = zone.unwrap_or(DropZone::Center);
        let accent = colors::accent();

        let (left, top, w, h) = match zone {
            DropZone::Top => (0.0, 0.0, width, height * 0.25),
            DropZone::Bottom => (0.0, height * 0.75, width, height * 0.25),
            DropZone::Left => (0.0, 0.0, width * 0.25, height),
            DropZone::Right => (width * 0.75, 0.0, width * 0.25, height),
            DropZone::Center => (0.0, 0.0, width, height),
        };

        let bg_opacity = if zone == DropZone::Center { 0.12 } else { 0.20 };
        let border_width = if zone == DropZone::Center { 1.0 } else { 2.0 };

        let (arrow, label) = match zone {
            DropZone::Top => ("↑", "Split Above"),
            DropZone::Bottom => ("↓", "Split Below"),
            DropZone::Left => ("←", "Split Left"),
            DropZone::Right => ("→", "Split Right"),
            DropZone::Center => ("⇄", "Swap"),
        };

        div()
            .id("drop-zone-overlay")
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(w))
            .h(px(h))
            .bg(accent.opacity(bg_opacity))
            .border(px(border_width))
            .border_color(accent.opacity(0.8))
            .rounded_md()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_1()
            .child(
                div()
                    .text_size(px(FontSize::XXL))
                    .font_weight(FontWeight::BOLD)
                    .text_color(accent)
                    .child(arrow),
            )
            .child(
                div()
                    .text_size(px(FontSize::SM))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(colors::text_on_accent_contrast())
                    .bg(accent.opacity(0.85))
                    .px_2()
                    .py(px(2.0))
                    .rounded_sm()
                    .shadow_sm()
                    .child(label),
            )
    }

    /// Scrim painted behind the Ctrl+Alt split overlay.
    ///
    /// Fills the split with `rgba(0,0,0,150)` on dark themes and
    /// `rgba(255,255,255,200)` on light ones.
    pub fn split_overlay_scrim() -> Hsla {
        use crate::theme::colors;

        if colors::is_light_surface() {
            gpui::white().opacity(200.0 / 255.0)
        } else {
            gpui::black().opacity(150.0 / 255.0)
        }
    }

    /// Half of the split that a directional add-split button would occupy.
    ///
    /// This is the preview rect painted while that button is hovered.
    pub fn add_split_preview_rect(
        direction: AddSplitDirection,
        width: f32,
        height: f32,
    ) -> (f32, f32, f32, f32) {
        match direction {
            AddSplitDirection::Left => (0.0, 0.0, width / 2.0, height),
            AddSplitDirection::Right => (width / 2.0, 0.0, width / 2.0, height),
            AddSplitDirection::Top => (0.0, 0.0, width, height / 2.0),
            AddSplitDirection::Bottom => (0.0, height / 2.0, width, height / 2.0),
        }
    }

    /// Render drag ghost at cursor position
    pub fn render_drag_ghost(cursor: Point<Pixels>, channel: &str) -> impl IntoElement + use<> {
        use crate::theme::colors;

        div()
            .id("drag-ghost")
            .absolute()
            .left(cursor.x - px(60.0))
            .top(cursor.y - px(15.0))
            .w(px(120.0))
            .h(px(30.0))
            .bg(colors::bg_elevated().opacity(0.9))
            .border_2()
            .border_color(colors::accent())
            .rounded_md()
            .shadow_lg()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .text_size(px(FontSize::MD))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors::text_primary())
                    .child(crate::components::chat::chat_ui::header_channel_label(
                        channel, false,
                    )),
            )
    }
}

impl Default for SplitLayoutManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn leaf(name: &str) -> SplitNode {
        SplitNode::leaf(name.to_string())
    }

    fn stack(orientation: SplitOrientation, children: Vec<SplitNode>) -> SplitNode {
        let count = children.len();
        SplitNode::split(orientation, children, vec![1.0 / count as f32; count])
    }

    fn row(children: Vec<SplitNode>) -> SplitNode {
        stack(SplitOrientation::Vertical, children)
    }

    fn column(children: Vec<SplitNode>) -> SplitNode {
        stack(SplitOrientation::Horizontal, children)
    }

    fn rect(left: f32, top: f32, right: f32, bottom: f32) -> EdgeRect {
        EdgeRect {
            left,
            top,
            right,
            bottom,
        }
    }

    /// Leaf bounds for `root` laid out over `width` x `height` by its ratios.
    fn painted(root: &SplitNode, width: f32, height: f32) -> HashMap<Vec<usize>, Bounds<Pixels>> {
        fn walk(
            node: &SplitNode,
            area: EdgeRect,
            path: &mut Vec<usize>,
            out: &mut HashMap<Vec<usize>, Bounds<Pixels>>,
        ) {
            match node {
                SplitNode::Leaf { .. } => {
                    out.insert(path.clone(), area.to_bounds());
                }
                SplitNode::Split {
                    orientation,
                    children,
                    ratios,
                    ..
                } => {
                    let mut start = match orientation {
                        SplitOrientation::Vertical => area.left,
                        SplitOrientation::Horizontal => area.top,
                    };
                    for (idx, child) in children.iter().enumerate() {
                        let child_area = match orientation {
                            SplitOrientation::Vertical => {
                                let end = start + area.width() * ratios[idx];
                                EdgeRect {
                                    left: start,
                                    right: end,
                                    ..area
                                }
                            }
                            SplitOrientation::Horizontal => {
                                let end = start + area.height() * ratios[idx];
                                EdgeRect {
                                    top: start,
                                    bottom: end,
                                    ..area
                                }
                            }
                        };
                        start = match orientation {
                            SplitOrientation::Vertical => child_area.right,
                            SplitOrientation::Horizontal => child_area.bottom,
                        };
                        path.push(idx);
                        walk(child, child_area, path, out);
                        path.pop();
                    }
                }
            }
        }

        let mut out = HashMap::new();
        walk(
            root,
            rect(0.0, 0.0, width, height),
            &mut Vec::new(),
            &mut out,
        );
        out
    }

    fn bands_for(root: &SplitNode, width: f32, height: f32) -> EdgeBands {
        let painted = painted(root, width, height);
        layout_edge_bands(root, false, |path| painted.get(path).copied())
    }

    fn band_rect(bands: &EdgeBands, path: &[usize], direction: AddSplitDirection) -> EdgeRect {
        let band = bands
            .band(path, direction)
            .unwrap_or_else(|| panic!("no {direction:?} band on {path:?}"));
        EdgeRect::from_bounds(band.bounds)
    }

    fn preview_rect(bands: &EdgeBands, path: &[usize], direction: AddSplitDirection) -> EdgeRect {
        EdgeRect::from_bounds(bands.band(path, direction).expect("band exists").preview)
    }

    fn insets(top: f32, right: f32, bottom: f32, left: f32) -> EdgeInsets {
        EdgeInsets {
            top,
            right,
            bottom,
            left,
        }
    }

    fn assert_disjoint_and_inside(bands: &EdgeBands) {
        let area = EdgeRect::from_bounds(bands.area.expect("laid out"));
        for (idx, first) in bands.bands.iter().enumerate() {
            let a = EdgeRect::from_bounds(first.bounds);
            assert!(
                a.left >= area.left
                    && a.top >= area.top
                    && a.right <= area.right
                    && a.bottom <= area.bottom
                    && a.width().min(a.height()) >= EDGE_BAND_MIN_PX,
                "{first:?} is outside the split area or thinner than the minimum"
            );
            for second in &bands.bands[idx + 1..] {
                let b = EdgeRect::from_bounds(second.bounds);
                let overlap_w = a.right.min(b.right) - a.left.max(b.left);
                let overlap_h = a.bottom.min(b.bottom) - a.top.max(b.top);
                assert!(
                    overlap_w <= 0.0 || overlap_h <= 0.0,
                    "{first:?} overlaps {second:?}"
                );
            }
        }
    }

    #[test]
    fn a_tab_with_one_split_gets_a_band_on_every_edge() {
        let root = leaf("a");
        let bands = bands_for(&root, 800.0, 600.0);

        assert_eq!(bands.bands.len(), 4);
        assert_eq!(
            band_rect(&bands, &[], AddSplitDirection::Top),
            rect(0.0, 0.0, 800.0, 24.0)
        );
        assert_eq!(
            band_rect(&bands, &[], AddSplitDirection::Bottom),
            rect(0.0, 576.0, 800.0, 600.0)
        );
        assert_eq!(
            band_rect(&bands, &[], AddSplitDirection::Left),
            rect(0.0, 24.0, 24.0, 576.0)
        );
        assert_eq!(
            band_rect(&bands, &[], AddSplitDirection::Right),
            rect(776.0, 24.0, 800.0, 576.0)
        );
        assert_eq!(
            preview_rect(&bands, &[], AddSplitDirection::Left),
            rect(0.0, 0.0, 400.0, 600.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[])),
            insets(24.0, 24.0, 24.0, 24.0)
        );
        assert_disjoint_and_inside(&bands);
    }

    #[test]
    fn tab_bands_preview_an_equal_share_along_the_root_stack() {
        let root = row(vec![leaf("a"), leaf("b")]);
        let bands = bands_for(&root, 900.0, 600.0);

        assert_eq!(bands.bands.len(), 4);
        assert_eq!(
            preview_rect(&bands, &[], AddSplitDirection::Left),
            rect(0.0, 0.0, 300.0, 600.0)
        );
        assert_eq!(
            preview_rect(&bands, &[], AddSplitDirection::Right),
            rect(600.0, 0.0, 900.0, 600.0)
        );
        assert_eq!(
            preview_rect(&bands, &[], AddSplitDirection::Top),
            rect(0.0, 0.0, 900.0, 300.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[0])),
            insets(24.0, 0.0, 24.0, 24.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[1])),
            insets(24.0, 24.0, 24.0, 0.0)
        );
    }

    #[test]
    fn a_nested_row_gets_top_and_bottom_bands_inside_the_tab_bands() {
        let root = column(vec![row(vec![leaf("a"), leaf("b")]), leaf("c")]);
        let bands = bands_for(&root, 800.0, 600.0);

        assert_eq!(bands.bands.len(), 6);
        assert!(bands.band(&[0], AddSplitDirection::Left).is_none());
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Top),
            rect(24.0, 24.0, 776.0, 48.0)
        );
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Bottom),
            rect(24.0, 276.0, 776.0, 300.0)
        );
        assert_eq!(
            preview_rect(&bands, &[0], AddSplitDirection::Bottom),
            rect(0.0, 150.0, 800.0, 300.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[0, 0])),
            insets(48.0, 0.0, 24.0, 24.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[1])),
            insets(0.0, 24.0, 24.0, 24.0)
        );
        assert_disjoint_and_inside(&bands);
    }

    #[test]
    fn a_nested_column_gets_left_and_right_bands() {
        let root = row(vec![column(vec![leaf("a"), leaf("b")]), leaf("c")]);
        let bands = bands_for(&root, 800.0, 600.0);

        assert_eq!(bands.bands.len(), 6);
        assert!(bands.band(&[0], AddSplitDirection::Top).is_none());
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Left),
            rect(24.0, 24.0, 48.0, 576.0)
        );
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Right),
            rect(376.0, 24.0, 400.0, 576.0)
        );
        assert_eq!(
            bands
                .band(&[0], AddSplitDirection::Left)
                .map(EdgeBand::label),
            Some("Add split left of this column")
        );
        assert_disjoint_and_inside(&bands);
    }

    #[test]
    fn bands_three_containers_deep_nest_inward_and_never_overlap() {
        // row [ column [ row [ column [a, b], c ], d ], e ]
        let root = row(vec![
            column(vec![
                row(vec![column(vec![leaf("a"), leaf("b")]), leaf("c")]),
                leaf("d"),
            ]),
            leaf("e"),
        ]);
        let bands = bands_for(&root, 1600.0, 1200.0);

        assert_eq!(bands.bands.len(), 10);
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Left),
            rect(24.0, 24.0, 48.0, 1176.0)
        );
        assert_eq!(
            band_rect(&bands, &[0, 0], AddSplitDirection::Top),
            rect(48.0, 24.0, 776.0, 48.0)
        );
        assert_eq!(
            band_rect(&bands, &[0, 0, 0], AddSplitDirection::Left),
            rect(48.0, 48.0, 72.0, 576.0)
        );
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[0, 0, 0, 0])),
            insets(48.0, 24.0, 0.0, 72.0)
        );
        assert_disjoint_and_inside(&bands);
    }

    #[test]
    fn coincident_edges_keep_every_level_reachable() {
        let root = column(vec![row(vec![leaf("a"), leaf("b")]), leaf("c")]);
        let bands = bands_for(&root, 800.0, 600.0);

        let tab_top = bands.band_at(point(px(400.0), px(12.0))).expect("tab band");
        assert!(tab_top.container_path.is_empty());
        assert_eq!(tab_top.direction, AddSplitDirection::Top);

        let row_top = bands.band_at(point(px(400.0), px(36.0))).expect("row band");
        assert_eq!(row_top.container_path, vec![0]);
        assert_eq!(row_top.direction, AddSplitDirection::Top);

        assert!(bands.band_at(point(px(400.0), px(150.0))).is_none());
    }

    #[test]
    fn a_container_too_small_for_a_band_leaves_the_tab_bands_alone() {
        let root = SplitNode::split(
            SplitOrientation::Horizontal,
            vec![row(vec![leaf("a"), leaf("b")]), leaf("c")],
            vec![0.1, 0.9],
        );
        let bands = bands_for(&root, 800.0, 600.0);

        assert_eq!(bands.bands.len(), 4);
        assert!(bands.band(&[0], AddSplitDirection::Top).is_none());
        assert_eq!(
            bands.leaf_insets(&PathKey::from_path(&[0, 0])),
            insets(24.0, 0.0, 0.0, 24.0)
        );
    }

    #[test]
    fn a_small_tab_gets_thinner_bands_then_none() {
        let thin = bands_for(&leaf("a"), 120.0, 150.0);
        assert_eq!(
            band_rect(&thin, &[], AddSplitDirection::Top),
            rect(0.0, 0.0, 120.0, 15.0)
        );
        assert_eq!(
            band_rect(&thin, &[], AddSplitDirection::Left),
            rect(0.0, 15.0, 12.0, 135.0)
        );

        let none = bands_for(&leaf("a"), 70.0, 70.0);
        assert!(none.bands.is_empty());
        assert_eq!(
            none.leaf_insets(&PathKey::from_path(&[])),
            EdgeInsets::default()
        );
    }

    #[test]
    fn a_grid_block_gets_bands_on_both_columns() {
        let root = row(vec![
            column(vec![leaf("a"), leaf("b")]),
            column(vec![leaf("c"), leaf("d")]),
        ]);
        assert!(root.is_exact_2x2_block());
        let bands = bands_for(&root, 800.0, 600.0);

        assert_eq!(bands.bands.len(), 8);
        assert_eq!(
            band_rect(&bands, &[0], AddSplitDirection::Right),
            rect(376.0, 24.0, 400.0, 576.0)
        );
        assert_eq!(
            band_rect(&bands, &[1], AddSplitDirection::Left),
            rect(400.0, 24.0, 424.0, 576.0)
        );
        assert_eq!(
            preview_rect(&bands, &[0], AddSplitDirection::Right),
            rect(200.0, 0.0, 400.0, 600.0)
        );
        assert_disjoint_and_inside(&bands);
    }

    #[test]
    fn a_locked_tab_or_an_unpainted_leaf_lays_out_no_bands() {
        let root = row(vec![leaf("a"), leaf("b")]);
        let painted = painted(&root, 800.0, 600.0);

        let locked = layout_edge_bands(&root, true, |path| painted.get(path).copied());
        assert_eq!(locked, EdgeBands::default());

        let unpainted = layout_edge_bands(&root, false, |path| {
            if path == [1_usize].as_slice() {
                None
            } else {
                painted.get(path).copied()
            }
        });
        assert_eq!(unpainted, EdgeBands::default());
    }

    #[test]
    fn bands_name_their_drop_zone_and_scope() {
        let root = column(vec![row(vec![leaf("a"), leaf("b")]), leaf("c")]);
        let bands = bands_for(&root, 800.0, 600.0);

        let tab_left = bands.band(&[], AddSplitDirection::Left).expect("tab band");
        assert_eq!(tab_left.drop_zone(), DropZone::Left);
        assert_eq!(tab_left.label(), "Add split along the left of the tab");

        let row_bottom = bands
            .band(&[0], AddSplitDirection::Bottom)
            .expect("row band");
        assert_eq!(row_bottom.drop_zone(), DropZone::Bottom);
        assert_eq!(row_bottom.label(), "Add split below this row");
        assert_ne!(
            EdgeBand::tooltip_source(&[0], AddSplitDirection::Bottom),
            EdgeBand::tooltip_source(&[], AddSplitDirection::Bottom)
        );
    }

    #[test]
    fn a_split_dragged_out_of_the_stack_previews_the_share_it_lands_with() {
        let root = row(vec![leaf("a"), leaf("b")]);
        let bands = bands_for(&root, 900.0, 600.0);
        let tab_right = bands.band(&[], AddSplitDirection::Right).expect("tab band");

        assert_eq!(
            EdgeRect::from_bounds(tab_right.drop_preview(&[0])),
            rect(450.0, 0.0, 900.0, 600.0),
            "a leaves the row first, so it rejoins a row of one"
        );

        let nested = row(vec![column(vec![leaf("a"), leaf("x")]), leaf("b")]);
        let bands = bands_for(&nested, 900.0, 600.0);
        let tab_right = bands.band(&[], AddSplitDirection::Right).expect("tab band");
        assert_eq!(
            tab_right.drop_preview(&[0, 0]),
            tab_right.preview,
            "the row keeps both children when a nested split leaves"
        );

        let tab_top = bands.band(&[], AddSplitDirection::Top).expect("tab band");
        assert_eq!(
            tab_top.drop_preview(&[1]),
            tab_top.preview,
            "a wrap always takes half"
        );
    }

    #[test]
    fn a_drag_ignores_edge_bands_until_it_leaves_its_own_split() {
        let root = column(vec![row(vec![leaf("a"), leaf("b")]), leaf("c")]);
        let mut manager = SplitLayoutManager::new();
        for (path, bounds) in painted(&root, 800.0, 600.0) {
            manager.register_split_bounds(PathKey::from_path(&path), bounds);
        }
        manager.refresh_edge_bands(&root, false, true);
        manager.start_pane_drag("tab".to_string(), vec![0, 0], "a".to_string(), false);

        let own_header = point(px(100.0), px(10.0));
        manager.update_pane_drop_target(own_header);
        assert!(
            manager.drop_target().is_none(),
            "releasing over the source's own header moves nothing"
        );

        manager.update_pane_drop_target(point(px(600.0), px(150.0)));
        assert!(
            manager
                .drop_target()
                .is_some_and(|target| !target.container_edge && target.target_path == [0, 1])
        );

        manager.update_pane_drop_target(own_header);
        assert!(
            manager
                .drop_target()
                .is_some_and(|target| target.container_edge && target.target_path.is_empty()),
            "coming back to the tab's top band is a deliberate edge drop"
        );
    }

    #[test]
    fn a_drop_on_the_tab_bar_replaces_the_split_target() {
        let root = row(vec![leaf("a"), leaf("b")]);
        let mut manager = SplitLayoutManager::new();
        for (path, bounds) in painted(&root, 800.0, 600.0) {
            manager.register_split_bounds(PathKey::from_path(&path), bounds);
        }
        let drop = TabBarDrop {
            target: SplitMoveTarget::Tab("other".to_string()),
            bounds: Bounds::new(point(px(0.0), px(-30.0)), size(px(80.0), px(30.0))),
        };
        manager.start_pane_drag("tab".to_string(), vec![0], "a".to_string(), false);
        manager.update_pane_drop_target(point(px(600.0), px(300.0)));
        assert!(manager.drop_target().is_some());

        manager.set_tab_drop(Some(drop.clone()));
        assert!(manager.drop_target().is_none());
        assert_eq!(manager.tab_drop_bounds(), Some(drop.bounds));

        // Moving back over the splits aims at them again.
        manager.set_tab_drop(None);
        assert!(manager.take_tab_drop().is_none());
        assert!(manager.is_dragging_pane());

        manager.set_tab_drop(Some(drop.clone()));
        let (drag, target) = manager.take_tab_drop().expect("tab drop");
        assert_eq!(drag.source_path, vec![0]);
        assert_eq!(target, drop.target);
        assert!(!manager.is_dragging_pane());
    }
}
