import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { fakeClient } from "./fake-client.ts";
import { formatBatch, formatResults, registerDeliveryPush } from "../src/delivery.ts";
import { registerRequestPush } from "../src/requests.ts";
import { MIXED_PUSH_TYPE, PUSH_JOIN_MS } from "../src/acked-push.ts";
import type { Delivery, RoutedRequest } from "../src/protocol.ts";

test("result envelopes match the daemon's shared golden fixture", () => {
  // Attributes are escaped; text and errors are verbatim except a closing tag.
  const cases: { name: string; deliveries: Delivery[]; expected: string }[] = JSON.parse(
    readFileSync(new URL("../../fixtures/golden/result-envelopes.json", import.meta.url), "utf8"),
  );
  for (const { name, deliveries, expected } of cases) {
    assert.equal(formatResults(deliveries), expected, name);
  }
});

test("joined push envelopes match the daemon's shared golden fixture", () => {
  const cases: { name: string; deliveries: Delivery[]; requests: RoutedRequest[]; expected: string }[] = JSON.parse(
    readFileSync(new URL("../../fixtures/golden/batch-envelopes.json", import.meta.url), "utf8"),
  );
  for (const { name, deliveries, requests, expected } of cases) {
    assert.equal(formatBatch(deliveries, requests), expected, name);
  }
});

type Handler = (event?: unknown) => unknown;

function requestFor(id: string): RoutedRequest {
  return { agentName: "asker", request: { id, agentId: "a1", createdAt: 1, nativeId: "n1", body: { kind: "elicitation", request: { mode: "form", sessionId: "s", message: "which?", requestedSchema: { type: "object", properties: {} } } } } } as RoutedRequest;
}

/** A Pi stub recording sendMessage calls, plus the bridge's two pushes. */
function harness(options: { refuse?: () => boolean; failAck?: () => boolean } = {}) {
  const handlers = new Map<string, Handler>();
  const sent: { message: Record<string, unknown>; options: unknown }[] = [];
  const acks: { method: string; ids: string[] }[] = [];
  const pi = {
    on(name: string, handler: Handler) { handlers.set(name, handler); },
    sendMessage(message: Record<string, unknown>, opts: unknown) {
      if (options.refuse?.()) throw new Error("not accepted");
      sent.push({ message, options: opts });
    },
  } as unknown as ExtensionAPI;
  const ack = (method: string) => async ({ ids }: { ids: string[] }) => {
    acks.push({ method, ids });
    if (options.failAck?.()) throw new Error("ack refused");
    return {};
  };
  const client = fakeClient({ "deliveries.ack": ack("deliveries.ack"), "requests.ack": ack("requests.ack") });
  registerDeliveryPush(pi, client);
  registerRequestPush(pi, client);
  const result = (id: string, turn = 1) => client.notify({
    method: "deliveries.claim",
    params: { deliveries: [{ id, workerId: `w-${id}`, workerName: "worker", turn, status: "done", text: `answer ${id}`, truncated: false, settledAt: 1 }] },
  });
  const request = (id: string) => client.notify({ method: "requests.claim", params: { requests: [requestFor(id)] } });
  const notifyResults = (ids: string[]) => client.notify({
    method: "deliveries.claim",
    params: { deliveries: ids.map((id) => ({ id, workerId: `w-${id}`, workerName: "worker", turn: 1, status: "done" as const, text: `answer ${id}`, truncated: false, settledAt: 1 })) },
  });
  const fire = async (name: string, event?: unknown) => { await handlers.get(name)!(event); };
  const consume = (index: number) => fire("message_end", { message: { role: "custom", ...sent[index]!.message } });
  return { sent, acks, result, request, notifyResults, fire, consume };
}

const joinWindow = () => new Promise((resolve) => setTimeout(resolve, PUSH_JOIN_MS + 10));

test("idle Pi gets a claim as a new turn after the join window, acknowledged only on consumption", async () => {
  const h = harness();
  await h.result("d1");
  assert.equal(h.sent.length, 0);
  await joinWindow();
  assert.equal(h.sent.length, 1);
  assert.deepEqual(h.sent[0]!.options, { triggerTurn: true, deliverAs: "followUp" });
  assert.equal(h.sent[0]!.message.customType, "demi-results");
  assert.match(String(h.sent[0]!.message.content), /id="w-d1".*turn="1".*status="done"/);
  assert.deepEqual(h.acks, [], "void sendMessage return is NOT acceptance");
  await h.fire("message_end", { message: { role: "assistant" } });
  assert.deepEqual(h.acks, []);
  await h.consume(0);
  assert.deepEqual(h.acks, [{ method: "deliveries.ack", ids: ["d1"] }]);
});

test("claims arriving while Pi runs join one message at settle, results first, each acknowledged on its own", async () => {
  const h = harness();
  await h.fire("agent_start", {});
  await h.request("r1");
  await h.result("d1");
  await h.result("d2", 2);
  await joinWindow();
  assert.equal(h.sent.length, 0, "a running Pi gets nothing until the run settles");
  await h.fire("agent_settled", { aborted: false });
  assert.equal(h.sent.length, 1, "one message for the whole burst");
  assert.deepEqual(h.sent[0]!.options, { triggerTurn: true, deliverAs: "followUp" });
  assert.equal(h.sent[0]!.message.customType, MIXED_PUSH_TYPE);
  const content = String(h.sent[0]!.message.content);
  const delivery = (id: string, turn: number): Delivery => ({ id, workerId: `w-${id}`, workerName: "worker", turn, status: "done", text: `answer ${id}`, truncated: false, settledAt: 1 });
  assert.equal(content, formatBatch([delivery("d1", 1), delivery("d2", 2)], [requestFor("r1")]), "the same bytes as demid's format_batch");
  assert.ok(content.indexOf('id="w-d1"') < content.indexOf('id="w-d2"'));
  assert.ok(content.indexOf('id="w-d2"') < content.indexOf("<agent-request"), "results before requests");
  await h.consume(0);
  assert.deepEqual(h.acks, [
    { method: "deliveries.ack", ids: ["d1"] },
    { method: "deliveries.ack", ids: ["d2"] },
    { method: "requests.ack", ids: ["r1"] },
  ], "each daemon claim is acknowledged with exactly its own ids");
});

test("an aborted run's held claims wait for the next run to settle", async () => {
  const h = harness();
  await h.fire("agent_start", {});
  await h.result("d1");
  await h.fire("agent_settled", { aborted: true });
  await joinWindow();
  assert.equal(h.sent.length, 0, "no turn after Escape, and no unacknowledgeable idle append");
  await h.fire("agent_start", {});
  await h.fire("agent_settled", { aborted: false });
  assert.equal(h.sent.length, 1);
  assert.deepEqual(h.sent[0]!.options, { triggerTurn: true, deliverAs: "followUp" });
});

test("a regrouped claim after reconnect supersedes the older held and sent ones", async () => {
  const h = harness();
  await h.result("d1");
  await joinWindow();
  assert.equal(h.sent.length, 1);
  await h.fire("agent_start", {});
  // demid restarts; the unacknowledged d1 comes back together with d2.
  await h.notifyResults(["d1", "d2"]);
  await h.consume(0);
  assert.deepEqual(h.acks, [], "the superseded message can no longer acknowledge anything");
  await h.fire("agent_settled", { aborted: false });
  assert.equal(h.sent.length, 2);
  await h.consume(1);
  assert.deepEqual(h.acks, [{ method: "deliveries.ack", ids: ["d1", "d2"] }]);
});

test("refused injections and acks stay pending; shutdown discards without acknowledging", async () => {
  let refuse = true;
  let failAck = false;
  const h = harness({ refuse: () => refuse, failAck: () => failAck });
  await h.result("d1");
  await joinWindow();
  assert.equal(h.sent.length, 0, "refused");
  await h.fire("message_end", { message: { role: "custom", customType: "demi-results", details: { batch: JSON.stringify(["d1"]) } } });
  assert.equal(h.acks.length, 1, "a later matching message_end can acknowledge the retained claim");
  refuse = false;
  failAck = true;
  await h.result("d2");
  await joinWindow();
  await h.fire("message_end", { message: { role: "custom", ...h.sent[0]!.message, customType: "another-custom-type" } });
  await h.fire("message_end", { message: { role: "custom", customType: "demi-results", details: { batch: "unknown" } } });
  assert.equal(h.acks.length, 1, "only the matching custom type and batch can acknowledge");
  await assert.rejects(h.consume(0), /ack refused/);
  failAck = false;
  await h.consume(0);
  assert.deepEqual(h.acks.map((a) => a.ids), [["d1"], ["d2"], ["d2"]], "a refused ack leaves its claim for retry");
  await h.result("d3");
  await joinWindow();
  await h.fire("session_shutdown");
  await h.consume(1);
  assert.equal(h.acks.length, 3, "shutdown discards sent claims without acknowledging them");
});
