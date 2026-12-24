//! Root view of the main window.
//!
//! Wraps the application view in the `EchoRoot` key context, which binds
//! Tab/Shift-Tab to focus traversal between tab stops, and samples renderer
//! statistics on every main-window draw.

use gpui::{
    AnyView, AnyWindowHandle, App, Context, FocusHandle, Global, InteractiveElement as _,
    IntoElement, KeyBinding, KeyDownEvent, ParentElement as _, Render, Styled, Window, actions,
    div,
};

actions!(echo_root, [Tab, TabPrev]);

const CONTEXT: &str = "EchoRoot";

/// Initialize Root key bindings (call once at startup)
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", Tab, Some(CONTEXT)),
        KeyBinding::new("shift-tab", TabPrev, Some(CONTEXT)),
    ]);
}

/// The window [`Root`] was built in. Every native window has the same root
/// type, so the main one cannot be told apart by it.
struct MainWindow(AnyWindowHandle);

impl Global for MainWindow {}

/// Raise the main window, for a dialog it draws on behalf of another window,
/// also when the tray has hidden it. Runs as its own task, because showing or
/// activating a window sends it messages that would re-enter an update.
pub fn bring_main_window_forward(cx: &mut App) {
    let Some(main_window) = cx.try_global::<MainWindow>().map(|main| main.0) else {
        return;
    };
    cx.spawn(async move |cx| {
        // Activation leaves a hidden window hidden.
        crate::utils::show_hidden_main_window();
        let _ = main_window.update(cx, |_, window, _| window.activate_window());
    })
    .detach();
}

/// Tab and Shift+Tab for a popout, whose window has no `EchoRoot` binding. Call
/// it from the window's root `on_key_down`; returns whether it took the key.
pub fn handle_popout_tab(event: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
    let modifiers = &event.keystroke.modifiers;
    if event.keystroke.key != "tab"
        || modifiers.control
        || modifiers.alt
        || modifiers.platform
        || modifiers.function
    {
        return false;
    }
    if modifiers.shift {
        window.focus_prev(cx);
    } else {
        window.focus_next(cx);
    }
    cx.stop_propagation();
    true
}

/// Move keyboard focus to the next or previous tab stop inside `scope`,
/// wrapping at its ends, so Tab stays in an open dialog instead of walking into
/// the window behind it. Focus stays put when `scope` has no tab stop.
pub fn cycle_focus_within(scope: &FocusHandle, forward: bool, window: &mut Window, cx: &mut App) {
    let start = window.focused(cx);
    let mut first_outside = None;
    loop {
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        if scope.contains_focused(window, cx) {
            return;
        }
        let current = window.focused(cx);
        // Back at the first stop outside: a full lap found none inside.
        if current.is_none() || current == first_outside {
            if let Some(start) = start {
                window.focus(&start, cx);
            }
            return;
        }
        if first_outside.is_none() {
            first_outside = current;
        }
    }
}

/// Root is the main window's top-level wrapper view.
///
/// It wraps the main application view and provides:
/// - Tab navigation between focusable elements
/// - A consistent container structure
/// - Per-draw renderer statistics sampling (it renders on every main-window draw)
pub struct Root {
    view: AnyView,
}

impl Root {
    /// Create a new Root wrapping the given view.
    pub fn new(view: impl Into<AnyView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.set_global(MainWindow(window.window_handle()));
        Self { view: view.into() }
    }

    /// Whether keyboard focus is already on a tab stop, i.e. the user is
    /// moving through controls with the keyboard. Tab from anywhere else (a
    /// chat canvas, a pane, an overlay's text field, nothing) must not pull
    /// focus onto a button, where typed text would no longer reach chat.
    fn navigating_tab_stops(window: &Window, cx: &App) -> bool {
        window.focused(cx).is_some_and(|focused| focused.tab_stop)
    }

    fn on_action_tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        if Self::navigating_tab_stops(window, cx) {
            window.focus_next(cx);
        } else {
            // Let the focused surface's own key handling see Tab.
            cx.propagate();
        }
    }

    fn on_action_tab_prev(&mut self, _: &TabPrev, window: &mut Window, cx: &mut Context<Self>) {
        if Self::navigating_tab_stops(window, cx) {
            window.focus_prev(cx);
        } else {
            cx.propagate();
        }
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::diagnostics::fps_profiler::record_main_window_renderer_statistics(window);
        div()
            .id("root")
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::on_action_tab))
            .on_action(cx.listener(Self::on_action_tab_prev))
            .relative()
            .size_full()
            .child(self.view.clone())
    }
}
