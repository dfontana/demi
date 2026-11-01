import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { BridgeClient } from "./client.ts";
import type { InteractionRequest, InteractionResponse, RequestsClaim, RoutedRequest } from "./protocol.ts";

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

/** Same text as demid's headless `format_requests`. Only attributes are
 * escaped; the JSON body is verbatim (like result text), except that a
 * literal closing tag is written `<\/agent-request`, which is the same JSON. */
export function formatRequests(requests: RoutedRequest[]): string {
  return requests.map((r) => {
    const body = JSON.stringify(r.request.body, null, 2).replaceAll("</agent-request", "<\\/agent-request");
    return `<agent-request id="${escape(r.request.id)}" agent="${escape(r.agentName)}">\n${body}\n${answerHint(r.request)}\n</agent-request>`;
  }).join("\n");
}

/** One line telling the model how to call the native `answer` tool. */
export function answerHint(request: InteractionRequest): string {
  const id = JSON.stringify(request.id);
  if (request.body.kind === "permission") {
    const options = (request.body.request.options ?? []).map((o) => o.optionId).join(", ");
    return `answer with: answer {"request_id":${id},"option_id":"<one of: ${options}>"} or {"request_id":${id},"action":"cancel"}`;
  }
  return `answer with: answer {"request_id":${id},"answer":<value>} (fills the form's "answer" field; "content":{...} for other fields; "action":"decline" or "cancel" to refuse)`;
}

/** The native `answer` tool's simple forms. */
export interface AnswerInput {
  answer?: unknown;
  content?: Record<string, unknown>;
  action?: string;
  option_id?: string;
  response?: unknown;
}

const ELICITATION_SHAPE = `{"answer":<value>} or {"content":{...}}, optional "action":"accept"|"decline"|"cancel" (default accept)`;
const PERMISSION_SHAPE = `{"option_id":"<optionId>"} or {"action":"cancel"}`;

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Wrap the native tool's simple forms into demid's `InteractionResponse`
 * envelope for the request's kind. A full envelope passes through unchanged. */
export function answerResponse(request: InteractionRequest | undefined, input: AnswerInput): InteractionResponse {
  const raw = input.response;
  if (isObject(raw) && (raw.kind === "elicitation" || raw.kind === "permission") && isObject(raw.response)) {
    const inner = raw.response;
    if ((raw.kind === "elicitation" && typeof inner.action === "string") || (raw.kind === "permission" && isObject(inner.outcome))) {
      return raw as InteractionResponse;
    }
  }
  const kind = request?.body.kind ?? (isObject(raw) && (raw.kind === "elicitation" || raw.kind === "permission") ? raw.kind : undefined);
  if (kind === undefined) {
    throw new Error(`request is not open in your subtree; for an open request pass ${ELICITATION_SHAPE}, or ${PERMISSION_SHAPE} for a permission`);
  }
  // Fold `response` (a bare value, a simple object, or an envelope whose
  // inner response is simple) into the simple fields; explicit fields win.
  let inner: unknown = raw;
  if (isObject(raw) && raw.kind === kind && "response" in raw) inner = raw.response;
  let { answer, content, action, option_id: optionId } = input;
  if (isObject(inner)) {
    const { action: a, content: c, optionId: o1, option_id: o2, outcome, answer: v, ...rest } = inner;
    action ??= typeof a === "string" ? a : undefined;
    content ??= isObject(c) ? c : undefined;
    optionId ??= typeof o1 === "string" ? o1 : typeof o2 === "string" ? o2 : undefined;
    if (isObject(outcome) && typeof outcome.optionId === "string") optionId ??= outcome.optionId;
    if (isObject(outcome) && outcome.outcome === "cancelled") action ??= "cancel";
    if (v !== undefined) answer ??= v;
    if (kind === "elicitation" && content === undefined && answer === undefined && Object.keys(rest).length) content = rest;
  } else if (inner !== undefined) {
    answer ??= inner;
  }
  action ??= "accept";
  if (!["accept", "decline", "cancel"].includes(action)) {
    throw new Error(`action must be accept, decline or cancel; expected ${kind === "permission" ? PERMISSION_SHAPE : ELICITATION_SHAPE}`);
  }
  if (kind === "permission") {
    if (action !== "accept") return { kind, response: { outcome: { outcome: "cancelled" } } };
    const options = request?.body.kind === "permission" ? request.body.request.options : [];
    const chosen = optionId ?? (typeof answer === "string" ? answer : undefined);
    const option = options.find((o) => o.optionId === chosen) ?? options.find((o) => o.name === chosen);
    const id = option?.optionId ?? (options.length ? undefined : chosen);
    if (id === undefined) {
      throw new Error(`expected ${PERMISSION_SHAPE}; option_id is one of: ${options.map((o) => o.optionId).join(", ")}`);
    }
    return { kind, response: { outcome: { outcome: "selected", optionId: id } } };
  }
  if (action !== "accept") return { kind, response: { action } } as InteractionResponse;
  if (content === undefined && answer !== undefined) content = { answer };
  if (content === undefined) throw new Error(`missing answer; expected ${ELICITATION_SHAPE}`);
  content = Object.fromEntries(
    Object.entries(content).map(([field, value]) => [field, coerce(request, field, value)]),
  );
  validateOptions(request, content);
  return { kind, response: { action: "accept", content } } as InteractionResponse;
}

function validateOptions(request: InteractionRequest | undefined, content: Record<string, unknown>): void {
  if (request?.body.kind !== "elicitation" || request.body.request.mode !== "form") return;
  const form = request.body.request;
  if (!("requestedSchema" in form)) return;
  const properties = form.requestedSchema.properties ?? {};
  for (const [field, value] of Object.entries(content)) {
    const property = properties[field];
    if (!property) continue;
    const choices: unknown[] = "enum" in property && Array.isArray(property.enum)
      ? property.enum
      : "oneOf" in property && Array.isArray(property.oneOf)
        ? property.oneOf.map((option: unknown) => isObject(option) ? option.const : undefined)
        : [];
    const options = choices.filter((option): option is string => typeof option === "string");
    if (options.length > 0 && (typeof value !== "string" || !options.includes(value))) {
      throw new Error(`invalid ${field} ${JSON.stringify(value)}; choose one of: ${options.join(", ")}`);
    }
  }
}

/** Booleans are often written as words; numbers and other values pass as is. */
function coerce(request: InteractionRequest | undefined, field: string, value: unknown): unknown {
  if (request?.body.kind !== "elicitation" || typeof value !== "string") return value;
  const form = request.body.request as { requestedSchema?: { properties?: Record<string, { type?: string }> } };
  if (form.requestedSchema?.properties?.[field]?.type !== "boolean") return value;
  const word = value.trim().toLowerCase();
  if (["true", "yes", "y"].includes(word)) return true;
  if (["false", "no", "n"].includes(word)) return false;
  return value;
}

function escape(value: string): string {
  return value.replaceAll("&", "&amp;").replaceAll('"', "&quot;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");
}
