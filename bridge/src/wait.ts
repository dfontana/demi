import { setTimeout as sleep } from "node:timers/promises";
import {
  MAX_WAIT_MS,
  method,
  type AgentId,
  type WaitResult,
} from "./protocol.ts";
import {
  BridgeDeadlineError,
  BridgeDisconnectedError,
  type BridgeClient,
} from "./client.ts";

const WAIT_RETRY_INITIAL_MS = 250;
const WAIT_RETRY_MAX_MS = 2_000;
const WAIT_ZERO_POLL_TRANSPORT_MS = 2_000;
const WAIT_REPLY_GRACE_MS = 2_000;

/**
 * `agents.wait` on its own identity-bound connection. A disconnect releases
 * coverage; start a new wait within the original budget. A daemon reply write
 * that consumed a result before disconnect will not be undone.
 */
export async function waitForResults(
  client: BridgeClient,
  ids: AgentId[] | undefined,
  timeoutMs: number | undefined,
  signal: AbortSignal | undefined,
): Promise<WaitResult> {
  const started = Date.now();
  const serverDeadline = started + (timeoutMs ?? MAX_WAIT_MS);
  // A zero-duration wait still needs a bounded socket/hello/one-poll budget.
  // Positive waits get only a short response grace beyond the server timeout.
  const transportDeadline = timeoutMs === 0
    ? started + WAIT_ZERO_POLL_TRANSPORT_MS
    : serverDeadline + WAIT_REPLY_GRACE_MS;
  let backoff = WAIT_RETRY_INITIAL_MS;
  let first = true;
  for (;;) {
    signal?.throwIfAborted();
    const now = Date.now();
    const remaining = Math.max(0, serverDeadline - now);
    if (!first && timeoutMs !== 0 && remaining === 0) {
      throw new Error("Demi daemon did not come back within the wait");
    }
    const wanted = first ? timeoutMs : remaining;
    first = false;
    try {
      return await client.wait({
        ...(ids === undefined ? {} : { ids }),
        ...(wanted === undefined ? {} : { timeoutMs: wanted }),
      }, signal, transportDeadline);
    } catch (error) {
      if (error instanceof BridgeDeadlineError || error instanceof BridgeDisconnectedError) {
        const left = (timeoutMs === 0 ? transportDeadline : serverDeadline) - Date.now();
        if (left <= 0) {
          throw new Error(`${error.message}; the Demi daemon did not come back within the wait`);
        }
        await sleep(Math.min(backoff, left), undefined, { signal });
        backoff = Math.min(WAIT_RETRY_MAX_MS, backoff * 2);
        continue;
      }
      throw error;
    }
  }
}
