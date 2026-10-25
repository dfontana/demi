//! The currently supported subset of config.toml. Other sections are left
//! for their owning tickets; malformed TOML or retention values fail startup.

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

#[derive(Default, Deserialize)]
struct FileConfig {
    #[serde(default)]
    logs: Logs,
}

pub fn logs_from_env() -> Result<Logs> {
    let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
    read_logs(&xdg.config_dir().join("demi/config.toml"))
}

pub fn read_logs(path: &Path) -> Result<Logs> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Logs::default()),
        Err(e) => return Err(format!("config {}: {e}", path.display())),
    };
    toml::from_str::<FileConfig>(&text)
        .map(|c| c.logs)
        .map_err(|e| format!("config {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_defaults_and_validation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_logs(&path).unwrap().retention_days, 30);
        for (text, days) in [
            ("", 30),
            ("[logs]\nretention_days = 0", 0),
            ("[logs]\nretention_days = 7", 7),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(read_logs(&path).unwrap().retention_days, days);
        }
        for text in [
            "[logs]\nretention_days = -1",
            "[logs]\nretention_days = 'no'",
            "[logs]\nretention_day = 7",
            "not toml",
        ] {
            std::fs::write(&path, text).unwrap();
            let e = read_logs(&path).unwrap_err();
            assert!(e.contains(&path.display().to_string()), "{e}");
        }
    }
}
