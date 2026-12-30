const assert = require("node:assert/strict");
const { test } = require("node:test");
const { readFileSync } = require("node:fs");
const { runInNewContext } = require("node:vm");
const src = readFileSync(`${__dirname}/policy.js`, "utf8") + readFileSync(`${__dirname}/frame.js`, "utf8");
const identity = { v: 1, page: `N_${"a".repeat(32)}:entry`, edition: "7" };
const origin = "http://review.test";
const generation = "0".repeat(32);
const box = { left: 0, right: 100, top: 0, bottom: 50, width: 100, height: 50 };

function emitter(props = {}) {
  const listeners = new Map();
  return Object.assign({
    addEventListener(type, fn) { listeners.set(type, fn); },
    removeEventListener(type) { listeners.delete(type); },
    emit(type, event = {}) { listeners.get(type)?.(event); },
  }, props);
}

function element(localName, parentElement, attributes = {}) {
  const el = emitter({ localName, parentElement, children: [], scrollLeft: 0, scrollTop: 0,
    clientLeft: 0, clientTop: 0, clientWidth: 100, clientHeight: 50,
    namespaceURI: "http://www.w3.org/1999/xhtml", complete: true, naturalWidth: 32, naturalHeight: 16,
    hasAttribute(name) { return this.getAttribute(name) !== null; },
    getAttribute(name) { return attributes[name] ?? null; },
    setAttribute(name, value) { attributes[name] = value; },
    removeAttribute(name) { delete attributes[name]; },
    matches(selector) { return selector === ":focus-visible"; },
    contains(node) { for (; node; node = node.parentElement) if (node === this) return true; return false; },
    closest(selector) {
      const tags = selector.split(",");
      for (let node = this; node; node = node.parentElement) if (tags.includes(node.localName)) return node;
      return null;
    },
    querySelectorAll(selector) { const tags = selector.split(","); return childrenOf(this).filter(node => tags.includes(node.localName)); },
    getBoundingClientRect() { return box; },
    getClientRects() { return [box]; },
    scrollIntoView() { this.shown = true; },
  });
  parentElement?.children.push(el);
  return el;
}

function childrenOf(el) {
  return el.children.flatMap(child => child.children ? [child, ...childrenOf(child)] : [child]);
}

const textNode = data => ({ nodeType: 3, data });

function fixture(options = {}) {
  const html = element("html", null, options.outline ? { "data-demi-outline-only": "" } : {});
  if (options.bootError) html.hasAttribute = () => { throw new Error("private startup failure"); };
  const body = element("body", html);
  const opening = element("p", body, { "data-demi-node": options.badMark ? "private marker" : "1" });
  if (options.badNamespace) opening.namespaceURI = "http://www.w3.org/2000/svg";
  const canonical = "The sample 🐈‍⬛";
  const text = { nodeType: 3, parentElement: opening, data: options.nested ? "The " : canonical };
  opening.children.push(text);
  const inline = options.nested ? element("em", opening) : null;
  if (inline) {
    inline.children.push({ nodeType: 3, parentElement: inline, data: "sample" });
    opening.children.push({ nodeType: 3, parentElement: opening, data: " 🐈‍⬛" });
  }
  const figure = element("figure", body, { "data-demi-node": "2" });
  const img = options.noImage ? null : element("img", figure);
  const figcaption = element("figcaption", figure);
  const caption = element("p", figcaption, { "data-demi-node": "3" });
  caption.children.push({ nodeType: 3, parentElement: caption, data: "Caption" });
  const overlay = element("div", body);
  const lines = options.lines?.map((textContent, i) => Object.assign(element("span", body, {
    "data-demi-node": String(i + 1), "data-demi-line": String(i + 1),
  }), { textContent }));
  const marked = lines ?? [opening, figure, caption];
  const records = lines ? lines.map(({ textContent: text }, i) => ({ id: i + 1, line: i + 1,
    tag: "span", kind: "line", text, parent: null })) : [
    { id: 1, tag: "p", kind: "paragraph", text: canonical, parent: null },
    { id: 2, tag: "figure", kind: "figure", text: "Caption", parent: null },
    { id: 3, tag: "p", kind: "paragraph", text: "Caption", parent: 2 },
  ];
  if (options.badParent) records[2].parent = 1;
  if (options.badTag) records[0].tag = "th";
  if (options.badKind) records[0].kind = "private kind";
  if (options.badRecordId) records[0].id = 99;
  if (options.badRecordText) records[0].text = null;
  if (options.badLineMark) lines[0].setAttribute("data-demi-line", "private line");
  if (options.badText) records[0].text += "missing";
  const template = Object.assign(element("template", body, { "data-demi-manifest": "" }), options.templateProps);
  const raw = options.manifestText ?? JSON.stringify(records);
  const childNodes = options.manifestChildren?.(raw) ?? [textNode(raw)];
  template.content = { childNodes, firstChild: childNodes[0] ?? null };
  const bootstrap = [];
  const replies = [];
  const timeouts = new Map();
  const intervals = new Map();
  let timer = 0;
  let focus = true;
  let selection = { isCollapsed: true };
  let hit = lines?.[0] ?? opening;
  let now = 0;
  let rangeBox = () => box;
  const highlights = new Map();
  const scroll = [];
  const parent = { postMessage: (...args) => bootstrap.push(args) };
  const visualViewport = emitter({ offsetLeft: 0, offsetTop: 0, width: 400, height: 300 });
  const window = emitter({ parent, visualViewport, innerWidth: 400, innerHeight: 300, scrollX: 0, scrollY: 0,
    getSelection: () => selection,
    scrollBy(detail) { this.scrollX += detail.left; this.scrollY += detail.top; scroll.push(detail); },
    CSS: options.noHighlight ? {} : { highlights }, Highlight: class { constructor(range) { this.range = range; } },
  });
  if (options.topLevel) window.parent = window;
  const styleSheet = { sheet: options.noMarkSheet ? null : {}, remove() { this.removed = true; } };
  const links = Array.from({ length: options.styleCount ?? 1 }, (_, i) => {
    const attributes = options.legacyCss ? { href: "old.css" }
      : { "data-demi-style": options.badStylePath ? "//remote.test/x.css" : `../media/style${i}.css` };
    const link = element("link", null, attributes);
    link.sheet = options.noCss ? null : {};
    return link;
  });
  const document = emitter({
    body, documentElement: html, currentScript: { previousElementSibling: template, dataset: { ...identity, origin } },
    head: { append(node) { assert.equal(node, styleSheet); } }, hasFocus: () => focus,
    createElement(tag) { assert.equal(tag, "style"); return styleSheet; },
    elementFromPoint: (x, y) => typeof hit === "function" ? hit(x, y) : hit,
    createRange() {
      return {
        setStart(text, offset) { this.startContainer = text; this.startOffset = offset; },
        setEnd(text, offset) { this.endContainer = text; this.endOffset = offset; },
        getClientRects() { return [rangeBox(window)]; },
        getBoundingClientRect() { return rangeBox(window); },
      };
    },
    createTreeWalker(el) {
      const iterator = childrenOf(el)[Symbol.iterator]();
      return { nextNode: () => iterator.next().value ?? null };
    },
    querySelectorAll(selector) {
      if (selector === 'link[rel="stylesheet"]') return links;
      assert.equal(selector, "[data-demi-node]");
      return options.markedOverride ?? marked;
    },
  });
  document.activeElement = body;
  for (const el of marked) {
    el.focus = args => {
      el.focusOptions = args;
      document.activeElement = el;
      el.afterFocus?.();
      document.emit("focusin", { isTrusted: true, target: el });
    };
    el.blur = () => { if (document.activeElement === el) document.activeElement = body; };
  }
  const port = emitter({ postMessage: reply => replies.push(JSON.parse(JSON.stringify(reply))), close() { this.closed = true; } });
  runInNewContext(src, { document, window, URL, Node: { TEXT_NODE: 3 }, NodeFilter: { SHOW_ALL: 0xffffffff },
    ...(options.noSegmenter ? { Intl: {} } : {}),
    performance: { now: () => now },
    setTimeout(fn, ms) { timeouts.set(++timer, { fn, ms }); return timer; },
    setInterval(fn) { intervals.set(++timer, fn); return timer; },
    clearTimeout: id => timeouts.delete(id), clearInterval: id => intervals.delete(id),
    getComputedStyle(el, pseudo) {
      if (pseudo) return { content: "none" };
      return { display: "block", visibility: "visible", opacity: "1", textTransform: "none", transform: "none",
        filter: "none", position: "static", ...el.computed };
    },
  });
  window.emit("load");
  if (!options.delayCss) for (const link of links) link.emit("load");

  function bind(props = {}) {
    window.emit("message", { data: { type: "bind", v: 1, generation }, source: parent, origin, ports: [port], ...props });
  }
  function command(type, seq, fields = {}) {
    port.onmessage({ ports: [], data: { type, seq, ...identity, generation, ...fields } });
  }
  function pointer(event, fields = {}) {
    document.emit(event, { isTrusted: true, isPrimary: true, button: 0, clientX: 20, clientY: 20,
      pointerId: 1, pointerType: "touch", ...fields });
  }
  function key(key, fields = {}) {
    let prevented = false;
    document.emit("keydown", { isTrusted: true, key, target: document.activeElement,
      preventDefault() { prevented = true; }, ...fields });
    return prevented;
  }
  function release(key, fields = {}) { document.emit("keyup", { isTrusted: true, key, ...fields }); }
  function press(value, fields) {
    const prevented = key(value, fields);
    release(value, fields);
    return prevented;
  }
  function leave(fields = {}) {
    html.emit("pointerleave", { isTrusted: true, pointerId: 1, pointerType: "touch", ...fields });
  }
  function click(fields = {}) {
    const x = fields.clientX ?? 20, y = fields.clientY ?? 20;
    let prevented = false;
    document.emit("click", { isTrusted: true, detail: 1, button: 0, clientX: x, clientY: y,
      target: document.elementFromPoint(x, y), preventDefault() { prevented = true; }, ...fields });
    return prevented;
  }
  function tap(fields = {}) {
    pointer("pointerdown", fields);
    pointer("pointerup", fields);
  }
  function select(start, end, run = text) {
    selection = { isCollapsed: false, rangeCount: 1, anchorNode: run, focusNode: run,
      getRangeAt() { return { startContainer: run, endContainer: run, startOffset: start, endOffset: end,
        getClientRects: () => [box] }; } };
    document.emit("selectionchange");
  }
  return { bootstrap, bind, command, replies, pointer, select, port, opening, figure, img, caption, overlay, styleSheet,
    key, press, release, click, leave, tap, body, lines, inline, scroll, visualViewport,
    focused: () => document.activeElement,
    setRangeBox: next => { rangeBox = next; }, highlight: () => highlights.get("demi-reference")?.range,
    nativeSelection: () => selection,
    links, runTimer(ms) {
      for (const [id, t] of [...timeouts]) {
        if (t.ms === ms) { timeouts.delete(id); t.fn(); }
      }
    },
    expireStyles: () => [...timeouts.values()].find(t => t.ms === 7000).fn(),
    setHit: next => { hit = next; }, hover: () => { for (const fn of intervals.values()) fn(); },
    blur(collapse = true) { focus = false; if (collapse) selection = { isCollapsed: true }; window.emit("blur"); },
    focusWindow() { focus = true; window.emit("focus", { isTrusted: true }); },
    scrollFrame() { window.scrollY++; }, advance: ms => { now += ms; },
  };
}

function exactOutline(f, id) {
  const selector = `[data-demi-node="${id}"]`;
  for (const [, selectors, value] of f.styleSheet.textContent.matchAll(/([^{}]+)\{outline:([^{}]+)\}/g)) {
    if (selectors.split(",").includes(selector)) return value;
  }
  return null;
}

function picked(f) { return f.replies.filter(message => message.type === "pick").map(message => message.node); }

test("top-level review never binds; only expected origin and actual parent can bind", () => {
  assert.deepEqual(fixture({ topLevel: true }).bootstrap, []);
  const f = fixture();
  assert.deepEqual({ ...f.bootstrap[0][0] }, { type: "ready", ...identity });
  assert.equal(f.bootstrap[0][1], origin);
  f.bind({ source: {} });
  f.bind({ origin: "http://stranger.test" });
  assert.equal(f.replies.length, 0);
  f.bind();
  assert.deepEqual(f.replies[0], { type: "bound", ...identity, generation, seq: 1 });
  f.command("show", 1, { node: 1, edition: "8" });
  assert.ok(f.port.closed);
  assert.equal(f.opening.shown, undefined);
});

test("manifest drift, a missing stylesheet, or outline-only marker fails closed", () => {
  for (const option of ["badParent", "badTag", "noCss", "legacyCss", "badStylePath", "outline"]) {
    const f = fixture({ [option]: true });
    assert.equal(f.bootstrap.length, 1);
    assert.equal(f.bootstrap[0][0].type, "unsupported");
    f.bind();
    assert.equal(f.replies.length, 0);
  }
});

test("contiguous manifest text works across parser chunk and total-size boundaries", () => {
  const chunkSize = 65_536;
  const maxLength = 256 * 1024;
  for (const [length, type] of [
    [chunkSize - 1, "ready"], [chunkSize, "ready"], [chunkSize + 1, "ready"],
    [maxLength - 1, "ready"], [maxLength, "ready"], [maxLength + 1, "unsupported"],
  ]) {
    const f = fixture({ manifestChildren: raw => {
      const padded = raw.slice(0, -1).padEnd(length - 1) + "]";
      return Array.from({ length: Math.ceil(length / chunkSize) }, (_, i) =>
        textNode(padded.slice(i * chunkSize, (i + 1) * chunkSize)));
    } });
    assert.deepEqual(f.bootstrap.map(([message]) => message.type), [type], `${length} code units`);
  }

  const f = fixture({ manifestChildren: raw => {
    const split = raw.indexOf("🐈") + 1; // Inside a UTF-16 surrogate pair, inside a JSON string.
    return [textNode(raw.slice(0, 1)), textNode(raw.slice(1, split)), textNode(raw.slice(split))];
  } });
  assert.equal(f.bootstrap[0][0].type, "ready");
  f.bind();
  f.select(11, 15); // Select that exact grapheme in the rendered paragraph.
  f.command("selectionNow", 1);
  const { node, start, end } = f.replies.find(reply => reply.type === "selectionResult");
  assert.deepEqual([node, start, end], [1, 11, 15]);
});

test("manifest still requires the marked HTML template and only text children", () => {
  for (const options of [
    { templateProps: { localName: "div" } },
    { templateProps: { namespaceURI: "http://www.w3.org/2000/svg" } },
    { templateProps: { hasAttribute: () => false } },
    { manifestChildren: () => [] },
    { manifestChildren: raw => [textNode(raw.slice(0, -1))] },
    ...[1, 4, 8].map(nodeType => ({ manifestChildren: raw =>
      [textNode(raw.slice(0, 1)), { nodeType, data: "" }, textNode(raw.slice(1))] })),
  ]) {
    const f = fixture(options);
    assert.deepEqual(f.bootstrap.map(([message]) => message.type), ["unsupported"]);
    f.bind();
    assert.deepEqual(f.replies, []);
  }
});

test("chunking does not bypass the manifest record count or DOM checks", () => {
  const manifestChildren = raw => [textNode(raw.slice(0, 7)), textNode(raw.slice(7))];
  for (const [options, type] of [
    [{ lines: Array(1_024).fill("line") }, "ready"],
    [{ lines: Array(1_025).fill("line") }, "unsupported"],
    [{ badParent: true }, "unsupported"],
    [{ badTag: true }, "unsupported"],
  ]) {
    const f = fixture({ ...options, manifestChildren });
    assert.deepEqual(f.bootstrap.map(([message]) => message.type), [type]);
  }
});

test("only positive load of every checked stylesheet enables the rendition", () => {
  assert.equal(fixture({ styleCount: 0 }).bootstrap[0][0].type, "ready");
  const f = fixture({ delayCss: true, styleCount: 2 });
  assert.equal(f.links[0].getAttribute("href"), "../media/style0.css");
  assert.equal(f.links[1].getAttribute("href"), "../media/style1.css");
  f.links[1].emit("load");
  assert.equal(f.bootstrap.length, 0);
  f.links[0].emit("load");
  assert.equal(f.bootstrap[0][0].type, "ready");
  for (const drop of [g => g.links[0].emit("error"), g => g.expireStyles()]) {
    const g = fixture({ delayCss: true, styleCount: 2 });
    assert.ok(g.links[0].sheet, "a sheet object doesn't prove load success");
    drop(g);
    g.links[1].emit("load");
    assert.equal(g.bootstrap.length, 1);
    assert.equal(g.bootstrap[0][0].type, "unsupported");
  }
});

test("unsupported diagnostics identify the failed startup check without echoing input or errors", () => {
  const cases = [
    ["BOOT-OUTLINE", { outline: true }],
    ["BOOT-ERROR", { bootError: true }],
    ["INDEX-TEMPLATE", { templateProps: { localName: "div" } }],
    ["INDEX-NONTEXT", { manifestChildren: raw => [textNode(raw), { nodeType: 1, data: "private input" }] }],
    ["INDEX-SIZE", { manifestChildren: () => [textNode("x".repeat(256 * 1024 + 1))] }],
    ["INDEX-JSON", { manifestText: "private invalid JSON" }],
    ["INDEX-RECORDS", { manifestText: "null" }],
    ["NODE-COUNT", { markedOverride: Array(1_027).fill(null) }, { actual: 1_025, expected: 3 }],
    ["NODE-ID", { badRecordId: true }, { node: 1 }],
    ["NODE-MARK", { badMark: true }, { node: 1 }],
    ["NODE-PLACE", { badNamespace: true }, { node: 1 }],
    ["NODE-TAG", { badTag: true }, { node: 1 }],
    ["NODE-KIND", { badKind: true }, { node: 1 }],
    ["NODE-TEXT", { badRecordText: true }, { node: 1 }],
    ["NODE-LINE", { lines: ["line"], badLineMark: true }, { node: 1 }],
    ["NODE-PARENT", { badParent: true }, { node: 3 }],
    ["STYLE-COUNT", { styleCount: 129 }],
    ["STYLE-PATH", { badStylePath: true }],
    ["STYLE-SHEET", { noCss: true }],
    ["STYLE-ERROR", { delayCss: true }, undefined, f => f.links[0].emit("error")],
    ["STYLE-TIMEOUT", { delayCss: true }, undefined, f => f.expireStyles()],
    ["STYLE-MARK", { styleCount: 0, noMarkSheet: true }],
  ];
  for (const [reason, options, detail = {}, fail = () => {}] of cases) {
    const f = fixture(options);
    fail(f);
    assert.deepEqual(f.bootstrap.map(([message]) => ({ ...message })),
      [{ type: "unsupported", ...identity, reason, ...detail }], reason);
    assert.equal(f.bootstrap[0][1], origin, reason);
  }
});

test("hover is tentative; a caption picks its whole figure, but a cover or failed raster never does", () => {
  const f = fixture();
  f.bind();
  f.setHit(f.img);
  f.pointer("pointermove", { pointerType: "mouse" });
  f.hover();
  f.hover();
  assert.deepEqual(f.replies.map(message => message.type), ["bound"], "hover never crosses the port");
  assert.equal(exactOutline(f, 2), "2px dotted #c08200!important");
  assert.equal(f.figure.shown, undefined);
  f.setHit(f.caption);
  f.tap();
  assert.ok(!f.replies.some(message => message.type === "pick"));
  assert.equal(exactOutline(f, 2), "3px solid #c08200!important");
  assert.equal(exactOutline(f, 3), null);
  f.tap();
  assert.equal(f.replies.at(-1).type, "pick");
  assert.equal(f.replies.at(-1).node, 2);
  f.setHit(f.overlay);
  f.hover();
  assert.deepEqual(f.replies.map(message => message.type), ["bound", "pick"]);
  assert.equal(exactOutline(f, 2), "3px solid #c08200!important");
  f.tap();
  f.setHit(f.caption);
  f.img.naturalWidth = 0;
  f.tap();
  f.command("show", 1, { node: 2 });
  assert.equal(f.replies.filter(message => message.type === "pick").length, 1);
  assert.deepEqual(f.replies.at(-1), { type: "shown", ...identity, generation, seq: 3, node: 2, visible: false, request: 1 });
  const native = fixture({ noImage: true });
  native.bind();
  native.setHit(native.caption);
  native.tap();
  native.tap();
  assert.equal(native.replies.at(-1).node, 2);
});

test("a mask on the top pointer hit or its ancestor cannot arm or pick even a visible enclosing figure", () => {
  for (const masked of [f => f.caption, f => f.caption.parentElement]) {
    const f = fixture();
    f.bind();
    f.setHit(f.caption);
    const el = masked(f);
    el.computed = { maskImage: "linear-gradient(transparent, transparent)" };
    f.tap();
    f.tap();
    assert.equal(exactOutline(f, 2), null);
    assert.deepEqual(picked(f), []);
    el.computed = {};
    f.tap();
    assert.match(exactOutline(f, 2), /3px solid/);
    el.computed.maskImage = "linear-gradient(transparent, transparent)";
    f.tap();
    assert.deepEqual(picked(f), [], "a mask also prevents confirming an already armed figure");
  }
});

test("saved marks replace as a set; active outranks gray, which survives tentative hover and focus", () => {
  const f = fixture();
  f.bind();
  const authorStyle = "margin: 10px; outline-offset: 7px";
  f.figure.setAttribute("style", authorStyle);
  f.setHit(() => f.opening.hasAttribute("style") ? f.overlay : f.opening); // e.g. the author hides p[style]
  f.command("saved", 1, { nodes: [1, 2] });
  assert.match(f.styleSheet.textContent, /^@layer\{/);
  f.pointer("pointermove", { pointerType: "mouse" });
  f.hover();
  f.opening.focus();
  assert.equal(exactOutline(f, 1), "2px dashed #62676d!important");
  assert.equal(exactOutline(f, 2), "2px dashed #62676d!important");
  assert.equal(exactOutline(f, 3), null);
  assert.match(f.styleSheet.textContent, /\[data-demi-node\]:focus-visible\{outline-offset:3px!important\}/);
  assert.match(f.styleSheet.textContent, /:where\(\[data-demi-node\]:focus-visible\)/, "focus color cannot outrank saved");
  assert.equal(f.figure.getAttribute("style"), authorStyle);
  assert.equal(f.opening.getAttribute("style"), null);
  f.tap();
  assert.equal(exactOutline(f, 1), "3px solid #c08200!important");
  assert.equal(f.opening.shown, undefined, "arming never scrolls");
  assert.deepEqual(picked(f), []);
  f.command("saved", 2, { nodes: [1] });
  assert.equal(exactOutline(f, 1), "3px solid #c08200!important");
  assert.equal(exactOutline(f, 2), null);
  f.tap();
  assert.deepEqual(picked(f), [1], "saved-set updates cannot disarm ordinary choice");
  f.command("clear", 3);
  assert.equal(exactOutline(f, 1), "2px dashed #62676d!important");
  f.command("saved", 4, { nodes: [] });
  assert.equal(exactOutline(f, 1), "2px dotted #c08200!important", "only the current hover remains");
});

test("saved envelopes fail closed on malformed IDs, payload shape or identity", () => {
  for (const fields of [
    { nodes: null }, { nodes: { 0: 1, length: 1 } }, { nodes: [1, 1] }, { nodes: [1, 4] },
    { nodes: [1, "2"] }, { nodes: [1, 1.5] }, { nodes: Array(1025).fill(1) }, { nodes: Array(1) },
    { nodes: Object.assign([1], { note: "text" }) }, { nodes: [1], note: "text" },
    { nodes: [1], generation: "b".repeat(32) }, { nodes: [1], edition: "8" }, { nodes: [1], page: "entry.html" },
  ]) {
    const f = fixture();
    f.bind();
    f.command("saved", 1, fields);
    assert.ok(f.port.closed);
    assert.ok(f.styleSheet.removed);
  }
  const f = fixture();
  f.bind();
  f.command("saved", 1, { nodes: [1] });
  f.command("saved", 1, { nodes: [] });
  assert.ok(f.port.closed, "a replay cannot replace the saved set");
});

test("exact target replaces an arm; mark, show and clear never arm and cancel a pending choice", () => {
  const f = fixture();
  f.bind();
  f.tap();
  f.setHit(f.img);
  f.tap();
  assert.deepEqual(picked(f), []);
  assert.equal(exactOutline(f, 1), null);
  assert.match(exactOutline(f, 2), /3px solid/);
  f.pointer("pointerdown");
  f.command("mark", 1, { node: 2 });
  f.pointer("pointerup"); // Mark also invalidates an in-progress confirmation.
  f.tap();
  assert.deepEqual(picked(f), []);
  f.command("clear", 2);
  f.tap();
  assert.deepEqual(picked(f), []);
  f.command("show", 3, { node: 2 });
  assert.equal(f.figure.shown, true);
  f.tap();
  assert.deepEqual(picked(f), []);
  f.tap();
  assert.deepEqual(picked(f), [2]);
  f.pointer("pointerup");
  f.tap();
  assert.deepEqual(picked(f), [2], "the arm is consumed by one pick");
});

test("exact range scrolls to canonical offsets inside a large node without replaying a native selection", () => {
  const f = fixture({ nested: true });
  f.bind();
  f.select(0, 3); // A native selection is separate from the saved reference.
  const native = f.nativeSelection();
  f.setHit(f.inline);
  f.opening.getClientRects = () => [{ ...box, bottom: 1000, height: 1000 }];
  f.setRangeBox(window => ({ ...box, top: 620 - window.scrollY, bottom: 670 - window.scrollY }));
  f.command("saved", 1, { nodes: [1, 2] });
  f.command("show", 2, { node: 1, start: 4, end: 10 });
  assert.equal(f.replies.at(-1).visible, true);
  assert.equal(f.replies.at(-1).request, 2);
  assert.deepEqual(JSON.parse(JSON.stringify(f.scroll)), [{ left: 0, top: 495, behavior: "instant" }]);
  assert.equal(f.opening.shown, undefined, "do not scroll to the midpoint of the containing node");
  assert.equal(f.focused(), f.opening);
  assert.equal(f.opening.focusOptions.preventScroll, true);
  assert.equal(f.nativeSelection(), native);
  const range = f.highlight();
  assert.equal(range.startContainer, f.inline.children[0]);
  assert.equal(range.endContainer, range.startContainer);
  assert.equal(range.startOffset, 0);
  assert.equal(range.endOffset, 6);
  assert.match(f.styleSheet.textContent, /::highlight\(demi-reference\)\{background-color:/);
  assert.equal(exactOutline(f, 1), "3px solid #c08200!important");
  assert.equal(exactOutline(f, 2), "2px dashed #62676d!important");
  assert.deepEqual(f.replies.map(reply => reply.type), ["bound", "shown"]);
  f.command("clear", 3);
  assert.equal(f.highlight(), undefined);
  assert.equal(exactOutline(f, 1), "2px dashed #62676d!important");
});

test("range reveal also scrolls its inner clip before measuring the viewport", () => {
  const f = fixture();
  f.bind();
  f.opening.computed = { overflowY: "auto" };
  f.opening.scrollHeight = 700;
  f.opening.scrollBy = ({ top }) => { f.opening.scrollTop += top; };
  f.setRangeBox(() => ({ ...box, top: 610 - f.opening.scrollTop, bottom: 640 - f.opening.scrollTop, height: 30 }));
  f.command("show", 1, { node: 1, start: 4, end: 10 });
  assert.equal(f.opening.scrollTop, 600);
  assert.deepEqual(f.scroll, []);
  assert.equal(f.replies.at(-1).visible, true);
});

test("range reveal refuses DOM drift, split runs, covers, clipping, and unavailable highlight support", () => {
  for (const [options, before, start = 4, end = 10] of [
    [{ badText: true }, () => {}], [{ noHighlight: true }, () => {}], [{ nested: true }, () => {}, 0, 6],
    [{}, f => { f.opening.computed = { textTransform: "uppercase" }; }],
    [{}, f => { f.opening.computed = { overflowX: "clip" }; f.opening.clientWidth = 80; }],
    [{}, f => { f.setRangeBox(() => ({ ...box, right: 10, width: 10 }));
      f.setHit(x => x < 10 ? f.overlay : f.opening); }],
    [{}, f => { f.opening.afterFocus = () => f.setHit(f.img); }],
    [{}, f => f.blur()],
  ]) {
    const f = fixture(options);
    f.bind();
    before(f);
    f.command("show", 1, { node: 1, start, end });
    assert.equal(f.port.closed, undefined, "a well-formed reference may not be paintable");
    assert.deepEqual(f.replies.at(-1), { type: "shown", ...identity, generation, seq: 2, node: 1, visible: false, request: 1 });
    assert.equal(f.highlight(), undefined);
    assert.equal(f.focused(), f.body);
    assert.equal(f.figure.shown, undefined, "never focus or scroll to a substitute");
    assert.equal(exactOutline(f, 1), null);
  }
});

test("an exact selection captured in an indexed caption reveals the same text, not its enclosing figure", () => {
  const f = fixture();
  f.bind();
  f.setHit(f.caption);
  const text = f.caption.children[0];
  f.select(0, 3, text);
  f.command("selectionNow", 1);
  const { node, start, end } = f.replies.find(r => r.type === "selectionResult");
  assert.deepEqual([node, start, end], [3, 0, 3]);
  const native = f.nativeSelection();
  f.command("show", 2, { node, start, end });
  assert.equal(f.replies.at(-1).visible, true);
  assert.equal(f.focused(), f.caption);
  assert.equal(f.highlight().startContainer, text);
  assert.deepEqual([f.highlight().startOffset, f.highlight().endOffset], [start, end]);
  assert.equal(f.nativeSelection(), native);
  assert.equal(exactOutline(f, 2), null);
});

test("whole reveal cannot use a generic descendant hit or a frame that lost focus", () => {
  const f = fixture();
  f.bind();
  f.setHit(f.caption); // A genuine visible hit, but it picks the enclosing figure.
  f.command("mark", 1, { node: 3 });
  assert.match(exactOutline(f, 3), /3px solid/, "a mark retains its previous passive witness");
  f.command("show", 2, { node: 3 });
  assert.equal(f.replies.at(-1).visible, false);
  assert.equal(f.focused(), f.body);
  assert.equal(f.figure.shown, undefined);
  assert.equal(exactOutline(f, 3), null);
  f.blur();
  f.command("show", 3, { node: 2 });
  assert.equal(f.replies.at(-1).visible, false);
  assert.equal(f.figure.shown, undefined, "do not even scroll if focus has moved out of the frame");
});

test("without grapheme support whole targets still work but ranges fail closed", () => {
  const f = fixture({ noSegmenter: true });
  f.bind();
  f.tap();
  f.tap();
  assert.equal(f.replies.at(-1).type, "pick");
  f.select(0, 3);
  f.command("selectionNow", 1);
  assert.deepEqual(f.replies.at(-1), { ...identity, type: "selectionResult", generation,
    seq: 3, node: null, start: null, end: null, request: 1 });
  f.command("show", 2, { node: 1, start: 0, end: 3 });
  assert.equal(f.port.closed, true);
  assert.equal(f.highlight(), undefined);
});

test("logical span shows inclusive lines, including blank and offscreen lines, without painting a decoy", () => {
  const f = fixture({ lines: ["first", "", "third", "decoy"] });
  const [first, blank, third, decoy] = f.lines;
  blank.getClientRects = () => [{ ...box, top: 50, bottom: 100 }];
  third.getClientRects = () => [{ ...box, top: 600, bottom: 650 }];
  f.setHit((_, y) => y < 50 ? first : blank);
  f.bind();
  f.command("saved", 1, { nodes: [1, 2, 3, 4] });
  f.command("show", 2, { node: 1, through: 3 });
  assert.equal(f.replies.at(-1).visible, true);
  assert.equal(f.focused(), first);
  assert.equal(first.shown, true);
  assert.equal(decoy.shown, undefined);
  for (const id of [1, 2, 3]) assert.equal(exactOutline(f, id), "3px solid #c08200!important");
  assert.equal(exactOutline(f, 4), "2px dashed #62676d!important");
  assert.equal(f.highlight(), undefined);
  f.setHit((_, y) => y < 50 ? first : f.overlay);
  f.command("show", 3, { node: 1, through: 3 });
  assert.equal(f.replies.at(-1).visible, false, "a visible first line doesn't verify its covered successor");
  for (const id of [1, 2, 3]) assert.equal(exactOutline(f, id), "2px dashed #62676d!important");
  f.setHit((_, y) => y < 50 ? first : blank);
  blank.textContent = "drift";
  f.command("show", 4, { node: 1, through: 3 });
  assert.equal(f.replies.at(-1).visible, false, "generated logical text must match its canonical record");
});

test("malformed and replayed show commands do not reveal a different shape or range", () => {
  for (const fields of [
    { node: 1, start: 4 }, { node: 1, start: 11, end: 13 }, { node: 2, start: 0, end: 1 },
    { node: 1, through: 2 }, { node: 1, through: 1, note: "no" },
    { node: 1, start: 4, end: 10, text: "sample" }, { node: 3, selector: "p" },
  ]) {
    const f = fixture();
    f.bind();
    f.command("show", 1, fields);
    assert.equal(f.port.closed, true);
    assert.deepEqual(f.replies.map(reply => reply.type), ["bound"]);
  }
  const f = fixture();
  f.bind();
  f.command("show", 1, { node: 1, start: 4, end: 10 });
  assert.ok(f.highlight());
  f.command("show", 1, { node: 1 });
  assert.equal(f.port.closed, true);
  assert.equal(f.highlight(), undefined);
  assert.deepEqual(f.replies.map(reply => reply.type), ["bound", "shown"]);
});

test("show revokes a gesture still in contact and previous keyboard repair without licensing a pick", () => {
  const f = fixture();
  f.bind();
  f.tap();
  f.pointer("pointerdown");
  f.command("show", 1, { node: 1 });
  f.pointer("pointerup");
  f.click();
  f.tap();
  assert.deepEqual(picked(f), []);
  f.press("Enter");
  assert.deepEqual(picked(f), [1]);
  f.blur();
  f.opening.blur();
  f.focusWindow();
  f.setHit(f.img);
  f.command("show", 2, { node: 2 });
  assert.equal(f.focused(), f.figure);
  f.figure.blur();
  f.setHit(f.opening);
  f.runTimer(0);
  assert.equal(f.focused(), f.body, "old keyboard repair cannot steal focus after the show");
  assert.deepEqual(picked(f), [1]);
});

test("keyboard uses rendered stops and reveals offscreen candidates when skipping a cover", () => {
  const f = fixture();
  assert.equal(f.opening.getAttribute("tabindex"), null);
  f.bind();
  assert.equal(f.opening.getAttribute("tabindex"), "0");
  f.figure.getClientRects = () => [f.figure.shown ? box : { ...box, top: 600, bottom: 650 }];
  f.setHit(() => f.figure.shown ? f.img : f.overlay);
  f.opening.focus(); // Native forward Tab may first land on a covered box.
  assert.equal(f.focused(), f.figure);
  assert.equal(f.figure.shown, true);
  assert.deepEqual(f.replies.map(message => message.type), ["bound"], "focus does not pick");
  assert.equal(f.press("Enter"), true);
  assert.deepEqual(f.replies.map(message => message.type), ["bound"], "the first activation only arms");
  assert.equal(exactOutline(f, 2), "3px solid #c08200!important");
  assert.equal(f.press("Enter"), true);
  assert.deepEqual(f.replies.at(-1), { type: "pick", ...identity, generation, seq: 2, node: 2 });

  f.key("Tab", { shiftKey: true });
  f.caption.focus(); // A caption resolves to its figure, not a second pick.
  assert.equal(f.focused(), f.figure);
  f.command("show", 1, { node: 2, edition: "8" });
  assert.equal(f.figure.getAttribute("tabindex"), null, "disconnect removes stops");
  assert.equal(f.key("Enter"), false);
});

test("native Tab can pass a covered tail without an extra interior focus stop", () => {
  const f = fixture();
  f.bind();
  f.opening.focus();
  assert.equal(f.key("Tab"), false, "let the browser transfer focus");
  assert.equal(f.figure.getAttribute("tabindex"), "-1");
  assert.equal(f.caption.getAttribute("tabindex"), "-1");
  f.runTimer(0);
  assert.equal(f.figure.getAttribute("tabindex"), "0", "later focus can recheck a changed view");
  assert.equal(f.caption.getAttribute("tabindex"), "0");
  assert.deepEqual(f.replies.map(message => message.type), ["bound"]);
});

test("keyboard Enter re-witnesses its exact target and rejects stale focus, drag selection and synthetic keys", () => {
  const f = fixture();
  f.bind();
  f.opening.focus();
  for (const fields of [{ isTrusted: false }, { repeat: true }, { shiftKey: true }, { isComposing: true }, { target: f.figure }]) {
    assert.equal(f.press("Enter", fields), false);
  }
  f.setHit(f.overlay);
  assert.equal(f.press("Enter"), false);
  f.setHit(f.opening);
  for (const computed of [{ opacity: "0" }, { visibility: "hidden" }, { maskImage: "linear-gradient(transparent, transparent)" }]) {
    f.opening.computed = computed;
    assert.equal(f.press("Enter"), false);
  }
  f.opening.computed = {};
  assert.equal(f.key("Enter"), true);
  assert.equal(f.key("Enter", { repeat: true }), false);
  f.release("Enter", { isTrusted: false });
  assert.equal(f.key("Enter"), false, "a synthetic release cannot turn a duplicate into a fresh press");
  f.release("Enter");
  f.select(4, 10);
  assert.equal(f.press("Enter"), false);
  assert.deepEqual(f.replies.filter(message => message.type === "pick"), []);
});

test("a different focused target replaces, rather than confirming, the previous keyboard arm", () => {
  const f = fixture();
  f.bind();
  f.opening.focus();
  assert.equal(f.press("Enter"), true);
  f.setHit(f.img);
  f.figure.focus();
  assert.equal(f.press("Enter"), true);
  assert.deepEqual(picked(f), []);
  assert.equal(exactOutline(f, 1), null);
  assert.match(exactOutline(f, 2), /3px solid/);
  assert.equal(f.press("Enter"), true);
  assert.deepEqual(picked(f), [2]);
});

test("returning to the opaque window repairs body focus once, without another pick or scroll", () => {
  const f = fixture();
  f.bind();
  f.opening.focus();
  assert.equal(f.press("Enter"), true);
  assert.equal(f.press("Enter"), true);
  f.blur();
  f.opening.blur(); // Making the iframe inert lost the inner element's focus.
  f.command("clear", 1); // Editor close can reset paint without losing its exact invoker.
  f.focusWindow();
  f.runTimer(0);
  assert.equal(f.focused(), f.opening);
  assert.equal(f.opening.shown, undefined);
  assert.deepEqual(f.replies.map(reply => reply.type), ["bound", "pick"]);
  f.opening.blur();
  f.blur();
  f.focusWindow();
  f.runTimer(0);
  assert.equal(f.focused(), f.body, "the previous invocation cannot steal focus a second time");
});

test("focus repair does not override native focus or restore a covered, offscreen or disconnected invoker", () => {
  for (const [beforeRepair, useFigure] of [
    [f => f.setHit(f.overlay)],
    [f => { f.opening.getClientRects = () => [{ ...box, top: 600, bottom: 650 }]; }],
    [f => { f.setHit(f.img); f.figure.focus(); }, true],
    [f => f.pointer("pointerdown")],
    [f => f.key("Tab")],
    [f => f.command("clear", 1, { edition: "8" })],
  ]) {
    const f = fixture();
    f.bind();
    f.opening.focus();
    assert.equal(f.press("Enter"), true);
    assert.equal(f.press("Enter"), true);
    f.blur();
    f.opening.blur();
    f.focusWindow();
    beforeRepair(f);
    f.runTimer(0);
    assert.equal(f.focused(), useFigure ? f.figure : f.body);
    assert.equal(f.opening.shown, undefined);
    assert.deepEqual(f.replies.filter(reply => reply.type === "pick").map(reply => reply.node), [1]);
  }
});

test("pointer picks do not arm keyboard focus repair", () => {
  const f = fixture();
  f.bind();
  f.tap();
  f.tap();
  assert.deepEqual(f.replies.map(reply => reply.type), ["bound", "pick"]);
  f.blur();
  f.focusWindow();
  f.runTimer(0);
  assert.equal(f.focused(), f.body);
});

test("interrupted contact, changed viewport or anchor, and native selection cannot confirm", () => {
  for (const [reason, interrupt] of [
    ["drag and return", f => f.pointer("pointermove", { clientX: 40 })],
    ["window scroll delta", f => f.scrollFrame()],
    ["ancestor scroll delta", f => { f.opening.scrollTop++; }],
    ["visual viewport delta", f => { f.visualViewport.offsetTop++; }],
    ["visual viewport scroll event", f => f.visualViewport.emit("scroll")],
    ["visual viewport resize event", f => f.visualViewport.emit("resize")],
    ["another contact", f => f.pointer("pointerdown", { isPrimary: false, pointerId: 2 })],
    ["too long", f => f.advance(501)],
    ["pointer cancellation", f => f.pointer("pointercancel")],
    ["capture loss before release", f => f.pointer("lostpointercapture")],
    ["frame leave before release", f => f.leave()],
    ["window blur", f => f.blur()],
    ["anchor rect moved", f => { f.opening.getClientRects = () => [{ ...box, left: 10 }]; }],
    ["different anchor hit", f => f.setHit(f.figure)],
    ["another down", f => f.pointer("pointerdown")],
    ["another release", f => f.pointer("pointerup", { pointerId: 2 })],
    ["mapped native selection", f => f.select(4, 10)],
    ["unmappable native selection", f => f.select(11, 13)],
  ]) {
    const f = fixture();
    f.bind();
    f.tap();
    f.pointer("pointerdown");
    interrupt(f);
    f.pointer("pointerup");
    f.click();
    assert.deepEqual(picked(f), [], reason);
    assert.match(exactOutline(f, 1), /3px solid/);
    assert.equal(exactOutline(f, 2), null);
  }
});

for (const pointerType of ["mouse", "pen", "touch"]) {
  test(`${pointerType} release confirms without click and survives post-release capture loss and leave`, () => {
    const f = fixture();
    f.bind();
    const first = { pointerType, clientY: 20.125 };
    const second = { ...first, pointerId: pointerType === "mouse" ? 1 : 2 };
    f.tap(first);
    assert.match(exactOutline(f, 1), /3px solid/, "first release outlines the anchor");
    f.pointer("lostpointercapture", first);
    f.leave(first);
    assert.deepEqual(picked(f), []);
    f.pointer("pointerdown", second);
    assert.deepEqual(picked(f), [], "the second press alone cannot confirm");
    f.pointer("pointerup", second);
    assert.deepEqual(picked(f), [1], "confirm even if there is no compatibility click at all");
    f.pointer("lostpointercapture", second);
    f.leave(second);
    f.pointer("pointerup", second);
    assert.deepEqual(picked(f), [1], "post-release notifications do not confirm again or retract the pick");
  });
}

test("clicks cannot arm, confirm a press, duplicate a release pick, or rearm it", () => {
  const f = fixture();
  f.bind();
  f.click();
  assert.equal(exactOutline(f, 1), null);
  f.tap();
  f.click();
  f.pointer("pointerdown");
  f.click({ isTrusted: false });
  f.click();
  assert.deepEqual(picked(f), []);
  f.pointer("pointerup");
  assert.deepEqual(picked(f), [1]);
  f.click({ pointerId: 9, pointerType: "mouse", target: f.figure, clientX: 80 });
  f.advance(1000);
  f.click({ detail: 2 });
  f.tap();
  f.click();
  assert.deepEqual(picked(f), [1], "different or delayed compatibility clicks are inert even after the arm was consumed");
});

test("the comment rendition still suppresses clicks on inert links", () => {
  const f = fixture();
  f.bind();
  const link = element("a", f.opening);
  f.setHit(link);
  assert.equal(f.click(), true);
  assert.equal(f.click({ isTrusted: false }), true);
  f.tap();
  f.tap();
  assert.deepEqual(picked(f), [1], "link text can still pick its containing anchor by release");
  f.setHit(f.opening);
  assert.equal(f.click(), false);
});

test("both edges of a confirmation must be trusted, primary, unmodified, and matching", () => {
  for (const [down, up] of [
    [{ isTrusted: false }, {}], [{}, { isTrusted: false }], [{ isPrimary: false }, {}],
    [{}, { isPrimary: false }], [{ button: 2 }, {}], [{}, { button: 2 }],
    [{ shiftKey: true }, {}], [{}, { metaKey: true }], [{}, { pointerType: "mouse" }],
    [{}, { pointerId: 2 }], [{}, { clientX: 40 }],
  ]) {
    const f = fixture();
    f.bind();
    f.tap();
    f.pointer("pointerup");
    f.pointer("pointerdown", down);
    f.pointer("pointerup", up);
    f.click();
    assert.deepEqual(picked(f), [], JSON.stringify({ down, up }));
  }
});

test("explicit selection request is immediate, survives blur, and rejects lost/mismatched range", () => {
  const f = fixture();
  f.bind();
  f.pointer("pointerdown");
  f.select(4, 10);
  f.pointer("pointerup");
  f.blur();
  f.command("selectionNow", 1);
  assert.deepEqual(f.replies.at(-1), { type: "selectionResult", ...identity, generation, seq: 3,
    node: 1, start: 4, end: 10, request: 1 });
  assert.ok(!JSON.stringify(f.replies).includes("sample"));

  for (const [fixtureOptions, after, start, end] of [
    [{ badText: true }, () => {}, 4, 10], [{}, g => { g.opening.computed = { visibility: "hidden" }; }, 4, 10],
    [{}, () => {}, 11, 13],
    [{}, g => { g.opening.computed = { overflowX: "hidden" }; g.opening.clientWidth = 80; }, 4, 10],
    [{}, g => g.setHit((x, y) => x < 2 && y < 2 ? g.overlay : g.opening), 4, 10],
  ]) {
    const g = fixture(fixtureOptions);
    g.bind();
    g.select(start, end);
    after(g);
    g.blur(false);
    g.command("selectionNow", 1);
    assert.equal(g.replies.at(-1).type, "selectionResult");
    assert.equal(g.replies.at(-1).node, null);
  }
  const h = fixture();
  h.bind();
  h.select(4, 10);
  h.command("selectionNow", 1);
  assert.deepEqual(h.replies.map(message => message.type), ["bound", "selectionResult", "selection"]);
  h.select(11, 13); // No time for the queued snapshot before blur collapses the new range.
  h.blur();
  h.command("selectionNow", 2);
  assert.equal(h.replies.at(-1).node, null, "the previously valid token must not survive a changed range");
});
