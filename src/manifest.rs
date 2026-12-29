use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpCrackUrl, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, URL_COMPONENTS,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_INTERNET_SCHEME_HTTPS,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

pub const DEFAULT_MANIFEST_URL: &str = "https://kerkenez.dev/releases.json";
pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;
pub const DEFAULT_TIMEOUT_MS: u32 = 8_000;
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
pub const USER_AGENT: &str = "KerkenezInstaller/0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleasesManifest {
    pub schema_version: u32,
    #[serde(default)]
    pub org: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub catalog_url: Option<String>,
    #[serde(default)]
    pub latest_published_at: Option<String>,
    #[serde(default)]
    pub projects: BTreeMap<String, ProjectEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectEntry {
    pub repo: String,
    #[serde(default)]
    pub subproject: Option<String>,
    pub name: String,
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub stack: String,
    #[serde(default)]
    pub operating_system: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub repo_url: String,
    #[serde(default)]
    pub install: Option<InstallMetadata>,
    #[serde(default)]
    pub latest: Option<ReleaseInfo>,
}

impl ProjectEntry {
    /// Returns the catalog key (`"<repo>/<subproject>"` for monorepo entries, else `"<repo>"`).
    pub fn catalog_key(&self) -> String {
        match self.subproject.as_deref() {
            Some(sub) if !sub.is_empty() => format!("{}/{sub}", self.repo),
            _ => self.repo.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallMetadata {
    pub supported: bool,
    #[serde(default)]
    pub package_type: Option<String>,
    #[serde(default)]
    pub asset: Option<String>,
    pub executable: String,
    pub shortcut_name: String,
    pub default_dir_name: String,
    pub uninstall_key: String,
    #[serde(default)]
    pub process_names: Vec<String>,
    #[serde(default)]
    pub requires_dot_net: Option<String>,
    #[serde(default)]
    pub requires_elevation: bool,
    #[serde(default)]
    pub min_windows_build: Option<u32>,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub cli: Option<CliMetadata>,
    #[serde(default)]
    pub recommendations: Vec<RecommendationSpec>,
}

impl InstallMetadata {
    /// Returns `true` when this app declares machine-wide (`HKLM` / `Program Files`) installation.
    pub fn is_machine_scope(&self) -> bool {
        self.scope
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("machine"))
            .unwrap_or(false)
    }

    pub fn scope_label(&self) -> &'static str {
        if self.is_machine_scope() {
            "machine"
        } else {
            "user"
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliMetadata {
    pub asset: String,
    pub executable: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RecommendationSpec {
    Id(String),
    Detailed {
        id: String,
        message: String,
        #[serde(rename = "appRepo", default)]
        app_repo: Option<String>,
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        severity: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseInfo {
    pub tag: String,
    pub version: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub published_at: Option<String>,
    pub url: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseAsset {
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub content_type: String,
    #[serde(default)]
    pub sha256: Option<String>,
    pub download_url: String,
}

#[derive(Debug)]
pub enum ManifestError {
    UnsupportedScheme(String),
    UnsupportedSchemaVersion(u32),
    Io(String),
    Http(String),
    Parse(String),
    TooLarge(usize),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ManifestError::UnsupportedScheme(s) => write!(f, "unsupported manifest source: {s}"),
            ManifestError::UnsupportedSchemaVersion(v) => {
                write!(f, "unsupported releases.json schemaVersion: {v}")
            }
            ManifestError::Io(e) => write!(f, "manifest I/O error: {e}"),
            ManifestError::Http(e) => write!(f, "manifest HTTP error: {e}"),
            ManifestError::Parse(e) => write!(f, "manifest JSON parse error: {e}"),
            ManifestError::TooLarge(max) => {
                write!(f, "manifest exceeds maximum allowed size ({max} bytes)")
            }
        }
    }
}

impl std::error::Error for ManifestError {}

pub fn parse_manifest(json: &str) -> Result<ReleasesManifest, ManifestError> {
    let manifest: ReleasesManifest =
        serde_json::from_str(json).map_err(|e| ManifestError::Parse(e.to_string()))?;
    if manifest.schema_version > SUPPORTED_SCHEMA_VERSION {
        return Err(ManifestError::UnsupportedSchemaVersion(
            manifest.schema_version,
        ));
    }
    Ok(manifest)
}

pub fn find_asset<'a>(project: &'a ProjectEntry, asset_name: &str) -> Option<&'a ReleaseAsset> {
    project
        .latest
        .as_ref()?
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(asset_name))
}

pub fn load_manifest(source: &str, timeout_ms: u32) -> Result<ReleasesManifest, ManifestError> {
    let trimmed = source.trim();
    if trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://") {
        let bytes = fetch_https_bytes(trimmed, timeout_ms, MAX_MANIFEST_BYTES)?;
        let text = String::from_utf8(bytes)
            .map_err(|e| ManifestError::Parse(format!("invalid UTF-8: {e}")))?;
        return parse_manifest(&text);
    }
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("http://") {
        return Err(ManifestError::UnsupportedScheme(
            "plain http:// is not allowed; use https:// or a local file path".into(),
        ));
    }
    let text = fs::read_to_string(trimmed).map_err(|e| ManifestError::Io(e.to_string()))?;
    if text.len() > MAX_MANIFEST_BYTES {
        return Err(ManifestError::TooLarge(MAX_MANIFEST_BYTES));
    }
    parse_manifest(&text)
}

struct WinHttpHandle(*mut std::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Fetches an HTTPS URL via WinHTTP with zero telemetry headers, strict timeout,
/// redirect downgrade protection, HTTP 200 enforcement, and a hard byte cap.
pub(crate) fn fetch_https_bytes(
    url: &str,
    timeout_ms: u32,
    max_bytes: usize,
) -> Result<Vec<u8>, ManifestError> {
    let mut out = Vec::new();
    stream_https_get(url, timeout_ms, max_bytes, |chunk| {
        out.extend_from_slice(chunk);
        Ok(())
    })?;
    Ok(out)
}

/// Streams an HTTPS GET response via WinHTTP into `on_chunk`, returning total bytes read.
pub(crate) fn stream_https_get<F>(
    url: &str,
    timeout_ms: u32,
    max_bytes: usize,
    mut on_chunk: F,
) -> Result<u64, ManifestError>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    let url_w = to_wide(url);
    let mut host_buf = vec![0u16; 256];
    let mut path_buf = vec![0u16; 2048];
    let mut extra_buf = vec![0u16; 2048];

    let mut comps = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host_buf.as_mut_ptr()),
        dwHostNameLength: host_buf.len() as u32,
        lpszUrlPath: PWSTR(path_buf.as_mut_ptr()),
        dwUrlPathLength: path_buf.len() as u32,
        lpszExtraInfo: PWSTR(extra_buf.as_mut_ptr()),
        dwExtraInfoLength: extra_buf.len() as u32,
        ..Default::default()
    };

    unsafe {
        WinHttpCrackUrl(&url_w[..url_w.len() - 1], 0, &mut comps)
            .map_err(|e| ManifestError::Http(format!("WinHttpCrackUrl failed: {e}")))?;
    }

    if comps.nScheme != WINHTTP_INTERNET_SCHEME_HTTPS {
        return Err(ManifestError::UnsupportedScheme(
            "only https:// URLs are permitted".into(),
        ));
    }

    let host = String::from_utf16_lossy(&host_buf[..comps.dwHostNameLength as usize]);
    let mut target_path = String::from_utf16_lossy(&path_buf[..comps.dwUrlPathLength as usize]);
    if target_path.is_empty() {
        target_path.push('/');
    }
    if comps.dwExtraInfoLength > 0 {
        target_path.push_str(&String::from_utf16_lossy(
            &extra_buf[..comps.dwExtraInfoLength as usize],
        ));
    }

    let ua_w = to_wide(USER_AGENT);
    let session = unsafe {
        WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    };
    if session.is_null() {
        return Err(ManifestError::Http("WinHttpOpen failed".into()));
    }
    let session_guard = WinHttpHandle(session);

    let t = timeout_ms.min(i32::MAX as u32) as i32;
    unsafe {
        WinHttpSetTimeouts(session_guard.0, t, t, t, t)
            .map_err(|e| ManifestError::Http(format!("WinHttpSetTimeouts failed: {e}")))?;
    }

    let host_w = to_wide(&host);
    let conn = unsafe { WinHttpConnect(session_guard.0, PCWSTR(host_w.as_ptr()), comps.nPort, 0) };
    if conn.is_null() {
        return Err(ManifestError::Http(format!(
            "WinHttpConnect failed for {host}"
        )));
    }
    let conn_guard = WinHttpHandle(conn);

    let method_w = to_wide("GET");
    let path_w = to_wide(&target_path);
    let req = unsafe {
        WinHttpOpenRequest(
            conn_guard.0,
            PCWSTR(method_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    };
    if req.is_null() {
        return Err(ManifestError::Http("WinHttpOpenRequest failed".into()));
    }
    let req_guard = WinHttpHandle(req);

    // Prevent silent HTTPS -> HTTP downgrade on redirects (GitHub redirects to objects.githubusercontent.com).
    let policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
    unsafe {
        WinHttpSetOption(
            Some(req_guard.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        )
        .map_err(|e| ManifestError::Http(format!("WinHttpSetOption(redirect policy) failed: {e}")))?;
    }

    unsafe {
        WinHttpSendRequest(req_guard.0, None, None, 0, 0, 0)
            .map_err(|e| ManifestError::Http(format!("WinHttpSendRequest failed: {e}")))?;

        WinHttpReceiveResponse(req_guard.0, std::ptr::null_mut())
            .map_err(|e| ManifestError::Http(format!("WinHttpReceiveResponse failed: {e}")))?;
    }

    let mut status_code: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req_guard.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut std::ffi::c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| ManifestError::Http(format!("WinHttpQueryHeaders failed: {e}")))?;
    }

    if status_code != 200 {
        return Err(ManifestError::Http(format!(
            "unexpected HTTP status {status_code} for {url}"
        )));
    }

    let mut total: u64 = 0;
    let mut buf = vec![0u8; 64 * 1024];

    loop {
        let mut available: u32 = 0;
        unsafe {
            WinHttpQueryDataAvailable(req_guard.0, &mut available)
                .map_err(|e| ManifestError::Http(format!("WinHttpQueryDataAvailable failed: {e}")))?;
        }
        if available == 0 {
            break;
        }

        let to_read = (available as usize).min(buf.len()) as u32;
        let mut read: u32 = 0;
        unsafe {
            WinHttpReadData(
                req_guard.0,
                buf.as_mut_ptr() as *mut std::ffi::c_void,
                to_read,
                &mut read,
            )
            .map_err(|e| ManifestError::Http(format!("WinHttpReadData failed: {e}")))?;
        }
        if read == 0 {
            break;
        }

        total = total.saturating_add(read as u64);
        if total as usize > max_bytes {
            return Err(ManifestError::TooLarge(max_bytes));
        }

        on_chunk(&buf[..read as usize]).map_err(ManifestError::Io)?;
    }

    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MANIFEST: &str = r#"{
      "schemaVersion": 1,
      "org": "KerkenezDev",
      "website": "https://kerkenez.dev",
      "latestPublishedAt": "2026-12-29T07:20:45Z",
      "projects": {
        "KerkenezMail": {
          "repo": "KerkenezMail",
          "name": "Kerkenez Mail",
          "slug": "mail",
          "section": "core",
          "status": "Active",
          "stack": "C#",
          "operatingSystem": "Windows 10, Windows 11",
          "description": "Email client",
          "repoUrl": "https://github.com/KerkenezDev/KerkenezMail",
          "install": {
            "supported": true,
            "packageType": "exe",
            "asset": "KerkenezMail.exe",
            "executable": "KerkenezMail.exe",
            "shortcutName": "Kerkenez Mail",
            "defaultDirName": "KerkenezMail",
            "uninstallKey": "KerkenezMail",
            "processNames": ["KerkenezMail.exe"],
            "requiresDotNet": "10.0-desktop",
            "requiresElevation": false,
            "minWindowsBuild": null,
            "cli": {
              "asset": "kmail.exe",
              "executable": "kmail.exe",
              "label": "kmail CLI"
            },
            "recommendations": []
          },
          "latest": {
            "tag": "v1.3.0",
            "version": "1.3.0",
            "name": "Release v1.3.0",
            "publishedAt": "2026-12-20T23:59:13Z",
            "url": "https://github.com/KerkenezDev/KerkenezMail/releases/tag/v1.3.0",
            "assets": [
              {
                "name": "KerkenezMail.exe",
                "size": 36366947,
                "contentType": "application/x-msdos-program",
                "sha256": "89557045fdc3dbb0600676720c1217b507c199d303a2d95e9fe41e305bd9be58",
                "downloadUrl": "https://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/KerkenezMail.exe"
              },
              {
                "name": "kmail.exe",
                "size": 10188649,
                "contentType": "application/x-msdos-program",
                "sha256": "3dd50806fbc3e5acf1543088f72d709a4ee5dbb12711c137fb99586a575ffba6",
                "downloadUrl": "https://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/kmail.exe"
              }
            ]
          }
        },
        "KerkenezWindow": {
          "repo": "KerkenezWindow",
          "name": "Kerkenez Window",
          "section": "specialized",
          "status": "Open Beta",
          "stack": "Rust",
          "operatingSystem": "Windows 11",
          "description": "Fused window groups",
          "repoUrl": "https://github.com/KerkenezDev/KerkenezWindow",
          "install": {
            "supported": true,
            "packageType": "exe",
            "asset": "KerkenezWindow.exe",
            "executable": "KerkenezWindow.exe",
            "shortcutName": "Kerkenez Window",
            "defaultDirName": "KerkenezWindow",
            "uninstallKey": "KerkenezWindow",
            "processNames": ["KerkenezWindow.exe"],
            "requiresDotNet": null,
            "requiresElevation": false,
            "minWindowsBuild": 22000,
            "cli": null,
            "recommendations": ["desk-profile"]
          },
          "latest": null
        }
      }
    }"#;

    #[test]
    fn parses_live_schema_with_install_and_recommendations() {
        let m = parse_manifest(SAMPLE_MANIFEST).unwrap();
        assert_eq!(m.schema_version, 1);
        assert_eq!(m.projects.len(), 2);

        let mail = &m.projects["KerkenezMail"];
        assert_eq!(mail.install.as_ref().unwrap().cli.as_ref().unwrap().asset, "kmail.exe");
        assert!(find_asset(mail, "kerkenezmail.exe").is_some());
        assert!(find_asset(mail, "missing.exe").is_none());

        let win = &m.projects["KerkenezWindow"];
        assert!(win.latest.is_none());
        match &win.install.as_ref().unwrap().recommendations[0] {
            RecommendationSpec::Id(id) => assert_eq!(id, "desk-profile"),
            _ => panic!("expected string recommendation id"),
        }
    }

    #[test]
    fn rejects_future_schema_version() {
        let json = r#"{"schemaVersion":99,"projects":{}}"#;
        let err = parse_manifest(json).unwrap_err();
        assert!(matches!(err, ManifestError::UnsupportedSchemaVersion(99)));
    }

    #[test]
    fn rejects_plain_http_source() {
        let err = load_manifest("http://kerkenez.dev/releases.json", 5_000).unwrap_err();
        assert!(matches!(err, ManifestError::UnsupportedScheme(_)));
    }

    #[test]
    fn parses_monorepo_subproject_and_machine_scope() {
        let json = r#"{
          "schemaVersion": 1,
          "org": "KerkenezDev",
          "website": "https://kerkenez.dev",
          "projects": {
            "KerkenezGaming/genshin-overlay": {
              "repo": "KerkenezGaming",
              "subproject": "genshin-overlay",
              "name": "Genshin Overlay & Launcher",
              "section": "gaming",
              "install": {
                "supported": true,
                "packageType": "exe",
                "asset": "GenshinOverlayLauncher.exe",
                "executable": "GenshinOverlayLauncher.exe",
                "shortcutName": "Genshin Overlay & Launcher",
                "defaultDirName": "KerkenezGaming-genshin-overlay",
                "uninstallKey": "KerkenezGaming-genshin-overlay",
                "scope": "user"
              }
            },
            "KerkenezWindow": {
              "repo": "KerkenezWindow",
              "name": "Kerkenez Window",
              "section": "specialized",
              "install": {
                "supported": true,
                "packageType": "exe",
                "asset": "KerkenezWindow.exe",
                "executable": "KerkenezWindow.exe",
                "shortcutName": "Kerkenez Window",
                "defaultDirName": "KerkenezWindow",
                "uninstallKey": "KerkenezWindow",
                "scope": "machine",
                "requiresElevation": true
              }
            }
          }
        }"#;
        let m = parse_manifest(json).unwrap();
        let g = &m.projects["KerkenezGaming/genshin-overlay"];
        assert_eq!(g.repo, "KerkenezGaming");
        assert_eq!(g.subproject.as_deref(), Some("genshin-overlay"));
        assert_eq!(g.catalog_key(), "KerkenezGaming/genshin-overlay");
        assert!(!g.install.as_ref().unwrap().is_machine_scope());

        let w = &m.projects["KerkenezWindow"];
        assert_eq!(w.catalog_key(), "KerkenezWindow");
        assert!(w.install.as_ref().unwrap().is_machine_scope());
    }
}
