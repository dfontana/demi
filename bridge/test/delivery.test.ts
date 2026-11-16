import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { fakeClient } from "./fake-client.ts";
import { formatResults, registerDeliveryPush } from "../src/delivery.ts";
import type { Delivery } from "../src/protocol.ts";

test("result envelopes match the daemon's shared golden fixture", () => {
  // Attributes are escaped; text and errors are verbatim except a closing tag.
  const cases: { name: string; deliveries: Delivery[]; expected: string }[] = JSON.parse(
    readFileSync(new URL("../../fixtures/golden/result-envelopes.json", import.meta.url), "utf8"),
  );
  for (const { name, deliveries, expected } of cases) {
    assert.equal(formatResults(deliveries), expected, name);
  }
});

test("result push wakes idle Pi, queues busy Pi, and acknowledges only the accepted message", async () => {
  const handlers = new Map<string, (event: unknown) => Promise<void>>();
  const sent: { message: Record<string, unknown>; options: unknown }[] = [];
  const acks: unknown[] = [];
  let fail = false;
  const pi = {
    on(name: string, handler: (event: unknown) => Promise<void>) { handlers.set(name, handler); },
    sendMessage(message: Record<string, unknown>, options: unknown) {
      if (fail) throw new Error("not accepted");
      sent.push({ message, options });
    },
  } as unknown as ExtensionAPI;
  const client = fakeClient({
    "deliveries.ack": (params) => { acks.push({ method: "deliveries.ack", params }); return {}; },
  });
  registerDeliveryPush(pi, client);
  const push = (turn: number) => client.notify({ method: "deliveries.claim", params: { deliveries: [{ id: `d${turn}`, workerId: "w1", workerName: "worker", turn, status: "done", text: "answer", truncated: false, settledAt: 1 }] } });
  await push(1);
  assert.deepEqual(sent[0]!.options, { triggerTurn: true, deliverAs: "followUp" });
  assert.match(String(sent[0]!.message.content), /id="w1".*turn="1".*status="done"/);
  assert.equal(acks.length, 0, "void sendMessage return is NOT acceptance");
  await handlers.get("message_end")!({ message: { role: "custom", ...sent[0]!.message } });
  assert.deepEqual(acks, [{ method: "deliveries.ack", params: { ids: ["d1"] } }]);
  await push(2);
  assert.deepEqual(sent[1]!.options, { triggerTurn: true, deliverAs: "followUp" }, "busy follow-up must also retain triggerTurn:true");
  assert.equal(acks.length, 1, "busy queue must not ack before dequeued acceptance");
  await handlers.get("message_end")!({ message: { role: "assistant" } });
  assert.equal(acks.length, 1);
  await handlers.get("message_end")!({ message: { role: "custom", ...sent[1]!.message } });
  assert.equal(acks.length, 2);
  fail = true;
  await assert.rejects(Promise.resolve().then(() => push(3)), /not accepted/);
  assert.equal(acks.length, 2, "refused injection stays pending");
  await handlers.get("message_end")!({ message: { role: "custom", customType: "demi-results", details: { batch: JSON.stringify(["d3"]) } } });
  assert.equal(acks.length, 3, "a later matching message_end can acknowledge the retained claim");
});

// registerAckedPush is shared by result and request pushes; this covers both.
test("result claims survive a refused ack but pending batches clear at shutdown", async () => {
  const handlers = new Map<string, (event: unknown) => Promise<void>>();
  const sent: { message: Record<string, unknown>; options: unknown }[] = [];
  const attempts: string[][] = [];
  let failAck = true;
  const pi = {
    on(name: string, handler: (event: unknown) => Promise<void>) { handlers.set(name, handler); },
    sendMessage(message: Record<string, unknown>, options: unknown) { sent.push({ message, options }); },
  } as unknown as ExtensionAPI;
  const client = fakeClient({
    "deliveries.ack": async ({ ids }) => {
      attempts.push(ids);
      if (failAck) throw new Error("ack refused");
      return {};
    },
  });
  registerDeliveryPush(pi, client);
  const push = (id: string) => client.notify({
    method: "deliveries.claim",
    params: { deliveries: [{ id, workerId: "w1", workerName: "worker", turn: 1, status: "done", text: "answer", truncated: false, settledAt: 1 }] },
  });
  const messageEnd = (sentIndex: number, customType = "demi-results") => handlers.get("message_end")!({
    message: { role: "custom", ...sent[sentIndex]!.message, customType },
  });

  await push("d1");
  await messageEnd(0, "another-custom-type");
  await handlers.get("message_end")!({ message: { role: "custom", customType: "demi-results", details: { batch: "unknown" } } });
  assert.deepEqual(attempts, [], "only the matching custom type and batch can acknowledge");
  await assert.rejects(messageEnd(0), /ack refused/);
  assert.deepEqual(attempts, [["d1"]]);
  failAck = false;
  await messageEnd(0);
  assert.deepEqual(attempts, [["d1"], ["d1"]], "a refused ack leaves its batch available for retry");

  await push("d2");
  handlers.get("session_shutdown")!(undefined);
  await messageEnd(1);
  assert.deepEqual(attempts, [["d1"], ["d1"]], "shutdown discards pending batches without acknowledging them");
});
