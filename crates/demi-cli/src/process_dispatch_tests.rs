#![cfg(target_os = "linux")]
//! Deterministic Process use of the shared owner drain helper, without product hooks.
use super::effect_dispatch::{self, Kind};
use anyhow::Result;
use async_trait::async_trait;
use demi_core::{
    ApprovalRequest, ApprovedProcessHost, Command, EffectClass, EffectKind, InvocationIntent,
    InvocationState, ParkedApproval, ParkedDispatch, ProposedToolCall, ProviderResponse,
    ProviderSelection, ProviderUsage, Runtime, RuntimeConfig, Store,
    process::{
        ProcessArguments, ProcessObservation, ProcessStop, ProcessStream, ProcessTermination,
    },
};
use std::{
    future::{Future, pending, ready},
    pin::Pin,
    sync::Arc,
    task::{Context, Waker},
    time::Duration,
};
use tokio::{
    sync::{Semaphore, mpsc, oneshot},
    time::timeout,
};
const WAIT: Duration = Duration::from_secs(5);
struct Fixture {
    _temp: tempfile::TempDir,
    store: Store,
    original: ParkedApproval,
}
async fn approved(store: &Store, root: &std::path::Path, name: &str) -> ParkedApproval {
    let scope = demi_workspace::registration::register(store, root, vec![])
        .await
        .unwrap()
        .scope;
    let agent = store
        .execute(name, Command::CreateRoot { name: name.into() })
        .await
        .unwrap()
        .agent_id;
    store
        .set_effect_grant(&agent, EffectKind::Process, Some(&scope))
        .await
        .unwrap();
    store
        .execute(
            &format!("send-{name}"),
            Command::Send {
                target_id: agent.clone(),
                source_id: None,
                text: "offline".into(),
            },
        )
        .await
        .unwrap();
    let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
    let id = format!("provider-{name}");
    store
        .prepare_provider_invocation(
            InvocationIntent {
                id: id.clone(),
                run_id: work.run_id,
                agent_id: agent,
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: "v1".into(),
                target: "offline".into(),
                scope: "provider".into(),
                policy: "fixture".into(),
                operation_fingerprint: id.clone(),
                recipient_key: None,
                retry_of: None,
            },
            Some(ProviderSelection {
                provider: "offline".into(),
                model: "fixture".into(),
            }),
        )
        .await
        .unwrap();
    store.start_invocation(&id).await.unwrap();
    let path = root.to_str().unwrap().to_owned();
    let policy = demi_workspace::process::ProcessPolicyV1 {
        version: 1,
        executables: vec!["/usr/bin/true".into()],
        path: vec!["/usr/bin".into()],
        home: path.clone(),
        cargo_home: path.clone(),
        tmpdir: path,
        authority: "same-user-unconfined".into(),
        network: "ambient-unrestricted".into(),
        output: "provider-context".into(),
    };
    let args = ProcessArguments {
        executable: "/usr/bin/true".into(),
        argv: vec![],
        timeout_ms: 1000,
    };
    let request: ApprovalRequest = demi_workspace::process::preflight(
        store,
        &scope,
        &format!("effect-{name}"),
        &args,
        &policy,
    )
    .await
    .unwrap();
    let response = ProviderResponse {
        text: "offline".into(),
        response_id: None,
        usage: ProviderUsage {
            input_tokens: None,
            output_tokens: None,
            total_tokens: None,
        },
        tool_calls: vec![ProposedToolCall {
            id: format!("original-call-{name}"),
            name: "run_process".into(),
            arguments_json: serde_json::to_string(&args).unwrap(),
        }],
    };
    store
        .park_approval_proposal(&authority, &id, response, request.clone())
        .await
        .unwrap();
    store.approve_parked_approval(&request).await.unwrap();
    store.parked_approval(&request.invocation_id).await.unwrap()
}
impl Fixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::memory().await.unwrap();
        let original = approved(&store, temp.path(), "first").await;
        Self {
            _temp: temp,
            store,
            original,
        }
    }
}
struct Host {
    entered: mpsc::UnboundedSender<()>,
    release: Semaphore,
}
#[async_trait]
impl ApprovedProcessHost for Host {
    async fn execute(
        &self,
        store: &Store,
        dispatch: &ParkedDispatch,
        _: ProcessStop,
    ) -> Result<ProcessObservation> {
        assert!(store.parked_dispatch_live(dispatch).await?);
        self.entered.send(()).unwrap();
        self.release.acquire().await?.forget();
        Ok(ProcessObservation {
            termination: ProcessTermination::Exited { code: 0 },
            stdout: ProcessStream {
                head: b"private result after fence".to_vec(),
                tail: vec![],
                total_bytes: 26,
                count_saturated: false,
            },
            stderr: ProcessStream {
                head: vec![],
                tail: vec![],
                total_bytes: 0,
                count_saturated: false,
            },
        })
    }
}
fn host() -> (Arc<Host>, mpsc::UnboundedReceiver<()>) {
    let (entered, rx) = mpsc::unbounded_channel();
    (
        Arc::new(Host {
            entered,
            release: Semaphore::new(0),
        }),
        rx,
    )
}
async fn runtime(store: &Store, host: &Arc<Host>) -> Runtime {
    Runtime::start_process_dispatch(store.clone(), RuntimeConfig::default(), host.clone())
        .await
        .unwrap()
}
fn poll_pending(future: Pin<&mut impl Future>) {
    assert!(
        future
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
}
async fn state(f: &Fixture, expected: InvocationState) {
    timeout(WAIT, async {
        loop {
            if f.store
                .parked_approval(&f.original.approval.request.invocation_id)
                .await
                .unwrap()
                .approval
                .invocation_state
                == expected
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}
async fn entered(rx: &mut mpsc::UnboundedReceiver<()>) {
    timeout(WAIT, rx.recv()).await.unwrap().unwrap();
}
async fn lease(f: &Fixture, h: &Arc<Host>) {
    assert!(
        Runtime::start_process_dispatch(f.store.clone(), RuntimeConfig::default(), h.clone())
            .await
            .is_err()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn process_healthy_and_non_success_results_are_paired_only_after_join() {
    let f = Fixture::new().await;
    let (h, mut rx) = host();
    let mut task = Box::pin(effect_dispatch::lifecycle(
        Kind::Process,
        &f.store,
        &f.original,
        runtime(&f.store, &h).await,
        pending::<()>(),
        WAIT,
    ));
    poll_pending(task.as_mut());
    entered(&mut rx).await;
    poll_pending(task.as_mut());
    lease(&f, &h).await;
    h.release.add_permits(1);
    timeout(WAIT, task).await.unwrap().unwrap();
    let row = f
        .store
        .parked_approval(&f.original.approval.request.invocation_id)
        .await
        .unwrap();
    assert!(
        effect_dispatch::paired(Kind::Process, &f.store, &f.original, &row)
            .await
            .unwrap()
    );
    runtime(&f.store, &h).await.shutdown().await.unwrap();
}

async fn stop_case(case: &str) {
    let f = Fixture::new().await;
    let (h, mut rx) = host();
    let observation = Store::memory().await.unwrap();
    let store = if case == "poll-error" {
        &observation
    } else {
        &f.store
    };
    let (send, signal) = oneshot::channel();
    let deadline = if case == "deadline" {
        Duration::from_millis(1)
    } else {
        WAIT
    };
    let mut task = Box::pin(effect_dispatch::lifecycle(
        Kind::Process,
        store,
        &f.original,
        runtime(&f.store, &h).await,
        async {
            let _ = signal.await;
        },
        deadline,
    ));
    poll_pending(task.as_mut());
    entered(&mut rx).await;
    if case == "race" {
        send.send(()).unwrap();
        poll_pending(task.as_mut());
    } else {
        poll_pending(task.as_mut());
        if case == "signal" {
            send.send(()).unwrap();
        }
        tokio::select! { result = &mut task => panic!("returned before join: {result:?}"), _ = state(&f,InvocationState::Unknown) => {} }
    }
    state(&f, InvocationState::Unknown).await;
    poll_pending(task.as_mut());
    lease(&f, &h).await;
    h.release.add_permits(1);
    assert!(timeout(WAIT, task).await.unwrap().is_err());
    let row = f
        .store
        .parked_approval(&f.original.approval.request.invocation_id)
        .await
        .unwrap();
    assert_eq!(row.approval.invocation_state, InvocationState::Unknown);
    assert!(row.result.is_none());
    assert!(
        !effect_dispatch::paired(Kind::Process, &f.store, &f.original, &row)
            .await
            .unwrap()
    );
    let invocation = f
        .store
        .invocations(&f.original.approval.agent_id, 0, 100)
        .await
        .unwrap()
        .into_iter()
        .find(|v| v.intent.id == f.original.approval.request.invocation_id)
        .unwrap();
    assert!(
        invocation
            .evidence
            .unwrap()
            .contains("execution observed, not command success")
    );
    let snap = f
        .store
        .snapshot(&f.original.approval.agent_id)
        .await
        .unwrap();
    assert!(
        !snap
            .messages
            .iter()
            .any(|m| m.role == "tool_result" || m.content.contains("private result after fence"))
    );
    runtime(&f.store, &h).await.shutdown().await.unwrap();
}
#[tokio::test(flavor = "current_thread")]
async fn process_signal_waits_for_retained_worker() {
    stop_case("signal").await;
}
#[tokio::test(flavor = "current_thread")]
async fn process_deadline_waits_for_retained_worker() {
    stop_case("deadline").await;
}
#[tokio::test(flavor = "current_thread")]
async fn process_poll_error_and_final_read_error_cannot_skip_join() {
    stop_case("poll-error").await;
}
#[tokio::test(flavor = "current_thread")]
async fn process_signal_wins_admission_reply_race_but_still_joins() {
    stop_case("race").await;
}
#[tokio::test(flavor = "current_thread")]
async fn process_presignaled_admission_leaves_intent_untouched_and_releases_lease() {
    let f = Fixture::new().await;
    let (h, mut rx) = host();
    assert!(
        effect_dispatch::lifecycle(
            Kind::Process,
            &f.store,
            &f.original,
            runtime(&f.store, &h).await,
            ready(()),
            WAIT
        )
        .await
        .is_err()
    );
    assert_eq!(
        f.store
            .parked_approval(&f.original.approval.request.invocation_id)
            .await
            .unwrap(),
        f.original
    );
    assert!(rx.try_recv().is_err());
    runtime(&f.store, &h).await.shutdown().await.unwrap();
}
async fn admission_case(missing: bool) {
    let f = Fixture::new().await;
    let waiting = approved(&f.store, f._temp.path(), "waiting").await;
    let (h, mut rx) = host();
    let rt = runtime(&f.store, &h).await;
    assert!(
        rt.dispatch_approved_process(f.original.approval.request.clone())
            .await
            .unwrap()
    );
    entered(&mut rx).await;
    let mut submitted = waiting.clone();
    if missing {
        submitted.approval.request.invocation_id = "missing-id".into();
    }
    let mut task = Box::pin(effect_dispatch::lifecycle(
        Kind::Process,
        &f.store,
        &submitted,
        rt,
        pending::<()>(),
        WAIT,
    ));
    poll_pending(task.as_mut());
    tokio::select! { result=&mut task => panic!("returned before join: {result:?}"), _=state(&f,InvocationState::Unknown)=>{} }
    poll_pending(task.as_mut());
    lease(&f, &h).await;
    h.release.add_permits(1);
    let error = timeout(WAIT, task).await.unwrap().unwrap_err().to_string();
    assert!(error.contains(if missing {
        "outcome unknown"
    } else {
        "not admitted; no automatic replay"
    }));
    assert_eq!(
        f.store
            .parked_approval(&waiting.approval.request.invocation_id)
            .await
            .unwrap(),
        waiting
    );
    let rt = runtime(&f.store, &h).await;
    assert!(rx.try_recv().is_err());
    assert!(
        rt.dispatch_approved_process(waiting.approval.request.clone())
            .await
            .unwrap()
    );
    entered(&mut rx).await;
    h.release.add_permits(1);
    timeout(WAIT, async {
        loop {
            if f.store
                .parked_approval(&waiting.approval.request.invocation_id)
                .await
                .unwrap()
                .approval
                .invocation_state
                == InvocationState::Succeeded
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    rt.shutdown().await.unwrap();
}
#[tokio::test(flavor = "current_thread")]
async fn process_admission_error_joins_existing_worker() {
    admission_case(true).await;
}
#[tokio::test(flavor = "current_thread")]
async fn process_capacity_false_joins_and_requires_explicit_later_submission() {
    admission_case(false).await;
}
