// Optional offline proof of the real Pi actionable boundary. No provider credentials.
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { method, type ProjectAuthority } from "../src/protocol.ts";
import { createPiJourneyHarness } from "./pi-harness.ts";

const version = process.env.DEMI_TEST_REPORT_PI_VERSION ?? "1.10.0";
const originKey = "demi.project_origin.v1";
const reportKey = "demi.project_report.v1";
const authority: ProjectAuthority = { leadId: "pi-journey-worker", directorId: "pi-journey-director", revision: 4, handler: "owner" };

test("installed bridge corrects once within a Pi outer run and witnesses only the final answer", { timeout: 20_000 }, async () => {
  const timeline: string[] = [];
  const reports: unknown[] = [];
  let settledIdentity: object = {};
  const h = await createPiJourneyHarness("worker", { version, launch: 42, setStatus(key, text) {
    if (key === reportKey && text) { timeline.push("report"); reports.push(JSON.parse(text)); }
    if (key === originKey && text) {
      const { kind, ...identity } = JSON.parse(text);
      timeline.push(`origin:${kind}`);
      if (kind === "settled") settledIdentity = identity;
    }
  } });
  try {
    h.session.subscribe((event) => {
      if (event.type === "agent_start" || event.type === "agent_end" || event.type === "agent_settled") timeline.push(event.type);
      if (event.type === "entry_appended" && event.entry.type === "custom_message") {
        assert.equal(event.entry.customType, "demi-project-report-correction");
        assert.equal(event.entry.display, false);
        timeline.push("correction");
      }
    });
    assert.equal(h.peer.bridgeHellos[0]?.panelLaunch, 42);
    h.peer.setReportCheck({ authority, eligible: true });
    const ask = async (replies: string[], expectedReport: string | undefined, expectedCalls: number,
      streamingBehavior: "steer" | "followUp" = "followUp") => {
      timeline.length = 0;
      const providerCalls = h.script.calls.length;
      const before = h.peer.calls.length;
      const reportCount = reports.length;
      for (const reply of replies) h.script.text(reply);
      await h.session.prompt("Inspect the local fixture.", { expandPromptTemplates: false, source: "rpc", streamingBehavior });
      assert.equal(h.script.calls.length - providerCalls, replies.length, JSON.stringify(timeline));
      const checks = h.peer.calls.slice(before).filter(({ method: rpc }) => rpc === method.BRIDGE_REPORT_CHECK);
      assert.deepEqual(checks.map(({ params }) => params), Array.from({ length: expectedCalls }, () => ({ launch: 42 })));
      assert.equal(reports.length - reportCount, expectedReport === undefined ? 0 : 1);
      if (expectedReport !== undefined) assert.deepEqual(reports.at(-1), {
        ...settledIdentity, authority, digest: createHash("sha256").update(expectedReport).digest("hex"),
      });
      assert.deepEqual(timeline, ["origin:prepared", "origin:running", "agent_start", "agent_end",
        ...(replies.length === 2 ? ["correction", "agent_start", "agent_end"] : []),
        ...(expectedReport === undefined ? [] : ["report"]), "origin:settled", "agent_settled"]);
    };
    const corrected = "Outcome: complete\nInspected the fixture. ✓";
    await ask(["Inspected the fixture.", corrected], corrected, 3);
    assert.match(h.script.systemPrompts[0] ?? "", /Outcome: complete, Outcome: chat, or Outcome: blocked/);
    assert.equal(h.session.messages.filter((m) => m.role === "user").length, 1, "correction did not create another human input");
    const blocked = "Outcome: blocked\nThe export is missing. Supply the CSV to continue.";
    await ask([blocked], blocked, 2);
    assert.match(h.script.systemPrompts.at(-1) ?? "", /prefer one concise `ask_user_question` when available/);
    const chat = "Outcome: chat\r\nThe fixture has one record.";
    await ask([chat], chat, 2, "steer");
    await ask(["No header.", "Still malformed."], "Still malformed.", 3);
    h.peer.setReportCheck({ authority, eligible: false });
    await ask(["No header, descendants busy."], undefined, 2);
    h.peer.setReportCheck(null);
    await ask(["No active direct lead authority."], undefined, 1);
    assert.doesNotMatch(h.script.systemPrompts.at(-1) ?? "", /demi_project_report|ask_user_question/);
    assert.deepEqual(h.script.errors, []);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally { await h.close(); }
});

test("installed bridge witnesses a fresh final answer after two queued director steers amid five tool calls", { timeout: 20_000 }, async () => {
  const directorAuthority: ProjectAuthority = { ...authority, handler: "director" };
  const timeline: string[] = [];
  const reports: unknown[] = [];
  let settledIdentity: object = {};
  const h = await createPiJourneyHarness("worker", { version, launch: 42, setStatus(key, text) {
    if (key === reportKey && text) { timeline.push("report"); reports.push(JSON.parse(text)); }
    if (key === originKey && text) {
      const { kind, ...identity } = JSON.parse(text);
      timeline.push(`origin:${kind}`);
      if (kind === "settled") settledIdentity = identity;
    }
  } });
  try {
    timeline.length = 0;
    h.peer.setReportCheck({ authority: directorAuthority, eligible: true });
    const directorMessage = (text: string) => `<agent-message from="Director" id="${directorAuthority.directorId}">\n${text}\n</agent-message>`;
    const opening = directorMessage("Inspect the local fixture.");
    const coordination = (n: number) => directorMessage(`Synthetic coordination ${n}.`);
    const steers: Promise<unknown>[] = [];
    const dispositions: string[] = [];
    let tools = 0;
    h.session.subscribe((event) => {
      if (event.type === "agent_start" || event.type === "agent_end" || event.type === "agent_settled") timeline.push(event.type);
      if (event.type === "entry_appended" && event.entry.type === "custom_message") timeline.push("custom_message");
      if (event.type === "tool_execution_start" && event.toolName === "agents") {
        ++tools;
        if (tools === 1 || tools === 3) {
          const queued = h.session.prompt(coordination(steers.length + 1), {
            expandPromptTemplates: false, source: "rpc", streamingBehavior: "steer",
            preflightResult: (disposition) => dispositions.push(disposition),
          });
          steers.push(queued.catch((error: unknown) => error));
        }
      }
    });
    const fresh = "Outcome: complete\nInspected all records, with the new constraints. ✓";
    for (let i = 0; i < 5; ++i) h.script.tool("agents", {});
    h.script.text(fresh);
    await h.session.prompt(opening, { expandPromptTemplates: false, source: "rpc", streamingBehavior: "followUp" });
    assert.deepEqual(await Promise.all(steers), [undefined, undefined]);
    assert.deepEqual(dispositions, ["queued", "queued"]);
    assert.deepEqual(h.script.calls.at(-1)?.flatMap((message) => message.role === "user"
      ? typeof message.content === "string" ? [message.content] : message.content.flatMap((block) => block.type === "text" ? [block.text] : [])
      : []), [opening, coordination(1), coordination(2)]);
    assert.equal(h.script.calls.length, 6);
    assert.equal(h.peer.calls.filter(({ method: rpc }) => rpc === method.AGENTS_LIST).length, 5);
    assert.deepEqual(h.peer.calls.filter(({ method: rpc }) => rpc === method.BRIDGE_REPORT_CHECK).map(({ params }) => params), [
      { launch: 42 }, { launch: 42 },
    ]);
    assert.deepEqual(timeline, ["origin:prepared", "origin:running", "agent_start", "agent_end", "report", "origin:settled", "agent_settled"]);
    assert.deepEqual(reports, [{ ...settledIdentity, authority: directorAuthority, digest: createHash("sha256").update(fresh).digest("hex") }]);
    assert.deepEqual(h.script.errors, []);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally { await h.close(); }
});

test("only bookkeeping may trail the exact assistant, including across a correction", { timeout: 20_000 }, async () => {
  const reports: string[] = [];
  let inject = false;
  const h = await createPiJourneyHarness("worker", {
    version, launch: 42,
    setStatus(key, text) { if (key === reportKey && text) reports.push(JSON.parse(text).digest); },
    extend(pi) {
      pi.on("turn_end", ({ message, messageEntryId }) => {
        if (message.role !== "assistant" || !messageEntryId) return;
        pi.setLabel(messageEntryId, "tracked");
        pi.appendUsage({ kind: "fixture", model: message.model, provider: message.provider, usage: message.usage });
        pi.setSessionName("Review");
        return { entries: [{ type: "custom", customType: "progress", data: 1 }] };
      });
      pi.on("agent_end", () => { pi.appendEntry("progress", 2); });
      pi.on("agent_before_settle", ({ entries }) => inject
        ? { entries: [...entries, { type: "custom_message", customType: "progress", content: "new context", display: false }] }
        : { entries: [...entries, { type: "custom", customType: "progress", data: 3 }] });
    },
  });
  try {
    h.peer.setReportCheck({ authority, eligible: true });
    const prompt = () => h.session.prompt("Check progress.", { source: "rpc", streamingBehavior: "followUp" });
    const done = "Outcome: complete\nTracked.";
    const digest = createHash("sha256").update(done).digest("hex");
    h.script.text(done);
    await prompt();
    assert.deepEqual(reports, [digest]);
    h.script.text("No header.");
    h.script.text(done);
    await prompt();
    assert.deepEqual(reports, [digest, digest]);
    inject = true;
    h.script.text(done);
    await prompt();
    assert.deepEqual(reports, [digest, digest]);
    assert.equal(h.script.calls.length, 4);
    assert.deepEqual(h.script.errors, []);
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally { await h.close(); }
});

test("installed bridge does not ask about reports for a director or a worker without a reserved launch", { timeout: 20_000 }, async () => {
  for (const [role, launch] of [["director", 42], ["worker", undefined]] as const) {
    const markers: string[] = [];
    const h = await createPiJourneyHarness(role, { version, launch, setStatus: (key) => markers.push(key) });
    try {
      h.peer.setReportCheck({ authority, eligible: true });
      h.script.text("An ordinary reply without a header.");
      await h.session.prompt("Inspect the local fixture.", { expandPromptTemplates: false, source: "rpc", streamingBehavior: "steer" });
      assert.ok(!h.peer.calls.some(({ method: rpc }) => rpc === method.BRIDGE_REPORT_CHECK));
      assert.equal(h.script.calls.length, 1);
      assert.doesNotMatch(h.script.systemPrompts[0] ?? "", /demi_project_report|ask_user_question/);
      assert.ok(!markers.includes(reportKey));
      assert.deepEqual(h.extensionErrors, []);
      h.assertOffline();
    } finally { await h.close(); }
  }
});
