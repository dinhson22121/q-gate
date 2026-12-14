use std::sync::Arc;

use super::BlockedHostsSource;
use crate::egress::domain::BlockedHost;

const MAX_HOSTS_IN_NOTE: usize = 20;

#[derive(Clone)]
pub struct ListBlockedHosts {
    source: Option<Arc<dyn BlockedHostsSource>>,
}

impl ListBlockedHosts {
    pub fn new(source: Option<Arc<dyn BlockedHostsSource>>) -> Self {
        Self { source }
    }

    pub fn is_enabled(&self) -> bool {
        self.source.is_some()
    }

    pub fn latest(&self) -> Vec<BlockedHost> {
        self.source.as_ref().map(|s| s.load().latest_first()).unwrap_or_default()
    }

    pub fn note_since(&self, start: i64) -> Option<String> {
        let log = self.source.as_ref()?.load();
        let blocked = log.since(start);
        if blocked.is_empty() {
            return None;
        }
        let mut names: Vec<String> = blocked
            .iter()
            .take(MAX_HOSTS_IN_NOTE)
            .map(|b| format!("{}:{} ({})", b.host, b.port, b.reason.describe()))
            .collect();
        if blocked.len() > MAX_HOSTS_IN_NOTE {
            names.push(format!("and {} more", blocked.len() - MAX_HOSTS_IN_NOTE));
        }
        Some(format!(
            "runner network: blocked during this review: {}. Allow a host under Settings → Runner network",
            names.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress::domain::{BlockReason, BlockedLog};

    struct Log(BlockedLog);
    impl BlockedHostsSource for Log {
        fn load(&self) -> BlockedLog {
            self.0.clone()
        }
    }

    fn list(hosts: usize) -> ListBlockedHosts {
        let mut log = BlockedLog::default();
        for i in 0..hosts {
            log.record(&format!("h{i}.com"), 443, BlockReason::NotAllowed, 100);
        }
        ListBlockedHosts::new(Some(Arc::new(Log(log))))
    }

    #[test]
    fn the_note_names_hosts_blocked_since_the_review_started() {
        let note = list(1).note_since(100).unwrap();
        assert!(note.contains("h0.com:443 (not on the allowlist)"), "{note}");
        assert_eq!(list(1).note_since(101), None);
        assert!(list(MAX_HOSTS_IN_NOTE + 2).note_since(0).unwrap().contains("and 2 more"));
    }

    #[test]
    fn without_a_proxy_there_is_nothing_to_report() {
        let disabled = ListBlockedHosts::new(None);
        assert!(!disabled.is_enabled() && disabled.latest().is_empty());
        assert_eq!(disabled.note_since(0), None);
    }
}
