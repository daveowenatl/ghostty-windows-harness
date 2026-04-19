//! FFI type aliases + runtime callback stubs for the ghostty DLL.
//!
//! Everything here shape-matches the bindgen-generated `extern "C"`
//! signatures; the aliases exist so callers can resolve symbols through
//! `libloading::Symbol<FnXxx>` instead of the raw `unsafe extern "C" fn`
//! type each time.

use std::os::raw::{c_char, c_int, c_void};

use crate::ghostty;

// ---------------------------------------------------------------------------
// Stub runtime callbacks. ghostty_app_new stashes these pointers inside the
// app and likely fires wakeup_cb immediately to kick the event loop thread,
// so we cannot leave them as None.
// ---------------------------------------------------------------------------

pub unsafe extern "C" fn cb_wakeup(_ud: *mut c_void) {}

pub unsafe extern "C" fn cb_action(
    _app: ghostty::ghostty_app_t,
    _target: ghostty::ghostty_target_s,
    _action: ghostty::ghostty_action_s,
) -> bool {
    true
}

pub unsafe extern "C" fn cb_read_clipboard(
    _ud: *mut c_void,
    _clipboard: ghostty::ghostty_clipboard_e,
    _state: *mut c_void,
) -> bool {
    false
}

pub unsafe extern "C" fn cb_confirm_read_clipboard(
    _ud: *mut c_void,
    _prompt: *const c_char,
    _state: *mut c_void,
    _request: ghostty::ghostty_clipboard_request_e,
) {
}

pub unsafe extern "C" fn cb_write_clipboard(
    _ud: *mut c_void,
    _clipboard: ghostty::ghostty_clipboard_e,
    _content: *const ghostty::ghostty_clipboard_content_s,
    _len: usize,
    _confirm: bool,
) {
}

pub unsafe extern "C" fn cb_close_surface(_ud: *mut c_void, _processing: bool) {}

// ---------------------------------------------------------------------------
// Function pointer type aliases (shape-matching the bindgen-generated
// extern "C" signatures, but callable via libloading::Symbol).
// ---------------------------------------------------------------------------

pub type FnInfo = unsafe extern "C" fn() -> ghostty::ghostty_info_s;
pub type FnInit = unsafe extern "C" fn(usize, *mut *mut c_char) -> c_int;
pub type FnConfigNew = unsafe extern "C" fn() -> ghostty::ghostty_config_t;
pub type FnConfigLoadDefaultFiles = unsafe extern "C" fn(ghostty::ghostty_config_t);
pub type FnConfigFinalize = unsafe extern "C" fn(ghostty::ghostty_config_t);
pub type FnAppNew = unsafe extern "C" fn(
    *const ghostty::ghostty_runtime_config_s,
    ghostty::ghostty_config_t,
) -> ghostty::ghostty_app_t;
pub type FnSurfaceConfigNew = unsafe extern "C" fn() -> ghostty::ghostty_surface_config_s;
pub type FnSurfaceNew = unsafe extern "C" fn(
    ghostty::ghostty_app_t,
    *const ghostty::ghostty_surface_config_s,
) -> ghostty::ghostty_surface_t;
