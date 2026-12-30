const test = require('node:test');
const assert = require('node:assert/strict');
const { readFileSync } = require('node:fs');
const { runInNewContext } = require('node:vm');
const { setImmediate: nextTurn } = require('node:timers/promises');
const { parseMetadata, wholeTarget, selectionTarget, linesTarget, resolveTarget, uniqueTarget, savedNodes } = require('./shell.js');
const src = readFileSync(`${__dirname}/policy.js`, 'utf8') + readFileSync(`${__dirname}/shell.js`, 'utf8');

const NOTEBOOK = 'N_' + 'm'.repeat(32);
const TOKEN = 'x'.repeat(32);
const metadata = (nodes, extra) => ({ v: 1, title: 'Field guide', creator: 'CREATOR', key: 'guide',
  notebook: NOTEBOOK, page: 'chapters/guide.html', edition: '9007199254740993', available: true, nodes, ...extra });
const node = (id, text, extra) => ({ id, tag: 'p', kind: 'paragraph', text, parent: null, ordinal: id, ...extra });

function parsed(meta) { return parseMetadata(JSON.stringify(meta)); }

test('shell accepts generated page metadata only within identity, ordering and size bounds', () => {
  const meta = metadata([node(1, '<script>literal text</script>'), node(2, 'nested', { parent: 1 })]);
  const index = parsed(meta);
  assert.deepEqual(index, meta);
  assert.ok(Object.isFrozen(index) && Object.isFrozen(index.nodes) && index.nodes.every(Object.isFrozen));
  assert.equal(parseMetadata('{'), null);
  for (const changes of [{ edition: '01' }, { edition: '9223372036854775808' }, { edition: '1.0' },
    { edition: 1 }, { notebook: TOKEN }, { page: '../guide.html' }, { page: '//guide.html' },
    { page: 'guide.html?query' }, { page: 'guide%2ehtml' }, { v: 2 }, { available: false }]) {
    assert.equal(parsed({ ...meta, ...changes }), null, JSON.stringify(changes));
  }
  assert.equal(parsed(metadata([node(2, 'wrong ID')])), null);
  assert.equal(parsed(metadata([node(1, 'self-parent', { parent: 1 })])), null);
  assert.equal(parsed(metadata([node(1, 'a'.repeat(8193))])), null);
  assert.equal(parsed(metadata([node(1, 'wrong kind', { kind: { toString: null } })])), null);
  assert.deepEqual(parsed(metadata([], { available: false })).nodes, []);
});

test('native proposals use exact UTF-16 grapheme boundaries', () => {
  const text = 'e\u0301 👩‍🔬 e\u0301';
  const meta = parsed(metadata([node(1, text)]));
  assert.equal(selectionTarget(meta, 1, 0, 1), null); // base letter without its combining mark
  assert.equal(selectionTarget(meta, 1, 3, 5), null); // part of a ZWJ cluster
  assert.equal(selectionTarget(meta, 1, 4, 8), null); // start at a low surrogate
  assert.equal(selectionTarget(meta, 1, 2, 3), null); // whitespace only
  assert.equal(selectionTarget(meta, 1, 3, 8).quote, '👩‍🔬');
  assert.equal(selectionTarget(meta, 1, 0, 12), null);
});

test('notebook resolution compares exact prepared identity, quote, offsets, and figure digest', () => {
  const meta = parsed(metadata([
    node(1, 'Count after dusk.', { heading: 'Observation' }),
    node(2, 'Arrival, count, release', { tag: 'figure', kind: 'figure', digest: 'a'.repeat(64) }),
  ]));
  const selection = selectionTarget(meta, 1, 6, 16);
  const target = { ...selection, page: meta.page, edition: meta.edition };
  assert.equal(selection.context, 'Count after dusk.');
  assert.equal(selection.quote, 'after dusk');
  assert.deepEqual(resolveTarget(meta, target), selection);
  for (const changes of [{ edition: '9007199254740994' }, { page: 'copy.html' }, { node: 2 },
    { quote: 'after dusk!' }, { kind: 'paragraph' }, { start: 7 }, { context: 'Count only after dusk.' }]) {
    assert.equal(resolveTarget(meta, { ...target, ...changes }), null, JSON.stringify(changes));
  }
  const figure = wholeTarget(meta, 2);
  assert.deepEqual(resolveTarget(meta, { ...figure, context: '' }), figure);
  assert.equal(resolveTarget(meta, { ...figure, digest: 'b'.repeat(64) }), null);
  assert.equal(selectionTarget(meta, 2, 0, 7), null);
});

const line = (id, text) => node(id, text, { tag: 'span', kind: 'line', line: id });

test('stored anchor resolution preserves the larger quote bound without allowing a rendered proposal', () => {
  const text = 'x'.repeat(1025);
  const meta = parsed(metadata([node(1, text)]));
  const stored = { node: 1, kind: 'selection', label: 'Selection in Paragraph 1', quote: text,
    context: text, start: 0, end: text.length };
  assert.equal(selectionTarget(meta, 1, 0, text.length), null);
  assert.deepEqual(resolveTarget(meta, stored), stored);
  assert.deepEqual(savedNodes(meta, [anchored(meta, stored)]), [1]);
  assert.equal(resolveTarget(meta, { ...stored, quote: text.slice(1) }), null);
});

test('inclusive logical line spans include blank lines without inventing quotations', () => {
  const meta = parsed(metadata([line(1, 'one'), line(2, ''), line(3, '<pending>')], { page: 'text.txt' }));
  assert.equal(wholeTarget(meta, 2).quote, '');
  assert.equal(linesTarget(meta, 1, 3).quote, 'one\n\n<pending>');
  assert.deepEqual(resolveTarget(meta, linesTarget(meta, 1, 3)), linesTarget(meta, 1, 3));
  for (const endpoints of [[2, 1], [0, 3], [1.5, 2], [1, 4]]) assert.equal(linesTarget(meta, ...endpoints), null);
  assert.equal(parsed(metadata([line(1, 'one'), node(2, 'not a line')])), null);
  const long = parsed(metadata([line(1, 'a'.repeat(8192)), line(2, '')]));
  assert.equal(linesTarget(long, 1, 2), null);
  const many = parsed(metadata(Array.from({ length: 33 }, (_, i) => line(i + 1, 'a'))));
  assert.equal(linesTarget(many, 1, 33), null);
});

const anchored = (meta, target) => ({ source: 'outline', ...target, edition: meta.edition, page: meta.page });

const block = (id, text, extra) => node(id, text, {shape: 'A'.repeat(43), ...extra});

test('unique carry follows the whole canonical block, not repeated snippets, DOM numbers or UTF-8 bytes', () => {
  const text = '🧪 e\u0301 or e\u0301', code = {kind: 'code', tag: 'pre'};
  const source = parsed(metadata([block(1, text, code), block(2, text + '!', code)]));
  const anchor = {...anchored(source, selectionTarget(source, 1, 9, 11)), source: 'rendered'};
  assert.equal(anchor.quote, 'e\u0301');
  const {proof} = uniqueTarget(source, anchor);
  const moved = parsed(metadata([block(1, text + '!', code), block(2, text, code)], {edition: '9007199254740994'}));
  const next = uniqueTarget(moved, anchor, proof);
  assert.deepEqual(next.anchor, {...anchor, node: 2, edition: moved.edition, label: 'Selection in Code block 2'});
  assert.deepEqual(savedNodes(moved, [next.anchor]), [2]);
  for (const change of [{start: 3, end: 5}, {quote: 'é'}, {context: 'different'}, {page: 'wrong.md'},
    {source: 'outline'}, {node: 2}, {label: 'Selection in Code block 2'}, {edition: '9007199254740995'}]) {
    assert.equal(uniqueTarget(moved, {...anchor, ...change}, proof), null);
  }
  assert.equal(uniqueTarget(moved, anchor), null, 'missing evidence is not a match');
  assert.equal(uniqueTarget(moved, anchor, {...proof, binding: 'made up'}), null);
  assert.equal(uniqueTarget(source, next.anchor, next.proof), null, 'never go backwards');
});

test('same text cannot disambiguate duplicate source or destination, changed structure or unavailable entry', () => {
  const text = '</textarea><script>literal</script> 🧪';
  const a = block(1, text), b = block(2, text, {heading: 'Elsewhere', shape: 'B'.repeat(43)});
  const from = parsed(metadata([a]));
  const anchor = anchored(from, wholeTarget(from, 1));
  const {proof} = uniqueTarget(from, anchor);
  assert.equal(uniqueTarget(parsed(metadata([a, b])), anchor), null);
  assert.equal(uniqueTarget(parsed(metadata([node(1, text)])), anchor), null);
  assert.equal(parsed(metadata([block(1, text, {shape: 'invalid'})])), null);
  const to = (nodes, extra) => parsed(metadata(nodes, {edition: '9007199254740994', ...extra}));
  for (const dest of [to([a, b]), to([a], {page: 'other.html'}), to([], {available: false}), to([]),
    to([block(1, text + ' ')]), to([block(1, text, {kind: 'heading', tag: 'h1'})]),
    to([block(1, text, {shape: 'B'.repeat(43)})]), to([node(1, text)])]) {
    assert.equal(uniqueTarget(dest, anchor, proof), null);
  }
  assert.equal(uniqueTarget(to([a]), anchor, proof).anchor.quote, text);
});

test('figures need unchanged verified media, never just a matching caption', () => {
  const figure = digest => block(1, 'Photo', {kind: 'figure', tag: 'img', digest});
  const source = parsed(metadata([figure('a'.repeat(64))]));
  const anchor = anchored(source, wholeTarget(source, 1));
  const {proof} = uniqueTarget(source, anchor);
  for (const digest of [undefined, 'b'.repeat(64)]) {
    const replacement = parsed(metadata([figure(digest)], {edition: '9007199254740994'}));
    assert.equal(uniqueTarget(replacement, anchor, proof), null);
  }
});

test('exact logical lines move as a unique span including blank lines, without closest-line guesses', () => {
  const page = (edition, ...texts) => parsed(metadata(texts.map((text, i) => line(i + 1, text)),
    {page: 'text.txt', edition}));
  const from = page('1', 'one', '', 'three', 'one');
  const anchor = anchored(from, linesTarget(from, 1, 3));
  const {proof} = uniqueTarget(from, anchor);
  const to = page('2', 'one', 'one', '', 'three', 'edited');
  const result = uniqueTarget(to, anchor, proof);
  assert.deepEqual(result.anchor, anchored(to, linesTarget(to, 2, 4)));
  assert.deepEqual(savedNodes(to, [result.anchor]), [2, 3, 4]);
  assert.equal(uniqueTarget(from, anchored(from, wholeTarget(from, 2))), null, 'no blank-only evidence');
  assert.equal(uniqueTarget(page('3', 'one', ' ', 'three'), anchor, proof), null);
  const dup = page('3', 'one', '', 'three', 'one', '', 'three');
  assert.equal(uniqueTarget(dup, anchor, proof), null);
  assert.equal(uniqueTarget(dup, anchored(dup, linesTarget(dup, 1, 3))), null);
});

test('saved IDs only represent verified current anchors, including exact ranges', () => {
  const meta = parsed(metadata([node(1, 'e\u0301 first'), node(2, 'second'),
    node(3, 'example', { tag: 'figure', kind: 'figure', digest: 'a'.repeat(64) })]));
  const one = anchored(meta, wholeTarget(meta, 1));
  const two = anchored(meta, selectionTarget(meta, 2, 0, 3));
  const three = anchored(meta, wholeTarget(meta, 3));
  assert.deepEqual(savedNodes(meta, [one, one, two, three]), [1, 2, 3]);
  assert.deepEqual(savedNodes(meta, [wholeTarget(meta, 1), {...one, node: null}, {...one, edition: '1'},
    {...one, page: 'wrong.html'}, {...one, quote: 'first'}, {...two, start: 1}, {...two, context: 'changed'},
    {...three, digest: 'b'.repeat(64)}]), []);
  assert.deepEqual(savedNodes({...meta, available: false}, [one, two, three]), []);
  const text = parsed(metadata([line(1, 'first'), line(2, ''), line(3, 'third')], { page: 'text.txt' }));
  const range = anchored(text, linesTarget(text, 1, 3));
  assert.deepEqual(savedNodes(text, [range, anchored(text, wholeTarget(text, 2))]), [1, 2, 3]);
  assert.deepEqual(savedNodes(text, [{...range, quote: 'first\nthird'}, {...range, through: 2},
    {...range, node: 2}, {...range, through: 4}]), []);
});

// Record the shell's requests; actual pointer, keyboard and focus behavior in
// the opaque frame and notebook are covered by the browser smoke tests.
function harness(meta, { pathname = `/r/${TOKEN}/`, failMount = false, captureUnavailable = false,
    showUnavailable = false, fetch } = {}) {
  let focused, notebook, dismissals = 0, referencesHidden = 0;
  const adds = [], sessions = [], captures = [], marks = [], saves = [], shows = [], windowListeners = {};
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.listeners = {}; this.hidden = false; }
    append(...children) {
      for (const child of children) if (child instanceof Element) child.parent = this;
      this.children.push(...children);
    }
    remove() {
      this.parent.children = this.parent.children.filter(child => child !== this);
      this.parent = null;
      if (focused === this) focused = body; // Removing a focused iframe silently resets focus.
    }
    get firstElementChild() { return this.children.find(child => child instanceof Element); }
    setAttribute() {}
    addEventListener(kind, fn) { this.listeners[kind] = fn; }
    focus(options) {
      this.focusOptions = options;
      if (focused === this) return;
      const previous = focused;
      focused = this;
      previous?.listeners.blur?.();
    }
    click(isTrusted = true) {
      let prevented = false;
      if (this.tag === 'input') this.checked = !this.checked;
      this.listeners.click({ isTrusted, preventDefault() { prevented = true; } });
      if (prevented && this.tag === 'input') this.checked = !this.checked;
    }
  }
  const root = new Element('main');
  const controls = new Element('div');
  const body = new Element('body');
  body.append(root, controls);
  const read = new Element('iframe');
  read.src = `/b/${TOKEN}/${meta?.page}`;
  root.append(read);
  const document = {
    querySelector() { return meta && {value: JSON.stringify(meta)}; },
    getElementById(id) {
      return {'review-app': root, 'review-controls': controls, 'read-frame': read}[id];
    },
    get activeElement() { return focused; },
    body,
    hasFocus() { return true; },
    createElement(tag) { return new Element(tag); },
  };
  const window = {
    location: { pathname }, fetch,
    addEventListener(kind, fn) { windowListeners[kind] = fn; },
    DemiReviewChannel: { mount(params) {
      const session = {...params, frame: new Element('iframe'), destroyed: false,
        disconnect() {
          const hadFrameFocus = focused === this.frame;
          this.frame.remove();
          params.onState('unavailable', hadFrameFocus, '[PORT-CLOSE] Comment channel closed.');
        }};
      session.frame.src = params.url;
      params.host.append(session.frame);
      sessions.push(session);
      if (failMount) params.onState('unavailable', false, '[BOOT-FRAME] Could not open the comment frame.');
      return {
        show(...args) {
          shows.push({ session, args: JSON.parse(JSON.stringify(args)) });
          return !showUnavailable;
        },
        mark(id) { marks.push({ session, id }); return true; },
        clear() { marks.push({ session, id: null }); return true; },
        saved(ids) { saves.push({ session, ids: Array.from(ids) }); return true; },
        captureSelection(reply) {
          if (captureUnavailable) return false;
          captures.push(reply);
          return true;
        },
        destroy() {
          session.destroyed = true;
          params.onPick(1); // Even synchronous disposal callbacks are ignored.
        },
      };
    } },
    DemiNotebook: { mount(params, hooks) {
      notebook = hooks;
      assert.equal(params.notebook, NOTEBOOK);
      assert.equal(JSON.stringify(params).includes(TOKEN), false);
      return { button: new Element('button'), add(target, invoker) { adds.push({target, invoker}); },
        dismiss() { dismissals++; }, hideReferences() { referencesHidden++; } };
    } },
  };
  runInNewContext(src, { document, window });
  return { root, controls, read, sessions, captures, marks, saves, shows, adds, notebook, listeners: windowListeners,
    mode: controls.firstElementChild?.firstElementChild, comments: controls.children[1],
    selection: root.children[1], status: controls.children.at(-1),
    focus: () => focused, dismissals: () => dismissals, referencesHidden: () => referencesHidden };
}

test('read preview stays mounted until Comment mode binds and is restored after disabling it', () => {
  const meta = metadata([node(1, 'first'), node(2, 'second')]);
  const app = harness(meta);
  assert.equal(app.sessions.length, 0);
  assert.equal(app.read.hidden, false);
  assert.equal(app.mode.disabled, false);
  assert.equal(app.selection.hidden, true);
  app.mode.click(false);
  assert.equal(app.sessions.length, 0);
  assert.equal(app.mode.checked, false);

  app.mode.focus();
  app.mode.click();
  assert.equal(app.dismissals(), 1);
  const first = app.sessions.at(-1);
  assert.equal(first.page, `${NOTEBOOK}:entry`);
  assert.equal(first.nodeAt(1).text, 'first');
  assert.equal(first.nodeAt('1'), undefined);
  assert.equal(first.nodeAt(3), undefined);
  assert.equal(first.url, `/v/${TOKEN}/${meta.edition}/${meta.page}`);
  assert.equal(first.host.hidden, true);
  first.onPick(1);
  assert.deepEqual(app.adds, []);
  assert.equal(app.read.hidden, false);

  first.onState('ready');
  assert.equal(first.host.hidden, false);
  assert.equal(app.read.hidden, true);
  assert.equal(app.focus(), app.mode);
  first.onPick(12);
  assert.deepEqual(app.adds, []);
  first.onPick(2);
  assert.equal(app.adds.length, 1);
  assert.equal(app.adds[0].target.quote, 'second');
  assert.equal(app.adds[0].target.source, 'rendered');
  assert.equal(app.adds[0].invoker, first.frame);

  app.mode.click();
  assert.equal(first.destroyed, true);
  assert.equal(app.read.hidden, false);
  assert.equal(app.root.children.includes(first.host), false);
  app.mode.click();
  const second = app.sessions.at(-1);
  second.onState('ready');
  first.onState('unavailable', false, '[BOOT-EXTRA] Unexpected frame message after ready.');
  assert.equal(app.status.textContent, '', 'a stale diagnostic cannot replace a healthy session');
  first.onPick(1);
  assert.equal(app.adds.length, 1);
  assert.equal(app.read.hidden, true);
  second.onPick(1);
  assert.equal(app.adds[1].target.quote, 'first');
  app.listeners.pagehide();
  second.onPick(2);
  assert.equal(app.adds.length, 2);
  assert.equal(app.read.hidden, false);
});

test('absent review data, unavailable renditions, and disconnect leave passive preview', () => {
  const meta = metadata([node(1, 'first')]);
  for (const app of [harness(null), harness(meta, {pathname: `/a/${TOKEN}/`})]) {
    assert.equal(app.mode, undefined);
    assert.deepEqual(app.root.children, [app.read]);
    assert.equal(app.sessions.length, 0);
  }
  for (const noIndex of [metadata([], {available: false}), metadata([])]) {
    const app = harness(noIndex);
    assert.equal(app.mode.disabled, true);
    assert.equal(app.notebook.requestPick(), false);
    assert.equal(app.sessions.length, 0);
  }

  const immediate = harness(meta, {failMount: true});
  assert.equal(immediate.notebook.requestPick(), false);
  assert.equal(immediate.sessions.length, 1);
  assert.equal(immediate.mode.checked, false);
  assert.equal(immediate.mode.disabled, true);
  assert.equal(immediate.read.hidden, false);
  assert.equal(immediate.status.textContent,
    'Comment mode is unavailable. [BOOT-FRAME] Could not open the comment frame. Save or copy drafts before reloading.');

  const later = harness(meta);
  assert.equal(later.notebook.requestPick(), true);
  const session = later.sessions.at(-1);
  session.onState('ready');
  assert.equal(later.focus(), session.frame);
  session.disconnect();
  assert.match(later.status.textContent, /\[PORT-CLOSE\].*Save or copy drafts before reloading/);
  session.onPick(1);
  assert.equal(later.mode.checked, false);
  assert.equal(later.read.hidden, false);
  assert.equal(later.notebook.requestPick(), false);
  assert.deepEqual(later.adds, []);
});

test('requestPick does not steal focus after pending reattach focus is abandoned', () => {
  const app = harness(metadata([node(1, 'first')]));
  assert.equal(app.notebook.requestPick(), true);
  app.read.focus();
  const session = app.sessions.at(-1);
  session.onState('ready');
  assert.equal(app.focus(), app.read);
  assert.equal(app.notebook.requestPick(), true);
  assert.equal(app.focus(), session.frame);
});

test('an editor can mark the exact current anchor without requesting a pick or scroll', () => {
  const meta = metadata([node(1, 'Section'), node(2, 'Point', {parent: 1})]);
  const app = harness(meta);
  const anchor = { ...wholeTarget(meta, 2), page: meta.page, edition: meta.edition };
  assert.equal(app.notebook.markTarget(anchor), false);
  app.mode.click();
  const session = app.sessions.at(-1);
  assert.equal(app.notebook.markTarget(anchor), false);
  session.onState('ready');
  assert.equal(app.notebook.markTarget({ ...anchor, edition: '42' }), false);
  assert.equal(app.notebook.markTarget({ ...anchor, quote: 'Changed' }), false);
  assert.equal(app.notebook.markTarget(anchor), true);
  app.notebook.clearTarget();
  assert.deepEqual(app.marks, [{session, id: 2}, {session, id: null}]);
  assert.deepEqual(app.adds, []);
  session.disconnect();
  assert.equal(app.notebook.markTarget(anchor), false);
});

test('shell caches full saved sets and replays them to the current ready channel only', () => {
  const meta = metadata([node(1, 'first'), node(2, 'second')]);
  const app = harness(meta);
  const one = anchored(meta, wholeTarget(meta, 1));
  const two = anchored(meta, wholeTarget(meta, 2));
  app.notebook.savedChanged([one]);
  app.mode.click();
  const first = app.sessions[0];
  app.notebook.savedChanged([one, one, two]);
  assert.deepEqual(app.saves, []);
  first.onState('ready');
  assert.deepEqual(app.saves, [{session: first, ids: [1, 2]}]);
  app.notebook.savedChanged([two, {...one, edition: '1'}]);
  assert.deepEqual(app.saves.at(-1), {session: first, ids: [2]});
  app.mode.click();
  app.mode.click();
  const second = app.sessions[1];
  first.onState('ready');
  assert.equal(app.saves.length, 2);
  second.onState('ready');
  assert.deepEqual(app.saves.at(-1), {session: second, ids: [2]});
  app.notebook.savedChanged([]);
  assert.deepEqual(app.saves.at(-1), {session: second, ids: []});
  app.mode.click();
  app.mode.click();
  const third = app.sessions[2];
  third.onState('ready');
  assert.deepEqual(app.saves.at(-1), {session: third, ids: []});
  assert.deepEqual(app.adds, [], 'reporting saved nodes never opens an editor');
  assert.deepEqual(app.marks, [], 'saved nodes are separate from the active editor mark');
});

function referenceLease() {
  const controller = new AbortController();
  let closed = 0;
  const checks = [], errors = [];
  const current = () => !controller.signal.aborted;
  const lease = {
    signal: controller.signal,
    current,
    verify: () => new Promise(resolve => checks.push(resolve)),
    close() {
      assert.ok(current());
      closed++;
      controller.abort(); // The show it authorized survives its own dismissal.
      return true;
    },
    fail: error => errors.push(error),
  };
  return {lease, abort: () => controller.abort(), checks, errors, closed: () => closed};
}

test('Read reveals only after two current readonly checks and the exact edition binds', async () => {
  const meta = metadata([node(1, 'decoy'), node(2, 'before 🌿 after')]);
  const app = harness(meta);
  const requested = anchored(meta, selectionTarget(meta, 2, 7, 9));
  for (const stale of [{...requested, edition: '1'}, {...requested, page: 'wrong.html'},
    {...requested, start: 8}, {...requested, context: 'changed'}]) {
    assert.equal(app.notebook.showTarget(stale, referenceLease().lease), false);
  }
  const operation = referenceLease();
  assert.equal(app.notebook.canShowTarget(), true);
  assert.equal(app.notebook.showTarget(requested, operation.lease), true);
  assert.equal(app.sessions.length, 0);
  operation.checks[0](true);
  await nextTurn();
  const [session] = app.sessions;
  assert.equal(session.url, `/v/${TOKEN}/${meta.edition}/${meta.page}`);
  assert.equal(app.read.hidden, false);
  assert.equal(app.mode.checked ?? false, false);
  assert.equal(session.host.hidden, true);
  session.onState('ready');
  assert.equal(operation.checks.length, 2);
  assert.equal(app.shows.length, 0);
  assert.equal(app.read.hidden, false);
  assert.equal(operation.closed(), 0);
  session.onPick(2);
  operation.checks[1](true);
  await nextTurn();
  assert.equal(operation.closed(), 1);
  assert.equal(app.mode.checked, true);
  assert.equal(app.read.hidden, true);
  assert.equal(session.host.hidden, false);
  assert.deepEqual(app.shows, [{session, args: [2, {start: 7, end: 9}]}]);
  assert.equal(app.focus(), session.frame);
  assert.ok(session.frame.focusOptions.preventScroll);
  session.onPick(2);
  assert.deepEqual(app.adds, []);
  app.mode.focus();
  session.onShow({node: 1, visible: true});
  assert.equal(app.notebook.showTarget(requested, referenceLease().lease), false, 'wrong-node ACK is inert');
  session.onShow({node: 2, visible: true});
  assert.equal(app.focus(), app.mode, 'ACK never moves focus');
  assert.equal(app.status.textContent, '');
  assert.equal(app.read.hidden, true);
  assert.equal(app.shows.length, 1);
  assert.deepEqual(app.adds, []);
});

test('Read cancellation and failed second check leave the existing passive rendition untouched', async () => {
  const meta = metadata([node(1, 'first')]);
  for (const phase of ['before read', 'binding', 'second read']) {
    const app = harness(meta);
    const target = anchored(meta, wholeTarget(meta, 1));
    const opening = referenceLease();
    assert.equal(app.notebook.showTarget(target, opening.lease), true);
    if (phase === 'before read') {
      opening.abort();
      opening.checks[0](true);
      await nextTurn();
      assert.equal(app.sessions.length, 0);
    } else {
      opening.checks[0](true);
      await nextTurn();
      const [session] = app.sessions;
      if (phase === 'binding') opening.abort();
      session.onState('ready');
      if (phase === 'second read') opening.checks[1](false);
      await nextTurn();
      assert.equal(session.destroyed, true);
      session.onShow({node: 1, visible: true});
    }
    assert.equal(app.read.hidden, false);
    assert.equal(app.root.children.includes(app.read), true);
    assert.equal(app.shows.length, 0);
    assert.equal(opening.closed(), 0);
  }
});

test('Read-originated show failure restores Read and only restores focus held by the review frame', async () => {
  const meta = metadata([node(1, 'first')]);
  for (const failure of ['negative ACK', 'focus moved', 'rejected show', 'transport lost', 'transport lost after focus moved']) {
    const app = harness(meta, {showUnavailable: failure === 'rejected show'});
    const target = anchored(meta, wholeTarget(meta, 1));
    const operation = referenceLease();
    app.read.src += '#keep';
    assert.equal(app.notebook.showTarget(target, operation.lease), true);
    operation.checks[0](true);
    await nextTurn();
    const [session] = app.sessions;
    session.onState('ready');
    operation.checks[1](true);
    await nextTurn();
    assert.deepEqual(app.shows, [{session, args: [1]}]);
    const moved = failure.includes('focus moved');
    const disconnected = failure.startsWith('transport lost');
    // Use a control that remains visible and enabled after transport failure.
    if (moved) app.comments.focus();
    if (disconnected) session.disconnect();
    else session.onShow({node: 1, visible: false});
    assert.equal(app.read.hidden, false);
    assert.ok(app.read.src.endsWith('#keep'));
    assert.equal(app.mode.checked, false);
    assert.equal(session.destroyed, true);
    assert.match(app.status.textContent, /reference could not be shown/);
    if (moved) {
      assert.equal(app.focus(), app.comments);
      assert.equal(app.comments.focusOptions, undefined, 'not refocused by the shell');
    } else {
      assert.equal(app.focus(), app.comments);
      assert.ok(app.comments.focusOptions.preventScroll);
    }
    if (disconnected) {
      assert.match(app.status.textContent, /\[PORT-CLOSE\].*Save or copy drafts before reloading/);
      assert.equal(app.notebook.canShowTarget(), false);
      assert.equal(app.referencesHidden(), 1);
    }
  }
});

test('losing a sent reveal transport in existing Comment mode restores only lost frame focus', async () => {
  const meta = metadata([node(1, 'first')]);
  const target = anchored(meta, wholeTarget(meta, 1));
  for (const moved of [false, true]) {
    const app = harness(meta);
    app.mode.click();
    const [session] = app.sessions;
    session.onState('ready');
    const operation = referenceLease();
    assert.equal(app.notebook.showTarget(target, operation.lease), true);
    operation.checks[0](true);
    await nextTurn();
    assert.equal(app.focus(), session.frame);
    if (moved) app.comments.focus();
    session.disconnect();
    assert.equal(app.focus(), app.comments);
    if (moved) assert.equal(app.comments.focusOptions, undefined, 'leave existing focus alone');
    else assert.ok(app.comments.focusOptions.preventScroll);
    assert.equal(app.read.hidden, false);
    assert.equal(session.destroyed, true);
    assert.match(app.status.textContent, /reference could not be shown/);
    assert.equal(app.shows.length, 1);
  }
});

test('Comment mode reveals inclusive line spans, rejects stale ACK after mode swap, and does not replay', async () => {
  const meta = metadata([line(1, 'one'), line(2, ''), line(3, 'three')], {page: 'source.txt'});
  const app = harness(meta);
  const target = anchored(meta, linesTarget(meta, 1, 3));
  app.mode.click();
  const first = app.sessions[0];
  first.onState('ready');
  const abandoned = referenceLease();
  assert.equal(app.notebook.showTarget(target, abandoned.lease), true);
  app.mode.click();
  app.mode.click();
  const second = app.sessions[1];
  second.onState('ready');
  abandoned.checks[0](true);
  await nextTurn();
  assert.equal(abandoned.closed(), 0);
  assert.deepEqual(app.shows, []);
  const operation = referenceLease();
  assert.equal(app.notebook.showTarget(target, operation.lease), true);
  operation.checks[0](true);
  await nextTurn();
  assert.deepEqual(app.shows, [{session: second, args: [1, {through: 3}]}]);
  first.onShow({node: 1, visible: false});
  assert.equal(app.status.textContent, '');
  second.onShow({node: 1, visible: false});
  assert.match(app.status.textContent, /reference could not be shown/);
  assert.equal(app.read.hidden, true, 'failure did not discard the existing Comment mode session');
  assert.deepEqual(app.adds, []);
  app.mode.click();
  app.mode.click();
  app.sessions[2].onState('ready');
  assert.equal(app.shows.length, 1);
});

test('selection opens only from a trusted, current exact capture; changed and abandoned replies are inert', () => {
  const meta = metadata([node(1, 'e\u0301 selected'), node(2, 'changed')]);
  const app = harness(meta);
  app.mode.click();
  const session = app.sessions.at(-1);
  const range = { node: 1, start: 3, end: 11 };
  session.onState('ready');
  session.onSelection({node: 1, start: 0, end: 1}); // splits a grapheme
  assert.equal(app.selection.hidden, true);
  session.onSelection(range);
  assert.equal(app.selection.hidden, false);
  app.selection.click(false);
  assert.deepEqual(app.captures, []);
  assert.deepEqual(app.adds, []);

  app.selection.click();
  assert.equal(app.captures.length, 1);
  app.captures.at(-1)({node: 2, start: 0, end: 7});
  assert.deepEqual(app.adds, []);
  assert.match(app.status.textContent, /Selection changed/);

  session.onSelection(range);
  app.selection.click();
  session.onSelection(null);
  app.captures.at(-1)(range);
  assert.deepEqual(app.adds, []);
  assert.equal(app.selection.hidden, true);

  session.onSelection(range);
  app.selection.click();
  app.mode.focus();
  app.captures.at(-1)(range);
  assert.deepEqual(app.adds, []);

  app.selection.click();
  app.captures.at(-1)(range);
  assert.equal(app.adds.length, 1);
  assert.equal(app.adds[0].target.quote, 'selected');
  assert.equal(app.adds[0].target.context, 'e\u0301 selected');
  assert.equal(app.adds[0].invoker, session.frame);
  assert.equal(app.selection.hidden, true);

  session.onSelection(range);
  app.selection.click();
  app.mode.click();
  app.mode.click();
  app.sessions.at(-1).onState('ready');
  app.captures.at(-1)(range);
  assert.equal(app.adds.length, 1);

  const refused = harness(meta, {captureUnavailable: true});
  refused.mode.click();
  refused.sessions[0].onState('ready');
  refused.sessions[0].onSelection(range);
  refused.selection.click();
  assert.deepEqual(refused.adds, []);
  assert.equal(refused.selection.hidden, true);
  assert.match(refused.status.textContent, /Selection changed/);
});

test('only the shell builds the exact same-origin feedback endpoint', async () => {
  const requests = [];
  const app = harness(metadata([node(1, 'review')]), {fetch(url, init) { requests.push({url, init}); }});
  assert.equal(requests.length, 0);
  const comments = '{"notes":[]}';
  const revision = '{"notes":[],"revision":true}';
  await app.notebook.submit(comments);
  await app.notebook.submit(revision);
  const base = {
    url: `/feedback/${TOKEN}/9007199254740993`,
    init: {method: 'POST', mode: 'same-origin', credentials: 'omit', redirect: 'error', referrerPolicy: 'origin',
      headers: {'Content-Type': 'application/json'}, body: comments},
  };
  const receipt = 'r'.repeat(32);
  await app.notebook.submit(revision, {retry: `${receipt}:0`});
  await app.notebook.submit(revision, {receipt});
  assert.throws(() => app.notebook.submit(revision, {retry: `${receipt}:0`, receipt}), /separate actions/);
  assert.deepEqual(JSON.parse(JSON.stringify(requests)), [base,
    {...base, init: {...base.init, body: revision}},
    {url: `${base.url}/retry`, init: {...base.init, body: revision, headers: {...base.init.headers, 'X-Demi-Feedback-Retry': `${receipt}:0`}}},
    {url: `${base.url}/receipt`, init: {...base.init, body: revision, headers: {...base.init.headers, 'X-Demi-Feedback-Receipt': receipt}}},
  ]);
});
