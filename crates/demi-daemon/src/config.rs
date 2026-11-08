//! The currently supported subset of config.toml. Other sections are left
//! for their owning tickets; malformed TOML or supported values fail startup.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, McpSel};
use demi_protocol::daemon::NotificationSettings;
use etcetera::base_strategy::{BaseStrategy, Xdg};
use serde::Deserialize;

use crate::util::{Result, canonicalize_or_keep, ctx};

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
    /// Maximum worker depth, unlimited when unset (owner). A
    /// parentless worker is depth 1; the director is 0.
    pub max_depth: Option<u8>,
    pub max_running: std::num::NonZeroU32,
    pub writers_per_repo: std::num::NonZeroU32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_depth: None,
            max_running: std::num::NonZeroU32::new(50).unwrap(),
            writers_per_repo: std::num::NonZeroU32::new(50).unwrap(),
        }
    }
}

/// `[limits]` as demid currently applies them. They are re-read from
/// config.toml when the file's modification time or length changes, checked
/// on every admission decision and by demid's periodic queue drain, so an
/// edit applies without a restart. An unreadable or invalid file (any table,
/// not only `[limits]`) keeps the last good values and is reported once per
/// change in demid.log. Only `[limits]` is live: the rest of config.toml,
/// including `[launch.env]`/`[repos."<path>".env]`, is read at demid start.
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
    pub ntfy: Option<Ntfy>,
    pub defaults: Defaults,
    pub launch_env: LaunchEnv,
    pub director: Director,
}

/// `[director]`: settings for the director alone, never inherited by the
/// agents it dispatches (DESIGN §10).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Director {
    /// Explicit global director name. Unset preserves an existing director's
    /// identity; a new director defaults to `director`.
    pub name: Option<String>,
    /// Pi tools the director runs without (`--exclude-tools`), e.g. an
    /// in-process subagent tool so it delegates only through Demi.
    pub exclude_tools: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawDirector {
    name: Option<String>,
    exclude_tools: Vec<String>,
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
    limits: Limits,
    rate_limit: RateLimit,
    park: Parking,
    notify: RawNotify,
    defaults: RawDefaults,
    launch: RawLaunch,
    repos: BTreeMap<String, RawRepo>,
    director: RawDirector,
}

// Keep the push endpoint/topic daemon-local, not in the public hello schema.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawNotify {
    desktop: bool,
    bell: bool,
    ntfy: Option<Ntfy>,
}

impl Default for RawNotify {
    fn default() -> Self {
        let defaults = NotificationSettings::default();
        Self {
            desktop: defaults.desktop,
            bell: defaults.bell,
            ntfy: None,
        }
    }
}

pub use crate::push::Ntfy;

pub fn config_path() -> Result<PathBuf> {
    let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
    Ok(xdg.config_dir().join("demi/config.toml"))
}

pub fn settings_from_env() -> Result<Settings> {
    read_settings(&config_path()?)
}

pub fn logs_from_env() -> Result<Logs> {
    Ok(settings_from_env()?.logs)
}

pub fn read_settings(path: &Path) -> Result<Settings> {
    let context = format!("config {}", path.display());
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(ctx(&context)(e)),
    };
    let parsed =
        toml::from_str::<FileConfig>(&text).map_err(|e| config_parse_error(path, &text, &e))?;
    let defaults = parse_defaults(parsed.defaults).map_err(ctx(&context))?;
    let launch_env = parse_launch_env(parsed.launch, parsed.repos).map_err(ctx(&context))?;
    let director = parse_director(parsed.director).map_err(ctx(&context))?;
    Ok(Settings {
        logs: parsed.logs,
        limits: parsed.limits,
        rate_limit: parsed.rate_limit,
        parking: parsed.park,
        notify: NotificationSettings {
            desktop: parsed.notify.desktop,
            bell: parsed.notify.bell,
        },
        ntfy: parsed.notify.ntfy,
        defaults,
        launch_env,
        director,
    })
}

/// TOML's Display/Debug include the source line, and even message() can
/// quote input values. Report only a location and fixed, safe categories.
/// Startup and LiveLimits reload both go through this one formatter.
fn config_parse_error(path: &Path, text: &str, error: &toml::de::Error) -> String {
    let message = error.message();
    let safe = if message.starts_with("notify.ntfy.server_url:") {
        "invalid notify.ntfy.server_url: expected an HTTP(S) base URL without whitespace, credentials, query or fragment"
    } else if message.starts_with("notify.ntfy.topic:") {
        "invalid notify.ntfy.topic: expected 1–64 ASCII letters, digits, underscores or dashes"
    } else if message == "missing field `server_url`" {
        "missing notify.ntfy.server_url"
    } else if message == "missing field `topic`" {
        "missing notify.ntfy.topic"
    } else if message.starts_with("invalid type:") {
        match message
            .split_once(", expected ")
            .map(|(_, expected)| expected)
        {
            Some("a string") => "invalid configuration type: expected a string",
            Some("a boolean") => "invalid configuration type: expected a boolean",
            Some("a sequence") => "invalid configuration type: expected a list",
            _ => "invalid configuration value type",
        }
    } else if message.starts_with("missing field") {
        "missing required configuration field"
    } else if message.starts_with("unknown field") {
        "unknown configuration field"
    } else if message.starts_with("unknown variant") {
        "unsupported configuration choice"
    } else if message.starts_with("duplicate key") {
        "duplicate TOML key"
    } else if message.starts_with("invalid value:") {
        "invalid configuration value"
    } else if message.contains("string") {
        "invalid TOML string (check quotes and escapes)"
    } else {
        "invalid TOML syntax or configuration value"
    };
    let location = error
        .span()
        .map(|span| {
            let at = text.floor_char_boundary(span.start.min(text.len()));
            let prefix = &text[..at];
            let line = prefix.bytes().filter(|byte| *byte == b'\n').count() + 1;
            let column = prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1;
            format!("line {line}, column {column}: ")
        })
        .unwrap_or_default();
    format!("config {}: {location}{safe}", path.display())
}

fn parse_director(raw: RawDirector) -> Result<Director> {
    if let Some(name) = &raw.name
        && (name.trim().is_empty() || name.trim() != name || name.chars().any(char::is_control))
    {
        return Err("director.name: use a non-empty name without surrounding whitespace or control characters".into());
    }
    for name in &raw.exclude_tools {
        if name.is_empty() || name.contains(',') || name.chars().any(char::is_whitespace) {
            return Err(format!(
                "director.exclude_tools: invalid tool name `{name}`"
            ));
        }
        // Pi treats `*` as a wildcard, so a pattern is refused when it would
        // remove one of Demi's own tools.
        if let Some(tool) = demi_adapters::pi::DEMI_BRIDGE_TOOL_NAMES
            .iter()
            .find(|tool| tool_pattern_matches(name, tool))
        {
            return Err(if name == tool {
                format!("director.exclude_tools: `{name}` is one of Demi's own tools")
            } else {
                format!("director.exclude_tools: `{name}` would also remove Demi's `{tool}` tool")
            });
        }
    }
    Ok(Director {
        name: raw.name,
        exclude_tools: raw.exclude_tools,
    })
}

/// Pi's `--exclude-tools` matching: an exact name, or a pattern in which
/// each `*` matches any run of characters (Pi 1.4.0 `toolPatternRegExp`).
fn tool_pattern_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let parts: Vec<&str> = parts.collect();
    let Some((last, middle)) = parts.split_last() else {
        return rest.is_empty();
    };
    for part in middle {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.len() >= last.len() && rest.ends_with(last)
}

fn parse_defaults(raw: RawDefaults) -> Result<Defaults> {
    if let Some(value) = raw.thinking.as_deref() {
        demi_adapters::pi::validate_thinking(value)
            .map_err(|_| format!("defaults.thinking: invalid level `{value}`"))?;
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

/// `[launch] env` and `[repos."<abs path>"] env`: extra environment for
/// every agent launch, as templates over the launch's places (DESIGN §10).
/// Read once at demid start; unlike `[limits]` it is not hot-reloaded, so an
/// edit applies after a demid restart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchEnv {
    pub global: BTreeMap<String, EnvTemplate>,
    /// Keyed by the configured absolute repository path.
    pub repos: Vec<(PathBuf, BTreeMap<String, EnvTemplate>)>,
}

/// One `NAME = "template"` value: literal text with `{cache}`,
/// `{workspace}` and `{repo}` placeholders; `{{` and `}}` are literal braces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvTemplate(Vec<EnvPart>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum EnvPart {
    Text(String),
    Cache,
    Workspace,
    Repo,
}

/// What a launch's templates expand against. A missing place omits every
/// variable whose template uses it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Places {
    /// `DEMI_CACHE_DIR`.
    pub cache: Option<PathBuf>,
    /// The Demi workspace directory, when the agent runs in one.
    pub workspace: Option<PathBuf>,
    /// The repository (jj workspace) root the agent works in.
    pub repo: Option<PathBuf>,
}

/// Variables `[launch] env` may not set: Demi's own and those Demi sets for
/// correctness on every launch.
fn reserved_env(name: &str) -> bool {
    name.starts_with("DEMI_")
        || matches!(
            name,
            "PI_CODING_AGENT_DIR" | "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT"
        )
}

impl EnvTemplate {
    pub fn parse(text: &str) -> Result<EnvTemplate> {
        let mut parts = Vec::new();
        let mut literal = String::new();
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if let Some(after) = rest.strip_prefix("{{") {
                literal.push('{');
                rest = after;
            } else if let Some(after) = rest.strip_prefix("}}") {
                literal.push('}');
                rest = after;
            } else if c == '{' {
                let end = rest
                    .find('}')
                    .ok_or_else(|| format!("unclosed `{{` in `{text}`"))?;
                let part = match &rest[1..end] {
                    "cache" => EnvPart::Cache,
                    "workspace" => EnvPart::Workspace,
                    "repo" => EnvPart::Repo,
                    other => {
                        return Err(format!(
                            "unknown placeholder `{{{other}}}` in `{text}` (expected {{cache}}, {{workspace}} or {{repo}}; write {{{{ for a literal brace)"
                        ));
                    }
                };
                if !literal.is_empty() {
                    parts.push(EnvPart::Text(std::mem::take(&mut literal)));
                }
                parts.push(part);
                rest = &rest[end + 1..];
            } else if c == '}' {
                return Err(format!(
                    "unmatched `}}` in `{text}` (write }}}} for a literal brace)"
                ));
            } else {
                literal.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
        if !literal.is_empty() {
            parts.push(EnvPart::Text(literal));
        }
        Ok(EnvTemplate(parts))
    }

    /// The expanded value, or `None` when a place it uses is missing.
    pub fn expand(&self, places: &Places) -> Option<String> {
        let mut out = String::new();
        for part in &self.0 {
            let place = match part {
                EnvPart::Text(text) => {
                    out.push_str(text);
                    continue;
                }
                EnvPart::Cache => places.cache.as_deref(),
                EnvPart::Workspace => places.workspace.as_deref(),
                EnvPart::Repo => places.repo.as_deref(),
            };
            out.push_str(&place?.to_string_lossy());
        }
        Some(out)
    }
}

impl LaunchEnv {
    /// The variables to set for a launch: `[launch] env`, then the matching
    /// `[repos."<path>"] env` (a repo entry wins by name). A repo entry
    /// matches when its path and `places.repo` canonicalize to the same
    /// directory. Variables whose templates use a missing place are omitted
    /// (see [`LaunchEnv::skipped`]).
    pub fn resolve(&self, places: &Places) -> BTreeMap<String, String> {
        self.resolve_all(places)
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect()
    }

    /// Variables whose templates use a place this launch lacks. A launch
    /// unsets them rather than inheriting demid's value, which may be
    /// another agent's (`CARGO_TARGET_DIR` when demid was started inside one).
    pub fn skipped(&self, places: &Places) -> Vec<String> {
        self.resolve_all(places)
            .into_iter()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect()
    }

    fn resolve_all(&self, places: &Places) -> BTreeMap<String, Option<String>> {
        let repo = places.repo.as_deref().map(canonicalize_or_keep);
        let mut templates: BTreeMap<&str, &EnvTemplate> = self
            .global
            .iter()
            .map(|(name, template)| (name.as_str(), template))
            .collect();
        if let Some(repo) = &repo {
            for (path, env) in &self.repos {
                if &canonicalize_or_keep(path) == repo {
                    templates.extend(env.iter().map(|(name, t)| (name.as_str(), t)));
                }
            }
        }
        templates
            .into_iter()
            .map(|(name, template)| (name.to_owned(), template.expand(places)))
            .collect()
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawLaunch {
    env: BTreeMap<String, String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawRepo {
    env: BTreeMap<String, String>,
}

fn parse_env_table(
    table: &str,
    raw: BTreeMap<String, String>,
) -> Result<BTreeMap<String, EnvTemplate>> {
    raw.into_iter()
        .map(|(name, value)| {
            if name.is_empty() || name.contains(['=', '\0']) {
                return Err(format!("{table}: invalid variable name `{name}`"));
            }
            if reserved_env(&name) {
                return Err(format!(
                    "{table}: `{name}` is set by Demi and can't be configured"
                ));
            }
            if value.contains('\0') {
                return Err(format!("{table}.{name}: value contains a NUL byte"));
            }
            let template =
                EnvTemplate::parse(&value).map_err(|e| format!("{table}.{name}: {e}"))?;
            Ok((name, template))
        })
        .collect()
}

fn parse_launch_env(launch: RawLaunch, repos: BTreeMap<String, RawRepo>) -> Result<LaunchEnv> {
    let global = parse_env_table("launch.env", launch.env)?;
    let repos = repos
        .into_iter()
        .map(|(path, repo)| {
            let table = format!("repos.\"{path}\".env");
            let path = PathBuf::from(&path);
            if !path.is_absolute() {
                return Err(format!("{table}: repository path must be absolute"));
            }
            Ok((path, parse_env_table(&table, repo.env)?))
        })
        .collect::<Result<_>>()?;
    Ok(LaunchEnv { global, repos })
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
        assert_eq!(defaults.limits.max_depth, None, "no default depth limit");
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
            ("", 30, None),
            (
                "[logs]\n[limits]\n[rate_limit]\n[park]\n[notify]\n[defaults]\n[launch]\n[repos]\n[director]\n",
                30,
                None,
            ),
            ("[logs]\nretention_days = 0", 0, None),
            ("[logs]\nretention_days = 7", 7, None),
            ("[limits]\nmax_depth = 0", 30, Some(0)),
            ("[limits]\nmax_depth = 4", 30, Some(4)),
            ("[limits]\nmax_depth = 255", 30, Some(255)),
        ] {
            std::fs::write(&path, text).unwrap();
            let settings = read_settings(&path).unwrap();
            assert_eq!(settings.logs.retention_days, days);
            assert_eq!(settings.limits.max_depth, depth);
            assert_eq!(settings.limits.max_running.get(), 50);
            assert_eq!(settings.limits.writers_per_repo.get(), 50);
            assert_eq!(settings.parking.idle_minutes.get(), 20);
            assert_eq!(settings.rate_limit.patterns, defaults.rate_limit.patterns);
            assert_eq!(settings.notify, defaults.notify);
            assert!(settings.defaults.model.is_none());
            assert!(settings.defaults.thinking.is_none());
            assert!(settings.defaults.tools.is_none());
            assert!(settings.defaults.harness.is_none());
            assert!(settings.defaults.workspace.is_none());
            assert!(settings.defaults.mcp.is_none());
            assert_eq!(settings.launch_env, defaults.launch_env);
            assert_eq!(settings.director, defaults.director);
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
    fn read_errors_keep_exact_path_qualified_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // Exercise a filesystem error without depending on permission bits.
        std::fs::create_dir(&path).unwrap();
        let error = std::fs::read_to_string(&path).unwrap_err();
        assert_eq!(
            read_settings(&path).unwrap_err(),
            format!("config {}: {error}", path.display())
        );
        std::fs::remove_dir(&path).unwrap();
        std::fs::write(&path, [0xff]).unwrap();
        let error = std::fs::read_to_string(&path).unwrap_err();
        assert_eq!(
            read_settings(&path).unwrap_err(),
            format!("config {}: {error}", path.display())
        );

        // TOML decoding fails before semantic validation, preserving its full
        // diagnostic (including line/column information).
        for text in [
            "not toml\n[defaults]\nthinking = 'turbo'",
            "[limits]\nmax_running = 0\n[defaults]\nthinking = 'turbo'",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = toml::from_str::<FileConfig>(text).err().unwrap();
            assert_eq!(
                read_settings(&path).unwrap_err(),
                format!("config {}: {error}", path.display())
            );
        }
    }

    #[test]
    fn semantic_errors_keep_exact_context_and_validation_order() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for (text, error) in [
            (
                "[defaults]\nthinking = 'turbo'\nharness = 'mystery'\n[launch.env]\nDEMI_CACHE_DIR = '/x'\n[director]\nexclude_tools = ['dispatch']",
                "defaults.thinking: invalid level `turbo`",
            ),
            (
                "[defaults]\nharness = 'mystery'\n[launch.env]\nDEMI_CACHE_DIR = '/x'\n[director]\nexclude_tools = ['dispatch']",
                "invalid harness `mystery` (expected pi, claude, or acp:<id>)",
            ),
            (
                "[launch.env]\nDEMI_CACHE_DIR = '/x'\n[director]\nexclude_tools = ['dispatch']",
                "launch.env: `DEMI_CACHE_DIR` is set by Demi and can't be configured",
            ),
            (
                "[director]\nexclude_tools = ['dispatch']",
                "director.exclude_tools: `dispatch` is one of Demi's own tools",
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                read_settings(&path).unwrap_err(),
                format!("config {}: {error}", path.display())
            );
        }
    }

    #[test]
    fn defaults_validate_thinking_but_defer_tool_validation_until_spawn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // Thinking is checked before parsing the harness, as before. Tools
        // remain verbatim, even mixtures that will be rejected at spawn.
        for harness in ["pi", "claude", "acp:test"] {
            for thinking in ["off", "minimal", "low", "medium", "high", "xhigh", "max"] {
                std::fs::write(
                    &path,
                    format!("[defaults]\nharness = '{harness}'\nthinking = '{thinking}'\ntools = [' read ', '', '+unknown']\n"),
                )
                .unwrap();
                let defaults = read_settings(&path).unwrap().defaults;
                assert_eq!(defaults.thinking.as_deref(), Some(thinking));
                assert_eq!(defaults.tools.unwrap(), [" read ", "", "+unknown"]);
            }
            for thinking in ["", "turbo", "High", " high", "high "] {
                std::fs::write(
                    &path,
                    format!("[defaults]\nharness = '{harness}'\nthinking = '{thinking}'\ntools = ['read', '+edit']\n"),
                )
                .unwrap();
                assert_eq!(
                    read_settings(&path).unwrap_err(),
                    format!(
                        "config {}: defaults.thinking: invalid level `{thinking}`",
                        path.display()
                    )
                );
            }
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
        assert_eq!(limits.max_depth, Some(4));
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
    fn director_names_are_optional_and_preserve_case_and_internal_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_settings(&path).unwrap().director.name, None);
        for name in ["Demi", "Demi the director", "Деми", "director"] {
            std::fs::write(&path, format!("[director]\nname = '{name}'\n")).unwrap();
            assert_eq!(
                read_settings(&path).unwrap().director.name.as_deref(),
                Some(name)
            );
        }
        for name in [
            "\"\"",
            "'  '",
            "' Demi'",
            "'Demi '",
            "\"Demi\\nworker\"",
            "\"Demi\\u001b\"",
            "17",
        ] {
            std::fs::write(&path, format!("[director]\nname = {name}\n")).unwrap();
            let error = read_settings(&path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
            if name == "17" {
                // Wrong-type diagnostics identify the location without
                // echoing any source/value from the configuration.
                assert!(error.contains("line 2, column 8"), "{error}");
                assert!(error.contains("expected a string"), "{error}");
            } else {
                assert!(error.contains("name"), "{error}");
            }
        }
    }

    #[test]
    fn director_exclude_tools_parse_and_refuse_demi_tools() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(read_settings(&path).unwrap().director, Director::default());
        std::fs::write(&path, "[director]\nexclude_tools = ['subagent']\n").unwrap();
        assert_eq!(
            read_settings(&path).unwrap().director.exclude_tools,
            ["subagent"]
        );
        for bad in [
            "[director]\nexclude_tools = ['dispatch']\n",
            "[director]\nexclude_tools = ['a,b']\n",
            "[director]\nexclude_tools = ['']\n",
            "[director]\ntools = 'read'\n",
            // Pi wildcards that would also remove Demi's tools.
            "[director]\nexclude_tools = ['*']\n",
            "[director]\nexclude_tools = ['d*']\n",
            "[director]\nexclude_tools = ['*swe*']\n",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(read_settings(&path).is_err(), "{bad}");
        }
        std::fs::write(&path, "[director]\nexclude_tools = ['sub*', 'mcp__*']\n").unwrap();
        assert_eq!(
            read_settings(&path).unwrap().director.exclude_tools,
            ["sub*", "mcp__*"]
        );
    }

    #[test]
    fn tool_patterns_match_as_pi_does() {
        assert!(tool_pattern_matches("dispatch", "dispatch"));
        assert!(!tool_pattern_matches("dispatch", "dispatcher"));
        assert!(tool_pattern_matches("*", "wait"));
        assert!(tool_pattern_matches("d*", "dispatch"));
        assert!(tool_pattern_matches("*ch", "dispatch"));
        assert!(tool_pattern_matches("d*s*h", "dispatch"));
        assert!(!tool_pattern_matches("a*a", "a"));
        assert!(!tool_pattern_matches("sub*", "dispatch"));
    }

    #[test]
    fn launch_env_templates_expand_per_repo() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(
            read_settings(&path).unwrap().launch_env,
            LaunchEnv::default()
        );
        let repo = dir.path().join("repo");
        let other = dir.path().join("other");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        // The repo entry names the repo through a `..` alias: matching is by
        // canonical path.
        let alias = dir.path().join("other/../repo");
        std::fs::write(
            &path,
            format!(
                "[launch.env]\nCARGO_TARGET_DIR = '{{cache}}/target'\nWHERE = 'ws={{workspace}}'\nPLAIN = 'a{{{{b}}}}c'\n\n[repos.\"{}\".env]\nCARGO_TARGET_DIR = '{{cache}}/repo-target'\nREPO_ONLY = '{{repo}}'\n",
                alias.display()
            ),
        )
        .unwrap();
        let env = read_settings(&path).unwrap().launch_env;
        let cache = dir.path().join("cache/ws/w1");
        let places = Places {
            cache: Some(cache.clone()),
            workspace: Some(dir.path().join("ws")),
            repo: Some(repo.clone()),
        };
        let resolved = env.resolve(&places);
        assert_eq!(
            resolved["CARGO_TARGET_DIR"],
            format!("{}/repo-target", cache.display())
        );
        assert_eq!(resolved["REPO_ONLY"], repo.display().to_string());
        assert_eq!(
            resolved["WHERE"],
            format!("ws={}", dir.path().join("ws").display())
        );
        assert_eq!(resolved["PLAIN"], "a{b}c");

        // Another repo gets only the global table; missing places omit.
        let resolved = env.resolve(&Places {
            cache: Some(cache.clone()),
            workspace: None,
            repo: Some(other.clone()),
        });
        assert_eq!(
            resolved.keys().map(String::as_str).collect::<Vec<_>>(),
            ["CARGO_TARGET_DIR", "PLAIN"]
        );
        assert_eq!(
            resolved["CARGO_TARGET_DIR"],
            format!("{}/target", cache.display())
        );
        let resolved = env.resolve(&Places::default());
        assert_eq!(
            resolved.keys().map(String::as_str).collect::<Vec<_>>(),
            ["PLAIN"]
        );

        for text in [
            "[launch.env]\nX = '{cach}'",
            "[launch.env]\nX = '{cache'",
            "[launch.env]\nX = 'a}b'",
            "[launch.env]\nDEMI_CACHE_DIR = '/x'",
            "[launch.env]\nPI_CODING_AGENT_DIR = '/x'",
            "[launch.env]\n'A=B' = '/x'",
            "[launch.env]\nX = 1",
            "[launch]\nunknown = 1",
            "[repos.'relative/path'.env]\nX = 'y'",
            "[repos.'/abs'.envs]\nX = 'y'",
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
        let defaults = read_settings(&path).unwrap().rate_limit;
        assert_eq!(
            defaults.patterns,
            ["429", "rate limit", "usage limit", "quota"]
        );

        std::fs::write(&path, "[rate_limit]\npatterns = ['Limit A', 'remaining']").unwrap();
        let configured = read_settings(&path).unwrap().rate_limit;
        assert_eq!(configured.patterns, ["Limit A", "remaining"]);

        std::fs::write(&path, "[rate_limit]\npattern = '429'").unwrap();
        let error = read_settings(&path).unwrap_err();
        assert!(error.contains("unknown configuration field"), "{error}");
        assert!(
            error.contains("line ") && error.contains(", column "),
            "{error}"
        );
    }
}
