//! Win32 helpers: window procedure, message pump, UTF-16 helper.
//!
//! `wnd_proc` handles WM_CHAR by reading the ConPTY input-write handle out
//! of [`crate::conpty::CONPTY_INPUT`] and forwarding typed bytes into
//! pwsh's stdin.

use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::WriteFile;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DispatchMessageW, PeekMessageW, PostQuitMessage, TranslateMessage, MSG,
    PM_REMOVE, WM_CHAR, WM_CLOSE, WM_DESTROY,
};

use crate::conpty::CONPTY_INPUT;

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
                let bytes = s.as_bytes();
                let handle = CONPTY_INPUT.load(Ordering::Relaxed);
                if !handle.is_null() && !bytes.is_empty() {
                    let mut written: u32 = 0;
                    WriteFile(
                        handle as HANDLE,
                        bytes.as_ptr() as *const _,
                        bytes.len() as u32,
                        &mut written,
                        std::ptr::null_mut(),
                    );
                }
            }
            0
        }
        WM_CLOSE | WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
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
