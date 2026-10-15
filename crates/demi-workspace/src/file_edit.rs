//! Trusted-local, inert file-edit observation for schema-8 approvals. No file writes,
//! approval decisions, dispatch, or grant checks occur here. Only existing UTF-8
//! single-link regular files with nonempty before/after content can be replaced;
//! creation, deletion, empty/non-UTF-8 edits, patches, mode changes and processes
//! are unsupported. The caller must separately
//! enforce the core write grant, decision and run fence. Revalidation is an observation,
//! NOT an atomic commit guarantee; a future writer must recheck at commit time.
#[cfg(target_os = "linux")]
use demi_core::EffectKind;
use demi_core::{ApprovalRequest, Store};
#[cfg(target_os = "linux")]
use serde::{Deserialize, Serialize};

#[cfg(target_os = "linux")]
use crate::{EditIdentity, registration};

/// Exact before/replacement byte ceiling EACH (not characters). The full serialized
/// ApprovalRequest is additionally capped at 16 KiB, including JSON byte-array and
/// diff escaping. Over-budget requests fail entirely, never truncate.
pub const MAX_EDIT_BYTES: usize = 512;
pub const MAX_APPROVAL_BYTES: usize = 16 * 1024;
pub const VERSION: &str = "demi-file-replace-v1";

/// Caller-supplied proposal. Scope is intentionally absent: it must come from a saved
/// registration and cannot be taken from an arbitrary ReadOnly capability.
pub struct FileReplacement {
    pub invocation_id: String,
    pub path: String,
    pub replacement: Vec<u8>,
}

/// Sensitive owner-only inspection. Never send before-state, replacement or diff to a
/// provider, guest, logs or public events. This is not proof of approval or authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEditReview {
    pub before: Vec<u8>,
    pub replacement: Vec<u8>,
    /// Whole-file ASCII-only JSON string literals: `\\n`, `\\r`, tabs, quotes,
    /// backslashes and all non-ASCII Unicode (including bidi controls) are escaped.
    /// No line heuristics.
    pub diff: String,
}

#[cfg(target_os = "linux")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Parameters {
    registration_root: String,
    registration_descriptor: String,
    identity: EditIdentity,
    before: Vec<u8>,
    replacement: Vec<u8>,
    diff: String,
}

#[cfg(target_os = "linux")]
fn valid_text(bytes: &[u8]) -> anyhow::Result<&str> {
    anyhow::ensure!(
        !bytes.is_empty() && bytes.len() <= MAX_EDIT_BYTES,
        "invalid edit size"
    );
    std::str::from_utf8(bytes).map_err(|_| anyhow::anyhow!("edit must be UTF-8"))
}

#[cfg(target_os = "linux")]
fn visible_json(text: &str) -> anyhow::Result<String> {
    // serde_json escapes C0 controls. Escape the remaining non-ASCII code points as
    // UTF-16 JSON units too, so bidi/zero-width formatting cannot spoof review text.
    let json = serde_json::to_string(text)?;
    let mut visible = String::new();
    for character in json.chars() {
        if character.is_ascii() && !character.is_control() {
            visible.push(character);
        } else {
            let mut units = [0; 2];
            for unit in character.encode_utf16(&mut units) {
                visible.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    Ok(visible)
}

#[cfg(target_os = "linux")]
fn render(path: &str, before: &str, after: &str) -> anyhow::Result<String> {
    // JSON strings represent even embedded newlines/control bytes exactly. The before
    // and after are entire contents, not a lossy/truncated line-oriented patch.
    Ok(format!(
        "--- {}\n+++ {}\n-{}\n+{}\n",
        visible_json(path)?,
        visible_json(path)?,
        visible_json(before)?,
        visible_json(after)?,
    ))
}

// Match schema-8 approval field rules in both construction and decoding. Path
// grammar alone rejects ASCII controls, but core fields reject Unicode controls too.
#[cfg(target_os = "linux")]
fn valid_field(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 128 && !text.chars().any(char::is_control)
}

#[cfg(target_os = "linux")]
fn valid_target(path: &str) -> bool {
    valid_field(path) && crate::validate(path).is_ok()
}

#[cfg(target_os = "linux")]
fn decode(request: &ApprovalRequest) -> anyhow::Result<Parameters> {
    anyhow::ensure!(
        request.kind == EffectKind::Write
            && request.operation == "replace_existing_file"
            && request.version == VERSION
            && valid_field(&request.scope)
            && valid_field(&request.invocation_id)
            && valid_target(&request.target)
            && request.parameters.len() <= MAX_APPROVAL_BYTES
            && serde_json::to_vec(request)?.len() <= MAX_APPROVAL_BYTES,
        "invalid file edit request"
    );
    let params: Parameters = serde_json::from_slice(&request.parameters)?;
    anyhow::ensure!(
        serde_json::to_vec(&params)? == request.parameters,
        "noncanonical file edit parameters"
    );
    let before = valid_text(&params.before)?;
    let replacement = valid_text(&params.replacement)?;
    anyhow::ensure!(before != replacement, "unchanged file edit");
    anyhow::ensure!(
        params.diff == render(&request.target, before, replacement)?,
        "file edit diff changed"
    );
    Ok(params)
}

/// Strictly decode the typed payload and verify its diff/metadata format. This does
/// NOT check the current workspace or establish consent; use `revalidate` for that.
pub fn inspect(request: &ApprovalRequest) -> anyhow::Result<FileEditReview> {
    #[cfg(target_os = "linux")]
    {
        let params = decode(request)?;
        Ok(FileEditReview {
            before: params.before,
            replacement: params.replacement,
            diff: params.diff,
        })
    }
    #[cfg(target_os = "macos")]
    {
        let _ = request;
        anyhow::bail!("file edit preflight unavailable")
    }
}

/// Reconstruct the saved registration, apply its v1/v2 policy, pin the target and
/// snapshot raw bytes and inode metadata. No ReadOnly redaction is used for before-state.
/// SQLite work remains on its worker; filesystem I/O runs on a blocking worker.
pub async fn preflight(
    store: &Store,
    scope: &str,
    edit: FileReplacement,
) -> anyhow::Result<ApprovalRequest> {
    #[cfg(target_os = "linux")]
    {
        anyhow::ensure!(
            valid_field(&edit.invocation_id) && valid_target(&edit.path),
            "invalid file edit name"
        );
        valid_text(&edit.replacement)?;
        let reg = store.registered_workspace(scope).await?;
        let scope = reg.scope.clone(); // Never derive scope from a free ReadOnly instance.
        tokio::task::spawn_blocking(move || {
            let cap = registration::checked(reg.clone())?;
            let (before, identity) = cap
                .edit_before(&edit.path, MAX_EDIT_BYTES)
                .map_err(|_| anyhow::anyhow!("file edit target or policy denied"))?;
            let before_text = valid_text(&before)?;
            let replacement_text = valid_text(&edit.replacement)?;
            anyhow::ensure!(before_text != replacement_text, "unchanged file edit");
            let diff = render(&edit.path, before_text, replacement_text)?;
            let params = Parameters {
                registration_root: reg.root,
                registration_descriptor: reg.descriptor,
                identity,
                before,
                replacement: edit.replacement,
                diff,
            };
            let request = ApprovalRequest {
                invocation_id: edit.invocation_id,
                kind: EffectKind::Write,
                operation: "replace_existing_file".into(),
                target: edit.path,
                parameters: serde_json::to_vec(&params)?,
                version: VERSION.into(),
                scope,
            };
            anyhow::ensure!(
                request.parameters.len() <= MAX_APPROVAL_BYTES
                    && serde_json::to_vec(&request)?.len() <= MAX_APPROVAL_BYTES,
                "file edit approval exceeds bound"
            );
            Ok(request)
        })
        .await?
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (store, scope, edit);
        anyhow::bail!("file edit preflight unavailable")
    }
}

/// Validate every persisted request field against the core's immutable approval row,
/// re-open its saved registration and produce the exact same request anew from the
/// current pinned file, then compare byte-for-byte.
/// Invoke before any future execution, *in addition* to core approved dispatch checks.
/// This is still only an observation, never a safe write authorization by itself.
pub async fn revalidate(
    store: &Store,
    request: &ApprovalRequest,
) -> anyhow::Result<FileEditReview> {
    #[cfg(target_os = "linux")]
    {
        let params = decode(request)?;
        let persisted = store.approval(&request.invocation_id).await?;
        anyhow::ensure!(
            persisted.request == *request,
            "persisted file edit request changed"
        );
        let reg = store.registered_workspace(&request.scope).await?;
        anyhow::ensure!(
            reg.root == params.registration_root
                && reg.descriptor == params.registration_descriptor,
            "file edit registration changed"
        );
        let fresh = preflight(
            store,
            &request.scope,
            FileReplacement {
                invocation_id: request.invocation_id.clone(),
                path: request.target.clone(),
                replacement: params.replacement,
            },
        )
        .await?;
        anyhow::ensure!(
            fresh == *request,
            "file edit before-state or identity changed"
        );
        inspect(request)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (store, request);
        anyhow::bail!("file edit revalidation unavailable")
    }
}
