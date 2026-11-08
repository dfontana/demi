// Compile only: deliberately outside bridge/test/*.test.ts. Never execute.
import type { BridgeClient } from "../src/client.ts";
import { fakeClient } from "../test/fake-client.ts";
import {
  method, notification, MAX_WAIT_MS, RESULT_TEXT_CAP,
  type AgentRow, type AttachStatus, type Disposition, type TranscriptPage,
  type AgentResult, type WaitResult, type Notification, type Method, type MethodResult,
} from "../src/protocol.ts";

declare const client: BridgeClient;
declare const signal: AbortSignal;
declare const dynamic: string;
declare const union: "agents.get" | "agents.send";

const rows: Promise<AgentRow[]> = client.call(method.AGENTS_LIST);
const rowsExplicitEmpty: Promise<AgentRow[]> = client.call("agents.list", {});
const sent: Promise<Disposition> = client.call(method.AGENTS_SEND, { id: "a", text: "hello", mode: "follow_up" });
const page: Promise<TranscriptPage> = client.call("transcript.get", { id: "a", before: { launch: 1, index: 2 }, limit: 200 });
const status: Promise<AttachStatus | null> = client.call("attach.status", { id: "a" });
const result: Promise<AgentResult | null> = client.call("agents.result", { id: "a", full: true });
const wait: Promise<WaitResult> = client.callIsolated(method.AGENTS_WAIT, { ids: ["a"], timeoutMs: MAX_WAIT_MS }, signal);
const isolatedRows: Promise<AgentRow[]> = client.callIsolated(method.AGENTS_LIST, undefined, signal);
const isolatedSend: Promise<Disposition> = client.callIsolated("agents.send", { id: "a", text: "x" });
client.call("requests.list");
client.call("events.subscribe");
client.call("hello", { client: "bridge", protocolVersion: 4, agentId: "a" });
const bytes: 16384 = RESULT_TEXT_CAP;
const ms: 120000 = MAX_WAIT_MS;
void [rows, rowsExplicitEmpty, sent, page, status, result, wait, isolatedRows, isolatedSend, bytes, ms];

// Every served method, including connection handlers, has a usable call shape.
const all = {
  "hello": client.call("hello", { client: "cli", protocolVersion: 4 }),
  "tui.presence": client.call("tui.presence", { visible: true }),
  "daemon.status": client.call("daemon.status"),
  "daemon.shutdown": client.call("daemon.shutdown"),
  "director.ensure": client.call("director.ensure"),
  "director.new": client.call("director.new"),
  "agents.list": rows,
  "agents.get": client.call("agents.get", { id: "a" }),
  "agents.spawn": client.call("agents.spawn", { cwd: "/repo", role: "worker", task: "work" }),
  "agents.send": sent,
  "agents.result": result,
  "agents.wait": wait,
  "agents.commands": client.call("agents.commands", { id: "a" }),
  "agents.compact": client.call("agents.compact", { id: "a", instructions: "keep context" }),
  "agents.configure": client.call("agents.configure", { id: "a", model: "p/m", thinking: "high" }),
  "agents.models": client.call("agents.models", { id: "a" }),
  "agents.control": client.call("agents.control", { id: "a", action: { kind: "set_session_name", data: { name: "name" } } }),
  "agents.interrupt": client.call("agents.interrupt", { id: "a" }),
  "agents.dequeue": client.call("agents.dequeue", { id: "a" }),
  "agents.stop": client.call("agents.stop", { id: "a", mode: "park" }),
  "agents.remove": client.call("agents.remove", { id: "a", workspace: "keep" }),
  "agents.resume": client.call("agents.resume", { id: "a" }),
  "workspaces.diff": client.call("workspaces.diff", { id: "a" }),
  "workspaces.forget": client.call("workspaces.forget", { id: "a", deleteDir: false }),
  "attach.begin": client.call("attach.begin", { id: "a", force: false }),
  "attach.end": client.call("attach.end", { id: "a", leaseId: "l" }),
  "attach.release": client.call("attach.release", { id: "a" }),
  "attach.status": status,
  "transcript.get": page,
  "events.subscribe": client.call("events.subscribe", { since: { a: { launch: 1, seq: 2, idx: 0 } } }),
  "requests.list": client.call("requests.list", { agentId: "a", subtree: true }),
  "requests.respond": client.call("requests.respond", { requestId: "r", response: { kind: "elicitation", response: { action: "cancel" } } }),
  "requests.ack": client.call("requests.ack", { ids: ["r"] }),
  "deliveries.ack": client.call("deliveries.ack", { ids: ["d"] }),
  "mcp.catalog": client.call("mcp.catalog", { cwd: "/repo" }),
} satisfies { [M in Method]: Promise<MethodResult<M>> };
void all;

// @ts-expect-error unserved method
client.call("test.echo");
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
// @ts-expect-error attach.status remains nullable
const nonnull: Promise<AttachStatus> = client.call("attach.status", { id: "a" });
// @ts-expect-error result remains nullable
const nonnullResult: Promise<AgentResult> = client.call("agents.result", { id: "a" });
// @ts-expect-error transcript.get returns paging fields, not an arbitrary selected return type
const wrongResult: Promise<WaitResult> = client.call("transcript.get", { id: "a" });
// @ts-expect-error no caller-selected return generic
client.call<Disposition>("agents.send", { id: "a", text: "x" });
// @ts-expect-error union method cannot be paired with just one branch's params
client.call(union, { id: "a" });
// @ts-expect-error explicit generic cannot break method/params correlation
client.call<Method>("agents.get", { ids: ["a"] });
// @ts-expect-error explicit method union cannot accept mismatched params
client.call<"agents.get" | "agents.send">("agents.send", { id: "a" });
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
const isolatedNonnull: Promise<AttachStatus> = client.callIsolated("attach.status", { id: "a" });
// @ts-expect-error isolated method union must also keep params correlated
client.callIsolated<"agents.get" | "agents.send">("agents.send", { id: "a" });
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
