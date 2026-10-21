//! Bounded, in-process provider/approved-Write supervisor. SQLite owns authoritative
//! run state; workers hold fenced snapshots/receipts and never write replies directly.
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
    sync::{broadcast, mpsc, oneshot},
    task::{AbortHandle, Id, JoinHandle, JoinSet},
    time,
};

use crate::{
    model::{Agent, AgentState, EffectClass, InvocationIntent, InvocationState, Work},
    native::{NativeToolError, NativeToolHost, NativeToolResult},
    native_policy::{NativePolicy, NativeRun, NativeStop, NativeTaskHost, NativeToolDispatch},
    process::{ApprovedProcessHost, ProcessCompletionFailure, ProcessObservation, ProcessStop},
    provider::{
        ProviderErrorKind, ProviderFailure, ProviderProgress, ProviderRequest, ProviderResponse,
        ProviderSelection, ToolDefinition,
    },
    store::{
        ApprovalDecision, ApprovalProposal, ApprovalRequest, EffectKind, ParkedDispatch,
        RunAuthority, Store, WriteProposal,
    },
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
    /// Resolve exactly once per turn. Runtime reuses this frozen identity for both
    /// durable intent and request; adapters must route from the request, not a mutable default.
    fn selection_for_work(
        &self,
        _work: &Work,
        pin: Option<&crate::tasks::TaskModel>,
    ) -> Result<Option<ProviderSelection>> {
        if let Some(pin) = pin {
            self.validate_task_model(pin).map_err(anyhow::Error::msg)?;
            return Ok(Some(pin.selection.clone()));
        }
        Ok(self.selection())
    }
    /// Revalidate a durable canonical identity and its constraints, without fuzzy
    /// resolution or substitution. Used for both turn dispatch and worker reuse.
    fn validate_task_model(
        &self,
        pin: &crate::tasks::TaskModel,
    ) -> std::result::Result<(), String> {
        if self.selection().as_ref() != Some(&pin.selection)
            || pin.thinking.is_some()
            || pin.minimum_context_window.is_some()
        {
            return Err("Pinned identity/thinking/context is unavailable in this provider".into());
        }
        Ok(())
    }
    /// Host-owned eligible-model resolver for new requests. Never silently drops constraints.
    fn resolve_task_model(
        &self,
        request: &crate::tasks::TaskModelRequest,
    ) -> std::result::Result<crate::tasks::TaskModel, String> {
        let selection = self
            .selection()
            .ok_or("This provider has no eligible task models")?;
        if request.thinking.is_some()
            || request.minimum_context_window.is_some()
            || request
                .model
                .as_ref()
                .is_some_and(|m| m != &format!("{}/{}", selection.provider, selection.model))
        {
            return Err("Requested identity/thinking/context is unsupported; use the configured eligible pool".into());
        }
        Ok(crate::tasks::TaskModel {
            selection,
            thinking: None,
            minimum_context_window: None,
        })
    }
    /// A host-owned eligible snapshot for agent discovery, never model-controlled
    /// configuration. Routed adapters override this with their actual pool.
    fn task_model_catalog(&self) -> crate::tasks::TaskModelCatalog {
        let selection = self.selection();
        crate::tasks::TaskModelCatalog {
            default: selection.clone(),
            cheap: selection.clone(),
            models: selection
                .into_iter()
                .map(|selection| crate::tasks::TaskModelOption {
                    selection,
                    context_window: None,
                    thinking_levels: Vec::new(),
                })
                .collect(),
        }
    }
    /// Approximate usable input bytes from user-supplied model metadata, not a
    /// verified token count or a cost guarantee. Unknown models use the protocol
    /// envelope budget. Leave response/headroom and trigger before hard limits.
    fn context_budget_bytes(&self, selection: &ProviderSelection) -> usize {
        self.task_model_catalog()
            .models
            .iter()
            .find(|m| &m.selection == selection)
            .and_then(|m| m.context_window)
            .map(|n| (n as usize).saturating_mul(3).saturating_mul(3) / 5)
            .unwrap_or(48 * 1024)
            .min(48 * 1024)
    }
    /// Tool-free summarization through the same explicitly selected adapter.
    /// The host persists a separate billable invocation before entering here.
    async fn summarize(
        &self,
        work: Work,
        request: ProviderRequest,
        progress: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<ProviderResponse, ProviderFailure> {
        self.turn_request(work, Some(request), progress)
            .await?
            .response
            .ok_or_else(|| ProviderFailure::new(ProviderErrorKind::InvalidRequest))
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

/// Trusted native Write executor, explicitly installed by `start_with_approved_writes`
/// or the provider-free `start_write_dispatch`.
/// It receives a Store-bound receipt by reference; the supervisor exclusively records
/// the fixed success pair or conservative failure. The host must not call the
/// receipt's completion/failure methods itself. It must check liveness at
/// each external boundary and must not return (including on error) until *all* its
/// external work and cleanup have stopped. In particular it must join blocking work,
/// not detach it on future drop. A non-cooperative host can delay shutdown forever;
/// cancellation is a fence, not termination or rollback. No model tool is offered.
#[async_trait]
pub trait ApprovedWriteHost: Send + Sync + 'static {
    async fn execute(&self, store: &Store, dispatch: &ParkedDispatch) -> Result<()>;
}

/// Optional single-scope model offer. Scope is host-private authorization metadata;
/// only the definition is projected, and only for an exact current Write grant.
/// Startup requires a nonempty/control-free scope of at most 128 bytes, the host's
/// operation name, a nonempty description of at most 2048 bytes, and a JSON object
/// schema (`type: object`) of at most 4096 bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteProposalAdvertisement {
    pub scope: String,
    pub definition: ToolDefinition,
}
impl WriteProposalAdvertisement {
    fn validate(&self, operation: &str) -> Result<()> {
        anyhow::ensure!(
            !self.scope.trim().is_empty()
                && self.scope.len() <= 128
                && !self.scope.chars().any(char::is_control)
                && self.definition.name == operation
                && !self.definition.description.trim().is_empty()
                && self.definition.description.len() <= 2048
                && !self.definition.description.contains('\0')
                && self.definition.parameters_json.len() <= 4096,
            "invalid write proposal advertisement"
        );
        let schema: serde_json::Value = serde_json::from_str(&self.definition.parameters_json)
            .map_err(|_| anyhow!("invalid write proposal advertisement"))?;
        anyhow::ensure!(
            schema.is_object() && schema.get("type").and_then(|v| v.as_str()) == Some("object"),
            "invalid write proposal advertisement"
        );
        Ok(())
    }
}

/// Immutable kind/scope metadata stays private; only the granted definition is offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalProposalAdvertisement {
    pub kind: EffectKind,
    pub scope: String,
    pub definition: ToolDefinition,
}

#[async_trait]
pub trait ApprovalProposalHost: Send + Sync + 'static {
    fn kind(&self) -> EffectKind;
    fn operation(&self) -> &str;
    fn advertisement(&self) -> Option<ApprovalProposalAdvertisement> {
        None
    }
    /// Observation only. Check token liveness before external work and join it on
    /// every path. No approval, execution, or receipt finalization is permitted.
    async fn preflight(
        &self,
        store: &Store,
        proposal: &ApprovalProposal,
    ) -> Result<ApprovalRequest>;
}

struct WriteHostAdapter(Arc<dyn WriteProposalHost>);
#[async_trait]
impl ApprovalProposalHost for WriteHostAdapter {
    fn kind(&self) -> EffectKind {
        EffectKind::Write
    }
    fn operation(&self) -> &str {
        self.0.operation()
    }
    fn advertisement(&self) -> Option<ApprovalProposalAdvertisement> {
        self.0
            .advertisement()
            .map(|a| ApprovalProposalAdvertisement {
                kind: EffectKind::Write,
                scope: a.scope,
                definition: a.definition,
            })
    }
    async fn preflight(
        &self,
        store: &Store,
        proposal: &ApprovalProposal,
    ) -> Result<ApprovalRequest> {
        anyhow::ensure!(
            proposal.kind() == EffectKind::Write,
            "write proposal required"
        );
        self.0.preflight(store, proposal).await
    }
}

struct RegisteredApprovalProposalHost {
    kind: EffectKind,
    operation: String,
    advertisement: Option<ApprovalProposalAdvertisement>,
    host: Arc<dyn ApprovalProposalHost>,
}
impl RegisteredApprovalProposalHost {
    fn write(host: Arc<dyn WriteProposalHost>) -> Result<Self> {
        Self::new(Arc::new(WriteHostAdapter(host)), EffectKind::Write)
    }
    fn new(host: Arc<dyn ApprovalProposalHost>, expected: EffectKind) -> Result<Self> {
        let kind = host.kind();
        let operation = host.operation().to_owned();
        anyhow::ensure!(kind == expected, "invalid approval proposal host");
        match kind {
            EffectKind::Write => WriteProposal::validate_operation(&operation)
                .map_err(|_| anyhow!("invalid write proposal host"))?,
            EffectKind::Process => anyhow::ensure!(
                operation == crate::process::OPERATION,
                "invalid approval proposal host"
            ),
        }
        // Snapshot kind, operation, definition and scope before recovery.
        let advertisement = host.advertisement();
        if let Some(a) = &advertisement {
            anyhow::ensure!(a.kind == kind, "invalid approval proposal advertisement");
            WriteProposalAdvertisement {
                scope: a.scope.clone(),
                definition: a.definition.clone(),
            }
            .validate(&operation)?;
        }
        Ok(Self {
            kind,
            operation,
            advertisement,
            host,
        })
    }
}

struct NativeRoute {
    policy: NativePolicy,
    host: Arc<dyn NativeTaskHost>,
}

#[derive(Default)]
struct ProposalRoutes {
    write: Option<RegisteredApprovalProposalHost>,
    process: Option<RegisteredApprovalProposalHost>,
    native: Option<NativeRoute>,
}
impl ProposalRoutes {
    fn hosts(&self) -> impl Iterator<Item = &RegisteredApprovalProposalHost> {
        self.write.iter().chain(self.process.iter())
    }
    fn find(&self, operation: &str) -> Option<&RegisteredApprovalProposalHost> {
        self.hosts().find(|h| h.operation == operation)
    }
    fn is_empty(&self) -> bool {
        self.write.is_none() && self.process.is_none() && self.native.is_none()
    }
}

#[derive(Clone)]
enum EffectHost {
    Write(Arc<dyn ApprovedWriteHost>),
    Process(Arc<dyn ApprovedProcessHost>),
}
impl EffectHost {
    fn kind(&self) -> EffectKind {
        match self {
            Self::Write(_) => EffectKind::Write,
            Self::Process(_) => EffectKind::Process,
        }
    }
}

/// Trusted observation-only mapper for one operation. Definitions are off unless
/// explicitly advertised; this mapper installs no read/execution host. Check
/// `write_proposal_live` before filesystem observation; return the exact typed
/// request with the token's ID and scope. Do not approve, dispatch or finalize. Join ALL external/blocking work
/// before returning, including errors. Runtime fences but never aborts this stage:
/// a non-cooperative host can block shutdown. Direct callers must await the future;
/// process/runtime teardown can still lose observations. Host logs/panic hooks are
/// outside the runtime's sanitized durable-error boundary.
#[async_trait]
pub trait WriteProposalHost: Send + Sync + 'static {
    fn operation(&self) -> &str;
    /// Compatibility hosts stay unadvertised. An explicit offer is snapshotted and
    /// validated once at startup, then filtered by the current grant every turn.
    /// Advertising is discovery only, never approval or execution authority.
    fn advertisement(&self) -> Option<WriteProposalAdvertisement> {
        None
    }
    async fn preflight(&self, store: &Store, proposal: &WriteProposal) -> Result<ApprovalRequest>;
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
    store_identity: Arc<()>,
    writes: Option<mpsc::Sender<WriteCommand>>,
}

impl Runtime {
    pub async fn start(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
    ) -> Result<Self> {
        Self::start_inner(store, Some(provider), config, None, None, None).await
    }

    /// Ordinary-native task route, initially PAUSED. The host must explicitly call
    /// `policy.activate()` to schedule Ready work in this root. Interrupted work
    /// is fenced by recovery, never replayed; pending legacy approvals remain inert.
    /// Tool roles are frozen from actual claims, not model payloads or saved grants.
    pub async fn start_with_native_policy(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        policy: NativePolicy,
        host: Arc<dyn NativeTaskHost>,
    ) -> Result<Self> {
        anyhow::ensure!(
            Arc::ptr_eq(&store.client_identity(), &policy.identity),
            "wrong_store_authority"
        );
        Self::start_all(
            store,
            Some(provider),
            config,
            None,
            None,
            ProposalRoutes {
                native: Some(NativeRoute { policy, host }),
                ..ProposalRoutes::default()
            },
        )
        .await
    }

    /// Opt-in native reads. The host is not authority: each agent still needs an owner grant.
    pub async fn start_with_tools(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        host: Arc<dyn NativeToolHost>,
    ) -> Result<Self> {
        Self::start_inner(store, Some(provider), config, Some(host), None, None).await
    }

    /// Trusted-native opt-in for already parked, separately owner-approved Writes.
    /// This does not advertise a write tool, map proposals, or approve requests.
    pub async fn start_with_approved_writes(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        host: Arc<dyn ApprovedWriteHost>,
    ) -> Result<Self> {
        Self::start_inner(store, Some(provider), config, None, Some(host), None).await
    }

    /// Provider-free, explicit dispatch of already parked, separately approved Writes.
    /// Starts idle: no recovery, ready-agent scheduling, proposal mapping, approval,
    /// automatic dispatch or replay. The owner must recover crashed runs separately;
    /// preserved running work still counts against transactional Store admission.
    /// Success readies the agent but never schedules its follow-up provider turn.
    /// Uses the same bounded command queue, worker capacity, lease and joined drain
    /// as `start_with_approved_writes`, without constructing or retaining a Provider.
    pub async fn start_write_dispatch(
        store: Store,
        config: RuntimeConfig,
        host: Arc<dyn ApprovedWriteHost>,
    ) -> Result<Self> {
        Self::start_inner(store, None, config, None, Some(host), None).await
    }

    /// Proposal-only library opt-in: map a single matching provider proposal to
    /// typed preflight and durable parking. A host may explicitly advertise one
    /// definition for exact current Write-grant matches. Never approves or dispatches;
    /// existing control handling and conservative unsupported calls remain.
    pub async fn start_with_write_proposals(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        host: Arc<dyn WriteProposalHost>,
    ) -> Result<Self> {
        let registered = RegisteredApprovalProposalHost::write(host)?;
        Self::start_inner(store, Some(provider), config, None, None, Some(registered)).await
    }

    /// Explicit native reads plus proposal-only mapping under the same supervisor.
    /// Each route retains its independent per-agent grants and fencing. Installs no
    /// Write executor, approves nothing and never dispatches or replays a Write.
    /// The application must validate any Read/Write scope compatibility: the opaque
    /// native host exposes no scope metadata for the core to compare.
    pub async fn start_with_tools_and_write_proposals(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        read_host: Arc<dyn NativeToolHost>,
        proposal_host: Arc<dyn WriteProposalHost>,
    ) -> Result<Self> {
        let registered = RegisteredApprovalProposalHost::write(proposal_host)?;
        Self::start_inner(
            store,
            Some(provider),
            config,
            Some(read_host),
            None,
            Some(registered),
        )
        .await
    }

    /// Explicit closed Read/Write/Process proposal routes. Process grants remain
    /// independent; this constructor installs no executor and approves nothing.
    pub async fn start_with_process_proposals(
        store: Store,
        provider: Arc<dyn Provider>,
        config: RuntimeConfig,
        read_host: Option<Arc<dyn NativeToolHost>>,
        write_host: Option<Arc<dyn WriteProposalHost>>,
        process_host: Arc<dyn ApprovalProposalHost>,
    ) -> Result<Self> {
        let routes = ProposalRoutes {
            write: write_host
                .map(RegisteredApprovalProposalHost::write)
                .transpose()?,
            process: Some(RegisteredApprovalProposalHost::new(
                process_host,
                EffectKind::Process,
            )?),
            native: None,
        };
        Self::start_all(store, Some(provider), config, read_host, None, routes).await
    }

    /// Starts idle without a Provider, recover, Ready enumeration or follow-up.
    pub async fn start_process_dispatch(
        store: Store,
        config: RuntimeConfig,
        host: Arc<dyn ApprovedProcessHost>,
    ) -> Result<Self> {
        Self::start_all(
            store,
            None,
            config,
            None,
            Some(EffectHost::Process(host)),
            ProposalRoutes::default(),
        )
        .await
    }

    pub async fn dispatch_approved_process(&self, request: ApprovalRequest) -> Result<bool> {
        self.dispatch_effect(request, EffectKind::Process).await
    }

    /// Explicitly submit the *exact* owner-approved request to this supervisor.
    /// `true` means one durable start won and the worker was admitted, not that
    /// the external effect succeeded. Inspect Store for its final outcome.
    /// A dropped response receiver does not cancel a start already won.
    pub async fn dispatch_approved_write(&self, request: ApprovalRequest) -> Result<bool> {
        self.dispatch_effect(request, EffectKind::Write).await
    }

    async fn dispatch_effect(
        &self,
        request: ApprovalRequest,
        expected: EffectKind,
    ) -> Result<bool> {
        anyhow::ensure!(request.kind == expected, "effect kind mismatch");
        let writes = self
            .writes
            .as_ref()
            .ok_or_else(|| anyhow!("write host unavailable"))?;
        let (reply, response) = oneshot::channel();
        writes
            .send(WriteCommand {
                request,
                expected,
                reply,
            })
            .await
            .map_err(|_| anyhow!("runtime stopped"))?;
        response.await.map_err(|_| anyhow!("runtime stopped"))?
    }

    async fn start_inner(
        store: Store,
        provider: Option<Arc<dyn Provider>>,
        config: RuntimeConfig,
        host: Option<Arc<dyn NativeToolHost>>,
        write_host: Option<Arc<dyn ApprovedWriteHost>>,
        proposal_host: Option<RegisteredApprovalProposalHost>,
    ) -> Result<Self> {
        Self::start_all(
            store,
            provider,
            config,
            host,
            write_host.map(EffectHost::Write),
            ProposalRoutes {
                write: proposal_host,
                process: None,
                native: None,
            },
        )
        .await
    }

    async fn start_all(
        store: Store,
        provider: Option<Arc<dyn Provider>>,
        config: RuntimeConfig,
        host: Option<Arc<dyn NativeToolHost>>,
        write_host: Option<EffectHost>,
        proposal_host: ProposalRoutes,
    ) -> Result<Self> {
        if config.max_workers == 0 || config.max_workers > 256 || config.poll_interval.is_zero() {
            return Err(anyhow!(
                "max_workers must be 1..=256 and poll_interval nonzero"
            ));
        }
        let lease = SupervisorLease::acquire(&store)?;
        // Older read-host supervisors may have detached blocking calls that still
        // hold native permits. Do not launch a Write runtime over their live work.
        if (write_host.is_some() || !proposal_host.is_empty()) && store.native_workers_active() {
            return Err(anyhow!("native workers still active for this Store"));
        }
        // The first runtime fixes capacity for the Store's lifetime. Changing it on a
        // restart could bypass detached blocking workers still holding old permits.
        let permits = host
            .as_ref()
            .map(|_| store.native_worker_capacity(config.max_workers.saturating_add(1)))
            .transpose()?;
        // Provider-backed startup keeps its conservative recovery semantics.
        // Dispatch-only startup must leave unrelated running work unchanged.
        if provider.is_some() {
            store
                .recover()
                .await
                .context("recover incomplete provider runs")?;
        }
        let (stop, stop_rx) = oneshot::channel();
        let (writes, write_rx) = if write_host.is_some() {
            let (tx, rx) = mpsc::channel(16);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (progress, _) = broadcast::channel(32);
        let stream = progress.clone();
        let store_identity = store.client_identity();
        let supervisor = tokio::spawn(async move {
            let _lease = lease; // Retain ownership through abort/join/interruption.
            supervise(
                store,
                provider,
                config,
                host,
                permits,
                write_host,
                proposal_host,
                write_rx,
                stop_rx,
                stream,
            )
            .await
        });
        Ok(Self {
            stop: Some(stop),
            supervisor: Some(supervisor),
            progress,
            store_identity,
            writes,
        })
    }

    pub(crate) fn client_progress(
        &self,
        store: &Store,
    ) -> Result<broadcast::Receiver<ProviderProgress>> {
        if !Arc::ptr_eq(&self.store_identity, &store.client_identity()) {
            return Err(anyhow!("wrong Store for client progress"));
        }
        Ok(self.progress.subscribe())
    }

    pub fn subscribe_progress(&self) -> broadcast::Receiver<ProviderProgress> {
        self.progress.subscribe()
    }

    /// Stop scheduling, fence Writes/proposal mapping immediately and join those
    /// workers before releasing Store ownership. Provider tasks are aborted; existing native-read
    /// blocking calls retain their Store capacity permit across shutdown/restart.
    /// Database/supervisor errors are returned rather than silently discarded.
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
        // Request the same fenced shutdown, but only explicit shutdown observes
        // errors and waits. A non-cooperative trusted host can block the lease.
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
    progress: broadcast::Sender<ProviderProgress>,
    provider: Arc<dyn Provider>,
    work: Work,
    authority: RunAuthority,
    invocation_id: String,
    provider_selected: bool,
    provider_intent: InvocationIntent,
    provider_selection: Option<ProviderSelection>,
    native_run: Option<NativeRun>,
    abort: AbortHandle,
    cancelled: Arc<AtomicBool>,
    stage: WorkerStage,
}

enum WorkerStage {
    ContextPreparation,
    Provider,
    Native,
    Proposal(Arc<ApprovalProposal>),
    NativeTask(Arc<NativeToolDispatch>),
    TaskPreparation(ProviderResponse),
}
impl WorkerStage {
    fn retained(&self) -> bool {
        matches!(
            self,
            Self::ContextPreparation
                | Self::Proposal(_)
                | Self::NativeTask(_)
                | Self::TaskPreparation(_)
        )
    }
}

struct WriteCommand {
    request: ApprovalRequest,
    expected: EffectKind,
    reply: oneshot::Sender<Result<bool>>,
}

struct ActiveWrite {
    dispatch: Arc<ParkedDispatch>,
    stop: Option<ProcessStop>,
    agent_id: String,
    is_child: bool,
}

enum WorkerResult {
    ContextPreparation(
        std::result::Result<crate::store::compaction::PreparedContext, ProviderFailure>,
    ),
    Provider(std::result::Result<TurnResult, ProviderFailure>),
    Native(Result<Option<(crate::store::NativeDispatch, NativeToolResult)>>),
    NativeTask(Result<NativeToolResult>),
    Write(Result<()>),
    Process(Result<ProcessObservation>),
    Proposal(Result<ApprovalRequest>),
    TaskPreparation(Result<Box<crate::tasks::TaskDispatch>>),
}

#[allow(clippy::too_many_arguments)] // One supervisor owns provider/native/write admission and their shutdown lease.
async fn supervise(
    store: Store,
    provider: Option<Arc<dyn Provider>>,
    config: RuntimeConfig,
    host: Option<Arc<dyn NativeToolHost>>,
    permits: Option<Arc<tokio::sync::Semaphore>>,
    write_host: Option<EffectHost>,
    proposal_host: ProposalRoutes,
    mut write_rx: Option<mpsc::Receiver<WriteCommand>>,
    mut stop: oneshot::Receiver<()>,
    progress: broadcast::Sender<ProviderProgress>,
) -> Result<()> {
    let mut tasks: JoinSet<WorkerResult> = JoinSet::new();
    let mut active: HashMap<String, Active> = HashMap::new();
    let mut effects: HashMap<Id, ActiveWrite> = HashMap::new();
    let mut cursor = SchedulerCursor::default();
    let mut process_interval = time::interval(Duration::from_millis(25));
    process_interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let mut interval = time::interval(config.poll_interval);
    interval.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let result = loop {
        if let Err(error) = store
            .sync_conversation_workers(active.values().map(|a| a.work.run_id.clone()).collect())
            .await
        {
            break Err(error);
        }
        if proposal_host.native.is_some()
            && let Err(error) = store.progress_conversation_activation().await
        {
            break Err(error);
        }
        tokio::select! {
            biased;
            _ = &mut stop => break Ok(()),
            joined = tasks.join_next_with_id(), if !tasks.is_empty() => {
                if let Some(joined) = joined {
                    let id = match &joined { Ok((id, _)) => *id, Err(e) => e.id() };
                    let mut handled = if let Some(effect) = effects.remove(&id) {
                        finish_joined_effect(&store, &effect, joined).await
                    } else {
                        handle_join(&store, &mut active, &mut tasks, &host, permits.as_ref(), &proposal_host, joined).await
                    };
                    // A fallible publication may leave a consumed entry behind.
                    // Fence it, but never retain a worker whose join is consumed.
                    // A successful stage transition has a NEW task id and keeps
                    // its run hold continuously across the next external wait.
                    if let Some(key) = active.iter().find(|(_,a)| a.abort.id()==id).map(|(key,_)|key.clone()) {
                        let entry = active.remove(&key).expect("consumed join");
                        if let Err(fence) = store.interrupt(&entry.work,"joined worker finalization failed").await {
                            handled = Err(match handled {
                                Err(error) => error.context(format!("joined worker fence: {fence:#}")),
                                Ok(()) => fence,
                            });
                        }
                    }
                    if let Err(release) = store.sync_conversation_workers(active.values().map(|a|a.work.run_id.clone()).collect()).await {
                        handled = Err(match handled {
                            Err(error) => error.context(format!("joined conversation holds: {release:#}")),
                            Ok(()) => release,
                        });
                    }
                    if let Err(error) = handled { break Err(error); }
                }
            }
            _ = process_interval.tick(), if effects.values().any(|e| e.stop.is_some()) => {
                // Provider-free dispatch must observe fences without a scheduling tick.
                let checked: Result<()> = async {
                    for effect in effects.values() {
                        if let Some(stop) = &effect.stop
                            && !store.parked_dispatch_live(&effect.dispatch).await?
                        {
                            stop.request();
                        }
                    }
                    Ok(())
                }.await;
                if let Err(error) = checked { break Err(error); }
            }
            // An elapsed tick precedes commands so a replenished dispatch queue
            // cannot starve provider admission or cancellation reconciliation.
            _ = interval.tick(), if provider.is_some() => {
                // No provider means no agent enumeration, claim or scheduling.
                let provider = provider.as_ref().expect("provider scheduling enabled");
                if let Err(error) = reconcile_and_schedule(&store, provider, &config, &host, &proposal_host, &effects, &mut tasks, &mut active, &progress, &mut cursor).await {
                    break Err(error);
                }
            }
            Some(command) = async { write_rx.as_mut()?.recv().await }, if write_rx.is_some() => {
                // A request abandoned *before* admission must not start an effect.
                // Once the durable start wins, a dropped caller cannot undo it.
                if !command.reply.is_closed() {
                    let answer = admit_write(&store, &config, &active, &mut effects, &mut tasks,
                        write_host.as_ref().expect("effect channel has host"), command.request, command.expected).await;
                    let _ = command.reply.send(answer);
                }
            }
        }
    };

    // Even if a Store operation failed, finish cancellation and report both errors.
    for entry in active.values() {
        entry.cancelled.store(true, Ordering::Release);
    }
    // Fence immediately; do not abort a Write or proposal future or its blocking
    // work. Keep this Store's lease until every retained worker has joined.
    // Request every stop before awaiting ANY Store operation. A blocked/erroring
    // fence for one worker must not delay the other workers' cooperative flags.
    for effect in effects.values() {
        if let Some(stop) = &effect.stop {
            stop.request();
        }
    }
    let mut cleanup_errors = Vec::new();
    for effect in effects.values() {
        if let Err(error) = store.fail_parked_effect(&effect.dispatch).await {
            cleanup_errors.push(format!("effect fence: {error:#}"));
        }
    }
    for entry in active.values() {
        // Existing native-read blocking workers retain their Store semaphore permits
        // after the outer task is aborted; retained native/effect workers are never aborted.
        if !entry.stage.retained() {
            entry.abort.abort();
        }
        if let Err(error) = store
            .interrupt(&entry.work, "runtime shutdown interrupted provider turn")
            .await
        {
            cleanup_errors.push(format!("{}: {error:#}", entry.work.agent.id));
        }
    }
    if let Err(error) = store
        .sync_conversation_workers(active.values().map(|a| a.work.run_id.clone()).collect())
        .await
    {
        cleanup_errors.push(format!("unspawned conversation holds: {error:#}"));
    }
    while let Some(joined) = tasks.join_next_with_id().await {
        let id = match &joined {
            Ok((id, _)) => *id,
            Err(e) => e.id(),
        };
        if let Some(effect) = effects.remove(&id) {
            if let Err(error) = finish_joined_effect(&store, &effect, joined).await {
                cleanup_errors.push(format!("effect observation: {error:#}"));
            }
        } else if let Some(key) = active
            .iter()
            .find(|(_, a)| a.abort.id() == id)
            .map(|(key, _)| key.clone())
            && let Some(entry) = active.remove(&key)
        {
            let finalized = match &entry.stage {
                WorkerStage::NativeTask(dispatch) => store
                    .finish_joined_native_tool(dispatch, native_task_output(joined), true)
                    .await
                    .map(|_| ()),
                WorkerStage::TaskPreparation(_) => {
                    finish_joined_preparation(&store, entry, joined).await
                }
                _ => Ok(()),
            };
            if let Err(error) = finalized {
                cleanup_errors.push(format!("retained task finalization: {error:#}"));
            }
        }
        // Release each joined run independently, even if finalization failed and
        // another retained worker is still gated. Shutdown is not join proof for
        // the remaining workers, nor a reason to leak this completed one's hold.
        if let Err(error) = store
            .sync_conversation_workers(active.values().map(|a| a.work.run_id.clone()).collect())
            .await
        {
            cleanup_errors.push(format!("joined conversation holds: {error:#}"));
        }
        // Discard provider/read results during shutdown, as before. In particular,
        // a provider that finished just before stop must not dispatch control calls
        // or start another worker while we drain. Mapping outputs are discarded too:
        // shutdown never parks a late typed request.
    }
    if let Err(error) = store.sync_conversation_workers(Vec::new()).await {
        cleanup_errors.push(format!("joined conversation holds: {error:#}"));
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

#[allow(clippy::too_many_arguments)] // Scheduler state and host remain separate to avoid holding locks across awaits.
async fn reconcile_and_schedule(
    store: &Store,
    provider: &Arc<dyn Provider>,
    config: &RuntimeConfig,
    host: &Option<Arc<dyn NativeToolHost>>,
    routes: &ProposalRoutes,
    effects: &HashMap<Id, ActiveWrite>,
    tasks: &mut JoinSet<WorkerResult>,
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
            entry.cancelled.store(true, Ordering::Release);
            if !entry.stage.retained() {
                entry.abort.abort();
            }
        }
        if let WorkerStage::Proposal(proposal) = &entry.stage
            && !entry.cancelled.load(Ordering::Acquire)
            && !store.approval_proposal_live(proposal).await?
        {
            entry.cancelled.store(true, Ordering::Release);
            store
                .interrupt(&entry.work, "write proposal fenced during preflight")
                .await?;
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
    children += effects.values().filter(|e| e.is_child).count();
    roots += effects.values().filter(|e| !e.is_child).count();
    // Root gets an independent slot. Rotate each class after the last admitted
    // agent so an always-ready early row cannot starve a ready peer.
    let max_workers = match &routes.native {
        Some(route) => store.worker_limits(&route.policy).await?.concurrent as usize,
        None => config.max_workers,
    };
    let ordered_roots = round_robin(&agents, false, &cursor.root);
    let ordered_children = round_robin(&agents, true, &cursor.child);
    for agent in ordered_roots.into_iter().chain(ordered_children) {
        if agent.state != AgentState::Ready
            || active.contains_key(&agent.id)
            || effects.values().any(|e| e.agent_id == agent.id)
        {
            continue;
        }
        if let Some(route) = &routes.native {
            if agent.root_id != route.policy.root {
                continue;
            }
            // A focused maintenance receipt authorizes only that preparation,
            // never activation of ordinary queued/peer work in a paused runtime.
            if !route.policy.activated.load(Ordering::Acquire)
                && !store.context_maintenance_pending(agent).await?
            {
                continue;
            }
        }
        if routes.native.is_some() && !store.conversation_claim_allowed(&agent.id).await? {
            continue;
        }
        if agent.parent_id.is_none() {
            if roots >= 1 {
                continue;
            }
        } else if children >= max_workers {
            continue;
        }
        if let Some((work, authority)) = store
            .claim_authorized(&agent.id)
            .await
            .with_context(|| format!("claim {}", agent.id))?
        {
            let id = work.agent.id.clone();
            let maintenance = store.compaction_focus(&work).await?.is_some();
            let invocation_id = format!("provider:{}", work.run_id);
            let pin = store.task_model_for_work(&work).await?;
            let selection = match provider.selection_for_work(&work, pin.as_ref()) {
                Ok(selection) => selection,
                Err(_) => {
                    store
                        .interrupt(
                            &work,
                            "selected or pinned model is unavailable; inspect model configuration",
                        )
                        .await?;
                    continue;
                }
            };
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
            // Context preparation has its own durable intent. No ordinary billable
            // invocation exists until preparation succeeds and dispatch is ready.
            let dispatch = async {
                store
                    .begin_context_preparation(&work, selection.clone())
                    .await?;
                let native_run = match &routes.native {
                    Some(route) if !maintenance => {
                        Some(store.bind_native_run(&route.policy, &authority).await?)
                    }
                    _ => None,
                };
                Ok::<_, anyhow::Error>(native_run)
            }
            .await;
            let native_run = match dispatch {
                Ok(run) => run,
                Err(error) => {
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
            };
            let mut tools = if maintenance {
                Vec::new()
            } else if native_run.is_some() {
                store.task_control_tools(&id).await?
            } else {
                store.control_tools(&id).await?
            };
            if host.is_some() && !maintenance {
                tools.extend(store.native_tools(&id).await?);
            }
            if let Some(run) = &native_run {
                tools.extend(run.tools());
            }
            for registered in routes.hosts() {
                if !maintenance
                    && let Some(a) = &registered.advertisement
                    && store
                        .effect_grant(&id, registered.kind)
                        .await?
                        .scope
                        .as_deref()
                        == Some(a.scope.as_str())
                {
                    tools.push(a.definition.clone());
                }
            }
            let request = if let Some(selection) = selection.clone() {
                let guidance = native_run.as_ref().map(|run| {
                    format!(
                        "{}\nHost task execution: {}. Conversation branch {} activation epoch {}. Conversation only; workspace unchanged by navigation. Relative paths resolve against this assigned directory, not process cwd. This is execution context, not confinement.",
                        run.context().role.instruction().unwrap_or("Host worker guidance:"),
                        serde_json::to_string(&run.context().execution).expect("validated execution assignment"),
                        run.context().branch_id, run.context().activation_epoch
                    )
                });
                Some((selection, guidance))
            } else {
                None
            };
            let turn_provider = Arc::clone(provider);
            let worker_progress = progress.clone();
            let worker_store = store.clone();
            let worker_work = work.clone();
            let worker_id = invocation_id.clone();
            let cancelled = Arc::new(AtomicBool::new(false));
            let worker_cancelled = cancelled.clone();
            let abort = tasks.spawn(async move {
                WorkerResult::ContextPreparation(
                    crate::store::compaction::prepare_context(
                        &worker_store,
                        turn_provider.as_ref(),
                        worker_work,
                        request,
                        tools,
                        worker_id,
                        worker_progress,
                        worker_cancelled,
                    )
                    .await,
                )
            });
            active.insert(
                id,
                Active {
                    progress: progress.clone(),
                    provider: Arc::clone(provider),
                    work,
                    authority,
                    invocation_id,
                    provider_selected,
                    provider_intent: intent,
                    provider_selection: selection,
                    native_run,
                    abort,
                    cancelled,
                    stage: WorkerStage::ContextPreparation,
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

// All admissions (provider and parked Write) pass through this supervisor and
// the Store's transactional root/child/per-parent admission. Keep active effects
// counted even after their DB run has been fenced by cancel or grant revocation.
#[allow(clippy::too_many_arguments)] // Shared closed effect admission and its kind fence.
async fn admit_write(
    store: &Store,
    config: &RuntimeConfig,
    active: &HashMap<String, Active>,
    effects: &mut HashMap<Id, ActiveWrite>,
    tasks: &mut JoinSet<WorkerResult>,
    host: &EffectHost,
    request: ApprovalRequest,
    expected: EffectKind,
) -> Result<bool> {
    anyhow::ensure!(
        host.kind() == expected && request.kind == expected,
        "effect kind mismatch"
    );
    let parked = store.parked_approval(&request.invocation_id).await?;
    anyhow::ensure!(
        parked.approval.request == request,
        "approval request changed"
    );
    if parked.approval.decision == Some(ApprovalDecision::Approved)
        && matches!(
            parked.approval.invocation_state,
            InvocationState::Started
                | InvocationState::Unknown
                | InvocationState::Succeeded
                | InvocationState::Failed
        )
    {
        return Ok(false); // no second worker, even after a DB fence
    }
    anyhow::ensure!(
        parked.result.is_none()
            && parked.approval.decision == Some(ApprovalDecision::Approved)
            && parked.approval.invocation_state == InvocationState::Intent,
        "parked write not approved or no longer pending"
    );
    let agent_id = parked.approval.agent_id;
    let agent = store
        .agents()
        .await?
        .into_iter()
        .find(|a| a.id == agent_id)
        .ok_or_else(|| anyhow!("unknown parked agent"))?;
    let is_child = agent.parent_id.is_some();
    let occupied = active
        .values()
        .filter(|a| a.work.agent.parent_id.is_some() == is_child)
        .count()
        + effects.values().filter(|e| e.is_child == is_child).count();
    if occupied >= if is_child { config.max_workers } else { 1 } {
        return Ok(false);
    }
    let Some(dispatch) = store.start_retained_parked_effect(&request).await? else {
        return Ok(false);
    };
    let dispatch = Arc::new(dispatch);
    let worker_dispatch = Arc::clone(&dispatch);
    let worker_store = store.clone();
    let worker_host = host.clone();
    let stop = matches!(host, EffectHost::Process(_)).then(ProcessStop::new);
    let worker_stop = stop.clone();
    let abort = tasks.spawn(async move {
        match worker_host {
            EffectHost::Write(host) => {
                WorkerResult::Write(host.execute(&worker_store, &worker_dispatch).await)
            }
            EffectHost::Process(host) => {
                let stop = worker_stop.expect("process stop");
                let result = async {
                    anyhow::ensure!(
                        !stop.is_requested()
                            && worker_store.parked_dispatch_live(&worker_dispatch).await?,
                        "process fenced"
                    );
                    host.execute(&worker_store, &worker_dispatch, stop).await
                }
                .await;
                WorkerResult::Process(result)
            }
        }
    });
    effects.insert(
        abort.id(),
        ActiveWrite {
            dispatch,
            stop,
            agent_id,
            is_child,
        },
    );
    Ok(true)
}

async fn finish_joined_effect(
    store: &Store,
    effect: &ActiveWrite,
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
) -> Result<()> {
    // Join proves external cleanup stopped; result-recording failure must not
    // skip releasing its ephemeral admission hold. Preserve either/both errors.
    let finalized = finish_write(store, &effect.dispatch, effect.stop.as_ref(), joined).await;
    let released = store.release_parked_worker(&effect.dispatch).await;
    match (finalized, released) {
        (Ok(()), release) => release,
        (Err(error), Ok(())) => Err(error),
        (Err(error), Err(release)) => {
            Err(error.context(format!("effect capacity release: {release:#}")))
        }
    }
}

async fn finish_write(
    store: &Store,
    dispatch: &ParkedDispatch,
    stop: Option<&ProcessStop>,
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
) -> Result<()> {
    match joined {
        Ok((_, WorkerResult::Process(result))) => {
            let (observation, fence_only) = match result {
                Ok(observation) => (observation, false),
                Err(error) => match error.downcast::<ProcessCompletionFailure>() {
                    Ok(failure) => (failure.into_observation(), true),
                    Err(_) => {
                        store.fail_parked_effect(dispatch).await?;
                        return Ok(());
                    }
                },
            };
            if fence_only || stop.is_some_and(ProcessStop::is_requested) {
                // A monitor/shutdown Store error may have prevented the first
                // durable fence. Never publish after a cooperative stop request:
                // retry the conservative fence before recording evidence only.
                store.fail_parked_effect(dispatch).await?;
            }
            if observation.validate().is_err() {
                // Malformed host capture is a per-effect unknown, not raw JSON.
                store.fail_parked_effect(dispatch).await?;
            } else if let Err(error) = store
                .complete_parked_process(dispatch, observation.clone())
                .await
            {
                // The result transaction rolled back, not the observed execution.
                // Fence FIRST, then reuse the existing monotonic late-observation
                // ledger path; never retry publication, pair output or wake a run.
                store.fail_parked_effect(dispatch).await?;
                store.complete_parked_process(dispatch, observation).await?;
                return Err(error);
            }
        }
        Ok((_, WorkerResult::Write(Ok(())))) => {
            // False after a fence still records late-success evidence, not a pair.
            if let Err(error) = store.complete_parked_effect(dispatch).await {
                // No ambiguous result becomes success if recording fails. Best-effort
                // conservative fence; a broken DB still requires restart recovery.
                store.fail_parked_effect(dispatch).await?;
                return Err(error);
            }
        }
        _ => {
            // Never persist host error or panic content; started failures are unknown.
            store.fail_parked_effect(dispatch).await?;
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

fn native_task_output(
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
) -> Option<NativeToolResult> {
    match joined {
        Ok((_, WorkerResult::NativeTask(Ok(output)))) => Some(output),
        _ => None, // Error/panic details never enter durable state.
    }
}

async fn prepare_assignments(
    store: &Store,
    run: NativeRun,
    provider_id: &str,
    provider: Arc<dyn Provider>,
    host: Arc<dyn NativeTaskHost>,
    cancelled: Arc<AtomicBool>,
    assignments: Vec<crate::tasks::TaskAssignment>,
) -> Result<crate::tasks::TaskDispatch> {
    let mut models = Vec::new();
    let mut executions = Vec::new();
    for task in assignments {
        anyhow::ensure!(
            !cancelled.load(Ordering::Acquire)
                && store.task_preparation_live(&run, provider_id).await?,
            "task preparation fenced"
        );
        // A bad model-supplied ID is a recoverable denial. Reuse may only
        // inherit this exact assigning task's child pin, never mutable Work.
        let prior = match &task.worker_id {
            Some(id) => store.task_record(id).await?.filter(|r| {
                r.assigned_by == run.context().agent_id
                    && r.origin.root_id == run.context().root_id
                    && r.branch_id == run.context().branch_id
            }),
            None => None,
        };
        let inherited = prior
            .as_ref()
            .filter(|_| task.working_directory.is_none())
            .map_or(&run.context().execution, |p| &p.execution);
        executions.push(
            host.prepare_execution(task.working_directory.as_deref(), inherited)
                .await,
        );
        let model = if let Some(prior) =
            prior.filter(|_| task.model == crate::tasks::TaskModelRequest::default())
        {
            provider
                .validate_task_model(&prior.model)
                .map(|_| prior.model)
        } else {
            provider.resolve_task_model(&task.model)
        };
        models.push(model);
    }
    Ok(crate::tasks::TaskDispatch {
        run,
        models,
        executions,
        catalog: None,
    })
}

async fn finish_joined_preparation(
    store: &Store,
    entry: Active,
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
) -> Result<()> {
    let WorkerStage::TaskPreparation(response) = entry.stage else {
        unreachable!()
    };
    let run = entry.native_run.expect("preparation native run");
    let finalized = async {
        if !entry.cancelled.load(Ordering::Acquire)
            && let Ok((_, WorkerResult::TaskPreparation(Ok(dispatch)))) = joined
        {
            // This transaction rechecks run/generation AND exact epoch/attempt
            // immediately before accepting any assignment or publishing a pair.
            store
                .finish_task_control_provider(
                    &entry.authority,
                    &entry.invocation_id,
                    response,
                    *dispatch,
                )
                .await?;
        } else {
            store
                .interrupt(&entry.work, "task preparation failed or fenced")
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let finalized = match finalized {
        Ok(()) => Ok(()),
        Err(error) => match store
            .interrupt(&entry.work, "task preparation finalization failed")
            .await
        {
            Ok(_) => Err(error),
            Err(fence) => Err(error.context(format!("task preparation fence: {fence:#}"))),
        },
    };
    // Always release a JOINED worker, even when result/fence writes failed. A
    // failed transaction cannot leak capacity; it also cannot authorize a pair.
    let released = store.release_task_preparation(&run).await;
    match (finalized, released) {
        (result, Ok(())) => result,
        (Ok(()), Err(release)) => Err(release),
        (Err(error), Err(release)) => {
            Err(error.context(format!("preparation capacity release: {release:#}")))
        }
    }
}

// The context worker is already JOINED. Return true only when ownership passes
// directly to a newly spawned ordinary provider worker under the same hold.
async fn finish_joined_context(
    store: &Store,
    entry: &mut Active,
    tasks: &mut JoinSet<WorkerResult>,
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
) -> Result<bool> {
    let current = store.snapshot(&entry.work.agent.id).await?.agent;
    if entry.cancelled.load(Ordering::Acquire)
        || current.state != AgentState::Running
        || current.generation != entry.work.generation
    {
        return Ok(false);
    }
    match joined {
        Ok((_, WorkerResult::ContextPreparation(Ok(prepared)))) => {
            if prepared.maintenance {
                store.finish_context_maintenance(&entry.work, true).await?;
                return Ok(false);
            }
            // Intent and Started recheck the live generation at the actual send
            // boundary. Neither completed preparation nor a hold authorizes work.
            let dispatch = async {
                store
                    .prepare_provider_invocation(
                        entry.provider_intent.clone(),
                        entry.provider_selection.clone(),
                    )
                    .await
                    .context("prepare provider invocation")?;
                store
                    .start_invocation(&entry.invocation_id)
                    .await
                    .context("start provider invocation")
            }
            .await;
            if !matches!(dispatch, Ok(true)) {
                let fenced = store
                    .interrupt(&entry.work, "provider dispatch fenced before send")
                    .await?;
                if fenced && let Err(error) = dispatch {
                    return Err(error);
                }
                return Ok(false);
            }
            let request = prepared.request;
            let provider = entry.provider.clone();
            let work = entry.work.clone();
            let progress = entry.progress.clone();
            entry.abort = tasks.spawn(async move {
                WorkerResult::Provider(provider.turn_request(work, request, progress).await)
            });
            entry.stage = WorkerStage::Provider;
            Ok(true)
        }
        _ => {
            // A panicked preparation also has joined; settle any real summary
            // intent without inventing an ordinary invocation or user completion.
            if store.compaction_focus(&entry.work).await?.is_some() {
                store.finish_context_maintenance(&entry.work, false).await?;
            } else {
                store.interrupt(&entry.work, "context preparation/compaction failed; ordinary provider not dispatched; sources preserved; explicit recovery required").await?;
            }
            Ok(false)
        }
    }
}

#[allow(clippy::too_many_arguments)] // Shared supervisor stages and their hosts.
async fn handle_join(
    store: &Store,
    active: &mut HashMap<String, Active>,
    tasks: &mut JoinSet<WorkerResult>,
    host: &Option<Arc<dyn NativeToolHost>>,
    permits: Option<&Arc<tokio::sync::Semaphore>>,
    proposal_host: &ProposalRoutes,
    joined: std::result::Result<(Id, WorkerResult), tokio::task::JoinError>,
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
    if matches!(active[&agent_id].stage, WorkerStage::ContextPreparation) {
        // Remove a consumed JoinSet entry BEFORE any fallible publication. It
        // must not linger as an unjoinable active entry if SQLite rejects output.
        let mut entry = active
            .remove(&agent_id)
            .expect("joined context preparation");
        let finalized = finish_joined_context(store, &mut entry, tasks, joined).await;
        if matches!(finalized, Ok(true)) {
            active.insert(agent_id, entry);
            return Ok(());
        }
        let finalized = match finalized {
            Ok(_) => Ok(()),
            Err(error) => match store
                .interrupt(&entry.work, "context preparation finalization failed")
                .await
            {
                Ok(_) => Err(error),
                Err(fence) => Err(error.context(format!("context preparation fence: {fence:#}"))),
            },
        };
        // The supervisor synchronizes private holds from the remaining active
        // workers even on error, before waiting for another retained join.
        return finalized;
    }
    let entry = active.get(&agent_id).expect("looked up active task");
    let invocation_id = &entry.invocation_id;
    if matches!(entry.stage, WorkerStage::TaskPreparation(_)) {
        let entry = active.remove(&agent_id).expect("joined task preparation");
        return finish_joined_preparation(store, entry, joined).await;
    }
    if matches!(entry.stage, WorkerStage::NativeTask(_)) {
        // The worker is already joined, even if recording its output fails. Do
        // not leave an active entry whose JoinSet result has been consumed.
        let entry = active.remove(&agent_id).expect("joined native task");
        let WorkerStage::NativeTask(dispatch) = entry.stage else {
            unreachable!()
        };
        store
            .finish_joined_native_tool(
                &dispatch,
                native_task_output(joined),
                entry.cancelled.load(Ordering::Acquire),
            )
            .await?;
        return Ok(());
    }
    if let WorkerStage::Proposal(proposal) = &entry.stage {
        // No output is trusted until the host future (and its joined work) exits.
        // A fence cannot free this active slot early, nor can a late mapping park.
        let parked = if let Ok((_, WorkerResult::Proposal(Ok(request)))) = joined {
            if entry.cancelled.load(Ordering::Acquire) {
                false
            } else {
                store
                    .park_bound_approval_proposal(proposal, request)
                    .await
                    .is_ok()
            }
        } else {
            false
        };
        if !parked {
            store
                .fail_provider_invocation(
                    invocation_id,
                    "write proposal preflight failed or fenced",
                    None,
                )
                .await?;
        }
        active.remove(&agent_id);
        return Ok(());
    }
    match joined {
        Ok((_, WorkerResult::Native(result))) => {
            // Native failures are typed, bounded per-agent results, not supervisor failures.
            if let Some((dispatch, output)) = result? {
                store.finish_native(&dispatch, output).await?;
            }
        }
        Ok((_, WorkerResult::Provider(Ok(result)))) => {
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
                    || (waiting && !r.tool_calls.is_empty())
                    || (entry.native_run.is_some()
                        && r.tool_calls.len() == 1
                        && crate::store::is_control_operation(&r.tool_calls[0].name)
                        && (r.tool_calls[0].id.len() > 128
                            || r.tool_calls[0].id.chars().any(char::is_control)
                            || !serde_json::to_vec(r).is_ok_and(|json| {
                                json.len() <= crate::provider::MAX_ORDINARY_MESSAGE_BYTES
                            })))
                    || (host.is_some()
                        && r.tool_calls.len() == 1
                        && crate::native::is_read(&r.tool_calls[0].name)
                        && !crate::native::valid_proposal(r))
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
                if let (Some(run), Some(response)) = (&entry.native_run, result.response.as_ref())
                    && response.tool_calls.len() == 1
                    && crate::store::is_control_operation(&response.tool_calls[0].name)
                {
                    let call = &response.tool_calls[0];
                    if matches!(call.name.as_str(), "delegate_task" | "consult_advisor")
                        && !store.conversation_draining(&agent_id).await?
                        && let Ok(assignments) = crate::tasks::assignments(call)
                        && let Some(route) = &proposal_host.native
                    {
                        if store
                            .begin_task_preparation(run, invocation_id, response.clone())
                            .await?
                        {
                            let worker_store = store.clone();
                            let worker_run = run.clone();
                            let worker_id = invocation_id.clone();
                            let worker_provider = Arc::clone(&entry.provider);
                            let worker_host = Arc::clone(&route.host);
                            let cancelled = Arc::clone(&entry.cancelled);
                            // Keep the SAME active slot through all directory I/O.
                            // Never abort/drop this future on the supervisor: the
                            // host may own an uninterruptible joined OS worker.
                            let abort = tasks.spawn(async move {
                                WorkerResult::TaskPreparation(
                                    prepare_assignments(
                                        &worker_store,
                                        worker_run,
                                        &worker_id,
                                        worker_provider,
                                        worker_host,
                                        cancelled,
                                        assignments,
                                    )
                                    .await
                                    .map(Box::new),
                                )
                            });
                            let entry = active.get_mut(&agent_id).expect("active preparation");
                            entry.abort = abort;
                            entry.stage = WorkerStage::TaskPreparation(response.clone());
                        } else {
                            active.remove(&agent_id);
                        }
                        return Ok(());
                    }
                    store
                        .finish_task_control_provider(
                            &entry.authority,
                            invocation_id,
                            response.clone(),
                            crate::tasks::TaskDispatch {
                                run: run.clone(),
                                models: Vec::new(),
                                executions: Vec::new(),
                                catalog: (call.name == "task_models")
                                    .then(|| entry.provider.task_model_catalog()),
                            },
                        )
                        .await?;
                    active.remove(&agent_id);
                    return Ok(());
                }
                if let (Some(run), Some(response), Some(route)) = (
                    &entry.native_run,
                    result.response.as_ref(),
                    &proposal_host.native,
                ) && response.tool_calls.len() == 1
                    && !crate::store::is_control_operation(&response.tool_calls[0].name)
                {
                    if !crate::native_policy::valid_proposal(response) {
                        store
                            .fail_provider_invocation(
                                invocation_id,
                                "invalid native proposal",
                                Some(ProviderFailure::new(ProviderErrorKind::Limit)),
                            )
                            .await?;
                    } else if store
                        .finish_native_task_provider(run, invocation_id, response.clone())
                        .await?
                        && let Some(dispatch) = store.start_native_tool(run).await?
                    {
                        let dispatch = Arc::new(dispatch);
                        let worker_dispatch = Arc::clone(&dispatch);
                        let host = Arc::clone(&route.host);
                        let worker_store = store.clone();
                        let stop = NativeStop(Arc::clone(&entry.cancelled));
                        let abort = tasks.spawn(async move {
                            if stop.is_requested()
                                || !worker_store
                                    .native_tool_live(&worker_dispatch)
                                    .await
                                    .unwrap_or(false)
                            {
                                return WorkerResult::NativeTask(Err(anyhow!(
                                    "native task fenced"
                                )));
                            }
                            WorkerResult::NativeTask(
                                host.execute(&worker_store, &worker_dispatch, stop).await,
                            )
                        });
                        let entry = active.get_mut(&agent_id).expect("active native task");
                        entry.abort = abort;
                        entry.stage = WorkerStage::NativeTask(dispatch);
                        return Ok(());
                    }
                    active.remove(&agent_id);
                    return Ok(());
                }
                if let Some(response) = result.response.as_ref()
                    && response.tool_calls.len() == 1
                    && let Some(registered) = proposal_host.find(&response.tool_calls[0].name)
                {
                    // Admission is pure Store work; the potentially blocking host
                    // runs as the next stage under the SAME root/child active slot.
                    match store
                        .begin_approval_proposal(
                            &entry.authority,
                            invocation_id,
                            response.clone(),
                            registered.kind,
                        )
                        .await
                    {
                        Ok(proposal) => {
                            // The grant may have changed since the offer. Reject a
                            // different selected scope before invoking any host code.
                            if registered
                                .advertisement
                                .as_ref()
                                .is_some_and(|a| a.scope != proposal.scope())
                            {
                                store
                                    .fail_provider_invocation(
                                        invocation_id,
                                        "write proposal scope rejected",
                                        None,
                                    )
                                    .await?;
                                active.remove(&agent_id);
                                return Ok(());
                            }
                            let proposal = Arc::new(proposal);
                            let worker_proposal = Arc::clone(&proposal);
                            let worker_store = store.clone();
                            let mapper = Arc::clone(&registered.host);
                            let abort = tasks.spawn(async move {
                                let mapped = async {
                                    anyhow::ensure!(
                                        worker_store
                                            .approval_proposal_live(&worker_proposal)
                                            .await?,
                                        "write proposal fenced"
                                    );
                                    mapper.preflight(&worker_store, &worker_proposal).await
                                }
                                .await;
                                WorkerResult::Proposal(mapped)
                            });
                            let current = active.get_mut(&agent_id).expect("active");
                            current.abort = abort;
                            current.stage = WorkerStage::Proposal(proposal);
                            return Ok(());
                        }
                        Err(_) => {
                            store
                                .fail_provider_invocation(
                                    invocation_id,
                                    "write proposal admission rejected",
                                    None,
                                )
                                .await?;
                            active.remove(&agent_id);
                            return Ok(());
                        }
                    }
                }
                // false is the expected outcome of a concurrently cancelled/fenced run.
                if host.is_some() {
                    store
                        .finish_authorized_native_provider_invocation(
                            &entry.authority,
                            invocation_id,
                            &text,
                            waiting,
                            result.response,
                        )
                        .await
                } else {
                    store
                        .finish_authorized_provider_invocation(
                            &entry.authority,
                            invocation_id,
                            &text,
                            waiting,
                            result.response,
                        )
                        .await
                }
                .with_context(|| format!("finish {agent_id}"))?;
                if let (Some(host), Some(permits), Some(id)) = (
                    host,
                    permits,
                    store.pending_native(&entry.work.run_id).await?,
                ) {
                    let host = Arc::clone(host);
                    let permits = Arc::clone(permits);
                    let cancelled = Arc::clone(&entry.cancelled);
                    let store = store.clone();
                    let abort = tasks.spawn(async move {
                        // Acquire capacity before dispatch. The permit moves into the
                        // actual blocking closure and survives abort/shutdown.
                        let Ok(permit) = permits.acquire_owned().await else {
                            return WorkerResult::Native(Ok(None));
                        };
                        let result = tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            if cancelled.load(Ordering::Acquire) {
                                return Ok(None);
                            }
                            // spawn_blocking can itself queue behind Tokio's global
                            // thread limit. Recheck run/grant on the DB worker only
                            // after an actual blocking thread starts executing.
                            let Some(dispatch) = tokio::runtime::Handle::current()
                                .block_on(store.start_native(&id))?
                            else {
                                return Ok(None);
                            };
                            let output = if cancelled.load(Ordering::Acquire) {
                                NativeToolResult::Error(NativeToolError::Cancelled)
                            } else {
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    host.execute(
                                        &dispatch.scope,
                                        &dispatch.invocation_id,
                                        &dispatch.call,
                                        &cancelled,
                                    )
                                }))
                                .unwrap_or(NativeToolResult::Error(NativeToolError::Unavailable))
                            };
                            Ok(Some((dispatch, output)))
                        })
                        .await;
                        WorkerResult::Native(
                            result
                                .unwrap_or_else(|_| Err(anyhow!("native blocking worker failed"))),
                        )
                    });
                    let current = active.get_mut(&agent_id).expect("active");
                    current.abort = abort;
                    current.stage = WorkerStage::Native;
                    return Ok(());
                }
            }
        }
        other => {
            if matches!(entry.stage, WorkerStage::Native) {
                // An unexpected worker failure cannot prove whether dispatch began.
                store.interrupt(&entry.work, "native worker failed").await?;
                active.remove(&agent_id);
                return Ok(());
            }
            let failure = match other {
                Ok((_, WorkerResult::Provider(Err(error)))) => Some(error),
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
    fn selection(&self) -> Option<ProviderSelection> {
        Some(ProviderSelection {
            provider: "scripted".into(),
            model: "deterministic".into(),
        })
    }
    fn ledger_metadata(&self) -> (&str, &str, &str) {
        ("scripted", "1", "zero-network-fixture")
    }
    async fn turn_request(
        &self,
        work: Work,
        _: Option<ProviderRequest>,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<TurnResult, ProviderFailure> {
        let outcome = self
            .turn(work)
            .await
            .map_err(|_| ProviderFailure::new(ProviderErrorKind::Internal))?;
        let text = match &outcome {
            TurnOutcome::Reply(s) | TurnOutcome::RequestInput(s) => s.clone(),
        };
        Ok(TurnResult {
            outcome,
            response: Some(ProviderResponse {
                text,
                response_id: None,
                usage: crate::ProviderUsage {
                    input_tokens: None,
                    output_tokens: None,
                    total_tokens: None,
                },
                tool_calls: vec![],
            }),
        })
    }
    async fn summarize(
        &self,
        _: Work,
        request: ProviderRequest,
        _: broadcast::Sender<ProviderProgress>,
    ) -> std::result::Result<ProviderResponse, ProviderFailure> {
        Ok(ProviderResponse {
            text: format!(
                "Nonverbatim SCRIPTED FIXTURE summary: {} source context entries represent earlier deterministic echo/question exchanges. This fixture performs no semantic model inference, tools or network work. Original goals and exact evidence remain inspectable via the durable source basis; continue from the exact recent suffix. No execution, rollback or resolution of uncertainty is inferred.",
                request.context.len().saturating_sub(1)
            ),
            response_id: None,
            usage: crate::ProviderUsage {
                input_tokens: None,
                output_tokens: None,
                total_tokens: None,
            },
            tool_calls: vec![],
        })
    }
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

    struct NoDispatch;
    #[async_trait]
    impl Provider for NoDispatch {
        async fn turn(&self, _: Work) -> Result<TurnOutcome> {
            panic!("fenced preparation cannot dispatch")
        }
    }
    #[tokio::test]
    async fn completed_context_is_fenced_before_ordinary_start() {
        let store = Store::memory().await.unwrap();
        let root = store
            .execute(
                "root",
                crate::Command::CreateRoot {
                    name: "fixture".into(),
                },
            )
            .await
            .unwrap()
            .agent_id;
        store
            .execute(
                "send",
                crate::Command::Send {
                    target_id: root.clone(),
                    source_id: None,
                    text: "input".into(),
                },
            )
            .await
            .unwrap();
        let (work, authority) = store.claim_authorized(&root).await.unwrap().unwrap();
        let id = format!("provider:{}", work.run_id);
        let intent = InvocationIntent {
            id: id.clone(),
            run_id: work.run_id.clone(),
            agent_id: root.clone(),
            generation: work.generation,
            class: EffectClass::ProviderBillable,
            version: "fixture".into(),
            target: "fixture".into(),
            scope: root.clone(),
            policy: "fixture".into(),
            operation_fingerprint: work.run_id.clone(),
            recipient_key: None,
            retry_of: None,
        };
        let mut tasks = JoinSet::new();
        let abort = tasks.spawn(async {
            WorkerResult::ContextPreparation(Ok(crate::store::compaction::PreparedContext {
                request: None,
                maintenance: false,
            }))
        });
        // The retained worker has already completed successfully. Stop wins
        // before its joined result may create any ordinary provider intent.
        let joined = tasks.join_next_with_id().await.unwrap();
        store
            .execute(
                "stop",
                crate::Command::Cancel {
                    target_id: root.clone(),
                },
            )
            .await
            .unwrap();
        let (progress, _) = broadcast::channel(8);
        let mut active = HashMap::from([(
            root.clone(),
            Active {
                progress,
                provider: Arc::new(NoDispatch),
                work,
                authority,
                invocation_id: id,
                provider_selected: false,
                provider_intent: intent,
                provider_selection: None,
                native_run: None,
                abort,
                cancelled: Arc::new(AtomicBool::new(false)),
                stage: WorkerStage::ContextPreparation,
            },
        )]);
        handle_join(
            &store,
            &mut active,
            &mut tasks,
            &None,
            None,
            &ProposalRoutes {
                write: None,
                process: None,
                native: None,
            },
            joined,
        )
        .await
        .unwrap();
        assert!(active.is_empty() && tasks.is_empty());
        assert!(store.invocations(&root, 0, 100).await.unwrap().is_empty());
    }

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
