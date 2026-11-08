// Generated from schema/demi-protocol.schema.json by demi-protocol's `ts`
// module. Do not edit; regenerate with
// `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen`.

export const PROTOCOL_VERSION = 4;
/** Wait default and ceiling, in milliseconds. */
export const MAX_WAIT_MS = 120000;
/** Result display cap, in UTF-8 bytes (not characters). */
export const RESULT_TEXT_CAP = 16384;

/** The first call on every connection. */
export interface Hello {
  client: ClientKind;
  protocolVersion: number;
  /**
   * The calling agent (`DEMI_AGENT_ID`), sent by the bridge, `demi mcp`,
   * or an inherited `demi` CLI so demid can attribute calls.
   * Absent for human clients without a Demi agent environment.
   */
  agentId?: AgentId | null;
  /**
   * Desktop-session variables from a TUI only. Demid captures the first
   * TUI hello and uses them only for notification delivery.
   */
  desktopEnvironment?: DesktopEnvironment | null;
}

export type ClientKind =
  | "tui"
  | "cli"
  /** `demi-bridge` inside a Pi process Demi launched (M2-03). */
  | "bridge"
  /** `demi mcp` serving a Claude director (M4). */
  | "mcp";

/** A ULID assigned by demid; stable for the agent's whole life. */
export type AgentId = string;

/**
 * Environment needed by the cross-Unix desktop notification API.
 * Values are transient and are never written to logs or the registry.
 */
export interface DesktopEnvironment {
  dbusSessionBusAddress?: string | null;
  display?: string | null;
  waylandDisplay?: string | null;
  xdgRuntimeDir?: string | null;
}

/** Notification channels controlled by `[notify]`. */
export interface NotificationSettings {
  desktop?: boolean;
  bell?: boolean;
}

/**
 * Focus/visibility telemetry for the connected TUI. This is ephemeral and
 * scoped to its RPC connection; disconnect removes the report.
 */
export interface TuiPresenceParams {
  visible: boolean;
  focusedAgentId?: AgentId | null;
}

export interface AttachBeginParams {
  id: AgentId;
  /** Interrupt the current turn (including open dialogs). Otherwise wait. */
  force?: boolean;
}

export interface AttachEndParams {
  id: AgentId;
  leaseId: string;
}

/**
 * Execute this command with inherited terminal stdio, after suspending the UI.
 * Apply `env`, and explicitly remove EVERY key in `unsetEnv`.
 */
export interface AttachResult {
  leaseId: string;
  argv: string[];
  cwd: string;
  env: { [key: string]: string };
  unsetEnv: string[];
  zmxSession: string;
}

export interface AttachStatus {
  leaseId: string;
  state: LeaseState;
  zmxSession: string;
  startedAt: Timestamp;
  notice?: string | null;
}

export type LeaseState =
  | "releasing"
  | "attached"
  | "resuming"
  | "completed"
  | "failed";

/** Milliseconds since the Unix epoch. */
export type Timestamp = number;

export interface DaemonInfo {
  daemonVersion: string;
  protocolVersion: number;
  capabilities?: string[];
  notificationSettings?: NotificationSettings;
}

export interface SpawnSpec {
  /** `None` starts an idle agent (e.g. the director). */
  task?: string | null;
  name?: string | null;
  role: Role;
  /** Filled by demid from the caller's `hello` identity; request fields cannot override it. */
  parentId?: AgentId | null;
  /** Source of the initial task, derived by demid from the caller identity. */
  origin?: Origin | null;
  harness?: HarnessId | null;
  model?: string | null;
  thinking?: string | null;
  /** Optional Pi `--tools` selection. */
  tools?: string | null;
  cwd: string;
  workspace?: WorkspaceReq | null;
  mcp?: McpSel | null;
  /** Non-secret extra environment. */
  env?: { [key: string]: string };
  limits?: Limits | null;
  /** Refuse dispatch instead of queueing when capacity is unavailable. */
  noQueue?: boolean;
}

export type Role =
  | "worker"
  /** The single global director (owner, default D). */
  | "director";

/** Who sent a user message. */
export type Origin =
  | "human"
  | "director"
  /** A Demi-managed worker agent. */
  | "agent"
  /** Demi itself, e.g. the resume message. */
  | "demi"
  /** A turn the harness started on its own (Claude background-task completion). */
  | "harness";

export type HarnessId =
  | "pi"
  | "claude"
  /** An ACP agent, by its configured name (later milestone). */
  | { acp: string };

export type WorkspaceReq =
  /** A new colocated jj workspace; `base` defaults to `trunk()`, or a frozen parent when nested. */
  | { base?: string | null; kind: "isolated" }
  /** Run in the existing checkout (read-only work, default H). */
  | { kind: "shared" }
  | { workspace_id: WorkspaceId; kind: "join" };

/** A workspace row id. */
export type WorkspaceId = string;

/**
 * MCP server selection (DESIGN §10). Resolution: dispatch, then the
 * caller's selection, then config, then `Inherit` (owner, default J).
 */
export type McpSel =
  | { kind: "names"; names: string[] }
  | { kind: "inherit" }
  | { kind: "none" };

export interface Limits {
  maxTurns?: number | null;
  budgetUsd?: number | null;
}

/** One row of the agent tree. */
export interface AgentRow {
  id: AgentId;
  name: string;
  role: Role;
  parentId?: AgentId | null;
  depth: number;
  harness: HarnessId;
  model?: string | null;
  /** Thinking level the next launch passes (dispatch, or the last accepted configure). */
  thinking?: string | null;
  cwd: string;
  workspaceId?: WorkspaceId | null;
  lifecycle: Lifecycle;
  status: RunStatus;
  usage?: UsageSnapshot | null;
  openRequests: number;
  /**
   * Compatibility subagent count; demid currently reports zero.
   * Accept omission, but keep emitting zero for protocol-4 clients that
   * require the field. Demi-managed children are represented by `parentId`.
   */
  subagentsRunning?: number;
  lastActivity?: LastActivity | null;
  diffstat?: Diffstat | null;
  /** The jj workspace name of the agent's Demi workspace (`demi-scout`). */
  jjWorkspace?: string | null;
  /**
   * The workspace's working copy is stale: its commit was rewritten from
   * another workspace. Demi updates it before the agent's next turn.
   */
  workspaceStale?: boolean;
  /**
   * What the last stale update did, e.g. the commit that kept unsaved
   * edits; cleared at the next check.
   */
  workspaceNotice?: string | null;
  /** The live harness's extension status entries (Pi `setStatus`), by key. */
  extensionStatus?: { [key: string]: string };
  /** The live harness's extension widgets (Pi `setWidget`), by key. */
  widgets?: ExtensionWidget[];
  /**
   * Messages waiting in the live harness's queue, in run order; each text
   * is a preview (first line, capped), not the full message.
   */
  queued?: QueuedMessage[];
  /**
   * Messages a stop took out of the capacity queue that senders were told
   * are queued: Demi delivers them with the agent's next send or resume.
   */
  held?: number;
}

/** Process-level state, owned by demid. */
export type Lifecycle =
  | { state: "queued" }
  | { state: "starting" }
  | { state: "running" }
  /**
   * The harness process exited to free memory; the next send relaunches it.
   * `auto` records why an idle worker was parked; absent for manual parks.
   */
  | { auto?: AutoPark | null; state: "parked" }
  | { state: "stopped" } & StopReason
  /** The owner holds the attach lease; demid does not hold the session. */
  | { state: "attached" }
  | { state: "exited" }
  /**
   * The harness crashed (non-zero exit or signal) or its shim died;
   * resumes only on request, never automatically. `reason` gives the exit
   * code or signal and the tail of the harness's stderr.
   */
  | { reason?: string | null; state: "interrupted" }
  | { message: string; state: "failed" };

/** Persisted reason and timestamp for an automatic idle park. */
export interface AutoPark {
  idleMinutes: number;
  at: Timestamp;
}

/** Why an agent was stopped (not parked for memory, not crashed). */
export type StopReason =
  /** Owner decision: rate-limited agents stop; they are never queued or switched. */
  | { resetsAt?: Timestamp | null; reason: "rate_limited" }
  | { reason: "user" };

/** Turn-level state, derived from harness events. */
export type RunStatus =
  | "starting"
  | "idle"
  | "thinking"
  | "tool"
  | "waiting_input"
  | "compacting"
  | "retrying"
  | "rate_limited"
  | "error";

/**
 * Cumulative token and cost totals for a session. Richer than ACP's
 * `UsageUpdate`, which has no cache counters.
 */
export interface UsageSnapshot {
  input: number;
  output: number;
  cacheRead: number;
  cacheWrite: number;
  costUsd?: number | null;
  context?: ContextUsage | null;
  model?: string | null;
  at: Timestamp;
}

export interface ContextUsage {
  used?: number | null;
  window: number;
  percent?: number | null;
  /**
   * Optional auto-compaction threshold in tokens. Current adapters do not
   * report it; retained so populated protocol payloads round-trip unchanged.
   */
  autoCompactAt?: number | null;
}

export interface LastActivity {
  at: Timestamp;
  summary: string;
}

export interface Diffstat {
  files: number;
  added: number;
  removed: number;
}

export interface ExtensionWidget {
  key: string;
  lines: string[];
  placement: WidgetPlacement;
}

/** Where an extension widget sits relative to the input. */
export type WidgetPlacement =
  | "above_editor"
  | "below_editor";

/** A message waiting in the harness's queue for the running turn. */
export interface QueuedMessage {
  text: string;
  /**
   * Runs after the whole task (Pi follow-up) rather than after the
   * current response (steering).
   */
  followUp: boolean;
  /**
   * Who queued it, when Demi sent it; Demi's own pushes never return to
   * the owner's draft.
   */
  origin?: Origin | null;
}

/** An event as delivered to clients. */
export interface EventEnvelope {
  agentId: AgentId;
  cursor: Cursor;
  at: Timestamp;
  event: AgentEvent;
}

/**
 * Position of an event in an agent's history: launch number, the shim log
 * record within that launch, then the event's index among those the record
 * decoded to (one record can yield several events). Replay is
 * at-least-once; consumers dedupe by cursor.
 */
export interface Cursor {
  launch: number;
  seq: number;
  idx: number;
}

/**
 * One normalized event from an agent. Content is ACP; the rest is state ACP
 * has no stable type for.
 */
export type AgentEvent =
  /**
   * Message and thought chunks, tool calls, plans, commands, notices,
   * compaction and ACP usage.
   */
  | { type: "update"; data: SessionUpdate }
  | {
    type: "status";
    data: { status: RunStatus; detail?: string | null };
  }
  | { type: "usage"; data: UsageSnapshot }
  /** A Pi `setWidget` block; `None` clears it. */
  | {
    type: "widget";
    data: {
      key: string;
      lines?: string[] | null;
      placement?: WidgetPlacement;
    };
  }
  /** A Pi `setStatus` entry; `None` clears it. */
  | {
    type: "status_line";
    data: { key: string; text?: string | null };
  }
  /** The harness's whole pending queue after a change (Pi `queue_update`). */
  | { type: "queue"; data: QueuedMessage[] }
  | { type: "interaction_open"; data: InteractionRequest }
  | {
    type: "interaction_close";
    data: { request_id: RequestId; outcome: CloseOutcome };
  }
  /**
   * The display transcript was extended from a harness snapshot at this
   * point, not by updates: fetch `transcript.get` again.
   */
  | { type: "hydrated" }
  /** An undecodable or unknown harness record, kept for the debug pane. */
  | { type: "raw"; data: unknown };

/**
 * Different types of updates that can be sent during session processing.
 *
 * These updates provide real-time feedback about the agent's progress.
 *
 * See protocol docs: [Agent Reports Output](https://agentclientprotocol.com/protocol/prompt-turn#3-agent-reports-output)
 */
export type SessionUpdate =
  /** A chunk of the user's message being streamed. */
  | { sessionUpdate: "user_message_chunk" } & ContentChunk
  /** A chunk of the agent's response being streamed. */
  | { sessionUpdate: "agent_message_chunk" } & ContentChunk
  /** A chunk of the agent's internal reasoning being streamed. */
  | { sessionUpdate: "agent_thought_chunk" } & ContentChunk
  /** Notification that a new tool call has been initiated. */
  | { sessionUpdate: "tool_call" } & ToolCall
  /** Update on the status or results of a tool call. */
  | { sessionUpdate: "tool_call_update" } & ToolCallUpdate
  /**
   * The agent's execution plan for complex tasks.
   * See protocol docs: [Agent Plan](https://agentclientprotocol.com/protocol/agent-plan)
   */
  | { sessionUpdate: "plan" } & Plan
  /** Available commands are ready or have changed */
  | { sessionUpdate: "available_commands_update" } & AvailableCommandsUpdate
  /**
   * The current mode of the session has changed
   *
   * See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
   */
  | { sessionUpdate: "current_mode_update" } & CurrentModeUpdate
  /** Session configuration options have been updated. */
  | { sessionUpdate: "config_option_update" } & ConfigOptionUpdate
  /** Session metadata has been updated (title, timestamps, custom metadata) */
  | { sessionUpdate: "session_info_update" } & SessionInfoUpdate
  /** Context window and cost update for the session. */
  | { sessionUpdate: "usage_update" } & UsageUpdate
  /**
   * Information for the user that is not part of session history.
   *
   * Agents MUST only send this update when the Client advertised
   * [`ClientSessionCapabilities::notices`].
   */
  | { sessionUpdate: "notice" } & Notice
  /**
   * A context compaction has been created or updated.
   *
   * Agents MUST only send this update when the Client advertised
   * [`ClientSessionCapabilities::compaction`].
   */
  | { sessionUpdate: "compaction_update" } & CompactionUpdate
  /**
   * A content block appended to a context compaction's retained summary.
   *
   * Agents MUST only send this update when the Client advertised
   * [`ClientSessionCapabilities::compaction`].
   */
  | { sessionUpdate: "compaction_summary_chunk" } & CompactionSummaryChunk;

/**
 * Content blocks represent displayable information in the Agent Client Protocol.
 *
 * They provide a structured way to handle various types of user-facing content—whether
 * it's text from language models, images for analysis, or embedded resources for context.
 *
 * Content blocks appear in:
 * - User prompts sent via `session/prompt`
 * - Language model output streamed through `session/update` notifications
 * - Progress updates and results from tool calls
 *
 * This structure is compatible with the Model Context Protocol (MCP), enabling
 * agents to seamlessly forward content from MCP tool outputs without transformation.
 *
 * See protocol docs: [Content](https://agentclientprotocol.com/protocol/content)
 */
export type ContentBlock =
  /**
   * Text content. May be plain text or formatted with Markdown.
   *
   * All agents MUST support text content blocks in prompts.
   * Clients SHOULD render this text as Markdown.
   */
  | { type: "text" } & TextContent
  /**
   * Images for visual context or analysis.
   *
   * Requires the `image` prompt capability when included in prompts.
   */
  | { type: "image" } & ImageContent
  /**
   * Audio data for transcription or analysis.
   *
   * Requires the `audio` prompt capability when included in prompts.
   */
  | { type: "audio" } & AudioContent
  /**
   * References to resources that the agent can access.
   *
   * All agents MUST support resource links in prompts.
   */
  | { type: "resource_link" } & ResourceLink
  /**
   * Complete resource contents embedded directly in the message.
   *
   * Preferred for including context as it avoids extra round-trips.
   *
   * Requires the `embeddedContext` prompt capability when included in prompts.
   */
  | { type: "resource" } & EmbeddedResource;

/** Optional annotations for the client. The client can use annotations to inform how objects are used or displayed */
export interface Annotations {
  /** Intended recipients for this content, such as the user or assistant. */
  audience?: Role2[] | null;
  /** Timestamp indicating when the underlying resource was last modified. */
  lastModified?: string | null;
  /** Relative importance of this content when clients choose what to surface. */
  priority?: number | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** The sender or recipient of messages and data in a conversation. */
export type Role2 =
  /** The assistant side of a conversation. */
  | "assistant"
  /** The user side of a conversation. */
  | "user";

/** Text provided to or from an LLM. */
export interface TextContent {
  /** Optional annotations that help clients decide how to display or route this content. */
  annotations?: Annotations | null;
  /** Text payload carried by this content block. */
  text: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** An image provided to or from an LLM. */
export interface ImageContent {
  /** Optional annotations that help clients decide how to display or route this content. */
  annotations?: Annotations | null;
  /** Base64-encoded media payload. */
  data: string;
  /** MIME type describing the encoded media payload. */
  mimeType: string;
  /** URI associated with this resource or media payload. */
  uri?: string | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Audio provided to or from an LLM. */
export interface AudioContent {
  /** Optional annotations that help clients decide how to display or route this content. */
  annotations?: Annotations | null;
  /** Base64-encoded media payload. */
  data: string;
  /** MIME type describing the encoded media payload. */
  mimeType: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** A resource that the server is capable of reading, included in a prompt or tool call result. */
export interface ResourceLink {
  /** Optional annotations that help clients decide how to display or route this content. */
  annotations?: Annotations | null;
  /** Optional human-readable details shown with this protocol object. */
  description?: string | null;
  /** MIME type describing the encoded media payload. */
  mimeType?: string | null;
  /** Human-readable name shown for this protocol object. */
  name: string;
  /** Optional size of the linked resource in bytes, if known. */
  size?: number | null;
  /** Optional display title for end-user UI. */
  title?: string | null;
  /** URI associated with this resource or media payload. */
  uri: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Resource content that can be embedded in a message. */
export type EmbeddedResourceResource =
  /** Text resource contents embedded directly in the message. */
  | TextResourceContents
  /** Binary resource contents embedded directly in the message. */
  | BlobResourceContents;

/** Text-based resource contents. */
export interface TextResourceContents {
  /** MIME type describing the encoded media payload. */
  mimeType?: string | null;
  /** Text payload carried by this content block. */
  text: string;
  /** URI associated with this resource or media payload. */
  uri: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Binary resource contents. */
export interface BlobResourceContents {
  /** Base64-encoded bytes for a binary resource payload. */
  blob: string;
  /** MIME type describing the encoded media payload. */
  mimeType?: string | null;
  /** URI associated with this resource or media payload. */
  uri: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** The contents of a resource, embedded into a prompt or tool call result. */
export interface EmbeddedResource {
  /** Optional annotations that help clients decide how to display or route this content. */
  annotations?: Annotations | null;
  /** Embedded resource payload, either text or binary data. */
  resource: EmbeddedResourceResource;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a message within a session. */
export type MessageId = string;

/** A streamed item of content */
export interface ContentChunk {
  /** A single item of content */
  content: ContentBlock;
  /**
   * A unique identifier for the message this chunk belongs to.
   *
   * All chunks belonging to the same message share the same `messageId`.
   * A change in `messageId` indicates a new message has started.
   */
  messageId?: MessageId | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a tool call within a session. */
export type ToolCallId = string;

/**
 * Categories of tools that can be invoked.
 *
 * Tool kinds help clients choose appropriate icons and optimize how they
 * display tool execution progress.
 *
 * See protocol docs: [Creating](https://agentclientprotocol.com/protocol/tool-calls#creating)
 */
export type ToolKind =
  /** Reading files or data. */
  | "read"
  /** Modifying files or content. */
  | "edit"
  /** Removing files or data. */
  | "delete"
  /** Moving or renaming files. */
  | "move"
  /** Searching for information. */
  | "search"
  /** Running commands or code. */
  | "execute"
  /** Internal reasoning or planning. */
  | "think"
  /** Retrieving external data. */
  | "fetch"
  /** Switching the current session mode. */
  | "switch_mode"
  /** Other tool types (default). */
  | "other";

/**
 * Execution status of a tool call.
 *
 * Tool calls progress through different statuses during their lifecycle.
 *
 * See protocol docs: [Status](https://agentclientprotocol.com/protocol/tool-calls#status)
 */
export type ToolCallStatus =
  /**
   * The tool call hasn't started running yet because the input is either
   * streaming or we're awaiting approval.
   */
  | "pending"
  /** The tool call is currently running. */
  | "in_progress"
  /** The tool call completed successfully. */
  | "completed"
  /** The tool call failed with an error. */
  | "failed";

/**
 * Content produced by a tool call.
 *
 * Tool calls can produce different types of content including
 * standard content blocks (text, images) or file diffs.
 *
 * See protocol docs: [Content](https://agentclientprotocol.com/protocol/tool-calls#content)
 */
export type ToolCallContent =
  /** Standard content block (text, images, resources). */
  | { type: "content" } & Content
  /** File modification shown as a diff. */
  | { type: "diff" } & Diff
  /**
   * Embed a terminal created with `terminal/create` by its id.
   *
   * The terminal must be added before calling `terminal/release`.
   *
   * See protocol docs: [Terminal](https://agentclientprotocol.com/protocol/terminals)
   */
  | { type: "terminal" } & Terminal;

/** Standard content block (text, images, resources). */
export interface Content {
  /** The actual content block. */
  content: ContentBlock;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * A diff representing file modifications.
 *
 * Shows changes to files in a format suitable for display in the client UI.
 *
 * See protocol docs: [Content](https://agentclientprotocol.com/protocol/tool-calls#content)
 */
export interface Diff {
  /** The absolute file path being modified. */
  path: string;
  /** The original content (None for new files). */
  oldText?: string | null;
  /** The new content after modification. */
  newText: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Typed identifier used for terminal values on the wire. */
export type TerminalId = string;

/**
 * Embed a terminal created with `terminal/create` by its id.
 *
 * The terminal must be added before calling `terminal/release`.
 *
 * See protocol docs: [Terminal](https://agentclientprotocol.com/protocol/terminals)
 */
export interface Terminal {
  /** Identifier of the terminal instance to embed in the content stream. */
  terminalId: TerminalId;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * A file location being accessed or modified by a tool.
 *
 * Enables clients to implement "follow-along" features that track
 * which files the agent is working with in real-time.
 *
 * See protocol docs: [Following the Agent](https://agentclientprotocol.com/protocol/tool-calls#following-the-agent)
 */
export interface ToolCallLocation {
  /** The absolute file path being accessed or modified. */
  path: string;
  /** Optional line number within the file. */
  line?: number | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * Represents a tool call that the language model has requested.
 *
 * Tool calls are actions that the agent executes on behalf of the language model,
 * such as reading files, executing code, or fetching data from external sources.
 *
 * See protocol docs: [Tool Calls](https://agentclientprotocol.com/protocol/tool-calls)
 */
export interface ToolCall {
  /** Unique identifier for this tool call within the session. */
  toolCallId: ToolCallId;
  /** Human-readable title describing what the tool is doing. */
  title: string;
  /**
   * Programmatic name of the tool being invoked.
   *
   * This field is optional. Omitting it or sending `null` both mean that no
   * tool name is available.
   */
  name?: string | null;
  /**
   * The category of tool being invoked.
   * Helps clients choose appropriate icons and UI treatment.
   */
  kind?: ToolKind;
  /** Current execution status of the tool call. */
  status?: ToolCallStatus;
  /** Content produced by the tool call. */
  content?: ToolCallContent[];
  /**
   * File locations affected by this tool call.
   * Enables "follow-along" features in clients.
   */
  locations?: ToolCallLocation[];
  /** Raw input parameters sent to the tool. */
  rawInput?: unknown;
  /** Raw output returned by the tool. */
  rawOutput?: unknown;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * An update to an existing tool call.
 *
 * Used to report progress and results as tools execute. All fields except
 * the tool call ID are optional - only changed fields need to be included.
 *
 * See protocol docs: [Updating](https://agentclientprotocol.com/protocol/tool-calls#updating)
 */
export interface ToolCallUpdate {
  /** The ID of the tool call being updated. */
  toolCallId: ToolCallId;
  /** Update the tool kind. */
  kind?: ToolKind | null;
  /** Update the execution status. */
  status?: ToolCallStatus | null;
  /** Update the human-readable title. */
  title?: string | null;
  /**
   * Update the programmatic name of the tool being invoked.
   *
   * This field is optional. Omitting it or sending `null` both mean that
   * the existing name is left unchanged.
   */
  name?: string | null;
  /** Replace the content collection. */
  content?: ToolCallContent[] | null;
  /** Replace the locations collection. */
  locations?: ToolCallLocation[] | null;
  /** Update the raw input. */
  rawInput?: unknown;
  /** Update the raw output. */
  rawOutput?: unknown;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * A single entry in the execution plan.
 *
 * Represents a task or goal that the assistant intends to accomplish
 * as part of fulfilling the user's request.
 * See protocol docs: [Plan Entries](https://agentclientprotocol.com/protocol/agent-plan#plan-entries)
 */
export interface PlanEntry {
  /** Human-readable description of what this task aims to accomplish. */
  content: string;
  /**
   * The relative importance of this task.
   * Used to indicate which tasks are most critical to the overall goal.
   */
  priority: PlanEntryPriority;
  /** Current execution status of this task. */
  status: PlanEntryStatus;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * Priority levels for plan entries.
 *
 * Used to indicate the relative importance or urgency of different
 * tasks in the execution plan.
 * See protocol docs: [Plan Entries](https://agentclientprotocol.com/protocol/agent-plan#plan-entries)
 */
export type PlanEntryPriority =
  /** High priority task - critical to the overall goal. */
  | "high"
  /** Medium priority task - important but not critical. */
  | "medium"
  /** Low priority task - nice to have but not essential. */
  | "low";

/**
 * Status of a plan entry in the execution flow.
 *
 * Tracks the lifecycle of each task from planning through completion.
 * See protocol docs: [Plan Entries](https://agentclientprotocol.com/protocol/agent-plan#plan-entries)
 */
export type PlanEntryStatus =
  /** The task has not started yet. */
  | "pending"
  /** The task is currently being worked on. */
  | "in_progress"
  /** The task has been successfully completed. */
  | "completed";

/**
 * An execution plan for accomplishing complex tasks.
 *
 * Plans consist of multiple entries representing individual tasks or goals.
 * Agents report plans to clients to provide visibility into their execution strategy.
 * Plans can evolve during execution as the agent discovers new requirements or completes tasks.
 *
 * See protocol docs: [Agent Plan](https://agentclientprotocol.com/protocol/agent-plan)
 */
export interface Plan {
  /**
   * The list of tasks to be accomplished.
   *
   * When updating a plan, the agent must send a complete list of all entries
   * with their current status. The client replaces the entire plan with each update.
   */
  entries: PlanEntry[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Information about a command. */
export interface AvailableCommand {
  /** Command name (e.g., `create_plan`, `research_codebase`). */
  name: string;
  /** Human-readable description of what the command does. */
  description: string;
  /** Input for the command if required */
  input?: AvailableCommandInput | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** The input specification for a command. */
export type AvailableCommandInput = UnstructuredCommandInput;

/** All text that was typed after the command name is provided as input. */
export interface UnstructuredCommandInput {
  /** A hint to display when the input hasn't been provided yet */
  hint: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Available commands are ready or have changed */
export interface AvailableCommandsUpdate {
  /** Commands the agent can execute */
  availableCommands: AvailableCommand[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a Session Mode. */
export type SessionModeId = string;

/**
 * The current mode of the session has changed
 *
 * See protocol docs: [Session Modes](https://agentclientprotocol.com/protocol/session-modes)
 */
export interface CurrentModeUpdate {
  /** The ID of the current mode */
  currentModeId: SessionModeId;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** A session configuration option selector and its current state. */
export type SessionConfigOption = {
  /** Unique identifier for the configuration option. */
  id: SessionConfigId;
  /** Human-readable label for the option. */
  name: string;
  /** Optional description for the Client to display to the user. */
  description?: string | null;
  /** Optional semantic category for this option (UX only). */
  category?: SessionConfigOptionCategory | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
} & ({ type: "select" } & SessionConfigSelect | { type: "boolean" } & SessionConfigBoolean);

/** Unique identifier for a session configuration option. */
export type SessionConfigId = string;

/**
 * Semantic category for a session configuration option.
 *
 * This is intended to help Clients distinguish broadly common selectors (e.g. model selector vs
 * session mode selector vs thought/reasoning level) for UX purposes (keyboard shortcuts, icons,
 * placement). It MUST NOT be required for correctness. Clients MUST handle missing or unknown
 * categories gracefully.
 *
 * Category names beginning with `_` are free for custom use, like other ACP extension methods.
 * Category names that do not begin with `_` are reserved for the ACP spec.
 */
export type SessionConfigOptionCategory =
  /** Session mode selector. */
  | "mode"
  /** Model selector. */
  | "model"
  /** Model-related configuration parameter. */
  | "model_config"
  /** Thought/reasoning level selector. */
  | "thought_level"
  /** Unknown / uncategorized selector. */
  | string;

/** Unique identifier for a session configuration option value. */
export type SessionConfigValueId = string;

/** Possible values for a session configuration option. */
export type SessionConfigSelectOptions =
  /** A flat list of options with no grouping. */
  | SessionConfigSelectOption[]
  /** A list of options grouped under headers. */
  | SessionConfigSelectGroup[];

/** A possible value for a session configuration option. */
export interface SessionConfigSelectOption {
  /** Unique identifier for this option value. */
  value: SessionConfigValueId;
  /** Human-readable label for this option value. */
  name: string;
  /** Optional description for this option value. */
  description?: string | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** A group of possible values for a session configuration option. */
export interface SessionConfigSelectGroup {
  /** Unique identifier for this group. */
  group: SessionConfigGroupId;
  /** Human-readable label for this group. */
  name: string;
  /** The set of option values in this group. */
  options: SessionConfigSelectOption[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a session configuration option value group. */
export type SessionConfigGroupId = string;

/** A single-value selector (dropdown) session configuration option payload. */
export interface SessionConfigSelect {
  /** The currently selected value. */
  currentValue: SessionConfigValueId;
  /** The set of selectable options. */
  options: SessionConfigSelectOptions;
}

/** A boolean on/off toggle session configuration option payload. */
export interface SessionConfigBoolean {
  /** The current value of the boolean option. */
  currentValue: boolean;
}

/** Session configuration options have been updated. */
export interface ConfigOptionUpdate {
  /** The full set of configuration options and their current values. */
  configOptions: SessionConfigOption[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * Update to session metadata. All fields are optional to support partial updates.
 *
 * Agents send this notification to update session information like title or custom metadata.
 * This allows clients to display dynamic session names and track session state changes.
 */
export interface SessionInfoUpdate {
  /** Human-readable title for the session. Set to null to clear. */
  title?: string | null;
  /** ISO 8601 timestamp of last activity. Set to null to clear. */
  updatedAt?: string | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Cost information for a session. */
export interface Cost {
  /** Total cumulative cost for session. */
  amount: number;
  /** ISO 4217 currency code (e.g., "USD", "EUR"). */
  currency: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Context window and cost update for a session. */
export interface UsageUpdate {
  /** Tokens currently in context. */
  used: number;
  /** Total context window size in tokens. */
  size: number;
  /** Cumulative session cost (optional). */
  cost?: Cost | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Severity hint for a session notice. */
export type NoticeSeverity =
  /** Informational notice. */
  | "info"
  /** Warning notice. */
  | "warning"
  /** Error notice. */
  | "error"
  /**
   * Custom or future notice severity.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Other unknown values are reserved for future ACP severities.
   */
  | string;

/**
 * Fire-and-forget information for the user.
 *
 * Notices are live events rather than session history. Agents must not rely on
 * a notice being received, displayed, or seen by the user.
 * Agents MUST only send notices when the Client advertised
 * [`ClientSessionCapabilities::notices`]. Otherwise, Agents may use an agent
 * message when the information should still be surfaced to the user.
 *
 * See RFD: [Session Notices](https://agentclientprotocol.com/rfds/session-notices)
 */
export interface Notice {
  /** Presentation severity hint. */
  severity: NoticeSeverity;
  /** Required non-empty plain-text title that can stand alone. */
  title: string;
  /**
   * Optional plain-text detail or guidance.
   *
   * Omitted and `null` are equivalent and mean no description was supplied.
   */
  description?: string | null;
  /**
   * Metadata scoped to this notice.
   *
   * Omitted and `null` are equivalent and mean no metadata was supplied.
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a context compaction within a session. */
export type CompactionId = string;

/** Lifecycle state of a context compaction. */
export type CompactionStatus =
  /** Compaction has started and has not finished. */
  | "in_progress"
  /** Compaction finished successfully. */
  | "completed"
  /** Compaction finished unsuccessfully. */
  | "failed"
  /** Compaction was cancelled before it finished. */
  | "cancelled"
  /**
   * Custom or future compaction status.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Other unknown values are reserved for future ACP statuses.
   */
  | string;

/**
 * A context compaction upsert. The first notification fixes the compaction's
 * timeline position. Later updates with the same ID patch that entity in place.
 * Agents MUST only send this update when the Client advertised
 * [`ClientSessionCapabilities::compaction`].
 *
 * `summary`, `error`, and `_meta` have patch semantics: omission leaves the
 * stored value unchanged, `null` clears it, and a concrete value replaces it.
 * `summary: []` also clears the summary.
 */
export interface CompactionUpdate {
  /** The Agent-owned ID of this compaction, unique within the session. */
  compactionId: CompactionId;
  /** Current lifecycle status. */
  status: CompactionStatus;
  /** Complete replacement user-displayable summary content for the compaction. */
  summary?: ContentBlock[] | null;
  /** Human-readable error details for the compaction. */
  error?: string | null;
  /** Extensible metadata patch for this compaction. */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * A content block appended to a compaction's summary. A first-seen ID creates
 * an in-progress compaction. Chunks append in receive order.
 * Agents MUST only send this update when the Client advertised
 * [`ClientSessionCapabilities::compaction`].
 */
export interface CompactionSummaryChunk {
  /** ID of the compaction whose summary receives this content. */
  compactionId: CompactionId;
  /** One content block to append. */
  content: ContentBlock;
  /** Metadata scoped to this chunk. Omission and `null` both mean absent. */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * An open question from an agent. It goes to the agent's parent first and
 * appears in the owner's inbox at the same time. Demi sets no timeout of its
 * own; a harness-imposed dialog timeout can expire the request.
 */
export interface InteractionRequest {
  id: RequestId;
  agentId: AgentId;
  createdAt: Timestamp;
  /** The harness's own id (Pi ui-request id, Claude request_id), for the reply. */
  nativeId: string;
  body: RequestBody;
}

/** An inbox request id assigned by demid (not the harness's native id). */
export type RequestId = string;

export type RequestBody =
  | { kind: "permission"; request: RequestPermissionRequest }
  | { kind: "elicitation"; request: CreateElicitationRequest };

/**
 * Request for user permission to execute a tool call.
 *
 * Sent when the agent needs authorization before performing a sensitive operation.
 *
 * See protocol docs: [Requesting Permission](https://agentclientprotocol.com/protocol/tool-calls#requesting-permission)
 */
export interface RequestPermissionRequest {
  /** The session ID for this request. */
  sessionId: SessionId;
  /** Details about the tool call requiring permission. */
  toolCall: ToolCallUpdate;
  /** Available permission options for the user to choose from. */
  options: PermissionOption[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * A unique identifier for a conversation session between a client and agent.
 *
 * Sessions maintain their own context, conversation history, and state,
 * allowing multiple independent interactions with the same agent.
 *
 * See protocol docs: [Session ID](https://agentclientprotocol.com/protocol/session-setup#session-id)
 */
export type SessionId = string;

/** An option presented to the user when requesting permission. */
export interface PermissionOption {
  /** Unique identifier for this permission option. */
  optionId: PermissionOptionId;
  /** Human-readable label to display to the user. */
  name: string;
  /** Hint about the nature of this permission option. */
  kind: PermissionOptionKind;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Unique identifier for a permission option. */
export type PermissionOptionId = string;

/**
 * The type of permission option being presented to the user.
 *
 * Helps clients choose appropriate icons and UI treatment.
 */
export type PermissionOptionKind =
  /** Allow this operation only this time. */
  | "allow_once"
  /** Allow this operation and remember the choice. */
  | "allow_always"
  /** Reject this operation only this time. */
  | "reject_once"
  /** Reject this operation and remember the choice. */
  | "reject_always";

/**
 * Request from the agent to elicit structured user input.
 *
 * The agent sends this to the client to request information from the user,
 * either via a form or by directing them to a URL.
 * Elicitations are tied to a session (optionally a tool call) or a request.
 */
export type CreateElicitationRequest = {
  /** A human-readable message describing what input is needed. */
  message: string;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
} & ({ mode: "form" } & ElicitationFormMode | { mode: "url" } & ElicitationUrlMode | {
  /**
   * Custom or future elicitation mode.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Unknown values that do not begin with `_` are reserved for
   * future ACP variants.
   */
  mode: string;
} & (ElicitationSessionScope | ElicitationRequestScope));

/**
 * Session-scoped elicitation, optionally tied to a specific tool call.
 *
 * When `tool_call_id` is set, the elicitation is tied to a specific tool call.
 * This is useful when an agent receives an elicitation from an MCP server
 * during a tool call and needs to redirect it to the user.
 */
export interface ElicitationSessionScope {
  /** The session this elicitation is tied to. */
  sessionId: SessionId;
  /**
   * Optional tool call within the session.
   *
   * Optional. Omitted and `null` are equivalent and mean the elicitation is scoped to the
   * session without a specific tool call.
   */
  toolCallId?: ToolCallId | null;
}

/**
 * Request-scoped elicitation, tied to a specific JSON-RPC request outside of a session
 * (e.g., during auth/configuration phases before any session is started).
 */
export interface ElicitationRequestScope {
  /** The request this elicitation is tied to. */
  requestId: RequestId2;
}

/**
 * JSON RPC Request Id
 *
 * An identifier established by the Client that MUST contain a String, Number, or NULL value if included. If it is not included it is assumed to be a notification. The value SHOULD normally not be Null \[1\] and Numbers SHOULD NOT contain fractional parts \[2\]
 *
 * The Server MUST reply with the same value in the Response object if included. This member is used to correlate the context between the two objects.
 *
 * \[1\] The use of Null as a value for the id member in a Request object is discouraged, because this specification uses a value of Null for Responses with an unknown id. Also, because JSON-RPC 1.0 uses an id value of Null for Notifications this could cause confusion in handling.
 *
 * \[2\] Fractional parts may be problematic, since many decimal fractions cannot be represented exactly as binary fractions.
 */
export type RequestId2 =
  /** The JSON-RPC `null` request id. */
  | null
  /** A numeric JSON-RPC request id. */
  | number
  /** A string JSON-RPC request id. */
  | string;

/**
 * Type-safe elicitation schema for requesting structured user input.
 *
 * This represents a JSON Schema object with primitive-typed properties,
 * as required by the elicitation specification.
 */
export interface ElicitationSchema {
  /** Type discriminator. Always `"object"`. */
  type?: ElicitationSchemaType;
  /**
   * Optional title for the schema.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /** Property definitions (must be primitive types). */
  properties?: { [key: string]: ElicitationPropertySchema };
  /**
   * List of required property names.
   *
   * Optional. Omitted and `null` are equivalent and mean no property names are required.
   */
  required?: string[] | null;
  /**
   * Optional description of what this schema represents.
   *
   * Optional. Omitted and `null` are equivalent and mean no schema description is provided.
   */
  description?: string | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Type discriminator for elicitation schemas. */
export type ElicitationSchemaType = "object";

/**
 * Property schema for elicitation form fields.
 *
 * Each variant corresponds to a JSON Schema `"type"` value.
 * Single-select enums use the `String` variant with `enum` or `oneOf` set.
 * Multi-select enums use the `Array` variant.
 */
export type ElicitationPropertySchema =
  /** String property (or single-select enum when `enum`/`oneOf` is set). */
  | { type: "string" } & StringPropertySchema
  /** Number (floating-point) property. */
  | { type: "number" } & NumberPropertySchema
  /** Integer property. */
  | { type: "integer" } & IntegerPropertySchema
  /** Boolean property. */
  | { type: "boolean" } & BooleanPropertySchema
  /** Multi-select array property. */
  | { type: "array" } & MultiSelectPropertySchema
  /**
   * Custom or future elicitation property schema.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Unknown values that do not begin with `_` are reserved for
   * future ACP variants.
   *
   * Clients that do not understand this property schema type should preserve
   * the raw schema when storing, replaying, proxying, or forwarding
   * elicitation requests. They MUST NOT render it as a known input control.
   */
  | {
    /**
     * Custom or future elicitation property schema type.
     *
     * Values beginning with `_` are reserved for implementation-specific
     * extensions. Unknown values that do not begin with `_` are reserved for
     * future ACP variants.
     */
    type: string;
    [key: string]: unknown;
  };

/** String format types for string properties in elicitation schemas. */
export type StringFormat =
  /** Email address format. */
  | "email"
  /** URI format. */
  | "uri"
  /** Date format (YYYY-MM-DD). */
  | "date"
  /** Date-time format (ISO 8601). */
  | "date-time";

/** A titled enum option with a const value, human-readable title, and optional description. */
export interface EnumOption {
  /** The constant value for this option. */
  const: string;
  /** Human-readable title for this option. */
  title: string;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/**
 * Schema for string properties in an elicitation form.
 *
 * When `enum` or `oneOf` is set, this represents a single-select enum
 * with `"type": "string"`.
 */
export interface StringPropertySchema {
  /**
   * Optional title for the property.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * Minimum string length.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no minimum length constraint.
   */
  minLength?: number | null;
  /**
   * Maximum string length.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no maximum length constraint.
   */
  maxLength?: number | null;
  /**
   * Pattern the string must match.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no pattern constraint.
   */
  pattern?: string | null;
  /**
   * String format.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no format constraint.
   */
  format?: StringFormat | null;
  /**
   * Default value.
   *
   * Optional. Omitted and `null` are equivalent and mean no default value is provided.
   */
  default?: string | null;
  /**
   * Enum values for untitled single-select enums.
   * Optional. Omitted and `null` are equivalent and mean no untitled single-select choices are
   * declared by `enum`.
   */
  enum?: string[] | null;
  /**
   * Titled enum options for titled single-select enums.
   * Optional. Omitted and `null` are equivalent and mean no titled single-select choices are
   * declared by `oneOf`.
   */
  oneOf?: EnumOption[] | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Schema for number (floating-point) properties in an elicitation form. */
export interface NumberPropertySchema {
  /**
   * Optional title for the property.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * Minimum value (inclusive).
   *
   * Optional. Omitted and `null` are equivalent and mean there is no inclusive lower bound.
   */
  minimum?: number | null;
  /**
   * Maximum value (inclusive).
   *
   * Optional. Omitted and `null` are equivalent and mean there is no inclusive upper bound.
   */
  maximum?: number | null;
  /**
   * Default value.
   *
   * Optional. Omitted and `null` are equivalent and mean no default value is provided.
   */
  default?: number | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Schema for integer properties in an elicitation form. */
export interface IntegerPropertySchema {
  /**
   * Optional title for the property.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * Minimum value (inclusive).
   *
   * Optional. Omitted and `null` are equivalent and mean there is no inclusive lower bound.
   */
  minimum?: number | null;
  /**
   * Maximum value (inclusive).
   *
   * Optional. Omitted and `null` are equivalent and mean there is no inclusive upper bound.
   */
  maximum?: number | null;
  /**
   * Default value.
   *
   * Optional. Omitted and `null` are equivalent and mean no default value is provided.
   */
  default?: number | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Schema for boolean properties in an elicitation form. */
export interface BooleanPropertySchema {
  /**
   * Optional title for the property.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * Default value.
   *
   * Optional. Omitted and `null` are equivalent and mean no default value is provided.
   */
  default?: boolean | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Items for a multi-select (array) property schema. */
export type MultiSelectItems =
  /** Multi-select string items with plain string values. */
  | { type: "string" } & StringMultiSelectItems
  /** Custom or future typed multi-select items. */
  | {
    /**
     * Custom or future multi-select item type.
     *
     * Values beginning with `_` are reserved for implementation-specific
     * extensions. Unknown values that do not begin with `_` are reserved for
     * future ACP variants.
     */
    type: string;
    [key: string]: unknown;
  }
  /** Titled multi-select items with human-readable labels. */
  | TitledMultiSelectItems;

/** String item schema for multi-select enum properties. */
export interface StringMultiSelectItems {
  /** Allowed enum values. */
  enum: string[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Items definition for titled multi-select enum properties. */
export interface TitledMultiSelectItems {
  /** Titled enum options. */
  anyOf: EnumOption[];
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Schema for multi-select (array) properties in an elicitation form. */
export interface MultiSelectPropertySchema {
  /**
   * Optional title for the property.
   *
   * Optional. Omitted and `null` are equivalent and mean no title is provided.
   */
  title?: string | null;
  /**
   * Human-readable description.
   *
   * Optional. Omitted and `null` are equivalent and mean no description is provided.
   */
  description?: string | null;
  /**
   * Minimum number of items to select.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no minimum selection count.
   */
  minItems?: number | null;
  /**
   * Maximum number of items to select.
   *
   * Optional. Omitted and `null` are equivalent and mean there is no maximum selection count.
   */
  maxItems?: number | null;
  /** The items definition describing allowed values. */
  items: MultiSelectItems;
  /**
   * Default selected values.
   *
   * Optional. Omitted and `null` are equivalent and mean no default selections are provided.
   */
  default?: string[] | null;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Form-based elicitation mode where the client renders a form from the provided schema. */
export type ElicitationFormMode = {
  /** A JSON Schema describing the form fields to present to the user. */
  requestedSchema: ElicitationSchema;
} & (ElicitationSessionScope | ElicitationRequestScope);

/** Unique identifier for an elicitation. */
export type ElicitationId = string;

/** URL-based elicitation mode where the client directs the user to a URL. */
export type ElicitationUrlMode = {
  /** The unique identifier for this elicitation. */
  elicitationId: ElicitationId;
  /** The URL to direct the user to. */
  url: string;
} & (ElicitationSessionScope | ElicitationRequestScope);

export type CloseOutcome =
  | "answered"
  | "cancelled"
  /**
   * The harness process died with the dialog open (resume after a crash),
   * or the harness-imposed dialog timeout elapsed.
   */
  | "expired";

/**
 * One coalesced transcript entry: a whole message, the final state of a tool
 * call, a plan, a notice or a compaction. The renderer draws only these.
 */
export interface TranscriptEntry {
  at: Timestamp;
  update: SessionUpdate;
}

export type InteractionResponse =
  | { kind: "permission"; response: RequestPermissionResponse }
  | { kind: "elicitation"; response: CreateElicitationResponse };

/** Response to a permission request. */
export interface RequestPermissionResponse {
  /** The user's decision on the permission request. */
  outcome: RequestPermissionOutcome;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** The outcome of a permission request. */
export type RequestPermissionOutcome =
  /**
   * The prompt turn was cancelled before the user responded.
   *
   * When a client sends a `session/cancel` notification to cancel an ongoing
   * prompt turn, it MUST respond to all pending `session/request_permission`
   * requests with this `Cancelled` outcome.
   *
   * See protocol docs: [Cancellation](https://agentclientprotocol.com/protocol/prompt-turn#cancellation)
   */
  | { outcome: "cancelled" }
  /** The user selected one of the provided options. */
  | { outcome: "selected" } & SelectedPermissionOutcome;

/** The user selected one of the provided options. */
export interface SelectedPermissionOutcome {
  /** The ID of the option the user selected. */
  optionId: PermissionOptionId;
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
}

/** Response from the client to an elicitation request. */
export type CreateElicitationResponse = {
  /**
   * The _meta property is reserved by ACP to allow clients and agents to attach additional
   * metadata to their interactions. Implementations MUST NOT make assumptions about values at
   * these keys.
   *
   * Optional. Omitted and `null` are equivalent and mean no metadata.
   *
   * See protocol docs: [Extensibility](https://agentclientprotocol.com/protocol/extensibility)
   */
  _meta?: { [key: string]: unknown } | null;
} & ({ action: "accept" } & ElicitationAcceptAction | { action: "decline" } | { action: "cancel" } | {
  /**
   * Custom or future elicitation action.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Unknown values that do not begin with `_` are reserved for
   * future ACP variants.
   */
  action: string;
  [key: string]: unknown;
});

/** Allowed wire representations for [`ElicitationContentValue`]. */
export type ElicitationContentValue =
  /** String value accepted in elicitation response content. */
  | string
  /** Integer value accepted in elicitation response content. */
  | number
  /** Boolean value accepted in elicitation response content. */
  | boolean
  /** String array value accepted in elicitation response content. */
  | string[];

/** The user accepted the elicitation and provided content. */
export interface ElicitationAcceptAction {
  /** The user-provided content, if any, as an object matching the requested schema. */
  content?: { [key: string]: ElicitationContentValue } | null;
}

/**
 * An open request offered to the agent's parent. The owner's inbox continues
 * to read the underlying `InteractionRequest` rows independently.
 */
export interface RoutedRequest {
  request: InteractionRequest;
  agentName: string;
}

/** `requests.claim`: routed questions for an attached parent's bridge. */
export interface RequestsClaim {
  requests: RoutedRequest[];
}

/** `requests.ack`: requests handed to Pi in one accepted custom message. */
export interface RequestsAckParams {
  ids: RequestId[];
}

/** A JSON-RPC request; without `id` it is a notification. */
export interface RpcRequest {
  jsonrpc: string;
  id?: unknown;
  method: string;
  params?: unknown;
}

export interface RpcResponse {
  jsonrpc: string;
  id: unknown;
  result?: unknown;
  error?: RpcError | null;
}

export interface RpcError {
  code: number;
  message: string;
}

/** Server push after `events.subscribe`, or claims for a bridge. */
export type Notification =
  | { method: "event"; params: EventEnvelope }
  /** An agent row changed (or appeared). */
  | { method: "row"; params: AgentRow }
  /** The agent was removed. */
  | { method: "row_removed"; params: IdParams }
  /**
   * This agent's events after the `since` cursor no longer exist (logs
   * pruned): fetch `transcript.get` again. Later events still follow.
   */
  | { method: "resync"; params: IdParams }
  /**
   * The subscriber fell too far behind and this subscription ended:
   * subscribe again `since` the last cursor seen.
   */
  | { method: "lagged" }
  /**
   * Results for the bridge's own agent (M2-05), pushed only on a
   * connection whose `hello` was `bridge` with that `agentId`. The bridge
   * injects them into its Pi session, then calls `deliveries.ack`.
   */
  | { method: "deliveries.claim"; params: DeliveriesClaim }
  /**
   * Open descendant requests for an attached parent's bridge (M2-07).
   * The bridge acknowledges only after Pi processes the custom message.
   */
  | { method: "requests.claim"; params: RequestsClaim };

export interface IdParams {
  id: AgentId;
}

/** Params of the `deliveries.claim` push, in turn order. */
export interface DeliveriesClaim {
  deliveries: Delivery[];
}

/**
 * One settled worker turn on its way to the worker's parent (a `deliveries`
 * row). Rendered to the parent as
 * `<agent-result id="<workerName>" status turn="t<turn>">text</agent-result>`.
 * Delivery is at least once: a parent can see the same `id` and `turn` twice.
 */
export interface Delivery {
  id: DeliveryId;
  workerId: AgentId;
  workerName: string;
  /** The worker's parent; null for a human-dispatched worker. */
  parentId?: AgentId | null;
  turn: number;
  status: TurnStatus;
  /**
   * Capped at [`RESULT_TEXT_CAP`] bytes; `agents.result` with `full` has
   * the rest.
   */
  text: string;
  truncated: boolean;
  /** The harness's error message for an `error` or `rate_limited` turn. */
  error?: string | null;
  usage?: UsageSnapshot | null;
  settledAt: Timestamp;
}

/** A result-delivery row id assigned by demid (DESIGN §5 Result delivery). */
export type DeliveryId = string;

/** How a worker's turn settled; the `status` of an `<agent-result>` block. */
export type TurnStatus =
  /** The turn ended normally. */
  | "done"
  /** The turn ended with a harness or provider error. */
  | "error"
  /** The turn was interrupted on request (`agents.interrupt`, park, kill). */
  | "aborted"
  /** The agent stopped rate-limited (M2-13). */
  | "rate_limited"
  /** The harness process died mid-turn (lifecycle `interrupted`). */
  | "interrupted";

export interface SendParams {
  id: AgentId;
  text: string;
  mode?: SendMode;
  /**
   * Filled by demid from the connection's hello identity; a caller-supplied
   * value is ignored. Human clients without an agent identity are `human`.
   */
  origin?: Origin | null;
}

export type SendMode =
  | "steer"
  | "follow_up"
  /** Steer when busy, start a turn when idle. */
  | "auto";

/** What a `send` did. */
export type Disposition =
  /** Handed to the running harness. */
  | "sent"
  /**
   * The harness was relaunched first (it was parked, stopped or
   * interrupted).
   */
  | "relaunched"
  /** A relaunch and its prompt are durably waiting for capacity. */
  | "queued";

export interface StopParams {
  id: AgentId;
  mode: StopMode;
}

export type StopMode =
  /** End the harness process to free memory; the next send relaunches it. */
  | "park"
  /** Signal the process group; the agent stays stopped until resumed. */
  | "kill";

export interface RespondParams {
  requestId: RequestId;
  response: InteractionResponse;
}

export interface SubscribeParams {
  /** `None` subscribes to every agent, including ones spawned later. */
  ids?: AgentId[] | null;
  /**
   * Replay each agent's events after this cursor first (typically the
   * cursor `transcript.get` returned).
   */
  since?: { [key: string]: Cursor };
}

export interface SpawnResult {
  id: AgentId;
  name: string;
}

/**
 * `agents.interrupt`: the queued messages the interrupt cancelled, in the
 * order they would have run. Clients give them back to the owner.
 */
export interface InterruptResult {
  cleared: string[];
}

export interface TranscriptResult {
  entries: TranscriptEntry[];
  /** The last event folded into `entries`; subscribe `since` it. */
  cursor?: Cursor | null;
}

export interface TranscriptParams {
  id: AgentId;
  before?: TranscriptPosition | null;
  /** Latest 200 entries by default; 1..=1000. Results are chronological. */
  limit?: number | null;
}

/**
 * Exclusive boundary in a launch's reduced display transcript. Positions
 * remain stable while entries are appended; they are not event cursors.
 */
export interface TranscriptPosition {
  launch: number;
  index: number;
}

export interface TranscriptPage {
  entries: TranscriptEntry[];
  /** The last event folded into `entries`; subscribe `since` it. */
  cursor?: Cursor | null;
  /** Pass this as `before` for the preceding page. None means exhausted. */
  before?: TranscriptPosition | null;
  /** Missing/pruned launch logs encountered while looking for this page. */
  unavailableLaunches: number[];
}

export interface RemoveParams {
  id: AgentId;
  workspace?: RemoveWorkspace;
}

export type RemoveWorkspace =
  | "keep"
  /**
   * Explicitly forget and delete the Demi-owned workspace. Refused while
   * any other agent uses it, parked or ended ones included (they could
   * be resumed there). The owner checks/merges changes first.
   */
  | "forget";

export interface RemoveResult {
  workspaceId?: WorkspaceId | null;
  workspacePath?: string | null;
  /** The jj workspace name, for `jj workspace forget` when kept. */
  jjWorkspace?: string | null;
  /** The workspace is forgotten, by this removal or an earlier forget. */
  workspaceForgotten: boolean;
  /** The forgotten workspace was stale and its unsaved edits were kept. */
  keptEdits?: KeptEdits | null;
  /**
   * Unused since a cache delete failure fails the removal instead (the
   * agent is kept, so a retry finishes the cleanup). Kept for older
   * clients until the next protocol bump.
   */
  cacheWarning?: string | null;
}

/**
 * Edits a stale workspace held that jj had never recorded, kept by
 * `jj workspace update-stale` in a separate commit (M3-02).
 */
export interface KeptEdits {
  /** Short commit id (a change id may be divergent). */
  commit: string;
  /** The unsaved files: the commit's diff from the old working copy. */
  files: string[];
}

export interface AgentDetail {
  row: AgentRow;
  requests: InteractionRequest[];
}

export interface DaemonStatus {
  agents: number;
  running: number;
  pid: number;
  uptimeMs: number;
}

/** Identifies the agent whose isolated workspace is being inspected. */
export interface WorkspaceParams {
  id: AgentId;
}

/** Forgets a workspace, optionally deleting its Demi-created directory. */
export interface ForgetWorkspaceParams {
  id: AgentId;
  deleteDir?: boolean;
}

/** `requests.list`: open requests, all of them by default. */
export interface RequestsListParams {
  /** Only this agent's requests. */
  agentId?: AgentId | null;
  /**
   * With `agentId`, also its descendants' requests (a director's or
   * parent's `inbox`, M2-07).
   */
  subtree?: boolean;
}

/**
 * `agents.wait`: block until a covered worker has a pending result, or the
 * timeout passes. A result returned here is claimed and not pushed again.
 */
export interface WaitParams {
  /**
   * Workers to wait for; absent means the caller's descendants (or the
   * whole tree for a human caller).
   */
  ids?: AgentId[] | null;
  /** At most [`MAX_WAIT_MS`] (120000), which is also the default. */
  timeoutMs?: number | null;
}

/** `agents.wait` result; empty when the timeout passed with nothing settled. */
export interface WaitResult {
  deliveries: Delivery[];
  /**
   * The wait returned early because the owner's message is queued for the
   * caller; it arrives when this call returns. Respond, then wait again.
   */
  ownerMessage?: boolean;
}

/**
 * `agents.result`: the agent's last settled turn. Returns `AgentResult`, or
 * null when no turn has settled yet.
 */
export interface ResultParams {
  id: AgentId;
  /** The whole final text instead of the first [`RESULT_TEXT_CAP`] bytes. */
  full?: boolean;
}

export interface AgentResult {
  id: AgentId;
  name: string;
  /** The agent's settled turns, counted from 1. */
  turn: number;
  status: TurnStatus;
  /** The turn's final assistant text. */
  text: string;
  /** `text` was cut at [`RESULT_TEXT_CAP`] bytes. */
  truncated: boolean;
  /** The harness's error message for an `error` or `rate_limited` turn. */
  error?: string | null;
  usage?: UsageSnapshot | null;
  /** The harness session holding the full transcript. */
  session?: SessionRef | null;
  settledAt: Timestamp;
}

/**
 * Where the harness keeps the session. Harness session files are the truth;
 * Demi only records the reference and passes it on every launch.
 */
export type SessionRef =
  | { session_file: string; harness: "pi" }
  | { session_id: string; cwd: string; harness: "claude" }
  | {
    agent: string;
    session_id: string;
    cwd: string;
    harness: "acp";
  };

/**
 * `deliveries.ack`: the bridge handed these deliveries to Pi; demid marks
 * them delivered (M2-05).
 */
export interface DeliveryAckParams {
  ids: DeliveryId[];
}

/**
 * `mcp.catalog`: the servers a launch in `cwd` could select. Returns
 * `[McpCatalogEntry]`.
 */
export interface McpCatalogParams {
  cwd: string;
}

export interface McpCatalogEntry {
  name: string;
  transport: McpTransport;
  /**
   * The config file that defines it (`~/.pi/agent/mcp.json` or
   * `<cwd>/.mcp.json`; the project file wins).
   */
  source: string;
}

/** How a server is reached, as the owner's `mcp` extension classifies it. */
export type McpTransport =
  | "stdio"
  | "http"
  /** The definition has neither a command nor a URL. */
  | "invalid";

export interface AgentCommand {
  /**
   * Pi's invocation name, without the leading `/`; duplicate names retain
   * the exact `name:1`, `name:2` spelling returned by `get_commands`.
   */
  name: string;
  description?: string | null;
  source: CommandSource;
  action: CommandAction;
}

/** Where a `/` command comes from. */
export type CommandSource =
  /** Registered by a harness extension (Pi `registerCommand`). */
  | "extension"
  /** A prompt template. */
  | "prompt"
  /** A skill (`skill:<name>`). */
  | "skill"
  /** A harness built-in that Demi runs itself (`/compact`, `/model`, ...). */
  | "builtin";

/** What the Demi input should do when a command is submitted. */
export type CommandAction =
  | "compact"
  | "model"
  | "thinking"
  | "name"
  | "session"
  | "export"
  | "copy"
  /** Send the original slash prompt to the harness (extension, skill, template). */
  | "prompt"
  /** Requires the harness's own interactive screen. */
  | "attach_only";

/** `agents.control` actions which are safe to drive through Pi RPC. */
export type AgentControl =
  | { kind: "session_stats" }
  | { kind: "get_session_name" }
  | { kind: "set_session_name"; data: { name: string } }
  | { kind: "export_html"; data: { output_path?: string | null } }
  | { kind: "copy_assistant_text" };

export interface AgentControlParams {
  id: AgentId;
  action: AgentControl;
}

/** A typed result from one of the RPC-backed Pi input commands. */
export type AgentControlResult =
  | { kind: "session_stats"; data: SessionStats }
  | { kind: "session_name"; data: { name?: string | null } }
  | { kind: "exported"; data: { path: string } }
  | { kind: "assistant_text"; data: { text?: string | null } };

export interface SessionStats {
  sessionFile?: string | null;
  sessionId?: string | null;
  userMessages?: number | null;
  assistantMessages?: number | null;
  totalMessages?: number | null;
  toolCalls?: number | null;
  toolResults?: number | null;
  tokens?: SessionTokens | null;
  cost?: number | null;
  contextUsage?: SessionContext | null;
}

/** Normalized session token totals from Pi's `get_session_stats` response. */
export interface SessionTokens {
  input?: number | null;
  output?: number | null;
  cacheRead?: number | null;
  cacheWrite?: number | null;
  total?: number | null;
}

export interface SessionContext {
  tokens?: number | null;
  contextWindow?: number | null;
  percent?: number | null;
}

/** `agents.compact`: ask the harness to compact the session now. */
export interface CompactParams {
  id: AgentId;
  /** Extra instructions for the summary. */
  instructions?: string | null;
}

export interface CompactResult {
  tokensBefore?: number | null;
  estimatedTokensAfter?: number | null;
}

/**
 * `agents.configure`: switch the running session's model and/or thinking
 * level. Absent fields are left alone.
 */
export interface ConfigureParams {
  id: AgentId;
  /** `provider/id`. */
  model?: string | null;
  thinking?: string | null;
}

/**
 * The session's model and thinking level after `agents.configure` (the
 * harness may clamp the level to the model).
 */
export interface ConfigureResult {
  model?: string | null;
  thinking?: string | null;
}

/** `agents.models` result: what `agents.configure` can pick from. */
export interface ModelsResult {
  models: ModelInfo[];
  /** Thinking levels the current model accepts. */
  thinkingLevels: string[];
  /** Current model, if Pi has one selected. */
  currentModel?: string | null;
  thinking?: string | null;
}

export interface ModelInfo {
  provider: string;
  id: string;
  name?: string | null;
  /** Supports thinking levels. */
  reasoning: boolean;
  contextWindow?: number | null;
}

/** An empty parameter or success object (`{}`), never JSON null. */
export interface Empty { [key: string]: never }

/**
 * `workspaces.forget` success. Nullable fields are always emitted, including
 * when no edits or cache warning were found (protocol 4).
 */
export interface ForgetWorkspaceResult {
  path: string;
  directoryDeleted: boolean;
  keptEdits?: KeptEdits | null;
  cacheWarning?: string | null;
}

/** Served daemon methods (connection-scoped and ordinary). */
export const method = {
  HELLO: "hello",
  TUI_PRESENCE: "tui.presence",
  DAEMON_STATUS: "daemon.status",
  DAEMON_SHUTDOWN: "daemon.shutdown",
  DIRECTOR_ENSURE: "director.ensure",
  DIRECTOR_NEW: "director.new",
  AGENTS_LIST: "agents.list",
  AGENTS_GET: "agents.get",
  AGENTS_SPAWN: "agents.spawn",
  AGENTS_SEND: "agents.send",
  AGENTS_RESULT: "agents.result",
  AGENTS_WAIT: "agents.wait",
  AGENTS_COMMANDS: "agents.commands",
  AGENTS_COMPACT: "agents.compact",
  AGENTS_CONFIGURE: "agents.configure",
  AGENTS_MODELS: "agents.models",
  AGENTS_CONTROL: "agents.control",
  AGENTS_INTERRUPT: "agents.interrupt",
  AGENTS_DEQUEUE: "agents.dequeue",
  AGENTS_STOP: "agents.stop",
  AGENTS_REMOVE: "agents.remove",
  AGENTS_RESUME: "agents.resume",
  WORKSPACES_DIFF: "workspaces.diff",
  WORKSPACES_FORGET: "workspaces.forget",
  ATTACH_BEGIN: "attach.begin",
  ATTACH_END: "attach.end",
  ATTACH_RELEASE: "attach.release",
  ATTACH_STATUS: "attach.status",
  TRANSCRIPT_GET: "transcript.get",
  EVENTS_SUBSCRIBE: "events.subscribe",
  REQUESTS_LIST: "requests.list",
  REQUESTS_RESPOND: "requests.respond",
  REQUESTS_ACK: "requests.ack",
  DELIVERIES_ACK: "deliveries.ack",
  MCP_CATALOG: "mcp.catalog",
} as const;

/** Shared tolerant-reader types; result fields are not serialization-exact. */
export interface Methods {
  "hello": { params: Hello; result: DaemonInfo };
  "tui.presence": { params: TuiPresenceParams; result: Empty };
  "daemon.status": { params: Empty; result: DaemonStatus };
  "daemon.shutdown": { params: Empty; result: Empty };
  "director.ensure": { params: Empty; result: SpawnResult };
  "director.new": { params: Empty; result: SpawnResult };
  "agents.list": { params: Empty; result: AgentRow[] };
  "agents.get": { params: IdParams; result: AgentDetail };
  "agents.spawn": { params: SpawnSpec; result: SpawnResult };
  "agents.send": { params: SendParams; result: Disposition };
  "agents.result": { params: ResultParams; result: AgentResult | null };
  "agents.wait": { params: WaitParams; result: WaitResult };
  "agents.commands": { params: IdParams; result: AgentCommand[] };
  "agents.compact": { params: CompactParams; result: CompactResult };
  "agents.configure": { params: ConfigureParams; result: ConfigureResult };
  "agents.models": { params: IdParams; result: ModelsResult };
  "agents.control": { params: AgentControlParams; result: AgentControlResult };
  "agents.interrupt": { params: IdParams; result: InterruptResult };
  "agents.dequeue": { params: IdParams; result: InterruptResult };
  "agents.stop": { params: StopParams; result: Empty };
  "agents.remove": { params: RemoveParams; result: RemoveResult };
  "agents.resume": { params: IdParams; result: Empty };
  "workspaces.diff": { params: WorkspaceParams; result: string };
  "workspaces.forget": { params: ForgetWorkspaceParams; result: ForgetWorkspaceResult };
  "attach.begin": { params: AttachBeginParams; result: AttachResult };
  "attach.end": { params: AttachEndParams; result: AttachStatus };
  "attach.release": { params: IdParams; result: AttachStatus };
  "attach.status": { params: IdParams; result: AttachStatus | null };
  "transcript.get": { params: TranscriptParams; result: TranscriptPage };
  "events.subscribe": { params: SubscribeParams; result: Empty };
  "requests.list": { params: RequestsListParams; result: InteractionRequest[] };
  "requests.respond": { params: RespondParams; result: Empty };
  "requests.ack": { params: RequestsAckParams; result: Empty };
  "deliveries.ack": { params: DeliveryAckParams; result: Empty };
  "mcp.catalog": { params: McpCatalogParams; result: McpCatalogEntry[] };
}

export type Method = keyof Methods;
export type MethodParams<M extends Method> = Methods[M]["params"];
export type MethodResult<M extends Method> = Methods[M]["result"];

// A union of complete call tuples keeps method and params correlated,
// even for explicit generics or union-valued method variables.
export type CallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>] : [params: MethodParams<M>];
export type IsolatedCallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>, signal?: AbortSignal]
  : [params: MethodParams<M>, signal?: AbortSignal];
export type CallArgs = {
  [M in Method]: [method: M, ...params: CallParams<M>]
}[Method];
export type IsolatedCallArgs = {
  [M in Method]: [method: M, ...params: IsolatedCallParams<M>]
}[Method];

/** Notification discriminants from the Rust Notification union. */
export const notification = {
  EVENT: "event",
  ROW: "row",
  ROW_REMOVED: "row_removed",
  RESYNC: "resync",
  LAGGED: "lagged",
  DELIVERIES_CLAIM: "deliveries.claim",
  REQUESTS_CLAIM: "requests.claim",
} as const;
