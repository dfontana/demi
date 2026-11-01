import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import type { DeliveriesClaim, Delivery } from "./protocol.ts";

/** Pi's sendMessage is void and hides async failures. Ack the matching
 * message_end instead: Pi has dequeued and processed the custom message.
 * Extension hooks run before Pi appends it; this is acceptance, not fsync.
 * Returning from sendMessage, or writing the daemon socket, is not acceptance.
 */
export function registerDeliveryPush(pi: ExtensionAPI, client: BridgeClient): void {
  const pending = new Map<string, string[]>();
  pi.on("session_shutdown", () => { pending.clear(); });
  pi.on("message_end", async (event) => {
    const message = event.message;
    if (message.role !== "custom" || message.customType !== "demi-results") return;
    const key = (message.details as { batch?: string } | undefined)?.batch;
    if (!key) return;
    const ids = pending.get(key);
    if (!ids) return;
    // Keep the pending row on any disconnected/refused ack. Demid will offer
    // it again after reconnect; repeats carry the same worker id and turn.
    await client.call("deliveries.ack", { ids });
    pending.delete(key);
  });
  client.onNotification((notification) => {
    if (notification.method !== "deliveries.claim") return;
    const deliveries = (notification.params as DeliveriesClaim).deliveries;
    if (!deliveries.length) return;
    const ids = deliveries.map((v) => v.id);
    const batch = JSON.stringify(ids);
    pending.set(batch, ids);
    pi.sendMessage({
      customType: "demi-results",
      content: formatResults(deliveries),
      display: true,
      details: { batch },
    }, {
      // true starts an idle turn AND keeps busy delivery in Pi's follow-up
      // queue. false during streaming would merely append without waking it.
      triggerTurn: true,
      deliverAs: "followUp",
    });
  });
}

export function formatResults(deliveries: Delivery[]): string {
  return deliveries.map((v) =>
    `<agent-result id="${escape(v.workerId)}" name="${escape(v.workerName)}" turn="${v.turn}" status="${v.status}">\n${resultBody(v)}\n</agent-result>`,
  ).join("\n");
}

/** The settled text, plus the error of an error/rate_limited turn (as demid's `result_body`). */
function resultBody(v: Delivery): string {
  if (v.error == null) return v.text;
  return v.text === "" ? `error: ${v.error}` : `${v.text}\n\nerror: ${v.error}`;
}
function escape(value: string): string {
  return value.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}
