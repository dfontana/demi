import assert from "node:assert/strict";
import { test } from "node:test";
import type { AgentToolResult, ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "../src/client.ts";
import { registerCleanupTool } from "../src/cleanup.ts";
import type { CleanupPlan } from "../src/protocol.ts";

type Tool = {
  name: string;
  execute(id: string, params: { agent_id: string }, signal: AbortSignal): Promise<AgentToolResult<CleanupPlan>>;
};
const id = "01J00000000000000000000001";

function fixture(plan: CleanupPlan | Error) {
  const calls: { method: string; params: unknown; options: { signal?: AbortSignal; deadline?: number } }[] = [];
  let registered: Tool | undefined;
  const pi = { registerTool(tool: Tool) { assert.equal(registered, undefined); registered = tool; } };
  const client = {
    async callWith(method: string, params: unknown, options: (typeof calls)[number]["options"]) {
      calls.push({ method, params, options });
      if (method === "agents.resolve") return { id };
      if (method === "agents.get") return { row: { id } };
      assert.equal(method, "agents.cleanupPlan");
      if (plan instanceof Error) throw plan;
      return plan;
    },
  };
  registerCleanupTool(pi as unknown as ExtensionAPI, client as unknown as BridgeClient);
  assert.ok(registered);
  assert.equal(registered.name, "cleanup_plan");
  return { calls, run: (target: string, signal = new AbortController().signal) => registered!.execute("tool", { agent_id: target }, signal) };
}

test("resolve, pin the exact id and offer destructive guidance only after preservation", async () => {
  const plan: CleanupPlan = { agentId: id, workspace: "created", next: "preserveThenRemoveForget" };
  const { run, calls } = fixture(plan);
  const signal = new AbortController().signal;
  const result = await run("worker", signal);
  assert.deepEqual(calls.map(({ method, params }) => ({ method, params })), [
    { method: "agents.resolve", params: { agent: "worker" } },
    { method: "agents.cleanupPlan", params: { id } },
  ]);
  assert.ok(calls.every((call) => call.options.signal === signal));
  assert.equal(typeof calls[0]!.options.deadline, "number");
  assert.equal(calls[0]!.options.deadline, calls[1]!.options.deadline);
  assert.deepEqual(result.details, plan);
  const text = result.content[0]!;
  assert.equal(text.type, "text");
  assert.match(text.text, /preserve.*forget_workspace: true.*delete the workspace directory/);
  assert.match(text.text, /No cleanup was performed/);
  assert.match(text.text, /does not authorize or guarantee removal/);
});

test("a full ID bypasses name resolution and stays pinned in the cleanup call", async () => {
  const joined = fixture({ agentId: id, workspace: "joined", next: "removeKeep" });
  const keep = (await joined.run(id.toLowerCase())).content[0]!;
  assert.deepEqual(joined.calls.map(({ method, params }) => ({ method, params })), [
    { method: "agents.get", params: { id } },
    { method: "agents.cleanupPlan", params: { id } },
  ]);
  assert.equal(keep.type, "text");
  assert.match(keep.text, /remove without forget_workspace/);
});

test("workspace review gives generic guidance, not a claim about other users", async () => {
  const blocked = fixture({ agentId: id, workspace: "created", next: "reviewWorkspace" });
  const review = (await blocked.run(id)).content[0]!;
  assert.equal(review.type, "text");
  assert.match(review.text, /check its state, ownership, and possible users/);
  assert.doesNotMatch(review.text, /still uses|forget_workspace: true/);
});

test("does not retry a stale target or accept a substituted plan", async () => {
  const stale = fixture(new Error("cleanup_plan requires an exact visible descendant"));
  await assert.rejects(stale.run("worker"), /exact visible descendant/);
  assert.equal(stale.calls.length, 2);
  const mismatch = fixture({ agentId: "different", workspace: "unknown", next: "refresh" });
  await assert.rejects(mismatch.run("worker"), /different agent/);
  assert.equal(mismatch.calls.length, 2);
});
