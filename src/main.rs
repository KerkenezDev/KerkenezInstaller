#![cfg_attr(not(test), windows_subsystem = "windows")]

use kerkenez_installer::checker::{self, AppStatus, CheckReport};
use kerkenez_installer::config::{self, default_cli_bin_dir};
use kerkenez_installer::downloader;
use kerkenez_installer::manifest::{self, ProjectEntry, DEFAULT_MANIFEST_URL, DEFAULT_TIMEOUT_MS};
use kerkenez_installer::prereqs;
use kerkenez_installer::process;
use kerkenez_installer::registry;
use kerkenez_installer::self_update;
use kerkenez_installer::swapper::{self, ApplyReport, StagedPlan};
use kerkenez_installer::tray;
use kerkenez_installer::ui;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_DISK, FILE_TYPE_PIPE};
use windows::Win32::System::Console::{
    AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_OUTPUT_HANDLE,
};

fn attach_parent_console_if_needed() {
    unsafe {
        if let Ok(handle) = GetStdHandle(STD_OUTPUT_HANDLE) {
            if !handle.is_invalid() {
                let ft = GetFileType(handle);
                if ft == FILE_TYPE_PIPE || ft == FILE_TYPE_DISK {
                    return;
                }
            }
        }
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

enum Command {
    Ui {
        manifest: Option<String>,
    },
    StartupCheck {
        manifest: Option<String>,
    },
    Uninstall,
    FinishSelfUpdate {
        target: PathBuf,
        pid: u32,
    },
    Check {
        json: bool,
        manifest: Option<String>,
    },
    Status {
        json: bool,
    },
    Prereqs {
        target: String,
        json: bool,
        manifest: Option<String>,
    },
    Download {
        repo: String,
        out_dir: PathBuf,
        cli: bool,
        manifest: Option<String>,
    },
    Install {
        target: String,
        custom_dir: Option<PathBuf>,
        install_cli: bool,
        start_menu: bool,
        desktop: bool,
        yes: bool,
        json: bool,
        manifest: Option<String>,
    },
    Update {
        target: String,
        yes: bool,
        json: bool,
        manifest: Option<String>,
    },
    UpdateAll {
        yes: bool,
        json: bool,
        manifest: Option<String>,
    },
    ApplyStaged {
        plan_path: PathBuf,
        result_path: Option<PathBuf>,
    },
    Version,
    Help,
}

fn parse_args(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        return Ok(Command::Ui { manifest: None });
    }

    let mut manifest = None;
    let mut json = false;
    let mut cli = false;
    let mut no_cli = false;
    let mut no_start_menu = false;
    let mut no_desktop = false;
    let mut yes = false;
    let mut out_dir: Option<PathBuf> = None;
    let mut custom_dir: Option<PathBuf> = None;
    let mut result_path: Option<PathBuf> = None;
    let mut mode: Option<&str> = None;
    let mut target: Option<String> = None;
    let mut plan_path: Option<PathBuf> = None;
    let mut self_target: Option<PathBuf> = None;
    let mut parent_pid: u32 = 0;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ui" => mode = Some("ui"),
            "--startup-check" => mode = Some("startup-check"),
            "--uninstall" => mode = Some("uninstall"),
            "--finish-self-update" => mode = Some("finish-self-update"),
            "--target" => {
                i += 1;
                self_target = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing <path> after --target".to_string())?,
                ));
            }
            "--pid" => {
                i += 1;
                parent_pid = args
                    .get(i)
                    .ok_or_else(|| "missing <pid> after --pid".to_string())?
                    .parse::<u32>()
                    .map_err(|_| "invalid numeric value for --pid".to_string())?;
            }
            "--quiet" => {}
            "--check" => mode = Some("check"),
            "--status" => mode = Some("status"),
            "--prereqs" => {
                mode = Some("prereqs");
                i += 1;
                target = Some(
                    args.get(i)
                        .ok_or_else(|| "missing <KeyOrRepo> after --prereqs".to_string())?
                        .clone(),
                );
            }
            "--download" => {
                mode = Some("download");
                i += 1;
                target = Some(
                    args.get(i)
                        .ok_or_else(|| "missing <RepoName> after --download".to_string())?
                        .clone(),
                );
            }
            "--install" => {
                mode = Some("install");
                i += 1;
                target = Some(
                    args.get(i)
                        .ok_or_else(|| "missing <KeyOrRepo> after --install".to_string())?
                        .clone(),
                );
            }
            "--update" => {
                mode = Some("update");
                i += 1;
                target = Some(
                    args.get(i)
                        .ok_or_else(|| "missing <KeyOrRepo> after --update".to_string())?
                        .clone(),
                );
            }
            "--update-all" => mode = Some("update-all"),
            "--apply-staged" => {
                mode = Some("apply-staged");
                i += 1;
                let p = args
                    .get(i)
                    .ok_or_else(|| "missing <plan.json> after --apply-staged".to_string())?;
                plan_path = Some(PathBuf::from(p));
            }
            "--out" => {
                i += 1;
                out_dir = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing <Dir> after --out".to_string())?,
                ));
            }
            "--dir" => {
                i += 1;
                custom_dir = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing <CustomDir> after --dir".to_string())?,
                ));
            }
            "--result" => {
                i += 1;
                result_path = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| "missing <result.json> after --result".to_string())?,
                ));
            }
            "--manifest" => {
                i += 1;
                manifest = Some(
                    args.get(i)
                        .ok_or_else(|| "missing <url|path> after --manifest".to_string())?
                        .clone(),
                );
            }
            "--json" => json = true,
            "--cli" => cli = true,
            "--no-cli" => no_cli = true,
            "--no-start-menu" => no_start_menu = true,
            "--no-desktop" => no_desktop = true,
            "--yes" | "-y" => yes = true,
            "--version" | "-v" | "-V" => return Ok(Command::Version),
            "--help" | "-h" | "/?" => return Ok(Command::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }

    match mode {
        Some("ui") => Ok(Command::Ui { manifest }),
        Some("startup-check") => Ok(Command::StartupCheck { manifest }),
        Some("uninstall") => Ok(Command::Uninstall),
        Some("finish-self-update") => Ok(Command::FinishSelfUpdate {
            target: self_target.ok_or_else(|| "missing --target <path>".to_string())?,
            pid: parent_pid,
        }),
        Some("check") => Ok(Command::Check { json, manifest }),
        Some("status") => Ok(Command::Status { json }),
        Some("prereqs") => Ok(Command::Prereqs {
            target: target.ok_or_else(|| "missing <KeyOrRepo>".to_string())?,
            json,
            manifest,
        }),
        Some("download") => Ok(Command::Download {
            repo: target.ok_or_else(|| "missing <RepoName>".to_string())?,
            out_dir: out_dir.ok_or_else(|| "missing --out <Dir> for --download".to_string())?,
            cli,
            manifest,
        }),
        Some("install") => Ok(Command::Install {
            target: target.ok_or_else(|| "missing <KeyOrRepo>".to_string())?,
            custom_dir,
            install_cli: !no_cli,
            start_menu: !no_start_menu,
            desktop: !no_desktop,
            yes,
            json,
            manifest,
        }),
        Some("update") => Ok(Command::Update {
            target: target.ok_or_else(|| "missing <KeyOrRepo>".to_string())?,
            yes,
            json,
            manifest,
        }),
        Some("update-all") => Ok(Command::UpdateAll {
            yes,
            json,
            manifest,
        }),
        Some("apply-staged") => Ok(Command::ApplyStaged {
            plan_path: plan_path.ok_or_else(|| "missing <plan.json>".to_string())?,
            result_path,
        }),
        _ => Err("no command specified".into()),
    }
}

fn resolve_manifest_source(cli_override: Option<String>, cfg: &config::InstallerConfig) -> String {
    cli_override
        .or_else(|| cfg.manifest_url.clone())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

fn find_project<'a>(
    manifest: &'a manifest::ReleasesManifest,
    query: &str,
) -> Option<(&'a str, &'a ProjectEntry)> {
    // Exact map key first (case-insensitive)
    if let Some((k, v)) = manifest
        .projects
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(query))
    {
        return Some((k.as_str(), v));
    }
    // Match by subproject id, uninstallKey, or repo name
    manifest
        .projects
        .iter()
        .find(|(_, v)| {
            v.subproject
                .as_deref()
                .map(|s| s.eq_ignore_ascii_case(query))
                .unwrap_or(false)
                || v.install
                    .as_ref()
                    .map(|i| i.uninstall_key.eq_ignore_ascii_case(query))
                    .unwrap_or(false)
                || (v.subproject.is_none() && v.repo.eq_ignore_ascii_case(query))
        })
        .map(|(k, v)| (k.as_str(), v))
}

fn print_help() {
    println!(
        "KerkenezInstaller {} (Hub UI + Engine)\n\
         \n\
         Usage:\n\
           KerkenezInstaller                                    Open the Hub UI\n\
           KerkenezInstaller --ui [--manifest <url|path>]       Open the Hub UI\n\
           KerkenezInstaller --startup-check [--manifest <url|path>]\n\
           KerkenezInstaller --check [--json] [--manifest <url|path>]\n\
           KerkenezInstaller --status [--json]\n\
           KerkenezInstaller --prereqs <KeyOrRepo> [--json] [--manifest <url|path>]\n\
           KerkenezInstaller --download <KeyOrRepo> --out <Dir> [--cli] [--manifest <url|path>]\n\
           KerkenezInstaller --install <KeyOrRepo> [--dir <Dir>] [--no-cli] [--no-start-menu] [--no-desktop] [--yes] [--json] [--manifest <url|path>]\n\
           KerkenezInstaller --update <KeyOrRepo> [--yes] [--json] [--manifest <url|path>]\n\
           KerkenezInstaller --update-all [--yes] [--json] [--manifest <url|path>]\n\
           KerkenezInstaller --apply-staged <plan.json> [--result <result.json>]\n\
           KerkenezInstaller --uninstall [--quiet]\n\
           KerkenezInstaller --version\n\
           KerkenezInstaller --help",
        env!("CARGO_PKG_VERSION")
    );
}

fn status_label(status: AppStatus) -> &'static str {
    match status {
        AppStatus::UpdateAvailable => "UPDATE",
        AppStatus::UpToDate => "OK",
        AppStatus::AheadOfRemote => "AHEAD",
        AppStatus::Ignored => "IGNORED",
        AppStatus::NotInstalled => "AVAILABLE",
        AppStatus::NoRelease => "NO_REL",
        AppStatus::Unsupported => "SKIP",
    }
}

fn print_check_table(report: &CheckReport) {
    println!(
        "Manifest: {} (schema v{}, {} installed, {} update(s) available)\n",
        report.manifest_source,
        report.schema_version,
        report.installed_count,
        report.updates_available
    );
    println!(
        "{:<10} {:<32} {:<6} {:<9} {:<9} {}",
        "STATUS", "APP", "HIVE", "LOCAL", "REMOTE", "LOCATION"
    );
    println!("{}", "-".repeat(98));
    for app in &report.apps {
        let hive = app
            .installed_hive
            .map(|h| h.label())
            .unwrap_or("-");
        println!(
            "{:<10} {:<32} {:<6} {:<9} {:<9} {}",
            status_label(app.status),
            app.key,
            hive,
            app.local_version.as_deref().unwrap_or("-"),
            app.remote_version.as_deref().unwrap_or("-"),
            app.install_location.as_deref().unwrap_or("-")
        );
    }
}

fn run_startup_check(manifest_override: Option<String>) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);

    let Ok(m) = manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) else {
        return ExitCode::SUCCESS;
    };
    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let cli_dir = default_cli_bin_dir();
    let report = checker::evaluate_updates(&src, &m, &installed, &cfg, Some(&cli_dir));

    if report.updates_available == 0 {
        return ExitCode::SUCCESS;
    }

    tray::run_update_tray(report, src, cfg.show_balloon);
    ExitCode::SUCCESS
}

fn run_check(json: bool, manifest_override: Option<String>) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);

    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let cli_dir = default_cli_bin_dir();
    let report = checker::evaluate_updates(&src, &m, &installed, &cfg, Some(&cli_dir));

    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("error: failed to serialize report: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        print_check_table(&report);
    }
    ExitCode::SUCCESS
}

fn run_status(json: bool) -> ExitCode {
    let cfg_path = config::config_path();
    let cfg = cfg_path
        .as_deref()
        .map(config::load_config)
        .unwrap_or_default();
    let installed = registry::scan_all_uninstall(Some("Kerkenez"));

    if json {
        let payload = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "config_path": cfg_path.map(|p| p.to_string_lossy().to_string()),
            "default_install_root": config::default_install_root().to_string_lossy().to_string(),
            "default_cli_bin_dir": default_cli_bin_dir().to_string_lossy().to_string(),
            "ignored_repos": cfg.ignored_repos,
            "installed_count": installed.len(),
            "installed": installed,
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        println!(
            "KerkenezInstaller {} — {} Uninstall entry/entries detected (HKCU + HKLM)",
            env!("CARGO_PKG_VERSION"),
            installed.len()
        );
        if let Some(p) = cfg_path {
            println!("Config: {}", p.display());
        }
        println!("Default install root: {}", config::default_install_root().display());
        println!("CLI bin dir: {}", default_cli_bin_dir().display());
        if !cfg.ignored_repos.is_empty() {
            println!("Ignored repos: {}", cfg.ignored_repos.join(", "));
        }
        println!();
        for app in installed {
            println!(
                "{:<32} {:<5} {:<10} {}",
                app.key_name,
                app.hive.label(),
                app.display_version.as_deref().unwrap_or("-"),
                app.install_location.as_deref().unwrap_or("-")
            );
        }
    }
    ExitCode::SUCCESS
}

fn run_prereqs(target: String, json: bool, manifest_override: Option<String>) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);

    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some((key, project)) = find_project(&m, &target) else {
        eprintln!("error: app '{target}' not found in manifest");
        return ExitCode::FAILURE;
    };
    let Some(install) = project.install.as_ref() else {
        eprintln!("error: app '{key}' has no install metadata");
        return ExitCode::FAILURE;
    };

    let report = prereqs::evaluate_prereqs(install);
    if json {
        let payload = serde_json::json!({
            "key": key,
            "repo": project.repo,
            "scope": install.scope_label(),
            "requires_elevation": install.requires_elevation,
            "prereqs": report,
        });
        println!("{}", serde_json::to_string_pretty(&payload).unwrap_or_default());
    } else {
        println!(
            "Prerequisites for {} (scope={}, requiresElevation={}):",
            key,
            install.scope_label(),
            install.requires_elevation
        );
        println!(
            "  Windows build : {} (required: {}, ok={})",
            report
                .windows_build
                .map(|b| b.to_string())
                .unwrap_or_else(|| "unknown".into()),
            report
                .required_windows_build
                .map(|b| b.to_string())
                .unwrap_or_else(|| "any".into()),
            report.windows_ok
        );
        println!(
            "  .NET Desktop  : required={}, ok={} (installed: {})",
            report.dotnet_required.as_deref().unwrap_or("none"),
            report.dotnet_ok,
            if report.detected_dotnet_versions.is_empty() {
                "none".into()
            } else {
                report.detected_dotnet_versions.join(", ")
            }
        );
        for rec in &report.recommendations {
            let state = if rec.satisfied { "OK" } else { &rec.severity };
            println!("  [{state}] {}: {}", rec.id, rec.message);
        }
    }
    ExitCode::SUCCESS
}

fn run_download(
    target: String,
    out_dir: PathBuf,
    cli: bool,
    manifest_override: Option<String>,
) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);

    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    let Some((key, project)) = find_project(&m, &target) else {
        eprintln!("error: repo '{target}' not found in manifest");
        return ExitCode::FAILURE;
    };

    let Some(install) = project.install.as_ref() else {
        eprintln!("error: repo '{key}' has no install metadata");
        return ExitCode::FAILURE;
    };

    let asset_name = if cli {
        match install.cli.as_ref() {
            Some(c) => c.asset.clone(),
            None => {
                eprintln!("error: repo '{key}' has no companion CLI asset");
                return ExitCode::FAILURE;
            }
        }
    } else {
        match install.asset.as_ref() {
            Some(a) => a.clone(),
            None => {
                eprintln!("error: repo '{key}' has no installable release asset");
                return ExitCode::FAILURE;
            }
        }
    };

    let Some(asset) = manifest::find_asset(project, &asset_name) else {
        eprintln!("error: asset '{asset_name}' not found in latest release of '{key}'");
        return ExitCode::FAILURE;
    };

    let staged_name = downloader::staged_filename(&asset.name);
    let dest = out_dir.join(&staged_name);
    println!("Downloading {} -> {} ...", asset.download_url, dest.display());

    match downloader::download_verified_asset(&project.repo, asset, &dest, 60_000) {
        Ok(res) => {
            println!(
                "Verified OK: {} ({} bytes, sha256={})",
                dest.display(),
                res.bytes_written,
                res.sha256
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn confirm_apply(plan: &StagedPlan, needs_uac: bool, reasons: &[String], yes: bool) -> bool {
    if yes {
        return true;
    }
    println!("\nReady to apply {} update(s)/install(s):", plan.ops.len());
    for op in &plan.ops {
        println!(
            "  - {} -> {} ({})",
            op.key,
            op.install_dir.display(),
            op.version
        );
    }
    if needs_uac {
        println!("\nUAC elevation required:");
        for r in reasons {
            println!("  * {r}");
        }
    }
    print!("\nClose running app(s), apply, and relaunch? [Y/n]: ");
    let _ = io::stdout().flush();
    let mut line = String::new();
    if io::stdin().read_line(&mut line).is_err() {
        return false;
    }
    let ans = line.trim().to_ascii_lowercase();
    ans.is_empty() || ans == "y" || ans == "yes"
}

fn execute_plan_with_uac(plan: &StagedPlan, yes: bool, json: bool) -> ExitCode {
    let uac = swapper::check_uac_requirement(plan);
    if !confirm_apply(plan, uac.needs_elevation, &uac.reasons, yes) {
        eprintln!("Cancelled.");
        return ExitCode::SUCCESS;
    }

    let report: ApplyReport = if uac.needs_elevation && !process::is_current_process_elevated() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let plan_file = std::env::temp_dir().join(format!("ki_plan_{stamp}.json"));
        let result_file = std::env::temp_dir().join(format!("ki_result_{stamp}.json"));
        let plan_json = match serde_json::to_string_pretty(plan) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("error: failed serializing staged plan: {e}");
                return ExitCode::FAILURE;
            }
        };
        if let Err(e) = fs::write(&plan_file, plan_json) {
            eprintln!("error: failed writing staged plan: {e}");
            return ExitCode::FAILURE;
        }
        let args = format!(
            "--apply-staged \"{}\" --result \"{}\"",
            plan_file.display(),
            result_file.display()
        );
        let run_res = process::run_self_elevated(&args);
        let _ = fs::remove_file(&plan_file);
        match run_res {
            Ok(_) => {
                let raw = fs::read_to_string(&result_file).unwrap_or_default();
                let _ = fs::remove_file(&result_file);
                serde_json::from_str(&raw).unwrap_or(ApplyReport {
                    ok: false,
                    results: Vec::new(),
                })
            }
            Err(e) => {
                let _ = fs::remove_file(&result_file);
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        swapper::apply_staged_plan(plan)
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    } else {
        for r in &report.results {
            if r.ok {
                println!(
                    "OK: {} -> {} (cli={}, relaunched={})",
                    r.key,
                    r.installed_exe.as_deref().unwrap_or(&r.install_dir),
                    r.cli_installed,
                    r.relaunched
                );
            } else {
                eprintln!(
                    "FAIL: {} — {}",
                    r.key,
                    r.error.as_deref().unwrap_or("unknown error")
                );
            }
        }
    }

    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn run_install(
    target: String,
    custom_dir: Option<PathBuf>,
    install_cli: bool,
    start_menu: bool,
    desktop: bool,
    yes: bool,
    json: bool,
    manifest_override: Option<String>,
) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);
    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some((key, project)) = find_project(&m, &target) else {
        eprintln!("error: app '{target}' not found in manifest");
        return ExitCode::FAILURE;
    };

    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let uk = project
        .install
        .as_ref()
        .map(|i| i.uninstall_key.as_str())
        .unwrap_or(key);
    let existing = installed
        .iter()
        .find(|a| a.key_name.eq_ignore_ascii_case(uk));

    if let Some(ref inst) = project.install {
        let p = prereqs::evaluate_prereqs(inst);
        if !json {
            for rec in p.recommendations.iter().filter(|r| !r.satisfied) {
                println!("NOTE [{}]: {}", rec.severity, rec.message);
            }
            if !p.dotnet_ok {
                println!(
                    "WARNING: Required .NET Desktop Runtime ({}) not detected.",
                    p.dotnet_required.as_deref().unwrap_or("")
                );
            }
            if !p.windows_ok {
                println!(
                    "WARNING: Requires Windows build {}+ (detected: {:?}).",
                    p.required_windows_build.unwrap_or(0),
                    p.windows_build
                );
            }
        }
    }

    let op = match swapper::stage_app(
        project,
        existing,
        &cfg,
        custom_dir.as_deref(),
        install_cli,
        start_menu,
        desktop,
        60_000,
    ) {
        Ok(op) => op,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    execute_plan_with_uac(&StagedPlan { ops: vec![op] }, yes, json)
}

fn run_update(
    target: String,
    yes: bool,
    json: bool,
    manifest_override: Option<String>,
) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);
    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let Some((key, project)) = find_project(&m, &target) else {
        eprintln!("error: app '{target}' not found in manifest");
        return ExitCode::FAILURE;
    };

    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let uk = project
        .install
        .as_ref()
        .map(|i| i.uninstall_key.as_str())
        .unwrap_or(key);
    let Some(existing) = installed
        .iter()
        .find(|a| a.key_name.eq_ignore_ascii_case(uk))
    else {
        eprintln!("error: '{key}' is not currently installed (use --install instead)");
        return ExitCode::FAILURE;
    };

    let cli_dir = default_cli_bin_dir();
    let cli_already_installed = project
        .install
        .as_ref()
        .and_then(|i| i.cli.as_ref())
        .map(|c| cli_dir.join(&c.executable).exists())
        .unwrap_or(false);

    let op = match swapper::stage_app(
        project,
        Some(existing),
        &cfg,
        None,
        cli_already_installed,
        false,
        false,
        60_000,
    ) {
        Ok(op) => op,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };

    execute_plan_with_uac(&StagedPlan { ops: vec![op] }, yes, json)
}

fn run_update_all(yes: bool, json: bool, manifest_override: Option<String>) -> ExitCode {
    let cfg = config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default();
    let src = resolve_manifest_source(manifest_override, &cfg);
    let m = match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let cli_dir = default_cli_bin_dir();
    let report = checker::evaluate_updates(&src, &m, &installed, &cfg, Some(&cli_dir));
    let outdated: Vec<_> = report.outdated_apps().cloned().collect();
    if outdated.is_empty() {
        if json {
            println!("{}", serde_json::json!({ "ok": true, "results": [] }));
        } else {
            println!("All installed Kerkenez apps are up to date.");
        }
        return ExitCode::SUCCESS;
    }

    let mut ops = Vec::new();
    for app in outdated {
        let Some(project) = m.projects.get(&app.key) else {
            continue;
        };
        let existing = installed
            .iter()
            .find(|i| i.key_name.eq_ignore_ascii_case(&app.uninstall_key));
        match swapper::stage_app(
            project,
            existing,
            &cfg,
            None,
            app.cli_installed,
            false,
            false,
            60_000,
        ) {
            Ok(op) => ops.push(op),
            Err(e) => eprintln!("error staging {}: {e}", app.key),
        }
    }

    if ops.is_empty() {
        return ExitCode::FAILURE;
    }
    execute_plan_with_uac(&StagedPlan { ops }, yes, json)
}

fn run_apply_staged(plan_path: PathBuf, result_path: Option<PathBuf>) -> ExitCode {
    let raw = match fs::read_to_string(&plan_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: failed reading {}: {e}", plan_path.display());
            return ExitCode::FAILURE;
        }
    };
    let plan: StagedPlan = match serde_json::from_str(&raw) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("error: invalid plan JSON: {e}");
            return ExitCode::FAILURE;
        }
    };
    let report = swapper::apply_staged_plan(&plan);
    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
    if let Some(rp) = result_path {
        let _ = fs::write(rp, &json);
    } else {
        println!("{json}");
    }
    if report.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_gui_or_silent = args.is_empty()
        || args
            .iter()
            .any(|a| a == "--startup-check" || a == "--ui" || a == "--finish-self-update");
    if !is_gui_or_silent {
        attach_parent_console_if_needed();
    }

    let cmd = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("error: {e}");
            print_help();
            return ExitCode::from(2);
        }
    };

    match cmd {
        Command::Ui { manifest } => {
            self_update::register_or_heal_self();
            ui::run_hub_window(manifest);
            ExitCode::SUCCESS
        }
        Command::StartupCheck { manifest } => run_startup_check(manifest),
        Command::Uninstall => match self_update::uninstall_self() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("error: {e}");
                ExitCode::FAILURE
            }
        },
        Command::FinishSelfUpdate { target, pid } => {
            match self_update::finish_self_update(&target, pid) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => ExitCode::FAILURE,
            }
        }
        Command::Check { json, manifest } => run_check(json, manifest),
        Command::Status { json } => run_status(json),
        Command::Prereqs {
            target,
            json,
            manifest,
        } => run_prereqs(target, json, manifest),
        Command::Download {
            repo,
            out_dir,
            cli,
            manifest,
        } => run_download(repo, out_dir, cli, manifest),
        Command::Install {
            target,
            custom_dir,
            install_cli,
            start_menu,
            desktop,
            yes,
            json,
            manifest,
        } => run_install(
            target,
            custom_dir,
            install_cli,
            start_menu,
            desktop,
            yes,
            json,
            manifest,
        ),
        Command::Update {
            target,
            yes,
            json,
            manifest,
        } => run_update(target, yes, json, manifest),
        Command::UpdateAll {
            yes,
            json,
            manifest,
        } => run_update_all(yes, json, manifest),
        Command::ApplyStaged {
            plan_path,
            result_path,
        } => run_apply_staged(plan_path, result_path),
        Command::Version => {
            println!("KerkenezInstaller {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Command::Help => {
            print_help();
            ExitCode::SUCCESS
        }
    }
}
