//! Trusted private owner stdin/stdout, not authenticated human presence or a tool.
use super::approval_review::{ReviewText, same_proposal};
use anyhow::{Result, ensure};
use demi_core::{ParkedApproval, Store};
use demi_workspace::process::{self, ProcessReview, model};
use std::io::{self, Read, Write};
const MAX_REVIEW: usize = 128 * 1024;
const MAX_LINE: usize = 64;
const STEPS: [&str; 4] = [
    "ack-ambient-authority",
    "ack-unrestricted-network",
    "ack-provider-output",
    "approve",
];
fn unavailable() -> anyhow::Error {
    anyhow::anyhow!("process review unavailable; no decision recorded")
}

pub async fn run(store: &Store, id: &str) -> Result<()> {
    let parked = store.parked_approval(id).await.map_err(|_| unavailable())?;
    // Reject malformed/unsupported typed requests before any private output or prompt.
    let review = process::inspect(&parked.approval.request).map_err(|_| unavailable())?;
    let fresh = model::revalidate_parked(store, id)
        .await
        .is_ok_and(|current| current == review);
    let text = render(&parked, &review, fresh).map_err(|_| unavailable())?;
    // Exclusive Store ownership spans the input wait, never a SQLite transaction.
    let choice = tokio::task::spawn_blocking(move || -> io::Result<Choice> {
        let mut out = io::stdout().lock();
        out.write_all(text.as_bytes())?;
        out.flush()?;
        drop(out);
        read_consent(&mut io::stdin().lock(), &mut io::stdout().lock())
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    let status = match choice {
        Choice::Abort => "Aborted; no decision recorded.\n",
        Choice::Invalid => {
            anyhow::bail!("invalid or oversized process consent; no decision recorded")
        }
        Choice::Deny => {
            store
                .deny_parked_approval(id)
                .await
                .map_err(|_| anyhow::anyhow!("process denial rejected; no decision recorded"))?;
            "Denied; no effect executed or follow-up scheduled.\n"
        }
        Choice::Approve => {
            ensure!(
                fresh,
                "process approval unavailable: stale or unverified proposal; no decision recorded"
            );
            let current = store.parked_approval(id).await.map_err(|_| unavailable())?;
            ensure!(
                same_proposal(&parked, &current),
                "process approval rejected: proposal changed; no decision recorded"
            );
            let current_review = model::revalidate_parked(store, id).await.map_err(|_| {
                anyhow::anyhow!(
                    "process approval rejected: fresh validation failed; no decision recorded"
                )
            })?;
            ensure!(
                current_review == review,
                "process approval rejected: review changed; no decision recorded"
            );
            store
                .approve_parked_approval(&parked.approval.request)
                .await
                .map_err(|_| {
                    anyhow::anyhow!(
                        "process approval rejected by current kernel state; no decision recorded"
                    )
                })?;
            "Approved exact stored request and all three required terms; still parked. Approval is not execution.\n"
        }
    };
    match tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(status.as_bytes())?;
        out.flush()
    })
    .await
    {
        Ok(Ok(())) => Ok(()),
        _ => anyhow::bail!("process review status output unavailable; inspect persisted decision"),
    }
}
fn render(parked: &ParkedApproval, review: &ProcessReview, fresh: bool) -> Result<String> {
    let mut out = ReviewText::<MAX_REVIEW>(String::new());
    out.push("WARNING: PRIVATE, SENSITIVE, UNREDACTED owner review. Use private stdout only.\nSame-user stdin is trusted, not authenticated human presence. Close TUI first.\nApproval is inert: no runtime, process or provider is started.\n\n")?;
    out.push(process::AUTHORITY_WARNING)?;
    out.push("\n\nExact immutable stored request (historical until freshly revalidated):\n")?;
    let a = &parked.approval;
    for (name, value) in [
        (
            "Approval / unsafe invocation ID",
            a.request.invocation_id.as_str(),
        ),
        ("Agent ID", a.agent_id.as_str()),
        ("Run ID", a.run_id.as_str()),
        (
            "Provider invocation ID",
            parked.provider_invocation_id.as_str(),
        ),
        ("Original provider call ID", parked.call_id.as_str()),
        ("Scope", a.request.scope.as_str()),
        ("Executable / argv[0]", a.request.target.as_str()),
        ("Operation", a.request.operation.as_str()),
        ("Version", a.request.version.as_str()),
        (
            "cwd (initial directory, NOT confinement)",
            review.parameters.registration_root.as_str(),
        ),
    ] {
        out.field(name, value)?;
    }
    out.field("Persisted decision", &format!("{:?}", a.decision))?;
    out.field(
        "Persisted invocation state",
        &format!("{:?}", a.invocation_state),
    )?;
    // Canonical full parameters include every argv/env entry, pinned executable identity,
    // complete policy/root descriptor, timeout, limits version and immutable terms.
    // Escape the whole object: nothing is truncated or interpreted by the terminal.
    let parameters = std::str::from_utf8(&a.request.parameters).map_err(|_| unavailable())?;
    out.field("Full argv, environment, policy, identity, limits and required acknowledgments (canonical JSON)", parameters)?;
    out.push("Limits: null stdin; 4096 captured bytes per stream (2048 head + 2048 tail); 1 MiB combined emitted-byte limit; approved wall timeout; per-process CPU ceil(timeout_ms/1000), hard +1 second; core dumps disabled.\nCleanup: group TERM, 250 ms grace then KILL; 1000 ms bounded pipe drain; direct child reap and joined worker required. No aggregate CPU/RSS/process/disk quota or guaranteed descendant containment.\n")?;
    out.push(if fresh {
        "Fresh validation: original mapping, registration, policy and executable identity matched. Observation is not run/grant authority or a filesystem lock. Rechecked after all input.\n"
    } else {
        "Fresh validation: STALE OR UNAVAILABLE. Approval disabled; deny / abort remain available.\n"
    })?;
    // Prompts and status are fixed small text within the reserved output budget.
    Ok(out.0)
}
#[derive(Debug, PartialEq, Eq)]
enum Choice {
    Approve,
    Deny,
    Abort,
    Invalid,
}
fn read_consent(input: &mut impl Read, output: &mut impl Write) -> io::Result<Choice> {
    for expected in STEPS {
        writeln!(output, "Enter {expected} (or deny / abort; EOF aborts):")?;
        output.flush()?;
        let mut line = [0; MAX_LINE];
        let mut len = 0;
        loop {
            let mut byte = [0];
            match input.read(&mut byte) {
                Ok(0) => return Ok(Choice::Abort),
                Ok(_) if byte[0] == b'\n' => break,
                Ok(_) if len == MAX_LINE => return Ok(Choice::Invalid),
                Ok(_) => {
                    line[len] = byte[0];
                    len += 1;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        match &line[..len] {
            b"deny" => return Ok(Choice::Deny),
            b"abort" => return Ok(Choice::Abort),
            actual if actual == expected.as_bytes() => {}
            _ => return Ok(Choice::Invalid),
        }
    }
    Ok(Choice::Approve)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_separate_newline_consent_and_no_partial_approval() {
        let full = STEPS.join("\n") + "\n";
        assert_eq!(
            read_consent(&mut full.as_bytes(), &mut Vec::new()).unwrap(),
            Choice::Approve
        );
        for i in 0..4 {
            let prefix = STEPS[..i]
                .iter()
                .map(|s| format!("{s}\n"))
                .collect::<String>();
            for (last, expected) in [
                ("", Choice::Abort),
                ("approve", Choice::Abort),
                ("deny\n", Choice::Deny),
                ("abort\n", Choice::Abort),
                ("approve \n", Choice::Invalid),
                ("approve\r\n", Choice::Invalid),
                ("\u{ff}\n", Choice::Invalid),
            ] {
                let text = prefix.clone() + last;
                assert_eq!(
                    read_consent(&mut text.as_bytes(), &mut Vec::new()).unwrap(),
                    expected
                );
            }
            let text = prefix.clone() + STEPS[i];
            assert_eq!(
                read_consent(&mut text.as_bytes(), &mut Vec::new()).unwrap(),
                Choice::Abort
            );
            let text = prefix + &"a".repeat(65);
            assert_eq!(
                read_consent(&mut text.as_bytes(), &mut Vec::new()).unwrap(),
                Choice::Invalid
            );
        }
    }
}
