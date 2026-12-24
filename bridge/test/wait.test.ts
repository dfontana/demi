import assert from "node:assert/strict";
import { test } from "node:test";
import { BridgeDisconnectedError, type BridgeClient } from "../src/client.ts";
import type { WaitParams, WaitResult } from "../src/protocol.ts";
import { waitForResults } from "../src/wait.ts";

test("bridge wait opts in to agent steers by default and returns the typed wake", async () => {
  const steer: WaitResult = { deliveries: [], renderedResults: "", agentMessage: true };
  const client = {
    async wait(params) {
      assert.deepEqual(params, { ids: ["worker"], timeoutMs: 0, wakeOnSteer: true });
      return steer;
    },
  } satisfies Pick<BridgeClient, "wait">;
  assert.deepEqual(await waitForResults(client, ["worker"], 0, undefined), steer);
});

test("bridge wait preserves the opt-out, selection and original deadline after disconnect", async () => {
  const calls: { params: WaitParams; signal?: AbortSignal; deadline?: number }[] = [];
  const controller = new AbortController();
  const client = {
    async wait(params, signal, deadline) {
      calls.push({ params, signal, deadline });
      if (calls.length === 1) throw new BridgeDisconnectedError();
      return { deliveries: [], renderedResults: "" };
    },
  } satisfies Pick<BridgeClient, "wait">;
  await waitForResults(client, ["worker"], 10_000, controller.signal, false);
  assert.equal(calls.length, 2);
  const [first, retry] = calls;
  assert.ok(first && retry);
  assert.deepEqual(first.params, { ids: ["worker"], timeoutMs: 10_000, wakeOnSteer: false });
  assert.deepEqual(retry.params.ids, first.params.ids);
  assert.equal(retry.params.wakeOnSteer, false);
  assert.equal(first.signal, controller.signal);
  assert.equal(retry.signal, first.signal);
  assert.equal(retry.deadline, first.deadline);
  const retryTimeout = retry.params.timeoutMs;
  assert.ok(typeof retryTimeout === "number" && retryTimeout > 0 && retryTimeout < 10_000);
});
