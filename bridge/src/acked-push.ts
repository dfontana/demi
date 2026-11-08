import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import { notification, type Notification } from "./protocol.ts";

type AckedPushMethod = typeof notification.DELIVERIES_CLAIM | typeof notification.REQUESTS_CLAIM;
type AckedPush<M extends AckedPushMethod> = Extract<Notification, { method: M }>;

/** Register one Pi follow-up push whose daemon claim is acknowledged on consumption. */
export function registerAckedPush<M extends AckedPushMethod>(
  pi: ExtensionAPI,
  client: BridgeClient,
  notificationMethod: M,
  customType: string,
  prepare: (push: AckedPush<M>) => { ids: string[]; content: string },
  ack: (ids: string[]) => Promise<unknown>,
): void {
  const pending = new Map<string, string[]>();
  pi.on("session_shutdown", () => { pending.clear(); });
  pi.on("message_end", async (event) => {
    const message = event.message;
    if (message.role !== "custom" || message.customType !== customType) return;
    const key = (message.details as { batch?: string } | undefined)?.batch;
    if (!key) return;
    const ids = pending.get(key);
    if (!ids) return;
    // Keep the pending row on any disconnected/refused ack. Demid will offer
    // it again after reconnect; repeats carry the same stable ids.
    await ack(ids);
    pending.delete(key);
  });
  client.onNotification((push) => {
    if (push.method !== notificationMethod) return;
    const { ids, content } = prepare(push as AckedPush<M>);
    if (!ids.length) return;
    const batch = JSON.stringify(ids);
    pending.set(batch, ids);
    pi.sendMessage({
      customType,
      content,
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
