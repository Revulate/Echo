//! Reusable settings UI widgets. Pages build from these primitives:
//! - `focus`: keyboard tab stops, retained control focus and the shared action element
//! - `search_target`: search-match marking and per-setting scroll anchors
//! - `page`: per-page retained controls, focus reveal and backend defaults
//! - `rows`: setting rows and the boolean toggle row
//! - `groups`: group surfaces, subtopics and headings
//! - `buttons`: compact, action, quiet and reset buttons
//! - `switches`: toggle switches
//! - `select`: select menus and menu buttons
//! - `segmented`: segmented option groups
//! - `slider`: sliders and slider drag markers
//! - `disclosure`: disclosures, summary disclosures and editor rows
//! - `color_editor`: the shared HSV colour editor
//!
//! A widget is called from many places, each with its own callback type. The
//! common ones box the callback ([`Callback`], `MenuAction`) in a thin generic
//! wrapper and build their elements in an inner function that does not depend on
//! the callback type, so that function is compiled once instead of per call.
#![allow(clippy::too_many_arguments)]

mod buttons;
mod color_editor;
mod disclosure;
mod focus;
mod groups;
mod page;
mod rows;
mod search_target;
mod segmented;
mod select;
mod slider;
mod switches;

/// A boxed widget callback that receives `V` in the hosting view's context.
type Callback<T, V = ()> = std::rc::Rc<dyn Fn(V, &mut gpui::Context<T>)>;

pub use crate::components::ui::{focus_ring, is_button_activation_key as is_activation_key};

pub use buttons::{
    action_button, action_button_keyed, button, button_keyed, quiet_action_button, setting_reset,
    setting_reset_with_window,
};
pub(crate) use color_editor::release_color_editors_for_host;
pub use color_editor::{
    ColorAlphaMode, ColorEditorOptions, color_editor, color_setting_row, reset_color_editor_draft,
    setting_colors_match,
};
pub use disclosure::{
    SettingsDisclosureState, settings_disclosure, settings_disclosure_with_layout,
    settings_editor_row, settings_summary_disclosure,
};
pub use focus::control_slug;
pub(crate) use focus::{
    control_focus, settings_keyboard_control, settings_keyboard_control_if_enabled,
    settings_keyboard_control_with_focus,
};
pub use groups::{
    empty_state, settings_group, settings_group_contents, settings_subheading, settings_subtopic,
};
pub(crate) use page::settings_focus_scroll;
pub use page::{SettingsPageUi, settings_defaults};
pub use rows::{
    setting_compact_row, setting_float_modified, setting_row, setting_row_full,
    setting_row_with_control_width, setting_row_with_enabled, setting_slider_row,
    setting_toggle_row, settings_path_row,
};
pub(crate) use search_target::{SettingTargetCapture, set_search_match_labels};
pub use search_target::{SettingTargetElement, setting_target};
pub(crate) use segmented::option_group_keys;
pub use segmented::{KeyDownListener, select_buttons};
pub use select::{SelectOption, SettingsSelectState, settings_menu_button, settings_select};
pub use slider::{IntensitySliderDrag, SliderDrag, slider, slider_keyboard};
pub use switches::{labelled_toggle, toggle, toggle_small_static, toggle_with_enabled};

use crate::theme::tokens::{FontSize, Sizes, Spacing};

/// Spacing, control, and type scale for settings surfaces only.
///
/// Settings deliberately run denser than chat and the Zed-derived overlays, so
/// the scale lives here instead of shrinking the global GPUI spacing tokens
/// (which back the message list, tooltips, and every other surface).
///
/// Two rules hold everywhere in this scale:
/// - an interactive row is at least [`SettingsMetrics::CONTROL_MIN_HEIGHT`]
///   tall even when its painted control (a toggle track, an icon) is smaller;
/// - no ordinary settings text is smaller than [`SettingsMetrics::HELPER_TEXT`].
///
/// Spacing and text values are expressed in the shared `theme::tokens`
/// scales (`Spacing`, `FontSize`); the remaining literals are component sizes.
pub struct SettingsMetrics;

impl SettingsMetrics {
    /// Shell top bar (title + global search + window actions).
    ///
    /// The content header that names the selected destination is part of the
    /// same scale and lives in [`crate::config::SETTINGS_CONTENT_HEADER_HEIGHT_PX`],
    /// where the rest of the settings-window dimensions already are.
    pub const TOP_BAR_HEIGHT: f32 = 40.0;
    /// Inset around the scrolling content pane.
    pub const CONTENT_PADDING: f32 = Spacing::LG;
    /// Keep descriptions and trailing controls within one comfortable reading column.
    pub const CONTENT_MAX_WIDTH: f32 = 800.0;
    /// Shared search field height.
    pub const SEARCH_FIELD_HEIGHT: f32 = 28.0;
    /// Gap between a group title and its card, and between stacked groups.
    pub const GROUP_GAP: f32 = Spacing::SM_PLUS;
    /// Inset inside a settings card.
    pub const CARD_PADDING: f32 = Spacing::XS_PLUS;
    /// Vertical padding per side of a plain setting row.
    pub const ROW_PADDING_Y: f32 = Spacing::XS;
    /// Gap between a label and its description/helper line.
    pub const LABEL_GAP: f32 = Spacing::XXS;
    /// Painted toggle track width.
    pub const TOGGLE_TRACK_WIDTH: f32 = 32.0;
    /// Painted toggle track height.
    pub const TOGGLE_TRACK_HEIGHT: f32 = 18.0;
    /// Toggle pointer target height (larger than the painted track).
    pub const TOGGLE_TARGET_HEIGHT: f32 = 28.0;
    /// Text-input horizontal padding.
    pub const INPUT_PADDING_X: f32 = Spacing::SM;
    /// Text-input minimum height.
    pub const INPUT_MIN_HEIGHT: f32 = 30.0;
    /// Compact (list-row) button horizontal padding.
    pub const COMPACT_BUTTON_PADDING_X: f32 = Spacing::SM;
    /// Compact (list-row) button vertical padding.
    pub const COMPACT_BUTTON_PADDING_Y: f32 = Spacing::XS;
    /// Standalone action button horizontal padding.
    pub const ACTION_BUTTON_PADDING_X: f32 = Spacing::SM_PLUS;
    /// Standalone action button vertical padding.
    pub const ACTION_BUTTON_PADDING_Y: f32 = Spacing::XS;
    /// Segmented (button-group) option horizontal padding.
    pub const SEGMENTED_PADDING_X: f32 = Spacing::SM;
    /// Segmented (button-group) option vertical padding.
    pub const SEGMENTED_PADDING_Y: f32 = Spacing::XS;
    /// Minimum height of any interactive settings row or control.
    pub const CONTROL_MIN_HEIGHT: f32 = Sizes::BUTTON_SM;

    /// Fixed content header carrying the live `Page › Anchor` breadcrumb.
    pub const CONTENT_HEADER_HEIGHT: f32 = crate::config::SETTINGS_CONTENT_HEADER_HEIGHT_PX;
    /// Minimum height of a subsection (level-two) heading block.
    pub const SUBSECTION_HEADER_MIN_HEIGHT: f32 = 32.0;
    /// Width of the solid accent rail beside a subsection heading.
    pub const SUBSECTION_RAIL_WIDTH: f32 = 2.0;
    /// Vertical breathing room above a subsection heading, so an anchor jump
    /// does not land the heading flush against the previous block.
    pub const SUBSECTION_HEADER_GAP: f32 = Spacing::SM_PLUS;

    /// Flex basis of a split row's text column.
    pub const ROW_TEXT_BASIS: f32 = 280.0;
    /// Gap between the text and control columns of a split row.
    pub const ROW_COLUMN_GAP: f32 = Spacing::LG;

    /// Minimum height of a setting row.
    pub const ROW_MIN_HEIGHT: f32 = 48.0;
    /// Width of a setting row's control column.
    pub const ROW_CONTROL_WIDTH: f32 = 200.0;
    /// Control column width for slider rows.
    pub const ROW_SLIDER_CONTROL_WIDTH: f32 = 360.0;
    /// Control column width for colour rows.
    pub const ROW_COLOR_CONTROL_WIDTH: f32 = 260.0;
    pub const COLOR_EDITOR_MIN_WIDTH: f32 = 180.0;
    /// Setting-row label.
    pub const ROW_LABEL_TEXT: f32 = FontSize::MD;
    /// Setting-row help line and "Modified" marker.
    pub const ROW_HELPER_TEXT: f32 = FontSize::SM;

    /// Row height in the settings navigation tree.
    pub const TREE_ROW_HEIGHT: f32 = 28.0;
    /// Indentation applied per settings navigation tree level.
    pub const TREE_INDENT: f32 = Spacing::MD;

    /// Settings/page title.
    pub const TITLE_TEXT: f32 = FontSize::LG;
    /// Content section title.
    pub const SECTION_TITLE_TEXT: f32 = FontSize::MD;
    /// Group title, setting label, and control value.
    pub const LABEL_TEXT: f32 = FontSize::BASE;
    /// Description and helper text — the smallest permitted settings text.
    pub const HELPER_TEXT: f32 = FontSize::XS;
}
