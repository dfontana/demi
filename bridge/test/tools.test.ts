import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer, type Server, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerDemiExtension } from "../src/index.ts";
import type { SchemaBuilder } from "../src/tools.ts";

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
    Optional: (schema: unknown) => schema,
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
  const spawnedProfiles: (string | undefined)[] = [];
  const spawnedMcp: unknown[] = [];
  const spawnedEnvironments: Record<string, string>[] = [];
  const sendOrigins: string[] = [];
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
          spawnedProfiles.push(typeof params.profile === "string" ? params.profile : undefined);
          spawnedMcp.push(params.mcp);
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
  assert.deepEqual([...directors.tools.keys()].sort(), ["agents", "dispatch", "send", "stop"]);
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
      task: "child task", name: "child", profile: "implementer", mcp: "inherit",
    });
    assert.match(text(child), /child.*starting/);
    const grandchild = await invoke(children, "dispatch", {
      task: "grandchild task", name: "grandchild", mcp: " linear, github ",
    });
    assert.match(text(grandchild), /grandchild.*starting/);
    assert.deepEqual(spawnedParents, ["director", "worker-1"]);
    assert.deepEqual(spawnedProfiles, ["implementer", undefined]);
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

    await assert.rejects(
      invoke(grandchildren, "dispatch", { task: "too deep" }),
      /maximum dispatch depth 2 exceeded/,
    );

    const rows = await invoke(directors, "agents");
    assert.match(text(rows), /D director/);
    assert.match(text(rows), /\n  child/);
    assert.match(text(rows), /\n    grandchild/);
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
