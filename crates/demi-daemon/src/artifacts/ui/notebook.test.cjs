const assert = require('node:assert/strict');
const {readFileSync} = require('node:fs');
const {join} = require('node:path');
const {setImmediate: nextTurn} = require('node:timers/promises');
const {runInNewContext} = require('node:vm');
const test = require('node:test');
const {uniqueTarget, wholeTarget, resolveTarget} = require('./shell.js');

const SCRIPT = readFileSync(join(__dirname, 'notebook.js'), 'utf8');
const NOTEBOOK = `N_${'n'.repeat(32)}`;
const edition = {v: 1, notebook: NOTEBOOK, creator: 'creator', key: 'guide',
  title: 'Field guide', page: 'guide.html', edition: '1', available: true};
const paragraph = {node: 1, kind: 'paragraph', label: 'Paragraph 1', quote: 'after dusk', source: 'outline'};
const whole = node => ({...paragraph, node, label: `Paragraph ${node}`});
const tick = async () => {
  // Drain fake-database opens and the serialized get/commit queue for two tabs.
  for (let i = 0; i < 6; i++) await nextTurn();
};

// Minimal offline doubles. A get/put/commit holds a per-store queue; forced
// failure aborts after staging the put. No harness, browser, disk or clipboard.
function storage() {
  const result = {rows: new Map(), created: false, writes: 0, refuse: false, modes: []};
  let waiting = [];
  const db = {
    close() {},
    createObjectStore() { result.created = true; },
    transaction(_store, mode) {
      result.modes.push(mode);
      let requested, pending, aborted = false;
      const tx = {
        objectStore: () => ({
          get(key) { requested = {key}; return requested; },
          put(value) { pending = structuredClone(value); },
        }),
        abort() { aborted = true; },
      };
      waiting.push(() => {
        requested.result = structuredClone(result.rows.get(requested.key));
        requested.onsuccess();
        if (!aborted && pending && result.refuse) {
          tx.error = new DOMException('test quota', 'QuotaExceededError');
          aborted = true;
        }
        if (aborted) tx.onabort();
        else {
          if (pending) { result.rows.set(pending.notebook, pending); result.writes++; }
          tx.oncomplete();
        }
        waiting.shift();
        if (waiting.length) setImmediate(waiting[0]);
      });
      if (waiting.length === 1) setImmediate(waiting[0]);
      return tx;
    },
  };
  result.open = () => {
    const req = {result: db};
    setImmediate(() => {
      if (!result.created) {
        let aborted = false;
        req.transaction = {abort() { aborted = true; }};
        req.onupgradeneeded();
        if (aborted) { req.onerror(); return; }
      }
      req.onsuccess();
    });
    return req;
  };
  return result;
}

function events() {
  const listeners = new Map();
  return {
    addEventListener(type, listener) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(listener);
    },
    removeEventListener(type, listener) { listeners.get(type)?.delete(listener); },
    emit(type, fields = {}) {
      const e = {type, isTrusted: true, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; },
        stopPropagation() { this.stopped = true; }, ...fields};
      for (const listener of listeners.get(type) || []) listener(e);
      return e;
    },
  };
}

function shell(indexedDB, meta = edition, anchor = paragraph, options = {}) {
  const copies = [], marks = [], saved = [], reveals = [];
  let legacyCalls = 0, pickCalls = 0, inClick = false, pointerHit;
  const document = events();
  function element(tag) {
    return Object.assign({
      tag, tagName: tag.toUpperCase(), textContent: '', value: '', children: [],
      hidden: false, disabled: false, inert: false, attrs: {},
      get isConnected() { return this === document.body || Boolean(this.parent?.isConnected); },
      append(...nodes) { for (const n of nodes) { n.parent = this; this.children.push(n); } },
      replaceChildren(...nodes) { for (const n of this.children) n.parent = null; this.children = []; this.append(...nodes); },
      setAttribute(name, value) { this.attrs[name] = value; },
      remove() { this.parent.children.splice(this.parent.children.indexOf(this), 1); this.parent = null; },
      replaceWith(n) {
        this.parent.children[this.parent.children.indexOf(this)] = n;
        n.parent = this.parent;
        this.parent = null;
      },
      focus(opts) {
        if (this.parent?.inert || document.activeElement === this) return;
        const old = document.activeElement;
        document.activeElement = this;
        this.focusOpts = opts;
        old?.emit('blur');
      },
      select() { this.selected = true; },
    }, events());
  }
  document.body = element('body');
  document.createElement = element;
  document.hasFocus = () => true;
  document.getElementById = id => descendants(document.body).find(n => n.id === id);
  document.elementFromPoint = () => pointerHit;
  document.execCommand = (command) => {
    if (!window.isSecureContext) assert.ok(inClick, 'plain HTTP copy must run in the trusted click stack');
    assert.equal(command, 'copy');
    assert.equal(document.activeElement.className, 'notebook-copy-buffer');
    assert.ok(document.activeElement.selected);
    legacyCalls++;
    if (options.legacyThrows) throw new Error('clipboard unavailable');
    if (options.legacyResult === true) copies.push(document.activeElement.value);
    return options.legacyResult;
  };
  const window = Object.assign(events(), {
    location: {pathname: `/r/${'s'.repeat(32)}/`}, indexedDB,
    isSecureContext: options.secure ?? true,
    navigator: {clipboard: {async writeText(text) {
      if (options.clipboardRefused) throw new Error('clipboard denied');
      copies.push(text);
    }}},
  });
  runInNewContext(SCRIPT, {window, document, AbortController, TextEncoder});
  const notes = window.DemiNotebook.mount(meta, {
    submit: options.submit,
    uniqueTarget: meta.nodes && ((anchor, proof) => uniqueTarget(meta, anchor, proof)),
    validateTarget: meta.nodes ? target => Boolean(resolveTarget(meta, target)) : target => meta.available && target.edition === meta.edition && target.page === meta.page &&
      [anchor, ...(options.targets ?? [])].some(a =>
        ['node', 'kind', 'label', 'quote', 'context', 'start', 'end', 'from', 'through', 'digest']
          .every(k => target[k] === a[k])),
    requestPick() { pickCalls++; assert.equal(dialog(), undefined); return options.pickAvailable; },
    markTarget(a) { marks.push(a.node); return true; },
    clearTarget() { marks.push(null); },
    savedChanged(anchors) { saved.push(Array.from(anchors, a => a.node)); },
    canShowTarget() { return Boolean(options.canShow); },
    showTarget(target, lease) { reveals.push({target, lease}); return true; },
  });
  const root = element('main');
  root.id = 'review-app';
  const mode = element('input');
  mode.id = 'comment-mode';
  const add = element('iframe');
  root.append(add);
  document.body.append(notes.button, mode, root);
  const dialog = () => document.getElementById('demi-notebook');
  const visible = (node) => Boolean(node && !node.hidden && (!node.parent || visible(node.parent)));
  const text = () => descendants(document.body).filter(visible).map(n => n.textContent).join('\n');
  const node = cls => descendants(dialog()).find(n => n.className === cls);
  const findButton = label => descendants(dialog()).find(n => n.tag === 'button' &&
    (n.attrs['aria-label'] || n.textContent) === label && visible(n));
  const textareas = () => descendants(dialog()).filter(n => n.tag === 'textarea');
  const labels = () => descendants(dialog()).filter(n => n.tag === 'button' && visible(n))
    .map(n => n.attrs['aria-label'] || n.textContent);
  const backdrop = () => descendants(document.body).find(n => n.className === 'notebook-backdrop');
  const deliverClick = (target, fields) => {
    inClick = true;
    try {
      const event = {target, detail: 0, ...fields};
      if (dialog() && descendants(dialog()).includes(target) && dialog().emit('click', event).stopped) return;
      return target.emit('click', event);
    }
    finally { inClick = false; }
  };
  const click = (label, fields) => {
    const b = findButton(label);
    assert.ok(b, `button ${label} exists; current contents: ${text()}`);
    assert.ok(!b.disabled, `button ${label} enabled`);
    return deliverClick(b, fields);
  };
  const pointer = (type, target, {hit = target, ...fields} = {}) => {
    pointerHit = hit;
    // A touch can keep its original target through implicit capture when the hit changes.
    const event = {target, button: 0, isPrimary: true,
      pointerId: 1, pointerType: 'mouse', clientX: 12, clientY: 24, ...fields};
    if (dialog() && descendants(dialog()).includes(target)) dialog().emit(type, event);
    return target.emit(type, event);
  };
  const tap = (target, fields) => {
    pointer('pointerdown', target, fields);
    pointer('pointerup', target, fields);
    return deliverClick(target, {detail: 1});
  };
  const type = value => {
    const field = node('notebook-editor');
    field.value = value;
    field.emit('input');
  };
  async function save(request) {
    notes.add(anchor, add);
    type(request);
    click('Save');
    await tick();
  }
  async function copyReport() {
    click('Copy all');
    await tick();
    return copies.at(-1);
  }
  return {notes, root, add, mode, dialog, click, text, type, save, node, window, document, copies, marks, saved, reveals,
    findButton, textareas, copyReport, labels, backdrop, deliverClick, pointer, tap,
    open: () => deliverClick(notes.button),
    outside: () => tap(backdrop()),
    legacyCalls: () => legacyCalls,
    pickCalls: () => pickCalls};
}

function descendants(node) { return node.children.flatMap(n => [n, ...descendants(n)]); }

test('one nonmodal popover; Escape and outside restore focus without losing or retargeting the draft', async () => {
  const db = storage();
  const other = whole(2);
  const s = shell(db, edition, paragraph, {targets: [other]});
  await tick();
  s.notes.button.emit('click', {isTrusted: false});
  assert.equal(s.dialog(), undefined);
  s.notes.add(paragraph, s.add);
  assert.equal(s.dialog().attrs.role, 'dialog');
  assert.equal(s.dialog().attrs['aria-modal'], undefined);
  assert.ok(s.root.inert);
  assert.equal(s.document.activeElement, s.node('notebook-editor'));
  s.type('draft with\n\nblank line');
  s.notes.add(other, s.add);
  assert.match(s.text(), /Paragraph 1/);
  const e = s.document.emit('keydown', {key: 'Escape'});
  assert.ok(e.defaultPrevented);
  assert.equal(s.dialog(), undefined);
  assert.equal(s.root.inert, false);
  assert.equal(s.document.activeElement, s.add);
  assert.equal(db.created, false);
  assert.ok(s.window.emit('beforeunload').defaultPrevented);

  s.notes.add(other, s.add);
  assert.match(s.text(), /Resume this draft before choosing another target/);
  assert.match(s.text(), /Paragraph 1/);
  assert.equal(s.node('notebook-editor').value, 'draft with\n\nblank line');
  s.outside();
  assert.equal(s.document.activeElement, s.add);
  s.open();
  assert.match(await s.copyReport(), /Unsaved draft.*Paragraph 1/);
  s.click('Resume draft');
  s.click('Save', {isTrusted: false});
  assert.equal(db.writes, 0);
  s.click('Save');
  await tick();
  assert.equal(s.dialog(), undefined);
  assert.equal(s.document.activeElement, s.notes.button);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].anchor.node, 1);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'draft with\n\nblank line');
  assert.ok(!s.window.emit('beforeunload').defaultPrevented);
});

test('trusted compatibility clicks from an earlier frame tap cannot operate the new editor', async () => {
  const s = shell(storage());
  await tick();
  s.notes.add(paragraph, s.add);
  const editor = s.dialog();
  const field = s.node('notebook-editor');
  s.type('keep this draft');
  // The confirming contact happened in the frame, not on this new backdrop or button.
  assert.ok(s.backdrop().emit('mousedown').defaultPrevented, 'compatibility mousedown must not blur the editor');
  assert.ok(editor.emit('mousedown', {target: s.findButton('Cancel')}).defaultPrevented);
  s.deliverClick(s.backdrop(), {detail: 1});
  assert.ok(s.dialog() === editor, 'orphaned pointer click cannot dismiss the backdrop');
  s.deliverClick(s.backdrop(), {detail: 0});
  assert.ok(s.dialog() === editor, 'the non-interactive backdrop needs a fresh pointer press even at detail zero');
  s.click('Cancel', {detail: 2});
  assert.ok(s.dialog() === editor, 'orphaned pointer click cannot run Cancel');
  assert.equal(s.document.activeElement, field);
  assert.equal(field.value, 'keep this draft');

  s.tap(s.backdrop(), {pointerType: 'touch'});
  assert.equal(s.dialog(), undefined);
  assert.equal(s.document.activeElement, s.add);
  s.tap(s.notes.button);
  s.click('Resume draft'); // Trusted keyboard/assistive activation has detail zero.
  assert.equal(s.node('notebook-editor').value, 'keep this draft');
  s.click('Cancel');
  assert.doesNotMatch(s.text(), /Resume draft/);
});

test('tap-away needs a fresh primary press and release on the backdrop, not a swipe or cancellation', async () => {
  const s = shell(storage());
  await tick();
  s.notes.add(paragraph, s.add);
  const backdrop = s.backdrop();
  const editor = s.dialog();
  const pointer = (type, fields = {}, target = backdrop) => s.pointer(type, target, {pointerType: 'touch', ...fields});
  for (const [reason, attempt] of [
    ['no down on this backdrop', () => pointer('pointerup')],
    ['not released', () => pointer('pointerdown')],
    ['synthetic down', () => { pointer('pointerdown', {isTrusted: false}); pointer('pointerup'); }],
    ['nonprimary down', () => { pointer('pointerdown', {isPrimary: false}); pointer('pointerup'); }],
    ['not the left button', () => { pointer('pointerdown', {button: 2}); pointer('pointerup'); }],
    ['down in the editor', () => { pointer('pointerdown', {}, editor); pointer('pointerup'); }],
    ['released over the popup under implicit capture', () => {
      pointer('pointerdown');
      pointer('pointerup', {hit: editor});
    }],
    ['released by another pointer', () => { pointer('pointerdown'); pointer('pointerup', {pointerId: 2}); }],
    ['release too far away', () => { pointer('pointerdown'); pointer('pointerup', {clientX: 50}); }],
    ['swipe away and back', () => { pointer('pointerdown'); pointer('pointermove', {clientX: 50}); pointer('pointerup'); }],
    ['pointer canceled', () => { pointer('pointerdown'); pointer('pointercancel'); pointer('pointerup'); }],
  ]) {
    attempt();
    s.deliverClick(backdrop, {detail: 1});
    assert.ok(s.dialog() === editor, reason);
  }
  pointer('pointerdown');
  pointer('pointerup', {clientX: 14});
  pointer('lostpointercapture');
  s.deliverClick(backdrop, {isTrusted: false, detail: 1});
  assert.equal(s.dialog(), editor);
  s.deliverClick(backdrop, {detail: 1});
  assert.equal(s.dialog(), undefined);
});

test('an untouched editor can be dismissed and a different target picked', async () => {
  const db = storage();
  const other = whole(2);
  const s = shell(db, edition, paragraph, {targets: [other]});
  s.notes.add(paragraph, s.add);
  s.add.remove();
  s.outside();
  assert.equal(s.document.activeElement, s.mode, 'frame gone: focus falls back to Comment mode');
  s.notes.add(other, s.mode);
  assert.match(s.text(), /Paragraph 2/);
  s.type('new pick');
  s.click('Save');
  await tick();
  assert.equal(db.rows.get(NOTEBOOK).notes[0].anchor.node, 2);
});

test('Add has only Save and Cancel; Cancel dismisses and clears the editor mark without a write', async () => {
  const db = storage();
  const s = shell(db);
  await tick();
  s.notes.add(paragraph, s.add);
  s.type('Keep me on the leaf');
  assert.match(s.text(), /Paragraph 1/);
  assert.deepEqual(s.labels(), ['Cancel', 'Save']);
  assert.equal(s.findButton('Save').className, 'notebook-primary');
  assert.doesNotMatch(s.text(), /^Comment$/m);
  assert.equal(s.textareas().length, 1);
  assert.equal(s.node('notebook-editor').attrs['aria-label'], 'Comment');
  s.click('Cancel');
  assert.equal(s.dialog(), undefined);
  assert.deepEqual(s.marks, [1, null]);
  s.open();
  assert.equal(s.findButton('Resume draft'), undefined);
  assert.equal(db.writes, 0);
});

test('only trusted, unconsumed Meta+Enter saves the current add or edit once', async () => {
  const db = storage();
  const s = shell(db);
  s.notes.add(paragraph, s.add);
  s.type('two\nlines');
  const field = s.node('notebook-editor');
  const save = s.findButton('Save');
  assert.equal(save.attrs['aria-keyshortcuts'], 'Meta+Enter');
  const chord = {key: 'Enter', metaKey: true};
  for (const fields of [{metaKey: false}, {metaKey: false, ctrlKey: true}, {key: 'a'},
    {ctrlKey: true}, {shiftKey: true}, {altKey: true}, {repeat: true}, {isComposing: true},
    {isTrusted: false}, {defaultPrevented: true}]) {
    const event = field.emit('keydown', {...chord, ...fields});
    assert.equal(event.defaultPrevented, Boolean(fields.defaultPrevented));
  }
  save.disabled = true;
  assert.ok(!field.emit('keydown', chord).defaultPrevented);
  save.disabled = false;
  assert.ok(field.emit('keydown', chord).defaultPrevented);
  assert.ok(!field.emit('keydown', chord).defaultPrevented, 'busy');
  await tick();
  assert.equal(s.dialog(), undefined);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'two\nlines');

  s.open();
  s.click('Edit #1');
  s.type('edited');
  assert.ok(!field.emit('keydown', chord).defaultPrevented, 'old editor');
  assert.ok(s.node('notebook-editor').emit('keydown', chord).defaultPrevented);
  await tick();
  assert.equal(db.writes, 2);
  assert.deepEqual(db.rows.get(NOTEBOOK).notes.map(n => n.request), ['edited']);
  assert.match(s.text(), /Comment saved/);
});

test('edits and clear update committed records only and keep numbering across reload', async () => {
  const db = storage();
  const s = shell(db);
  s.open();
  await tick();
  assert.match(s.text(), /No comments yet/);
  assert.equal(db.created, false, 'reading an empty notebook does not create storage');
  s.outside();
  await s.save('first');
  const reopened = shell(db);
  reopened.open();
  await tick();
  reopened.click('Edit #1');
  reopened.type('edited');
  reopened.outside();
  reopened.open();
  assert.match(await reopened.copyReport(), /Unsaved edit of #1.*\n[\s\S]*edited/);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'first');
  assert.doesNotMatch(reopened.text(), /Clear comments/);
  reopened.click('Resume draft');
  reopened.click('Save');
  await tick();
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'edited');
  const marksBeforeClear = reopened.marks.slice();
  reopened.click('Clear comments');
  assert.equal(reopened.document.getElementById('demi-notebook-heading').textContent, 'Are you sure?');
  assert.deepEqual(reopened.labels(), ['Cancel', 'Yes']);
  assert.equal(reopened.findButton('Yes').className, 'notebook-primary');
  assert.equal(reopened.document.activeElement.textContent, 'Cancel');
  reopened.click('Cancel');
  assert.doesNotMatch(reopened.text(), /Are you sure\?/);
  assert.equal(reopened.document.activeElement.textContent, 'Clear comments');
  assert.deepEqual(reopened.marks, marksBeforeClear, 'Cancel does not clear the active mark');
  reopened.click('Clear comments');
  reopened.outside();
  reopened.open();
  assert.doesNotMatch(reopened.text(), /Are you sure\?/);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].number, 1);
  reopened.click('Clear comments');
  reopened.click('Yes');
  await tick();
  assert.deepEqual(db.rows.get(NOTEBOOK).notes, []);
  assert.deepEqual(reopened.saved, [[1], [1], []]);
  assert.deepEqual(reopened.marks, [...marksBeforeClear, null], 'Clear also clears the active mark');
  reopened.outside();
  await reopened.save('second');
  assert.equal(db.rows.get(NOTEBOOK).notes[0].number, 2);
  const recreated = shell(db, {...edition, notebook: `N_${'x'.repeat(32)}`});
  await tick();
  recreated.open();
  assert.match(recreated.text(), /No comments yet/);
});

test('Delete exists only in Edit, confirms exactly one number, preserves drafts on dismissal and reports committed marks', async () => {
  const db = storage();
  const other = whole(2);
  const s = shell(db, edition, paragraph, {targets: [other]});
  await s.save('first');
  s.notes.add(other, s.add);
  s.type('second');
  s.click('Save');
  await tick();
  s.open();
  const pencil = s.findButton('Edit #1');
  assert.equal(pencil.parent.className, 'notebook-row');
  assert.deepEqual(pencil.parent.children.map(n => n.textContent), ['✎', '#1', 'Paragraph 1']);
  assert.equal(s.findButton('Delete'), undefined);
  s.click('Edit #2');
  assert.deepEqual(s.labels(), ['Delete', 'Cancel', 'Save']);
  s.type('second, unsaved');
  s.click('Delete');
  assert.match(s.text(), /Delete comment #2\?/);
  assert.match(s.text(), /Unsaved edits.*discarded/);
  assert.deepEqual(s.labels(), ['Cancel', 'Yes']);
  assert.equal(s.findButton('Yes').className, 'notebook-primary');
  assert.equal(s.document.activeElement.textContent, 'Cancel');
  assert.equal(s.textareas().length, 0);
  s.click('Cancel');
  assert.equal(s.node('notebook-editor').value, 'second, unsaved');
  s.click('Delete');
  s.document.emit('keydown', {key: 'Escape'});
  s.open();
  assert.deepEqual(s.labels(), ['Copy all', 'Resume draft', 'Cancel']);
  s.click('Resume draft');
  assert.equal(s.node('notebook-editor').value, 'second, unsaved');
  assert.equal(db.writes, 2);
  s.click('Delete');
  s.click('Yes', {isTrusted: false});
  assert.equal(db.writes, 2);
  s.click('Yes');
  assert.deepEqual(s.saved, [[], [1], [1, 2]], 'not reported before the storage commit');
  await tick();
  const {next, revision, notes} = db.rows.get(NOTEBOOK);
  assert.deepEqual(notes.map(n => n.number), [1]);
  assert.deepEqual(notes.map(n => n.request), ['first']);
  assert.equal(next, 3);
  assert.equal(revision, 3);
  assert.deepEqual(s.saved, [[], [1], [1, 2], [1]]);
  assert.equal(s.marks.at(-1), null, 'confirmed delete clears its editor mark');
  s.click('Edit #1');
  s.click('Delete');
  s.click('Yes');
  await tick();
  assert.deepEqual(s.saved.at(-1), []);
  assert.equal(s.marks.at(-1), null);
  assert.match(s.text(), /No comments yet/);
});

test('stale delete does not remove a newer revision or lose its draft', async () => {
  const db = storage();
  const first = shell(db);
  await first.save('original');
  const stale = shell(db);
  first.open();
  stale.open();
  await tick();
  stale.click('Edit #1');
  stale.type('do not silently lose this draft');
  stale.click('Delete');
  first.click('Edit #1');
  first.type('newer revision');
  first.click('Save');
  await tick();
  stale.click('Yes');
  await tick();
  assert.match(stale.text(), /changed in another tab/);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'newer revision');
  assert.deepEqual(stale.saved, [[1]]);
  stale.click('Cancel');
  assert.equal(stale.node('notebook-editor').value, 'do not silently lose this draft');
});

test('Clear preserves an unrelated unsaved add draft', async () => {
  const db = storage();
  const other = whole(2);
  const s = shell(db, edition, paragraph, {targets: [other]});
  await s.save('first');
  s.notes.add(other, s.add);
  s.type('unrelated draft');
  s.outside();
  s.open();
  s.click('Clear comments');
  assert.deepEqual(s.labels(), ['Cancel', 'Yes']);
  s.click('Cancel');
  s.click('Clear comments');
  s.click('Yes');
  await tick();
  assert.deepEqual(s.saved.at(-1), []);
  assert.equal(db.rows.get(NOTEBOOK).notes.length, 0);
  assert.match(await s.copyReport(), /Unsaved draft.*Paragraph 2[\s\S]*unrelated draft/);
  s.click('Resume draft');
  assert.equal(s.node('notebook-editor').value, 'unrelated draft');
  s.outside();
  s.open();
  s.click('Cancel');
  assert.match(s.text(), /No comments yet/);
  assert.ok(!s.window.emit('beforeunload').defaultPrevented);
});

test('earlier edition never guesses; explicit reattachment retains the earliest quotation and number', async () => {
  const db = storage();
  const old = shell(db);
  await old.save('Clarify the time.');
  const moved = {...whole(4), quote: 'after dusk (updated)', source: 'rendered'};
  const next = shell(db, {...edition, edition: '2'}, moved);
  next.open();
  await tick();
  assert.match(next.text(), /From an earlier version/);
  next.click('Edit #1');
  assert.deepEqual(next.marks, [], 'no highlighting for old anchors');
  next.click('Cancel');
  next.click('Reattach #1…');
  assert.equal(next.pickCalls(), 1);
  assert.equal(next.dialog(), undefined);
  next.notes.add(moved, next.add);
  assert.match(next.text(), /Saved target[\s\S]*after dusk\nNew target[\s\S]*after dusk \(updated\)/);
  assert.equal(db.writes, 1);
  next.outside();
  next.open();
  next.click('Review new target');
  next.click('Keep saved target');
  assert.equal(db.writes, 1);
  next.click('Reattach #1…');
  next.notes.add(moved, next.add);
  next.click('Reattach #1');
  await tick();
  const note = db.rows.get(NOTEBOOK).notes[0];
  assert.equal(note.original.edition, '1');
  assert.equal(note.original.quote, 'after dusk');
  assert.equal(note.anchor.edition, '2');
  assert.equal(note.anchor.node, 4);
  assert.equal(note.number, 1);
  assert.match(await next.copyReport(), /Quote:\nafter dusk \(updated\)\n/);
  assert.deepEqual(next.saved, [[1], [4]]);
  assert.equal(next.marks.at(-1), null, 'committed reattachment leaves only its saved mark');
  const unavailable = shell(db, {...edition, available: false});
  unavailable.open();
  await tick();
  assert.match(unavailable.text(), /From a newer version/);
  assert.doesNotMatch(unavailable.text(), /Reattach #1…/);
});

test('cannot overwrite data on cross-tab conflict, quota refusal or unsupported schema; draft is selectable', async () => {
  const db = storage();
  const first = shell(db), second = shell(db);
  await tick();
  await Promise.all([first.save('committed'), second.save('stale tab comment')]);
  assert.equal(db.writes, 1);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].request, 'committed');
  assert.match(second.text(), /changed in another tab/);
  second.outside();
  second.open();
  const stale = await second.copyReport();
  assert.match(stale, /Unsaved draft[\s\S]*stale tab comment/);
  assert.doesNotMatch(stale, /#1 —/);
  assert.deepEqual(second.saved, [[]]);

  const quota = shell(db);
  db.refuse = true;
  await quota.save('not committed');
  assert.equal(db.writes, 1);
  assert.match(quota.text(), /Copy your draft before closing this tab/);
  quota.outside();
  quota.open();
  assert.match(await quota.copyReport(), /committed[\s\S]*Unsaved draft[\s\S]*not committed/);
  assert.deepEqual(quota.saved, [[1]]);

  db.rows.set(NOTEBOOK, {notebook: NOTEBOOK, v: 99, undecodable: true});
  const unreadable = shell(db);
  await unreadable.save('draft after failure');
  assert.equal(db.writes, 1);
  assert.equal(db.rows.get(NOTEBOOK).v, 99);
  assert.match(unreadable.text(), /Existing data was not overwritten/);
});

test('v1 detached/redacted anchors remain readable and editable under the unchanged notebook identity', async () => {
  const db = storage();
  db.created = true;
  db.rows.set(NOTEBOOK, {
    v: 1, notebook: NOTEBOOK, creator: edition.creator, key: edition.key, next: 7, revision: 4,
    notes: [{number: 5, anchor: {...paragraph, node: null, page: '[private link omitted]',
      quote: '[private link omitted]', edition: '1'}, request: 'old record'}],
  });
  const s = shell(db);
  s.open();
  await tick();
  assert.match(s.text(), /No verified target/);
  s.click('Edit #5');
  s.type('edited without rewriting legacy anchor');
  s.click('Save');
  await tick();
  const value = db.rows.get(NOTEBOOK);
  assert.equal(value.revision, 5);
  assert.equal(value.next, 7);
  assert.equal(value.notes[0].number, 5);
  assert.equal(value.notes[0].anchor.quote, '[private link omitted]');
  assert.equal(value.notes[0].request, 'edited without rewriting legacy anchor');
});

test('Copy all is in the header; exact export keeps links, markup, blank lines, spacing and Unicode', async () => {
  const db = storage();
  const excerpt = '  did you see https://example.invalid?\n\n>Yes. 🌿 ';
  const request = '  # Heading\n> [x](https://example.test/)\n<code>@example</code>\n\nleave whitespace  ';
  const target = {...paragraph, quote: excerpt};
  const s = shell(db, edition, target);
  await s.save(request);
  s.open();
  assert.equal(s.findButton('Copy all').parent.className, 'notebook-header');
  assert.equal(s.textareas().length, 0);
  assert.doesNotMatch(s.text(), /Copy preview/);
  s.click('Copy all', {isTrusted: false});
  assert.deepEqual(s.copies, []);
  const exact = await s.copyReport();
  assert.equal(exact, `Comments on Field guide\nCreator: creator | Key: guide\n\n#1 — Paragraph 1\nQuote:\n${excerpt}\nComment:\n${request}\n`);
  assert.ok(!exact.includes(s.window.location.pathname));
  assert.equal(s.textareas().length, 0);
  assert.match(s.text(), /Copied\./);
  assert.equal(s.legacyCalls(), 0);
});

test('nonsecure clipboard fallback runs synchronously and only boolean true counts as success', async () => {
  const db = storage();
  const first = shell(db);
  await first.save('manual-transfer only');
  first.open();
  const exact = await first.copyReport();
  for (const [opts, success] of [[{legacyResult: true}, true], [{legacyResult: false}, false],
    [{legacyResult: 1}, false], [{legacyThrows: true}, false]]) {
    const s = shell(db, edition, paragraph, {secure: false, ...opts});
    s.open();
    await tick();
    s.tap(s.findButton('Copy all'));
    assert.equal(s.legacyCalls(), 1, 'ran before returning from the click');
    assert.deepEqual(s.copies, success ? [exact] : []);
    assert.equal(s.textareas().length, success ? 0 : 1);
    if (success) assert.match(s.text(), /Copied\./);
    else {
      assert.match(s.text(), /Not copied\. Copy the selected text manually/);
      assert.ok(s.node('notebook-report').selected);
      assert.ok(s.node('notebook-report').readOnly);
      assert.equal(s.node('notebook-report').value, exact);
      assert.equal(s.document.activeElement, s.node('notebook-report'));
    }
  }
  for (const legacyResult of [true, false]) {
    const denied = shell(db, edition, paragraph, {clipboardRefused: true, legacyResult});
    denied.open();
    await tick();
    denied.click('Copy all');
    await tick();
    assert.equal(denied.legacyCalls(), 1, 'the browser decides whether legacy copy is still permitted');
    assert.deepEqual(denied.copies, legacyResult ? [exact] : []);
    assert.equal(denied.textareas().length, legacyResult ? 0 : 1);
    assert.match(denied.text(), legacyResult ? /Copied\./ : /Not copied/);
    if (!legacyResult) assert.ok(denied.node('notebook-report').selected);
  }
  const dismissed = shell(db, edition, paragraph, {clipboardRefused: true, legacyResult: true});
  dismissed.open();
  await tick();
  dismissed.click('Copy all');
  dismissed.outside();
  await tick();
  assert.equal(dismissed.legacyCalls(), 0, 'never select text from a list that closed during native copy');
});

const showFirst = 'Show reference for #1: Paragraph 1';

test('saved request is a literal multiline quotation; native reference occupies the separate target slot', async () => {
  const db = storage();
  const other = whole(2);
  const s = shell(db, edition, paragraph, {canShow: true, targets: [other]});
  const request = '<em>Count</em>\n\nwith spaces  ';
  await s.save(request);
  s.notes.add(other, s.add);
  s.type('draft stays local');
  s.outside();
  s.open();
  const show = s.findButton(showFirst);
  assert.equal(show.type, 'button');
  assert.equal(show.textContent, 'Paragraph 1');
  assert.equal(show.parent.className, 'notebook-row');
  const quote = show.parent.parent.children[1];
  assert.equal(quote.tag, 'blockquote');
  assert.equal(quote.className, 'notebook-quote notebook-request');
  assert.equal(quote.textContent, request);
  assert.equal(quote.dir, 'auto');
  s.click(showFirst, {isTrusted: false});
  assert.deepEqual(s.reveals, []);
  s.click(showFirst);
  const {target, lease} = s.reveals[0];
  assert.equal(target.quote, 'after dusk');
  assert.equal(s.pickCalls(), 0);
  assert.equal(s.document.activeElement, show);
  const before = db.modes.length;
  assert.equal(await lease.verify(), true);
  assert.deepEqual(db.modes.slice(before), ['readonly']);
  assert.equal(lease.close(), true);
  assert.equal(s.root.inert, false);
  assert.equal(s.dialog(), undefined);
  assert.notEqual(s.document.activeElement, s.notes.button, 'reveal dismissal does not restore its invoker');
  assert.equal(db.writes, 1);
  s.open();
  s.click('Resume draft');
  assert.equal(s.node('notebook-editor').value, 'draft stays local');
});

test('reference action is absent for old, unverifiable, detached, or unavailable targets', async () => {
  const db = storage();
  await shell(db).save('Saved.');
  for (const [meta, target, options, status] of [
    [{...edition, edition: '2'}, paragraph, {canShow: true}, 'From an earlier version'],
    [{...edition, available: false}, paragraph, {canShow: true}, 'No verified target'],
    [edition, {...paragraph, quote: 'changed target'}, {canShow: true}, 'No verified target'],
    [edition, paragraph, {}, 'Paragraph 1'],
  ]) {
    const s = shell(db, meta, target, options);
    await tick();
    s.open();
    assert.ok(s.text().includes(status));
    assert.equal(s.findButton(showFirst), undefined);
  }
  const record = db.rows.get(NOTEBOOK);
  const verified = shell(db, edition, paragraph, {canShow: true});
  await tick();
  verified.open();
  verified.findButton(showFirst).focus();
  verified.notes.hideReferences();
  assert.equal(verified.findButton(showFirst), undefined);
  assert.equal(verified.document.activeElement.tag, 'strong');
  assert.equal(verified.document.activeElement.textContent, 'Paragraph 1');
  assert.ok(verified.document.activeElement.focusOpts.preventScroll);
  record.notes[0].anchor.node = null;
  const detached = shell(db, edition, paragraph, {canShow: true});
  await tick();
  detached.open();
  assert.match(detached.text(), /No verified target/);
  assert.equal(detached.findButton(showFirst), undefined);
});

test('reference recheck rejects changed revision, changed same-revision record, and corrupt storage', async () => {
  for (const [change, message] of [
    [r => { r.revision++; }, /changed in another tab/],
    [r => { r.notes[0].request = 'replaced'; }, /changed in another tab/],
    [r => { r.v = 99; }, /could not be read/],
  ]) {
    const db = storage();
    const s = shell(db, edition, paragraph, {canShow: true});
    await s.save('Original.');
    s.open();
    s.click(showFirst);
    const {lease} = s.reveals[0];
    assert.equal(await lease.verify(), true);
    change(db.rows.get(NOTEBOOK));
    assert.equal(await lease.verify(), false);
    assert.equal(lease.close(), false);
    assert.ok(s.dialog());
    assert.match(s.text(), message);
    assert.equal(s.findButton(showFirst), undefined);
    assert.equal(db.writes, 1);
  }
});

test('dismissing, changing view, and moving focus drop pending reference leases', async () => {
  const db = storage();
  const s = shell(db, edition, paragraph, {canShow: true});
  await s.save('Original.');
  for (const change of [() => s.outside(), () => s.click('Edit #1'), () => s.mode.focus()]) {
    if (!s.dialog()) s.open();
    s.click(showFirst);
    const {lease} = s.reveals.at(-1);
    const verifying = lease.verify();
    change();
    assert.equal(lease.signal.aborted, true);
    assert.equal(await verifying, false);
    assert.equal(lease.close(), false);
    if (s.dialog()) s.outside();
  }
  assert.equal(db.writes, 1);
});

test('verifies ranges and preserves UTF-16 offsets, line spans and blank lines', async () => {
  const db = storage();
  const ranged = {node: 1, kind: 'selection', label: 'Selection in Paragraph 1', quote: '🌿',
    context: 'See 🌿.', start: 4, end: 6, source: 'rendered'};
  const s = shell(db, edition, ranged);
  s.notes.add({...ranged, quote: 'wrong'}, s.add);
  assert.match(s.text(), /This target changed/);
  s.outside();
  s.notes.add({...ranged, quote: 'x'.repeat(8193)}, s.add);
  assert.match(s.text(), /This quote is too long/);
  s.outside();
  assert.equal(db.created, false);
  await s.save('Confirm plant.');
  assert.equal(db.rows.get(NOTEBOOK).notes[0].anchor.end, 6);
  const lines = {node: 1, kind: 'lines', label: 'Logical lines 1–3', quote: 'hello\n\nworld', from: 1, through: 3};
  const txt = shell(db, {...edition, page: 'notes.txt', edition: '2'}, lines);
  await txt.save('Blank line is intentional.');
  const a = db.rows.get(NOTEBOOK).notes[1].anchor;
  assert.equal(a.quote, 'hello\n\nworld');
  assert.equal(a.through, 3);
  txt.open();
  assert.match(await txt.copyReport(), /hello\n\nworld\n/);
});

const submitReview = 'Send comments only';
const requestRevision = 'Request revision';
const retryReview = 'Retry delivery';
const checkReview = 'Check receipt';
const receipt = 'r'.repeat(32);
const reply = (status, extra = {}) => ({status: 200, async json() { return {receipt, status, ...extra}; }});

function review(db, version, texts, options = {}) {
  const meta = {...edition, edition: String(version), nodes: texts.map((text, i) =>
    ({id: i + 1, ordinal: i + 1, kind: 'paragraph', tag: 'p', text, shape: 'x'.repeat(43)}))};
  return shell(db, meta, {...wholeTarget(meta, texts.length), source: 'rendered'}, {canShow: true, ...options});
}

test('same and skipped editions carry once, preserve original and never submit without an explicit send', async () => {
  const db = storage(), requests = [];
  const options = {submit(body) { requests.push(JSON.parse(body)); return reply('accepted'); }};
  const old = review(db, 1, ['first'], options);
  await old.save('  exact\ntext  ');
  const original = db.rows.get(NOTEBOOK).notes[0].anchor;
  const second = review(db, 2, ['new', 'first'], options);
  const concurrent = review(db, 2, ['new', 'first'], options);
  await tick();
  assert.equal(db.writes, 2);
  for (const s of [second, concurrent]) assert.deepEqual(s.saved, [[2]]);
  const third = review(db, 4, ['first', 'new'], options);
  await tick();
  third.open();
  assert.match(third.text(), /Reattached 1 unsent comment to unchanged targets\./);
  const {notes: [note], next} = db.rows.get(NOTEBOOK);
  assert.equal(next, 2);
  assert.deepEqual(note.original, original);
  assert.deepEqual(note.anchor, {...original, edition: '4'});
  assert.equal(note.request, '  exact\ntext  ');
  assert.equal(note.number, 1);
  assert.deepEqual(requests, []);
  assert.ok(!third.findButton('Reattach #1…'));
  third.click(submitReview);
  await tick();
  assert.deepEqual(requests, [{notes: [{number: 1, anchor: note.anchor, request: note.request}]}]);
  const fourth = review(db, 5, ['first'], options);
  await tick();
  fourth.open();
  assert.equal(requests.length, 1);
  assert.ok(!fourth.findButton(submitReview));
  assert.match(fourth.text(), /Sent to the agent or queued/);
  assert.deepEqual(db.rows.get(NOTEBOOK).notes, []);
});

test('legacy evidence requires the original edition; duplicates, missing and changed targets stay manual', async () => {
  for (const scenario of ['legacy', 'enrolled', 'source duplicate', 'destination duplicate', 'removed', 'changed']) {
    const db = storage();
    const old = review(db, 1, scenario === 'source duplicate' ? ['first', 'first'] : ['first']);
    await old.save('do not lose');
    if (['legacy', 'enrolled'].includes(scenario)) {
      delete db.rows.get(NOTEBOOK).notes[0].proof;
      delete db.rows.get(NOTEBOOK).latest;
      if (scenario === 'enrolled') { review(db, 1, ['first']); await tick(); }
    }
    const middle = review(db, 2, scenario === 'destination duplicate' ? ['first', 'first'] :
      scenario === 'removed' ? ['other'] : scenario === 'changed' ? ['first!'] : ['first']);
    await tick();
    middle.open();
    const last = review(db, 3, ['first']);
    await tick();
    last.open();
    for (const s of [middle, last]) {
      assert.equal(Boolean(s.findButton('Reattach #1…')), scenario !== 'enrolled', scenario);
      assert.match(await s.copyReport(), /Quote:\nfirst\nComment:\ndo not lose/);
    }
  }
});

test('a refused stale send keeps local saves available; a superseded tab can only copy its unsaved edit', async () => {
  const db = storage();
  let sends = 0;
  const options = {submit() { sends++; return {status: 409}; }};
  const old = review(db, 1, ['a'], options);
  await old.save('before refusal');
  old.open();
  old.click(requestRevision);
  await tick();
  assert.match(old.text(), /Save or copy drafts before reloading/);
  assert.ok(!old.findButton(submitReview) && !old.findButton(requestRevision));
  assert.equal(db.rows.get(NOTEBOOK).notes[0].revisionRequested, undefined);
  old.outside();
  await old.save('after refusal');
  old.open();
  old.click('Edit #1');
  old.type('in progress in the older tab');
  const current = review(db, 2, ['new', 'a'], options);
  await tick();
  const latest = structuredClone(db.rows.get(NOTEBOOK));
  assert.deepEqual(latest.notes.map(n => n.request), ['before refusal', 'after refusal']);
  assert.ok(latest.notes.every(n => n.anchor.edition === '2' && n.anchor.node === 2));
  old.click('Save');
  await tick();
  assert.match(old.text(), /changed in another tab/);
  assert.ok(old.window.emit('beforeunload').defaultPrevented);
  assert.ok(old.node('notebook-editor'), 'Copy all is available in the failed editor itself');
  assert.match(await old.copyReport(), /Unsaved edit of #1[\s\S]*in progress in the older tab/);
  const late = review(db, 1, ['a'], options);
  await tick();
  late.open();
  assert.ok(!late.findButton(submitReview));
  assert.ok(!late.findButton('Reattach #1…'));
  assert.match(late.text(), /changed in another tab/);
  assert.deepEqual(db.rows.get(NOTEBOOK), latest);
  assert.equal(sends, 1);
});

test('an unconfirmed, held, accepted or edited submission never joins a carried batch', async () => {
  for (const outcome of ['lost', 'received', 'held', 'accepted', 'edited']) {
    const db = storage(), sent = [];
    const options = {submit(body) {
      sent.push(JSON.parse(body).notes.map(n => n.number));
      if (outcome === 'lost') throw new Error('lost reply');
      return reply(outcome === 'edited' ? 'held' : outcome);
    }};
    const old = review(db, 1, ['a'], options);
    await old.save('sent before');
    old.open();
    old.click(submitReview);
    await tick();
    if (outcome === 'edited') {
      old.click('Edit #1');
      old.type('changed');
      old.click('Save');
      await tick();
    }
    old.outside();
    await old.save('the only pending comment');
    const prior = structuredClone(db.rows.get(NOTEBOOK));
    const next = review(db, 2, ['b', 'a'], options);
    await tick();
    next.open();
    const updated = db.rows.get(NOTEBOOK);
    assert.deepEqual(updated.notes.filter(n => n.number === 1), prior.notes.filter(n => n.number === 1));
    assert.deepEqual(updated.lastSubmission, prior.lastSubmission);
    assert.ok([retryReview, checkReview, 'Reattach #1…'].every(label => !next.findButton(label)));
    assert.match(next.text(), /For #2: Request revision/);
    next.click(submitReview);
    await tick();
    assert.deepEqual(sent, [[1], [2]]);
  }
});

test('a late accepted reply settles its own intent, not the newer receipt, comments or edit lease', async () => {
  const db = storage();
  let resolve;
  const old = review(db, 1, ['a'], {submit() { return new Promise(done => { resolve = done; }); }});
  await old.save('in flight');
  old.open();
  old.click(submitReview);
  await tick();
  const current = review(db, 2, ['a'], {submit() { return reply('accepted'); }});
  await tick();
  await current.save('newer batch');
  current.open();
  current.click(submitReview);
  await tick();
  current.outside();
  await current.save('newer comment');
  resolve(reply('accepted', {receipt: 'x'.repeat(32)}));
  await tick();
  const record = db.rows.get(NOTEBOOK);
  assert.equal(record.lastSubmission.receipt, receipt);
  assert.deepEqual(record.notes.map(n => n.request), ['newer comment']);
  assert.match(old.text(), /changed in another tab/);
  old.outside();
  await old.save('must not overwrite');
  assert.deepEqual(db.rows.get(NOTEBOOK), record);
});

test('the newer send keeps its receipt even if an earlier tab finishes during the request', async () => {
  const db = storage();
  let finishOld, finishCurrent;
  const old = review(db, 1, ['a'], {submit() { return new Promise(done => { finishOld = done; }); }});
  await old.save('first');
  old.open();
  old.click(submitReview);
  await tick();
  const current = review(db, 2, ['a'], {submit() { return new Promise(done => { finishCurrent = done; }); }});
  await current.save('second');
  current.open();
  current.click(submitReview);
  await tick();
  finishOld(reply('accepted', {receipt: 'x'.repeat(32)}));
  await tick();
  finishCurrent(reply('accepted'));
  await tick();
  assert.equal(db.rows.get(NOTEBOOK).lastSubmission.receipt, receipt);
  assert.deepEqual(db.rows.get(NOTEBOOK).notes, []);
  assert.ok(current.text().includes(receipt));
});

test('a late check of an older receipt cannot replace the more recent submission', async () => {
  const db = storage();
  const oldReceipt = 'x'.repeat(32);
  let finishCheck, finishSend;
  const s = review(db, 1, ['a']);
  await s.save('legacy held review');
  const record = db.rows.get(NOTEBOOK);
  record.notes[0].submitted = record.lastSubmission = {receipt: oldReceipt, status: 'held'};
  const newer = review(db, 1, ['a'], {submit() { return new Promise(done => { finishSend = done; }); }});
  await newer.save('new batch');
  newer.open();
  newer.click(submitReview);
  await tick();
  const check = review(db, 1, ['a'], {submit() { return new Promise(done => { finishCheck = done; }); }});
  await tick();
  check.open();
  check.click(checkReview);
  await tick();
  finishSend(reply('accepted'));
  await tick();
  finishCheck(reply('held', {receipt: oldReceipt}));
  await tick();
  assert.equal(db.rows.get(NOTEBOOK).lastSubmission.receipt, receipt);
  assert.equal(db.rows.get(NOTEBOOK).notes[0].submitted.receipt, oldReceipt);
});

test('a carried backlog over the wire limit is copyable, never split into partial sends', async () => {
  const db = storage(), text = 'x'.repeat(7300);
  const old = review(db, 1, [text]);
  for (let i = 1; i <= 9; i++) await old.save(`saved ${i}`);
  const current = review(db, 2, [text, 'new'], {submit() { assert.fail(); }});
  await current.save('new comment');
  current.open();
  assert.match(current.text(), /64 KiB. Use Copy all before shortening or deleting/);
  assert.ok(!current.findButton(submitReview));
  assert.match(await current.copyReport(), /saved 1[\s\S]*saved 9[\s\S]*new comment/);
  assert.ok(db.rows.get(NOTEBOOK).notes.every(n => n.anchor.edition === '2'));
});

test('a carried note cannot send if its held receipt would overflow the local notebook', async () => {
  const db = storage(), text = 'x'.repeat(8000);
  await review(db, 1, [text]).save('pending');
  const saved = db.rows.get(NOTEBOOK);
  // Fill the rest with old, unverified comments. Allow just enough room
  // to carry #1 and journal intent, but not to settle a held response.
  const target = 256 * 1024 - JSON.stringify(saved.notes[0].anchor).length - 90;
  const old = Array.from({length: 60}, () => ({
    number: saved.next++, anchor: {...paragraph, edition: '1', page: edition.page}, request: 'y',
  }));
  saved.notes.push(...old);
  let space = target - JSON.stringify(saved).length;
  for (const note of old) {
    note.request += 'y'.repeat(Math.min(space, 4095));
    space -= note.request.length - 1;
  }
  assert.equal(space, 0);
  const s = review(db, 2, [text], {submit() { assert.fail(); }});
  await tick();
  s.open();
  assert.equal(db.rows.get(NOTEBOOK).notes[0].anchor.edition, '2');
  assert.match(s.text(), /Not enough room to save a receipt/);
  assert.ok(!s.findButton(submitReview));
  assert.match(await s.copyReport(), /pending/);
});

test('failed automatic persistence leaves the original comments available to copy, not to send', async () => {
  const db = storage();
  await review(db, 1, ['a']).save('unchanged');
  const original = structuredClone(db.rows.get(NOTEBOOK));
  db.refuse = true;
  const next = review(db, 2, ['a'], {submit() { assert.fail(); }});
  await tick();
  next.open();
  assert.match(await next.copyReport(), /From an earlier version[\s\S]*unchanged/);
  assert.ok(!next.findButton(submitReview));
  assert.deepEqual(db.rows.get(NOTEBOOK), original);
});

test('both actions send directly on one trusted click, with only revision as primary', async () => {
  const db = storage();
  const requests = [];
  const options = {submit(body) { requests.push(JSON.parse(body)); return reply('accepted'); }};
  const s = shell(db, edition, paragraph, options);
  await s.save('first');
  await s.save('second');
  const staged = structuredClone(db.rows.get(NOTEBOOK).notes);
  s.open();
  assert.match(s.text(), /Edition 1 · For #1, #2: Request revision lets the creating agent \(creator\) publish a changed edition\. Send comments only does not\./);
  const revise = s.findButton(requestRevision), comments = s.findButton(submitReview);
  assert.equal(revise.className, 'notebook-primary');
  assert.notEqual(comments.className, 'notebook-primary');
  assert.ok(s.labels().indexOf(requestRevision) < s.labels().indexOf(submitReview));
  s.click(requestRevision, {isTrusted: false});
  s.click(submitReview, {isTrusted: false});
  await tick();
  assert.equal(requests.length, 0);
  s.tap(revise);
  s.tap(revise);
  s.tap(comments);
  await tick();
  assert.deepEqual(requests, [{notes: staged, revision: true}]);
  assert.match(s.text(), /Revision request accepted\. Sent to the agent or queued\./);
  s.outside();
  s.open();
  assert.match(s.text(), /Revision request accepted/);
  assert.deepEqual(s.saved.at(-1), []);
  assert.ok(!s.findButton(submitReview) && !s.findButton(requestRevision));
  const reopened = shell(db, edition, paragraph, options);
  await tick();
  reopened.open();
  assert.match(reopened.text(), /Review saved\. Sent to the agent or queued\./);
  assert.ok(reopened.text().includes(receipt));
  assert.doesNotMatch(reopened.text(), /Revision request accepted/);
  assert.deepEqual(db.rows.get(NOTEBOOK).lastSubmission, {receipt, status: 'accepted'});
  reopened.outside();
  await reopened.save('third');
  const third = structuredClone(db.rows.get(NOTEBOOK).notes);
  reopened.open();
  reopened.click(submitReview);
  await tick();
  assert.deepEqual(requests[1], {notes: third});
  assert.deepEqual(third.map(n => n.number), [3]);
  assert.match(reopened.text(), /Comments accepted\. Sent to the agent or queued\./);
});

test('only verified current notes are staged and an open edit must be resolved first', async () => {
  const db = storage();
  const old = shell(db);
  await old.save('prior');
  const sent = [];
  const s = shell(db, {...edition, edition: '2'}, paragraph,
    {submit(body) { sent.push(JSON.parse(body)); return reply('accepted'); }});
  await tick();
  s.open();
  assert.equal(s.findButton(submitReview), undefined);
  s.outside();
  await s.save('new');
  s.open();
  s.click('Edit #2');
  s.type('unsaved edit');
  s.outside();
  s.open();
  assert.equal(s.findButton(submitReview), undefined);
  s.click('Cancel');
  s.click(submitReview);
  await tick();
  assert.deepEqual(sent[0].notes.map(n => n.number), [2]);
  assert.deepEqual(db.rows.get(NOTEBOOK).notes.map(n => n.number), [1]);
});

test('a lost first response is retained across reload and never offered as a new send or receipt check', async () => {
  const db = storage();
  const sent = [];
  const options = {submit(body) { sent.push(JSON.parse(body)); throw new Error('lost response'); }};
  const s = shell(db, edition, paragraph, options);
  await s.save('please check');
  s.open();
  s.click(submitReview);
  await tick();
  assert.match(s.text(), /Submission unconfirmed/);
  const reopened = shell(db, edition, paragraph, options);
  await tick();
  reopened.open();
  assert.match(reopened.text(), /Submission unconfirmed.*check Demi/);
  assert.match(await reopened.copyReport(), /please check/);
  assert.ok([submitReview, retryReview, checkReview].every(label => !reopened.findButton(label)));
  reopened.outside();
  await reopened.save('another concern');
  reopened.open();
  reopened.click(submitReview);
  await tick();
  assert.deepEqual(sent.map(body => body.notes.map(n => n.number)), [[1], [2]]);
});

test('attempt is an optional uint32 only on held receipts; malformed replies cannot enable recovery', async () => {
  for (const [status, attempt] of [['held', -1], ['held', 1.5], ['held', 2 ** 32], ['held', '1'],
    ['held', null], ['received', 0], ['accepted', 1]]) {
    const db = storage();
    const s = shell(db, edition, paragraph, {submit: () => reply(status, {attempt})});
    await s.save('retain this');
    s.open();
    s.click(submitReview);
    await tick();
    assert.match(s.text(), /Submission unconfirmed/);
    assert.ok([submitReview, retryReview, checkReview].every(label => !s.findButton(label)));
    assert.equal(db.rows.get(NOTEBOOK).notes.length, 1);
  }
});

test('legacy held batch verifies exact membership without sending, then explicitly retries generation 0 and 1', async () => {
  const db = storage();
  const requests = [];
  const options = {submit(body, action) {
    requests.push({body, action: {...action}});
    if (requests.length === 1) return reply('held');
    if (requests.length === 2) return reply('held', {attempt: 1});
    return reply('accepted');
  }};
  const before = shell(db);
  await before.save('one');
  await before.save('two');
  const saved = db.rows.get(NOTEBOOK);
  const body = JSON.stringify({notes: saved.notes});
  saved.lastSubmission = {receipt, status: 'held'};
  saved.notes.forEach(n => { n.submitted = saved.lastSubmission; });
  const upgraded = shell(db, edition, paragraph, options);
  await tick();
  upgraded.open();
  assert.match(upgraded.text(), /Older held review.*Check the receipt.*won't send feedback/);
  assert.equal(upgraded.findButton(retryReview), undefined);
  upgraded.click(checkReview);
  await tick();
  assert.match(upgraded.text(), /Check Demi.*creating agent \(creator\).*open decision.*active attach.*retry this exact batch/);
  upgraded.click(retryReview, {isTrusted: false});
  upgraded.click(retryReview);
  await tick();
  assert.equal(db.rows.get(NOTEBOOK).lastSubmission.attempt, 1);
  assert.equal(requests.length, 2, 'new held generation did not retry itself');
  upgraded.click(retryReview);
  await tick();
  assert.deepEqual(requests, [{body, action: {receipt}}, {body, action: {retry: `${receipt}:0`}},
    {body, action: {retry: `${receipt}:1`}}]);
  assert.equal(db.rows.get(NOTEBOOK).notes.length, 0);
});

test('incomplete legacy data can only check, and 409 retains the comments without offering delivery', async () => {
  const db = storage();
  const initial = shell(db);
  await initial.save('remaining piece');
  const saved = db.rows.get(NOTEBOOK);
  saved.notes[0].submitted = {receipt, status: 'held'};
  const requests = [];
  const s = shell(db, edition, paragraph, {submit(_body, action) {
    requests.push({...action});
    return {status: 409};
  }});
  await tick();
  s.open();
  s.click(checkReview);
  await tick();
  assert.deepEqual(requests, [{receipt}]);
  assert.match(s.text(), /Reload and check Demi/);
  assert.match(await s.copyReport(), /remaining piece/);
  assert.ok([submitReview, retryReview, checkReview].every(label => !s.findButton(label)));
});

test('edited, deleted and earlier-edition held batches never check or retry as a subset', async () => {
  for (const change of ['edit', 'delete', 'previous edition']) {
    const db = storage();
    let requests = 0;
    const options = {submit() { requests++; return reply('held'); }};
    let s = shell(db, edition, paragraph, options);
    await s.save('first');
    await s.save('second');
    s.open();
    s.click(submitReview);
    await tick();
    assert.ok(s.findButton(retryReview));
    if (change === 'previous edition') {
      s = shell(db, {...edition, edition: '2'}, paragraph, options);
      await tick();
      s.open();
    } else {
      s.click('Edit #2');
      if (change === 'edit') {
        s.type('changed comment');
        s.click('Save');
      } else {
        s.click('Delete');
        s.click('Yes');
      }
      await tick();
    }
    assert.match(s.text(), /Retry requires all the unchanged comments from the current edition/);
    assert.ok([submitReview, retryReview, checkReview].every(label => !s.findButton(label)));
    assert.match(await s.copyReport(), /first/);
    assert.equal(requests, 1);
  }
});

test('lost retry response can only check the same exact receipt, body and intent after reopening', async () => {
  for (const [terminal, send] of [['received', requestRevision], ['accepted', submitReview]]) {
    const db = storage();
    const requests = [];
    const options = {submit(body, action) {
      requests.push({body, action: {...action}});
      if (requests.length === 1) return reply('held');
      if (requests.length === 2) throw new Error('lost retry response');
      return reply(terminal);
    }};
    const s = shell(db, edition, paragraph, options);
    await s.save('held concern');
    s.open();
    s.click(send);
    await tick();
    const revised = send === requestRevision;
    assert.equal(JSON.parse(requests[0].body).revision, revised ? true : undefined);
    assert.equal(db.rows.get(NOTEBOOK).notes[0].revisionRequested, revised ? true : undefined);
    assert.match(s.text(), revised ? /Delivery held for revision request/ : /Delivery held for comments/);
    s.click(retryReview);
    await tick();
    assert.match(s.text(), /Check receipt.*without sending/);
    const reopened = shell(db, edition, paragraph, options);
    await tick();
    reopened.open();
    assert.equal(reopened.findButton(retryReview), undefined);
    reopened.click(checkReview);
    await tick();
    const body = requests[0].body;
    assert.deepEqual(requests, [{body, action: {}}, {body, action: {retry: `${receipt}:0`}},
      {body, action: {receipt}}]);
    assert.ok([submitReview, requestRevision, retryReview].every(label => !reopened.findButton(label)));
    assert.equal(Boolean(reopened.findButton(checkReview)), terminal === 'received');
    assert.equal(db.rows.get(NOTEBOOK).notes.length, terminal === 'received' ? 1 : 0);
    if (terminal === 'accepted') assert.match(reopened.text(), /Comments accepted/);
  }
});

test('in-progress retry stays read-only until a later exact check confirms held again', async () => {
  const db = storage();
  const requests = [];
  const options = {submit(body, action) {
    requests.push({body, action: {...action}});
    if (requests.length === 2) throw new Error('lost retry response');
    return [reply('held'), null, reply('received'), reply('held', {attempt: 1}), reply('accepted')][requests.length - 1];
  }};
  const s = shell(db, edition, paragraph, options);
  await s.save('same concern');
  s.open();
  for (const label of [requestRevision, retryReview, checkReview]) {
    s.click(label);
    await tick();
  }
  const reopened = shell(db, edition, paragraph, options);
  await tick();
  reopened.open();
  assert.ok(!reopened.findButton(submitReview) && !reopened.findButton(retryReview));
  assert.match(reopened.text(), /Check the receipt again without sending/);
  reopened.click(checkReview);
  await tick();
  assert.equal(requests.length, 4, 'confirmed held did not trigger a send');
  reopened.click(retryReview);
  await tick();
  const body = requests[0].body;
  assert.deepEqual(requests, [{body, action: {}}, {body, action: {retry: `${receipt}:0`}},
    {body, action: {receipt}}, {body, action: {receipt}}, {body, action: {retry: `${receipt}:1`}}]);
  assert.match(reopened.text(), /Revision request accepted\. Sent to the agent or queued\./);
  assert.equal(db.rows.get(NOTEBOOK).notes.length, 0);
});

test('409 on a retry asks for reload and retains the exact notes instead of reoffering the attempt', async () => {
  const db = storage();
  const actions = [];
  const s = shell(db, edition, paragraph, {submit(_body, action) {
    actions.push({...action});
    return actions.length === 1 ? reply('held', {attempt: 2}) : {status: 409};
  }});
  await s.save('held concern');
  s.open();
  s.click(submitReview);
  await tick();
  s.click(retryReview);
  await tick();
  assert.match(s.text(), /Reload and check Demi/);
  assert.match(await s.copyReport(), /held concern/);
  assert.ok([submitReview, retryReview, checkReview].every(label => !s.findButton(label)));
  assert.deepEqual(actions, [{}, {retry: `${receipt}:2`}]);
});

test('held and unconfirmed submissions remain copyable and stay out of the next round', async () => {
  for (const status of ['held', 'received']) {
    const db = storage();
    const sent = [];
    const options = {submit(body) { sent.push(JSON.parse(body)); return reply(status); }};
    const s = shell(db, edition, paragraph, options);
    await s.save('first');
    s.open();
    s.click(submitReview);
    await tick();
    assert.match(s.text(), status === 'held' ? /Delivery held/ : /Delivery unconfirmed/);
    assert.match(await s.copyReport(), /first/);
    assert.equal(s.findButton(submitReview), undefined);
    if (status === 'received') {
      s.click('Edit #1');
      s.type('local edit after unconfirmed delivery');
      s.click('Save');
      await tick();
      assert.ok([submitReview, retryReview, checkReview].every(label => !s.findButton(label)));
      assert.match(await s.copyReport(), /local edit after unconfirmed delivery/);
    }
    const other = shell(db, edition, paragraph, options);
    await tick();
    await other.save('second');
    other.open();
    other.click(submitReview);
    await tick();
    assert.deepEqual(sent.map(b => b.notes.map(n => n.number)), [[1], [2]]);
  }
});

test('submit blocks stale lists and preserves a concurrent edit while awaiting a receipt', async () => {
  const db = storage();
  let resolve, calls = 0;
  const options = {submit() { calls++; return new Promise(done => { resolve = done; }); }};
  const s = shell(db, edition, paragraph, options);
  await s.save('initial');
  const stale = shell(db, edition, paragraph, options);
  await tick();
  stale.open();
  await s.save('second');
  stale.click(submitReview);
  await tick();
  assert.equal(calls, 0);
  assert.match(stale.text(), /another tab/);
  s.open();
  s.click(submitReview);
  await tick();
  assert.equal(calls, 1);
  const other = shell(db, edition, paragraph, options);
  await tick();
  other.open();
  other.click('Edit #1');
  other.type('edited while submitting');
  other.click('Save');
  await tick();
  other.outside();
  await other.save('added while submitting');
  resolve(reply('accepted'));
  await tick();
  assert.deepEqual(db.rows.get(NOTEBOOK).notes.map(n => n.request),
    ['edited while submitting', 'added while submitting']);
});

test('submit size limit counts UTF-8 bytes before sending', async () => {
  const s = shell(storage(), edition, paragraph, {submit() { throw new Error(); }});
  for (let i = 0; i < 6; i++) await s.save('風'.repeat(4096));
  s.open();
  assert.match(s.text(), /64 KiB/);
  assert.ok(!s.findButton(submitReview) && !s.findButton(requestRevision));
});
