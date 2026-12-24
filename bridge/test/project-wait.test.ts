import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import type { WaitResult } from "../src/protocol.ts";
import { registerProjectWaitWitness } from "../src/wait.ts";

const projectResult = { rootId: "director", leadId: "lead" };
const deliveries: WaitResult["deliveries"] = [{
  id: "lead/1/2", workerId: "lead", parentId: "director", workerName: "Atlas", turn: 1,
  status: "done", text: "lead report 🌱", truncated: false, settledAt: 1,
}];
const renderedResults = '<agent-result id="lead" name="Atlas" turn="1" status="done">\nlead report 🌱\n</agent-result>';
const result: WaitResult = { projectResult, deliveries, renderedResults };

function fixture(director = true) {
  const marks: unknown[] = [];
  let emit: ((event: unknown, ctx: unknown) => unknown) | undefined;
  const pi = { on(name: string, handler: typeof emit) {
    assert.equal(name, "tool_result");
    emit = handler;
  } } as unknown as ExtensionAPI;
  const track = registerProjectWaitWitness(pi, director);
  const details = { deliveries };
  const run = (override: Record<string, unknown> = {}, mode = "rpc") => emit?.({
    type: "tool_result", toolName: "wait", toolCallId: "call-1", isError: false, details,
    content: [{ type: "text", text: renderedResults }], ...override,
  }, { mode, ui: { setStatus(key: string, text: string) {
    assert.equal(key, "demi.project_wait.v1");
    marks.push(JSON.parse(text));
  } } });
  return { marks, track, details, run };
}

test("only the installed wait's exact successful direct RPC tool result bears its witness", () => {
  const { marks, track, details, run } = fixture();
  track("call-1", result, details, renderedResults);
  run({ details: { deliveries } }); // a same-named, structurally identical result
  assert.deepEqual(marks, []);
  run();
  run(); // one-shot
  assert.deepEqual(marks, [{ toolCallId: "call-1", projectResult,
    sha256: createHash("sha256").update(renderedResults, "utf8").digest("hex"),
  }]);
});

test("changed, failed, mismatched and attached results carry no witness", () => {
  for (const [overrides, mode, director] of [
    [{ toolCallId: "different" }, "rpc", true],
    [{ toolName: "result" }, "rpc", true],
    [{ isError: true }, "rpc", true],
    [{ parentToolCallId: "outer" }, "rpc", true],
    [{ content: [{ type: "text", text: "rewritten" }] }, "rpc", true],
    [{}, "tui", true],
  ] as const) {
    const { marks, track, details, run } = fixture(director);
    track("call-1", result, details, renderedResults);
    run(overrides, mode);
    assert.deepEqual(marks, []);
  }
});

test("a worker wait witnesses only one exact nested child settlement", () => {
  const nested = {
    ...result,
    projectResult: { rootId: "lead", leadId: "nested" },
    deliveries: [{
      ...deliveries[0]!, id: "nested/1/2", workerId: "nested", parentId: "lead", workerName: "Subagent",
    }],
  };
  const { marks, track, details, run } = fixture(false);
  track("call-1", nested, details, renderedResults);
  run();
  assert.deepEqual(marks, [{ toolCallId: "call-1", projectResult: nested.projectResult,
    sha256: createHash("sha256").update(renderedResults, "utf8").digest("hex"),
  }]);

  const mixedFixture = fixture(false);
  mixedFixture.track("call-1", {
    ...nested,
    deliveries: [nested.deliveries[0]!, { ...nested.deliveries[0]!, workerId: "sibling" }],
  }, mixedFixture.details, renderedResults);
  mixedFixture.run();
  assert.deepEqual(mixedFixture.marks, []);
});

test("legacy, empty, inconsistent and steer-interrupted wait replies stay unmarked", () => {
  for (const raw of [
    { ...result, projectResult: undefined },
    { ...result, ownerMessage: true },
    { ...result, agentMessage: true },
    { ...result, deliveries: [] },
    { ...result, renderedResults: "" },
    { ...result, deliveries: [...deliveries, { ...deliveries[0]!, workerId: "peer" }] },
    { ...result, deliveries: [{ ...deliveries[0]!, parentId: "intermediate" }] },
  ]) {
    const { marks, track, details, run } = fixture();
    track("call-1", raw, details, renderedResults);
    run();
    assert.deepEqual(marks, []);
  }
});
