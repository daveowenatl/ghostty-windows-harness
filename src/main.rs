//! Runtime probe (Rust edition): load `ghostty-internal.dll` and call the
//! first 8 entry points. Mirrors `ghostty-probe/probe.zig` steps 1..=8 so the
//! output can be diff'd against the Zig reference.
//!
//! This proves the FFI contract that bindgen generates against `ghostty.h`
//! matches what the DLL actually exports — a prerequisite for Task B (wiring
//! a real HWND into `ghostty_surface_new`).

mod ghostty;

use libloading::{Library, Symbol};
use std::os::raw::{c_char, c_int, c_void};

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
    unsafe {
        let f: Symbol<FnSurfaceConfigNew> = lib
            .get(b"ghostty_surface_config_new\0")
            .expect("[8] FAIL: GetProcAddress(ghostty_surface_config_new) null");
        let scfg = f();
        println!(
            "[8] OK : ghostty_surface_config_new -> platform_tag={} scale={} font_size={}",
            scfg.platform_tag, scfg.scale_factor, scfg.font_size
        );
    }

    println!("=== probe complete ===");

    // Don't free the app or unload the DLL — runtime threads are likely
    // still running and teardown isn't what this probe is verifying.
    std::mem::forget(lib);
}
