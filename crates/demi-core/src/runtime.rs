//! Bounded, in-process provider supervisor. SQLite owns the authoritative run state;
//! tasks only hold fenced `Work` snapshots and never write replies directly.
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use tokio::{
    sync::{broadcast, oneshot},
    task::{AbortHandle, Id, JoinHandle, JoinSet},
    time,
};

use crate::{
    model::{Agent, AgentState, EffectClass, InvocationIntent, Work},
    provider::{
        ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse,
        ProviderSelection,
    },
    store::{RunAuthority, Store},
};

#[async_trait]
pub trait Provider: Send + Sync + 'static {
    /// Non-secret provider identity/version/policy for durable audit, not a credential.
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        ("provider", "1", "billable-explicit-retry")
    }
    async fn turn(&self, work: Work) -> Result<TurnOutcome>;
    fn selection(&self) -> Option<ProviderSelection> {
        None
    }
    /// Only coarse non-content telemetry enters this bounded transient channel.
    /// Host-built context contains only granted definitions, never caller credentials.
    async fn turn_request(
        &self,
        work: Work,
        _request: Option<ProviderRequest>,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        self.turn_typed(work, progress).await
    }
    async fn turn_typed(
        &self,
        work: Work,
        _progress: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        self.turn(work)
            .await
            .map(|outcome| TurnResult {
                outcome,
                response: None,
            })
            .map_err(|_| ProviderFailure::new(ProviderErrorKind::Internal))
    }
}

#[derive(Debug, Clone)]
pub struct TurnResult {
    pub outcome: TurnOutcome,
    pub response: Option<ProviderResponse>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Reply(String),
    RequestInput(String),
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Maximum simultaneous child turns. A separate slot is reserved for a root.
    pub max_workers: usize,
    pub poll_interval: Duration,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            max_workers: 4,
            poll_interval: Duration::from_millis(25),
        }
    }
}

// Clones of a Store share a lease, but unrelated stores can supervise concurrently.
struct SupervisorLease(Arc<AtomicBool>);
impl SupervisorLease {
    fn acquire(store: &Store) -> Result<Self> {
        let running = store.supervisor_running();
        running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| anyhow!("a Demi runtime is already running for this store"))?;
        Ok(Self(running))
    }
}
impl Drop for SupervisorLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub struct Runtime {
    stop: Option<oneshot::Sender<()>>,
    supervisor: Option<JoinHandle<Result<()>>>,
    progress: broadcast::Sender<ProviderProgress>,
}

impl Runtime {
    pub async fn start(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
    ) -> Result<Self> {
        if config.max_workers == 0 || config.poll_interval.is_zero() {
            return Err(anyhow!("max_workers and poll_interval must be nonzero"));
        }
        let lease = SupervisorLease::acquire(&store)?;
        // Incomplete remote requests may already have been billed. Never replay them.
        store
            .recover()
            .await
            .context("recover incomplete provider runs")?;
        let (stop, stop_rx) = oneshot::channel();
        let (progress, _) = broadcast::channel(32);
        let stream = progress.clone();
        let supervisor = tokio::spawn(async move {
            let _lease = lease; // Retain ownership through abort/join/interruption.
            supervise(store, provider, config, stop_rx, stream).await
        });
        Ok(Self {
            stop: Some(stop),
            supervisor: Some(supervisor),
            progress,
        })
    }

    pub fn subscribe_progress(&self) -> broadcast::Receiver<ProviderProgress> {
        self.progress.subscribe()
    }

    /// Stop scheduling, abort and join workers, then durably interrupt unfinished runs.
    /// Database/supervisor errors are returned rather than detached.
    pub async fn shutdown(mut self) -> Result<()> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        self.supervisor
            .take()
            .expect("runtime supervisor present")
            .await
            .context("runtime supervisor panicked")?
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // A forgotten shutdown cannot leave provider tasks running forever. Explicit
        // shutdown must be used to receive errors and wait for durable cleanup.
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[derive(Default)]
struct SchedulerCursor {
    root: Option<String>,
    child: Option<String>,
}

struct Active {
    work: Work,
    authority: RunAuthority,
    invocation_id: String,
    provider_selected: bool,
    abort: AbortHandle,
}

async fn supervise(
    store: Store,
    provider: Arc<dyn Provider>,
    config: RuntimeConfig,
    mut stop: oneshot::Receiver<()>,
    progress: broadcast::Sender<ProviderProgress>,
) -> Result<()> {
    let mut tasks = JoinSet::new();
    let mut active: HashMap<String, Active> = HashMap::new();
    let mut cursor = SchedulerCursor::default();
    let mut interval = time::interval(config.poll_interval);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let result = loop {
        tokio::select! {
            biased;
            _ = &mut stop => break Ok(()),
            joined = tasks.join_next_with_id(), if !tasks.is_empty() => {
                if let Some(joined) = joined
                    && let Err(error) = handle_join(&store, &mut active, joined).await
                {
                    break Err(error);
                }
            }
            _ = interval.tick() => {
                if let Err(error) = reconcile_and_schedule(&store, &provider, &config, &mut tasks, &mut active, &progress, &mut cursor).await {
                    break Err(error);
                }
            }
        }
    };

    // Even if a Store operation failed, finish cancellation and report both errors.
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    let mut cleanup_errors = Vec::new();
    for entry in active.into_values() {
        if let Err(error) = store
            .interrupt(&entry.work, "runtime shutdown interrupted provider turn")
            .await
        {
            cleanup_errors.push(format!("{}: {error:#}", entry.work.agent.id));
        }
    }
    match (result, cleanup_errors.is_empty()) {
        (Ok(()), true) => Ok(()),
        (Err(error), true) => Err(error),
        (Ok(()), false) => Err(anyhow!(
            "shutdown interruption failed: {}",
            cleanup_errors.join("; ")
        )),
        (Err(error), false) => Err(error.context(format!(
            "shutdown interruption also failed: {}",
            cleanup_errors.join("; ")
        ))),
    }
}

async fn reconcile_and_schedule(
    store: &Store,
    provider: &Arc<dyn Provider>,
    config: &RuntimeConfig,
    tasks: &mut JoinSet<std::result::Result<TurnResult, ProviderFailure>>,
    active: &mut HashMap<String, Active>,
    progress: &broadcast::Sender<ProviderProgress>,
    cursor: &mut SchedulerCursor,
) -> Result<()> {
    let agents = store.agents().await.context("list agents for scheduling")?;
    // Do not admit another turn for an agent until its stale provider task is joined.
    for entry in active.values() {
        if !agents.iter().any(|agent| {
            agent.id == entry.work.agent.id
                && agent.state == AgentState::Running
                && agent.generation == entry.work.generation
        }) {
            entry.abort.abort();
        }
    }
    let mut children = active
        .values()
        .filter(|a| a.work.agent.parent_id.is_some())
        .count();
    let mut roots = active
        .values()
        .filter(|a| a.work.agent.parent_id.is_none())
        .count();
    // Root gets an independent slot. Rotate each class after the last admitted
    // agent so an always-ready early row cannot starve a ready peer.
    let ordered_roots = round_robin(&agents, false, &cursor.root);
    let ordered_children = round_robin(&agents, true, &cursor.child);
    for agent in ordered_roots.into_iter().chain(ordered_children) {
        if agent.state != AgentState::Ready || active.contains_key(&agent.id) {
            continue;
        }
        if agent.parent_id.is_none() {
            if roots >= 1 {
                continue;
            }
        } else if children >= config.max_workers {
            continue;
        }
        if let Some((work, authority)) = store
            .claim_authorized(&agent.id)
            .await
            .with_context(|| format!("claim {}", agent.id))?
        {
            let id = work.agent.id.clone();
            let invocation_id = format!("provider:{}", work.run_id);
            let selection = provider.selection();
            let provider_selected = selection.is_some();
            let (target, version, policy) = provider.ledger_metadata();
            let intent = InvocationIntent {
                id: invocation_id.clone(),
                run_id: work.run_id.clone(),
                agent_id: id.clone(),
                generation: work.generation,
                class: EffectClass::ProviderBillable,
                version: version.to_owned(),
                target: target.to_owned(),
                scope: work.agent.root_id.clone(),
                policy: policy.to_owned(),
                // Provider requests are billable, not recipient-key-idempotent.
                // Each run is a distinct billable request, not a content-hash claim.
                operation_fingerprint: work.run_id.clone(),
                recipient_key: None,
                retry_of: None,
            };
            // Claim happened before this work entered `active`. On every prepare/start
            // failure, fence that otherwise untracked run before returning or moving on.
            let dispatch = async {
                store
                    .prepare_provider_invocation(intent, selection)
                    .await
                    .with_context(|| format!("prepare provider invocation for {id}"))?;
                let won = store
                    .start_invocation(&invocation_id)
                    .await
                    .with_context(|| format!("start provider invocation for {id}"))?;
                anyhow::ensure!(won, "provider invocation already dispatched for {id}");
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = dispatch {
                let interrupted = store
                    .interrupt(&work, "provider dispatch preparation failed")
                    .await
                    .with_context(|| format!("fence untracked claim for {id}"))?;
                // A concurrent cancellation/recovery can already have fenced this work.
                if interrupted {
                    return Err(error);
                }
                continue;
            }
            let turn_work = work.clone();
            let request = if let Some(selection) = provider.selection() {
                match crate::provider::project(&work, selection) {
                    Ok(mut request) => {
                        request.invocation_id = invocation_id.clone();
                        request.tools = store.control_tools(&id).await?;
                        Some(request)
                    }
                    Err(error) => {
                        store
                            .fail_provider_invocation(
                                &invocation_id,
                                "provider context rejected",
                                Some(error),
                            )
                            .await?;
                        continue;
                    }
                }
            } else {
                None
            };
            let provider = Arc::clone(provider);
            let progress = progress.clone();
            let abort = tasks
                .spawn(async move { provider.turn_request(turn_work, request, progress).await });
            active.insert(
                id,
                Active {
                    work,
                    authority,
                    invocation_id,
                    provider_selected,
                    abort,
                },
            );
            if agent.parent_id.is_none() {
                roots += 1;
                cursor.root = Some(agent.id.clone());
            } else {
                children += 1;
                cursor.child = Some(agent.id.clone());
            }
        }
    }
    Ok(())
}

fn round_robin<'a>(agents: &'a [Agent], children: bool, last: &Option<String>) -> Vec<&'a Agent> {
    let mut group: Vec<_> = agents
        .iter()
        .filter(|a| a.parent_id.is_some() == children)
        .collect();
    if let Some(position) = group
        .iter()
        .position(|a| last.as_deref() == Some(a.id.as_str()))
    {
        let len = group.len();
        group.rotate_left((position + 1) % len);
    }
    group
}

async fn handle_join(
    store: &Store,
    active: &mut HashMap<String, Active>,
    joined: std::result::Result<
        (Id, std::result::Result<TurnResult, ProviderFailure>),
        tokio::task::JoinError,
    >,
) -> Result<()> {
    let task_id = match &joined {
        Ok((id, _)) => *id,
        Err(error) => error.id(),
    };
    let agent_id = active
        .iter()
        .find(|(_, a)| a.abort.id() == task_id)
        .map(|(id, _)| id.clone())
        .ok_or_else(|| anyhow!("untracked provider task {task_id}"))?;
    let entry = active.get(&agent_id).expect("looked up active task");
    let invocation_id = &entry.invocation_id;
    match joined {
        Ok((_, Ok(result))) => {
            let (text, waiting) = match result.outcome {
                TurnOutcome::Reply(text) => (text, false),
                TurnOutcome::RequestInput(text) => (text, true),
            };
            // Invalid provider output is a per-agent failure, not a reason to
            // bring down the whole supervisor. Store.finish enforces this limit too.
            let malformed_response = result.response.as_ref().is_some_and(|r| {
                !entry.provider_selected
                    || r.text != text
                    || r.tool_calls.len() > 16
                    || r.tool_calls.iter().any(|call| call.id.is_empty())
                    || !serde_json::to_vec(r).is_ok_and(|json| json.len() <= 64 * 1024)
            });
            if text.len() > 64 * 1024
                || text.trim().is_empty()
                || text.contains('\0')
                || malformed_response
            {
                store
                    .fail_provider_invocation(
                        invocation_id,
                        "provider output rejected (limit or invalid text)",
                        Some(ProviderFailure::new(ProviderErrorKind::Limit))
                            .filter(|_| entry.provider_selected),
                    )
                    .await
                    .with_context(|| format!("interrupt invalid reply for {agent_id}"))?;
            } else {
                // false is the expected outcome of a concurrently cancelled/fenced run.
                store
                    .finish_authorized_provider_invocation(
                        &entry.authority,
                        invocation_id,
                        &text,
                        waiting,
                        result.response,
                    )
                    .await
                    .with_context(|| format!("finish {agent_id}"))?;
            }
        }
        other => {
            let failure = match other {
                Ok((_, Err(error))) => Some(error),
                Err(_) => Some(ProviderFailure::new(ProviderErrorKind::Internal)),
                _ => unreachable!(),
            };
            // Never format SDK errors, provider response bodies, or arbitrary task panic text.
            store
                .fail_provider_invocation(
                    invocation_id,
                    "provider request failed (outcome unknown; explicit retry may duplicate cost)",
                    failure.filter(|_| entry.provider_selected),
                )
                .await
                .context("record sanitized provider failure")?;
        }
    }
    active.remove(&agent_id);
    Ok(())
}

fn truncate(text: &str, max: usize) -> &str {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Explicit demo/test adapter. It does not call an LLM or execute tools.
pub struct ScriptedProvider {
    delay: Duration,
}
impl ScriptedProvider {
    pub fn new(delay: Duration) -> Self {
        Self { delay }
    }
}

#[async_trait]
impl Provider for ScriptedProvider {
    async fn turn(&self, work: Work) -> Result<TurnOutcome> {
        time::sleep(self.delay).await;
        let input = work
            .mail
            .iter()
            .rev()
            .find(|m| m.kind != "child_completed")
            .map(|m| m.content.as_str())
            .or_else(|| {
                work.messages
                    .iter()
                    .rev()
                    .find(|m| m.role != "assistant")
                    .map(|m| m.content.as_str())
            })
            .unwrap_or("(no input)");
        if let Some(question) = input.strip_prefix("ask:") {
            Ok(TurnOutcome::RequestInput(question.trim().to_owned()))
        } else {
            // Keep generated responses within the Store's 64 KiB text bound.
            Ok(TurnOutcome::Reply(format!(
                "Echo: {}",
                truncate(input, 64 * 1024 - "Echo: ".len())
            )))
        }
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;
    #[test]
    fn rotates_roots_and_children_independently() {
        let agents = ["r1", "r2", "c1", "c2"]
            .iter()
            .map(|id| Agent {
                id: (*id).into(),
                root_id: "r1".into(),
                parent_id: id.starts_with('c').then(|| "r1".into()),
                name: (*id).into(),
                state: AgentState::Ready,
                generation: 0,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            round_robin(&agents, false, &Some("r1".into()))
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["r2", "r1"]
        );
        assert_eq!(
            round_robin(&agents, true, &Some("c1".into()))
                .iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>(),
            ["c2", "c1"]
        );
    }
}
