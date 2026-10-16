//! Public proposal admission and runtime-stage fixtures. Offline, no unsafe executor.
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalRequest, Command, EffectClass, EffectKind, InvocationIntent,
    InvocationState, ProposedToolCall, Provider, ProviderRequest, ProviderResponse,
    ProviderSelection, ProviderUsage, RootPolicy, RunAuthority, Runtime, RuntimeConfig, Store,
    ToolDefinition, TurnOutcome, TurnResult, Work, WriteProposal, WriteProposalAdvertisement,
    WriteProposalHost,
};
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, broadcast, mpsc},
    time::{sleep, timeout},
};

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
async fn root(s: &Store, name: &str, ready: bool) -> String {
    let id = s
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    if ready {
        send(s, &id).await;
    }
    id
}
async fn send(s: &Store, id: &str) {
    s.execute(
        &format!("send-{id}"),
        Command::Send {
            target_id: id.into(),
            source_id: None,
            text: "begin".into(),
        },
    )
    .await
    .unwrap();
}
async fn child(s: &Store, parent: &str, name: &str) -> String {
    s.execute(
        &format!("spawn-{name}"),
        Command::Spawn {
            parent_id: parent.into(),
            name: name.into(),
            prompt: "work".into(),
        },
    )
    .await
    .unwrap()
    .agent_id
}
async fn grant(s: &Store, id: &str) {
    s.set_effect_grant(id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
}
fn selection() -> ProviderSelection {
    ProviderSelection {
        provider: "offline".into(),
        model: "fixture".into(),
    }
}
fn response() -> ProviderResponse {
    ProviderResponse {
        text: "review proposed change".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: "unrelated wire/call 🍰".into(),
            name: "replace_file".into(),
            arguments_json: r#"{"path":"target"}"#.into(),
        }],
    }
}
fn request(p: &WriteProposal) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: p.approval_id().into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "target".into(),
        parameters: b"private preflight before and diff".to_vec(),
        version: "v1".into(),
        scope: p.scope().into(),
    }
}
async fn started(
    s: &Store,
    id: &str,
    provider_id: &str,
    class: EffectClass,
    start: bool,
) -> RunAuthority {
    let (work, auth) = s.claim_authorized(id).await.unwrap().unwrap();
    let intent = InvocationIntent {
        id: provider_id.into(),
        run_id: work.run_id,
        agent_id: id.into(),
        generation: work.generation,
        class,
        version: "v1".into(),
        target: "fixture".into(),
        scope: "provider".into(),
        policy: "explicit".into(),
        operation_fingerprint: provider_id.into(),
        recipient_key: None,
        retry_of: None,
    };
    s.prepare_provider_invocation(intent, Some(selection()))
        .await
        .unwrap();
    if start {
        assert!(s.start_invocation(provider_id).await.unwrap());
    }
    auth
}
async fn until_state(s: &Store, id: &str, state: AgentState) {
    timeout(Duration::from_secs(5), async {
        while s.snapshot(id).await.unwrap().agent.state != state {
            sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
}
async fn reopen(path: &Path) -> Store {
    timeout(Duration::from_secs(5), async {
        loop {
            match Store::open(path).await {
                Ok(s) => return s,
                Err(e) if e.to_string().contains("already open") => {
                    sleep(Duration::from_millis(2)).await
                }
                Err(e) => panic!("reopen: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn no_approval(s: &Store, id: &str) {
    assert!(s.approvals(id, 0, 100).await.unwrap().is_empty());
    assert!(
        s.invocations(id, 0, 100)
            .await
            .unwrap()
            .iter()
            .all(|i| i.intent.class != EffectClass::Unsafe)
    );
}

#[tokio::test]
async fn public_admission_checks_real_store_run_provider_and_separate_noninherited_grants() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one", true).await;
    let a = started(
        &s,
        &id,
        "arbitrary provider ID",
        EffectClass::ProviderBillable,
        true,
    )
    .await;
    assert!(
        s.begin_write_proposal(&a, "arbitrary provider ID", response())
            .await
            .is_err()
    );
    s.set_workspace_grant(&id, Some("scope")).await.unwrap();
    s.set_effect_grant(&id, EffectKind::Process, Some("scope"))
        .await
        .unwrap();
    assert!(
        s.begin_write_proposal(&a, "arbitrary provider ID", response())
            .await
            .is_err()
    );
    grant(&s, &id).await;
    let foreign = Store::memory().await.unwrap();
    assert!(
        foreign
            .begin_write_proposal(&a, "arbitrary provider ID", response())
            .await
            .is_err()
    );
    assert!(
        s.begin_write_proposal(&a, "provider:forged-prefix", response())
            .await
            .is_err()
    );
    let c = child(&s, &id, "child").await;
    let ca = started(
        &s,
        &c,
        "independent-child-provider",
        EffectClass::ProviderBillable,
        true,
    )
    .await;
    assert!(
        s.begin_write_proposal(&ca, "independent-child-provider", response())
            .await
            .is_err()
    ); // no inheritance
    grant(&s, &c).await;
    assert!(
        s.begin_write_proposal(&ca, "arbitrary provider ID", response())
            .await
            .is_err()
    );
    assert!(
        s.begin_write_proposal(&a, "independent-child-provider", response())
            .await
            .is_err()
    );
    let p = s
        .begin_write_proposal(&a, "arbitrary provider ID", response())
        .await
        .unwrap();
    assert_eq!(p.scope(), "scope");
    assert_ne!(p.approval_id(), "arbitrary provider ID");
    assert_ne!(p.approval_id(), response().tool_calls[0].id);
    assert!(foreign.write_proposal_live(&p).await.is_err());
    assert!(foreign.park_write_proposal(&p, request(&p)).await.is_err());
    assert!(s.write_proposal_live(&p).await.unwrap());
    no_approval(&s, &id).await;
}

#[tokio::test]
async fn public_admission_rejects_unstarted_wrong_kind_outstanding_and_exhausted_budget() {
    for (class, start) in [
        (EffectClass::ReadOnly, true),
        (EffectClass::ProviderBillable, false),
    ] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        grant(&s, &id).await;
        let a = started(&s, &id, "not-a-live-provider", class, start).await;
        assert!(
            s.begin_write_proposal(&a, "not-a-live-provider", response())
                .await
                .is_err()
        );
        no_approval(&s, &id).await;
    }
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one", true).await;
    grant(&s, &id).await;
    let a = started(&s, &id, "provider", EffectClass::ProviderBillable, true).await;
    let p = s
        .begin_write_proposal(&a, "provider", response())
        .await
        .unwrap();
    s.prepare_approval(&a, request(&p)).await.unwrap();
    assert!(!s.write_proposal_live(&p).await.unwrap());
    assert!(
        s.begin_write_proposal(&a, "provider", response())
            .await
            .is_err()
    );
    assert!(s.park_write_proposal(&p, request(&p)).await.is_err());

    let s = Store::memory().await.unwrap();
    let id = root(&s, "budget", true).await;
    s.set_root_policy(
        &id,
        RootPolicy {
            max_agents: 16,
            max_depth: 4,
            max_pending_mail: 32,
            max_children: 4,
            max_child_turns: 8,
            max_parent_turns: 8,
            max_tool_rounds: 1,
        },
    )
    .await
    .unwrap();
    grant(&s, &id).await;
    let a = started(&s, &id, "first", EffectClass::ProviderBillable, true).await;
    let p = s
        .begin_write_proposal(&a, "first", response())
        .await
        .unwrap();
    s.park_write_proposal(&p, request(&p)).await.unwrap();
    s.deny_parked_approval(p.approval_id()).await.unwrap();
    let a = started(&s, &id, "second", EffectClass::ProviderBillable, true).await;
    let mut next = response();
    next.tool_calls[0].id = "fresh call".into();
    assert!(s.begin_write_proposal(&a, "second", next).await.is_err());
}

#[tokio::test]
async fn public_begin_rejects_ledger_without_provider_selection_and_reused_call_identity() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "ledger-only", true).await;
    grant(&s, &id).await;
    let (work, auth) = s.claim_authorized(&id).await.unwrap().unwrap();
    s.prepare_invocation(InvocationIntent {
        id: "provider:looks-plausible".into(),
        run_id: work.run_id,
        agent_id: id.clone(),
        generation: work.generation,
        class: EffectClass::ProviderBillable,
        version: "v1".into(),
        target: "fixture".into(),
        scope: "provider".into(),
        policy: "explicit".into(),
        operation_fingerprint: "marker".into(),
        recipient_key: None,
        retry_of: None,
    })
    .await
    .unwrap();
    s.start_invocation("provider:looks-plausible")
        .await
        .unwrap();
    assert!(
        s.begin_write_proposal(&auth, "provider:looks-plausible", response())
            .await
            .is_err()
    );
    no_approval(&s, &id).await;

    let s = Store::memory().await.unwrap();
    let id = root(&s, "call-reuse", true).await;
    grant(&s, &id).await;
    let auth = started(&s, &id, "first", EffectClass::ProviderBillable, true).await;
    let p = s
        .begin_write_proposal(&auth, "first", response())
        .await
        .unwrap();
    s.park_write_proposal(&p, request(&p)).await.unwrap();
    s.deny_parked_approval(p.approval_id()).await.unwrap();
    let auth = started(&s, &id, "second", EffectClass::ProviderBillable, true).await;
    assert!(
        s.begin_write_proposal(&auth, "second", response())
            .await
            .is_err()
    );
    let mut fresh = response();
    fresh.tool_calls[0].id = "independent fresh call".into();
    assert!(s.begin_write_proposal(&auth, "second", fresh).await.is_ok());
}

#[tokio::test]
async fn public_proposal_bounds_and_token_request_binding_fail_without_intent() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one", true).await;
    grant(&s, &id).await;
    let a = started(&s, &id, "provider", EffectClass::ProviderBillable, true).await;
    let good = response();
    let mut invalid = Vec::new();
    for call in ["", "bad\ncall", &"c".repeat(129)] {
        let mut r = good.clone();
        r.tool_calls[0].id = call.into();
        invalid.push(r);
    }
    for op in [
        "",
        "x\u{7f}",
        "request_input",
        "read_file",
        &"o".repeat(129),
    ] {
        let mut r = good.clone();
        r.tool_calls[0].name = op.into();
        invalid.push(r);
    }
    for args in [
        "[]",
        "null",
        "{",
        "{} trailing",
        &format!("{{\"x\":\"{}\"}}", "a".repeat(2048)),
    ] {
        let mut r = good.clone();
        r.tool_calls[0].arguments_json = args.into();
        invalid.push(r);
    }
    let mut r = good.clone();
    r.text = "x".repeat(4096);
    invalid.push(r);
    let mut r = good.clone();
    r.text = "\0".into();
    invalid.push(r);
    let mut r = good.clone();
    r.tool_calls.push(r.tool_calls[0].clone());
    invalid.push(r);
    for r in invalid {
        assert!(s.begin_write_proposal(&a, "provider", r).await.is_err());
    }
    let p = s.begin_write_proposal(&a, "provider", good).await.unwrap();
    let base = request(&p);
    let mut changes = Vec::new();
    let mut r = base.clone();
    r.invocation_id = "caller-minted".into();
    changes.push(r);
    let mut r = base.clone();
    r.scope = "other".into();
    changes.push(r);
    let mut r = base.clone();
    r.operation = "other".into();
    changes.push(r);
    let mut r = base.clone();
    r.kind = EffectKind::Process;
    changes.push(r);
    for r in changes {
        assert!(s.park_write_proposal(&p, r).await.is_err());
    }
    no_approval(&s, &id).await;
    let row = s.park_write_proposal(&p, base.clone()).await.unwrap();
    let mut changed = base.clone();
    changed.parameters.push(0);
    assert!(s.park_write_proposal(&p, changed).await.is_err());
    assert_eq!(s.park_write_proposal(&p, base.clone()).await.unwrap(), row);
    s.set_effect_grant(&id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    assert!(!s.write_proposal_live(&p).await.unwrap());
    let fenced = s.park_write_proposal(&p, base).await.unwrap();
    assert_eq!(
        fenced.approval.invocation_state,
        InvocationState::NotStarted
    );
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
}

#[tokio::test]
async fn captured_epoch_rejects_regrant_and_revoke_regrant_before_first_park() {
    for mode in 0..3 {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        grant(&s, &id).await;
        let a = started(&s, &id, "provider", EffectClass::ProviderBillable, true).await;
        let p = s
            .begin_write_proposal(&a, "provider", response())
            .await
            .unwrap();
        if mode == 2 {
            s.execute(
                "cancel",
                Command::Cancel {
                    target_id: id.clone(),
                },
            )
            .await
            .unwrap();
        } else {
            if mode == 1 {
                s.set_effect_grant(&id, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            grant(&s, &id).await;
            // Grant mutation does NOT fence a provider run before an approval exists.
            assert_eq!(
                s.snapshot(&id).await.unwrap().agent.state,
                AgentState::Running
            );
        }
        assert!(!s.write_proposal_live(&p).await.unwrap());
        assert!(s.park_write_proposal(&p, request(&p)).await.is_err());
        no_approval(&s, &id).await;
    }
}

#[tokio::test]
async fn successful_public_route_is_inert_across_reopen_and_denial_orders_exact_pair_before_mail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "one", true).await;
    grant(&s, &id).await;
    let a = started(
        &s,
        &id,
        "arbitrary provider ID",
        EffectClass::ProviderBillable,
        true,
    )
    .await;
    let p = s
        .begin_write_proposal(&a, "arbitrary provider ID", response())
        .await
        .unwrap();
    let req = request(&p);
    let row = s.park_write_proposal(&p, req.clone()).await.unwrap();
    assert_eq!(row.approval.decision, None);
    assert_eq!(row.result, None);
    assert_eq!(row.approval.invocation_state, InvocationState::Intent);
    let entries = s.invocations(&id, 0, 100).await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].state, InvocationState::Succeeded);
    assert_eq!(
        entries[0].provider_turn.as_ref().unwrap().response,
        Some(response())
    );
    s.execute(
        "queued",
        Command::Steer {
            target_id: id.clone(),
            text: "deferred input".into(),
        },
    )
    .await
    .unwrap();
    let c = child(&s, &id, "mail").await;
    let w = s.claim(&c).await.unwrap().unwrap();
    s.finish(&w, "done", false).await.unwrap();
    drop(p);
    drop(a);
    drop(s);
    let s = reopen(&path).await;
    let (h, _) = host(Outcome::Success);
    let rt = Runtime::start_with_write_proposals(
        s.clone(),
        Arc::new(demi_core::ScriptedProvider::new(Duration::ZERO)),
        config(),
        h.clone(),
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(s.parked_approval(&req.invocation_id).await.unwrap(), row);
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    rt.shutdown().await.unwrap();
    s.deny_parked_approval(&req.invocation_id).await.unwrap();
    let snap = s.snapshot(&id).await.unwrap();
    assert_eq!(
        snap.messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user", "user"]
    );
    let pair: serde_json::Value = serde_json::from_str(&snap.messages[2].content).unwrap();
    assert_eq!(pair["call_id"], response().tool_calls[0].id);
    assert_eq!(pair["text"], r#"{"error":"denied"}"#);
    assert_eq!(snap.messages[3].content, "deferred input");
    assert!(snap.messages[4].content.contains("completed"));
}

struct FixtureProvider {
    proposed_agent: String,
    response: ProviderResponse,
    calls: mpsc::UnboundedSender<String>,
}
#[async_trait]
impl Provider for FixtureProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        work: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        let request = request.unwrap();
        assert!(request.tools.iter().all(|t| !matches!(
            t.name.as_str(),
            "replace_file" | "read_file" | "list_files" | "search"
        )));
        let _ = self.calls.send(work.agent.id.clone());
        let mut r = self.response.clone();
        if work.agent.id != self.proposed_agent {
            r.text = "independent reply".into();
            r.tool_calls.clear();
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Error,
    Panic,
    Changed,
}
struct Host {
    calls: AtomicUsize,
    entered: mpsc::UnboundedSender<String>,
    release: Arc<Semaphore>,
    outcome: Outcome,
}
#[async_trait]
impl WriteProposalHost for Host {
    fn operation(&self) -> &str {
        "replace_file"
    }
    async fn preflight(&self, s: &Store, p: &WriteProposal) -> Result<ApprovalRequest> {
        assert!(s.write_proposal_live(p).await?);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut r = request(p);
        let id = r.invocation_id.clone();
        let entered = self.entered.clone();
        let release = self.release.clone();
        // Model an actual blocking preflight: cancellation must not detach this
        // join or free supervisor capacity while it is still observing files.
        tokio::task::spawn_blocking(move || {
            entered.send(id).unwrap();
            tokio::runtime::Handle::current()
                .block_on(timeout(Duration::from_secs(8), release.acquire_owned()))
                .expect("test must release blocking preflight")
                .unwrap()
                .forget();
        })
        .await?;
        match self.outcome {
            Outcome::Success => Ok(r),
            Outcome::Error => Err(anyhow!("private before /root/path secret diff")),
            Outcome::Panic => panic!("private before /root/path secret diff"),
            Outcome::Changed => {
                r.invocation_id = "forged".into();
                Ok(r)
            }
        }
    }
}
fn host(outcome: Outcome) -> (Arc<Host>, mpsc::UnboundedReceiver<String>) {
    let (entered, rx) = mpsc::unbounded_channel();
    (
        Arc::new(Host {
            calls: AtomicUsize::new(0),
            entered,
            release: Arc::new(Semaphore::new(0)),
            outcome,
        }),
        rx,
    )
}
fn provider(
    id: &str,
    response: ProviderResponse,
) -> (Arc<dyn Provider>, mpsc::UnboundedReceiver<String>) {
    let (calls, rx) = mpsc::unbounded_channel();
    (
        Arc::new(FixtureProvider {
            proposed_agent: id.into(),
            response,
            calls,
        }),
        rx,
    )
}
async fn recv(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn runtime_success_uses_same_slot_and_never_approves_dispatches_or_offers_tools() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one", true).await;
    grant(&s, &id).await;
    let (h, mut entered) = host(Outcome::Success);
    let (p, mut calls) = provider(&id, response());
    let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
        .await
        .unwrap();
    let approval_id = recv(&mut entered).await;
    assert_eq!(recv(&mut calls).await, id);
    no_approval(&s, &id).await;
    h.release.add_permits(1);
    until_state(&s, &id, AgentState::WaitingApproval).await;
    let row = s.parked_approval(&approval_id).await.unwrap();
    assert_eq!(row.approval.decision, None);
    assert_eq!(row.result, None);
    assert_eq!(row.approval.invocation_state, InvocationState::Intent);
    assert!(
        rt.dispatch_approved_write(row.approval.request.clone())
            .await
            .is_err()
    );
    s.approve_parked_approval(&row.approval.request)
        .await
        .unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert!(calls.try_recv().is_err());
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn runtime_cancel_regrant_revoke_retain_mapping_capacity_but_other_class_progresses() {
    for is_child in [false, true] {
        for fence in 0..3 {
            let s = Store::memory().await.unwrap();
            let parent = root(&s, "parent", !is_child).await;
            let id = if is_child {
                child(&s, &parent, "mapper").await
            } else {
                parent.clone()
            };
            grant(&s, &id).await;
            let (h, mut entered) = host(Outcome::Success);
            let (p, mut calls) = provider(&id, response());
            let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
                .await
                .unwrap();
            let approval_id = recv(&mut entered).await;
            assert_eq!(recv(&mut calls).await, id);
            if fence == 0 {
                s.execute(
                    "cancel",
                    Command::Cancel {
                        target_id: id.clone(),
                    },
                )
                .await
                .unwrap();
            } else {
                s.set_effect_grant(
                    &id,
                    EffectKind::Write,
                    if fence == 1 { Some("scope") } else { None },
                )
                .await
                .unwrap();
            }
            until_state(
                &s,
                &id,
                if fence == 0 {
                    AgentState::Cancelled
                } else {
                    AgentState::NeedsAttention
                },
            )
            .await;
            let same = if is_child {
                child(&s, &parent, "same-slot").await
            } else {
                root(&s, "same-slot", true).await
            };
            let other = if is_child {
                root(&s, "other-class", true).await
            } else {
                child(&s, &same, "other-class").await
            };
            assert_eq!(recv(&mut calls).await, other);
            until_state(&s, &other, AgentState::Idle).await;
            sleep(Duration::from_millis(15)).await;
            assert!(calls.try_recv().is_err());
            assert_eq!(
                s.snapshot(&same).await.unwrap().agent.state,
                AgentState::Ready
            );
            h.release.add_permits(1);
            assert_eq!(recv(&mut calls).await, same);
            until_state(&s, &same, AgentState::Idle).await;
            assert!(s.parked_approval(&approval_id).await.is_err());
            no_approval(&s, &id).await;
            rt.shutdown().await.unwrap();
        }
    }
}

#[tokio::test]
async fn shutdown_and_drop_fence_discard_late_mapping_and_hold_lease_until_blocking_join() {
    for drop_runtime in [false, true] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        grant(&s, &id).await;
        let (h, mut entered) = host(Outcome::Success);
        let (p, mut calls) = provider(&id, response());
        let rt = Runtime::start_with_write_proposals(s.clone(), p.clone(), config(), h.clone())
            .await
            .unwrap();
        let approval_id = recv(&mut entered).await;
        assert_eq!(recv(&mut calls).await, id);
        let shutdown = if drop_runtime {
            drop(rt);
            None
        } else {
            Some(tokio::spawn(rt.shutdown()))
        };
        until_state(&s, &id, AgentState::NeedsAttention).await;
        assert!(
            Runtime::start_with_write_proposals(s.clone(), p.clone(), config(), h.clone())
                .await
                .is_err()
        );
        if let Some(task) = &shutdown {
            assert!(!task.is_finished());
        }
        let other = root(&s, "not-during-drain", true).await;
        sleep(Duration::from_millis(15)).await;
        assert!(calls.try_recv().is_err());
        h.release.add_permits(1);
        if let Some(task) = shutdown {
            task.await.unwrap().unwrap();
        }
        let next = timeout(Duration::from_secs(5), async {
            loop {
                match Runtime::start_with_write_proposals(s.clone(), p.clone(), config(), h.clone())
                    .await
                {
                    Ok(rt) => break rt,
                    Err(_) => sleep(Duration::from_millis(2)).await,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(recv(&mut calls).await, other);
        until_state(&s, &other, AgentState::Idle).await;
        assert!(s.parked_approval(&approval_id).await.is_err());
        no_approval(&s, &id).await;
        assert_eq!(h.calls.load(Ordering::SeqCst), 1);
        next.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn host_error_panic_and_changed_request_are_sanitized_per_agent_failures() {
    for outcome in [Outcome::Error, Outcome::Panic, Outcome::Changed] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        grant(&s, &id).await;
        let (h, mut entered) = host(outcome);
        let (p, mut calls) = provider(&id, response());
        let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
            .await
            .unwrap();
        recv(&mut entered).await;
        recv(&mut calls).await;
        let independent = child(&s, &id, "independent").await;
        assert_eq!(recv(&mut calls).await, independent);
        h.release.add_permits(1);
        until_state(&s, &id, AgentState::NeedsAttention).await;
        no_approval(&s, &id).await;
        let data = format!(
            "{:?}{:?}{:?}",
            s.events(0, 100).await.unwrap(),
            s.snapshot(&id).await.unwrap(),
            s.invocations(&id, 0, 100).await.unwrap()
        );
        assert!(!data.contains("private before"));
        assert!(!data.contains("/root/path"));
        rt.shutdown().await.unwrap();
    }
}

struct InvalidHost(String);
#[async_trait]
impl WriteProposalHost for InvalidHost {
    fn operation(&self) -> &str {
        &self.0
    }
    async fn preflight(&self, _: &Store, _: &WriteProposal) -> Result<ApprovalRequest> {
        unreachable!()
    }
}
#[tokio::test]
async fn invalid_host_configuration_precedes_recovery_and_started_provider_is_never_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "one", true).await;
    let a = started(
        &s,
        &id,
        "arbitrary-started-provider",
        EffectClass::ProviderBillable,
        true,
    )
    .await;
    let (p, mut calls) = provider(&id, response());
    for operation in [
        "",
        " \t",
        "bad\nname",
        "request_input",
        "spawn_agent",
        "await_agent",
        "message_agent",
        "read_file",
        "list_files",
        "search",
        &"o".repeat(129),
    ] {
        assert!(
            Runtime::start_with_write_proposals(
                s.clone(),
                p.clone(),
                config(),
                Arc::new(InvalidHost(operation.into()))
            )
            .await
            .is_err()
        );
        assert_eq!(
            s.snapshot(&id).await.unwrap().agent.state,
            AgentState::Running
        );
    }
    drop(a);
    drop(s);
    let s = reopen(&path).await;
    let (h, _) = host(Outcome::Success);
    let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h)
        .await
        .unwrap();
    until_state(&s, &id, AgentState::NeedsAttention).await;
    sleep(Duration::from_millis(15)).await;
    assert!(calls.try_recv().is_err());
    assert_eq!(
        s.invocations(&id, 0, 100).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    no_approval(&s, &id).await;
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn malformed_unsupported_multiple_and_control_results_keep_conservative_existing_handling() {
    for case in 0..7 {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        if case != 5 {
            grant(&s, &id).await;
        }
        let mut r = response();
        match case {
            0 => r.tool_calls[0].name = "unsupported".into(),
            1 => r.tool_calls.push(r.tool_calls[0].clone()),
            2 => r.tool_calls[0].arguments_json = "[]".into(),
            3 => r.tool_calls[0].id = "bad\ncall".into(),
            4 => r.text = "x".repeat(4096),
            5 => {} // no Write grant
            6 => {
                r.tool_calls[0].name = "request_input".into();
                r.tool_calls[0].arguments_json = r#"{"question":"Owner question?"}"#.into();
            }
            _ => unreachable!(),
        }
        let (p, _) = provider(&id, r);
        let (h, _) = host(Outcome::Success);
        let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
            .await
            .unwrap();
        until_state(
            &s,
            &id,
            if case == 6 {
                AgentState::WaitingInput
            } else {
                AgentState::NeedsAttention
            },
        )
        .await;
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);
        no_approval(&s, &id).await;
        rt.shutdown().await.unwrap();
    }
}

fn advertisement() -> WriteProposalAdvertisement {
    WriteProposalAdvertisement {
        scope: "scope".into(),
        definition: ToolDefinition {
            name: "replace_file".into(),
            description: "Request approval, never execute".into(),
            parameters_json: r#"{"type":"object","properties":{},"additionalProperties":false}"#
                .into(),
        },
    }
}
struct AdvertisedHost {
    inner: Arc<Host>,
    selected: Mutex<WriteProposalAdvertisement>,
    snapshots: AtomicUsize,
}
#[async_trait]
impl WriteProposalHost for AdvertisedHost {
    fn operation(&self) -> &str {
        "replace_file"
    }
    fn advertisement(&self) -> Option<WriteProposalAdvertisement> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Some(self.selected.lock().unwrap().clone())
    }
    async fn preflight(&self, s: &Store, p: &WriteProposal) -> Result<ApprovalRequest> {
        self.inner.preflight(s, p).await
    }
}
fn advertised() -> (Arc<AdvertisedHost>, mpsc::UnboundedReceiver<String>) {
    let (inner, entered) = host(Outcome::Success);
    (
        Arc::new(AdvertisedHost {
            inner,
            selected: Mutex::new(advertisement()),
            snapshots: AtomicUsize::new(0),
        }),
        entered,
    )
}
struct CapturedProvider {
    requests: mpsc::UnboundedSender<ProviderRequest>,
    release: Option<Arc<Semaphore>>,
    propose: bool,
}
#[async_trait]
impl Provider for CapturedProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(selection())
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        request: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        self.requests.send(request.unwrap()).unwrap();
        if let Some(release) = &self.release {
            release.acquire().await.unwrap().forget();
        }
        let mut r = response();
        if !self.propose {
            r.tool_calls.clear();
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
fn captured(
    propose: bool,
    release: Option<Arc<Semaphore>>,
) -> (Arc<dyn Provider>, mpsc::UnboundedReceiver<ProviderRequest>) {
    let (requests, rx) = mpsc::unbounded_channel();
    (
        Arc::new(CapturedProvider {
            requests,
            release,
            propose,
        }),
        rx,
    )
}
async fn captured_request(rx: &mut mpsc::UnboundedReceiver<ProviderRequest>) -> ProviderRequest {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
}
fn offers(request: &ProviderRequest) -> usize {
    assert!(
        request
            .tools
            .iter()
            .all(|t| !matches!(t.name.as_str(), "read_file" | "list_files" | "search"))
    );
    request
        .tools
        .iter()
        .filter(|t| t.name == "replace_file")
        .count()
}

#[tokio::test]
async fn invalid_advertisement_is_safe_and_precedes_all_recovery_or_scheduling() {
    let s = Store::memory().await.unwrap();
    let running = root(&s, "running", true).await;
    let _authority = started(
        &s,
        &running,
        "started-provider",
        EffectClass::ProviderBillable,
        true,
    )
    .await;
    let ready = root(&s, "ready", true).await;
    let before = format!(
        "{:?}{:?}{:?}{:?}",
        s.agents().await.unwrap(),
        s.events(0, 100).await.unwrap(),
        s.invocations(&running, 0, 100).await.unwrap(),
        s.snapshot(&ready).await.unwrap()
    );
    let (h, _) = advertised();
    let (p, mut requests) = captured(false, None);
    let mut invalid = Vec::new();
    for scope in ["", "   ", "bad\n", &"s".repeat(129)] {
        let mut a = advertisement();
        a.scope = scope.into();
        invalid.push(a);
    }
    for name in ["other", "request_input", "read_file"] {
        let mut a = advertisement();
        a.definition.name = name.into();
        invalid.push(a);
    }
    for description in ["", "\0private", &"d".repeat(2049)] {
        let mut a = advertisement();
        a.definition.description = description.into();
        invalid.push(a);
    }
    for schema in [
        "{private",
        "[]",
        "true",
        "{}",
        r#"{"type":"string"}"#,
        r#"{"type":"object"} trailing"#,
        &" ".repeat(4097),
    ] {
        let mut a = advertisement();
        a.definition.parameters_json = schema.into();
        invalid.push(a);
    }
    for a in invalid {
        *h.selected.lock().unwrap() = a;
        let error = Runtime::start_with_write_proposals(s.clone(), p.clone(), config(), h.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(format!("{error:#}"), "invalid write proposal advertisement");
        assert_eq!(
            before,
            format!(
                "{:?}{:?}{:?}{:?}",
                s.agents().await.unwrap(),
                s.events(0, 100).await.unwrap(),
                s.invocations(&running, 0, 100).await.unwrap(),
                s.snapshot(&ready).await.unwrap()
            )
        );
    }
    assert!(requests.try_recv().is_err());
    assert_eq!(h.inner.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn actual_requests_filter_exact_noninherited_write_grants_each_turn_and_default_off() {
    for mode in 0..3 {
        // default runtime, compatible unadvertised host, explicit offer
        let s = Store::memory().await.unwrap();
        let parent = root(&s, "parent", true).await;
        grant(&s, &parent).await;
        let mut ids = Vec::new();
        for case in 0..6 {
            let id = child(&s, &parent, &format!("case-{case}")).await;
            match case {
                0 => {}
                1 => s.set_workspace_grant(&id, Some("scope")).await.unwrap(),
                2 => s
                    .set_effect_grant(&id, EffectKind::Process, Some("scope"))
                    .await
                    .unwrap(),
                3 => {
                    grant(&s, &id).await;
                    s.set_effect_grant(&id, EffectKind::Write, None)
                        .await
                        .unwrap();
                }
                4 => s
                    .set_effect_grant(&id, EffectKind::Write, Some("other-scope"))
                    .await
                    .unwrap(),
                5 => grant(&s, &id).await,
                _ => unreachable!(),
            }
            ids.push(id);
        }
        let (h, _) = advertised();
        let (p, mut requests) = captured(false, None);
        let rt = match mode {
            0 => Runtime::start(s.clone(), p, config()).await,
            1 => Runtime::start_with_write_proposals(s.clone(), p, config(), h.inner.clone()).await,
            _ => Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone()).await,
        }
        .unwrap();
        for _ in 0..7 {
            let r = captured_request(&mut requests).await;
            let allowed = mode == 2 && (r.agent_id == parent || r.agent_id == ids[5]);
            assert_eq!(offers(&r), usize::from(allowed));
            if allowed {
                assert_eq!(r.tools.last().unwrap(), &advertisement().definition);
            }
            until_state(&s, &r.agent_id, AgentState::Idle).await;
        }
        if mode == 2 {
            // The snapshot is immutable, but grants must be queried on every turn.
            h.selected.lock().unwrap().scope = "other-scope".into();
            s.set_effect_grant(&parent, EffectKind::Write, None)
                .await
                .unwrap();
            grant(&s, &ids[0]).await;
            for id in [&parent, &ids[0]] {
                s.execute(
                    &format!("again-{id}"),
                    Command::Send {
                        target_id: id.clone(),
                        source_id: None,
                        text: "again".into(),
                    },
                )
                .await
                .unwrap();
            }
            for _ in 0..2 {
                let r = captured_request(&mut requests).await;
                assert_eq!(offers(&r), usize::from(r.agent_id == ids[0]));
                until_state(&s, &r.agent_id, AgentState::Idle).await;
            }
            assert_eq!(h.snapshots.load(Ordering::SeqCst), 1);
        }
        rt.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn changed_grant_after_offer_is_rejected_before_host_preflight() {
    for scope in [Some("other-scope"), None] {
        let s = Store::memory().await.unwrap();
        let id = root(&s, "one", true).await;
        grant(&s, &id).await;
        let (h, mut entered) = advertised();
        let release = Arc::new(Semaphore::new(0));
        let (p, mut requests) = captured(true, Some(release.clone()));
        let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
            .await
            .unwrap();
        assert_eq!(offers(&captured_request(&mut requests).await), 1);
        // Provider-response barrier: the original scope stays selected even if
        // the host's advertisement mutates to agree with the unauthorized grant.
        h.selected.lock().unwrap().scope = "other-scope".into();
        s.set_effect_grant(&id, EffectKind::Write, scope)
            .await
            .unwrap();
        release.add_permits(1);
        until_state(&s, &id, AgentState::NeedsAttention).await;
        rt.shutdown().await.unwrap();
        assert_eq!(h.inner.calls.load(Ordering::SeqCst), 0);
        assert!(entered.try_recv().is_err());
        no_approval(&s, &id).await;
    }
}

#[tokio::test]
async fn advertised_preflight_retains_captured_epoch_and_cannot_park_after_regrant() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "one", true).await;
    grant(&s, &id).await;
    let (h, mut entered) = advertised();
    let (p, mut requests) = captured(true, None);
    let rt = Runtime::start_with_write_proposals(s.clone(), p, config(), h.clone())
        .await
        .unwrap();
    assert_eq!(offers(&captured_request(&mut requests).await), 1);
    recv(&mut entered).await; // deterministic host-preflight barrier
    grant(&s, &id).await;
    h.inner.release.add_permits(1);
    until_state(&s, &id, AgentState::NeedsAttention).await;
    rt.shutdown().await.unwrap();
    no_approval(&s, &id).await;
}
