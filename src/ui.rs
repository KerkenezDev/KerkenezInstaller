use crate::checker::{self, AppStatus};
use crate::config::{self, default_cli_bin_dir, InstallerConfig};
use crate::downloader;
use crate::manifest::{self, ReleasesManifest, DEFAULT_MANIFEST_URL, DEFAULT_TIMEOUT_MS};
use crate::prereqs;
use crate::process;
use crate::registry;
use crate::self_update;
use crate::semver;
use crate::shortcuts;
use crate::swapper::{self, ApplyReport, StagedAppOp, StagedPlan};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy};
use tao::platform::windows::WindowExtWindows;
use tao::window::{Window, WindowBuilder};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadIconW, LoadImageW, SendMessageW, HICON, ICON_BIG, ICON_SMALL,
    IMAGE_ICON, LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, SW_SHOWNORMAL,
    WM_SETICON,
};
use wry::http::header::CONTENT_TYPE;
use wry::http::Response;
use wry::{WebContext, WebViewBuilder};

const INDEX_HTML: &str = include_str!("../ui/index.html");
const APP_ICON_ICO: &[u8] = include_bytes!("../resources/KerkenezDev.ico");

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcCommand {
    GetState,
    Refresh,
    EnqueueInstall {
        key: String,
        custom_dir: Option<String>,
        install_cli: bool,
        create_start_menu: bool,
        create_desktop: bool,
    },
    EnqueueInstallBatch {
        keys: Vec<String>,
        install_cli: bool,
        create_start_menu: bool,
        create_desktop: bool,
    },
    EnqueueUpdate {
        key: String,
    },
    EnqueueUpdateAll,
    RemoveQueueItem {
        key: String,
    },
    ClearQueue,
    RequestApplyQueue,
    ApplyQueue,
    ToggleIgnore {
        key: String,
        ignored: bool,
    },
    ToggleCli {
        key: String,
        install: bool,
    },
    LaunchApp {
        key: String,
    },
    OpenFolder {
        key: String,
    },
    OpenRepo {
        key: String,
    },
    OpenReleaseNotes {
        key: String,
    },
    UninstallApp {
        key: String,
    },
    BrowseFolder {
        initial_dir: Option<String>,
    },
    UpdateSettings {
        startup_check_enabled: bool,
        show_balloon: bool,
        default_install_root: Option<String>,
        #[serde(default)]
        create_start_menu: bool,
        #[serde(default)]
        create_desktop: bool,
        #[serde(default)]
        relocate_self: bool,
    },
    DismissFirstRun,
    CreateSelfShortcuts {
        start_menu: bool,
        desktop: bool,
    },
    OpenExternal {
        target: String,
    },
    SelfUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueStatus {
    Queued,
    Downloading,
    Staged,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
pub struct UiQueueItem {
    pub key: String,
    pub display_name: String,
    pub version: String,
    pub kind: String,
    pub status: QueueStatus,
    pub install_dir: String,
    pub cli: Option<String>,
    pub error: Option<String>,
}

struct QueueEntry {
    gen: u64,
    key: String,
    display_name: String,
    version: String,
    kind: String,
    status: QueueStatus,
    install_dir: String,
    cli: Option<String>,
    error: Option<String>,
    op: Option<StagedAppOp>,
}

impl QueueEntry {
    fn to_ui(&self) -> UiQueueItem {
        UiQueueItem {
            key: self.key.clone(),
            display_name: self.display_name.clone(),
            version: self.version.clone(),
            kind: self.kind.clone(),
            status: self.status,
            install_dir: self.install_dir.clone(),
            cli: self.cli.clone(),
            error: self.error.clone(),
        }
    }
}

enum QueueJob {
    Install {
        gen: u64,
        key: String,
        custom_dir: Option<String>,
        install_cli: bool,
        create_start_menu: bool,
        create_desktop: bool,
    },
    Update {
        gen: u64,
        key: String,
    },
}

#[derive(Debug, Clone, Serialize)]
struct UiAppItem {
    key: String,
    repo: String,
    name: String,
    description: String,
    section: String,
    stack: String,
    status: AppStatus,
    local_version: Option<String>,
    remote_version: Option<String>,
    install_location: Option<String>,
    default_install_dir: Option<String>,
    installed_hive: Option<String>,
    install_scope: String,
    cli_executable: Option<String>,
    cli_installed: bool,
    requires_elevation: bool,
    requires_dot_net: Option<String>,
    dotnet_ok: bool,
    min_windows_build: Option<u32>,
    windows_ok: bool,
    recommendations: Vec<prereqs::RecommendationCheck>,
    repo_url: String,
    release_url: Option<String>,
    asset_size: Option<u64>,
    published_at: Option<String>,
    project_status: String,
    package_type: Option<String>,
    is_self: bool,
}

#[derive(Debug, Clone, Serialize)]
struct UiStatePayload {
    self_version: String,
    first_run: bool,
    needs_relocation: bool,
    default_self_dir: String,
    manifest_source: String,
    installed_count: usize,
    updates_available: usize,
    error: Option<String>,
    self_update: Option<serde_json::Value>,
    settings: serde_json::Value,
    apps: Vec<UiAppItem>,
    queue: Vec<UiQueueItem>,
}

#[derive(Debug, Clone)]
enum UserEvent {
    JsEvent(serde_json::Value),
    ExitApp,
}

struct SharedState {
    manifest_override: Option<String>,
    manifest: Option<ReleasesManifest>,
    manifest_source: String,
    queue: Vec<QueueEntry>,
    next_gen: u64,
}

impl SharedState {
    fn new(manifest_override: Option<String>) -> Self {
        Self {
            manifest_override,
            manifest: None,
            manifest_source: DEFAULT_MANIFEST_URL.to_string(),
            queue: Vec::new(),
            next_gen: 1,
        }
    }

    fn enqueue_entry(
        &mut self,
        key: String,
        display_name: String,
        version: String,
        kind: &str,
        install_dir: String,
        cli: Option<String>,
    ) -> Option<u64> {
        if let Some(pos) = self.queue.iter().position(|e| e.key.eq_ignore_ascii_case(&key)) {
            if matches!(
                self.queue[pos].status,
                QueueStatus::Queued | QueueStatus::Downloading | QueueStatus::Staged
            ) {
                return None;
            }
            // Failed entry can be retried cleanly.
            self.queue.remove(pos);
        }
        let gen = self.next_gen;
        self.next_gen += 1;
        self.queue.push(QueueEntry {
            gen,
            key,
            display_name,
            version,
            kind: kind.to_string(),
            status: QueueStatus::Queued,
            install_dir,
            cli,
            error: None,
            op: None,
        });
        Some(gen)
    }

    fn remove_entry(&mut self, key: &str) -> Option<StagedAppOp> {
        let pos = self
            .queue
            .iter()
            .position(|e| e.key.eq_ignore_ascii_case(key))?;
        let removed = self.queue.remove(pos);
        removed.op
    }

    fn clear_non_downloading(&mut self) -> Vec<StagedAppOp> {
        let mut ops = Vec::new();
        let mut kept = Vec::new();
        for entry in self.queue.drain(..) {
            if entry.status == QueueStatus::Downloading {
                kept.push(entry);
            } else if let Some(op) = entry.op {
                ops.push(op);
            }
        }
        self.queue = kept;
        ops
    }

    fn ui_queue(&self) -> Vec<UiQueueItem> {
        self.queue.iter().map(QueueEntry::to_ui).collect()
    }
}

pub fn resolve_external_target(target: &str) -> Option<&'static str> {
    match target {
        "website" => Some("https://kerkenez.dev/"),
        "github" => Some("https://github.com/KerkenezDev"),
        "dotnet10" => Some("https://dotnet.microsoft.com/en-us/download/dotnet/10.0"),
        _ => None,
    }
}

pub fn is_allowed_github_url(url: &str) -> bool {
    url.starts_with("https://github.com/KerkenezDev/")
        && !url
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b == b'\\' || b == b'@')
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn shell_open(target: &str) {
    let verb = to_wide("open");
    let t = to_wide(target);
    unsafe {
        let _ = ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(t.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn load_config_current() -> InstallerConfig {
    config::config_path()
        .map(|p| config::load_config(&p))
        .unwrap_or_default()
}

fn resolve_manifest_source(manifest_override: &Option<String>, cfg: &InstallerConfig) -> String {
    manifest_override
        .clone()
        .or_else(|| cfg.manifest_url.clone())
        .unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_string())
}

fn cleanup_staged_op(op: StagedAppOp) {
    let _ = fs::remove_file(op.staged_path);
    if let Some(cli) = op.cli {
        let _ = fs::remove_file(cli.staged_path);
    }
}

fn is_first_run() -> bool {
    config::config_path()
        .map(|p| !p.is_file())
        .unwrap_or(false)
}

/// Fetches (outside the mutex) and builds the full Hub UI state payload.
fn fetch_and_build_state(shared: &Arc<Mutex<SharedState>>, fetch_fresh: bool) -> UiStatePayload {
    let cfg = load_config_current();
    let (override_url, has_manifest) = {
        let g = shared.lock().unwrap();
        (g.manifest_override.clone(), g.manifest.is_some())
    };
    let src = resolve_manifest_source(&override_url, &cfg);

    let mut err_msg: Option<String> = None;
    let fetched = if fetch_fresh || !has_manifest {
        match manifest::load_manifest(&src, DEFAULT_TIMEOUT_MS) {
            Ok(m) => Some(m),
            Err(e) => {
                err_msg = Some(e.to_string());
                None
            }
        }
    } else {
        None
    };

    let (manifest_opt, queue_ui) = {
        let mut g = shared.lock().unwrap();
        g.manifest_source = src.clone();
        if let Some(m) = fetched {
            g.manifest = Some(m);
        }
        (g.manifest.clone(), g.ui_queue())
    };

    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
    let cli_dir = default_cli_bin_dir();
    let win_build = prereqs::windows_build_number();
    let dotnet_versions = prereqs::detect_dotnet_desktop_versions(&prereqs::default_dotnet_root());

    let mut apps = Vec::new();
    let mut installed_count = 0usize;
    let mut updates_available = 0usize;
    let mut self_update_info = None;

    if let Some(ref m) = manifest_opt {
        let report = checker::evaluate_updates(&src, m, &installed, &cfg, Some(&cli_dir));
        installed_count = report.installed_count;
        updates_available = report.updates_available;

        if let Some(self_proj) = m.projects.get(self_update::SELF_UNINSTALL_KEY) {
            if let Some(ref rel) = self_proj.latest {
                if semver::is_remote_newer(&rel.version, env!("CARGO_PKG_VERSION")) {
                    self_update_info = Some(serde_json::json!({
                        "version": rel.version,
                        "url": rel.url,
                    }));
                }
            }
        }

        for r in report.apps {
            if r.status == AppStatus::Unsupported {
                continue;
            }
            let Some(proj) = m.projects.get(&r.key) else {
                continue;
            };
            let default_dir = proj
                .install
                .as_ref()
                .map(|i| swapper::default_app_install_dir(i, &cfg).to_string_lossy().to_string());

            let dotnet_ok = match r.requires_dot_net.as_deref() {
                Some(spec) => spec
                    .split('.')
                    .next()
                    .and_then(|s| s.parse::<u32>().ok())
                    .map(|maj| dotnet_versions.iter().any(|v| v.starts_with(&format!("{maj}."))))
                    .unwrap_or(true),
                None => true,
            };
            let windows_ok = match (r.min_windows_build, win_build) {
                (Some(req), Some(cur)) => cur >= req,
                _ => true,
            };

            let asset_size = proj
                .install
                .as_ref()
                .and_then(|i| i.asset.as_deref())
                .and_then(|a| manifest::find_asset(proj, a))
                .map(|a| a.size);

            let is_self = r.key.eq_ignore_ascii_case(self_update::SELF_UNINSTALL_KEY);
            apps.push(UiAppItem {
                key: r.key,
                repo: r.repo,
                name: r.name,
                description: proj.description.clone(),
                section: r.section,
                stack: proj.stack.clone(),
                status: r.status,
                local_version: r.local_version,
                remote_version: r.remote_version,
                install_location: r.install_location,
                default_install_dir: default_dir,
                installed_hive: r.installed_hive.map(|h| h.label().to_string()),
                install_scope: r.install_scope,
                cli_executable: r.cli_executable,
                cli_installed: r.cli_installed,
                requires_elevation: r.requires_elevation,
                requires_dot_net: r.requires_dot_net,
                dotnet_ok,
                min_windows_build: r.min_windows_build,
                windows_ok,
                recommendations: r.recommendations,
                repo_url: proj.repo_url.clone(),
                release_url: proj.latest.as_ref().map(|rel| rel.url.clone()),
                asset_size,
                published_at: proj.latest.as_ref().and_then(|rel| rel.published_at.clone()),
                project_status: proj.status.clone(),
                package_type: proj.install.as_ref().and_then(|i| i.package_type.clone()),
                is_self,
            });
        }
    }

    let first_run = is_first_run();
    let needs_relocation = self_update::needs_relocation();
    let default_self_dir = self_update::default_self_install_dir()
        .to_string_lossy()
        .to_string();
    let settings = serde_json::json!({
        "startup_check_enabled": self_update::is_startup_enabled(),
        "show_balloon": if first_run { true } else { cfg.show_balloon },
        "default_install_root": cfg
            .default_install_root
            .clone()
            .unwrap_or_else(|| config::default_install_root().to_string_lossy().to_string()),
    });

    UiStatePayload {
        self_version: env!("CARGO_PKG_VERSION").to_string(),
        first_run,
        needs_relocation,
        default_self_dir,
        manifest_source: src,
        installed_count,
        updates_available,
        error: err_msg,
        self_update: self_update_info,
        settings,
        apps,
        queue: queue_ui,
    }
}

fn push_state(proxy: &EventLoopProxy<UserEvent>, payload: UiStatePayload) {
    let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
        "type": "state",
        "payload": payload,
    })));
}

fn push_queue(proxy: &EventLoopProxy<UserEvent>, items: Vec<UiQueueItem>) {
    let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
        "type": "queue_update",
        "queue": items,
    })));
}

fn push_toast(proxy: &EventLoopProxy<UserEvent>, message: &str, error: bool) {
    let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
        "type": "toast",
        "message": message,
        "error": error,
    })));
}

fn spawn_queue_worker(
    rx: mpsc::Receiver<QueueJob>,
    shared: Arc<Mutex<SharedState>>,
    proxy: EventLoopProxy<UserEvent>,
) {
    std::thread::spawn(move || {
        while let Ok(job) = rx.recv() {
            let (job_gen, job_key) = match &job {
                QueueJob::Install { gen, key, .. } | QueueJob::Update { gen, key } => {
                    (*gen, key.clone())
                }
            };

            // Mark Downloading if still queued with matching generation.
            let (proj_opt, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let Some(entry) = g
                    .queue
                    .iter_mut()
                    .find(|e| e.gen == job_gen && e.key.eq_ignore_ascii_case(&job_key))
                else {
                    continue;
                };
                entry.status = QueueStatus::Downloading;
                entry.error = None;
                let proj = g
                    .manifest
                    .as_ref()
                    .and_then(|m| m.projects.get(&job_key).cloned());
                (proj, g.ui_queue())
            };
            push_queue(&proxy, ui_snap);

            let Some(project) = proj_opt else {
                let snap = {
                    let mut g = shared.lock().unwrap();
                    if let Some(e) = g.queue.iter_mut().find(|e| e.gen == job_gen) {
                        e.status = QueueStatus::Failed;
                        e.error = Some("App not found in manifest.".into());
                    }
                    g.ui_queue()
                };
                push_queue(&proxy, snap);
                continue;
            };

            let cfg = load_config_current();
            let stage_res = match job {
                QueueJob::Install {
                    custom_dir,
                    install_cli,
                    create_start_menu,
                    create_desktop,
                    ..
                } => {
                    let custom = custom_dir
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                    swapper::stage_app(
                        &project,
                        None,
                        &cfg,
                        custom.as_deref(),
                        install_cli,
                        create_start_menu,
                        create_desktop,
                        60_000,
                    )
                }
                QueueJob::Update { key, .. } => {
                    if project
                        .catalog_key()
                        .eq_ignore_ascii_case(self_update::SELF_UNINSTALL_KEY)
                    {
                        self_update::stage_self_update_only(&project).map(|staged_path| {
                            let cur_dir = std::env::current_exe()
                                .ok()
                                .and_then(|p| p.parent().map(PathBuf::from))
                                .unwrap_or_else(self_update::default_self_install_dir);
                            let ver = project
                                .latest
                                .as_ref()
                                .map(|r| r.version.clone())
                                .unwrap_or_default();
                            StagedAppOp {
                                key: self_update::SELF_UNINSTALL_KEY.into(),
                                repo: project.repo.clone(),
                                display_name: project.name.clone(),
                                version: ver,
                                uninstall_key: self_update::SELF_UNINSTALL_KEY.into(),
                                package_type: "exe".into(),
                                install_dir: cur_dir,
                                executable: "KerkenezInstaller.exe".into(),
                                shortcut_name: self_update::SELF_SHORTCUT_NAME.into(),
                                staged_path,
                                process_names: vec![],
                                target_hive: registry::RegistryHive::Hkcu,
                                requires_elevation: false,
                                is_fresh_install: false,
                                create_start_menu: false,
                                create_desktop: false,
                                repo_url: project.repo_url.clone(),
                                cli: None,
                            }
                        })
                    } else {
                        let installed = registry::scan_all_uninstall(Some("Kerkenez"));
                        let uk = project
                            .install
                            .as_ref()
                            .map(|i| i.uninstall_key.as_str())
                            .unwrap_or(&key);
                        let existing = installed
                            .iter()
                            .find(|a| a.key_name.eq_ignore_ascii_case(uk));
                        let cli_dir = default_cli_bin_dir();
                        let cli_present = project
                            .install
                            .as_ref()
                            .and_then(|i| i.cli.as_ref())
                            .map(|c| cli_dir.join(&c.executable).exists())
                            .unwrap_or(false);
                        swapper::stage_app(
                            &project,
                            existing,
                            &cfg,
                            None,
                            cli_present,
                            false,
                            false,
                            60_000,
                        )
                    }
                }
            };

            let (snap, discarded_op) = {
                let mut g = shared.lock().unwrap();
                let mut discard = None;
                if let Some(entry) = g.queue.iter_mut().find(|e| e.gen == job_gen) {
                    match stage_res {
                        Ok(op) => {
                            entry.install_dir = op.install_dir.to_string_lossy().to_string();
                            entry.cli = op.cli.as_ref().map(|c| c.executable.clone());
                            entry.status = QueueStatus::Staged;
                            entry.error = None;
                            entry.op = Some(op);
                        }
                        Err(e) => {
                            entry.status = QueueStatus::Failed;
                            entry.error = Some(e);
                        }
                    }
                } else if let Ok(op) = stage_res {
                    // User cancelled/removed while downloading — clean up immediately.
                    discard = Some(op);
                }
                (g.ui_queue(), discard)
            };

            if let Some(op) = discarded_op {
                cleanup_staged_op(op);
            }
            push_queue(&proxy, snap);
        }
    });
}

fn handle_ipc(
    raw: &str,
    shared: Arc<Mutex<SharedState>>,
    queue_tx: Sender<QueueJob>,
    proxy: EventLoopProxy<UserEvent>,
) {
    let cmd: IpcCommand = match serde_json::from_str(raw) {
        Ok(c) => c,
        Err(e) => {
            push_toast(&proxy, &format!("Invalid UI command: {e}"), true);
            return;
        }
    };

    match cmd {
        IpcCommand::GetState | IpcCommand::Refresh => {
            std::thread::spawn(move || {
                let payload = fetch_and_build_state(&shared, true);
                push_state(&proxy, payload);
            });
        }
        IpcCommand::EnqueueInstall {
            key,
            custom_dir,
            install_cli,
            create_start_menu,
            create_desktop,
        } => {
            let cfg = load_config_current();
            let (gen_opt, ui_snap, cli_label) = {
                let mut g = shared.lock().unwrap();
                let proj = g.manifest.as_ref().and_then(|m| m.projects.get(&key).cloned());
                let Some(project) = proj else {
                    push_toast(&proxy, &format!("App '{key}' not found in manifest."), true);
                    return;
                };
                let ver = project
                    .latest
                    .as_ref()
                    .map(|r| r.version.clone())
                    .unwrap_or_default();
                let dir = custom_dir
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string())
                    .or_else(|| {
                        project
                            .install
                            .as_ref()
                            .map(|i| swapper::default_app_install_dir(i, &cfg).to_string_lossy().to_string())
                    })
                    .unwrap_or_default();
                let cli_name = if install_cli {
                    project
                        .install
                        .as_ref()
                        .and_then(|i| i.cli.as_ref())
                        .map(|c| c.executable.clone())
                } else {
                    None
                };
                let gen = g.enqueue_entry(key.clone(), project.name, ver, "install", dir, cli_name.clone());
                (gen, g.ui_queue(), cli_name)
            };
            let _ = cli_label;
            if let Some(gen) = gen_opt {
                push_queue(&proxy, ui_snap);
                let _ = queue_tx.send(QueueJob::Install {
                    gen,
                    key,
                    custom_dir,
                    install_cli,
                    create_start_menu,
                    create_desktop,
                });
            }
        }
        IpcCommand::EnqueueInstallBatch {
            keys,
            install_cli,
            create_start_menu,
            create_desktop,
        } => {
            let cfg = load_config_current();
            let (jobs, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let mut out_jobs = Vec::new();
                for key in keys {
                    let Some(project) = g
                        .manifest
                        .as_ref()
                        .and_then(|m| m.projects.get(&key).cloned())
                    else {
                        continue;
                    };
                    let Some(inst) = project.install.as_ref() else {
                        continue;
                    };
                    if !inst.supported || project.latest.is_none() {
                        continue;
                    }
                    let ver = project
                        .latest
                        .as_ref()
                        .map(|r| r.version.clone())
                        .unwrap_or_default();
                    let dir = swapper::default_app_install_dir(inst, &cfg)
                        .to_string_lossy()
                        .to_string();
                    let want_cli = install_cli && inst.cli.is_some();
                    let cli_name = if want_cli {
                        inst.cli.as_ref().map(|c| c.executable.clone())
                    } else {
                        None
                    };
                    if let Some(gen) = g.enqueue_entry(
                        key.clone(),
                        project.name,
                        ver,
                        "install",
                        dir,
                        cli_name,
                    ) {
                        out_jobs.push(QueueJob::Install {
                            gen,
                            key,
                            custom_dir: None,
                            install_cli: want_cli,
                            create_start_menu,
                            create_desktop,
                        });
                    }
                }
                (out_jobs, g.ui_queue())
            };
            push_queue(&proxy, ui_snap);
            if jobs.is_empty() {
                push_toast(&proxy, "Selected apps are already queued.", false);
            } else {
                let count = jobs.len();
                for job in jobs {
                    let _ = queue_tx.send(job);
                }
                push_toast(
                    &proxy,
                    &format!("Queued {count} app{} for installation.", if count == 1 { "" } else { "s" }),
                    false,
                );
            }
        }
        IpcCommand::EnqueueUpdate { key } => {
            let (gen_opt, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let proj = g.manifest.as_ref().and_then(|m| m.projects.get(&key).cloned());
                let Some(project) = proj else {
                    push_toast(&proxy, &format!("App '{key}' not found in manifest."), true);
                    return;
                };
                let ver = project
                    .latest
                    .as_ref()
                    .map(|r| r.version.clone())
                    .unwrap_or_default();
                let gen = g.enqueue_entry(key.clone(), project.name, ver, "update", String::new(), None);
                (gen, g.ui_queue())
            };
            if let Some(gen) = gen_opt {
                push_queue(&proxy, ui_snap);
                let _ = queue_tx.send(QueueJob::Update { gen, key });
            }
        }
        IpcCommand::EnqueueUpdateAll => {
            let cfg = load_config_current();
            let installed = registry::scan_all_uninstall(Some("Kerkenez"));
            let cli_dir = default_cli_bin_dir();
            let (jobs, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let Some(m) = g.manifest.clone() else {
                    push_toast(&proxy, "Manifest not loaded.", true);
                    return;
                };
                let src = g.manifest_source.clone();
                let report = checker::evaluate_updates(&src, &m, &installed, &cfg, Some(&cli_dir));
                let mut out_jobs = Vec::new();
                for app in report.outdated_apps() {
                    let ver = app.remote_version.clone().unwrap_or_default();
                    let dir = app.install_location.clone().unwrap_or_default();
                    if let Some(gen) = g.enqueue_entry(
                        app.key.clone(),
                        app.name.clone(),
                        ver,
                        "update",
                        dir,
                        None,
                    ) {
                        out_jobs.push(QueueJob::Update {
                            gen,
                            key: app.key.clone(),
                        });
                    }
                }
                (out_jobs, g.ui_queue())
            };
            push_queue(&proxy, ui_snap);
            if jobs.is_empty() {
                push_toast(&proxy, "All outdated apps are already queued or up to date.", false);
            } else {
                for job in jobs {
                    let _ = queue_tx.send(job);
                }
            }
        }
        IpcCommand::RemoveQueueItem { key } => {
            let (removed_op, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let op = g.remove_entry(&key);
                (op, g.ui_queue())
            };
            if let Some(op) = removed_op {
                cleanup_staged_op(op);
            }
            push_queue(&proxy, ui_snap);
        }
        IpcCommand::ClearQueue => {
            let (removed_ops, ui_snap) = {
                let mut g = shared.lock().unwrap();
                let ops = g.clear_non_downloading();
                (ops, g.ui_queue())
            };
            for op in removed_ops {
                cleanup_staged_op(op);
            }
            push_queue(&proxy, ui_snap);
        }
        IpcCommand::RequestApplyQueue => {
            let ops: Vec<StagedAppOp> = shared
                .lock()
                .unwrap()
                .queue
                .iter()
                .filter(|e| e.status == QueueStatus::Staged)
                .filter_map(|e| e.op.clone())
                .collect();
            if ops.is_empty() {
                push_toast(&proxy, "No staged apps ready to apply yet.", false);
                return;
            }
            let plan = StagedPlan { ops };
            let uac = swapper::check_uac_requirement(&plan);
            let ops_json: Vec<_> = plan
                .ops
                .iter()
                .map(|op| {
                    serde_json::json!({
                        "key": op.key,
                        "display_name": op.display_name,
                        "version": op.version,
                        "install_dir": op.install_dir.to_string_lossy().to_string(),
                        "cli": op.cli.as_ref().map(|c| c.executable.clone()),
                    })
                })
                .collect();
            let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
                "type": "plan_ready",
                "payload": {
                    "ops": ops_json,
                    "uac": uac,
                }
            })));
        }
        IpcCommand::ApplyQueue => {
            std::thread::spawn(move || {
                let ops: Vec<StagedAppOp> = {
                    let mut g = shared.lock().unwrap();
                    let mut taken = Vec::new();
                    let mut remaining = Vec::new();
                    for entry in g.queue.drain(..) {
                        if entry.status == QueueStatus::Staged {
                            if let Some(op) = entry.op {
                                taken.push(op);
                            }
                        } else {
                            remaining.push(entry);
                        }
                    }
                    g.queue = remaining;
                    taken
                };

                if ops.is_empty() {
                    push_toast(&proxy, "No staged apps ready to apply.", false);
                    return;
                }

                // Always apply KerkenezInstaller self-update LAST, after all other apps complete.
                let mut self_op: Option<StagedAppOp> = None;
                let mut other_ops: Vec<StagedAppOp> = Vec::with_capacity(ops.len());
                for op in ops {
                    if op.key.eq_ignore_ascii_case(self_update::SELF_UNINSTALL_KEY) {
                        self_op = Some(op);
                    } else {
                        other_ops.push(op);
                    }
                }

                let mut applied_count = 0usize;
                let mut err_msg: Option<String> = None;
                let mut all_ok = true;

                if !other_ops.is_empty() {
                    let plan = StagedPlan { ops: other_ops };
                    let uac = swapper::check_uac_requirement(&plan);
                    let report: ApplyReport = if uac.needs_elevation && !process::is_current_process_elevated() {
                        let stamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0);
                        let pf = std::env::temp_dir().join(format!("ki_plan_{stamp}.json"));
                        let rf = std::env::temp_dir().join(format!("ki_result_{stamp}.json"));
                        let _ = fs::write(&pf, serde_json::to_string_pretty(&plan).unwrap_or_default());
                        let args = format!("--apply-staged \"{}\" --result \"{}\"", pf.display(), rf.display());
                        let res = process::run_self_elevated(&args);
                        let _ = fs::remove_file(&pf);
                        let out = match res {
                            Ok(_) => {
                                let raw = fs::read_to_string(&rf).unwrap_or_default();
                                serde_json::from_str(&raw).unwrap_or(ApplyReport {
                                    ok: false,
                                    results: Vec::new(),
                                })
                            }
                            Err(e) => ApplyReport {
                                ok: false,
                                results: vec![swapper::ApplyOpResult {
                                    key: "UAC".into(),
                                    ok: false,
                                    install_dir: String::new(),
                                    installed_exe: None,
                                    cli_installed: false,
                                    relaunched: false,
                                    error: Some(e),
                                }],
                            },
                        };
                        let _ = fs::remove_file(&rf);
                        out
                    } else {
                        swapper::apply_staged_plan(&plan)
                    };

                    err_msg = report
                        .results
                        .iter()
                        .find(|r| !r.ok)
                        .and_then(|r| r.error.clone());
                    applied_count = report.results.iter().filter(|r| r.ok).count();
                    all_ok = report.ok;
                }

                if let Some(sop) = self_op {
                    match self_update::spawn_finish_self_update(&sop.staged_path) {
                        Ok(()) => {
                            let _ = proxy.send_event(UserEvent::ExitApp);
                            return;
                        }
                        Err(e) => {
                            all_ok = false;
                            err_msg = Some(e);
                        }
                    }
                }

                let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
                    "type": "apply_done",
                    "payload": {
                        "ok": all_ok,
                        "applied_count": applied_count,
                        "message": err_msg,
                    }
                })));

                let payload = fetch_and_build_state(&shared, false);
                push_state(&proxy, payload);
            });
        }
        IpcCommand::ToggleIgnore { key, ignored } => {
            if let Some(path) = config::config_path() {
                let mut cfg = config::load_config(&path);
                cfg.ignored_repos.retain(|r| !r.eq_ignore_ascii_case(&key));
                if ignored {
                    cfg.ignored_repos.push(key);
                }
                let _ = config::save_config(&path, &cfg);
            }
            let payload = fetch_and_build_state(&shared, false);
            push_state(&proxy, payload);
        }
        IpcCommand::ToggleCli { key, install } => {
            std::thread::spawn(move || {
                let proj = shared
                    .lock()
                    .unwrap()
                    .manifest
                    .as_ref()
                    .and_then(|m| m.projects.get(&key).cloned());
                let Some(project) = proj else {
                    return;
                };
                let Some(cli_meta) = project.install.as_ref().and_then(|i| i.cli.as_ref()) else {
                    return;
                };
                let bin_dir = default_cli_bin_dir();
                if install {
                    let Some(asset) = manifest::find_asset(&project, &cli_meta.asset) else {
                        push_toast(&proxy, &format!("CLI asset '{}' not found.", cli_meta.asset), true);
                        return;
                    };
                    let staged = bin_dir.join(downloader::staged_filename(&asset.name));
                    match downloader::download_verified_asset(&project.repo, asset, &staged, 60_000) {
                        Ok(_) => match swapper::swap_single_exe(&bin_dir, &cli_meta.executable, &staged) {
                            Ok(_) => {
                                let _ = shortcuts::ensure_dir_in_user_path(&bin_dir);
                                push_toast(&proxy, &format!("Installed {} to PATH.", cli_meta.executable), false);
                            }
                            Err(e) => push_toast(&proxy, &e, true),
                        },
                        Err(e) => push_toast(&proxy, &e.to_string(), true),
                    }
                } else {
                    let target = bin_dir.join(&cli_meta.executable);
                    let _ = fs::remove_file(&target);
                    push_toast(&proxy, &format!("Removed {}.", cli_meta.executable), false);
                }
                let payload = fetch_and_build_state(&shared, false);
                push_state(&proxy, payload);
            });
        }
        IpcCommand::LaunchApp { key } => {
            let proj = shared
                .lock()
                .unwrap()
                .manifest
                .as_ref()
                .and_then(|m| m.projects.get(&key).cloned());
            if let Some(p) = proj {
                if let Some(inst) = p.install.as_ref() {
                    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
                    if let Some(app) = installed
                        .iter()
                        .find(|a| a.key_name.eq_ignore_ascii_case(&inst.uninstall_key))
                    {
                        if let Some(loc) = app.install_location.as_deref() {
                            let exe = PathBuf::from(loc).join(&inst.executable);
                            if let Err(e) = process::launch_process(&exe, false) {
                                push_toast(&proxy, &e, true);
                            }
                        }
                    }
                }
            }
        }
        IpcCommand::OpenFolder { key } => {
            let proj = shared
                .lock()
                .unwrap()
                .manifest
                .as_ref()
                .and_then(|m| m.projects.get(&key).cloned());
            if let Some(p) = proj {
                if let Some(inst) = p.install.as_ref() {
                    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
                    if let Some(loc) = installed
                        .iter()
                        .find(|a| a.key_name.eq_ignore_ascii_case(&inst.uninstall_key))
                        .and_then(|a| a.install_location.as_deref())
                    {
                        shell_open(loc);
                    }
                }
            }
        }
        IpcCommand::OpenRepo { key } => {
            let url = shared
                .lock()
                .unwrap()
                .manifest
                .as_ref()
                .and_then(|m| m.projects.get(&key))
                .map(|p| p.repo_url.clone())
                .unwrap_or_default();
            if is_allowed_github_url(&url) {
                shell_open(&url);
            } else {
                push_toast(&proxy, "Blocked or missing repository URL.", true);
            }
        }
        IpcCommand::OpenReleaseNotes { key } => {
            let url = shared
                .lock()
                .unwrap()
                .manifest
                .as_ref()
                .and_then(|m| m.projects.get(&key))
                .and_then(|p| {
                    p.latest
                        .as_ref()
                        .map(|r| r.url.clone())
                        .or_else(|| Some(p.repo_url.clone()))
                });
            if let Some(u) = url {
                if is_allowed_github_url(&u) {
                    shell_open(&u);
                } else {
                    push_toast(&proxy, "Blocked release notes URL.", true);
                }
            }
        }
        IpcCommand::UninstallApp { key } => {
            let proj = shared
                .lock()
                .unwrap()
                .manifest
                .as_ref()
                .and_then(|m| m.projects.get(&key).cloned());
            if let Some(p) = proj {
                if let Some(inst) = p.install.as_ref() {
                    let installed = registry::scan_all_uninstall(Some("Kerkenez"));
                    if let Some(app) = installed
                        .iter()
                        .find(|a| a.key_name.eq_ignore_ascii_case(&inst.uninstall_key))
                    {
                        if let Some(loc) = app.install_location.as_deref() {
                            let exe = PathBuf::from(loc).join(&inst.executable);
                            if exe.is_file() {
                                let _ = std::process::Command::new(&exe).arg("--uninstall").spawn();
                                push_toast(&proxy, &format!("Launched uninstaller for {}.", p.name), false);
                            }
                        }
                    }
                }
            }
        }
        IpcCommand::BrowseFolder { initial_dir } => {
            let mut dlg = rfd::FileDialog::new();
            if let Some(dir) = initial_dir.filter(|s| !s.is_empty()) {
                dlg = dlg.set_directory(dir);
            }
            let picked = dlg.pick_folder().map(|p| p.to_string_lossy().to_string());
            let _ = proxy.send_event(UserEvent::JsEvent(serde_json::json!({
                "type": "folder_picked",
                "path": picked,
            })));
        }
        IpcCommand::UpdateSettings {
            startup_check_enabled,
            show_balloon,
            default_install_root,
            create_start_menu,
            create_desktop,
            relocate_self,
        } => {
            if let Some(path) = config::config_path() {
                let mut cfg = config::load_config(&path);
                cfg.startup_check_enabled = startup_check_enabled;
                cfg.show_balloon = show_balloon;
                cfg.default_install_root = default_install_root;
                let _ = config::save_config(&path, &cfg);
            }
            if relocate_self && self_update::needs_relocation() {
                match self_update::relocate_to_default_dir(
                    startup_check_enabled,
                    create_start_menu,
                    create_desktop,
                ) {
                    Ok(_) => {
                        let _ = proxy.send_event(UserEvent::ExitApp);
                        return;
                    }
                    Err(e) => {
                        push_toast(&proxy, &format!("Relocation failed: {e}"), true);
                    }
                }
            }
            let _ = self_update::set_startup_enabled(startup_check_enabled);
            if create_start_menu || create_desktop {
                let _ = self_update::create_self_shortcuts(create_start_menu, create_desktop);
            }
            let payload = fetch_and_build_state(&shared, false);
            push_state(&proxy, payload);
            push_toast(&proxy, "Settings saved.", false);
        }
        IpcCommand::DismissFirstRun => {
            if let Some(path) = config::config_path() {
                if !path.is_file() {
                    let cfg = InstallerConfig::default();
                    let _ = config::save_config(&path, &cfg);
                }
            }
            let payload = fetch_and_build_state(&shared, false);
            push_state(&proxy, payload);
        }
        IpcCommand::CreateSelfShortcuts {
            start_menu,
            desktop,
        } => match self_update::create_self_shortcuts(start_menu, desktop) {
            Ok(()) => push_toast(&proxy, "Shortcut created.", false),
            Err(e) => push_toast(&proxy, &e, true),
        },
        IpcCommand::OpenExternal { target } => {
            if let Some(url) = resolve_external_target(&target) {
                shell_open(url);
            } else {
                push_toast(&proxy, "Blocked external target.", true);
            }
        }
        IpcCommand::SelfUpdate => {
            std::thread::spawn(move || {
                let proj = shared
                    .lock()
                    .unwrap()
                    .manifest
                    .as_ref()
                    .and_then(|m| m.projects.get(self_update::SELF_UNINSTALL_KEY).cloned());
                let Some(project) = proj else {
                    push_toast(&proxy, "KerkenezInstaller release entry not found.", true);
                    return;
                };
                match self_update::start_self_update(&project) {
                    Ok(()) => {
                        let _ = proxy.send_event(UserEvent::ExitApp);
                    }
                    Err(e) => push_toast(&proxy, &e, true),
                }
            });
        }
    }
}

fn apply_window_icon(window: &Window) {
    unsafe {
        let hwnd = HWND(window.hwnd() as *mut std::ffi::c_void);
        let Ok(hinstance) = GetModuleHandleW(None) else {
            return;
        };
        let load_sized = |cx_metric, cy_metric| -> Option<HICON> {
            let cx = GetSystemMetrics(cx_metric);
            let cy = GetSystemMetrics(cy_metric);
            LoadImageW(
                Some(hinstance.into()),
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                cx,
                cy,
                LR_SHARED,
            )
            .ok()
            .map(|h| HICON(h.0))
            .or_else(|| LoadIconW(Some(hinstance.into()), PCWSTR(1 as *const u16)).ok())
        };

        if let Some(big) = load_sized(SM_CXICON, SM_CYICON) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big.0 as isize)),
            );
        }
        if let Some(small) = load_sized(SM_CXSMICON, SM_CYSMICON) {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
        }
    }
}

/// Launches the local Edge WebView2 Hub UI window.
pub fn run_hub_window(manifest_override: Option<String>) {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let window = match WindowBuilder::new()
        .with_title("Kerkenez Installer")
        .with_inner_size(LogicalSize::new(1120.0, 780.0))
        .with_min_inner_size(LogicalSize::new(860.0, 580.0))
        .build(&event_loop)
    {
        Ok(w) => w,
        Err(e) => {
            eprintln!("error: failed creating window: {e}");
            return;
        }
    };
    apply_window_icon(&window);

    let wv2_data_dir = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Kerkenez")
        .join("installer")
        .join("webview2");
    let _ = fs::create_dir_all(&wv2_data_dir);
    let mut web_context = WebContext::new(Some(wv2_data_dir));

    let shared = Arc::new(Mutex::new(SharedState::new(manifest_override)));
    let (queue_tx, queue_rx) = mpsc::channel::<QueueJob>();
    spawn_queue_worker(queue_rx, Arc::clone(&shared), proxy.clone());

    let ipc_shared = Arc::clone(&shared);
    let ipc_tx = queue_tx.clone();
    let ipc_proxy = proxy.clone();

    let webview = match WebViewBuilder::with_web_context(&mut web_context)
        .with_custom_protocol("kerkenez".into(), |_id, req| {
            if req.uri().path() == "/app-icon.ico" {
                return Response::builder()
                    .header(CONTENT_TYPE, "image/x-icon")
                    .body(APP_ICON_ICO.to_vec().into())
                    .unwrap();
            }
            Response::builder()
                .header(CONTENT_TYPE, "text/html; charset=utf-8")
                .header(
                    "Content-Security-Policy",
                    "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; img-src 'self' data:; connect-src 'none';",
                )
                .body(INDEX_HTML.as_bytes().to_vec().into())
                .unwrap()
        })
        .with_ipc_handler(move |req| {
            handle_ipc(req.body(), Arc::clone(&ipc_shared), ipc_tx.clone(), ipc_proxy.clone());
        })
        .with_url("kerkenez://localhost/index.html")
        .build(&window)
    {
        Ok(wv) => wv,
        Err(e) => {
            eprintln!("error: failed initializing WebView2: {e}");
            return;
        }
    };

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::JsEvent(val)) => {
                if let Ok(json) = serde_json::to_string(&val) {
                    let script = format!("window.__onBackendEvent && window.__onBackendEvent({json});");
                    let _ = webview.evaluate_script(&script);
                }
            }
            Event::UserEvent(UserEvent::ExitApp) => {
                *control_flow = ControlFlow::Exit;
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_targets_are_strictly_allowlisted() {
        assert_eq!(resolve_external_target("website"), Some("https://kerkenez.dev/"));
        assert_eq!(resolve_external_target("github"), Some("https://github.com/KerkenezDev"));
        assert!(resolve_external_target("dotnet10").is_some());
        assert!(resolve_external_target("https://evil.example").is_none());
        assert!(resolve_external_target("cmd.exe").is_none());
    }

    #[test]
    fn github_urls_are_strictly_allowlisted() {
        assert!(is_allowed_github_url("https://github.com/KerkenezDev/KerkenezMail"));
        assert!(is_allowed_github_url(
            "https://github.com/KerkenezDev/KerkenezMail/releases/tag/v1.3.0"
        ));
        assert!(!is_allowed_github_url("http://github.com/KerkenezDev/KerkenezMail"));
        assert!(!is_allowed_github_url("https://github.com/EvilOrg/KerkenezMail"));
        assert!(!is_allowed_github_url("https://github.com/KerkenezDev/KerkenezMail@evil.com"));
        assert!(!is_allowed_github_url("https://github.com/KerkenezDev/Kerkenez Mail"));
        assert!(!is_allowed_github_url("https://github.com/KerkenezDev/..\\foo"));
        assert!(!is_allowed_github_url("file:///C:/Windows/System32/cmd.exe"));
    }

    #[test]
    fn deserializes_all_ipc_command_variants() {
        let samples = [
            r#"{"cmd":"get_state"}"#,
            r#"{"cmd":"refresh"}"#,
            r#"{"cmd":"enqueue_install","key":"KerkenezMail","custom_dir":"D:\\Apps\\Mail","install_cli":true,"create_start_menu":true,"create_desktop":false}"#,
            r#"{"cmd":"enqueue_install_batch","keys":["KerkenezMail","KerkenezDesk"],"install_cli":true,"create_start_menu":true,"create_desktop":false}"#,
            r#"{"cmd":"enqueue_update","key":"KerkenezNews"}"#,
            r#"{"cmd":"enqueue_update_all"}"#,
            r#"{"cmd":"remove_queue_item","key":"KerkenezNews"}"#,
            r#"{"cmd":"clear_queue"}"#,
            r#"{"cmd":"request_apply_queue"}"#,
            r#"{"cmd":"apply_queue"}"#,
            r#"{"cmd":"toggle_ignore","key":"KerkenezMail","ignored":true}"#,
            r#"{"cmd":"toggle_cli","key":"KerkenezMail","install":false}"#,
            r#"{"cmd":"launch_app","key":"KerkenezMail"}"#,
            r#"{"cmd":"open_folder","key":"KerkenezMail"}"#,
            r#"{"cmd":"open_repo","key":"KerkenezMail"}"#,
            r#"{"cmd":"open_release_notes","key":"KerkenezMail"}"#,
            r#"{"cmd":"uninstall_app","key":"KerkenezMail"}"#,
            r#"{"cmd":"browse_folder","initial_dir":null}"#,
            r#"{"cmd":"update_settings","startup_check_enabled":true,"show_balloon":false,"default_install_root":null,"create_start_menu":true,"create_desktop":false}"#,
            r#"{"cmd":"dismiss_first_run"}"#,
            r#"{"cmd":"create_self_shortcuts","start_menu":true,"desktop":true}"#,
            r#"{"cmd":"open_external","target":"website"}"#,
            r#"{"cmd":"self_update"}"#,
        ];
        for s in samples {
            assert!(
                serde_json::from_str::<IpcCommand>(s).is_ok(),
                "failed to parse IPC command: {s}"
            );
        }
    }

    #[test]
    fn queue_deduplicates_retries_failed_and_preserves_downloading_on_clear() {
        let mut s = SharedState::new(None);
        let g1 = s.enqueue_entry("KerkenezMail".into(), "Mail".into(), "1.3.0".into(), "update", "".into(), None);
        assert!(g1.is_some());
        // Duplicate ignored while queued.
        assert!(s.enqueue_entry("kerkenezmail".into(), "Mail".into(), "1.3.0".into(), "update", "".into(), None).is_none());

        // Mark downloading and enqueue another; clear_non_downloading keeps Downloading.
        s.queue[0].status = QueueStatus::Downloading;
        let g2 = s.enqueue_entry("KerkenezNews".into(), "News".into(), "1.2.2".into(), "update", "".into(), None);
        assert!(g2.is_some());
        let _ = s.clear_non_downloading();
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.queue[0].key, "KerkenezMail");

        // Mark failed -> retry creates a new generation.
        s.queue[0].status = QueueStatus::Failed;
        let g3 = s.enqueue_entry("KerkenezMail".into(), "Mail".into(), "1.3.0".into(), "update", "".into(), None);
        assert!(g3.is_some());
        assert_ne!(g3, g1);
        assert_eq!(s.queue.len(), 1);
        assert_eq!(s.queue[0].status, QueueStatus::Queued);
    }
}
