use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TokenElevation, TokenPrimary,
    TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    CreateProcessW, CreateProcessWithTokenW, GetCurrentProcess, GetExitCodeProcess, OpenProcess,
    OpenProcessToken, QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject,
    CREATE_NEW_PROCESS_GROUP, LOGON_WITH_PROFILE, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, ShellExecuteW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetShellWindow, GetWindowThreadProcessId, PostMessageW, SW_SHOWNORMAL, WM_CLOSE,
};

const WAIT_OBJECT_0_U32: u32 = 0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunningProcess {
    pub pid: u32,
    pub exe_name: String,
    pub exe_path: Option<PathBuf>,
    pub is_elevated: bool,
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn is_current_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let _tg = HandleGuard(token);
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        ok && elev.TokenIsElevated != 0
    }
}

/// Checks whether the current process can create and remove a file in `dir` (or its nearest existing ancestor).
pub fn is_directory_writable(dir: &Path) -> bool {
    let mut probe_dir = dir;
    while !probe_dir.exists() {
        match probe_dir.parent() {
            Some(p) if !p.as_os_str().is_empty() => probe_dir = p,
            _ => return false,
        }
    }
    let probe_file = probe_dir.join(format!(
        ".ki_write_probe_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe_file)
    {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe_file);
            true
        }
        Err(_) => false,
    }
}

fn query_process_path_and_elevation(pid: u32) -> (Option<PathBuf>, bool) {
    unsafe {
        let proc_res = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid);
        let proc_handle = match proc_res {
            Ok(h) => h,
            Err(e) => {
                let elevated = e.code() == ERROR_ACCESS_DENIED.to_hresult();
                return (None, elevated);
            }
        };
        let _pg = HandleGuard(proc_handle);

        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        let exe_path = if QueryFullProcessImageNameW(
            proc_handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
        } else {
            None
        };

        let mut token = HANDLE::default();
        let is_elevated = match OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token) {
            Ok(()) => {
                let _tg = HandleGuard(token);
                let mut elev = TOKEN_ELEVATION::default();
                let mut ret_len = 0u32;
                let ok = GetTokenInformation(
                    token,
                    TokenElevation,
                    Some(&mut elev as *mut TOKEN_ELEVATION as *mut c_void),
                    std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                    &mut ret_len,
                )
                .is_ok();
                ok && elev.TokenIsElevated != 0
            }
            Err(e) => e.code() == ERROR_ACCESS_DENIED.to_hresult(),
        };

        (exe_path, is_elevated)
    }
}

/// Finds running processes matching `process_names` (case-insensitive).
/// If `expected_dir` is provided and a process's full path is readable, filters to that directory
/// (still matching if the path is unreadable due to elevation so elevated instances are never missed).
pub fn find_running_processes(
    process_names: &[String],
    expected_dir: Option<&Path>,
) -> Vec<RunningProcess> {
    if process_names.is_empty() {
        return Vec::new();
    }
    let my_pid = std::process::id();
    let expected_norm = expected_dir.map(|d| {
        d.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_ascii_lowercase()
    });

    let mut found = Vec::new();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let _sg = HandleGuard(snap);

        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_err() {
            return found;
        }

        loop {
            let pid = entry.th32ProcessID;
            if pid != 0 && pid != my_pid {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe_name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                let name_matches = process_names
                    .iter()
                    .any(|p| p.eq_ignore_ascii_case(&exe_name));

                if name_matches {
                    let (exe_path, is_elevated) = query_process_path_and_elevation(pid);
                    let dir_ok = match (&expected_norm, &exe_path) {
                        (Some(exp), Some(actual)) => actual
                            .parent()
                            .map(|p| {
                                p.to_string_lossy()
                                    .trim_end_matches(['\\', '/'])
                                    .to_ascii_lowercase()
                                    == *exp
                            })
                            .unwrap_or(false),
                        _ => true,
                    };
                    if dir_ok {
                        found.push(RunningProcess {
                            pid,
                            exe_name,
                            exe_path,
                            is_elevated,
                        });
                    }
                }
            }

            if Process32NextW(snap, &mut entry).is_err() {
                break;
            }
        }
    }
    found
}

struct EnumCloseData<'a> {
    pids: &'a [u32],
}

unsafe extern "system" fn enum_close_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let data = &*(lparam.0 as *const EnumCloseData<'_>);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if data.pids.contains(&pid) {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
    BOOL(1)
}

/// Gracefully closes target PIDs via `WM_CLOSE`, waits up to `timeout_ms`, then falls back to `TerminateProcess`.
pub fn graceful_stop_processes(pids: &[u32], timeout_ms: u32) -> Result<(), String> {
    if pids.is_empty() {
        return Ok(());
    }

    unsafe {
        let data = EnumCloseData { pids };
        let _ = EnumWindows(
            Some(enum_close_proc),
            LPARAM(&data as *const EnumCloseData<'_> as isize),
        );
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
    let mut remaining: Vec<u32> = pids.to_vec();

    while !remaining.is_empty() && Instant::now() < deadline {
        remaining.retain(|&pid| is_pid_alive(pid));
        if !remaining.is_empty() {
            std::thread::sleep(Duration::from_millis(120));
        }
    }

    // Force-terminate any stragglers.
    for pid in remaining {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) {
                let _hg = HandleGuard(handle);
                let _ = TerminateProcess(handle, 1);
                let _ = WaitForSingleObject(handle, 2_000);
            }
        }
    }

    let still_alive: Vec<u32> = pids.iter().copied().filter(|&p| is_pid_alive(p)).collect();
    if !still_alive.is_empty() {
        return Err(format!("process(es) did not exit: {still_alive:?}"));
    }
    Ok(())
}

fn is_pid_alive(pid: u32) -> bool {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let _hg = HandleGuard(handle);
        WaitForSingleObject(handle, 0).0 != WAIT_OBJECT_0_U32
    }
}

/// Launches `exe_path`, preserving the target privilege level:
/// - If we are elevated and `elevated == false`, spawns using Explorer's medium-integrity shell token.
/// - If we are non-elevated and `elevated == true`, invokes `ShellExecuteW("runas")`.
/// - Otherwise spawns directly via `CreateProcessW`.
pub fn launch_process(exe_path: &Path, elevated: bool) -> Result<(), String> {
    if !exe_path.is_file() {
        return Err(format!("executable not found: {}", exe_path.display()));
    }
    let we_are_elevated = is_current_process_elevated();

    if we_are_elevated && !elevated {
        if launch_via_shell_token(exe_path).is_ok() {
            return Ok(());
        }
    }

    if !we_are_elevated && elevated {
        let verb = to_wide("runas");
        let file = to_wide(&exe_path.to_string_lossy());
        let wd = exe_path.parent().map(|p| to_wide(&p.to_string_lossy()));
        let res = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                wd.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
                SW_SHOWNORMAL,
            )
        };
        if (res.0 as isize) <= 32 {
            return Err(format!("ShellExecuteW(runas) failed for {}", exe_path.display()));
        }
        return Ok(());
    }

    let mut cmd_w = to_wide(&format!("\"{}\"", exe_path.to_string_lossy()));
    let wd_w = exe_path.parent().map(|p| to_wide(&p.to_string_lossy()));
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NEW_PROCESS_GROUP,
            None,
            wd_w.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("CreateProcessW failed for {}: {e}", exe_path.display()))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

fn launch_via_shell_token(exe_path: &Path) -> Result<(), String> {
    unsafe {
        let shell_hwnd = GetShellWindow();
        if shell_hwnd.is_invalid() {
            return Err("GetShellWindow returned null".into());
        }
        let mut shell_pid = 0u32;
        GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
        if shell_pid == 0 {
            return Err("could not resolve Explorer shell PID".into());
        }
        let shell_proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid)
            .map_err(|e| format!("OpenProcess(Explorer) failed: {e}"))?;
        let _sp = HandleGuard(shell_proc);

        let mut shell_token = HANDLE::default();
        OpenProcessToken(
            shell_proc,
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
            &mut shell_token,
        )
        .map_err(|e| format!("OpenProcessToken(Explorer) failed: {e}"))?;
        let _st = HandleGuard(shell_token);

        let mut primary_token = HANDLE::default();
        DuplicateTokenEx(
            shell_token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary_token,
        )
        .map_err(|e| format!("DuplicateTokenEx failed: {e}"))?;
        let _pt = HandleGuard(primary_token);

        let mut cmd_w = to_wide(&format!("\"{}\"", exe_path.to_string_lossy()));
        let wd_w = exe_path.parent().map(|p| to_wide(&p.to_string_lossy()));
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        CreateProcessWithTokenW(
            primary_token,
            LOGON_WITH_PROFILE,
            PCWSTR::null(),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            CREATE_NEW_PROCESS_GROUP,
            None,
            wd_w.as_ref().map(|w| PCWSTR(w.as_ptr())).unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
        .map_err(|e| format!("CreateProcessWithTokenW failed: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(())
    }
}

/// Re-invokes the current executable elevated via UAC (`runas`), waits for completion, and returns its exit code.
pub fn run_self_elevated(args: &str) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let verb = to_wide("runas");
    let file = to_wide(&exe.to_string_lossy());
    let params = to_wide(args);

    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    unsafe {
        ShellExecuteExW(&mut info)
            .map_err(|e| format!("UAC elevation failed or cancelled: {e}"))?;
        if info.hProcess.is_invalid() {
            return Err("elevated worker handle was invalid".into());
        }
        let _hg = HandleGuard(info.hProcess);
        let _ = WaitForSingleObject(info.hProcess, u32::MAX);
        let mut exit_code = 1u32;
        let _ = GetExitCodeProcess(info.hProcess, &mut exit_code);
        Ok(exit_code)
    }
}
