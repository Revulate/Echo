//! Advanced › Configuration: settings file actions and the import panel.

use super::*;
use crate::theme::tokens::FontSize;

pub(super) fn render_configuration_actions<T: 'static>(
    settings_path: std::path::PathBuf,
    ui: &mut SettingsPageUi,
    window: &mut Window,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let path_label = settings_path.display().to_string();
    let path_for_copy = path_label.clone();
    let path_for_open = settings_path.clone();
    let settings_dir = SETTINGS_DIR_PATH.clone();
    let settings_dir_label = settings_dir.display().to_string();
    let backups_dir = SETTINGS_BACKUPS_DIR_PATH.clone();
    let backups_dir_label = backups_dir.display().to_string();
    let stacked = ui.stacked;
    let files_disclosure = ui.disclosure("advanced-configuration-files", cx);
    let editor = settings_import_editor_snapshot();
    let import_disclosure = ui.disclosure("advanced-settings-import", cx);
    let summary = settings_import_summary(&editor);
    if !import_disclosure.is_expanded() && editor.draft.focused {
        SETTINGS_IMPORT_EDITOR.sync_and_snapshot(recovered_settings_import_editor, |editor| {
            editor.focused = false;
            false
        });
    }
    let escape_focus = import_disclosure.clone();
    let chatterino_import = super::super::chatterino_import::render_chatterino_import(ui, cx);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(SettingsMetrics::GROUP_GAP))
        .child(settings_group(
            "advanced-configuration",
            "Configuration",
            true,
            div()
                .flex()
                .flex_col()
                .child(setting_target(
                    SETTINGS_EXPORT,
                    crate::components::settings::widgets::setting_compact_row(
                        SETTINGS_EXPORT.id,
                        SETTINGS_EXPORT.label,
                        Some("Copy a settings snapshot with secrets removed."),
                        quiet_action_button(
                            SETTINGS_EXPORT.control_id,
                            "Export",
                            false,
                            cx,
                            |cx| {
                                match crate::backend::settings::export_settings_to_json() {
                                    Ok(json) => {
                                        cx.write_to_clipboard(ClipboardItem::new_string(json));
                                        set_settings_import_status(
                                            "Exported settings JSON and copied it to the clipboard"
                                                .to_string(),
                                            false,
                                        );
                                    }
                                    Err(error) => {
                                        set_settings_import_status(error, true);
                                    }
                                }
                                cx.notify();
                            },
                        )
                        .aria_label("Export settings JSON to clipboard"),
                        false,
                        None,
                        ui.stacked,
                    ),
                ))
                .child(settings_summary_disclosure(
                    "advanced-configuration-files",
                    "Settings files",
                    "Settings and backups",
                    &files_disclosure,
                    cx,
                    move |cx| {
                        div()
                            .w_full()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(setting_target(
                                SETTINGS_FILE,
                                crate::components::settings::widgets::settings_path_row(
                                    SETTINGS_FILE.id,
                                    SETTINGS_FILE.label,
                                    &path_label,
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap_2()
                                        .child(
                                            quiet_action_button(
                                                "configuration-copy-file-path",
                                                "Copy",
                                                false,
                                                cx,
                                                move |cx| {
                                                    cx.write_to_clipboard(
                                                        ClipboardItem::new_string(
                                                            path_for_copy.clone(),
                                                        ),
                                                    );
                                                    cx.notify();
                                                },
                                            )
                                            .aria_label("Copy settings file path"),
                                        )
                                        .child(
                                            quiet_action_button(
                                                "configuration-open-file",
                                                "Open",
                                                false,
                                                cx,
                                                move |cx| {
                                                    open_configuration_path(
                                                        path_for_open.clone(),
                                                        "Could not open settings file",
                                                    );
                                                    cx.notify();
                                                },
                                            )
                                            .aria_label("Open settings file"),
                                        ),
                                    stacked,
                                ),
                            ))
                            .child(crate::components::settings::widgets::settings_path_row(
                                "advanced-config-folder",
                                "Settings folder",
                                &settings_dir_label,
                                quiet_action_button(
                                    "configuration-open-folder",
                                    "Open",
                                    false,
                                    cx,
                                    move |cx| {
                                        open_configuration_path(
                                            settings_dir.clone(),
                                            "Could not open settings folder",
                                        );
                                        cx.notify();
                                    },
                                )
                                .aria_label("Open settings folder"),
                                stacked,
                            ))
                            .child(crate::components::settings::widgets::settings_path_row(
                                "advanced-backups-folder",
                                "Backups folder",
                                &backups_dir_label,
                                quiet_action_button(
                                    "configuration-open-backups",
                                    "Open",
                                    false,
                                    cx,
                                    move |cx| {
                                        if let Err(error) = std::fs::create_dir_all(&backups_dir) {
                                            backend::push_ui_action(
                                                backend::UiAction::ShowWarningToast {
                                                    message:
                                                        "Could not create settings backups folder"
                                                            .to_string(),
                                                    detail: Some(error.to_string()),
                                                },
                                            );
                                        } else {
                                            open_configuration_path(
                                                backups_dir.clone(),
                                                "Could not open settings backups folder",
                                            );
                                        }
                                        cx.notify();
                                    },
                                )
                                .aria_label("Open settings backups folder"),
                                stacked,
                            ))
                    },
                )),
        ))
        .child(render_backups_group(ui.stacked, cx))
        .child(render_watching_and_connection_group(ui.stacked, cx))
        .child(render_recent_messages_url_group(ui.stacked, window, cx))
        .child(settings_group(
            "advanced-import-settings",
            "Import settings JSON",
            false,
            setting_target(
                SETTINGS_IMPORT,
                settings_summary_disclosure(
                    "advanced-settings-import",
                    SETTINGS_IMPORT.label,
                    &summary,
                    &import_disclosure,
                    cx,
                    move |cx| {
                        div().w_full().min_w_0().child(render_settings_import_panel(
                            editor,
                            escape_focus,
                            window,
                            cx,
                        ))
                    },
                ),
            ),
        ))
        .child(chatterino_import)
}

fn set_settings_import_status(status: String, error: bool) {
    SETTINGS_IMPORT_EDITOR.sync_and_snapshot(recovered_settings_import_editor, |editor| {
        editor.status = Some(status);
        editor.status_is_error = error;
        false
    });
}

fn open_configuration_path(path: std::path::PathBuf, message: &'static str) {
    crate::utils::open_path(path, move |result| {
        if let Err(error) = result {
            backend::push_ui_action(backend::UiAction::ShowWarningToast {
                message: message.to_string(),
                detail: Some(error.to_string()),
            });
        }
    });
}

fn settings_import_summary(editor: &EditorSnapshot<SettingsImportEditor>) -> String {
    if editor.needs_review {
        "Needs review".to_string()
    } else if !editor.draft.json.trim().is_empty() {
        "Unsaved draft".to_string()
    } else if editor.draft.status_is_error {
        "Import/export failed; open for details".to_string()
    } else {
        editor
            .draft
            .status
            .clone()
            .unwrap_or_else(|| "Restore an Echo settings snapshot".to_string())
    }
}

fn render_settings_import_panel<T: 'static>(
    editor: EditorSnapshot<SettingsImportEditor>,
    escape_focus: crate::components::settings::widgets::SettingsDisclosureState,
    window: &mut Window,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let editor_generation = editor.generation;
    let editor_needs_review = editor.needs_review;
    let editor = editor.draft;
    let json_input = DraftInput::new(
        SETTINGS_IMPORT.control_id,
        &editor.json,
        "Paste an Echo settings JSON snapshot",
    )
    .label("Settings JSON snapshot")
    .monospace(true)
    .on_focus(|_cx| set_settings_import_focused(true))
    .on_blur(|_cx| set_settings_import_focused(false))
    .on_change(|text, _cx| {
        update_settings_import_editor(|editor| {
            editor.json = text;
            editor.status = None;
            editor.status_is_error = false;
        });
    })
    .on_escape(move |window, cx| {
        set_settings_import_focused(false);
        escape_focus.focus_trigger(window, cx);
    })
    .prepare(window, cx);
    let status_is_error = editor.status_is_error || editor_needs_review;

    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .text_size(px(FontSize::MD))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors::text_primary())
                .child("Settings snapshot"),
        )
        .child(json_input.render(cx))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(quiet_action_button(
                    "configuration-import-json",
                    "Import",
                    false,
                    cx,
                    move |cx| {
                        if let Some(editor) = prepare_settings_import(editor_generation) {
                            match crate::backend::settings::import_settings_from_json(&editor.json)
                            {
                                Ok(result) => {
                                    super::super::reset_migrated_editor_drafts_after_settings_replace();
                                    let mut message = result
                                        .backup_path
                                        .map(|path| {
                                            format!(
                                                "Imported settings; previous file backed up to {}",
                                                path.display()
                                            )
                                        })
                                        .unwrap_or_else(|| "Imported settings".to_string());
                                    if !result.skipped_launch_settings.is_empty() {
                                        message.push_str(&format!(
                                        ". For safety these sensitive settings were not imported \
                                         and keep their current values: {}",
                                        result.skipped_launch_settings.join(", ")
                                    ));
                                    }
                                    SETTINGS_IMPORT_EDITOR.replace_from_authority(
                                        SettingsImportEditor {
                                            status: Some(message),
                                            ..SettingsImportEditor::default()
                                        },
                                    );
                                }
                                Err(error) => {
                                    update_settings_import_editor(|editor| {
                                        editor.status = Some(error);
                                        editor.status_is_error = true;
                                    });
                                }
                            }
                        }
                        cx.notify();
                    },
                ))
                .child(quiet_action_button(
                    "configuration-clear-json",
                    "Clear",
                    false,
                    cx,
                    |cx| {
                        SETTINGS_IMPORT_EDITOR
                            .replace_from_authority(SettingsImportEditor::default());
                        cx.notify();
                    },
                ))
                .when_some(editor.status, |row, status| {
                    row.child(
                        div()
                            .text_size(px(FontSize::SM))
                            .text_color(if status_is_error {
                                colors::signal_red()
                            } else {
                                colors::text_muted()
                            })
                            .child(status),
                    )
                }),
        )
}

fn set_settings_import_focused(focused: bool) {
    SETTINGS_IMPORT_EDITOR.sync_and_snapshot(recovered_settings_import_editor, |editor| {
        editor.focused = focused;
        false
    });
}

fn recovered_settings_import_editor(_previous: &SettingsImportEditor) -> SettingsImportEditor {
    SettingsImportEditor {
        status: Some(
            "Settings import draft was reset after an internal editor error. Paste or export JSON again before importing."
                .to_string(),
        ),
        status_is_error: true,
        ..SettingsImportEditor::default()
    }
}

pub(super) fn settings_import_editor_snapshot() -> EditorSnapshot<SettingsImportEditor> {
    SETTINGS_IMPORT_EDITOR.snapshot_or_reset(recovered_settings_import_editor)
}

fn prepare_settings_import(expected_generation: u64) -> Option<SettingsImportEditor> {
    SETTINGS_IMPORT_EDITOR.prepare_ready(expected_generation, recovered_settings_import_editor)
}

pub(super) fn update_settings_import_editor(
    update: impl FnOnce(&mut SettingsImportEditor),
) -> bool {
    matches!(
        SETTINGS_IMPORT_EDITOR.apply_user_edit(recovered_settings_import_editor, update),
        crate::components::settings::editor_state::EditorEditResult::Applied
    )
}

pub(crate) fn reset_settings_import_editor_after_settings_replace() {
    SETTINGS_IMPORT_EDITOR.replace_from_authority(SettingsImportEditor {
        status: Some("Settings import draft reset after settings were replaced".to_string()),
        ..SettingsImportEditor::default()
    });
}

static BACKUPS_STATUS: LazyLock<std::sync::Mutex<Option<(String, bool)>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

static RECENT_MESSAGES_URL_DRAFT: LazyLock<std::sync::Mutex<Option<String>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

fn set_backups_status(msg: String, is_error: bool) {
    if let Ok(mut guard) = BACKUPS_STATUS.lock() {
        *guard = Some((msg, is_error));
    }
}

fn render_backups_group<T: 'static>(
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let backups = crate::backend::settings::list_settings_backups();
    let status = BACKUPS_STATUS.lock().ok().and_then(|g| g.clone());
    let mut rows = div().w_full().flex().flex_col().gap_1();

    if backups.is_empty() {
        rows = rows.child(
            div()
                .text_size(px(FontSize::SM))
                .text_color(colors::text_muted())
                .child("No backups found yet. Backups are created automatically before imports or manually here."),
        );
    } else {
        for backup in backups.into_iter().take(12) {
            let filename_display = backup.filename.clone();
            let filename_for_restore = backup.filename.clone();
            let kb = (backup.size_bytes + 1023) / 1024;
            rows = rows.child(
                div()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(Radii::sm())
                    .bg(colors::bg_surface())
                    .border_1()
                    .border_color(colors::border())
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(FontSize::SM))
                                    .font_family(
                                        echo_chat_render::text_run_intern::mono_font_family(),
                                    )
                                    .text_color(colors::text_primary())
                                    .truncate()
                                    .child(filename_display),
                            )
                            .child(
                                div()
                                    .text_size(px(FontSize::SM))
                                    .text_color(colors::text_muted())
                                    .child(format!("{kb} KB")),
                            ),
                    )
                    .child(quiet_action_button(
                        format!("restore-backup-{}", backup.filename),
                        "Restore",
                        false,
                        cx,
                        move |cx| {
                            match crate::backend::settings::restore_settings_backup(
                                &filename_for_restore,
                            ) {
                                Ok(_) => {
                                    set_backups_status(
                                        format!("Restored backup {filename_for_restore}"),
                                        false,
                                    );
                                }
                                Err(err) => set_backups_status(err, true),
                            }
                            cx.notify();
                        },
                    )),
            );
        }
    }

    settings_group(
        "advanced-settings-backups",
        "Backups",
        false,
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(crate::components::settings::widgets::setting_compact_row(
                "advanced-create-backup",
                "Create settings backup",
                Some("Save a timestamped snapshot into your settings-backups folder."),
                quiet_action_button("create-manual-backup", "Create backup", false, cx, |cx| {
                    match crate::backend::settings::create_manual_settings_backup() {
                        Ok(path) => {
                            let name = path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("backup");
                            set_backups_status(format!("Created backup {name}"), false);
                        }
                        Err(err) => set_backups_status(err, true),
                    }
                    cx.notify();
                }),
                false,
                None,
                stacked,
            ))
            .when_some(status, |col, (msg, is_error)| {
                col.child(
                    div()
                        .text_size(px(FontSize::SM))
                        .text_color(if is_error {
                            colors::signal_red()
                        } else {
                            colors::accent_text()
                        })
                        .child(msg),
                )
            })
            .child(rows),
    )
}

fn render_watching_and_connection_group<T: 'static>(
    stacked: bool,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let defaults = settings_defaults();
    let detach_secs = crate::backend::settings::get_watching_detach_timeout_secs();
    let bot_limits = crate::backend::settings::get_use_bot_limits_join();
    let watching_error = crate::backend::browser_watching::integration_error();
    let watching_active = crate::backend::browser_watching::current_channel();

    let detach_presets: &[(u32, &str)] = &[
        (0, "Off"),
        (300, "5m"),
        (900, "15m"),
        (1800, "30m"),
        (3600, "60m"),
    ];
    let detach_options: Vec<SelectOption> = detach_presets
        .iter()
        .map(|(secs, label)| SelectOption::new(secs.to_string(), *label))
        .collect();
    let detach_modified = detach_secs != defaults.watching_detach_timeout_secs;

    settings_group(
        "advanced-watching-connection",
        "Browser watching & IRC connection",
        false,
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(crate::components::settings::widgets::setting_compact_row(
                "advanced-watching-register",
                "Browser extension native host",
                Some(
                    "Register Echo's native-messaging proxy for Chrome, Edge, Brave, Vivaldi, Firefox, and Zen Browser.",
                ),
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(quiet_action_button(
                        "watching-reregister-host",
                        "Register now",
                        false,
                        cx,
                        |cx| {
                            match crate::backend::browser_watching::register_native_host_now() {
                                Ok(()) => {
                                    backend::push_ui_action(backend::UiAction::ShowSuccessToast {
                                        message: "Registered browser extension host".to_string(),
                                        detail: None,
                                    });
                                }
                                Err(err) => {
                                    backend::push_ui_action(backend::UiAction::ShowWarningToast {
                                        message: "Browser host registration failed".to_string(),
                                        detail: Some(err),
                                    });
                                }
                            }
                            cx.notify();
                        },
                    ))
                    .when(watching_active.is_some(), |row| {
                        row.child(quiet_action_button(
                            "watching-reset-channel",
                            "Reset /watching",
                            false,
                            cx,
                            |cx| {
                                crate::backend::browser_watching::reset_watching_channel();
                                cx.notify();
                            },
                        ))
                    }),
                false,
                None,
                stacked,
            ))
            .when_some(watching_error, |col, err| {
                col.child(
                    div()
                        .text_size(px(FontSize::SM))
                        .text_color(colors::signal_red())
                        .child(format!("Registration error: {err}")),
                )
            })
            .child(crate::components::settings::widgets::setting_row_with_enabled(
                "advanced-watching-detach-timeout",
                "Auto-detach /watching after inactivity",
                Some("Automatically clear the /watching split if no browser update arrives."),
                select_buttons(
                    "watching-detach",
                    &detach_options,
                    &detach_secs.to_string(),
                    cx,
                    |value, cx| {
                        if let Ok(secs) = value.parse() {
                            crate::backend::settings::set_watching_detach_timeout_secs(secs);
                            cx.notify();
                        }
                    },
                ),
                detach_modified,
                detach_modified.then(|| {
                    let value = defaults.watching_detach_timeout_secs;
                    setting_reset(
                        "reset-watching-detach-timeout",
                        "Auto-detach /watching after inactivity",
                        cx,
                        move |cx| {
                            crate::backend::settings::set_watching_detach_timeout_secs(value);
                            cx.notify();
                        },
                    )
                }),
                stacked,
                crate::components::settings::widgets::SettingsMetrics::ROW_CONTROL_WIDTH,
                // The five choices take their own line where the row is narrow.
                !stacked,
                true,
            ))
            .child(crate::components::settings::widgets::setting_compact_row(
                "advanced-bot-join-limits",
                "Use verified-bot IRC JOIN limits",
                Some(
                    "Raise the IRC JOIN pacing window from 15/10s to 2000/10s for Twitch verified bot accounts.",
                ),
                labelled_toggle(
                    "use-bot-limits-join",
                    "Use verified-bot IRC JOIN limits",
                    bot_limits,
                    cx,
                    |enabled, cx| {
                        crate::backend::settings::set_use_bot_limits_join(enabled);
                        cx.notify();
                    },
                ),
                bot_limits != defaults.use_bot_limits_join,
                (bot_limits != defaults.use_bot_limits_join).then(|| {
                    let value = defaults.use_bot_limits_join;
                    setting_reset(
                        "reset-bot-join-limits",
                        "Use verified-bot IRC JOIN limits",
                        cx,
                        move |cx| {
                            crate::backend::settings::set_use_bot_limits_join(value);
                            cx.notify();
                        },
                    )
                }),
                stacked,
            )),
    )
}

fn render_recent_messages_url_group<T: 'static>(
    stacked: bool,
    window: &mut Window,
    cx: &mut Context<T>,
) -> impl IntoElement + use<T> {
    let enabled = crate::backend::settings::get_load_recent_messages();
    let saved = crate::backend::settings::get_recent_messages_url();
    let draft = RECENT_MESSAGES_URL_DRAFT
        .lock()
        .ok()
        .and_then(|g| g.clone())
        .unwrap_or_else(|| saved.clone());
    let modified = !saved.is_empty();

    let url_input = DraftInput::new(
        "advanced-recent-messages-url",
        &draft,
        "Default: https://logs.zonian.dev/api/v2/recent-messages",
    )
    .label("Custom recent-messages API URL")
    .monospace(true)
    .on_change(|text, _cx| {
        if let Ok(mut guard) = RECENT_MESSAGES_URL_DRAFT.lock() {
            *guard = Some(text);
        }
    })
    .on_enter(|cx| {
        let value = RECENT_MESSAGES_URL_DRAFT
            .lock()
            .ok()
            .and_then(|mut g| g.take())
            .unwrap_or_default();
        crate::backend::settings::set_recent_messages_url(value);
        cx.notify();
    })
    .prepare(window, cx);

    let draft_for_save = draft.clone();

    settings_group(
        "advanced-recent-messages-api",
        "Recent messages",
        true,
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap_2()
            .child(crate::components::settings::widgets::setting_toggle_row(
                LOAD_RECENT_MESSAGES,
                enabled,
                settings_defaults().load_recent_messages,
                "Ask a history service for the messages sent before you joined. It learns which channels you open. Off, chat fills only from messages Echo saved itself.",
                stacked,
                cx,
                crate::backend::settings::set_load_recent_messages,
            ))
            .child(
                div()
                    .text_size(px(FontSize::SM))
                    .text_color(if enabled {
                        colors::text_secondary()
                    } else {
                        colors::text_muted()
                    })
                    .child("Base URL of the history service. Leave empty for the default, Zonian with Robotty as its fallback. When a custom service can't be reached, Echo asks the default ones instead."),
            )
            .child(url_input.render(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(stacked, |row| row.flex_wrap())
                    .child(quiet_action_button(
                        "save-recent-messages-url",
                        "Save URL",
                        false,
                        cx,
                        move |cx| {
                            crate::backend::settings::set_recent_messages_url(
                                draft_for_save.clone(),
                            );
                            if let Ok(mut guard) = RECENT_MESSAGES_URL_DRAFT.lock() {
                                *guard = None;
                            }
                            cx.notify();
                        },
                    ))
                    .when(modified, |row| {
                        row.child(quiet_action_button(
                            "reset-recent-messages-url",
                            "Reset to default",
                            false,
                            cx,
                            |cx| {
                                crate::backend::settings::set_recent_messages_url(String::new());
                                if let Ok(mut guard) = RECENT_MESSAGES_URL_DRAFT.lock() {
                                    *guard = None;
                                }
                                cx.notify();
                            },
                        ))
                    }),
            ),
    )
}

#[cfg(test)]
mod settings_import_editor_tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn import_summary_distinguishes_recovery_drafts_and_failure() {
        let mut snapshot = EditorSnapshot {
            draft: SettingsImportEditor::default(),
            generation: 0,
            needs_review: false,
        };
        assert_eq!(
            settings_import_summary(&snapshot),
            "Restore an Echo settings snapshot"
        );
        snapshot.draft.json = "{ partial".to_string();
        assert_eq!(settings_import_summary(&snapshot), "Unsaved draft");
        snapshot.needs_review = true;
        assert_eq!(settings_import_summary(&snapshot), "Needs review");
        snapshot.needs_review = false;
        snapshot.draft.json.clear();
        snapshot.draft.status_is_error = true;
        snapshot.draft.status = Some("private error details".to_string());
        assert_eq!(
            settings_import_summary(&snapshot),
            "Import/export failed; open for details"
        );
    }

    #[test]
    fn recovery_discards_unsaved_json_and_focus() {
        let previous = SettingsImportEditor {
            json: "{ partial".to_string(),
            status: Some("old".to_string()),
            status_is_error: false,
            focused: true,
        };

        let recovered = recovered_settings_import_editor(&previous);
        assert!(recovered.json.is_empty());
        assert!(!recovered.focused);
        assert!(recovered.status_is_error);
        assert!(recovered.status.is_some());
    }

    #[test]
    fn general_editor_baseline_restores_every_authoritative_value() {
        let editor = player_paths_editor_from_values(
            "browser".to_string(),
            "player".to_string(),
            "streamlink".to_string(),
            "720p".to_string(),
            "--player mpv".to_string(),
        );

        assert_eq!(editor.browser_path, "browser");
        assert_eq!(editor.custom_player_path, "player");
        assert_eq!(editor.streamlink_path, "streamlink");
        assert_eq!(editor.streamlink_custom_quality, "720p");
        assert_eq!(editor.streamlink_extra_args, "--player mpv");
        assert!(editor.focused.is_none());
    }
}
