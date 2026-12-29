use crate::config;
use crate::downloader;
use crate::manifest::{self, ProjectEntry};
use crate::process;
use crate::registry::{self, RegistryHive, UninstallRegistration};
use crate::shortcuts;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};

pub const SELF_UNINSTALL_KEY: &str = "KerkenezInstaller";
pub const SELF_RUN_VALUE: &str = "KerkenezInstaller";
pub const SELF_DISPLAY_NAME: &str = "Kerkenez Installer";
pub const SELF_SHORTCUT_NAME: &str = "Kerkenez Installer";
pub const SELF_REPO_URL: &str = "https://github.com/KerkenezDev/KerkenezInstaller";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_bytes(s: &str) -> Vec<u8> {
    let w = to_wide(s);
    let mut b = Vec::with_capacity(w.len() * 2);
    for u in w {
        b.extend_from_slice(&u.to_le_bytes());
    }
    b
}

fn current_yyyymmdd() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}{m:02}{d:02}")
}

/// Returns `true` when running from a dev build directory (`\target\debug\` or `\target\release\`).
pub fn is_dev_build_path(exe_path: &Path) -> bool {
    let s = exe_path.to_string_lossy().to_ascii_lowercase();
    s.contains(r"\target\debug\") || s.contains(r"\target\release\")
}

/// Default per-user permanent installation directory for Kerkenez Installer itself.
pub fn default_self_install_dir() -> PathBuf {
    config::default_install_root().join(SELF_UNINSTALL_KEY)
}

/// Pure helper: returns `true` when `exe_path` is outside `default_dir` and not a Cargo dev build.
pub fn needs_relocation_for_path(exe_path: &Path, default_dir: &Path) -> bool {
    if is_dev_build_path(exe_path) {
        return false;
    }
    let Some(parent) = exe_path.parent() else {
        return false;
    };
    let a = parent
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    let b = default_dir
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase();
    a != b
}

/// Returns `true` when Kerkenez Installer was launched from outside its permanent folder (e.g. `Downloads\`).
pub fn needs_relocation() -> bool {
    let Ok(exe_path) = std::env::current_exe() else {
        return false;
    };
    needs_relocation_for_path(&exe_path, &default_self_install_dir())
}

/// Copies the running binary into `%LOCALAPPDATA%\Programs\Kerkenez\KerkenezInstaller\KerkenezInstaller.exe`,
/// points shortcuts and optional Windows startup check to that permanent copy, and launches it.
pub fn relocate_to_default_dir(
    startup_check: bool,
    start_menu: bool,
    desktop: bool,
) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let target_dir = default_self_install_dir();
    fs::create_dir_all(&target_dir)
        .map_err(|e| format!("failed creating {}: {e}", target_dir.display()))?;
    let target_exe = target_dir.join("KerkenezInstaller.exe");
    fs::copy(&current, &target_exe)
        .map_err(|e| format!("failed copying to {}: {e}", target_exe.display()))?;

    let _ = create_self_shortcuts_for_exe(&target_exe, start_menu, desktop);
    let _ = set_startup_enabled_for_exe(startup_check, &target_exe);
    process::launch_process(&target_exe, false)?;
    Ok(target_exe)
}

/// Computes the sibling `_new` and `_old` paths for self-update.
pub fn self_update_paths(target_exe: &Path) -> (PathBuf, PathBuf) {
    let dir = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let name = target_exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("KerkenezInstaller.exe");
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("KerkenezInstaller");
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("exe");
    (
        dir.join(format!("{stem}_new.{ext}")),
        dir.join(format!("{stem}_old.{ext}")),
    )
}

/// Registers/heals `HKCU\...\Uninstall\KerkenezInstaller` and cleans up any leftover `_new.exe`.
/// Skips registry overwrite when running directly from a Cargo `target\` build folder.
pub fn register_or_heal_self() {
    let Ok(exe_path) = std::env::current_exe() else {
        return;
    };
    if is_dev_build_path(&exe_path) {
        return;
    }

    // Clean up any leftover staged _new binary from a completed self-update.
    let (new_path, _) = self_update_paths(&exe_path);
    if new_path.is_file() {
        let _ = fs::remove_file(&new_path);
    }

    let install_dir = exe_path
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let exe_str = exe_path.to_string_lossy().to_string();
    let size_kb = fs::metadata(&exe_path)
        .map(|m| ((m.len() + 1023) / 1024).clamp(1, u32::MAX as u64) as u32)
        .unwrap_or(1);

    let reg = UninstallRegistration {
        display_name: SELF_DISPLAY_NAME.into(),
        display_version: env!("CARGO_PKG_VERSION").into(),
        publisher: "KerkenezDev".into(),
        install_location: install_dir,
        display_icon: format!("{exe_str},0"),
        uninstall_string: format!("\"{exe_str}\" --uninstall"),
        quiet_uninstall_string: format!("\"{exe_str}\" --uninstall --quiet"),
        url_info_about: SELF_REPO_URL.into(),
        install_date: current_yyyymmdd(),
        estimated_size_kb: size_kb,
    };
    let _ = registry::write_uninstall_entry(RegistryHive::Hkcu, SELF_UNINSTALL_KEY, &reg);

    // Heal existing shortcuts only (never recreate deleted ones).
    if let Some(sm_dir) = shortcuts::start_menu_kerkenez_dir() {
        let _ = shortcuts::heal_shortcut_if_exists(
            &sm_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")),
            &exe_path,
        );
    }
    if let Some(dt_dir) = shortcuts::desktop_dir() {
        let _ = shortcuts::heal_shortcut_if_exists(
            &dt_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")),
            &exe_path,
        );
    }
}

pub fn create_self_shortcuts(start_menu: bool, desktop: bool) -> Result<(), String> {
    let exe_path = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    create_self_shortcuts_for_exe(&exe_path, start_menu, desktop)
}

pub fn create_self_shortcuts_for_exe(
    exe_path: &Path,
    start_menu: bool,
    desktop: bool,
) -> Result<(), String> {
    if start_menu {
        if let Some(sm_dir) = shortcuts::start_menu_kerkenez_dir() {
            shortcuts::create_shortcut(
                &sm_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")),
                exe_path,
                "Kerkenez Installer — Suite Updater & Installer",
            )?;
        }
    }
    if desktop {
        if let Some(dt_dir) = shortcuts::desktop_dir() {
            shortcuts::create_shortcut(
                &dt_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")),
                exe_path,
                "Kerkenez Installer — Suite Updater & Installer",
            )?;
        }
    }
    Ok(())
}

pub fn is_startup_enabled() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return false;
    }
    let val_name = to_wide(SELF_RUN_VALUE);
    let mut len: u32 = 0;
    let q = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut len),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    q == ERROR_SUCCESS && len > 0
}

pub fn set_startup_enabled(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    set_startup_enabled_for_exe(enabled, &exe)
}

pub fn set_startup_enabled_for_exe(enabled: bool, exe: &Path) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ | KEY_WRITE,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW(Run) failed: {rc:?}"));
    }

    let val_name = to_wide(SELF_RUN_VALUE);
    let res = if enabled {
        let cmd = format!("\"{}\" --startup-check", exe.to_string_lossy());
        let data = wide_bytes(&cmd);
        let sr = unsafe {
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(&data))
        };
        if sr == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("RegSetValueExW(Run) failed: {sr:?}"))
        }
    } else {
        let dr = unsafe { RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr())) };
        if dr == ERROR_SUCCESS || dr == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW(Run) failed: {dr:?}"))
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

pub fn uninstall_self() -> Result<(), String> {
    let _ = set_startup_enabled(false);
    let _ = registry::delete_uninstall_entry(RegistryHive::Hkcu, SELF_UNINSTALL_KEY);
    if let Some(sm_dir) = shortcuts::start_menu_kerkenez_dir() {
        let _ = fs::remove_file(sm_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")));
    }
    if let Some(dt_dir) = shortcuts::desktop_dir() {
        let _ = fs::remove_file(dt_dir.join(format!("{SELF_SHORTCUT_NAME}.lnk")));
    }
    Ok(())
}

/// Downloads & SHA-256 verifies `KerkenezInstaller_new.exe` without launching it yet.
pub fn stage_self_update_only(project: &ProjectEntry) -> Result<PathBuf, String> {
    let target_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let install = project
        .install
        .as_ref()
        .ok_or_else(|| "KerkenezInstaller release missing install metadata".to_string())?;
    let asset_name = install
        .asset
        .as_deref()
        .unwrap_or("KerkenezInstaller.exe");
    let asset = manifest::find_asset(project, asset_name)
        .ok_or_else(|| format!("asset '{asset_name}' not found in latest release"))?;

    let (new_path, _) = self_update_paths(&target_exe);
    downloader::download_verified_asset(&project.repo, asset, &new_path, 60_000)
        .map_err(|e| format!("self-update download failed: {e}"))?;
    Ok(new_path)
}

/// Spawns a previously staged `KerkenezInstaller_new.exe` with `--finish-self-update`.
pub fn spawn_finish_self_update(staged_new: &Path) -> Result<(), String> {
    let target_exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let pid = std::process::id();
    Command::new(staged_new)
        .args([
            "--finish-self-update",
            "--target",
            &target_exe.to_string_lossy(),
            "--pid",
            &pid.to_string(),
        ])
        .spawn()
        .map_err(|e| format!("failed launching staged self-updater: {e}"))?;
    Ok(())
}

/// Downloads & SHA-256 verifies `KerkenezInstaller_new.exe` and spawns it with `--finish-self-update`.
pub fn start_self_update(project: &ProjectEntry) -> Result<(), String> {
    let new_path = stage_self_update_only(project)?;
    spawn_finish_self_update(&new_path)
}

/// Pure file swap helper used by `finish_self_update` and unit tests.
/// Retries `fs::rename` briefly to ride out transient Defender/OS handle locks after parent exit.
pub fn swap_self_binary(current_new_exe: &Path, target_exe: &Path) -> Result<(), String> {
    let (_, old_path) = self_update_paths(target_exe);
    let had_target = target_exe.exists();
    if had_target {
        if old_path.exists() {
            let _ = fs::remove_file(&old_path);
        }
        let mut last_err = None;
        for attempt in 0..10 {
            match fs::rename(target_exe, &old_path) {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 9 {
                        thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        }
        if let Some(e) = last_err {
            return Err(format!(
                "failed backing up {} -> {}: {e}",
                target_exe.display(),
                old_path.display()
            ));
        }
    }
    if let Err(e) = fs::copy(current_new_exe, target_exe) {
        if had_target && old_path.exists() && !target_exe.exists() {
            let _ = fs::rename(&old_path, target_exe);
        }
        return Err(format!("failed copying new binary to {}: {e}", target_exe.display()));
    }
    Ok(())
}

/// Waits for `parent_pid` to exit, swaps `current_exe` into `target_exe` (keeping 1 `_old` backup),
/// and relaunches `target_exe`.
pub fn finish_self_update(target_exe: &Path, parent_pid: u32) -> Result<(), String> {
    if parent_pid != 0 {
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, parent_pid) {
                let _ = WaitForSingleObject(handle, 6_000);
                let _ = CloseHandle(handle);
            }
        }
    }
    let current_new = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    swap_self_binary(&current_new, target_exe)?;
    process::launch_process(target_exe, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_self_update_paths_and_detects_dev_build() {
        let target = Path::new(r"C:\Apps\KerkenezInstaller\KerkenezInstaller.exe");
        let (n, o) = self_update_paths(target);
        assert_eq!(n, Path::new(r"C:\Apps\KerkenezInstaller\KerkenezInstaller_new.exe"));
        assert_eq!(o, Path::new(r"C:\Apps\KerkenezInstaller\KerkenezInstaller_old.exe"));

        assert!(is_dev_build_path(Path::new(r"C:\repo\target\release\KerkenezInstaller.exe")));
        assert!(is_dev_build_path(Path::new(r"C:\repo\target\debug\KerkenezInstaller.exe")));
        assert!(!is_dev_build_path(target));

        let def_dir = Path::new(r"C:\Users\Me\AppData\Local\Programs\Kerkenez\KerkenezInstaller");
        assert!(needs_relocation_for_path(
            Path::new(r"C:\Users\Me\Downloads\KerkenezInstaller.exe"),
            def_dir
        ));
        assert!(!needs_relocation_for_path(
            Path::new(r"C:\Users\Me\AppData\Local\Programs\Kerkenez\KerkenezInstaller\KerkenezInstaller.exe"),
            def_dir
        ));
        assert!(!needs_relocation_for_path(
            Path::new(r"C:\repo\target\release\KerkenezInstaller.exe"),
            def_dir
        ));
    }

    #[test]
    fn swap_self_binary_rotates_one_old_backup() {
        let dir = std::env::temp_dir().join(format!("ki_self_swap_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let target = dir.join("KerkenezInstaller.exe");
        let staged = dir.join("KerkenezInstaller_new.exe");
        let old = dir.join("KerkenezInstaller_old.exe");

        fs::write(&target, b"old-v1").unwrap();
        fs::write(&staged, b"new-v2").unwrap();
        swap_self_binary(&staged, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-v2");
        assert_eq!(fs::read(&old).unwrap(), b"old-v1");

        // Second update rotates backup to v2.
        fs::write(&staged, b"new-v3").unwrap();
        swap_self_binary(&staged, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new-v3");
        assert_eq!(fs::read(&old).unwrap(), b"new-v2");

        let _ = fs::remove_dir_all(&dir);
    }
}
