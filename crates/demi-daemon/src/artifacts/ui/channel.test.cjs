const assert = require("node:assert/strict");
const { test } = require("node:test");
const { readFileSync } = require("node:fs");
const { runInNewContext } = require("node:vm");
const { nodeAt } = require("./policy.js");
const src = readFileSync(`${__dirname}/policy.js`, "utf8") + readFileSync(`${__dirname}/channel.js`, "utf8");
const origin = "http://review.test";
const page = `N_${"a".repeat(32)}:entry`;
const edition = "7";

function receiver(props = {}) {
  const listeners = new Map();
  return Object.assign({
    addEventListener(type, fn) { listeners.set(type, fn); },
    removeEventListener(type) { listeners.delete(type); },
    emit(type, event = {}) { listeners.get(type)?.(event); },
  }, props);
}

function setup({ nodes = [{ id: 1, kind: "paragraph", text: "a 🐈‍⬛ x" },
  { id: 2, kind: "figure", text: "caption" }], ...overrides } = {}) {
  const events = [];
  const diagnostics = [];
  const commands = [];
  const boot = [];
  const timers = new Map();
  let sequence = 0;
  let now = 10;
  let port;
  const window = receiver({ location: { origin } });
  const child = { postMessage: (...args) => boot.push(args) };
  let documentFocused = true;
  const document = { activeElement: null, hasFocus: () => documentFocused,
    createElement(tag) { assert.equal(tag, "iframe"); return frame; } };
  const frame = receiver({
    contentWindow: child,
    attributes: {},
    setAttribute(key, value) { this.attributes[key] = value; },
    remove() {
      this.removed = true;
      if (document.activeElement === this) document.activeElement = null;
    },
  });
  const host = { append(node) { assert.equal(node, frame); } };
  runInNewContext(src, {
    window, document, URL,
    crypto: { getRandomValues(values) { return values.fill(99); } },
    MessageChannel: class {
      constructor() {
        port = this.port1 = receiver({
          postMessage: message => commands.push(message),
          close() { this.closed = true; },
        });
        this.port2 = {};
      }
    },
    performance: { now: () => now },
    setTimeout(fn, ms) { timers.set(++sequence, { fn, ms }); return sequence; },
    clearTimeout: id => timers.delete(id),
  });
  const handle = window.DemiReviewChannel.mount({
    host, url: "/v/sample-bearer/7/entry.html", page, edition,
    nodeAt: id => nodeAt(nodes, id),
    onState(value, focus, diagnostic) {
      events.push(["state", value]);
      if (diagnostic !== undefined) diagnostics.push(diagnostic);
    },
    onPick: value => events.push(["pick", value]), onSelection: value => events.push(["selection", value]),
    onShow: value => events.push(["shown", value]), ...overrides,
  });
  function ready(overrides = {}, event = {}) {
    window.emit("message", { source: child, origin: "null", ports: [],
      data: { type: "ready", v: 1, page, edition, ...overrides }, ...event });
  }
  function message(type, seq, fields = {}, event = {}) {
    port.onmessage({ ports: [], ...event,
      data: { type, seq, v: 1, page, edition, generation: boot[0][0].generation, ...fields } });
  }
  function bind() {
    ready();
    frame.emit("load");
    message("bound", 1);
  }
  return { handle, events, diagnostics, commands, boot, ready, frame, bind, message, timers, document,
    focusFrame(focused = true) { document.activeElement = frame; documentFocused = focused; },
    setNow(value) { now = value; },
    get port() { return port; } };
}

function plain(value) { return JSON.parse(JSON.stringify(value)); }

test("waits for one load plus ready from the exact opaque frame, then exchanges typed messages", () => {
  const s = setup();
  assert.equal(s.frame.attributes.sandbox, "allow-scripts");
  assert.equal(s.frame.referrerPolicy, "no-referrer");
  s.ready({}, { source: {} });
  s.ready();
  assert.equal(s.boot.length, 0);
  assert.equal(s.handle.show(1), false);
  s.frame.emit("load");
  assert.equal(s.boot.length, 1);
  assert.equal(s.boot[0][1], "*");
  assert.deepEqual(plain(s.boot[0][0]), { type: "bind", v: 1, generation: "63".repeat(16) });
  assert.equal(s.boot[0][2].length, 1);
  s.message("bound", 1);
  s.message("pick", 2, { node: 2 });
  s.message("selection", 3, { node: 1, start: 2, end: 7 });
  assert.equal(s.handle.show(17), false);
  assert.equal(s.handle.mark(2), true);
  assert.equal(s.handle.show(2), true);
  assert.equal(s.handle.show(1), false);
  assert.equal(s.commands[1].seq, 2);
  assert.equal(s.commands[1].node, 2);
  assert.equal(s.commands[1].page, page);
  assert.equal(JSON.stringify(s.commands).includes("sample-bearer"), false);
  s.message("shown", 4, { node: 2, request: 2, visible: false });
  assert.deepEqual(plain(s.events), [["state", "ready"], ["pick", 2],
    ["selection", { node: 1, start: 2, end: 7 }], ["shown", { node: 2, visible: false }]]);
  assert.deepEqual(s.diagnostics, []);
  assert.equal(s.handle.clear(), true);
  assert.equal(Object.hasOwn(s.commands[2], "node"), false);
  s.handle.destroy();
  assert.ok(s.port.closed);
  assert.ok(s.frame.removed);
});

test("saved sends a bounded, validated replacement set (including empty) only to the ready session", () => {
  const s = setup();
  assert.equal(s.handle.saved([1]), false);
  s.ready();
  s.frame.emit("load");
  assert.equal(s.handle.saved([1]), false);
  assert.deepEqual(s.commands, []);
  s.message("bound", 1);
  for (const invalid of [null, new Set([1]), Array(1), ["1"], [1.5], [1, 3], Array(1025).fill(1)]) {
    assert.equal(s.handle.saved(invalid), false);
  }
  const proposed = [2, 1, 2];
  assert.equal(s.handle.saved(proposed), true);
  proposed.length = 0;
  assert.equal(s.handle.saved([]), true);
  const generation = s.boot[0][0].generation;
  assert.deepEqual(plain(s.commands), [
    { type: "saved", v: 1, page, edition, generation, seq: 1, nodes: [2, 1] },
    { type: "saved", v: 1, page, edition, generation, seq: 2, nodes: [] },
  ]);
  assert.equal(s.handle.show(1), true);
  assert.equal(s.handle.saved([2]), true, "saved has no reply and cannot steal the pending show result");
  s.message("shown", 2, { node: 1, request: 3, visible: true });
  assert.deepEqual(plain(s.events.at(-1)), ["shown", { node: 1, visible: true }]);
  s.handle.destroy();
  assert.equal(s.handle.saved([1]), false);
});

test("show sends only bounded canonical detail and shares one outstanding result slot", () => {
  const s = setup({ nodes: [
    { id: 1, kind: "line", line: 1, text: "a 🐈‍⬛ x" }, { id: 2, kind: "line", line: 2, text: "" },
    { id: 3, kind: "line", line: 3, text: "a".repeat(8192) }, { id: 4, kind: "figure", text: "figure" },
  ] });
  s.bind();
  for (const [node, detail] of [
    [1, null], [1, []], [1, {}], [1, { start: 2 }], [1, { start: 2, end: 3 }], [1, { start: 1, end: 2 }],
    [1, { start: 2, end: 7, quote: "no" }], [1, { start: 2, end: 7, through: 2 }], [1, { start: -1, end: 2 }],
    [1, { start: 2, end: 7.1 }], [1, { through: 3 }], [1, { through: 33 }], [2, { through: 1 }],
    [3, { start: 0, end: 1025 }], [3, { through: 4 }], [4, { start: 0, end: 1 }], [4, { through: 4 }],
  ]) assert.equal(s.handle.show(node, detail), false);
  assert.deepEqual(s.commands, []);

  const generation = s.boot[0][0].generation;
  assert.equal(s.handle.show(1, { start: 2, end: 7 }), true);
  assert.equal(s.handle.captureSelection(() => assert.fail("not pending")), false);
  assert.equal(s.handle.show(1, { through: 2 }), false);
  assert.deepEqual(plain(s.commands), [{ type: "show", v: 1, page, edition, generation, seq: 1, node: 1, start: 2, end: 7 }]);
  s.message("selection", 2, { node: null, start: null, end: null });
  assert.equal(s.handle.show(1, { through: 2 }), false);
  s.message("shown", 3, { node: 1, request: 1, visible: true });
  assert.deepEqual(plain(s.events.at(-1)), ["shown", { node: 1, visible: true }]);
  assert.equal(s.handle.show(1, { through: 2 }), true);
  assert.deepEqual(plain(s.commands[1]), { type: "show", v: 1, page, edition, generation, seq: 2, node: 1, through: 2 });
  s.message("shown", 4, { node: 1, request: 1, visible: true });
  assert.deepEqual(s.events.at(-1), ["state", "unavailable"], "a stale valid ACK does not satisfy a newer reveal");
  assert.equal(s.events.filter(([type]) => type === "shown").length, 1);
});

test("a wrong node, surplus detail, or disposed session cannot complete an exact reveal", () => {
  for (const fields of [{ node: 2 }, { start: 2, end: 7 }, { visible: 1 }]) {
    const s = setup();
    s.bind();
    s.handle.show(1, { start: 2, end: 7 });
    s.message("shown", 2, { node: 1, request: 1, visible: true, ...fields });
    assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
    assert.equal(s.events.filter(([type]) => type === "shown").length, 0);
  }
  const s = setup();
  s.bind();
  s.handle.show(1, { start: 2, end: 7 });
  s.handle.destroy();
  s.message("shown", 2, { node: 1, request: 1, visible: true });
  assert.deepEqual(s.events, [["state", "ready"]]);
});

test("explicit selection requests accept only the matching validated reply", () => {
  const s = setup();
  const ranges = [];
  s.bind();
  assert.equal(s.handle.captureSelection(range => ranges.push(range)), true);
  assert.equal(s.commands[0].type, "selectionNow");
  assert.equal(Object.hasOwn(s.commands[0], "node"), false);
  s.message("selection", 2, { node: 1, start: 2, end: 7 });
  assert.equal(ranges.length, 0, "a provisional selection cannot satisfy an explicit action");
  s.message("selectionResult", 3, { node: 1, start: 2, end: 7, request: 1 });
  assert.deepEqual(plain(ranges), [{ node: 1, start: 2, end: 7 }]);
  assert.equal(s.handle.captureSelection(range => ranges.push(range)), true);
  s.message("selectionResult", 4, { node: null, start: null, end: null, request: 2 });
  assert.equal(ranges.at(-1), null);
  assert.equal(s.handle.captureSelection(range => ranges.push(range)), true);
  s.message("selectionResult", 5, { node: 1, start: 2, end: 7, request: 2 });
  assert.equal(ranges.length, 2);
  assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
});

test("redirected origin and crossed document, edition or projection bootstrap fail closed", () => {
  for (const [data, event] of [
    [{}, { origin }], [{ page: `N_${"b".repeat(32)}:entry` }, {}],
    [{ edition: "8" }, {}], [{ page: "sample-bearer" }, {}], [{ v: 2 }, {}],
    [{ type: "unsupported" }, {}], [{ secret: true }, {}], [{}, { ports: [{}] }],
  ]) {
    const s = setup();
    s.frame.emit("load");
    s.ready(data, event);
    assert.equal(s.boot.length, 0);
    assert.ok(s.frame.removed);
    assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
  }
  const s = setup({ page: "entry.html" });
  assert.ok(s.frame.removed);
});

test("bootstrap refusals report only an exact, scoped reason with bounded context", () => {
  const secret = "https://review.test/v/sample-bearer/notes";
  for (const [fields, code, event] of [
    [{ reason: "INDEX-NONTEXT" }, "INDEX-NONTEXT"], [{ reason: "INDEX-JSON" }, "INDEX-JSON"],
    [{ reason: "NODE-COUNT", actual: 1, expected: 2 }, "NODE-COUNT"],
    [{ reason: "NODE-PARENT", node: 2 }, "NODE-PARENT 2"],
    [{ reason: "STYLE-TIMEOUT" }, "STYLE-TIMEOUT"], [{}, "BOOT-UNSUPPORTED"],
    [{ reason: "INDEX-JSON", v: 2 }, "BOOT-VERSION"], [{ reason: "INDEX-JSON", edition: "8" }, "BOOT-EDITION"],
    [{ reason: "INDEX-JSON", page: secret }, "BOOT-PAGE"],
    [{ reason: "INDEX-JSON" }, "BOOT-ORIGIN", { origin: secret }],
    [{ reason: "INDEX-JSON" }, "BOOT-PORT", { ports: [{}] }],
    [{ reason: secret }, "BOOT-SHAPE"], [{ reason: "constructor" }, "BOOT-SHAPE"],
    [{ reason: ["INDEX-JSON"] }, "BOOT-SHAPE"], [{ reason: "INDEX-JSON", text: secret }, "BOOT-SHAPE"],
    [{ reason: "NODE-ID", node: 0 }, "BOOT-SHAPE"], [{ reason: "NODE-ID", node: 1025 }, "BOOT-SHAPE"],
    [{ reason: "NODE-TAG", node: secret }, "BOOT-SHAPE"], [{ reason: "NODE-ID", node: 1.2 }, "BOOT-SHAPE"],
    [{ reason: "NODE-COUNT", actual: 1026, expected: 1 }, "BOOT-SHAPE"],
    [{ reason: "NODE-COUNT", actual: 0, expected: secret }, "BOOT-SHAPE"],
    [{ type: "ready", reason: "INDEX-JSON" }, "BOOT-SHAPE"], [{ type: secret }, "BOOT-TYPE"],
    [{}, "BOOT-SHAPE", { data: { unrelated: secret } }],
  ]) {
    const s = setup();
    s.ready({ type: "unsupported", ...fields }, event);
    assert.equal(s.diagnostics.length, 1);
    assert.ok(s.diagnostics[0].startsWith(`[${code}] `), s.diagnostics[0]);
    assert.ok(!s.diagnostics[0].includes(secret));
    assert.ok(s.frame.removed);
    assert.deepEqual(s.boot, []);
  }
  const s = setup();
  s.ready({ type: "unsupported", reason: "NODE-COUNT", actual: 1025, expected: 1024 });
  assert.deepEqual(s.diagnostics, ["[NODE-COUNT] Found over 1024 targets; expected 1024."]);
});

test("startup deadline preserves load and ready milestones; destruction stays silent", () => {
  for (const [load, ready, code] of [[false, false, "BOTH"], [false, true, "LOAD"],
    [true, false, "READY"], [true, true, "BOUND"]]) {
    const s = setup();
    s.ready({ type: "unsupported", reason: "INDEX-JSON" }, { source: {} });
    if (load) s.frame.emit("load");
    if (ready) s.ready();
    const [deadline] = s.timers.values();
    assert.equal(deadline.ms, 10000);
    deadline.fn();
    assert.ok(s.diagnostics[0].startsWith(`[WAIT-${code}]`));
    assert.ok(s.frame.removed);
    assert.equal(s.timers.size, 0);
  }
  const s = setup();
  const [deadline] = s.timers.values();
  s.handle.destroy();
  deadline.fn();
  assert.deepEqual(s.diagnostics, []);
});

test("a second frame event, failed bind and lost channel are distinct terminal failures", () => {
  for (const [action, code] of [
    [s => s.ready(), "BOOT-EXTRA"], [s => s.frame.emit("load"), "BOOT-RELOAD"],
    [s => s.message("pick", 1), "BIND-REPLY"], [s => s.message("bound", 2), "BIND-ENVELOPE"],
    [s => s.port.emit("close"), "BIND-CLOSE"], [s => s.port.onmessageerror({}), "BIND-DECODE"],
    [s => { s.message("bound", 1); s.message("pick", 2, { node: "x" }); }, "PORT-MESSAGE"],
    [s => { s.message("bound", 1); s.message("pick", 3); }, "PORT-ENVELOPE"],
    [s => { s.message("bound", 1); s.port.onmessageerror({}); }, "PORT-DECODE"],
    [s => { s.message("bound", 1); s.handle.captureSelection(() => {}); [...s.timers.values()][0].fn(); }, "WAIT-SELECTION"],
  ]) {
    const s = setup();
    s.ready();
    s.frame.emit("load");
    action(s);
    s.port.emit("close");
    assert.ok(s.port.closed && s.frame.removed);
    assert.equal(s.diagnostics.length, 1);
    assert.ok(s.diagnostics[0].startsWith(`[${code}] `), s.diagnostics[0]);
  }
});

test("rejects forged envelopes, extraneous fields, duplicate sequences, and split graphemes", () => {
  for (const [type, seq, fields, event] of [
    ["pick", 2, { node: 1, generation: "f".repeat(32) }], ["pick", 2, { node: 1, edition: "8" }],
    ["pick", 2, { node: 1, page: `N_${"b".repeat(32)}:entry` }], ["pick", 1, { node: 1 }],
    ["pick", "2", { node: 1 }], ["pick", { toString: null, valueOf: null }, { node: 1 }],
    ["pick", 2, { node: 9 }], ["pick", 2, { node: "1" }], ["pick", 2, { node: 1, notes: "never" }],
    ["pick", 2, { node: 1 }, { ports: [{}] }], ["openEditor", 2, { node: 1 }], ["candidate", 2, { node: 1 }], ["saved", 2, { nodes: [1] }],
    ["selection", 2, { node: 1, start: 2, end: 3 }], ["selection", 2, { node: 2, start: 0, end: 1 }],
    ["shown", 2, { node: 1, request: 1, visible: true }],
  ]) {
    const s = setup();
    s.bind();
    s.message(type, seq, fields, event);
    assert.ok(s.port.closed);
    assert.ok(s.frame.removed);
    assert.equal(s.handle.mark(1), false);
    assert.deepEqual(s.events, [["state", "ready"], ["selection", null], ["state", "unavailable"]]);
  }
});

test("the indexed selection cap applies to commands and untrusted proposals", () => {
  const s = setup({ nodes: [{ id: 1, kind: "paragraph", text: "x".repeat(1025) }] });
  s.bind();
  assert.equal(s.handle.show(1, { start: 0, end: 1025 }), false);
  assert.equal(s.handle.show(1, { start: 0, end: 1024 }), true);
  s.message("selection", 2, { node: 1, start: 0, end: 1024 });
  assert.deepEqual(plain(s.events.at(-1)), ["selection", { node: 1, start: 0, end: 1024 }]);
  s.message("selection", 3, { node: 1, start: 0, end: 1025 });
  assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
  assert.equal(s.port.closed, true);
});

test("valid envelopes still consume the shell's finite receive budget", () => {
  const s = setup();
  s.bind(); // Bound consumes the first slot.
  for (let seq = 2; seq <= 96; seq++) s.message("pick", seq, { node: 1 });
  assert.deepEqual(s.events.at(-1), ["pick", 1]);
  s.setNow(1000);
  for (let seq = 97; seq <= 192; seq++) s.message("pick", seq, { node: 1 });
  assert.deepEqual(s.events.at(-1), ["pick", 1]);
  s.message("pick", 193, { node: 1 });
  assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
  assert.equal(s.port.closed, true);
});

test("disconnect reports whether the exact removed iframe had document focus", () => {
  for (const focused of [true, false, null]) {
    const states = [];
    const s = setup({ onState(...args) { states.push(args); } });
    s.bind();
    if (focused !== null) s.focusFrame(focused);
    s.port.emit("close");
    assert.equal(s.document.activeElement, null);
    assert.deepEqual(states, [["ready"], ["unavailable", focused === true, "[PORT-CLOSE] Comment channel closed."]]);
    assert.deepEqual(s.commands, [], "focus provenance stays in the shell, off the wire");
  }
});

test("old frame reload, timeout or port loss breaks the channel; no stale pick can be used", () => {
  for (const drop of [s => s.frame.emit("load"), s => s.port.emit("close"),
    s => { s.handle.show(1); [...s.timers.values()].find(timer => timer.ms === 3000).fn(); }]) {
    const s = setup();
    s.bind();
    drop(s);
    s.message("pick", 2, { node: 1 });
    assert.ok(s.frame.removed);
    assert.deepEqual(s.events.at(-1), ["state", "unavailable"]);
    assert.ok(!s.events.some(([type]) => type === "pick"));
  }
});
