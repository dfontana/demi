//! The currently supported subset of config.toml. Other sections are left
//! for their owning tickets; malformed TOML or supported values fail startup.

use std::path::{Path, PathBuf};

use etcetera::base_strategy::{BaseStrategy, Xdg};
use serde::Deserialize;

use crate::util::Result;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Logs {
    /// Zero prunes finished logs at the next sweep, not live logs.
    pub retention_days: u32,
}

impl Default for Logs {
    fn default() -> Self {
        Self { retention_days: 30 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Maximum worker depth. A parentless worker is depth 1; the director is 0.
    pub max_depth: u8,
}

impl Default for Limits {
    fn default() -> Self {
        Self { max_depth: 2 }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RateLimit {
    /// Case-insensitive substring patterns used by the Pi adapter.
    pub patterns: Vec<String>,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            patterns: demi_adapters::pi::DEFAULT_RATE_LIMIT_PATTERNS
                .iter()
                .map(|pattern| (*pattern).to_owned())
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub logs: Logs,
    pub limits: Limits,
    pub rate_limit: RateLimit,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    logs: Logs,
    #[serde(default)]
    limits: Limits,
    rate_limit: RateLimit,
}

fn config_path() -> Result<PathBuf> {
    let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
    Ok(xdg.config_dir().join("demi/config.toml"))
}

pub fn settings_from_env() -> Result<Settings> {
    read_settings(&config_path()?)
}

pub fn from_env() -> Result<(Logs, RateLimit)> {
    let settings = settings_from_env()?;
    Ok((settings.logs, settings.rate_limit))
}

pub fn logs_from_env() -> Result<Logs> {
    Ok(settings_from_env()?.logs)
}

pub fn read_settings(path: &Path) -> Result<Settings> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(format!("config {}: {e}", path.display())),
    };
    toml::from_str::<FileConfig>(&text)
        .map(|c| Settings {
            logs: c.logs,
            limits: c.limits,
            rate_limit: c.rate_limit,
        })
        .map_err(|e| format!("config {}: {e}", path.display()))
}

pub fn read_logs(path: &Path) -> Result<Logs> {
    Ok(read_settings(path)?.logs)
}

pub fn read(path: &Path) -> Result<(Logs, RateLimit)> {
    let settings = read_settings(path)?;
    Ok((settings.logs, settings.rate_limit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_supported_config_values_are_validated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let defaults = read_settings(&path).unwrap();
        assert_eq!(defaults.logs.retention_days, 30);
        assert_eq!(defaults.limits.max_depth, 2);
        assert_eq!(
            defaults.rate_limit.patterns,
            ["429", "rate limit", "usage limit", "quota"]
        );

        for (text, days, depth) in [
            ("", 30, 2),
            ("[logs]\nretention_days = 0", 0, 2),
            ("[logs]\nretention_days = 7", 7, 2),
            ("[limits]\nmax_depth = 0", 30, 0),
            ("[limits]\nmax_depth = 4", 30, 4),
        ] {
            std::fs::write(&path, text).unwrap();
            let settings = read_settings(&path).unwrap();
            assert_eq!(settings.logs.retention_days, days);
            assert_eq!(settings.limits.max_depth, depth);
        }
        for text in [
            "[logs]\nretention_days = -1",
            "[logs]\nretention_days = 'no'",
            "[logs]\nretention_day = 7",
            "[limits]\nmax_depth = -1",
            "[limits]\nmax_depth = 256",
            "[limits]\nmax_running = 8",
            "not toml",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = read_settings(&path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
    }

    #[test]
    fn rate_limit_patterns_default_and_configure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let (_, defaults) = read(&path).unwrap();
        assert_eq!(
            defaults.patterns,
            ["429", "rate limit", "usage limit", "quota"]
        );

        std::fs::write(&path, "[rate_limit]\npatterns = ['Limit A', 'remaining']").unwrap();
        let (_, configured) = read(&path).unwrap();
        assert_eq!(configured.patterns, ["Limit A", "remaining"]);

        std::fs::write(&path, "[rate_limit]\npattern = '429'").unwrap();
        assert!(read(&path).unwrap_err().contains("pattern"));
    }
}
