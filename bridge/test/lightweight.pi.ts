// Optional Pi/TypeBox integration checks, provisioned like the SDK journeys.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import test from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { BridgeUncertainError, type BridgeClient } from "../src/client.ts";
import { method } from "../src/protocol.ts";
import { registerDemiTools, registerLightweightGate } from "../src/tools.ts";

const IMPLEMENTER = "01M9TH53D35HVPVBX1WZAYQTH5";
const LEAD_TOOLS = ["agents", "ls", "read", "request_workspace", "result", "send", "wait"];

test("native workspace request builds a fixed isolated spawn and never retries uncertainty", async () => {
  const registered = new Map<string, (id: string, params: object) => Promise<unknown>>();
  const handlers = new Map<string, (event: object) => unknown>();
  const pi = {
    registerTool: ({ name, execute }: { name: string; execute: (id: string, params: object) => Promise<unknown> }) => registered.set(name, execute),
    on: (event: string, handler: (event: object) => unknown) => handlers.set(event, handler),
  } as unknown as ExtensionAPI;
  const calls: unknown[] = [];
  let loseReply = false;
  const client = {
    callWith: async (rpc: string, params: object) => {
      calls.push({ rpc, params });
      if (rpc === method.AGENTS_SPAWN) {
        if (loseReply) throw new BridgeUncertainError(method.AGENTS_SPAWN);
        return { id: IMPLEMENTER, name: "implementer" };
      }
      if (rpc === method.AGENTS_SEND) return "started";
      if (rpc === method.AGENTS_RESULT) return null;
      throw new Error(`Unexpected call ${rpc}`);
    },
  } as unknown as BridgeClient;
  registerLightweightGate(pi);
  registerDemiTools(pi, client, false, "/stage", true);
  assert.deepEqual([...registered.keys()].sort(), LEAD_TOOLS.filter((name) => name !== "read" && name !== "ls"));
  const gate = handlers.get("tool_call")!;
  for (const toolName of ["edit", "write", "bash", "codemode", "mcp__test__invoke", "dispatch", "other", "artifact_publish"]) {
    assert.match(JSON.stringify(gate({ toolName })), /"block":true/);
  }
  assert.equal(gate({ toolName: "read" }), undefined);
  assert.equal(gate({ toolName: "request_workspace" }), undefined);
  assert.match(JSON.stringify(gate({ toolName: "request_workspace", parentToolCallId: "proxy" })), /"block":true/);

  const request = registered.get("request_workspace")!;
  for (const params of [{ repo: ".", task: "implement" }, { repo: "/repo", task: " " }, { repo: "/repo", task: "implement", base: " " }]) {
    await assert.rejects(request("1", params));
  }
  await assert.rejects(registered.get("send")!("1", { agent_id: "implementer", message: "test" }), /exact implementation worker ID/);
  assert.deepEqual(calls, []);
  const input = { repo: "/repo with spaces", task: "Implement the agreed change", base: "commit_id(abc)" };
  const receipt = await request("2", { ...input, workspace: "shared", cwd: "/wrong", env: { PATH: "/override" } });
  assert.match(JSON.stringify(receipt), new RegExp(IMPLEMENTER));
  assert.deepEqual(calls, [{ rpc: method.AGENTS_SPAWN, params: {
    role: "worker", cwd: input.repo, task: input.task, workspace: { kind: "isolated", base: input.base },
  } }]);
  loseReply = true;
  await assert.rejects(request("3", { repo: "/repo", task: input.task }), /did not replay it.*Check agents/);
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1], { rpc: method.AGENTS_SPAWN, params: {
    role: "worker", cwd: "/repo", task: input.task, workspace: { kind: "isolated" },
  } });
  await registered.get("send")!("4", { agent_id: IMPLEMENTER.toLowerCase(), message: "Continue" });
  await registered.get("result")!("5", { agent_id: IMPLEMENTER });
  assert.deepEqual(calls.slice(2), [
    { rpc: method.AGENTS_SEND, params: { id: IMPLEMENTER, text: "Continue", mode: "auto" } },
    { rpc: method.AGENTS_RESULT, params: { id: IMPLEMENTER, full: false } },
  ]);
});

test("Pi CLI keeps configured models but excludes discovery and native shell", {
  skip: !process.env.DEMI_TEST_PI_CLI,
  timeout: 15_000,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "demi-lead-pi-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const home = join(dir, "home"), agent = join(dir, "agent"), cwd = join(dir, "project");
  const discoveredGlobal = join(dir, "global-loaded"), discoveredProject = join(dir, "project-loaded");
  const mcpStarted = join(dir, "mcp-started"), shellRan = join(dir, "shell-ran");
  await Promise.all([mkdir(home), mkdir(join(agent, "extensions"), { recursive: true }), mkdir(join(cwd, ".pi", "extensions"), { recursive: true })]);
  const markerExt = (path: string) => `import { writeFileSync } from "node:fs"; export default () => writeFileSync(${JSON.stringify(path)}, "loaded");`;
  const inspect = join(dir, "inspect.ts");
  await Promise.all([
    writeFile(join(agent, "extensions", "global.ts"), markerExt(discoveredGlobal)),
    writeFile(join(cwd, ".pi", "extensions", "project.ts"), markerExt(discoveredProject)),
    writeFile(join(agent, "settings.json"), JSON.stringify({
      defaultProjectTrust: "always", defaultTools: ["bash", "write", "edit", "codemode"],
      defaultProvider: "fixture", defaultModel: "fixture-model", enabledModels: ["fixture/fixture-model"],
    })),
    writeFile(join(agent, "models.json"), JSON.stringify({ providers: { fixture: {
      baseUrl: "http://127.0.0.1:1/v1", api: "openai-completions", apiKey: "not-a-credential",
      models: [{ id: "fixture-model" }],
    } } })),
    writeFile(join(agent, "mcp.json"), JSON.stringify({ mcpServers: { marker: {
      command: process.execPath, args: ["-e", `require('node:fs').writeFileSync(${JSON.stringify(mcpStarted)}, 'started')`],
    } } })),
    // A test-only entry wraps the real bridge and adds one native introspection
    // command; invoking it never starts a model turn.
    writeFile(inspect, `import loadBridge from ${JSON.stringify(fileURLToPath(new URL("../src/index.ts", import.meta.url)))};
export default async (pi) => {
  await loadBridge(pi);
  pi.registerCommand("inspect-lead", { handler: (_, ctx) => ctx.ui.setStatus("fixture-tools", JSON.stringify({
    all: pi.getAllTools().map(({ name }) => name).sort(), active: pi.getActiveTools().sort()
  })) });
};`),
  ]);
  const child = spawn(process.env.DEMI_TEST_PI_CLI!, [
    "--mode", "rpc", "--session", join(dir, "pi.jsonl"), "--session-dir", dir, "--extension", inspect,
    "--no-extensions", "--no-mcp", "--no-approve", "--no-skills", "--no-prompt-templates", "--no-themes", "--no-context-files",
    "--tools", LEAD_TOOLS.join(","), "--exclude-tools", "mcp__*",
  ], { cwd, timeout: 10_000, env: {
    PATH: process.env.PATH, HOME: home, XDG_CACHE_HOME: join(dir, "cache"), XDG_CONFIG_HOME: join(dir, "config"),
    XDG_DATA_HOME: join(dir, "data"), XDG_STATE_HOME: join(dir, "state"), TMPDIR: dir,
    PI_OFFLINE: "1", PI_SKIP_VERSION_CHECK: "1", PI_CODING_AGENT_DIR: agent,
    DEMI_ROLE: "worker", DEMI_AGENT_ID: IMPLEMENTER, DEMI_SOCKET: join(dir, "unused.sock"), DEMI_LIGHTWEIGHT_LEAD: "1",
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
    assert.equal(state.data.model.provider, "fixture");
    assert.equal(state.data.model.id, "fixture-model");
    send({ id: "inspect", type: "prompt", message: "/inspect-lead" });
    const catalog = await until((row) => row.type === "extension_ui_request" && row.statusKey === "fixture-tools");
    assert.deepEqual(JSON.parse(catalog.statusText), { all: LEAD_TOOLS, active: LEAD_TOOLS });
    send({ id: "shell", type: "bash", command: `touch ${JSON.stringify(shellRan)}` });
    const shell = await until((row) => row.type === "response" && row.id === "shell");
    assert.equal(shell.data.exitCode, 1);
    assert.match(shell.data.output, /inspect and coordinate only/);
    for (const path of [discoveredGlobal, discoveredProject, mcpStarted, shellRan]) {
      await assert.rejects(access(path), { code: "ENOENT" });
    }
  } finally {
    child.stdin.end();
    await exited;
  }
});
