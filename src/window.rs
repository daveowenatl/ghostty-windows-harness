//! Win32 helpers: window procedure, message pump, UTF-16 helper.
//!
//! `wnd_proc` forwards typed characters to pwsh via the ConPTY:
//!   * WM_CHAR handles printable ASCII (including Ctrl+letter, which the OS
//!     lowers to a C0 control byte via TranslateMessage).
//!   * WM_KEYDOWN / WM_SYSKEYDOWN handle non-character keys (arrows, F-keys,
//!     Home/End, PgUp/PgDn, Insert/Delete), translating them into xterm
//!     escape sequences via [`crate::keymap::translate`].
//!
//! The ConPTY input-write handle is read from [`crate::conpty::CONPTY_INPUT`].

use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, PeekMessageW, PostQuitMessage, TranslateMessage, MSG,
    PM_REMOVE, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_KEYDOWN, WM_SYSKEYDOWN,
};

use crate::conpty::CONPTY_INPUT;
use crate::keymap;

pub unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_CHAR => {
            // WM_CHAR's wparam is a UTF-16 code unit. Surrogate pairs arrive
            // as two sequential WM_CHAR messages; handling them properly needs
            // a small per-HWND latch. We stay ASCII-only for this task and
            // leave surrogate handling as a TODO.
            let ch = (wp as u32 as u16) as u16;
            let utf16 = [ch];
            if let Ok(s) = String::from_utf16(&utf16) {
                write_to_conpty(s.as_bytes());
            }
            0
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            // WM_SYSKEYDOWN fires when Alt is held (or for F10); both routes
            // need to generate escape sequences. For keys we don't translate
            // (letters, digits, punctuation, Enter, Tab, Escape, Backspace,
            // Space, and bare modifier keys) keymap::translate returns None
            // and we fall through to DefWindowProcW so the OS dispatches
            // WM_CHAR with the correctly-cased character.
            let vk = wp as u32;
            let mods = read_modifiers();
            if let Some(bytes) = keymap::translate(vk, mods) {
                write_to_conpty(&bytes);
                return 0;
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_CLOSE | WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Forward a byte slice into pwsh's stdin via the ConPTY input-write handle.
/// Silently drops the write if the handle has been cleared (shutdown path)
/// or if the slice is empty.
fn write_to_conpty(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let handle = CONPTY_INPUT.load(Ordering::Relaxed);
    if handle.is_null() {
        return;
    }
    let mut written: u32 = 0;
    unsafe {
        WriteFile(
            handle as HANDLE,
            bytes.as_ptr() as *const _,
            bytes.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        );
    }
}

/// Read Shift/Ctrl/Alt state from the Win32 async-key-state snapshot at the
/// time of the current message. `GetKeyState` (as opposed to
/// `GetAsyncKeyState`) returns the state that corresponds to the message the
/// thread is currently processing, which is what we want here.
fn read_modifiers() -> keymap::Mods {
    unsafe {
        let shift = (GetKeyState(VK_SHIFT as i32) as u16 & 0x8000) != 0;
        let ctrl = (GetKeyState(VK_CONTROL as i32) as u16 & 0x8000) != 0;
        let alt = (GetKeyState(VK_MENU as i32) as u16 & 0x8000) != 0;
        keymap::Mods { shift, ctrl, alt }
    }
}

pub fn utf16_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub unsafe fn pump_messages_nonblocking(iterations: u32) {
    for _ in 0..iterations {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
