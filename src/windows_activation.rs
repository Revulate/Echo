//! Windows single-instance lock and main-window activation.
//!
//! The first Echo holds a named mutex for its whole lifetime and tags its main
//! window with a process-id property plus a subclass that listens for a
//! registered activation message. A second launch finds the mutex taken, looks
//! for the tagged window of the owning process, posts that message (after
//! `AllowSetForegroundWindow`, so the first Echo may take focus) and exits.
//! With `--activate <channel>` it sends the channel in a `WM_COPYDATA` instead,
//! and the first Echo comes forward as it opens it.
//! Under a benchmark profile the second launch exits without activating.

use echo_gpui::backend;
use echo_gpui::launch::{ActivationRequest, MAX_ACTIVATION_REQUEST_BYTES};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::os::windows::ffi::OsStrExt;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, EnumWindows, GetPropW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, PostMessageW, RegisterWindowMessageW, RemovePropW, SMTO_ABORTIFHUNG,
    SW_RESTORE, SW_SHOW, SendMessageTimeoutW, SetForegroundWindow, SetPropW, ShowWindow,
    WM_COPYDATA, WM_NCDESTROY,
};
use windows::core::{BOOL, PCWSTR, w};

const WINDOW_PROPERTY: PCWSTR = w!("Echo.MainWindow.Activation.v1");
const ACTIVATION_MESSAGE: PCWSTR = w!("Echo.ActivateMainWindow.v1");
const SUBCLASS_ID: usize = 0x4543_484f;
/// Marks a `WM_COPYDATA` as an encoded [`ActivationRequest`].
const REQUEST_ID: usize = 0x4543_4831;
/// How long a second launch waits for a busy Echo to take its request.
const REQUEST_TIMEOUT_MS: u32 = 5_000;

/// How long an Echo that takes over from another waits for that one to be gone;
/// after a crash its browser helper can hold the lock open for a moment longer.
const TAKEOVER_WAIT: Duration = Duration::from_secs(10);

/// Returns `false` when another Echo runs, after passing it `request`. A start
/// that takes over from an Echo that crashed or relaunched itself
/// (`taking_over`) waits for the lock instead, and leaves an Echo the user
/// started meanwhile alone.
pub fn acquire_single_instance(request: &ActivationRequest, taking_over: bool) -> bool {
    let mutex_name = std::ffi::OsStr::new(backend::browser_watching::GUI_INSTANCE_MUTEX_NAME)
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let deadline = Instant::now() + TAKEOVER_WAIT;
    // SAFETY: the name is terminated and the owning handle is retained for process lifetime.
    unsafe {
        loop {
            let Ok(handle) = CreateMutexW(None, true, PCWSTR(mutex_name.as_ptr())) else {
                return true;
            };
            if GetLastError() != ERROR_ALREADY_EXISTS {
                return true;
            }
            let _ = CloseHandle(handle);
            if taking_over {
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            if !echo_gpui::storage_roots::is_isolated() {
                activate_existing(request);
            }
            return false;
        }
    }
}

pub fn install(window: &gpui::Window) {
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = HWND(handle.hwnd.get() as *mut _);
    // SAFETY: this runs on the existing window's owning UI thread; the callback is static.
    unsafe {
        let message = RegisterWindowMessageW(ACTIVATION_MESSAGE);
        if message == 0
            || !SetWindowSubclass(hwnd, Some(activation_proc), SUBCLASS_ID, message as usize)
                .as_bool()
        {
            echo_gpui::log_app!(warn, "Could not install main-window activation handler");
            return;
        }
        let owner = HANDLE(std::process::id() as usize as *mut _);
        if let Err(error) = SetPropW(hwnd, WINDOW_PROPERTY, Some(owner)) {
            let _ = RemoveWindowSubclass(hwnd, Some(activation_proc), SUBCLASS_ID);
            echo_gpui::log_app!(warn, "Could not register main-window activation: {error}");
        }
    }
}

unsafe extern "system" fn activation_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    subclass_id: usize,
    activation_message: usize,
) -> LRESULT {
    // SAFETY: the subclass receives its own live HWND and forwards all other messages.
    unsafe {
        if message == activation_message as u32 {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            } else if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOW);
            }
            let _ = SetForegroundWindow(hwnd);
            return LRESULT(0);
        }
        if message == WM_COPYDATA && copied_request(lparam) {
            return LRESULT(1);
        }
        if message == WM_NCDESTROY {
            let _ = RemovePropW(hwnd, WINDOW_PROPERTY);
            let _ = RemoveWindowSubclass(hwnd, Some(activation_proc), subclass_id);
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}

/// Queue the channel another launch sent. `false` leaves the message to the
/// next handler.
///
/// # Safety
///
/// `lparam` must be the one a `WM_COPYDATA` arrived with.
unsafe fn copied_request(lparam: LPARAM) -> bool {
    // SAFETY: the system points a WM_COPYDATA at a live COPYDATASTRUCT and
    // copies `cbData` readable bytes to `lpData` for the length of the call.
    let request = unsafe {
        let Some(data) = (lparam.0 as *const COPYDATASTRUCT).as_ref() else {
            return false;
        };
        let length = data.cbData as usize;
        if data.dwData != REQUEST_ID
            || data.lpData.is_null()
            || length > MAX_ACTIVATION_REQUEST_BYTES
        {
            return false;
        }
        ActivationRequest::decode(std::slice::from_raw_parts(data.lpData.cast(), length))
    };
    let Some(channel) = request.and_then(|request| request.channel) else {
        return false;
    };
    // This only queues work for the UI loop; no GPUI state is touched here.
    echo_gpui::launch::open_channel(channel);
    true
}

/// Send `request` to the running Echo's window; `true` once it has taken it.
///
/// # Safety
///
/// `hwnd` must be the running Echo's marked main window.
unsafe fn send_request(hwnd: HWND, request: &ActivationRequest) -> bool {
    let request = request.encode();
    let data = COPYDATASTRUCT {
        dwData: REQUEST_ID,
        cbData: request.len() as u32,
        lpData: request.as_ptr().cast_mut().cast(),
    };
    let mut taken = 0;
    // SAFETY: `data` and the request bytes outlive this synchronous call, and
    // the receiver gets its own copy of both.
    let sent = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&raw const data as isize),
            SMTO_ABORTIFHUNG,
            REQUEST_TIMEOUT_MS,
            Some(&mut taken),
        )
    };
    sent.0 != 0 && taken == 1
}

struct WindowSearch {
    target: Option<(HWND, u32)>,
}

unsafe extern "system" fn find_main_window(hwnd: HWND, data: LPARAM) -> BOOL {
    // SAFETY: EnumWindows is synchronous and data points to the caller's WindowSearch.
    unsafe {
        let search = &mut *(data.0 as *mut WindowSearch);
        let owner = GetPropW(hwnd, WINDOW_PROPERTY).0 as usize as u32;
        if owner == 0 || owner == std::process::id() {
            return BOOL(1);
        }
        let mut process_id = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut process_id));
        // Only Echo sets this property, and only on its own main window.
        if process_id == owner {
            search.target = Some((hwnd, process_id));
            return BOOL(0);
        }
        BOOL(1)
    }
}

fn activate_existing(request: &ActivationRequest) {
    let mut search = WindowSearch { target: None };
    let deadline = Instant::now() + Duration::from_secs(5);
    // A second launch can arrive before the first has constructed its main HWND.
    loop {
        // SAFETY: search outlives the synchronous enumeration and only marked Echo HWNDs qualify.
        unsafe {
            let _ = EnumWindows(
                Some(find_main_window),
                LPARAM(&mut search as *mut _ as isize),
            );
            if let Some((hwnd, process_id)) = search.target {
                let mut current_owner = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut current_owner));
                if current_owner == process_id
                    && GetPropW(hwnd, WINDOW_PROPERTY).0 as usize == process_id as usize
                {
                    let message = RegisterWindowMessageW(ACTIVATION_MESSAGE);
                    if message != 0 {
                        let _ = AllowSetForegroundWindow(process_id);
                        if request.channel.is_some() && send_request(hwnd, request) {
                            return;
                        }
                        if let Err(error) = PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0))
                        {
                            eprintln!("Could not activate the running Echo window: {error}");
                        }
                    }
                    return;
                }
                search.target = None;
            }
        }
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
