use crate::config::{self, default_cli_bin_dir, InstallerConfig};
use crate::downloader;
use crate::manifest::{self, InstallMetadata, ProjectEntry};
use crate::process;
use crate::registry::{self, InstalledApp, RegistryHive, UninstallRegistration};
use crate::shortcuts;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use zip::ZipArchive;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedCliOp {
    pub asset_name: String,
    pub executable: String,
    pub bin_dir: PathBuf,
    pub staged_path: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedAppOp {
    pub key: String,
    pub repo: String,
    pub display_name: String,
    pub version: String,
    pub repo_url: String,
    pub uninstall_key: String,
    pub target_hive: RegistryHive,
    pub install_dir: PathBuf,
    pub executable: String,
    pub package_type: String,
    pub staged_path: PathBuf,
    pub process_names: Vec<String>,
    pub shortcut_name: String,
    pub is_fresh_install: bool,
    pub create_start_menu: bool,
    pub create_desktop: bool,
    pub requires_elevation: bool,
    pub cli: Option<StagedCliOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedPlan {
    pub ops: Vec<StagedAppOp>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UacCheckResult {
    pub needs_elevation: bool,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyOpResult {
    pub key: String,
    pub ok: bool,
    pub install_dir: String,
    pub installed_exe: Option<String>,
    pub cli_installed: bool,
    pub relaunched: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyReport {
    pub ok: bool,
    pub results: Vec<ApplyOpResult>,
}

pub fn default_app_install_dir(install: &InstallMetadata, cfg: &InstallerConfig) -> PathBuf {
    if install.is_machine_scope() {
        PathBuf::from(r"C:\Program Files\Kerkenez").join(&install.default_dir_name)
    } else {
        let root = cfg
            .default_install_root
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(config::default_install_root);
        root.join(&install.default_dir_name)
    }
}

pub fn fallback_staging_dir(uninstall_key: &str) -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("Kerkenez")
        .join("installer")
        .join("staging")
        .join(uninstall_key)
}

pub fn old_filename(name: &str) -> String {
    let p = Path::new(name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
    match p.extension().and_then(|s| s.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}_old.{ext}"),
        _ => format!("{stem}_old"),
    }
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

/// Evaluates whether applying `plan` requires UAC elevation.
pub fn check_uac_requirement(plan: &StagedPlan) -> UacCheckResult {
    let mut reasons = Vec::new();
    for op in &plan.ops {
        if op.target_hive == RegistryHive::Hklm {
            reasons.push(format!("{}: writes to HKLM Uninstall registry", op.key));
        }
        if op.requires_elevation {
            reasons.push(format!("{}: manifest marks requiresElevation=true", op.key));
        }
        if !process::is_directory_writable(&op.install_dir) {
            reasons.push(format!(
                "{}: install directory is write-protected ({})",
                op.key,
                op.install_dir.display()
            ));
        }
        let running = process::find_running_processes(&op.process_names, Some(&op.install_dir));
        if running.iter().any(|p| p.is_elevated) {
            reasons.push(format!("{}: running instance is elevated", op.key));
        }
    }
    UacCheckResult {
        needs_elevation: !reasons.is_empty(),
        reasons,
    }
}

/// Stages (downloads + SHA-256 verifies) a single app (and optional companion CLI).
/// Never requires elevation: if `install_dir` is write-protected, stages under `%LOCALAPPDATA%\Kerkenez\installer\staging\`.
#[allow(clippy::too_many_arguments)]
pub fn stage_app(
    project: &ProjectEntry,
    installed: Option<&InstalledApp>,
    cfg: &InstallerConfig,
    custom_dir: Option<&Path>,
    install_cli: bool,
    create_start_menu: bool,
    create_desktop: bool,
    timeout_ms: u32,
) -> Result<StagedAppOp, String> {
    let install = project
        .install
        .as_ref()
        .ok_or_else(|| format!("{} has no install metadata", project.catalog_key()))?;
    if !install.supported {
        return Err(format!("{} is not supported for direct installation", project.catalog_key()));
    }
    let release = project
        .latest
        .as_ref()
        .ok_or_else(|| format!("{} has no published release", project.catalog_key()))?;
    let asset_name = install
        .asset
        .as_deref()
        .ok_or_else(|| format!("{} has no resolved install asset", project.catalog_key()))?;
    let asset = manifest::find_asset(project, asset_name)
        .ok_or_else(|| format!("asset '{asset_name}' not found in {}", release.tag))?;

    let is_fresh_install = installed.is_none();
    let install_dir = if let Some(cdir) = custom_dir {
        cdir.to_path_buf()
    } else if let Some(inst) = installed {
        inst.install_location
            .as_deref()
            .map(PathBuf::from)
            .unwrap_or_else(|| default_app_install_dir(install, cfg))
    } else {
        default_app_install_dir(install, cfg)
    };

    let target_hive = if let Some(inst) = installed {
        inst.hive
    } else if install.is_machine_scope() {
        RegistryHive::Hklm
    } else {
        RegistryHive::Hkcu
    };

    let stage_root = if process::is_directory_writable(&install_dir) {
        install_dir.clone()
    } else {
        fallback_staging_dir(&install.uninstall_key)
    };
    let staged_name = downloader::staged_filename(&asset.name);
    let staged_path = stage_root.join(&staged_name);

    downloader::download_verified_asset(&project.repo, asset, &staged_path, timeout_ms)
        .map_err(|e| format!("failed downloading {}: {e}", project.catalog_key()))?;

    let cli_op = if install_cli {
        if let Some(ref cli_meta) = install.cli {
            let cli_asset = manifest::find_asset(project, &cli_meta.asset)
                .ok_or_else(|| format!("CLI asset '{}' not found in {}", cli_meta.asset, release.tag))?;
            let bin_dir = default_cli_bin_dir();
            let cli_staged = bin_dir.join(downloader::staged_filename(&cli_asset.name));
            downloader::download_verified_asset(&project.repo, cli_asset, &cli_staged, timeout_ms)
                .map_err(|e| format!("failed downloading CLI {}: {e}", cli_meta.asset))?;
            Some(StagedCliOp {
                asset_name: cli_asset.name.clone(),
                executable: cli_meta.executable.clone(),
                bin_dir,
                staged_path: cli_staged,
            })
        } else {
            None
        }
    } else {
        None
    };

    let package_type = install
        .package_type
        .clone()
        .unwrap_or_else(|| {
            if asset.name.to_ascii_lowercase().ends_with(".zip") {
                "zip".to_string()
            } else {
                "exe".to_string()
            }
        });

    let process_names = if install.process_names.is_empty() {
        vec![install.executable.clone()]
    } else {
        install.process_names.clone()
    };

    Ok(StagedAppOp {
        key: project.catalog_key(),
        repo: project.repo.clone(),
        display_name: project.name.clone(),
        version: release.version.clone(),
        repo_url: project.repo_url.clone(),
        uninstall_key: install.uninstall_key.clone(),
        target_hive,
        install_dir,
        executable: install.executable.clone(),
        package_type,
        staged_path,
        process_names,
        shortcut_name: install.shortcut_name.clone(),
        is_fresh_install,
        create_start_menu,
        create_desktop,
        requires_elevation: install.requires_elevation,
        cli: cli_op,
    })
}

fn move_file_cross_volume(src: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst)?;
            let _ = fs::remove_file(src);
            Ok(())
        }
    }
}

/// Atomically swaps a single-EXE staged file into `install_dir\<executable>`, retaining strictly 1 `_old` backup.
/// Rolls back from `_old` if placing the new file fails.
pub fn swap_single_exe(
    install_dir: &Path,
    executable: &str,
    staged_path: &Path,
) -> Result<PathBuf, String> {
    if !staged_path.is_file() {
        return Err(format!("staged file missing: {}", staged_path.display()));
    }
    fs::create_dir_all(install_dir)
        .map_err(|e| format!("failed to create {}: {e}", install_dir.display()))?;

    let active = install_dir.join(executable);
    let old = install_dir.join(old_filename(executable));
    let had_active = active.exists();

    if had_active {
        if old.exists() {
            fs::remove_file(&old)
                .map_err(|e| format!("failed removing previous backup {}: {e}", old.display()))?;
        }
        fs::rename(&active, &old)
            .map_err(|e| format!("failed backing up {} -> {}: {e}", active.display(), old.display()))?;
    }

    if let Err(e) = move_file_cross_volume(staged_path, &active) {
        if had_active && old.exists() && !active.exists() {
            let _ = fs::rename(&old, &active);
        }
        return Err(format!("failed moving staged binary into {}: {e}", active.display()));
    }

    Ok(active)
}

fn sanitize_zip_rel_path(name: &str) -> Result<PathBuf, String> {
    if name.contains('\\') && name.contains("..") {
        return Err(format!("Zip-Slip path rejected: {name}"));
    }
    let normalized = name.replace('\\', "/");
    let mut rel = PathBuf::new();
    for comp in Path::new(&normalized).components() {
        match comp {
            Component::Normal(part) => rel.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("unsafe archive path rejected: {name}"));
            }
        }
    }
    Ok(rel)
}

/// Safely extracts a `.zip` archive into `dest_dir`:
/// - Rejects Zip-Slip traversal and absolute paths.
/// - Flattens a single top-level wrapper directory if present.
pub fn extract_zip_safely(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let file = File::open(zip_path)
        .map_err(|e| format!("failed opening zip {}: {e}", zip_path.display()))?;
    let mut archive = ZipArchive::new(file)
        .map_err(|e| format!("invalid zip archive {}: {e}", zip_path.display()))?;

    // Check if every entry shares a single wrapper directory.
    let mut top_dirs: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut has_root_file = false;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry error: {e}"))?;
        let rel = sanitize_zip_rel_path(entry.name())?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let mut comps = rel.components();
        if let Some(Component::Normal(first)) = comps.next() {
            let has_more = comps.next().is_some();
            if entry.is_dir() || has_more {
                top_dirs.insert(first.to_string_lossy().to_ascii_lowercase());
            } else {
                has_root_file = true;
            }
        }
    }
    let strip_single_root = !has_root_file && top_dirs.len() == 1;

    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("failed creating extract dir {}: {e}", dest_dir.display()))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("zip entry error: {e}"))?;
        let rel = sanitize_zip_rel_path(entry.name())?;
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target_rel = if strip_single_root {
            let mut comps = rel.components();
            let _ = comps.next();
            let stripped: PathBuf = comps.collect();
            if stripped.as_os_str().is_empty() {
                continue;
            }
            stripped
        } else {
            rel
        };

        let out_path = dest_dir.join(&target_rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)
                .map_err(|e| format!("failed creating dir {}: {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed creating parent {}: {e}", parent.display()))?;
            }
            let mut out_file = File::create(&out_path)
                .map_err(|e| format!("failed creating file {}: {e}", out_path.display()))?;
            io::copy(&mut entry, &mut out_file)
                .map_err(|e| format!("failed extracting {}: {e}", out_path.display()))?;
        }
    }
    Ok(())
}

/// Safely updates a multi-file `.zip` bundle in `install_dir`:
/// extracts into `_staging_new/`, rotates ONLY conflicting top-level entries to `_old/` (1-backup retention),
/// preserves untouched sibling user-data folders (e.g., `models/`, `rclone/`, `VirtualDisplayDriver/`),
/// and rolls back on failure.
pub fn swap_zip_bundle(install_dir: &Path, staged_zip: &Path) -> Result<(), String> {
    fs::create_dir_all(install_dir)
        .map_err(|e| format!("failed creating {}: {e}", install_dir.display()))?;

    let staging_dir = install_dir.join("_staging_new");
    let old_dir = install_dir.join("_old");

    let _ = fs::remove_dir_all(&staging_dir);
    extract_zip_safely(staged_zip, &staging_dir).map_err(|e| {
        let _ = fs::remove_dir_all(&staging_dir);
        e
    })?;

    let entries: Vec<std::ffi::OsString> = fs::read_dir(&staging_dir)
        .map_err(|e| format!("failed reading staging dir: {e}"))?
        .filter_map(|e| e.ok().map(|x| x.file_name()))
        .collect();

    // Rotate strictly 1 _old backup folder.
    if old_dir.exists() {
        let _ = fs::remove_dir_all(&old_dir);
    }
    fs::create_dir_all(&old_dir)
        .map_err(|e| format!("failed creating backup dir {}: {e}", old_dir.display()))?;

    let mut backed_up: Vec<std::ffi::OsString> = Vec::new();
    let mut installed_items: Vec<std::ffi::OsString> = Vec::new();

    for name in &entries {
        let dst = install_dir.join(name);
        if dst.exists() {
            let backup_dst = old_dir.join(name);
            if let Err(e) = fs::rename(&dst, &backup_dst) {
                rollback_zip_swap(install_dir, &old_dir, &backed_up, &installed_items);
                let _ = fs::remove_dir_all(&staging_dir);
                return Err(format!("failed backing up {}: {e}", dst.display()));
            }
            backed_up.push(name.clone());
        }

        let src = staging_dir.join(name);
        if let Err(e) = fs::rename(&src, &dst) {
            rollback_zip_swap(install_dir, &old_dir, &backed_up, &installed_items);
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(format!("failed installing {}: {e}", dst.display()));
        }
        installed_items.push(name.clone());
    }

    let _ = fs::remove_dir_all(&staging_dir);
    let _ = fs::remove_file(staged_zip);
    if backed_up.is_empty() {
        let _ = fs::remove_dir_all(&old_dir);
    }
    Ok(())
}

fn rollback_zip_swap(
    install_dir: &Path,
    old_dir: &Path,
    backed_up: &[std::ffi::OsString],
    installed_items: &[std::ffi::OsString],
) {
    for name in installed_items {
        let p = install_dir.join(name);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        } else {
            let _ = fs::remove_file(&p);
        }
    }
    for name in backed_up {
        let src = old_dir.join(name);
        let dst = install_dir.join(name);
        if src.exists() {
            let _ = fs::rename(&src, &dst);
        }
    }
}

/// Applies every staged operation in `plan`: stops running processes, swaps binaries/ZIPs,
/// updates optional CLIs + user `PATH`, updates Uninstall registry, creates/heals shortcuts,
/// and relaunches previously running apps at their original privilege level.
pub fn apply_staged_plan(plan: &StagedPlan) -> ApplyReport {
    let mut results = Vec::with_capacity(plan.ops.len());
    let mut all_ok = true;

    for op in &plan.ops {
        let running = process::find_running_processes(&op.process_names, Some(&op.install_dir));
        let was_running = !running.is_empty();
        let was_elevated = running.iter().any(|p| p.is_elevated);
        let pids: Vec<u32> = running.iter().map(|p| p.pid).collect();

        if was_running {
            if let Err(e) = process::graceful_stop_processes(&pids, 4_000) {
                all_ok = false;
                results.push(ApplyOpResult {
                    key: op.key.clone(),
                    ok: false,
                    install_dir: op.install_dir.to_string_lossy().to_string(),
                    installed_exe: None,
                    cli_installed: false,
                    relaunched: false,
                    error: Some(format!("failed stopping running process: {e}")),
                });
                continue;
            }
        }

        let swap_res = if op.package_type.eq_ignore_ascii_case("zip") {
            swap_zip_bundle(&op.install_dir, &op.staged_path)
                .map(|()| op.install_dir.join(&op.executable))
        } else {
            swap_single_exe(&op.install_dir, &op.executable, &op.staged_path)
        };

        let installed_exe = match swap_res {
            Ok(p) => p,
            Err(e) => {
                all_ok = false;
                results.push(ApplyOpResult {
                    key: op.key.clone(),
                    ok: false,
                    install_dir: op.install_dir.to_string_lossy().to_string(),
                    installed_exe: None,
                    cli_installed: false,
                    relaunched: false,
                    error: Some(e),
                });
                continue;
            }
        };

        let mut cli_installed = false;
        let mut op_err: Option<String> = None;
        if let Some(ref cli) = op.cli {
            match swap_single_exe(&cli.bin_dir, &cli.executable, &cli.staged_path) {
                Ok(_) => {
                    cli_installed = true;
                    let _ = shortcuts::ensure_dir_in_user_path(&cli.bin_dir);
                }
                Err(e) => op_err = Some(format!("app updated, but CLI swap failed: {e}")),
            }
        }

        // Write/update Uninstall registry entry.
        let exe_size_kb = fs::metadata(&installed_exe)
            .map(|m| ((m.len() + 1023) / 1024).clamp(1, u32::MAX as u64) as u32)
            .unwrap_or(1);
        let exe_str = installed_exe.to_string_lossy().to_string();
        let reg = UninstallRegistration {
            display_name: op.display_name.clone(),
            display_version: op.version.clone(),
            publisher: "KerkenezDev".into(),
            install_location: op.install_dir.to_string_lossy().to_string(),
            display_icon: format!("{exe_str},0"),
            uninstall_string: format!("\"{exe_str}\" --uninstall"),
            quiet_uninstall_string: format!("\"{exe_str}\" --uninstall --quiet"),
            url_info_about: op.repo_url.clone(),
            install_date: current_yyyymmdd(),
            estimated_size_kb: exe_size_kb,
        };
        if let Err(e) = registry::write_uninstall_entry(op.target_hive, &op.uninstall_key, &reg) {
            op_err = Some(match op_err {
                Some(prev) => format!("{prev}; registry update failed: {e}"),
                None => format!("registry update failed: {e}"),
            });
        }

        // Shortcuts: create on fresh install if selected; on updates, heal existing only.
        if let Some(sm_dir) = shortcuts::start_menu_kerkenez_dir() {
            let sm_lnk = sm_dir.join(format!("{}.lnk", op.shortcut_name));
            if op.is_fresh_install {
                if op.create_start_menu {
                    let _ = shortcuts::create_shortcut(&sm_lnk, &installed_exe, &op.display_name);
                }
            } else {
                let _ = shortcuts::heal_shortcut_if_exists(&sm_lnk, &installed_exe);
            }
        }
        if let Some(dt_dir) = shortcuts::desktop_dir() {
            let dt_lnk = dt_dir.join(format!("{}.lnk", op.shortcut_name));
            if op.is_fresh_install {
                if op.create_desktop {
                    let _ = shortcuts::create_shortcut(&dt_lnk, &installed_exe, &op.display_name);
                }
            } else {
                let _ = shortcuts::heal_shortcut_if_exists(&dt_lnk, &installed_exe);
            }
        }

        // Privilege-preserving relaunch for previously running apps.
        let mut relaunched = false;
        if was_running && installed_exe.is_file() {
            match process::launch_process(&installed_exe, was_elevated) {
                Ok(()) => relaunched = true,
                Err(e) => {
                    op_err = Some(match op_err {
                        Some(prev) => format!("{prev}; relaunch failed: {e}"),
                        None => format!("relaunch failed: {e}"),
                    });
                }
            }
        }

        let ok = op_err.is_none();
        if !ok {
            all_ok = false;
        }
        results.push(ApplyOpResult {
            key: op.key.clone(),
            ok,
            install_dir: op.install_dir.to_string_lossy().to_string(),
            installed_exe: Some(exe_str),
            cli_installed,
            relaunched,
            error: op_err,
        });
    }

    ApplyReport {
        ok: all_ok,
        results,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn mk_temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ki_swap_test_{}_{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn single_exe_swap_rotates_one_backup_and_fresh_install_works() {
        let dir = mk_temp_dir("exe_swap");

        // Fresh install
        let staged_v1 = dir.join("App_new.exe");
        fs::write(&staged_v1, b"v1").unwrap();
        let active = swap_single_exe(&dir, "App.exe", &staged_v1).unwrap();
        assert_eq!(fs::read(&active).unwrap(), b"v1");
        assert!(!dir.join("App_old.exe").exists());

        // Update v1 -> v2 (creates App_old.exe = v1)
        let staged_v2 = dir.join("App_new.exe");
        fs::write(&staged_v2, b"v2").unwrap();
        swap_single_exe(&dir, "App.exe", &staged_v2).unwrap();
        assert_eq!(fs::read(&active).unwrap(), b"v2");
        assert_eq!(fs::read(dir.join("App_old.exe")).unwrap(), b"v1");

        // Update v2 -> v3 (replaces App_old.exe with v2; strictly 1 backup)
        let staged_v3 = dir.join("App_new.exe");
        fs::write(&staged_v3, b"v3").unwrap();
        swap_single_exe(&dir, "App.exe", &staged_v3).unwrap();
        assert_eq!(fs::read(&active).unwrap(), b"v3");
        assert_eq!(fs::read(dir.join("App_old.exe")).unwrap(), b"v2");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_swap_flattens_wrapper_preserves_siblings_and_rejects_zip_slip() {
        let dir = mk_temp_dir("zip_swap");
        let install_dir = dir.join("install");
        fs::create_dir_all(install_dir.join("models")).unwrap();
        fs::write(install_dir.join("models").join("keep.bin"), b"model-data").unwrap();
        fs::write(install_dir.join("MyApp.exe"), b"old-exe").unwrap();

        // Build valid wrapped zip
        let zip_path = dir.join("MyApp_new.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = ZipWriter::new(f);
            let opts = SimpleFileOptions::default();
            zw.start_file("MyApp-v2/MyApp.exe", opts).unwrap();
            zw.write_all(b"new-exe").unwrap();
            zw.start_file("MyApp-v2/helper.dll", opts).unwrap();
            zw.write_all(b"new-dll").unwrap();
            zw.finish().unwrap();
        }

        swap_zip_bundle(&install_dir, &zip_path).unwrap();
        assert_eq!(fs::read(install_dir.join("MyApp.exe")).unwrap(), b"new-exe");
        assert_eq!(fs::read(install_dir.join("helper.dll")).unwrap(), b"new-dll");
        assert_eq!(fs::read(install_dir.join("_old").join("MyApp.exe")).unwrap(), b"old-exe");
        // Sibling data folder untouched!
        assert_eq!(
            fs::read(install_dir.join("models").join("keep.bin")).unwrap(),
            b"model-data"
        );
        assert!(!install_dir.join("_staging_new").exists());
        assert!(!zip_path.exists());

        // Build malicious Zip-Slip archive
        let evil_zip = dir.join("evil.zip");
        {
            let f = File::create(&evil_zip).unwrap();
            let mut zw = ZipWriter::new(f);
            zw.start_file("../escape.txt", SimpleFileOptions::default()).unwrap();
            zw.write_all(b"nope").unwrap();
            zw.finish().unwrap();
        }
        let err = extract_zip_safely(&evil_zip, &dir.join("safe_out")).unwrap_err();
        assert!(err.contains("rejected"));
        assert!(!dir.join("escape.txt").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn uac_check_flags_hklm_and_requires_elevation() {
        let plan = StagedPlan {
            ops: vec![StagedAppOp {
                key: "KerkenezWindow".into(),
                repo: "KerkenezWindow".into(),
                display_name: "Kerkenez Window".into(),
                version: "0.2.1".into(),
                repo_url: "https://github.com/KerkenezDev/KerkenezWindow".into(),
                uninstall_key: "KerkenezWindow".into(),
                target_hive: RegistryHive::Hklm,
                install_dir: std::env::temp_dir(),
                executable: "KerkenezWindow.exe".into(),
                package_type: "exe".into(),
                staged_path: PathBuf::from("dummy"),
                process_names: vec!["__no_such_proc_ki__.exe".into()],
                shortcut_name: "Kerkenez Window".into(),
                is_fresh_install: false,
                create_start_menu: false,
                create_desktop: false,
                requires_elevation: true,
                cli: None,
            }],
        };
        let uac = check_uac_requirement(&plan);
        assert!(uac.needs_elevation);
        assert!(uac.reasons.iter().any(|r| r.contains("HKLM")));
        assert!(uac.reasons.iter().any(|r| r.contains("requiresElevation")));
    }
}
