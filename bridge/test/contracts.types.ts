// Compile only: inference and rejection checks for the generated daemon contract.
import type { BridgeClient } from "../src/client.ts";
import {
  MAX_WAIT_MS, method, notification,
  type AgentResult, type AgentRow, type Disposition, type Notification, type WaitResult,
} from "../src/protocol.ts";

declare const client: BridgeClient;
declare const signal: AbortSignal;
declare const epoch: number;
declare const deadline: number;

const rows: Promise<AgentRow[]> = client.call(method.AGENTS_LIST);
const sent: Promise<Disposition> = client.call("agents.send", { id: "a", text: "hello", mode: "follow_up" });
const result: Promise<AgentResult | null> = client.call("agents.result", { id: "a" });
const wait: Promise<WaitResult> = client.wait({ ids: ["a"], timeoutMs: MAX_WAIT_MS }, signal, deadline);
const cancellable: Promise<AgentRow[]> = client.callWith("agents.list", {}, { signal, deadline });
const ack: Promise<{}> = client.callInEpoch(epoch, method.BRIDGE_ACK, { token: "t" });
void [rows, sent, result, wait, cancellable, ack];

// @ts-expect-error Only generated daemon methods are callable.
client.call("not.a.method");
// @ts-expect-error Required params remain required.
client.call("agents.get");
// @ts-expect-error Params do not widen the selected method.
client.call("agents.get", { text: "x" });
// @ts-expect-error Send mode is a wire literal.
client.call("agents.send", { id: "a", text: "x", mode: "followUp" });
// @ts-expect-error Result types are inferred, not caller-selected.
client.call<WaitResult>("agents.send", { id: "a", text: "x" });
// @ts-expect-error Nullable daemon results stay nullable.
const nonnull: Promise<AgentResult> = client.call("agents.result", { id: "a" });
function checkNotification(value: Notification): void {
  if (value.method === notification.BRIDGE_CLAIM) {
    value.params.kind satisfies "deliveries" | "requests" | "handback" | "owner_decision";
    value.params.token satisfies string;
    value.params.text satisfies string;
  }
  if (value.method === notification.LAGGED) {
    // @ts-expect-error lagged has no payload.
    value.params;
  }
}
void checkNotification;
