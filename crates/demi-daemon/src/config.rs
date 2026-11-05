//! The currently supported subset of config.toml. Other sections are left
//! for their owning tickets; malformed TOML or supported values fail startup.

use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, McpSel};
use demi_protocol::daemon::NotificationSettings;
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
            max_running: std::num::NonZeroU32::new(50).unwrap(),
            writers_per_repo: std::num::NonZeroU32::new(50).unwrap(),
        }
    }
}

/// `[limits]` as demid currently applies them. They are re-read from
/// config.toml when the file's modification time or length changes, checked
/// on every admission decision and by demid's periodic queue drain, so an
/// edit applies without a restart. An unreadable or invalid file keeps the
/// last good values and is reported once per change in demid.log.
#[derive(Debug)]
pub struct LiveLimits {
    path: Option<PathBuf>,
    state: std::sync::Mutex<LiveState>,
}

#[derive(Debug)]
struct LiveState {
    stamp: Option<(std::time::SystemTime, u64)>,
    limits: Limits,
}

fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl LiveLimits {
    /// Limits loaded at startup from `path`; later edits are picked up.
    pub fn watching(path: PathBuf, limits: Limits) -> Self {
        let stamp = stamp(&path);
        Self {
            path: Some(path),
            state: std::sync::Mutex::new(LiveState { stamp, limits }),
        }
    }

    /// Never reloaded (tests).
    pub fn fixed(limits: Limits) -> Self {
        Self {
            path: None,
            state: std::sync::Mutex::new(LiveState {
                stamp: None,
                limits,
            }),
        }
    }

    /// The current limits, re-reading config.toml if it changed.
    pub fn current(&self) -> Limits {
        let mut state = self.state.lock().unwrap();
        if let Some(path) = &self.path {
            let now = stamp(path);
            if now != state.stamp {
                state.stamp = now;
                match read_settings(path) {
                    Ok(settings) => state.limits = settings.limits,
                    Err(e) => eprintln!("demid: config reload kept the previous [limits]: {e}"),
                }
            }
        }
        state.limits.clone()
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

/// Idle worker parking configuration (`[park]`).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Parking {
    /// Workers are parked after this many continuously idle minutes.
    pub idle_minutes: std::num::NonZeroU32,
}

impl Default for Parking {
    fn default() -> Self {
        Self {
            idle_minutes: std::num::NonZeroU32::new(20).unwrap(),
        }
    }
}

/// The default `workspace` for a dispatch that names none (`[defaults]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultWorkspace {
    Isolated,
    Shared,
    /// The dispatching agent's workspace.
    Inherit,
}

/// `[defaults]`: launch fields used when neither the dispatch nor the
/// caller's persisted spec selects them (DESIGN §10).
#[derive(Debug, Clone, Default)]
pub struct Defaults {
    pub model: Option<String>,
    pub thinking: Option<String>,
    pub tools: Option<Vec<String>>,
    pub harness: Option<HarnessId>,
    pub workspace: Option<DefaultWorkspace>,
    pub mcp: Option<McpSel>,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub logs: Logs,
    pub limits: Limits,
    pub rate_limit: RateLimit,
    pub parking: Parking,
    pub notify: NotificationSettings,
    pub defaults: Defaults,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawDefaults {
    model: Option<String>,
    thinking: Option<String>,
    tools: Option<Vec<String>>,
    harness: Option<String>,
    workspace: Option<DefaultWorkspace>,
    mcp: Option<RawMcp>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawMcp {
    Mode(String),
    Names(Vec<String>),
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FileConfig {
    logs: Logs,
    #[serde(default)]
    limits: Limits,
    rate_limit: RateLimit,
    #[serde(default)]
    park: Parking,
    #[serde(default)]
    notify: NotificationSettings,
    #[serde(default)]
    defaults: RawDefaults,
}

pub fn config_path() -> Result<PathBuf> {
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
    let parsed = toml::from_str::<FileConfig>(&text)
        .map_err(|e| format!("config {}: {e}", path.display()))?;
    let defaults =
        parse_defaults(parsed.defaults).map_err(|e| format!("config {}: {e}", path.display()))?;
    Ok(Settings {
        logs: parsed.logs,
        limits: parsed.limits,
        rate_limit: parsed.rate_limit,
        parking: parsed.park,
        notify: parsed.notify,
        defaults,
    })
}

pub fn read_logs(path: &Path) -> Result<Logs> {
    Ok(read_settings(path)?.logs)
}

pub fn read(path: &Path) -> Result<(Logs, RateLimit)> {
    let settings = read_settings(path)?;
    Ok((settings.logs, settings.rate_limit))
}

fn parse_defaults(raw: RawDefaults) -> Result<Defaults> {
    if let Some(value) = raw.thinking.as_deref()
        && !matches!(
            value,
            "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        )
    {
        return Err(format!("defaults.thinking: invalid level `{value}`"));
    }
    let harness = raw.harness.map(|value| parse_harness(&value)).transpose()?;
    let mcp = raw
        .mcp
        .map(|value| -> Result<McpSel> {
            match value {
                RawMcp::Names(names) => Ok(McpSel::Names(names)),
                RawMcp::Mode(value) => match value.as_str() {
                    "inherit" => Ok(McpSel::Inherit),
                    "none" => Ok(McpSel::None),
                    _ => Ok(McpSel::Names(
                        value
                            .split(',')
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    )),
                },
            }
        })
        .transpose()?;
    Ok(Defaults {
        model: raw.model,
        thinking: raw.thinking,
        tools: raw.tools,
        harness,
        workspace: raw.workspace,
        mcp,
    })
}

fn parse_harness(value: &str) -> Result<HarnessId> {
    match value {
        "pi" => Ok(HarnessId::Pi),
        "claude" => Ok(HarnessId::Claude),
        value if value.starts_with("acp:") && value.len() > "acp:".len() => {
            Ok(HarnessId::Acp(value["acp:".len()..].to_owned()))
        }
        _ => Err(format!(
            "invalid harness `{value}` (expected pi, claude, or acp:<id>)"
        )),
    }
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
        assert!(
            defaults.defaults.model.is_none(),
            "no [defaults] by default"
        );
        assert_eq!(defaults.notify, NotificationSettings::default());
        assert_eq!(defaults.limits.max_running.get(), 50);
        assert_eq!(defaults.limits.writers_per_repo.get(), 50);
        assert_eq!(defaults.parking.idle_minutes.get(), 20);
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
            assert!(settings.notify.desktop);
            assert!(settings.notify.bell);
        }
        std::fs::write(
            &path,
            "[defaults]\nmodel = 'anthropic/claude-sonnet-4-6'\nthinking = 'high'\ntools = ['read', 'edit']\nharness = 'pi'\nworkspace = 'isolated'\nmcp = ['linear']\n",
        )
        .unwrap();
        let settings = read_settings(&path).unwrap();
        assert_eq!(
            settings.defaults.model.as_deref(),
            Some("anthropic/claude-sonnet-4-6")
        );
        assert_eq!(settings.defaults.thinking.as_deref(), Some("high"));
        assert_eq!(
            settings
                .defaults
                .tools
                .as_deref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["read", "edit"]
        );
        assert_eq!(settings.defaults.harness, Some(HarnessId::Pi));
        assert_eq!(
            settings.defaults.workspace,
            Some(DefaultWorkspace::Isolated)
        );
        assert_eq!(
            settings.defaults.mcp,
            Some(McpSel::Names(vec!["linear".into()]))
        );
        std::fs::write(&path, "[notify]\ndesktop = false\nbell = true").unwrap();
        let settings = read_settings(&path).unwrap();
        assert!(!settings.notify.desktop);
        assert!(settings.notify.bell);
        std::fs::write(&path, "[limits]\nmax_running = 2\nwriters_per_repo = 1").unwrap();
        let settings = read_settings(&path).unwrap();
        assert_eq!(settings.limits.max_running.get(), 2);
        assert_eq!(settings.limits.writers_per_repo.get(), 1);
        std::fs::write(&path, "[park]\nidle_minutes = 1").unwrap();
        assert_eq!(read_settings(&path).unwrap().parking.idle_minutes.get(), 1);
        for text in [
            "[logs]\nretention_days = -1",
            "[logs]\nretention_days = 'no'",
            "[logs]\nretention_day = 7",
            "[limits]\nmax_depth = -1",
            "[limits]\nmax_depth = 256",
            "[defaults]\nthinking = 'turbo'",
            "[defaults]\nharness = 'mystery'",
            "[defaults]\nunknown = true",
            "[limits]\nmax_running = 0",
            "[limits]\nmax_running = -1",
            "[limits]\nwriters_per_repo = 0",
            "[limits]\nwriters_per_repo = 'three'",
            "[limits]\nunknown = 8",
            "[park]\nidle_minutes = 0",
            "[park]\nidle_minutes = -1",
            "[park]\nidle_minutes = 'one'",
            "[park]\nunknown = 8",
            "[notify]\ndesktop = 'yes'",
            "[notify]\nunknown = true",
            "not toml",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = read_settings(&path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
    }

    #[test]
    fn live_limits_follow_config_edits_and_keep_the_last_good_values() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let live = LiveLimits::watching(path.clone(), read_settings(&path).unwrap().limits);
        assert_eq!(live.current().max_running.get(), 50);
        std::fs::write(&path, "[limits]\nmax_running = 2\nwriters_per_repo = 1\n").unwrap();
        let limits = live.current();
        assert_eq!(limits.max_running.get(), 2);
        assert_eq!(limits.writers_per_repo.get(), 1);
        std::fs::write(&path, "[limits]\nmax_running = 0\n").unwrap();
        assert_eq!(
            live.current().max_running.get(),
            2,
            "invalid edit keeps old"
        );
        std::fs::write(&path, "[limits]\nmax_running = 7\nmax_depth = 4\n").unwrap();
        let limits = live.current();
        assert_eq!(limits.max_running.get(), 7);
        assert_eq!(limits.max_depth, 4);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            live.current().max_running.get(),
            50,
            "no file means defaults"
        );
        let fixed = LiveLimits::fixed(Limits::default());
        assert_eq!(fixed.current().max_running.get(), 50);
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
