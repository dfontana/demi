import { randomUUID } from "node:crypto";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import { method, notification, type BridgeClaim } from "./protocol.ts";

export const PUSH_JOIN_MS = 25;
export const MIXED_PUSH_TYPE = "demi-batch";

type Claim = BridgeClaim & { epoch: number };

/** A session-local queue. Matching custom message_end means Pi processed the
 * message, not that it persisted it. Demid owns claims, reoffers and commits. */
export function registerAckedPush(pi: ExtensionAPI, client: BridgeClient): void {
  const namespace = randomUUID();
  let next = 0;
  let running = false;
  let heldAfterAbort = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let held: Claim[] = [];
  const sent = new Map<string, { customType: string; claims: Claim[] }>();
  const current = (claim: Claim) => client.isCurrentEpoch(claim.epoch);

  function cancelTimer() {
    clearTimeout(timer);
    timer = undefined;
  }

  function flush() {
    cancelTimer();
    const live = held.filter(current);
    held = [];
    if (!live.length) return;
    // Arrival order within a kind; all results before requests.
    const results = live.filter((c) => c.kind === "deliveries");
    const requests = live.filter((c) => c.kind === "requests");
    const claims = [...results, ...requests];
    const customType = results.length
      ? requests.length ? MIXED_PUSH_TYPE : "demi-results"
      : "demi-requests";
    for (const claim of live) {
      if (claim.kind === "handback") send("demi-handback", [claim]);
      if (claim.kind === "owner_decision") send("demi-owner-decision", [claim]);
    }
    if (claims.length) send(customType, claims);
  }

  function send(customType: string, claims: Claim[]) {
    const batch = `${namespace}:${++next}`;
    sent.set(batch, { customType, claims });
    try {
      pi.sendMessage({ customType, content: claims.map((c) => c.text).join("\n"), display: true, details: { batch } },
        { triggerTurn: true, deliverAs: "followUp" });
    } catch {
      // No acceptance; demid still owns the claims until disconnect or lease return.
      sent.delete(batch);
    }
  }

  pi.on("agent_start", () => {
    cancelTimer();
    running = true;
  });
  pi.on("agent_settled", (event) => {
    running = false;
    if (event.aborted) {
      cancelTimer();
      heldAfterAbort ||= held.length !== 0;
      return;
    }
    heldAfterAbort = false;
    flush();
  });
  pi.on("session_shutdown", () => {
    cancelTimer();
    running = false;
    heldAfterAbort = false;
    held = [];
    sent.clear();
  });
  pi.on("message_end", async ({ message }) => {
    if (message.role !== "custom") return;
    const key = (message.details as { batch?: unknown } | undefined)?.batch;
    if (typeof key !== "string") return;
    const pending = sent.get(key);
    if (!pending || message.customType !== pending.customType) return;
    sent.delete(key);
    const acks = await Promise.allSettled(pending.claims.filter(current).map((claim) =>
      client.callInEpoch(claim.epoch, method.BRIDGE_ACK, { token: claim.token })));
    const failure = acks.find((ack) => ack.status === "rejected");
    if (failure) throw failure.reason;
  });

  client.onNotification((push, epoch) => {
    if (push.method !== notification.BRIDGE_CLAIM) return;
    held = held.filter(current);
    for (const [key, pending] of sent) {
      if (!pending.claims.some(current)) sent.delete(key);
    }
    held.push({ ...push.params, epoch });
    if (!running && !heldAfterAbort && timer === undefined) {
      timer = setTimeout(() => {
        timer = undefined;
        if (!running && !heldAfterAbort) flush();
      }, PUSH_JOIN_MS);
    }
  });
}
