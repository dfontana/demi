import type { AgentToolResult, ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type {
  AgentRow,
  AgentResult,
  McpSel,
  SendMode,
  WorkspaceReq,
  WaitResult,
  InteractionRequest,
  InteractionResponse,
  RemoveResult,
  RemoveWorkspace,
} from "./protocol.ts";
import { MAX_WAIT_MS, RESULT_TEXT_CAP, method } from "./protocol.ts";
import { BridgeDisconnectedError, type BridgeClient } from "./client.ts";
import { formatResults } from "./delivery.ts";
import { collectSubagentEnvironment } from "./environment.ts";
import { answerHint, answerResponse } from "./requests.ts";

const WAIT_RETRY_INITIAL_MS = 250;
const WAIT_RETRY_MAX_MS = 2_000;

export type SchemaBuilder = typeof import("typebox").Type;
type ToolRegistrar = Pick<ExtensionAPI, "registerTool">;

/** Register Demi's model-callable tools. The builder is Pi's host TypeBox. */
export function registerDemiTools(
  pi: ToolRegistrar,
  client: BridgeClient,
  TypeBox: SchemaBuilder,
): void {
  pi.registerTool({
    name: "dispatch",
    label: "Dispatch",
    description:
      "Start a Demi worker and return its compact row. Use an explicit cwd for the repository to work in. Workspace is shared, isolated, or join:<workspace_id>. For an isolated workspace, base selects its starting revision; base implies isolated when workspace is omitted.",
    promptSnippet: "Start a worker through Demi; it appears in the agent tree.",
    parameters: TypeBox.Object({
      task: TypeBox.String({ description: "The worker's task" }),
      name: TypeBox.Optional(TypeBox.String({ description: "Optional short agent name" })),
      cwd: TypeBox.Optional(TypeBox.String({ description: "Absolute working directory" })),
      workspace: TypeBox.Optional(
        TypeBox.String({ description: "shared, isolated, or join:<workspace_id>" }),
      ),
      base: TypeBox.Optional(
        TypeBox.String({ description: "Base revset for an isolated workspace; implies isolated if workspace is omitted" }),
      ),
      model: TypeBox.Optional(TypeBox.String({ description: "Optional Pi model" })),
      thinking: TypeBox.Optional(TypeBox.String({ description: "Optional Pi thinking level" })),
      no_queue: TypeBox.Optional(TypeBox.Boolean({ description: "Refuse instead of queueing at capacity" })),
      tools: TypeBox.Optional(
        TypeBox.String({ description: "Optional Pi tool allowlist or modifier list" }),
      ),
      mcp: TypeBox.Optional(
        TypeBox.String({ description: "MCP server names as a comma-separated list, or `inherit` / `none`" }),
      ),
    }),
    async execute(_toolCallId, params, _signal, _onUpdate, ctx) {
      const workspace = parseWorkspace(params.workspace, params.base);
      const mcp = parseMcpSelection(params.mcp);
      // Collect provider state now, while the parent's Pi extensions are live;
      // demid persists this per-dispatch environment for relaunch and attach.
      const environment = collectSubagentEnvironment();
      const spec = {
        role: "worker" as const,
        task: params.task,
        cwd: params.cwd ?? ctx.cwd,
        ...(Object.keys(environment).length === 0 ? {} : { env: environment }),
        ...(params.name === undefined ? {} : { name: params.name }),
        ...(workspace === undefined ? {} : { workspace }),
        ...(params.model === undefined ? {} : { model: params.model }),
        ...(params.thinking === undefined ? {} : { thinking: params.thinking }),
        ...(params.tools === undefined ? {} : { tools: params.tools }),
        ...(params.no_queue === undefined ? {} : { noQueue: params.no_queue }),
        ...(mcp === undefined ? {} : { mcp }),
      };
      const spawned = await client.call(method.AGENTS_SPAWN, spec);
      const detail = await client.call(method.AGENTS_GET, { id: spawned.id });
      return {
        content: [{ type: "text", text: formatAgentRow(detail.row) }],
        details: { id: spawned.id, name: spawned.name, row: detail.row },
      };
    },
  });

  pi.registerTool({
    name: "send",
    label: "Send",
    description:
      "Send a message to a Demi agent: your parent or one of your descendants (the director may message any other agent); never yourself. The recipient sees it as <agent-message from=\"<your name>\" id=\"<your id>\">…</agent-message>, so it is never mistaken for the owner's words; the owner's own messages arrive plain. It steers a busy agent or starts a turn when idle; follow_up waits until its current turn ends.",
    promptSnippet: "Send or steer a Demi agent.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      message: TypeBox.String({ description: "Message to send" }),
      mode: TypeBox.Optional(
        TypeBox.Union([
          TypeBox.Literal("auto"),
          TypeBox.Literal("steer"),
          TypeBox.Literal("follow_up"),
        ]),
      ),
    }),
    async execute(_toolCallId, params) {
      const agent = await resolveAgent(client, params.agent_id);
      const mode: SendMode = params.mode ?? "auto";
      const disposition = await client.call(method.AGENTS_SEND, {
        id: agent.id,
        text: params.message,
        mode,
      });
      return {
        content: [{ type: "text", text: `${agent.name}: ${disposition}` }],
        details: { agentId: agent.id, disposition },
      };
    },
  });

  pi.registerTool({
    name: "agents",
    label: "Agents",
    description:
      "List Demi agents as compact rows with explicit parent ids, state, usage, workspace, diffstat, activity, and open requests.",
    promptSnippet: "List agents in the Demi tree.",
    parameters: TypeBox.Object({
      filter: TypeBox.Optional(TypeBox.String({ description: "Substring to match name or state" })),
    }),
    async execute(_toolCallId, params) {
      const rows = await client.call(method.AGENTS_LIST);
      const filter = params.filter?.trim().toLowerCase();
      const selected = filter
        ? rows.filter((row) =>
            `${row.name} ${row.status} ${lifecycle(row.lifecycle)}`.toLowerCase().includes(filter),
          )
        : rows;
      return {
        content: [{ type: "text", text: selected.length ? selected.map(formatAgentRow).join("\n") : "No agents." }],
        details: { rows: selected },
      };
    },
  });

  pi.registerTool({
    name: "wait",
    label: "Wait",
    description:
      `Wait for settled results of your descendants (all of them by default; agent_ids selects some), claiming them instead of having them pushed. You cannot wait on yourself; the director may also wait on other agents. Returns early when the owner sends you a message: respond to it, then wait again if you still need to. At most ${MAX_WAIT_MS / 1000} seconds; a daemon restart during the wait is retried within that time.`,
    parameters: TypeBox.Object({
      agent_ids: TypeBox.Optional(TypeBox.Array(TypeBox.String())),
      timeout_ms: TypeBox.Optional(TypeBox.Integer({ minimum: 0, maximum: MAX_WAIT_MS })),
    }),
    async execute(_toolCallId, params, signal) {
      signal?.throwIfAborted();
      // Capture the session before lookup's first await: stop/start while its
      // reply is being delivered must not move this tool into the new session.
      const cancellation = signal
        ? AbortSignal.any([client.shutdownSignal, signal])
        : client.shutdownSignal;
      cancellation.throwIfAborted();
      const ids = params.agent_ids === undefined ? undefined : await abortable(
        Promise.all(params.agent_ids.map(async (id) => (await resolveAgent(client, id)).id)),
        cancellation,
      );
      cancellation.throwIfAborted();
      // The wait runs on its own connection: aborting the tool closes it, so
      // demid drops the wait's coverage and any unwritten claim, and a result
      // that settles later goes to push or another wait.
      const result = await waitAcrossRestarts(client, ids, params.timeout_ms, cancellation);
      return { content: [{ type: "text", text: formatWait(result) }], details: result };
    },
  });

  pi.registerTool({
    name: "result",
    label: "Result",
    description: `Read an agent's last settled text, status and usage. Set full for text beyond the ${RESULT_TEXT_CAP / 1024} KiB display cap.`,
    parameters: TypeBox.Object({
      agent_id: TypeBox.String(),
      full: TypeBox.Optional(TypeBox.Boolean()),
    }),
    async execute(_toolCallId, params) {
      const agent = await resolveAgent(client, params.agent_id);
      const result = await client.call(method.AGENTS_RESULT, { id: agent.id, full: params.full ?? false });
      return { content: [{ type: "text", text: formatResult(result) }], details: result };
    },
  });

  pi.registerTool({
    name: "inbox",
    label: "Inbox",
    description:
      "List open questions from agents in your Demi subtree. Use answer to answer a question you can resolve; if you cannot, send a normal message to your parent to escalate.",
    promptSnippet: "Read open questions from your Demi subtree.",
    promptGuidelines: [
      "Check inbox when a worker asks a question. Answer what you can; when you cannot answer, escalate with a concise normal message to your parent. This is guidance, not a gate.",
    ],
    parameters: TypeBox.Object({
      agent_ids: TypeBox.Optional(TypeBox.Array(TypeBox.String({ description: "Optional agent names or ids within your subtree" }))),
    }),
    async execute(_toolCallId, params) {
      const requests: InteractionRequest[] = [];
      if (params.agent_ids === undefined) {
        requests.push(...await client.call(method.REQUESTS_LIST));
      } else {
        const agents = await Promise.all(params.agent_ids.map((id) => resolveAgent(client, id)));
        for (const agent of agents) {
          requests.push(...await client.call(method.REQUESTS_LIST, { agentId: agent.id }));
        }
      }
      const unique = [...new Map(requests.map((request) => [request.id, request])).values()];
      return {
        content: [{ type: "text", text: unique.length ? formatRequestsForTool(unique) : "No open requests." }],
        details: { requests: unique },
      };
    },
  });

  pi.registerTool({
    name: "answer",
    label: "Answer",
    description:
      "Answer an open request in your Demi subtree; the first answer wins. For a question pass `answer` (the value for its \"answer\" field: one of the listed options, true/false for a confirm, or text), or `content` for other form fields. For a permission pass `option_id`. Use `action` decline or cancel to refuse.",
    promptSnippet: "Answer an open question from a child agent.",
    parameters: TypeBox.Object({
      request_id: TypeBox.String({ description: "Request id from inbox or the <agent-request> block" }),
      answer: TypeBox.Optional(
        TypeBox.Union([TypeBox.String(), TypeBox.Number(), TypeBox.Boolean()], {
          description: "The answer: a listed option, true/false for a confirm, or text",
        }),
      ),
      content: TypeBox.Optional(
        TypeBox.Record(TypeBox.String(), TypeBox.Union([TypeBox.String(), TypeBox.Number(), TypeBox.Boolean(), TypeBox.Array(TypeBox.String())]), {
          description: "Form fields by name, for questions with fields other than answer",
        }),
      ),
      option_id: TypeBox.Optional(TypeBox.String({ description: "For a permission request: the chosen option's optionId" })),
      action: TypeBox.Optional(
        TypeBox.Union([TypeBox.Literal("accept"), TypeBox.Literal("decline"), TypeBox.Literal("cancel")], {
          description: "accept (default) answers; decline or cancel refuses",
        }),
      ),
      response: TypeBox.Optional(
        TypeBox.Any({
          description:
            'Advanced: a full envelope {"kind":"elicitation","response":{"action":"accept","content":{"answer":...}}} or {"kind":"permission","response":{"outcome":{"outcome":"selected","optionId":...}}}',
        }),
      ),
    }),
    async execute(_toolCallId, params): Promise<AgentToolResult<{
      requestId: string;
      answered: boolean;
      response?: InteractionResponse;
    }>> {
      const open = await client.call(method.REQUESTS_LIST);
      const request = open.find((r) => r.id === params.request_id);
      if (!request) {
        return {
          content: [{ type: "text", text: `Request ${params.request_id}: already answered or no longer open in your subtree.` }],
          details: { requestId: params.request_id, answered: false },
        };
      }
      const response = answerResponse(request, params);
      await client.call(method.REQUESTS_RESPOND, {
        requestId: params.request_id,
        response,
      });
      return {
        content: [{ type: "text", text: `Request ${params.request_id}: answered.` }],
        details: { requestId: params.request_id, answered: true, response },
      };
    },
  });

  pi.registerTool({
    name: "stop",
    label: "Stop",
    description:
      "Park an agent to free memory, or kill it and leave it stopped. Only your own descendants (the director: any other agent); never yourself or your parent — to finish, end your turn instead.",
    promptSnippet: "Park or kill a Demi agent.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      mode: TypeBox.Optional(
        TypeBox.Union([TypeBox.Literal("park"), TypeBox.Literal("kill")]),
      ),
    }),
    async execute(_toolCallId, params) {
      const agent = await resolveAgent(client, params.agent_id);
      const mode = params.mode ?? "park";
      await client.call(method.AGENTS_STOP, { id: agent.id, mode });
      const detail = await client.call(method.AGENTS_GET, { id: agent.id });
      const text = `${detail.row.name}: ${lifecycle(detail.row.lifecycle)}`;
      return {
        content: [{ type: "text", text }],
        details: { agentId: detail.row.id, mode, lifecycle: detail.row.lifecycle },
      };
    },
  });

  pi.registerTool({
    name: "remove",
    label: "Remove",
    description:
      "Remove a stopped, parked, exited or failed Demi agent from the tree and delete its Demi logs; stop it first, and remove its children first (refused while it has any). The director can remove any worker, other agents only their own descendants. Its workspace is kept by default; forget_workspace also forgets it and deletes its Demi-created directory (refused while any other agent uses it, parked ones included). Only forget a workspace whose changes are integrated or that the owner said to discard.",
    promptSnippet: "Remove a stopped Demi agent, optionally forgetting its workspace.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      forget_workspace: TypeBox.Optional(
        TypeBox.Boolean({ description: "Also forget the agent's workspace and delete its directory" }),
      ),
    }),
    async execute(_toolCallId, params) {
      const agent = await resolveAgent(client, params.agent_id);
      const workspace: RemoveWorkspace = params.forget_workspace ? "forget" : "keep";
      const removed = await client.call(method.AGENTS_REMOVE, { id: agent.id, workspace });
      return {
        content: [{ type: "text", text: formatRemoval(agent.name, removed) }],
        details: { agentId: agent.id, name: agent.name, ...removed },
      };
    },
  });
}

function formatRemoval(name: string, removed: RemoveResult): string {
  const lines = [`${name}: removed`];
  if (removed.workspaceForgotten) {
    lines.push(`workspace forgotten${removed.workspacePath ? ` (${removed.workspacePath})` : ""}`);
  } else if (removed.jjWorkspace) {
    lines.push(`workspace kept: ${removed.jjWorkspace}@ in ${removed.workspacePath ?? "?"}`);
  }
  if (removed.keptEdits) {
    lines.push(`unsaved edits kept in commit ${removed.keptEdits.commit} (${removed.keptEdits.files.join(", ")})`);
  }
  if (removed.cacheWarning) lines.push(`warning: ${removed.cacheWarning}`);
  return lines.join("\n");
}

/**
 * `agents.wait` on its own connection, retried when that connection closes
 * before the reply (a daemon restart): demid released the wait's coverage and
 * any unwritten claim with the connection, so asking again within the
 * original deadline claims nothing twice. Refusals and aborts are not retried.
 * The caller captures cancellation before resolving agent names; use that
 * same signal through every retry, never a later session's lifecycle signal.
 */
async function waitAcrossRestarts(
  client: BridgeClient,
  ids: string[] | undefined,
  timeoutMs: number | undefined,
  cancellation: AbortSignal,
): Promise<WaitResult> {
  cancellation.throwIfAborted();
  const deadline = Date.now() + (timeoutMs ?? MAX_WAIT_MS);
  let backoff = WAIT_RETRY_INITIAL_MS;
  let first = true;
  for (;;) {
    const remaining = Math.max(0, deadline - Date.now());
    const wanted = first ? timeoutMs : remaining;
    first = false;
    try {
      return await client.callIsolated(method.AGENTS_WAIT, {
        ...(ids === undefined ? {} : { ids }),
        ...(wanted === undefined ? {} : { timeoutMs: wanted }),
      }, cancellation);
    } catch (error) {
      cancellation.throwIfAborted();
      if (!(error instanceof BridgeDisconnectedError)) throw error;
      const left = deadline - Date.now();
      if (left <= 0) {
        throw new Error(`${error.message}; the Demi daemon did not come back within the wait`);
      }
      await sleep(Math.min(backoff, left), cancellation);
      backoff = Math.min(WAIT_RETRY_MAX_MS, backoff * 2);
    }
  }
}

/** Cancel a read-only lookup without closing the shared bridge connection.
 * Its eventual reply/rejection is still consumed, and the abort listener is
 * removed on success, failure and cancellation. Preserve the caller's reason. */
function abortable<T>(pending: Promise<T>, signal: AbortSignal): Promise<T> {
  return new Promise((resolve, reject) => {
    const cleanup = () => signal.removeEventListener("abort", onAbort);
    const onAbort = () => { cleanup(); reject(signal.reason); };
    signal.addEventListener("abort", onAbort, { once: true });
    pending.then(
      (value) => { cleanup(); resolve(value); },
      (error: unknown) => { cleanup(); reject(error); },
    );
    if (signal.aborted) onAbort();
  });
}

function sleep(ms: number, signal: AbortSignal | undefined): Promise<void> {
  return new Promise((resolve, reject) => {
    signal?.throwIfAborted();
    const onAbort = () => {
      clearTimeout(timer);
      reject(signal!.reason instanceof Error ? signal!.reason : new Error("aborted"));
    };
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

function formatResult(result: AgentResult | null): string {
  if (!result) return "No settled result yet.";
  const header = `${result.name} · turn ${result.turn} · ${result.status}${result.truncated ? " · truncated; use result full" : ""}`;
  // Tool output has one newline before errors, unlike pushed result envelopes.
  const error = result.error == null ? "" : `\nerror: ${result.error}`;
  return `${header}\n${result.text}${error}`;
}

export function formatWait(result: WaitResult): string {
  const parts: string[] = [];
  if (result.ownerMessage) {
    parts.push("The owner sent you a message; it arrives as soon as this call returns. Respond to it, then call wait again if you still need to.");
  }
  if (result.deliveries.length) parts.push(formatResults(result.deliveries));
  else if (!result.ownerMessage) parts.push("Nothing settled yet.");
  return parts.join("\n\n");
}

function formatRequestsForTool(requests: InteractionRequest[]): string {
  return requests.map((request) =>
    `${request.id} · agent ${request.agentId}\n${JSON.stringify(request.body, null, 2)}\n${answerHint(request)}`,
  ).join("\n\n");
}

async function resolveAgent(client: BridgeClient, value: string): Promise<AgentRow> {
  const rows = await client.call(method.AGENTS_LIST);
  const named = rows.filter((row) => row.name === value);
  if (named.length === 1) return named[0]!;
  if (named.length > 1) throw new Error(`agent name ${value} is ambiguous`);
  const prefix = value.toUpperCase();
  const matches = rows.filter((row) => row.id.toUpperCase().startsWith(prefix));
  if (matches.length === 1) return matches[0]!;
  if (matches.length > 1) throw new Error(`${value} matches ${matches.length} agents`);
  throw new Error(`no agent named ${value}`);
}

function parseMcpSelection(value?: string): McpSel | undefined {
  if (value === undefined) return undefined;
  const selection = value.trim();
  if (selection === "inherit") return { kind: "inherit" };
  if (selection === "none") return { kind: "none" };
  return {
    kind: "names",
    names: selection
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean),
  };
}

function parseWorkspace(value?: string, base?: string): WorkspaceReq | undefined {
  if (base !== undefined) {
    if (value !== undefined && value !== "isolated") {
      throw new Error("base requires workspace isolated; omit workspace to imply isolated");
    }
    return { kind: "isolated", base };
  }
  if (value === undefined) return undefined;
  if (value === "shared") return { kind: "shared" };
  if (value === "isolated") return { kind: "isolated" };
  if (value.startsWith("join:") && value.length > "join:".length) {
    return { kind: "join", workspace_id: value.slice("join:".length) };
  }
  throw new Error("workspace must be shared, isolated, or join:<workspace_id>");
}

export function formatAgentRow(row: AgentRow): string {
  const fields = [
    `${row.role === "director" ? "D " : ""}${row.name}`,
    `${lifecycle(row.lifecycle)}/${row.status}`,
  ];
  if (row.parentId) fields.push(`parent ${row.parentId}`);
  const usage = row.usage;
  const context = usage?.context?.percent;
  if (context != null) fields.push(`ctx ${context.toFixed(0)}%`);
  if (usage?.costUsd != null) fields.push(`$${usage.costUsd.toFixed(2)}`);
  if (row.jjWorkspace) fields.push(`jj ${row.jjWorkspace}@ in ${row.cwd}`);
  else if (row.workspaceId) fields.push(`ws ${row.workspaceId}`);
  if (row.workspaceStale) fields.push("stale");
  if (row.diffstat && row.diffstat.files > 0) {
    fields.push(`Δ ${row.diffstat.files} +${row.diffstat.added}/-${row.diffstat.removed}`);
  }
  if (row.openRequests > 0) fields.push(`?${row.openRequests}`);
  if (row.lastActivity?.summary) fields.push(oneLine(row.lastActivity.summary, 64));
  return fields.join(" · ");
}

function lifecycle(value: AgentRow["lifecycle"]): string {
  if (value.state === "failed") return `failed: ${oneLine(value.message, 48)}`;
  if (value.state === "interrupted" && value.reason) {
    return `interrupted: ${oneLine(value.reason, 48)}`;
  }
  if (value.state === "stopped") return `stopped:${value.reason}`;
  return value.state;
}

function oneLine(value: string, max: number): string {
  const text = value.replace(/\s+/g, " ").trim();
  return text.length > max ? `${text.slice(0, max - 1)}…` : text;
}
