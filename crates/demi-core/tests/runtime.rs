use std::{sync::Arc, time::Duration};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use demi_core::{
    AgentState, Command, InvocationState, Provider, ProviderErrorKind, ProviderFailure,
    ProviderProgress, ProviderResponse, ProviderSelection, ProviderUsage, Runtime, RuntimeConfig,
    ScriptedProvider, Store, TurnOutcome, TurnResult, Work,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

struct ControlledProvider {
    tx: mpsc::UnboundedSender<(Work, oneshot::Sender<Answer>)>,
}
#[derive(Debug)]
enum Answer {
    Reply(&'static str),
    Ask(&'static str),
    Fail,
    Panic,
    Oversize,
}

#[async_trait]
impl Provider for ControlledProvider {
    async fn turn(&self, work: Work) -> Result<TurnOutcome> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .send((work, tx))
            .map_err(|_| anyhow!("test listener closed"))?;
        match rx.await? {
            Answer::Reply(text) => Ok(TurnOutcome::Reply(text.into())),
            Answer::Ask(text) => Ok(TurnOutcome::RequestInput(text.into())),
            Answer::Fail => Err(anyhow!("deliberate provider failure")),
            Answer::Panic => panic!("deliberate provider panic"),
            Answer::Oversize => Ok(TurnOutcome::Reply("x".repeat(65_537))),
        }
    }
}

struct InvalidResponseProvider;
#[async_trait]
impl Provider for InvalidResponseProvider {
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "openai".into(),
            model: "fixture".into(),
        })
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        unreachable!("typed provider only")
    }
    async fn turn_typed(
        &self,
        work: Work,
        _: tokio::sync::broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let text = if work.agent.name == "bad" {
            "mismatch"
        } else {
            "valid"
        };
        Ok(TurnResult {
            outcome: TurnOutcome::Reply("valid".into()),
            response: Some(ProviderResponse {
                text: text.into(),
                response_id: None,
                usage: ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![],
            }),
        })
    }
}

#[tokio::test]
async fn invalid_typed_result_fails_one_agent_without_stopping_supervisor() {
    let store = Store::memory().await.unwrap();
    let bad = command(&store, Command::CreateRoot { name: "bad".into() }).await;
    let good = command(
        &store,
        Command::CreateRoot {
            name: "good".into(),
        },
    )
    .await;
    for (id, key) in [(&bad, "bad-input"), (&good, "good-input")] {
        store
            .execute(
                key,
                Command::Send {
                    target_id: id.clone(),
                    source_id: None,
                    text: "test".into(),
                },
            )
            .await
            .unwrap();
    }
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(InvalidResponseProvider),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    state(&store, &bad, AgentState::NeedsAttention).await;
    state(&store, &good, AgentState::Idle).await;
    let entry = &store.invocations(&bad, 0, 10).await.unwrap()[0];
    assert_eq!(entry.state, InvocationState::Unknown);
    assert_eq!(
        entry
            .provider_turn
            .as_ref()
            .unwrap()
            .error
            .as_ref()
            .unwrap()
            .kind,
        ProviderErrorKind::Limit
    );
    runtime.shutdown().await.unwrap();
}

// Preparing an invocation must fail before dispatch. After retained context
// preparation joins, the send-boundary failure must fence its already-claimed
// run before the supervisor exits, without inventing a billable start.
struct InvalidMetadataProvider;
#[async_trait]
impl Provider for InvalidMetadataProvider {
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        (" ", "v1", "test")
    }
    async fn turn(&self, _: Work) -> Result<TurnOutcome> {
        panic!("invalid metadata must not dispatch")
    }
}

#[tokio::test]
async fn failed_prepare_fences_claim_before_supervisor_exits() {
    let store = Store::memory().await.unwrap();
    let root = command(
        &store,
        Command::CreateRoot {
            name: "root".into(),
        },
    )
    .await;
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "pending".into(),
        },
    )
    .await;
    let runtime = Runtime::start(
        store.clone(),
        Arc::new(InvalidMetadataProvider),
        RuntimeConfig::default(),
    )
    .await
    .unwrap();
    state(&store, &root, AgentState::NeedsAttention).await;
    let error = timeout(Duration::from_secs(3), runtime.shutdown())
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("prepare provider invocation"),
        "{error:#}"
    );
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::NeedsAttention
    );
    assert!(store.invocations(&root, 0, 10).await.unwrap().is_empty());
    assert_eq!(store.recover().await.unwrap(), 0);
    command(
        &store,
        Command::Retry {
            target_id: root.clone(),
        },
    )
    .await;
    assert_eq!(
        store.snapshot(&root).await.unwrap().agent.state,
        AgentState::Ready
    );
}

type PendingTurn = (Work, oneshot::Sender<Answer>);

fn controlled() -> (Arc<dyn Provider>, mpsc::UnboundedReceiver<PendingTurn>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Arc::new(ControlledProvider { tx }), rx)
}

async fn command(store: &Store, command: Command) -> String {
    store
        .execute(&uuid::Uuid::new_v4().to_string(), command)
        .await
        .unwrap()
        .agent_id
}
async fn next(rx: &mut mpsc::UnboundedReceiver<PendingTurn>) -> PendingTurn {
    timeout(Duration::from_secs(3), rx.recv())
        .await
        .unwrap()
        .unwrap()
}
async fn state(store: &Store, id: &str, expected: AgentState) {
    timeout(Duration::from_secs(3), async {
        loop {
            if store.snapshot(id).await.unwrap().agent.state == expected {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{id} never reached {expected:?}"));
}

#[tokio::test]
async fn supervisor_bounds_workers_fences_cancellation_and_recovers_explicitly() {
    let store = Store::memory().await.unwrap();
    let root = command(
        &store,
        Command::CreateRoot {
            name: "root".into(),
        },
    )
    .await;
    let a = command(
        &store,
        Command::Spawn {
            parent_id: root.clone(),
            name: "a".into(),
            prompt: "one".into(),
        },
    )
    .await;
    let b = command(
        &store,
        Command::Spawn {
            parent_id: root.clone(),
            name: "b".into(),
            prompt: "two".into(),
        },
    )
    .await;
    let c = command(
        &store,
        Command::Spawn {
            parent_id: root.clone(),
            name: "c".into(),
            prompt: "three".into(),
        },
    )
    .await;
    let (provider, mut rx) = controlled();
    let config = RuntimeConfig {
        max_workers: 2,
        poll_interval: Duration::from_millis(10),
    };
    let runtime = Runtime::start(store.clone(), provider, config.clone())
        .await
        .unwrap();
    let (first, mut first_answer) = next(&mut rx).await;
    let (second, second_answer) = next(&mut rx).await;
    for work in [&first, &second] {
        let entries = store.invocations(&work.agent.id, 0, 10).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].state, InvocationState::Started);
        assert_eq!(entries[0].intent.run_id, work.run_id);
    }
    assert_ne!(first.agent.id, second.agent.id);
    assert!([a.as_str(), b.as_str()].contains(&first.agent.id.as_str()));
    assert!([a.as_str(), b.as_str()].contains(&second.agent.id.as_str()));
    state(&store, &c, AgentState::Ready).await;
    // With both child slots blocked, the independent root slot must still work.
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "root hello".into(),
        },
    )
    .await;
    let (root_work, root_answer) = next(&mut rx).await;
    assert_eq!(root_work.agent.id, root);
    assert!(
        Runtime::start(
            store.clone(),
            Arc::new(ScriptedProvider::new(Duration::ZERO)),
            config.clone()
        )
        .await
        .is_err(),
        "second supervisor must not recover a live run"
    );
    state(&store, &root, AgentState::Running).await;
    root_answer.send(Answer::Reply("root alive")).unwrap();
    state(&store, &root, AgentState::Idle).await;
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content == "root alive")
    );
    assert!(
        timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err(),
        "third child exceeded cap"
    );

    // Cancel a blocked child; the task must be aborted and its late answer fenced.
    command(
        &store,
        Command::Cancel {
            target_id: first.agent.id.clone(),
        },
    )
    .await;
    state(&store, &first.agent.id, AgentState::Cancelled).await;
    assert_eq!(
        store.unresolved_invocations(0, 10).await.unwrap()[0].state,
        InvocationState::Unknown
    );
    timeout(Duration::from_secs(3), first_answer.closed())
        .await
        .unwrap();
    assert!(
        !store
            .finish(&first, "late stale answer", false)
            .await
            .unwrap()
    );
    assert!(
        !store
            .snapshot(&first.agent.id)
            .await
            .unwrap()
            .messages
            .iter()
            .any(|m| m.content == "late stale answer")
    );
    let (third, third_answer) = next(&mut rx).await;
    assert_eq!(third.agent.id, c);
    second_answer
        .send(Answer::Reply("child completed"))
        .unwrap();
    state(&store, &second.agent.id, AgentState::Idle).await;
    assert!(
        store
            .snapshot(&root)
            .await
            .unwrap()
            .mailbox
            .iter()
            .any(|mail| mail.source_id.as_deref() == Some(second.agent.id.as_str()))
    );

    // A provider error is durable needs_attention, with no implicit retry.
    third_answer.send(Answer::Fail).unwrap();
    state(&store, &c, AgentState::NeedsAttention).await;
    assert!(
        store
            .invocations(&c, 0, 10)
            .await
            .unwrap()
            .iter()
            .any(|i| i.state == InvocationState::Unknown)
    );
    assert!(
        timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err()
    );
    command(
        &store,
        Command::Retry {
            target_id: c.clone(),
        },
    )
    .await;
    let (retry, answer) = next(&mut rx).await;
    assert_eq!(retry.agent.id, c);
    assert_ne!(retry.generation, third.generation);
    answer.send(Answer::Panic).unwrap();
    state(&store, &c, AgentState::NeedsAttention).await;
    command(
        &store,
        Command::Retry {
            target_id: c.clone(),
        },
    )
    .await;
    let (too_large, answer) = next(&mut rx).await;
    assert_eq!(too_large.agent.id, c);
    answer.send(Answer::Oversize).unwrap();
    state(&store, &c, AgentState::NeedsAttention).await;

    // Human answer is a new explicit turn rather than an automatic continuation.
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "ask:question".into(),
        },
    )
    .await;
    let (ask, answer) = next(&mut rx).await;
    assert_eq!(ask.agent.id, root);
    answer.send(Answer::Ask("question")).unwrap();
    state(&store, &root, AgentState::WaitingInput).await;
    assert!(
        timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err()
    );
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "human reply".into(),
        },
    )
    .await;
    let (reply, answer) = next(&mut rx).await;
    assert_eq!(reply.agent.id, root);
    answer.send(Answer::Reply("thanks")).unwrap();
    state(&store, &root, AgentState::Idle).await;

    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "first turn".into(),
        },
    )
    .await;
    let (running, answer) = next(&mut rx).await;
    command(
        &store,
        Command::Steer {
            target_id: root.clone(),
            text: "next boundary".into(),
        },
    )
    .await;
    assert!(
        timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err(),
        "agent must have only one active turn"
    );
    answer.send(Answer::Reply("first result")).unwrap();
    let (steered, answer) = next(&mut rx).await;
    assert_eq!(running.agent.id, steered.agent.id);
    assert!(
        steered
            .mail
            .iter()
            .any(|mail| mail.content == "next boundary")
    );
    answer.send(Answer::Reply("steered result")).unwrap();
    state(&store, &root, AgentState::Idle).await;

    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "shutdown now".into(),
        },
    )
    .await;
    let (blocked, mut answer) = next(&mut rx).await;
    assert_eq!(blocked.agent.id, root);
    timeout(Duration::from_secs(3), runtime.shutdown())
        .await
        .unwrap()
        .unwrap();
    timeout(Duration::from_secs(3), answer.closed())
        .await
        .unwrap();
    state(&store, &root, AgentState::NeedsAttention).await;
    assert!(
        !store
            .finish(&blocked, "after shutdown", false)
            .await
            .unwrap()
    );

    // Simulate a crash between a durable claim and provider completion. Startup
    // recovers once, never replays that request until the user explicitly retries.
    let orphan = command(
        &store,
        Command::Spawn {
            parent_id: root.clone(),
            name: "orphan".into(),
            prompt: "crash".into(),
        },
    )
    .await;
    let claimed = store.claim(&orphan).await.unwrap().unwrap();
    let (provider, mut rx) = controlled();
    let runtime = Runtime::start(store.clone(), provider, config)
        .await
        .unwrap();
    state(&store, &orphan, AgentState::NeedsAttention).await;
    assert!(
        !store
            .finish(&claimed, "stale crash result", false)
            .await
            .unwrap()
    );
    assert!(
        timeout(Duration::from_millis(100), rx.recv())
            .await
            .is_err()
    );
    command(
        &store,
        Command::Retry {
            target_id: orphan.clone(),
        },
    )
    .await;
    let (recovered, answer) = next(&mut rx).await;
    assert_eq!(recovered.agent.id, orphan);
    assert_ne!(recovered.generation, claimed.generation);
    answer.send(Answer::Reply("explicitly retried")).unwrap();
    state(&store, &orphan, AgentState::Idle).await;
    runtime.shutdown().await.unwrap();
}

#[tokio::test]
async fn independent_stores_supervise_simultaneously_and_clones_do_not_recover_live_runs() {
    let first = Store::memory().await.unwrap();
    let second = Store::memory().await.unwrap();
    let first_root = command(
        &first,
        Command::CreateRoot {
            name: "first".into(),
        },
    )
    .await;
    let second_root = command(
        &second,
        Command::CreateRoot {
            name: "second".into(),
        },
    )
    .await;
    for (store, root) in [(&first, &first_root), (&second, &second_root)] {
        command(
            store,
            Command::Send {
                target_id: root.clone(),
                source_id: None,
                text: "work".into(),
            },
        )
        .await;
    }
    let (first_provider, mut first_rx) = controlled();
    let (second_provider, mut second_rx) = controlled();
    let config = RuntimeConfig {
        max_workers: 1,
        poll_interval: Duration::from_millis(10),
    };
    let first_runtime = Runtime::start(first.clone(), first_provider, config.clone())
        .await
        .unwrap();
    let (first_work, first_answer) = next(&mut first_rx).await;
    let second_runtime = Runtime::start(second.clone(), second_provider, config.clone())
        .await
        .unwrap();
    let (second_work, second_answer) = next(&mut second_rx).await;
    assert_eq!(first_work.agent.id, first_root);
    assert_eq!(second_work.agent.id, second_root);
    assert!(
        Runtime::start(
            first.clone(),
            Arc::new(ScriptedProvider::new(Duration::ZERO)),
            config.clone()
        )
        .await
        .is_err()
    );
    state(&first, &first_root, AgentState::Running).await;
    first_answer.send(Answer::Reply("first done")).unwrap();
    second_answer.send(Answer::Reply("second done")).unwrap();
    state(&first, &first_root, AgentState::Idle).await;
    state(&second, &second_root, AgentState::Idle).await;
    first_runtime.shutdown().await.unwrap();
    second_runtime.shutdown().await.unwrap();
    // The owned lease was released; this is a new supervisor, not an extra live one.
    let restarted = Runtime::start(
        first.clone(),
        Arc::new(ScriptedProvider::new(Duration::ZERO)),
        config,
    )
    .await
    .unwrap();
    restarted.shutdown().await.unwrap();
}

#[tokio::test]
async fn scripted_adapter_echoes_and_asks() {
    // The explicit adapter uses only a frozen Work snapshot (not external tools).
    let store = Store::memory().await.unwrap();
    let root = command(
        &store,
        Command::CreateRoot {
            name: "script".into(),
        },
    )
    .await;
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "hello".into(),
        },
    )
    .await;
    let work = store.claim(&root).await.unwrap().unwrap();
    assert_eq!(
        ScriptedProvider::new(Duration::ZERO)
            .turn(work.clone())
            .await
            .unwrap(),
        TurnOutcome::Reply("Echo: hello".into())
    );
    store.finish(&work, "Echo: hello", false).await.unwrap();
    command(
        &store,
        Command::Send {
            target_id: root.clone(),
            source_id: None,
            text: "ask: your name?".into(),
        },
    )
    .await;
    let work = store.claim(&root).await.unwrap().unwrap();
    assert_eq!(
        ScriptedProvider::new(Duration::ZERO)
            .turn(work)
            .await
            .unwrap(),
        TurnOutcome::RequestInput("your name?".into())
    );
}
