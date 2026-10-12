# Bootstrap implementation contract (temporary integration reference)

This contract describes **slice 0 as implemented**, not the planned security or MVP architecture. The current store has no caller/principal identity, capability grants, tool authorization pipeline, or external-effect invocation ledger. Inbound messages with a `source_id` are rejected only when that agent is cancelled or belongs to another root; this same-root constraint is not an ACL and a supplied target ID is not authenticated authority. The durable event stream is an audit/replay cursor, not a guarantee that every projection can be rebuilt from events.

Shared types: `crates/demi-core/src/model.rs`. Public API for slice 0:

```rust
impl Store {
    pub async fn open(path: impl AsRef<std::path::Path>) -> anyhow::Result<Self>;
    pub async fn memory() -> anyhow::Result<Self>;
    pub async fn execute(&self, command_id: &str, command: Command) -> anyhow::Result<Receipt>;
    pub async fn agents(&self) -> anyhow::Result<Vec<Agent>>;
    pub async fn snapshot(&self, agent_id: &str) -> anyhow::Result<Snapshot>;
    pub async fn events(&self, after: i64, limit: usize) -> anyhow::Result<Vec<Event>>;
    pub async fn search(&self, root_id: &str, query: &str, limit: usize) -> anyhow::Result<Vec<SearchHit>>;
    pub async fn claim(&self, agent_id: &str) -> anyhow::Result<Option<Work>>;
    pub async fn finish(&self, work: &Work, text: &str, waiting_input: bool) -> anyhow::Result<bool>;
    pub async fn interrupt(&self, work: &Work, reason: &str) -> anyhow::Result<bool>;
    pub async fn recover(&self) -> anyhow::Result<usize>;
}
```

Store is Clone + Send + Sync. Uses tokio-rusqlite's worker thread and bundled SQLite (reexports rusqlite); no blocking SQLite work on async executor. File-backed stores exclusively lock a canonical DB-associated lockfile until the worker connection closes (which may briefly outlive the last handle), so another cooperating opener at that canonical path cannot recover a live runtime. Hard-link aliases and hostile path replacement are not covered. In-memory for tests. WAL, FULL synchronous, FK, finite busy timeout, transactional migration/user_version. Mutations and corresponding audit events/messages/FTS are atomic. Events are a durable audit stream, not yet sufficient to reconstruct every projection from scratch.

Search accepts a literal FTS5 phrase (not raw FTS query syntax), returns no hits for empty/whitespace queries, caps results at 100, and limits queries to 512 bytes. Event pages cap at 1000. Other snapshots are currently unpaginated.

`execute` validates nonempty bounded input (max text 64 KiB, name 256 bytes, command ID 128 bytes), deduplicates identical commands, rejects changed content under same ID. CreateRoot is idle; Spawn creates ready child with initial mail. Send/Steer adds mail and transcript immediately, makes idle/waiting agent ready, leaves running agent running (input waits for next boundary); cancelled rejects sends. NeedsAttention retains incoming mail without auto-running. If an agent `source_id` is supplied, the store rejects a cancelled sender or cross-root sender; it does not verify a principal, parent/child relationship, or per-agent grant. Cancel fences entire subtree, cancels pending/running work, preserves transcript/mail evidence. Retry ONLY needs_attention: requeues interrupted claimed mail, increments generation, resumes ready. Claim ONLY ready, makes running, persists a run ID and the agent's current generation (claim itself does not increment it), atomically claims all pending mail, and freezes transcript. Child notification mail alone doesn't trigger another turn (avoids automatic ping-pong); it is visible immediately and included at the next explicitly triggered turn. Finish checks active run + generation: append assistant reply, consume claimed mail, ready if new triggering mail else idle/waiting_input. On completed (not waiting_input) child turn, one non-triggering notification is recorded for the parent in the same transaction, with a parent transcript entry. It does not wake or schedule the parent; foundation has no model-directed spawn/await/message/request-input operations. An actual WaitingInput transition emits an explicit event; already-queued triggering input takes precedence and records a ready transition instead. User Send resumes a waiting agent. Interrupt/recover move running work to needs_attention; never automatically retry a potentially billed request. These are run states, not a staged external-effect ledger. Late completions return false without writes. State strings in DB use serde snake_case; no unsafe effects supported in slice 0.

```rust
#[async_trait::async_trait]
pub trait Provider: Send + Sync + 'static {
    async fn turn(&self, work: Work) -> anyhow::Result<TurnOutcome>;
}
pub enum TurnOutcome { Reply(String), RequestInput(String) }
pub struct RuntimeConfig { pub max_workers: usize, pub poll_interval: std::time::Duration }
impl Default for RuntimeConfig { /* max_workers=4, poll_interval=25ms */ }
impl Runtime {
    pub async fn start(store: Store, provider: std::sync::Arc<dyn Provider>, config: RuntimeConfig) -> anyhow::Result<Self>;
    pub async fn shutdown(self) -> anyhow::Result<()>;
}
impl ScriptedProvider {
    pub fn new(delay: std::time::Duration) -> Self;
}
```

Runtime permits one supervisor per shared Store, with independent Stores able to run concurrently. It has bounded in-process worker tasks, one active turn per agent. It admits at most `max_workers` child turns plus one root turn in a separate slot, so child saturation does not consume that root-turn slot. Only one root turn runs at a time; this is not concurrent capacity for multiple roots, a guarantee of root progress if shared work/store blocks, or a reserved worker for control commands. UI control uses the store API. Start invokes recover once. Reconcile active tasks against DB generation/state to abort cancelled workers. Shutdown aborts/joins cooperative async workers and persists interruption for unfinished work. Blocking/non-yielding native providers cannot be forcibly stopped by aborting their future; deadlines/isolation are not yet implemented. Panics/errors persist needs_attention and keep supervisor alive. Provider delayed echo is deliberately not LLM or coding functionality: last incoming text beginning `ask:` returns RequestInput (question after prefix); otherwise replies with deterministic summary/echo. Runtime never writes provider output except via Store.finish. Worker timeout and tool effects follow in later tickets. No notification-driven autonomous fanout in this slice.

CLI consumes only public API. `demi --db <path> demo` headless scripted scenario; `demi --db <path> tui` interactive demo; `agents`, `transcript <agent-id>`, `search <root-id> <query>` inspection. TUI starts runtime, creates/reuses root, allows viewing any agent in the active root's tree and spawn/send/steer/cancel/retry with status and errors; supports user reply on waiting_input. CLI shuts runtime down on exit; terminal RAII restoration. No claims of production readiness.

## Planned MVP behavior (not part of this contract)

The MVP roadmap adds trusted caller identities and scoped authorization, a durable invocation/effect ledger, a real provider and model-directed `spawn_agent`, `await_agent`, `message_agent`, and `request_input` operations. The root uses a delegation-first policy for suitable coding tasks; user-requested sibling fan-out remains bounded, and recursive fan-out is denied unless granted. A parent parked while awaiting a specific child must receive the child's durable result and wake exactly once when that child completes; ordinary notifications must not trigger turns or create echo loops. See [ARCHITECTURE.md](ARCHITECTURE.md), [ROADMAP.md](ROADMAP.md), and [DMI-011](tickets/DMI-011-bounded-scheduler-mail-acl.md).
