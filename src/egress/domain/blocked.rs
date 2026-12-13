use serde::{Deserialize, Serialize};

pub const MAX_BLOCKED_HOSTS: usize = 200;
pub const INVALID_HOST: &str = "(invalid host)";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    NotAllowed,
    InternalAddress,
    Port,
    PlainHttp,
    InvalidHost,
}

impl BlockReason {
    pub fn describe(self) -> &'static str {
        match self {
            Self::NotAllowed => "not on the allowlist",
            Self::InternalAddress => "resolves to an internal address",
            Self::Port => "only port 443 is allowed",
            Self::PlainHttp => "only HTTPS is allowed",
            Self::InvalidHost => "not a host name",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockedHost {
    pub host: String,
    pub port: u16,
    pub reason: BlockReason,
    pub count: u32,
    pub last_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BlockedLog {
    entries: Vec<BlockedHost>,
}

impl BlockedLog {
    pub fn record(&mut self, host: &str, port: u16, reason: BlockReason, now: i64) {
        let known = self.entries.iter_mut().find(|e| e.host == host && e.port == port && e.reason == reason);
        if let Some(entry) = known {
            entry.count = entry.count.saturating_add(1);
            entry.last_at = now;
            return;
        }
        if self.entries.len() == MAX_BLOCKED_HOSTS
            && let Some(oldest) = (0..self.entries.len()).min_by_key(|i| self.entries[*i].last_at)
        {
            self.entries.remove(oldest);
        }
        self.entries.push(BlockedHost { host: host.to_string(), port, reason, count: 1, last_at: now });
    }

    pub fn since(&self, start: i64) -> Vec<&BlockedHost> {
        let mut recent: Vec<&BlockedHost> = self.entries.iter().filter(|e| e.last_at >= start).collect();
        recent.sort_by_key(|e| std::cmp::Reverse(e.last_at));
        recent
    }

    pub fn latest_first(mut self) -> Vec<BlockedHost> {
        self.entries.sort_by_key(|e| std::cmp::Reverse(e.last_at));
        self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_blocks_are_counted_once_per_host_port_and_reason() {
        let mut log = BlockedLog::default();
        log.record("a.com", 443, BlockReason::NotAllowed, 10);
        log.record("a.com", 443, BlockReason::NotAllowed, 20);
        log.record("a.com", 80, BlockReason::Port, 15);
        let entries = log.latest_first();
        assert_eq!(entries.len(), 2);
        assert_eq!((entries[0].count, entries[0].last_at), (2, 20));
        assert_eq!(entries[1].reason, BlockReason::Port);
    }

    #[test]
    fn the_log_is_bounded_and_drops_the_oldest_entry() {
        let mut log = BlockedLog::default();
        for i in 0..=MAX_BLOCKED_HOSTS {
            log.record(&format!("h{i}.com"), 443, BlockReason::NotAllowed, i as i64);
        }
        let entries = log.latest_first();
        assert_eq!(entries.len(), MAX_BLOCKED_HOSTS);
        assert!(entries.iter().all(|e| e.host != "h0.com"));
    }

    #[test]
    fn since_keeps_only_recent_blocks_newest_first() {
        let mut log = BlockedLog::default();
        log.record("old.com", 443, BlockReason::NotAllowed, 10);
        log.record("new.com", 443, BlockReason::NotAllowed, 20);
        log.record("newest.com", 443, BlockReason::NotAllowed, 30);
        assert_eq!(log.since(20).iter().map(|e| e.host.as_str()).collect::<Vec<_>>(), ["newest.com", "new.com"]);
    }
}
