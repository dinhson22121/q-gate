use std::collections::BTreeSet;

use url::Url;

use super::environment::{EnvironmentError, EnvironmentKind, invalid};

pub const NAME_MAX_CHARS: usize = 60;
pub const MAX_EXTRA_HOSTS: usize = 20;

pub fn validate_name(raw: &str) -> Result<String, EnvironmentError> {
    let name = raw.trim();
    let length = name.chars().count();
    if length == 0 || length > NAME_MAX_CHARS {
        return Err(invalid("name", format!("must be 1-{NAME_MAX_CHARS} characters")));
    }
    Ok(name.to_string())
}

pub fn validate_urls(
    ui_url: Option<String>,
    api_url: Option<String>,
) -> Result<(Option<String>, Option<String>), EnvironmentError> {
    let ui_url = optional_url("ui_url", ui_url)?;
    let api_url = optional_url("api_url", api_url)?;
    if ui_url.is_none() && api_url.is_none() {
        return Err(invalid("ui_url", "at least one of ui_url or api_url is required"));
    }
    Ok((ui_url, api_url))
}

pub fn validate_extra_hosts(raw: &[String]) -> Result<Vec<String>, EnvironmentError> {
    let mut hosts = BTreeSet::new();
    for entry in raw {
        hosts.insert(validate_host(entry)?);
    }
    if hosts.len() > MAX_EXTRA_HOSTS {
        return Err(invalid("extra_hosts", format!("at most {MAX_EXTRA_HOSTS} hosts are allowed")));
    }
    Ok(hosts.into_iter().collect())
}

pub fn validate_production_flag(kind: EnvironmentKind, production_enabled: bool) -> Result<(), EnvironmentError> {
    if production_enabled && kind != EnvironmentKind::Production {
        return Err(invalid("production_enabled", "is only allowed for production environments"));
    }
    Ok(())
}

fn optional_url(field: &'static str, raw: Option<String>) -> Result<Option<String>, EnvironmentError> {
    match raw.map(|value| value.trim().to_string()).filter(|value| !value.is_empty()) {
        None => Ok(None),
        Some(value) => normalize_url(field, &value).map(Some),
    }
}

fn normalize_url(field: &'static str, raw: &str) -> Result<String, EnvironmentError> {
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(field, "must not contain whitespace"));
    }
    let url = Url::parse(raw).map_err(|err| invalid(field, format!("is not a valid URL: {err}")))?;
    check_url_shape(field, &url)?;
    Ok(url.as_str().trim_end_matches('/').to_string())
}

fn check_url_shape(field: &'static str, url: &Url) -> Result<(), EnvironmentError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid(field, "must use http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(invalid(field, "must include a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(field, "must not include user info"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid(field, "must not include a query or fragment"));
    }
    Ok(())
}

fn validate_host(raw: &str) -> Result<String, EnvironmentError> {
    let host = raw.trim().to_ascii_lowercase();
    let is_plain = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.');
    if !is_plain {
        return Err(invalid("extra_hosts", format!("'{raw}' must be a plain host name")));
    }
    Ok(host)
}
