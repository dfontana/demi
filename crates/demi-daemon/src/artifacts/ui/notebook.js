(() => {
  'use strict';

  const VERSION = 1;
  const DB_NAME = 'Demi artifact notebooks';
  const STORE = 'notebooks';
  const OMITTED = '[private link omitted]';
  const TAB_ONLY = 'Copy your draft before closing this tab or reloading.';
  const MAX_NOTES = 128;
  const MAX_RECORD = 256 * 1024;
  const MAX_REQUEST = 4096;
  const MAX_ATTEMPT = 0xffff_ffff;
  const MAX_QUOTE = 8192;
  const MAX_LABEL = 1024;
  const BACKDROP_TAP_DISTANCE = 8;
  const KINDS = new Set(['heading', 'paragraph', 'list-item', 'quote', 'code', 'cell',
    'section', 'figure', 'line', 'lines', 'selection']);
  const positive = n => Number.isSafeInteger(n) && n > 0;
  const offset = n => Number.isSafeInteger(n) && n >= 0 && n <= MAX_QUOTE;
  const bounded = (s, n) => typeof s === 'string' && s.length <= n;
  const edition = s => typeof s === 'string' && /^[1-9][0-9]{0,18}$/.test(s);
  const part = /^[a-z\d_-][a-z\d._-]{0,63}$/i;
  const page = s => bounded(s, 240) && s.split('/').length <= 8 && s.split('/').every(p => part.test(p));
  const conflict = () => new Error('Comments changed in another tab. Reload to see the latest comments.');
  const unreadable = () => new Error('Saved comments could not be read. They were not overwritten.');

  function identity(meta) {
    if (meta.v !== VERSION || !edition(meta.edition) || !page(meta.page) ||
        !bounded(meta.notebook, 34) || !/^N_[\w-]{32}$/.test(meta.notebook) ||
        !bounded(meta.creator, 64) || !bounded(meta.key, 64) || typeof meta.title !== 'string') {
      throw new Error('Comments are unavailable.');
    }
    return {notebook: meta.notebook, creator: meta.creator, key: meta.key};
  }

  function hasKeys(object, required, optional = []) {
    return object && typeof object === 'object' && !Array.isArray(object) &&
      required.every(k => Object.hasOwn(object, k)) &&
      Object.keys(object).every(k => required.includes(k) || optional.includes(k));
  }

  function validAnchor(a) {
    if (!hasKeys(a, ['page', 'edition', 'node', 'kind', 'label', 'quote', 'source'],
        ['context', 'start', 'end', 'from', 'through', 'digest'])) return false;
    if (!(edition(a.edition) && (page(a.page) || a.page === OMITTED) &&
          KINDS.has(a.kind) && ['outline', 'rendered'].includes(a.source) &&
          bounded(a.label, MAX_LABEL) && a.label.trim() && bounded(a.quote, MAX_QUOTE) &&
          (!('context' in a) || bounded(a.context, MAX_QUOTE)))) {
      return false;
    }
    if (a.node === null) {
      return ['start', 'end', 'from', 'through', 'digest'].every(k => !Object.hasOwn(a, k));
    }
    if (!(positive(a.node) && a.node <= 1024 && page(a.page))) return false;
    if (a.kind === 'selection') {
      if (!offset(a.start) || !offset(a.end) || a.end <= a.start || a.end - a.start !== a.quote.length) return false;
    } else if ('start' in a || 'end' in a) return false;
    if (a.kind === 'lines') {
      if (!positive(a.from) || !positive(a.through) || a.through < a.from) return false;
    } else if ('from' in a || 'through' in a) return false;
    return !Object.hasOwn(a, 'digest') || (a.kind === 'figure' && bounded(a.digest, 128) &&
      /^[\da-f]{64}$/i.test(a.digest));
  }

  function capture(meta, target, validateTarget) {
    if (!target || !bounded(target.label, MAX_LABEL) || !bounded(target.quote, MAX_QUOTE) ||
        !bounded(target.context ?? '', MAX_QUOTE)) {
      throw new Error('This quote is too long. Pick a shorter selection.');
    }
    const anchor = {page: meta.page, edition: meta.edition, node: target.node, kind: target.kind,
      label: target.label, quote: target.quote, source: target.source ?? 'outline'};
    for (const k of ['context', 'start', 'end', 'from', 'through', 'digest']) {
      if (target[k] !== undefined && target[k] !== null) anchor[k] = target[k];
    }
    if (!validateTarget(anchor)) throw new Error('This target changed. Pick it again.');
    if (anchor.node === null || !validAnchor(anchor)) throw new Error('This target cannot be saved.');
    return anchor;
  }

  function empty(id) {
    return {v: VERSION, ...id, revision: 0, next: 1, notes: []};
  }

  const validReceipt = r => hasKeys(r, ['receipt', 'status'], ['attempt']) &&
    bounded(r.receipt, 32) && /^[\w-]{32}$/.test(r.receipt) &&
    ['received', 'accepted', 'held'].includes(r.status) && (!Object.hasOwn(r, 'attempt') ||
      (r.status === 'held' && Number.isSafeInteger(r.attempt) && r.attempt >= 0 && r.attempt <= MAX_ATTEMPT));

  function receiptText({receipt, status}, revisionRequested) {
    const kind = status === 'accepted' && typeof revisionRequested === 'boolean'
      ? (revisionRequested ? 'Revision request accepted.' : 'Comments accepted.') : 'Review saved.';
    const outcome = status === 'accepted' ? 'Sent to the agent or queued.' :
      status === 'held' ? 'Delivery held. Check Demi before retrying.' :
        'Delivery unconfirmed. Check Demi; do not resend.';
    return `${kind} ${outcome} Receipt ${receipt}`;
  }

  function validDelivery(note) {
    if (Object.hasOwn(note, 'revisionRequested') && (note.revisionRequested !== true || unsent(note))) return false;
    if (Object.hasOwn(note, 'submitted') && !validReceipt(note.submitted)) return false;
    if (Object.hasOwn(note, 'batchSize') && (!['held', 'received'].includes(note.submitted?.status) ||
        !positive(note.batchSize) || note.batchSize > MAX_NOTES)) return false;
    if (!Object.hasOwn(note, 'delivery')) return true;
    if (note.delivery === 'checking') return note.submitted?.status === 'held' && Boolean(note.batchSize);
    if (note.delivery === 'unconfirmed') return !note.submitted;
    return note.delivery === 'changed';
  }

  function readRecord(value, id) {
    if (value === undefined) return empty(id);
    if (!hasKeys(value, ['v', 'notebook', 'creator', 'key', 'revision', 'next', 'notes'], ['lastSubmission', 'lastIntent', 'latest']) ||
        ('latest' in value && !edition(value.latest)) ||
        ('lastIntent' in value && (!value.lastSubmission || !positive(value.lastIntent) || value.lastIntent > value.revision)) ||
        ('lastSubmission' in value && !validReceipt(value.lastSubmission)) ||
        value.v !== VERSION || !Object.keys(id).every(k => id[k] === value[k]) ||
        !positive(value.revision) || !positive(value.next) || !Array.isArray(value.notes) ||
        value.notes.length > MAX_NOTES) throw unreadable();
    let previous = 0;
    for (const n of value.notes) {
      if (!hasKeys(n, ['number', 'anchor', 'request'],
          ['original', 'submitted', 'batchSize', 'delivery', 'proof', 'revisionRequested']) ||
          ('proof' in n && (!hasKeys(n.proof, ['kind', 'binding']) || !KINDS.has(n.proof.kind) ||
            !bounded(n.proof.binding, 2048))) ||
          !positive(n.number) || !validDelivery(n) ||
          n.number <= previous || n.number >= value.next || !validAnchor(n.anchor) ||
          ('original' in n && !validAnchor(n.original)) ||
          !bounded(n.request, MAX_REQUEST) || !n.request.trim()) throw unreadable();
      previous = n.number;
    }
    if (JSON.stringify(value).length > MAX_RECORD) throw unreadable();
    return value;
  }

  // Leave room for in-flight results, including while another tab is
  // carrying notes. A maximal held receipt adds at most 113 characters to
  // its note and 132 to the notebook (including the intent revision).
  function remaining(record) {
    const pending = record.notes.filter(n => n.delivery === 'unconfirmed' || n.delivery === 'checking');
    return MAX_RECORD - JSON.stringify(record).length - 256 * pending.length;
  }

  const unsent = n => !n.submitted && !n.delivery;
  const newer = (record, meta) => BigInt(record.latest ?? 0) > BigInt(meta.edition) ||
    record.notes.some(n => BigInt(n.anchor.edition) > BigInt(meta.edition));

  // One serialized read/modify/write, including the edition fence. Opening
  // an old document late must not migrate a notebook backwards, even when
  // the newer edition had no matches. Never create a notebook just to look.
  function advance(current, meta, uniqueTarget) {
    if (!current.revision || !uniqueTarget || newer(current, meta)) return current;
    const next = {...current, latest: meta.edition, revision: current.revision + 1};
    let room = remaining(next);
    if (room < 0 || !positive(next.revision)) return current;
    let changed = current.latest !== meta.edition;
    next.notes = current.notes.map(n => {
      if (!unsent(n)) return n;
      const same = n.anchor.edition === meta.edition;
      // A legacy note may gain evidence while its own edition is still
      // available. Never infer source uniqueness from a replacement.
      if ((same && n.proof) || (!same && !n.proof)) return n;
      const match = uniqueTarget(n.anchor, n.proof);
      if (!match) {
        if (!n.proof) return n;
        // Don't resurrect a target after observing a gap or ambiguity.
        const copy = {...n};
        delete copy.proof;
        changed = true;
        return copy;
      }
      const moved = {...n, ...match, ...(!same && {original: n.original ?? n.anchor})};
      const cost = JSON.stringify(moved).length - JSON.stringify(n).length;
      if (cost > room) return n; // keep the original readable and copyable
      room -= cost;
      changed = true;
      return moved;
    });
    return changed ? next : current;
  }

  function revise(current, edit, meta, uniqueTarget) {
    const {type, number, anchor, request} = edit;
    const result = {...current, latest: meta.edition, revision: current.revision + 1, notes: current.notes.slice()};
    const at = result.notes.findIndex(n => n.number === number);
    if (type === 'clear') result.notes = [];
    else if (type === 'add') {
      result.notes.push({number: result.next++, anchor, request});
    } else {
      if (at < 0) throw conflict();
      const n = result.notes[at];
      if (type === 'edit') result.notes[at] = {...n, request};
      else if (type === 'delete') result.notes.splice(at, 1);
      else if (type === 'reattach' && unsent(n)) {
        result.notes[at] = {...n, anchor, original: n.original ?? n.anchor};
        delete result.notes[at].proof;
      } else throw new Error('Could not update comments.');
      // Never turn an edited submission into another send. Retain the local
      // edit, but it can no longer represent the batch on its receipt.
      if (type === 'delete' || (type === 'edit' && request !== n.request)) {
        const receipt = n.submitted?.receipt;
        result.notes = result.notes.map(note => (receipt && note.submitted?.receipt === receipt) ||
            (note.number === n.number && n.delivery) ? {...note, delivery: 'changed'} : note);
      }
    }
    if (anchor && uniqueTarget) {
      const note = type === 'add' ? result.notes.at(-1) : result.notes[at];
      const match = uniqueTarget(anchor);
      if (match) {
        note.proof = match.proof;
        if (remaining(result) < 0) delete note.proof;
      }
    }
    if (!positive(result.next) || !positive(result.revision) || result.notes.length > MAX_NOTES ||
        remaining(result) < 0) {
      throw new RangeError('Comment limit reached. Copy your comments before clearing them.');
    }
    return result;
  }

  function connect(storage, create) {
    return new Promise((resolve, reject) => {
      let absent = false, blocked = false;
      const req = storage.open(DB_NAME, VERSION);
      req.onupgradeneeded = () => {
        if (!create || blocked) {
          absent = !create;
          req.transaction.abort();
        } else req.result.createObjectStore(STORE, {keyPath: 'notebook'});
      };
      req.onerror = () => absent ? resolve(null) : reject(req.error);
      req.onblocked = () => {
        blocked = true;
        reject(new Error('Browser storage is blocked by another tab.'));
      };
      req.onsuccess = () => {
        const db = req.result;
        if (blocked) { db.close(); return; }
        db.onversionchange = () => db.close();
        resolve(db);
      };
    });
  }

  function transaction(db, id, update) {
    if (!db) return Promise.resolve(empty(id));
    return new Promise((resolve, reject) => {
      const tx = db.transaction(STORE, update ? 'readwrite' : 'readonly');
      const store = tx.objectStore(STORE);
      const req = store.get(id.notebook);
      let value, error;
      req.onsuccess = () => {
        try {
          value = readRecord(req.result, id);
          if (update) {
            const current = value;
            value = update(current);
            if (value !== current) store.put(value);
          }
        } catch (e) {
          error = e;
          tx.abort();
        }
      };
      // Success means commit, not a put request's provisional success.
      tx.oncomplete = () => resolve(value);
      tx.onabort = () => reject(error || tx.error || new Error('Browser storage could not save comments.'));
    });
  }

  function status(anchor, meta, validateTarget) {
    if (anchor.edition !== meta.edition) {
      return BigInt(anchor.edition) > BigInt(meta.edition) ? 'From a newer version' : 'From an earlier version';
    }
    if (anchor.page !== meta.page || anchor.node === null || !validateTarget(anchor)) return 'No verified target';
    return '';
  }

  function report(meta, notes, draft, validateTarget) {
    // This is plain text. Artifact quotations are distinct from reviewer comments.
    const out = [`Comments on ${meta.title}`, `Creator: ${meta.creator} | Key: ${meta.key}`];
    function entry(title, {anchor, request}) {
      const state = status(anchor, meta, validateTarget);
      out.push('', `${title} — ${anchor.label}${state ? ` · ${state}` : ''}`,
        'Quote:', anchor.quote, 'Comment:', request);
    }
    for (const n of notes) entry(`#${n.number}`, n);
    if (draft) entry(draft.number ? `Unsaved edit of #${draft.number}` : 'Unsaved draft', draft);
    return `${out.join('\n')}\n`;
  }

  function element(tag, content, className) {
    const el = document.createElement(tag);
    if (content !== undefined) el.textContent = content;
    if (className) el.className = className;
    return el;
  }

  function mount(meta, {validateTarget, uniqueTarget, requestPick, markTarget, clearTarget, savedChanged,
      canShowTarget, showTarget, submit}) {
    const id = identity(meta);
    const button = element('button', 'Comments');
    button.type = 'button';
    button.setAttribute('aria-haspopup', 'dialog');
    button.setAttribute('aria-controls', 'demi-notebook');
    button.setAttribute('aria-expanded', 'false');

    let db, snapshot = empty(id), loading = true, busy = false, failure = '';
    let popup, backdrop, invoker, inertFrameHost, showingList = false;
    let draft, reattach, warned = false, editorMarked = false;
    let reveal, referenceButtons = [], submissionMessage = '', needsReload = false;
    // Only the page that observed acceptance knows the action. Receipt
    // records and the HTTP response stay unchanged for old notebooks.
    let acceptedHere;
    const changed = () => Boolean(draft && draft.request !== draft.initial);
    const notifySaved = () => savedChanged(snapshot.notes.map(note => note.anchor));
    function clearEditorMark(force = false) {
      if (!editorMarked && !force) return;
      editorMarked = false;
      clearTarget();
    }
    const withDraftHelp = text => {
      if (!draft) return text;
      return `${text === conflict().message ? 'Comments changed in another tab.' : text} ${TAB_ONLY}`;
    };
    const unload = event => { event.preventDefault(); event.returnValue = true; };
    function warnOnClose() {
      const needed = busy || changed();
      if (warned === needed) return;
      if (needed) window.addEventListener('beforeunload', unload);
      else window.removeEventListener('beforeunload', unload);
      warned = needed;
    }

    function guardNewEditor(dialog) {
      // A frame tap can produce mousedown/click on the newly painted editor,
      // without a pointerdown here. Don't steal textarea focus or run Cancel.
      // After the next real press, native controls need no special handling.
      let waiting = true;
      dialog.addEventListener('pointerdown', e => { if (e.isTrusted) waiting = false; }, true);
      dialog.addEventListener('mousedown', e => { if (waiting) e.preventDefault(); }, true);
      dialog.addEventListener('click', e => {
        if (waiting && e.detail > 0) { e.preventDefault(); e.stopPropagation(); }
      }, true); // detail zero is native keyboard/assistive activation.
    }

    function wireBackdrop(surface) {
      let start, released;
      surface.addEventListener('pointerdown', e => {
        if (!e.isTrusted) return;
        released = false;
        start = e.isPrimary && e.button === 0 ? e : null;
      });
      for (const type of ['pointercancel', 'lostpointercapture', 'pointerleave', 'pointermove', 'pointerup']) {
        surface.addEventListener(type, e => {
          if (!e.isTrusted || start?.pointerId !== e.pointerId) return;
          const near = Math.hypot(e.clientX - start.clientX, e.clientY - start.clientY) <= BACKDROP_TAP_DISTANCE;
          if (type === 'pointermove' && near) return;
          // Under implicit capture e.target can still be the backdrop even over the editor.
          released = type === 'pointerup' && near && e.button === 0 && document.elementFromPoint(e.clientX, e.clientY) === surface;
          start = null;
        });
      }
      // Even an unaccompanied compatibility mousedown can blur the editor.
      surface.addEventListener('mousedown', e => e.preventDefault());
      surface.addEventListener('click', e => {
        if (!e.isTrusted) return;
        start = null;
        if (released) { released = false; dismiss(); }
      });
    }

    const canAct = (event, button) => event.isTrusted && !busy && !button.disabled;
    const action = (label, fn) => {
      const b = element('button', label);
      b.type = 'button';
      b.addEventListener('click', event => { if (canAct(event, b)) fn(); });
      return b;
    };
    const primaryAction = (label, fn) => {
      const b = action(label, fn);
      b.className = 'notebook-primary';
      return b;
    };
    const actions = (...buttons) => {
      const group = element('div', undefined, 'notebook-actions');
      group.append(...buttons);
      return group;
    };
    const endActions = (...buttons) => {
      const group = actions(...buttons);
      group.className += ' notebook-actions-end';
      return group;
    };
    const feedback = (text = '') => {
      const statusLine = element('p', text, 'notebook-status');
      statusLine.setAttribute('role', 'status');
      return statusLine;
    };
    const quotation = text => {
      const quote = element('blockquote', text, 'notebook-quote');
      quote.dir = 'auto';
      return quote;
    };
    function anchorDetails(anchor) {
      const node = element('div');
      node.append(element('p', anchor.label), quotation(anchor.quote));
      return node;
    }

    function cancelReveal() {
      const attempt = reveal;
      reveal = null;
      attempt?.abort();
    }
    function hideReferences() {
      for (const {control, plain} of referenceButtons) {
        const heldFocus = document.hasFocus() && document.activeElement === control;
        control.replaceWith(plain);
        if (heldFocus) {
          plain.tabIndex = -1;
          plain.focus({preventScroll: true});
        }
      }
      referenceButtons = [];
    }
    function dismiss(restoreFocus = true) {
      if (!popup) return;
      cancelReveal();
      referenceButtons = [];
      clearEditorMark();
      backdrop.remove();
      popup.remove();
      popup = backdrop = null;
      if (inertFrameHost) inertFrameHost.inert = false;
      inertFrameHost = null;
      button.setAttribute('aria-expanded', 'false');
      if (restoreFocus) {
        if (draft && !draft.number && !changed()) draft = null;
        const fallback = invoker?.tagName === 'IFRAME' ? document.getElementById('comment-mode') : button;
        (invoker?.isConnected ? invoker : fallback ?? button).focus();
      }
      invoker = null;
    }
    function paint(title) {
      cancelReveal();
      referenceButtons = [];
      showingList = false;
      if (!popup) {
        backdrop = element('div', undefined, 'notebook-backdrop');
        backdrop.setAttribute('aria-hidden', 'true');
        wireBackdrop(backdrop);
        popup = element('section', undefined, 'demi-notebook');
        if (invoker?.tagName === 'IFRAME') guardNewEditor(popup);
        popup.id = 'demi-notebook';
        popup.setAttribute('role', 'dialog');
        popup.setAttribute('aria-labelledby', 'demi-notebook-heading');
        // Keep focus in trusted chrome while the opaque iframe is covered.
        const host = document.getElementById('review-app');
        if (host && !host.inert) {
          host.inert = true;
          inertFrameHost = host;
        }
        document.body.append(backdrop, popup);
        button.setAttribute('aria-expanded', 'true');
      }
      const header = element('header', undefined, 'notebook-header');
      const heading = element('h2', title);
      heading.id = 'demi-notebook-heading';
      heading.tabIndex = -1;
      header.append(heading);
      popup.replaceChildren(header);
      heading.focus();
      return header;
    }

    const ready = (async () => {
      try {
        db = await connect(window.indexedDB, false);
        try {
          let carried = 0;
          snapshot = await transaction(db, id, current => {
            const next = advance(current, meta, uniqueTarget);
            carried = next.notes.filter((n, i) => n.anchor.edition !== current.notes[i].anchor.edition).length;
            return next;
          });
          if (carried) {
            submissionMessage = `Reattached ${carried} unsent ${carried === 1 ? 'comment' : 'comments'} to unchanged targets.`;
          }
        } catch {
          // A failed automatic write must not hide the previous notebook.
          snapshot = await transaction(db, id);
          submissionMessage = 'Could not update saved targets. Use Copy all before reloading.';
        }
        if (newer(snapshot, meta)) failure = conflict().message;
      } catch { failure = 'Saved comments could not be opened. Existing data was not overwritten.'; }
      loading = false;
      notifySaved();
      if (popup && showingList) list();
    })();

    async function commit(edit, message) {
      busy = true;
      warnOnClose();
      message.textContent = 'Saving…';
      try {
        await ready;
        if (failure) throw new Error(failure);
        if (!db) db = await connect(window.indexedDB, true);
        snapshot = await transaction(db, id, current => {
          if (newer(current, meta) || JSON.stringify(current) !== JSON.stringify(snapshot)) throw conflict();
          return revise(current, edit, meta, uniqueTarget);
        });
      } catch (e) {
        const limit = e instanceof RangeError;
        const reason = limit || (e instanceof Error && e.name === 'Error') ? e.message : 'Browser storage could not save the change.';
        if (!limit) failure = reason;
        message.textContent = withDraftHelp(reason);
        return false;
      } finally {
        busy = false;
        warnOnClose();
      }
      if (!needsReload) submissionMessage = '';
      notifySaved();
      return true;
    }

    function copyControls(header, saved, unsaved) {
      const message = feedback();
      const output = element('div');
      let copying = false;
      const legacyCopy = text => {
        if (typeof document.execCommand !== 'function') return false;
        const buffer = element('textarea', undefined, 'notebook-copy-buffer');
        buffer.readOnly = true;
        buffer.tabIndex = -1;
        buffer.value = text;
        output.append(buffer);
        try {
          buffer.focus({preventScroll: true});
          buffer.select();
          return document.execCommand('copy') === true;
        } catch { return false; }
        finally {
          buffer.remove();
          if (copy.isConnected) copy.focus({preventScroll: true});
        }
      };
      const copy = action('Copy all', async () => {
        if (copying) return;
        copying = true;
        message.textContent = '';
        output.replaceChildren();
        const text = report(meta, saved, unsaved, validateTarget);
        let copied = false;
        try {
          const clipboard = window.isSecureContext && window.navigator.clipboard;
          if (typeof clipboard?.writeText === 'function') {
            await clipboard.writeText(text);
            copied = true;
          } else {
            // Use the still-synchronous trusted click on plain HTTP.
            copied = legacyCopy(text);
          }
        } catch {
          // The browser decides whether the legacy command is still permitted.
          if (copy.isConnected) copied = legacyCopy(text);
        }
        copying = false;
        if (!copy.isConnected) return;
        message.textContent = copied ? 'Copied.' : 'Not copied. Copy the selected text manually.';
        if (copied) return;
        const manual = element('textarea', undefined, 'notebook-report');
        manual.setAttribute('aria-label', 'Exact text to copy');
        manual.rows = 8;
        manual.readOnly = true;
        manual.value = text;
        output.append(manual);
        manual.focus();
        manual.select();
      });
      header.append(copy);
      popup.append(message, output);
    }

    function reference(note, listed, plain, message) {
      let attempt;
      const control = action(note.anchor.label, () => {
        cancelReveal();
        // Some touch browsers don't focus a clicked button. Establish focus
        // synchronously on the trusted action, not after opening the rendition.
        control.focus({preventScroll: true});
        const active = new AbortController();
        reveal = attempt = active;
        const current = () => reveal === active && showingList && control.isConnected && document.hasFocus() &&
          document.activeElement === control && snapshot === listed && !busy && !failure;
        const fail = reason => {
          if (!current()) return;
          reveal = null;
          message.textContent = withDraftHelp(reason);
        };
        message.textContent = 'Checking saved reference…';
        if (!showTarget(note.anchor, {
          signal: active.signal,
          current,
          async verify() {
            if (!current()) return false;
            let reason;
            try {
              const persisted = await transaction(db, id);
              if (persisted.revision === listed.revision && JSON.stringify(persisted) === JSON.stringify(listed)) {
                return current();
              }
              reason = conflict().message;
            } catch { reason = unreadable().message; }
            if (current()) {
              fail(reason);
              failure = reason;
              hideReferences();
            }
            return false;
          },
          close() {
            if (!current()) return false;
            dismiss(false);
            return true;
          },
          fail,
        })) fail('The comment reference is unavailable.');
      });
      control.className = 'notebook-reference';
      control.setAttribute('aria-label', `Show reference for #${note.number}: ${note.anchor.label}`);
      control.addEventListener('blur', () => {
        if (!attempt || reveal !== attempt) return;
        cancelReveal();
        message.textContent = '';
      });
      referenceButtons.push({control, plain});
      return control;
    }

    async function reconcileBatch(sent, receipt, kind, revisionRequested) {
      // Snapshot was committed before the request. Order receipts by that
      // intent, not response arrival or the edition open in another tab.
      const intent = snapshot.revision;
      const exact = new Map(sent.map(n => [n.number, JSON.stringify(n)]));
      let matched = false;
      snapshot = await transaction(db, id, current => {
        const notes = current.notes.flatMap(n => {
          if (exact.get(n.number) !== JSON.stringify(n)) return [n];
          matched = true;
          if (receipt?.status === 'accepted') return [];
          const next = {...n};
          delete next.delivery;
          delete next.batchSize;
          if (receipt) next.submitted = receipt;
          else delete next.revisionRequested; // definitive refusal of a new send
          // A known held batch may be checked while its retry is still in
          // flight. Keep its exact membership so a later check can finish.
          if (receipt?.status === 'held' || (receipt?.status === 'received' && n.submitted)) {
            next.batchSize = sent.length;
          }
          return [next];
        });
        if (!matched) return current;
        // A late reply may settle only its exact intent, never replace a
        // more recent receipt or grant an old tab the new revision to edit.
        const result = {...current, notes, revision: current.revision + 1};
        if (kind === 'check') {
          // Looking up an older batch isn't a new delivery intent.
          if (receipt.receipt === current.lastSubmission?.receipt) result.lastSubmission = receipt;
          // Enriching a legacy batch with its count must not spend room
          // reserved for a send that is still in flight in another tab.
          if (remaining(result) < Math.min(0, remaining(current))) throw new RangeError('Notebook full.');
        } else if (receipt && intent > (current.lastIntent ?? 0)) {
          result.lastSubmission = receipt;
          result.lastIntent = intent;
        }
        return readRecord(result, id);
      });
      if (newer(snapshot, meta)) failure = conflict().message;
      if (receipt) {
        const latest = snapshot.lastSubmission?.receipt === receipt.receipt && snapshot.lastSubmission.status === receipt.status;
        const text = receiptText(receipt, revisionRequested);
        if (latest && receipt.status === 'accepted') acceptedHere = {receipt: receipt.receipt, revisionRequested};
        if (!matched && !latest) submissionMessage = `${text} Local comments were changed in another tab.`;
        else if (!matched) submissionMessage = 'Local comments were changed in another tab.';
        else if (!latest) submissionMessage = text;
      }
      notifySaved();
    }

    function batchControl(listed, batch, description, kind) {
      const known = kind !== 'send' ? batch[0].submitted : null;
      const attempt = known?.attempt ?? 0;
      const notes = batch.map(({number, anchor, request}) => ({number, anchor, request}));
      const numbers = new Set(batch.map(n => n.number));
      const result = feedback();
      const limits = new Set();
      // Both initial actions use the same exact notes, but different intent.
      // Recovery must use the journaled intent (legacy absence = comments only).
      const alternatives = kind === 'send' ? [true, false] : [batch[0].revisionRequested === true];
      const controls = [];
      for (const revisionRequested of alternatives) {
        const body = JSON.stringify({notes, ...(revisionRequested && {revision: true})});
        if (new TextEncoder().encode(body).length > 64 * 1024) {
          limits.add('Review exceeds 64 KiB. Use Copy all before shortening or deleting comments.');
          continue;
        }
        const intent = kind !== 'check' && {...listed, revision: listed.revision + 1,
          notes: listed.notes.map(n => !numbers.has(n.number) ? n :
            {...n, delivery: kind === 'retry' ? 'checking' : 'unconfirmed',
              ...(revisionRequested && {revisionRequested: true})})};
        if (intent && remaining(intent) < 0) {
          limits.add('Not enough room to save a receipt. Use Copy all before shortening or deleting comments.');
          continue;
        }
        const label = kind === 'retry' ? 'Retry delivery' : kind === 'check' ? 'Check receipt' :
          revisionRequested ? 'Request revision' : 'Send comments only';
        const control = (kind === 'send' && revisionRequested ? primaryAction : action)(
          label, () => deliver(control, body, intent, revisionRequested));
        controls.push(control);
      }
      if (controls.length) popup.append(element('p', `Edition ${meta.edition} · ${description}`), actions(...controls), result);
      for (const reason of limits) popup.append(feedback(reason));

      async function deliver(control, body, intent, revisionRequested) {
        if (!control.isConnected || listed !== snapshot || needsReload) return;
        busy = true;
        for (const button of controls) button.disabled = true;
        warnOnClose();
        result.textContent = kind === 'check' ? 'Checking receipt…' : 'Sending feedback…';
        submissionMessage = '';
        try {
          const exactList = current => {
            if (JSON.stringify(current) !== JSON.stringify(listed)) throw conflict();
          };
          let sent = batch;
          try {
            if (kind === 'check') exactList(await transaction(db, id));
            else {
              // Record intent before the request. Losing the response or closing
              // the tab must not make the batch eligible for another send.
              snapshot = await transaction(db, id, current => {
                exactList(current);
                return readRecord(intent, id);
              });
              sent = snapshot.notes.filter(n => numbers.has(n.number));
            }
          } catch (e) {
            failure = e.message === conflict().message ? e.message :
              'Could not verify and save the review in this browser. No feedback request was made.';
            return;
          }
          const options = kind === 'check' ? {receipt: known.receipt} :
            kind === 'retry' ? {retry: `${known.receipt}:${attempt}`} : undefined;
          const response = await submit(body, options);
          if (response.status === 409) {
            needsReload = true;
            submissionMessage = 'Feedback was refused: the edition, comments, or receipt may have changed. Reload and check Demi. Saved comments stay in this browser. Save or copy drafts before reloading.';
            if (kind === 'send') await reconcileBatch(sent, null, kind);
            return;
          }
          if (response.status !== 200) throw new Error();
          const receipt = await response.json();
          if (!validReceipt(receipt) || (known && receipt.receipt !== known.receipt) ||
              (known && receipt.status === 'held' && (receipt.attempt ?? 0) < attempt + (kind === 'retry' ? 1 : 0))) {
            throw new Error();
          }
          // Clear only exact accepted notes. Never overwrite a local edit or
          // pull another draft into the accepted/held/unconfirmed batch.
          try { await reconcileBatch(sent, receipt, kind, revisionRequested); }
          catch {
            failure = `${receiptText(receipt, revisionRequested)} Could not update local comments. Check Demi before sending again.`;
          }
        } catch {
          if (!needsReload) submissionMessage = kind === 'send' ?
            'Submission unconfirmed. Check Demi before sending more feedback. These comments remain here.' :
            'Delivery unconfirmed. Use Check receipt to look up this review without sending it again.';
        } finally {
          busy = false;
          warnOnClose();
          if (popup && showingList) list();
        }
      }
    }

    function submitControls(listed) {
      if (!submit || failure || draft || reattach || needsReload) return;
      const current = n => !status(n.anchor, meta, validateTarget);
      const numbers = batch => batch.map(n => `#${n.number}`).join(', ');
      const recoverable = new Map();
      for (const n of listed.notes) {
        if (n.submitted?.status !== 'held' && !(n.submitted?.status === 'received' && n.batchSize)) continue;
        const group = recoverable.get(n.submitted.receipt);
        if (group) group.push(n);
        else recoverable.set(n.submitted.receipt, [n]);
      }
      for (const batch of recoverable.values()) {
        const first = batch[0], attempt = first.submitted.attempt ?? 0;
        const inProgress = first.submitted.status === 'received';
        const review = `${first.revisionRequested ? 'revision request' : 'comments'} (${numbers(batch)})`;
        const eligible = batch.every(n => current(n) && n.delivery !== 'changed' &&
          n.submitted.status === first.submitted.status && n.batchSize === first.batchSize &&
          n.revisionRequested === first.revisionRequested && (n.submitted.attempt ?? 0) === attempt) &&
          (!first.batchSize || first.batchSize === batch.length);
        if (!eligible) {
          popup.append(feedback(`Cannot retry ${numbers(batch)}. Retry requires all the unchanged comments from the current edition. Check Demi or use Copy all.`));
        } else if (inProgress) {
          batchControl(listed, batch,
            `Delivery unconfirmed for ${review}. Check the receipt again without sending feedback.`, 'check');
        } else if (!first.batchSize || batch.some(n => n.delivery === 'checking')) {
          // Legacy data has no batch count. Verify with the read-only exact
          // receipt endpoint before allowing Retry, just as for a lost reply.
          const description = first.batchSize ?
            `Last retry unconfirmed for ${review}. Check the receipt without sending feedback again.` :
            `Older held review (${numbers(batch)}). Check the receipt to verify the original batch before you retry. This won't send feedback.`;
          batchControl(listed, batch, description, 'check');
        } else if (attempt < MAX_ATTEMPT) {
          batchControl(listed, batch,
            `Delivery held for ${review}. Check Demi for the creating agent (${meta.creator}): ` +
            'resolve an open decision or held input, resume a stopped agent, or wait for compaction, an active attach, or a ' +
            'coordination change to finish. Then retry this exact batch as external feedback.', 'retry');
        } else {
          popup.append(feedback(`Cannot retry ${numbers(batch)}. Check Demi or use Copy all.`));
        }
      }
      const pending = listed.notes.filter(n => unsent(n) && current(n));
      if (pending.length) batchControl(listed, pending,
        `For ${numbers(pending)}: Request revision lets the creating agent (${meta.creator}) publish a changed edition. ` +
        'Send comments only does not.', 'send');
    }

    function list(message = '', focusClear = false) {
      clearEditorMark();
      const header = paint('Comments');
      showingList = true;
      if (loading) { popup.append(feedback('Opening saved comments…')); return; }
      const unsaved = changed() && draft.request.trim() ? draft : null;
      if (snapshot.notes.length || unsaved) copyControls(header, snapshot.notes, unsaved);
      if (message) popup.append(feedback(message));
      if (snapshot.lastSubmission) {
        const intent = acceptedHere?.receipt === snapshot.lastSubmission.receipt ? acceptedHere.revisionRequested : undefined;
        popup.append(feedback(receiptText(snapshot.lastSubmission, intent)));
      }
      if (submissionMessage) popup.append(feedback(submissionMessage));
      if (failure) popup.append(feedback(withDraftHelp(failure)));
      if (draft) {
        popup.append(element('p', `Draft — ${draft.anchor.label}`),
          actions(action('Resume draft', () => editor()), action('Cancel', () => {
            draft = null;
            warnOnClose();
            list();
          })));
      }
      if (reattach) {
        popup.append(element('p', reattach.anchor ? 'Reattachment not yet saved.' :
          `Pick a new target for #${reattach.number} on the page.`),
          actions(...(reattach.anchor ? [action('Review new target', confirmReattach)] : []),
            action('Cancel reattachment', () => { reattach = null; list(); })));
      }
      const revealMessage = feedback();
      popup.append(revealMessage);
      const saved = element('ol', undefined, 'notebook-list');
      saved.setAttribute('role', 'list');
      const listed = snapshot;
      submitControls(listed);
      for (const n of listed.notes) {
        const item = element('li');
        const row = element('div', undefined, 'notebook-row');
        const state = status(n.anchor, meta, validateTarget);
        if (!draft && !reattach) {
          const edit = action('✎', () => {
            draft = {number: n.number, anchor: n.anchor, request: n.request, initial: n.request};
            editor();
          });
          edit.className = 'notebook-pencil';
          edit.setAttribute('aria-label', `Edit #${n.number}`);
          row.append(edit);
        }
        row.append(element('strong', `#${n.number}`));
        const plain = element('strong', n.anchor.label);
        row.append(!state && !failure && showTarget && canShowTarget?.()
          ? reference(n, listed, plain, revealMessage) : plain);
        const request = quotation(n.request);
        request.className += ' notebook-request';
        item.append(row, request);
        if (state) item.append(element('p', state));
        if (n.delivery === 'changed') item.append(element('p', 'This submitted batch changed. Kept locally.'));
        else if (n.delivery === 'unconfirmed') item.append(element('p', 'Submission unconfirmed. Kept locally; check Demi.'));
        else if (n.submitted) item.append(element('p', n.submitted.receipt === listed.lastSubmission?.receipt
          ? 'Included in the last review.' : receiptText(n.submitted)));
        if (!draft && !reattach && !failure && unsent(n) && state && meta.available && requestPick) {
          item.append(action(`Reattach #${n.number}…`, () => {
            reattach = {number: n.number};
            dismiss();
            if (requestPick() === false) {
              reattach = null;
              invoker = button;
              list('Comment mode is unavailable.');
            }
          }));
        }
        saved.append(item);
      }
      if (snapshot.notes.length && !draft?.number) {
        const clear = action('Clear comments', confirmClear);
        popup.append(clear);
        if (focusClear) clear.focus();
      }
      if (snapshot.notes.length) popup.append(saved);
      else if (!draft) popup.append(element('p', 'No comments yet.'));
    }

    function confirmClear() {
      paint('Are you sure?');
      const result = feedback();
      const yes = primaryAction('Yes', async () => {
        if (await commit({type: 'clear'}, result)) {
          clearEditorMark(true);
          reattach = null;
          if (popup) list('Saved comments cleared.');
        }
      });
      const cancel = action('Cancel', () => list('', true));
      popup.append(endActions(cancel, yes), result);
      cancel.focus();
    }

    function confirmDelete() {
      const number = draft.number;
      paint(`Delete comment #${number}?`);
      if (changed()) popup.append(feedback('Unsaved edits to this comment will also be discarded.'));
      const result = feedback();
      const yes = primaryAction('Yes', async () => {
        if (await commit({type: 'delete', number}, result)) {
          clearEditorMark(snapshot.notes.length === 0);
          draft = null;
          warnOnClose();
          if (popup) list('Comment deleted.');
        }
      });
      const cancel = action('Cancel', () => editor());
      popup.append(actions(cancel, yes), result);
      cancel.focus();
    }

    function markEditorAnchor(anchor) {
      if (markTarget && !status(anchor, meta, validateTarget)) {
        editorMarked = markTarget(anchor) || editorMarked;
      }
    }

    function editor(message = '') {
      markEditorAnchor(draft.anchor);
      const header = paint(draft.number ? `Edit comment #${draft.number}` : 'Add comment');
      const value = element('textarea', undefined, 'notebook-editor');
      value.rows = 4;
      value.maxLength = MAX_REQUEST;
      value.value = draft.request;
      value.setAttribute('aria-label', 'Comment');
      const result = feedback(message || (failure ? withDraftHelp(failure) : 'Save before reloading.'));
      let canCopy = false;
      function offerCopy() {
        if (!canCopy && header.isConnected) {
          copyControls(header, snapshot.notes, draft);
          canCopy = true;
        }
      }
      async function saveComment() {
        const request = draft.request;
        if (!bounded(request, MAX_REQUEST) || !request.trim()) {
          result.textContent = `Enter a nonblank comment of at most ${MAX_REQUEST} characters.`;
          value.focus();
          return;
        }
        const {number, anchor} = draft;
        value.disabled = true;
        const edit = number ? {type: 'edit', number, request} : {type: 'add', anchor, request};
        if (await commit(edit, result)) {
          draft = null;
          warnOnClose();
          if (popup) {
            if (number) list('Comment saved.');
            else dismiss();
          }
        } else offerCopy();
        value.disabled = false;
      }
      const save = primaryAction('Save', saveComment);
      save.setAttribute('aria-keyshortcuts', 'Meta+Enter');
      save.title = 'Meta+Enter (⌘ on Mac, Super on Linux)';
      value.addEventListener('keydown', event => {
        if (!canAct(event, save) || document.activeElement !== value || event.defaultPrevented ||
            event.isComposing || event.repeat || event.key !== 'Enter' || !event.metaKey ||
            event.ctrlKey || event.altKey || event.shiftKey) return;
        event.preventDefault();
        saveComment();
      });
      value.addEventListener('input', () => { draft.request = value.value; warnOnClose(); });
      const cancel = action('Cancel', () => {
        const editing = draft.number;
        draft = null;
        warnOnClose();
        if (editing) list();
        else dismiss();
      });
      const buttons = [];
      if (draft.number) {
        const remove = action('Delete', confirmDelete);
        remove.className = 'notebook-delete';
        buttons.push(remove);
      }
      const controls = endActions(...buttons, cancel, save);
      popup.append(anchorDetails(draft.anchor), value, controls, result);
      if (failure) offerCopy();
      value.focus();
    }

    function confirmReattach() {
      const {number, anchor} = reattach;
      const note = snapshot.notes.find(n => n.number === number);
      markEditorAnchor(anchor);
      paint(`Reattach #${number}?`);
      const result = feedback();
      popup.append(element('h3', 'Saved target'), anchorDetails(note.anchor),
        element('h3', 'New target'), anchorDetails(anchor),
        actions(action(`Reattach #${number}`, async () => {
          if (status(anchor, meta, validateTarget)) {
            result.textContent = 'This target can no longer be verified. Keep the saved target and try again.';
            return;
          }
          if (await commit({type: 'reattach', number, anchor}, result)) {
            reattach = null;
            if (popup) list('Comment reattached.');
          }
        }), action('Keep saved target', () => { reattach = null; list(); })), result);
    }

    function add(target, from) {
      // A queued frame message must not change an open editor or its focus.
      if (popup || busy) return;
      invoker = from ?? button;
      if (draft) { editor('Resume this draft before choosing another target.'); return; }
      if (reattach?.anchor) { confirmReattach(); return; }
      let anchor;
      try { anchor = capture(meta, target, validateTarget); }
      catch (e) {
        paint('Target unavailable');
        popup.append(feedback(e.message));
        return;
      }
      if (reattach) {
        reattach.anchor = anchor;
        confirmReattach();
        return;
      }
      draft = {anchor, request: '', initial: ''};
      editor();
    }
    button.addEventListener('click', event => {
      if (!event.isTrusted) return;
      if (popup) dismiss();
      else if (!busy) { invoker = button; list(); }
    });
    document.addEventListener('keydown', event => {
      if (!popup || !event.isTrusted || event.defaultPrevented || event.isComposing || event.key !== 'Escape') return;
      event.preventDefault();
      dismiss();
    });
    return Object.freeze({button, add, dismiss, hideReferences});
  }

  window.DemiNotebook = Object.freeze({mount});
})();
