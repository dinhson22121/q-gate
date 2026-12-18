use url::Url;

use super::component::CliKind;
use super::error::CliError;

pub const MAX_DOWNLOAD_BYTES: u64 = 1024 * 1024 * 1024;
pub const MAX_UNCOMPRESSED_BYTES: u64 = 1024 * 1024 * 1024;
const DEFAULT_REQUIRED_DISK_BYTES: u64 = 512 * 1024 * 1024;
const DISK_HEADROOM_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Checksum {
    Sha256(String),
    Sha512(String),
}

impl Checksum {
    pub fn sha256(hex: impl Into<String>) -> Result<Self, CliError> {
        let h = hex.into().trim().to_ascii_lowercase();
        if h.len() != 64 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CliError::InvalidManifest(format!("invalid sha256 checksum '{h}'")));
        }
        Ok(Self::Sha256(h))
    }

    pub fn sha512(hex: impl Into<String>) -> Result<Self, CliError> {
        let h = hex.into().trim().to_ascii_lowercase();
        if h.len() != 128 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(CliError::InvalidManifest(format!("invalid sha512 checksum '{h}'")));
        }
        Ok(Self::Sha512(h))
    }

    pub fn as_hex(&self) -> &str {
        match self {
            Self::Sha256(h) | Self::Sha512(h) => h,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactFormat {
    RawBinary,
    TarGzEntry { entry_name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifest {
    pub cli: CliKind,
    pub version: String,
    pub download_url: String,
    pub checksum: Checksum,
    pub expected_size: Option<u64>,
    pub format: ArtifactFormat,
}

pub fn validate_https_url(raw: &str, allowed_hosts: &[&str]) -> Result<Url, CliError> {
    let url = Url::parse(raw).map_err(|e| CliError::DisallowedUrl(format!("invalid url '{raw}': {e}")))?;
    if url.scheme() != "https" {
        return Err(CliError::DisallowedUrl(format!("scheme '{}' is not https", url.scheme())));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CliError::DisallowedUrl("credentials in URL are not allowed".to_string()));
    }
    let host = url.host_str().ok_or_else(|| CliError::DisallowedUrl("URL has no host".to_string()))?;
    if !allowed_hosts.iter().any(|allowed| host.eq_ignore_ascii_case(allowed)) {
        return Err(CliError::DisallowedUrl(format!("host '{host}' is not in allowlist")));
    }
    Ok(url)
}

pub fn required_disk_bytes(expected_size: Option<u64>) -> u64 {
    match expected_size {
        Some(size) => size.saturating_mul(2).saturating_add(DISK_HEADROOM_BYTES),
        None => DEFAULT_REQUIRED_DISK_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_url_validation_enforces_scheme_host_and_no_creds() {
        let ok = validate_https_url(
            "https://downloads.claude.ai/claude-code-releases/2.1.114/linux-x64/claude",
            CliKind::Claude.allowed_hosts(),
        );
        assert!(ok.is_ok());

        assert!(validate_https_url("http://downloads.claude.ai/x", CliKind::Claude.allowed_hosts()).is_err());
        assert!(validate_https_url("https://evil.downloads.claude.ai/x", CliKind::Claude.allowed_hosts()).is_err());
        assert!(validate_https_url("https://user@downloads.claude.ai/x", CliKind::Claude.allowed_hosts()).is_err());
        assert!(validate_https_url("https://storage.googleapis.com/x", CliKind::Claude.allowed_hosts()).is_err());
        assert!(validate_https_url("https://storage.googleapis.com/x", CliKind::Agy.allowed_hosts()).is_ok());
    }

    #[test]
    fn checksum_validation_checks_length_and_hex() {
        let sha256 = "a".repeat(64);
        assert_eq!(Checksum::sha256(&sha256).unwrap().as_hex(), sha256);
        assert!(Checksum::sha256("short").is_err());
        assert!(Checksum::sha256("z".repeat(64)).is_err());

        let sha512 = "B".repeat(128);
        assert_eq!(Checksum::sha512(&sha512).unwrap().as_hex(), "b".repeat(128));
        assert!(Checksum::sha512("a".repeat(64)).is_err());
    }

    #[test]
    fn required_disk_bytes_adds_headroom() {
        assert_eq!(required_disk_bytes(None), DEFAULT_REQUIRED_DISK_BYTES);
        assert_eq!(required_disk_bytes(Some(100)), 200 + DISK_HEADROOM_BYTES);
    }
}
