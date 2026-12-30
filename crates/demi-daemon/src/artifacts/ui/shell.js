(() => {
  'use strict';

  const { MAX_NODES, MAX_TEXT, nodeAt, selectionQuote, logicalLines } =
    typeof module === 'object' && module.exports ? require('./policy.js') : DemiReviewPolicy;
  const NAMES = Object.freeze({
    heading: 'Heading', paragraph: 'Paragraph', 'list-item': 'List item', quote: 'Quotation',
    code: 'Code block', cell: 'Cell', section: 'Section', figure: 'Figure', line: 'Line',
  });
  const int = Number.isSafeInteger;
  const bounded = (s, limit) => typeof s === 'string' && s.length <= limit;

  function parseMetadata(value) {
    if (!bounded(value, 270_000)) return null;
    let meta;
    try { meta = JSON.parse(value); } catch { return null; }
    if (!meta || meta.v !== 1 || typeof meta.available !== 'boolean' ||
        !bounded(meta.page, 240) || !/^[A-Za-z0-9_.\/-]+$/.test(meta.page) ||
        meta.page.split('/').length > 8 || !meta.page.split('/').every((part) =>
          part && part.length <= 64 && !part.startsWith('.')) ||
        !bounded(meta.edition, 19) || !/^[1-9][0-9]*$/.test(meta.edition) ||
        BigInt(meta.edition) > 9223372036854775807n ||
        !bounded(meta.notebook, 34) || !/^N_[A-Za-z0-9_-]{32}$/.test(meta.notebook) ||
        !bounded(meta.creator, 128) || !meta.creator || !bounded(meta.key, 128) || !meta.key ||
        !bounded(meta.title, 512) || !Array.isArray(meta.nodes) || meta.nodes.length > MAX_NODES ||
        (!meta.available && meta.nodes.length !== 0)) return null;
    let nextLine = 1;
    for (let i = 0; i < meta.nodes.length; i++) {
      const node = meta.nodes[i];
      if (!node || node.id !== i + 1 || !bounded(node.tag, 16) || !/^[a-z][a-z0-9]*$/.test(node.tag) ||
          typeof node.kind !== 'string' || !Object.hasOwn(NAMES, node.kind) || !bounded(node.text, MAX_TEXT) ||
          !int(node.ordinal) || node.ordinal < 1 || node.ordinal > MAX_NODES ||
          !(node.parent === null || (int(node.parent) && node.parent >= 1 && node.parent < node.id)) ||
          !(node.heading == null || bounded(node.heading, MAX_TEXT)) ||
          !(node.shape == null || (bounded(node.shape, 43) && /^[\w-]{43}$/.test(node.shape))) ||
          !(node.digest == null || (bounded(node.digest, 128) && /^[a-f0-9]+$/.test(node.digest)))) return null;
      if (node.kind === 'line' ? node.line !== nextLine++ || node.text.includes('\n') : node.line != null) return null;
      Object.freeze(node);
    }
    if (nextLine > 1 && nextLine !== meta.nodes.length + 1) return null;
    Object.freeze(meta.nodes);
    return Object.freeze(meta);
  }

  const nodeName = (node) => `${NAMES[node.kind]} ${node.line ?? node.ordinal}`;
  const label = (node) => node.heading
    ? `${node.heading.length <= 160 ? node.heading : 'Long heading'} › ${nodeName(node)}` : nodeName(node);

  function wholeTarget(meta, id) {
    const node = nodeAt(meta.nodes, id);
    if (!node) return null;
    return { node: id, kind: node.kind, label: label(node), quote: node.text,
      ...(node.digest ? { digest: node.digest } : {}) };
  }

  function selectionTarget(meta, id, start, end, maxLength) {
    const node = nodeAt(meta.nodes, id);
    const quote = selectionQuote(node, start, end, maxLength);
    if (quote === null) return null;
    return { node: id, kind: 'selection', label: `Selection in ${label(node)}`,
      quote, context: node.text, start, end };
  }

  function linesTarget(meta, from, through) {
    const lines = logicalLines(id => nodeAt(meta.nodes, id), from, through);
    if (!lines) return null;
    const quote = lines.map(line => line.text).join('\n');
    return { node: from, kind: 'lines', label: from === through ? `Logical line ${from}` :
      `Logical lines ${from}–${through}`, quote, from, through };
  }

  function resolveTarget(meta, target) {
    if (!target || (target.page != null && target.page !== meta.page) ||
        (target.edition != null && target.edition !== meta.edition)) return null;
    // The stored-anchor check retains the notebook's larger quote bound.
    // A rendered proposal or show command still has the channel's range cap.
    const expected = target.kind === 'lines' ? linesTarget(meta, target.from, target.through) :
      target.kind === 'selection' ? selectionTarget(meta, target.node, target.start, target.end, MAX_TEXT) :
        wholeTarget(meta, target.node);
    return expected && ['node', 'kind', 'label', 'quote', 'context', 'start', 'end', 'from', 'through', 'digest']
      .every((key) => key === 'context'
        ? (target.context ?? '') === (expected.context ?? '')
        : (target[key] ?? undefined) === expected[key]) ? expected : null;
  }

  function resolveAnchor(meta, target) {
    if (!meta.available || !target || target.page !== meta.page || target.edition !== meta.edition) return null;
    return resolveTarget(meta, target);
  }

  // Establish uniqueness on the original edition as well as on the new
  // one. Count all matching blocks *before* checking structure: two copies
  // don't become safe because one kept its heading, ID or formatting.
  function uniqueTarget(meta, anchor, proof) {
    const same = anchor.edition === meta.edition;
    if (!meta.available || anchor.page !== meta.page || anchor.node === null ||
        (same ? !resolveAnchor(meta, anchor) : !proof || BigInt(anchor.edition) >= BigInt(meta.edition))) return null;
    const kind = same ? nodeAt(meta.nodes, anchor.node).kind : proof.kind;
    const text = anchor.kind === 'selection' ? anchor.context : anchor.quote;
    if (!text?.trim() && kind !== 'figure') return null;
    let found;
    for (const node of meta.nodes) {
      if (node.kind !== kind) continue;
      if (anchor.kind === 'lines') {
        if (linesTarget(meta, node.id, node.id + anchor.through - anchor.from)?.quote !== text) continue;
      } else if (node.text !== text) continue;
      if (found) return null;
      found = node;
    }
    // Plain text is already an exact sequence of indexed logical lines.
    // A flattened HTML/Markdown quote cannot prove unchanged markup, links,
    // text runs, section contents or media. Older indexes lack this evidence.
    if (!found || (kind !== 'line' && !found.shape) || (kind === 'figure' && !found.digest)) return null;
    const binding = a => JSON.stringify([found.shape, found.tag, a.page, a.edition, a.node,
      a.kind, a.label, a.source, a.start, a.end, a.from, a.through]);
    if (!same && proof.binding !== binding(anchor)) return null;

    const id = found.id;
    const target = anchor.kind === 'lines' ? linesTarget(meta, id, id + anchor.through - anchor.from) :
      anchor.kind === 'selection' ? selectionTarget(meta, id, anchor.start, anchor.end, MAX_TEXT) : wholeTarget(meta, id);
    if (!target || target.kind !== anchor.kind || target.quote !== anchor.quote ||
        target.context !== anchor.context || target.digest !== anchor.digest) return null;
    const next = same ? anchor : {...target, page: meta.page, edition: meta.edition, source: anchor.source};
    return {anchor: next, proof: {kind, binding: binding(next)}};
  }

  function savedNodes(meta, anchors) {
    const nodes = new Set();
    for (const anchor of anchors) {
      const target = resolveAnchor(meta, anchor);
      if (!target) continue;
      if (target.kind === 'lines') {
        for (let id = target.from; id <= target.through; id++) nodes.add(id);
      } else nodes.add(target.node);
    }
    return [...nodes];
  }

  function mount(root, controls, read, meta, bearer) {
    const viewer = window.DemiReviewChannel;
    const label = document.createElement('label');
    label.className = 'review-mode';
    const mode = document.createElement('input');
    mode.id = 'comment-mode';
    mode.type = 'checkbox';
    const canPick = meta.available && meta.nodes.length !== 0 && typeof viewer?.mount === 'function';
    mode.disabled = !canPick;
    label.append(mode, 'Comment mode');

    const status = document.createElement('span');
    status.className = 'review-status';
    status.setAttribute('role', 'status');
    const useSelection = document.createElement('button');
    useSelection.type = 'button';
    useSelection.className = 'review-selection';
    useSelection.textContent = 'Comment on selection';
    useSelection.hidden = true;
    root.append(useSelection);
    const revealError = 'The comment reference could not be shown.';
    let current = null, reveal = null, saved = [];

    const notebook = window.DemiNotebook?.mount(meta, {
      validateTarget: target => Boolean(resolveAnchor(meta, target)),
      uniqueTarget: (anchor, proof) => uniqueTarget(meta, anchor, proof),
      submit(body, {retry, receipt} = {}) {
        const headers = {'Content-Type': 'application/json'};
        if (retry !== undefined && receipt !== undefined) throw new Error('Feedback retry and check are separate actions.');
        if (retry !== undefined) headers['X-Demi-Feedback-Retry'] = retry;
        if (receipt !== undefined) headers['X-Demi-Feedback-Receipt'] = receipt;
        // Older daemons ignore these headers on the ordinary submit route.
        const operation = retry !== undefined ? '/retry' : receipt !== undefined ? '/receipt' : '';
        return window.fetch(`/feedback/${bearer}/${meta.edition}${operation}`, {
          method: 'POST', mode: 'same-origin', credentials: 'omit', redirect: 'error', referrerPolicy: 'origin',
          headers, body,
        });
      },
      canShowTarget: () => !mode.disabled,
      showTarget(target, lease) {
        const anchor = resolveAnchor(meta, target);
        if (!anchor || mode.disabled || reveal || !lease.current()) return false;
        const request = {anchor, lease, session: current, fromRead: !current};
        request.cancel = () => finishReveal(request);
        reveal = request;
        lease.signal.addEventListener('abort', request.cancel, {once: true});
        if (current?.ready) void sendReveal(request);
        else if (!current) void bindReveal(request);
        return true;
      },
      savedChanged(anchors) {
        saved = savedNodes(meta, anchors);
        if (mode.checked && current?.ready) current.channel.saved(saved);
      },
      markTarget(target) {
        if (!mode.checked || !current?.ready) return false;
        const anchor = resolveAnchor(meta, target);
        return Boolean(anchor && current.channel.mark(anchor.node));
      },
      clearTarget() {
        if (mode.checked && current?.ready) current.channel.clear();
      },
      requestPick() {
        if (mode.disabled) return false;
        // Only an explicit reattach action requests focus. If still connecting,
        // do not move focus after the user has continued somewhere else.
        if (current?.ready) current.host.firstElementChild?.focus();
        else {
          mode.focus();
          start(true);
        }
        return Boolean(current);
      },
    });
    if (!notebook) {
      mode.disabled = true;
      status.textContent = 'Comments are unavailable.';
    }
    controls.append(label);
    if (notebook) controls.append(notebook.button);
    controls.append(status);

    function setProposal(session, target) {
      session.proposal = target;
      useSelection.hidden = !target && !session.capture;
    }
    function finishReveal(request, message = '') {
      if (!request || reveal !== request) return;
      reveal = null;
      request.lease.signal.removeEventListener('abort', request.cancel);
      const {session} = request;
      if (session && current === session) {
        if (session.provisional) stop(session);
        else if (request.fromRead && request.sent && message) {
          const frame = session.host.firstElementChild;
          const heldFocus = frame && document.hasFocus() && document.activeElement === frame;
          stop(session);
          if (heldFocus) notebook.button.focus({preventScroll: true});
        }
      }
      if (request.sent) status.textContent = message;
      else if (message) request.lease.fail(message);
    }
    const ownsReveal = request => reveal === request && current === request.session && request.lease.current();

    async function bindReveal(request) {
      // Don't leave Read or bind a frame on the strength of an out-of-date list.
      if (await request.lease.verify() && ownsReveal(request)) start(false, request);
      else finishReveal(request);
    }
    async function sendReveal(request) {
      // Re-read after binding, even if Read already checked before opening it.
      if (!ownsReveal(request) || !await request.lease.verify() || !ownsReveal(request)) {
        finishReveal(request);
        return;
      }
      const {anchor, session, lease} = request;
      const frame = session.host.firstElementChild;
      if (!frame || !session.ready) {
        finishReveal(request, revealError);
        return;
      }
      // The success path owns the dismissal. Nothing in the ACK may refocus
      // the frame, which may have scrolled or lost focus in the meantime.
      lease.signal.removeEventListener('abort', request.cancel);
      if (!lease.close()) { finishReveal(request); return; }
      request.sent = true;
      if (session.provisional) activate(session);
      if (reveal !== request || current !== session) return;
      session.capture = null;
      setProposal(session, null);
      status.textContent = '';
      frame.focus({preventScroll: true});
      if (reveal !== request || current !== session) return;
      if (document.activeElement !== frame || !document.hasFocus()) {
        finishReveal(request, revealError);
        return;
      }
      const accepted = anchor.kind === 'selection' ? session.channel.show(anchor.node, {start: anchor.start, end: anchor.end}) :
        anchor.kind === 'lines' ? session.channel.show(anchor.node, {through: anchor.through}) :
        session.channel.show(anchor.node);
      if (!accepted) finishReveal(request, revealError);
    }
    function activate(session) {
      session.provisional = false;
      mode.checked = true;
      read.hidden = true;
      session.host.hidden = false;
      status.textContent = '';
      session.channel.saved(saved);
    }
    function stop(session, reason) {
      // Invalidate the old session before closing its transport. Late messages
      // cannot open an editor after disabling/re-enabling mode or leaving.
      current = null;
      finishReveal(reveal, reason);
      session?.channel?.destroy();
      session?.host.remove();
      useSelection.hidden = true;
      read.hidden = false;
      mode.checked = false;
    }
    function start(focusFrame = false, request = null) {
      if (mode.disabled) return;
      if (current) {
        if (focusFrame) current.focusFrame = true;
        return;
      }
      const host = document.createElement('div');
      host.className = 'review-rendition';
      host.hidden = true;
      root.append(host);
      const session = { host, focusFrame, ready: false, provisional: Boolean(request) };
      current = session;
      if (request) request.session = session;
      else {
        mode.checked = true;
        status.textContent = 'Opening comment mode…';
      }

      const isCurrent = () => current === session && (mode.checked || session.provisional);
      const ready = () => isCurrent() && session.ready && !session.provisional;
      session.channel = viewer.mount({
        host, url: `/v/${bearer}/${meta.edition}/${meta.page}`,
        page: `${meta.notebook}:entry`, edition: meta.edition, nodeAt: id => nodeAt(meta.nodes, id),
        onState(state, hadFrameFocus, diagnostic) {
          if (!isCurrent()) return;
          if (state !== 'ready') {
            const showing = Boolean(reveal?.sent && reveal.session === session);
            stop(session, revealError);
            mode.disabled = true;
            notebook.hideReferences();
            // Only recover focus actually lost when this rendition was removed.
            if (showing && hadFrameFocus && document.hasFocus() && document.activeElement === document.body) {
              notebook.button.focus({preventScroll: true});
            }
            const summary = showing ? revealError : 'Comment mode is unavailable.';
            status.textContent = `${summary} ${diagnostic} Save or copy drafts before reloading.`;
            return;
          }
          session.ready = true;
          if (!session.provisional) activate(session);
          if (isCurrent() && reveal?.session === session) void sendReveal(reveal);
          if (isCurrent() && session.focusFrame && document.activeElement === mode) host.firstElementChild?.focus();
        },
        onPick(id) {
          if (!ready() || reveal?.sent) return;
          const target = wholeTarget(meta, id);
          if (target) notebook.add({ ...target, source: 'rendered' }, host.firstElementChild ?? mode);
        },
        onSelection(range) {
          if (ready() && !reveal?.sent) setProposal(session, range && selectionTarget(meta, range.node, range.start, range.end));
        },
        onShow({node, visible}) {
          if (!ready() || !reveal?.sent || reveal.session !== session || reveal.anchor.node !== node) return;
          // The frame's exact outline/highlight is the success indication. Do
          // not change header geometry or focus after its viewport witness.
          finishReveal(reveal, visible ? '' : revealError);
        },
      });
    }

    mode.addEventListener('click', event => {
      if (!event.isTrusted) { event.preventDefault(); return; }
      const enable = mode.checked;
      notebook?.dismiss();
      if (enable) start();
      else {
        stop(current);
        status.textContent = '';
      }
    });
    useSelection.addEventListener('blur', () => {
      if (!current) return;
      current.capture = null;
      setProposal(current, current.proposal);
    });
    useSelection.addEventListener('click', event => {
      if (!event.isTrusted || !mode.checked || !current?.ready || !current.proposal || current.capture) return;
      const session = current;
      const proposal = session.proposal;
      const request = {};
      session.capture = request;
      useSelection.focus();
      const unavailable = () => {
        setProposal(session, null);
        status.textContent = 'Selection changed. Select the text again.';
      };
      if (!session.channel.captureSelection(range => {
        if (current !== session || !mode.checked || session.capture !== request ||
            document.activeElement !== useSelection) return;
        session.capture = null;
        // A candidate snapshot alone never supplies an anchor. Compare the
        // fresh reply to the exact selection the trusted action requested.
        if (session.proposal !== proposal || !range || range.node !== proposal.node ||
            range.start !== proposal.start || range.end !== proposal.end) return unavailable();
        setProposal(session, null);
        status.textContent = '';
        notebook.add({ ...proposal, source: 'rendered' }, session.host.firstElementChild ?? mode);
      }) && current === session) {
        session.capture = null;
        unavailable();
      }
    });
    window.addEventListener('pagehide', () => {
      stop(current);
      status.textContent = '';
    });
  }

  if (typeof module === 'object' && module.exports) {
    module.exports = { parseMetadata, wholeTarget, selectionTarget, linesTarget, resolveTarget, uniqueTarget, savedNodes };
    return;
  }
  const root = document.getElementById('review-app');
  const controls = document.getElementById('review-controls');
  const read = document.getElementById('read-frame');
  const data = document.querySelector('textarea#review-data[hidden]');
  const path = /^\/r\/([A-Za-z0-9_-]{32})\/$/.exec(window.location.pathname);
  const meta = data && parseMetadata(data.value);
  // Keep the original inert preview if annotation metadata is absent/invalid.
  if (root && controls && read && meta && path) mount(root, controls, read, meta, path[1]);
})();
