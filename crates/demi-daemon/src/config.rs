//! The currently supported subset of config.toml. Malformed TOML and values
//! outside their Rust types fail daemon startup; other sections wait for
//! their owning tickets.

use std::path::Path;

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
    pub max_running: std::num::NonZeroU32,
    pub writers_per_repo: std::num::NonZeroU32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: 2,
            max_running: std::num::NonZeroU32::new(8).unwrap(),
            writers_per_repo: std::num::NonZeroU32::new(3).unwrap(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub logs: Logs,
    pub limits: Limits,
}

#[derive(Default, Deserialize)]
struct FileConfig {
    #[serde(default)]
    logs: Logs,
    #[serde(default)]
    limits: Limits,
}

pub fn settings_from_env() -> Result<Settings> {
    let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
    read_settings(&xdg.config_dir().join("demi/config.toml"))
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
        })
        .map_err(|e| format!("config {}: {e}", path.display()))
}

pub fn read_logs(path: &Path) -> Result<Logs> {
    Ok(read_settings(path)?.logs)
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
        assert_eq!(defaults.limits.max_running.get(), 8);
        assert_eq!(defaults.limits.writers_per_repo.get(), 3);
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
        std::fs::write(&path, "[limits]\nmax_running = 2\nwriters_per_repo = 1").unwrap();
        let settings = read_settings(&path).unwrap();
        assert_eq!(settings.limits.max_running.get(), 2);
        assert_eq!(settings.limits.writers_per_repo.get(), 1);
        for text in [
            "[logs]\nretention_days = -1",
            "[logs]\nretention_days = 'no'",
            "[logs]\nretention_day = 7",
            "[limits]\nmax_depth = -1",
            "[limits]\nmax_depth = 256",
            "[limits]\nmax_running = 0",
            "[limits]\nmax_running = -1",
            "[limits]\nwriters_per_repo = 0",
            "[limits]\nwriters_per_repo = 'three'",
            "[limits]\nunknown = 8",
            "not toml",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = read_settings(&path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
    }
}
