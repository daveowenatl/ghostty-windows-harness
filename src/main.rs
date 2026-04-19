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
//!
//! Task C extension (steps 12..=16): spin up a Windows ConPTY, spawn pwsh.exe
//! attached to it, hook WM_CHAR so the window funnels typed characters to the
//! ConPTY's stdin, and route ConPTY stdout through a single stub function
//! (`route_to_terminal_output`). The stub is the swap point: on hardware
//! where `ghostty_surface_new` succeeds, the stub's body becomes the call that
//! feeds bytes into the terminal surface.

mod conpty;
mod ffi;
mod ghostty;
mod keymap;
mod window;

use libloading::{Library, Symbol};
use std::os::raw::c_void;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HINSTANCE, HWND,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::ClosePseudoConsole;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, TerminateProcess, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, RegisterClassExW, ShowWindow,
    TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, MSG, PM_REMOVE,
    SW_SHOWNA, WM_QUIT, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

use crate::conpty::{
    contains_marker, create_conpty, spawn_pwsh, SendHandle, CONPTY_INPUT,
};
use crate::window::{pump_messages_nonblocking, utf16_z, wnd_proc};

const DLL_PATH: &str =
    r"C:\Users\DAVEOWEN\ghostty-local\zig-out\lib\ghostty-internal.dll";

/// Single swap point for ConPTY output routing.
///
/// On this VM (GL 4.1 < 4.3 requirement), `ghostty_surface_new` returns null,
/// so there's no surface to feed. This function prints to stdout so we can see
/// ConPTY output arriving and prove the plumbing works end-to-end.
///
/// On real hardware (where `ghostty_surface_new` succeeds), the body becomes
/// the call that pushes these bytes into the ghostty terminal state. Looking
/// at `include/ghostty.h`, there is **no public C API whose purpose is to
/// feed pty-side output into the terminal** — `ghostty_surface_text` exists
/// but pushes *user-typed input* downstream (i.e. into the child process's
/// stdin). Ghostty internally owns its own PTY (via `surface_config.command`)
/// and pipes reader output straight into its renderer via the termio
/// subsystem, which is private.
///
/// So the Task D integration likely picks one of:
///   1. Let ghostty own the pwsh.exe spawn itself (set `surface_config.command
///      = "pwsh.exe"`) and drop this harness's ConPTY entirely.
///   2. Add a new C API like `ghostty_surface_write_pty(surface, bytes, len)`
///      that pushes into the termio input mailbox from the outside.
/// Option (1) is strictly the intended design; option (2) is only needed if
/// the host wants to own the child process lifecycle.
///
/// Until one of those paths is chosen, this function is the single site to
/// edit — everything upstream of it (reader thread, echo test, WM_CHAR →
/// ConPTY) is unchanged.
fn route_to_terminal_output(bytes: &[u8]) {
    use std::io::Write;
    let _ = std::io::stdout().write_all(bytes);
    let _ = std::io::stdout().flush();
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

    // ghostty's internal logger is gated on GHOSTTY_LOG=stderr (see Task B
    // report). Set it before the first DLL call so info/warn/error lines
    // from ghostty_surface_new etc. actually surface in probe output.
    std::env::set_var("GHOSTTY_LOG", "stderr");

    // --- Step 1: LoadLibraryW ----------------------------------------------
    let lib = unsafe { Library::new(DLL_PATH) }
        .unwrap_or_else(|e| panic!("[1] FAIL: LoadLibraryW: {e}"));
    println!("[1] OK : LoadLibraryW -> {:?}", &lib);

    // --- Step 2: ghostty_info ---------------------------------------------
    unsafe {
        let f: Symbol<ffi::FnInfo> = lib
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
        let f: Symbol<ffi::FnInit> = lib
            .get(b"ghostty_init\0")
            .expect("[3] FAIL: GetProcAddress(ghostty_init) null");
        let rc = f(0, std::ptr::null_mut());
        println!("[3] OK : ghostty_init(0, null) -> {}", rc);
    }

    // --- Step 4: ghostty_config_new ---------------------------------------
    let cfg: ghostty::ghostty_config_t = unsafe {
        let f: Symbol<ffi::FnConfigNew> = lib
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
        let f: Symbol<ffi::FnConfigLoadDefaultFiles> = lib
            .get(b"ghostty_config_load_default_files\0")
            .expect("[5] FAIL: GetProcAddress(ghostty_config_load_default_files) null");
        f(cfg);
        println!("[5] OK : ghostty_config_load_default_files returned");
    }

    // --- Step 6: ghostty_config_finalize ----------------------------------
    unsafe {
        let f: Symbol<ffi::FnConfigFinalize> = lib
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
        wakeup_cb: Some(ffi::cb_wakeup),
        action_cb: Some(ffi::cb_action),
        read_clipboard_cb: Some(ffi::cb_read_clipboard),
        confirm_read_clipboard_cb: Some(ffi::cb_confirm_read_clipboard),
        write_clipboard_cb: Some(ffi::cb_write_clipboard),
        close_surface_cb: Some(ffi::cb_close_surface),
    };
    let app: ghostty::ghostty_app_t = unsafe {
        let f: Symbol<ffi::FnAppNew> = lib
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
        let f: Symbol<ffi::FnSurfaceConfigNew> = lib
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
        let f: Symbol<ffi::FnSurfaceNew> = lib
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

    // --- Step 12: CreatePseudoConsole -------------------------------------
    // 80x24 is the classic default. ghostty's surface, when it exists on real
    // hardware, would ResizePseudoConsole on WM_SIZE.
    let conpty = match unsafe { create_conpty(80, 24) } {
        Ok(c) => {
            println!("[12] OK : CreatePseudoConsole -> hpc={:#x}", c.hpc as usize);
            c
        }
        Err(e) => {
            eprintln!("[12] FAIL: create_conpty, err={}", e);
            unsafe {
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), hinstance);
            }
            return;
        }
    };

    // Publish input-write handle so wnd_proc can forward WM_CHAR into pwsh.
    CONPTY_INPUT.store(conpty.input_write as *mut c_void, Ordering::Relaxed);

    // --- Step 13: spawn pwsh.exe attached to the ConPTY -------------------
    let (pi, _attr_buf) = match unsafe { spawn_pwsh(&conpty) } {
        Ok(v) => {
            println!("[13] OK : pwsh.exe spawned, pid={}", v.0.dwProcessId);
            v
        }
        Err(e) => {
            eprintln!("[13] FAIL: CreateProcessW, err={}", e);
            unsafe {
                CloseHandle(conpty.input_write);
                CloseHandle(conpty.output_read);
                ClosePseudoConsole(conpty.hpc);
                DestroyWindow(hwnd);
                UnregisterClassW(class_name.as_ptr(), hinstance);
            }
            return;
        }
    };

    // --- Step 14: programmatic echo test ----------------------------------
    // Spawn a reader thread that drains output_read into an mpsc channel.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let reader_handle = SendHandle(conpty.output_read);
    let _reader = std::thread::Builder::new()
        .name("conpty-reader".into())
        .spawn(move || {
            // Force the whole SendHandle into the closure; disjoint-capture
            // would otherwise pull out just the raw HANDLE field (which is
            // `*mut c_void` and hence not Send).
            let handle_wrapper = reader_handle;
            let h = handle_wrapper.0;
            let mut buf = [0u8; 4096];
            loop {
                let mut got: u32 = 0;
                let ok = unsafe {
                    ReadFile(
                        h,
                        buf.as_mut_ptr() as *mut _,
                        buf.len() as u32,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 || got == 0 {
                    break;
                }
                if tx.send(buf[..got as usize].to_vec()).is_err() {
                    break;
                }
            }
        })
        .expect("spawn conpty-reader thread");

    // Give the shell a moment to print its banner/prompt (pwsh emits a small
    // init sequence of terminal-mode queries even with -NoLogo -NoProfile).
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Send "echo hello-from-pwsh\r\n" down the pipe.
    let cmd: &[u8] = b"echo hello-from-pwsh\r\n";
    let mut written: u32 = 0;
    let write_ok = unsafe {
        WriteFile(
            conpty.input_write,
            cmd.as_ptr() as *const _,
            cmd.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        )
    };
    if write_ok == 0 {
        let err = unsafe { GetLastError() };
        eprintln!(
            "[14] WriteFile to ConPTY stdin failed: err={} written={}",
            err, written
        );
    } else {
        println!(
            "[14] wrote {} bytes to ConPTY stdin ({} requested)",
            written,
            cmd.len()
        );
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let mut collected: Vec<u8> = Vec::new();
    while std::time::Instant::now() < deadline {
        match rx.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(chunk) => collected.extend_from_slice(&chunk),
            Err(_) => {}
        }
        if contains_marker(&collected, b"hello-from-pwsh") {
            break;
        }
    }

    let got_echo = contains_marker(&collected, b"hello-from-pwsh");
    println!(
        "[14] ConPTY echo test: {} ({} bytes received)",
        if got_echo { "PASS" } else { "FAIL" },
        collected.len()
    );
    if !collected.is_empty() {
        let preview_end = collected.len().min(500);
        let preview = String::from_utf8_lossy(&collected[..preview_end]);
        // escape_debug renders ANSI escape bytes as \x1b etc. so the line is
        // still legible in the harness log.
        println!("[14] preview: {}", preview.escape_debug());
    }

    // --- Step 15: bounded interactive pump --------------------------------
    // Pump Win32 messages and drain any more ConPTY output through the single
    // swap-point stub for ~2 seconds. On hardware with a real surface, this
    // is where WM_CHAR → pwsh → pwsh_stdout → route_to_terminal_output →
    // ghostty_surface_* would complete the loop. Subagents can't type into
    // the window, so byte counts during this phase are usually 0; that just
    // means the loop is wired but idle — which is the point.
    let pump_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut pump_bytes: usize = 0;
    while std::time::Instant::now() < pump_deadline {
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
                if msg.message == WM_QUIT {
                    break;
                }
            }
        }
        while let Ok(chunk) = rx.try_recv() {
            pump_bytes += chunk.len();
            route_to_terminal_output(&chunk);
        }
        std::thread::sleep(std::time::Duration::from_millis(16));
    }
    println!(
        "[15] pump loop ran 2 seconds, bytes received during pump: {}",
        pump_bytes
    );

    // --- Step 16: clean shutdown ------------------------------------------
    // Order matters: we need the reader thread to unblock from its pending
    // ReadFile before we free the pipe handle it's using. `ClosePseudoConsole`
    // is documented to break the output pipe and let any outstanding read
    // return ERROR_BROKEN_PIPE, which is what we rely on.
    unsafe {
        // Clear the global first so WM_CHAR doesn't race with a closed handle.
        CONPTY_INPUT.store(std::ptr::null_mut(), Ordering::Relaxed);

        // Politely ask the shell to exit.
        let bye: &[u8] = b"exit\r\n";
        let mut written: u32 = 0;
        WriteFile(
            conpty.input_write,
            bye.as_ptr() as *const _,
            bye.len() as u32,
            &mut written,
            std::ptr::null_mut(),
        );

        // Wait up to 500ms for the shell to exit. If it doesn't, terminate.
        let wait_result = WaitForSingleObject(pi.hProcess, 500);
        // WAIT_OBJECT_0 = 0, WAIT_TIMEOUT = 258.
        if wait_result != 0 {
            let _ = TerminateProcess(pi.hProcess, 1);
            WaitForSingleObject(pi.hProcess, 500);
        }
        let mut exit_code: u32 = 0;
        GetExitCodeProcess(pi.hProcess, &mut exit_code);
        println!("[16a] shell exited with code={}", exit_code);

        // Close our writer handle — pwsh no longer reads from it.
        CloseHandle(conpty.input_write);
        println!("[16b] input_write closed");

        // Closing the PCON breaks the output pipe and unblocks the reader.
        ClosePseudoConsole(conpty.hpc);
        println!("[16c] ClosePseudoConsole returned");

        // Now the reader's ReadFile has returned. Close the read handle.
        // NOTE: we deliberately do NOT join the reader thread; on process
        // exit the OS reaps it. Joining would require `JoinHandle` handoff.
        CloseHandle(conpty.output_read);
        println!("[16d] output_read closed");

        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);

        DestroyWindow(hwnd);
        UnregisterClassW(class_name.as_ptr(), hinstance);
    }
    println!("[16] OK : clean shutdown complete");

    println!("=== probe complete ===");

    // Don't free the app or unload the DLL — runtime threads are likely
    // still running and teardown isn't what this probe is verifying.
    std::mem::forget(lib);
}
