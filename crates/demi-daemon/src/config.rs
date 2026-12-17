//! The currently supported subset of config.toml. Other sections are left
//! for their owning tickets; malformed TOML or supported values fail startup.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, McpSel};
use demi_protocol::{daemon::NotificationSettings, env};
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
    pub(crate) fn watching(path: PathBuf, limits: Limits) -> Self {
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
pub(crate) struct Settings {
    pub logs: Logs,
    pub limits: Limits,
    pub rate_limit: RateLimit,
    pub parking: Parking,
    pub notify: NotificationSettings,
    pub ntfy: Option<Ntfy>,
    pub defaults: Defaults,
    pub launch_env: LaunchEnv,
    pub director: Director,
    pub artifacts: Option<ArtifactsConfig>,
}

/// `[director]`: settings specific to director roots, not worker agents
/// (DESIGN §10).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
// Preserve the config diagnostic for a non-table director value.
#[serde(default, deny_unknown_fields, expecting = "struct RawDirector")]
pub struct Director {
    /// Explicit primary director name. Unset preserves the primary's name;
    /// a new primary defaults to `director`. Peer names are set at creation.
    pub name: Option<String>,
    /// Pi tools the director runs without (`--exclude-tools`), e.g. an
    /// in-process subagent tool so it delegates only through Demi.
    pub exclude_tools: Vec<String>,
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
    launch: RawEnvTable,
    repos: BTreeMap<String, RawEnvTable>,
    director: Director,
    artifacts: Option<ArtifactsConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArtifactsConfig {
    pub port: std::num::NonZeroU16,
    pub host: Option<String>,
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

pub use crate::push::{NTFY_PROGRAM, Ntfy};
pub use demi_adapters::pi::pi_command;

pub fn zmx_command(scope: demi_protocol::env::CommandEnv) -> Result<Vec<String>> {
    demi_protocol::env::command_override("DEMI_ZMX_COMMAND", "zmx", scope)
}

pub fn config_path() -> Result<PathBuf> {
    let xdg = Xdg::new().map_err(|e| format!("home directory: {e}"))?;
    Ok(xdg.config_dir().join("demi/config.toml"))
}

pub(crate) fn settings_from_env() -> Result<Settings> {
    read_settings(&config_path()?)
}

/// Client-only configuration: a single argv prefix implementing the tuicr CLI.
pub fn external_review_command() -> Result<Vec<String>> {
    let path = config_path()?;
    let missing = || "Set [review] command = [\"tuicr\"] in Demi's config.toml".to_owned();
    let text = std::fs::read_to_string(&path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            missing()
        } else {
            format!("read {}: {error}", path.display())
        }
    })?;
    review_command(&path, &text)?.ok_or_else(missing)
}

fn review_command(path: &Path, text: &str) -> Result<Option<Vec<String>>> {
    #[derive(Deserialize)]
    struct ClientConfig {
        review: Option<ReviewConfig>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ReviewConfig {
        command: Vec<String>,
    }

    let parsed: ClientConfig =
        toml::from_str(text).map_err(|error| config_parse_error(path, text, &error))?;
    let Some(review) = parsed.review else {
        return Ok(None);
    };
    if !demi_protocol::env::has_command_program(&review.command) {
        return Err("[review] command must name a nonempty executable".into());
    }
    Ok(Some(review.command))
}

pub struct OptionalCommands {
    pub ntfy_configured: Result<bool>,
    pub review: Result<Option<Vec<String>>>,
}

/// Inspect just the two features with optional external programs. Each uses
/// its normal config parsing, independent of unrelated settings.
pub fn optional_commands(path: &Path) -> Result<OptionalCommands> {
    #[derive(Deserialize)]
    struct NotifyConfig {
        #[serde(default)]
        notify: RawNotify,
    }

    // Don't read a directory, device or named pipe as configuration.
    let read = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => std::fs::read_to_string(path),
        Ok(_) => return Err("config is not a regular file".into()),
        Err(e) => Err(e),
    };
    match read {
        Ok(text) => Ok(OptionalCommands {
            ntfy_configured: toml::from_str::<NotifyConfig>(&text)
                .map(|parsed| parsed.notify.ntfy.is_some())
                .map_err(|_| "invalid notify config".into()),
            review: review_command(path, &text),
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(OptionalCommands {
            ntfy_configured: Ok(false),
            review: Ok(None),
        }),
        Err(_) => Err("could not read config".into()),
    }
}

pub fn logs_from_env() -> Result<Logs> {
    Ok(settings_from_env()?.logs)
}

pub(crate) fn read_settings(path: &Path) -> Result<Settings> {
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
    let director = validate_director(parsed.director).map_err(ctx(&context))?;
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
        artifacts: parsed.artifacts,
    })
}

/// TOML's Display/Debug include the source line, so report only a location
/// and `message()`. Field names are not secret; values can be (ntfy topics
/// are). Messages that quote a value (`invalid type/value: …`) keep only what
/// was expected, and an unknown key inside `[notify.ntfy]` is not echoed.
/// Startup and LiveLimits reload both go through this one formatter.
fn config_parse_error(path: &Path, text: &str, error: &toml::de::Error) -> String {
    let message = error.message();
    let shown = match ["invalid type:", "invalid value:"]
        .into_iter()
        .find(|prefix| message.starts_with(prefix))
    {
        Some(prefix) => match message.rsplit_once(", expected ") {
            Some((_, expected)) => format!("{prefix} expected {expected}"),
            None => format!("{prefix} (value omitted)"),
        },
        None if message.starts_with("unknown field") && inside_ntfy(text, error.span()) => {
            "unknown field in [notify.ntfy] (expected `server_url`, `topic`, `settled_active_grace_seconds` or `artifact_links`)".into()
        }
        None => message.lines().collect::<Vec<_>>().join("; "),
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
    format!("config {}: {location}{shown}", path.display())
}

/// Whether `span` lies inside the `[notify.ntfy]` table. Only called after a
/// decode error, so the lenient re-parse costs nothing in the normal path.
fn inside_ntfy(text: &str, span: Option<std::ops::Range<usize>>) -> bool {
    #[derive(Deserialize)]
    struct Root {
        notify: Option<Notify>,
    }
    #[derive(Deserialize)]
    struct Notify {
        ntfy: Option<toml::Spanned<toml::Value>>,
    }
    let ntfy = toml::from_str::<Root>(text)
        .ok()
        .and_then(|root| root.notify?.ntfy)
        .map(|ntfy| ntfy.span());
    matches!((span, ntfy), (Some(span), Some(ntfy)) if ntfy.contains(&span.start))
}

fn validate_director(director: Director) -> Result<Director> {
    if let Some(name) = &director.name
        && (name.trim().is_empty() || name.trim() != name || name.chars().any(char::is_control))
    {
        return Err("director.name: use a non-empty name without surrounding whitespace or control characters".into());
    }
    for name in &director.exclude_tools {
        if name.is_empty() || name.contains(',') || name.chars().any(char::is_whitespace) {
            return Err(format!(
                "director.exclude_tools: invalid tool name `{name}`"
            ));
        }
        // Pi treats `*` as a wildcard, so a pattern is refused when it would
        // remove one of Demi's own tools.
        if let Some(tool) = demi_adapters::pi::DEMI_BRIDGE_TOOL_NAMES
            .into_iter()
            .chain(demi_adapters::pi::DIRECTOR_BRIDGE_TOOL_NAMES)
            .find(|tool| tool_pattern_matches(name, tool))
        {
            return Err(if name == tool {
                format!("director.exclude_tools: `{name}` is one of Demi's own tools")
            } else {
                format!("director.exclude_tools: `{name}` would also remove Demi's `{tool}` tool")
            });
        }
    }
    Ok(director)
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
    let mcp = raw.mcp.map(|value| match value {
        RawMcp::Names(names) => McpSel::Names(names),
        RawMcp::Mode(value) => match value.as_str() {
            "inherit" => McpSel::Inherit,
            "none" => McpSel::None,
            _ => McpSel::Names(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ),
        },
    });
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
    /// `[launch] system_temp` selects whether to preserve the daemon's system
    /// temp variables instead of scoping them below each cache.
    system_temp: bool,
    /// Repository-specific temp choice overrides the global choice.
    repo_system_temp: Vec<(PathBuf, bool)>,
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

    fn missing_place(&self, places: &Places) -> Option<&'static str> {
        self.0.iter().find_map(|part| match part {
            EnvPart::Cache if places.cache.is_none() => Some("cache"),
            EnvPart::Workspace if places.workspace.is_none() => Some("workspace"),
            EnvPart::Repo if places.repo.is_none() => Some("repo"),
            _ => None,
        })
    }
}

const CARGO_TARGET_ALIASES: &[&str] = &[env::CARGO_TARGET_DIR, env::CARGO_BUILD_TARGET_DIR];
const TEMP_ALIASES: &[&str] = &[env::TMPDIR, env::TMP, env::TEMP];

impl LaunchEnv {
    /// The variables to set for a launch: `[launch] env`, then the matching
    /// `[repos."<path>"] env` (a repo entry wins by name). A repo entry
    /// matches when its path and `places.repo` canonicalize to the same
    /// directory. Cargo target aliases and temp aliases are normalized to a
    /// single validated path within the cache. Variables whose templates use
    /// a missing place are omitted (see [`LaunchEnv::skipped`]).
    pub fn resolve(&self, places: &Places) -> Result<BTreeMap<String, String>> {
        let system_temp = self.system_temp_for(places);
        let repo_system_temp = self.repo_system_temp(places) == Some(true);
        let mut templates = self.selected_templates(places);
        let mut resolved = BTreeMap::new();

        let target = resolve_path_aliases(
            &mut templates,
            CARGO_TARGET_ALIASES,
            places,
            "Cargo target (CARGO_TARGET_DIR/CARGO_BUILD_TARGET_DIR)",
            false,
        )?;
        let build_dir = resolve_path_aliases(
            &mut templates,
            &[env::CARGO_BUILD_BUILD_DIR],
            places,
            "Cargo build (CARGO_BUILD_BUILD_DIR)",
            false,
        )?;
        let temp = if repo_system_temp {
            for name in TEMP_ALIASES {
                templates.remove(*name);
            }
            None
        } else {
            resolve_path_aliases(
                &mut templates,
                TEMP_ALIASES,
                places,
                "temporary directory (TMPDIR/TMP/TEMP)",
                true,
            )?
        };

        for (name, template) in templates {
            if let Some(value) = template.expand(places) {
                resolved.insert(name, value);
            }
        }

        let target = if let Some(target) = target {
            Some(target)
        } else if let Some(cache) = places.cache.as_deref() {
            Some(validate_scoped_path(
                cache,
                &cache.join("target").to_string_lossy(),
                "Cargo target (CARGO_TARGET_DIR/CARGO_BUILD_TARGET_DIR)",
                false,
            )?)
        } else {
            None
        };
        if let Some(target) = target.as_ref() {
            resolved.insert(env::CARGO_TARGET_DIR.into(), target.clone());
            resolved.insert(env::CARGO_BUILD_TARGET_DIR.into(), target.clone());
        }
        if let Some(build_dir) = build_dir.or_else(|| target.clone()) {
            resolved.insert(env::CARGO_BUILD_BUILD_DIR.into(), build_dir);
        }

        let temp = if let Some(temp) = temp {
            Some(temp)
        } else if !system_temp {
            places
                .cache
                .as_deref()
                .map(|cache| {
                    validate_scoped_path(
                        cache,
                        &cache.join("tmp").to_string_lossy(),
                        "temporary directory (TMPDIR/TMP/TEMP)",
                        true,
                    )
                })
                .transpose()?
        } else {
            None
        };
        if let Some(temp) = temp {
            for name in TEMP_ALIASES {
                resolved.insert((*name).into(), temp.clone());
            }
        }
        Ok(resolved)
    }

    /// Variables whose templates use a place this launch lacks. A launch
    /// unsets them rather than inheriting the daemon's value.
    pub fn skipped(&self, places: &Places) -> Vec<String> {
        self.selected_templates(places)
            .into_iter()
            .filter_map(|(name, template)| template.expand(places).is_none().then_some(name))
            .collect()
    }

    /// Whether the selected global or repository setting opts out of scoped
    /// TMPDIR/TMP/TEMP. A repository opt-out overrides the global setting.
    pub fn system_temp_for(&self, places: &Places) -> bool {
        self.repo_system_temp(places).unwrap_or(self.system_temp)
    }

    fn repo_system_temp(&self, places: &Places) -> Option<bool> {
        let repo = places.repo.as_deref().map(canonicalize_or_keep)?;
        self.repo_system_temp
            .iter()
            .find(|(path, _)| canonicalize_or_keep(path) == repo)
            .map(|(_, system_temp)| *system_temp)
    }

    fn selected_templates<'a>(&'a self, places: &Places) -> BTreeMap<String, &'a EnvTemplate> {
        let repo = places.repo.as_deref().map(canonicalize_or_keep);
        let mut templates: BTreeMap<String, &EnvTemplate> = self
            .global
            .iter()
            .map(|(name, template)| (name.clone(), template))
            .collect();
        if let Some(repo) = &repo {
            for (path, env) in &self.repos {
                if &canonicalize_or_keep(path) == repo {
                    templates.extend(env.iter().map(|(name, template)| (name.clone(), template)));
                }
            }
        }
        templates
    }
}

fn resolve_path_aliases(
    templates: &mut BTreeMap<String, &EnvTemplate>,
    aliases: &[&str],
    places: &Places,
    description: &str,
    require_existing: bool,
) -> Result<Option<String>> {
    let selected = aliases.iter().find_map(|name| templates.remove(*name));
    for name in aliases {
        templates.remove(*name);
    }
    let Some(selected) = selected else {
        return Ok(None);
    };
    let Some(value) = selected.expand(places) else {
        if places.cache.is_some() {
            let key = aliases.join("/");
            let missing = selected.missing_place(places).unwrap_or("unknown");
            return Err(format!(
                "{key}: protected path template needs {{{missing}}}, which is unavailable for this cache scope; remove the template or use an available place"
            ));
        }
        // Directors and other no-scope launches deliberately ignore
        // cache-derived protected templates and remove inherited Cargo paths.
        return Ok(None);
    };
    let Some(cache) = places.cache.as_deref() else {
        return Err(format!(
            "{description} override requires a Demi cache scope"
        ));
    };
    validate_scoped_path(cache, &value, description, require_existing).map(Some)
}

/// Validate an explicit or default protected directory. The cache root is
/// lifecycle-owned; reject paths outside it, parent traversal, and symlinks
/// beneath it so cache cleanup cannot follow an owner-selected escape.
fn validate_scoped_path(
    cache: &Path,
    value: &str,
    description: &str,
    require_existing: bool,
) -> Result<String> {
    let cache_metadata = std::fs::symlink_metadata(cache)
        .map_err(|error| format!("{description}: cannot inspect cache scope: {error}"))?;
    if cache_metadata.file_type().is_symlink() || !cache_metadata.is_dir() {
        return Err(format!(
            "{description}: cache scope is not a real directory"
        ));
    }
    let scope_device = cache_metadata.dev();
    let root = std::fs::canonicalize(cache)
        .map_err(|error| format!("{description}: cannot resolve cache scope: {error}"))?;
    let path = PathBuf::from(value);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(format!(
            "{description}: protected path must be absolute and contain no `..`"
        ));
    }
    let relative = path
        .strip_prefix(cache)
        .or_else(|_| path.strip_prefix(&root))
        .map_err(|_| {
            format!("{description} override `{value}` must be inside the Demi cache scope")
        })?;
    if relative.as_os_str().is_empty() {
        return Err(format!(
            "{description}: protected path must be below, not equal to, the cache scope"
        ));
    }

    // Check each existing component with lstat semantics. Missing suffixes are
    // allowed; the lifecycle owns their parent and creates the fixed scratch
    // and tmp leaves without following links.
    let mut current = root.clone();
    let mut exists = true;
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else {
            return Err(format!("{description}: invalid protected path component"));
        };
        current.push(name);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.dev() != scope_device => {
                return Err(format!(
                    "{description}: protected path crosses a filesystem boundary"
                ));
            }
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(format!("{description}: protected path contains a symlink"));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(format!(
                    "{description}: protected path component is not a directory"
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                exists = false;
                break;
            }
            Err(error) => {
                return Err(format!(
                    "{description}: cannot inspect protected path: {error}"
                ));
            }
        }
    }
    if require_existing && !exists {
        return Err(format!(
            "{description}: protected directory must already exist"
        ));
    }
    if require_existing {
        let metadata = std::fs::symlink_metadata(root.join(relative)).map_err(|error| {
            format!("{description}: cannot inspect protected directory: {error}")
        })?;
        if metadata.uid() != nix::unistd::getuid().as_raw() || metadata.mode() & 0o077 != 0 {
            return Err(format!(
                "{description}: protected directory must be owned by the current user and mode 0700"
            ));
        }
    }
    Ok(root.join(relative).to_string_lossy().into_owned())
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RawEnvTable {
    env: BTreeMap<String, String>,
    /// Owner opt-out from per-scope TMPDIR/TMP/TEMP. A repository setting
    /// takes precedence over the global choice; `None` inherits globally.
    system_temp: Option<bool>,
}

fn parse_env_table(
    table: &str,
    raw: BTreeMap<String, String>,
    system_temp: Option<bool>,
) -> Result<BTreeMap<String, EnvTemplate>> {
    let parsed: BTreeMap<String, EnvTemplate> = raw
        .into_iter()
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
        .collect::<Result<_>>()?;

    for (aliases, description) in [
        (CARGO_TARGET_ALIASES, "Cargo target aliases"),
        (TEMP_ALIASES, "temporary-directory aliases"),
    ] {
        let mut selected = aliases.iter().filter_map(|name| parsed.get(*name));
        if let Some(first) = selected.next()
            && selected.any(|template| template != first)
        {
            return Err(format!(
                "{table}: conflicting values for {description}; set one alias or use identical templates"
            ));
        }
    }
    if system_temp == Some(true) && TEMP_ALIASES.iter().any(|name| parsed.contains_key(*name)) {
        return Err(format!(
            "{table}: system_temp = true cannot be combined with an explicit TMPDIR, TMP, or TEMP"
        ));
    }
    let mut parsed = parsed;
    normalize_alias_group(&mut parsed, CARGO_TARGET_ALIASES, env::CARGO_TARGET_DIR);
    normalize_alias_group(&mut parsed, TEMP_ALIASES, env::TMPDIR);
    Ok(parsed)
}

fn normalize_alias_group(
    env: &mut BTreeMap<String, EnvTemplate>,
    aliases: &[&str],
    canonical: &str,
) {
    let selected = aliases.iter().find_map(|name| env.remove(*name));
    for name in aliases {
        env.remove(*name);
    }
    if let Some(template) = selected {
        env.insert(canonical.into(), template);
    }
}

fn parse_launch_env(
    launch: RawEnvTable,
    repos: BTreeMap<String, RawEnvTable>,
) -> Result<LaunchEnv> {
    let RawEnvTable {
        env: global_raw,
        system_temp,
    } = launch;
    let global = parse_env_table("launch.env", global_raw, system_temp)?;
    let mut parsed_repos = Vec::new();
    let mut repo_system_temp = Vec::new();
    for (path, repo) in repos {
        let table = format!("repos.\"{path}\".env");
        let path = PathBuf::from(&path);
        if !path.is_absolute() {
            return Err(format!("{table}: repository path must be absolute"));
        }
        if let Some(system_temp) = repo.system_temp {
            repo_system_temp.push((path.clone(), system_temp));
        }
        parsed_repos.push((path, parse_env_table(&table, repo.env, repo.system_temp)?));
    }
    Ok(LaunchEnv {
        global,
        repos: parsed_repos,
        system_temp: system_temp.unwrap_or(false),
        repo_system_temp,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn artifacts_only_accept_a_nonzero_port() {
        let port = |text: &str| {
            toml::from_str::<FileConfig>(text).map(|c| c.artifacts.map(|a| a.port.get()))
        };
        assert_eq!(port("").unwrap(), None);
        assert_eq!(port("[artifacts]\nport = 4873").unwrap(), Some(4873));
        for table in [
            "[artifacts]",
            "[artifacts]\nport = 0",
            "[artifacts]\nport = 65536",
            "[artifacts]\nport = 4873\naddress = '0.0.0.0'",
        ] {
            assert!(port(table).is_err(), "accepted {table}");
        }
    }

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
                "[logs]\nretention_days = 7\n[limits]\nmax_depth = 255",
                7,
                Some(255),
            ),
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
            "[logs]\nretention_day = 7",
            "[defaults]\nthinking = 'turbo'",
            "[limits]\nmax_running = 0",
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

        // TOML decoding fails before semantic validation. Its message and
        // line/column survive; a value it quotes does not.
        for (text, diagnostic) in [
            (
                "not toml\n[defaults]\nthinking = 'turbo'",
                "line 1, column 5: expected `.`, `=`",
            ),
            (
                "[limits]\nmax_running = 0\n[defaults]\nthinking = 'turbo'",
                "line 2, column 15: invalid value: expected a nonzero u32",
            ),
            (
                "[rate_limit]\npattern = '429'",
                "line 2, column 1: unknown field `pattern`, expected `patterns`",
            ),
            (
                "[notify]\ndesktop = 'yes'",
                "line 2, column 11: invalid type: expected a boolean",
            ),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(
                read_settings(&path).unwrap_err(),
                format!("config {}: {diagnostic}", path.display())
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
        std::fs::write(&path, "director = 17").unwrap();
        let error = read_settings(&path).unwrap_err();
        assert!(error.ends_with("expected struct RawDirector"), "{error}");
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
            "[director]\nexclude_tools = ['prior_sessions']\n",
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
                "[launch.env]\nCARGO_TARGET_DIR = '{{cache}}/target'\nTMPDIR = '{{cache}}/tmp'\nWHERE = 'ws={{workspace}}'\nPLAIN = 'a{{{{b}}}}c'\n\n[repos.\"{}\".env]\nCARGO_BUILD_TARGET_DIR = '{{cache}}/repo-target'\nTEMP = '{{cache}}/repo-tmp'\nREPO_ONLY = '{{repo}}'\n",
                alias.display()
            ),
        )
        .unwrap();
        let env = read_settings(&path).unwrap().launch_env;
        let cache = dir.path().join("cache/scopes/v1/workspace/w1");
        crate::util::private_dirs(&cache).unwrap();
        crate::util::private_dirs(&cache.join("tmp")).unwrap();
        crate::util::private_dirs(&cache.join("repo-tmp")).unwrap();
        let canonical_cache = cache.canonicalize().unwrap();
        let places = Places {
            cache: Some(cache.clone()),
            workspace: Some(dir.path().join("ws")),
            repo: Some(repo.clone()),
        };
        let resolved = env.resolve(&places).unwrap();
        assert_eq!(
            resolved[env::CARGO_TARGET_DIR],
            format!("{}/repo-target", canonical_cache.display())
        );
        assert_eq!(
            resolved[env::CARGO_BUILD_TARGET_DIR],
            format!("{}/repo-target", canonical_cache.display())
        );
        assert_eq!(
            resolved[env::CARGO_BUILD_BUILD_DIR],
            format!("{}/repo-target", canonical_cache.display())
        );
        for name in TEMP_ALIASES {
            assert_eq!(
                resolved[*name],
                canonical_cache.join("repo-tmp").display().to_string()
            );
        }
        assert_eq!(resolved["REPO_ONLY"], repo.display().to_string());
        assert_eq!(
            resolved["WHERE"],
            format!("ws={}", dir.path().join("ws").display())
        );
        assert_eq!(resolved["PLAIN"], "a{b}c");

        // Another repo gets only the global table; missing places omit.
        let resolved = env
            .resolve(&Places {
                cache: Some(cache.clone()),
                workspace: None,
                repo: Some(other.clone()),
            })
            .unwrap();
        assert_eq!(
            resolved.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "CARGO_BUILD_BUILD_DIR",
                "CARGO_BUILD_TARGET_DIR",
                "CARGO_TARGET_DIR",
                "PLAIN",
                "TEMP",
                "TMP",
                "TMPDIR",
            ]
        );
        assert_eq!(
            resolved[env::CARGO_TARGET_DIR],
            format!("{}/target", canonical_cache.display())
        );
        assert_eq!(
            resolved[env::CARGO_BUILD_BUILD_DIR],
            format!("{}/target", canonical_cache.display())
        );
        let resolved = env.resolve(&Places::default()).unwrap();
        assert_eq!(
            resolved.keys().map(String::as_str).collect::<Vec<_>>(),
            ["PLAIN"]
        );

        for text in [
            "[launch.env]\nX = '{cach}'",
            "[launch.env]\nDEMI_CACHE_DIR = '/x'",
            "[launch.env]\nX = 1",
            "[launch.env]\nCARGO_TARGET_DIR = '{cache}/a'\nCARGO_BUILD_TARGET_DIR = '{cache}/b'",
            "[launch.env]\nTMPDIR = '{cache}/a'\nTEMP = '{cache}/b'",
            "[launch]\nsystem_temp = true\n[launch.env]\nTMPDIR = '{cache}/tmp'",
            "[repos.'relative/path'.env]\nX = 'y'",
        ] {
            std::fs::write(&path, text).unwrap();
            let error = read_settings(&path).unwrap_err();
            assert!(error.contains(&path.display().to_string()), "{error}");
        }
    }

    #[test]
    fn protected_env_paths_are_scoped_and_owner_temp_opt_out_is_explicit() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.toml");
        let cache = dir.path().join("cache");
        crate::util::private_dirs(&cache).unwrap();
        crate::util::private_dirs(&cache.join("tmp")).unwrap();
        crate::util::private_dirs(&cache.join("custom-tmp")).unwrap();
        let canonical_cache = cache.canonicalize().unwrap();

        std::fs::write(
            &config,
            "[launch.env]\nCARGO_BUILD_BUILD_DIR = '{cache}/separate-build'\nTMPDIR = '{cache}/custom-tmp'\n",
        )
        .unwrap();
        let settings = read_settings(&config).unwrap();
        let resolved = settings
            .launch_env
            .resolve(&Places {
                cache: Some(cache.clone()),
                ..Places::default()
            })
            .unwrap();
        assert_eq!(
            resolved[env::CARGO_TARGET_DIR],
            canonical_cache.join("target").display().to_string()
        );
        assert_eq!(
            resolved[env::CARGO_BUILD_TARGET_DIR],
            resolved[env::CARGO_TARGET_DIR]
        );
        assert_eq!(
            resolved[env::CARGO_BUILD_BUILD_DIR],
            canonical_cache.join("separate-build").display().to_string()
        );
        for name in TEMP_ALIASES {
            assert_eq!(
                resolved[*name],
                canonical_cache.join("custom-tmp").display().to_string()
            );
        }

        std::fs::write(
            &config,
            "[launch]\nsystem_temp = true\n[launch.env]\nX = 'ordinary'\n",
        )
        .unwrap();
        let settings = read_settings(&config).unwrap();
        let resolved = settings
            .launch_env
            .resolve(&Places {
                cache: Some(cache.clone()),
                ..Places::default()
            })
            .unwrap();
        assert!(
            TEMP_ALIASES
                .iter()
                .all(|name| !resolved.contains_key(*name))
        );
        assert_eq!(resolved["X"], "ordinary");

        let repo = dir.path().join("repo");
        std::fs::create_dir(&repo).unwrap();
        std::fs::write(
            &config,
            format!(
                "[launch]\nsystem_temp = true\n[repos.\"{}\"]\nsystem_temp = false\n",
                repo.display()
            ),
        )
        .unwrap();
        let settings = read_settings(&config).unwrap();
        let scoped = settings
            .launch_env
            .resolve(&Places {
                cache: Some(cache.clone()),
                repo: Some(repo),
                ..Places::default()
            })
            .unwrap();
        for name in TEMP_ALIASES {
            assert_eq!(
                scoped[*name],
                canonical_cache.join("tmp").display().to_string()
            );
        }

        std::fs::write(
            &config,
            "[launch.env]\nCARGO_BUILD_TARGET_DIR = '{workspace}/target'\n",
        )
        .unwrap();
        let settings = read_settings(&config).unwrap();
        let error = settings
            .launch_env
            .resolve(&Places {
                cache: Some(cache.clone()),
                ..Places::default()
            })
            .unwrap_err();
        assert!(error.contains("CARGO_TARGET_DIR/CARGO_BUILD_TARGET_DIR"));
        assert!(error.contains("workspace"));
        assert!(
            settings
                .launch_env
                .resolve(&Places::default())
                .unwrap()
                .is_empty()
        );

        std::fs::write(&config, "[launch.env]\nTMPDIR = '/tmp'\n").unwrap();
        let settings = read_settings(&config).unwrap();
        assert!(
            settings
                .launch_env
                .resolve(&Places {
                    cache: Some(cache.clone()),
                    ..Places::default()
                })
                .unwrap_err()
                .contains("inside the Demi cache scope")
        );

        let outside = dir.path().join("outside");
        crate::util::private_dirs(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, cache.join("tmp-link")).unwrap();
        std::fs::write(&config, "[launch.env]\nTEMP = '{cache}/tmp-link'\n").unwrap();
        let settings = read_settings(&config).unwrap();
        assert!(
            settings
                .launch_env
                .resolve(&Places {
                    cache: Some(cache.clone()),
                    ..Places::default()
                })
                .unwrap_err()
                .contains("symlink")
        );

        std::fs::write(&config, "[launch.env]\nTEMP = '{cache}/not-created'\n").unwrap();
        let settings = read_settings(&config).unwrap();
        assert!(
            settings
                .launch_env
                .resolve(&Places {
                    cache: Some(cache),
                    ..Places::default()
                })
                .unwrap_err()
                .contains("must already exist")
        );
    }
}
