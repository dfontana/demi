//! Pi's slash-command catalogue and the small set Demi can drive over RPC.
//! Command names and extension sources come from `get_commands`; Pi's own
//! interactive-only commands are not included in that response.

use demi_protocol::control::{AgentCommand, CommandAction, CommandSource};
use serde_json::Value;

/// Pi built-ins Demi can execute over RPC and the commands that require Pi's
/// interactive screen. This list is deliberately a presentation/control list,
/// not an implementation of Pi's command handlers.
pub fn builtin_commands() -> Vec<AgentCommand> {
    [
        (
            "compact",
            "Compact the session context",
            CommandAction::Compact,
        ),
        ("model", "Show or switch the model", CommandAction::Model),
        (
            "thinking",
            "Show or switch the thinking level",
            CommandAction::Thinking,
        ),
        ("name", "Set the session display name", CommandAction::Name),
        (
            "session",
            "Show session usage and context",
            CommandAction::Session,
        ),
        (
            "export",
            "Export the session as HTML",
            CommandAction::Export,
        ),
        (
            "copy",
            "Copy the last assistant response",
            CommandAction::Copy,
        ),
        ("settings", "Open Pi settings", CommandAction::AttachOnly),
        ("login", "Manage provider login", CommandAction::AttachOnly),
        ("logout", "Log out of a provider", CommandAction::AttachOnly),
        (
            "scoped-models",
            "Manage scoped models",
            CommandAction::AttachOnly,
        ),
        (
            "tree",
            "Navigate the session tree",
            CommandAction::AttachOnly,
        ),
        ("reload", "Reload Pi extensions", CommandAction::AttachOnly),
        ("trust", "Manage project trust", CommandAction::AttachOnly),
        ("hotkeys", "Show Pi hotkeys", CommandAction::AttachOnly),
        (
            "changelog",
            "Show the Pi changelog",
            CommandAction::AttachOnly,
        ),
        (
            "share",
            "Share the current session",
            CommandAction::AttachOnly,
        ),
        ("import", "Import a session", CommandAction::AttachOnly),
        ("bug", "Report a Pi bug", CommandAction::AttachOnly),
        (
            "llama",
            "Open the llama.cpp panel",
            CommandAction::AttachOnly,
        ),
        ("mcp", "Open the MCP panel", CommandAction::AttachOnly),
        ("quit", "Quit Pi", CommandAction::AttachOnly),
        ("new", "Start a new session", CommandAction::AttachOnly),
        (
            "resume",
            "Switch to another session",
            CommandAction::AttachOnly,
        ),
        (
            "fork",
            "Fork the current session",
            CommandAction::AttachOnly,
        ),
        (
            "clone",
            "Clone the current session",
            CommandAction::AttachOnly,
        ),
    ]
    .into_iter()
    .map(|(name, description, action)| AgentCommand {
        name: name.into(),
        description: Some(description.into()),
        source: CommandSource::Builtin,
        action,
    })
    .collect()
}

/// Map Pi's dynamic commands without changing their invocation spelling.
/// In particular, `foo:1` and `foo:2` are valid names supplied by Pi when
/// extensions register duplicate command names.
pub(super) fn discover_commands(data: &Value) -> Vec<AgentCommand> {
    let mut commands = Vec::new();
    for command in data["commands"].as_array().into_iter().flatten() {
        let Some(name) = command["name"].as_str() else {
            continue;
        };
        let source = match command["source"].as_str() {
            Some("prompt") => CommandSource::Prompt,
            Some("skill") => CommandSource::Skill,
            _ => CommandSource::Extension,
        };
        let description = command["description"].as_str().map(str::to_owned);
        let action = if requires_pi_ui(name, description.as_deref()) {
            CommandAction::AttachOnly
        } else {
            CommandAction::Prompt
        };
        commands.push(AgentCommand {
            name: name.to_owned(),
            description,
            source,
            action,
        });
    }
    // Extensions/templates/skills use the exact invocation name Pi returned.
    // Don't shadow one with Demi's command of the same name.
    let builtins: Vec<_> = builtin_commands()
        .into_iter()
        .filter(|builtin| !commands.iter().any(|c| c.name == builtin.name))
        .collect();
    commands.extend(builtins);
    commands
}

fn requires_pi_ui(name: &str, description: Option<&str>) -> bool {
    // Pi disambiguates colliding names with a numeric suffix. A manager
    // command in that catalogue is still a UI action, not a model prompt.
    // A verified native producer can offer that exact suffixed invocation.
    let base = name
        .rsplit_once(':')
        .filter(|(_, suffix)| !suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_digit()))
        .map_or(name, |(base, _)| base);
    if matches!(base, "mcp" | "llama") {
        return true;
    }
    let description = description.unwrap_or_default().to_ascii_lowercase();
    [
        "custom()",
        "custom panel",
        "interactive panel",
        "requires pi's tui",
        "requires the pi tui",
        "requires an interactive terminal",
        "needs pi's tui",
    ]
    .iter()
    .any(|phrase| description.contains(phrase))
}

/// Reject Pi input syntaxes which require Pi's own screen. Demi and callers
/// use this before sending a prompt, so they never become model text.
pub fn validate_prompt(text: &str) -> Result<(), String> {
    let trimmed = text.trim_start();
    if trimmed.starts_with('!') {
        return Err("Pi shell commands are attach-only; use `space a a` to run them in Pi".into());
    }
    let Some(command) = trimmed.strip_prefix('/') else {
        return Ok(());
    };
    let name = command.split_ascii_whitespace().next().unwrap_or_default();
    // Unlike arbitrary unknown slash text (which can be a path), the
    // interactive managers never fall through to a prompt, including when
    // a collision alias was typed before discovery.
    if requires_pi_ui(name, None) {
        return Err(format!(
            "Pi command `/{name}` needs Pi's TUI or a native panel; use Demi's slash picker"
        ));
    }
    let info = builtin_commands().into_iter().find(|c| c.name == name);
    match info.map(|c| c.action) {
        Some(CommandAction::AttachOnly | CommandAction::NativePanel) => Err(format!(
            "Pi command `/{name}` needs Pi's TUI; attach with `space a a`"
        )),
        Some(CommandAction::Compact) => Err("use `/compact` in Demi's input".into()),
        Some(CommandAction::Model) => {
            Err("use `demi data models <agent> [provider/model]` or `/model` in Demi".into())
        }
        Some(CommandAction::Thinking) => Err("use `/thinking` in Demi's input".into()),
        // Pi runs these only in its interactive screen; as a prompt they would
        // become model text. Demi's input runs them over RPC.
        Some(
            CommandAction::Name
            | CommandAction::Session
            | CommandAction::Export
            | CommandAction::Copy,
        ) => Err(format!(
            "Pi command `/{name}` is not a prompt; run it from Demi's input once its commands have loaded"
        )),
        Some(CommandAction::Prompt) | None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dynamic_names_and_sources_are_kept_and_builtins_added() {
        let commands = discover_commands(&json!({"commands": [
            {"name": "review:1", "source": "extension"},
            {"name": "review:2", "source": "extension", "description": "Review"},
            {"name": "skill:lint", "source": "skill"},
            {"name": "fix", "source": "prompt", "description": "Fix tests"},
            {"name": "panel", "source": "extension", "description": "Uses ui.custom()"},
            {"name": "mcp:1", "source": "extension", "description": "Manage servers"}
        ]}));
        assert_eq!(commands[0].name, "review:1");
        assert_eq!(commands[0].source, CommandSource::Extension);
        assert_eq!(commands[1].name, "review:2");
        assert_eq!(commands[2].source, CommandSource::Skill);
        assert_eq!(commands[3].source, CommandSource::Prompt);
        assert_eq!(commands[4].action, CommandAction::AttachOnly);
        assert_eq!(commands[5].action, CommandAction::AttachOnly);
        assert!(commands.iter().any(|c| c.name == "compact"));
        assert!(!commands.iter().any(|c| c.name == "review"));
    }

    #[test]
    fn extension_invocation_wins_over_same_named_demi_builtin() {
        let commands = discover_commands(&json!({"commands": [
            {"name": "compact", "source": "extension", "description": "Custom compaction"}
        ]}));
        assert_eq!(commands.iter().filter(|c| c.name == "compact").count(), 1);
        assert_eq!(commands[0].action, CommandAction::Prompt);
    }

    #[test]
    fn shell_and_interactive_only_commands_are_refused() {
        for text in [
            "!pwd",
            "/settings",
            "/new",
            "/llama",
            "/mcp",
            "/mcp:1",
            "/resume",
            "/name feature",
            "/session",
            "/export /tmp/x.html",
            "/copy",
        ] {
            assert!(validate_prompt(text).is_err(), "{text}");
        }
        for text in [
            "hello",
            "/skill:review",
            "/template",
            "/custom:1",
            "/compact:1",
            "/settings:1",
        ] {
            assert!(validate_prompt(text).is_ok(), "{text}");
        }
    }
}
