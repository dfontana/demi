import { strict as assert } from "node:assert";
import { createHash } from "node:crypto";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerProjectOrigin } from "../src/project-origin.ts";
import { registerProjectReport } from "../src/project-report.ts";
import type { ProjectAuthority, ReportCheck } from "../src/protocol.ts";

const lead = "lead";
const authority: ProjectAuthority = { leadId: lead, directorId: "director", handler: "director", revision: 2 };
const eligible: ReportCheck = { authority, eligible: true };
const done = "Outcome: complete\nWrapped up.";
const opening = "Inspect the record.";
const response = (text: string) => ({ type: "text", text });
const user = (text: string) => ({ role: "user", content: [response(text)] });
const firstSteer = "Also inspect its date.";
const secondSteer = "Use the source date, not the import date.";
const reportKey = "demi.project_report.v1";
const originKey = "demi.project_origin.v1";

type Handler = (event: unknown, ctx: unknown) => unknown;
type Draft = { type: string; customType: string; content: string; display: boolean };
type Correction = { entries: Draft[]; continue: boolean };
function fixture({ mode = "rpc", check }: { mode?: string; check?: (call: number) => Promise<ReportCheck | null> } = {}) {
  const hooks = new Map<string, Handler[]>();
  const status: { key: string; value: Record<string, unknown> }[] = [];
  const pi = { on: (event: string, handler: Handler) => hooks.set(event, [...hooks.get(event) ?? [], handler]) } as unknown as ExtensionAPI;
  let calls = 0, idle = true, pending = false, leaf: object | undefined;
  const entries = new Map<string, object>();
  const abort = new AbortController();
  const ctx = { mode, isIdle: () => idle, hasPendingMessages: () => pending, signal: abort.signal,
    sessionManager: { getLeafEntry: () => leaf, getEntry: (id: string) => entries.get(id) }, ui: { setStatus: (key: string, text: string) => status.push({ key, value: JSON.parse(text) }) } };
  const observer = registerProjectReport(pi, lead, (signal) => {
    assert.ok(signal instanceof AbortSignal);
    ++calls;
    return check ? check(calls) : Promise.resolve(eligible);
  });
  registerProjectOrigin(pi, true, observer);
  const emit = async (type: string, data: object = {}) => {
    let proposed: unknown;
    for (const handler of hooks.get(type) ?? []) proposed = (await handler({ type, ...data }, ctx)) ?? proposed;
    return proposed;
  };
  const turn = async (content: string | object[], { stopReason = "stop", entryId = true, id = "answer-entry", started = true } = {}) => {
    const message = { role: "assistant", content: Array.isArray(content) ? content : [response(content)], stopReason };
    leaf = { id, type: "message", message };
    entries.set(id, leaf);
    if (started) await emit("message_start", { message });
    await emit("turn_end", { message, toolResults: [], outcome: "completed", messageEntryId: entryId ? id : undefined });
    return message;
  };
  return { emit, turn, abort, calls: () => calls, reports: () => status.filter(({ key }) => key === reportKey), status,
    setPending(value: boolean) { pending = value; }, setLeaf(value: object) { leaf = value; },
    append(id: string, value: object) { leaf = { id, ...value }; entries.set(id, leaf); },
    async start(input = {}) {
      idle = true;
      await emit("input", { source: "rpc", text: opening, ...input });
      idle = false;
      const sections: Record<string, string> = {};
      await emit("before_agent_start", { messageType: "user", prompt: opening, systemPromptOptions: { sections } });
      await emit("agent_start");
      await emit("message_start", { message: user(opening) });
      return sections;
    },
    steer: (text = firstSteer, override = {}) => emit("input", { source: "rpc", streamingBehavior: "steer", text, ...override }),
    consume: (text = firstSteer) => emit("message_start", { message: user(text) }),
    async end(content: string | object[], { continued = false, finalizedOpening = opening, intermediate = [], ...options }: {
      stopReason?: string; entryId?: boolean; id?: string; started?: boolean; continued?: boolean; finalizedOpening?: string; intermediate?: object[];
    } = {}) {
      const message = await turn(content, options);
      await emit("agent_end", { messages: [...continued ? [] : [user(finalizedOpening)], ...intermediate, message] });
    },
    async boundary(override = {}) {
      return await emit("agent_before_settle", { entries: [], continue: false, outcome: "completed", context: { pendingMessages: [] }, ...override }) as Correction | undefined;
    },
    async settle(aborted = false) { idle = true; await emit("agent_settled", { aborted }); },
  };
}

async function start(h: ReturnType<typeof fixture>) { await h.emit("session_start", { reason: "startup" }); return h.start(); }

test("ask-first guidance needs verified direct-lead identity, not a prediction of settlement eligibility", async () => {
  for (const handler of ["director", "owner"] as const) {
    const h = fixture({ check: async () => ({ authority: { ...authority, handler }, eligible: false }) });
    const prompt = (await start(h)).demi_project_report ?? "";
    assert.match(prompt, /cannot continue without a specific decision or input.*prefer one concise `ask_user_question` when available/);
    assert.match(prompt, /Do not reconfirm clear instructions or repeat an open or declined question/);
    assert.match(prompt, /Outcome: blocked.*State the blocker.*what would let work resume.*not a live question/);
  }
  for (const check of [null, { ...eligible, authority: { ...authority, leadId: "other" } }]) {
    const h = fixture({ check: async () => check });
    assert.equal((await start(h)).demi_project_report, undefined);
  }
});

test("an exact terminal report uses the Rust text join and the same witnessed outer attempt", async () => {
  const h = fixture();
  assert.match(JSON.stringify(await start(h)), /Outcome: complete, Outcome: chat, or Outcome: blocked/);
  await h.end([{ type: "thinking", thinking: "not visible" }, response("Outcome: blocked\r"), response("Déjà vu.\n")]);
  assert.equal(await h.boundary(), undefined);
  assert.deepEqual(h.reports(), []);
  await h.settle();
  const origin = h.status.at(-1);
  assert.equal(origin?.key, originKey);
  assert.equal(origin?.value.kind, "settled");
  assert.deepEqual(h.status.at(-2), { key: reportKey, value: {
    epoch: origin?.value.epoch, attempt: 1, authority,
    digest: createHash("sha256").update("Outcome: blocked\r\nDéjà vu.\n").digest("hex"),
  } });
  assert.equal(h.calls(), 2);
});

test("exact malformed headers and whitespace-only bodies get at most one correction", async () => {
  for (const invalid of ["Outcome: complete", "Outcome: complete\n\u0085\u00a0", "Outcome: Complete\nLooks done",
    " Outcome: complete\nLooks done", "Outcome: complete\r\r\nLooks done", "Answer\nOutcome: complete\nLooks done"]) {
    const h = fixture();
    await start(h);
    await h.end(invalid);
    const correction = await h.boundary();
    assert.equal(correction?.continue, true, invalid);
    const [draft] = correction.entries;
    assert.ok(draft);
    assert.equal(draft.customType, "demi-project-report-correction");
    assert.equal(draft.display, false);
    assert.match(draft.content, /^Restate your final answer now, without doing more work\./);
    assert.doesNotMatch(draft.content, /ask_user_question/);
    h.setLeaf({ id: "reminder", parentId: "answer-entry", ...draft });
    await h.emit("agent_start");
    await h.end(invalid, { continued: true });
    assert.equal(await h.boundary(), undefined, "do not request a second provider call for correction");
    await h.settle();
    assert.equal(h.reports().length, 1, "an attributable but malformed answer still has a witness");
  }
});

test("bookkeeping never replaces an earlier draft or hides an intervening context entry", async () => {
  const progress = { type: "custom", customType: "progress", data: 1 };
  const h = fixture();
  await start(h);
  await h.end("No header.");
  const proposal = await h.boundary({ entries: [progress] });
  assert.equal(proposal?.entries.length, 2);
  assert.deepEqual(proposal.entries[0], progress);
  h.append("tracker", { ...progress, parentId: "answer-entry" });
  h.append("reminder", { ...proposal.entries[1], parentId: "tracker" });
  await h.emit("agent_start");
  await h.end(done, { continued: true, id: "corrected" });
  await h.boundary();
  await h.settle();
  assert.equal(h.reports().length, 1);

  for (const entry of [
    { type: "custom_message", customType: "progress", content: "hidden", display: false },
    { type: "message", message: user("New input") }, { type: "context_edit" }, { type: "compaction" },
    { ...progress, customType: "demi-reserved" }, { type: "unknown" },
    { ...progress, parentId: "missing" }, { ...progress, parentId: "later" },
  ]) {
    const x = fixture();
    await start(x);
    await x.end(done);
    await x.boundary();
    x.append("later", { parentId: "answer-entry", ...entry });
    x.append("tracker", { ...progress, parentId: "later" });
    await x.settle();
    assert.deepEqual(x.reports(), [], JSON.stringify(entry));
  }
});

test("no correction for unsupported, ineligible, unverified or failed activity", async () => {
  for (const options of [
    { mode: "tui" }, { check: async () => null }, { check: async () => { throw new Error("old daemon"); } },
    { check: async () => ({ ...eligible, eligible: false }) },
    { check: async () => ({ ...eligible, authority: { ...authority, leadId: "not-the-lead" } }) },
    { check: async (call: number) => call === 1 ? eligible : { ...eligible, authority: { ...authority, revision: 3 } } },
  ]) {
    const h = fixture(options);
    await start(h);
    await h.end("No header.");
    assert.equal(await h.boundary(), undefined);
    await h.settle();
    assert.deepEqual(h.reports(), []);
  }
  for (const skip of ["no-settle-hook", "no-entry-id", "failed", "aborted", "queued", "old-context", "foreign-proposal",
    "foreign-continue", "extension-input", "expanded-input", "changed-opening", "identical-preflights"]) {
    const h = fixture();
    await h.emit("session_start", { reason: "startup" });
    if (skip === "identical-preflights") await h.emit("input", { source: "rpc", text: opening });
    await h.start(skip === "extension-input" ? { source: "extension" } : skip === "expanded-input" ? { text: "/template" } : {});
    await h.end("No header.", { entryId: skip !== "no-entry-id", stopReason: skip === "failed" ? "error" : "stop",
      finalizedOpening: skip === "changed-opening" ? "Modified after the opening event" : opening });
    if (skip === "aborted") h.abort.abort();
    if (skip === "queued") h.setPending(true);
    if (skip !== "no-settle-hook") assert.equal(await h.boundary(skip === "old-context" ? { context: undefined }
      : skip === "foreign-proposal" ? { entries: [{}] } : skip === "foreign-continue" ? { continue: true } : {}), undefined, skip);
    await h.settle(skip === "aborted");
    assert.deepEqual(h.reports(), [], skip);
  }
});

test("ordered busy steers can follow earlier tool-free stops but only the fresh answer is witnessed", async () => {
  const h = fixture();
  await start(h);
  const preliminary = "Outcome: complete\nOld evidence.";
  await h.steer();
  const prior = await h.turn(preliminary, { id: "earlier-stop" });
  await h.consume();
  await h.steer(secondSteer);
  const between = await h.turn("Outcome: chat\nBefore the second steer.", { id: "between-steers" });
  await h.consume(secondSteer);
  await h.end(done, { intermediate: [prior, user(firstSteer), between, user(secondSteer)] });
  assert.equal(await h.boundary(), undefined);
  assert.deepEqual(h.reports(), []);
  await h.settle();
  assert.equal(h.calls(), 2);
  assert.equal(h.reports().length, 1);
  assert.deepEqual(h.reports()[0]?.value, {
    epoch: h.status.at(-1)?.value.epoch, attempt: 1, authority,
    digest: createHash("sha256").update(done).digest("hex"),
  });
});

test("a proved steered answer can be Missing without starting a formatting correction", async () => {
  const h = fixture();
  await start(h);
  await h.steer();
  await h.consume();
  const malformed = "No header.";
  await h.end(malformed, { intermediate: [user(firstSteer)] });
  assert.equal(await h.boundary(), undefined);
  await h.settle();
  assert.equal(h.reports().length, 1);
  assert.equal(h.reports()[0]?.value.digest, createHash("sha256").update(malformed).digest("hex"));
});

test("non-steer and malformed RPC input cannot qualify, even if its user message matches", async () => {
  for (const [label, override] of Object.entries({
    followUp: { streamingBehavior: "followUp" }, missingBehavior: { streamingBehavior: undefined },
    extension: { source: "extension" }, interactive: { source: "interactive" },
    command: { text: "  /template" }, image: { images: [{ type: "image" }] }, nonText: { text: [] }, blank: { text: "   " },
  })) {
    const h = fixture();
    await start(h);
    await h.steer();
    await h.consume();
    await h.steer(secondSteer, override);
    const text = "text" in override && typeof override.text === "string" ? override.text : secondSteer;
    await h.consume(text);
    await h.end(done, { intermediate: [user(firstSteer), user(text)] });
    assert.equal(await h.boundary(), undefined, label);
    await h.settle();
    assert.deepEqual(h.reports(), [], label);
  }
});

test("steering requires exact in-order user events and their intact final manifest", async () => {
  for (const skip of ["unobserved", "unconsumed", "partial", "reordered", "ambiguous", "changed-event", "unsupported-content",
    "changed-manifest", "injected-message", "missing-manifest-user", "extra-manifest-user", "reordered-manifest", "retry"]) {
    const h = fixture();
    await start(h);
    const second = skip === "ambiguous" ? firstSteer : secondSteer;
    if (skip !== "unobserved") await h.steer();
    await h.steer(second);
    if (skip === "reordered") await h.consume(second);
    if (skip === "unsupported-content") {
      await h.emit("message_start", { message: { role: "user", content: [response(firstSteer), { type: "image" }] } });
    }
    if (skip !== "unconsumed") await h.consume(skip === "changed-event" ? "Different" : firstSteer);
    if (skip !== "unconsumed" && skip !== "partial") await h.consume(second);
    if (skip === "injected-message") await h.emit("message_start", { message: { role: "custom", content: "Injected" } });
    if (skip === "retry") await h.emit("agent_start");
    const intermediate = [user(skip === "changed-manifest" ? "Transformed at message_end" : firstSteer), user(second)];
    if (skip === "missing-manifest-user") intermediate.pop();
    if (skip === "extra-manifest-user") intermediate.push(user("Unwitnessed"));
    if (skip === "reordered-manifest") intermediate.reverse();
    await h.end(done, { intermediate });
    assert.equal(await h.boundary(), undefined, skip);
    await h.settle();
    assert.equal(h.calls(), 1, skip);
    assert.deepEqual(h.reports(), [], skip);
  }
});

test("a pre-steer terminal answer cannot qualify after a steer, and a new hook after a terminal answer is late", async () => {
  for (const late of [false, true]) {
    const h = fixture();
    await start(h);
    if (!late) await h.steer();
    const prior = await h.turn(done, { id: "prior-answer" });
    if (late) await h.steer();
    await h.consume();
    // Stale turn-end text repeats without a new assistant message_start.
    await h.end(done, { intermediate: [prior, user(firstSteer)], started: late });
    assert.equal(await h.boundary(), undefined);
    await h.settle();
    assert.deepEqual(h.reports(), [], String(late));
  }
});

test("steering cannot borrow a correction segment or reset its one-shot budget", async () => {
  const h = fixture();
  await start(h);
  await h.end("No header.");
  const correction = await h.boundary();
  assert.equal(correction?.continue, true);
  h.setLeaf({ id: "reminder", parentId: "answer-entry", ...correction.entries[0] });
  await h.emit("agent_start");
  await h.steer();
  await h.consume();
  await h.end("Another malformed answer.", { continued: true, intermediate: [user(firstSteer)] });
  assert.equal(await h.boundary(), undefined);
  await h.settle();
  assert.equal(h.calls(), 2);
  assert.deepEqual(h.reports(), []);
});

test("late input during the asynchronous eligibility check vetoes correction, not settlement", async () => {
  let release!: (result: ReportCheck) => void;
  const later = new Promise<ReportCheck>((resolve) => { release = resolve; });
  const h = fixture({ check: async (call) => call === 1 ? eligible : later });
  await start(h);
  await h.end("No header.");
  const decision = h.boundary();
  assert.equal(h.calls(), 2);
  await h.emit("input", { source: "rpc", text: "Wait, what about the other record?", streamingBehavior: "followUp" });
  release(eligible);
  assert.equal(await decision, undefined);
  await h.settle();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.status.at(-1)?.value.kind, "settled");
});

test("a further ordinary steer during the async eligibility check vetoes a proved fresh answer", async () => {
  let release!: (result: ReportCheck) => void;
  const later = new Promise<ReportCheck>((resolve) => { release = resolve; });
  const h = fixture({ check: async (call) => call === 1 ? eligible : later });
  await start(h);
  await h.steer();
  await h.consume();
  await h.end(done, { intermediate: [user(firstSteer)] });
  const decision = h.boundary();
  assert.equal(h.calls(), 2);
  await h.steer(secondSteer);
  release(eligible);
  assert.equal(await decision, undefined);
  await h.settle();
  assert.deepEqual(h.reports(), []);
  assert.equal(h.status.at(-1)?.value.kind, "settled");
});

test("a late abort, branch change, or further input invalidates even a qualified witness", async () => {
  for (const late of ["abort", "leaf", "input", "second-preflight", "unexpected-continuation"]) {
    const h = fixture();
    await start(h);
    await h.end(done);
    assert.equal(await h.boundary(), undefined);
    if (late === "leaf") h.setLeaf({ id: "foreign-leaf" });
    if (late === "input") await h.emit("input", { source: "rpc", text: "One more thing", streamingBehavior: "steer" });
    if (late === "second-preflight") await h.emit("before_agent_start");
    if (late === "unexpected-continuation") await h.emit("agent_start");
    await h.settle(late === "abort");
    assert.deepEqual(h.reports(), [], late);
  }
});
