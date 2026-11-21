import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import { registerAckedPush } from "./acked-push.ts";
import { formatRequests } from "./requests.ts";
import { method, notification, type Delivery, type RoutedRequest } from "./protocol.ts";
import { escape } from "./util.ts";

/** Pi's void sendMessage return is not acceptance; the matching consumed
 * custom message_end is. The hook precedes session append, not an fsync.
 * Claims arriving while Pi runs join one message at settle (`acked-push.ts`).
 */
export function registerDeliveryPush(pi: ExtensionAPI, client: BridgeClient): void {
  registerAckedPush(
    pi,
    client,
    notification.DELIVERIES_CLAIM,
    "demi-results",
    ({ params }) => ({
      ids: params.deliveries.map((delivery) => delivery.id),
      content: formatResults(params.deliveries),
    }),
    (ids) => client.call(method.DELIVERIES_ACK, { ids }),
  );
}

/** Same text as `demi_protocol::envelope::format_results` (golden fixture);
 * an owner-prompted turn adds `prompted_by="owner" prompt="<excerpt>"`. */
export function formatResults(deliveries: Delivery[]): string {
  return deliveries.map((v) => {
    const prompted = v.ownerPrompt == null ? "" : ` prompted_by="owner" prompt="${escape(v.ownerPrompt)}"`;
    return `<agent-result id="${escape(v.workerId)}" name="${escape(v.workerName)}" turn="${v.turn}" status="${v.status}"${prompted}>\n${resultBody(v)}\n</agent-result>`;
  }).join("\n");
}

/** One push's text: results, then requests (`envelope::format_batch`). */
export function formatBatch(deliveries: Delivery[], requests: RoutedRequest[]): string {
  return [formatResults(deliveries), formatRequests(requests)].filter((part) => part !== "").join("\n");
}

/** The settled text, plus the error of an error/rate_limited turn (as demid's
 * `result_body`); a closing tag is written `<\/agent-result` so the body
 * cannot end its envelope early. */
function resultBody(v: Delivery): string {
  const body = v.error == null || v.error === ""
    ? v.text
    : v.text === "" ? `error: ${v.error}` : `${v.text}\n\nerror: ${v.error}`;
  return body.replaceAll("</agent-result", "<\\/agent-result");
}
