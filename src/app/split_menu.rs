//! The split action menu: its rows, their measured width, and the app-level
//! overlay that renders the open menu beside its split.

use super::*;
use crate::components::ui::menu::{
    MenuRow, menu_check_icon, menu_content_height, menu_divider, menu_header, menu_height_below,
};
use crate::event_handlers::{
    ChannelPage, open_channel_page, set_channel_notifications_muted, toggle_overlay_for_split,
};
use crate::managers::overlay_manager::SplitMenuPage;

/// Width band the split action menu may ask for before the viewport clamps it.
///
/// The floor keeps a short menu from reading as a tooltip; the cap stops a
/// pathological label or rebound hotkey from producing a full-width panel.
const SPLIT_MENU_MIN_WIDTH_PX: f32 = 160.0;
const SPLIT_MENU_MAX_WIDTH_PX: f32 = 320.0;
/// Label column below which the shortcut column is dropped instead of elided.
const SPLIT_MENU_MIN_LABEL_PX: f32 = 72.0;
/// The panel draws a 1px border on each side, inside its requested width.
const SPLIT_MENU_BORDER_PX: f32 = 2.0;

/// Split action menu entries, kept as data so one list drives both the width
/// measurement and the painted rows.
#[derive(Clone)]
enum SplitMenuAction {
    ToggleHeader,
    AddSplit,
    ChangeChannel,
    ChooseTab,
    /// Row of `SplitMenuPage::Tabs`.
    MoveToTab(SplitMoveTarget),
    LiveFollowedChannels,
    OpenFollowedChannelsWindow,
    ResetWatching,
    OpenChatters,
    OpenChannelPopup,
    ToggleOverlayWindow,
    ToggleNotificationsMuted,
    ModLog,
    OpenModView,
    OpenUnbanRequests,
    EditStreamInfo,
    RewardsQueue,
    CreatePrediction,
    CrossBanUser,
    CycleDeletedMode,
    ShowFilters,
    /// Put the channel on the live alert list, or take it off.
    ToggleLiveAlert {
        listed: bool,
    },
    /// Put the channel on the list of channels to log, or take it off.
    ToggleLogging {
        logged: bool,
    },
    ToggleModMode,
    OpenInBrowser,
    OpenCustomPlayer,
    OpenStreamlink,
    CloseSplit,
    // Rows of `SplitMenuPage::Filters`.
    ShowActions,
    /// Attach the saved split filter at `index`, or detach it.
    ToggleFilter {
        index: usize,
        attached: bool,
    },
    DetachFilters,
    EditFilters,
}

impl SplitMenuAction {
    /// The divider-separated section the row belongs to. Rows are pushed in
    /// section order, and a divider goes wherever the section changes.
    fn section(&self) -> u8 {
        match self {
            Self::ToggleHeader
            | Self::AddSplit
            | Self::ChangeChannel
            | Self::ChooseTab
            | Self::MoveToTab(_) => 0,
            Self::LiveFollowedChannels | Self::OpenFollowedChannelsWindow | Self::ResetWatching => {
                1
            }
            Self::OpenChatters
            | Self::OpenChannelPopup
            | Self::ToggleOverlayWindow
            | Self::ToggleNotificationsMuted
            | Self::CycleDeletedMode
            | Self::ShowFilters
            | Self::ToggleLiveAlert { .. }
            | Self::ToggleLogging { .. } => 2,
            Self::ModLog
            | Self::ToggleModMode
            | Self::OpenModView
            | Self::OpenUnbanRequests
            | Self::EditStreamInfo
            | Self::RewardsQueue
            | Self::CreatePrediction
            | Self::CrossBanUser => 3,
            Self::OpenInBrowser | Self::OpenCustomPlayer | Self::OpenStreamlink => 4,
            Self::CloseSplit => 5,
            Self::ShowActions => 0,
            Self::ToggleFilter { .. } => 1,
            Self::DetachFilters | Self::EditFilters => 2,
        }
    }

    /// Whether a row that turns something on and off is on.
    fn checked(&self) -> Option<bool> {
        match *self {
            Self::ToggleFilter { attached, .. } => Some(attached),
            Self::ToggleLiveAlert { listed } => Some(listed),
            Self::ToggleLogging { logged } => Some(logged),
            _ => None,
        }
    }
}

/// For each row, whether a divider goes above it: wherever the section
/// changes. Empty sections leave no divider, and none leads or trails.
fn section_dividers(sections: impl IntoIterator<Item = u8>) -> Vec<bool> {
    let mut previous = None;
    sections
        .into_iter()
        .map(|section| {
            previous
                .replace(section)
                .is_some_and(|last| last != section)
        })
        .collect()
}

/// Short name of a deleted-message mode in the split menu.
fn deleted_mode_label(mode: backend::settings::DeletedMessageMode) -> &'static str {
    use backend::settings::DeletedMessageMode;
    match mode {
        DeletedMessageMode::Disable => "Show",
        DeletedMessageMode::Hide => "Hide",
        DeletedMessageMode::Replace => "Click to reveal",
        DeletedMessageMode::Strikethrough => "Strikethrough",
        DeletedMessageMode::Dim => "Dimmed",
    }
}

/// The mode after `current` when cycling a split's deleted-message override:
/// follow the global setting, then each explicit mode, then back.
fn next_deleted_mode(
    current: Option<backend::settings::DeletedMessageMode>,
) -> Option<backend::settings::DeletedMessageMode> {
    use backend::settings::DeletedMessageMode;
    match current {
        None => Some(DeletedMessageMode::Dim),
        Some(DeletedMessageMode::Dim) => Some(DeletedMessageMode::Strikethrough),
        Some(DeletedMessageMode::Strikethrough) => Some(DeletedMessageMode::Replace),
        Some(DeletedMessageMode::Replace) => Some(DeletedMessageMode::Hide),
        Some(DeletedMessageMode::Hide) => Some(DeletedMessageMode::Disable),
        Some(DeletedMessageMode::Disable) => None,
    }
}

/// The split menu's filter row: what the split has attached.
fn split_filters_label(attached: &[&str]) -> String {
    match attached {
        [] => "Filters\u{2026}".to_string(),
        [name] => format!("Filters: {name}"),
        names => format!("Filters: {} on", names.len()),
    }
}

/// The ids to save after turning the filter at `toggled` on or off, in list
/// order. Ids of filters that no longer exist drop out.
fn toggled_filters(saved: &[String], attached: &[String], toggled: usize) -> Vec<String> {
    saved
        .iter()
        .enumerate()
        .filter(|(index, id)| attached.contains(id) != (*index == toggled))
        .map(|(_, id)| id.clone())
        .collect()
}

/// The rows of [`SplitMenuPage::Filters`].
fn split_filter_rows(
    saved: &[backend::settings::FilterRule],
    attached: &[String],
) -> Vec<SplitMenuRow> {
    let row = |action, label: SharedString| SplitMenuRow {
        action,
        label,
        shortcut: None,
    };
    let mut rows = vec![row(SplitMenuAction::ShowActions, "Back".into())];
    rows.extend(saved.iter().enumerate().map(|(index, filter)| {
        let attached = attached.contains(&filter.id);
        row(
            SplitMenuAction::ToggleFilter { index, attached },
            filter.label().to_string().into(),
        )
    }));
    if saved.iter().any(|filter| attached.contains(&filter.id)) {
        rows.push(row(
            SplitMenuAction::DetachFilters,
            "Show all messages".into(),
        ));
    }
    rows.push(row(
        SplitMenuAction::EditFilters,
        if saved.is_empty() {
            "New split filter\u{2026}".into()
        } else {
            "Edit filters\u{2026}".into()
        },
    ));
    rows
}

/// A split action menu row: an elidable label plus an optional trailing
/// shortcut.
struct SplitMenuRow {
    action: SplitMenuAction,
    label: SharedString,
    shortcut: Option<SharedString>,
}

/// The tabs one of the active tab's splits can move to: a new one, unless it
/// has a tab to itself already, then every other tab that is not locked. A
/// locked tab lets none of its splits go.
fn move_target_rows(state: &AppState) -> Vec<SplitMenuRow> {
    let active = state.active_tab();
    if active.is_locked {
        return Vec::new();
    }
    let new_tab = matches!(active.layout.as_ref(), SplitNode::Split { .. }).then(|| SplitMenuRow {
        action: SplitMenuAction::MoveToTab(SplitMoveTarget::NewTab),
        label: "New tab".into(),
        shortcut: None,
    });
    let others = state
        .tabs
        .iter()
        .filter(|tab| tab.id != active.id && !tab.is_locked)
        .map(|tab| SplitMenuRow {
            action: SplitMenuAction::MoveToTab(SplitMoveTarget::Tab(tab.id.clone())),
            label: tab.display_title().into(),
            shortcut: None,
        });
    new_tab.into_iter().chain(others).collect()
}

/// Width the split action menu needs, measured rather than guessed.
///
/// Returns the intrinsic width — widest `label + gap + shortcut` row plus the
/// shared [`MenuMetrics`] inset and the panel border — and the width the
/// shortcut column occupies, so a squeezed panel can drop that column instead
/// of clipping it. Shaping through the same `shape_line` path the tab bar uses
/// means the number matches what actually gets painted.
fn measure_split_menu_width(rows: &[SplitMenuRow], window: &Window) -> (f32, f32) {
    let font = window.text_style().font();
    let measure = |text: &SharedString, font_size: f32| -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let runs = [TextRun {
            len: text.len(),
            font: font.clone(),
            color: colors::text_primary(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        window
            .text_system()
            .shape_line(text.clone(), px(font_size), &runs, None)
            .width
            .as_f32()
    };

    let mut widest_row: f32 = 0.0;
    let mut widest_shortcut: f32 = 0.0;
    for row in rows {
        let label = measure(&row.label, MenuMetrics::ITEM_TEXT)
            + if row.action.checked().is_some() {
                MenuMetrics::ITEM_GAP + MenuMetrics::ICON_SIZE
            } else {
                0.0
            };
        let shortcut = row
            .shortcut
            .as_ref()
            .map(|shortcut| measure(shortcut, MenuMetrics::SECONDARY_TEXT))
            .unwrap_or(0.0);
        widest_shortcut = widest_shortcut.max(shortcut);
        widest_row = widest_row.max(if shortcut > 0.0 {
            label + MenuMetrics::ITEM_GAP + shortcut
        } else {
            label
        });
    }

    let shortcut_column = if widest_shortcut > 0.0 {
        MenuMetrics::ITEM_GAP + widest_shortcut
    } else {
        0.0
    };
    let insets = MenuMetrics::ITEM_PADDING_X * 2.0 + SPLIT_MENU_BORDER_PX;
    (widest_row.ceil() + insets, shortcut_column)
}

impl EchoApp {
    fn show_split_menu_page(&mut self, page: SplitMenuPage, cx: &mut Context<Self>) {
        self.overlay_manager
            .update(cx, |overlays, _| overlays.show_split_menu_page(page));
        cx.notify();
    }

    /// Open the active split's menu on its filters. Returns false when the
    /// split has no channel.
    pub(crate) fn open_active_split_filters(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((channel, path, _)) = self.active_split_target(cx) else {
            return false;
        };
        if crate::state::is_placeholder(&channel) {
            return false;
        }
        let path_key = crate::managers::SplitLayoutManager::path_key(&path);
        self.overlay_manager.update(cx, |overlays, _| {
            overlays.open_split_filters(path_key, channel)
        });
        cx.notify();
        true
    }

    /// Render the open split settings menu as an app-level overlay, positioned
    /// from the split hit areas so it follows resizes.
    pub(super) fn render_split_menu(
        &mut self,
        chrome_height: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let Some((path_key, channel)) =
            self.overlay_manager.read(cx).open_settings_dropdown.clone()
        else {
            self.split_menu_target = None;
            return div().into_any_element();
        };

        crate::components::overlays::clear_global_tooltip();

        // The menu is keyed by split path. A tab switch or a closed split can
        // put another split at that path while the menu is open, so the split
        // found there on the menu's first frame is remembered and the menu
        // closes once the path holds a different one.
        let split_at_path = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .split_id_at_path(path_key.as_slice());
        let same_split = match &self.split_menu_target {
            Some((target_path, target_split)) if *target_path == path_key => {
                split_at_path == Some(*target_split)
            }
            _ => {
                self.split_menu_target = split_at_path.map(|split_id| (path_key.clone(), split_id));
                true
            }
        };
        let bounds = self.split_layout.read(cx).hit_area_for(&path_key);
        let Some(bounds) = bounds.filter(|_| same_split) else {
            self.split_menu_target = None;
            self.overlay_manager
                .update(cx, |overlays, _| overlays.close_all_split_settings());
            return div().into_any_element();
        };

        // The channel was captured when the menu opened. A Watching split
        // follows the browser, so its channel can change under the open menu;
        // the rows act on the channel the split shows now.
        let channel = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .channel_ref_at_path(path_key.as_slice())
            .filter(|stored| backend::browser_watching::is_watching_channel(stored))
            .and_then(backend::browser_watching::resolve_layout_channel)
            .unwrap_or(channel);

        let compact_split_header = backend::settings::get_compact_split_header();
        let header_height = main_split_header_height(compact_split_header);
        let header_collapsed = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .header_collapsed_at_path(path_key.as_slice())
            .unwrap_or(false);

        let custom_player_path = backend::settings::get_enabled_custom_player_path();
        let shortcut_for = |action: crate::backend::hotkeys::HotkeyAction| {
            crate::backend::hotkeys::get_binding(action)
                .map(|binding| SharedString::from(binding.to_display()))
        };

        let deleted_mode_override = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .deleted_mode_at_path(path_key.as_slice());
        let mod_mode = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .mod_mode_at_path(path_key.as_slice())
            .unwrap_or(false);
        // A placeholder split has no channel for the channel rows to act on.
        // Its layout leaf holds the placeholder id even when the header passed
        // a display label instead.
        let is_placeholder_split = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .channel_ref_at_path(path_key.as_slice())
            .is_some_and(crate::state::is_placeholder)
            || crate::state::is_placeholder(&channel);
        let notifications_muted = backend::sounds::SOUND_STORE.is_channel_muted(&channel);
        let channel_rows =
            !backend::whispers::is_whispers_channel(&channel) && !is_placeholder_split;
        let saved_filters = backend::settings::get_split_filters();
        let attached_filters = self
            .app_state
            .read(cx)
            .active_tab()
            .layout
            .filters_at_path(path_key.as_slice())
            .to_vec();
        let filters_row = SplitMenuRow {
            action: SplitMenuAction::ShowFilters,
            label: split_filters_label(
                &saved_filters
                    .iter()
                    .filter(|filter| attached_filters.contains(&filter.id))
                    .map(|filter| filter.label())
                    .collect::<Vec<_>>(),
            )
            .into(),
            shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::PickSplitFilters),
        };
        let tab_rows = move_target_rows(self.app_state.read(cx));
        let mut rows: Vec<SplitMenuRow> = vec![
            SplitMenuRow {
                action: SplitMenuAction::ToggleHeader,
                label: if header_collapsed {
                    "Show header".into()
                } else {
                    "Hide header".into()
                },
                shortcut: None,
            },
            SplitMenuRow {
                action: SplitMenuAction::AddSplit,
                label: "Add split to right".into(),
                shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::NewSplit),
            },
            SplitMenuRow {
                action: SplitMenuAction::ChangeChannel,
                label: "Change channel".into(),
                shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::ChangeChannel),
            },
        ];
        if !is_placeholder_split && !tab_rows.is_empty() {
            rows.push(SplitMenuRow {
                action: SplitMenuAction::ChooseTab,
                label: "Move to tab…".into(),
                shortcut: None,
            });
        }
        rows.extend([
            SplitMenuRow {
                action: SplitMenuAction::LiveFollowedChannels,
                label: "Live followed channels…".into(),
                shortcut: None,
            },
            SplitMenuRow {
                action: SplitMenuAction::OpenFollowedChannelsWindow,
                label: "Followed channels window".into(),
                shortcut: None,
            },
        ]);
        if backend::browser_watching::current_channel().is_some() {
            rows.push(SplitMenuRow {
                action: SplitMenuAction::ResetWatching,
                label: "Reset /watching".into(),
                shortcut: None,
            });
        }
        if channel_rows {
            rows.extend([
                SplitMenuRow {
                    action: SplitMenuAction::OpenChatters,
                    label: "Open chatters".into(),
                    shortcut: None,
                },
                SplitMenuRow {
                    action: SplitMenuAction::OpenChannelPopup,
                    label: "Open channel popup".into(),
                    shortcut: None,
                },
                SplitMenuRow {
                    action: SplitMenuAction::ToggleOverlayWindow,
                    label: if crate::components::streamer_overlay::overlay_shows(&channel) {
                        "Close overlay window".into()
                    } else {
                        "Open overlay window".into()
                    },
                    shortcut: shortcut_for(
                        crate::backend::hotkeys::HotkeyAction::ToggleStreamerOverlay,
                    ),
                },
                SplitMenuRow {
                    action: SplitMenuAction::ToggleNotificationsMuted,
                    label: if notifications_muted {
                        "Unmute notifications".into()
                    } else {
                        "Mute notifications".into()
                    },
                    shortcut: shortcut_for(
                        crate::backend::hotkeys::HotkeyAction::ToggleHighlightSounds,
                    ),
                },
                SplitMenuRow {
                    action: SplitMenuAction::CycleDeletedMode,
                    label: match deleted_mode_override {
                        Some(mode) => format!("Deleted: {}", deleted_mode_label(mode)).into(),
                        None => format!(
                            "Deleted: Default ({})",
                            deleted_mode_label(backend::settings::get_deleted_message_mode())
                        )
                        .into(),
                    },
                    shortcut: None,
                },
                filters_row,
                SplitMenuRow {
                    action: SplitMenuAction::ToggleLiveAlert {
                        listed: backend::settings::is_live_alert_channel(&channel),
                    },
                    label: "Notify when live".into(),
                    shortcut: None,
                },
            ]);
            if let Some(logged) = backend::settings::channel_log_choice(&channel) {
                rows.push(SplitMenuRow {
                    action: SplitMenuAction::ToggleLogging { logged },
                    label: "Log this channel".into(),
                    shortcut: None,
                });
            }
            rows.push(SplitMenuRow {
                action: SplitMenuAction::ModLog,
                label: "Mod log".into(),
                shortcut: None,
            });
            // Twitch only lets a channel's moderators review its unban
            // requests, and only the broadcaster's own token may edit stream
            // info, read the rewards queue or start a prediction. Cross-ban
            // acts on the channels the signed-in account moderates.
            let login = channel.trim().trim_start_matches('#');
            let can_moderate = backend::irc::can_moderate_channel(login);
            if can_moderate || mod_mode {
                rows.push(SplitMenuRow {
                    action: SplitMenuAction::ToggleModMode,
                    label: if mod_mode {
                        "Moderation buttons: On".into()
                    } else {
                        "Moderation buttons: Off".into()
                    },
                    shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::ToggleModMode),
                });
            }
            if can_moderate {
                rows.push(SplitMenuRow {
                    action: SplitMenuAction::OpenModView,
                    label: "Open mod view".into(),
                    shortcut: shortcut_for(
                        crate::backend::hotkeys::HotkeyAction::OpenModViewInBrowser,
                    ),
                });
                rows.push(SplitMenuRow {
                    action: SplitMenuAction::OpenUnbanRequests,
                    label: "Unban requests".into(),
                    shortcut: None,
                });
            }
            if backend::settings::is_signed_in_username(login) {
                rows.extend([
                    SplitMenuRow {
                        action: SplitMenuAction::EditStreamInfo,
                        label: "Edit stream info…".into(),
                        shortcut: None,
                    },
                    SplitMenuRow {
                        action: SplitMenuAction::RewardsQueue,
                        label: "Rewards queue…".into(),
                        shortcut: None,
                    },
                    SplitMenuRow {
                        action: SplitMenuAction::CreatePrediction,
                        label: "Create prediction…".into(),
                        shortcut: None,
                    },
                ]);
            }
            if !backend::settings::get_username_lowercase().is_empty() {
                rows.push(SplitMenuRow {
                    action: SplitMenuAction::CrossBanUser,
                    label: "Cross-ban user…".into(),
                    shortcut: None,
                });
            }
        } else if !is_placeholder_split {
            rows.push(filters_row);
        }
        if channel_rows {
            rows.push(SplitMenuRow {
                action: SplitMenuAction::OpenInBrowser,
                label: "Open in browser".into(),
                shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::OpenChannelInBrowser),
            });
        }
        if channel_rows && custom_player_path.is_some() {
            rows.push(SplitMenuRow {
                action: SplitMenuAction::OpenCustomPlayer,
                label: "Open with Custom Player".into(),
                shortcut: None,
            });
        }
        if channel_rows {
            rows.push(SplitMenuRow {
                action: SplitMenuAction::OpenStreamlink,
                label: "Open with Streamlink".into(),
                shortcut: None,
            });
        }
        rows.push(SplitMenuRow {
            action: SplitMenuAction::CloseSplit,
            label: "Close split".into(),
            shortcut: shortcut_for(crate::backend::hotkeys::HotkeyAction::CloseSplit),
        });
        let mut heading = None;
        match self.overlay_manager.read(cx).split_menu_page {
            SplitMenuPage::Actions => {}
            SplitMenuPage::Filters => rows = split_filter_rows(&saved_filters, &attached_filters),
            SplitMenuPage::Tabs => {
                heading = Some("Move to tab");
                rows = tab_rows;
            }
        }
        let saved_filter_ids: Vec<String> =
            saved_filters.into_iter().map(|filter| filter.id).collect();

        let divider_before = section_dividers(rows.iter().map(|row| row.action.section()));
        let layout: Vec<MenuRow> = heading
            .map(|_| MenuRow::Header)
            .into_iter()
            .chain(divider_before.iter().flat_map(|&divider| {
                divider
                    .then_some(MenuRow::Divider)
                    .into_iter()
                    .chain([MenuRow::Item])
            }))
            .collect();
        let content_height = menu_content_height(layout.iter().copied());

        let viewport = window.viewport_size();
        let (intrinsic_width, shortcut_column) = measure_split_menu_width(&rows, window);
        let dropdown_fit = crate::utils::fit_overlay_to_viewport(
            viewport,
            intrinsic_width.clamp(SPLIT_MENU_MIN_WIDTH_PX, SPLIT_MENU_MAX_WIDTH_PX),
            content_height,
            8.0,
        );
        let dropdown_width = dropdown_fit.width;
        let show_shortcuts = shortcut_column <= 0.0
            || dropdown_width
                >= MenuMetrics::ITEM_PADDING_X * 2.0
                    + SPLIT_MENU_BORDER_PX
                    + SPLIT_MENU_MIN_LABEL_PX
                    + shortcut_column;
        let horizontal_inset = if header_collapsed { 8.0 } else { 28.0 };
        let vertical_offset = if header_collapsed {
            40.0
        } else {
            header_height + 4.0
        };
        let dropdown_x: f32 =
            (bounds.origin.x + bounds.size.width - px(dropdown_width + horizontal_inset)).into();
        let dropdown_y: f32 = (bounds.origin.y + px(vertical_offset)).into();

        let clamped_x = crate::utils::clamp_overlay_axis(
            dropdown_x,
            dropdown_width,
            f32::from(viewport.width),
            dropdown_fit.margin_x,
        );
        let anchor_y = dropdown_y.max(chrome_height + dropdown_fit.margin_y);
        let menu_height = menu_height_below(
            dropdown_fit.height,
            anchor_y,
            f32::from(viewport.height),
            dropdown_fit.margin_y,
        );
        let clamped_y = crate::utils::clamp_overlay_axis(
            anchor_y,
            menu_height,
            f32::from(viewport.height),
            dropdown_fit.margin_y,
        );

        div()
            .id("settings-dropdown-overlay")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom_0()
            .occlude()
            .on_mouse_move(|_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.overlay_manager
                        .update(cx, |o, _| o.close_all_split_settings());
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .child({
                let menu = self.chrome_menu_host(cx);
                let nav = menu.nav.clone();
                let app = cx.entity();
                let actions: Vec<MenuAction> = rows
                    .iter()
                    .map(|row| {
                        let path = path_key.to_vec();
                        let ch = channel.clone();
                        let player_path = custom_player_path.clone();
                        let action = row.action.clone();
                        let filters = match action {
                            SplitMenuAction::ToggleFilter { index, .. } => {
                                toggled_filters(&saved_filter_ids, &attached_filters, index)
                            }
                            _ => Vec::new(),
                        };
                        let app = app.clone();
                        Rc::new(move |window: &mut Window, cx: &mut App| {
                            app.update(cx, |this, cx| {
                                match &action {
                                    SplitMenuAction::ToggleHeader => {
                                        this.set_split_header_collapsed(
                                            path.clone(),
                                            !header_collapsed,
                                            cx,
                                        );
                                    }
                                    SplitMenuAction::AddSplit => {
                                        this.add_empty_split(
                                            path.clone(),
                                            AddSplitDirection::Right,
                                            cx,
                                        );
                                    }
                                    SplitMenuAction::ChangeChannel => {
                                        this.set_active_split(path.clone(), cx);
                                        let _ = this.start_change_active_split_channel(cx);
                                    }
                                    SplitMenuAction::ChooseTab => {
                                        this.show_split_menu_page(SplitMenuPage::Tabs, cx);
                                        return;
                                    }
                                    SplitMenuAction::MoveToTab(target) => {
                                        this.move_split_to_tab(path.clone(), target, cx);
                                    }
                                    SplitMenuAction::LiveFollowedChannels => {
                                        this.overlay_manager
                                            .update(cx, |o, _| o.close_all_split_settings());
                                        let source = this
                                            .app_state
                                            .read(cx)
                                            .active_tab()
                                            .layout
                                            .split_id_at_path(&path);
                                        this.open_live_followed_switcher(source, window, cx);
                                        return;
                                    }
                                    SplitMenuAction::OpenFollowedChannelsWindow => {
                                        crate::components::overlays::open_followed_channels_window(
                                            cx,
                                        );
                                    }
                                    SplitMenuAction::ResetWatching => {
                                        backend::browser_watching::reset_watching_channel();
                                        backend::push_ui_action(backend::UiAction::ShowSuccessToast {
                                            message: "Reset /watching channel".to_string(),
                                            detail: None,
                                        });
                                    }
                                    SplitMenuAction::OpenChatters => {
                                        backend::open_chatter_list_async(ch.clone());
                                    }
                                    SplitMenuAction::OpenChannelPopup => {
                                        crate::components::chat::open_channel_popup(
                                            ch.clone(),
                                            this.app_state.clone(),
                                            cx,
                                        );
                                    }
                                    SplitMenuAction::ToggleOverlayWindow => {
                                        // The stored value, so an overlay opened from
                                        // a Watching split keeps following it.
                                        let stored = this
                                            .app_state
                                            .read(cx)
                                            .active_tab()
                                            .layout
                                            .channel_at_path(&path);
                                        if let Some(stored) = stored {
                                            toggle_overlay_for_split(this, &stored, cx);
                                        }
                                    }
                                    SplitMenuAction::ToggleNotificationsMuted => {
                                        set_channel_notifications_muted(
                                            this,
                                            &ch,
                                            !notifications_muted,
                                            cx,
                                        );
                                    }
                                    SplitMenuAction::ModLog => this.open_mod_log(cx),
                                    SplitMenuAction::OpenModView => {
                                        open_channel_page(&ch, ChannelPage::ModView);
                                    }
                                    SplitMenuAction::OpenInBrowser => {
                                        open_channel_page(&ch, ChannelPage::Channel);
                                    }
                                    SplitMenuAction::ToggleModMode => {
                                        this.set_split_mod_mode(path.clone(), !mod_mode, cx);
                                    }
                                    SplitMenuAction::OpenUnbanRequests => {
                                        let login = ch.trim().trim_start_matches('#');
                                        if !login.is_empty() {
                                            let url = format!(
                                                "https://dashboard.twitch.tv/u/{login}/moderation/unban-requests"
                                            );
                                            let _ = crate::utils::open_url(&url);
                                        }
                                    }
                                    SplitMenuAction::EditStreamInfo => {
                                        backend::push_ui_action(
                                            backend::UiAction::OpenChannelTools(
                                                backend::ui_actions::ChannelToolsRequest::EditStreamInfo {
                                                    channel: ch.clone(),
                                                },
                                            ),
                                        );
                                    }
                                    SplitMenuAction::RewardsQueue => {
                                        backend::push_ui_action(
                                            backend::UiAction::OpenChannelTools(
                                                backend::ui_actions::ChannelToolsRequest::RewardsQueue {
                                                    channel: ch.clone(),
                                                },
                                            ),
                                        );
                                    }
                                    SplitMenuAction::CreatePrediction => {
                                        backend::push_ui_action(
                                            backend::UiAction::OpenChannelTools(
                                                backend::ui_actions::ChannelToolsRequest::CreatePrediction {
                                                    channel: ch.clone(),
                                                },
                                            ),
                                        );
                                    }
                                    SplitMenuAction::CrossBanUser => {
                                        backend::push_ui_action(
                                            backend::UiAction::OpenChannelTools(
                                                backend::ui_actions::ChannelToolsRequest::CrossBan {
                                                    target_user: String::new(),
                                                    unban: false,
                                                },
                                            ),
                                        );
                                    }
                                    SplitMenuAction::CycleDeletedMode => {
                                        this.set_split_deleted_mode(
                                            path.clone(),
                                            next_deleted_mode(deleted_mode_override),
                                            cx,
                                        );
                                        // Stay open so the label shows the new mode.
                                        return;
                                    }
                                    SplitMenuAction::ShowFilters => {
                                        this.show_split_menu_page(SplitMenuPage::Filters, cx);
                                        return;
                                    }
                                    SplitMenuAction::ToggleLiveAlert { listed } => {
                                        if !backend::settings::set_channels_live_alert(
                                            std::slice::from_ref(&ch),
                                            !listed,
                                        ) {
                                            backend::ui_actions::warn_channel_list_full();
                                        }
                                    }
                                    SplitMenuAction::ToggleLogging { logged } => {
                                        if !backend::settings::set_channels_logged(
                                            std::slice::from_ref(&ch),
                                            !logged,
                                        ) {
                                            backend::ui_actions::warn_channel_list_full();
                                        }
                                    }
                                    SplitMenuAction::ShowActions => {
                                        this.show_split_menu_page(SplitMenuPage::Actions, cx);
                                        return;
                                    }
                                    SplitMenuAction::ToggleFilter { .. }
                                    | SplitMenuAction::DetachFilters => {
                                        // Stay open: more than one can be chosen.
                                        this.set_split_filters(
                                            path.clone(),
                                            filters.clone(),
                                            cx,
                                        );
                                        return;
                                    }
                                    SplitMenuAction::EditFilters => {
                                        let request = crate::components::settings::split_filter_editor_request();
                                        this.overlay_manager.update(cx, |overlays, cx| {
                                            overlays.open_settings_at(request, cx);
                                        });
                                    }
                                    SplitMenuAction::OpenCustomPlayer => {
                                        if let Some(player_path) = player_path.clone() {
                                            backend::commands::launch_stream_player(
                                                &ch,
                                                backend::commands::StreamPlayer::Custom(
                                                    player_path,
                                                ),
                                            );
                                        }
                                    }
                                    SplitMenuAction::OpenStreamlink => {
                                        backend::commands::launch_streamlink_with_toast(&ch);
                                    }
                                    SplitMenuAction::CloseSplit => {
                                        this.overlay_manager
                                            .update(cx, |o, _| o.close_all_split_settings());
                                        this.close_pane(path.clone(), cx);
                                        cx.notify();
                                        return;
                                    }
                                }
                                this.overlay_manager
                                    .update(cx, |o, _| o.close_all_split_settings());
                                cx.notify();
                            });
                        }) as MenuAction
                    })
                    .collect();
                let mut items: Vec<AnyElement> = Vec::with_capacity(rows.len() + 5);
                items.extend(heading.map(|heading| menu_header().child(heading).into_any_element()));
                for (row_index, (row, action)) in rows.into_iter().zip(actions.clone()).enumerate()
                {
                    if divider_before[row_index] {
                        items.push(menu_divider().into_any_element());
                    }
                    let checked = row.action.checked();
                    items.push(
                        menu_item(("split-menu-item", row_index), row_index, &nav, action)
                            .aria_label(row.label.clone())
                            .when_some(checked, |item, checked| {
                                item.role(Role::MenuItemCheckBox).aria_toggled(if checked {
                                    accesskit::Toggled::True
                                } else {
                                    accesskit::Toggled::False
                                })
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(px(MenuMetrics::ITEM_TEXT))
                                    .text_color(colors::text_primary())
                                    .child(row.label),
                            )
                            .when_some(row.shortcut.filter(|_| show_shortcuts), |item, shortcut| {
                                item.child(
                                    div()
                                        .flex_shrink_0()
                                        .whitespace_nowrap()
                                        .text_size(px(MenuMetrics::SECONDARY_TEXT))
                                        .text_color(colors::text_muted())
                                        .child(shortcut),
                                )
                            })
                            .when(checked == Some(true), |item| {
                                item.child(menu_check_icon())
                            })
                            .into_any_element(),
                    );
                }
                menu_panel()
                    .id("split-settings-dropdown-panel")
                    .role(Role::Menu)
                    .aria_label("Split menu")
                    .absolute()
                    .left(px(clamped_x))
                    .top(px(clamped_y))
                    .w(px(dropdown_width))
                    .max_h(px(menu_height))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .menu_keyboard(&menu.focus, &nav, actions, menu.close_handler())
                    .child(nav.menu_rows("split-settings-dropdown-rows", layout, menu_height, items))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn filters_toggle_in_list_order_and_drop_deleted_ones() {
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        let saved = ids(&["mods", "subs", "vips"]);
        let attached = ids(&["vips", "deleted"]);
        assert_eq!(
            toggled_filters(&saved, &attached, 0),
            ids(&["mods", "vips"])
        );
        assert!(toggled_filters(&saved, &attached, 2).is_empty());
    }

    #[test]
    fn the_filter_page_offers_what_applies() {
        let filter = |id: &str, name: &str| {
            backend::settings::FilterRule::for_splits(
                id.to_string(),
                name,
                "author.subbed".to_string(),
            )
        };
        let labels = |saved: &[backend::settings::FilterRule], attached: &[&str]| {
            let attached: Vec<String> = attached.iter().map(|id| id.to_string()).collect();
            split_filter_rows(saved, &attached)
                .iter()
                .map(|row| (row.label.to_string(), row.action.checked()))
                .collect::<Vec<_>>()
        };
        let row = |label: &str, checked| (label.to_string(), checked);
        assert_eq!(
            labels(&[], &["deleted"]),
            [row("Back", None), row("New split filter\u{2026}", None)]
        );
        assert_eq!(
            labels(&[filter("a", "Subs"), filter("b", "")], &["a"]),
            [
                row("Back", None),
                row("Subs", Some(true)),
                row("author.subbed", Some(false)),
                row("Show all messages", None),
                row("Edit filters\u{2026}", None),
            ]
        );
        assert_eq!(split_filters_label(&[]), "Filters\u{2026}");
        assert_eq!(split_filters_label(&["Subs"]), "Filters: Subs");
        assert_eq!(split_filters_label(&["Subs", "Mods"]), "Filters: 2 on");
    }

    #[test]
    fn dividers_separate_present_sections_only() {
        assert!(section_dividers(std::iter::empty()).is_empty());
        assert_eq!(
            section_dividers([0, 0, 0, 1, 1, 5]),
            vec![false, false, false, true, false, true]
        );
        assert_eq!(section_dividers([5]), vec![false]);
        let placeholder_menu = [
            SplitMenuAction::ToggleHeader,
            SplitMenuAction::AddSplit,
            SplitMenuAction::ChangeChannel,
            SplitMenuAction::LiveFollowedChannels,
            SplitMenuAction::OpenFollowedChannelsWindow,
            SplitMenuAction::CloseSplit,
        ];
        let dividers = section_dividers(placeholder_menu.each_ref().map(SplitMenuAction::section));
        assert_eq!(dividers, vec![false, false, false, true, false, true]);
        let rows = dividers.iter().flat_map(|&divider| {
            divider
                .then_some(MenuRow::Divider)
                .into_iter()
                .chain([MenuRow::Item])
        });
        assert_eq!(menu_content_height(rows), 8.0 + 6.0 * 28.0 + 2.0 * 7.0);
    }
}
