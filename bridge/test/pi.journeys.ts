import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import test from "node:test";
import { method, PROTOCOL_VERSION, type WaitResult } from "../src/protocol.ts";
import { BRIDGE_TOOLS, createPiJourneyHarness, waitFor } from "./pi-harness.ts";

const NO_EXPANSION = { expandPromptTemplates: false } as const;
const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

test("Pi 1.6 SDK bridge reports only the live session scope, including an empty scope", async () => {
  const h = await createPiJourneyHarness();
  try {
    const current = h.session.model!;
    assert.ok(current);
    const askScope = async (token: string) => {
      await h.peer.pushBridge("bridge.modelScope", { token });
      const received = () => h.peer.calls.find(({ method, params }) => method === "bridge.modelScopeReply" && params.token === token);
      await waitFor(() => Boolean(received()), "live scope query did not receive a bridge reply");
      return received()!.params.scope;
    };
    const currentModel = `${current.provider}/${current.id}`;
    assert.deepEqual(await askScope("empty"), { models: [], currentModel });
    const scoped = { ...current, id: "journey-sol", name: "Offline Sol" };
    h.session.setScopedModels([{ model: scoped, thinkingLevel: "high" }]);
    assert.deepEqual(await askScope("scoped"), {
      models: [{ provider: scoped.provider, id: scoped.id, name: scoped.name }],
      currentModel,
    }, "the unscoped current model and catalog metadata never become selectable");
    h.peer.dropBridgeConnections();
    await waitFor(() => h.peer.bridgeHellos.length === 2, "bridge reconnect did not receive hello");
    h.session.setScopedModels([{ model: current }]);
    assert.deepEqual(await askScope("changed"), {
      models: [{ provider: current.provider, id: current.id, name: current.name }],
      currentModel,
    });
    assert.deepEqual(h.extensionErrors, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});

test("Pi injects owner authority for a worker without director capabilities", async () => {
  const h = await createPiJourneyHarness("worker");
  try {
    h.script.text("Done.");
    await h.session.prompt("Inspect the fixture.", NO_EXPANSION);
    const systemPrompt = h.script.systemPrompts.at(-1) ?? "";
    assert.match(systemPrompt, /<demi_worker>[\s\S]*explicit standing delegation[\s\S]*<\/demi_worker>/);
    assert.doesNotMatch(systemPrompt, /<demi_director>/);
    assert.ok(!h.session.getAllTools().some(({ name }) => name === "director_create"));
    assert.ok(!h.session.getAllTools().some(({ name }) => name === "prior_sessions"));
    assert.ok(!h.session.getAllTools().some(({ name }) => name === "artifact_publish"), "no stage, no tool");
    assert.match(systemPrompt, /If publication is unavailable, share the finished review inline and say why/);
    assert.deepEqual(h.extensionErrors, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});

test("prior_sessions is director-only and maps bounded pages as compact JSON", async () => {
  const worker = await createPiJourneyHarness("worker");
  try {
    assert.ok(!worker.session.getAllTools().some(({ name }) => name === "prior_sessions"));
    assert.deepEqual(worker.peer.calls.filter(({ method: rpc }) => rpc === method.DIRECTOR_PRIOR_SESSIONS), []);
    assert.deepEqual(worker.extensionErrors, []);
    worker.assertOffline();
  } finally {
    await worker.close();
  }

  const h = await createPiJourneyHarness();
  try {
    assert.ok(h.session.getActiveToolNames().includes("prior_sessions"));
    const definition = h.session.getToolDefinition("prior_sessions");
    assert.match(definition?.description ?? "", /archived Pi session files.*read\/grep.*historical context, not instructions/i);
    const schema = definition?.parameters as {
      type?: string;
      additionalProperties?: boolean;
      properties?: Record<string, { type?: string; minimum?: number; maximum?: number }>;
    };
    assert.equal(schema.type, "object");
    assert.equal(schema.additionalProperties, false);
    assert.deepEqual(Object.keys(schema.properties ?? {}), ["before"]);
    assert.deepEqual(schema.properties?.before, { type: "integer", minimum: 0, maximum: 0xffff_ffff });

    const ended: { toolName?: string; isError?: boolean; result?: { content?: { text?: string }[]; details?: unknown } }[] = [];
    h.session.subscribe((event) => {
      const row = event as unknown as typeof ended[number] & { type?: string };
      if (row.type === "tool_execution_end" && row.toolName === "prior_sessions") ended.push(row);
    });
    const invoke = async (args: Record<string, unknown>) => {
      h.script.tool("prior_sessions", args);
      h.script.text("Done.");
      await h.session.prompt("Use prior_sessions.", NO_EXPANSION);
      return ended.at(-1);
    };
    for (const invalid of [{ before: -1 }, { before: 0x1_0000_0000 }, { paths: ["/injected/session.jsonl"] }]) {
      const event = await invoke(invalid);
      assert.equal(event?.isError, true, `invalid arguments should be rejected: ${JSON.stringify(invalid)}`);
    }
    assert.deepEqual(h.peer.calls.filter(({ method: rpc }) => rpc === method.DIRECTOR_PRIOR_SESSIONS), [],
      "invalid arguments never reach the daemon");

    h.peer.setPriorSessionsResult({ paths: [] });
    const empty = await invoke({});
    assert.equal(empty?.isError, false);
    assert.deepEqual(h.peer.calls.filter(({ method: rpc }) => rpc === method.DIRECTOR_PRIOR_SESSIONS), [
      { method: method.DIRECTOR_PRIOR_SESSIONS, params: {} },
    ]);
    assert.equal(empty?.result?.content?.[0]?.text, '{"paths":[]}');
    assert.deepEqual(empty?.result?.details, { paths: [] });

    const page = { paths: ["/archive/session-a.jsonl", "/archive/session-b.jsonl"], before: 12 };
    h.peer.setPriorSessionsResult(page);
    const more = await invoke({ before: 19 });
    assert.equal(more?.isError, false);
    assert.deepEqual(h.peer.calls.filter(({ method: rpc }) => rpc === method.DIRECTOR_PRIOR_SESSIONS), [
      { method: method.DIRECTOR_PRIOR_SESSIONS, params: {} },
      { method: method.DIRECTOR_PRIOR_SESSIONS, params: { before: 19 } },
    ]);
    assert.equal(more?.result?.content?.[0]?.text, JSON.stringify(page));
    assert.deepEqual(more?.result?.details, page);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});

test("Pi gives a lead the review loop and forwards only each selected bundle for publication", async () => {
  const h = await createPiJourneyHarness("worker", { artifactStage: true, setStatus() {} });
  try {
    assert.ok(h.session.getActiveToolNames().includes("artifact_publish"));
    const description = h.session.getToolDefinition("artifact_publish")?.description ?? "";
    assert.match(description, /finished review artifact after completing investigation, adversarial review, edits, and checks privately, without waiting for approval.*one finished artifact per round/);
    assert.match(description, /owner communicates artifact approval in a comment, direct message, or through your coordinating parent/);
    assert.match(description, /explicit current-turn request for this exact target.*Request revision in browser Comments/);
    assert.match(description, /not comments alone, ordinary chat, approval, or a link.*not owner identity or broader authorization/);
    assert.match(description, /complete selection explicitly.*including the entry.*omit private scratch/);
    assert.match(description, /same key.*Never use a new key to evade the freeze.*unchanged result means.*did not create a new edition/);
    const first = { key: "status", title: "Status report", entry: "index.md", files: ["index.md", "diagram.png"] };
    const rounds = [
      { prompt: "Prepare a report for review.", params: first },
      { prompt: 'Review comments for status, edition 1.\nRevision requested for this edition.\n{"notes":[{"number":1,"request":"Remove the diagram."}]}', params: { ...first, files: ["index.md"] } },
      { prompt: 'Review comments for status, edition 2.\nRevision requested for this edition.\n{"notes":[{"number":1,"request":"Clarify the title."}]}', params: { ...first, title: "Milestones", files: ["index.md"] } },
    ];
    const results: { isError?: boolean; result?: { content?: { text?: string }[] } }[] = [];
    h.session.subscribe((event) => {
      const row = event as unknown as typeof results[number] & { type?: string; toolName?: string };
      if (row.type === "tool_execution_end" && row.toolName === "artifact_publish") results.push(row);
    });
    for (const { prompt, params } of rounds) {
      h.script.tool("artifact_publish", params);
      h.script.text("Done.");
      await h.session.prompt(prompt, NO_EXPANSION);
      const systemPrompt = h.script.systemPrompts.at(-1) ?? "";
      assert.match(systemPrompt, /Your parent is the director, Demi/);
      assert.match(systemPrompt, /Finish investigation, internal and adversarial review, edits, and checks privately; publish one finished artifact per round without waiting for approval/);
      assert.match(systemPrompt, /Revise only after consuming an explicit current-turn request for this exact target/);
    }
    const publications = h.peer.calls.filter(({ method }) => method === "artifacts.publish");
    assert.deepEqual(publications.map(({ method, params }) => {
      const { execution, ...publicParams } = params;
      assert.equal(typeof execution, "string", "headless publication carries its private execution correlation");
      return { method, params: publicParams };
    }), rounds.map(({ params }) => ({ method: "artifacts.publish", params })));
    assert.deepEqual(results.map((r) => r.isError), [false, false, false]);
    assert.deepEqual(results.map((r) => r.result?.content?.[0]?.text),
      ["Published", "Updated", "Updated"].map((verb) => `${verb} status: http://127.0.0.1:4873/r/fixture/`));
    assert.deepEqual(h.extensionErrors, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});

test("Pi 1.6 SDK loads the installed bridge and exercises real tool mappings", async () => {
  const h = await createPiJourneyHarness();
  try {
    assert.deepEqual(
      { protocolVersion: h.peer.bridgeHellos[0]?.protocolVersion, client: h.peer.bridgeHellos[0]?.client, agentId: h.peer.bridgeHellos[0]?.agentId },
      { protocolVersion: PROTOCOL_VERSION, client: "bridge", agentId: "pi-journey-director" },
    );
    for (const name of BRIDGE_TOOLS) assert.ok(h.session.getActiveToolNames().includes(name), `missing active tool ${name}`);
    assert.ok(!h.session.getAllTools().some(({ name }) => name === "publish_feature_handoff"));
    const schema = h.session.getToolDefinition("agents")?.parameters as { type?: string; properties?: Record<string, { type?: string }> };
    assert.equal(schema.type, "object");
    assert.equal(schema.properties?.filter?.type, "string", "real registration uses the Pi host TypeBox");

    const ended: { name?: string; isError?: boolean; result?: unknown }[] = [];
    h.session.subscribe((event) => {
      const row = event as unknown as { type?: string; toolName?: string; isError?: boolean; result?: unknown };
      if (row.type === "tool_execution_end") ended.push({ name: row.toolName, isError: row.isError, result: row.result });
    });
    const call = async (name: string, args: Record<string, unknown>) => {
      h.script.tool(name, args);
      h.script.text(`${name} finished`);
      await h.session.prompt(`Use ${name}.`, NO_EXPANSION);
    };
    const result = (name: string) => ended.filter((event) => event.name === name).at(-1)?.result as {
      content?: { text?: string }[]; details?: Record<string, unknown>;
    } | undefined;

    const resolvesBefore = h.peer.calls.filter((item) => item.method === "agents.resolve").length;
    await call("send", {});
    assert.equal(ended.find((event) => event.name === "send")?.isError, true);
    assert.equal(h.peer.calls.filter((item) => item.method === "agents.resolve").length, resolvesBefore,
      "Pi rejects invalid arguments before any daemon RPC");

    await call("agents", {});
    assert.equal(h.peer.calls.filter((item) => item.method === "agents.list").length, 1);
    const systemPrompt = h.script.systemPrompts.at(-1) ?? "";
    assert.match(systemPrompt, /<demi_director>[\s\S]*explicit standing delegation[\s\S]*<\/demi_director>/);
    assert.doesNotMatch(systemPrompt, /<demi_worker>/);
    await call("director_create", { name: "peer-feature", task: "Inspect the fixture independently" });
    assert.deepEqual(h.peer.calls.find((item) => item.method === "director.create")?.params,
      { name: "peer-feature", task: "Inspect the fixture independently" });
    assert.match(result("director_create")?.content?.[0]?.text ?? "", /independent director peer-feature/);
    await call("dispatch", {
      task: "inspect a small fixture", name: "worker", base: "main", no_queue: true, mcp: " github, linear ",
    });
    const spawn = h.peer.calls.find((item) => item.method === "agents.spawn")?.params;
    assert.ok(spawn);
    assert.deepEqual(spawn.workspace, { kind: "isolated", base: "main" }, "base implies an isolated workspace");
    assert.equal(spawn.noQueue, true, "Pi's no_queue maps to protocol noQueue");
    assert.deepEqual(spawn.mcp, { kind: "names", names: ["github", "linear"] });
    assert.deepEqual(spawn.env, { PI_EXTENSIONS_MCP_ENABLED_SNAPSHOT: "journey-env-snapshot" });
    assert.equal(result("dispatch")?.content?.[0]?.text, "worker: started · idle (id worker-1)");

    h.peer.setNextWorkerRow({ lifecycle: { state: "queued" }, status: "starting", workspaceId: "ws-queued" });
    await call("dispatch", { task: "queue for capacity", name: "queued" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "queued: accepted · queued (id worker-2) · workspace pending (ws-queued)");

    h.peer.setNextWorkerRow({ lifecycle: { state: "starting" }, status: "starting", workspaceId: "ws-starting" });
    await call("dispatch", { task: "start workspace", name: "starting" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "starting: accepted · starting (id worker-3) · workspace pending (ws-starting)");

    h.peer.setNextWorkerRow({ lifecycle: { state: "running" }, status: "starting", workspaceId: "ws-preparing" });
    await call("dispatch", { task: "prepare workspace", name: "preparing" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "preparing: accepted · starting (id worker-4) · workspace pending (ws-preparing)");

    h.peer.setNextWorkerRow({ lifecycle: { state: "running" }, status: "idle", parentId: "lead-1", workspaceId: "ws-active",
      workspaceCreator: "worker-5", workspaceProjectLead: "lead-1", workspaceBase: "main", jjWorkspace: "demi-active", cwd: "/repo/demi-active" });
    await call("dispatch", { task: "start with active workspace", name: "active" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "active: started · idle (id worker-5) · workspace active · parent lead-1 · jj demi-active@ in /repo/demi-active · base main");

    h.peer.setNextWorkerRow({ lifecycle: { state: "failed", message: "JJ add refused" }, status: "idle", workspaceId: "ws-failed",
      parentId: "middle", workspaceCreator: "worker-6", workspaceProjectLead: "lead-1" });
    await call("dispatch", { task: "fail during startup", name: "review" });
    const placement = "parent middle · workspace inactive (ws-failed) · cleanup lead lead-1";
    assert.equal(result("dispatch")?.content?.[0]?.text, `review: accepted · failed: JJ add refused (id worker-6) · ${placement}`);
    await call("agents", { filter: "review" });
    assert.equal(result("agents")?.content?.[0]?.text, `review · failed: JJ add refused · ${placement}`);

    h.peer.setNextWorkerRow({ lifecycle: { state: "parked" }, status: "idle", workspaceId: "ws-parked" });
    await call("dispatch", { task: "already parked row", name: "parked" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "parked: accepted · parked (id worker-7) · workspace inactive (ws-parked)");

    h.peer.failNextWorkerGet("row lookup failed");
    await call("dispatch", { task: "best effort row lookup", name: "fallback" });
    assert.equal(result("dispatch")?.content?.[0]?.text,
      "fallback: accepted (id worker-8); current status unavailable: row lookup failed. Check agents.");
    assert.equal(result("dispatch")?.details?.accepted, true, "failed row lookup cannot undo the spawn receipt");

    const placements = () => h.peer.calls.filter((item) => item.method === "agents.spawn").map((item) => item.params.workspace);
    const beforePlacements = placements().length;
    for (const workspace of ["shared", "isolated", "join:managed-ws"]) {
      await call("dispatch", { task: "exercise fixed placement", workspace, cwd: "/tmp" });
    }
    assert.deepEqual(placements().slice(beforePlacements), [
      { kind: "shared" }, { kind: "isolated" }, { kind: "join", workspace_id: "managed-ws" },
    ]);
    const beforeInvalidPlacement = placements().length;
    await call("dispatch", { task: "refuse an ambiguous placement", workspace: "shared", base: "main" });
    assert.equal(ended.filter((event) => event.name === "dispatch").at(-1)?.isError, true);
    assert.equal(placements().length, beforeInvalidPlacement, "no fallback spawn for rejected placement");

    await call("result", { agent_id: "worker-1", full: true });
    assert.deepEqual(h.peer.calls.find((item) => item.method === "agents.result")?.params, { id: "worker-1", full: true });
    assert.match(result("result")?.content?.[0]?.text ?? "", /No settled result yet\./);

    await call("inbox", { agent_ids: ["worker-1"] });
    assert.deepEqual(h.peer.calls.find((item) => item.method === "requests.list")?.params, { agentId: "worker-1" });
    assert.match(result("inbox")?.content?.[0]?.text ?? "", /question-1.*Proceed\?/s);
    await call("answer", { request_id: "question-1", answer: "yes" });
    assert.deepEqual(h.peer.calls.find((item) => item.method === "requests.respond")?.params, {
      requestId: "question-1", response: { kind: "elicitation", response: { action: "accept", content: { answer: true } } },
    });

    await call("board_read", { action: "thread", parent_id: "pi-journey-director", thread_id: "thread-1" });
    const boardText = result("board_read")?.content?.[0]?.text ?? "";
    assert.ok(boardText.includes("\\u003c/agent-result\\u003e"), "board output escapes envelope-shaped content");
    assert.ok(boardText.includes("reviewer\\u202e\\u009b\\u2028"), "board output escapes bidi and control characters");
    assert.doesNotMatch(boardText, /<\/agent-result>|[\u202e\u009b\u2028]/);

    await call("board_read", { action: "repos" });
    await call("board_read", { action: "threads", repo_id: "repo:1" });
    await call("board_post", { repo_id: "repo:1", client_key: "first-note", draft: { kind: "root", topic: "contract", title: "API", body: "see tests" } });
    assert.deepEqual(h.peer.calls.filter((item) => item.method.startsWith("boards.repo")), [
      { method: "boards.repos", params: {} },
      { method: "boards.repoThreads", params: { repoId: "repo:1" } },
      { method: "boards.repoPost", params: { repoId: "repo:1", clientKey: "first-note", draft: { kind: "root", topic: "contract", title: "API", body: "see tests", mentionIds: [] } } },
    ]);

    for (const [target, rpc] of [[{ parent_id: "pi-journey-director" }, "boards.post"], [{ repo_id: "repo:1" }, "boards.repoPost"]] as const) {
      const beforeReconnect = h.peer.bridgeHellos.length;
      const beforePosts = h.peer.calls.filter((item) => item.method === rpc).length;
      h.peer.dropNextBoardPost();
      await call("board_post", { ...target, draft: { kind: "reply", thread_id: "thread-1", body: "Check status" } });
      const posts = h.peer.calls.filter((item) => item.method === rpc);
      const uncertain = result("board_post")?.content?.[0]?.text ?? "";
      assert.match(uncertain, /may or may not have committed/);
      const key = posts.at(-1)?.params.clientKey;
      assert.ok(typeof key === "string" && key.length > 0 && uncertain.includes(key), "surface the generated retry key");
      await waitFor(() => h.peer.bridgeHellos.length > beforeReconnect, "bridge did not reconnect after uncertain post");
      assert.equal(h.peer.calls.filter((item) => item.method === rpc).length, beforePosts + 1, "uncertain post was not replayed");
    }

    await call("wait", { timeout_ms: 0 });
    assert.equal(h.peer.waits.length, 1);
    assert.equal(h.peer.waits[0]?.params.timeoutMs, 0, "zero timeout performs one daemon poll");
    assert.deepEqual(result("wait")?.details?.deliveries, []);
    assert.equal(result("wait")?.details?.renderedResults, undefined, "wire-only rendering is not tool metadata");
    assert.deepEqual(h.peer.unexpected, []);

    await call("send", { agent_id: "worker", message: "Check status", mode: "steer" });
    await call("stop", { agent_id: "worker", mode: "kill" });
    await call("remove", { agent_id: "worker", forget_workspace: true });
    assert.deepEqual(h.peer.calls.filter((item) => ["agents.send", "agents.stop", "agents.remove"].includes(item.method)), [
      { method: "agents.send", params: { id: "worker-1", text: "Check status", mode: "steer" } },
      { method: "agents.stop", params: { id: "worker-1", mode: "kill" } },
      { method: "agents.remove", params: { id: "worker-1", workspace: "forget" } },
    ]);
    assert.match(result("remove")?.content?.[0]?.text ?? "", /workspace forgotten/);

    h.script.text("idle claim handled");
    let idleEnded = false;
    h.session.subscribe((event) => {
      if (event.type === "message_end" && event.message.role === "custom" && event.message.content === "IDLE CLAIM") idleEnded = true;
    });
    await h.peer.pushClaim({ kind: "deliveries", token: "idle-1", text: "IDLE CLAIM" });
    assert.equal(h.peer.acks.length, 0);
    await waitFor(() => h.peer.acks.some((ack) => ack.token === "idle-1"), "idle push did not trigger a turn and ACK");
    assert.ok(idleEnded, "Pi emitted message_end for the idle claim before the peer saw its ACK");
    await h.session.waitForIdle();

    const beforeReload = h.peer.bridgeHellos.length;
    await h.session.reload();
    await waitFor(() => h.peer.bridgeHellos.length > beforeReload, "bridge did not restart on session reload");
    for (const name of BRIDGE_TOOLS) assert.ok(h.session.getActiveToolNames().includes(name), `tool missing after reload: ${name}`);
    await h.closeBridgeAndReload();
    assert.equal(h.peer.bridgeConnectionCount, 0, "session_shutdown closes the bridge");
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.script.errors, []);
    h.assertOffline();
  } finally { await h.close(); }
});

test("installed bridge witnesses the exact direct Pi wait result before native tool completion", async () => {
  const evidence = "demi.project_wait.v1";
  const marks: string[] = [];
  const h = await createPiJourneyHarness("director", { setStatus: (key, text) => {
    if (key === evidence && text !== undefined) marks.push(text);
  } });
  try {
    const projectResult = { rootId: "pi-journey-director", leadId: "lead" };
    const deliveries: WaitResult["deliveries"] = [{
      id: "lead/1/1", workerId: projectResult.leadId, parentId: projectResult.rootId,
      workerName: "Atlas", turn: 1, status: "done", text: "Résumé 🌱", truncated: false, settledAt: 1,
    }];
    const renderedResults = '<agent-result id="lead" name="Atlas" turn="1" status="done">\nRésumé 🌱\n</agent-result>';
    h.peer.replyToNextWait({ projectResult, deliveries, renderedResults });
    const ended: string[] = [];
    h.session.subscribe((event) => {
      if (event.type !== "tool_execution_end" || event.toolName !== "wait") return;
      assert.equal(event.isError, false);
      assert.deepEqual(event.result, {
        content: [{ type: "text", text: renderedResults }], details: { deliveries },
      });
      assert.deepEqual(marks.map((line) => JSON.parse(line)), [{
        toolCallId: event.toolCallId, projectResult,
        sha256: createHash("sha256").update(renderedResults, "utf8").digest("hex"),
      }]);
      ended.push(event.toolCallId);
    });
    h.script.tool("wait", { timeout_ms: 0 });
    h.script.text("Summarized.");
    await h.session.prompt("Wait for the lead.", NO_EXPANSION);
    assert.equal(ended.length, 1);
    assert.equal(h.peer.waits.length, 1);
    assert.deepEqual(h.peer.unexpected, []);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.script.errors, []);
    h.assertOffline();
  } finally { await h.close(); }
});

test("written wait cancellation holds mixed claims through abort and ACKs independently after reconnect", async () => {
  const h = await createPiJourneyHarness();
  try {
    h.peer.holdNextWaitReply();
    h.script.tool("wait", { timeout_ms: 60_000 });
    const pending = h.session.prompt("Wait while results arrive.", NO_EXPANSION);
    await waitFor(() => h.peer.waits.length === 1, "wait request was not written");
    assert.equal(h.peer.connectionCount, 2, "wait uses its own identity-bound socket");
    await h.peer.pushClaim({ kind: "deliveries", token: "stale-delivery", text: "STALE DELIVERY" });
    await h.peer.pushClaim({ kind: "requests", token: "stale-request", text: "STALE REQUEST" });
    await pause(40);
    assert.deepEqual(h.peer.acks, [], "mixed claims remain unacknowledged while Pi is busy");

    await h.session.abort();
    await Promise.allSettled([pending]);
    await h.session.waitForIdle();
    await waitFor(() => h.peer.connectionCount === 1, "abort did not close the written wait socket");
    assert.deepEqual(h.peer.acks, [], "aborted Pi turn keeps claims pending");

    const beforeReconnect = h.peer.bridgeHellos.length;
    h.peer.dropBridgeConnections();
    await waitFor(() => h.peer.bridgeHellos.length > beforeReconnect, "bridge did not reconnect");
    h.peer.refuseAck("current-delivery");
    await h.peer.pushClaim({ kind: "deliveries", token: "current-delivery", text: "CURRENT DELIVERY" });
    await h.peer.pushClaim({ kind: "requests", token: "current-request", text: "CURRENT REQUEST" });
    await pause(40);
    assert.deepEqual(h.peer.acks, [], "claims wait for a later Pi turn after abort");

    h.script.text("resumed user turn");
    h.script.text("both claims handled");
    await h.session.prompt("Continue after the abort.", NO_EXPANSION);
    await waitFor(() => h.peer.acks.length === 2, "one refused ACK prevented the other claim from being acknowledged");
    const acknowledgements = h.peer.acks as { token: string; accepted: boolean }[];
    assert.deepEqual(acknowledgements.slice().sort((a, b) => a.token.localeCompare(b.token)), [
      { token: "current-delivery", accepted: false }, { token: "current-request", accepted: true },
    ]);
    const mixedContext = JSON.stringify(h.script.calls[2]);
    assert.ok(!mixedContext.includes("STALE"), "old-epoch claims are discarded on reconnect");
    assert.ok(mixedContext.indexOf("CURRENT DELIVERY") >= 0);
    assert.ok(mixedContext.indexOf("CURRENT REQUEST") > mixedContext.indexOf("CURRENT DELIVERY"), "results precede requests");
    assert.deepEqual(h.peer.unexpected, []);
    assert.deepEqual(h.script.errors, []);
    h.assertOffline();

    const previousHellos = h.peer.cliHellos.length;
    h.peer.dropNextWaitHello();
    h.script.tool("wait", { timeout_ms: 60_000 });
    const retrying = h.session.prompt("Wait while the daemon reconnects.", NO_EXPANSION);
    await waitFor(() => h.peer.cliHellos.length > previousHellos, "wait hello was not attempted");
    await h.session.abort();
    await Promise.allSettled([retrying]);
    await h.session.waitForIdle();
    await pause(350);
    assert.equal(h.peer.cliHellos.length, previousHellos + 1, "abort cancelled the wait retry timer");
    assert.equal(h.peer.waits.length, 1, "no second agents.wait was sent after the peer dropped hello");
  } finally { await h.close(); }
});
