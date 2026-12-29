use crate::manifest::{InstallMetadata, RecommendationSpec};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    REG_EXPAND_SZ, REG_SZ, REG_VALUE_TYPE,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecommendationCheck {
    pub id: String,
    pub satisfied: bool,
    pub app_repo: Option<String>,
    pub severity: String,
    pub message: String,
    pub check_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrereqReport {
    pub windows_build: Option<u32>,
    pub required_windows_build: Option<u32>,
    pub windows_ok: bool,
    pub dotnet_required: Option<String>,
    pub dotnet_ok: bool,
    pub detected_dotnet_versions: Vec<String>,
    pub recommendations: Vec<RecommendationCheck>,
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads the current Windows OS build number from `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\CurrentBuildNumber`.
pub fn windows_build_number() -> Option<u32> {
    let subkey = to_wide(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let mut hkey = HKEY::default();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }

    let name = to_wide("CurrentBuildNumber");
    let mut val_type = REG_VALUE_TYPE(0);
    let mut len: u32 = 0;
    let q1 = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut val_type),
            None,
            Some(&mut len),
        )
    };
    let result = if q1 == ERROR_SUCCESS && len > 0 && (val_type == REG_SZ || val_type == REG_EXPAND_SZ)
    {
        let mut buf = vec![0u16; (len as usize + 1) / 2];
        let mut actual = (buf.len() * 2) as u32;
        let q2 = unsafe {
            RegQueryValueExW(
                hkey,
                PCWSTR(name.as_ptr()),
                None,
                Some(&mut val_type),
                Some(buf.as_mut_ptr() as *mut u8),
                Some(&mut actual),
            )
        };
        if q2 == ERROR_SUCCESS {
            let chars = (actual as usize) / 2;
            let slice = &buf[..chars.min(buf.len())];
            let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
            String::from_utf16_lossy(&slice[..end])
                .trim()
                .parse::<u32>()
                .ok()
        } else {
            None
        }
    } else {
        None
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    result
}

pub fn default_dotnet_root() -> PathBuf {
    if let Some(root) = std::env::var_os("DOTNET_ROOT") {
        let p = PathBuf::from(root);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(r"C:\Program Files\dotnet")
}

/// Lists installed `Microsoft.WindowsDesktop.App` runtime version folder names.
pub fn detect_dotnet_desktop_versions(dotnet_root: &Path) -> Vec<String> {
    let dir = dotnet_root
        .join("shared")
        .join("Microsoft.WindowsDesktop.App");
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut versions: Vec<String> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|s| s.bytes().next().map(|b| b.is_ascii_digit()).unwrap_or(false))
        .collect();
    versions.sort();
    versions
}

pub fn has_dotnet_desktop_major(dotnet_root: &Path, major: u32) -> bool {
    let prefix = format!("{major}.");
    detect_dotnet_desktop_versions(dotnet_root)
        .iter()
        .any(|v| v.starts_with(&prefix))
}

fn parse_required_dotnet_major(spec: &str) -> Option<u32> {
    spec.trim()
        .split('.')
        .next()
        .and_then(|s| s.parse::<u32>().ok())
}

/// Expands common Windows user/system environment variables (`%APPDATA%`, `%LOCALAPPDATA%`, `%PROGRAMDATA%`, `%USERPROFILE%`).
pub fn expand_env_vars(template: &str) -> String {
    let mut out = template.to_string();
    for key in ["APPDATA", "LOCALAPPDATA", "PROGRAMDATA", "USERPROFILE"] {
        let token = format!("%{key}%");
        if let Some(val) = std::env::var_os(key) {
            let val_str = val.to_string_lossy().to_string();
            // Case-insensitive replace
            let mut result = String::with_capacity(out.len());
            let lower_out = out.to_ascii_lowercase();
            let lower_tok = token.to_ascii_lowercase();
            let mut pos = 0;
            while let Some(idx) = lower_out[pos..].find(&lower_tok) {
                result.push_str(&out[pos..pos + idx]);
                result.push_str(&val_str);
                pos += idx + token.len();
            }
            result.push_str(&out[pos..]);
            out = result;
        }
    }
    out
}

pub fn evaluate_recommendations(specs: &[RecommendationSpec]) -> Vec<RecommendationCheck> {
    specs
        .iter()
        .map(|spec| match spec {
            RecommendationSpec::Id(id) if id == "desk-profile" => {
                let path = expand_env_vars(r"%APPDATA%\Kerkenez\desk\desk.v1.json");
                let satisfied = Path::new(&path).exists();
                RecommendationCheck {
                    id: id.clone(),
                    satisfied,
                    app_repo: Some("KerkenezDesk".into()),
                    severity: "recommended".into(),
                    message: "Having a Kerkenez Desk spatial profile configured before using this app is recommended.".into(),
                    check_path: Some(path),
                }
            }
            RecommendationSpec::Id(id) => RecommendationCheck {
                id: id.clone(),
                satisfied: true,
                app_repo: None,
                severity: "info".into(),
                message: format!("Optional recommendation: {id}"),
                check_path: None,
            },
            RecommendationSpec::Detailed {
                id,
                message,
                app_repo,
                path,
                severity,
            } => {
                let expanded = path.as_deref().map(expand_env_vars);
                let satisfied = expanded
                    .as_deref()
                    .map(|p| Path::new(p).exists())
                    .unwrap_or(false);
                RecommendationCheck {
                    id: id.clone(),
                    satisfied,
                    app_repo: app_repo.clone(),
                    severity: severity.clone().unwrap_or_else(|| "recommended".into()),
                    message: message.clone(),
                    check_path: expanded,
                }
            }
        })
        .collect()
}

pub fn evaluate_prereqs(install: &InstallMetadata) -> PrereqReport {
    let win_build = windows_build_number();
    let windows_ok = match (install.min_windows_build, win_build) {
        (Some(req), Some(actual)) => actual >= req,
        (Some(_), None) => true,
        (None, _) => true,
    };

    let dotnet_root = default_dotnet_root();
    let detected = detect_dotnet_desktop_versions(&dotnet_root);
    let dotnet_ok = match install.requires_dot_net.as_deref() {
        Some(spec) => match parse_required_dotnet_major(spec) {
            Some(major) => detected.iter().any(|v| v.starts_with(&format!("{major}."))),
            None => true,
        },
        None => true,
    };

    PrereqReport {
        windows_build: win_build,
        required_windows_build: install.min_windows_build,
        windows_ok,
        dotnet_required: install.requires_dot_net.clone(),
        dotnet_ok,
        detected_dotnet_versions: detected,
        recommendations: evaluate_recommendations(&install.recommendations),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_dotnet_desktop_major_versions() {
        let dir = std::env::temp_dir().join(format!("ki_dotnet_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let base = dir.join("shared").join("Microsoft.WindowsDesktop.App");
        fs::create_dir_all(base.join("8.0.12")).unwrap();
        fs::create_dir_all(base.join("10.0.1")).unwrap();
        fs::create_dir_all(base.join("not-a-ver")).unwrap();

        let versions = detect_dotnet_desktop_versions(&dir);
        assert_eq!(versions, vec!["10.0.1".to_string(), "8.0.12".to_string()]);
        assert!(has_dotnet_desktop_major(&dir, 10));
        assert!(has_dotnet_desktop_major(&dir, 8));
        assert!(!has_dotnet_desktop_major(&dir, 9));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expands_common_env_vars_case_insensitively() {
        let raw = r"%appdata%\Kerkenez\desk\desk.v1.json";
        let expanded = expand_env_vars(raw);
        if std::env::var_os("APPDATA").is_some() {
            assert!(!expanded.to_ascii_lowercase().contains("%appdata%"));
            assert!(expanded.ends_with(r"\Kerkenez\desk\desk.v1.json"));
        }
    }

    #[test]
    fn evaluates_desk_profile_and_detailed_recommendations() {
        let dir = std::env::temp_dir().join(format!("ki_rec_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("exists.json");
        fs::write(&existing, "{}").unwrap();

        let checks = evaluate_recommendations(&[
            RecommendationSpec::Id("desk-profile".into()),
            RecommendationSpec::Detailed {
                id: "custom-ok".into(),
                message: "Custom present".into(),
                app_repo: Some("KerkenezDesk".into()),
                path: Some(existing.to_string_lossy().to_string()),
                severity: Some("info".into()),
            },
            RecommendationSpec::Detailed {
                id: "custom-miss".into(),
                message: "Custom missing".into(),
                app_repo: None,
                path: Some(dir.join("missing.json").to_string_lossy().to_string()),
                severity: None,
            },
        ]);

        assert_eq!(checks.len(), 3);
        assert_eq!(checks[0].id, "desk-profile");
        assert_eq!(checks[0].app_repo.as_deref(), Some("KerkenezDesk"));
        assert!(checks[1].satisfied);
        assert!(!checks[2].satisfied);
        assert_eq!(checks[2].severity, "recommended");

        let _ = fs::remove_dir_all(&dir);
    }
}
