import assert from "node:assert/strict";
import { test } from "node:test";
import { roleSection } from "../src/director-prompt.ts";

const offline = () => { throw new Error("daemon unavailable"); };

test("director uses the latest valid name, falling back before hello and after disconnect", async () => {
  let row: { id: string; name: string; role: "director" | "worker" } | undefined;
  const section = roleSection({ DEMI_ROLE: "director" }, "d1", async () => row ?? offline());
  assert.equal(section.key, "demi_director");
  const generic = await section.resolve();
  assert.doesNotMatch(generic, /^Your name is/);
  row = { id: "d1", name: "wrong role", role: "worker" };
  assert.equal(await section.resolve(), generic);
  row = { id: "d1", name: "first", role: "director" };
  assert.match(await section.resolve(), /^Your name is "first" \(agent id d1\)/);
  row.name = "renamed";
  const updated = await section.resolve();
  assert.match(updated, /^Your name is "renamed"/);
  row = undefined;
  assert.equal(await section.resolve(), updated);
});

test("worker retries incomplete identity, then caches the current row and parent with one deadline", async () => {
  const lookups: [string, number][] = [];
  let available = false;
  const section = roleSection({ DEMI_PARENT_ID: "old" }, "w1", async (id, deadline) => {
    lookups.push([id, deadline]);
    if (!available) return offline();
    return id === "w1" ? { id, name: "Scout", role: "worker", parentId: "new" }
      : { id, name: "Demi", role: "director" };
  });
  assert.equal(section.key, "demi_worker");
  assert.match(await section.resolve(), /Your parent is id old/);
  available = true;
  const updated = await section.resolve();
  assert.match(updated, /Scout \(id w1\).*Your parent is the director, Demi \(id new\)/);
  assert.deepEqual(lookups.map(([id]) => id), ["w1", "old", "w1", "new"]);
  assert.equal(lookups[2]![1], lookups[3]![1]);
  assert.equal(await section.resolve(), updated);
  assert.equal(lookups.length, 4);

  const root = roleSection({ DEMI_PARENT_ID: "old" }, "w2", async () => ({ id: "w2", name: "Scout", role: "worker" }));
  assert.match(await root.resolve(), /owner dispatched you directly/);
});
