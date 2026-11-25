import type { AgentToolResult, ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type as TypeBox } from "typebox";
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
import { type BridgeClient } from "./client.ts";
import { collectSubagentEnvironment } from "./environment.ts";
import { answerHint, answerResponse } from "./requests.ts";
import { describe } from "./util.ts";
import { waitForResults } from "./wait.ts";
import { registerBoardTools } from "./boards.ts";


/** Register Demi's model-callable tools using Pi's host TypeBox and registrar. */
export function registerDemiTools(pi: ExtensionAPI, client: BridgeClient, director: boolean): void {
  if (director) {
    pi.registerTool({
      name: "director_create",
      label: "Launch director thread",
      description: "Only when the owner explicitly requests another top-level conversation: start an independent named director with an optional initial task. It is not a child, and you cannot message, inspect, wait on, or receive updates from it after launch. Return its name to the owner, who can switch to it in Demi.",
      parameters: TypeBox.Object({
        name: TypeBox.String({ description: "Unique owner-visible thread name" }),
        task: TypeBox.Optional(TypeBox.String({ description: "Initial task (include the repo and intended outcome if relevant)" })),
      }),
      async execute(_toolCallId, params, signal) {
        const spawned = await client.callWith(method.DIRECTOR_CREATE, params, { signal });
        return {
          content: [{ type: "text", text: `Created independent director ${spawned.name} (${spawned.id}). The owner can find its launch status in Demi's tree.` }],
          details: spawned,
        };
      },
    });
  }

  pi.registerTool({
    name: "dispatch",
    label: "Dispatch",
    description:
      "Start a Demi worker with immutable placement. Use an explicit repository cwd. Choose shared to work in your managed workspace, isolated for a new linked workspace, or join:<workspace_id> to join a workspace in your permitted project scope. For isolated dispatch, base is pinned to one JJ commit; supplying base alone implies isolated. Cross-repository work from a managed workspace requires isolated. Never provision a fallback checkout.",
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
    async execute(_toolCallId, params, signal, _onUpdate, ctx) {
      const workspace = parseWorkspace(params.workspace, params.base);
      const mcp = parseMcpSelection(params.mcp);
      // Collect provider state now, while the parent's Pi extensions are live;
      // demid persists this per-dispatch environment for relaunch and attach.
      const environment = collectSubagentEnvironment();
      const spec = {
        role: "worker" as const,
        task: params.task,
        cwd: params.cwd ?? ctx.cwd,
        env: Object.keys(environment).length === 0 ? undefined : environment,
        name: params.name,
        workspace,
        model: params.model,
        thinking: params.thinking,
        tools: params.tools,
        noQueue: params.no_queue,
        mcp,
      };
      const spawned = await client.callWith(method.AGENTS_SPAWN, spec, { signal });
      try {
        const detail = await client.callWith(method.AGENTS_GET, { id: spawned.id }, { signal });
        return {
          content: [{ type: "text", text: formatAgentRow(detail.row) }],
          details: { id: spawned.id, name: spawned.name, row: detail.row },
        };
      } catch (error) {
        // The spawn receipt is known success. Do not report it as a failed
        // dispatch just because the best-effort row lookup failed.
        return {
          content: [{ type: "text", text: `${spawned.name}: dispatched (id ${spawned.id}); row unavailable: ${describe(error)}` }],
          details: { id: spawned.id, name: spawned.name },
        };
      }
    },
  });

  pi.registerTool({
    name: "send",
    label: "Send",
    description:
      "Send a message to a Demi agent: your parent or one of your descendants in your own tree; never yourself. The recipient sees it as <agent-message from=\"<your name>\" id=\"<your id>\">…</agent-message>, so it is never mistaken for the owner's words; the owner's own messages arrive plain. It steers a busy agent or starts a turn when idle; follow_up waits until its current turn ends.",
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
    async execute(_toolCallId, params, signal) {
      const agent = await resolveAgent(client, params.agent_id, signal);
      const mode: SendMode = params.mode ?? "auto";
      const disposition = await client.callWith(method.AGENTS_SEND, {
        id: agent.id,
        text: params.message,
        mode,
      }, { signal });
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
      "List Demi agents in your own tree as compact rows with explicit parent ids, state, usage, workspace, diffstat, activity, and open requests.",
    promptSnippet: "List agents in the Demi tree.",
    parameters: TypeBox.Object({
      filter: TypeBox.Optional(TypeBox.String({ description: "Substring to match name or state" })),
    }),
    async execute(_toolCallId, params, signal) {
      const rows = await client.callWith(method.AGENTS_LIST, {}, { signal });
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
      `Wait for settled results of your descendants (all of them by default; agent_ids selects some), claiming them instead of having them pushed. You cannot wait on yourself or on other trees. Returns early when the owner sends you a message: respond to it, then wait again if you still need to. At most ${MAX_WAIT_MS / 1000} seconds; a daemon restart during the wait is retried within that time.`,
    parameters: TypeBox.Object({
      agent_ids: TypeBox.Optional(TypeBox.Array(TypeBox.String())),
      timeout_ms: TypeBox.Optional(TypeBox.Integer({ minimum: 0, maximum: MAX_WAIT_MS })),
    }),
    async execute(_toolCallId, params, signal) {
      signal?.throwIfAborted();
      const ids = params.agent_ids === undefined ? undefined : await Promise.all(params.agent_ids.map(async (id) => (await resolveAgent(client, id, signal)).id));
      // The wait runs on its own connection: aborting the tool closes it, so
      // demid drops the wait's coverage and any unwritten claim, and a result
      // that settles later goes to push or another wait.
      const result = await waitForResults(client, ids, params.timeout_ms, signal);
      const { renderedResults: _renderedResults, ...details } = result;
      return { content: [{ type: "text", text: formatWait(result) }], details };
    },
  });

  pi.registerTool({
    name: "result",
    label: "Result",
    description: `Read an agent's last settled text in your own tree, status and usage. Set full for text beyond the ${RESULT_TEXT_CAP / 1024} KiB display cap.`,
    parameters: TypeBox.Object({
      agent_id: TypeBox.String(),
      full: TypeBox.Optional(TypeBox.Boolean()),
    }),
    async execute(_toolCallId, params, signal) {
      const agent = await resolveAgent(client, params.agent_id, signal);
      const result = await client.callWith(method.AGENTS_RESULT, { id: agent.id, full: params.full ?? false }, { signal });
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
    async execute(_toolCallId, params, signal) {
      const requests: InteractionRequest[] = [];
      if (params.agent_ids === undefined) {
        requests.push(...await client.callWith(method.REQUESTS_LIST, {}, { signal }));
      } else {
        const agents = await Promise.all(params.agent_ids.map((id) => resolveAgent(client, id, signal)));
        for (const agent of agents) {
          requests.push(...await client.callWith(method.REQUESTS_LIST, { agentId: agent.id }, { signal }));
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
    async execute(_toolCallId, params, signal): Promise<AgentToolResult<{
      requestId: string;
      answered: boolean;
      response?: InteractionResponse;
    }>> {
      const open = await client.callWith(method.REQUESTS_LIST, {}, { signal });
      const request = open.find((r) => r.id === params.request_id);
      if (!request) {
        return {
          content: [{ type: "text", text: `Request ${params.request_id}: already answered or no longer open in your subtree.` }],
          details: { requestId: params.request_id, answered: false },
        };
      }
      const response = answerResponse(request, params);
      await client.callWith(method.REQUESTS_RESPOND, {
        requestId: params.request_id,
        response,
      }, { signal });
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
      "Park an agent to free memory, or kill it and leave it stopped. Only your own descendants; never yourself or your parent — to finish, end your turn instead.",
    promptSnippet: "Park or kill a Demi agent.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      mode: TypeBox.Optional(
        TypeBox.Union([TypeBox.Literal("park"), TypeBox.Literal("kill")]),
      ),
    }),
    async execute(_toolCallId, params, signal) {
      const agent = await resolveAgent(client, params.agent_id, signal);
      const mode = params.mode ?? "park";
      await client.callWith(method.AGENTS_STOP, { id: agent.id, mode }, { signal });
      try {
        const detail = await client.callWith(method.AGENTS_GET, { id: agent.id }, { signal });
        const text = `${detail.row.name}: ${lifecycle(detail.row.lifecycle)}`;
        return {
          content: [{ type: "text", text }],
          details: { agentId: detail.row.id, mode, lifecycle: detail.row.lifecycle },
        };
      } catch {
        // A successful stop receipt is authoritative. The lookup is only for
        // richer display and cannot turn the known mutation into a failure.
        const stopped = mode === "kill"
          ? { state: "stopped", reason: "user" } as AgentRow["lifecycle"]
          : { state: "parked" } as AgentRow["lifecycle"];
        return {
          content: [{ type: "text", text: `${agent.name}: ${lifecycle(stopped)}` }],
          details: { agentId: agent.id, mode, lifecycle: stopped },
        };
      }
    },
  });

  pi.registerTool({
    name: "publish_feature_handoff",
    label: "Publish feature handoff",
    description:
      "Publish a managed project-lead review round after all descendant work is folded and reaped. First call with title (no feature_id) to create the managed review and return its feature ID; later calls use that feature_id and the current expected_round. Supply the full pinned base and tip commit IDs plus a concise summary. Demi verifies this exact lead workspace, snapshots that verified workspace before resolving its current tip, then checks the pinned base, exact tip, linear conflict-free ancestry, and no remaining descendant workspaces. If snapshotting advances @, retry with the returned current tip. The owner reviews and approves the resulting round; this does not land or merge anything.",
    promptSnippet: "Publish a pinned, registry-verified project-lead handoff for owner review.",
    parameters: TypeBox.Object({
      title: TypeBox.Optional(TypeBox.String({ description: "Feature title for the first handoff only" })),
      feature_id: TypeBox.Optional(TypeBox.String({ description: "Exact feature ID returned by the first handoff; omit when creating" })),
      expected_round: TypeBox.Optional(TypeBox.Union([
        TypeBox.Integer({ minimum: 1 }),
        TypeBox.Null(),
      ], { description: "Current round number for republish, or null for the first round" })),
      base: TypeBox.String({ description: "Full 40-hex pinned lead-workspace base commit" }),
      tip: TypeBox.String({ description: "Full 40-hex current lead-workspace tip commit" }),
      summary: TypeBox.String({ description: "Short description of this round" }),
    }),
    async execute(_toolCallId, params, signal) {
      if ((params.title === undefined) === (params.feature_id === undefined)) {
        throw new Error("supply title for the first handoff or feature_id for a managed republish, but not both");
      }
      if (params.feature_id !== undefined && !Number.isInteger(params.expected_round)) {
        throw new Error("expected_round is required for a managed republish");
      }
      if (
        params.title !== undefined &&
        params.expected_round !== undefined &&
        params.expected_round !== null
      ) {
        throw new Error("expected_round must be null or omitted for the first handoff");
      }
      const result = await client.callWith(method.REVIEW_LEAD_PUBLISH, {
        title: params.title,
        featureId: params.feature_id,
        expectedRound: params.expected_round,
        base: params.base,
        tip: params.tip,
        summary: params.summary,
      }, { signal });
      const { round, managed } = result;
      const text = `Managed handoff published: feature ${result.featureId} · round ${round.round} (${round.base} → ${round.tip}) · lead ${managed.leadName} · workspace ${managed.workspaceName}. Owner review: demi review get ${result.featureId}.`;
      return { content: [{ type: "text", text }], details: result };
    },
  });

  registerBoardTools(pi, client);

  pi.registerTool({
    name: "remove",
    label: "Remove",
    description:
      "Remove a settled agent from your subtree and delete its Demi logs. Stop it and remove its children first. Keep shared workspace membership separate from ownership: remove a joiner without forget_workspace; after folding the work of an independent descendant, remove its creator with forget_workspace to also delete the unused Demi workspace.",
    promptSnippet: "Remove a stopped Demi agent, optionally forgetting its workspace.",
    parameters: TypeBox.Object({
      agent_id: TypeBox.String({ description: "Agent name or id" }),
      forget_workspace: TypeBox.Optional(
        TypeBox.Boolean({ description: "Also forget the agent's workspace and delete its directory" }),
      ),
    }),
    async execute(_toolCallId, params, signal) {
      const agent = await resolveAgent(client, params.agent_id, signal);
      const workspace: RemoveWorkspace = params.forget_workspace ? "forget" : "keep";
      const removed = await client.callWith(method.AGENTS_REMOVE, { id: agent.id, workspace }, { signal });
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
  return lines.join("\n");
}

/**
 * `agents.wait` on its own connection, retried when that connection closes
 * before the reply (a daemon restart): demid released the wait's coverage and
 * any unwritten claim with the connection, so asking again within the
 * original deadline claims nothing twice. Refusals and aborts are not retried.
 */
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
  if (result.renderedResults) parts.push(result.renderedResults);
  else if (!result.ownerMessage) parts.push("Nothing settled yet.");
  return parts.join("\n\n");
}

function formatRequestsForTool(requests: InteractionRequest[]): string {
  return requests.map((request) =>
    `${request.id} · agent ${request.agentId}\n${JSON.stringify(request.body, null, 2)}\n${answerHint(request)}`,
  ).join("\n\n");
}

/** The daemon's name-or-id-prefix resolution (DESIGN §5). */
function resolveAgent(client: BridgeClient, value: string, signal?: AbortSignal, deadline?: number): Promise<AgentRow> {
  return client.callWith(method.AGENTS_RESOLVE, { agent: value }, { signal, deadline });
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
  if (row.workspaceBase && row.workspaceCreator === row.id) fields.push(`base ${row.workspaceBase}`);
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
