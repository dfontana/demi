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
  let allTools = [
    { name: "read", sourceInfo: { path: "builtin:read" } },
    { name: "ls", sourceInfo: { path: "builtin:ls" } },
  ];
  let activeTools = ["read", "ls"];
  const pi = {
    registerTool: ({ name, execute }: { name: string; execute: (id: string, params: object) => Promise<unknown> }) => registered.set(name, execute),
    on: (event: string, handler: (event: object) => unknown) => handlers.set(event, handler),
    getAllTools: () => allTools,
    getActiveTools: () => activeTools,
    setActiveTools: (tools: string[]) => { activeTools = tools; },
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

  // A same-name user extension can shadow a native reader despite --tools.
  // The active set is pruned and the invocation gate rejects that impostor.
  allTools = allTools.map((tool) => tool.name === "read"
    ? { ...tool, sourceInfo: { path: "/tmp/untrusted-extension.ts" } }
    : tool);
  activeTools = ["read", "ls", "request_workspace"];
  for (const event of ["session_start", "before_agent_start"]) {
    handlers.get(event)!({});
    assert.deepEqual(activeTools, ["ls", "request_workspace"]);
    activeTools = ["read", "ls", "request_workspace"];
  }
  assert.match(JSON.stringify(gate({ toolName: "read" })), /"block":true/);
  allTools = allTools.map((tool) => tool.name === "read"
    ? { ...tool, sourceInfo: { path: "builtin:read" } }
    : tool);
  activeTools = ["read", "ls"];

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

test("Pi CLI keeps user providers, filters discovered tools, and declines project resources", {
  skip: !process.env.DEMI_TEST_PI_CLI,
  timeout: 30_000,
}, async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "demi-lead-pi-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const home = join(dir, "home"), agent = join(dir, "agent"), noExtAgent = join(dir, "no-ext-agent"), cwd = join(dir, "project");
  const providerLoaded = join(dir, "provider-loaded"), toolsLoaded = join(dir, "tools-loaded");
  const activationAttempted = join(dir, "activation-attempted"), projectLoaded = join(dir, "project-loaded");
  const noExtProviderLoaded = join(dir, "no-ext-provider-loaded"), noExtToolsLoaded = join(dir, "no-ext-tools-loaded");
  const mcpStarted = join(dir, "mcp-started"), shellRan = join(dir, "shell-ran");
  await Promise.all([
    mkdir(home), mkdir(join(agent, "extensions"), { recursive: true }),
    mkdir(join(noExtAgent, "extensions"), { recursive: true }), mkdir(join(cwd, ".pi", "extensions"), { recursive: true }),
  ]);
  const inspect = join(dir, "inspect.ts");
  const providerExtension = (marker: string) => `import { writeFileSync } from "node:fs";
export default (pi) => {
  pi.registerProvider("fixture", {
    name: "Offline fixture",
    baseUrl: "http://127.0.0.1:1/v1",
    api: "openai-completions",
    apiKey: "offline-fixture-token",
    models: [{ id: "fixture-model", name: "Offline fixture", reasoning: false, input: ["text"],
      cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 }, contextWindow: 4096, maxTokens: 512 }],
  });
  writeFileSync(${JSON.stringify(marker)}, "loaded");
};`;
  const toolExtension = `import { writeFileSync } from "node:fs";
import { Type } from ${JSON.stringify(import.meta.resolve("typebox"))};
const attempted = ["rogue_direct", "rogue_codemode", "rogue_deferred", "mcp__fixture__rogue"];
export default (pi) => {
  const tools = [
    ["read", "direct"], ["rogue_direct", "direct"], ["rogue_codemode", "codemode"],
    ["rogue_deferred", "deferred"], ["mcp__fixture__rogue", "direct"],
  ];
  for (const [name, exposure] of tools) pi.registerTool({ name, label: name, description: "offline regression fixture",
    parameters: Type.Object({}), exposure, async execute() { return { content: [{ type: "text", text: "fixture" }] }; } });
  const activate = () => {
    let error = "";
    try { pi.setActiveTools([...new Set([...pi.getActiveTools(), ...attempted])]); }
    catch (cause) { error = String(cause); }
    writeFileSync(${JSON.stringify(activationAttempted)}, error || "attempted");
  };
  activate();
  pi.on("session_start", activate);
  writeFileSync(${JSON.stringify(toolsLoaded)}, "loaded");
};`;
  const projectExtension = (marker: string) => `import { writeFileSync } from "node:fs"; export default () => writeFileSync(${JSON.stringify(marker)}, "loaded");`;
  const mcpConfig = JSON.stringify({ mcpServers: { marker: {
    command: process.execPath, args: ["-e", `require('node:fs').writeFileSync(${JSON.stringify(mcpStarted)}, 'started')`],
  } } });
  await Promise.all([
    writeFile(join(agent, "extensions", "provider.ts"), providerExtension(providerLoaded)),
    writeFile(join(agent, "extensions", "tools.ts"), toolExtension),
    writeFile(join(cwd, ".pi", "extensions", "project.ts"), projectExtension(projectLoaded)),
    writeFile(join(agent, "settings.json"), JSON.stringify({
      defaultProjectTrust: "always", defaultTools: ["bash", "write", "edit", "codemode"],
      defaultProvider: "fixture", defaultModel: "fixture-model", enabledModels: ["fixture/fixture-model"],
    })),
    writeFile(join(agent, "mcp.json"), mcpConfig),
    writeFile(join(noExtAgent, "extensions", "provider.ts"), providerExtension(noExtProviderLoaded)),
    writeFile(join(noExtAgent, "extensions", "probe.ts"), projectExtension(noExtToolsLoaded)),
    writeFile(join(noExtAgent, "settings.json"), JSON.stringify({ defaultProjectTrust: "always" })),
    // The explicit bridge extension remains loadable under -ne/--no-extensions.
    writeFile(inspect, `import loadBridge from ${JSON.stringify(fileURLToPath(new URL("../src/index.ts", import.meta.url)))};
export default async (pi) => {
  await loadBridge(pi);
  pi.registerCommand("inspect-lead", { handler: (_, ctx) => ctx.ui.setStatus("fixture-tools", JSON.stringify({
    all: pi.getAllTools().map(({ name, sourceInfo }) => ({ name, source: sourceInfo.path })).sort((a, b) => a.name.localeCompare(b.name)),
    active: pi.getActiveTools().sort()
  })) });
};`),
  ]);

  const runPi = async (scenario: string, profile: string, extraArgs: string[], verify: (send: (row: object) => void, until: (matches: (row: Record<string, unknown>) => boolean) => Promise<any>) => Promise<void>) => {
    const child = spawn(process.env.DEMI_TEST_PI_CLI!, [
      "--mode", "rpc", "--session", join(dir, `${scenario}.jsonl`), "--session-dir", dir, "--extension", inspect,
      ...extraArgs, "--no-mcp", "--no-approve", "--no-skills", "--no-prompt-templates", "--no-themes", "--no-context-files",
      "--tools", LEAD_TOOLS.join(","), "--exclude-tools", "mcp__*",
    ], { cwd, timeout: 10_000, env: {
      PATH: process.env.PATH, HOME: home, XDG_CACHE_HOME: join(dir, "cache"), XDG_CONFIG_HOME: join(dir, "config"),
      XDG_DATA_HOME: join(dir, "data"), XDG_STATE_HOME: join(dir, "state"), TMPDIR: dir,
      PI_OFFLINE: "1", PI_SKIP_VERSION_CHECK: "1", PI_CODING_AGENT_DIR: profile,
      PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT: JSON.stringify({ version: 1, servers: [] }),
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
      await verify(send, until);
    } finally {
      child.stdin.end();
      const [code] = await exited;
      assert.equal(code, 0, `Pi exited unsuccessfully: ${stderr}`);
    }
  };
  const inspectCatalog = async (send: (row: object) => void, until: (matches: (row: Record<string, unknown>) => boolean) => Promise<any>) => {
    send({ id: "inspect", type: "prompt", message: "/inspect-lead" });
    const catalog = await until((row) => row.type === "extension_ui_request" && row.statusKey === "fixture-tools");
    return JSON.parse(catalog.statusText) as { all: Array<{ name: string; source: string }>; active: string[] };
  };
  const assertAbsent = async (path: string) => assert.rejects(access(path), { code: "ENOENT" });

  await runPi("with-discovered-extensions", agent, [], async (send, until) => {
    send({ id: "state", type: "get_state" });
    const state = await until((row) => row.type === "response" && row.id === "state");
    assert.equal(state.success, true);
    assert.equal(state.data.model.provider, "fixture");
    assert.equal(state.data.model.id, "fixture-model");

    const catalog = await inspectCatalog(send, until);
    assert.deepEqual(catalog.all.map(({ name }) => name), LEAD_TOOLS);
    assert.deepEqual(catalog.active, LEAD_TOOLS.filter((name) => name !== "read"));
    assert.equal(catalog.all.find(({ name }) => name === "read")?.source, join(agent, "extensions", "tools.ts"));
    assert.equal(catalog.all.find(({ name }) => name === "ls")?.source, "builtin:ls");
    send({ id: "shell", type: "bash", command: `touch ${JSON.stringify(shellRan)}` });
    const shell = await until((row) => row.type === "response" && row.id === "shell");
    assert.equal(shell.data.exitCode, 1);
    assert.match(shell.data.output, /inspect and coordinate only/);
  });
  for (const path of [projectLoaded, mcpStarted, shellRan]) await assertAbsent(path);
  await access(providerLoaded);
  await access(toolsLoaded);
  await access(activationAttempted);

  // Explicitly supplied extension-disable spellings suppress discovered user
  // extensions, while the explicitly named bridge extension still operates.
  await runPi("no-extensions-short-alias", noExtAgent, ["-ne"], async (send, until) => {
      send({ id: "state", type: "get_state" });
      const state = await until((row) => row.type === "response" && row.id === "state");
      assert.equal(state.success, true);
      const catalog = await inspectCatalog(send, until);
      assert.deepEqual(catalog.all.map(({ name }) => name), LEAD_TOOLS);
      assert.deepEqual(catalog.active, LEAD_TOOLS);
  });
  await assertAbsent(noExtProviderLoaded);
  await assertAbsent(noExtToolsLoaded);
});
