//! Exact offline owner submission, not a provider/tool decision surface. Store ownership
//! lasts through validation, admission, terminal observation, and joined runtime shutdown.
use std::{
    future::Future,
    io::{self, Write},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, ensure};
use demi_core::{
    ApprovalDecision, EffectKind, InvocationState, ParkedApproval, ProviderResponse, Runtime,
    RuntimeConfig, Store, ToolResult,
};
use demi_workspace::file_edit::{self, ApprovedFileWriteHost, model};
use tokio::time::{Instant, interval, sleep_until};

const SUCCESS: &[u8] = b"File edit succeeded; follow-up requires a separate provider start.\n";
const COMPLETED: &[u8] = b"File edit already completed; no effect repeated.\n";
const POLL: Duration = Duration::from_millis(25);
const DEADLINE: Duration = Duration::from_secs(30);
const FIXED_RESULT: &str = r#"{"ok":true}"#;

fn unavailable() -> anyhow::Error {
    anyhow::anyhow!(
        "file-edit dispatch unavailable; inspect persisted effect before any new submission"
    )
}
fn unknown() -> anyhow::Error {
    anyhow::anyhow!(
        "file-edit outcome unknown; inspect persisted effect; never automatically retry"
    )
}

pub async fn run(store: &Store, id: &str, scope: &str) -> Result<()> {
    let original = store.parked_approval(id).await.map_err(|_| unavailable())?;
    let request = &original.approval.request;
    ensure!(
        request.kind == EffectKind::Write && request.scope == scope,
        unavailable()
    );
    // Typed historical inspection does not read the target. In particular a completed
    // atomic replacement cannot reproduce its old inode/before-state on resubmission.
    file_edit::inspect(request).map_err(|_| unavailable())?;
    if original.approval.invocation_state == InvocationState::Succeeded
        && successful_pair(store, &original, &original).await?
    {
        return output(COMPLETED).await;
    }
    if matches!(
        original.approval.invocation_state,
        InvocationState::Started
            | InvocationState::Unknown
            | InvocationState::Succeeded
            | InvocationState::Failed
    ) {
        return Err(unknown());
    }
    ensure!(
        original.approval.invocation_state == InvocationState::Intent
            && original.approval.decision == Some(ApprovalDecision::Approved)
            && original.result.is_none(),
        unavailable()
    );
    // Reject stale approved Intent before durable start, rather than needlessly making
    // it ambiguous. This includes registered identity/policy and original call mapping.
    // The real writer independently repeats all checks at its live effect boundaries.
    model::revalidate_parked(store, id)
        .await
        .map_err(|_| unavailable())?;

    // Register both Unix signals before creating a runtime. A signal during admission
    // can race a durable start: always fence and join, never drop and report no effect.
    let signal = super::tui::shutdown_signal().map_err(|_| unavailable())?;
    let runtime = Runtime::start_write_dispatch(
        store.clone(),
        RuntimeConfig::default(),
        Arc::new(ApprovedFileWriteHost::default()),
    )
    .await
    .map_err(|_| unavailable())?;
    dispatch_lifecycle(store, &original, runtime, signal, DEADLINE).await?;
    output(SUCCESS).await
}

async fn dispatch_lifecycle(
    store: &Store,
    original: &ParkedApproval,
    runtime: Runtime,
    signal: impl Future,
    deadline_duration: Duration,
) -> Result<()> {
    let request = &original.approval.request;
    let id = &request.invocation_id;
    tokio::pin!(signal);
    let admission = tokio::select! {
        biased;
        _ = &mut signal => Err(unknown()),
        result = runtime.dispatch_approved_write(request.clone()) => result.map_err(|_| unknown()),
    };
    // Acceptance is not completion. Do not shutdown/fence a healthy admitted write
    // until a durable terminal outcome is observed. Timeout/signals fence AND drain;
    // the drain is deliberately not time-limited (a noncooperative host can block it).
    if matches!(admission, Ok(true)) {
        let mut poll = interval(POLL);
        let deadline = sleep_until(Instant::now() + deadline_duration);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                biased;
                _ = &mut signal => break,
                _ = &mut deadline => break,
                _ = poll.tick() => {
                    match store.parked_approval(id).await {
                        Ok(row) if matches!(row.approval.invocation_state,
                            InvocationState::Intent | InvocationState::Started) => {},
                        _ => break,
                    }
                }
            }
        }
    }
    // Every path after creation reaches this joined shutdown, including admission
    // failure and failed Store polling. Inspect final state only after the drain.
    let shutdown = runtime.shutdown().await;
    let final_row = store.parked_approval(id).await.map_err(|_| unknown())?;
    shutdown.map_err(|_| unknown())?;
    if successful_pair(store, original, &final_row).await? {
        return Ok(());
    }
    if matches!(admission, Ok(false)) && &final_row == original {
        anyhow::bail!(
            "file-edit dispatch not admitted; no automatic replay; submit explicitly only after inspecting capacity"
        )
    }
    Err(unknown())
}

async fn successful_pair(
    store: &Store,
    original: &ParkedApproval,
    row: &ParkedApproval,
) -> Result<bool> {
    if row.approval.request != original.approval.request
        || row.provider_invocation_id != original.provider_invocation_id
        || row.call_id != original.call_id
        || row.approval.decision != Some(ApprovalDecision::Approved)
        || row.approval.invocation_state != InvocationState::Succeeded
        || row.result.as_deref() != Some(FIXED_RESULT)
    {
        return Ok(false);
    }
    let snapshot = store
        .snapshot(&row.approval.agent_id)
        .await
        .map_err(|_| unknown())?;
    Ok(snapshot.messages.windows(2).any(|pair| {
        if pair[0].role != "assistant_calls" || pair[1].role != "tool_result" {
            return false;
        }
        let Ok(response) = serde_json::from_str::<ProviderResponse>(&pair[0].content) else {
            return false;
        };
        let Ok(result) = serde_json::from_str::<ToolResult>(&pair[1].content) else {
            return false;
        };
        response.tool_calls.len() == 1
            && response.tool_calls[0].id == row.call_id
            && response.tool_calls[0].name == row.approval.request.operation
            && result.call_id == row.call_id
            && result.text == FIXED_RESULT
    }))
}

async fn output(message: &'static [u8]) -> Result<()> {
    let result = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut stdout = io::stdout().lock();
        stdout.write_all(message)?;
        stdout.flush()
    })
    .await;
    match result {
        Ok(Ok(())) => Ok(()),
        _ => anyhow::bail!(
            "file-edit dispatch output unavailable; inspect persisted effect; never automatically retry"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use demi_core::{
        AgentState, ApprovalRequest, ApprovedWriteHost, Command, EffectClass, InvocationIntent,
        ParkedDispatch, ProposedToolCall, ProviderSelection, ProviderUsage,
    };
    use std::{
        future::{pending, poll_fn, ready},
        pin::Pin,
        sync::atomic::{AtomicUsize, Ordering},
        task::{Context, Waker},
    };
    use tokio::{
        sync::{Semaphore, mpsc, oneshot},
        task::JoinHandle,
        time::timeout,
    };

    const WAIT: Duration = Duration::from_secs(5);

    // Trusted opaque parking is sufficient here: run()'s typed validation is covered
    // by product subprocess fixtures. These lifecycle tests never access a filesystem.
    async fn approved(store: &Store, name: &str) -> ParkedApproval {
        let agent = store
            .execute(name, Command::CreateRoot { name: name.into() })
            .await
            .unwrap()
            .agent_id;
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
        store
            .set_effect_grant(&agent, EffectKind::Write, Some("scope"))
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(&agent).await.unwrap().unwrap();
        let provider = format!("provider-{name}");
        store
            .prepare_provider_invocation(
                InvocationIntent {
                    id: provider.clone(),
                    run_id: work.run_id,
                    agent_id: agent,
                    generation: work.generation,
                    class: EffectClass::ProviderBillable,
                    version: "v1".into(),
                    target: "offline".into(),
                    scope: "provider".into(),
                    policy: "explicit".into(),
                    operation_fingerprint: provider.clone(),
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
        assert!(store.start_invocation(&provider).await.unwrap());
        let request = ApprovalRequest {
            invocation_id: format!("effect-{name}"),
            kind: EffectKind::Write,
            operation: "replace_file".into(),
            target: "target".into(),
            parameters: b"private opaque before/after".to_vec(),
            version: "v1".into(),
            scope: "scope".into(),
        };
        store
            .park_approval_proposal(
                &authority,
                &provider,
                ProviderResponse {
                    text: "proposal".into(),
                    response_id: None,
                    usage: ProviderUsage {
                        input_tokens: None,
                        output_tokens: None,
                        total_tokens: None,
                    },
                    tool_calls: vec![ProposedToolCall {
                        id: format!("original-call-{name}"),
                        name: request.operation.clone(),
                        arguments_json: r#"{"path":"target"}"#.into(),
                    }],
                },
                request.clone(),
            )
            .await
            .unwrap();
        store.approve_parked_approval(&request).await.unwrap();
        store.parked_approval(&request.invocation_id).await.unwrap()
    }

    struct FakeApprovedWriteHost {
        entered: mpsc::UnboundedSender<String>,
        release: Semaphore,
        returned: AtomicUsize,
    }
    #[async_trait]
    impl ApprovedWriteHost for FakeApprovedWriteHost {
        async fn execute(&self, store: &Store, receipt: &ParkedDispatch) -> Result<()> {
            assert!(store.parked_dispatch_live(receipt).await?);
            self.entered
                .send(receipt.request().invocation_id.clone())
                .unwrap();
            // Model noncooperative external work/cleanup: fencing must not drop it.
            self.release.acquire().await?.forget();
            self.returned.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    fn host() -> (Arc<FakeApprovedWriteHost>, mpsc::UnboundedReceiver<String>) {
        let (entered, rx) = mpsc::unbounded_channel();
        (
            Arc::new(FakeApprovedWriteHost {
                entered,
                release: Semaphore::new(0),
                returned: AtomicUsize::new(0),
            }),
            rx,
        )
    }
    async fn runtime(store: &Store, host: &Arc<FakeApprovedWriteHost>) -> Runtime {
        Runtime::start_write_dispatch(store.clone(), RuntimeConfig::default(), host.clone())
            .await
            .unwrap()
    }
    fn lifecycle(
        store: &Store,
        original: &ParkedApproval,
        runtime: Runtime,
        signal: impl Future<Output = ()> + Send + 'static,
        deadline: Duration,
    ) -> JoinHandle<Result<()>> {
        let (store, original) = (store.clone(), original.clone());
        tokio::spawn(async move {
            dispatch_lifecycle(&store, &original, runtime, signal, deadline).await
        })
    }
    async fn entered(rx: &mut mpsc::UnboundedReceiver<String>, original: &ParkedApproval) {
        assert_eq!(
            timeout(WAIT, rx.recv()).await.unwrap().unwrap(),
            original.approval.request.invocation_id
        );
    }
    async fn state(store: &Store, original: &ParkedApproval, expected: InvocationState) {
        timeout(WAIT, async {
            loop {
                if store
                    .parked_approval(&original.approval.request.invocation_id)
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
    async fn lease_held(store: &Store, host: &Arc<FakeApprovedWriteHost>) {
        assert!(
            Runtime::start_write_dispatch(store.clone(), RuntimeConfig::default(), host.clone())
                .await
                .is_err()
        );
        assert_eq!(host.returned.load(Ordering::SeqCst), 0);
    }
    async fn late_success_only(store: &Store, original: &ParkedApproval) {
        let row = store
            .parked_approval(&original.approval.request.invocation_id)
            .await
            .unwrap();
        assert_eq!(row.approval.invocation_state, InvocationState::Unknown);
        assert_eq!(row.approval.request, original.approval.request);
        assert_eq!(row.provider_invocation_id, original.provider_invocation_id);
        assert_eq!(row.call_id, original.call_id);
        assert!(row.result.is_none());
        assert!(!successful_pair(store, original, &row).await.unwrap());
        let invocation = store
            .invocations(&original.approval.agent_id, 0, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.intent.id == original.approval.request.invocation_id)
            .unwrap();
        assert!(
            invocation
                .evidence
                .unwrap()
                .starts_with("late successful parked effect observed after fence")
        );
        let snapshot = store.snapshot(&original.approval.agent_id).await.unwrap();
        assert_eq!(snapshot.agent.state, AgentState::NeedsAttention);
        assert!(!snapshot.messages.iter().any(|m| m.role == "tool_result"));
    }
    fn assert_pending(future: Pin<&mut impl Future>) {
        assert!(
            future
                .poll(&mut Context::from_waker(Waker::noop()))
                .is_pending()
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn healthy_admission_waits_for_host_and_exact_pair_before_shutdown() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "healthy").await;
        let (host, mut rx) = host();
        let runtime = runtime(&store, &host).await;
        let (waiting, observed) = oneshot::channel();
        let mut waiting = Some(waiting);
        let mut polls = 0;
        let signal = poll_fn(move |_| {
            polls += 1;
            // First poll queues admission, second observes its reply, third enters
            // the completion wait. This event proves true was not treated as done.
            if polls == 3 {
                waiting.take().unwrap().send(()).unwrap();
            }
            std::task::Poll::Pending
        });
        let task = lifecycle(&store, &original, runtime, signal, DEADLINE);
        entered(&mut rx, &original).await;
        timeout(WAIT, observed).await.unwrap().unwrap();
        state(&store, &original, InvocationState::Started).await;
        assert!(!task.is_finished());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        timeout(WAIT, task).await.unwrap().unwrap().unwrap();
        let row = store
            .parked_approval(&original.approval.request.invocation_id)
            .await
            .unwrap();
        assert!(successful_pair(&store, &original, &row).await.unwrap());
        assert_eq!(row.approval.request, original.approval.request);
        assert_eq!(row.provider_invocation_id, original.provider_invocation_id);
        assert_eq!(row.call_id, original.call_id);
        assert_eq!(row.result.as_deref(), Some(FIXED_RESULT));
        let snapshot = store.snapshot(&original.approval.agent_id).await.unwrap();
        let pair = snapshot
            .messages
            .windows(2)
            .find(|pair| pair[0].role == "assistant_calls" && pair[1].role == "tool_result")
            .unwrap();
        let call: ProviderResponse = serde_json::from_str(&pair[0].content).unwrap();
        let result: ToolResult = serde_json::from_str(&pair[1].content).unwrap();
        assert_eq!(call.tool_calls.len(), 1);
        assert_eq!(call.tool_calls[0].id, original.call_id);
        assert_eq!(call.tool_calls[0].name, original.approval.request.operation);
        assert_eq!(result.call_id, original.call_id);
        assert_eq!(result.text, FIXED_RESULT);
        assert_eq!(snapshot.agent.state, AgentState::Ready);
        assert_eq!(host.returned.load(Ordering::SeqCst), 1);
        self::runtime(&store, &host).await.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn signal_after_entry_fences_then_joins_late_success() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "signal").await;
        let (host, mut rx) = host();
        let (stop, mut signal) = oneshot::channel();
        let (waiting, observed) = oneshot::channel();
        let mut waiting = Some(waiting);
        let mut polls = 0;
        let signal = poll_fn(move |cx| {
            polls += 1;
            if polls == 3 {
                waiting.take().unwrap().send(()).unwrap();
            }
            Pin::new(&mut signal).poll(cx).map(|r| r.unwrap())
        });
        let task = lifecycle(
            &store,
            &original,
            runtime(&store, &host).await,
            signal,
            DEADLINE,
        );
        entered(&mut rx, &original).await;
        timeout(WAIT, observed).await.unwrap().unwrap();
        stop.send(()).unwrap();
        state(&store, &original, InvocationState::Unknown).await;
        assert!(!task.is_finished());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        assert_eq!(
            timeout(WAIT, task)
                .await
                .unwrap()
                .unwrap()
                .unwrap_err()
                .to_string(),
            unknown().to_string()
        );
        late_success_only(&store, &original).await;
        runtime(&store, &host).await.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn deadline_fences_and_drains_without_retry() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "deadline").await;
        let (host, mut rx) = host();
        let mut task = Box::pin(dispatch_lifecycle(
            &store,
            &original,
            runtime(&store, &host).await,
            pending::<()>(),
            Duration::from_millis(1),
        ));
        assert_pending(task.as_mut()); // Queue only; the deadline has not started.
        entered(&mut rx, &original).await;
        // Start the short deadline only after the entered barrier, avoiding a race
        // between an already expired timer and the host's first liveness check.
        tokio::select! {
            result = &mut task => panic!("returned before blocked host joined: {result:?}"),
            _ = state(&store, &original, InvocationState::Unknown) => {},
        }
        assert_pending(task.as_mut());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        assert!(timeout(WAIT, task).await.unwrap().is_err());
        late_success_only(&store, &original).await;
        let runtime = runtime(&store, &host).await;
        assert!(
            !runtime
                .dispatch_approved_write(original.approval.request.clone())
                .await
                .unwrap()
        );
        runtime.shutdown().await.unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!(host.returned.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn ready_signal_precedes_admission_and_leaves_approved_intent_untouched() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "pre-signaled").await;
        let events = store.events(0, 1000).await.unwrap();
        let (host, mut rx) = host();
        assert!(
            timeout(
                WAIT,
                dispatch_lifecycle(
                    &store,
                    &original,
                    runtime(&store, &host).await,
                    ready(()),
                    DEADLINE
                )
            )
            .await
            .unwrap()
            .is_err()
        );
        assert_eq!(
            store
                .parked_approval(&original.approval.request.invocation_id)
                .await
                .unwrap(),
            original
        );
        assert_eq!(
            serde_json::to_value(store.events(0, 1000).await.unwrap()).unwrap(),
            serde_json::to_value(events).unwrap()
        );
        runtime(&store, &host).await.shutdown().await.unwrap();
        assert!(rx.try_recv().is_err());
        assert_eq!(host.returned.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn signal_wins_unobserved_admission_reply_but_still_drains_won_start() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "admission-race").await;
        let (host, mut rx) = host();
        let runtime = runtime(&store, &host).await;
        let (stop, signal) = oneshot::channel();
        let mut task = Box::pin(dispatch_lifecycle(
            &store,
            &original,
            runtime,
            async { signal.await.unwrap() },
            DEADLINE,
        ));
        assert_pending(task.as_mut()); // Enqueue admission, deliberately do not observe reply.
        entered(&mut rx, &original).await; // Durable start and host entry already won.
        stop.send(()).unwrap();
        assert_pending(task.as_mut()); // Both ready: biased signal wins, shutdown begins.
        state(&store, &original, InvocationState::Unknown).await;
        assert_pending(task.as_mut());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        assert!(timeout(WAIT, task).await.unwrap().is_err());
        late_success_only(&store, &original).await;
        self::runtime(&store, &host).await.shutdown().await.unwrap();
    }

    async fn admission_failure_drains(missing_request: bool) {
        let store = Store::memory().await.unwrap();
        let active = approved(&store, "active").await;
        let waiting = approved(&store, "waiting").await;
        let (host, mut rx) = host();
        let runtime = runtime(&store, &host).await;
        assert!(
            runtime
                .dispatch_approved_write(active.approval.request.clone())
                .await
                .unwrap()
        );
        entered(&mut rx, &active).await;
        let mut submitted = waiting.clone();
        if missing_request {
            submitted.approval.request.invocation_id = "missing-approval".into();
        } else {
            // Durable fencing frees the DB root slot, not the still-blocked host's
            // active runtime slot. Admission must remain denied until it joins.
            store
                .set_effect_grant(&active.approval.agent_id, EffectKind::Write, None)
                .await
                .unwrap();
            state(&store, &active, InvocationState::Unknown).await;
        }
        let (admission, observed) = oneshot::channel();
        let mut admission = Some(admission);
        let mut polls = 0;
        let signal = poll_fn(move |_| {
            polls += 1;
            if polls == 2 {
                admission.take().unwrap().send(()).unwrap();
            }
            std::task::Poll::Pending
        });
        let task = lifecycle(&store, &submitted, runtime, signal, DEADLINE);
        timeout(WAIT, observed).await.unwrap().unwrap();
        state(&store, &active, InvocationState::Unknown).await;
        assert!(!task.is_finished());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        let error = timeout(WAIT, task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err()
            .to_string();
        if missing_request {
            assert_eq!(error, unknown().to_string());
        } else {
            assert!(error.contains("not admitted; no automatic replay"));
        }
        late_success_only(&store, &active).await;
        assert_eq!(
            store
                .parked_approval(&waiting.approval.request.invocation_id)
                .await
                .unwrap(),
            waiting
        );
        let runtime = self::runtime(&store, &host).await; // Lease/capacity are reusable only after join.
        assert!(
            !runtime
                .dispatch_approved_write(active.approval.request.clone())
                .await
                .unwrap()
        );
        assert!(rx.try_recv().is_err()); // Denied admission did not leave an automatic job.
        let task = lifecycle(&store, &waiting, runtime, pending(), DEADLINE);
        entered(&mut rx, &waiting).await; // Separate explicit submission is required.
        host.release.add_permits(1);
        timeout(WAIT, task).await.unwrap().unwrap().unwrap();
        assert_eq!(host.returned.load(Ordering::SeqCst), 2);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn capacity_denial_keeps_other_intent_and_drains_retained_worker() {
        admission_failure_drains(false).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn admission_store_error_still_drains_retained_worker() {
        admission_failure_drains(true).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn polling_store_error_and_failed_final_read_cannot_skip_join() {
        let store = Store::memory().await.unwrap();
        let original = approved(&store, "poll-error").await;
        let (host, mut rx) = host();
        // An empty observation Store deterministically returns real lookup errors,
        // without adding a Store mock, production fault hook or filesystem corruption.
        let observation = Store::memory().await.unwrap();
        let mut task = Box::pin(dispatch_lifecycle(
            &observation,
            &original,
            runtime(&store, &host).await,
            pending::<()>(),
            DEADLINE,
        ));
        assert_pending(task.as_mut());
        entered(&mut rx, &original).await;
        tokio::select! {
            result = &mut task => panic!("returned before blocked host joined: {result:?}"),
            _ = state(&store, &original, InvocationState::Unknown) => {},
        }
        assert_pending(task.as_mut());
        lease_held(&store, &host).await;
        host.release.add_permits(1);
        assert_eq!(
            timeout(WAIT, task).await.unwrap().unwrap_err().to_string(),
            unknown().to_string()
        );
        assert_eq!(host.returned.load(Ordering::SeqCst), 1);
        late_success_only(&store, &original).await;
        runtime(&store, &host).await.shutdown().await.unwrap();
    }
}
