#![cfg(target_os = "linux")]
//! The actual observation-only host through public Store and Runtime APIs.
use anyhow::Result;
use async_trait::async_trait;
use demi_core::{
    AgentState, Command, EffectClass, EffectKind, InvocationIntent, InvocationState,
    ProposedToolCall, Provider, ProviderRequest, ProviderResponse, ProviderSelection,
    ProviderUsage, RunAuthority, Runtime, RuntimeConfig, Store, TurnOutcome, TurnResult, Work,
    WriteProposalHost,
};
use demi_workspace::{
    file_edit::{self, ApprovedFileWriteHost, model::FileWriteProposalHost},
    registration,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{broadcast, mpsc},
    time::{sleep, timeout},
};

const BEFORE: &str = "privateBeforeSentinel307\n";
const AFTER: &str = "model replacement\n";
const CALL: &str = "independent wire call !🍰";
const PROVIDER: &str = "arbitrary provider identity @31";
struct Fixture {
    dir: tempfile::TempDir,
    root: PathBuf,
    store: Store,
    agent: String,
    scope: String,
}
async fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("privateRootSentinel941");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), BEFORE).unwrap();
    let store = Store::open(dir.path().join("db")).await.unwrap();
    let scope = registration::register(&store, &root, vec![])
        .await
        .unwrap()
        .scope;
    let agent = store
        .execute(
            "create",
            Command::CreateRoot {
                name: "fixture".into(),
            },
        )
        .await
        .unwrap()
        .agent_id;
    store
        .execute(
            "send",
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "begin".into(),
            },
        )
        .await
        .unwrap();
    Fixture {
        dir,
        root,
        store,
        agent,
        scope,
    }
}
async fn grant(f: &Fixture) {
    f.store
        .set_effect_grant(&f.agent, EffectKind::Write, Some(&f.scope))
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
        text: "review replacement".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: CALL.into(),
            name: "replace_existing_file".into(),
            arguments_json: serde_json::json!({"path":"file", "replacement":AFTER}).to_string(),
        }],
    }
}
fn config() -> RuntimeConfig {
    RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(2),
    }
}
async fn started(f: &Fixture) -> RunAuthority {
    let (work, auth) = f.store.claim_authorized(&f.agent).await.unwrap().unwrap();
    f.store
        .prepare_provider_invocation(
            InvocationIntent {
                id: PROVIDER.into(),
                run_id: work.run_id,
                agent_id: f.agent.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "fixture".into(),
                scope: "provider".into(),
                policy: "explicit".into(),
                operation_fingerprint: PROVIDER.into(),
                recipient_key: None,
                retry_of: None,
            },
            Some(selection()),
        )
        .await
        .unwrap();
    assert!(f.store.start_invocation(PROVIDER).await.unwrap());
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
fn unchanged(f: &Fixture) {
    assert_eq!(fs::read(f.root.join("file")).unwrap(), BEFORE.as_bytes());
    assert_eq!(fs::read_dir(&f.root).unwrap().count(), 1); // no staged/temporary write
}
struct Offline {
    calls: AtomicUsize,
    response: ProviderResponse,
    requests: mpsc::UnboundedSender<ProviderRequest>,
    offered_agents: Vec<String>,
}
#[async_trait]
impl Provider for Offline {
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
        let req = request.unwrap();
        assert!(
            req.tools
                .iter()
                .all(|t| !matches!(t.name.as_str(), "read_file" | "list_files" | "search"))
        );
        assert_eq!(
            req.tools
                .iter()
                .filter(|t| t.name == "replace_existing_file")
                .count(),
            usize::from(self.offered_agents.contains(&req.agent_id)),
        );
        let _ = self.requests.send(req);
        let mut r = self.response.clone();
        if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
            r.tool_calls.clear();
            r.text = "finished follow-up".into();
        }
        Ok(TurnResult {
            outcome: TurnOutcome::Reply(r.text.clone()),
            response: Some(r),
        })
    }
}
fn provider(r: ProviderResponse) -> (Arc<Offline>, mpsc::UnboundedReceiver<ProviderRequest>) {
    provider_with_offers(r, vec![])
}
fn provider_with_offers(
    r: ProviderResponse,
    offered_agents: Vec<String>,
) -> (Arc<Offline>, mpsc::UnboundedReceiver<ProviderRequest>) {
    let (requests, rx) = mpsc::unbounded_channel();
    (
        Arc::new(Offline {
            calls: AtomicUsize::new(0),
            response: r,
            requests,
            offered_agents,
        }),
        rx,
    )
}
async fn received(rx: &mut mpsc::UnboundedReceiver<ProviderRequest>) -> ProviderRequest {
    timeout(Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap()
}
async fn private_projection(s: &Store, id: &str, projection: &str) {
    let snap = s.snapshot(id).await.unwrap();
    let public = format!(
        "{projection}{:?}{:?}",
        snap.messages,
        s.events(0, 100).await.unwrap()
    );
    assert!(!public.contains("privateBeforeSentinel307"));
    assert!(!public.contains("privateRootSentinel941"));
    assert!(!public.contains("registration_descriptor"));
    assert!(!public.contains("diff"));
    for term in ["privateBeforeSentinel307", "privateRootSentinel941"] {
        assert!(s.search(id, term, 10).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn typed_runtime_parks_private_exact_request_without_write_and_denial_pairs_before_input() {
    let f = fixture().await;
    grant(&f).await;
    let (p, mut requests) = provider(response());
    let runtime = Runtime::start_with_write_proposals(
        f.store.clone(),
        p.clone(),
        config(),
        Arc::new(FileWriteProposalHost::new(&f.scope).unwrap()),
    )
    .await
    .unwrap();
    received(&mut requests).await;
    until_state(&f.store, &f.agent, AgentState::WaitingApproval).await;
    let rows = f.store.approvals(&f.agent, 0, 100).await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    let req = &row.request;
    assert_ne!(req.invocation_id, CALL);
    assert_eq!(row.decision, None);
    assert_eq!(row.invocation_state, InvocationState::Intent);
    let parked = f.store.parked_approval(&req.invocation_id).await.unwrap();
    assert_eq!(parked.call_id, CALL);
    assert_ne!(parked.provider_invocation_id, req.invocation_id);
    assert_eq!(parked.result, None);
    let invocations = f.store.invocations(&f.agent, 0, 100).await.unwrap();
    assert_eq!(invocations.len(), 2);
    assert_eq!(invocations[0].state, InvocationState::Succeeded);
    assert_eq!(
        invocations[0].provider_turn.as_ref().unwrap().response,
        Some(response())
    );
    let review = file_edit::inspect(req).unwrap();
    assert_eq!(review.before, BEFORE.as_bytes());
    assert_eq!(review.replacement, AFTER.as_bytes());
    assert!(review.diff.contains("privateBeforeSentinel307"));
    assert!(
        std::str::from_utf8(&req.parameters)
            .unwrap()
            .contains("privateRootSentinel941")
    );
    unchanged(&f);
    f.store
        .execute(
            "queued",
            Command::Steer {
                target_id: f.agent.clone(),
                text: "input deferred until pair".into(),
            },
        )
        .await
        .unwrap();
    // Build a projection from the persisted public context while still waiting.
    let snap = f.store.snapshot(&f.agent).await.unwrap();
    let projected = demi_core::project(
        &Work {
            run_id: parked.approval.run_id.clone(),
            generation: snap.agent.generation,
            agent: snap.agent,
            messages: snap.messages,
            mail: snap.mailbox,
        },
        selection(),
    );
    // An unresolved pair must be rejected rather than silently omitting it.
    assert!(projected.is_err());
    private_projection(&f.store, &f.agent, "").await;
    runtime.shutdown().await.unwrap();
    f.store
        .deny_parked_approval(&req.invocation_id)
        .await
        .unwrap();
    let snap = f.store.snapshot(&f.agent).await.unwrap();
    assert_eq!(
        snap.messages
            .iter()
            .map(|m| m.role.as_str())
            .collect::<Vec<_>>(),
        ["user", "assistant_calls", "tool_result", "user"]
    );
    let pair: serde_json::Value = serde_json::from_str(&snap.messages[2].content).unwrap();
    assert_eq!(pair["call_id"], CALL);
    assert_eq!(pair["text"], r#"{"error":"denied"}"#);
    assert_eq!(snap.messages[3].content, "input deferred until pair");
    let next = Runtime::start(f.store.clone(), p, config()).await.unwrap();
    let request = received(&mut requests).await;
    let public = serde_json::to_string(&request).unwrap();
    assert!(public.contains(CALL));
    assert!(public.contains("denied"));
    assert!(public.contains("model replacement"));
    private_projection(&f.store, &f.agent, &public).await;
    until_state(&f.store, &f.agent, AgentState::Idle).await;
    next.shutdown().await.unwrap();
    unchanged(&f);
}

#[tokio::test]
async fn registered_host_rejects_wrong_scope_foreign_store_and_fenced_token_before_filesystem() {
    let f = fixture().await;
    grant(&f).await;
    let a = started(&f).await;
    let p = f
        .store
        .begin_write_proposal(&a, PROVIDER, response())
        .await
        .unwrap();
    // Remove the filesystem entirely: scope/identity/fence errors still win.
    fs::remove_dir_all(&f.root).unwrap();
    let wrong = FileWriteProposalHost::new("other-explicit-scope").unwrap();
    assert_eq!(
        wrong.preflight(&f.store, &p).await.unwrap_err().to_string(),
        "proposal scope mismatch"
    );
    let h = FileWriteProposalHost::new(&f.scope).unwrap();
    let foreign = Store::memory().await.unwrap();
    assert_eq!(
        h.preflight(&foreign, &p).await.unwrap_err().to_string(),
        "wrong_store_proposal"
    );
    grant(&f).await; // exact same scope, new epoch
    assert_eq!(
        h.preflight(&f.store, &p).await.unwrap_err().to_string(),
        "write proposal fenced"
    );
    assert!(
        f.store
            .approvals(&f.agent, 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
    for scope in ["", " \t", "bad\n", &"s".repeat(129)] {
        assert!(FileWriteProposalHost::new(scope).is_err());
    }
}

#[tokio::test]
async fn typed_host_mapping_cannot_park_after_same_scope_mutation() {
    let f = fixture().await;
    grant(&f).await;
    let a = started(&f).await;
    let p = f
        .store
        .begin_write_proposal(&a, PROVIDER, response())
        .await
        .unwrap();
    let h = FileWriteProposalHost::new(&f.scope).unwrap();
    let r = h.preflight(&f.store, &p).await.unwrap();
    // Deterministic boundary after observation but before the parking transaction.
    f.store
        .set_effect_grant(&f.agent, EffectKind::Write, None)
        .await
        .unwrap();
    grant(&f).await;
    assert!(f.store.park_write_proposal(&p, r).await.is_err());
    assert!(
        f.store
            .approvals(&f.agent, 0, 100)
            .await
            .unwrap()
            .is_empty()
    );
    unchanged(&f);
}

#[tokio::test]
async fn runtime_uses_shared_strict_parser_and_sanitizes_preflight_errors() {
    let replacements = [
        r#"{"path":"file","replacement":"ok","path":"file"}"#.to_owned(),
        r#"{"path":"file","replacement":"ok","replac\u0065ment":"ok"}"#.to_owned(),
        r#"{"path":"file","replacement":"ok","scope":"forged"}"#.to_owned(),
        r#"{"path":false,"replacement":"ok"}"#.to_owned(),
        r#"["file","ok"]"#.to_owned(),
        r#"{"path":"file","replacement":""}"#.to_owned(),
        serde_json::json!({"path":"file","replacement":"a".repeat(513)}).to_string(),
        r#"{"path":"../private","replacement":"ok"}"#.to_owned(),
        r#"{"path":"missing","replacement":"ok"}"#.to_owned(),
        format!(r#"{{"path":"file","replacement":"{}"}}"#, "a".repeat(2048)),
    ];
    for args in replacements {
        let f = fixture().await;
        grant(&f).await;
        let mut r = response();
        r.tool_calls[0].arguments_json = args;
        let (p, _) = provider(r);
        let runtime = Runtime::start_with_write_proposals(
            f.store.clone(),
            p,
            config(),
            Arc::new(FileWriteProposalHost::new(&f.scope).unwrap()),
        )
        .await
        .unwrap();
        until_state(&f.store, &f.agent, AgentState::NeedsAttention).await;
        assert!(
            f.store
                .approvals(&f.agent, 0, 100)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            f.store.invocations(&f.agent, 0, 100).await.unwrap().len(),
            1
        );
        private_projection(&f.store, &f.agent, "").await;
        unchanged(&f);
        runtime.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn fresh_typed_approval_survives_reopen_and_proposal_runtime_remains_inert() {
    let f = fixture().await;
    grant(&f).await;
    let (p, _) = provider(response());
    let runtime = Runtime::start_with_write_proposals(
        f.store.clone(),
        p.clone(),
        config(),
        Arc::new(FileWriteProposalHost::new(&f.scope).unwrap()),
    )
    .await
    .unwrap();
    until_state(&f.store, &f.agent, AgentState::WaitingApproval).await;
    runtime.shutdown().await.unwrap();
    let request = f
        .store
        .approvals(&f.agent, 0, 10)
        .await
        .unwrap()
        .remove(0)
        .request;
    f.store.approve_parked_approval(&request).await.unwrap();
    let Fixture {
        dir,
        root,
        store,
        agent,
        scope,
    } = f;
    drop(store);
    let s = reopen(&dir.path().join("db")).await;
    let rt = Runtime::start_with_write_proposals(
        s.clone(),
        p.clone(),
        config(),
        Arc::new(FileWriteProposalHost::new(scope).unwrap()),
    )
    .await
    .unwrap();
    sleep(Duration::from_millis(20)).await;
    assert_eq!(p.calls.load(Ordering::SeqCst), 1);
    let parked = s.parked_approval(&request.invocation_id).await.unwrap();
    assert_eq!(parked.approval.invocation_state, InvocationState::Intent);
    assert_eq!(parked.result, None);
    assert_eq!(
        s.snapshot(&agent).await.unwrap().agent.state,
        AgentState::WaitingApproval
    );
    assert_eq!(fs::read(root.join("file")).unwrap(), BEFORE.as_bytes());
    rt.shutdown().await.unwrap();
}

#[tokio::test]
async fn standalone_owner_review_and_explicit_writer_remain_separately_composable() {
    let f = fixture().await;
    grant(&f).await;
    let (p, mut requests) = provider(response());
    let rt = Runtime::start_with_write_proposals(
        f.store.clone(),
        p.clone(),
        config(),
        Arc::new(FileWriteProposalHost::new(&f.scope).unwrap()),
    )
    .await
    .unwrap();
    received(&mut requests).await;
    until_state(&f.store, &f.agent, AgentState::WaitingApproval).await;
    rt.shutdown().await.unwrap();
    let request = f
        .store
        .approvals(&f.agent, 0, 10)
        .await
        .unwrap()
        .remove(0)
        .request;
    // These are existing trusted owner APIs, not a model/product path. Typed
    // inspection and fresh mapping are still required independently of consent.
    let review = file_edit::model::revalidate_parked(&f.store, &request.invocation_id)
        .await
        .unwrap();
    assert_eq!(review.before, BEFORE.as_bytes());
    f.store.approve_parked_approval(&request).await.unwrap();
    unchanged(&f);
    let writer = Runtime::start_with_approved_writes(
        f.store.clone(),
        p,
        config(),
        Arc::new(ApprovedFileWriteHost::default()),
    )
    .await
    .unwrap();
    assert!(
        writer
            .dispatch_approved_write(request.clone())
            .await
            .unwrap()
    );
    let follow_up = received(&mut requests).await;
    let public = serde_json::to_string(&follow_up).unwrap();
    assert!(public.contains(CALL));
    private_projection(&f.store, &f.agent, &public).await;
    until_state(&f.store, &f.agent, AgentState::Idle).await;
    writer.shutdown().await.unwrap();
    assert_eq!(fs::read(f.root.join("file")).unwrap(), AFTER.as_bytes());
    let parked = f
        .store
        .parked_approval(&request.invocation_id)
        .await
        .unwrap();
    assert_eq!(parked.result.as_deref(), Some(r#"{"ok":true}"#));
    assert_eq!(parked.approval.invocation_state, InvocationState::Succeeded);
}

#[tokio::test]
async fn prepared_library_requests_offer_only_exact_agent_write_grants_without_read_inheritance() {
    let f = fixture().await;
    grant(&f).await;
    let other = registration::register(&f.store, &f.root, vec![])
        .await
        .unwrap();
    let mut children = Vec::new();
    for case in 0..6 {
        let id = f
            .store
            .execute(
                &format!("spawn-{case}"),
                Command::Spawn {
                    parent_id: f.agent.clone(),
                    name: format!("child-{case}"),
                    prompt: "begin".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        match case {
            0 => {} // parent Write grant must not be inherited
            1 => f
                .store
                .set_workspace_grant(&id, Some(&f.scope))
                .await
                .unwrap(),
            2 => f
                .store
                .set_effect_grant(&id, EffectKind::Process, Some(&f.scope))
                .await
                .unwrap(),
            3 => {
                f.store
                    .set_effect_grant(&id, EffectKind::Write, Some(&f.scope))
                    .await
                    .unwrap();
                f.store
                    .set_effect_grant(&id, EffectKind::Write, None)
                    .await
                    .unwrap();
            }
            4 => f
                .store
                .set_effect_grant(&id, EffectKind::Write, Some(&other.scope))
                .await
                .unwrap(),
            5 => f
                .store
                .set_effect_grant(&id, EffectKind::Write, Some(&f.scope))
                .await
                .unwrap(),
            _ => unreachable!(),
        }
        children.push(id);
    }
    let mut reply = response();
    reply.tool_calls.clear();
    let (p, mut requests) = provider_with_offers(reply, vec![f.agent.clone(), children[5].clone()]);
    let prepared = demi_workspace::startup::prepare(&f.store, None, Some(&f.scope), || {
        Ok(p.clone() as Arc<dyn Provider>)
    })
    .await
    .unwrap();
    assert!(prepared.read_host.is_none());
    let rt = Runtime::start_with_write_proposals(
        f.store.clone(),
        prepared.provider,
        config(),
        prepared.write_proposal_host.unwrap(),
    )
    .await
    .unwrap();
    for _ in 0..7 {
        let req = received(&mut requests).await;
        let projected = serde_json::to_string(&req).unwrap();
        assert!(!projected.contains(&f.scope));
        assert!(!projected.contains(&other.scope));
        private_projection(&f.store, &req.agent_id, &projected).await;
        until_state(&f.store, &req.agent_id, AgentState::Idle).await;
    }
    rt.shutdown().await.unwrap();
    unchanged(&f);
}

#[tokio::test]
async fn prepared_advertised_real_proposal_parks_private_unsafe_intent_and_restart_is_inert() {
    for approve in [false, true] {
        let f = fixture().await;
        grant(&f).await;
        let (p, mut requests) = provider_with_offers(response(), vec![f.agent.clone()]);
        let prepared = demi_workspace::startup::prepare(&f.store, None, Some(&f.scope), || {
            Ok(p.clone() as Arc<dyn Provider>)
        })
        .await
        .unwrap();
        assert!(prepared.read_host.is_none());
        let rt = Runtime::start_with_write_proposals(
            f.store.clone(),
            prepared.provider,
            config(),
            prepared.write_proposal_host.unwrap(),
        )
        .await
        .unwrap();
        let req = received(&mut requests).await;
        let projected = serde_json::to_string(&req).unwrap();
        assert!(!projected.contains(&f.scope));
        until_state(&f.store, &f.agent, AgentState::WaitingApproval).await;
        let row = f.store.approvals(&f.agent, 0, 100).await.unwrap().remove(0);
        assert_eq!(row.decision, None);
        assert_eq!(row.invocation_state, InvocationState::Intent);
        let entries = f.store.invocations(&f.agent, 0, 100).await.unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].state, InvocationState::Succeeded);
        assert_eq!(entries[1].intent.class, EffectClass::Unsafe);
        assert_eq!(entries[1].state, InvocationState::Intent);
        assert!(
            rt.dispatch_approved_write(row.request.clone())
                .await
                .is_err()
        );
        let parked = f
            .store
            .parked_approval(&row.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(parked.call_id, CALL);
        assert_eq!(parked.result, None);
        assert_ne!(parked.provider_invocation_id, row.request.invocation_id);
        let review = file_edit::inspect(&row.request).unwrap();
        assert_eq!(review.before, BEFORE.as_bytes());
        assert_eq!(review.replacement, AFTER.as_bytes());
        private_projection(&f.store, &f.agent, &projected).await;
        unchanged(&f);
        rt.shutdown().await.unwrap();
        if approve {
            f.store.approve_parked_approval(&row.request).await.unwrap();
        }
        let expected = f
            .store
            .parked_approval(&row.request.invocation_id)
            .await
            .unwrap();
        let Fixture {
            dir,
            root,
            store,
            agent,
            scope,
        } = f;
        drop(store);
        let store = reopen(&dir.path().join("db")).await;
        let independent = store
            .execute(
                "independent-root",
                Command::CreateRoot {
                    name: "independent".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "independent-send",
                Command::Send {
                    target_id: independent.clone(),
                    source_id: None,
                    text: "begin".into(),
                },
            )
            .await
            .unwrap();
        // Its request is a scheduler-progress barrier: the parked agent must not
        // start provider work or dispatch while an independent root completes.
        let (p, mut requests) = provider({
            let mut r = response();
            r.tool_calls.clear();
            r
        });
        let prepared = demi_workspace::startup::prepare(&store, None, Some(&scope), || {
            Ok(p.clone() as Arc<dyn Provider>)
        })
        .await
        .unwrap();
        let rt = Runtime::start_with_write_proposals(
            store.clone(),
            prepared.provider,
            config(),
            prepared.write_proposal_host.unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(received(&mut requests).await.agent_id, independent);
        until_state(&store, &independent, AgentState::Idle).await;
        rt.shutdown().await.unwrap();
        assert_eq!(p.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.snapshot(&agent).await.unwrap().agent.state,
            AgentState::WaitingApproval
        );
        assert_eq!(
            store
                .parked_approval(&row.request.invocation_id)
                .await
                .unwrap(),
            expected
        );
        assert_eq!(fs::read(root.join("file")).unwrap(), BEFORE.as_bytes());
        private_projection(&store, &agent, "").await;
    }
}
