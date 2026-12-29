use crate::manifest::{stream_https_get, ReleaseAsset};
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::Path;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
    BCryptHashData, BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE,
    BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
};

pub const MAX_ASSET_BYTES: usize = 512 * 1024 * 1024; // 512 MiB safety cap

#[derive(Debug, Clone)]
pub struct DownloadResult {
    pub bytes_written: u64,
    pub sha256: String,
}

#[derive(Debug)]
pub enum DownloadError {
    InvalidUrl(String),
    MissingOrInvalidSha256(String),
    HashMismatch { expected: String, actual: String },
    EmptyDownload,
    Crypto(String),
    Http(String),
    Io(String),
}

impl fmt::Display for DownloadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DownloadError::InvalidUrl(e) => write!(f, "rejected download URL: {e}"),
            DownloadError::MissingOrInvalidSha256(e) => {
                write!(f, "missing or invalid SHA-256 digest: {e}")
            }
            DownloadError::HashMismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch (expected {expected}, got {actual})")
            }
            DownloadError::EmptyDownload => write!(f, "downloaded file was empty"),
            DownloadError::Crypto(e) => write!(f, "Windows CNG crypto error: {e}"),
            DownloadError::Http(e) => write!(f, "download HTTP error: {e}"),
            DownloadError::Io(e) => write!(f, "download I/O error: {e}"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Strictly allowlists `https://github.com/KerkenezDev/<repo>/releases/download/<tag>/<file>`.
pub fn validate_download_url(repo: &str, url: &str) -> Result<(), DownloadError> {
    if repo.is_empty()
        || repo.contains('/')
        || repo.contains('\\')
        || repo.contains("..")
        || repo.bytes().any(|b| b.is_ascii_whitespace())
    {
        return Err(DownloadError::InvalidUrl(format!("invalid repo name {repo:?}")));
    }
    if url.bytes().any(|b| b.is_ascii_whitespace() || b == b'\\' || b == b'#') {
        return Err(DownloadError::InvalidUrl("URL contains disallowed characters".into()));
    }
    if url.contains('@') {
        return Err(DownloadError::InvalidUrl("URL must not contain userinfo".into()));
    }

    let expected_prefix = format!("https://github.com/KerkenezDev/{repo}/releases/download/");
    if !url.starts_with(&expected_prefix) {
        return Err(DownloadError::InvalidUrl(format!(
            "URL must start with {expected_prefix}"
        )));
    }

    let tail = &url[expected_prefix.len()..];
    let path_only = tail.split('?').next().unwrap_or(tail);
    let segments: Vec<&str> = path_only.split('/').collect();
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty() || *s == "." || *s == "..") {
        return Err(DownloadError::InvalidUrl(
            "URL must include valid <tag>/<asset> path segments".into(),
        ));
    }

    Ok(())
}

/// Validates and lowercases a 64-character hex SHA-256 digest.
pub fn normalize_sha256(expected: Option<&str>) -> Result<String, DownloadError> {
    let raw = expected
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| DownloadError::MissingOrInvalidSha256("digest is null or empty".into()))?;
    if raw.len() != 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DownloadError::MissingOrInvalidSha256(format!(
            "expected 64 hex chars, got {}",
            raw.len()
        )));
    }
    Ok(raw.to_ascii_lowercase())
}

struct AlgGuard(BCRYPT_ALG_HANDLE);
impl Drop for AlgGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
}

struct HashGuard(BCRYPT_HASH_HANDLE);
impl Drop for HashGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = BCryptDestroyHash(self.0);
            }
        }
    }
}

pub struct Sha256Hasher {
    _alg: AlgGuard,
    hash: HashGuard,
}

impl Sha256Hasher {
    pub fn new() -> Result<Self, DownloadError> {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        unsafe {
            BCryptOpenAlgorithmProvider(
                &mut alg,
                BCRYPT_SHA256_ALGORITHM,
                None,
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            )
            .ok()
            .map_err(|e| DownloadError::Crypto(format!("BCryptOpenAlgorithmProvider: {e}")))?;
        }
        let alg_guard = AlgGuard(alg);

        let mut hash = BCRYPT_HASH_HANDLE::default();
        unsafe {
            BCryptCreateHash(alg_guard.0, &mut hash, None, None, 0)
                .ok()
                .map_err(|e| DownloadError::Crypto(format!("BCryptCreateHash: {e}")))?;
        }
        Ok(Self {
            _alg: alg_guard,
            hash: HashGuard(hash),
        })
    }

    pub fn update(&mut self, data: &[u8]) -> Result<(), DownloadError> {
        if data.is_empty() {
            return Ok(());
        }
        unsafe {
            BCryptHashData(self.hash.0, data, 0)
                .ok()
                .map_err(|e| DownloadError::Crypto(format!("BCryptHashData: {e}")))
        }
    }

    pub fn finish(self) -> Result<String, DownloadError> {
        let mut digest = [0u8; 32];
        unsafe {
            BCryptFinishHash(self.hash.0, &mut digest, 0)
                .ok()
                .map_err(|e| DownloadError::Crypto(format!("BCryptFinishHash: {e}")))?;
        }
        Ok(to_hex(&digest))
    }
}

fn to_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_bytes(data: &[u8]) -> Result<String, DownloadError> {
    let mut h = Sha256Hasher::new()?;
    h.update(data)?;
    h.finish()
}

pub fn sha256_file(path: &Path) -> Result<String, DownloadError> {
    let mut file = File::open(path).map_err(|e| DownloadError::Io(e.to_string()))?;
    let mut hasher = Sha256Hasher::new()?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n])?;
    }
    hasher.finish()
}

fn verify_and_commit_part(
    part_path: &Path,
    dest_path: &Path,
    expected_sha256: &str,
    actual_sha256: &str,
) -> Result<(), DownloadError> {
    if actual_sha256 != expected_sha256 {
        let _ = fs::remove_file(part_path);
        return Err(DownloadError::HashMismatch {
            expected: expected_sha256.to_string(),
            actual: actual_sha256.to_string(),
        });
    }
    if dest_path.exists() {
        fs::remove_file(dest_path).map_err(|e| DownloadError::Io(e.to_string()))?;
    }
    fs::rename(part_path, dest_path).map_err(|e| {
        let _ = fs::remove_file(part_path);
        DownloadError::Io(e.to_string())
    })
}

/// Computes the staged `_new` filename for an asset (e.g. `KerkenezMail.exe` -> `KerkenezMail_new.exe`).
pub fn staged_filename(asset_name: &str) -> String {
    let p = Path::new(asset_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(asset_name);
    match p.extension().and_then(|s| s.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}_new.{ext}"),
        _ => format!("{stem}_new"),
    }
}

/// Downloads an asset from GitHub Releases over HTTPS, streams it into `<dest_path>.part`,
/// verifies its BCrypt SHA-256 digest against `asset.sha256`, and fails closed (deleting the
/// `.part` file) on any error or mismatch.
pub fn download_verified_asset(
    repo: &str,
    asset: &ReleaseAsset,
    dest_path: &Path,
    timeout_ms: u32,
) -> Result<DownloadResult, DownloadError> {
    validate_download_url(repo, &asset.download_url)?;
    let expected = normalize_sha256(asset.sha256.as_deref())?;

    if let Some(parent) = dest_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| DownloadError::Io(e.to_string()))?;
        }
    }

    let part_path = dest_path.with_extension(format!(
        "{}.part",
        dest_path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("bin")
    ));
    let _ = fs::remove_file(&part_path);

    let mut file = File::create(&part_path).map_err(|e| DownloadError::Io(e.to_string()))?;
    let mut hasher = Sha256Hasher::new()?;
    let mut hash_err: Option<DownloadError> = None;

    let stream_res = stream_https_get(&asset.download_url, timeout_ms, MAX_ASSET_BYTES, |chunk| {
        if let Err(e) = hasher.update(chunk) {
            let msg = e.to_string();
            hash_err = Some(e);
            return Err(msg);
        }
        file.write_all(chunk).map_err(|e| e.to_string())
    });

    let bytes_written = match stream_res {
        Ok(n) => n,
        Err(e) => {
            drop(file);
            let _ = fs::remove_file(&part_path);
            if let Some(he) = hash_err {
                return Err(he);
            }
            return Err(DownloadError::Http(e.to_string()));
        }
    };

    if let Err(e) = file.flush() {
        drop(file);
        let _ = fs::remove_file(&part_path);
        return Err(DownloadError::Io(e.to_string()));
    }
    drop(file);

    if bytes_written == 0 {
        let _ = fs::remove_file(&part_path);
        return Err(DownloadError::EmptyDownload);
    }

    let actual = match hasher.finish() {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            return Err(e);
        }
    };

    verify_and_commit_part(&part_path, dest_path, &expected, &actual)?;
    Ok(DownloadResult {
        bytes_written,
        sha256: actual,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlists_exact_kerkenez_github_release_urls() {
        assert!(validate_download_url(
            "KerkenezMail",
            "https://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/KerkenezMail.exe"
        )
        .is_ok());

        // Reject http, wrong org, wrong repo, traversal, backslash, userinfo, fragment.
        for bad in [
            "http://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/KerkenezMail.exe",
            "https://github.com/OtherOrg/KerkenezMail/releases/download/v1.3.0/KerkenezMail.exe",
            "https://github.com/KerkenezDev/KerkenezNews/releases/download/v1.3.0/KerkenezNews.exe",
            "https://github.com/KerkenezDev/KerkenezMail/releases/download/../evil.exe",
            "https://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/..\\evil.exe",
            "https://evil@github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/a.exe",
            "https://github.com/KerkenezDev/KerkenezMail/releases/download/v1.3.0/a.exe#frag",
            "https://github.com/KerkenezDev/KerkenezMail/releases/download/onlyone",
        ] {
            assert!(
                validate_download_url("KerkenezMail", bad).is_err(),
                "expected rejection for {bad}"
            );
        }
    }

    #[test]
    fn sha256_known_vectors_and_file() {
        assert_eq!(
            sha256_bytes(b"").unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_bytes(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let dir = std::env::temp_dir().join(format!("ki_sha_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.bin");
        let payload = vec![b'x'; 200_000];
        fs::write(&file, &payload).unwrap();
        assert_eq!(sha256_file(&file).unwrap(), sha256_bytes(&payload).unwrap());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalize_sha256_requires_64_hex() {
        assert!(normalize_sha256(None).is_err());
        assert!(normalize_sha256(Some("")).is_err());
        assert!(normalize_sha256(Some("abcd")).is_err());
        let upper = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        assert_eq!(
            normalize_sha256(Some(upper)).unwrap(),
            upper.to_ascii_lowercase()
        );
    }

    #[test]
    fn hash_mismatch_deletes_part_and_fails_closed() {
        let dir = std::env::temp_dir().join(format!("ki_mismatch_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let part = dir.join("app_new.exe.part");
        let dest = dir.join("app_new.exe");
        fs::write(&part, b"tampered").unwrap();

        let err = verify_and_commit_part(
            &part,
            &dest,
            "0000000000000000000000000000000000000000000000000000000000000000",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        )
        .unwrap_err();
        assert!(matches!(err, DownloadError::HashMismatch { .. }));
        assert!(!part.exists());
        assert!(!dest.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_filename_appends_new_before_extension() {
        assert_eq!(staged_filename("KerkenezMail.exe"), "KerkenezMail_new.exe");
        assert_eq!(
            staged_filename("KerkenezMental-win-x64.zip"),
            "KerkenezMental-win-x64_new.zip"
        );
    }
}
