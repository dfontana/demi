import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import type { RequestsClaim, RoutedRequest } from "./protocol.ts";

/** Match M2-05 result acceptance: Pi's sendMessage is void, so acknowledge
 * only the matching custom message_end, not the API return. */
export function registerRequestPush(pi: ExtensionAPI, client: BridgeClient): void {
  const pending = new Map<string, string[]>();
  pi.on("session_shutdown", () => { pending.clear(); });
  pi.on("message_end", async (event) => {
    const message = event.message;
    if (message.role !== "custom" || message.customType !== "demi-requests") return;
    const key = (message.details as { batch?: string } | undefined)?.batch;
    if (!key) return;
    const ids = pending.get(key);
    if (!ids) return;
    await client.call("requests.ack", { ids });
    pending.delete(key);
  });
  client.onNotification((notification) => {
    if (notification.method !== "requests.claim") return;
    const requests = (notification.params as RequestsClaim).requests;
    if (!requests.length) return;
    const ids = requests.map((r) => r.request.id);
    const batch = JSON.stringify(ids);
    pending.set(batch, ids);
    pi.sendMessage({
      customType: "demi-requests",
      content: formatRequests(requests),
      display: true,
      details: { batch },
    }, {
      triggerTurn: true,
      deliverAs: "followUp",
    });
  });
}

export function formatRequests(requests: RoutedRequest[]): string {
  return requests.map((r) => {
    const body = JSON.stringify(r.request.body, null, 2);
    return `<agent-request id="${escape(r.request.id)}" agent="${escape(r.agentName)}">\n${escape(body)}\n</agent-request>`;
  }).join("\n");
}

function escape(value: string): string {
  return value.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}
