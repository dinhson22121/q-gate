use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredRepo {
    pub name: String,
    pub path: PathBuf,
    pub rel_path: String,
    pub imported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverIndex {
    pub base: PathBuf,
    pub repos: Vec<DiscoveredRepo>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoverPage {
    pub base: PathBuf,
    pub repos: Vec<DiscoveredRepo>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub total_pages: usize,
    pub truncated: bool,
    pub query_too_short: bool,
}
