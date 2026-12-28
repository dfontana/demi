import assert from "node:assert/strict";
import { test } from "node:test";
import { createPiJourneyHarness } from "./pi-harness.ts";

const NO_EXPANSION = { expandPromptTemplates: false } as const;
const EXECUTION_STATUS = "demi.artifact_execution.v1";
const ARTIFACT = { key: "review", title: "Review", entry: "index.md", files: ["index.md"] };

interface ArtifactToolResult {
  content?: { text?: string }[];
  details?: { created?: boolean; unchanged?: boolean };
}

test("Pi 1.10 headless artifact tool correlates its RPC privately and reports unchanged honestly", async () => {
  const statuses: { key: string; text: string }[] = [];
  const order: string[] = [];
  const h = await createPiJourneyHarness("worker", {
    artifactStage: true,
    version: "1.10.0",
    setStatus(key, text) {
      if (text === undefined) return;
      statuses.push({ key, text });
      if (key === EXECUTION_STATUS) {
        const marker = JSON.parse(text) as { kind: string; id: string };
        order.push(`${marker.kind}:${marker.id}`);
      }
    },
  });
  h.peer.onArtifactPublish = () => order.push("rpc");
  try {
    const definition = h.session.getToolDefinition("artifact_publish");
    assert.ok(definition);
    const parameters = definition.parameters as { properties?: Record<string, unknown> };
    assert.deepEqual(Object.keys(parameters.properties ?? {}).sort(), ["entry", "files", "key", "title"],
      "private execution correlation is not a model-facing tool parameter");
    assert.match(definition.description, /Request revision in browser Comments/);
    assert.match(definition.description, /unchanged result means.*did not create a new edition/);

    const results: { isError?: boolean; result?: ArtifactToolResult }[] = [];
    h.session.subscribe((event) => {
      const row = event as unknown as { type?: string; toolName?: string; isError?: boolean; result?: ArtifactToolResult };
      if (row.type === "tool_execution_end" && row.toolName === "artifact_publish") results.push(row);
    });
    const rounds = [
      { prompt: "Publish the review.", args: ARTIFACT },
      { prompt: "Retry the exact review.", args: ARTIFACT },
      { prompt: 'Review comments for review, edition 1.\nRevision requested for this edition.\n{"notes":[{"number":1,"request":"Add the notes."}]}', args: { ...ARTIFACT, title: "Revised review", files: ["index.md", "notes.md"] } },
    ];
    for (const { prompt, args } of rounds) {
      h.script.tool("artifact_publish", args);
      h.script.text("Review publication checked.");
      await h.session.prompt(prompt, NO_EXPANSION);
    }

    const calls = h.peer.calls.filter(({ method }) => method === "artifacts.publish");
    assert.equal(calls.length, rounds.length);
    assert.deepEqual(results.map(({ isError }) => isError), [false, false, false]);
    assert.deepEqual(results.map(({ result }) => result?.content?.[0]?.text), [
      "Published review: http://127.0.0.1:4873/r/fixture/",
      "Unchanged review: http://127.0.0.1:4873/r/fixture/",
      "Updated review: http://127.0.0.1:4873/r/fixture/",
    ]);
    assert.deepEqual(results.map(({ result }) => [result?.details?.created, result?.details?.unchanged]), [
      [true, undefined], [false, true], [false, undefined],
    ]);

    const privateMarkers = statuses.filter(({ key }) => key === EXECUTION_STATUS).map(({ text }) =>
      JSON.parse(text) as { kind: string; id: string });
    assert.equal(privateMarkers.length, rounds.length * 2);
    for (let index = 0; index < calls.length; index++) {
      const start = privateMarkers[index * 2]!;
      const end = privateMarkers[index * 2 + 1]!;
      assert.deepEqual(start, { kind: "start", id: start.id });
      assert.deepEqual(end, { kind: "end", id: start.id });
      assert.match(start.id, /^[0-9a-f-]{36}$/i);
      assert.equal(calls[index]!.params.execution, start.id, "the RPC carries the exact private invocation ID");
    }
    assert.deepEqual(order, privateMarkers.flatMap((marker, index) => index % 2 === 0
      ? [`start:${marker.id}`, "rpc"] : [`end:${marker.id}`]), "the private start marker precedes its RPC and end follows it");
    const transcript = JSON.stringify(h.script.calls);
    for (const marker of privateMarkers) assert.equal(transcript.includes(marker.id), false, "private IDs stay out of model context");
    assert.equal(transcript.includes(EXECUTION_STATUS), false, "private marker key stays out of model context");
    assert.ok(results.every(({ result }) => !JSON.stringify(result).includes("execution")), "tool results omit private correlation");
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});

test("Pi TUI artifact publication has no headless execution marker or RPC correlation", async () => {
  const statuses: { key: string; text: string }[] = [];
  const h = await createPiJourneyHarness("worker", {
    artifactStage: true,
    version: "1.10.0",
    mode: "tui",
    setStatus(key, text) { if (text !== undefined) statuses.push({ key, text }); },
  });
  try {
    h.script.tool("artifact_publish", ARTIFACT);
    h.script.text("Review publication checked.");
    await h.session.prompt("Publish the review from an attached session.", NO_EXPANSION);

    const call = h.peer.calls.find(({ method }) => method === "artifacts.publish");
    assert.ok(call);
    assert.equal(Object.hasOwn(call.params, "execution"), false);
    assert.ok(statuses.every(({ key }) => key !== EXECUTION_STATUS));
    assert.deepEqual(h.extensionErrors, []);
    assert.deepEqual(h.peer.unexpected, []);
    h.assertOffline();
  } finally {
    await h.close();
  }
});
