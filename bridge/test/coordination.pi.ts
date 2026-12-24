// End-to-end Pi tool registration with an offline scripted provider and socket peer.
import assert from "node:assert/strict";
import { test } from "node:test";
import { method } from "../src/protocol.ts";
import { createPiJourneyHarness } from "./pi-harness.ts";

test("a lead can inspect a worker's blocker, send gate and cleanup path without replaying work", { timeout: 20_000 }, async () => {
  const h = await createPiJourneyHarness("director", { version: "1.10.0" });
  try {
    const outputs: { name: string; error: boolean; text: string }[] = [];
    h.session.subscribe((event) => {
      if (event.type !== "tool_execution_end") return;
      const result = event.result as { content?: { text?: string }[] };
      outputs.push({ name: event.toolName, error: event.isError, text: result.content?.[0]?.text ?? "" });
    });
    const call = async (name: string, args: Record<string, unknown>, error = false) => {
      const before = outputs.length;
      h.script.tool(name, args);
      h.script.text("Checked.");
      await h.session.prompt(`Use ${name}.`, { expandPromptTemplates: false });
      assert.equal(outputs.length, before + 1);
      const result = outputs[before];
      assert.equal(result.name, name);
      assert.equal(result.error, error, result.text);
      return result.text;
    };
    h.peer.setNextWorkerRow({ parentId: "pi-journey-director", openRequests: 1 });
    await call("dispatch", { name: "review", task: "Check this change." });
    const target = { agent_id: "review" };
    const requests = await call("agents", { requests_only: true });
    assert.match(requests, /review/);
    assert.match(requests, /inbox/i);
    assert.equal(h.peer.calls.filter((x) => x.method === method.REQUESTS_LIST).length, 0);
    assert.match(await call("inbox", { agent_ids: ["worker-1"] }), /question-1/);

    h.peer.replyToNextWait({ deliveries: [], renderedResults: "", agentMessage: true });
    const wake = await call("wait", { agent_ids: ["review"], timeout_ms: 0 });
    assert.match(wake, /agent message is queued/i);
    assert.doesNotMatch(wake, /owner|nothing settled/i);
    assert.deepEqual(h.peer.waits[0].params, { ids: ["worker-1"], timeoutMs: 0, wakeOnSteer: true });
    await call("wait", { timeout_ms: 0, wake_on_steer: false });
    assert.equal(h.peer.waits[1].params.wakeOnSteer, false);

    h.peer.blockNextSend();
    assert.match(await call("send", { ...target, message: "Hold for review." }, true), /not sent/i);
    assert.match(await call("send_ready", { ...target, timeout_ms: 500 }), /ready|clear/i);
    assert.match(await call("cleanup_plan", target), /stop|writer/i);
    const calls = h.peer.calls.filter((x) => ["agents.send", "agents.sendReady", "agents.cleanupPlan",
      "agents.stop", "agents.remove"].includes(x.method));
    assert.deepEqual(calls, [
      { method: method.AGENTS_SEND, params: { id: "worker-1", text: "Hold for review.", mode: "auto" } },
      { method: method.AGENTS_SEND_READY, params: { id: "worker-1", timeoutMs: 500 } },
      { method: method.AGENTS_CLEANUP_PLAN, params: { id: "worker-1" } },
    ]);
    assert.deepEqual(h.peer.unexpected, []);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.script.errors, []);
    h.assertOffline();
  } finally { await h.close(); }
});
