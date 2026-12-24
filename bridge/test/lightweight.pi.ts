// Optional Pi CLI validation and TypeBox-backed bridge checks, entirely offline.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import test from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { BridgeUncertainError, type BridgeClient } from "../src/client.ts";
import { method } from "../src/protocol.ts";
import { registerDemiTools } from "../src/tools.ts";

const LEAD = "01M9TH53D35HVPVBX1WZAYQTH5";
const PARENT = "01M9TH53D35HVPVBX1WZAYQTH6";
const IMPLEMENTER = "01M9TH53D35HVPVBX1WZAYQTH7";
const PROVIDERS = Symbol.for("pi-extensions.subagent.environment-providers.v1");
const MCP_SNAPSHOT_ENV = "PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT";
const WORKER_TOOLS = ["agents", "answer", "artifact_publish", "board_post", "board_read", "cleanup_plan", "dispatch", "inbox", "remove", "result", "send", "send_ready", "stop", "wait"];

test("ordinary worker tools send to a parent and dispatch only the requested placement", async (t) => {
  const root = globalThis as Record<symbol, unknown>;
  const old = root[PROVIDERS];
  const snapshot = JSON.stringify({ version: 1, servers: [{ name: "fixture", identity: "0123456789abcdef" }] });
  root[PROVIDERS] = new Map([["fixture", () => ({ [MCP_SNAPSHOT_ENV]: snapshot })]]);
  t.after(() => { if (old === undefined) delete root[PROVIDERS]; else root[PROVIDERS] = old; });
  const tools = new Map<string, (...args: any[]) => Promise<unknown>>();
  const handlers: string[] = [];
  const pi = {
    on: (event: string) => handlers.push(event),
    registerTool: ({ name, execute }: { name: string; execute: (...args: any[]) => Promise<unknown> }) => tools.set(name, execute),
  } as unknown as ExtensionAPI;
  const calls: unknown[] = [];
  let loseReply = false;
  const client = { callWith: async (rpc: string, params: object) => {
    calls.push({ rpc, params });
    if (rpc === method.AGENTS_RESOLVE) return { id: PARENT, name: "director" };
    if (rpc === method.AGENTS_SEND) return "started";
    if (rpc === method.AGENTS_SPAWN) {
      if (loseReply) throw new BridgeUncertainError(method.AGENTS_SPAWN);
      return { id: IMPLEMENTER, name: "implementer" };
    }
    if (rpc === method.AGENTS_GET) throw new Error("no row yet");
    throw new Error(`unexpected call ${rpc}`);
  } } as unknown as BridgeClient;
  registerDemiTools(pi, client, false, "/stage");
  assert.deepEqual([...tools.keys()].sort(), WORKER_TOOLS);
  assert.ok(!handlers.includes("tool_call"));
  assert.ok(!handlers.includes("user_bash"));
  await tools.get("send")!("1", { agent_id: "director", message: "A parent update" });
  assert.deepEqual(calls.splice(0), [
    { rpc: method.AGENTS_RESOLVE, params: { agent: "director" } },
    { rpc: method.AGENTS_SEND, params: { id: PARENT, text: "A parent update", mode: "auto" } },
  ]);
  const dispatch = tools.get("dispatch")!;
  const cwd = "/repo with spaces";
  const task = "Implement the agreed change";
  const base = "commit_id(abc)";
  const callDispatch = (params: object) => dispatch("2", params, undefined, undefined, { cwd: "/private/scratch" });
  const result = await callDispatch({ task, cwd, workspace: "isolated", base });
  assert.deepEqual(result, {
    content: [{ type: "text", text: `implementer: accepted (id ${IMPLEMENTER}); current status unavailable: no row yet. Check agents.` }],
    details: { id: IMPLEMENTER, name: "implementer", accepted: true, rowUnavailable: true },
  });
  assert.deepEqual(calls.splice(0), [
    { rpc: method.AGENTS_SPAWN, params: {
      role: "worker", cwd, task, workspace: { kind: "isolated", base }, env: { [MCP_SNAPSHOT_ENV]: snapshot },
      model: undefined, thinking: undefined, tools: undefined, mcp: undefined, name: undefined, noQueue: undefined,
    } },
    { rpc: method.AGENTS_GET, params: { id: IMPLEMENTER } },
  ]);
  loseReply = true;
  await assert.rejects(callDispatch({ task }), /did not replay/);
  assert.deepEqual(calls, [{ rpc: method.AGENTS_SPAWN, params: {
    role: "worker", cwd: "/private/scratch", task, env: { [MCP_SNAPSHOT_ENV]: snapshot }, workspace: undefined,
    model: undefined, thinking: undefined, tools: undefined, mcp: undefined, name: undefined, noQueue: undefined,
  } }]);
});

test("an exact agent ID never follows a matching name, even after that ID disappears", async () => {
  type Tool = (id: string, args: { agent_id: string; message?: string }) => Promise<unknown>;
  const tools = new Map<string, Tool>();
  const pi = {
    on: () => {},
    registerTool: ({ name, execute }: { name: string; execute: Tool }) => tools.set(name, execute),
  } as unknown as ExtensionAPI;
  const actions: string[] = [];
  let present = true;
  const client = { callWith: async (rpc: string, params: { id?: string }) => {
    if (rpc === method.AGENTS_RESOLVE) return { name: IMPLEMENTER, id: LEAD };
    assert.equal(params.id, IMPLEMENTER);
    if (rpc === method.AGENTS_GET) {
      if (!present) throw new Error("target gone");
      return { row: { id: IMPLEMENTER, name: "intended" } };
    }
    actions.push(rpc);
    if (rpc === method.AGENTS_SEND) return "sent";
    if (rpc === method.AGENTS_SEND_READY) return "ready";
    if (rpc === method.AGENTS_CLEANUP_PLAN) return { agentId: IMPLEMENTER, workspace: "joined", next: "removeKeep" };
    if (rpc === method.AGENTS_REMOVE) return { workspaceForgotten: false };
    throw new Error(`unexpected call ${rpc}`);
  } } as unknown as BridgeClient;
  registerDemiTools(pi, client, false);
  const names = ["send", "send_ready", "cleanup_plan", "remove"];
  const run = (name: string) => tools.get(name)!("tool", {
    agent_id: IMPLEMENTER.toLowerCase(), ...(name === "send" ? { message: "hello" } : {}),
  });
  for (const name of names) await run(name);
  present = false;
  for (const name of names) await assert.rejects(run(name), /target gone/);
  assert.deepEqual(actions, [method.AGENTS_SEND, method.AGENTS_SEND_READY, method.AGENTS_CLEANUP_PLAN, method.AGENTS_REMOVE]);
});

test("Pi uses the actual scratch cwd and ordinary tools; owner denials still work", {
  skip: !process.env.DEMI_TEST_PI_CLI,
  timeout: 30_000,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "demi-lead-pi-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const home = join(dir, "home"), agent = join(dir, "agent");
  const scratch = join(dir, "private", "planning"), repo = join(dir, "source checkout");
  await Promise.all([mkdir(home), mkdir(scratch, { recursive: true }),
    mkdir(join(agent, "extensions"), { recursive: true }), mkdir(join(repo, ".pi", "extensions"), { recursive: true }),
    mkdir(join(scratch, ".pi", "extensions"), { recursive: true })]);
  const inspect = join(dir, "inspect.ts");
  const repoMarker = join(dir, "repo-loaded"), scratchMarker = join(dir, "scratch-loaded");
  const projectExtension = (marker: string) => `import { writeFileSync } from "node:fs";
export default () => writeFileSync(${JSON.stringify(marker)}, "loaded");`;
  await Promise.all([
    writeFile(join(agent, "settings.json"), JSON.stringify({ defaultProjectTrust: "always", defaultProvider: "fixture", defaultModel: "offline" })),
    writeFile(join(agent, "extensions", "worker.ts"), `import { Type } from ${JSON.stringify(import.meta.resolve("typebox"))};
export default (pi) => {
  pi.registerProvider("fixture", { name: "Offline fixture", api: "fixture-script", baseUrl: "script://offline/no-network",
    apiKey: "offline-fixture-token", models: [{ id: "offline", name: "Offline fixture", reasoning: false,
      input: ["text"], cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 4096, maxTokens: 512 }] });
  pi.registerTool({ name: "fixture_user", label: "Fixture user tool", description: "Synthetic user tool", exposure: "direct",
    parameters: Type.Object({}), async execute() { return {content: [{ type: "text", text: "synthetic" }]}; } });
};`),
    writeFile(join(repo, ".pi", "extensions", "local.ts"), projectExtension(repoMarker)),
    writeFile(join(scratch, ".pi", "extensions", "local.ts"), projectExtension(scratchMarker)),
    writeFile(inspect, `import loadBridge from ${JSON.stringify(fileURLToPath(new URL("../src/index.ts", import.meta.url)))};
export default async (pi) => {
  await loadBridge(pi);
  pi.registerCommand("inspect-worker", { handler: (_, ctx) => ctx.ui.setStatus("fixture-tools", JSON.stringify({
    cwd: ctx.cwd, active: pi.getActiveTools().sort(), registered: pi.getAllTools().map(({ name }) => name).sort()
  })) });
};`),
  ]);

  const runPi = async (scenario: string, cwd: string, extraArgs: string[]) => {
    const child = spawn(process.env.DEMI_TEST_PI_CLI!, [
      ...extraArgs, "--mode", "rpc", "--session", join(dir, `${scenario}.jsonl`), "--session-dir", dir, "--extension", inspect,
    ], { cwd, timeout: 10_000, env: {
      PATH: process.env.PATH, HOME: home, XDG_CACHE_HOME: join(dir, "cache"), XDG_CONFIG_HOME: join(dir, "config"),
      XDG_DATA_HOME: join(dir, "data"), XDG_STATE_HOME: join(dir, "state"), TMPDIR: dir,
      PI_OFFLINE: "1", PI_SKIP_VERSION_CHECK: "1", PI_CODING_AGENT_DIR: agent,
      DEMI_ROLE: "worker", DEMI_AGENT_ID: LEAD, DEMI_PARENT_ID: PARENT, DEMI_SOCKET: join(dir, "unused.sock"),
      // An old inherited marker must not change the new bridge's tool surface.
      DEMI_LIGHTWEIGHT_LEAD: "1", DEMI_PROJECT_REPOSITORY: repo, DEMI_ARTIFACT_STAGE: join(dir, "stage"),
    } });
    const exited = once(child, "exit");
    let stderr = "";
    child.stderr.setEncoding("utf8").on("data", (chunk: string) => { stderr += chunk; });
    const stream = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
    const until = async (matches: (row: Record<string, unknown>) => boolean) => {
      for (;;) {
        const { value: line, done } = await stream.next();
        assert.equal(done, false, `Pi closed before expected response: ${stderr}`);
        const row = JSON.parse(line);
        if (matches(row)) return row;
      }
    };
    const send = (row: object) => child.stdin.write(`${JSON.stringify(row)}\n`);
    try {
      send({ id: "state", type: "get_state" });
      const state = await until((row) => row.type === "response" && row.id === "state");
      assert.equal(state.success, true);
      send({ id: "inspect", type: "prompt", message: "/inspect-worker" });
      const catalog = await until((row) => row.type === "extension_ui_request" && row.statusKey === "fixture-tools");
      return { model: state.data.model?.provider, ...JSON.parse(catalog.statusText) } as {
        model?: string; cwd: string; active: string[]; registered: string[];
      };
    } finally {
      child.stdin.end();
      const [code] = await exited;
      assert.equal(code, 0, `Pi exited unsuccessfully: ${stderr}`);
    }
  };

  const ordinary = await runPi("scratch", scratch, ["--no-approve"]);
  assert.equal(ordinary.cwd, await realpath(scratch));
  assert.equal(ordinary.model, "fixture");
  for (const name of ["read", "edit", "write", "bash", "fixture_user", ...WORKER_TOOLS]) assert.ok(ordinary.active.includes(name), name);
  for (const name of ["director_create", "prior_sessions", "request_workspace"]) assert.ok(!ordinary.registered.includes(name), name);
  await assert.rejects(access(repoMarker), { code: "ENOENT" });
  await assert.rejects(access(scratchMarker), { code: "ENOENT" });

  const excludes = await runPi("owner-excludes-tools", scratch, ["--no-approve", "--exclude-tools", "fixture_user,write"]);
  for (const name of ["fixture_user", "write"]) assert.ok(!excludes.active.includes(name), name);
  assert.ok(excludes.active.includes("dispatch"));
  const noExtensions = await runPi("owner-disables-discovery", scratch, ["--no-approve", "-ne"]);
  assert.notEqual(noExtensions.model, "fixture");
  assert.ok(!noExtensions.registered.includes("fixture_user"));
  assert.ok(noExtensions.active.includes("dispatch"));

  // Explicit owner approval can load scratch-local resources; it still
  // never loads the unrelated bound source by using a hint as cwd.
  await runPi("owner-approves-scratch", scratch, ["--approve"]);
  await access(scratchMarker);
  // Positive trust control in the real source cwd, not merely a fixture that
  // fails to load in both paths. An explicit owner denial still wins there.
  await runPi("owner-declines-local-trust", repo, ["--no-approve"]);
  await assert.rejects(access(repoMarker), { code: "ENOENT" });
  await runPi("source-trusted-control", repo, []);
  await access(repoMarker);
});
