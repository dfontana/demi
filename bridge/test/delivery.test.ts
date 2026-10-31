import assert from "node:assert/strict";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient, NotificationHandler } from "../src/client.ts";
import { registerDeliveryPush } from "../src/delivery.ts";

test("result push wakes idle Pi, queues busy Pi, and acknowledges only the accepted message", async () => {
  const handlers = new Map<string, (event: unknown) => Promise<void>>();
  const sent: { message: Record<string, unknown>; options: unknown }[] = [];
  const acks: unknown[] = [];
  let notify!: NotificationHandler;
  let fail = false;
  const pi = {
    on(name: string, handler: (event: unknown) => Promise<void>) { handlers.set(name, handler); },
    sendMessage(message: Record<string, unknown>, options: unknown) {
      if (fail) throw new Error("not accepted");
      sent.push({ message, options });
    },
  } as unknown as ExtensionAPI;
  const client = {
    onNotification(handler: NotificationHandler) { notify = handler; },
    async call(method: string, params: unknown) { acks.push({ method, params }); },
  } as unknown as BridgeClient;
  registerDeliveryPush(pi, client);
  const push = (turn: number) => notify({ method: "deliveries.claim", params: { deliveries: [{ id: `d${turn}`, workerId: "w1", workerName: "worker", turn, status: "done", text: "answer" }] } });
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
  assert.throws(() => push(3), /not accepted/);
  assert.equal(acks.length, 2, "refused injection stays pending");
});
