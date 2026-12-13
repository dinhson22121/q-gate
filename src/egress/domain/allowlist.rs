const MAX_PATTERNS: usize = 200;
const MAX_HOST_CHARS: usize = 253;
const MAX_LABEL_CHARS: usize = 63;
const WILDCARD_PREFIX: &str = "*.";

pub const DEFAULT_ALLOWED_HOSTS: [&str; 20] = [
    "registry.npmjs.org",
    "registry.yarnpkg.com",
    "pypi.org",
    "files.pythonhosted.org",
    "proxy.golang.org",
    "sum.golang.org",
    "vuln.go.dev",
    "api.osv.dev",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "repo.maven.apache.org",
    "repo1.maven.org",
    "plugins.gradle.org",
    "plugins-artifacts.gradle.org",
    "services.gradle.org",
    "github.com",
    "codeload.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowlist {
    patterns: Vec<String>,
}

impl Allowlist {
    pub fn parse(entries: &[String]) -> Result<Self, String> {
        if entries.len() > MAX_PATTERNS {
            return Err(format!("must list at most {MAX_PATTERNS} hosts"));
        }
        let patterns = entries.iter().map(|entry| parse_pattern(entry)).collect::<Result<_, _>>()?;
        Ok(Self { patterns })
    }

    pub fn allows(&self, host: &str) -> bool {
        self.patterns.iter().any(|pattern| match pattern.strip_prefix('*') {
            Some(suffix) => host.len() > suffix.len() && host.ends_with(suffix),
            None => host == pattern,
        })
    }
}

fn parse_pattern(entry: &str) -> Result<String, String> {
    let (prefix, name) = match entry.strip_prefix(WILDCARD_PREFIX) {
        Some(name) => (WILDCARD_PREFIX, name),
        None => ("", entry),
    };
    let host = normalize_host(name).ok_or_else(|| {
        format!(
            "'{entry}' is not a host name such as registry.npmjs.org or *.example.com (no scheme, port, path or IP)"
        )
    })?;
    Ok(format!("{prefix}{host}"))
}

pub fn normalize_host(host: &str) -> Option<String> {
    let host = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    let labels: Vec<&str> = host.split('.').collect();
    let is_ip_like = labels.last().is_some_and(|last| last.chars().all(|c| c.is_ascii_digit()));
    let valid = host.len() <= MAX_HOST_CHARS && labels.len() >= 2 && !is_ip_like && labels.iter().all(|l| is_label(l));
    valid.then_some(host)
}

fn is_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= MAX_LABEL_CHARS
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowlist(entries: &[&str]) -> Allowlist {
        Allowlist::parse(&entries.iter().map(|e| e.to_string()).collect::<Vec<_>>()).unwrap()
    }

    #[test]
    fn exact_entries_match_only_that_host() {
        let list = allowlist(&["GitHub.com"]);
        assert!(list.allows("github.com"));
        assert!(!list.allows("api.github.com"));
        assert!(!list.allows("evilgithub.com"));
        assert!(!list.allows("github.com.evil.com"));
    }

    #[test]
    fn wildcards_match_subdomains_but_not_the_domain_itself() {
        let list = allowlist(&["*.example.com"]);
        assert!(list.allows("a.example.com") && list.allows("a.b.example.com"));
        assert!(!list.allows("example.com"));
        assert!(!list.allows("notexample.com"));
    }

    #[test]
    fn an_empty_allowlist_allows_nothing() {
        assert!(!Allowlist::default().allows("github.com"));
    }

    #[test]
    fn defaults_are_valid() {
        let list = allowlist(&DEFAULT_ALLOWED_HOSTS);
        assert!(DEFAULT_ALLOWED_HOSTS.iter().all(|host| list.allows(host)));
    }

    #[test]
    fn entries_that_are_not_host_names_are_rejected() {
        for entry in [
            "",
            "*",
            "*.",
            "localhost",
            "qgate",
            "10.0.0.1",
            "[::1]",
            "https://github.com",
            "github.com:443",
            "github.com/path",
            "a..b.com",
            "-a.com",
            "a b.com",
            "a.*.com",
        ] {
            assert!(Allowlist::parse(&[entry.to_string()]).is_err(), "{entry}");
        }
        assert!(Allowlist::parse(&vec!["a.com".to_string(); MAX_PATTERNS + 1]).is_err());
    }

    #[test]
    fn hosts_are_compared_in_lower_case_without_the_root_dot() {
        assert_eq!(normalize_host("GitHub.COM."), Some("github.com".into()));
        assert_eq!(normalize_host("github.com.."), None);
    }
}
