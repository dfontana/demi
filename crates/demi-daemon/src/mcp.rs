//! Read-only inventory of the MCP configs understood by the owner's Pi MCP
//! extension. Cataloging never resolves credentials or connects to servers.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use demi_protocol::agent::SessionRef;
use demi_protocol::mcp::{McpCatalogEntry, McpTransport};
use demi_protocol::project::{ProjectMcpEntry, ProjectMcpSelection};
use nix::fcntl::OFlag;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::daemon::Daemon;
use crate::registry::AgentRecord;
use crate::util::Result;
use crate::workspace::ProjectRepository;

/// Merge the global MCP config with `<cwd>/.mcp.json`, with project entries
/// replacing global entries by name. Individual malformed server values stay
/// visible as `invalid`; unreadable or malformed config files return an error
/// that names the source rather than silently hiding it.
pub fn catalog(pi_agent_dir: &Path, cwd: &Path) -> Result<Vec<McpCatalogEntry>> {
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(format!(
            "mcp.catalog cwd {} is not an absolute directory",
            cwd.display()
        ));
    }

    let mut entries = BTreeMap::new();
    for path in [pi_agent_dir.join("mcp.json"), cwd.join(".mcp.json")] {
        read_config(&path, &mut entries)?;
    }
    Ok(entries.into_values().collect())
}

fn read_config(path: &Path, entries: &mut BTreeMap<String, McpCatalogEntry>) -> Result<()> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("read MCP config {}: {error}", path.display())),
    };
    definitions(path, text.as_bytes(), |name, transport| {
        entries.insert(
            name.to_owned(),
            McpCatalogEntry {
                name: name.to_owned(),
                transport,
                source: PathBuf::from(path),
            },
        );
        Ok(())
    })
}

fn definitions(
    path: &Path,
    bytes: &[u8],
    mut emit: impl FnMut(&str, McpTransport) -> Result<()>,
) -> Result<()> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("parse MCP config {}: {error}", path.display()))?;
    let root = value.as_object().ok_or_else(|| {
        format!(
            "parse MCP config {}: expected a JSON object",
            path.display()
        )
    })?;
    let Some(servers) = root.get("mcpServers") else {
        return Ok(());
    };
    let servers = servers.as_object().ok_or_else(|| {
        format!(
            "parse MCP config {}: `mcpServers` must be an object",
            path.display()
        )
    })?;

    for (name, definition) in servers {
        let transport = definition
            .as_object()
            .map(|definition| {
                if nonempty_string(definition.get("command")) {
                    McpTransport::Stdio
                } else if nonempty_string(definition.get("url")) {
                    McpTransport::Http
                } else {
                    McpTransport::Invalid
                }
            })
            .unwrap_or(McpTransport::Invalid);
        emit(name, transport)?;
    }
    Ok(())
}

fn project_source(path: &str) -> bool {
    Path::new(path).is_absolute() && !path.chars().any(char::is_control)
}

fn selectable_name(name: &str) -> bool {
    (1..=96).contains(&name.len())
        && name.trim() == name
        && name.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn ordered_selection(selection: &ProjectMcpSelection) -> bool {
    selection.servers.len() <= demi_protocol::panel::MAX_ROWS
        && selection
            .servers
            .windows(2)
            .all(|pair| pair[0].name < pair[1].name)
}

/// Stored receipts must be decodable by a writer, including after restarts.
/// Check their shape only: current files and launch policy are not evidence
/// about the original selection, and may legitimately have changed.
pub(crate) fn valid_project_receipt(global: &str, selection: &ProjectMcpSelection) -> bool {
    fn digest(value: &str) -> bool {
        value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    project_source(global)
        && ordered_selection(selection)
        && selection.global_sha256.as_deref().is_none_or(digest)
        && selection.servers.iter().all(|entry| {
            selectable_name(&entry.name)
                && entry.transport != McpTransport::Invalid
                && project_source(&entry.source)
                && digest(&entry.sha256)
                && if entry.source == global {
                    entry.repository_id.is_none()
                        && selection.global_sha256.as_ref() == Some(&entry.sha256)
                } else {
                    entry.repository_id.as_deref().is_some_and(digest)
                }
        })
}

/// A launch inventory uses the same precedence and transport classification
/// as mcp.catalog, but never substitutes the daemon or planning cwd for a
/// missing checkout. Hash the exact bytes used to classify the definitions.
pub(crate) fn project_inventory(
    pi_agent_dir: &Path,
    checkout: Option<&ProjectRepository>,
) -> Result<ProjectMcpSelection> {
    let mut entries = BTreeMap::new();
    let mut read = |path: PathBuf, repository_id: Option<String>| -> Result<Option<String>> {
        const MAX_BYTES: u64 = 1024 * 1024;
        let source = path
            .to_str()
            .filter(|s| project_source(s))
            .ok_or("MCP configuration needs an absolute UTF-8 path without control characters")?;
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("open regular MCP config {source}: {error}")),
        };
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err(format!("MCP config {source} must be a regular file"));
        }
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| format!("read MCP config {source}: {error}"))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(format!("MCP config {source} exceeds 1 MiB"));
        }
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        definitions(&path, &bytes, |name, transport| {
            // Bound the merged view before duplicating long paths or names.
            // Replacements count once, even when the overriding row is invalid.
            if entries.len() == demi_protocol::panel::MAX_ROWS && !entries.contains_key(name) {
                return Err(
                    "MCP catalog exceeds 100 servers; reduce the inventory or use defaults".into(),
                );
            }
            let selectable = selectable_name(name);
            entries.insert(
                name.to_owned(),
                ProjectMcpEntry {
                    // An invalid name can occupy most of the source file. Keep
                    // its original key for precedence, not for display or use.
                    name: if name.len() > 96 {
                        format!("{}…", name.chars().take(96).collect::<String>())
                    } else {
                        name.to_owned()
                    },
                    source: source.to_owned(),
                    repository_id: repository_id.clone(),
                    sha256: sha256.clone(),
                    transport: if selectable {
                        transport
                    } else {
                        McpTransport::Invalid
                    },
                },
            );
            Ok(())
        })?;
        Ok(Some(sha256))
    };
    let global_sha256 = read(pi_agent_dir.join("mcp.json"), None)
        .map_err(|error| format!("Check global mcp.json: {error}"))?;
    if let Some(repo) = checkout {
        let store = &repo.store;
        let identity = serde_json::to_vec(&(&repo.source, &store.root, store.device, store.inode))
            .expect("serializable repository identity");
        let tag = format!("{:x}", Sha256::digest(identity));
        read(Path::new(&repo.source).join(".mcp.json"), Some(tag))
            .map_err(|error| format!("Check repo .mcp.json: {error}"))?;
    }
    Ok(ProjectMcpSelection {
        servers: entries.into_values().collect(),
        global_sha256,
    })
}

/// Re-read the winning definitions; a client-supplied path is never opened.
pub(crate) fn check_project_selection(
    pi_agent_dir: &Path,
    checkout: Option<&ProjectRepository>,
    selection: &ProjectMcpSelection,
) -> Result<()> {
    if !ordered_selection(selection) {
        return Err("Choose up to 100 distinct MCP servers in name order".into());
    }
    let current = project_inventory(pi_agent_dir, checkout)?;
    if selection.global_sha256 != current.global_sha256
        || selection.servers.iter().any(|entry| {
            entry.transport == McpTransport::Invalid || !current.servers.contains(entry)
        })
    {
        return Err("MCP choices changed or are invalid; reopen /mcp to review them".into());
    }
    Ok(())
}

/// Reissue the original envelope for both RPC and interactive writers. The
/// lead's durable create receipt, not dispatch environment or session text,
/// is the sole issuer. A project binding alone grants no MCP definitions.
pub(crate) async fn project_handoff(
    d: &Daemon,
    rec: &AgentRecord,
    bound: Option<&ProjectRepository>,
) -> Result<Option<String>> {
    let Some((global, selection)) = d.reg.project_mcp(&rec.id)? else {
        return Ok(None);
    };
    d.cfg.harness.validate_project_mcp()?;
    if d.cfg.pi_agent_dir.join("mcp.json").to_str() != Some(&global) {
        return Err("MCP global source changed; restore the original Pi agent directory".into());
    }
    let SessionRef::Pi { session_file } = &rec.session_ref else {
        return Err("Project MCP requires a Pi writer".into());
    };
    let session = session_file
        .to_str()
        .filter(|_| session_file.is_absolute())
        .ok_or("Project MCP requires an absolute UTF-8 session path")?;
    let mut repository = None;
    let mut repository_sha256 = None;
    let mut servers = Vec::new();
    for entry in &selection.servers {
        let source = if entry.source == global {
            "global"
        } else {
            let repo = bound
                .filter(|repo| {
                    Path::new(&repo.source).join(".mcp.json").to_str() == Some(&entry.source)
                })
                .ok_or("MCP choices do not match the bound repository")?;
            repository = Some(repo);
            repository_sha256 = Some(&entry.sha256);
            "repository"
        };
        servers.push(serde_json::json!({"name": entry.name, "source": source}));
    }
    // Queueing must not turn a newly shadowed choice into permission to use
    // either definition. Revalidate the original merged catalogue for the
    // first writer, independently of the narrower scope we pass to Pi.
    let initial = d.reg.latest_launch(&rec.id)?.is_none()
        || !session_file
            .try_exists()
            .map_err(|e| format!("check MCP session: {e}"))?;
    let checked = if initial { bound } else { repository };
    if let Some(repo) = checked
        && &d.verify_project_repository(&repo.source).await? != repo
    {
        return Err("MCP repository changed; restore the original checkout and JJ store".into());
    }
    if initial {
        check_project_selection(&d.cfg.pi_agent_dir, checked, &selection).map_err(|e| {
            format!("Project MCP startup: {e}; restore the original configuration before Resume")
        })?;
    }
    // Only the extension can verify a persisted seed and active branch. A
    // later writer must still confirm the original envelope; it may accept
    // unrelated edits only after matching the saved material identities.
    let repository = repository.map(|repo| repo.source.as_str());
    let envelope = serde_json::json!({
        "version": 1,
        "agentId": rec.id,
        "sessionFile": session,
        "seed": rec.id,
        "globalSha256": selection.global_sha256,
        "repository": repository,
        "repositorySha256": repository_sha256,
        "servers": servers,
    })
    .to_string();
    if envelope.len() > 32 * 1024 {
        return Err("Project MCP startup choices exceed 32 KiB".into());
    }
    Ok(Some(envelope))
}

fn nonempty_string(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_merges_sources_and_reports_invalid_server_entries() {
        let temp = tempfile::tempdir().unwrap();
        let agent_dir = temp.path().join("agent");
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let global = agent_dir.join("mcp.json");
        let project = cwd.join(".mcp.json");
        std::fs::write(
            &global,
            r#"{"mcpServers":{"shared":{"command":"old"},"global":{"url":"https://example.invalid/mcp"}}}"#,
        )
        .unwrap();
        std::fs::write(
            &project,
            r#"{"mcpServers":{"shared":{"url":"https://project.invalid/mcp"},"broken":{},"not-object":null}}"#,
        )
        .unwrap();

        let entries = catalog(&agent_dir, &cwd).unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.name.as_str(), entry.transport))
                .collect::<Vec<_>>(),
            [
                ("broken", McpTransport::Invalid),
                ("global", McpTransport::Http),
                ("not-object", McpTransport::Invalid),
                ("shared", McpTransport::Http),
            ]
        );
        assert_eq!(entries[1].source, global);
        assert_eq!(entries[3].source, project);
    }

    #[test]
    fn scoped_inventory_bounds_distinct_rows_including_invalid_entries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let rows: BTreeMap<_, _> = (0..100).map(|i| (format!("server{i}"), false)).collect();
        std::fs::write(
            root.join("mcp.json"),
            serde_json::json!({"mcpServers":rows}).to_string(),
        )
        .unwrap();
        let local = root.join(".mcp.json");
        std::fs::write(
            &local,
            r#"{"mcpServers":{"server0":{"command":"replace"}}}"#,
        )
        .unwrap();
        let repo = ProjectRepository {
            source: root.display().to_string(),
            store: crate::workspace::BoardStore {
                root: root.display().to_string(),
                device: 1,
                inode: 2,
            },
        };
        let inventory = || project_inventory(root, Some(&repo));
        assert_eq!(inventory().unwrap().servers.len(), 100);
        std::fs::write(&local, r#"{"mcpServers":{"extra":null}}"#).unwrap();
        assert!(inventory().unwrap_err().contains("100 servers"));
        assert_eq!(catalog(root, root).unwrap().len(), 101);
        std::fs::remove_file(root.join("mcp.json")).unwrap();
        std::fs::write(
            local,
            serde_json::json!({"mcpServers":{("x".repeat(8000)):{"command":"blocked"}}})
                .to_string(),
        )
        .unwrap();
        let long = &inventory().unwrap().servers[0];
        assert_eq!(long.transport, McpTransport::Invalid);
        assert!(long.name.len() < 128);
    }

    #[test]
    fn scoped_inventory_rejects_special_files_oversized_files_and_unsafe_choices() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let file = root.join("mcp.json");
        let inventory = || project_inventory(root, None);
        assert_eq!(inventory().unwrap().global_sha256, None);
        std::os::unix::fs::symlink(root.join("missing"), &file).unwrap();
        assert!(inventory().is_err());
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(inventory().is_err());
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, vec![b' '; 1024 * 1024 + 1]).unwrap();
        assert!(inventory().unwrap_err().contains("1 MiB"));
        std::fs::write(&file, r#"{"mcpServers":{"one two":{"command":"cmd"}," leading":{"url":"u"},"line\nbreak":{"command":"cmd"},"bad":{}}}"#).unwrap();
        let mut selected = inventory().unwrap();
        assert_eq!(selected.servers.len(), 4);
        let check =
            |selection: &ProjectMcpSelection| check_project_selection(root, None, selection);
        assert!(check(&selected).is_err());
        selected
            .servers
            .retain(|e| e.transport != McpTransport::Invalid);
        assert_eq!(selected.servers.len(), 1);
        assert_eq!(selected.servers[0].name, "one two");
        check(&selected).unwrap();
        selected.servers.push(selected.servers[0].clone());
        assert!(check(&selected).is_err());
        selected.servers.truncate(1);
        selected.servers[0].source = root.join("another.json").display().to_string();
        assert!(check(&selected).is_err());
    }

    #[test]
    fn catalog_does_not_silently_hide_a_malformed_config_file() {
        let temp = tempfile::tempdir().unwrap();
        let agent_dir = temp.path().join("agent");
        let cwd = temp.path().join("project");
        std::fs::create_dir_all(&agent_dir).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        let global = agent_dir.join("mcp.json");
        std::fs::write(&global, "{ broken").unwrap();

        let error = catalog(&agent_dir, &cwd).unwrap_err();
        assert!(error.contains(&global.display().to_string()), "{error}");
        assert!(error.contains("parse MCP config"), "{error}");

        std::fs::write(&global, r#"{"mcpServers":[]}"#).unwrap();
        let shape_error = catalog(&agent_dir, &cwd).unwrap_err();
        assert!(
            shape_error.contains(&global.display().to_string()),
            "{shape_error}"
        );
        assert!(
            shape_error.contains("`mcpServers` must be an object"),
            "{shape_error}"
        );
    }
}
