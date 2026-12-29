use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct InstallerConfig {
    pub manifest_url: Option<String>,
    pub default_install_root: Option<String>,
    pub ignored_repos: Vec<String>,
    pub custom_locations: BTreeMap<String, String>,
    pub startup_check_enabled: bool,
    #[serde(default = "default_true")]
    pub show_balloon: bool,
}

impl Default for InstallerConfig {
    fn default() -> Self {
        Self {
            manifest_url: None,
            default_install_root: None,
            ignored_repos: Vec::new(),
            custom_locations: BTreeMap::new(),
            startup_check_enabled: false,
            show_balloon: true,
        }
    }
}

impl InstallerConfig {
    pub fn is_ignored(&self, repo: &str) -> bool {
        self.ignored_repos
            .iter()
            .any(|item| item.eq_ignore_ascii_case(repo))
    }

    pub fn custom_location(&self, repo: &str) -> Option<&str> {
        self.custom_locations
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(repo))
            .map(|(_, v)| v.as_str())
    }
}

/// Returns `%APPDATA%\Kerkenez\installer\config.json` when `%APPDATA%` is set.
pub fn config_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|base| {
        PathBuf::from(base)
            .join("Kerkenez")
            .join("installer")
            .join("config.json")
    })
}

/// Returns the default install root (`%LOCALAPPDATA%\Programs\Kerkenez`).
pub fn default_install_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Users\Public\AppData\Local"));
    base.join("Programs").join("Kerkenez")
}

/// Returns the shared companion CLI folder (`%LOCALAPPDATA%\Programs\Kerkenez\bin`).
pub fn default_cli_bin_dir() -> PathBuf {
    default_install_root().join("bin")
}

/// Loads config from disk; gracefully falls back to defaults if missing or corrupt.
pub fn load_config(path: &Path) -> InstallerConfig {
    match fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<InstallerConfig>(&raw).unwrap_or_default(),
        Err(_) => InstallerConfig::default(),
    }
}

/// Atomically writes config to disk via a sibling `.tmp` file.
pub fn save_config(path: &Path, cfg: &InstallerConfig) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp_path = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp_path, format!("{json}\n"))?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp_path, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "kerkenez_installer_cfg_{}_{}",
            std::process::id(),
            name
        ));
        let _ = fs::remove_dir_all(&dir);
        dir.join("config.json")
    }

    #[test]
    fn defaults_and_missing_file_fallback() {
        let path = temp_test_path("missing");
        let cfg = load_config(&path);
        assert!(cfg.manifest_url.is_none());
        assert!(cfg.ignored_repos.is_empty());
        assert!(cfg.show_balloon);
        assert!(!cfg.startup_check_enabled);
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let path = temp_test_path("corrupt");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{not valid json").unwrap();
        let cfg = load_config(&path);
        assert!(cfg.show_balloon);
        assert!(cfg.ignored_repos.is_empty());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn round_trip_and_case_insensitive_ignore() {
        let path = temp_test_path("roundtrip");
        let mut cfg = InstallerConfig {
            manifest_url: Some("https://kerkenez.dev/releases.json".into()),
            default_install_root: Some(r"D:\Apps\Kerkenez".into()),
            ignored_repos: vec!["KerkenezMail".into()],
            custom_locations: BTreeMap::new(),
            startup_check_enabled: true,
            show_balloon: false,
        };
        cfg.custom_locations
            .insert("KerkenezWindow".into(), r"C:\Dev\Window".into());

        save_config(&path, &cfg).unwrap();
        let loaded = load_config(&path);
        assert_eq!(loaded.manifest_url, cfg.manifest_url);
        assert_eq!(loaded.default_install_root, cfg.default_install_root);
        assert!(loaded.is_ignored("kerkenezmail"));
        assert!(loaded.is_ignored("KERKENEZMAIL"));
        assert!(!loaded.is_ignored("KerkenezNews"));
        assert_eq!(loaded.custom_location("kerkenezwindow"), Some(r"C:\Dev\Window"));
        assert!(loaded.startup_check_enabled);
        assert!(!loaded.show_balloon);

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
