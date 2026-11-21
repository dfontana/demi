import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import { notification, type Notification } from "./protocol.ts";

type AckedPushMethod = typeof notification.DELIVERIES_CLAIM | typeof notification.REQUESTS_CLAIM;
type AckedPush<M extends AckedPushMethod> = Extract<Notification, { method: M }>;

/** An idle Pi gets claims after this short pause, so the result and request
 * claims demid sends together start one turn, not two. */
export const PUSH_JOIN_MS = 25;
/** The custom type of one message carrying claims of more than one kind. */
export const MIXED_PUSH_TYPE = "demi-batch";

/** One daemon claim (a `deliveries.claim` or `requests.claim` batch). */
interface Claim {
  order: number;
  customType: string;
  ids: string[];
  content: string;
  ack: (ids: string[]) => Promise<unknown>;
}

/** Claims bound for one Pi session, shared by every registered kind. */
interface Outbox {
  kinds: number;
  customTypes: Set<string>;
  held: Claim[];
  /** Sent messages by their `details.batch` key, until acknowledged. */
  sent: Map<string, Claim[]>;
  running: boolean;
  timer: ReturnType<typeof setTimeout> | undefined;
  flush: (triggerTurn: boolean) => void;
}

const outboxes = new WeakMap<object, Outbox>();

/** While Pi runs, claims wait in the bridge and reach it together, as one
 * custom message, when the run settles: Pi drains queued follow-ups one per
 * model call, so a burst would otherwise cost a model call each. An idle Pi
 * gets them after {@link PUSH_JOIN_MS} as a new turn (best effort: Pi's
 * pre-run preparation and manual compaction are not tracked). A run that
 * settles aborted (Escape) keeps them held until the next run settles. Results come before
 * requests, as demid's headless `format_batch`. Each claim is acknowledged
 * on its own once the matching custom `message_end` shows Pi consumed the
 * message (processing, not an fsync). */
function outbox(pi: ExtensionAPI): Outbox {
  const existing = outboxes.get(pi);
  if (existing) return existing;
  const box: Outbox = {
    kinds: 0,
    customTypes: new Set([MIXED_PUSH_TYPE]),
    held: [],
    sent: new Map(),
    running: false,
    timer: undefined,
    flush(triggerTurn) {
      clearTimeout(box.timer);
      box.timer = undefined;
      if (!box.held.length) return;
      const claims = box.held.splice(0).sort((a, b) => a.order - b.order);
      const types = new Set(claims.map((claim) => claim.customType));
      const customType = types.size === 1 ? claims[0]!.customType : MIXED_PUSH_TYPE;
      const batch = JSON.stringify(claims.flatMap((claim) => claim.ids));
      box.sent.set(batch, claims);
      try {
        pi.sendMessage({
          customType,
          content: claims.map((claim) => claim.content).join("\n"),
          display: true,
          details: { batch },
        }, {
          // true starts an idle turn AND keeps a (racing) busy delivery in
          // Pi's follow-up queue; false appends it without waking Pi.
          triggerTurn,
          deliverAs: "followUp",
        });
      } catch {
        // Not accepted: the claims stay unacknowledged (pending in demid)
        // until a matching message_end or the next connection.
      }
    },
  };
  outboxes.set(pi, box);
  pi.on("session_shutdown", () => {
    clearTimeout(box.timer);
    box.timer = undefined;
    box.held = [];
    box.sent.clear();
    box.running = false;
  });
  pi.on("agent_start", () => {
    box.running = true;
  });
  pi.on("agent_settled", (event) => {
    box.running = false;
    // After Escape, start no turn: an idle append emits no extension
    // message_end, so it could never be acknowledged. The claims wait for
    // the owner's next run to settle (or the lease's return to demid).
    if (!(event as { aborted?: boolean } | undefined)?.aborted) box.flush(true);
  });
  pi.on("message_end", async (event) => {
    const message = event.message;
    if (message.role !== "custom" || !box.customTypes.has(message.customType)) return;
    const key = (message.details as { batch?: string } | undefined)?.batch;
    if (!key) return;
    const claims = box.sent.get(key);
    if (!claims) return;
    // Keep an unacknowledged claim on any disconnected/refused ack, but still
    // try the others. Demid offers it again after reconnect; repeats carry
    // the same stable ids.
    let failure: unknown;
    for (const claim of [...claims]) {
      try {
        await claim.ack(claim.ids);
        claims.splice(claims.indexOf(claim), 1);
      } catch (error) {
        failure ??= error;
      }
    }
    if (!claims.length) box.sent.delete(key);
    if (failure !== undefined) throw failure;
  });
  return box;
}

/** Register one kind of daemon claim for the joined pushes ({@link outbox}). */
export function registerAckedPush<M extends AckedPushMethod>(
  pi: ExtensionAPI,
  client: BridgeClient,
  notificationMethod: M,
  customType: string,
  prepare: (push: AckedPush<M>) => { ids: string[]; content: string },
  ack: (ids: string[]) => Promise<unknown>,
): void {
  const box = outbox(pi);
  const order = box.kinds++;
  box.customTypes.add(customType);
  client.onNotification((push) => {
    if (push.method !== notificationMethod) return;
    const { ids, content } = prepare(push as AckedPush<M>);
    if (!ids.length) return;
    // After a reconnect demid re-offers unacknowledged rows, possibly
    // regrouped: a new claim supersedes every older claim of its kind that
    // shares an id (demid acks only the exact current id set).
    const overlaps = (claim: Claim) => claim.customType === customType && claim.ids.some((id) => ids.includes(id));
    box.held = box.held.filter((claim) => !overlaps(claim));
    for (const [key, claims] of box.sent) {
      const kept = claims.filter((claim) => !overlaps(claim));
      if (kept.length) box.sent.set(key, kept);
      else box.sent.delete(key);
    }
    box.held.push({ order, customType, ids, content, ack });
    if (!box.running && box.timer === undefined) {
      // A run that starts meanwhile (the owner's prompt) takes them at settle.
      box.timer = setTimeout(() => { if (!box.running) box.flush(true); }, PUSH_JOIN_MS);
    }
  });
}
