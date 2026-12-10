use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;

use super::paths::AppPaths;
use super::templates::SERVER_CONFIG_TEMPLATE;
use crate::settings::domain::server::ServerConfig;
use crate::settings::domain::validation::ValidationError;

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {}: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid TOML in {}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    #[error("invalid configuration in {}: {source}", path.display())]
    Invalid { path: PathBuf, source: ValidationError },
    #[error("cannot write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
}

pub fn load_server_config(paths: &AppPaths, env: impl Fn(&str) -> Option<String>) -> Result<ServerConfig, ConfigError> {
    let path = paths.server_config_file();
    let config = read_toml::<ServerConfig>(&path)?.with_env_overrides(env);
    config.validate().map_err(|source| ConfigError::Invalid { path, source })?;
    Ok(config)
}

pub fn write_server_template(paths: &AppPaths) -> Result<bool, ConfigError> {
    let path = paths.server_config_file();
    std::fs::create_dir_all(&paths.config_dir)
        .map_err(|source| ConfigError::Write { path: paths.config_dir.clone(), source })?;
    write_new(&path, SERVER_CONFIG_TEMPLATE)
}

pub(super) fn read_toml<T: DeserializeOwned + Default>(path: &Path) -> Result<T, ConfigError> {
    let Some(text) = read_text(path)? else {
        return Ok(T::default());
    };
    toml::from_str(&text).map_err(|e| ConfigError::Parse { path: path.to_path_buf(), message: e.to_string() })
}

fn read_text(path: &Path) -> Result<Option<String>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ConfigError::Read { path: path.to_path_buf(), source }),
    }
}

fn write_new(path: &Path, content: &str) -> Result<bool, ConfigError> {
    let write_error = |source| ConfigError::Write { path: path.to_path_buf(), source };
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(source) => return Err(write_error(source)),
    };
    file.write_all(content.as_bytes()).map_err(write_error)?;
    file.sync_all().map_err(write_error)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::domain::server::ENV_BIND;

    fn uncomment_examples(template: &str) -> String {
        template
            .lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest) if rest.starts_with('[') || is_assignment(rest) => rest,
                _ => line,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn is_assignment(line: &str) -> bool {
        line.split_once(" = ").is_some_and(|(key, _)| key.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
    }

    #[test]
    fn server_template_examples_parse_and_validate_when_uncommented() {
        let config: ServerConfig = toml::from_str(&uncomment_examples(SERVER_CONFIG_TEMPLATE)).unwrap();
        config.validate().unwrap();
    }

    #[test]
    fn server_config_accepts_cli_settings() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_dirs(dir.path(), dir.path());
        std::fs::write(paths.server_config_file(), "[llm]\nclaude_bin = \"/opt/claude\"\ntimeout_secs = 900\n")
            .unwrap();
        let llm = load_server_config(&paths, |_| None).unwrap().llm;
        assert_eq!((llm.claude_bin.as_str(), llm.timeout_secs), ("/opt/claude", 900));
        std::fs::write(paths.server_config_file(), "[llm]\ntimeout_secs = 0\n").unwrap();
        assert!(matches!(load_server_config(&paths, |_| None), Err(ConfigError::Invalid { .. })));
    }

    #[test]
    fn server_template_parses_validates_and_matches_defaults() {
        let config: ServerConfig = toml::from_str(SERVER_CONFIG_TEMPLATE).unwrap();
        assert!(config.validate().is_ok());
        assert_eq!(config, ServerConfig::default());
    }

    #[test]
    fn docker_example_parses_and_matches_defaults() {
        let config: ServerConfig = toml::from_str(include_str!("../../../config/qgate.toml.example")).unwrap();
        assert_eq!(config, ServerConfig::default());
    }

    #[test]
    fn server_config_round_trip_with_env_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_dirs(dir.path().join("config"), dir.path().join("data"));
        assert_eq!(load_server_config(&paths, |_| None).unwrap(), ServerConfig::default());
        assert!(write_server_template(&paths).unwrap());
        assert!(!write_server_template(&paths).unwrap());
        let env = |name: &str| (name == ENV_BIND).then(|| "0.0.0.0:8080".to_string());
        let config = load_server_config(&paths, env).unwrap();
        assert_eq!(config.dashboard.bind, "0.0.0.0:8080");
    }

    #[test]
    fn invalid_env_override_is_reported_against_the_server_file() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_dirs(dir.path(), dir.path());
        let env = |name: &str| (name == ENV_BIND).then(|| "nope".to_string());
        let err = load_server_config(&paths, env).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid { .. }));
        assert!(err.to_string().contains("dashboard.bind"));
    }
}
