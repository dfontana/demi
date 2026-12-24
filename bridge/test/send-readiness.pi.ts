import assert from "node:assert/strict";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { BridgeRpcError, BridgeUncertainError, type BridgeClient } from "../src/client.ts";
import { DEFAULT_SEND_READY_MS, SEND_BLOCKED_BY_COMPACTION, method, type SendReadiness } from "../src/protocol.ts";
import { registerSendTools } from "../src/send-readiness.ts";

type Arguments = {
  agent_id: string;
  message?: string;
  timeout_ms?: number;
};
type Exec = (id: string, args: Arguments, signal?: AbortSignal) => Promise<{
  content: { text: string }[];
  details: { readiness?: SendReadiness };
}>;

function fixture(result: SendReadiness = "ready", sendError?: Error) {
  const tools = new Map<string, Exec>();
  const pi = { registerTool(tool: { name: string; execute: Exec }) { tools.set(tool.name, tool.execute); } };
  const calls: { name: string; params: unknown; signal?: AbortSignal }[] = [];
  const client = {
    async callWith(name: string, params: unknown, opts?: { signal?: AbortSignal }) {
      calls.push({ name, params, signal: opts?.signal });
      // A name match could return a different ID, including one that
      // shadows the full ID used by the readiness tool after a refusal.
      if (name === method.AGENTS_RESOLVE) return { id: "exact-id", name: "worker" };
      if (name === method.AGENTS_GET) return { row: { id: (params as { id: string }).id, name: "exact" } };
      if (name === method.AGENTS_SEND && sendError) throw sendError;
      if (name === method.AGENTS_SEND) return "sent";
      if (name === method.AGENTS_SEND_READY) return result;
      throw new Error(`unexpected RPC ${name}`);
    },
  };
  registerSendTools(pi as unknown as ExtensionAPI, client as unknown as BridgeClient);
  return { calls, send: tools.get("send")!, check: tools.get("send_ready")! };
}

test("only typed daemon Send refusal suggests a separate readiness check", async () => {
  const args = { agent_id: "worker", message: "project note" };
  const typed = new BridgeRpcError("arbitrary daemon wording", SEND_BLOCKED_BY_COMPACTION);
  const refused = fixture("ready", typed);
  await assert.rejects(refused.send("tool-1", args), /not sent or queued.*send_ready.*exact-id/);
  assert.deepEqual(refused.calls.map(({ name }) => name), [method.AGENTS_RESOLVE, method.AGENTS_SEND]);
  assert.deepEqual(refused.calls[1].params, { id: "exact-id", text: "project note", mode: "auto" });

  for (const error of [
    new BridgeRpcError("agent is compacting", 1),
    new Error("Message was not sent or queued: recipient is compacting"),
    new BridgeUncertainError(method.AGENTS_SEND),
  ]) {
    const f = fixture("ready", error);
    await assert.rejects(f.send("tool-1", args), (actual) => actual === error);
    assert.equal(f.calls.length, 2);
  }
});

test("exact IDs cannot be redirected to a matching name by either tool", async () => {
  const id = "0000000000000000000000000A";
  const f = fixture();
  await f.check("tool-2", { agent_id: id.toLowerCase() });
  await f.send("tool-3", { agent_id: id, message: "send deliberately" });
  assert.deepEqual(f.calls.map(({ name, params }) => ({ name, params })), [
    { name: method.AGENTS_GET, params: { id } },
    { name: method.AGENTS_SEND_READY, params: { id, timeoutMs: DEFAULT_SEND_READY_MS } },
    { name: method.AGENTS_GET, params: { id } },
    { name: method.AGENTS_SEND, params: { id, text: "send deliberately", mode: "auto" } },
  ]);
});

test("readiness forwards cancellation and bounded params but never sends", async () => {
  const signal = new AbortController().signal;
  for (const status of ["ready", "timed_out", "unavailable"] as const) {
    const f = fixture(status);
    const output = await f.check("tool-2", { agent_id: "worker" }, signal);
    assert.equal(output.details.readiness, status);
    assert.match(output.content[0].text, /did not send anything/);
    assert.deepEqual(f.calls, [
      { name: method.AGENTS_RESOLVE, params: { agent: "worker" }, signal },
      { name: method.AGENTS_SEND_READY, params: { id: "exact-id", timeoutMs: DEFAULT_SEND_READY_MS }, signal },
    ]);
  }
});
