use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use flate2::read::GzDecoder;
use reqwest::redirect::Policy;
use serde::Deserialize;
use sha2::{Digest, Sha256, Sha512};
use tar::{Archive, EntryType};
use tokio::io::AsyncWriteExt;

use crate::application::{ArtifactDownloader, BoxFuture, CancelSignal, DownloadOutcome, ManifestFetcher, ProgressSink};
use crate::domain::{
    ArtifactFormat, Checksum, CliError, CliKind, DownloadProgress, MAX_DOWNLOAD_BYTES, MAX_UNCOMPRESSED_BYTES,
    Platform, ReleaseManifest, VersionPolicy, is_valid_semver, validate_https_url,
};

const CLAUDE_BASE_URL: &str = "https://downloads.claude.ai/claude-code-releases";
const AGY_MANIFEST_BASE_URL: &str = "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
const MAX_REDIRECTS: usize = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const MANIFEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const DEFAULT_CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct VendorEndpoints {
    pub claude_base: String,
    pub agy_base: String,
}

impl Default for VendorEndpoints {
    fn default() -> Self {
        Self { claude_base: CLAUDE_BASE_URL.to_string(), agy_base: AGY_MANIFEST_BASE_URL.to_string() }
    }
}

pub struct VendorManifestClient {
    endpoints: VendorEndpoints,
    enforce_allowlist: bool,
    max_download_bytes: u64,
    max_uncompressed_bytes: u64,
    chunk_idle_timeout: Duration,
}

impl VendorManifestClient {
    pub fn production() -> Self {
        Self {
            endpoints: VendorEndpoints::default(),
            enforce_allowlist: true,
            max_download_bytes: MAX_DOWNLOAD_BYTES,
            max_uncompressed_bytes: MAX_UNCOMPRESSED_BYTES,
            chunk_idle_timeout: DEFAULT_CHUNK_IDLE_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub fn for_test(endpoints: VendorEndpoints) -> Self {
        Self {
            endpoints,
            enforce_allowlist: false,
            max_download_bytes: MAX_DOWNLOAD_BYTES,
            max_uncompressed_bytes: MAX_UNCOMPRESSED_BYTES,
            chunk_idle_timeout: DEFAULT_CHUNK_IDLE_TIMEOUT,
        }
    }

    #[cfg(test)]
    pub fn with_limits(mut self, max_download_bytes: u64, max_uncompressed_bytes: u64) -> Self {
        self.max_download_bytes = max_download_bytes;
        self.max_uncompressed_bytes = max_uncompressed_bytes;
        self
    }

    #[cfg(test)]
    pub fn with_idle_timeout(mut self, timeout: Duration) -> Self {
        self.chunk_idle_timeout = timeout;
        self
    }

    fn build_client(&self, cli: CliKind, timeout: Option<Duration>) -> Result<reqwest::Client, CliError> {
        let enforce = self.enforce_allowlist;
        let allowed = cli.allowed_hosts();
        let redirect = Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            if enforce && let Err(err) = validate_https_url(attempt.url().as_str(), allowed) {
                return attempt.error(err.to_string());
            }
            attempt.follow()
        });
        let mut builder = reqwest::Client::builder().connect_timeout(CONNECT_TIMEOUT).redirect(redirect);
        if let Some(t) = timeout {
            builder = builder.timeout(t);
        }
        builder.build().map_err(|e| CliError::DownloadFailed(e.to_string()))
    }

    fn check_url(&self, cli: CliKind, url: &str) -> Result<(), CliError> {
        if self.enforce_allowlist {
            validate_https_url(url, cli.allowed_hosts())?;
        }
        Ok(())
    }

    async fn fetch_claude(&self, platform: Platform, policy: &VersionPolicy) -> Result<ReleaseManifest, CliError> {
        let client = self.build_client(CliKind::Claude, Some(MANIFEST_TIMEOUT))?;
        let base = self.endpoints.claude_base.trim_end_matches('/');

        let version = match policy {
            VersionPolicy::Pinned(v) => v.clone(),
            VersionPolicy::Auto => {
                let stable_url = format!("{base}/stable");
                self.check_url(CliKind::Claude, &stable_url)?;
                let body = fetch_capped(&client, &stable_url).await?;
                let v = String::from_utf8_lossy(&body).trim().to_string();
                if !is_valid_semver(&v) {
                    return Err(CliError::InvalidManifest(format!("invalid claude version '{v}'")));
                }
                v
            }
            VersionPolicy::Frozen => {
                return Err(CliError::InvalidPolicy("frozen policy is only for antigravity".to_string()));
            }
        };

        let manifest_url = format!("{base}/{version}/manifest.json");
        self.check_url(CliKind::Claude, &manifest_url)?;
        let parsed: ClaudeManifestDoc = parse_manifest(&fetch_capped(&client, &manifest_url).await?)?;

        let key = platform.claude_platform_key();
        let entry = parsed
            .platforms
            .get(key)
            .ok_or_else(|| CliError::InvalidManifest(format!("claude manifest missing platform '{key}'")))?;
        let download_url = entry.url.clone().unwrap_or_else(|| format!("{base}/{version}/{key}/claude"));
        self.check_url(CliKind::Claude, &download_url)?;

        Ok(ReleaseManifest {
            cli: CliKind::Claude,
            version,
            download_url,
            checksum: Checksum::sha256(&entry.checksum)?,
            expected_size: entry.size,
            format: ArtifactFormat::RawBinary,
        })
    }

    async fn fetch_agy(&self, platform: Platform) -> Result<ReleaseManifest, CliError> {
        let client = self.build_client(CliKind::Agy, Some(MANIFEST_TIMEOUT))?;
        let base = self.endpoints.agy_base.trim_end_matches('/');
        let manifest_url = format!("{base}/{}", platform.agy_manifest_filename());
        self.check_url(CliKind::Agy, &manifest_url)?;

        let parsed: AgyManifestDoc = parse_manifest(&fetch_capped(&client, &manifest_url).await?)?;

        if parsed.version.trim().is_empty()
            || parsed.version.contains('/')
            || parsed.version.contains("..")
            || parsed.version.contains('\\')
        {
            return Err(CliError::InvalidManifest(format!("invalid agy version '{}'", parsed.version)));
        }
        self.check_url(CliKind::Agy, &parsed.url)?;
        let digest = parsed
            .sha512
            .or(parsed.checksum)
            .ok_or_else(|| CliError::InvalidManifest("agy manifest missing sha512 checksum".to_string()))?;

        Ok(ReleaseManifest {
            cli: CliKind::Agy,
            version: parsed.version.trim().to_string(),
            download_url: parsed.url,
            checksum: Checksum::sha512(digest)?,
            expected_size: parsed.size,
            format: ArtifactFormat::TarGzEntry { entry_name: "antigravity".to_string() },
        })
    }
}

async fn fetch_capped(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, CliError> {
    let failed = |e: reqwest::Error| CliError::DownloadFailed(e.to_string());
    let mut response = client.get(url).send().await.map_err(failed)?.error_for_status().map_err(failed)?;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        if body.len() + chunk.len() > MAX_MANIFEST_BYTES {
            return Err(CliError::InvalidManifest(format!("larger than {MAX_MANIFEST_BYTES} bytes")));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn parse_manifest<T: serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, CliError> {
    serde_json::from_slice(body).map_err(|e| CliError::InvalidManifest(e.to_string()))
}

#[derive(Deserialize)]
struct ClaudeManifestDoc {
    platforms: HashMap<String, ClaudePlatformEntry>,
}

#[derive(Deserialize)]
struct ClaudePlatformEntry {
    checksum: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
struct AgyManifestDoc {
    version: String,
    url: String,
    #[serde(default)]
    sha512: Option<String>,
    #[serde(default)]
    checksum: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

impl ManifestFetcher for VendorManifestClient {
    fn fetch<'a>(
        &'a self,
        cli: CliKind,
        platform: Platform,
        policy: &'a VersionPolicy,
    ) -> BoxFuture<'a, Result<ReleaseManifest, CliError>> {
        Box::pin(async move {
            match cli {
                CliKind::Claude => self.fetch_claude(platform, policy).await,
                CliKind::Agy => self.fetch_agy(platform).await,
            }
        })
    }
}

enum HasherKind {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl HasherKind {
    fn for_checksum(checksum: &Checksum) -> Self {
        match checksum {
            Checksum::Sha256(_) => Self::Sha256(Sha256::new()),
            Checksum::Sha512(_) => Self::Sha512(Sha512::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha256(h) => h.update(data),
            Self::Sha512(h) => h.update(data),
        }
    }

    fn finalize_hex(self) -> String {
        match self {
            Self::Sha256(h) => to_hex(&h.finalize()),
            Self::Sha512(h) => to_hex(&h.finalize()),
        }
    }
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

impl ArtifactDownloader for VendorManifestClient {
    fn download<'a>(
        &'a self,
        manifest: &'a ReleaseManifest,
        staging_dir: &'a Path,
        progress: ProgressSink,
        cancel: CancelSignal,
    ) -> BoxFuture<'a, Result<DownloadOutcome, CliError>> {
        Box::pin(async move {
            self.check_url(manifest.cli, &manifest.download_url)?;
            if let Some(expected) = manifest.expected_size
                && expected > self.max_download_bytes
            {
                return Err(CliError::SizeLimitExceeded { actual: expected, limit: self.max_download_bytes });
            }

            let client = self.build_client(manifest.cli, None)?;
            let send_fut = client.get(&manifest.download_url).send();
            let mut response = tokio::select! {
                _ = cancel.cancelled() => return Err(CliError::Cancelled),
                res = tokio::time::timeout(self.chunk_idle_timeout, send_fut) => {
                    match res {
                        Ok(Ok(resp)) => resp
                            .error_for_status()
                            .map_err(|e| CliError::DownloadFailed(e.to_string()))?,
                        Ok(Err(e)) => return Err(CliError::DownloadFailed(e.to_string())),
                        Err(_) => return Err(CliError::DownloadFailed("download stalled (idle timeout)".to_string())),
                    }
                }
            };

            let total_bytes = manifest.expected_size.or(response.content_length());
            if let Some(len) = response.content_length()
                && len > self.max_download_bytes
            {
                return Err(CliError::SizeLimitExceeded { actual: len, limit: self.max_download_bytes });
            }

            let raw_path = staging_dir.join("artifact.download");
            let mut file = tokio::fs::File::create(&raw_path).await.map_err(|e| CliError::Io(e.to_string()))?;

            let mut hasher = HasherKind::for_checksum(&manifest.checksum);
            let mut downloaded: u64 = 0;

            loop {
                let next_chunk = tokio::select! {
                    _ = cancel.cancelled() => {
                        let _ = tokio::fs::remove_file(&raw_path).await;
                        return Err(CliError::Cancelled);
                    }
                    res = tokio::time::timeout(self.chunk_idle_timeout, response.chunk()) => {
                        match res {
                            Ok(Ok(chunk)) => chunk,
                            Ok(Err(e)) => {
                                let _ = tokio::fs::remove_file(&raw_path).await;
                                return Err(CliError::DownloadFailed(e.to_string()));
                            }
                            Err(_) => {
                                let _ = tokio::fs::remove_file(&raw_path).await;
                                return Err(CliError::DownloadFailed("download stalled (idle timeout)".to_string()));
                            }
                        }
                    }
                };
                let Some(chunk) = next_chunk else {
                    break;
                };
                downloaded = downloaded.saturating_add(chunk.len() as u64);
                if downloaded > self.max_download_bytes {
                    let _ = tokio::fs::remove_file(&raw_path).await;
                    return Err(CliError::SizeLimitExceeded { actual: downloaded, limit: self.max_download_bytes });
                }
                hasher.update(&chunk);
                file.write_all(&chunk).await.map_err(|e| CliError::Io(e.to_string()))?;
                progress(DownloadProgress { downloaded_bytes: downloaded, total_bytes });
            }
            file.flush().await.map_err(|e| CliError::Io(e.to_string()))?;
            drop(file);

            if let Some(expected) = manifest.expected_size
                && downloaded != expected
            {
                let _ = tokio::fs::remove_file(&raw_path).await;
                return Err(CliError::SizeMismatch { expected, actual: downloaded });
            }

            let actual_hex = hasher.finalize_hex();
            if actual_hex != manifest.checksum.as_hex() {
                let _ = tokio::fs::remove_file(&raw_path).await;
                return Err(CliError::ChecksumMismatch {
                    expected: manifest.checksum.as_hex().to_string(),
                    actual: actual_hex,
                });
            }

            let target_bin = staging_dir.join(manifest.cli.binary_name());
            match &manifest.format {
                ArtifactFormat::RawBinary => {
                    tokio::fs::rename(&raw_path, &target_bin).await.map_err(|e| CliError::Io(e.to_string()))?;
                }
                ArtifactFormat::TarGzEntry { entry_name } => {
                    let raw = raw_path.clone();
                    let dest = target_bin.clone();
                    let wanted = entry_name.clone();
                    let cap = self.max_uncompressed_bytes;
                    tokio::task::spawn_blocking(move || extract_tar_gz_binary(&raw, &wanted, &dest, cap))
                        .await
                        .map_err(|e| CliError::ArchiveError(e.to_string()))??;
                    let _ = tokio::fs::remove_file(&raw_path).await;
                }
            }

            std::fs::set_permissions(&target_bin, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| CliError::Io(e.to_string()))?;

            Ok(DownloadOutcome {
                staged_binary: target_bin,
                staging_dir: staging_dir.to_path_buf(),
                bytes_downloaded: downloaded,
            })
        })
    }
}

pub fn extract_tar_gz_binary(
    archive_path: &Path,
    wanted_entry: &str,
    dest_path: &Path,
    max_uncompressed_bytes: u64,
) -> Result<PathBuf, CliError> {
    let file = File::open(archive_path).map_err(|e| CliError::ArchiveError(e.to_string()))?;
    let gz = GzDecoder::new(file);
    let mut archive = Archive::new(gz);

    let mut extracted = false;
    for entry_res in archive.entries().map_err(|e| CliError::ArchiveError(e.to_string()))? {
        let entry = entry_res.map_err(|e| CliError::ArchiveError(e.to_string()))?;
        let kind = entry.header().entry_type();
        if matches!(kind, EntryType::Symlink | EntryType::Link) {
            return Err(CliError::ArchiveError("archive contains disallowed link entry".to_string()));
        }
        let path = entry.path().map_err(|e| CliError::ArchiveError(e.to_string()))?;
        let normalized = sanitize_archive_entry_path(&path)?;
        if normalized == wanted_entry {
            if !kind.is_file() {
                return Err(CliError::ArchiveError(format!("entry '{wanted_entry}' is not a regular file")));
            }
            let mut out = File::create(dest_path).map_err(|e| CliError::Io(e.to_string()))?;
            let mut limited = entry.take(max_uncompressed_bytes.saturating_add(1));
            let mut buf = [0u8; 64 * 1024];
            let mut written: u64 = 0;
            loop {
                let n = limited.read(&mut buf).map_err(|e| CliError::ArchiveError(e.to_string()))?;
                if n == 0 {
                    break;
                }
                written = written.saturating_add(n as u64);
                if written > max_uncompressed_bytes {
                    let _ = std::fs::remove_file(dest_path);
                    return Err(CliError::SizeLimitExceeded { actual: written, limit: max_uncompressed_bytes });
                }
                out.write_all(&buf[..n]).map_err(|e| CliError::Io(e.to_string()))?;
            }
            out.flush().map_err(|e| CliError::Io(e.to_string()))?;
            extracted = true;
            break;
        }
    }

    if !extracted {
        return Err(CliError::ArchiveError(format!("archive does not contain expected entry '{wanted_entry}'")));
    }
    Ok(dest_path.to_path_buf())
}

fn sanitize_archive_entry_path(path: &Path) -> Result<String, CliError> {
    let mut parts = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            Component::RootDir | Component::Prefix(_) => {
                return Err(CliError::ArchiveError("archive contains absolute path".to_string()));
            }
            Component::ParentDir => {
                return Err(CliError::ArchiveError("archive contains '..' traversal".to_string()));
            }
        }
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn sha256_hex(bytes: &[u8]) -> String {
        to_hex(&Sha256::digest(bytes))
    }

    fn sha512_hex(bytes: &[u8]) -> String {
        to_hex(&Sha512::digest(bytes))
    }

    fn build_tar_gz(entries: &[(&str, &[u8], EntryType)]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let gz = GzEncoder::new(&mut buf, Compression::default());
            let mut builder = tar::Builder::new(gz);
            for (name, data, kind) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(*kind);
                header.set_size(if kind.is_file() { data.len() as u64 } else { 0 });
                header.set_mode(0o755);
                if matches!(kind, EntryType::Symlink | EntryType::Link) {
                    header.set_link_name("target").unwrap();
                    header.set_cksum();
                    builder.append_link(&mut header, *name, "target").unwrap();
                } else {
                    header.set_cksum();
                    builder.append_data(&mut header, *name, *data).unwrap();
                }
            }
            builder.into_inner().unwrap().finish().unwrap();
        }
        buf
    }

    #[tokio::test]
    async fn claude_manifest_and_download_verify_sha256_and_size() {
        let server = MockServer::start().await;
        let payload = b"#!/bin/sh\necho 2.1.114\n";
        let digest = sha256_hex(payload);

        Mock::given(method("GET"))
            .and(path("/claude/stable"))
            .respond_with(ResponseTemplate::new(200).set_body_string("2.1.114\n"))
            .mount(&server)
            .await;

        let manifest_json = serde_json::json!({
            "platforms": {
                "linux-x64": {
                    "checksum": digest,
                    "size": payload.len()
                }
            }
        });
        Mock::given(method("GET"))
            .and(path("/claude/2.1.114/manifest.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(manifest_json))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/claude/2.1.114/linux-x64/claude"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(payload.to_vec()))
            .mount(&server)
            .await;

        let client = VendorManifestClient::for_test(VendorEndpoints {
            claude_base: format!("{}/claude", server.uri()),
            agy_base: format!("{}/agy", server.uri()),
        });
        let manifest = client.fetch(CliKind::Claude, Platform::LinuxX64, &VersionPolicy::Auto).await.unwrap();
        assert_eq!(manifest.version, "2.1.114");

        let staging = tempfile::tempdir().unwrap();
        let outcome = client.download(&manifest, staging.path(), Arc::new(|_| {}), CancelSignal::new()).await.unwrap();
        assert_eq!(std::fs::read(&outcome.staged_binary).unwrap(), payload);
        assert_eq!(outcome.bytes_downloaded, payload.len() as u64);
    }

    #[tokio::test]
    async fn an_oversized_manifest_is_refused() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/stable"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'1'; MAX_MANIFEST_BYTES + 1]))
            .mount(&server)
            .await;
        let client = reqwest::Client::new();
        let refused = fetch_capped(&client, &format!("{}/stable", server.uri())).await;
        assert!(matches!(refused, Err(CliError::InvalidManifest(_))), "{refused:?}");
    }

    #[tokio::test]
    async fn claude_download_rejects_checksum_mismatch_and_deletes_partial() {
        let server = MockServer::start().await;
        let payload = b"corrupted-binary";
        Mock::given(method("GET"))
            .and(path("/bin"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(payload.to_vec()))
            .mount(&server)
            .await;

        let client = VendorManifestClient::for_test(VendorEndpoints::default());
        let manifest = ReleaseManifest {
            cli: CliKind::Claude,
            version: "2.1.114".to_string(),
            download_url: format!("{}/bin", server.uri()),
            checksum: Checksum::sha256("0".repeat(64)).unwrap(),
            expected_size: Some(payload.len() as u64),
            format: ArtifactFormat::RawBinary,
        };
        let staging = tempfile::tempdir().unwrap();
        let err = client.download(&manifest, staging.path(), Arc::new(|_| {}), CancelSignal::new()).await.unwrap_err();
        assert!(matches!(err, CliError::ChecksumMismatch { .. }));
        assert!(!staging.path().join("artifact.download").exists());
    }

    #[tokio::test]
    async fn agy_manifest_and_tar_gz_extracts_antigravity_as_agy() {
        let server = MockServer::start().await;
        let bin = b"#!/bin/sh\necho agy-1.0.0\n";
        let tarball = build_tar_gz(&[("antigravity", bin, EntryType::Regular)]);
        let digest = sha512_hex(&tarball);

        let manifest_json = serde_json::json!({
            "version": "1.0.0",
            "url": format!("{}/files/antigravity.tar.gz", server.uri()),
            "sha512": digest,
            "size": tarball.len()
        });
        Mock::given(method("GET"))
            .and(path("/agy/linux_amd64.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(manifest_json))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/files/antigravity.tar.gz"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(tarball))
            .mount(&server)
            .await;

        let client = VendorManifestClient::for_test(VendorEndpoints {
            claude_base: format!("{}/claude", server.uri()),
            agy_base: format!("{}/agy", server.uri()),
        });
        let manifest = client.fetch(CliKind::Agy, Platform::LinuxX64, &VersionPolicy::Auto).await.unwrap();
        let staging = tempfile::tempdir().unwrap();
        let outcome = client.download(&manifest, staging.path(), Arc::new(|_| {}), CancelSignal::new()).await.unwrap();
        assert_eq!(outcome.staged_binary.file_name().unwrap(), "agy");
        assert_eq!(std::fs::read(&outcome.staged_binary).unwrap(), bin);
    }

    #[test]
    fn tar_extraction_rejects_symlinks_and_oversized_payloads() {
        let dir = tempfile::tempdir().unwrap();
        let bad_symlink =
            build_tar_gz(&[("evil", b"", EntryType::Symlink), ("antigravity", b"ok", EntryType::Regular)]);
        let path = dir.path().join("bad.tar.gz");
        std::fs::write(&path, bad_symlink).unwrap();
        let err = extract_tar_gz_binary(&path, "antigravity", &dir.path().join("agy"), 1024).unwrap_err();
        assert!(matches!(err, CliError::ArchiveError(_)));

        let oversized = build_tar_gz(&[("antigravity", &[b'x'; 2048], EntryType::Regular)]);
        let big_path = dir.path().join("big.tar.gz");
        std::fs::write(&big_path, oversized).unwrap();
        let err = extract_tar_gz_binary(&big_path, "antigravity", &dir.path().join("agy2"), 512).unwrap_err();
        assert!(matches!(err, CliError::SizeLimitExceeded { .. }));
    }

    #[tokio::test]
    async fn download_enforces_size_cap() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'a'; 1024]))
            .mount(&server)
            .await;

        let client = VendorManifestClient::for_test(VendorEndpoints::default()).with_limits(256, 256);
        let manifest = ReleaseManifest {
            cli: CliKind::Claude,
            version: "1.0.0".to_string(),
            download_url: format!("{}/big", server.uri()),
            checksum: Checksum::sha256("a".repeat(64)).unwrap(),
            expected_size: None,
            format: ArtifactFormat::RawBinary,
        };
        let staging = tempfile::tempdir().unwrap();
        let err = client.download(&manifest, staging.path(), Arc::new(|_| {}), CancelSignal::new()).await.unwrap_err();
        assert!(matches!(err, CliError::SizeLimitExceeded { .. }));
    }

    #[tokio::test]
    async fn download_times_out_and_cancels_when_stalled() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/stalled"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"late".to_vec()).set_delay(Duration::from_secs(5)))
            .mount(&server)
            .await;

        let manifest = ReleaseManifest {
            cli: CliKind::Claude,
            version: "1.0.0".to_string(),
            download_url: format!("{}/stalled", server.uri()),
            checksum: Checksum::sha256("a".repeat(64)).unwrap(),
            expected_size: None,
            format: ArtifactFormat::RawBinary,
        };

        let staging = tempfile::tempdir().unwrap();
        let client =
            VendorManifestClient::for_test(VendorEndpoints::default()).with_idle_timeout(Duration::from_millis(80));
        let err = client.download(&manifest, staging.path(), Arc::new(|_| {}), CancelSignal::new()).await.unwrap_err();
        assert!(matches!(err, CliError::DownloadFailed(ref msg) if msg.contains("stalled")));

        let cancel = CancelSignal::new();
        let cancel_trigger = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(40)).await;
            cancel_trigger.cancel();
        });
        let client2 =
            VendorManifestClient::for_test(VendorEndpoints::default()).with_idle_timeout(Duration::from_secs(10));
        let err = client2.download(&manifest, staging.path(), Arc::new(|_| {}), cancel).await.unwrap_err();
        assert!(matches!(err, CliError::Cancelled));
    }
}
