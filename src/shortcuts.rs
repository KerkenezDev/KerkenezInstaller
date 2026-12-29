use std::path::{Path, PathBuf};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, LPARAM, RPC_E_CHANGED_MODE, S_FALSE, S_OK, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};
use windows::Win32::UI::Shell::{
    FOLDERID_Desktop, FOLDERID_Programs, IShellLinkW, SHGetKnownFolderPath, ShellLink,
    KNOWN_FOLDER_FLAG, SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let should_uninit = hr == S_OK || hr == S_FALSE;
        let _ = RPC_E_CHANGED_MODE;
        Self { should_uninit }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn known_folder(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.as_ptr() as *const _));
        s.map(PathBuf::from)
    }
}

/// Returns `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Kerkenez`.
pub fn start_menu_kerkenez_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Programs).map(|p| p.join("Kerkenez"))
}

/// Returns `%USERPROFILE%\Desktop`.
pub fn desktop_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop)
}

/// Creates or overwrites a `.lnk` shortcut via pure Win32 COM (`IShellLinkW` + `IPersistFile`).
pub fn create_shortcut(
    lnk_path: &Path,
    target_exe: &Path,
    description: &str,
) -> Result<(), String> {
    if let Some(parent) = lnk_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create shortcut folder {}: {e}", parent.display()))?;
    }

    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance(ShellLink) failed: {e}"))?;

        let target_w = to_wide(&target_exe.to_string_lossy());
        link.SetPath(PCWSTR(target_w.as_ptr()))
            .map_err(|e| format!("IShellLinkW::SetPath failed: {e}"))?;

        if let Some(work_dir) = target_exe.parent() {
            let wd_w = to_wide(&work_dir.to_string_lossy());
            link.SetWorkingDirectory(PCWSTR(wd_w.as_ptr()))
                .map_err(|e| format!("IShellLinkW::SetWorkingDirectory failed: {e}"))?;
        }

        link.SetIconLocation(PCWSTR(target_w.as_ptr()), 0)
            .map_err(|e| format!("IShellLinkW::SetIconLocation failed: {e}"))?;

        if !description.is_empty() {
            let desc_w = to_wide(description);
            let _ = link.SetDescription(PCWSTR(desc_w.as_ptr()));
        }

        let persist: IPersistFile = link
            .cast()
            .map_err(|e| format!("cast to IPersistFile failed: {e}"))?;
        let lnk_w = to_wide(&lnk_path.to_string_lossy());
        persist
            .Save(PCWSTR(lnk_w.as_ptr()), true)
            .map_err(|e| format!("IPersistFile::Save({}) failed: {e}", lnk_path.display()))?;
    }
    Ok(())
}

/// Reads an existing `.lnk`'s target path (empty string on failure).
pub fn read_shortcut_target(lnk_path: &Path) -> Option<PathBuf> {
    if !lnk_path.is_file() {
        return None;
    }
    let _com = ComGuard::init();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let lnk_w = to_wide(&lnk_path.to_string_lossy());
        persist.Load(PCWSTR(lnk_w.as_ptr()), STGM_READ).ok()?;

        let mut buf = vec![0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .ok()?;
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if end == 0 {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
    }
}

/// Heals an existing shortcut ONLY if it already exists on disk and its target/working dir changed.
/// Never recreates shortcuts that the user intentionally deleted.
pub fn heal_shortcut_if_exists(lnk_path: &Path, new_target_exe: &Path) -> Result<bool, String> {
    if !lnk_path.is_file() {
        return Ok(false);
    }
    let current = read_shortcut_target(lnk_path);
    let desired = new_target_exe.to_string_lossy();
    let matches = current
        .as_ref()
        .map(|p| p.to_string_lossy().eq_ignore_ascii_case(&desired))
        .unwrap_or(false);
    if matches {
        return Ok(false);
    }
    create_shortcut(lnk_path, new_target_exe, "")?;
    Ok(true)
}

fn normalize_path_entry(p: &str) -> String {
    p.trim()
        .trim_matches('"')
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

/// Pure helper returning `Some(new_path)` when `dir` is not already present in `current_path`.
pub fn append_path_if_missing(current_path: &str, dir: &str) -> Option<String> {
    let target_norm = normalize_path_entry(dir);
    if target_norm.is_empty() {
        return None;
    }
    let trimmed_dir = dir.trim().trim_end_matches(['\\', '/']);
    let exists = current_path
        .split(';')
        .any(|entry| normalize_path_entry(entry) == target_norm);
    if exists {
        return None;
    }
    if current_path.trim().is_empty() {
        Some(trimmed_dir.to_string())
    } else if current_path.ends_with(';') {
        Some(format!("{current_path}{trimmed_dir}"))
    } else {
        Some(format!("{current_path};{trimmed_dir}"))
    }
}

/// Ensures `dir` is present in `HKCU\Environment\Path` (`REG_EXPAND_SZ`) and broadcasts `WM_SETTINGCHANGE`.
pub fn ensure_dir_in_user_path(dir: &Path) -> Result<bool, String> {
    let env_subkey = to_wide("Environment");
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(env_subkey.as_ptr()),
            Some(0),
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW(HKCU\\Environment) failed: {rc:?}"));
    }

    let path_val_w = to_wide("Path");
    let mut val_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(path_val_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
    };

    let current = if q1 == ERROR_FILE_NOT_FOUND {
        String::new()
    } else if q1 == ERROR_SUCCESS && (val_type == REG_SZ || val_type == REG_EXPAND_SZ) && byte_len > 0
    {
        let mut buf = vec![0u16; (byte_len as usize + 1) / 2];
        let mut actual = (buf.len() * 2) as u32;
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(path_val_w.as_ptr()),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut actual),
            )
        };
        if q2 != ERROR_SUCCESS {
            unsafe {
                let _ = RegCloseKey(hkey);
            }
            return Err(format!("RegQueryValueExW(Path) failed: {q2:?}"));
        }
        let chars = (actual as usize) / 2;
        let slice = &buf[..chars.min(buf.len())];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        String::from_utf16_lossy(&slice[..end])
    } else if q1 == ERROR_SUCCESS {
        String::new()
    } else {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return Err(format!("RegQueryValueExW(Path) failed: {q1:?}"));
    };

    let dir_str = dir.to_string_lossy();
    let Some(updated) = append_path_if_missing(&current, &dir_str) else {
        unsafe {
            let _ = RegCloseKey(hkey);
        }
        return Ok(false);
    };

    let wide = to_wide(&updated);
    let mut bytes = Vec::with_capacity(wide.len() * 2);
    for u in wide {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let set_rc = unsafe {
        RegSetValueExW(
            hkey,
            PCWSTR(path_val_w.as_ptr()),
            Some(0),
            REG_EXPAND_SZ,
            Some(&bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if set_rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW(Path) failed: {set_rc:?}"));
    }

    // Notify Explorer & shells that HKCU\Environment changed.
    let env_name = to_wide("Environment");
    let mut result: usize = 0;
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(env_name.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            2_000,
            Some(&mut result),
        );
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_append_deduplicates_case_and_trailing_slash() {
        assert_eq!(
            append_path_if_missing(r"C:\Windows;C:\Users\A\AppData\Local\Programs\Kerkenez\bin\", r"c:\users\a\appdata\local\programs\kerkenez\bin"),
            None
        );
        assert_eq!(
            append_path_if_missing(r"C:\Windows", r"C:\Apps\bin"),
            Some(r"C:\Windows;C:\Apps\bin".to_string())
        );
        assert_eq!(
            append_path_if_missing(r"", r"C:\Apps\bin\"),
            Some(r"C:\Apps\bin".to_string())
        );
    }

    #[test]
    fn com_creates_and_heals_shortcut_without_recreating_missing() {
        let dir = std::env::temp_dir().join(format!("ki_lnk_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Resolve 8.3 short paths (e.g. RUNNER~1 on GitHub Actions) to match COM IShellLink::GetPath.
        let dir = std::fs::canonicalize(&dir)
            .map(|p| PathBuf::from(p.to_string_lossy().trim_start_matches(r"\\?\")))
            .unwrap_or(dir);

        let target1 = dir.join("App1.exe");
        let target2 = dir.join("App2.exe");
        std::fs::write(&target1, b"stub1").unwrap();
        std::fs::write(&target2, b"stub2").unwrap();

        let lnk = dir.join("TestApp.lnk");
        let missing = dir.join("Deleted.lnk");

        // Healing missing shortcut does not recreate it.
        assert!(!heal_shortcut_if_exists(&missing, &target1).unwrap());
        assert!(!missing.exists());

        // Creating and healing existing shortcut works.
        create_shortcut(&lnk, &target1, "Test description").unwrap();
        assert!(lnk.is_file());
        let read1 = read_shortcut_target(&lnk).unwrap();
        assert!(read1.to_string_lossy().eq_ignore_ascii_case(&target1.to_string_lossy()));

        // No change needed if target already matches.
        assert!(!heal_shortcut_if_exists(&lnk, &target1).unwrap());

        // Updates target when moved.
        assert!(heal_shortcut_if_exists(&lnk, &target2).unwrap());
        let read2 = read_shortcut_target(&lnk).unwrap();
        assert!(read2.to_string_lossy().eq_ignore_ascii_case(&target2.to_string_lossy()));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
