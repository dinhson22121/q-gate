use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::application::{
    Allowlist, AllowlistSink, AllowlistSource, BlockedHostsSource, BlockedLog, GrantSink, GrantSource, ProxyGrant,
};

const ALLOWLIST_FILE: &str = "allowlist.json";
const BLOCKED_FILE: &str = "blocked.json";
const GRANT_FILE: &str = "grant.json";
const MAX_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct ExchangeDir {
    dir: PathBuf,
}

impl ExchangeDir {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    pub fn save_blocked(&self, log: &BlockedLog) -> std::io::Result<()> {
        self.write(BLOCKED_FILE, log)
    }

    fn write(&self, name: &str, value: &impl Serialize) -> std::io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)?;
        file.write_all(&serde_json::to_vec(value)?)?;
        file.persist(self.dir.join(name))?;
        Ok(())
    }

    fn read<T: DeserializeOwned>(&self, name: &str) -> Option<T> {
        let mut content = Vec::new();
        File::open(self.dir.join(name)).ok()?.take(MAX_FILE_BYTES).read_to_end(&mut content).ok()?;
        serde_json::from_slice(&content).ok()
    }
}

impl AllowlistSink for ExchangeDir {
    fn publish(&self, hosts: &[String]) -> std::io::Result<()> {
        self.write(ALLOWLIST_FILE, &hosts)
    }
}

impl AllowlistSource for ExchangeDir {
    fn current(&self) -> Allowlist {
        self.read::<Vec<String>>(ALLOWLIST_FILE).and_then(|hosts| Allowlist::parse(&hosts).ok()).unwrap_or_default()
    }
}

impl BlockedHostsSource for ExchangeDir {
    fn load(&self) -> BlockedLog {
        self.read(BLOCKED_FILE).unwrap_or_default()
    }
}

impl GrantSink for ExchangeDir {
    fn set_grant(&self, grant: &ProxyGrant) -> std::io::Result<()> {
        grant.validate().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        self.write(GRANT_FILE, grant)
    }

    fn clear_grant(&self) -> std::io::Result<()> {
        match std::fs::remove_file(self.dir.join(GRANT_FILE)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

impl GrantSource for ExchangeDir {
    fn current_grant(&self) -> Option<ProxyGrant> {
        let grant = self.read::<ProxyGrant>(GRANT_FILE)?;
        grant.validate().ok()?;
        Some(grant)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::BlockReason;

    #[test]
    fn the_allowlist_round_trips_and_a_change_is_seen_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let exchange = ExchangeDir::new(dir.path().to_path_buf());
        assert!(!exchange.current().allows("github.com"), "nothing is allowed before the first publish");
        exchange.publish(&["github.com".into()]).unwrap();
        assert!(exchange.current().allows("github.com"));
        exchange.publish(&[]).unwrap();
        assert!(!exchange.current().allows("github.com"));
    }

    #[test]
    fn a_damaged_allowlist_allows_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let exchange = ExchangeDir::new(dir.path().to_path_buf());
        for content in ["not json", r#"["github.com", "10.0.0.1"]"#] {
            std::fs::write(dir.path().join(ALLOWLIST_FILE), content).unwrap();
            assert!(!exchange.current().allows("github.com"), "{content}");
        }
    }

    #[test]
    fn blocked_hosts_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let exchange = ExchangeDir::new(dir.path().to_path_buf());
        assert_eq!(exchange.load(), BlockedLog::default());
        let mut log = BlockedLog::default();
        log.record("evil.com", 443, BlockReason::NotAllowed, 7);
        exchange.save_blocked(&log).unwrap();
        assert_eq!(exchange.load(), log);
    }
}
