//! Colour editor drafts, code inputs and per-host cleanup.

use super::value::ColorAlphaMode;
use super::value::ColorValue;
use super::value::color_text_has_explicit_alpha;
use super::value::default_editor_color;
use crate::backend::lock_utils::MutexExt;
use crate::components::settings::editor_state;
use crate::components::ui::input::{InputEvent, InputState};
use gpui::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;

static COLOR_EDITOR_STATE: Mutex<Option<HashMap<String, ColorEditorState>>> = Mutex::new(None);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorEditorField {
    Value,
}

#[derive(Clone)]
pub(super) struct ColorEditorState {
    persisted_value: Option<String>,
    pub(super) draft: ColorValue,
    pub(super) is_clear: bool,
    pub(super) expanded: bool,
    /// Mirror of the color-code editor's real focus, kept so a persisted change
    /// made elsewhere cannot overwrite text the user is still editing.
    active_field: Option<ColorEditorField>,
    pub(super) value_text: String,
    dirty: bool,
    pub(super) invalid: bool,
    /// The host closed while this editor held a typed edit; the field's
    /// pending Blur commits it and then releases the editor.
    release_pending: bool,
}

pub(super) fn color_editor_key<T: 'static>(id_prefix: &str, cx: &Context<T>) -> String {
    format!("{:?}:{id_prefix}", cx.entity_id())
}

/// Reset only this editor's draft, retaining its expansion and input focus.
pub fn reset_color_editor_draft<T: 'static>(
    id_prefix: &str,
    persisted_value: Option<&str>,
    fallback: Option<&str>,
    mode: ColorAlphaMode,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let key = color_editor_key(id_prefix, cx);
    let color = persisted_value
        .and_then(|value| ColorValue::from_persisted(value, mode))
        .unwrap_or_else(|| default_editor_color(fallback, mode));
    with_color_editor_state(&key, |state| {
        state.persisted_value = persisted_value.map(str::to_string);
        state.draft = color;
        state.is_clear = persisted_value.is_none();
        state.dirty = false;
        state.invalid = false;
        refresh_color_editor_text(state);
    });
    sync_color_editor_input_text(&key, true, window, cx);
}

pub(super) fn color_editor_state(
    key: &str,
    persisted_value: Option<&str>,
    fallback: ColorValue,
    mode: ColorAlphaMode,
) -> ColorEditorState {
    let persisted_value = persisted_value.map(str::to_string);
    let mut guard = COLOR_EDITOR_STATE.lock_or_recover();
    let states = guard.get_or_insert_with(HashMap::new);
    let state = states.entry(key.to_string()).or_insert_with(|| {
        let color = persisted_value
            .as_deref()
            .and_then(|value| ColorValue::from_persisted(value, mode))
            .unwrap_or(fallback);
        ColorEditorState {
            persisted_value: persisted_value.clone(),
            draft: color,
            is_clear: persisted_value.is_none(),
            expanded: false,
            active_field: None,
            value_text: color.to_rgb_hex(),
            dirty: false,
            invalid: false,
            release_pending: false,
        }
    });

    if state.persisted_value != persisted_value && !state.dirty && state.active_field.is_none() {
        let color = persisted_value
            .as_deref()
            .and_then(|value| ColorValue::from_persisted(value, mode))
            .unwrap_or(fallback);
        state.persisted_value = persisted_value.clone();
        state.draft = color;
        state.is_clear = persisted_value.is_none();
        state.value_text = color.to_rgb_hex();
        state.invalid = false;
    }

    state.clone()
}

fn with_color_editor_state(key: &str, update: impl FnOnce(&mut ColorEditorState)) {
    let mut guard = COLOR_EDITOR_STATE.lock_or_recover();
    let Some(state) = guard.as_mut().and_then(|states| states.get_mut(key)) else {
        return;
    };
    update(state);
}

fn refresh_color_editor_text(state: &mut ColorEditorState) {
    state.value_text = state.draft.to_rgb_hex();
}

pub(super) fn toggle_color_editor(key: &str) {
    let mut collapsed_keys: Vec<String> = Vec::new();
    {
        let mut guard = COLOR_EDITOR_STATE.lock_or_recover();
        let Some(states) = guard.as_mut() else {
            return;
        };
        let should_expand = states
            .get(key)
            .map(|state| !state.expanded)
            .unwrap_or(false);
        if should_expand {
            let scope = key.rsplit_once(':').map(|(scope, _)| scope).unwrap_or(key);
            for (other_key, other) in states.iter_mut() {
                let other_scope = other_key
                    .rsplit_once(':')
                    .map(|(other_scope, _)| other_scope)
                    .unwrap_or(other_key);
                if other_key != key && other_scope == scope {
                    if other.expanded {
                        collapsed_keys.push(other_key.clone());
                    }
                    other.expanded = false;
                    other.active_field = None;
                    other.invalid = false;
                }
            }
        }
        if let Some(state) = states.get_mut(key) {
            if state.expanded && !should_expand {
                collapsed_keys.push(key.to_string());
            }
            state.expanded = should_expand;
            state.active_field = None;
            state.invalid = false;
            state.release_pending = false;
        }
    }

    for collapsed in collapsed_keys {
        release_color_editor_input(&collapsed);
    }
}

pub(super) fn set_color_editor_value(key: &str, value: ColorValue, is_clear: bool) {
    with_color_editor_state(key, |state| {
        state.draft = value;
        state.is_clear = is_clear;
        state.dirty = true;
        state.invalid = false;
        refresh_color_editor_text(state);
    });
}

pub(super) fn clear_color_editor(key: &str) {
    with_color_editor_state(key, |state| {
        state.is_clear = true;
        state.dirty = true;
        state.invalid = false;
    });
}

/// Returns `Some` only for a local value the user explicitly committed.
pub(super) fn commit_color_editor(key: &str, mode: ColorAlphaMode) -> Option<Option<String>> {
    let mut guard = COLOR_EDITOR_STATE.lock_or_recover();
    let state = guard.as_mut()?.get_mut(key)?;
    if !state.dirty {
        return None;
    }

    state.dirty = false;
    state.invalid = false;
    let value = (!state.is_clear).then(|| state.draft.to_hex(mode));
    if state.persisted_value == value {
        refresh_color_editor_text(state);
        return None;
    }
    state.persisted_value = value.clone();
    refresh_color_editor_text(state);
    Some(value)
}

thread_local! {
    static COLOR_EDITOR_INPUTS: RefCell<HashMap<String, ColorEditorInput>> =
        RefCell::new(HashMap::new());
}

struct ColorEditorInput {
    input: Entity<InputState>,
    /// Retained so the field keeps reporting focus/typing/commit back into the
    /// shared color-editor state; dropping it would silently stop the editor.
    _subscription: Subscription,
}

pub(super) fn color_editor_input(key: &str) -> Option<Entity<InputState>> {
    COLOR_EDITOR_INPUTS.with(|inputs| inputs.borrow().get(key).map(|entry| entry.input.clone()))
}

pub(super) fn release_color_editor_input(key: &str) {
    let removed = COLOR_EDITOR_INPUTS.with(|inputs| {
        let is_empty = inputs.borrow().is_empty();
        if is_empty {
            return None;
        }
        inputs.borrow_mut().remove(key)
    });
    drop(removed);
}

/// Release every colour editor's draft and input owned by `host`, so a
/// settings surface that closes with an editor still open leaves nothing behind.
///
/// With `keep_pending_edits`, an editor whose field holds a typed edit stays
/// alive (collapsed) until the Blur that closing causes has committed it; the
/// field then releases itself. A dropped host passes `false`: its field can no
/// longer report anything.
pub(crate) fn release_color_editors_for_host(host: EntityId, keep_pending_edits: bool) {
    let prefix = format!("{host:?}:");
    let mut kept = Vec::new();
    if let Some(states) = COLOR_EDITOR_STATE.lock_or_recover().as_mut() {
        states.retain(|key, state| {
            if !key.starts_with(&prefix) {
                return true;
            }
            let wait = keep_pending_edits
                && editor_state::color_release_waits_for_blur(state.dirty, state.invalid);
            if wait {
                state.release_pending = true;
                state.expanded = false;
                kept.push(key.clone());
            }
            wait
        });
    }
    let removed: Vec<_> = COLOR_EDITOR_INPUTS.with(|inputs| {
        inputs
            .borrow_mut()
            .extract_if(|key, _| key.starts_with(&prefix) && !kept.contains(key))
            .collect()
    });
    drop(removed);
}

/// Finish a release deferred by [`release_color_editors_for_host`] once the
/// field's Blur has been handled. Deferred so the subscription delivering the
/// event is not dropped while it runs.
fn finish_pending_release(key: &str, cx: &mut App) {
    let pending = COLOR_EDITOR_STATE
        .lock_or_recover()
        .as_ref()
        .and_then(|states| states.get(key))
        .is_some_and(|state| state.release_pending);
    if !pending {
        return;
    }
    let key = key.to_string();
    cx.defer(move |_| {
        let still_pending = {
            let mut guard = COLOR_EDITOR_STATE.lock_or_recover();
            let Some(states) = guard.as_mut() else {
                return;
            };
            let pending = states.get(&key).is_some_and(|state| state.release_pending);
            if pending {
                states.remove(&key);
            }
            pending
        };
        if still_pending {
            release_color_editor_input(&key);
        }
    });
}

fn color_editor_draft_text(key: &str) -> String {
    COLOR_EDITOR_STATE
        .lock_or_recover()
        .as_ref()
        .and_then(|states| states.get(key))
        .map(|state| state.value_text.clone())
        .unwrap_or_default()
}

/// Adopt `text` as the draft color. Returns whether it parsed; invalid text is
/// kept verbatim so the user can keep editing it.
fn apply_color_editor_text(key: &str, text: &str, mode: ColorAlphaMode) -> bool {
    let mut applied = false;
    with_color_editor_state(key, |state| {
        state.value_text = text.to_string();
        match ColorValue::from_text(text, mode) {
            Some(mut color) => {
                if mode.allows_alpha() && !color_text_has_explicit_alpha(text) {
                    color.alpha = state.draft.alpha;
                }
                state.draft = color;
                state.is_clear = false;
                state.dirty = true;
                state.invalid = false;
                applied = true;
            }
            None => state.invalid = !text.trim().is_empty(),
        }
    });
    applied
}

/// Push the canonical draft text back into the editor.
///
/// Skipped while the field owns focus unless `force` is set, so live spectrum
/// or preset changes never fight with in-progress typing.
pub(super) fn sync_color_editor_input_text<T: 'static>(
    key: &str,
    force: bool,
    window: &mut Window,
    cx: &mut Context<T>,
) {
    let Some(input) = color_editor_input(key) else {
        return;
    };
    let text = color_editor_draft_text(key);
    let (is_current, is_focused) = {
        let state = input.read(cx);
        (
            state.value() == text,
            state.focus_handle().is_focused(window),
        )
    };
    if is_current || (!force && is_focused) {
        return;
    }
    input.update(cx, |input, cx| {
        input.set_value(text, window, cx);
    });
}

pub(super) fn ensure_color_editor_input<T, F>(
    key: &str,
    mode: ColorAlphaMode,
    on_change: F,
    window: &mut Window,
    cx: &mut Context<T>,
) -> Entity<InputState>
where
    T: 'static,
    F: Fn(Option<String>, &mut Context<T>) + Clone + 'static,
{
    if let Some(existing) = color_editor_input(key) {
        return existing;
    }

    let seed = color_editor_draft_text(key);
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .with_placeholder("#RRGGBB or rgb(…)")
            .with_value(seed)
    });

    let event_key = key.to_string();
    let subscription = cx.subscribe_in(
        &input,
        window,
        move |_this, input, event: &InputEvent, window, cx| {
            let key = event_key.as_str();
            match event {
                InputEvent::Focus => {
                    with_color_editor_state(key, |state| {
                        state.active_field = Some(ColorEditorField::Value);
                        state.invalid = false;
                    });
                    cx.notify();
                }
                InputEvent::Change => {
                    let text = input.read(cx).value().to_string();
                    with_color_editor_state(key, |state| {
                        state.dirty |= state.value_text != text;
                        state.value_text = text;
                        state.invalid = false;
                    });
                    cx.notify();
                }
                InputEvent::PressEnter | InputEvent::Blur => {
                    let is_blur = matches!(event, InputEvent::Blur);
                    let text = input.read(cx).value().to_string();
                    let should_commit = COLOR_EDITOR_STATE
                        .lock_or_recover()
                        .as_ref()
                        .and_then(|states| states.get(key))
                        .is_some_and(|state| {
                            editor_state::color_input_should_commit(
                                is_blur,
                                state.dirty,
                                &state.value_text,
                                &text,
                            )
                        });
                    if is_blur && !should_commit {
                        with_color_editor_state(key, |state| state.active_field = None);
                        finish_pending_release(key, cx);
                        cx.notify();
                        return;
                    }
                    if apply_color_editor_text(key, &text, mode) {
                        if let Some(value) = commit_color_editor(key, mode) {
                            on_change(value, cx);
                        }
                    } else if is_blur {
                        with_color_editor_state(key, |state| {
                            editor_state::discard_invalid_color_input(
                                &mut state.dirty,
                                &mut state.invalid,
                            );
                            refresh_color_editor_text(state);
                        });
                    }
                    if is_blur {
                        with_color_editor_state(key, |state| state.active_field = None);
                    }
                    sync_color_editor_input_text(key, true, window, cx);
                    if is_blur {
                        finish_pending_release(key, cx);
                    }
                    cx.notify();
                }
            }
        },
    );

    COLOR_EDITOR_INPUTS.with(|inputs| {
        inputs.borrow_mut().insert(
            key.to_string(),
            ColorEditorInput {
                input: input.clone(),
                _subscription: subscription,
            },
        );
    });

    input
}
