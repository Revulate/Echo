//! Window utility functions

use crate::backend::lock_utils::MutexExt;
use gpui::{
    App, Bounds, DisplayId, Pixels, PlatformDisplay, Point, Size, Window, WindowId, point, px,
};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Track last click time for double-click detection (milliseconds since epoch)
static LAST_CLICK_TIME: AtomicU64 = AtomicU64::new(0);

/// Track whether a drag operation is pending (waiting for mouse move)
static DRAG_PENDING: AtomicBool = AtomicBool::new(false);

/// The display currently hosting Echo's main workspace. GPUI updates a
/// window's display association as it crosses monitors; the main render path
/// refreshes this cache so secondary-window requests can resolve placement
/// even when they are dispatched from inside that window's update stack.
static MAIN_DISPLAY_ID: AtomicU64 = AtomicU64::new(0);
static MAIN_DISPLAY_KNOWN: AtomicBool = AtomicBool::new(false);

/// A preferred overlay size fitted inside one application viewport.
#[derive(Clone, Copy, Debug)]
pub struct FittedOverlaySize {
    pub width: f32,
    pub height: f32,
    pub margin_x: f32,
    pub margin_y: f32,
}

/// Fit a tooltip, menu, alert, or modal inside the owning application window.
/// Margins shrink only when the viewport itself is smaller than the normal
/// inset, preserving some usable content even during extreme window resizing.
pub fn fit_overlay_to_viewport(
    viewport: Size<Pixels>,
    preferred_width: f32,
    preferred_height: f32,
    margin: f32,
) -> FittedOverlaySize {
    let viewport_width = f32::from(viewport.width).max(0.0);
    let viewport_height = f32::from(viewport.height).max(0.0);
    let margin_x = margin.max(0.0).min(viewport_width * 0.1);
    let margin_y = margin.max(0.0).min(viewport_height * 0.1);

    FittedOverlaySize {
        width: preferred_width
            .max(0.0)
            .min((viewport_width - margin_x * 2.0).max(0.0)),
        height: preferred_height
            .max(0.0)
            .min((viewport_height - margin_y * 2.0).max(0.0)),
        margin_x,
        margin_y,
    }
}

/// Clamp one overlay axis so both its leading and trailing edge remain inside
/// the viewport. Callers should first fit the size with
/// [`fit_overlay_to_viewport`] when the preferred surface can exceed the window.
pub fn clamp_overlay_axis(
    requested_position: f32,
    fitted_size: f32,
    viewport_size: f32,
    margin: f32,
) -> f32 {
    let viewport_size = viewport_size.max(0.0);
    let margin = margin.max(0.0).min(viewport_size / 2.0);
    let minimum = margin;
    let maximum = (viewport_size - fitted_size.max(0.0) - margin).max(minimum);
    requested_position.clamp(minimum, maximum)
}

thread_local! {
    /// Main-window bounds and scale factor at the last successful display
    /// lookup. GPUI re-resolves a window's display only on a bounds change, so
    /// an unchanged key means the display is unchanged too.
    static MAIN_DISPLAY_KEY: Cell<Option<(Bounds<Pixels>, f32)>> = const { Cell::new(None) };
}

/// Snapshot the main Echo window's current display for subsequent native
/// popup creation. This must be called only from the main workspace render.
///
/// `Window::display` enumerates every monitor on Windows, so the lookup runs
/// only when the window's bounds or scale factor change.
pub fn remember_main_window_display(window: &Window, cx: &App) {
    remember_main_window_handle(window);
    let key = (window.bounds(), window.scale_factor());
    if MAIN_DISPLAY_KEY.with(Cell::get) == Some(key) {
        return;
    }
    let Some(display) = window.display(cx) else {
        return;
    };
    MAIN_DISPLAY_ID.store(u64::from(display.id()), Ordering::Release);
    MAIN_DISPLAY_KNOWN.store(true, Ordering::Release);
    MAIN_DISPLAY_KEY.with(|cached| cached.set(Some(key)));
}

/// Resolve a native popup to Echo's current monitor.
///
/// A saved position is retained only while the window center is still on the
/// same display as the main workspace. This both honors useful geometry and
/// repairs old primary-monitor fallbacks or stale coordinates after a monitor
/// layout change. New/off-monitor windows are centered in the display's usable
/// area rather than the system-wide primary display.
pub fn popup_window_placement(
    saved_position: Option<(f32, f32)>,
    window_size: Size<Pixels>,
    cx: &App,
) -> (Bounds<Pixels>, Option<DisplayId>) {
    let remembered_display = MAIN_DISPLAY_KNOWN
        .load(Ordering::Acquire)
        .then(|| DisplayId::new(MAIN_DISPLAY_ID.load(Ordering::Acquire)))
        .and_then(|display_id| cx.find_display(display_id));
    let display = remembered_display.or_else(|| cx.primary_display());
    let display_id = display.as_ref().map(|display| display.id());
    let saved_bounds = saved_position.map(|(x, y)| Bounds::new(point(px(x), px(y)), window_size));

    let bounds = match (saved_bounds, display) {
        (saved, Some(display)) => {
            let visible = display.visible_bounds();
            let origin = saved
                .filter(|saved| visible.contains(&saved.center()))
                .map(|saved| saved.origin);
            fit_into_visible(origin, window_size, visible)
        }
        (Some(saved), None) => saved,
        (None, None) => Bounds::new(point(px(0.0), px(0.0)), window_size),
    };

    (bounds, display_id)
}

/// Place a window the user puts wherever they like, such as the stream overlay
/// over a game. It returns to its saved position on whichever display holds
/// it; without one, or when that display is gone, it opens like any popup.
pub fn free_window_placement(
    saved_position: Option<(f32, f32)>,
    window_size: Size<Pixels>,
    cx: &App,
) -> (Bounds<Pixels>, Option<DisplayId>) {
    let saved = saved_position.and_then(|(x, y)| {
        let saved = Bounds::new(point(px(x), px(y)), window_size);
        Some((saved.origin, display_holding(&saved, cx)?))
    });
    match saved {
        Some((origin, display)) => (
            fit_into_visible(Some(origin), window_size, display.visible_bounds()),
            Some(display.id()),
        ),
        None => popup_window_placement(None, window_size, cx),
    }
}

/// The connected display that contains the center of `bounds`.
fn display_holding(bounds: &Bounds<Pixels>, cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    cx.displays()
        .into_iter()
        .find(|display| display.bounds().contains(&bounds.center()))
}

/// Resolve the initial main-window restore bounds, and the display to open the
/// window on, against the displays that exist now. A saved rectangle remains on
/// the display containing its center; a stale or disconnected-monitor origin
/// falls back to the current primary display. In either case, fit the requested
/// rectangle into the display's usable area so a taskbar or changed monitor
/// topology cannot hide it.
///
/// Pass the display on with the bounds: GPUI checks them against the primary
/// display when it is given none, and drops those that are elsewhere.
///
/// This is intentionally startup-only. During normal use GPUI owns placement,
/// and the windowed rectangle is persisted from the live `window_bounds()`.
pub fn main_window_restore_bounds(
    saved_position: Option<(f32, f32)>,
    window_size: Size<Pixels>,
    cx: &App,
) -> (Bounds<Pixels>, Option<DisplayId>) {
    let saved_bounds = saved_position.map(|(x, y)| Bounds::new(point(px(x), px(y)), window_size));
    restore_on_displays(
        saved_bounds,
        window_size,
        cx.displays(),
        cx.primary_display(),
    )
    .unwrap_or_else(|| {
        let bounds = saved_bounds.unwrap_or_else(|| Bounds::centered(None, window_size, cx));
        (bounds, None)
    })
}

/// [`main_window_restore_bounds`] for the given displays; `None` without any.
fn restore_on_displays(
    saved: Option<Bounds<Pixels>>,
    window_size: Size<Pixels>,
    displays: Vec<Rc<dyn PlatformDisplay>>,
    primary: Option<Rc<dyn PlatformDisplay>>,
) -> Option<(Bounds<Pixels>, Option<DisplayId>)> {
    let on_saved_display = saved.and_then(|saved| {
        let display = displays
            .into_iter()
            .find(|display| display.bounds().contains(&saved.center()))?;
        Some((Some(saved.origin), display))
    });
    let (origin, display) = on_saved_display.or_else(|| Some((None, primary?)))?;
    Some((
        fit_into_visible(origin, window_size, display.visible_bounds()),
        Some(display.id()),
    ))
}

/// Shrink `window_size` to fit `visible`, place it at `origin` (or centered),
/// and clamp it inside `visible`.
fn fit_into_visible(
    origin: Option<Point<Pixels>>,
    window_size: Size<Pixels>,
    visible: Bounds<Pixels>,
) -> Bounds<Pixels> {
    let fitted_size = Size {
        width: px(f32::from(window_size.width).min(f32::from(visible.size.width))),
        height: px(f32::from(window_size.height).min(f32::from(visible.size.height))),
    };
    let requested = origin
        .map(|origin| Bounds::new(origin, fitted_size))
        .unwrap_or_else(|| Bounds::centered_at(visible.center(), fitted_size));
    let min_x = f32::from(visible.origin.x);
    let min_y = f32::from(visible.origin.y);
    let max_x = min_x + f32::from(visible.size.width) - f32::from(fitted_size.width);
    let max_y = min_y + f32::from(visible.size.height) - f32::from(fitted_size.height);

    Bounds::new(
        point(
            px(f32::from(requested.origin.x).clamp(min_x, max_x)),
            px(f32::from(requested.origin.y).clamp(min_y, max_y)),
        ),
        fitted_size,
    )
}

/// Handle a titlebar click. Returns true if this was a double-click (maximize/restore should happen).
/// If it returns false, caller should set up to start a drag on mouse move.
pub fn handle_titlebar_click() -> bool {
    let now = crate::utils::unix_now_ms();
    let last = LAST_CLICK_TIME.swap(now, Ordering::SeqCst);

    if last > 0 && now - last < 400 {
        LAST_CLICK_TIME.store(0, Ordering::SeqCst);
        DRAG_PENDING.store(false, Ordering::SeqCst);
        true
    } else {
        DRAG_PENDING.store(true, Ordering::SeqCst);
        false
    }
}

/// Arm a custom titlebar drag without applying main-window double-click
/// maximize behavior. This is used by compact borderless utility windows.
pub fn arm_window_drag() {
    DRAG_PENDING.store(true, Ordering::SeqCst);
}

/// Check if a drag is pending and should be started (call this on mouse move)
pub fn should_start_drag() -> bool {
    DRAG_PENDING.swap(false, Ordering::SeqCst)
}

/// Cancel any pending drag (call on mouse up without movement)
pub fn cancel_pending_drag() {
    DRAG_PENDING.store(false, Ordering::SeqCst);
}

#[cfg(target_os = "windows")]
static MAIN_WINDOW_HWND: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(target_os = "windows")]
fn window_hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => Some(windows::Win32::Foundation::HWND(
            win32.hwnd.get() as *mut core::ffi::c_void
        )),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn remember_main_window_handle(window: &Window) {
    if let Some(hwnd) = window_hwnd(window) {
        MAIN_WINDOW_HWND.store(hwnd.0 as usize, Ordering::Relaxed);
    }
}

/// Show the main window if the tray has hidden it. The tray sees the window
/// appear and drops its own hidden flag. Windows calls into the window while it
/// is being shown, so never call this from inside a GPUI update.
#[cfg(target_os = "windows")]
pub(crate) fn show_hidden_main_window() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, ShowWindow,
    };

    let raw = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    // SAFETY: these calls accept any HWND, including a stale one, and this runs on the window's UI thread.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            let command = if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            };
            let _ = ShowWindow(hwnd, command);
        }
    }
}

/// Only the Windows tray hides the main window.
#[cfg(not(target_os = "windows"))]
pub(crate) fn show_hidden_main_window() {}

/// Keep `window` above other windows, or release it. Returns whether the
/// platform applied the change.
#[cfg(target_os = "windows")]
pub(crate) fn apply_main_window_always_on_top(window: &Window, enabled: bool) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
    };

    let Some(hwnd) = window_hwnd(window) else {
        return false;
    };

    let insert_after = if enabled {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };

    // SAFETY: `hwnd` is this process's live main window handle, and SetWindowPos only changes its z-order flags.
    unsafe {
        SetWindowPos(
            hwnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
        .is_ok()
    }
}

/// Neither Wayland nor GPUI can keep a window above others; KWin can.
#[cfg(target_os = "linux")]
pub(crate) fn apply_main_window_always_on_top(_window: &Window, enabled: bool) -> bool {
    crate::utils::kwin::set_main_window_keep_above(enabled);
    true
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub(crate) fn apply_main_window_always_on_top(_window: &Window, _enabled: bool) -> bool {
    false
}

#[cfg(not(target_os = "windows"))]
fn remember_main_window_handle(_window: &Window) {}

/// GPUI ids of the Echo windows that are active right now. Every native
/// window reports its activation changes here (see `NativeWindowRoot`).
static ACTIVE_WINDOWS: Mutex<Vec<WindowId>> = Mutex::new(Vec::new());

/// Record whether one Echo window is active; a closed window reports `false`.
pub fn record_window_activation(window_id: WindowId, active: bool) {
    let mut active_windows = ACTIVE_WINDOWS.lock_or_recover();
    active_windows.retain(|id| *id != window_id);
    if active {
        active_windows.push(window_id);
    }
}

/// Whether any Echo window is the foreground window, or `None` when the
/// platform cannot tell.
#[cfg(target_os = "windows")]
pub fn echo_window_is_foreground() -> Option<bool> {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    let mut process_id = 0u32;
    // SAFETY: GetForegroundWindow has no preconditions; the handle is null-checked before use.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return Some(false);
        }
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
    }
    Some(process_id == std::process::id())
}

/// Wayland has no foreground-window query, so this answers from GPUI's own
/// activation reports for Echo's windows.
#[cfg(not(target_os = "windows"))]
pub fn echo_window_is_foreground() -> Option<bool> {
    Some(any_echo_window_is_active())
}

/// Whether an Echo window is active, going by the reports above. Unlike
/// `echo_window_is_foreground` on Windows, a native dialog does not count.
pub(crate) fn any_echo_window_is_active() -> bool {
    !ACTIVE_WINDOWS.lock_or_recover().is_empty()
}

/// Flash the main window's taskbar button until Echo is focused again.
#[cfg(target_os = "windows")]
pub fn flash_main_window_taskbar() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        FLASHW_TIMERNOFG, FLASHW_TRAY, FLASHWINFO, FlashWindowEx,
    };

    let raw = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    let info = FLASHWINFO {
        cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
        hwnd: HWND(raw as *mut core::ffi::c_void),
        dwFlags: FLASHW_TRAY | FLASHW_TIMERNOFG,
        uCount: 0,
        dwTimeout: 0,
    };
    // SAFETY: `info` is a fully initialized FLASHWINFO with cbSize set.
    unsafe {
        let _ = FlashWindowEx(&info);
    }
}

/// KWin flags the main window in the task manager until it is activated.
#[cfg(target_os = "linux")]
pub fn flash_main_window_taskbar() {
    crate::utils::kwin::demand_main_window_attention();
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn flash_main_window_taskbar() {}

/// A window's rectangle: left, top, right and bottom.
#[cfg(any(target_os = "windows", test))]
type Edges = [i32; 4];

/// The frame to ask GPUI for so that a window comes back at `outer`, the
/// rectangle Windows keeps for it.
///
/// GPUI places a window by its visible frame and puts the resize border
/// outside of it, on every side but the top: `side` pixels from the client
/// area, of which `line` are drawn. It reads the frame of a window that cannot
/// be resized, such as the stream overlay, back with that border counted in,
/// so such a window would grow by it each time it is reopened.
#[cfg(any(target_os = "windows", test))]
fn frame_to_reopen(outer: Edges, side: i32, line: i32) -> Option<Edges> {
    let border = (side - line).max(0);
    let [left, top, right, bottom] = outer;
    let frame = [left + border, top, right - border, bottom - border];
    (frame[0] < frame[2] && frame[1] < frame[3]).then_some(frame)
}

/// Where to reopen `window`, in logical pixels: its place while neither
/// maximized nor snapped to a part of the screen. `None` when GPUI's own
/// bounds are the ones to use.
#[cfg(target_os = "windows")]
fn window_reopen_bounds(window: &gpui::Window) -> Option<(f32, f32, f32, f32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{
        DWMWA_VISIBLE_FRAME_BORDER_THICKNESS, DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetClientRect, GetWindowLongW, GetWindowPlacement, GetWindowRect, IsIconic,
        WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
    };

    if window.is_maximized() || window.is_fullscreen() {
        return None;
    }
    let hwnd = window_hwnd(window)?;
    let scale = window.scale_factor().max(0.5);
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let mut current = RECT::default();
    let mut client = RECT::default();
    let mut frame_line = 0u32;
    let mut monitor = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: `hwnd` is a live window handle and every out-pointer is valid
    // for the size passed or set with it.
    let is_tool_window = unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        GetWindowPlacement(hwnd, &mut placement).ok()?;
        GetWindowRect(hwnd, &mut current).ok()?;
        GetClientRect(hwnd, &mut client).ok()?;
        // Windows 10 does not know this attribute. GPUI takes the line for one
        // pixel there too.
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_VISIBLE_FRAME_BORDER_THICKNESS,
            (&raw mut frame_line).cast(),
            std::mem::size_of_val(&frame_line) as u32,
        )
        .is_err()
        {
            frame_line = 1;
        }
        GetMonitorInfoW(
            MonitorFromRect(&placement.rcNormalPosition, MONITOR_DEFAULTTONEAREST),
            &mut monitor,
        )
        .ok()
        .ok()?;
        GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0
    };
    // The normal position of any but a tool window counts from the corner of
    // the work area, which a taskbar at the top or the left moves.
    let (x, y) = if is_tool_window {
        (0, 0)
    } else {
        (
            monitor.rcWork.left - monitor.rcMonitor.left,
            monitor.rcWork.top - monitor.rcMonitor.top,
        )
    };
    let normal = placement.rcNormalPosition;
    let side = (current.right - current.left - client.right) / 2;
    let [left, top, right, bottom] = frame_to_reopen(
        [
            normal.left + x,
            normal.top + y,
            normal.right + x,
            normal.bottom + y,
        ],
        side,
        frame_line as i32,
    )?;
    Some((
        left as f32 / scale,
        top as f32 / scale,
        (right - left) as f32 / scale,
        (bottom - top) as f32 / scale,
    ))
}

#[cfg(not(target_os = "windows"))]
fn window_reopen_bounds(_window: &gpui::Window) -> Option<(f32, f32, f32, f32)> {
    None
}

/// Persist window position and size to settings when they change.
///
/// Compares the current window bounds against the last persisted values and calls
/// `on_position_changed(x, y)` / `on_size_changed(width, height)` only when the
/// values have drifted by at least 1 pixel. Updates the cached values in place.
///
/// # Usage
///
/// ```ignore
/// persist_window_bounds(
///     window,
///     &mut self.last_persisted_position,
///     &mut self.last_persisted_size,
///     |x, y| settings::set_my_window_position(x, y),
///     |w, h| settings::set_my_window_size(w, h),
/// );
/// ```
pub fn persist_window_bounds(
    window: &gpui::Window,
    last_position: &mut Option<(f32, f32)>,
    last_size: &mut (f32, f32),
    on_position_changed: impl FnOnce(f32, f32),
    on_size_changed: impl FnOnce(f32, f32),
) {
    let (window_x, window_y, window_width, window_height) =
        if let Some(bounds) = window_reopen_bounds(window) {
            bounds
        } else {
            let bounds = window.window_bounds().get_bounds();
            (
                bounds.origin.x.into(),
                bounds.origin.y.into(),
                bounds.size.width.into(),
                bounds.size.height.into(),
            )
        };

    let position_changed = last_position
        .map(|(x, y)| (x - window_x).abs() >= 1.0 || (y - window_y).abs() >= 1.0)
        .unwrap_or(true);
    if position_changed {
        on_position_changed(window_x, window_y);
        *last_position = Some((window_x, window_y));
    }

    let size_changed =
        (last_size.0 - window_width).abs() >= 1.0 || (last_size.1 - window_height).abs() >= 1.0;
    if size_changed {
        on_size_changed(window_width, window_height);
        *last_size = (window_width, window_height);
    }
}

#[cfg(test)]
mod tests {
    use super::{frame_to_reopen, restore_on_displays};
    use core::prelude::v1::test;
    use gpui::{Bounds, DisplayId, Pixels, PlatformDisplay, bounds, point, px, size};
    use std::rc::Rc;

    #[derive(Debug)]
    struct Monitor(u64, Bounds<Pixels>);

    impl PlatformDisplay for Monitor {
        fn id(&self) -> DisplayId {
            DisplayId::new(self.0)
        }

        fn uuid(&self) -> gpui::Result<uuid::Uuid> {
            Ok(uuid::Uuid::nil())
        }

        fn bounds(&self) -> Bounds<Pixels> {
            self.1
        }

        fn refresh_interval(&self) -> Option<std::time::Duration> {
            None
        }
    }

    #[test]
    fn the_main_window_reopens_on_the_monitor_it_was_closed_on() {
        let rect = |x: f32, y: f32, w: f32, h: f32| bounds(point(px(x), px(y)), size(px(w), px(h)));
        let monitor = |id, area| Rc::new(Monitor(id, area)) as Rc<dyn PlatformDisplay>;
        let primary = monitor(1, rect(0.0, 0.0, 3440.0, 1440.0));
        let displays = vec![
            primary.clone(),
            monitor(2, rect(3440.0, 0.0, 1920.0, 1080.0)),
            monitor(3, rect(760.0, -1080.0, 1920.0, 1080.0)),
        ];
        let restore = |saved: Bounds<Pixels>| {
            restore_on_displays(
                Some(saved),
                saved.size,
                displays.clone(),
                Some(primary.clone()),
            )
        };

        let right = rect(3607.0, 100.0, 886.0, 593.0);
        assert_eq!(restore(right), Some((right, Some(DisplayId::new(2)))));
        let above = rect(1207.0, -900.0, 886.0, 593.0);
        assert_eq!(restore(above), Some((above, Some(DisplayId::new(3)))));
        // Its monitor is gone: the middle of the primary one.
        assert_eq!(
            restore(rect(9000.0, 100.0, 840.0, 640.0)),
            Some((rect(1300.0, 400.0, 840.0, 640.0), Some(DisplayId::new(1))))
        );
    }

    #[test]
    fn a_window_reopens_at_the_frame_inside_its_resize_border() {
        assert_eq!(
            frame_to_reopen([60, 48, 1350, 748], 8, 1),
            Some([67, 48, 1343, 741])
        );
        assert_eq!(frame_to_reopen([0, 0, 10, 10], 8, 1), None);
    }
}
