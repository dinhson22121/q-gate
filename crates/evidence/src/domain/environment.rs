use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use url::Url;

use super::environment_rules::{validate_extra_hosts, validate_name, validate_production_flag, validate_urls};
use super::flow::Risk;

pub const UNSAVED_ID: i64 = 0;
const LOCAL_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "[::1]"];
const CONTAINER_HOST: &str = "host.docker.internal";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentKind {
    Local,
    Dev,
    Staging,
    Production,
}

impl EnvironmentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Dev => "dev",
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [Self::Local, Self::Dev, Self::Staging, Self::Production].into_iter().find(|kind| kind.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{field}: {message}")]
pub struct EnvironmentError {
    pub field: &'static str,
    pub message: String,
}

pub(super) fn invalid(field: &'static str, message: impl Into<String>) -> EnvironmentError {
    EnvironmentError { field, message: message.into() }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentDraft {
    pub name: String,
    pub kind: EnvironmentKind,
    #[serde(default)]
    pub ui_url: Option<String>,
    #[serde(default)]
    pub api_url: Option<String>,
    #[serde(default)]
    pub extra_hosts: Vec<String>,
    #[serde(default)]
    pub production_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Environment {
    id: i64,
    name: String,
    kind: EnvironmentKind,
    ui_url: Option<String>,
    api_url: Option<String>,
    extra_hosts: Vec<String>,
    production_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PermissionDenied {
    #[error("environment '{environment}' is production and is not enabled for evidence runs")]
    ProductionDisabled { environment: String },
    #[error("environment '{environment}' is production: only read-only steps are allowed, not {risk}")]
    RiskNotAllowed { environment: String, risk: Risk },
}

impl Environment {
    pub fn new(id: i64, draft: EnvironmentDraft) -> Result<Self, EnvironmentError> {
        let name = validate_name(&draft.name)?;
        validate_production_flag(draft.kind, draft.production_enabled)?;
        let (ui_url, api_url) = validate_urls(draft.ui_url, draft.api_url)?;
        let extra_hosts = validate_extra_hosts(&draft.extra_hosts)?;
        Ok(Self {
            id,
            name,
            kind: draft.kind,
            ui_url,
            api_url,
            extra_hosts,
            production_enabled: draft.production_enabled,
        })
    }

    pub fn with_id(self, id: i64) -> Self {
        Self { id, ..self }
    }

    pub fn id(&self) -> i64 {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> EnvironmentKind {
        self.kind
    }

    pub fn ui_url(&self) -> Option<&str> {
        self.ui_url.as_deref()
    }

    pub fn api_url(&self) -> Option<&str> {
        self.api_url.as_deref()
    }

    pub fn extra_hosts(&self) -> &[String] {
        &self.extra_hosts
    }

    pub fn production_enabled(&self) -> bool {
        self.production_enabled
    }

    pub fn allowed_hosts(&self) -> BTreeSet<String> {
        let urls = [self.ui_url.as_deref(), self.api_url.as_deref()];
        urls.into_iter().flatten().filter_map(url_host).chain(self.extra_hosts.iter().cloned()).collect()
    }

    pub fn permits(&self, risk: Risk) -> Result<(), PermissionDenied> {
        if self.kind != EnvironmentKind::Production {
            return Ok(());
        }
        if !self.production_enabled {
            return Err(PermissionDenied::ProductionDisabled { environment: self.name.clone() });
        }
        if risk == Risk::ReadOnly {
            return Ok(());
        }
        Err(PermissionDenied::RiskNotAllowed { environment: self.name.clone(), risk })
    }
}

pub fn container_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else { return raw.to_string() };
    let is_local = url.host_str().is_some_and(|host| LOCAL_HOSTS.contains(&host));
    if !is_local || url.set_host(Some(CONTAINER_HOST)).is_err() {
        return raw.to_string();
    }
    url.as_str().trim_end_matches('/').to_string()
}

fn url_host(raw: &str) -> Option<String> {
    Url::parse(raw).ok()?.host_str().map(str::to_owned)
}

#[cfg(test)]
#[path = "environment_tests.rs"]
mod tests;
