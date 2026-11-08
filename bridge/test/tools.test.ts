import assert from "node:assert/strict";
import { getEventListeners } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerDemiExtension } from "../src/index.ts";
import { registerDemiTools, type SchemaBuilder } from "../src/tools.ts";
import type { AgentResult, AgentRow } from "../src/protocol.ts";
import { fakeClient } from "./fake-client.ts";
import { BridgeDisconnectedError, BridgeRpcError, createBridgeClient } from "../src/client.ts";

interface RpcRecord {
  id?: number;
  method?: string;
  params?: Record<string, unknown>;
  result?: unknown;
  error?: { code: number; message: string };
}

interface FakeAgent {
  id: string;
  name: string;
  role: "director" | "worker";
  parentId?: string;
  depth: number;
  lifecycle: { state: string };
  status: string;
  openRequests: number;
  subagentsRunning: number;
  cwd: string;
  workspaceId?: string;
  usage?: { costUsd?: number; context?: { percent?: number } };
  diffstat?: { files: number; added: number; removed: number };
  lastActivity?: { summary: string };
}

interface ToolResult {
  content: { type: string; text?: string }[];
  details: unknown;
}

type Execute = (
  id: string,
  params: Record<string, unknown>,
  signal: AbortSignal | undefined,
  onUpdate: unknown,
  ctx: { cwd: string },
) => Promise<ToolResult>;

function fakeTypebox(): SchemaBuilder {
  return {
    Object: (properties: unknown) => ({ type: "object", properties }),
    String: (options?: unknown) => ({ type: "string", ...(options as object ?? {}) }),
    Boolean: (options?: unknown) => ({ type: "boolean", ...(options as object ?? {}) }),
    Optional: (schema: unknown) => schema,
    Array: (items: unknown) => ({ type: "array", items }),
    Integer: (options?: unknown) => ({ type: "integer", ...(options as object ?? {}) }),
    Number: (options?: unknown) => ({ type: "number", ...(options as object ?? {}) }),
    Record: (_key: unknown, value: unknown, options?: unknown) => ({ type: "object", additionalProperties: value, ...(options as object ?? {}) }),
    Any: (options?: unknown) => ({ type: "any", ...(options as object ?? {}) }),
    Union: (schemas: unknown[]) => ({ anyOf: schemas }),
    Literal: (constValue: string) => ({ const: constValue }),
  } as unknown as SchemaBuilder;
}

function mockPi() {
  const handlers = new Map<string, () => void>();
  const tools = new Map<string, { execute: Execute }>();
  const api = {
    on(event: string, handler: () => void) {
      handlers.set(event, handler);
      return () => handlers.delete(event);
    },
    registerTool(tool: unknown) {
      const value = tool as { name: string; execute: Execute };
      tools.set(value.name, value);
    },
  } as unknown as ExtensionAPI;
  return {
    api,
    tools,
    emit(event: string) {
      handlers.get(event)?.();
    },
  };
}

test("host schema failures reject extension loading instead of hiding the tools", async () => {
  const pi = mockPi();
  const typebox = fakeTypebox();
  typebox.Object = (() => {
    throw new Error("tool registration unavailable");
  }) as SchemaBuilder["Object"];
  await assert.rejects(
    registerDemiExtension(
      pi.api,
      { DEMI_AGENT_ID: "director", DEMI_SOCKET: "/tmp/demid.sock" },
      () => {},
      typebox,
    ),
    /tool registration unavailable/,
  );
  assert.deepEqual([...pi.tools.keys()], []);
});

function text(result: ToolResult): string {
  return result.content.map((part) => part.text ?? "").join("\n");
}

async function invoke(
  pi: ReturnType<typeof mockPi>,
  name: string,
  params: Record<string, unknown> = {},
): Promise<ToolResult> {
  const tool = pi.tools.get(name);
  assert.ok(tool, `missing tool ${name}`);
  return tool.execute("call", params, undefined, undefined, { cwd: "/repo" });
}

async function waitFor(predicate: () => boolean, message: string): Promise<void> {
  const deadline = Date.now() + 3000;
  while (!predicate() && Date.now() < deadline) {
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  assert.ok(predicate(), message);
}

function send(socket: Socket, record: RpcRecord): void {
  socket.write(`${JSON.stringify(record)}\n`);
}

async function closeServer(server: Server, sockets: Set<Socket>): Promise<void> {
  for (const socket of sockets) socket.destroy();
  await new Promise<void>((resolve) => server.close(() => resolve()));
}

test("native agents names actual parents for siblings and a later grandchild, even filtered", async () => {
  const row = (id: string, parentId?: string, depth = 1): AgentRow => ({
    id, name: id, role: id === "director" ? "director" : "worker", parentId, depth, harness: "pi",
    lifecycle: { state: "running" }, status: "idle", openRequests: 0,
    subagentsRunning: 0, cwd: "/repo",
  });
  const rows = [
    row("director", undefined, 0), row("child-A", "director"),
    row("child-B", "director"), row("grandchild-A", "child-A", 2),
    row("human-root"),
  ];
  const pi = mockPi();
  const client = fakeClient({ "agents.list": () => rows });
  registerDemiTools(pi.api, client, fakeTypebox());
  const result = text(await invoke(pi, "agents"));
  assert.match(result, /child-B .*parent director\ngrandchild-A .*parent child-A/);
  assert.ok(result.split("\n").every((line) => !line.startsWith(" ")), "no false tree nesting");
  assert.doesNotMatch(result.split("\n").at(-1)!, /parent/);
  const filtered = text(await invoke(pi, "agents", { filter: "grandchild" }));
  assert.match(filtered, /^grandchild-A .*parent child-A/);
  assert.equal(filtered.split("\n").length, 1);
});

test("native result preserves exact text, nullable details and full selection", async () => {
  const row: AgentRow = {
    id: "W1", name: "child", role: "worker", harness: "pi", depth: 1, cwd: "/repo",
    status: "idle", openRequests: 0, lifecycle: { state: "running" },
  };
  const settled: AgentResult = {
    id: row.id, name: row.name, turn: 2, status: "done", text: "full answer\n",
    truncated: false, settledAt: 1,
    usage: { input: 10, output: 20, cacheRead: 0, cacheWrite: 0, costUsd: 1.25, at: 1 },
  };
  const cases: { result: AgentResult | null; expected: string; full?: boolean }[] = [
    { result: null, expected: "No settled result yet." },
    { result: settled, expected: "child · turn 2 · done\nfull answer\n", full: true },
    {
      result: { ...settled, text: "cut…", truncated: true, error: null },
      expected: "child · turn 2 · done · truncated; use result full\ncut…",
    },
    {
      result: { ...settled, status: "error", text: "partial\n", error: "failed\nreason" },
      expected: "child · turn 2 · error\npartial\n\nerror: failed\nreason", full: false,
    },
    {
      result: { ...settled, status: "rate_limited", text: "", truncated: true, error: "quota" },
      expected: "child · turn 2 · rate_limited · truncated; use result full\n\nerror: quota",
    },
    {
      result: { ...settled, status: "error", text: "partial", error: "" },
      expected: "child · turn 2 · error\npartial\nerror: ",
    },
  ];
  for (const { result, expected, full } of cases) {
    const calls: unknown[] = [];
    const client = fakeClient({
      "agents.list": () => [row],
      "agents.result": (params) => { calls.push(params); return result; },
    });
    const pi = mockPi();
    registerDemiTools(pi.api, client, fakeTypebox());
    const actual = await invoke(pi, "result", { agent_id: row.name, ...(full === undefined ? {} : { full }) });
    assert.deepEqual(actual.content, [{ type: "text", text: expected }]);
    assert.strictEqual(actual.details, result, "details retain the original daemon result");
    assert.deepEqual(calls, [{ id: row.id, full: full ?? false }]);
  }
});

test("native result propagates lookup and result RPC errors without formatting them", async () => {
  const row: AgentRow = {
    id: "W1", name: "child", role: "worker", harness: "pi", depth: 1, cwd: "/repo",
    status: "idle", openRequests: 0, lifecycle: { state: "running" },
  };
  for (const failLookup of [true, false]) {
    const failure = new BridgeRpcError("result unavailable\nretry later", -32000);
    let resultCalls = 0;
    const client = fakeClient({
      "agents.list": () => { if (failLookup) throw failure; return [row]; },
      "agents.result": () => { resultCalls += 1; throw failure; },
    });
    const pi = mockPi();
    registerDemiTools(pi.api, client, fakeTypebox());
    await assert.rejects(invoke(pi, "result", { agent_id: row.name }), (error: unknown) => error === failure);
    assert.equal(resultCalls, failLookup ? 0 : 1);
  }
});

test("native dispatch tools derive nested parents and refuse work beyond max_depth", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-tools-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const agents = new Map<string, FakeAgent>([
    ["director", {
      id: "director", name: "director", role: "director", depth: 0,
      lifecycle: { state: "running" }, status: "idle", openRequests: 1,
      subagentsRunning: 0, cwd: "/repo", usage: { costUsd: 1.25, context: { percent: 30 } },
    }],
  ]);
  const connections = new Set<Socket>();
  const spawnedParents: (string | undefined)[] = [];
  const spawnedModels: (string | undefined)[] = [];
  const spawnedMcp: unknown[] = [];
  const spawnedWorkspaces: unknown[] = [];
  const spawnedEnvironments: Record<string, string>[] = [];
  const sendOrigins: string[] = [];
  const noQueueValues: unknown[] = [];
  const requestLists: { identity?: string; params: Record<string, unknown> }[] = [];
  const answers: Record<string, unknown>[] = [];
  let hideRequests = false;
  let nextAgent = 0;
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    let identity: string | undefined;
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const line = input.slice(0, newline);
        input = input.slice(newline + 1);
        const request = JSON.parse(line) as RpcRecord;
        const params = request.params ?? {};
        if (request.method === "hello") {
          identity = String(params.agentId);
          connections.add(socket);
          send(socket, { id: request.id, result: { daemonVersion: "test", protocolVersion: 4 } });
        } else if (request.method === "agents.spawn") {
          const parent = identity ? agents.get(identity) : undefined;
          const depth = parent ? parent.depth + 1 : 1;
          spawnedParents.push(parent?.id);
          spawnedModels.push(typeof params.model === "string" ? params.model : undefined);
          noQueueValues.push(params.noQueue);
          spawnedMcp.push(params.mcp);
          spawnedWorkspaces.push(params.workspace);
          spawnedEnvironments.push((params.env ?? {}) as Record<string, string>);
          if (depth > 2) {
            send(socket, { id: request.id, error: { code: 1, message: "maximum dispatch depth 2 exceeded (requested depth 3)" } });
            continue;
          }
          const id = `worker-${++nextAgent}`;
          const row: FakeAgent = {
            id, name: String(params.name ?? `w${nextAgent}`), role: "worker",
            ...(parent ? { parentId: parent.id } : {}), depth,
            lifecycle: { state: "starting" }, status: "starting", openRequests: 0,
            subagentsRunning: 0, cwd: String(params.cwd),
          };
          agents.set(id, row);
          send(socket, { id: request.id, result: { id, name: row.name } });
        } else if (request.method === "agents.get") {
          const row = agents.get(String(params.id));
          if (!row) send(socket, { id: request.id, error: { code: 1, message: "unknown agent" } });
          else send(socket, { id: request.id, result: { row, requests: [] } });
        } else if (request.method === "agents.list") {
          send(socket, { id: request.id, result: [...agents.values()] });
        } else if (request.method === "agents.send") {
          const caller = identity ? agents.get(identity) : undefined;
          sendOrigins.push(caller?.role === "director" ? "director" : "agent");
          send(socket, { id: request.id, result: "sent" });
        } else if (request.method === "agents.wait") {
          assert.deepEqual(params.ids, ["worker-1"]);
          assert.equal(params.timeoutMs, 0);
          send(socket, { id: request.id, result: { deliveries: [] } });
        } else if (request.method === "agents.result") {
          assert.equal(params.id, "worker-1");
          assert.equal(params.full, true);
          send(socket, { id: request.id, result: { id: "worker-1", name: "child", turn: 2, status: "done", text: "full answer", truncated: false, settledAt: 1 } });
        } else if (request.method === "requests.list") {
          requestLists.push({ identity, params });
          const selected = !hideRequests && (params.agentId === undefined || params.agentId === "worker-1");
          const form = { mode: "form", message: "Pick", requestedSchema: { type: "object", properties: { answer: { type: "string", enum: ["red", "blue"] } } } };
          const confirm = { mode: "form", message: "Sure?", requestedSchema: { type: "object", properties: { answer: { type: "boolean" } } } };
          const permission = { sessionId: "s", toolCall: { toolCallId: "t" }, options: [{ optionId: "allow", name: "Allow once", kind: "allow_once" }, { optionId: "deny", name: "Reject", kind: "reject_once" }] };
          send(socket, {
            id: request.id,
            result: selected ? [
              { id: "request-1", agentId: "worker-1", createdAt: 1, nativeId: "ui-1", body: { kind: "elicitation", request: form } },
              ...(params.agentId === undefined ? [
                { id: "request-2", agentId: "worker-1", createdAt: 1, nativeId: "ui-2", body: { kind: "elicitation", request: confirm } },
                { id: "request-3", agentId: "worker-1", createdAt: 1, nativeId: "ui-3", body: { kind: "permission", request: permission } },
              ] : []),
            ] : [],
          });
        } else if (request.method === "requests.respond") {
          answers.push(params);
          send(socket, { id: request.id, result: {} });
        } else if (request.method === "agents.stop") {
          const row = agents.get(String(params.id));
          if (row) row.lifecycle = { state: params.mode === "kill" ? "stopped" : "parked" };
          send(socket, { id: request.id, result: {} });
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });

  const directors = mockPi();
  const children = mockPi();
  const grandchildren = mockPi();
  const extensionClients = await Promise.all([
    registerDemiExtension(directors.api, {
      DEMI_AGENT_ID: "director", DEMI_SOCKET: socketPath,
    }, () => {}, fakeTypebox()),
    registerDemiExtension(children.api, {
      DEMI_AGENT_ID: "worker-1", DEMI_SOCKET: socketPath,
    }, () => {}, fakeTypebox()),
    registerDemiExtension(grandchildren.api, {
      DEMI_AGENT_ID: "worker-2", DEMI_SOCKET: socketPath,
    }, () => {}, fakeTypebox()),
  ]);
  assert.ok(extensionClients.every(Boolean));
  assert.deepEqual([...directors.tools.keys()].sort(), ["agents", "answer", "dispatch", "inbox", "remove", "result", "send", "stop", "wait"]);
  directors.emit("session_start");
  children.emit("session_start");
  grandchildren.emit("session_start");

  const providerSymbol = Symbol.for("pi-extensions.subagent.environment-providers.v1");
  const global = globalThis as Record<symbol, unknown>;
  const priorProviders = global[providerSymbol];
  let snapshot = 0;
  global[providerSymbol] = new Map([
    ["mcp", () => ({ PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT: `dispatch-snapshot-${++snapshot}` })],
  ]);

  try {
    await waitFor(() => connections.size === 3, "bridge identities did not connect");
    const child = await invoke(directors, "dispatch", {
      task: "child task", name: "child", model: "provider/model", no_queue: true, mcp: "inherit",
    });
    assert.equal(noQueueValues[0], true, "bridge forwards no_queue as protocol noQueue");
    assert.match(text(child), /child.*starting/);
    const grandchild = await invoke(children, "dispatch", {
      task: "grandchild task", name: "grandchild", mcp: " linear, github ",
    });
    assert.match(text(grandchild), /grandchild.*starting/);
    assert.deepEqual(spawnedParents, ["director", "worker-1"]);
    assert.deepEqual(spawnedModels, ["provider/model", undefined]);
    assert.deepEqual(spawnedMcp, [
      { kind: "inherit" },
      { kind: "names", names: ["linear", "github"] },
    ]);
    assert.deepEqual(spawnedEnvironments.map((env) => env.PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT), [
      "dispatch-snapshot-1",
      "dispatch-snapshot-2",
    ]);
    assert.equal(snapshot, 2, "provider values are collected when dispatch runs");
    assert.equal(agents.get("worker-1")?.depth, 1);
    assert.equal(agents.get("worker-2")?.depth, 2);
    assert.equal(agents.get("worker-2")?.parentId, "worker-1");

    await invoke(directors, "dispatch", { task: "based writer", workspace: "isolated", base: "main" });
    assert.deepEqual(spawnedWorkspaces.at(-1), { kind: "isolated", base: "main" });
    await invoke(directors, "dispatch", { task: "base implies isolated", base: "main" });
    assert.deepEqual(spawnedWorkspaces.at(-1), { kind: "isolated", base: "main" });
    const beforeIncompatible = spawnedWorkspaces.length;
    await assert.rejects(invoke(directors, "dispatch", { task: "bad shared base", workspace: "shared", base: "main" }), /base requires workspace isolated/);
    await assert.rejects(invoke(directors, "dispatch", { task: "bad joined base", workspace: "join:workspace-1", base: "main" }), /base requires workspace isolated/);
    assert.equal(spawnedWorkspaces.length, beforeIncompatible, "incompatible base choices are rejected before dispatch");

    await assert.rejects(
      invoke(grandchildren, "dispatch", { task: "too deep" }),
      /maximum dispatch depth 2 exceeded/,
    );

    const rows = await invoke(directors, "agents");
    assert.match(text(rows), /D director/);
    assert.match(text(rows), /\nchild .*parent director/);
    assert.match(text(rows), /\ngrandchild .*parent worker-1/);
    assert.match(text(rows), /ctx 30%/);
    assert.match(text(rows), /\$1\.25/);
    assert.match(text(rows), /\?1/);

    assert.match(text(await invoke(directors, "send", {
      agent_id: "child", message: "check status", mode: "follow_up",
    })), /child: sent/);
    assert.match(text(await invoke(children, "send", {
      agent_id: "grandchild", message: "nested status",
    })), /grandchild: sent/);
    assert.deepEqual(sendOrigins, ["director", "agent"]);
    assert.match(text(await invoke(directors, "wait", { agent_ids: ["child"], timeout_ms: 0 })), /Nothing settled/);
    assert.match(text(await invoke(directors, "result", { agent_id: "child", full: true })), /turn 2.*done\nfull answer/);

    const inbox = await invoke(directors, "inbox", { agent_ids: ["child"] });
    assert.match(text(inbox), /request-1.*agent worker-1/);
    assert.deepEqual(requestLists.at(-1), { identity: "director", params: { agentId: "worker-1" } });
    const response = { kind: "elicitation", response: { action: "accept", content: { answer: "red" } } };
    assert.match(text(await invoke(directors, "answer", { request_id: "request-1", response })), /answered/);
    assert.deepEqual(answers, [{ requestId: "request-1", response }]);
    assert.match(text(inbox), /answer with: answer \{"request_id":"request-1","answer":<value>\}/);

    // The natural shapes a model tries are wrapped per request kind.
    const accept = { kind: "elicitation", response: { action: "accept", content: { answer: "red" } } };
    const natural: [Record<string, unknown>, unknown][] = [
      [{ request_id: "request-1", answer: "red" }, accept],
      [{ request_id: "request-1", response: "red" }, accept],
      [{ request_id: "request-1", response: { answer: "red" } }, accept],
      [{ request_id: "request-1", response: { kind: "elicitation", response: { answer: "red" } } }, accept],
      [{ request_id: "request-1", response: { action: "accept", content: { answer: "red" } } }, accept],
      [{ request_id: "request-1", content: { answer: "red" } }, accept],
      [{ request_id: "request-1", action: "decline" }, { kind: "elicitation", response: { action: "decline" } }],
      [{ request_id: "request-2", answer: "yes" }, { kind: "elicitation", response: { action: "accept", content: { answer: true } } }],
      [{ request_id: "request-2", content: { answer: "yes" } }, { kind: "elicitation", response: { action: "accept", content: { answer: true } } }],
      [{ request_id: "request-3", option_id: "allow" }, { kind: "permission", response: { outcome: { outcome: "selected", optionId: "allow" } } }],
      [{ request_id: "request-3", answer: "Reject" }, { kind: "permission", response: { outcome: { outcome: "selected", optionId: "deny" } } }],
      [{ request_id: "request-3", action: "cancel" }, { kind: "permission", response: { outcome: { outcome: "cancelled" } } }],
    ];
    for (const [params, expected] of natural) {
      answers.length = 0;
      await invoke(directors, "answer", params);
      assert.deepEqual(answers, [{ requestId: params.request_id, response: expected }], JSON.stringify(params));
    }
    answers.length = 0;
    await assert.rejects(invoke(directors, "answer", { request_id: "request-1" }), /missing answer; expected \{"answer":<value>\}/);
    await assert.rejects(invoke(directors, "answer", { request_id: "request-1", answer: "green" }), /choose one of: red, blue/);
    await assert.rejects(invoke(directors, "answer", { request_id: "request-3", option_id: "maybe" }), /option_id is one of: allow, deny/);
    const missingRequest = await invoke(directors, "answer", { request_id: "gone", answer: "red" });
    assert.match(text(missingRequest), /no longer open in your subtree/);
    assert.deepEqual(answers, [], "refused shapes never reach demid");
    hideRequests = true;
    const lateAnswer = await invoke(directors, "answer", { request_id: "request-1", answer: "red" });
    assert.match(text(lateAnswer), /already answered/);
    assert.deepEqual(answers, [], "a closed request is not answered again");

    assert.match(text(await invoke(children, "stop", { agent_id: "grandchild" })), /grandchild: parked/);
    assert.deepEqual(agents.get("worker-2")?.lifecycle, { state: "parked" });
  } finally {
    if (priorProviders === undefined) delete global[providerSymbol];
    else global[providerSymbol] = priorProviders;
    for (const client of extensionClients) client?.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("native wait honours abort: rejects promptly and closes its own wait connection", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-wait-abort-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const hellos: { kind: unknown; agentId: unknown }[] = [];
  const waits: { socket: Socket; params: Record<string, unknown>; closed: boolean }[] = [];
  let bridgeSocket: Socket | undefined;
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const request = JSON.parse(input.slice(0, newline)) as RpcRecord;
        input = input.slice(newline + 1);
        const params = request.params ?? {};
        if (request.method === "hello") {
          hellos.push({ kind: params.client, agentId: params.agentId });
          if (params.client === "bridge") bridgeSocket = socket;
          send(socket, { id: request.id, result: { daemonVersion: "test", protocolVersion: 4 } });
        } else if (request.method === "agents.wait") {
          // Never reply: only the abort can end this call.
          const entry = { socket, params, closed: false };
          waits.push(entry);
          socket.on("close", () => { entry.closed = true; });
        } else if (request.method === "agents.list") {
          send(socket, { id: request.id, result: [] });
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });
  const pi = mockPi();
  const client = await registerDemiExtension(pi.api, {
    DEMI_AGENT_ID: "director", DEMI_SOCKET: socketPath,
  }, () => {}, fakeTypebox());
  assert.ok(client);
  pi.emit("session_start");
  const wait = pi.tools.get("wait")!;
  try {
    await waitFor(() => bridgeSocket !== undefined, "bridge did not connect");

    const before = hellos.length;
    const aborted = new AbortController();
    aborted.abort();
    await assert.rejects(
      wait.execute("call", { timeout_ms: 120000 }, aborted.signal, undefined, { cwd: "/repo" }),
      /abort/i,
    );
    assert.equal(hellos.length, before, "an already-aborted wait opens no connection");

    const controller = new AbortController();
    const pending = wait.execute("call", { timeout_ms: 120000 }, controller.signal, undefined, { cwd: "/repo" });
    let outcome: string | undefined;
    pending.then(() => { outcome = "resolved"; }, () => { outcome = "rejected"; });
    await waitFor(() => waits.length === 1, "wait never reached the daemon");
    assert.notEqual(waits[0]!.socket, bridgeSocket, "wait uses its own connection");
    assert.deepEqual(hellos.at(-1), { kind: "cli", agentId: "director" },
      "the wait connection is identity-bound but is not a second bridge");
    assert.deepEqual(waits[0]!.params, { timeoutMs: 120000 });
    const started = Date.now();
    controller.abort();
    await assert.rejects(pending, /abort/i);
    assert.equal(outcome, "rejected");
    assert.ok(Date.now() - started < 500, "abort rejects promptly");
    await waitFor(() => waits[0]!.closed, "aborting must close the daemon wait connection");
    assert.equal(bridgeSocket!.destroyed, false, "the shared bridge connection stays open");

    // Stopping the client (Pi session_shutdown) also closes an in-flight wait.
    const orphan = wait.execute("call", {}, undefined, undefined, { cwd: "/repo" });
    await waitFor(() => waits.length === 2, "second wait never reached the daemon");
    client.stop();
    await assert.rejects(orphan, /stopped/);
    await waitFor(() => waits[1]!.closed, "shutdown must close the wait connection");
  } finally {
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("native wait retries across a daemon restart within its timeout and reports an owner message", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-bridge-wait-retry-"));
  const socketPath = join(directory, "demid.sock");
  const sockets = new Set<Socket>();
  const waits: Record<string, unknown>[] = [];
  let refuse = false;
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const request = JSON.parse(input.slice(0, newline)) as RpcRecord;
        input = input.slice(newline + 1);
        const params = request.params ?? {};
        if (request.method === "hello") {
          send(socket, { id: request.id, result: { daemonVersion: "test", protocolVersion: 4 } });
        } else if (request.method === "agents.wait") {
          waits.push(params);
          if (refuse) {
            send(socket, { id: request.id, error: { code: 1, message: "an agent cannot wait on itself" } });
          } else if (waits.length === 1) {
            // The daemon restarts mid-wait: the connection drops unanswered.
            socket.destroy();
          } else {
            send(socket, { id: request.id, result: { deliveries: [], ownerMessage: true } });
          }
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });
  const pi = mockPi();
  const client = await registerDemiExtension(pi.api, {
    DEMI_AGENT_ID: "director", DEMI_SOCKET: socketPath,
  }, () => {}, fakeTypebox());
  assert.ok(client);
  pi.emit("session_start");
  const wait = pi.tools.get("wait")!;
  try {
    const result = await wait.execute("call", { timeout_ms: 60000 }, undefined, undefined, { cwd: "/repo" });
    assert.equal(waits.length, 2, "the dropped wait is asked again");
    assert.equal(waits[0]!.timeoutMs, 60000);
    const retried = waits[1]!.timeoutMs as number;
    assert.ok(retried < 60000 && retried > 50000, `retry keeps the original deadline: ${retried}`);
    assert.match(text(result), /owner sent you a message/);
    assert.doesNotMatch(text(result), /Nothing settled/);

    // A refusal is an answer, not a transport failure: never retried.
    refuse = true;
    await assert.rejects(
      wait.execute("call", { timeout_ms: 1000 }, undefined, undefined, { cwd: "/repo" }),
      /cannot wait on itself/,
    );
    assert.equal(waits.length, 3);

    // With the daemon gone for the whole wait, the tool fails at the deadline.
    refuse = false;
    await closeServer(server, sockets);
    const started = Date.now();
    await assert.rejects(
      wait.execute("call", { timeout_ms: 600 }, undefined, undefined, { cwd: "/repo" }),
      /did not come back within the wait/,
    );
    assert.ok(Date.now() - started < 3000);
  } finally {
    client.stop();
    if (server.listening) await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("native wait captures lifecycle before explicit agent lookup, preserves abort/refusal errors and cleans listeners", async () => {
  const directory = await mkdtemp(join(tmpdir(), "demi-wait-lookup-"));
  const socketPath = join(directory, "d.sock");
  const sockets = new Set<Socket>();
  const waits: Record<string, unknown>[] = [];
  const row: AgentRow = {
    id: "worker-id", name: "worker", role: "worker", depth: 1, harness: "pi",
    cwd: "/repo", lifecycle: { state: "running" }, status: "idle", openRequests: 0,
  };
  let hellos = 0;
  let refuseLookup = false;
  let holdLookup = false;
  let held: { socket: Socket; id: number | undefined } | undefined;
  let onLookupPush: (() => void) | undefined;
  const server = createServer((socket) => {
    sockets.add(socket);
    socket.setEncoding("utf8");
    let input = "";
    socket.on("data", (chunk: string) => {
      input += chunk;
      let newline: number;
      while ((newline = input.indexOf("\n")) !== -1) {
        const request = JSON.parse(input.slice(0, newline)) as RpcRecord;
        input = input.slice(newline + 1);
        if (request.method === "hello") {
          hellos += 1;
          send(socket, { id: request.id, result: { daemonVersion: "test", protocolVersion: 4, capabilities: [] } });
        } else if (request.method === "agents.list") {
          if (holdLookup) held = { socket, id: request.id };
          else if (refuseLookup) send(socket, { id: request.id, error: { code: 1, message: "lookup refused" } });
          else {
            const reply = JSON.stringify({ id: request.id, result: [row] });
            // One write: client resolves the list, then handles the push in
            // the same receive turn, before the tool's lookup continuation.
            const push = onLookupPush ? `${JSON.stringify({ method: "lagged" })}\n` : "";
            socket.write(`${reply}\n${push}`);
          }
        } else if (request.method === "agents.wait") {
          waits.push(request.params ?? {});
          send(socket, { id: request.id, result: { deliveries: [] } });
        }
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socketPath, resolve);
  });
  const pi = mockPi();
  const client = createBridgeClient({ socketPath, agentId: "director" });
  registerDemiTools(pi.api, client, fakeTypebox());
  const wait = pi.tools.get("wait")!;
  const unsubscribe = client.onNotification((notification) => {
    if (notification.method !== "lagged") return;
    const action = onLookupPush;
    onLookupPush = undefined;
    action?.();
  });
  client.start();
  try {
    const previousSession = client.shutdownSignal;
    onLookupPush = () => { client.stop(); client.start(); };
    await assert.rejects(
      wait.execute("call", { agent_ids: ["worker"], timeout_ms: 0 }, undefined, undefined, { cwd: "/repo" }),
      /stopped/,
    );
    await waitFor(() => hellos === 2, "replacement session did not connect");
    assert.equal(waits.length, 0, "the old tool must not enter the new session's wait");
    assert.equal(previousSession.aborted, true);
    assert.equal(client.shutdownSignal.aborted, false);
    assert.equal(getEventListeners(previousSession, "abort").length, 0, "cancelled lookup removed its listener");

    refuseLookup = true;
    await assert.rejects(
      wait.execute("call", { agent_ids: ["worker"], timeout_ms: 0 }, undefined, undefined, { cwd: "/repo" }),
      (error: unknown) => error instanceof BridgeRpcError && error.code === 1 && error.message === "lookup refused",
    );
    refuseLookup = false;
    assert.equal(getEventListeners(client.shutdownSignal, "abort").length, 0, "failed lookup removed its listener");

    holdLookup = true;
    const controller = new AbortController();
    const reason = new Error("owner cancelled lookup");
    const pending = wait.execute("call", { agent_ids: ["worker"], timeout_ms: 0 }, controller.signal, undefined, { cwd: "/repo" });
    const rejected = assert.rejects(pending, (error: unknown) => error === reason);
    await waitFor(() => held !== undefined, "lookup did not reach the daemon");
    controller.abort(reason);
    await rejected; // Prompt cancellation does not wait for the shared RPC reply.
    assert.equal(waits.length, 0);
    assert.equal(client.shutdownSignal.aborted, false);
    assert.ok(held);
    send(held.socket, { id: held.id, error: { code: 1, message: "late lookup refusal" } });
    holdLookup = false;

    assert.match(text(await wait.execute("call", { agent_ids: ["worker"], timeout_ms: 0 }, undefined, undefined, { cwd: "/repo" })), /Nothing settled/);
    assert.deepEqual(waits, [{ ids: ["worker-id"], timeoutMs: 0 }], "only a new tool may claim in the replacement session");
    assert.equal(getEventListeners(client.shutdownSignal, "abort").length, 0, "successful lookup removed its listener");
  } finally {
    unsubscribe();
    client.stop();
    await closeServer(server, sockets);
    await rm(directory, { recursive: true, force: true });
  }
});

test("native wait doubles retry backoff to its cap and clips it to the original deadline", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1000 });
  const timeouts: (number | null | undefined)[] = [];
  const client = fakeClient({
    "agents.wait": (params) => {
      timeouts.push(params.timeoutMs);
      throw new BridgeDisconnectedError();
    },
  });
  const pi = mockPi();
  registerDemiTools(pi.api, client, fakeTypebox());
  const pending = invoke(pi, "wait", { timeout_ms: 6000 });
  const rejected = assert.rejects(pending, /did not come back within the wait/);
  await new Promise<void>((resolve) => setImmediate(resolve));
  for (const delay of [250, 500, 1000, 2000, 2000, 250]) {
    const calls = timeouts.length;
    context.mock.timers.tick(delay - 1);
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.equal(timeouts.length, calls, "no retry before the backoff ends");
    context.mock.timers.tick(1);
    await new Promise<void>((resolve) => setImmediate(resolve));
    assert.equal(timeouts.length, calls + 1);
  }
  await rejected;
  assert.deepEqual(timeouts, [6000, 5750, 5250, 4250, 2250, 250, 0]);
  assert.equal(getEventListeners(client.shutdownSignal, "abort").length, 0);
});

test("native wait preserves omitted and zero timeouts without retrying an expired wait", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1000 });
  const paramsSeen: unknown[] = [];
  let disconnected = false;
  const client = fakeClient({
    "agents.wait": (params) => {
      paramsSeen.push(params);
      if (disconnected) throw new BridgeDisconnectedError();
      return { deliveries: [] };
    },
  });
  const pi = mockPi();
  registerDemiTools(pi.api, client, fakeTypebox());
  await invoke(pi, "wait");
  await invoke(pi, "wait", { timeout_ms: 0 });
  disconnected = true;
  await assert.rejects(invoke(pi, "wait", { timeout_ms: 0 }), /did not come back within the wait/);
  context.mock.timers.tick(120000);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(paramsSeen, [{}, { timeoutMs: 0 }, { timeoutMs: 0 }]);
});

test("native wait stop cancels retry backoff and restarting cannot revive the old wait", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1000 });
  let calls = 0;
  const client = fakeClient({
    "agents.wait": () => {
      if (++calls === 1) throw new BridgeDisconnectedError();
      return { deliveries: [], ownerMessage: true };
    },
  });
  const pi = mockPi();
  registerDemiTools(pi.api, client, fakeTypebox());
  const wait = pi.tools.get("wait")!;
  const pending = wait.execute("call", { timeout_ms: 60000 }, undefined, undefined, { cwd: "/repo" });
  let outcome: unknown;
  const readOutcome = (): unknown => outcome;
  void pending.then((value) => { outcome = value; }, (error: unknown) => { outcome = error; });
  // Drain the rejected call's microtasks without advancing the retry timer.
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(calls, 1);
  assert.equal(readOutcome(), undefined, "the first disconnected call is now in backoff");
  const previousSession = client.shutdownSignal;
  client.stop();
  client.start(); // A new session must never revive the captured old signal.
  await new Promise<void>((resolve) => setImmediate(resolve));
  const stopped = readOutcome();
  assert.ok(stopped instanceof Error);
  assert.match(stopped.message, /stopped/);
  await assert.rejects(pending, /stopped/);
  assert.equal(previousSession.aborted, true);
  assert.equal(client.shutdownSignal.aborted, false);
  context.mock.timers.tick(2000);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(calls, 1, "shutdown cancelled the retry instead of claiming a later result");
  assert.match(text(await wait.execute("call", {}, undefined, undefined, { cwd: "/repo" })), /owner sent you a message/);
  assert.equal(calls, 2, "a new session can make its own independent wait");
});

test("native wait abort cancels backoff but a later wait still reconnects within its original deadline", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1000 });
  const timeouts: (number | null | undefined)[] = [];
  let drop = true;
  const client = fakeClient({
    "agents.wait": (params) => {
      timeouts.push(params.timeoutMs);
      if (drop) { drop = false; throw new BridgeDisconnectedError(); }
      return { deliveries: [], ownerMessage: true };
    },
  });
  const pi = mockPi();
  registerDemiTools(pi.api, client, fakeTypebox());
  const wait = pi.tools.get("wait")!;
  const controller = new AbortController();
  const reason = new Error("owner aborted wait");
  const pending = wait.execute("call", { timeout_ms: 60000 }, controller.signal, undefined, { cwd: "/repo" });
  const rejected = assert.rejects(pending, (error: unknown) => error === reason);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(timeouts, [60000]);
  controller.abort(reason);
  await rejected;
  context.mock.timers.tick(2000);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(timeouts, [60000], "an aborted backoff cannot open another wait");
  assert.equal(client.shutdownSignal.aborted, false, "user abort does not stop the session");

  drop = true;
  const next = wait.execute("call", { timeout_ms: 60000 }, undefined, undefined, { cwd: "/repo" });
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.deepEqual(timeouts, [60000, 60000]);
  context.mock.timers.tick(250);
  assert.match(text(await next), /owner sent you a message/);
  assert.deepEqual(timeouts, [60000, 60000, 59750], "retry uses the remaining time, not a new deadline");
});

test("native remove resolves the agent, keeps or forgets its workspace and reports refusals", async () => {
  const rows: AgentRow[] = [
    { id: "01DONE", name: "done", role: "worker", harness: "pi", depth: 1, cwd: "/repo", status: "idle", openRequests: 0, lifecycle: { state: "stopped", reason: "user" } },
    { id: "01LIVE", name: "live", role: "worker", harness: "pi", depth: 1, cwd: "/repo", status: "idle", openRequests: 0, lifecycle: { state: "running" } },
  ];
  const calls: { method: string; params?: object }[] = [];
  const client = fakeClient({
    "agents.list": () => rows,
    "agents.remove": (params) => {
      calls.push({ method: "agents.remove", params });
      if (params?.id === "01LIVE") throw new Error("the agent has a live shim or active lease; stop it before removal");
      return params?.workspace === "forget"
        ? { workspaceId: "ws", workspacePath: "/ws/demi-done", jjWorkspace: "demi-done", workspaceForgotten: true,
            keptEdits: { commit: "abc123", files: ["a.rs"] } }
        : { workspaceId: "ws", workspacePath: "/ws/demi-done", jjWorkspace: "demi-done", workspaceForgotten: false };
    },
  });
  const pi = mockPi();
  registerDemiTools(pi.api, client, fakeTypebox());

  const kept = await invoke(pi, "remove", { agent_id: "done" });
  assert.equal(text(kept), "done: removed\nworkspace kept: demi-done@ in /ws/demi-done");
  assert.deepEqual(calls.at(-1), { method: "agents.remove", params: { id: "01DONE", workspace: "keep" } });

  const forgotten = await invoke(pi, "remove", { agent_id: "01DO", forget_workspace: true });
  assert.equal(
    text(forgotten),
    "done: removed\nworkspace forgotten (/ws/demi-done)\nunsaved edits kept in commit abc123 (a.rs)",
  );
  assert.deepEqual(calls.at(-1), { method: "agents.remove", params: { id: "01DONE", workspace: "forget" } });

  await assert.rejects(invoke(pi, "remove", { agent_id: "live" }), /stop it before removal/);
});
