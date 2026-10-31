//! Pi agent profiles from `<PI_CODING_AGENT_DIR>/agents/*.md` (DESIGN §10).
//!
//! Pi profile frontmatter is YAML. Demi intentionally reads only the small
//! scalar/list subset used by profiles; unknown keys (including later Demi
//! capabilities) are ignored rather than becoming launch behavior.

use std::path::{Path, PathBuf};

use demi_protocol::agent::{HarnessId, McpSel};
use demi_protocol::profile::{ProfileError, ProfileSummary, ProfileWorkspace, ProfilesList};
use etcetera::base_strategy::{BaseStrategy, Xdg};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedProfile {
    pub summary: ProfileSummary,
    /// Markdown after the closing frontmatter delimiter.
    pub system_prompt: String,
}

#[derive(Debug, Clone)]
pub struct ProfileStore {
    directory: PathBuf,
}

/// Pi's agent directory, resolved like Pi 1.4's `getAgentDir()`.
pub fn agent_dir_from_env() -> Result<PathBuf, String> {
    let home = || {
        Xdg::new()
            .map(|xdg| xdg.home_dir().to_owned())
            .map_err(|error| format!("Pi agent directory: {error}"))
    };
    let cwd = || std::env::current_dir().map_err(|error| format!("Pi agent directory: {error}"));
    resolve_agent_dir(std::env::var_os("PI_CODING_AGENT_DIR"), home, cwd)
}

/// Pi 1.4 (`config.js` `getAgentDir` → `utils/paths.js` `normalizePath`):
/// an unset or empty `PI_CODING_AGENT_DIR` means `~/.pi/agent`; exactly `~`
/// is HOME and a leading `~/` is joined to HOME (`~user` is not expanded);
/// a `file://` URL becomes its path; anything else is used as given. Pi
/// resolves a remaining relative path against its own process cwd. Demi
/// anchors it once to the daemon's cwd and passes the absolute result to
/// every launch, so profiles, the MCP catalog and the child Pi share a root.
fn resolve_agent_dir(
    value: Option<std::ffi::OsString>,
    home: impl FnOnce() -> Result<PathBuf, String>,
    cwd: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Ok(home()?.join(".pi/agent"));
    };
    let bytes = value.as_bytes();
    let path = if bytes == b"~" {
        home()?
    } else if let Some(rest) = bytes.strip_prefix(b"~/") {
        home()?.join(std::ffi::OsStr::from_bytes(rest))
    } else if let Some(url) = bytes.strip_prefix(b"file://") {
        PathBuf::from(std::ffi::OsString::from_vec(
            file_url_path(url).ok_or_else(|| {
                format!(
                    "Pi agent directory: unsupported file URL in PI_CODING_AGENT_DIR: {}",
                    value.to_string_lossy()
                )
            })?,
        ))
    } else {
        PathBuf::from(value)
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(cwd()?.join(path))
    }
}

/// The path of a local `file://` URL (after the scheme), percent-decoded as
/// Node's `fileURLToPath` does on POSIX: the host must be empty or
/// `localhost`, and an encoded `/` is refused.
fn file_url_path(rest: &[u8]) -> Option<Vec<u8>> {
    let path = rest
        .strip_prefix(b"localhost")
        .filter(|path| path.starts_with(b"/"))
        .unwrap_or(rest);
    if !path.starts_with(b"/") {
        return None;
    }
    let path = path
        .split(|byte| *byte == b'?' || *byte == b'#')
        .next()
        .unwrap_or_default();
    let mut decoded = Vec::with_capacity(path.len());
    let mut index = 0;
    while index < path.len() {
        if path[index] == b'%' {
            let hex = std::str::from_utf8(path.get(index + 1..index + 3)?).ok()?;
            let byte = u8::from_str_radix(hex, 16).ok()?;
            if byte == b'/' {
                return None;
            }
            decoded.push(byte);
            index += 3;
        } else {
            decoded.push(path[index]);
            index += 1;
        }
    }
    Some(decoded)
}

impl ProfileStore {
    pub fn new(directory: PathBuf) -> Self {
        Self { directory }
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Missing profile directories are empty. File and parse errors are
    /// reported in the list and do not prevent other profiles from loading.
    pub fn list(&self) -> ProfilesList {
        let entries = match std::fs::read_dir(&self.directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ProfilesList::default();
            }
            Err(error) => {
                return ProfilesList {
                    profiles: Vec::new(),
                    errors: vec![ProfileError {
                        source: self.directory.clone(),
                        message: error.to_string(),
                    }],
                };
            }
        };
        let mut paths = Vec::new();
        let mut errors = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) if entry.path().extension().is_some_and(|ext| ext == "md") => {
                    paths.push(entry.path());
                }
                Ok(_) => {}
                Err(error) => errors.push(ProfileError {
                    source: self.directory.clone(),
                    message: error.to_string(),
                }),
            }
        }
        paths.sort();
        let mut profiles = Vec::new();
        for path in paths {
            match std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| parse_profile(&path, &text))
            {
                Ok(profile) => profiles.push(profile.summary),
                Err(message) => errors.push(ProfileError {
                    source: path,
                    message,
                }),
            }
        }
        ProfilesList { profiles, errors }
    }

    /// Resolve one frontmatter name. Duplicate names are an explicit error;
    /// a malformed sibling does not hide a valid profile.
    pub fn get(&self, name: &str) -> Result<LoadedProfile, String> {
        let entries = std::fs::read_dir(&self.directory).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                format!("no profile named {name}")
            } else {
                format!("profiles {}: {error}", self.directory.display())
            }
        })?;
        let mut matches = Vec::new();
        let mut invalid = Vec::new();
        for entry in entries {
            let entry =
                entry.map_err(|error| format!("profiles {}: {error}", self.directory.display()))?;
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "md") {
                continue;
            }
            let parsed = std::fs::read_to_string(&path)
                .map_err(|error| error.to_string())
                .and_then(|text| parse_profile(&path, &text));
            match parsed {
                Ok(profile) if profile.summary.name == name => matches.push(profile),
                Ok(_) => {}
                Err(error) => invalid.push(format!("{}: {error}", path.display())),
            }
        }
        match matches.len() {
            0 if invalid.is_empty() => Err(format!("no profile named {name}")),
            0 => Err(format!(
                "no valid profile named {name}; invalid profile file(s): {}",
                invalid.join("; ")
            )),
            1 => Ok(matches.pop().expect("matched one profile")),
            count => Err(format!(
                "profile {name} is ambiguous ({count} files define it)"
            )),
        }
    }
}

/// Parse a Pi profile file. Unknown frontmatter keys are ignored. The parser
/// accepts plain/quoted scalars, flow lists, and indented block lists for the
/// profile's string-list fields.
pub fn parse_profile(path: &Path, text: &str) -> Result<LoadedProfile, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().is_none_or(|line| line.trim() != "---") {
        return Err("missing opening YAML frontmatter delimiter (`---`)".into());
    }
    let end = lines
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(i, line)| matches!(line.trim(), "---" | "...").then_some(i))
        .ok_or_else(|| "missing closing YAML frontmatter delimiter".to_owned())?;

    let mut fields = std::collections::BTreeMap::<String, YamlValue>::new();
    let mut pending: Option<String> = None;
    for (index, raw) in lines[1..end].iter().enumerate() {
        let line_number = index + 2;
        let uncommented = strip_comment(raw).trim_end();
        if uncommented.trim().is_empty() {
            continue;
        }
        let indent = uncommented.len() - uncommented.trim_start_matches(' ').len();
        if uncommented.starts_with('\t') || uncommented[..indent].contains('\t') {
            return Err(format!(
                "line {line_number}: tabs are not supported in frontmatter"
            ));
        }
        let content = uncommented.trim();
        if indent > 0 {
            if let Some(value) = content.strip_prefix("-") {
                if let Some(key) = pending.as_deref() {
                    if is_known(key) {
                        let YamlValue::Sequence(values) = fields
                            .get_mut(key)
                            .expect("pending field was inserted as a sequence")
                        else {
                            return Err(format!("line {line_number}: expected a list item"));
                        };
                        values.push(
                            parse_scalar(value.trim())
                                .map_err(|e| format!("line {line_number}: {e}"))?,
                        );
                    }
                } else if pending.is_none() {
                    return Err(format!("line {line_number}: list item without a key"));
                }
            } else if pending.as_deref().is_some_and(is_known) {
                return Err(format!("line {line_number}: expected a list item"));
            }
            continue;
        }
        pending = None;
        let (key, raw_value) = content
            .split_once(':')
            .ok_or_else(|| format!("line {line_number}: expected `key: value`"))?;
        let key = key.trim();
        if key.is_empty() || key.chars().any(char::is_whitespace) {
            return Err(format!("line {line_number}: invalid frontmatter key"));
        }
        if !is_known(key) {
            if raw_value.trim().is_empty() {
                pending = Some(key.to_owned());
            }
            continue;
        }
        if fields.contains_key(key) {
            return Err(format!("line {line_number}: duplicate `{key}` key"));
        }
        let raw_value = raw_value.trim();
        if raw_value.is_empty() {
            fields.insert(key.to_owned(), YamlValue::Sequence(Vec::new()));
            pending = Some(key.to_owned());
        } else {
            fields.insert(
                key.to_owned(),
                parse_value(raw_value).map_err(|e| format!("line {line_number}: {e}"))?,
            );
        }
    }

    let mut take_scalar = |key: &str| -> Result<Option<String>, String> {
        match fields.remove(key) {
            None => Ok(None),
            Some(YamlValue::Scalar(value)) => {
                let value = value.trim().to_owned();
                if value.is_empty() {
                    Err(format!("`{key}` must not be empty"))
                } else {
                    Ok(Some(value))
                }
            }
            Some(YamlValue::Sequence(_)) => Err(format!("`{key}` must be a string")),
        }
    };
    let name = take_scalar("name")?.ok_or("missing required `name` key")?;
    let description = take_scalar("description")?;
    let model = take_scalar("model")?;
    let thinking = take_scalar("thinking")?;
    if let Some(value) = thinking.as_deref()
        && !matches!(
            value,
            "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
        )
    {
        return Err(format!("invalid thinking level `{value}`"));
    }
    let harness = take_scalar("harness")?
        .map(|value| parse_harness(&value))
        .transpose()?;
    let workspace = take_scalar("workspace")?
        .map(|value| match value.as_str() {
            "isolated" => Ok(ProfileWorkspace::Isolated),
            "shared" => Ok(ProfileWorkspace::Shared),
            "inherit" => Ok(ProfileWorkspace::Inherit),
            _ => Err(format!(
                "invalid workspace `{value}` (expected isolated, shared, or inherit)"
            )),
        })
        .transpose()?;
    let tools = take_string_list(&mut fields, "tools")?;
    let mcp = take_mcp(&mut fields)?;

    let body = lines[end + 1..].join("\n").trim().to_owned();
    Ok(LoadedProfile {
        summary: ProfileSummary {
            name,
            description,
            source: path.to_owned(),
            model,
            thinking,
            tools,
            harness,
            workspace,
            mcp,
        },
        system_prompt: body,
    })
}

fn is_known(key: &str) -> bool {
    matches!(
        key,
        "name" | "description" | "model" | "thinking" | "tools" | "harness" | "workspace" | "mcp"
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum YamlValue {
    Scalar(String),
    Sequence(Vec<String>),
}

fn parse_value(value: &str) -> Result<YamlValue, String> {
    if value.starts_with('[') {
        let Some(contents) = value
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
        else {
            return Err("unterminated flow list".into());
        };
        return split_flow(contents).map(YamlValue::Sequence);
    }
    if value.starts_with('{') || value.starts_with('|') || value.starts_with('>') {
        return Err("unsupported value syntax".into());
    }
    parse_scalar(value).map(YamlValue::Scalar)
}

fn parse_scalar(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || matches!(value, "null" | "Null" | "NULL" | "~") {
        return Err("expected a non-empty string".into());
    }
    if let Some(inner) = value.strip_prefix('\'') {
        let Some(inner) = inner.strip_suffix('\'') else {
            return Err("unterminated single-quoted string".into());
        };
        return Ok(inner.replace("''", "'"));
    }
    if value.starts_with('"') {
        return serde_json::from_str::<String>(value)
            .map_err(|error| format!("invalid quoted string: {error}"));
    }
    if let Some(kind) = yaml_core_non_string(value) {
        return Err(format!(
            "expected a string, found YAML {kind} `{value}` (quote it to use it as a string)"
        ));
    }
    Ok(value.to_owned())
}

/// Plain scalars that a YAML 1.2 core-schema parser (Pi's `yaml` package,
/// used by `parseFrontmatter`) resolves to a boolean or number rather than a
/// string. Quoted forms remain strings.
fn yaml_core_non_string(value: &str) -> Option<&'static str> {
    if matches!(
        value,
        "true" | "True" | "TRUE" | "false" | "False" | "FALSE"
    ) {
        return Some("boolean");
    }
    let digits = |s: &str, radix: u32| !s.is_empty() && s.chars().all(|c| c.is_digit(radix));
    if let Some(octal) = value.strip_prefix("0o")
        && digits(octal, 8)
    {
        return Some("number");
    }
    if let Some(hex) = value.strip_prefix("0x")
        && digits(hex, 16)
    {
        return Some("number");
    }
    if matches!(value, ".nan" | ".NaN" | ".NAN") {
        return Some("number");
    }
    let unsigned = value.strip_prefix(['-', '+']).unwrap_or(value);
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        return Some("number");
    }
    // [0-9]+ | [0-9]+.[0-9]* | .[0-9]+, optionally followed by [eE][-+]?[0-9]+
    let (mantissa, exponent) = match unsigned.find(['e', 'E']) {
        Some(index) => (&unsigned[..index], Some(&unsigned[index + 1..])),
        None => (unsigned, None),
    };
    let mantissa_ok = match mantissa.split_once('.') {
        None => digits(mantissa, 10),
        Some((whole, fraction)) => {
            (digits(whole, 10) && (fraction.is_empty() || digits(fraction, 10)))
                || (whole.is_empty() && digits(fraction, 10))
        }
    };
    let exponent_ok = exponent
        .is_none_or(|exponent| digits(exponent.strip_prefix(['-', '+']).unwrap_or(exponent), 10));
    (mantissa_ok && exponent_ok).then_some("number")
}

fn split_flow(value: &str) -> Result<Vec<String>, String> {
    if value.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut values = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let chars: Vec<(usize, char)> = value.char_indices().collect();
    let mut i = 0;
    while i < chars.len() {
        let (byte, ch) = chars[i];
        match (quote, ch) {
            (Some('\''), '\'') if chars.get(i + 1).is_some_and(|(_, c)| *c == '\'') => i += 1,
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, ',') => {
                values.push(parse_scalar(value[start..byte].trim())?);
                start = byte + ch.len_utf8();
            }
            _ => {}
        }
        i += 1;
    }
    if quote.is_some() {
        return Err("unterminated quoted item in flow list".into());
    }
    values.push(parse_scalar(value[start..].trim())?);
    Ok(values)
}

fn strip_comment(line: &str) -> &str {
    let mut quote = None;
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (i, (byte, ch)) in chars.iter().copied().enumerate() {
        match (quote, ch) {
            (Some('\''), '\'') if chars.get(i + 1).is_some_and(|(_, c)| *c == '\'') => {}
            (Some(q), c) if q == c => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, '#') if byte == 0 || line[..byte].ends_with(char::is_whitespace) => {
                return &line[..byte];
            }
            _ => {}
        }
    }
    line
}

fn take_string_list(
    fields: &mut std::collections::BTreeMap<String, YamlValue>,
    key: &str,
) -> Result<Option<Vec<String>>, String> {
    match fields.remove(key) {
        None => Ok(None),
        Some(YamlValue::Sequence(values)) => Ok(Some(values)),
        Some(YamlValue::Scalar(value)) => Ok(Some(
            value
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
        )),
    }
}

fn take_mcp(
    fields: &mut std::collections::BTreeMap<String, YamlValue>,
) -> Result<Option<McpSel>, String> {
    match fields.remove("mcp") {
        None => Ok(None),
        Some(YamlValue::Sequence(names)) => Ok(Some(McpSel::Names(names))),
        Some(YamlValue::Scalar(value)) => match value.as_str() {
            "inherit" => Ok(Some(McpSel::Inherit)),
            "none" => Ok(Some(McpSel::None)),
            names => Ok(Some(McpSel::Names(
                names
                    .split(',')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect(),
            ))),
        },
    }
}

pub fn validate_tool_selection(value: &str) -> Result<(), String> {
    let names: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    let has_modifier = names
        .iter()
        .any(|name| name.starts_with('+') || name.starts_with('-'));
    let has_plain = names
        .iter()
        .any(|name| !name.starts_with('+') && !name.starts_with('-'));
    if has_modifier && has_plain {
        return Err("Pi --tools cannot mix a plain allowlist with +name/-name modifiers".into());
    }
    Ok(())
}

pub fn parse_harness(value: &str) -> Result<HarnessId, String> {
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
    use serde_json::json;

    #[test]
    fn parses_supported_frontmatter_and_keeps_body() {
        let path = Path::new("implementer.md");
        let profile = parse_profile(
            path,
            "---\nname: implementer\ndescription: 'Writes code: safely'\nmodel: anthropic/claude-sonnet-4-6\nthinking: medium\ntools: [read, edit, 'custom tool']\nharness: pi\nworkspace: isolated\nmcp: [linear, github]\nunknown:\n  nested: ignored\nlimits: [ignored]\n---\n\nDo the implementation.\n",
        )
        .unwrap();
        assert_eq!(profile.summary.name, "implementer");
        assert_eq!(
            profile.summary.description.as_deref(),
            Some("Writes code: safely")
        );
        assert_eq!(
            profile.summary.model.as_deref(),
            Some("anthropic/claude-sonnet-4-6")
        );
        assert_eq!(profile.summary.thinking.as_deref(), Some("medium"));
        assert_eq!(
            profile
                .summary
                .tools
                .as_deref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["read", "edit", "custom tool"]
        );
        assert_eq!(profile.summary.harness, Some(HarnessId::Pi));
        assert_eq!(profile.summary.workspace, Some(ProfileWorkspace::Isolated));
        assert_eq!(
            profile.summary.mcp,
            Some(McpSel::Names(vec!["linear".into(), "github".into()]))
        );
        assert_eq!(profile.system_prompt, "Do the implementation.");
        assert_eq!(
            serde_json::to_value(profile.summary).unwrap()["name"],
            json!("implementer")
        );
    }

    #[test]
    fn accepts_block_lists_and_mcp_modes() {
        let block = parse_profile(
            Path::new("block.md"),
            "---\nname: block\ntools:\n  - read\n  - write\nmcp: inherit\n---\nbody\n",
        )
        .unwrap();
        assert_eq!(
            block
                .summary
                .tools
                .as_deref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["read", "write"]
        );
        assert_eq!(block.summary.mcp, Some(McpSel::Inherit));
        let none =
            parse_profile(Path::new("none.md"), "---\nname: none\nmcp: none\n---\n").unwrap();
        assert_eq!(none.summary.mcp, Some(McpSel::None));
    }

    #[test]
    fn rejects_malformed_known_fields_but_ignores_unknown_keys() {
        for (frontmatter, reason) in [
            ("model: [x]", "model` must be a string"),
            ("thinking: ultra", "invalid thinking level"),
            ("workspace: private", "invalid workspace"),
            ("harness: strange", "invalid harness"),
            ("tools: [read", "unterminated flow list"),
            ("name: one\nname: two", "duplicate `name`"),
        ] {
            let text = format!("---\nname: bad\n{frontmatter}\n---\n");
            assert!(
                parse_profile(Path::new("bad.md"), &text)
                    .unwrap_err()
                    .contains(reason)
            );
        }
        assert!(
            parse_profile(Path::new("missing.md"), "---\nmodel: x\n---\n")
                .unwrap_err()
                .contains("required `name`")
        );
        assert!(
            validate_tool_selection("read,+codemode")
                .unwrap_err()
                .contains("cannot mix")
        );
        assert!(validate_tool_selection("+codemode,-write").is_ok());
    }

    /// Pi's `yaml` core schema types these plain scalars as booleans or
    /// numbers; the owner's subagent loader rejects them for string fields.
    #[test]
    fn unquoted_yaml_booleans_and_numbers_are_not_strings() {
        for (frontmatter, found) in [
            ("name: true", "boolean `true`"),
            ("name: bad\ndescription: 42", "number `42`"),
            ("name: bad\nmodel: false", "boolean `false`"),
            ("name: bad\nmodel: FALSE", "boolean `FALSE`"),
            ("name: bad\ntools: [read, 42]", "number `42`"),
            ("name: bad\ntools:\n  - read\n  - True", "boolean `True`"),
            ("name: bad\nmcp: [linear, 0x1F]", "number `0x1F`"),
            ("name: bad\ndescription: -1.5e3", "number `-1.5e3`"),
            ("name: bad\ndescription: .5", "number `.5`"),
            ("name: bad\ndescription: 1.", "number `1.`"),
            ("name: bad\ndescription: 0o17", "number `0o17`"),
            ("name: bad\ndescription: -.inf", "number `-.inf`"),
            ("name: bad\ndescription: .NaN", "number `.NaN`"),
        ] {
            let error = parse_profile(Path::new("bad.md"), &format!("---\n{frontmatter}\n---\n"))
                .unwrap_err();
            assert!(
                error.contains("expected a string") && error.contains(found),
                "{frontmatter}: {error}"
            );
        }
        // Quoted forms and plain scalars Pi's YAML reads as strings stay valid.
        let profile = parse_profile(
            Path::new("ok.md"),
            "---\nname: '42'\ndescription: \"true\"\nmodel: claude-3.5\ntools: ['1', \"false\", yes, 4o, 1_000, 12:30, tRue, 0b1]\n---\n",
        )
        .unwrap();
        assert_eq!(profile.summary.name, "42");
        assert_eq!(profile.summary.description.as_deref(), Some("true"));
        assert_eq!(profile.summary.model.as_deref(), Some("claude-3.5"));
        assert_eq!(
            profile.summary.tools.unwrap(),
            ["1", "false", "yes", "4o", "1_000", "12:30", "tRue", "0b1"]
        );
        // A comma-separated string is one YAML string, as in the owner's loader.
        let profile =
            parse_profile(Path::new("ok.md"), "---\nname: ok\ntools: read, 42\n---\n").unwrap();
        assert_eq!(profile.summary.tools.unwrap(), ["read", "42"]);
        // The rejection is per file, not fatal to the list.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good.md"), "---\nname: good\n---\n").unwrap();
        std::fs::write(dir.path().join("typed.md"), "---\nname: true\n---\n").unwrap();
        let listed = ProfileStore::new(dir.path().to_owned()).list();
        assert_eq!(listed.profiles.len(), 1);
        assert_eq!(listed.errors.len(), 1);
        assert!(listed.errors[0].source.ends_with("typed.md"));
    }

    #[test]
    fn agent_dir_follows_pi_get_agent_dir() {
        let home = PathBuf::from("/tmp/demi-test-home");
        let cwd = PathBuf::from("/tmp/demi-test-cwd");
        let resolve = |value: Option<&str>| {
            resolve_agent_dir(
                value.map(std::ffi::OsString::from),
                || Ok(home.clone()),
                || Ok(cwd.clone()),
            )
            .unwrap()
        };
        assert_eq!(resolve(None), home.join(".pi/agent"));
        assert_eq!(resolve(Some("")), home.join(".pi/agent"), "empty is unset");
        assert_eq!(resolve(Some("~")), home);
        assert_eq!(resolve(Some("~/custom")), home.join("custom"));
        assert_eq!(resolve(Some("/abs/agent")), PathBuf::from("/abs/agent"));
        assert_eq!(resolve(Some("rel/agent")), cwd.join("rel/agent"));
        assert_eq!(
            resolve(Some("~other/agent")),
            cwd.join("~other/agent"),
            "Pi does not expand ~user"
        );
        assert_eq!(
            resolve(Some("file:///abs/my%20agent")),
            PathBuf::from("/abs/my agent")
        );
        assert_eq!(
            resolve(Some("file://localhost/abs/agent")),
            PathBuf::from("/abs/agent")
        );
        assert!(
            resolve_agent_dir(
                Some("file://host/abs".into()),
                || Ok(home.clone()),
                || Ok(cwd.clone())
            )
            .is_err()
        );
        // Neither HOME nor cwd is consulted when the value does not need it.
        assert_eq!(
            resolve_agent_dir(
                Some("/abs".into()),
                || Err("no home".into()),
                || Err("no cwd".into())
            )
            .unwrap(),
            PathBuf::from("/abs")
        );
    }

    #[test]
    fn profile_list_reports_bad_files_without_hiding_good_profiles() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("good.md"), "---\nname: good\n---\nbody").unwrap();
        std::fs::write(dir.path().join("bad.md"), "no frontmatter").unwrap();
        std::fs::write(dir.path().join("ignored.txt"), "not a profile").unwrap();
        let list = ProfileStore::new(dir.path().to_owned()).list();
        assert_eq!(list.profiles.len(), 1);
        assert_eq!(list.profiles[0].name, "good");
        assert_eq!(list.errors.len(), 1);
        assert!(list.errors[0].source.ends_with("bad.md"));
        assert!(
            ProfileStore::new(dir.path().to_owned())
                .get("missing")
                .is_err()
        );
        assert!(
            ProfileStore::new(dir.path().to_owned())
                .get("bad")
                .unwrap_err()
                .contains("bad.md")
        );
        assert!(
            ProfileStore::new(dir.path().join("absent"))
                .list()
                .profiles
                .is_empty()
        );
    }
}
