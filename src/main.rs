//! Runtime probe (Rust edition): load `ghostty-internal.dll` and call the
//! first 8 entry points. Mirrors `ghostty-probe/probe.zig` steps 1..=8 so the
//! output can be diff'd against the Zig reference.
//!
//! Task B extension (steps 9..=11): create a real Win32 window and hand the
//! HWND/HINSTANCE to `ghostty_surface_new` to prove the FFI stack plumbs
//! through to wgl context creation. On this VM the Parallels GL cap (4.1)
//! means `wglCreateContextAttribsARB(4, 3, CORE)` returns null and
//! `ghostty_surface_new` fails with `error.CreateContextAttribsFailed`;
//! that's the expected/confirmed ceiling.

mod ghostty;

use libloading::{Library, Symbol};
use std::os::raw::{c_char, c_int, c_void};

use windows_sys::Win32::Foundation::{GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    RegisterClassExW, ShowWindow, TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW,
    CW_USEDEFAULT, MSG, PM_REMOVE, SW_SHOWNA, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

const DLL_PATH: &str =
    r"C:\Users\DAVEOWEN\ghostty-local\zig-out\lib\ghostty-internal.dll";

// ---------------------------------------------------------------------------
// Stub runtime callbacks. ghostty_app_new stashes these pointers inside the
// app and likely fires wakeup_cb immediately to kick the event loop thread,
// so we cannot leave them as None.
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_wakeup(_ud: *mut c_void) {}

unsafe extern "C" fn cb_action(
    _app: ghostty::ghostty_app_t,
    _target: ghostty::ghostty_target_s,
    _action: ghostty::ghostty_action_s,
) -> bool {
    true
}

unsafe extern "C" fn cb_read_clipboard(
    _ud: *mut c_void,
    _clipboard: ghostty::ghostty_clipboard_e,
    _state: *mut c_void,
) -> bool {
    false
}

unsafe extern "C" fn cb_confirm_read_clipboard(
    _ud: *mut c_void,
    _prompt: *const c_char,
    _state: *mut c_void,
    _request: ghostty::ghostty_clipboard_request_e,
) {
}

unsafe extern "C" fn cb_write_clipboard(
    _ud: *mut c_void,
    _clipboard: ghostty::ghostty_clipboard_e,
    _content: *const ghostty::ghostty_clipboard_content_s,
    _len: usize,
    _confirm: bool,
) {
}

unsafe extern "C" fn cb_close_surface(_ud: *mut c_void, _processing: bool) {}

// ---------------------------------------------------------------------------
// Function pointer type aliases (shape-matching the bindgen-generated
// extern "C" signatures, but callable via libloading::Symbol).
// ---------------------------------------------------------------------------

type FnInfo = unsafe extern "C" fn() -> ghostty::ghostty_info_s;
type FnInit = unsafe extern "C" fn(usize, *mut *mut c_char) -> c_int;
type FnConfigNew = unsafe extern "C" fn() -> ghostty::ghostty_config_t;
type FnConfigLoadDefaultFiles = unsafe extern "C" fn(ghostty::ghostty_config_t);
type FnConfigFinalize = unsafe extern "C" fn(ghostty::ghostty_config_t);
type FnAppNew = unsafe extern "C" fn(
    *const ghostty::ghostty_runtime_config_s,
    ghostty::ghostty_config_t,
) -> ghostty::ghostty_app_t;
type FnSurfaceConfigNew = unsafe extern "C" fn() -> ghostty::ghostty_surface_config_s;
type FnSurfaceNew = unsafe extern "C" fn(
    ghostty::ghostty_app_t,
    *const ghostty::ghostty_surface_config_s,
) -> ghostty::ghostty_surface_t;

// ---------------------------------------------------------------------------
// Win32 helpers for steps 9..=11.
// ---------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn utf16_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pump_messages_nonblocking(iterations: u32) {
    for _ in 0..iterations {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn main() {
    // The Rust main-thread stack on Windows defaults to 1 MB (MSVC link
    // reserve). `ghostty_init` immediately allocates > 1 MB of thread-local
    // stuff on the calling thread and overflows that. Zig's default main
    // stack is 16 MB, which is why the Zig probe didn't hit this. Run the
    // actual probe on a spawned thread with an 8 MB stack.
    let handle = std::thread::Builder::new()
        .name("probe".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(probe)
        .expect("spawn probe thread");
    handle.join().expect("probe thread panicked");
}

fn probe() {
    println!("=== ghostty-internal.dll runtime probe (rust) ===");

    // --- Step 1: LoadLibraryW ----------------------------------------------
    let lib = unsafe { Library::new(DLL_PATH) }
        .unwrap_or_else(|e| panic!("[1] FAIL: LoadLibraryW: {e}"));
    println!("[1] OK : LoadLibraryW -> {:?}", &lib);

    // --- Step 2: ghostty_info ---------------------------------------------
    unsafe {
        let f: Symbol<FnInfo> = lib
            .get(b"ghostty_info\0")
            .expect("[2] FAIL: GetProcAddress(ghostty_info) null");
        let info = f();
        let ver_bytes =
            std::slice::from_raw_parts(info.version as *const u8, info.version_len);
        let ver = std::str::from_utf8(ver_bytes).unwrap_or("<invalid utf8>");
        println!(
            "[2] OK : ghostty_info -> build_mode={} version_len={} version=\"{}\"",
            info.build_mode, info.version_len, ver
        );
    }

    // --- Step 3: ghostty_init ---------------------------------------------
    unsafe {
        let f: Symbol<FnInit> = lib
            .get(b"ghostty_init\0")
            .expect("[3] FAIL: GetProcAddress(ghostty_init) null");
        let rc = f(0, std::ptr::null_mut());
        println!("[3] OK : ghostty_init(0, null) -> {}", rc);
    }

    // --- Step 4: ghostty_config_new ---------------------------------------
    let cfg: ghostty::ghostty_config_t = unsafe {
        let f: Symbol<FnConfigNew> = lib
            .get(b"ghostty_config_new\0")
            .expect("[4] FAIL: GetProcAddress(ghostty_config_new) null");
        let cfg = f();
        println!("[4] OK : ghostty_config_new -> {:?}", cfg);
        if cfg.is_null() {
            println!("       (config was null, stopping)");
            return;
        }
        cfg
    };

    // --- Step 5: ghostty_config_load_default_files -------------------------
    unsafe {
        let f: Symbol<FnConfigLoadDefaultFiles> = lib
            .get(b"ghostty_config_load_default_files\0")
            .expect("[5] FAIL: GetProcAddress(ghostty_config_load_default_files) null");
        f(cfg);
        println!("[5] OK : ghostty_config_load_default_files returned");
    }

    // --- Step 6: ghostty_config_finalize ----------------------------------
    unsafe {
        let f: Symbol<FnConfigFinalize> = lib
            .get(b"ghostty_config_finalize\0")
            .expect("[6] FAIL: GetProcAddress(ghostty_config_finalize) null");
        f(cfg);
        println!("[6] OK : ghostty_config_finalize returned");
    }

    // --- Step 7: ghostty_app_new ------------------------------------------
    // Build the runtime config with every callback populated — mirrors the
    // Zig probe. The app likely fires wakeup_cb immediately on a background
    // thread, so None here would segfault.
    let runtime = ghostty::ghostty_runtime_config_s {
        userdata: std::ptr::null_mut(),
        supports_selection_clipboard: false,
        wakeup_cb: Some(cb_wakeup),
        action_cb: Some(cb_action),
        read_clipboard_cb: Some(cb_read_clipboard),
        confirm_read_clipboard_cb: Some(cb_confirm_read_clipboard),
        write_clipboard_cb: Some(cb_write_clipboard),
        close_surface_cb: Some(cb_close_surface),
    };
    let app: ghostty::ghostty_app_t = unsafe {
        let f: Symbol<FnAppNew> = lib
            .get(b"ghostty_app_new\0")
            .expect("[7] FAIL: GetProcAddress(ghostty_app_new) null");
        let app = f(&runtime, cfg);
        println!("[7] OK : ghostty_app_new -> {:?}", app);
        if app.is_null() {
            println!("       (app was null — app_new failed, stopping)");
            return;
        }
        app
    };
    // `cfg` is now owned by the app — don't free it.
    let _ = app;

    // --- Step 8: ghostty_surface_config_new -------------------------------
    let mut scfg: ghostty::ghostty_surface_config_s = unsafe {
        let f: Symbol<FnSurfaceConfigNew> = lib
            .get(b"ghostty_surface_config_new\0")
            .expect("[8] FAIL: GetProcAddress(ghostty_surface_config_new) null");
        let scfg = f();
        println!(
            "[8] OK : ghostty_surface_config_new -> platform_tag={} scale={} font_size={}",
            scfg.platform_tag, scfg.scale_factor, scfg.font_size
        );
        scfg
    };

    // --- Step 9: Register Win32 window class ------------------------------
    // We create a real top-level window so ghostty's embedded-window runtime
    // can GetDC() it and bind a WGL context. The window lives for the rest of
    // the probe; we destroy/unregister at the very end.
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(std::ptr::null()) as HINSTANCE };
    let class_name = utf16_z("ghostty_harness_window");
    let window_title = utf16_z("ghostty-windows-harness");

    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinstance,
        hIcon: std::ptr::null_mut(),
        hCursor: std::ptr::null_mut(),
        hbrBackground: std::ptr::null_mut(),
        lpszMenuName: std::ptr::null(),
        lpszClassName: class_name.as_ptr(),
        hIconSm: std::ptr::null_mut(),
    };
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = unsafe { GetLastError() };
        eprintln!("[9] FAIL: RegisterClassExW, GetLastError={}", err);
        return;
    }
    println!("[9] OK : RegisterClassExW -> atom={}", atom);

    // --- Step 10: CreateWindowExW -----------------------------------------
    let hwnd: HWND = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            600,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        let err = unsafe { GetLastError() };
        eprintln!("[10] FAIL: CreateWindowExW, GetLastError={}", err);
        unsafe {
            UnregisterClassW(class_name.as_ptr(), hinstance);
        }
        return;
    }
    unsafe {
        ShowWindow(hwnd, SW_SHOWNA);
    }
    println!("[10] OK : CreateWindowExW -> hwnd={:p}", hwnd);

    // Let the window actually paint / be shown before we hand it to ghostty.
    unsafe { pump_messages_nonblocking(1) };

    // --- Step 11: ghostty_surface_new with real HWND ----------------------
    scfg.platform_tag = ghostty::ghostty_platform_e_GHOSTTY_PLATFORM_WINDOWS;
    scfg.platform.windows.hwnd = hwnd as *mut c_void;
    scfg.platform.windows.hinstance = hinstance as *mut c_void;
    scfg.scale_factor = 1.0;
    scfg.font_size = 14.0;

    let surf: ghostty::ghostty_surface_t = unsafe {
        let f: Symbol<FnSurfaceNew> = lib
            .get(b"ghostty_surface_new\0")
            .expect("[11] FAIL: GetProcAddress(ghostty_surface_new) null");
        println!(
            "[11] calling ghostty_surface_new with platform_tag=WINDOWS hwnd={:p} hinstance={:p}...",
            hwnd, hinstance as *const c_void,
        );
        let surf = f(app, &scfg);
        println!("[11] ghostty_surface_new -> {:?}", surf);
        surf
    };
    // Intentionally do NOT call ghostty_surface_free — matches probe
    // convention of leaving runtime state alive on exit. If the surface is
    // null (expected on this VM), there's nothing to free anyway.
    let _ = surf;

    // Cleanup the window we made. The surface (if any) is leaked; ghostty's
    // runtime threads may still reference the HWND briefly during teardown,
    // but since we're about to process-exit anyway that's a non-issue.
    unsafe {
        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), hinstance);
    }

    println!("=== probe complete ===");

    // Don't free the app or unload the DLL — runtime threads are likely
    // still running and teardown isn't what this probe is verifying.
    std::mem::forget(lib);
}
