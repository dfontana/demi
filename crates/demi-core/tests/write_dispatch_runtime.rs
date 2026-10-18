//! Provider-free exact-dispatch public API fixtures. All hosts and data are offline.
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalRequest, ApprovedWriteHost, Command, EffectClass, EffectKind, Invocation,
    InvocationIntent, InvocationState, ParkedDispatch, ProposedToolCall, ProviderResponse,
    ProviderSelection, ProviderUsage, RootPolicy, Runtime, RuntimeConfig, Store, ToolResult, Work,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    sync::{Semaphore, mpsc},
    time::{Duration, Instant, sleep, timeout},
};

const WAIT: Duration = Duration::from_secs(5);
fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(1),
    }
}
fn request(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "target".into(),
        parameters: b"private owner before/diff bytes".to_vec(),
        version: "v1".into(),
        scope: "scope".into(),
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
        s.execute(
            &format!("send-{name}"),
            Command::Send {
                target_id: id.clone(),
                source_id: None,
                text: "start".into(),
            },
        )
        .await
        .unwrap();
    }
    id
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
async fn prepare_provider(s: &Store, work: &Work, id: &str, started: bool) {
    s.prepare_provider_invocation(
        InvocationIntent {
            id: id.into(),
            run_id: work.run_id.clone(),
            agent_id: work.agent.id.clone(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "v1".into(),
            target: "offline-fixture".into(),
            scope: "provider".into(),
            policy: "explicit".into(),
            operation_fingerprint: id.into(),
            recipient_key: None,
            retry_of: None,
        },
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        }),
    )
    .await
    .unwrap();
    if started {
        assert!(s.start_invocation(id).await.unwrap());
    }
}
async fn park(s: &Store, agent: &str, id: &str, provider_id: &str, call: &str) -> ApprovalRequest {
    let r = request(id);
    s.set_effect_grant(agent, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    let (work, authority) = s.claim_authorized(agent).await.unwrap().unwrap();
    prepare_provider(s, &work, provider_id, true).await;
    s.park_approval_proposal(
        &authority,
        provider_id,
        ProviderResponse {
            text: "proposal".into(),
            response_id: None,
            usage: ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![ProposedToolCall {
                id: call.into(),
                name: "replace_file".into(),
                arguments_json: r#"{"path":"target"}"#.into(),
            }],
        },
        r.clone(),
    )
    .await
    .unwrap();
    r
}
async fn approved(s: &Store, agent: &str, id: &str, provider: &str, call: &str) -> ApprovalRequest {
    let r = park(s, agent, id, provider, call).await;
    s.approve_parked_approval(&r).await.unwrap();
    r
}
async fn row(s: &Store, agent: &str, id: &str) -> Invocation {
    s.invocations(agent, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == id)
        .unwrap()
}
async fn until_state(s: &Store, agent: &str, state: AgentState) {
    timeout(WAIT, async {
        loop {
            if s.snapshot(agent).await.unwrap().agent.state == state {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn until_evidence(s: &Store, agent: &str, id: &str) {
    timeout(WAIT, async {
        while row(s, agent, id).await.evidence.is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn reopen(path: &Path) -> Store {
    let deadline = Instant::now() + WAIT;
    loop {
        match Store::open(path).await {
            Ok(store) => return store,
            Err(error)
                if matches!(
                    error.downcast_ref::<std::fs::TryLockError>(),
                    Some(std::fs::TryLockError::WouldBlock)
                ) && Instant::now() < deadline =>
            {
                sleep(Duration::from_millis(1)).await;
            }
            Err(error) => panic!("fixture open failed: {error:#}"),
        }
    }
}
async fn records(s: &Store, ids: &[&str]) -> serde_json::Value {
    let mut records = Vec::new();
    for id in ids {
        let grant = s.effect_grant(id, EffectKind::Write).await.unwrap();
        records.push(serde_json::json!({
            "snapshot": s.snapshot(id).await.unwrap(),
            "invocations": s.invocations(id, 0, 100).await.unwrap(),
            "grant": { "scope": grant.scope, "epoch": grant.epoch },
        }));
    }
    serde_json::json!({"agents": records, "events": s.events(0, 1000).await.unwrap()})
}

#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Error,
    Panic,
}
struct Host {
    calls: AtomicUsize,
    entered: mpsc::UnboundedSender<String>,
    release: Semaphore,
    outcome: Outcome,
}
#[async_trait]
impl ApprovedWriteHost for Host {
    async fn execute(&self, store: &Store, receipt: &ParkedDispatch) -> Result<()> {
        assert!(store.parked_dispatch_live(receipt).await?);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered
            .send(receipt.request().invocation_id.clone())
            .unwrap();
        self.release.acquire().await?.forget();
        match self.outcome {
            Outcome::Success => Ok(()),
            Outcome::Error => Err(anyhow!("private host failure details")),
            Outcome::Panic => panic!("private host panic details"),
        }
    }
}
fn host(outcome: Outcome) -> (Arc<Host>, mpsc::UnboundedReceiver<String>) {
    let (entered, rx) = mpsc::unbounded_channel();
    (
        Arc::new(Host {
            calls: AtomicUsize::new(0),
            entered,
            release: Semaphore::new(0),
            outcome,
        }),
        rx,
    )
}
async fn entered(rx: &mut mpsc::UnboundedReceiver<String>, id: &str) {
    assert_eq!(timeout(WAIT, rx.recv()).await.unwrap().unwrap(), id);
}
// A command/response barrier proves the supervisor has processed work without
// timing-based assertions about absence. It cannot start a host or change records.
async fn barrier(runtime: &Runtime) {
    assert!(
        runtime
            .dispatch_approved_write(request("nonexistent-exact-id"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pending_and_approved_reopen_preserve_unrelated_ready_running_and_provider_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inert.db");
    let s = Store::open(&path).await.unwrap();
    let parked = root(&s, "parked", true).await;
    let r = park(&s, &parked, "amber", "triangle", "call/nonconventional").await;
    let ready = root(&s, "ready", true).await;
    let running = root(&s, "running", true).await;
    let work = s.claim(&running).await.unwrap().unwrap();
    prepare_provider(&s, &work, "already-started", true).await;
    // A distinct running child also retains an intent-only provider record.
    let parent = root(&s, "parent", false).await;
    let running_child = child(&s, &parent, "running-child").await;
    let child_work = s.claim(&running_child).await.unwrap().unwrap();
    prepare_provider(&s, &child_work, "intent-only", false).await;
    drop(s);

    for approve in [false, true] {
        let s = reopen(&path).await;
        if approve {
            s.approve_parked_approval(&r).await.unwrap();
        }
        let ids = [&*parked, &*ready, &*running, &*parent, &*running_child];
        let before = records(&s, &ids).await;
        let parked_before = s.parked_approval(&r.invocation_id).await.unwrap();
        let (h, mut rx) = host(Outcome::Success);
        let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .unwrap();
        barrier(&runtime).await;
        assert_eq!(records(&s, &ids).await, before);
        assert_eq!(
            s.parked_approval(&r.invocation_id).await.unwrap(),
            parked_before
        );
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);
        assert!(rx.try_recv().is_err());
        if approve {
            // Preserved unrelated running root blocks the Store transaction even
            // though this supervisor has no active worker of its own.
            assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
        }
        runtime.shutdown().await.unwrap();
        assert_eq!(records(&s, &ids).await, before);
        drop(s);
    }
    let s = reopen(&path).await;
    assert_eq!(
        row(&s, &running, "already-started").await.state,
        InvocationState::Started
    );
    assert_eq!(
        row(&s, &running_child, "intent-only").await.state,
        InvocationState::Intent
    );
    // Recovery remains a separate explicit owner action, not dispatch startup.
    assert_eq!(s.recover().await.unwrap(), 2);
    assert_eq!(
        row(&s, &running, "already-started").await.state,
        InvocationState::Unknown
    );
    assert_eq!(
        row(&s, &running_child, "intent-only").await.state,
        InvocationState::NotStarted
    );
    assert_eq!(
        s.snapshot(&parked).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
}

#[tokio::test]
async fn exact_approval_single_winner_pairs_before_deferred_mail_but_never_follows_up() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("exact.db")).await.unwrap();
    let agent = root(&s, "exact", true).await;
    let r = park(&s, &agent, "cobalt", "hexagon", "wire-result/17").await;
    let other = root(&s, "unrelated-ready", true).await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(r.clone()).await.is_err());
    s.approve_parked_approval(&r).await.unwrap();
    for field in 0..7 {
        let mut changed = r.clone();
        match field {
            0 => changed.invocation_id = "unknown-id".into(),
            1 => changed.kind = EffectKind::Process,
            2 => changed.operation = "\0malformed".into(),
            3 => changed.target.push('!'),
            4 => changed.parameters.push(b'!'),
            5 => changed.version.push('!'),
            6 => changed.scope.push('!'),
            _ => unreachable!(),
        }
        assert!(runtime.dispatch_approved_write(changed).await.is_err());
    }
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    let (a, b) = tokio::join!(
        runtime.dispatch_approved_write(r.clone()),
        runtime.dispatch_approved_write(r.clone())
    );
    assert_eq!(usize::from(a.unwrap()) + usize::from(b.unwrap()), 1);
    entered(&mut rx, &r.invocation_id).await;
    s.execute(
        "deferred-input",
        Command::Steer {
            target_id: agent.clone(),
            text: "after exact pair".into(),
        },
    )
    .await
    .unwrap();
    h.release.add_permits(1);
    until_state(&s, &agent, AgentState::Ready).await;
    assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
    barrier(&runtime).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        row(&s, &agent, &r.invocation_id).await.state,
        InvocationState::Succeeded
    );
    let snapshot = s.snapshot(&agent).await.unwrap();
    assert_eq!(snapshot.agent.state, AgentState::Ready);
    let paired = snapshot
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    let result: ToolResult = serde_json::from_str(&snapshot.messages[paired].content).unwrap();
    assert_eq!(result.call_id, "wire-result/17");
    assert_eq!(result.text, r#"{"ok":true}"#);
    assert!(
        snapshot
            .messages
            .iter()
            .position(|m| m.content == "after exact pair")
            .unwrap()
            > paired
    );
    assert_eq!(s.invocations(&agent, 0, 100).await.unwrap().len(), 2);
    assert_eq!(
        s.snapshot(&other).await.unwrap().agent.state,
        AgentState::Ready
    );
    assert!(s.invocations(&other, 0, 100).await.unwrap().is_empty());
    assert!(!format!("{snapshot:?}").contains("private owner"));
}

#[tokio::test]
async fn denied_revoked_regranted_and_cancelled_requests_never_start() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("denials.db")).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    for action in ["deny", "revoke", "regrant", "cancel"] {
        let agent = root(&s, action, true).await;
        let r = park(
            &s,
            &agent,
            action,
            &format!("model-{action}"),
            &format!("call-{action}"),
        )
        .await;
        if action == "deny" {
            s.deny_parked_approval(&r.invocation_id).await.unwrap();
        } else {
            s.approve_parked_approval(&r).await.unwrap();
            if action == "cancel" {
                s.execute(
                    "cancel-request",
                    Command::Cancel {
                        target_id: agent.clone(),
                    },
                )
                .await
                .unwrap();
            } else {
                s.set_effect_grant(
                    &agent,
                    EffectKind::Write,
                    (action == "regrant").then_some("scope"),
                )
                .await
                .unwrap();
            }
        }
        let before = records(&s, &[&agent]).await;
        assert!(runtime.dispatch_approved_write(r).await.is_err());
        assert_eq!(records(&s, &[&agent]).await, before);
    }
    barrier(&runtime).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn root_and_child_active_capacity_denials_are_not_replayed_after_fenced_worker_joins() {
    // Include shared SQL quotas below max_workers, not only the local active bound.
    for (children, store_limit, global) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("capacity.db")).await.unwrap();
        let parent = root(&s, "parent", false).await;
        if store_limit {
            s.set_root_policy(
                &parent,
                RootPolicy {
                    max_agents: 32,
                    max_depth: 4,
                    max_pending_mail: 128,
                    max_children: 8,
                    max_child_turns: if global { 1 } else { 4 },
                    max_parent_turns: if global { 4 } else { 1 },
                    max_tool_rounds: 8,
                },
            )
            .await
            .unwrap();
        }
        let (a, b) = if children {
            (child(&s, &parent, "a").await, child(&s, &parent, "b").await)
        } else {
            (root(&s, "a", true).await, root(&s, "b", true).await)
        };
        let first = approved(&s, &a, "violet", "m1", "call-one").await;
        let second = approved(&s, &b, "silver", "m2", "call-two").await;
        let ready = if children {
            child(&s, &parent, "ready").await
        } else {
            root(&s, "ready", true).await
        };
        let (h, mut rx) = host(Outcome::Success);
        let runtime = Runtime::start_write_dispatch(
            s.clone(),
            RuntimeConfig {
                max_workers: if store_limit { 2 } else { 1 },
                ..config()
            },
            h.clone(),
        )
        .await
        .unwrap();
        assert!(
            runtime
                .dispatch_approved_write(first.clone())
                .await
                .unwrap()
        );
        entered(&mut rx, &first.invocation_id).await;
        assert!(
            !runtime
                .dispatch_approved_write(second.clone())
                .await
                .unwrap()
        );
        s.execute(
            "fence-first",
            Command::Cancel {
                target_id: a.clone(),
            },
        )
        .await
        .unwrap();
        // The Running row has gone, but shared SQL and runtime capacity remain held.
        if !children || store_limit {
            assert!(s.start_parked_effect(&second).await.unwrap().is_none());
            assert!(s.claim(&ready).await.unwrap().is_none());
        }
        assert!(
            !runtime
                .dispatch_approved_write(second.clone())
                .await
                .unwrap()
        );
        h.release.add_permits(1);
        until_evidence(&s, &a, &first.invocation_id).await;
        barrier(&runtime).await;
        assert_eq!(
            row(&s, &b, &second.invocation_id).await.state,
            InvocationState::Intent
        );
        assert_eq!(h.calls.load(Ordering::SeqCst), 1);
        assert!(rx.try_recv().is_err());
        // Only a new explicit submission may consume the now-free slot.
        assert!(
            runtime
                .dispatch_approved_write(second.clone())
                .await
                .unwrap()
        );
        entered(&mut rx, &second.invocation_id).await;
        h.release.add_permits(1);
        until_state(&s, &b, AgentState::Ready).await;
        runtime.shutdown().await.unwrap();
        assert_eq!(h.calls.load(Ordering::SeqCst), 2);
        assert!(s.claim(&ready).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn preserved_running_children_enforce_transactional_global_and_per_parent_limits() {
    for global_limit in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("transactional.db"))
            .await
            .unwrap();
        let parent = root(&s, "parent", false).await;
        s.set_root_policy(
            &parent,
            RootPolicy {
                max_agents: 32,
                max_depth: 4,
                max_pending_mail: 128,
                max_children: 8,
                max_child_turns: if global_limit { 1 } else { 4 },
                max_parent_turns: if global_limit { 2 } else { 1 },
                max_tool_rounds: 8,
            },
        )
        .await
        .unwrap();
        let waiting = child(&s, &parent, "waiting").await;
        let r = approved(
            &s,
            &waiting,
            "chartreuse",
            "unrelated-model-id",
            "opaque-wire-id",
        )
        .await;
        let busy_parent = if global_limit {
            root(&s, "other-parent", false).await
        } else {
            parent.clone()
        };
        let busy = child(&s, &busy_parent, "busy").await;
        let work = s.claim(&busy).await.unwrap().unwrap();
        prepare_provider(&s, &work, "retained-provider", true).await;
        let (h, mut rx) = host(Outcome::Success);
        let runtime = Runtime::start_write_dispatch(
            s.clone(),
            RuntimeConfig {
                max_workers: 4,
                ..config()
            },
            h.clone(),
        )
        .await
        .unwrap();
        let before = records(&s, &[&waiting, &busy]).await;
        assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
        assert_eq!(records(&s, &[&waiting, &busy]).await, before);
        // Completion belongs to the separate owner of this preserved provider run.
        assert!(
            s.finish_invocation("retained-provider", "done separately", false)
                .await
                .unwrap()
        );
        barrier(&runtime).await;
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            row(&s, &waiting, &r.invocation_id).await.state,
            InvocationState::Intent
        );
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        entered(&mut rx, &r.invocation_id).await;
        h.release.add_permits(1);
        until_state(&s, &waiting, AgentState::Ready).await;
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn preserved_running_root_denies_then_requires_explicit_resubmission() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("root-store-capacity.db"))
        .await
        .unwrap();
    let waiting = root(&s, "waiting", true).await;
    let r = approved(&s, &waiting, "rose", "octagon", "call-red").await;
    let busy = root(&s, "busy", true).await;
    let work = s.claim(&busy).await.unwrap().unwrap();
    prepare_provider(&s, &work, "retained-root-provider", true).await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
    assert_eq!(
        row(&s, &busy, "retained-root-provider").await.state,
        InvocationState::Started
    );
    assert!(
        s.finish_invocation("retained-root-provider", "done separately", false)
            .await
            .unwrap()
    );
    barrier(&runtime).await;
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        row(&s, &waiting, &r.invocation_id).await.state,
        InvocationState::Intent
    );
    assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
    entered(&mut rx, &r.invocation_id).await;
    h.release.add_permits(1);
    until_state(&s, &waiting, AgentState::Ready).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_fences_and_retains_lease_through_success_error_and_panic_drain() {
    for outcome in [Outcome::Success, Outcome::Error, Outcome::Panic] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("shutdown.db")).await.unwrap();
        let agent = root(&s, "drain", true).await;
        let r = approved(&s, &agent, "indigo", "rectangle", "wire-81").await;
        let (h, mut rx) = host(outcome);
        let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .unwrap();
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        entered(&mut rx, &r.invocation_id).await;
        let shutdown = tokio::spawn(runtime.shutdown());
        until_state(&s, &agent, AgentState::NeedsAttention).await;
        assert!(!shutdown.is_finished());
        assert!(
            Runtime::start_write_dispatch(s.clone(), config(), h.clone())
                .await
                .is_err()
        );
        h.release.add_permits(1);
        timeout(WAIT, shutdown).await.unwrap().unwrap().unwrap();
        let invocation = row(&s, &agent, &r.invocation_id).await;
        assert_eq!(invocation.state, InvocationState::Unknown);
        assert!(invocation.evidence.is_some());
        assert!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        let durable = format!(
            "{:?}{:?}{:?}",
            s.events(0, 1000).await.unwrap(),
            invocation,
            s.snapshot(&agent).await.unwrap()
        );
        assert!(!durable.contains("private host"));
        assert!(!durable.contains("private owner"));
        let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .unwrap();
        assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
        runtime.shutdown().await.unwrap();
        assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn live_errors_and_cancel_or_revoke_late_outcomes_stay_unknown_and_sanitized() {
    for (fence, outcome) in [
        ("revoke", Outcome::Success),
        ("cancel", Outcome::Success),
        ("cancel", Outcome::Error),
        ("live", Outcome::Error),
        ("live", Outcome::Panic),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("outcomes.db")).await.unwrap();
        let agent = root(&s, "outcome", true).await;
        let r = approved(&s, &agent, "blue", "pentagon", "wire-3").await;
        let (h, mut rx) = host(outcome);
        let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .unwrap();
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        entered(&mut rx, &r.invocation_id).await;
        match fence {
            "revoke" => {
                s.set_effect_grant(&agent, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            "cancel" => {
                s.execute(
                    "cancel-live",
                    Command::Cancel {
                        target_id: agent.clone(),
                    },
                )
                .await
                .unwrap();
            }
            _ => {}
        }
        h.release.add_permits(1);
        if fence == "live" {
            until_state(&s, &agent, AgentState::NeedsAttention).await;
        } else {
            until_evidence(&s, &agent, &r.invocation_id).await;
        }
        barrier(&runtime).await;
        assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
        runtime.shutdown().await.unwrap();
        let invocation = row(&s, &agent, &r.invocation_id).await;
        assert_eq!(invocation.state, InvocationState::Unknown);
        assert!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        let durable = format!(
            "{:?}{:?}{:?}",
            s.events(0, 1000).await.unwrap(),
            invocation,
            s.snapshot(&agent).await.unwrap()
        );
        assert!(!durable.contains("private host"));
        assert!(!durable.contains("private owner"));
    }
}

#[tokio::test]
async fn dropped_caller_and_runtime_keep_worker_lease_and_store_until_joined() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drop.db");
    let s = Store::open(&path).await.unwrap();
    let agent = root(&s, "dropped", true).await;
    let r = approved(&s, &agent, "scarlet", "ellipse", "call/outside-prefixes").await;
    let second = root(&s, "second", true).await;
    let r2 = approved(&s, &second, "gold", "square", "wire/99").await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Arc::new(
        Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .unwrap(),
    );
    let caller = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let request = r.clone();
        async move { runtime.dispatch_approved_write(request).await }
    });
    entered(&mut rx, &r.invocation_id).await;
    caller.abort();
    let _ = caller.await;
    assert!(!runtime.dispatch_approved_write(r2.clone()).await.unwrap());
    drop(runtime);
    until_state(&s, &agent, AgentState::NeedsAttention).await;
    assert!(
        Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .is_err()
    );
    drop(s);
    // With every external Store dropped, the retained supervisor/host still owns
    // the DB until the effect joins, not merely until Drop requests shutdown.
    let error = match Store::open(&path).await {
        Ok(_) => panic!("Store released before joined drain"),
        Err(error) => error,
    };
    assert!(matches!(
        error.downcast_ref::<std::fs::TryLockError>(),
        Some(std::fs::TryLockError::WouldBlock)
    ));
    h.release.add_permits(1);
    let s = reopen(&path).await;
    assert_eq!(
        row(&s, &agent, &r.invocation_id).await.state,
        InvocationState::Unknown
    );
    assert!(row(&s, &agent, &r.invocation_id).await.evidence.is_some());
    assert!(
        s.parked_approval(&r.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    assert_eq!(
        row(&s, &second, &r2.invocation_id).await.state,
        InvocationState::Intent
    );
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    barrier(&runtime).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
}

struct PriorRead {
    entered: mpsc::UnboundedSender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}
impl demi_core::native::NativeToolHost for PriorRead {
    fn execute(
        &self,
        _: &str,
        _: &str,
        _: &ProposedToolCall,
        _: &std::sync::atomic::AtomicBool,
    ) -> demi_core::native::NativeToolResult {
        self.entered.send(()).unwrap();
        self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        demi_core::native::NativeToolResult::Output("{}".into())
    }
}
struct ReadProposal;
#[async_trait]
impl demi_core::Provider for ReadProposal {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<demi_core::TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        _: Option<demi_core::ProviderRequest>,
        _: tokio::sync::broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<demi_core::TurnResult, demi_core::ProviderFailure> {
        Ok(demi_core::TurnResult {
            outcome: demi_core::TurnOutcome::Reply("read proposal".into()),
            response: Some(ProviderResponse {
                text: "read proposal".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![ProposedToolCall {
                    id: "old-native-call".into(),
                    name: "read_file".into(),
                    arguments_json: r#"{"path":"target","max_bytes":1}"#.into(),
                }],
            }),
        })
    }
}

#[tokio::test]
async fn prior_detached_native_worker_denies_provider_free_start_without_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old-native.db");
    let s = Store::open(&path).await.unwrap();
    let agent = root(&s, "prior-native", true).await;
    s.set_workspace_grant(&agent, Some("read-scope"))
        .await
        .unwrap();
    let (begun, mut rx) = mpsc::unbounded_channel();
    let (release, receive_release) = std::sync::mpsc::channel();
    let prior = Runtime::start_with_tools(
        s.clone(),
        Arc::new(ReadProposal),
        config(),
        Arc::new(PriorRead {
            entered: begun,
            release: std::sync::Mutex::new(receive_release),
        }),
    )
    .await
    .unwrap();
    timeout(WAIT, rx.recv()).await.unwrap().unwrap();
    prior.shutdown().await.unwrap();
    let ready = root(&s, "ready-after-read", true).await;
    let work = s.claim(&ready).await.unwrap().unwrap();
    prepare_provider(&s, &work, "must-not-recover", true).await;
    let before = records(&s, &[&agent, &ready]).await;
    let (h, _rx) = host(Outcome::Success);
    assert!(
        Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .is_err()
    );
    assert_eq!(records(&s, &[&agent, &ready]).await, before);
    release.send(()).unwrap();
    drop(s);
    // The typed lock wait also joins observation of the old retained Store.
    let s = reopen(&path).await;
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    barrier(&runtime).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(
        row(&s, &ready, "must-not-recover").await.state,
        InvocationState::Started
    );
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn validates_configuration_and_excludes_all_other_supervisors() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("startup.db")).await.unwrap();
    let ready = root(&s, "ready", true).await;
    let before = records(&s, &[&ready]).await;
    let (h, _rx) = host(Outcome::Success);
    for invalid in [
        RuntimeConfig {
            max_workers: 0,
            ..config()
        },
        RuntimeConfig {
            max_workers: 257,
            ..config()
        },
        RuntimeConfig {
            poll_interval: Duration::ZERO,
            ..config()
        },
    ] {
        assert!(
            Runtime::start_write_dispatch(s.clone(), invalid, h.clone())
                .await
                .is_err()
        );
    }
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    assert!(
        Runtime::start_write_dispatch(s.clone(), config(), h.clone())
            .await
            .is_err()
    );
    assert!(
        Runtime::start(
            s.clone(),
            Arc::new(demi_core::ScriptedProvider::new(Duration::ZERO)),
            config()
        )
        .await
        .is_err()
    );
    barrier(&runtime).await;
    runtime.shutdown().await.unwrap();
    assert_eq!(records(&s, &[&ready]).await, before);
    let runtime = Runtime::start_write_dispatch(s.clone(), config(), h.clone())
        .await
        .unwrap();
    runtime.shutdown().await.unwrap();
}
