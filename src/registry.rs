use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY,
    KEY_WOW64_64KEY, KEY_WRITE, REG_DWORD, REG_EXPAND_SZ, REG_OPEN_CREATE_OPTIONS, REG_SZ,
    REG_VALUE_TYPE,
};

const UNINSTALL_ROOT: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryHive {
    Hkcu,
    Hklm,
}

impl RegistryHive {
    pub fn label(self) -> &'static str {
        match self {
            RegistryHive::Hkcu => "hkcu",
            RegistryHive::Hklm => "hklm",
        }
    }

    fn root_hkey(self) -> HKEY {
        match self {
            RegistryHive::Hkcu => HKEY_CURRENT_USER,
            RegistryHive::Hklm => HKEY_LOCAL_MACHINE,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryView {
    Default,
    Native64,
    Wow6432,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledApp {
    pub key_name: String,
    pub hive: RegistryHive,
    pub view: RegistryView,
    pub display_name: Option<String>,
    pub display_version: Option<String>,
    pub install_location: Option<String>,
    pub display_icon: Option<String>,
    pub uninstall_string: Option<String>,
    pub quiet_uninstall_string: Option<String>,
    pub publisher: Option<String>,
    pub url_info_about: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UninstallRegistration {
    pub display_name: String,
    pub display_version: String,
    pub publisher: String,
    pub install_location: String,
    pub display_icon: String,
    pub uninstall_string: String,
    pub quiet_uninstall_string: String,
    pub url_info_about: String,
    pub install_date: String,
    pub estimated_size_kb: u32,
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = RegCloseKey(self.0);
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn wide_bytes(s: &str) -> Vec<u8> {
    let wide = to_wide(s);
    let mut bytes = Vec::with_capacity(wide.len() * 2);
    for u in wide {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes
}

fn query_reg_string(hkey: HKEY, value_name: &str) -> Option<String> {
    let name_w = to_wide(value_name);
    let mut val_type = REG_VALUE_TYPE(0);
    let mut byte_len: u32 = 0;

    let rc = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut byte_len),
        )
    };
    if rc != ERROR_SUCCESS || byte_len == 0 {
        return None;
    }
    if val_type != REG_SZ && val_type != REG_EXPAND_SZ {
        return None;
    }

    let u16_len = (byte_len as usize + 1) / 2;
    let mut buf = vec![0u16; u16_len];
    let mut actual_len = (buf.len() * 2) as u32;
    let rc2 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name_w.as_ptr()),
            None,
            Some(&mut val_type),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut actual_len),
        )
    };
    if rc2 != ERROR_SUCCESS {
        return None;
    }

    let chars = (actual_len as usize) / 2;
    let slice = &buf[..chars.min(buf.len())];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    let decoded = String::from_utf16_lossy(&slice[..end]).trim().to_string();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn read_open_uninstall_key(
    key_name: String,
    hive: RegistryHive,
    view: RegistryView,
    hkey: HKEY,
) -> InstalledApp {
    InstalledApp {
        key_name,
        hive,
        view,
        display_name: query_reg_string(hkey, "DisplayName"),
        display_version: query_reg_string(hkey, "DisplayVersion"),
        install_location: query_reg_string(hkey, "InstallLocation"),
        display_icon: query_reg_string(hkey, "DisplayIcon"),
        uninstall_string: query_reg_string(hkey, "UninstallString"),
        quiet_uninstall_string: query_reg_string(hkey, "QuietUninstallString"),
        publisher: query_reg_string(hkey, "Publisher"),
        url_info_about: query_reg_string(hkey, "URLInfoAbout"),
    }
}

fn view_flags(hive: RegistryHive, view: RegistryView) -> u32 {
    match (hive, view) {
        (RegistryHive::Hklm, RegistryView::Native64) => KEY_WOW64_64KEY.0,
        (RegistryHive::Hklm, RegistryView::Wow6432) => KEY_WOW64_32KEY.0,
        _ => 0,
    }
}

fn scan_uninstall_hive(
    hive: RegistryHive,
    view: RegistryView,
    prefix_filter: Option<&str>,
) -> Vec<InstalledApp> {
    let root_w = to_wide(UNINSTALL_ROOT);
    let mut root_key = HKEY::default();
    let access = windows::Win32::System::Registry::REG_SAM_FLAGS(KEY_READ.0 | view_flags(hive, view));
    let rc = unsafe {
        RegOpenKeyExW(
            hive.root_hkey(),
            PCWSTR(root_w.as_ptr()),
            Some(0),
            access,
            &mut root_key,
        )
    };
    if rc != ERROR_SUCCESS {
        return Vec::new();
    }
    let root_guard = RegKeyGuard(root_key);

    let prefix_lower = prefix_filter.map(|p| p.to_ascii_lowercase());
    let mut results = Vec::new();
    let mut index: u32 = 0;

    loop {
        let mut name_buf = vec![0u16; 512];
        let mut name_len = name_buf.len() as u32;
        let enum_rc = unsafe {
            RegEnumKeyExW(
                root_guard.0,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            )
        };
        if enum_rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if enum_rc != ERROR_SUCCESS && enum_rc != ERROR_MORE_DATA {
            index += 1;
            continue;
        }
        index += 1;

        let key_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        if let Some(ref prefix) = prefix_lower {
            if !key_name.to_ascii_lowercase().starts_with(prefix) {
                continue;
            }
        }

        let key_w = to_wide(&key_name);
        let mut sub_key = HKEY::default();
        let open_rc = unsafe {
            RegOpenKeyExW(
                root_guard.0,
                PCWSTR(key_w.as_ptr()),
                Some(0),
                access,
                &mut sub_key,
            )
        };
        if open_rc == ERROR_SUCCESS {
            let sub_guard = RegKeyGuard(sub_key);
            results.push(read_open_uninstall_key(key_name, hive, view, sub_guard.0));
        }
    }

    results
}

fn entry_priority(app: &InstalledApp) -> (u8, u8) {
    let exists_rank = app
        .install_location
        .as_deref()
        .map(|p| u8::from(Path::new(p).exists()))
        .unwrap_or(0);
    let view_rank = match (app.hive, app.view) {
        (RegistryHive::Hklm, RegistryView::Native64) => 3,
        (RegistryHive::Hkcu, _) => 2,
        (RegistryHive::Hklm, _) => 1,
    };
    (exists_rank, view_rank)
}

/// Deduplicates Uninstall entries by `key_name` (case-insensitive):
/// prefers entries whose `install_location` exists on disk, then tie-breaks
/// `Hklm/Native64` -> `Hkcu/Default` -> `Hklm/Wow6432`.
pub fn merge_uninstall_entries(entries: Vec<InstalledApp>) -> Vec<InstalledApp> {
    let mut best: HashMap<String, InstalledApp> = HashMap::new();
    for entry in entries {
        let k = entry.key_name.to_ascii_lowercase();
        match best.get(&k) {
            Some(existing) if entry_priority(existing) >= entry_priority(&entry) => {}
            _ => {
                best.insert(k, entry);
            }
        }
    }
    let mut out: Vec<InstalledApp> = best.into_values().collect();
    out.sort_by(|a, b| {
        a.key_name
            .to_ascii_lowercase()
            .cmp(&b.key_name.to_ascii_lowercase())
    });
    out
}

/// Reads a single key from `HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\<key_name>`.
pub fn read_uninstall_key(key_name: &str) -> Option<InstalledApp> {
    read_uninstall_key_in(RegistryHive::Hkcu, RegistryView::Default, key_name)
}

pub fn read_uninstall_key_in(
    hive: RegistryHive,
    view: RegistryView,
    key_name: &str,
) -> Option<InstalledApp> {
    let subkey_path = format!(r"{UNINSTALL_ROOT}\{key_name}");
    let path_w = to_wide(&subkey_path);
    let access = windows::Win32::System::Registry::REG_SAM_FLAGS(KEY_READ.0 | view_flags(hive, view));
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            hive.root_hkey(),
            PCWSTR(path_w.as_ptr()),
            Some(0),
            access,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    let guard = RegKeyGuard(hkey);
    Some(read_open_uninstall_key(
        key_name.to_string(),
        hive,
        view,
        guard.0,
    ))
}

/// Scans `HKCU\...\Uninstall` only (legacy helper).
pub fn scan_hkcu_uninstall(prefix_filter: Option<&str>) -> Vec<InstalledApp> {
    let mut out = scan_uninstall_hive(RegistryHive::Hkcu, RegistryView::Default, prefix_filter);
    out.sort_by(|a, b| {
        a.key_name
            .to_ascii_lowercase()
            .cmp(&b.key_name.to_ascii_lowercase())
    });
    out
}

/// Scans `HKCU`, `HKLM` (64-bit native), and `HKLM` (`WOW6432Node`) Uninstall keys
/// and deduplicates them deterministically.
pub fn scan_all_uninstall(prefix_filter: Option<&str>) -> Vec<InstalledApp> {
    let mut all = Vec::new();
    all.extend(scan_uninstall_hive(
        RegistryHive::Hkcu,
        RegistryView::Default,
        prefix_filter,
    ));
    all.extend(scan_uninstall_hive(
        RegistryHive::Hklm,
        RegistryView::Native64,
        prefix_filter,
    ));
    all.extend(scan_uninstall_hive(
        RegistryHive::Hklm,
        RegistryView::Wow6432,
        prefix_filter,
    ));
    merge_uninstall_entries(all)
}

fn set_reg_sz(hkey: HKEY, name: &str, value: &str) -> Result<(), String> {
    let name_w = to_wide(name);
    let data = wide_bytes(value);
    let rc = unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), Some(0), REG_SZ, Some(&data)) };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) failed: {rc:?}"));
    }
    Ok(())
}

fn set_reg_dword(hkey: HKEY, name: &str, value: u32) -> Result<(), String> {
    let name_w = to_wide(name);
    let data = value.to_le_bytes();
    let rc =
        unsafe { RegSetValueExW(hkey, PCWSTR(name_w.as_ptr()), Some(0), REG_DWORD, Some(&data)) };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegSetValueExW({name}) failed: {rc:?}"));
    }
    Ok(())
}

/// Writes or updates an Uninstall registry key in the specified hive (`HKCU` or 64-bit `HKLM`).
pub fn write_uninstall_entry(
    hive: RegistryHive,
    key_name: &str,
    reg: &UninstallRegistration,
) -> Result<(), String> {
    let subkey_path = format!(r"{UNINSTALL_ROOT}\{key_name}");
    let path_w = to_wide(&subkey_path);
    let extra = if hive == RegistryHive::Hklm {
        KEY_WOW64_64KEY.0
    } else {
        0
    };
    let access = windows::Win32::System::Registry::REG_SAM_FLAGS(KEY_READ.0 | KEY_WRITE.0 | extra);
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegCreateKeyExW(
            hive.root_hkey(),
            PCWSTR(path_w.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPEN_CREATE_OPTIONS(0),
            access,
            None,
            &mut hkey,
            None,
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!(
            "RegCreateKeyExW({}\\{subkey_path}) failed: {rc:?}",
            hive.label()
        ));
    }
    let guard = RegKeyGuard(hkey);

    set_reg_sz(guard.0, "DisplayName", &reg.display_name)?;
    set_reg_sz(guard.0, "DisplayVersion", &reg.display_version)?;
    set_reg_sz(guard.0, "Publisher", &reg.publisher)?;
    set_reg_sz(guard.0, "InstallLocation", &reg.install_location)?;
    set_reg_sz(guard.0, "DisplayIcon", &reg.display_icon)?;
    set_reg_sz(guard.0, "UninstallString", &reg.uninstall_string)?;
    set_reg_sz(guard.0, "QuietUninstallString", &reg.quiet_uninstall_string)?;
    set_reg_sz(guard.0, "URLInfoAbout", &reg.url_info_about)?;
    set_reg_sz(guard.0, "InstallDate", &reg.install_date)?;
    set_reg_dword(guard.0, "EstimatedSize", reg.estimated_size_kb.max(1))?;
    set_reg_dword(guard.0, "NoModify", 1)?;
    set_reg_dword(guard.0, "NoRepair", 1)?;
    Ok(())
}

/// Deletes an Uninstall registry key if it exists.
pub fn delete_uninstall_entry(hive: RegistryHive, key_name: &str) -> Result<(), String> {
    let subkey_path = format!(r"{UNINSTALL_ROOT}\{key_name}");
    let path_w = to_wide(&subkey_path);
    let rc = unsafe { RegDeleteTreeW(hive.root_hkey(), PCWSTR(path_w.as_ptr())) };
    if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
        return Err(format!(
            "RegDeleteTreeW({}\\{subkey_path}) failed: {rc:?}",
            hive.label()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(
        key: &str,
        hive: RegistryHive,
        view: RegistryView,
        loc: Option<&str>,
    ) -> InstalledApp {
        InstalledApp {
            key_name: key.into(),
            hive,
            view,
            display_name: Some(key.into()),
            display_version: Some("1.0.0".into()),
            install_location: loc.map(|s| s.into()),
            display_icon: None,
            uninstall_string: None,
            quiet_uninstall_string: None,
            publisher: Some("KerkenezDev".into()),
            url_info_about: None,
        }
    }

    #[test]
    fn merge_prefers_existing_path_then_hklm64_hkcu_wow64() {
        let tmp = std::env::temp_dir().join(format!("ki_reg_merge_{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let existing = tmp.to_string_lossy().to_string();
        let missing = r"Z:\__definitely_missing_kerkenez_dir__";

        // Tie-break when both exist: Hklm/Native64 > Hkcu > Hklm/Wow6432
        let merged = merge_uninstall_entries(vec![
            mk_entry("KerkenezWindow", RegistryHive::Hklm, RegistryView::Wow6432, Some(&existing)),
            mk_entry("KerkenezWindow", RegistryHive::Hkcu, RegistryView::Default, Some(&existing)),
            mk_entry("KerkenezWindow", RegistryHive::Hklm, RegistryView::Native64, Some(&existing)),
        ]);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].hive, RegistryHive::Hklm);
        assert_eq!(merged[0].view, RegistryView::Native64);

        // Existing path beats non-existing Hklm/Native64
        let merged2 = merge_uninstall_entries(vec![
            mk_entry("KerkenezMail", RegistryHive::Hklm, RegistryView::Native64, Some(missing)),
            mk_entry("KerkenezMail", RegistryHive::Hkcu, RegistryView::Default, Some(&existing)),
        ]);
        assert_eq!(merged2.len(), 1);
        assert_eq!(merged2[0].hive, RegistryHive::Hkcu);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
