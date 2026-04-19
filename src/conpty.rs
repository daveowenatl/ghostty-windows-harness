//! ConPTY plumbing (steps 12..=16).
//!
//! Owns the pseudo-console handle creation, the pwsh.exe spawn, and the
//! shared atomic slot that `wnd_proc` uses to forward WM_CHAR bytes into
//! pwsh's stdin.

use std::os::raw::c_void;
use std::sync::atomic::AtomicPtr;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Console::{CreatePseudoConsole, COORD, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, InitializeProcThreadAttributeList,
    UpdateProcThreadAttribute, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
    PROCESS_INFORMATION, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, STARTF_USESTDHANDLES,
    STARTUPINFOEXW,
};

// Full path to the pwsh.exe we spawn. On this VM pwsh is shipped via the
// Microsoft Store; the Start-menu shim `C:\...\WindowsApps\pwsh.exe` is a
// reparse point the Store's loader resolves — CreateProcessW does NOT resolve
// it, so we point directly at the real exe inside the package instead. If
// this is missing (different pwsh version), fall back to cmd.exe via COMSPEC.
pub const PWSH_PATH: &str =
    r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.6.0.0_arm64__8wekyb3d8bbwe\pwsh.exe";
pub const FALLBACK_SHELL: &str = r"C:\Windows\System32\cmd.exe";

/// Handle we want sharing between threads. `HANDLE` is `isize`, which is `Send`
/// already, but we wrap it to emphasise that crossing a thread boundary is an
/// intentional promise that the other side won't double-close or race.
#[derive(Copy, Clone)]
pub struct SendHandle(pub HANDLE);
unsafe impl Send for SendHandle {}

pub struct ConPty {
    pub hpc: HPCON,
    /// We write into this; pwsh sees it as stdin.
    pub input_write: HANDLE,
    /// pwsh writes stdout into this; we read from it.
    pub output_read: HANDLE,
}

/// Thread-safe slot for the ConPTY input-write handle. `wnd_proc` reads it on
/// the message-loop thread to forward WM_CHAR bytes into pwsh's stdin. Stored
/// as `*mut c_void` because `HANDLE` = `isize` doesn't fit naturally into an
/// AtomicPtr without a cast, but the underlying bits are the raw HANDLE value.
pub static CONPTY_INPUT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

pub unsafe fn create_conpty(cols: i16, rows: i16) -> Result<ConPty, u32> {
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
pub unsafe fn spawn_pwsh(conpty: &ConPty) -> Result<(PROCESS_INFORMATION, Vec<u8>), u32> {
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
pub fn contains_marker(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}
