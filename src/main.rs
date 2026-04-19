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

mod ghostty;

use libloading::{Library, Symbol};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, HINSTANCE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT,
    WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, COORD, HPCON,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, TerminateProcess, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES,
    STARTUPINFOEXW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
    PostQuitMessage, RegisterClassExW, ShowWindow, TranslateMessage, UnregisterClassW,
    CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, MSG, PM_REMOVE, SW_SHOWNA, WM_CHAR, WM_CLOSE,
    WM_DESTROY, WM_QUIT, WNDCLASSEXW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

const DLL_PATH: &str =
    r"C:\Users\DAVEOWEN\ghostty-local\zig-out\lib\ghostty-internal.dll";

// Full path to the pwsh.exe we spawn. On this VM pwsh is shipped via the
// Microsoft Store; the Start-menu shim `C:\...\WindowsApps\pwsh.exe` is a
// reparse point the Store's loader resolves — CreateProcessW does NOT resolve
// it, so we point directly at the real exe inside the package instead. If
// this is missing (different pwsh version), fall back to cmd.exe via COMSPEC.
const PWSH_PATH: &str =
    r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.0.0_arm64__8wekyb3d8bbwe\pwsh.exe";
const FALLBACK_SHELL: &str = r"C:\Windows\System32\cmd.exe";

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
// ConPTY plumbing (steps 12..=16).
// ---------------------------------------------------------------------------

/// Handle we want sharing between threads. `HANDLE` is `isize`, which is `Send`
/// already, but we wrap it to emphasise that crossing a thread boundary is an
/// intentional promise that the other side won't double-close or race.
#[derive(Copy, Clone)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

struct ConPty {
    hpc: HPCON,
    /// We write into this; pwsh sees it as stdin.
    input_write: HANDLE,
    /// pwsh writes stdout into this; we read from it.
    output_read: HANDLE,
}

/// Thread-safe slot for the ConPTY input-write handle. `wnd_proc` reads it on
/// the message-loop thread to forward WM_CHAR bytes into pwsh's stdin. Stored
/// as `*mut c_void` because `HANDLE` = `isize` doesn't fit naturally into an
/// AtomicPtr without a cast, but the underlying bits are the raw HANDLE value.
static CONPTY_INPUT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

unsafe fn create_conpty(cols: i16, rows: i16) -> Result<ConPty, u32> {
    let mut input_read: HANDLE = INVALID_HANDLE_VALUE;
    let mut input_write: HANDLE = INVALID_HANDLE_VALUE;
    let mut output_read: HANDLE = INVALID_HANDLE_VALUE;
    let mut output_write: HANDLE = INVALID_HANDLE_VALUE;

    if CreatePipe(&mut input_read, &mut input_write, std::ptr::null(), 0) == 0 {
        return Err(GetLastError());
    }
    if CreatePipe(&mut output_read, &mut output_write, std::ptr::null(), 0) == 0 {
        let err = GetLastError();
        CloseHandle(input_read);
        CloseHandle(input_write);
        return Err(err);
    }

    let size = COORD { X: cols, Y: rows };
    let mut hpc: HPCON = 0;
    let hr = CreatePseudoConsole(size, input_read, output_write, 0, &mut hpc);
    // CreatePseudoConsole dupes the handles internally, so we close our copies
    // of the ConPTY-facing ends immediately. We keep input_write (us → ConPTY)
    // and output_read (ConPTY → us).
    CloseHandle(input_read);
    CloseHandle(output_write);
    if hr != 0 {
        CloseHandle(input_write);
        CloseHandle(output_read);
        return Err(hr as u32);
    }

    Ok(ConPty {
        hpc,
        input_write,
        output_read,
    })
}

/// Spawn pwsh.exe attached to the given ConPTY. Returns the PROCESS_INFORMATION
/// plus the heap buffer holding the attribute list (kept alive until after
/// DeleteProcThreadAttributeList below).
unsafe fn spawn_pwsh(conpty: &ConPty) -> Result<(PROCESS_INFORMATION, Vec<u8>), u32> {
    // 1. Query the required attribute-list size.
    let mut size: usize = 0;
    let _ = InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
    // That call deliberately fails with ERROR_INSUFFICIENT_BUFFER (122) and
    // writes the required byte count into `size`; that's the documented usage.

    // 2. Allocate the buffer. A Vec<u8> is naturally 8-byte aligned from the
    //    allocator on Windows which matches the list's alignment requirement.
    let mut attr_buf: Vec<u8> = vec![0u8; size];

    // 3. Initialise.
    if InitializeProcThreadAttributeList(attr_buf.as_mut_ptr() as *mut _, 1, 0, &mut size) == 0 {
        return Err(GetLastError());
    }

    // 4. Attach PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE = the HPCON value.
    //    Important Windows quirk: for this specific attribute, `lpValue`
    //    receives the HPCON value *directly* (cast to pointer) rather than
    //    a pointer-to-HPCON. Matches the official MS sample
    //    (learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session)
    //    and portable-pty's implementation. Passing `&hpc` silently causes
    //    the child to die with STATUS_DLL_INIT_FAILED (0xC0000142), because
    //    the attribute list then stores a stack-address which refers to a
    //    garbage HPCON by the time the kernel dereferences it.
    if UpdateProcThreadAttribute(
        attr_buf.as_mut_ptr() as *mut _,
        0,
        PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
        conpty.hpc as *const c_void,
        std::mem::size_of::<HPCON>(),
        std::ptr::null_mut(),
        std::ptr::null(),
    ) == 0
    {
        let err = GetLastError();
        DeleteProcThreadAttributeList(attr_buf.as_mut_ptr() as *mut _);
        return Err(err);
    }

    // 5. STARTUPINFOEXW. cb must be the size of the extended struct.
    //    Per portable-pty, set STARTF_USESTDHANDLES with INVALID handles so
    //    the child doesn't accidentally inherit our redirected stdio; the
    //    ConPTY drives its own stdio through the attribute-list binding.
    let mut si: STARTUPINFOEXW = std::mem::zeroed();
    si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
    si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
    si.lpAttributeList = attr_buf.as_mut_ptr() as *mut _;

    // 6. Command line. CreateProcessW's lpCommandLine must be mutable because
    //    the kernel is allowed to scribble into it. Quote the exe because the
    //    path contains spaces (Program Files).
    //
    //    Prefer pwsh if present; fall back to cmd.exe otherwise.
    let use_pwsh = std::path::Path::new(PWSH_PATH).exists();
    let cmdline = if use_pwsh {
        format!("\"{}\" -NoLogo -NoProfile", PWSH_PATH)
    } else {
        // cmd.exe /Q disables command echo so each typed line isn't repeated
        // before the output.
        format!("\"{}\" /Q", FALLBACK_SHELL)
    };
    println!("[13] cmdline: {}", cmdline);
    let mut cmdline_w: Vec<u16> = cmdline
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
    let ok = CreateProcessW(
        std::ptr::null(),
        cmdline_w.as_mut_ptr(),
        std::ptr::null(),
        std::ptr::null(),
        // bInheritHandles: MSDN's CreatePseudoConsole sample uses FALSE here
        // because the pseudoconsole dupes its handles internally; inheriting
        // our copies would leak them. Verified behaviour against the official
        // sample at learn.microsoft.com/en-us/windows/console/creating-a-pseudoconsole-session.
        0,
        EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
        std::ptr::null(),
        std::ptr::null(),
        &si.StartupInfo as *const _,
        &mut pi,
    );

    // The attribute list has been consumed by CreateProcessW. We *must* still
    // Delete + free it; we hand `attr_buf` back up so the caller owns the
    // lifetime of the bytes until after DeleteProcThreadAttributeList runs.
    if ok == 0 {
        let err = GetLastError();
        DeleteProcThreadAttributeList(attr_buf.as_mut_ptr() as *mut _);
        return Err(err);
    }

    Ok((pi, attr_buf))
}

/// Scan a buffer for a literal marker substring. Handy for the echo test —
/// pwsh wraps its output in a stream of ANSI escapes, so exact-match is out.
fn contains_marker(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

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

// ---------------------------------------------------------------------------
// Win32 helpers.
// ---------------------------------------------------------------------------

unsafe extern "system" fn wnd_proc(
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
