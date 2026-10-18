//! Standalone trusted-owner interaction, not a tool offer or effect dispatcher.
//! Sensitive review bytes go only to the selected stdout, never back into Store.
use std::io::{self, Read, Write};

use anyhow::{Result, ensure};
use demi_core::{ParkedApproval, Store};
use demi_workspace::file_edit::{self, FileEditReview, model};

const MAX_REVIEW_BYTES: usize = 64 * 1024;
const MAX_INPUT_BYTES: usize = 32;
// Reserve space for the fixed final status/error, so the entire interaction is bounded.
const STATUS_RESERVE: usize = 512;
const PROMPT: &str = "Decision (approve / deny / abort; EOF aborts):\n";

fn unavailable() -> anyhow::Error {
    anyhow::anyhow!("file-edit review unavailable; no decision recorded")
}

/// All errors crossing this command boundary are fixed host text, never OS/Store errors.
pub async fn run(store: &Store, approval_id: &str) -> Result<()> {
    let parked = store
        .parked_approval(approval_id)
        .await
        .map_err(|_| unavailable())?;
    // A raw Store request is not necessarily a typed file edit. Never render its JSON.
    let review = file_edit::inspect(&parked.approval.request).map_err(|_| unavailable())?;
    let root = store
        .registered_workspace(&parked.approval.request.scope)
        .await
        .ok()
        .map(|registration| registration.root);
    let fresh = model::revalidate_parked(store, approval_id)
        .await
        .is_ok_and(|current| current == review);
    let text = render(&parked, &review, root.as_deref(), fresh)?;

    // No transaction or async executor thread is held across the owner's wait.
    // Flush the complete bounded review and prompt before reading even one byte.
    let choice = tokio::task::spawn_blocking(move || -> io::Result<Choice> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(text.as_bytes())?;
        stdout.flush()?;
        drop(stdout);
        read_choice(&mut io::stdin().lock())
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;

    let status = match choice {
        Choice::Abort => "Aborted; no decision recorded.\n",
        Choice::Invalid => {
            anyhow::bail!("invalid or oversized decision; no decision recorded")
        }
        Choice::Deny => {
            // Denial must remain possible when the file/root/policy or mapping is stale.
            // Core alone checks pending/live state, conflicts and repeated-denial semantics.
            store
                .deny_parked_approval(approval_id)
                .await
                .map_err(|_| anyhow::anyhow!("denial rejected; no decision recorded"))?;
            "Denied; no effect executed or follow-up scheduled.\n"
        }
        Choice::Approve => {
            ensure!(
                fresh,
                "approval unavailable: stored proposal is stale or unverified; no decision recorded"
            );
            let current = store
                .parked_approval(approval_id)
                .await
                .map_err(|_| unavailable())?;
            ensure!(
                same_proposal(&parked, &current),
                "approval rejected: proposal changed; no decision recorded"
            );
            let current_review =
                model::revalidate_parked(store, approval_id)
                    .await
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "approval rejected: fresh validation failed; no decision recorded"
                        )
                    })?;
            ensure!(
                current_review == review,
                "approval rejected: review changed; no decision recorded"
            );
            // This final exact-request kernel gate also checks the live run/grant fence.
            // Approval is NOT start: keep WaitingApproval/Intent, with no tool-result pair.
            store
                .approve_parked_approval(&parked.approval.request)
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "approval rejected by current kernel state; no decision recorded"
                    )
                })?;
            "Approved exact stored request; still parked. Approval is not execution.\n"
        }
    };
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(status.as_bytes())?;
        stdout.flush()
    })
    .await
    .map_err(|_| anyhow::anyhow!("review status output unavailable; inspect persisted decision"))?
    .map_err(|_| anyhow::anyhow!("review status output unavailable; inspect persisted decision"))
}

pub(super) fn same_proposal(before: &ParkedApproval, after: &ParkedApproval) -> bool {
    before.approval.request == after.approval.request
        && before.approval.sequence == after.approval.sequence
        && before.approval.agent_id == after.approval.agent_id
        && before.approval.run_id == after.approval.run_id
        && before.approval.grant_epoch == after.approval.grant_epoch
        && before.provider_invocation_id == after.provider_invocation_id
        && before.call_id == after.call_id
}

pub(super) struct ReviewText<const LIMIT: usize = MAX_REVIEW_BYTES>(pub(super) String);
impl<const LIMIT: usize> ReviewText<LIMIT> {
    pub(super) fn push(&mut self, text: &str) -> Result<()> {
        ensure!(
            self.0.len() + text.len() <= LIMIT - STATUS_RESERVE,
            "review exceeds output bound; no decision recorded"
        );
        self.0.push_str(text);
        Ok(())
    }

    pub(super) fn field(&mut self, name: &str, value: &str) -> Result<()> {
        self.push(name)?;
        self.push(": \"")?;
        // Rust-style visible escapes, including ALL non-ASCII, DEL, ANSI and bidi.
        // Escape quotes/backslashes too, so data cannot forge field boundaries.
        for character in value.chars() {
            for escaped in character.escape_default() {
                let mut bytes = [0; 4];
                self.push(escaped.encode_utf8(&mut bytes))?;
            }
        }
        self.push("\"\n")
    }
}

fn render(
    parked: &ParkedApproval,
    review: &FileEditReview,
    root: Option<&str>,
    fresh: bool,
) -> Result<String> {
    let mut out = ReviewText::<MAX_REVIEW_BYTES>(String::new());
    out.push("WARNING: PRIVATE, SENSITIVE, UNREDACTED whole-file owner review.\nThis output may contain secrets. Send it only to your selected private stdout.\nSame-user CLI/stdin is trusted, not proof of physical user presence.\nApproval is not execution. No runtime/provider is started by this command.\n\nStored proposal metadata (not fresh filesystem or authorization evidence):\n")?;
    let approval = &parked.approval;
    let request = &approval.request;
    for (name, value) in [
        (
            "Approval / unsafe invocation ID",
            request.invocation_id.as_str(),
        ),
        ("Agent ID", approval.agent_id.as_str()),
        ("Run ID", approval.run_id.as_str()),
        (
            "Provider invocation ID",
            parked.provider_invocation_id.as_str(),
        ),
        ("Original provider call ID", parked.call_id.as_str()),
        ("Scope", request.scope.as_str()),
        ("Target", request.target.as_str()),
        ("Operation", request.operation.as_str()),
        ("Version", request.version.as_str()),
    ] {
        out.field(name, value)?;
    }
    out.field("Persisted decision", &format!("{:?}", approval.decision))?;
    out.field(
        "Persisted invocation state",
        &format!("{:?}", approval.invocation_state),
    )?;
    match root {
        Some(root) => out.field("Registered root (stored, not freshly verified)", root)?,
        None => out.push("Registered root: unavailable\n")?,
    }
    out.push("\nStored validated whole-file diff (escaped data, not current file contents):\n")?;
    // inspect recomputes this host-structured diff. No arbitrary data newline or escape
    // sequence may reach the terminal, even if that contract is accidentally weakened.
    ensure!(
        review
            .diff
            .bytes()
            .all(|byte| byte == b'\n' || (b' '..=b'~').contains(&byte)),
        "unsafe review encoding; no decision recorded"
    );
    out.push(&review.diff)?;
    if fresh {
        out.push("\nFresh validation: matched original provider mapping, registered root, active path policy and exact file before-state.\nThis is an observation, not live run/grant authorization or a filesystem lock.\nApprove rechecks after input; the kernel then checks live run/grant state.\n")?;
    } else {
        out.push("\nFresh validation: STALE OR UNAVAILABLE (mapping, root, policy or file).\nStored diff above is historical only. APPROVE DISABLED; only deny / abort allowed.\n")?;
    }
    out.push(PROMPT)?;
    Ok(out.0)
}

#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Approve,
    Deny,
    Abort,
    Invalid,
}

fn read_choice(input: &mut impl Read) -> io::Result<Choice> {
    let mut line = [0; MAX_INPUT_BYTES];
    let mut length = 0;
    loop {
        let mut byte = [0];
        match input.read(&mut byte) {
            Ok(0) => return Ok(Choice::Abort), // EOF, including an unterminated choice.
            Ok(_) if byte[0] == b'\n' => break,
            Ok(_) if length == line.len() => return Ok(Choice::Invalid),
            Ok(_) => {
                line[length] = byte[0];
                length += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(match &line[..length] {
        b"approve" => Choice::Approve,
        b"deny" => Choice::Deny,
        b"abort" => Choice::Abort,
        _ => Choice::Invalid,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choice_input_is_strict_bounded_and_eof_never_approves() {
        for (input, choice) in [
            (&b"approve\n"[..], Choice::Approve),
            (&b"deny\n"[..], Choice::Deny),
            (&b"abort\n"[..], Choice::Abort),
            (&b""[..], Choice::Abort),
            (&b"approve"[..], Choice::Abort),
            (&b"Approve\n"[..], Choice::Invalid),
            (&b" approve\n"[..], Choice::Invalid),
            (&b"approve\0\n"[..], Choice::Invalid),
            (&b"\xff\n"[..], Choice::Invalid),
        ] {
            assert_eq!(read_choice(&mut &input[..]).unwrap(), choice);
        }
        let input = [b'a'; MAX_INPUT_BYTES * 4];
        let mut remaining = &input[..];
        assert_eq!(read_choice(&mut remaining).unwrap(), Choice::Invalid);
        assert_eq!(input.len() - remaining.len(), MAX_INPUT_BYTES + 1);
    }

    #[test]
    fn metadata_is_visibly_escaped_and_budget_failure_does_not_truncate() {
        let mut text = ReviewText::<MAX_REVIEW_BYTES>(String::new());
        text.field("field", "a\n\r\t\x1b\x7f\u{202e}é\"\\").unwrap();
        assert_eq!(
            text.0,
            "field: \"a\\n\\r\\t\\u{1b}\\u{7f}\\u{202e}\\u{e9}\\\"\\\\\"\n"
        );
        assert!(
            text.0
                .bytes()
                .all(|b| b == b'\n' || (b' '..=b'~').contains(&b))
        );
        assert!(text.push(&"x".repeat(MAX_REVIEW_BYTES)).is_err());
        assert!(!text.0.contains('x'));
    }
}
