import assert from "node:assert/strict";
import { test } from "node:test";
import type { AgentRow } from "../src/protocol.ts";
import { requestRoster } from "../src/roster.ts";

function agent(
  id: string,
  parentId?: string,
  overrides: Partial<AgentRow> = {},
): AgentRow {
  return {
    id,
    name: id,
    role: "worker",
    ...(parentId === undefined ? {} : { parentId }),
    depth: parentId === undefined ? 0 : 1,
    harness: "pi",
    cwd: "/tmp",
    lifecycle: { state: "running" },
    status: "idle",
    openRequests: 0,
    ...overrides,
  };
}

test("ordinary roster filtering keeps name, status, and formatted lifecycle substring semantics", () => {
  const rows = [
    agent("one", undefined, { name: "Alpha Scout", status: "waiting_input" }),
    agent("two", undefined, { lifecycle: { state: "failed", message: "Needs\nreview" }, status: "error" }),
  ];
  assert.deepEqual(requestRoster(rows, undefined, "  ALPHA  ", false).rows, [rows[0]]);
  assert.deepEqual(requestRoster(rows, undefined, "WAITING_INPUT", false).rows, [rows[0]]);
  assert.deepEqual(requestRoster(rows, undefined, "failed: needs review", false).rows, [rows[1]]);
  assert.deepEqual(requestRoster(rows, undefined, "  ", false).rows, rows);
});

test("request-only filtering uses the unfiltered graph and each visible descendant's own count", () => {
  const rows = [
    agent("director", undefined, { role: "director", openRequests: 9 }),
    agent("parent", "director", { name: "Intermediary" }),
    agent("child", "parent", { name: "Needle worker", openRequests: 2 }),
    agent("quiet", "director"),
    agent("outside-root"),
    agent("outsider", "outside-root", { openRequests: 7 }),
  ];

  const result = requestRoster(rows, "director", "needle", true);
  assert.deepEqual(result.rows, [rows[2]]);
  assert.match(result.hint!, /child \(2\)/);
  assert.match(result.hint!, /Use inbox to inspect the current requests/);
  assert.match(result.hint!, /counts are not request contents/);
  assert.doesNotMatch(result.hint!, /director|parent|quiet|outsider|outside-root/);

  const all = requestRoster(rows, "director", undefined, true);
  assert.deepEqual(all.rows.map((row) => row.id), ["child"]);
});

test("shared ancestry is resolved once regardless of roster order", () => {
  let reads = 0;
  const mid = agent("mid", "caller");
  Object.defineProperty(mid, "parentId", { get() { reads++; return "caller"; } });
  const siblings = Array.from({ length: 50 }, (_, i) =>
    agent(`child-${i}`, "mid", { openRequests: 1 }));
  const rows = [...siblings, mid, agent("caller", "top", { openRequests: 1 }), agent("top")];
  const result = requestRoster(rows, "caller", undefined, true);
  assert.deepEqual(result.rows, siblings);
  assert.ok(reads < siblings.length, "siblings must not each walk the same chain");
});

test("regular unfiltered and text-filtered rosters surface visible descendant requests", () => {
  const rows = [
    agent("director", undefined, { role: "director" }),
    agent("parent", "director"),
    agent("child", "parent", { openRequests: 2 }),
    agent("outsider", undefined, { openRequests: 5 }),
  ];

  const all = requestRoster(rows, "director", undefined, false);
  assert.deepEqual(all.rows, rows);
  assert.match(all.hint!, /child \(2\)/);
  assert.doesNotMatch(all.hint!, /outsider/);

  const filteredByName = requestRoster(rows, "director", "child", false);
  assert.deepEqual(filteredByName.rows, [rows[2]]);
  assert.match(filteredByName.hint!, /child \(2\)/);

  const filteredByStatus = requestRoster(rows, "director", "idle", false);
  assert.deepEqual(filteredByStatus.rows, rows);
  assert.match(filteredByStatus.hint!, /child \(2\)/);

  const unrelatedFilter = requestRoster(rows, "director", "director", false);
  assert.deepEqual(unrelatedFilter.rows, [rows[0]]);
  assert.equal(unrelatedFilter.hint, undefined);
  assert.equal(requestRoster(rows, "director", "no match", false).hint, undefined);
});

test("a descendant remains selectable by lifecycle and status after the graph is resolved", () => {
  const rows = [
    agent("director", undefined, { role: "director" }),
    agent("child", "director", {
      name: "Need review",
      status: "error",
      lifecycle: { state: "failed", message: "Needs owner" },
      openRequests: 1,
    }),
  ];
  assert.deepEqual(requestRoster(rows, "director", "failed: needs owner", true).rows, [rows[1]]);
  assert.deepEqual(requestRoster(rows, "director", "error", true).rows, [rows[1]]);
});

test("missing callers and cyclic graphs fail closed without exposing request-bearing IDs", () => {
  const hidden = agent("hidden-worker", "caller", { openRequests: 3 });
  const rows = [agent("caller"), hidden];
  const unknown = requestRoster(rows, "missing", undefined, true);
  assert.deepEqual(unknown.rows, []);
  assert.match(unknown.hint!, /Request-only filtering is unavailable/);
  assert.doesNotMatch(unknown.hint!, /hidden-worker|caller/);
  const unknownWithFilter = requestRoster(rows, "missing", "no match", true);
  assert.deepEqual(unknownWithFilter.rows, []);
  assert.match(unknownWithFilter.hint!, /could not be verified/);

  const cycle = [
    agent("caller"),
    agent("child", "caller", { openRequests: 1 }),
    agent("cycle-a", "cycle-b", { openRequests: 4 }),
    agent("cycle-b", "cycle-a"),
  ];
  const cyclic = requestRoster(cycle, "caller", undefined, true);
  assert.deepEqual(cyclic.rows, []);
  assert.match(cyclic.hint!, /could not be verified/);
  assert.doesNotMatch(cyclic.hint!, /child|cycle-a|cycle-b/);
});

test("request hints are bounded and name only selected visible descendants", () => {
  const rows = [
    agent("caller", undefined, { role: "director", openRequests: 10 }),
    ...Array.from({ length: 10 }, (_, index) => agent(`worker-${index}`, "caller", { openRequests: index + 1 })),
    agent("outsider", undefined, { openRequests: 1 }),
  ];
  const result = requestRoster(rows, "caller", undefined, true);
  assert.equal(result.rows.length, 10);
  assert.ok(result.hint!.length <= 512);
  assert.match(result.hint!, /worker-0 \(1\)/);
  assert.match(result.hint!, /worker-5 \(6\)/);
  assert.match(result.hint!, /4 more visible descendants/);
  assert.doesNotMatch(result.hint!, /worker-6|worker-9|caller|outsider/);
});

test("a valid empty request roster is distinct from an unverifiable graph", () => {
  const rows = [agent("caller"), agent("child", "caller")];
  const result = requestRoster(rows, "caller", undefined, true);
  assert.deepEqual(result.rows, []);
  assert.equal(result.hint, undefined);
});
