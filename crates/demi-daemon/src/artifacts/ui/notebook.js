(() => {
  'use strict';

  const VERSION = 1;
  const DB_NAME = 'Demi artifact notebooks';
  const STORE = 'notebooks';
  const OMITTED = '[private link omitted]';
  const TAB_ONLY = 'Copy your draft before closing this tab.';
  const MAX_NOTES = 128;
  const MAX_RECORD = 256 * 1024;
  const MAX_REQUEST = 4096;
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

  const validReceipt = r => hasKeys(r, ['receipt', 'status']) &&
    bounded(r.receipt, 32) && /^[\w-]{32}$/.test(r.receipt) &&
    ['received', 'accepted', 'held'].includes(r.status);

  function receiptText({receipt, status}) {
    const outcome = status === 'accepted' ? 'Sent to the agent or queued.' :
      status === 'held' ? 'Delivery held. Check Demi.' : 'Delivery unconfirmed. Check Demi.';
    return `Review saved. ${outcome} Receipt ${receipt}`;
  }

  function readRecord(value, id) {
    if (value === undefined) return empty(id);
    if (!hasKeys(value, ['v', 'notebook', 'creator', 'key', 'revision', 'next', 'notes'], ['lastSubmission']) ||
        ('lastSubmission' in value && !validReceipt(value.lastSubmission)) ||
        value.v !== VERSION || !Object.keys(id).every(k => id[k] === value[k]) ||
        !positive(value.revision) || !positive(value.next) || !Array.isArray(value.notes) ||
        value.notes.length > MAX_NOTES) throw unreadable();
    let previous = 0;
    for (const n of value.notes) {
      if (!hasKeys(n, ['number', 'anchor', 'request'], ['original', 'submitted']) || !positive(n.number) ||
          ('submitted' in n && !validReceipt(n.submitted)) ||
          n.number <= previous || n.number >= value.next || !validAnchor(n.anchor) ||
          ('original' in n && !validAnchor(n.original)) ||
          !bounded(n.request, MAX_REQUEST) || !n.request.trim()) throw unreadable();
      previous = n.number;
    }
    if (JSON.stringify(value).length > MAX_RECORD) throw unreadable();
    return value;
  }

  function revise(current, edit) {
    const {type, number, anchor, request} = edit;
    const result = {...current, revision: current.revision + 1, notes: current.notes.slice()};
    const at = result.notes.findIndex(n => n.number === number);
    if (type === 'clear') result.notes = [];
    else if (type === 'add') {
      result.notes.push({number: result.next++, anchor, request});
    } else {
      if (at < 0) throw conflict();
      const n = result.notes[at];
      if (type === 'edit') result.notes[at] = {...n, request};
      else if (type === 'delete') result.notes.splice(at, 1);
      else if (type === 'reattach') result.notes[at] = {...n, anchor, original: n.original ?? n.anchor};
      else throw new Error('Could not update comments.');
      if (type === 'reattach' || (type === 'edit' && request !== n.request)) delete result.notes[at].submitted;
    }
    if (!positive(result.next) || !positive(result.revision) || result.notes.length > MAX_NOTES ||
        JSON.stringify(result).length > MAX_RECORD) {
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
            value = update(value);
            store.put(value);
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
    if (anchor.edition !== meta.edition) return 'From an earlier version';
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

  function mount(meta, {validateTarget, requestPick, markTarget, clearTarget, savedChanged,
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
    let reveal, referenceButtons = [], submissionMessage = '';
    const changed = () => Boolean(draft && draft.request !== draft.initial);
    const notifySaved = () => savedChanged(snapshot.notes.map(note => note.anchor));
    function clearEditorMark(force = false) {
      if (!editorMarked && !force) return;
      editorMarked = false;
      clearTarget();
    }
    const withDraftHelp = text => draft ? `${text} ${TAB_ONLY}` : text;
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

    const action = (label, fn) => {
      const b = element('button', label);
      b.type = 'button';
      b.addEventListener('click', event => { if (event.isTrusted && !busy && !b.disabled) fn(); });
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
        snapshot = await transaction(db, id);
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
          if (current.revision !== snapshot.revision) throw conflict();
          return revise(current, edit);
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
      submissionMessage = '';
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

    function submitControls(listed) {
      if (!submit || failure || draft || reattach) return;
      const pending = listed.notes.filter(n => !n.submitted && !status(n.anchor, meta, validateTarget));
      if (!pending.length) return;
      const body = JSON.stringify({notes: pending.map(({number, anchor, request}) => ({number, anchor, request}))});
      if (new TextEncoder().encode(body).length > 64 * 1024) {
        popup.append(feedback('Review exceeds 64 KiB. Shorten it or use Copy all.'));
        return;
      }
      const result = feedback();
      const send = primaryAction('Submit and continue', async () => {
        if (!send.isConnected || listed !== snapshot) return;
        busy = true;
        send.disabled = true;
        warnOnClose();
        result.textContent = 'Submitting…';
        submissionMessage = '';
        try {
          // Confirm the exact set visible on click, including edits from other tabs.
          const persisted = await transaction(db, id);
          if (JSON.stringify(persisted) !== JSON.stringify(listed)) {
            failure = conflict().message;
            return;
          }
          const response = await submit(body);
          if (response.status === 409) {
            submissionMessage = 'This version is no longer current. Reload and check your comments.';
            return;
          }
          if (response.status !== 200) throw new Error();
          const receipt = await response.json();
          if (!validReceipt(receipt)) throw new Error();
          // Remove accepted notes only. Keep held and unconfirmed comments
          // available for copying without mixing them into the next batch.
          try {
            snapshot = await transaction(db, id, current => {
              const sent = new Map(pending.map(n => [n.number, JSON.stringify(n)]));
              const notes = current.notes.flatMap(n => {
                if (sent.get(n.number) !== JSON.stringify(n)) return [n];
                return receipt.status === 'accepted' ? [] : [{...n, submitted: receipt}];
              });
              return readRecord({...current, notes, revision: current.revision + 1, lastSubmission: receipt}, id);
            });
            notifySaved();
          } catch {
            failure = `${receiptText(receipt)} Could not update local comments. Check Demi before sending again.`;
          }
        } catch {
          submissionMessage = 'Submission unconfirmed. Retry the unchanged review to check for a receipt.';
        } finally {
          busy = false;
          warnOnClose();
          if (popup && showingList) list();
        }
      });
      popup.append(element('p', `Send ${pending.map(n => '#' + n.number).join(', ')} to the creating agent (${meta.creator}) for follow-up.`),
        actions(send), result);
    }

    function list(message = '', focusClear = false) {
      clearEditorMark();
      const header = paint('Comments');
      showingList = true;
      if (loading) { popup.append(feedback('Opening saved comments…')); return; }
      const unsaved = changed() && draft.request.trim() ? draft : null;
      if (snapshot.notes.length || unsaved) copyControls(header, snapshot.notes, unsaved);
      if (message) popup.append(feedback(message));
      if (snapshot.lastSubmission) popup.append(feedback(receiptText(snapshot.lastSubmission)));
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
        if (n.submitted) item.append(element('p', n.submitted.receipt === listed.lastSubmission?.receipt
          ? 'Included in the last review.' : receiptText(n.submitted)));
        if (!draft && !reattach && state && meta.available && requestPick) {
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
      paint(draft.number ? `Edit comment #${draft.number}` : 'Add comment');
      const value = element('textarea', undefined, 'notebook-editor');
      value.rows = 4;
      value.maxLength = MAX_REQUEST;
      value.value = draft.request;
      value.setAttribute('aria-label', 'Comment');
      const result = feedback(message || (failure ? withDraftHelp(failure) : ''));
      const save = primaryAction('Save', async () => {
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
        }
        value.disabled = false;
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
