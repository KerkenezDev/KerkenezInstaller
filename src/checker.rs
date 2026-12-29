use crate::config::InstallerConfig;
use crate::manifest::{InstallMetadata, ReleasesManifest};
use crate::prereqs::{self, RecommendationCheck};
use crate::registry::{InstalledApp, RegistryHive};
use crate::semver::{self, SemVer};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppStatus {
    UpdateAvailable,
    UpToDate,
    AheadOfRemote,
    Ignored,
    NotInstalled,
    NoRelease,
    Unsupported,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppCheckResult {
    pub key: String,
    pub repo: String,
    #[serde(default)]
    pub subproject: Option<String>,
    pub name: String,
    pub section: String,
    pub status: AppStatus,
    pub local_version: Option<String>,
    pub remote_version: Option<String>,
    pub remote_tag: Option<String>,
    pub release_url: Option<String>,
    pub install_location: Option<String>,
    pub installed_hive: Option<RegistryHive>,
    pub install_scope: String,
    pub uninstall_key: String,
    pub cli_executable: Option<String>,
    pub cli_installed: bool,
    pub requires_elevation: bool,
    pub requires_dot_net: Option<String>,
    pub min_windows_build: Option<u32>,
    pub recommendations: Vec<RecommendationCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckReport {
    pub manifest_source: String,
    pub schema_version: u32,
    pub latest_published_at: Option<String>,
    pub updates_available: usize,
    pub installed_count: usize,
    pub apps: Vec<AppCheckResult>,
}

impl CheckReport {
    pub fn outdated_apps(&self) -> impl Iterator<Item = &AppCheckResult> {
        self.apps
            .iter()
            .filter(|a| a.status == AppStatus::UpdateAvailable)
    }
}

fn find_installed<'a>(
    installed: &'a [InstalledApp],
    uninstall_key: &str,
    map_key: &str,
    repo: &str,
    has_subproject: bool,
) -> Option<&'a InstalledApp> {
    installed
        .iter()
        .find(|app| app.key_name.eq_ignore_ascii_case(uninstall_key))
        .or_else(|| {
            installed
                .iter()
                .find(|app| app.key_name.eq_ignore_ascii_case(map_key))
        })
        .or_else(|| {
            // For monorepo subprojects, never fall back to the parent repo name to avoid collisions.
            if has_subproject {
                None
            } else {
                installed
                    .iter()
                    .find(|app| app.key_name.eq_ignore_ascii_case(repo))
            }
        })
}

fn sort_rank(status: AppStatus) -> u8 {
    match status {
        AppStatus::UpdateAvailable => 0,
        AppStatus::UpToDate => 1,
        AppStatus::AheadOfRemote => 2,
        AppStatus::Ignored => 3,
        AppStatus::NotInstalled => 4,
        AppStatus::NoRelease => 5,
        AppStatus::Unsupported => 6,
    }
}

pub fn evaluate_updates(
    manifest_source: &str,
    manifest: &ReleasesManifest,
    installed: &[InstalledApp],
    config: &InstallerConfig,
    cli_bin_dir: Option<&Path>,
) -> CheckReport {
    let mut apps = Vec::with_capacity(manifest.projects.len());
    let mut updates_available = 0usize;
    let mut installed_count = 0usize;

    for (map_key, project) in &manifest.projects {
        let install: Option<&InstallMetadata> = project.install.as_ref();
        let supported = install.map(|i| i.supported).unwrap_or(true);
        let uninstall_key = install
            .map(|i| i.uninstall_key.as_str())
            .unwrap_or(project.repo.as_str());
        let has_sub = project.subproject.is_some();

        let matched = find_installed(installed, uninstall_key, map_key, &project.repo, has_sub);
        let local_version = matched.and_then(|m| m.display_version.clone());
        let installed_hive = matched.map(|m| m.hive);
        let install_location = config
            .custom_location(map_key)
            .or_else(|| {
                if has_sub {
                    None
                } else {
                    config.custom_location(&project.repo)
                }
            })
            .map(|s| s.to_string())
            .or_else(|| matched.and_then(|m| m.install_location.clone()));

        if matched.is_some() {
            installed_count += 1;
        }

        let remote_version = project.latest.as_ref().map(|r| r.version.clone());
        let remote_tag = project.latest.as_ref().map(|r| r.tag.clone());
        let release_url = project.latest.as_ref().map(|r| r.url.clone());

        let is_ignored = config.is_ignored(map_key)
            || (!has_sub && config.is_ignored(&project.repo));

        let status = if !supported {
            AppStatus::Unsupported
        } else if is_ignored {
            AppStatus::Ignored
        } else if matched.is_none() {
            if project.latest.is_none() {
                AppStatus::NoRelease
            } else {
                AppStatus::NotInstalled
            }
        } else if let Some(ref remote) = remote_version {
            if let Some(ref local) = local_version {
                if semver::is_remote_newer(remote, local) {
                    updates_available += 1;
                    AppStatus::UpdateAvailable
                } else {
                    match (SemVer::parse(local), SemVer::parse(remote)) {
                        (Some(l), Some(r)) if l > r => AppStatus::AheadOfRemote,
                        _ => AppStatus::UpToDate,
                    }
                }
            } else {
                AppStatus::UpToDate
            }
        } else {
            AppStatus::NoRelease
        };

        let cli_executable = install
            .and_then(|i| i.cli.as_ref())
            .map(|c| c.executable.clone());
        let cli_installed = match (&cli_executable, cli_bin_dir) {
            (Some(exe), Some(dir)) => dir.join(exe).exists(),
            _ => false,
        };

        let install_scope = install
            .map(|i| i.scope_label().to_string())
            .unwrap_or_else(|| "user".to_string());
        let recommendations = install
            .map(|i| prereqs::evaluate_recommendations(&i.recommendations))
            .unwrap_or_default();

        apps.push(AppCheckResult {
            key: map_key.clone(),
            repo: project.repo.clone(),
            subproject: project.subproject.clone(),
            name: project.name.clone(),
            section: project.section.clone(),
            status,
            local_version,
            remote_version,
            remote_tag,
            release_url,
            install_location,
            installed_hive,
            install_scope,
            uninstall_key: uninstall_key.to_string(),
            cli_executable,
            cli_installed,
            requires_elevation: install.map(|i| i.requires_elevation).unwrap_or(false),
            requires_dot_net: install.and_then(|i| i.requires_dot_net.clone()),
            min_windows_build: install.and_then(|i| i.min_windows_build),
            recommendations,
        });
    }

    apps.sort_by(|a, b| {
        sort_rank(a.status)
            .cmp(&sort_rank(b.status))
            .then_with(|| a.key.to_ascii_lowercase().cmp(&b.key.to_ascii_lowercase()))
    });

    CheckReport {
        manifest_source: manifest_source.to_string(),
        schema_version: manifest.schema_version,
        latest_published_at: manifest.latest_published_at.clone(),
        updates_available,
        installed_count,
        apps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::parse_manifest;
    use crate::registry::RegistryView;

    fn sample_manifest() -> ReleasesManifest {
        parse_manifest(
            r#"{
              "schemaVersion": 1,
              "org": "KerkenezDev",
              "website": "https://kerkenez.dev",
              "projects": {
                "KerkenezMail": {
                  "repo": "KerkenezMail",
                  "name": "Kerkenez Mail",
                  "section": "core",
                  "install": {
                    "supported": true,
                    "executable": "KerkenezMail.exe",
                    "shortcutName": "Kerkenez Mail",
                    "defaultDirName": "KerkenezMail",
                    "uninstallKey": "KerkenezMail",
                    "cli": { "asset": "kmail.exe", "executable": "kmail.exe", "label": "kmail CLI" }
                  },
                  "latest": { "tag": "v1.3.0", "version": "1.3.0", "url": "https://github.com/KerkenezDev/KerkenezMail/releases/tag/v1.3.0", "assets": [] }
                },
                "KerkenezWindow": {
                  "repo": "KerkenezWindow",
                  "name": "Kerkenez Window",
                  "section": "specialized",
                  "install": {
                    "supported": true,
                    "executable": "KerkenezWindow.exe",
                    "shortcutName": "Kerkenez Window",
                    "defaultDirName": "KerkenezWindow",
                    "uninstallKey": "KerkenezWindow",
                    "scope": "machine"
                  },
                  "latest": { "tag": "v0.2.0", "version": "0.2.0", "url": "https://github.com/KerkenezDev/KerkenezWindow/releases/tag/v0.2.0", "assets": [] }
                },
                "KerkenezNews": {
                  "repo": "KerkenezNews",
                  "name": "Kerkenez News",
                  "section": "core",
                  "install": {
                    "supported": true,
                    "executable": "KerkenezNews.exe",
                    "shortcutName": "Kerkenez News",
                    "defaultDirName": "KerkenezNews",
                    "uninstallKey": "KerkenezNews"
                  },
                  "latest": { "tag": "v1.2.2", "version": "1.2.2", "url": "https://github.com/KerkenezDev/KerkenezNews/releases/tag/v1.2.2", "assets": [] }
                },
                "KerkenezVoice": {
                  "repo": "KerkenezVoice",
                  "name": "Kerkenez Voice",
                  "section": "specialized",
                  "install": {
                    "supported": true,
                    "executable": "KerkenezVoice.exe",
                    "shortcutName": "Kerkenez Voice",
                    "defaultDirName": "KerkenezVoice",
                    "uninstallKey": "KerkenezVoice"
                  },
                  "latest": null
                },
                "KerkenezConnect-Rclone": {
                  "repo": "KerkenezConnect-Rclone",
                  "name": "Rclone",
                  "section": "companions",
                  "install": {
                    "supported": false,
                    "executable": "rclone-kc.exe",
                    "shortcutName": "Rclone",
                    "defaultDirName": "KerkenezConnect-Rclone",
                    "uninstallKey": "KerkenezConnect-Rclone"
                  },
                  "latest": { "tag": "v0.1.0", "version": "0.1.0", "url": "https://example.com", "assets": [] }
                },
                "KerkenezGaming/genshin-overlay": {
                  "repo": "KerkenezGaming",
                  "subproject": "genshin-overlay",
                  "name": "Genshin Overlay & Launcher",
                  "section": "gaming",
                  "install": {
                    "supported": true,
                    "executable": "GenshinOverlayLauncher.exe",
                    "shortcutName": "Genshin Overlay & Launcher",
                    "defaultDirName": "KerkenezGaming-genshin-overlay",
                    "uninstallKey": "KerkenezGaming-genshin-overlay"
                  },
                  "latest": { "tag": "genshin-overlay-v1.1.0", "version": "1.1.0", "url": "https://example.com", "assets": [] }
                }
              }
            }"#,
        )
        .unwrap()
    }

    fn mk_installed(key: &str, ver: &str, hive: RegistryHive) -> InstalledApp {
        InstalledApp {
            key_name: key.into(),
            hive,
            view: if hive == RegistryHive::Hklm {
                RegistryView::Native64
            } else {
                RegistryView::Default
            },
            display_name: Some(key.into()),
            display_version: Some(ver.into()),
            install_location: Some(format!(r"C:\Apps\{key}")),
            display_icon: None,
            uninstall_string: None,
            quiet_uninstall_string: None,
            publisher: Some("KerkenezDev".into()),
            url_info_about: None,
        }
    }

    #[test]
    fn classifies_hklm_monorepo_ignores_and_cli() {
        let tmp_bin = std::env::temp_dir().join(format!("ki_cli_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_bin);
        std::fs::create_dir_all(&tmp_bin).unwrap();
        std::fs::write(tmp_bin.join("kmail.exe"), b"stub").unwrap();

        let installed = vec![
            mk_installed("KerkenezMail", "1.2.1", RegistryHive::Hkcu),
            mk_installed("KerkenezWindow", "0.2.1", RegistryHive::Hklm),
            mk_installed("KerkenezNews", "1.0.0", RegistryHive::Hkcu),
            mk_installed("KerkenezGaming-genshin-overlay", "1.0.0", RegistryHive::Hkcu),
        ];
        let cfg = InstallerConfig {
            ignored_repos: vec!["kerkeneznews".into()],
            ..Default::default()
        };

        let report = evaluate_updates(
            "test",
            &sample_manifest(),
            &installed,
            &cfg,
            Some(&tmp_bin),
        );

        assert_eq!(report.updates_available, 2);
        assert_eq!(report.installed_count, 4);

        // Order: UpdateAvailable (genshin-overlay, mail) -> AheadOfRemote (window) -> Ignored (news) -> NoRelease (voice) -> Unsupported (rclone)
        assert_eq!(report.apps[0].key, "KerkenezGaming/genshin-overlay");
        assert_eq!(report.apps[0].repo, "KerkenezGaming");
        assert_eq!(report.apps[0].subproject.as_deref(), Some("genshin-overlay"));
        assert_eq!(report.apps[0].status, AppStatus::UpdateAvailable);

        assert_eq!(report.apps[1].key, "KerkenezMail");
        assert!(report.apps[1].cli_installed);

        assert_eq!(report.apps[2].key, "KerkenezWindow");
        assert_eq!(report.apps[2].status, AppStatus::AheadOfRemote);
        assert_eq!(report.apps[2].installed_hive, Some(RegistryHive::Hklm));
        assert_eq!(report.apps[2].install_scope, "machine");

        assert_eq!(report.apps[3].key, "KerkenezNews");
        assert_eq!(report.apps[3].status, AppStatus::Ignored);

        assert_eq!(report.apps[4].key, "KerkenezVoice");
        assert_eq!(report.apps[4].status, AppStatus::NoRelease);

        assert_eq!(report.apps[5].key, "KerkenezConnect-Rclone");
        assert_eq!(report.apps[5].status, AppStatus::Unsupported);

        let _ = std::fs::remove_dir_all(&tmp_bin);
    }
}
