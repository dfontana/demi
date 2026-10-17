//! Offline public-API fixtures. No filesystem effect, tool offer or external provider.
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    AgentState, ApprovalRequest, ApprovedWriteHost, Command, ContextRole, EffectClass, EffectKind,
    InvocationIntent, InvocationState, ParkedDispatch, ProposedToolCall, Provider, ProviderRequest,
    ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store, ToolResult,
    TurnOutcome, TurnResult, Work,
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::{
    sync::{Semaphore, broadcast, mpsc},
    time::{Duration, sleep, timeout},
};

fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(5),
    }
}
fn provider() -> Arc<dyn Provider> {
    Arc::new(demi_core::ScriptedProvider::new(Duration::from_millis(1)))
}
fn request(id: &str) -> ApprovalRequest {
    ApprovalRequest {
        invocation_id: id.into(),
        kind: EffectKind::Write,
        operation: "replace_file".into(),
        target: "target".into(),
        parameters: b"private bytes: before and after".to_vec(),
        version: "v1".into(),
        scope: "scope".into(),
    }
}
async fn root(s: &Store, name: &str, send: bool) -> String {
    let id = s
        .execute(
            &format!("create-{name}"),
            Command::CreateRoot { name: name.into() },
        )
        .await
        .unwrap()
        .agent_id;
    if send {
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
async fn park(s: &Store, id: &str, approval: &ApprovalRequest, provider_id: &str, call: &str) {
    s.set_effect_grant(id, EffectKind::Write, Some("scope"))
        .await
        .unwrap();
    let (work, auth) = s.claim_authorized(id).await.unwrap().unwrap();
    s.prepare_provider_invocation(
        InvocationIntent {
            id: provider_id.into(),
            run_id: work.run_id,
            agent_id: id.into(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "v1".into(),
            target: "fixture".into(),
            scope: "provider".into(),
            policy: "explicit".into(),
            operation_fingerprint: provider_id.into(),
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
    assert!(s.start_invocation(provider_id).await.unwrap());
    s.park_approval_proposal(
        &auth,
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
        approval.clone(),
    )
    .await
    .unwrap();
}
async fn until_state(s: &Store, id: &str, state: AgentState) {
    timeout(Duration::from_secs(5), async {
        loop {
            if s.snapshot(id).await.unwrap().agent.state == state {
                return;
            }
            sleep(Duration::from_millis(5)).await;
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
                Err(e) if format!("{e:#}").contains("already open") => {
                    sleep(Duration::from_millis(5)).await
                }
                Err(e) => panic!("reopen failed: {e:#}"),
            }
        }
    })
    .await
    .unwrap()
}
async fn state(s: &Store, id: &str, effect: &str) -> InvocationState {
    s.invocations(id, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == effect)
        .unwrap()
        .state
}
#[derive(Clone, Copy)]
enum Outcome {
    Success,
    Error,
    Panic,
}
struct FakeHost {
    calls: AtomicUsize,
    begun: mpsc::UnboundedSender<String>,
    release: Arc<Semaphore>,
    outcome: Outcome,
}
#[async_trait]
impl ApprovedWriteHost for FakeHost {
    async fn execute(&self, store: &Store, receipt: &ParkedDispatch) -> Result<()> {
        assert!(store.parked_dispatch_live(receipt).await?);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.begun
            .send(receipt.request().invocation_id.clone())
            .unwrap();
        // Once authorized, a completion can be reported *after* cancellation.
        self.release.acquire().await?.forget();
        match self.outcome {
            Outcome::Success => Ok(()),
            Outcome::Error => Err(anyhow!("private host error and secret bytes")),
            Outcome::Panic => panic!("private host panic and secret bytes"),
        }
    }
}
fn host(outcome: Outcome) -> (Arc<FakeHost>, mpsc::UnboundedReceiver<String>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(FakeHost {
            calls: AtomicUsize::new(0),
            begun: tx,
            release: Arc::new(Semaphore::new(0)),
            outcome,
        }),
        rx,
    )
}
async fn begun(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn explicit_exact_start_pairs_original_call_before_mail_and_follow_up() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("success.db")).await.unwrap();
    let id = root(&s, "one", true).await;
    let r = request("effect-independent");
    park(&s, &id, &r, "model-independent", "original-call-ID").await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(r.clone()).await.is_err()); // no owner decision
    let mut changed = r.clone();
    changed.parameters.push(b'!');
    s.approve_parked_approval(&r).await.unwrap();
    assert!(runtime.dispatch_approved_write(changed).await.is_err());
    assert_eq!(
        state(&s, &id, &r.invocation_id).await,
        InvocationState::Intent
    );
    runtime
        .dispatch_approved_write(r.clone())
        .await
        .unwrap()
        .then_some(())
        .unwrap();
    assert_eq!(begun(&mut rx).await, r.invocation_id);
    assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
    s.execute(
        "deferred",
        Command::Steer {
            target_id: id.clone(),
            text: "after pair".into(),
        },
    )
    .await
    .unwrap();
    h.release.add_permits(1);
    until_state(&s, &id, AgentState::Idle).await;
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        state(&s, &id, &r.invocation_id).await,
        InvocationState::Succeeded
    );
    let snap = s.snapshot(&id).await.unwrap();
    let result = snap
        .messages
        .iter()
        .position(|m| m.role == "tool_result")
        .unwrap();
    let pair: ToolResult = serde_json::from_str(&snap.messages[result].content).unwrap();
    assert_eq!(pair.call_id, "original-call-ID");
    assert_eq!(pair.text, r#"{"ok":true}"#);
    assert!(
        snap.messages
            .iter()
            .position(|m| m.content.contains("after pair"))
            .unwrap()
            > result
    );
    assert!(
        !snap
            .messages
            .iter()
            .any(|m| m.content.contains("private bytes"))
    );
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn approved_wait_reopen_and_no_host_or_denied_never_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wait.db");
    let s = Store::open(&path).await.unwrap();
    let id = root(&s, "wait", true).await;
    let r = request("approved-pending");
    park(&s, &id, &r, "provider-wait", "call-wait").await;
    s.approve_parked_approval(&r).await.unwrap();
    let no_host = Runtime::start(s.clone(), provider(), config())
        .await
        .unwrap();
    assert!(no_host.dispatch_approved_write(r.clone()).await.is_err());
    no_host.shutdown().await.unwrap();
    drop(s);
    let s = reopen(&path).await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert_eq!(
        s.snapshot(&id).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        state(&s, &id, &r.invocation_id).await,
        InvocationState::Intent
    );
    assert!(rx.try_recv().is_err());
    assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
    begun(&mut rx).await;
    h.release.add_permits(1);
    until_state(&s, &id, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();

    let other = root(&s, "denied", true).await;
    let d = request("denied");
    park(&s, &other, &d, "provider-denied", "call-denied").await;
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(d.clone()).await.is_err());
    s.deny_parked_approval(&d.invocation_id).await.unwrap();
    assert!(runtime.dispatch_approved_write(d).await.is_err());
    assert_eq!(h.calls.load(Ordering::SeqCst), 0);
    assert!(rx.try_recv().is_err());
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn cancelled_worker_retains_root_slot_and_same_store_lease_until_drain() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("lease.db")).await.unwrap();
    let first = root(&s, "first", true).await;
    let r1 = request("first-effect");
    park(&s, &first, &r1, "provider-first", "call-first").await;
    s.approve_parked_approval(&r1).await.unwrap();
    let second = root(&s, "second", true).await;
    let r2 = request("second-effect");
    park(&s, &second, &r2, "provider-second", "call-second").await;
    s.approve_parked_approval(&r2).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(r1.clone()).await.unwrap());
    begun(&mut rx).await;
    s.execute(
        "cancel-first",
        Command::Cancel {
            target_id: first.clone(),
        },
    )
    .await
    .unwrap();
    assert!(!runtime.dispatch_approved_write(r2.clone()).await.unwrap());
    let shutdown = tokio::spawn(runtime.shutdown());
    until_state(&s, &first, AgentState::Cancelled).await;
    assert!(
        Runtime::start(s.clone(), provider(), config())
            .await
            .is_err()
    );
    assert!(!shutdown.is_finished());
    h.release.add_permits(1);
    timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        state(&s, &first, &r1.invocation_id).await,
        InvocationState::Unknown
    );
    let evidence = s
        .invocations(&first, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|i| i.intent.id == r1.invocation_id)
        .unwrap();
    assert!(evidence.evidence.is_some()); // late success must not disappear
    assert!(
        s.parked_approval(&r1.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    let new = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert!(new.dispatch_approved_write(r2.clone()).await.unwrap());
    begun(&mut rx).await;
    h.release.add_permits(1);
    until_state(&s, &second, AgentState::Idle).await;
    new.shutdown().await.unwrap();
}

#[tokio::test]
async fn child_capacity_and_parent_db_limit_are_both_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("children.db")).await.unwrap();
    let parent = root(&s, "parent", false).await;
    s.set_root_policy(
        &parent,
        demi_core::RootPolicy {
            max_agents: 32,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 1,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let a = child(&s, &parent, "a").await;
    let b = child(&s, &parent, "b").await;
    let r1 = request("child-a");
    let r2 = request("child-b");
    park(&s, &a, &r1, "provider-a", "call-a").await;
    park(&s, &b, &r2, "provider-b", "call-b").await;
    s.approve_parked_approval(&r1).await.unwrap();
    s.approve_parked_approval(&r2).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    // Park all synthetic proposals before provider-enabled startup can claim
    // their Ready agents. This test controls dispatch, not provider timing.
    let separate = root(&s, "separate", true).await;
    let root_request = request("independent-root");
    park(&s, &separate, &root_request, "provider-root", "call-root").await;
    s.approve_parked_approval(&root_request).await.unwrap();
    let runtime = Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
        .await
        .unwrap();
    assert!(runtime.dispatch_approved_write(r1.clone()).await.unwrap());
    begun(&mut rx).await;
    assert!(!runtime.dispatch_approved_write(r2.clone()).await.unwrap());
    assert!(runtime.dispatch_approved_write(root_request).await.unwrap());
    begun(&mut rx).await;
    s.execute(
        "cancel-a",
        Command::Cancel {
            target_id: a.clone(),
        },
    )
    .await
    .unwrap();
    assert!(!runtime.dispatch_approved_write(r2.clone()).await.unwrap());
    h.release.add_permits(2);
    until_state(&s, &separate, AgentState::Idle).await;
    timeout(Duration::from_secs(5), async {
        loop {
            if runtime.dispatch_approved_write(r2.clone()).await.unwrap() {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    begun(&mut rx).await;
    h.release.add_permits(1);
    until_state(&s, &b, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
    // Raise supervisor capacity but retain DB per-parent limit.
    let s2 = Store::open(dir.path().join("parent.db")).await.unwrap();
    let parent = root(&s2, "parent2", false).await;
    s2.set_root_policy(
        &parent,
        demi_core::RootPolicy {
            max_agents: 32,
            max_depth: 4,
            max_pending_mail: 128,
            max_children: 8,
            max_child_turns: 4,
            max_parent_turns: 1,
            max_tool_rounds: 8,
        },
    )
    .await
    .unwrap();
    let a = child(&s2, &parent, "a2").await;
    let b = child(&s2, &parent, "b2").await;
    let r1 = request("child-a2");
    let r2 = request("child-b2");
    park(&s2, &a, &r1, "provider-a2", "call-a2").await;
    park(&s2, &b, &r2, "provider-b2", "call-b2").await;
    s2.approve_parked_approval(&r1).await.unwrap();
    s2.approve_parked_approval(&r2).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Runtime::start_with_approved_writes(
        s2.clone(),
        provider(),
        RuntimeConfig {
            max_workers: 2,
            ..config()
        },
        h.clone(),
    )
    .await
    .unwrap();
    assert!(runtime.dispatch_approved_write(r1).await.unwrap());
    begun(&mut rx).await;
    assert!(!runtime.dispatch_approved_write(r2.clone()).await.unwrap());
    h.release.add_permits(1);
    until_state(&s2, &a, AgentState::Idle).await;
    assert!(runtime.dispatch_approved_write(r2).await.unwrap());
    begun(&mut rx).await;
    h.release.add_permits(1);
    until_state(&s2, &b, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn shutdown_fences_before_drain_and_errors_panics_do_not_leak() {
    for outcome in [Outcome::Success, Outcome::Error, Outcome::Panic] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("outcome.db")).await.unwrap();
        let id = root(&s, "one", true).await;
        let r = request("unusual-effect");
        park(&s, &id, &r, "provider-p", "call-p").await;
        s.approve_parked_approval(&r).await.unwrap();
        let (h, mut rx) = host(outcome);
        let runtime =
            Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
                .await
                .unwrap();
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        begun(&mut rx).await;
        let shutdown = tokio::spawn(runtime.shutdown());
        until_state(&s, &id, AgentState::NeedsAttention).await;
        assert!(!shutdown.is_finished());
        assert_eq!(
            state(&s, &id, &r.invocation_id).await,
            InvocationState::Unknown
        );
        h.release.add_permits(1);
        timeout(Duration::from_secs(5), shutdown)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let row = s
            .invocations(&id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == r.invocation_id)
            .unwrap();
        if matches!(outcome, Outcome::Success) {
            assert!(row.evidence.is_some());
        }
        let events = s.events(0, 1000).await.unwrap();
        assert!(!format!("{events:?}").contains("private host"));
        assert!(!format!("{events:?}").contains("private bytes"));
        assert!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        let no_replay = Runtime::start(s.clone(), provider(), config())
            .await
            .unwrap();
        assert_eq!(
            s.snapshot(&id).await.unwrap().agent.state,
            AgentState::NeedsAttention
        );
        no_replay.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn revoked_or_cancelled_late_outcome_and_live_errors_are_conservative() {
    for (revoke, outcome) in [
        (true, Outcome::Success),
        (true, Outcome::Error),
        (false, Outcome::Success),
        (false, Outcome::Error),
        (false, Outcome::Panic),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("fence.db")).await.unwrap();
        let id = root(&s, "fenced", true).await;
        let r = request("fenced-effect");
        park(&s, &id, &r, "provider-fence", "call-fence").await;
        s.approve_parked_approval(&r).await.unwrap();
        let (h, mut rx) = host(outcome);
        let runtime =
            Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
                .await
                .unwrap();
        let mut malformed = r.clone();
        malformed.operation = "\0bad".into();
        assert!(runtime.dispatch_approved_write(malformed).await.is_err());
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        begun(&mut rx).await;
        if revoke {
            s.set_effect_grant(&id, EffectKind::Write, None)
                .await
                .unwrap();
        } else {
            s.execute(
                "cancel",
                Command::Cancel {
                    target_id: id.clone(),
                },
            )
            .await
            .unwrap();
        }
        h.release.add_permits(1);
        timeout(Duration::from_secs(5), async {
            loop {
                if h.calls.load(Ordering::SeqCst) == 1
                    && s.invocations(&id, 0, 100)
                        .await
                        .unwrap()
                        .iter()
                        .any(|i| i.intent.id == r.invocation_id && i.evidence.is_some())
                {
                    break;
                }
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            state(&s, &id, &r.invocation_id).await,
            InvocationState::Unknown
        );
        assert!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        runtime.shutdown().await.unwrap();
        assert!(!format!("{:?}", s.events(0, 1000).await.unwrap()).contains("private host"));
    }
    for outcome in [Outcome::Error, Outcome::Panic] {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path().join("error.db")).await.unwrap();
        let id = root(&s, "failure", true).await;
        let r = request("failure-effect");
        park(&s, &id, &r, "provider-failure", "call-failure").await;
        s.approve_parked_approval(&r).await.unwrap();
        let (h, mut rx) = host(outcome);
        let runtime =
            Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
                .await
                .unwrap();
        assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
        begun(&mut rx).await;
        h.release.add_permits(1);
        until_state(&s, &id, AgentState::NeedsAttention).await;
        assert_eq!(
            state(&s, &id, &r.invocation_id).await,
            InvocationState::Unknown
        );
        assert!(
            s.parked_approval(&r.invocation_id)
                .await
                .unwrap()
                .result
                .is_none()
        );
        assert!(!format!("{:?}", s.events(0, 1000).await.unwrap()).contains("private host"));
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn dropped_dispatch_waiter_and_runtime_do_not_detach_effect() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("drop.db")).await.unwrap();
    let id = root(&s, "dropped", true).await;
    let r = request("drop-effect");
    park(&s, &id, &r, "provider-drop", "call-drop").await;
    s.approve_parked_approval(&r).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Arc::new(
        Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
            .await
            .unwrap(),
    );
    let caller = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let request = r.clone();
        async move { runtime.dispatch_approved_write(request).await }
    });
    begun(&mut rx).await;
    caller.abort();
    let _ = caller.await;
    drop(runtime); // triggers shutdown without a caller awaiting it
    timeout(Duration::from_secs(5), async {
        loop {
            if state(&s, &id, &r.invocation_id).await == InvocationState::Unknown {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        Runtime::start(s.clone(), provider(), config())
            .await
            .is_err()
    );
    h.release.add_permits(1);
    timeout(Duration::from_secs(5), async {
        loop {
            match Runtime::start(s.clone(), provider(), config()).await {
                Ok(new) => {
                    new.shutdown().await.unwrap();
                    break;
                }
                Err(_) => sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(h.calls.load(Ordering::SeqCst), 1);
    assert!(
        s.parked_approval(&r.invocation_id)
            .await
            .unwrap()
            .result
            .is_none()
    );
    assert_eq!(
        state(&s, &id, &r.invocation_id).await,
        InvocationState::Unknown
    );
}

struct BlockingRead {
    entered: std::sync::mpsc::Sender<()>,
    release: Arc<std::sync::atomic::AtomicBool>,
}
impl demi_core::native::NativeToolHost for BlockingRead {
    fn execute(
        &self,
        _: &str,
        _: &str,
        _: &ProposedToolCall,
        _: &std::sync::atomic::AtomicBool,
    ) -> demi_core::native::NativeToolResult {
        self.entered.send(()).unwrap();
        while !self.release.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        demi_core::native::NativeToolResult::Output("{}".into())
    }
}
struct ProposeRead;
#[async_trait]
impl Provider for ProposeRead {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!()
    }
    async fn turn_request(
        &self,
        _: Work,
        _: Option<ProviderRequest>,
        _: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("read".into()),
            response: Some(ProviderResponse {
                text: "read".into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![ProposedToolCall {
                    id: "read-call".into(),
                    name: "read_file".into(),
                    arguments_json: r#"{"path":"target","max_bytes":1}"#.into(),
                }],
            }),
        })
    }
}
#[tokio::test]
async fn detached_prior_read_worker_excludes_write_runtime_until_its_permit_drains() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("read.db")).await.unwrap();
    let id = root(&s, "read", true).await;
    s.set_workspace_grant(&id, Some("read-scope"))
        .await
        .unwrap();
    let (entered, received) = std::sync::mpsc::channel();
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runtime = Runtime::start_with_tools(
        s.clone(),
        Arc::new(ProposeRead),
        config(),
        Arc::new(BlockingRead {
            entered,
            release: release.clone(),
        }),
    )
    .await
    .unwrap();
    tokio::task::spawn_blocking(move || received.recv_timeout(Duration::from_secs(5)))
        .await
        .unwrap()
        .unwrap();
    runtime.shutdown().await.unwrap(); // existing read-host contract detaches blocking I/O
    let (h, _rx) = host(Outcome::Success);
    assert!(
        Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
            .await
            .is_err()
    );
    release.store(true, Ordering::Release);
    let write = timeout(Duration::from_secs(5), async {
        loop {
            match Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
                .await
            {
                Ok(runtime) => break runtime,
                Err(_) => sleep(Duration::from_millis(5)).await,
            }
        }
    })
    .await
    .unwrap();
    write.shutdown().await.unwrap();
}

#[tokio::test]
async fn sustained_dispatch_traffic_does_not_starve_ready_root() {
    let s = Store::memory().await.unwrap();
    let parent = root(&s, "flood-parent", false).await;
    let child_id = child(&s, &parent, "flood-child").await;
    let r = request("flood-effect");
    park(&s, &child_id, &r, "flood-provider", "flood-call").await;
    s.approve_parked_approval(&r).await.unwrap();
    let (h, mut rx) = host(Outcome::Success);
    let runtime = Arc::new(
        Runtime::start_with_approved_writes(s.clone(), provider(), config(), h.clone())
            .await
            .unwrap(),
    );
    assert!(runtime.dispatch_approved_write(r.clone()).await.unwrap());
    begun(&mut rx).await;
    let count = Arc::new(AtomicUsize::new(0));
    let mut flooders = Vec::new();
    for _ in 0..32 {
        let runtime = runtime.clone();
        let r = r.clone();
        let count = count.clone();
        flooders.push(tokio::spawn(async move {
            loop {
                assert!(!runtime.dispatch_approved_write(r.clone()).await.unwrap());
                count.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    timeout(Duration::from_secs(5), async {
        while count.load(Ordering::SeqCst) < 100 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let ready = root(&s, "unrelated-ready-root", true).await;
    // Observe progress while command traffic is still replenishing the queue.
    let progressed = timeout(Duration::from_secs(1), async {
        loop {
            if s.snapshot(&ready).await.unwrap().agent.state == AgentState::Idle {
                break;
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .is_ok();
    let completed = count.load(Ordering::SeqCst);
    for task in flooders {
        task.abort();
        let _ = task.await;
    }
    until_state(&s, &ready, AgentState::Idle).await;
    h.release.add_permits(1);
    until_state(&s, &child_id, AgentState::Idle).await;
    Arc::try_unwrap(runtime)
        .ok()
        .unwrap()
        .shutdown()
        .await
        .unwrap();
    assert!(
        progressed,
        "ready root starved while {completed} dispatches were served"
    );
}

struct StopBeforeReply(std::sync::Mutex<Option<Runtime>>);
#[async_trait]
impl Provider for StopBeforeReply {
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        // Signal stop in the same poll that makes this successful result available.
        // The supervisor's biased stop branch must win over its ready join branch.
        drop(self.0.lock().unwrap().take());
        Ok(TurnOutcome::Reply(
            "must not publish during shutdown".into(),
        ))
    }
}

#[tokio::test]
async fn shutdown_discards_ready_provider_result_instead_of_dispatching_it() {
    let s = Store::memory().await.unwrap();
    let id = root(&s, "stop", false).await;
    let p = Arc::new(StopBeforeReply(std::sync::Mutex::new(None)));
    let runtime = Runtime::start(s.clone(), p.clone(), config())
        .await
        .unwrap();
    *p.0.lock().unwrap() = Some(runtime);
    s.execute(
        "trigger-stop",
        Command::Send {
            target_id: id.clone(),
            source_id: None,
            text: "start".into(),
        },
    )
    .await
    .unwrap();
    until_state(&s, &id, AgentState::NeedsAttention).await;
    assert!(
        s.snapshot(&id)
            .await
            .unwrap()
            .messages
            .iter()
            .all(|m| m.role != "assistant")
    );
    assert_eq!(
        s.invocations(&id, 0, 100).await.unwrap()[0].state,
        InvocationState::Unknown
    );
}

struct Capture(mpsc::UnboundedSender<ProviderRequest>);
#[async_trait]
impl Provider for Capture {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "fixture".into(),
            model: "offline".into(),
        })
    }
    async fn turn(&self, _work: Work) -> Result<TurnOutcome> {
        Ok(TurnOutcome::Reply("done".into()))
    }
    async fn turn_request(
        &self,
        _work: Work,
        request: Option<ProviderRequest>,
        _progress: broadcast::Sender<demi_core::ProviderProgress>,
    ) -> std::result::Result<TurnResult, demi_core::ProviderFailure> {
        self.0.send(request.unwrap()).unwrap();
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("done".into()),
            response: None,
        })
    }
}
#[tokio::test]
async fn follow_up_provider_sees_exact_pair_not_private_request() {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path().join("context.db")).await.unwrap();
    let id = root(&s, "context", true).await;
    let r = request("arbitrary-id");
    park(&s, &id, &r, "opaque-provider", "opaque-call").await;
    s.approve_parked_approval(&r).await.unwrap();
    let (tx, mut turns) = mpsc::unbounded_channel();
    let (h, mut rx) = host(Outcome::Success);
    let runtime =
        Runtime::start_with_approved_writes(s.clone(), Arc::new(Capture(tx)), config(), h.clone())
            .await
            .unwrap();
    assert!(runtime.dispatch_approved_write(r).await.unwrap());
    begun(&mut rx).await;
    s.execute(
        "after",
        Command::Steer {
            target_id: id.clone(),
            text: "later owner input".into(),
        },
    )
    .await
    .unwrap();
    h.release.add_permits(1);
    let projected = timeout(Duration::from_secs(5), turns.recv())
        .await
        .unwrap()
        .unwrap();
    let idx = projected
        .context
        .iter()
        .position(|m| m.role == ContextRole::ToolResult)
        .unwrap();
    let pair: ToolResult = serde_json::from_str(&projected.context[idx].text).unwrap();
    assert_eq!(
        (pair.call_id.as_str(), pair.text.as_str()),
        ("opaque-call", r#"{"ok":true}"#)
    );
    assert_eq!(projected.context[idx - 1].role, ContextRole::AssistantCalls);
    assert!(
        projected
            .context
            .iter()
            .any(|m| m.text.contains("later owner input"))
    );
    assert!(!format!("{projected:?}").contains("private bytes"));
    until_state(&s, &id, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
}
