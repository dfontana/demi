// Compile only: deliberately outside bridge/test/*.test.ts. Never execute.
import type { BridgeClient } from "../src/client.ts";
import { fakeClient } from "../test/fake-client.ts";
import {
  method, notification, MAX_WAIT_MS, RESULT_TEXT_CAP,
  type AgentRow, type Disposition,
  type AgentResult, type WaitResult, type Notification, type Method, type MethodResult,
} from "../src/protocol.ts";

declare const client: BridgeClient;
declare const signal: AbortSignal;
declare const dynamic: string;

const rows: Promise<AgentRow[]> = client.call(method.AGENTS_LIST);
const rowsExplicitEmpty: Promise<AgentRow[]> = client.call("agents.list", {});
const sent: Promise<Disposition> = client.call(method.AGENTS_SEND, { id: "a", text: "hello", mode: "follow_up" });
const result: Promise<AgentResult | null> = client.call("agents.result", { id: "a", full: true });
const wait: Promise<WaitResult> = client.callIsolated(method.AGENTS_WAIT, { ids: ["a"], timeoutMs: MAX_WAIT_MS }, signal);
const isolatedRows: Promise<AgentRow[]> = client.callIsolated(method.AGENTS_LIST, undefined, signal);
const isolatedSend: Promise<Disposition> = client.callIsolated("agents.send", { id: "a", text: "x" });
client.call("requests.list");
client.call("hello", { client: "bridge", protocolVersion: 5, agentId: "a" });
const bytes: 16384 = RESULT_TEXT_CAP;
const ms: 120000 = MAX_WAIT_MS;
void [rows, rowsExplicitEmpty, sent, result, wait, isolatedRows, isolatedSend, bytes, ms];

// Every method the bridge may call has a usable call shape.
const all = {
  "hello": client.call("hello", { client: "bridge", protocolVersion: 5 }),
  "agents.list": rows,
  "agents.get": client.call("agents.get", { id: "a" }),
  "agents.spawn": client.call("agents.spawn", { cwd: "/repo", role: "worker", task: "work" }),
  "agents.send": sent,
  "agents.result": result,
  "agents.wait": wait,
  "agents.stop": client.call("agents.stop", { id: "a", mode: "park" }),
  "agents.remove": client.call("agents.remove", { id: "a", workspace: "keep" }),
  "requests.list": client.call("requests.list", { agentId: "a", subtree: true }),
  "requests.respond": client.call("requests.respond", { requestId: "r", response: { kind: "elicitation", response: { action: "cancel" } } }),
  "requests.ack": client.call("requests.ack", { ids: ["r"] }),
  "deliveries.ack": client.call("deliveries.ack", { ids: ["d"] }),
  "agents.resolve": client.call("agents.resolve", { agent: "w1" }),
  "boards.threads": client.call("boards.threads", { parentId: "a" }),
  "boards.thread": client.call("boards.thread", { parentId: "a", threadId: "t" }),
  "boards.post": client.call("boards.post", { parentId: "a", clientKey: "key", draft: { kind: "reply", threadId: "t", body: "note" } }),
} satisfies { [M in Method]: Promise<MethodResult<M>> };
void all;

// @ts-expect-error unserved method
client.call("test.echo");
// @ts-expect-error methods the bridge does not use are not generated
client.call("transcript.get", { id: "a" });
// @ts-expect-error arbitrary strings are not served methods
client.call(dynamic);
// @ts-expect-error required params
client.call("agents.get");
// @ts-expect-error wrong params must not widen the inferred method
client.call("agents.get", { text: "x" });
// @ts-expect-error wrong property is not allowed even with required fields
client.call("agents.get", { id: "a", text: "x" });
// @ts-expect-error empty params are not arbitrary records
client.call("agents.list", { id: "a" });
// @ts-expect-error send mode is a literal union
client.call("agents.send", { id: "a", text: "x", mode: "followUp" });
// @ts-expect-error send returns a string, not a disposition wrapper
const wrapped: Promise<{ disposition: Disposition }> = client.call("agents.send", { id: "a", text: "x" });
// @ts-expect-error result remains nullable
const nonnullResult: Promise<AgentResult> = client.call("agents.result", { id: "a" });
// @ts-expect-error agents.list returns rows, not an arbitrary selected return type
const wrongResult: Promise<WaitResult> = client.call("agents.list");
// @ts-expect-error no caller-selected return generic
client.call<Disposition>("agents.send", { id: "a", text: "x" });
// @ts-expect-error isolated path rejects fake method names
client.callIsolated("test.wait", {}, signal);
// @ts-expect-error isolated path requires params
client.callIsolated("agents.get");
// @ts-expect-error isolated path does not infer a wider method from params
client.callIsolated("agents.get", { timeoutMs: 0 }, signal);
// @ts-expect-error isolated path rejects extra fields
client.callIsolated("agents.get", { id: "a", text: "x" }, signal);
// @ts-expect-error no caller-selected isolated return type
client.callIsolated<WaitResult>("agents.wait", {}, signal);
// @ts-expect-error isolated result remains nullable
const isolatedNonnull: Promise<AgentResult> = client.callIsolated("agents.result", { id: "a" });
// @ts-expect-error isolated third argument is an AbortSignal, not arbitrary options
client.callIsolated("agents.get", { id: "a" }, { timeoutMs: 0 });
// @ts-expect-error even test stubs must return the actual success type
fakeClient({ "agents.send": () => ({ disposition: "sent" }) });
// @ts-expect-error test stubs cannot register fake daemon methods
fakeClient({ "test.echo": () => ({}) });

function push(n: Notification): void {
  if (n.method === notification.DELIVERIES_CLAIM) {
    n.params.deliveries.map((delivery) => delivery.workerId);
    // @ts-expect-error discriminant narrows params
    n.params.requests;
  }
  if (n.method === notification.REQUESTS_CLAIM) n.params.requests.map((r) => r.request.id);
  if (n.method === notification.LAGGED) {
    // @ts-expect-error lagged has no payload
    n.params;
  }
}
// @ts-expect-error runtime future methods are not members of the known notification union
push({ method: "future.push", params: {} });
