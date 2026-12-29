// Generated from schema/demi-protocol.schema.json by demi-protocol's `ts`
// module. Do not edit; regenerate with
// `DEMI_UPDATE_SCHEMA=1 cargo test -p demi-protocol --features codegen`.

export const PROTOCOL_VERSION = 10;
/** Wait default and ceiling, in milliseconds. */
export const MAX_WAIT_MS = 120000;
/** Read-only Send readiness wait default and ceiling, in milliseconds. */
export const DEFAULT_SEND_READY_MS = 5000;
export const MAX_SEND_READY_MS = 10000;
/** Definite refusal at the live agent Send compaction gate. */
export const SEND_BLOCKED_BY_COMPACTION = 9;
/** Result display cap, in UTF-8 bytes (not characters). */
export const RESULT_TEXT_CAP = 16384;

/** Server push on a subscription or a live bridge connection. */
export type Notification =
  /**
   * The subscriber fell too far behind and this subscription ended:
   * subscribe again `since` the last cursor seen.
   */
  | {
    method: "lagged";
  }
  /**
   * A typed delivery or request reservation for the bridge's own agent,
   * pushed only to its live identity-bound bridge connection.
   */
  | {
    method: "bridge.claim";
    params: BridgeClaim;
  }
  /** Read the live Pi scope on this bridge connection, without changing it. */
  | {
    method: "bridge.modelScope";
    params: ModelScopeQuery;
  }
  | {
    method: "bridge.panel";
    params: BridgePanelCall;
  };

/** A ULID assigned by demid; stable for the agent's whole life. */
export type AgentId = string;

/** Milliseconds since the Unix epoch. */
export type Timestamp = number;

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
  | {
    type: "text";
  } & TextContent
  /**
   * Images for visual context or analysis.
   *
   * Requires the `image` prompt capability when included in prompts.
   */
  | {
    type: "image";
  } & ImageContent
  /**
   * Audio data for transcription or analysis.
   *
   * Requires the `audio` prompt capability when included in prompts.
   */
  | {
    type: "audio";
  } & AudioContent
  /**
   * References to resources that the agent can access.
   *
   * All agents MUST support resource links in prompts.
   */
  | {
    type: "resource_link";
  } & ResourceLink
  /**
   * Complete resource contents embedded directly in the message.
   *
   * Preferred for including context as it avoids extra round-trips.
   *
   * Requires the `embeddedContext` prompt capability when included in prompts.
   */
  | {
    type: "resource";
  } & EmbeddedResource;

/** Optional annotations for the client. The client can use annotations to inform how objects are used or displayed */
export interface Annotations {
  /** Intended recipients for this content, such as the user or assistant. */
  audience?: Role[] | null;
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
export type Role =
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
  | {
    type: "content";
  } & Content
  /** File modification shown as a diff. */
  | {
    type: "diff";
  } & Diff
  /**
   * Embed a terminal created with `terminal/create` by its id.
   *
   * The terminal must be added before calling `terminal/release`.
   *
   * See protocol docs: [Terminal](https://agentclientprotocol.com/protocol/terminals)
   */
  | {
    type: "terminal";
  } & Terminal;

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

/** Turn-level state, derived from harness events. */
export type RunStatus = "starting" | "idle" | "thinking" | "tool" | "waiting_input" | "compacting" | "retrying" | "rate_limited" | "error";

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
}

/** Where an extension widget sits relative to the input. */
export type WidgetPlacement = "above_editor" | "below_editor";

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

/** Who sent a user message. */
export type Origin =
  | "human" | "director"
  /** A Demi-managed worker agent. */
  | "agent"
  /** Demi itself, e.g. the resume message. */
  | "demi"
  /** A turn the harness started on its own (Claude background-task completion). */
  | "harness";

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
  | {
    kind: "permission";
    request: RequestPermissionRequest;
  }
  | {
    kind: "elicitation";
    request: CreateElicitationRequest;
  };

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
} & (
  /** Form-based elicitation where the client renders a form from the provided schema. */
  | {
    mode: "form";
  } & ElicitationFormMode
  /** URL-based elicitation where the client directs the user to a URL. */
  | {
    mode: "url";
  } & ElicitationUrlMode
  /**
   * Custom or future elicitation mode.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Unknown values that do not begin with `_` are reserved for
   * future ACP variants.
   *
   * Clients that do not understand this mode should preserve the raw payload
   * when storing, replaying, proxying, or forwarding elicitation requests.
   * They MUST NOT render it as a known elicitation mode.
   */
  | {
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
export type ElicitationSchemaType =
  /** Object schema type. */
  | "object";

/**
 * Property schema for elicitation form fields.
 *
 * Each variant corresponds to a JSON Schema `"type"` value.
 * Single-select enums use the `String` variant with `enum` or `oneOf` set.
 * Multi-select enums use the `Array` variant.
 */
export type ElicitationPropertySchema =
  /** String property (or single-select enum when `enum`/`oneOf` is set). */
  | {
    type: "string";
  } & StringPropertySchema
  /** Number (floating-point) property. */
  | {
    type: "number";
  } & NumberPropertySchema
  /** Integer property. */
  | {
    type: "integer";
  } & IntegerPropertySchema
  /** Boolean property. */
  | {
    type: "boolean";
  } & BooleanPropertySchema
  /** Multi-select array property. */
  | {
    type: "array";
  } & MultiSelectPropertySchema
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
  | {
    type: "string";
  } & StringMultiSelectItems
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
} & (
  /** Tied to a session, optionally to a specific tool call within that session. */
  | ElicitationSessionScope
  /**
   * Tied to a specific JSON-RPC request outside of a session
   * (e.g., during auth/configuration phases before any session is started).
   */
  | ElicitationRequestScope);

/** Unique identifier for an elicitation. */
export type ElicitationId = string;

/** URL-based elicitation mode where the client directs the user to a URL. */
export type ElicitationUrlMode = {
  /** The unique identifier for this elicitation. */
  elicitationId: ElicitationId;
  /** The URL to direct the user to. */
  url: string;
} & (
  /** Tied to a session, optionally to a specific tool call within that session. */
  | ElicitationSessionScope
  /**
   * Tied to a specific JSON-RPC request outside of a session
   * (e.g., during auth/configuration phases before any session is started).
   */
  | ElicitationRequestScope);

/** One row of the agent tree. */
export interface AgentRow {
  id: AgentId;
  /** Owner-only current conversation fence on a director. */
  conversation?: Conversation | null;
  name: string;
  role: Role2;
  parentId?: AgentId | null;
  /** Current branch coordination, present only for a verified project. */
  projectAuthority?: ProjectAuthority | null;
  /**
   * Present only for lightweight leads. This is a rename fence, not the
   * branch's coordination epoch or an authority grant.
   */
  lightweightNameRevision?: number | null;
  /**
   * Owner view of the immutable canonical source on a bound lightweight
   * lead. Historical intent, not current verification or a workspace.
   */
  projectRepository?: string | null;
  depth: number;
  harness: HarnessId;
  model?: string | null;
  /** Thinking level the next launch passes (dispatch, or the last accepted configure). */
  thinking?: string | null;
  cwd: string;
  workspaceId?: WorkspaceId | null;
  /** Agent whose isolated dispatch created this workspace, not the last user. */
  workspaceCreator?: AgentId | null;
  /** Original project lead whose handoff accounts for this workspace. */
  workspaceProjectLead?: AgentId | null;
  /** Dispatch-time base commit used for the live workspace diff. */
  workspaceBase?: string | null;
  lifecycle: Lifecycle;
  status: RunStatus;
  /**
   * Owner-only metadata for the latest recorded settlement, of any status.
   * Not proof of task completion, delivery, or workspace integration.
   */
  lastSettledTurn?: SettledTurnSummary | null;
  /** Owner Inbox only. Not counted in the agent's open harness requests. */
  blockedHandoff?: BlockedHandoff | null;
  /**
   * Owner-only headless launch eligible for terminal file transfer.
   * Missing or zero must never arm a file drop or clipboard image read.
   */
  attachmentWriter?: number | null;
  usage?: UsageSnapshot | null;
  openRequests: number;
  lastActivity?: LastActivity | null;
  diffstat?: Diffstat | null;
  /** The jj workspace name of the agent's Demi workspace (`demi-scout`). */
  jjWorkspace?: string | null;
  /**
   * The workspace's working copy is stale: its commit was rewritten from
   * another workspace. Reconcile it there before retrying.
   */
  workspaceStale?: boolean;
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
  /**
   * Owner-only fence for a recoverable batch on a dormant lightweight lead.
   * Not an authority grant or a receipt.
   */
  heldRecovery?: string | null;
  /**
   * Owner-only handle for explicitly checking the latest committed recovery
   * after reconnect. Contains no text and is not a current authority grant.
   */
  lastHeldRecovery?: ProjectRecoverHeldParams | null;
}

/**
 * An owner confirmation binds to the current conversation, writer and
 * settled turn. The generation changes only on a committed rotation.
 */
export interface Conversation {
  generation: number;
  firstLaunch: number;
  launch: number;
  turn: number;
}

export type Role2 =
  | "worker"
  /** A top-level director, with its own conversation and descendants. */
  | "director";

export interface ProjectAuthority {
  leadId: AgentId;
  directorId: AgentId;
  revision: number;
  handler: ProjectHandler;
}

export type ProjectHandler = "director" | "owner";

export type HarnessId =
  | "pi" | "claude"
  /** An ACP agent, by its configured name (later milestone). */
  | {
    acp: string;
  };

/** A workspace row id. */
export type WorkspaceId = string;

/** Process-level state, owned by demid. */
export type Lifecycle =
  | {
    state: "queued";
  }
  | {
    state: "starting";
  }
  | {
    state: "running";
  }
  /**
   * The harness process exited to free memory; the next send relaunches it.
   * `auto` records why an idle worker was parked; absent for manual parks.
   */
  | {
    auto?: AutoPark | null;
    state: "parked";
  }
  | {
    state: "stopped";
  } & StopReason
  /** The owner holds the attach lease; demid does not hold the session. */
  | {
    state: "attached";
  }
  | {
    state: "exited";
  }
  /**
   * The harness crashed (non-zero exit or signal) or its shim died;
   * resumes only on request, never automatically. `reason` gives the exit
   * code or signal and the tail of the harness's stderr.
   */
  | {
    reason?: string | null;
    state: "interrupted";
  }
  | {
    message: string;
    state: "failed";
  };

/** Persisted reason and timestamp for an automatic idle park. */
export interface AutoPark {
  idleMinutes: number;
  at: Timestamp;
}

/** Why an agent was stopped (not parked for memory, not crashed). */
export type StopReason =
  /** Owner decision: rate-limited agents stop; they are never queued or switched. */
  | {
    resetsAt?: Timestamp | null;
    reason: "rate_limited";
  }
  | {
    reason: "user";
  };

/** A historical turn settlement for this row's producer, not current activity. */
export interface SettledTurnSummary {
  /** The agent's settled turns, counted from 1. */
  turn: number;
  status: TurnStatus;
  /** Absent for legacy results and runs without verified report evidence. */
  reportOutcome?: ReportOutcome | null;
}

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

/**
 * A verified disposition of one eligible project lead reply. Only `Complete`
 * supplies positive completion evidence. Never infer one from idle or Done.
 */
export type ReportOutcome = "complete" | "chat" | "blocked" | "missing";

/** A settled lead report, never an open harness interaction. */
export interface BlockedHandoff {
  target: HandoffTarget;
  body: string;
  truncated: boolean;
  /**
   * The original result was withheld from the director. Returning the
   * branch to delegated handling does not change that audience.
   */
  private: boolean;
}

/**
 * Exact settlement and current coordination reviewed in the owner's Inbox.
 * A change of handler invalidates a pending gesture, not the underlying report.
 */
export interface HandoffTarget {
  authority: ProjectAuthority;
  deliveryId: DeliveryId;
  turn: number;
}

/** Stable identity of one settled turn (agent/launch/sequence), not a delivery attempt or claim token. */
export type DeliveryId = string;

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

/**
 * Take only the exact recoverable dormant batch advertised on this owner row.
 * Never clears a live harness queue or starts a launch. The same identity
 * reads its historical receipt without mutating anything. Missing status
 * does not prove recovery was refused or that a retry would be safe.
 */
export interface ProjectRecoverHeldParams {
  id: AgentId;
  authority: AuthorityFence;
  expectedHeldRecovery: string;
}

export interface AuthorityFence {
  leadId: AgentId;
  revision: number;
}

export interface IdParams {
  id: AgentId;
}

/**
 * The one bridge notification envelope. `text` is rendered by Rust from the
 * typed reservation and `token` is scoped to the live bridge connection.
 */
export interface BridgeClaim {
  kind: BridgeClaimKind;
  token: string;
  text: string;
}

/** The kind of typed reservation sent in a bridge claim. */
export type BridgeClaimKind = "deliveries" | "requests" | "handback" | "owner_decision";

export interface ModelScopeQuery {
  token: string;
}

export interface BridgePanelCall {
  token: string;
  launch: number;
  op: PanelOp;
  /** Supplied only with Apply: independent of the lifetime of the view. */
  job?: string | null;
}

export type PanelOp =
  | {
    kind: "catalog";
  }
  | {
    route: string;
    kind: "open";
  }
  | {
    instance: string;
    kind: "read";
  }
  | {
    instance: string;
    rev: number;
    actionRef: string;
    kind: "prepare";
  }
  | {
    instance: string;
    plan: string;
    kind: "apply";
  }
  | {
    instance: string;
    job: string;
    kind: "cancelJob";
  }
  | {
    instance: string;
    kind: "close";
  };

/** The first call on every connection. */
export interface Hello {
  client: ClientKind;
  protocolVersion: number;
  /** Opt-in launch fence, present only in a panel-capable headless bridge. */
  panelLaunch?: number | null;
  /** This bridge decodes typed project coordination claims. */
  bridgeCoordination?: boolean;
  /**
   * The calling agent (`DEMI_AGENT_ID`), sent by the bridge, `demi mcp`,
   * or an inherited `demi` CLI so demid can attribute calls.
   * Absent for human clients without a Demi agent environment.
   */
  agentId?: AgentId | null;
  /**
   * Legacy TUI field, accepted for wire compatibility only. Modern clients
   * never send it and demid does not use or store it.
   */
  desktopEnvironment?: DesktopEnvironment | null;
}

export type ClientKind =
  | "tui" | "cli"
  /**
   * Modern TUI, recognized before registration. Older daemons must reject
   * this kind instead of registering it for native desktop delivery.
   */
  | "terminal_tui"
  /** `demi-bridge` inside a Pi process Demi launched (M2-03). */
  | "bridge"
  /** `demi mcp` serving a Claude director (M4). */
  | "mcp";

/** Legacy desktop notifier environment; ignored by current daemons. */
export interface DesktopEnvironment {
  dbusSessionBusAddress?: string | null;
  display?: string | null;
  waylandDisplay?: string | null;
  xdgRuntimeDir?: string | null;
}

export interface DaemonInfo {
  daemonVersion: string;
  protocolVersion: number;
  capabilities?: string[];
  notificationSettings?: NotificationSettings;
}

/** Notification channels controlled by `[notify]`. */
export interface NotificationSettings {
  desktop?: boolean;
  bell?: boolean;
}

/** An empty parameter or success object (`{}`), never JSON null. */
export interface Empty { [key: string]: never }

export interface SpawnResult {
  id: AgentId;
  name: string;
}

/**
 * Start a separate, named director root. The optional task initializes the
 * new conversation; it is not a subscription or a parent relationship.
 */
export interface DirectorCreateParams {
  name: string;
  task?: string | null;
  /** Owner-only selection keys returned by `director.repos`. */
  repoKeys?: string[];
}

/**
 * No agent or path parameter: the director is the bridge caller
 * in Demi's local coordination protocol, not a model-selected target.
 */
export interface PriorSessionsParams {
  /** Exclusive boundary from the previous page. */
  before?: number | null;
}

export interface PriorSessions {
  /** Newest first. The daemon never reads the files to answer this request. */
  paths: string[];
  before?: number | null;
}

export interface AgentResult {
  /**
   * The final live assistant message in this agent's normalized transcript.
   * Absent on older or uncorrelated turns. Never match by text alone.
   */
  sourceMessageId?: string | null;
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
  /**
   * The owner (a human client) prompted or steered this turn: an excerpt
   * of their latest message in it ([`owner_prompt_excerpt`]). Absent for a
   * turn only agents and Demi prompted, or one typed inside an attached Pi.
   */
  ownerPrompt?: string | null;
  settledAt: Timestamp;
}

/**
 * Where the harness keeps the session. Harness session files are the truth;
 * Demi only records the reference and passes it on every launch.
 */
export type SessionRef =
  | {
    session_file: string;
    harness: "pi";
  }
  | {
    session_id: string;
    cwd: string;
    harness: "claude";
  }
  | {
    agent: string;
    session_id: string;
    cwd: string;
    harness: "acp";
  };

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

export interface AgentDetail {
  row: AgentRow;
  requests: InteractionRequest[];
}

/**
 * `agents.resolve`: an agent by exact name, else by a unique id prefix
 * (case-insensitive). Names are unique; a prefix matching several agents is
 * refused.
 */
export interface ResolveParams {
  agent: string;
}

export interface SpawnSpec {
  /** `None` starts an idle agent (e.g. the director). */
  task?: string | null;
  name?: string | null;
  role: Role2;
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

export type WorkspaceReq =
  /** An independent linked jj workspace; `base` defaults to `trunk()` or the parent snapshot. */
  | {
    base?: string | null;
    kind: "isolated";
  }
  /** Share the caller's managed workspace, or use an unmanaged checkout if allowed. */
  | {
    kind: "shared";
  }
  | {
    workspace_id: WorkspaceId;
    kind: "join";
  };

/**
 * MCP server selection. Resolution: dispatch, then the
 * caller's selection, then config, then `Inherit` (owner, default J).
 */
export type McpSel =
  | {
    kind: "names";
    names: string[];
  }
  | {
    kind: "inherit";
  }
  | {
    kind: "none";
  };

export interface Limits {
  maxTurns?: number | null;
  budgetUsd?: number | null;
}

/** Existing Send and Respond wire params with an optional owner review fence. */
export interface AuthorityParams {
  id: AgentId;
  /** Optional owner-draft fence, checked by the actor after prior mailbox commands. */
  conversationGeneration?: number | null;
  text: string;
  mode?: SendMode;
  /**
   * Filled by demid from the connection's hello identity; a caller-supplied
   * value is ignored. Human clients without an agent identity are `human`.
   */
  origin?: Origin | null;
  authority?: AuthorityFence | null;
}

export type SendMode =
  | "steer" | "follow_up"
  /** Steer when busy, start a turn when idle. */
  | "auto";

/** Observe one exact identity-bound Send target. Carries no message. */
export interface SendReadyParams {
  id: AgentId;
  timeoutMs?: number | null;
}

/** Advisory only; not a reservation or evidence of a previous Send's outcome. */
export type SendReadiness = "ready" | "timed_out" | "unavailable";

/**
 * Read-only guidance for one exact visible descendant. This snapshot does
 * not confirm integration, reserve authority, or promise removal will pass.
 */
export interface CleanupPlan {
  agentId: AgentId;
  workspace: CleanupWorkspace;
  next: CleanupNext;
}

export type CleanupWorkspace = "unmanaged" | "joined" | "created" | "unknown";

/**
 * The first observed concern or the applicable removal shape if none was
 * observed. Blockers are coarse: no unrelated agent or workspace details.
 */
export type CleanupNext = "projectHold" | "settleWriter" | "removeChildren" | "askLeadOrOwner" | "reviewWorkspace" | "refresh" | "removeKeep" | "preserveThenRemoveForget";

/**
 * `agents.result`: the agent's last settled turn. Returns `AgentResult`, or
 * null when no turn has settled yet.
 */
export interface ResultParams {
  id: AgentId;
  /** The whole final text instead of the first [`RESULT_TEXT_CAP`] bytes. */
  full?: boolean;
}

/**
 * `agents.wait`: block for covered results, a queued steer, or timeout.
 * A result returned here is claimed and not pushed again.
 */
export interface WaitParams {
  /**
   * Workers to wait for; absent means the caller's descendants (or the
   * whole tree for a human caller).
   */
  ids?: AgentId[] | null;
  /** At most [`MAX_WAIT_MS`] (120000), which is also the default. */
  timeoutMs?: number | null;
  /**
   * Also return for a queued steer from another Demi agent. Ignored for
   * owner callers. Result filters do not restrict who can wake this wait.
   */
  wakeOnSteer?: boolean;
}

/** `agents.wait` result; deliveries can be empty on a steer or timeout. */
export interface WaitResult {
  deliveries: Delivery[];
  /** The results rendered as `<agent-result>` envelopes by demi-protocol. */
  renderedResults: string;
  /**
   * The wait returned early because the owner's message is queued for the
   * caller; it arrives when this call returns. Respond, then wait again.
   */
  ownerMessage?: boolean;
  /**
   * A steer from another Demi agent is queued for the caller. This is not
   * confirmation of delivery. An owner steer takes priority over this flag.
   */
  agentMessage?: boolean;
  /**
   * Display-only evidence that the claim came from one live direct project
   * lead, or one exact nested child settlement on its frozen direct edge.
   * For a nested result, `rootId` is the parent worker and `leadId` the child.
   * Absent for steer returns, mixed claims and legacy rows.
   */
  projectResult?: ProjectResultProvenance | null;
}

/**
 * One settled turn projected with its current route. Rendered to the parent as
 * `<agent-result id="<workerId>" name="<workerName>" turn="<turn>" status="<status>">`,
 * plus `prompted_by="owner" prompt="<excerpt>"` for an owner-prompted turn,
 * then the text on its own lines and `</agent-result>`.
 * Delivery is at least once: a parent can see the same `id` and `turn` twice.
 */
export interface Delivery {
  id: DeliveryId;
  workerId: AgentId;
  workerName: string;
  /** Current destination; null for a turn available only to the owner. */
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
  /**
   * The owner (a human client) prompted or steered this turn: an excerpt
   * of their latest message in it ([`owner_prompt_excerpt`]). Absent for a
   * turn only agents and Demi prompted, or one typed inside an attached Pi.
   */
  ownerPrompt?: string | null;
  settledAt: Timestamp;
}

/**
 * Display-only source of a normalized result batch, not proof its parent or
 * the owner has read it. For a direct lead result, `root_id` is the director
 * and `lead_id` the lead. For one exact nested child result, those existing
 * wire names denote the immediate parent worker and child respectively.
 * Absent unless the entire batch belongs to the verified lane.
 */
export interface ProjectResultProvenance {
  rootId: AgentId;
  leadId: AgentId;
}

export interface ModelInfo {
  provider: string;
  id: string;
  name?: string | null;
}

/** The live target session's resolved model scope, not its available catalogue. */
export interface ScopedModels {
  models: ModelInfo[];
  currentModel?: string | null;
}

export interface StopParams {
  id: AgentId;
  mode: StopMode;
  /** Conversation observed by the owner, checked in actor mailbox order. */
  conversationGeneration?: number | null;
}

export type StopMode =
  /** End the harness process to free memory; the next send relaunches it. */
  | "park"
  /** Signal the process group; the agent stays stopped until resumed. */
  | "kill";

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
  | "forget"
  /**
   * `Forget` under the same checks, but the directory and its cache stay
   * (the TUI's forget-and-keep choice).
   */
  | "forget_keep_dir";

export interface RemoveResult {
  workspaceId?: WorkspaceId | null;
  workspacePath?: string | null;
  /** The jj workspace name, for `jj workspace forget` when kept. */
  jjWorkspace?: string | null;
  /** The workspace is forgotten, by this removal or an earlier forget. */
  workspaceForgotten: boolean;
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

/** Existing Send and Respond wire params with an optional owner review fence. */
export interface AuthorityParams2 {
  requestId: RequestId;
  response: InteractionResponse;
  authority?: AuthorityFence | null;
}

export type InteractionResponse =
  | {
    kind: "permission";
    response: RequestPermissionResponse;
  }
  | {
    kind: "elicitation";
    response: CreateElicitationResponse;
  };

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
  | {
    outcome: "cancelled";
  }
  /** The user selected one of the provided options. */
  | {
    outcome: "selected";
  } & SelectedPermissionOutcome;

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
} & (
  /** The user accepted and provided content. */
  | {
    action: "accept";
  } & ElicitationAcceptAction
  /** The user declined the elicitation. */
  | {
    action: "decline";
  }
  /** The elicitation was cancelled. */
  | {
    action: "cancel";
  }
  /**
   * Custom or future elicitation action.
   *
   * Values beginning with `_` are reserved for implementation-specific
   * extensions. Unknown values that do not begin with `_` are reserved for
   * future ACP variants.
   *
   * Agents that do not understand this action should preserve the raw
   * payload when storing, replaying, proxying, or forwarding elicitation
   * responses. They MUST NOT treat it as a known elicitation action.
   */
  | {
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
  /** Number value accepted in elicitation response content. */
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

export type PanelReply =
  | {
    routes: PanelRoute[];
    kind: "catalog";
  }
  | {
    view: PanelView;
    kind: "view";
  }
  | {
    prepared: PanelPrepared;
    kind: "prepared";
  }
  | {
    job: PanelJob;
    kind: "job";
  }
  | {
    kind: "closed";
  }
  | {
    reason: PanelRefusal;
    kind: "refused";
  };

export interface PanelRoute {
  invocation: string;
  /** None if a previously discovered target route is no longer live. */
  route?: string | null;
}

export interface PanelView {
  instance: string;
  rev: number;
  title: string;
  summary?: string | null;
  rows: PanelRow[];
  actions: PanelAction[];
  job?: PanelJob | null;
}

export interface PanelRow {
  id: string;
  group?: string | null;
  label: string;
  state?: string | null;
  details: PanelDetail[];
  actions: PanelAction[];
}

export interface PanelDetail {
  label: string;
  value: string;
}

export interface PanelAction {
  actionRef: string;
  label: string;
  disabledReason?: string | null;
  /** One explicitly opted-in primary row toggle, invoked with Space. */
  direct?: boolean;
  /** Optional uppercase shortcut for this row or the entire panel. Panel-wide keys cannot shadow any row key. */
  key?: string;
}

export interface PanelJob {
  job: string;
  phase: PanelPhase;
  canCancel: boolean;
}

export type PanelPhase = "pending" | "working" | "waitingForBrowser" | "succeeded" | "noChange" | "partial" | "failed" | "unknown" | "cancelled";

export interface PanelPrepared {
  instance: string;
  rev: number;
  plan: string;
  review: PanelReview;
}

export interface PanelReview {
  change: string;
  location: string;
}

export type PanelRefusal = "unavailable" | "stale" | "invalid" | "busy" | "unsupported" | "unknown";

export interface BridgePanelReply {
  token: string;
  reply: PanelReply;
}

export interface BridgePanelSettle {
  job: string;
  phase: PanelPhase;
}

/** `bridge.ack`: accept exactly one claim held by this connection. */
export interface BridgeAckParams {
  token: string;
}

export interface ModelScopeReply {
  token: string;
  /** Missing when the installed Pi API cannot report scoped models. */
  scope?: ScopedModels | null;
}

/** The requesting headless bridge can only inspect its own current launch. */
export interface ReportCheckParams {
  launch: number;
}

/**
 * Advisory pre-settlement check. Not a completion receipt or permission to
 * resume work. The writer rechecks the branch when it records the result.
 */
export interface ReportCheck {
  authority: ProjectAuthority;
  eligible: boolean;
}

/** `boards.threads`: a creation-ordered thread list for one parent node. */
export interface BoardThreadsParams {
  parentId: AgentId;
  /** Opaque continuation cursor bound to this method and parent. */
  after?: string | null;
  /** Defaults to 20; valid values are 1 through 50. */
  limit?: number | null;
}

/**
 * A keyset-paged result. `next` is present as a key whose value is null when
 * there is no following page.
 */
export interface BoardPage {
  items: BoardThreadSummary[];
  next?: string | null;
}

/** Summary of a thread, ordered by immutable creation order in list results. */
export interface BoardThreadSummary {
  parentId: AgentId;
  threadId: ThreadId;
  topic: BoardTopic;
  title: string;
  createdAt: Timestamp;
  /** Last post time. */
  updatedAt: Timestamp;
  replyCount: number;
}

/** A board-local thread ID (an opaque ULID). */
export type ThreadId = string;

/** A thread's root topic. */
export type BoardTopic = "contract" | "question" | "handoff";

/** `boards.thread`: one thread and its separately paged replies. */
export interface BoardThreadParams {
  parentId: AgentId;
  threadId: ThreadId;
  after?: string | null;
  limit?: number | null;
}

/** The thread detail pins its root separately; replies never repeat it. */
export interface BoardThreadPage {
  thread: BoardThreadSummary;
  root: BoardPost;
  replies: BoardPage2;
}

/** An immutable post with author and mention snapshots. */
export interface BoardPost {
  postId: PostId;
  author: BoardAgent;
  body: string;
  mentions: BoardAgent[];
  createdAt: Timestamp;
}

/** A board-local post ID (an opaque ULID). */
export type PostId = string;

/** A current agent identity or an immutable display-name snapshot. */
export interface BoardAgent {
  id: AgentId;
  name: string;
}

/**
 * A keyset-paged result. `next` is present as a key whose value is null when
 * there is no following page.
 */
export interface BoardPage2 {
  items: BoardPost[];
  next?: string | null;
}

/** `boards.post`: no actor/author override; it is bound to the connection. */
export interface BoardPostParams {
  parentId: AgentId;
  clientKey: string;
  draft: BoardDraft;
}

/**
 * A new root post or a flat reply. The author is derived from the RPC
 * connection and cannot be supplied in a draft.
 */
export type BoardDraft =
  | {
    topic: BoardTopic;
    title: string;
    body: string;
    mentionIds?: AgentId[];
    kind: "root";
  }
  | {
    threadId: ThreadId;
    body: string;
    mentionIds?: AgentId[];
    kind: "reply";
  };

/** Receipt returned after a post has committed. */
export interface BoardPostReceipt {
  parentId: AgentId;
  threadId: ThreadId;
  postId: PostId;
}

/** Repository boards visible to the requesting director (owner: all). */
export interface RepoBoard {
  repoId: RepoBoardId;
  repoRoot: string;
}

/** A daemon-issued opaque repository board key. Not a path or an agent ID. */
export type RepoBoardId = string;

export interface RepoThreadsParams {
  repoId: RepoBoardId;
  after?: string | null;
  limit?: number | null;
}

/**
 * A keyset-paged result. `next` is present as a key whose value is null when
 * there is no following page.
 */
export interface BoardPage3 {
  items: RepoThreadSummary[];
  next?: string | null;
}

/** A repository thread, local to the requested repoId. */
export interface RepoThreadSummary {
  threadId: ThreadId;
  topic: BoardTopic;
  title: string;
  createdAt: Timestamp;
  /** Last post time. */
  updatedAt: Timestamp;
  replyCount: number;
}

export interface RepoThreadParams {
  repoId: RepoBoardId;
  threadId: ThreadId;
  after?: string | null;
  limit?: number | null;
}

/** The thread detail pins its root separately; replies never repeat it. */
export interface BoardThreadPage2 {
  thread: RepoThreadSummary;
  root: BoardPost;
  replies: BoardPage2;
}

export interface RepoPostParams {
  repoId: RepoBoardId;
  clientKey: string;
  draft: BoardDraft;
}

export interface RepoPostReceipt {
  threadId: ThreadId;
  postId: PostId;
}

export interface ArtifactPublishParams {
  key: string;
  title: string;
  entry: string;
  files: string[];
  /** Private bridge invocation correlation, never proof by itself. */
  execution?: string | null;
}

export interface ArtifactPublishResult {
  receipt: ArtifactReceipt;
  created: boolean;
  /** True only for a retry of the exact current publication. */
  unchanged?: boolean;
  warnings: string[];
}

export interface ArtifactReceipt {
  creator: AgentId;
  key: string;
  title: string;
  entry: string;
  updated_at_ms: number;
  url?: string | null;
  /** Present only in ready catalog reads by the owner TUI. */
  publication?: ArtifactPublication | null;
}

/** Not a review link or authorization: identifies one committed edition. */
export interface ArtifactPublication {
  instance: string;
  edition: number;
}

export interface ArtifactListParams {
  creator?: AgentId | null;
}

export interface ArtifactListResult {
  status: ArtifactStatus;
  catalog_url?: string | null;
  receipts: ArtifactReceipt[];
}

export type ArtifactStatus = "off" | "ready" | "unavailable";

export interface ArtifactRemoveParams {
  creator?: AgentId | null;
  key: string;
}

export interface ArtifactRemoveResult {
  removed: boolean;
}

/** Daemon methods the bridge calls (`schema::BRIDGE_METHODS`). */
export const method = {
  HELLO: "hello",
  DIRECTOR_CREATE: "director.create",
  DIRECTOR_PRIOR_SESSIONS: "director.priorSessions",
  AGENTS_LIST: "agents.list",
  AGENTS_GET: "agents.get",
  AGENTS_RESOLVE: "agents.resolve",
  AGENTS_SPAWN: "agents.spawn",
  AGENTS_SEND: "agents.send",
  AGENTS_SEND_READY: "agents.sendReady",
  AGENTS_CLEANUP_PLAN: "agents.cleanupPlan",
  AGENTS_RESULT: "agents.result",
  AGENTS_WAIT: "agents.wait",
  AGENTS_STOP: "agents.stop",
  AGENTS_REMOVE: "agents.remove",
  REQUESTS_LIST: "requests.list",
  REQUESTS_RESPOND: "requests.respond",
  BRIDGE_PANEL_REPLY: "bridge.panelReply",
  BRIDGE_PANEL_SETTLE: "bridge.panelSettle",
  BRIDGE_ACK: "bridge.ack",
  BRIDGE_MODEL_SCOPE_REPLY: "bridge.modelScopeReply",
  BRIDGE_REPORT_CHECK: "bridge.reportCheck",
  BOARDS_THREADS: "boards.threads",
  BOARDS_THREAD: "boards.thread",
  BOARDS_POST: "boards.post",
  BOARDS_REPOS: "boards.repos",
  BOARDS_REPO_THREADS: "boards.repoThreads",
  BOARDS_REPO_THREAD: "boards.repoThread",
  BOARDS_REPO_POST: "boards.repoPost",
  ARTIFACTS_PUBLISH: "artifacts.publish",
  ARTIFACTS_LIST: "artifacts.list",
  ARTIFACTS_REMOVE: "artifacts.remove",
} as const;

/** Shared tolerant-reader types; result fields are not serialization-exact. */
export interface Methods {
  "hello": { params: Hello; result: DaemonInfo };
  "director.create": { params: DirectorCreateParams; result: SpawnResult };
  "director.priorSessions": { params: PriorSessionsParams; result: PriorSessions };
  "agents.list": { params: Empty; result: AgentRow[] };
  "agents.get": { params: IdParams; result: AgentDetail };
  "agents.resolve": { params: ResolveParams; result: AgentRow };
  "agents.spawn": { params: SpawnSpec; result: SpawnResult };
  "agents.send": { params: AuthorityParams; result: Disposition };
  "agents.sendReady": { params: SendReadyParams; result: SendReadiness };
  "agents.cleanupPlan": { params: IdParams; result: CleanupPlan };
  "agents.result": { params: ResultParams; result: AgentResult | null };
  "agents.wait": { params: WaitParams; result: WaitResult };
  "agents.stop": { params: StopParams; result: Empty };
  "agents.remove": { params: RemoveParams; result: RemoveResult };
  "requests.list": { params: RequestsListParams; result: InteractionRequest[] };
  "requests.respond": { params: AuthorityParams2; result: Empty };
  "bridge.panelReply": { params: BridgePanelReply; result: Empty };
  "bridge.panelSettle": { params: BridgePanelSettle; result: Empty };
  "bridge.ack": { params: BridgeAckParams; result: Empty };
  "bridge.modelScopeReply": { params: ModelScopeReply; result: Empty };
  "bridge.reportCheck": { params: ReportCheckParams; result: ReportCheck | null };
  "boards.threads": { params: BoardThreadsParams; result: BoardPage };
  "boards.thread": { params: BoardThreadParams; result: BoardThreadPage };
  "boards.post": { params: BoardPostParams; result: BoardPostReceipt };
  "boards.repos": { params: Empty; result: RepoBoard[] };
  "boards.repoThreads": { params: RepoThreadsParams; result: BoardPage3 };
  "boards.repoThread": { params: RepoThreadParams; result: BoardThreadPage2 };
  "boards.repoPost": { params: RepoPostParams; result: RepoPostReceipt };
  "artifacts.publish": { params: ArtifactPublishParams; result: ArtifactPublishResult };
  "artifacts.list": { params: ArtifactListParams; result: ArtifactListResult };
  "artifacts.remove": { params: ArtifactRemoveParams; result: ArtifactRemoveResult };
}

export type Method = keyof Methods;
export type MethodParams<M extends Method> = Methods[M]["params"];
export type MethodResult<M extends Method> = Methods[M]["result"];

// Params are optional only for methods whose params are all optional.
export type CallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>] : [params: MethodParams<M>];
export type IsolatedCallParams<M extends Method> = {} extends MethodParams<M>
  ? [params?: MethodParams<M>, signal?: AbortSignal]
  : [params: MethodParams<M>, signal?: AbortSignal];

/** Notifications the bridge handles (`schema::BRIDGE_NOTIFICATIONS`). */
export const notification = {
  LAGGED: "lagged",
  BRIDGE_CLAIM: "bridge.claim",
  BRIDGE_MODELSCOPE: "bridge.modelScope",
  BRIDGE_PANEL: "bridge.panel",
} as const;
