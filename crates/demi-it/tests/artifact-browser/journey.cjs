'use strict';

const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { createServer: httpServer, get, request } = require('node:http');
const { createServer: tcpServer } = require('node:net');
const { join } = require('node:path');
const { setTimeout: sleep } = require('node:timers/promises');

const [chrome, directory, phase, readHref, adapterPort, expectedCreator] = process.argv.slice(2);
const downstream = new URL(readHref);
assert.match(downstream.href, /^http:\/\/127\.0\.0\.1:\d+\/r\/[A-Za-z0-9_-]{32}\/$/);
const reloadEntry = { 'reload-md': 'review.md', 'reload-html': 'review.html' }[phase];
assert(reloadEntry || ['desktop', 'current-phone', 'phone', 'native', 'markdown', 'feedback-held', 'feedback-retry'].includes(phase));
const bearer = downstream.pathname.split('/')[2];
const feedbackPath = `/feedback/${bearer}`;
const feedbackRoute = phase === 'feedback-held' ? `${feedbackPath}/1` :
  phase === 'feedback-retry' ? `${feedbackPath}/1/retry` : null;
const feedbackRoutes = reloadEntry ? [`${feedbackPath}/1`, `${feedbackPath}/2`] : [feedbackRoute];
const shellTitle = phase === 'markdown' ? 'Large Markdown review' : reloadEntry ? 'Reload review' :
  phase.startsWith('feedback-') ? 'Browser feedback review' : 'Deployment review';
const currentPhone = phase === 'current-phone';
const phone = currentPhone || phase === 'phone', secure = phase === 'native';
const hostname = secure ? downstream.hostname : 'review.example.test';
const read = new URL(downstream);
const requestProblems = [];
const feedbackRequests = [];
const feedbackBodies = [];
const failedStylesheets = new Set();
let blocked = [];
let stylesheetGate;
let checkpoint = 'browser launch';

// The fixture daemon binds only to loopback. Present that fixture under an
// inert DNS name mapped back to loopback, without touching DNS, /etc/hosts or
// the daemon's authority checks. Translate only the fixture authority, CSP
// origin and the bootstrap's data-origin attribute, not any script bytes.
async function originAdapter(req, res) {
  const readRequest = req.method === 'GET' &&
    new RegExp(`^/(?:r|a|b|v)/${bearer}/[A-Za-z0-9/_.-]*$`).test(req.url);
  const feedbackRequest = req.method === 'POST' && feedbackRoutes.includes(req.url);
  if (req.headers.host !== read.host || (!readRequest && !feedbackRequest)) {
    res.writeHead(404).end();
    return;
  }
  if (feedbackRequest) {
    const headers = { ...req.headers, host: downstream.host, origin: downstream.origin };
    const upstream = request({ hostname: downstream.hostname, port: downstream.port,
      path: req.url, method: 'POST', headers, agent: false }, incoming => {
      res.writeHead(incoming.statusCode, incoming.headers);
      incoming.pipe(res);
    });
    upstream.on('error', () => res.destroy());
    req.on('error', () => upstream.destroy());
    res.on('close', () => upstream.destroy());
    req.pipe(upstream);
    return;
  }
  const gate = stylesheetGate;
  if (gate && req.url === `/v/${bearer}/1/media/review.css`) {
    gate.arrived = true;
    await gate.resume;
    if (res.destroyed) return;
  }
  const upstream = get({ hostname: downstream.hostname, port: downstream.port,
    path: req.url, agent: false }, incoming => {
    const headers = { ...incoming.headers };
    if (headers['content-security-policy']) headers['content-security-policy'] =
      headers['content-security-policy'].replaceAll(downstream.origin, read.origin);
    if (incoming.statusCode !== 200 || !req.url.startsWith(`/v/${bearer}/`) ||
      !headers['content-type']?.startsWith('text/html')) {
      res.writeHead(incoming.statusCode, headers);
      incoming.pipe(res);
      return;
    }
    let body = '';
    incoming.setEncoding('utf8');
    incoming.on('data', part => { body += part; });
    incoming.on('end', () => {
      const attr = ` data-origin="${downstream.origin}">`;
      if (body.split(attr).length !== 2) {
        res.writeHead(502).end('Missing or ambiguous fixture origin');
        return;
      }
      body = body.replace(attr, ` data-origin="${read.origin}">`);
      headers['content-length'] = Buffer.byteLength(body);
      res.writeHead(incoming.statusCode, headers).end(body);
    });
  });
  upstream.on('error', () => res.destroy());
  res.on('close', () => upstream.destroy());
}

// CDP on inherited descriptors 3 and 4; no public TCP debugging endpoint.
function connect(child) {
  const pending = new Map();
  const contexts = new Map();
  const clicks = new Map();
  const stylesheetRequests = new Set();
  const key = (session, context) => `${session}/${context}`;
  let serial = 0;
  let chunk = '';
  let failed;
  const fail = error => {
    failed ??= error;
    for (const { reject } of pending.values()) reject(error);
    pending.clear();
  };
  child.on('error', fail);
  child.on('exit', (code, signal) => fail(new Error(`Chromium exited: ${code ?? signal}`)));
  child.stdio[3].on('error', fail);
  child.stdio[4].on('error', fail);
  function send(method, params = {}, sessionId) {
    if (failed) return Promise.reject(failed);
    const id = ++serial;
    const promise = new Promise((resolve, reject) => pending.set(id, { resolve, reject, method }));
    child.stdio[3].write(`${JSON.stringify({ id, method, params, sessionId })}\0`);
    return promise;
  }
  const autoAttach = { autoAttach: true, waitForDebuggerOnStart: true, flatten: true,
    filter: [{ type: 'iframe' }] };
  function receive(message) {
    const { id, result, error, method, params, sessionId } = message;
    if (id !== undefined) {
      const command = pending.get(id);
      if (!command) return;
      pending.delete(id);
      if (error) command.reject(new Error(`${command.method}: ${error.message}`));
      else command.resolve(result);
      return;
    }
    if (method === 'Target.attachedToTarget' && sessionId) {
      const sub = params.sessionId;
      Promise.all([send('Runtime.enable', {}, sub), send('Network.enable', {}, sub),
        send('Target.setAutoAttach', autoAttach, sub)])
        .then(() => send('Network.setBlockedURLs', { urls: blocked }, sub))
        .then(() => send('Runtime.runIfWaitingForDebugger', {}, sub))
        .catch(fail);
    } else if (method === 'Target.detachedFromTarget' || method === 'Runtime.executionContextsCleared') {
      for (const [id, context] of contexts) {
        if (context.session === (params?.sessionId ?? sessionId)) contexts.delete(id);
      }
    } else if (method === 'Runtime.executionContextCreated' && params.context.auxData?.isDefault) {
      const c = params.context;
      contexts.set(key(sessionId, c.id), { session: sessionId, id: c.id, frame: c.auxData.frameId });
    } else if (method === 'Runtime.executionContextDestroyed') {
      contexts.delete(key(sessionId, params.executionContextId));
    } else if (method === 'Runtime.bindingCalled' && params.name === '__demiItClick') {
      const { token, trusted, matched, hit } = JSON.parse(params.payload);
      clicks.set(token, { trusted, matched, hit });
    } else if (method === 'Network.requestWillBeSent') {
      const { url, method } = params.request;
      const expectedFeedbackPost = method === 'POST' && feedbackRoutes.includes(new URL(url).pathname);
      if (!url.startsWith(read.origin + '/') || (method !== 'GET' && !expectedFeedbackPost)) {
        requestProblems.push(`${method} ${url}`);
      }
      if (expectedFeedbackPost) {
        feedbackRequests.push(url);
        feedbackBodies.push(params.request.postData);
      }
      if (blocked.includes(url)) stylesheetRequests.add(key(sessionId, params.requestId));
    } else if (method === 'Network.loadingFailed' && params.blockedReason === 'inspector' &&
      stylesheetRequests.has(key(sessionId, params.requestId))) {
      failedStylesheets.add(params.requestId);
    }
  }
  child.stdio[4].setEncoding('utf8');
  child.stdio[4].on('data', bytes => {
    chunk += bytes;
    let end;
    while ((end = chunk.indexOf('\0')) >= 0) {
      const packet = chunk.slice(0, end);
      chunk = chunk.slice(end + 1);
      try { receive(JSON.parse(packet)); } catch (error) { fail(error); }
    }
  });
  return { send, autoAttach, contexts, clicks };
}

async function until(what, predicate) {
  checkpoint = what;
  for (let end = Date.now() + 8000; Date.now() < end;) {
    const value = await predicate();
    if (value) return value;
    await sleep(35);
  }
  throw new Error(`Timed out waiting for ${what}`);
}

async function exercise(cdp) {
  const { send, autoAttach, contexts, clicks } = cdp;
  const { targetId } = await send('Target.createTarget', { url: 'about:blank' });
  const { sessionId: root } = await send('Target.attachToTarget', { targetId, flatten: true });
  const call = (method, params) => send(method, params, root);
  await call('Page.enable');
  await call('Page.bringToFront');
  await call('Target.setAutoAttach', autoAttach);
  await call('Runtime.enable');
  await call('Runtime.addBinding', { name: '__demiItClick' });
  await call('Network.enable', { maxPostDataSize: 64 * 1024 });
  const { frameTree: { frame: { id: rootFrame } } } = await call('Page.getFrameTree');
  const viewport = width => call('Emulation.setDeviceMetricsOverride', {
    width, height: phone ? 844 : 900, deviceScaleFactor: 1, mobile: phone,
  });
  await viewport(phone ? 320 : 1280);
  if (phone) await call('Emulation.setTouchEmulationEnabled', { enabled: true });

  async function evaluate(expression, context) {
    try {
      const value = await send('Runtime.evaluate', {
        expression, contextId: context?.id, returnByValue: true, awaitPromise: true,
      }, context?.session ?? root);
      if (value.exceptionDetails) throw new Error(value.exceptionDetails.exception?.description ?? value.exceptionDetails.text);
      return value.result.value;
    } catch (error) {
      if (/context.*(not found|destroyed)|Cannot find context|Session with given id not found/i.test(error.message)) return;
      throw error;
    }
  }
  const shell = evaluate;
  function inFrame(kind, expression) {
    return async () => {
      for (const context of contexts.values()) {
        if (context.frame === rootFrame) continue;
        const result = await evaluate(`location.pathname.startsWith(${JSON.stringify(kind)}) && (${expression})`, context);
        if (result !== undefined && result !== false) return result;
      }
    };
  }
  const waitText = text => until(text, () => shell(`document.body?.innerText.includes(${JSON.stringify(text)})`));
  const popover = '#demi-notebook[role="dialog"]';
  const editor = 'textarea.notebook-editor';
  const report = 'textarea.notebook-report[readonly]';
  const mode = `document.querySelector('#comment-mode')`;
  const rendition = `document.querySelector('#review-app iframe[sandbox="allow-scripts"]')`;
  const passive = `document.querySelector('iframe#read-frame[title="Artifact preview"][sandbox=""]')`;
  const vis = `?.checkVisibility({visibilityProperty:true, opacityProperty:true})`;
  const control = text => `Array.from(document.querySelectorAll('button,summary')).find(e =>
    e.textContent.trim() === ${JSON.stringify(text)} && !e.disabled && e${vis})`;
  const noPopover = `!document.querySelector(${JSON.stringify(popover)})`;
  const closed = () => until('no comment popover', () => shell(noPopover));
  const active = selector => shell(`document.activeElement?.matches(${JSON.stringify(selector)})`);
  const editButton = number => `document.querySelector('button[aria-label="Edit #${number}"]')`;
  const clickEdit = number => clickControl(editButton(number), `Edit #${number}`);
  const anchorButton = row => `document.querySelector('.notebook-list li:nth-child(${row}) button.notebook-reference:not(:disabled)')`;
  async function notes(expected) {
    await until(`${expected.length} saved comments with exact reviewer text`, () => shell(`(() => {
      const actual = [...document.querySelectorAll('#demi-notebook .notebook-list li .notebook-request')]
        .map(e => e.textContent);
      const expected = ${JSON.stringify(expected)};
      return actual.length === expected.length && actual.every((text, i) => text === expected[i]);
    })()`));
  }
  async function anchored(text) {
    await until(`editor anchored to ${text}`, () => shell(`(() => {
      const e = document.querySelector(${JSON.stringify(popover)});
      return e && e.querySelector(${JSON.stringify(editor)}) &&
        e.querySelector('blockquote.notebook-quote')?.textContent === ${JSON.stringify(text)};
    })()`));
    assert.equal(await shell(`document.querySelectorAll(${JSON.stringify(popover)}).length`), 1);
    assert.equal(await shell(`Boolean(${control('Enclosing target')})`), false);
    assert(await shell(`(() => {
      const dialog = document.querySelector(${JSON.stringify(popover)});
      const field = dialog.querySelector(${JSON.stringify(editor)});
      return field.getAttribute('aria-label') === 'Comment' &&
        !dialog.innerText.split('\\n').some(line => line.trim() === 'Comment');
    })()`), 'editor has an accessible name without a redundant visible Comment label');
    assert(await shell(`(() => {
      const cancel = ${control('Cancel')}, save = ${control('Save')};
      if (!cancel || !save) return false;
      const a = cancel.getBoundingClientRect(), b = save.getBoundingClientRect();
      const fill = getComputedStyle(save).backgroundColor;
      return a.right <= b.left && a.top < b.bottom && b.top < a.bottom &&
        fill !== 'rgba(0, 0, 0, 0)' && fill !== getComputedStyle(cancel).backgroundColor;
    })()`), 'the filled Save action sits to the right of Cancel');
  }

  // Real pointer input: wait for a stationary hit point, dispatch once, and
  // verify trusted delivery rather than calling element.click() in the page.
  let clickToken = 0;
  async function stablePoint(expression, label, token = null) {
    checkpoint = `stationary, unobscured ${label}`;
    const point = await shell(`new Promise(resolve => {
      let node, previous, steady = 0, hit, position;
      const deadline = performance.now() + 5000;
      const measure = () => {
        const e = ${expression};
        if (e !== node) {
          node = e; previous = undefined; steady = 0;
          if (e) e.scrollIntoView({block:'nearest', inline:'nearest', behavior:'instant'});
        } else if (e) {
          const r = e.getBoundingClientRect();
          const x = Math.round(r.x + r.width / 2), y = Math.round(r.y + r.height / 2);
          const center = document.elementFromPoint(x, y);
          hit = center?.tagName;
          position = [r.x,r.y,r.width,r.height,visualViewport.offsetLeft,visualViewport.offsetTop].join(',');
          steady = position === previous ? steady + 1 : 0;
          previous = position;
          if (steady >= 2 && e.contains(center) && r.width > 0 && r.height > 0) {
            const token = ${JSON.stringify(token)};
            if (token !== null) document.addEventListener('click', event => {
              window.__demiItClick(JSON.stringify({token, trusted:event.isTrusted,
                matched:e.contains(event.target), hit:event.target?.tagName}));
            }, {capture:true, once:true, passive:true});
            resolve({x, y, left:r.left + e.clientLeft, top:r.top + e.clientTop});
            return;
          }
        }
        if (performance.now() > deadline) resolve({missing:!e, hit, position,
          controls:[...document.querySelectorAll('button')].filter(e => e.getClientRects().length)
            .map(e => e.textContent.trim()).slice(-20)});
        else requestAnimationFrame(measure);
      };
      requestAnimationFrame(measure);
    })`);
    if (!point || !Number.isFinite(point.x)) throw new Error(`${checkpoint}: ${JSON.stringify(point)}`);
    return point;
  }
  const mouse = (type, { x, y }, pressed = false) => call('Input.dispatchMouseEvent', {
    type, x, y, button: type === 'mouseMoved' ? (pressed ? 'left' : 'none') : 'left',
    buttons: pressed ? 1 : 0, clickCount: type === 'mouseMoved' ? 0 : 1,
  });
  async function activate({ x, y }) {
    if (phone) {
      await call('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x, y }] });
      await call('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    } else {
      await mouse('mouseMoved', { x, y });
      await mouse('mousePressed', { x, y }, true);
      await mouse('mouseReleased', { x, y });
    }
  }
  async function clickControl(expression, label) {
    const token = ++clickToken;
    await activate(await stablePoint(expression, label, token));
    const click = await until(`trusted click delivery to ${label}`, () => clicks.get(token));
    clicks.delete(token);
    assert(click.trusted && click.matched, `Wrong click delivery to ${label}: ${JSON.stringify(click)}`);
  }
  const click = text => clickControl(control(text), text);
  const key = async (key, windowsVirtualKeyCode, code = key) => {
    for (const type of ['rawKeyDown', 'keyUp']) await call('Input.dispatchKeyEvent', {
      type, key, code, windowsVirtualKeyCode,
    });
  };
  async function replaceField(selector, text) {
    const field = JSON.stringify(selector);
    if (!await active(selector)) await clickControl(`document.querySelector(${field})`, selector);
    await until(`focus on ${selector}`, () => active(selector));
    await shell('document.activeElement.select()');
    await call('Input.insertText', { text });
    assert.equal(await shell(`document.querySelector(${field})?.value`), text);
  }
  async function navigate(url) {
    const navigation = await call('Page.navigate', { url: url.href });
    assert.equal(navigation.errorText, undefined);
  }
  async function reload() {
    const asOpened = await shell('performance.timeOrigin');
    await call('Page.reload', { ignoreCache: true });
    await until('fresh document after reload', () => shell(`performance.timeOrigin > ${asOpened}`));
  }
  async function framePoint(expression, kind = '/v/') {
    // In-frame scrolling must come from real browser/owner input.
    const outer = await stablePoint(kind === '/v/' ? rendition : passive, 'artifact frame');
    const inner = await until('visible point in frame', inFrame(kind, expression));
    return { x: outer.left + inner.x, y: outer.top + inner.y };
  }
  const center = selector => `(() => {
    const e = document.querySelector(${JSON.stringify(selector)}), r = e?.getBoundingClientRect();
    const x = r?.left + r?.width / 2, y = r?.top + r?.height / 2;
    return e?.contains(document.elementFromPoint(x,y)) && {x,y};
  })()`;
  const targetSelectors = { opening: '#opening', chart: 'figure', heading: 'h1' };
  const targets = { opening: center('#opening'), chart: center('figure img'), heading: center('h1') };
  const readMarks = inFrame('/v/', `Object.fromEntries(Object.entries(${JSON.stringify(targetSelectors)}).map(([key, selector]) => {
    const css = getComputedStyle(document.querySelector(selector));
    // Compare painted styles, not the controller's private state or colors.
    return [key, css.outlineStyle === 'none' || css.outlineWidth === '0px'
      ? 'none' : css.outlineStyle + ':' + css.outline];
  }))`);
  const noMark = 'none';
  const isStored = mark => mark.startsWith('dashed:');
  const isHover = mark => mark.startsWith('dotted:');
  const isChosen = mark => mark.startsWith('solid:');
  const marksWhen = (what, matches) => until(what, async () => {
    const marks = await readMarks();
    return marks && matches(marks) && marks;
  });
  const frameScroll = inFrame('/v/', `({x:scrollX, y:scrollY})`);
  const targetPoint = target => framePoint(targets[target]);
  async function firstChoice(target, previousMark = noMark) {
    const point = await targetPoint(target), before = await frameScroll();
    await activate(point);
    const marks = await marksWhen(`first ${phase} choice paints ${target}`, m =>
      isChosen(m[target]) && m[target] !== previousMark);
    // A frame style is synchronous with the gesture listener; dialog creation
    // can be on a later message task. Also catch a delayed/compatibility click.
    await sleep(200);
    assert(await shell(noPopover), `first ${phase} choice of ${target} must not open a dialog`);
    assert.deepEqual(await frameScroll(), before, `first ${phase} choice of ${target} must not scroll`);
    return marks;
  }
  const pick = async target => activate(await targetPoint(target));
  const selected = 'sample';
  const draft = 'Clarify “the threshold” — café ☕.\n\nKeep /examples/criterion?x=1#detail and https://example.invalid/guide as typed.';
  const edit = 'Quantify the threshold — café ☕.\n\nReference /examples/criterion?x=1#detail as typed.';
  const figureComment = 'Increase contrast on the chart.';
  const tapComment = 'Define the acceptance threshold in the opening paragraph.';
  const duplicateComment = 'Give the chart a text equivalent.';
  const reference = '#reference', exactQuote = 'exact threshold';
  const exactStart = '🧪 exact threshold or '.length;
  const rangeComment = 'Which threshold does this criterion refer to?\n\nUse <b>exact threshold</b> literally for the second occurrence.';
  const keptDraft = 'Unsaved while checking another comment’s reference.';
  const savedDesktop = [edit, figureComment, rangeComment];
  const readNotebook = () => shell(`new Promise((resolve, reject) => {
    const open = indexedDB.open('Demi artifact notebooks');
    open.onupgradeneeded = () => open.transaction.abort();
    open.onerror = () => reject(open.error);
    open.onsuccess = () => {
      const db = open.result, tx = db.transaction('notebooks');
      const records = tx.objectStore('notebooks').getAll();
      tx.oncomplete = () => { db.close(); resolve(records.result); };
      tx.onabort = () => { db.close(); reject(tx.error); };
    };
  })`);
  const referenceOffscreen = (kind = '/v/') => inFrame(kind,
    `document.querySelector('${reference}')?.getBoundingClientRect().top > innerHeight`)();
  async function exactReveal() {
    await until('verified second occurrence in exact offscreen reference, scrolled and focused, without native selection',
      inFrame('/v/', `(() => {
        const e = document.querySelector('${reference}');
        if (!document.hasFocus() || document.activeElement !== e || !getSelection().isCollapsed || !scrollY ||
            getComputedStyle(e).outlineStyle !== 'solid') return false;
        const ranges = [...(CSS.highlights.get('demi-reference') ?? [])];
        if (ranges.length !== 1) return false;
        const r = ranges[0];
        if (r.startContainer !== e.firstChild || r.endContainer !== e.firstChild ||
            r.startOffset !== ${exactStart} || r.endOffset !== ${exactStart + exactQuote.length}) return false;
        const rects = [...r.getClientRects()];
        return rects.length > 0 && rects.every(box => box.width && box.height &&
          box.top >= 0 && box.bottom <= innerHeight && box.left >= 0 && box.right <= innerWidth);
      })()`));
    await closed();
    assert(await shell(`!(${control('Comment on selection')})`), 'reveal cannot propose a selection for a new comment');
    await marksWhen('reveal retains stored marks on the other saved comments', m => isStored(m.opening) && isStored(m.chart));
    assert(await inFrame('/v/', `getComputedStyle(document.querySelector('#reference-decoy')).outlineStyle === 'none'`)(),
      'the identical earlier paragraph is not marked');
  }
  async function assertReviewerQuote() {
    assert(await shell(`(() => {
      const row = document.querySelector('.notebook-list li:nth-child(3)');
      const quote = row?.querySelector('blockquote.notebook-request');
      const anchor = ${anchorButton(3)};
      if (!quote || !anchor || quote.childElementCount || quote.textContent !== ${JSON.stringify(rangeComment)}) return false;
      const css = getComputedStyle(quote);
      return css.fontStyle === 'italic' && css.whiteSpace === 'pre-wrap' && anchor.type === 'button' &&
        anchor.getAttribute('aria-label')?.startsWith('Show reference for #3: Selection in');
    })()`), 'multiline reviewer text remains a distinct italic quotation, not part of the native anchor button');
  }
  async function enterMode() {
    await clickControl(mode, 'Comment mode');
    await until('visible exact opaque rendition', () => shell(`(${rendition})${vis} && !(${passive})${vis}`));
    const assets = await until('decoded figure and applied relative CSS in rendition', inFrame('/v/', `(() => {
      const p = document.querySelector('#opening'), img = document.querySelector('figure img');
      const color = p && getComputedStyle(p).color;
      return img?.complete && img.naturalWidth && color === 'rgb(24, 49, 84)' && {width:img.naturalWidth, color,
        link:!!document.querySelector('a[href]'), script:!!document.body.dataset.authorScriptRan,
        chrome:!!document.querySelector('button,textarea'), opaque:self.origin === 'null'};
    })()`));
    assert.deepEqual(assets, { width: 32, color: 'rgb(24, 49, 84)', link: false, script: false, chrome: false, opaque: true });
  }
  async function leaveMode() {
    await clickControl(mode, 'Comment mode off');
    await until('mode off removes rendition', () => shell(`!(${rendition}) && (${passive})${vis}`));
  }
  async function keyboardPickOpening() {
    const focus = inFrame('/v/', `document.hasFocus() &&
      document.activeElement?.matches('#opening[data-demi-node]:focus-visible')`);
    for (let i = 0; i < 16 && !await focus(); i++) await key('Tab', 9);
    assert(await focus(), 'Tab did not focus the visible indexed paragraph');
    await key('Enter', 13);
    await marksWhen('first Enter chooses the exact focused paragraph', m => isChosen(m.opening));
    assert(await shell(noPopover), 'first Enter must not open the editor');
    assert(await focus(), 'first Enter must preserve the invoking focus');
    await key('Enter', 13);
  }

  async function dragWord(selector = '#opening', from = 8, to = 14, quote = selected) {
    const boundary = offset => `(() => {
      const e = document.querySelector(${JSON.stringify(selector)}), text = e.firstChild;
      const range = document.createRange();
      range.setStart(text, ${offset}); range.collapse(true);
      const r = range.getBoundingClientRect();
      const x = r.left, y = r.top + r.height / 2;
      return e.contains(document.elementFromPoint(x, y)) && {x,y};
    })()`;
    const start = await framePoint(boundary(from)), end = await framePoint(boundary(to));
    await mouse('mouseMoved', start);
    await mouse('mousePressed', start, true);
    for (let i = 1; i <= 4; i++) await mouse('mouseMoved', { x: start.x + (end.x - start.x) * i / 4, y: end.y }, true);
    await mouse('mouseReleased', end);
    await until('trusted drag selected exact native text', inFrame('/v/', `String(getSelection()) === ${JSON.stringify(quote)}`));
    await click('Comment on selection');
  }

  const clipboardSentinel = `Clipboard unchanged (${phase})`;
  function clipboardCommand(command) {
    // CDP routes standard editing commands through Chromium's clipboard, not
    // a synthetic ClipboardEvent or a guessed markdown/export value.
    return call('Input.dispatchKeyEvent', { type: 'rawKeyDown', commands: [command] });
  }
  async function seedClipboard() {
    await shell(`(() => {
      const e = document.createElement('textarea');
      e.value = ${JSON.stringify(clipboardSentinel)};
      document.body.append(e); e.select();
      e.id = 'demi-it-sentinel';
    })()`);
    await clipboardCommand('Copy');
    await shell(`document.querySelector('#demi-it-sentinel').remove()`);
    assert.equal(await paste(), clipboardSentinel, 'private clipboard did not receive the sentinel');
  }
  async function paste() {
    await shell(`(() => {
      const previous = document.activeElement;
      const e = document.createElement('textarea');
      e.style.cssText = 'position:fixed;top:0;left:0;width:1px;height:1px;opacity:0';
      window.__demiItPaste = null;
      e.id = 'demi-it-paste';
      e.addEventListener('paste', event => {
        if (event.isTrusted) window.__demiItPaste = {text:event.clipboardData.getData('text/plain')};
        event.preventDefault();
      });
      document.body.append(e); e.focus();
      window.__demiItEndPaste = () => { e.remove(); previous.focus({preventScroll:true}); };
    })()`);
    try {
      await clipboardCommand('Paste');
      return (await until('trusted clipboard paste', () => shell('window.__demiItPaste'))).text;
    } finally {
      await shell('window.__demiItEndPaste()');
    }
  }
  async function preview() {
    return until('exact, selectable comment preview', () => shell(`document.querySelector(${JSON.stringify(report)})?.value`));
  }
  async function observeExec(reject) {
    await shell(`(() => {
      const original = window.__demiItOriginalExec ??= document.execCommand.bind(document);
      window.__demiItExec = [];
      document.execCommand = (command, ...args) => {
        const result = ${reject} ? false : original(command, ...args);
        window.__demiItExec.push({command, result, gesture:navigator.userActivation.isActive});
        return result;
      };
    })()`);
  }
  async function copyHeader() {
    assert(await shell(`(() => {
      const heading = document.querySelector('#demi-notebook h2'), copy = ${control('Copy all')};
      if (heading?.textContent !== 'Comments' || !heading.closest('.notebook-header')?.contains(copy)) return false;
      const a = heading.getBoundingClientRect(), b = copy.getBoundingClientRect();
      return a.right <= b.left && a.top < b.bottom && b.top < a.bottom;
    })()`), 'Copy all sits beside and to the right of the Comments heading');
  }
  async function copyAll() {
    await copyHeader();
    assert.equal(await shell(`Boolean(${control('Copy preview')})`), false);
    const noReport = `!document.querySelector(${JSON.stringify(report)})`;
    assert(await shell(noReport), 'there is no copy text field before a copy failure');
    await seedClipboard();
    await observeExec(false);
    await click('Copy all');
    await waitText('Copied.');
    assert(await shell(noReport), 'copy success must not expose a text preview');
    const copied = await paste();
    assert.notEqual(copied, clipboardSentinel, 'clipboard must contain the actual export');
    assert(copied.startsWith('Comments on Deployment review') && copied.includes(' | Key: browser-journey\n'));
    assert(!copied.includes(bearer) && !copied.includes(read.origin), 'export must not include capability/origin');
    if (secure) {
      assert.deepEqual(await shell('window.__demiItExec'), [], 'native path unexpectedly used execCommand');
      assert.equal(await shell('navigator.clipboard.readText()'), copied);
    } else {
      assert.deepEqual(await shell('window.__demiItExec'), [{ command: 'copy', result: true, gesture: true }]);
    }
    return copied;
  }
  const hasNote = (copied, quote, comment) =>
    assert(copied.includes(`\nQuote:\n${quote}\nComment:\n${comment}\n`), 'export must preserve exact quote and reviewer text');
  async function rejectCopy(expected) {
    // Reopen the list to start with no previous success message.
    await key('Escape', 27);
    await closed();
    await seedClipboard();
    await click('Comments');
    await observeExec(true);
    await click('Copy all');
    assert.deepEqual(await shell('window.__demiItExec'), [{ command: 'copy', result: false, gesture: true }]);
    assert.equal(await shell(`document.querySelector(${JSON.stringify(popover)}).innerText.includes('Copied')`), false);
    assert.equal(await paste(), clipboardSentinel, 'failed fallback must not change clipboard');
    assert.equal(await preview(), expected);
    await until('visible exact copy fallback', () => shell(`document.querySelector(${JSON.stringify(report)})${vis}`));
    const selection = await shell(`(() => {
      const e = document.querySelector(${JSON.stringify(report)});
      return e.value.slice(e.selectionStart,e.selectionEnd);
    })()`);
    assert.equal(selection, expected, 'failed copy must select the exact export text');
    await clipboardCommand('Copy');
    assert.equal(await paste(), expected, 'owner can copy the selected fallback text manually');
  }

  await navigate(read);
  await until('minimal canonical header and a passive preview', () => shell(`
    document.querySelector('#review-header h1')?.innerText.includes(${JSON.stringify(shellTitle)}) &&
    (${passive})${vis} && (${mode})${vis} && !!(${control('Comments')})`));
  assert.equal(await shell('location.href'), read.href);
  assert.deepEqual(await shell(`({secure:isSecureContext, clipboard:typeof navigator.clipboard})`), {
    secure, clipboard: secure ? 'object' : 'undefined',
  });
  assert.equal(await shell(`Boolean(${rendition})`), false);
  assert.deepEqual(await shell(`Array.from(document.querySelectorAll('#review-header label, #review-header button'))
    .filter(e => e${vis}).map(e => e.textContent.trim())`), ['Comment mode', 'Comments']);
  async function fits(width, selectors) {
    assert.equal(await shell(`(() => {
      if (innerWidth !== ${width} || document.documentElement.scrollWidth > innerWidth) return 'viewport overflow';
      for (const selector of ${JSON.stringify(selectors)}) {
        const r = document.querySelector(selector)?.getBoundingClientRect();
        if (!(r?.width > 0 && r.height > 0 && r.left >= 0 && r.right <= innerWidth &&
          r.top >= 0 && r.bottom <= innerHeight)) return selector + ' outside viewport';
      }
      return true;
    })()`), true);
  }
  if (phone) {
    await fits(320, ['#review-header h1', '#comment-mode', '#review-controls button']);
    await click('Comments');
    await notes(savedDesktop);
    await copyHeader();
    await fits(320, [popover]);
    await key('Escape', 27);
    await closed();
    if (!currentPhone) {
      await viewport(360);
      await fits(360, ['#review-header h1', '#comment-mode', '#review-controls button']);
    }
  }

  if (secure) {
    // Unattended headless Chromium otherwise denies the native path. Permit
    // only this fixture's secure origin in its separate, disposable session.
    await send('Browser.grantPermissions', {
      origin: read.origin, permissions: ['clipboardReadWrite', 'clipboardSanitizedWrite'],
    });
  }

  if (reloadEntry) {
    const context = '🧪 same snippet or same snippet?';
    const quote = 'same snippet', offset = '🧪 same snippet or '.length;
    const whole = 'Keep this whole block.', ambiguous = 'This exact block is ambiguous.';
    const beforeEdit = 'The threshold was ten.', afterEdit = 'The threshold is twenty.';
    const heldQuote = 'A previously submitted block.';
    const requests = ['Previously held.', 'Clarify the second snippet.', 'Check the whole block.',
      'Keep this ambiguous comment.', 'Keep this edited comment.'];
    const paragraph = n => `p[data-demi-node]:nth-of-type(${n})`;
    const metaEdition = () => shell(`JSON.parse(document.querySelector('#review-data')?.value ?? '{}').edition`);
    const post = n => `${read.origin}${feedbackPath}/${n}`;
    const snapshot = async () => {
      const records = await readNotebook();
      assert.equal(records.length, 1);
      return records[0].notes;
    };
    const startMode = async (edition, n) => {
      await clickControl(mode, 'Comment mode');
      await until(`bound rendition of ${reloadEntry}, edition ${edition}`, inFrame('/v/',
        `location.pathname === '/v/${bearer}/${edition}/${reloadEntry}' &&
         document.querySelector('${paragraph(n)}')?.tabIndex === 0`));
    };
    async function pickBlock(n) {
      const selector = paragraph(n), point = await framePoint(center(selector));
      await activate(point);
      await until(`whole paragraph ${n} chosen`, inFrame('/v/',
        `getComputedStyle(document.querySelector('${selector}')).outlineStyle === 'solid'`));
      await activate(point);
    }
    async function save(quoted, request) {
      await anchored(quoted);
      await replaceField(editor, request);
      await click('Save');
      await closed();
    }
    const paragraphNodes = () => inFrame('/v/', `[...document.querySelectorAll('p[data-demi-node]')]
      .map(p => Number(p.dataset.demiNode))`)();
    const anchor = (edition, nodes, n, text, selection = false) => ({
      page: reloadEntry, edition, node: nodes[n - 1], kind: selection ? 'selection' : 'paragraph',
      label: `${selection ? 'Selection in ' : ''}Threshold review › Paragraph ${n}`,
      quote: text, source: 'rendered', ...(selection && { context, start: offset, end: offset + quote.length }),
    });
    const wire = (number, anchor) => ({ number, anchor, request: requests[number - 1] });

    assert.equal(await metaEdition(), '1');
    await startMode(1, 1);
    const firstNodes = await paragraphNodes();
    await pickBlock(1);
    await save(heldQuote, requests[0]);
    await click('Comments');
    await notes(requests.slice(0, 1));
    assert.deepEqual(feedbackRequests, []);
    await click('Send comments only');
    await waitText('Delivery held. Check Demi before retrying.');
    assert.deepEqual(feedbackRequests, [post(1)]);
    assert.deepEqual(JSON.parse(feedbackBodies[0]), { notes: [wire(1, anchor('1', firstNodes, 1, heldQuote))] });
    await key('Escape', 27);
    await closed();

    // Paragraph 2 also contains the repeated snippet at the same offsets,
    // but its full context differs. Drag the second occurrence in paragraph 3.
    await dragWord(paragraph(3), offset, offset + quote.length, quote);
    await save(quote, requests[1]);
    for (const [n, text] of [[4, whole], [5, ambiguous], [6, beforeEdit]]) {
      await pickBlock(n);
      await save(text, requests[n - 2]);
    }
    const before = await snapshot();
    assert.deepEqual(before.map(n => n.request), requests);
    assert.equal(before[0].submitted.status, 'held');
    assert.deepEqual(before.slice(1).map(n => n.anchor), [anchor('1', firstNodes, 3, quote, true),
      anchor('1', firstNodes, 4, whole), anchor('1', firstNodes, 5, ambiguous), anchor('1', firstNodes, 6, beforeEdit)]);
    assert.deepEqual(feedbackRequests, [post(1)], 'saving never submits comments');

    // Rust commits edition 2 through the real fake-publisher bridge while
    // this tab is still on edition 1.
    checkpoint = 'committing fixture replacement';
    console.log('ready to republish');
    let reply = '';
    for await (const chunk of process.stdin) reply += chunk;
    assert.equal(reply, 'reload\n');
    assert.equal(await metaEdition(), '1', 'the open document must not silently switch editions');
    const expectedPosts = [post(1)];
    if (phase === 'reload-html') {
      // Discover the replacement by trying a revision request from the old edition.
      await click('Comments');
      await notes(requests);
      await click('Request revision');
      await waitText('Save or copy drafts before reloading.');
      assert(!await shell(`Boolean(${control('Request revision')})`));
      assert.deepEqual(await snapshot(), before, 'refused send must release only its own pending intent');
      expectedPosts.push(post(1));
      assert.deepEqual(feedbackRequests, expectedPosts);

      // The same link opens in a second tab while an edit is still in the
      // first. Its newer notebook must win; recover the edit without closing.
      const draft = 'Still typing on the old edition.';
      await clickEdit(2);
      await replaceField(editor, draft);
      const other = await send('Target.createTarget', {url: 'about:blank', background: true});
      const tab = await send('Target.attachToTarget', {...other, flatten: true});
      await send('Network.enable', {}, tab.sessionId);
      await send('Page.navigate', {url: read.href}, tab.sessionId);
      await until('newer tab committed the automatic move', async () => (await snapshot())[1].anchor.edition === '2');
      const advanced = await snapshot();
      await send('Target.closeTarget', other);
      await call('Page.bringToFront');
      await click('Save');
      await waitText('Comments changed in another tab.');
      assert.equal(await shell(`document.querySelector('${editor}').value`), draft);
      await click('Copy all');
      await waitText('Copied.');
      hasNote(await paste(), quote, draft);
      assert.deepEqual(await snapshot(), advanced, 'old tab did not overwrite the reattached comments');
      console.log('reload-html: stale Send refused; second tab carried; old editor retained the draft and Copy all recovered it');
      await click('Cancel');
      await key('Escape', 27);
      await closed();
    }
    await reload();
    assert.equal(await shell('location.href'), read.href);
    await until('republished edition in the same tab', async () => await metaEdition() === '2');
    await click('Comments');
    await notes(requests);
    await waitText('Cannot retry #1.');
    if (phase === 'reload-md') await waitText('Reattached 2 unsent comments to unchanged targets.');
    await waitText('For #2, #3: Request revision');
    assert(!await shell(`Boolean(${control('Retry delivery')})`));
    assert(!await shell(`Boolean(${control('Reattach #1…')})`), 'held note cannot be reassigned');
    for (const number of [1, 4, 5]) {
      assert(!await shell(`Boolean(${anchorButton(number)})`));
      assert(await shell(`document.querySelector('.notebook-list li:nth-child(${number})')
        ?.innerText.includes('From an earlier version')`));
    }
    for (const number of [4, 5]) assert(await shell(`Boolean(${control(`Reattach #${number}…`)})`));
    for (const number of [2, 3]) {
      assert(await shell(`Boolean(${anchorButton(number)})`));
      assert(!await shell(`Boolean(${control(`Reattach #${number}…`)})`));
    }
    const after = await snapshot();
    assert.deepEqual(after[0], before[0], 'held receipt and target remain untouched');
    for (const i of [3, 4]) {
      const { proof, ...earlier } = before[i];
      assert(proof, 'the original target was unique in edition 1');
      assert.deepEqual(after[i], earlier, 'ambiguous and edited notes retain their original anchor and text, but lose carry proof');
    }
    await clickControl(anchorButton(2), 'carried selection reference');
    await closed();
    await until('carried range highlights the second occurrence in the shifted paragraph', inFrame('/v/', `(() => {
      const p = document.querySelector('${paragraph(4)}');
      const [range] = CSS.highlights.get('demi-reference') ?? [];
      return document.activeElement === p && getSelection().isCollapsed &&
        range?.startContainer === p.firstChild && range.endContainer === p.firstChild &&
        range.startOffset === ${offset} && range.endOffset === ${offset + quote.length};
    })()`));
    const currentNodes = await paragraphNodes();
    const currentSelection = anchor('2', currentNodes, 4, quote, true);
    const currentBlock = anchor('2', currentNodes, 5, whole);
    for (const [i, target] of [[1, currentSelection], [2, currentBlock]]) {
      assert.notEqual(target.node, before[i].anchor.node);
      assert.notEqual(target.label, before[i].anchor.label);
      assert.deepEqual(after[i].anchor, target);
      assert.deepEqual(after[i].original, before[i].anchor, 'preserve the exact original target and quote');
    }
    await click('Comments');
    assert.deepEqual(feedbackRequests, expectedPosts, 'republish, reload and reveal do not submit or retry');
    assert.deepEqual(requestProblems, []);
    await click('Send comments only');
    await waitText('Delivery held for comments (#2, #3).');
    assert.deepEqual(feedbackRequests, [...expectedPosts, post(2)]);
    assert.deepEqual(JSON.parse(feedbackBodies.at(-1)), { notes: [wire(2, currentSelection), wire(3, currentBlock)] });
    assert.deepEqual(requestProblems, []);
    console.log(`${phase}: real republish/reload, exact current anchors and UTF-16 reveal, untouched held and manual notes, explicit current-only feedback`);
    return;
  }

  if (phase === 'markdown') {
    // Probe the actual rendition response as a top-level opaque document first.
    // Its fixed frame controller returns immediately when there is no parent,
    // leaving Chromium's parsed manifest available even if the old controller
    // later rejects the same split text node in the normal iframe journey.
    await navigate(new URL(`/v/${bearer}/1/large.md`, read.origin));
    const chunkStats = await until('large Markdown manifest parsed by Chromium', () => shell(`(() => {
      const script = document.querySelector('script[data-page]');
      const template = script?.previousElementSibling;
      if (!template?.matches('template[data-demi-manifest]')) return false;
      const parts = [...template.content.childNodes].filter(node => node.nodeType === Node.TEXT_NODE);
      const raw = parts.map(node => node.data).join('');
      return {chars:raw.length, lengths:parts.map(node => node.data.length), records:JSON.parse(raw).length};
    })()`));
    assert(chunkStats.chars > 65_536, `Markdown manifest was too short: ${JSON.stringify(chunkStats)}`);
    assert(chunkStats.lengths.length > 1, `Chromium did not split the large manifest: ${JSON.stringify(chunkStats)}`);
    assert(chunkStats.records > 100, `expected many Markdown records: ${JSON.stringify(chunkStats)}`);
    console.log(`markdown manifest probe: ${chunkStats.chars} characters, text node lengths ${JSON.stringify(chunkStats.lengths)}`);

    await navigate(read);
    await waitText('Large Markdown review');
    await until('passive Markdown preview restored after manifest probe', inFrame('/b/',
      `document.querySelector('main p')?.textContent.includes('browser-local evidence')`));
    await clickControl(mode, 'Comment mode');
    const modeState = await until('visible Markdown Comment mode state', () => shell(`(() => {
      const input = ${mode}, frame = ${rendition};
      const visible = e => e?.checkVisibility({visibilityProperty:true, opacityProperty:true});
      const passive = ${passive};
      if (visible(input?.closest('label')) && input.checked && visible(frame) && passive?.hidden) return 'ready';
      if (document.querySelector('.review-status')?.textContent.includes('unavailable')) return 'unavailable';
    })()`));
    assert.equal(modeState, 'ready', 'the large Markdown index must leave visible Comment mode active');

    const manifest = await until('large Chromium-chunked Markdown manifest', inFrame('/v/', `(() => {
      const script = document.querySelector('script[data-page]');
      const template = script?.previousElementSibling;
      if (!template?.matches('template[data-demi-manifest]')) return false;
      const chunks = [...template.content.childNodes].filter(node => node.nodeType === Node.TEXT_NODE);
      const raw = chunks.map(node => node.data).join('');
      return {chars:raw.length, lengths:chunks.map(node => node.data.length), records:JSON.parse(raw).length};
    })()`));
    assert(manifest.chars > 65_536, `Markdown manifest was too short: ${JSON.stringify(manifest)}`);
    assert(manifest.lengths.length > 1, `Chromium did not split the large manifest text: ${JSON.stringify(manifest)}`);
    assert(manifest.records > 100, `expected many Markdown records: ${JSON.stringify(manifest)}`);
    assert.deepEqual(manifest.lengths, chunkStats.lengths, 'same Markdown response has same Chromium text-node chunks in the rendition');
    await until('large Markdown targets indexed and frame bound', inFrame('/v/', `
      document.querySelector('main p[data-demi-node]')?.getAttribute('tabindex') === '0'`));

    const quote = 'browser-local evidence';
    const paragraph = 'main p[data-demi-node]';
    const start = await inFrame('/v/', `document.querySelector(${JSON.stringify(paragraph)})?.textContent.indexOf(${JSON.stringify(quote)})`)();
    assert(Number.isInteger(start) && start >= 0, `selection phrase missing from first Markdown paragraph: ${start}`);
    await dragWord(paragraph, start, start + quote.length, quote);
    await anchored(quote);
    const comment = 'Keep this synthetic comment in browser storage only.';
    await replaceField(editor, comment);
    await click('Save');
    await closed();
    await click('Comments');
    await notes([comment]);
    const notebooks = await readNotebook();
    assert.equal(notebooks.length, 1, 'Save should persist one notebook only in this browser profile');
    assert.equal(notebooks[0].notes.length, 1);
    assert.equal(notebooks[0].notes[0].anchor.quote, quote);
    assert.equal(notebooks[0].notes[0].anchor.kind, 'selection');
    assert.equal(notebooks[0].notes[0].anchor.source, 'rendered');
    assert.equal(notebooks[0].notes[0].request, comment);
    assert.deepEqual(requestProblems, [], 'the journey must not submit feedback or contact another origin');
    console.log(`markdown: visible Comment mode; ${manifest.chars} manifest characters in ${manifest.lengths.length} Chromium text chunks; trusted selection saved only to browser-local notebook`);
    return;
  }

  if (phase === 'feedback-held' || phase === 'feedback-retry') {
    assert.equal(typeof expectedCreator, 'string', 'feedback phase requires the exact synthetic publisher ID');
    const actualCreator = await shell(`JSON.parse(document.querySelector('textarea#review-data').value).creator`);
    assert.equal(actualCreator, expectedCreator, 'review capability names the exact publisher');
    const comment = 'Name the approving owner.';
    const quote = 'Ship today.';

    if (phase === 'feedback-held') {
      await clickControl(mode, 'Comment mode');
      const modeState = await until('visible feedback Comment mode state', () => shell(`(() => {
        const input = ${mode}, frame = ${rendition};
        const visible = e => e?.checkVisibility({visibilityProperty:true, opacityProperty:true});
        const passive = ${passive};
        if (visible(input?.closest('label')) && input.checked && visible(frame) && passive?.hidden) return 'ready';
        if (document.querySelector('.review-status')?.textContent.includes('unavailable')) return 'unavailable';
      })()`));
      assert.equal(modeState, 'ready', 'Comment mode must stay active for the feedback selection');
      await until('feedback paragraph indexed and rendition bound', inFrame('/v/',
        `document.querySelector('p[data-demi-node]')?.getAttribute('tabindex') === '0'`));
      const paragraph = 'p[data-demi-node]';
      const start = await inFrame('/v/',
        `document.querySelector(${JSON.stringify(paragraph)})?.textContent.indexOf(${JSON.stringify(quote)})`)();
      assert.equal(start, 0, 'the expected quote is the complete first paragraph');
      await dragWord(paragraph, start, start + quote.length, quote);
      await anchored(quote);
      await replaceField(editor, comment);
      await click('Save');
      await closed();
      await click('Comments');
      await notes([comment]);
      await until('explicit revision action and comments-only alternative', () => shell(`Boolean(${control('Request revision')} && ${control('Send comments only')})`));
      const description = await shell(`document.querySelector(${JSON.stringify(popover)})?.innerText`);
      assert(description.includes(`Request revision lets the creating agent (${expectedCreator}) publish a changed edition`), description);
      await click('Request revision');
      await waitText('Delivery held. Check Demi before retrying.');
      await until('held feedback offers Retry delivery', () => shell(`Boolean(${control('Retry delivery')})`));
      const records = await readNotebook();
      assert.equal(records.length, 1);
      assert.equal(records[0].creator, expectedCreator);
      assert.equal(records[0].key, 'browser-feedback');
      assert.equal(records[0].notes.length, 1);
      assert.equal(records[0].notes[0].anchor.quote, quote);
      assert.equal(records[0].notes[0].request, comment);
      assert.equal(records[0].notes[0].submitted.status, 'held');
      assert.equal(records[0].notes[0].submitted.attempt, undefined);
      assert.equal(records[0].notes[0].batchSize, 1);
      assert.equal(records[0].notes[0].revisionRequested, true);
      assert.equal(JSON.parse(feedbackBodies[0]).revision, true);
      assert.equal(records[0].lastSubmission.status, 'held');
      assert.equal(records[0].lastSubmission.receipt, records[0].notes[0].submitted.receipt);
      assert.deepEqual(feedbackRequests, [`${read.origin}${feedbackRoute}`]);
      assert.deepEqual(requestProblems, [], 'only the known fixture feedback POST is permitted');
      console.log('feedback-held: exact publisher shown; local Save; one fixture Submit returned held; Retry delivery visible; no prompt while publisher stopped');
      return;
    }

    const before = await readNotebook();
    assert.equal(before.length, 1);
    assert.equal(before[0].creator, expectedCreator);
    assert.equal(before[0].notes.length, 1, 'held comment survives the first browser process');
    assert.equal(before[0].notes[0].submitted.status, 'held');
    const heldReceipt = before[0].notes[0].submitted.receipt;
    await click('Comments');
    await notes([comment]);
    await until('held feedback offers Retry delivery', () => shell(`Boolean(${control('Retry delivery')})`));
    const description = await shell(`document.querySelector(${JSON.stringify(popover)})?.innerText`);
    assert(description.includes(`the creating agent (${expectedCreator})`), description);
    await click('Retry delivery');
    await waitText('Sent to the agent or queued.');
    const after = await readNotebook();
    assert.equal(after.length, 1);
    assert.equal(after[0].creator, expectedCreator);
    assert.equal(after[0].notes.length, 0, 'accepted held comment is removed from the pending local list');
    assert.equal(after[0].lastSubmission.status, 'accepted');
    assert.equal(after[0].lastSubmission.receipt, heldReceipt, 'Retry retains the original receipt identity');
    assert.deepEqual(feedbackRequests, [`${read.origin}${feedbackRoute}`]);
    assert.deepEqual(requestProblems, [], 'only the known fixture retry POST is permitted');
    assert.equal(await shell(`Boolean(${control('Retry delivery')})`), false);
    assert.equal(JSON.parse(feedbackBodies[0]).revision, true, 'explicit revision intent survives Retry');
    assert.equal(await shell(`Boolean(${control('Request revision')} || ${control('Send comments only')})`), false);
    console.log('feedback-retry: same browser-local held receipt retried after resume; accepted once; exact receipt retained; no other transport');
    return;
  }

  if (phase === 'desktop') {
    const assets = await until('passive frame renders safe author content and links', inFrame('/b/', `(() => {
      const p = document.querySelector('#opening'), img = document.querySelector('figure img');
      const color = p && getComputedStyle(p).color;
      return img?.complete && img.naturalWidth && color === 'rgb(24, 49, 84)' && {
        width:img.naturalWidth, link:document.querySelector('a')?.href,
        script:!!document.body.dataset.authorScriptRan, opaque:self.origin === 'null'};
    })()`));
    assert.deepEqual(assets, { width: 32, link: `${read.origin}/b/${bearer}/pages/linked.html`, script: false, opaque: true });
    await activate(await framePoint(center('a[href="#later"]'), '/b/'));
    await until('passive fragment navigated and scrolled', inFrame('/b/', `location.hash === '#later' && scrollY > 0`));

    blocked = [`${read.origin}/v/${bearer}/1/media/review.css`];
    await call('Network.setBlockedURLs', { urls: blocked });
    await clickControl(mode, 'Comment mode');
    await until('CDP blocked required rendition CSS', () => failedStylesheets.size > 0);
    await waitText('Comment mode is unavailable');
    assert.equal(await shell(`document.querySelector('.review-status').textContent`),
      'Comment mode is unavailable. [STYLE-ERROR] A stylesheet failed to load. Save or copy drafts before reloading.');
    assert(await shell(`(${mode}).disabled && !(${mode}).checked && (${passive})${vis} && !(${rendition})${vis}`));
    assert(await inFrame('/b/', `location.hash === '#later' && scrollY > 0`)());
    await closed();
    blocked = [];
    await call('Network.setBlockedURLs', { urls: blocked });
    await reload();
    await activate(await framePoint(center('a[href="linked.html"]'), '/b/'));
    await until('passive member link opened the appendix', inFrame('/b/',
      `location.pathname.endsWith('/pages/linked.html') && document.querySelector('h1')?.textContent === 'Passive appendix'`));
  }
  await enterMode();

  if (phase === 'desktop') {
    await keyboardPickOpening();
    await anchored('A plain sample sentence for selecting words.');
    await until('editor has initial focus', () => active(editor));
    await key('Escape', 27);
    await closed();
    await until('Escape restores focus to the exact paragraph inside the rendition', inFrame('/v/',
      `document.hasFocus() && document.activeElement === document.querySelector('#opening')`));
    await keyboardPickOpening();
    await anchored('A plain sample sentence for selecting words.');
    await until('reopened editor has focus', () => active(editor));
    await click('Cancel');
    await closed();

    await leaveMode();
    await enterMode();
    // The authored link is a real hit in this rendition, but has no navigation
    // authority (the corresponding passive link opened the appendix above).
    const locationInRendition = inFrame('/v/', 'location.href');
    const beforeLink = await locationInRendition();
    await activate(await framePoint(center('a')));
    await sleep(200);
    assert.equal(await locationInRendition(), beforeLink);
    assert.equal(await shell('location.href'), read.href);
    assert(await shell(noPopover), 'one click on an inert link must not open a dialog');

    await mouse('mouseMoved', await targetPoint('opening'));
    const hovered = await marksWhen('hover is only a candidate', m => isHover(m.opening));
    await firstChoice('opening', hovered.opening);
    const activeChart = await firstChoice('chart');
    assert(!isChosen(activeChart.opening), 'a new choice replaces, rather than adds to, the active choice');
    await inFrame('/v/', `(() => {
      const image = document.querySelector('figure img'), r = image.getBoundingClientRect();
      for (const kind of ['pointerdown', 'pointerup', 'click']) image.dispatchEvent(new PointerEvent(kind, {
        bubbles:true, pointerId:1, pointerType:'mouse', isPrimary:true, button:0,
        clientX:r.x + r.width/2, clientY:r.y + r.height/2,
      }));
      return true;
    })()`)();
    await sleep(200);
    assert(await shell(noPopover), 'synthetic events cannot confirm an active choice');
    assert.equal((await readMarks()).chart, activeChart.chart);
    await pick('chart');
    await anchored('Deployment chart');
    await click('Cancel');
    await closed();

    await dragWord();
    await anchored(selected);
    await replaceField(editor, draft);
    await key('Escape', 27);
    await closed();
    await until('Escape returns focus to the active rendition', () => active('iframe[sandbox="allow-scripts"]'));
    // Clear the native highlight on non-target whitespace before trying a
    // different pick. The controller must not turn selection gestures into picks.
    await activate(await framePoint(`(() => {
      const r = document.querySelector('.spacer').getBoundingClientRect();
      const x = r.left + 8, y = r.top + 8;
      return document.elementFromPoint(x,y)?.matches('.spacer') && {x,y};
    })()`));
    await until('native selection cleared', inFrame('/v/', 'getSelection()?.isCollapsed'));
    await closed();
    await firstChoice('chart');
    await pick('chart');
    await anchored(selected);
    assert.equal(await shell(`document.querySelector(${JSON.stringify(editor)}).value`), draft,
      'a different pick must not retarget the dismissed draft');
    await clickControl(`document.querySelector('.notebook-backdrop')`, 'outside the comment popover');
    await closed();
    assert(await shell(`(${mode}).checked`), 'click-away must not leave Comment mode');
    await click('Comments');
    await click('Resume draft');
    await anchored(selected);
    assert.equal(await shell(`document.querySelector(${JSON.stringify(editor)}).value`), draft);
    await click('Save');
    await closed();
    const rangeSaved = await marksWhen('saving text selection marks its exact paragraph without a mode switch', m =>
      isStored(m.opening));
    await firstChoice('chart');
    await pick('chart');
    await anchored('Deployment chart');
    await replaceField(editor, figureComment);
    await click('Save');
    await closed();
    const bothSaved = await marksWhen('saving the chart leaves both exact saved targets marked', m =>
      m.opening === rangeSaved.opening && isStored(m.chart));
    await leaveMode();
    await enterMode();
    await marksWhen('a new rendition replays both saved marks, not a prior active choice', m =>
      m.opening === bothSaved.opening && m.chart === bothSaved.chart && m.heading === noMark);
    await mouse('mouseMoved', await targetPoint('heading'));
    const headingHover = await marksWhen('unsaved heading shows a separate hover candidate', m => isHover(m.heading));
    assert.deepEqual(headingHover, { ...bothSaved, heading: headingHover.heading });
    await mouse('mouseMoved', await targetPoint('opening'));
    await marksWhen('hover on a saved target does not replace its stored mark', m =>
      m.heading === noMark && m.opening === bothSaved.opening && m.chart === bothSaved.chart);
    const chosen = await firstChoice('opening', bothSaved.opening);
    assert.equal(chosen.chart, bothSaved.chart, 'choosing one target preserves other stored marks');
    await firstChoice('heading');
    assert.equal((await readMarks()).opening, bothSaved.opening, 'changing the choice reveals the stored mark again');
    await leaveMode();
    await enterMode();
    await marksWhen('mode switch drops the unsaved active choice but retains both stored marks', m =>
      m.heading === noMark && m.opening === bothSaved.opening && m.chart === bothSaved.chart);

    await click('Comments');
    await notes([draft, figureComment]);
    assert.deepEqual(await shell(`[...document.querySelectorAll('#demi-notebook button')]
      .map(e => e.innerText.trim()).filter(text => /^(Request revision|Send|Targets|Add note|Review report|Delete)\\b/.test(text))`),
    ['Request revision', 'Send comments only']);
    assert(await shell(`(() => {
      const pencil = ${editButton(1)};
      const row = pencil?.closest('li');
      return !!row && !pencil.textContent.trim().includes('Edit') &&
        row.innerText.includes('#1') && row.innerText.includes('Selection in');
    })()`), 'list row has a pencil with an accessible name, a number and an exact target label');
    const original = await copyAll();
    hasNote(original, selected, draft);
    hasNote(original, 'Deployment chart', figureComment);
    await rejectCopy(original);
    await clickEdit(1);
    await anchored(selected);
    assert(await shell(`Boolean(${control('Delete')})`));
    await replaceField(editor, 'Discard this edit');
    await click('Cancel');
    await notes([draft, figureComment]);
    await clickEdit(1);
    await replaceField(editor, edit);
    await click('Save');
    await waitText('Comment saved.');
    await reload();
    await enterMode();
    await marksWhen('fresh document loads both saved marks from IndexedDB', m =>
      m.opening === bothSaved.opening && m.chart === bothSaved.chart && m.heading === noMark);
    await click('Comments');
    await notes([edit, figureComment]);
    await key('Escape', 27);
    await closed();
    await until('Escape returns focus to Comments', () => shell(`document.activeElement === (${control('Comments')})`));

    // Save the second occurrence in an offscreen paragraph; both the same
    // paragraph and the identical earlier decoy defeat a text-only search.
    assert(await referenceOffscreen());
    const wheelPoint = await targetPoint('opening');
    await call('Input.dispatchMouseEvent', { type: 'mouseWheel', ...wheelPoint, deltaX: 0, deltaY: 1800 });
    await dragWord(reference, exactStart, exactStart + exactQuote.length, exactQuote);
    await anchored(exactQuote);
    await replaceField(editor, rangeComment);
    await click('Save');
    await closed();
    await click('Comments');
    await notes(savedDesktop);
    await clickEdit(2);
    await replaceField(editor, keptDraft);
    await key('Escape', 27);
    await closed();
    await leaveMode();
    assert(await referenceOffscreen('/b/'), 'the saved reference starts offscreen in default Read');
    await activate(await framePoint(center('a[href="linked.html"]'), '/b/'));
    const passiveAppendix = inFrame('/b/', `location.pathname.endsWith('/pages/linked.html') &&
      document.querySelector('h1')?.textContent === 'Passive appendix'`);
    await until('Read is on the appendix before showing a reference from the entry', passiveAppendix);
    const focusReference = async () => {
      const focused = () => shell(`document.activeElement === (${anchorButton(3)})`);
      for (let i = 0; i < 16 && !await focused(); i++) await key('Tab', 9);
      assert(await focused(), 'Tab must reach the independent reference button');
    };
    await click('Comments');
    await notes(savedDesktop);
    const beforeReveal = await readNotebook();
    await assertReviewerQuote();
    await shell(`(${anchorButton(3)}).click()`);
    assert(await shell(`!(${rendition}) && (${passive})${vis}`), 'untrusted click cannot leave Read');
    await focusReference();
    // Hold this exact edition's CSS long enough to exercise Escape during
    // provisional bind, then let the request finish and verify no replay.
    let releaseStyle;
    stylesheetGate = { resume: new Promise(resolve => { releaseStyle = resolve; }) };
    try {
      await key(' ', 32, 'Space');
      await until('reference reveal waiting for the exact rendition to load', () => stylesheetGate.arrived);
      assert(await shell(`(${passive})${vis} && !(${rendition})${vis}`));
      await key('Escape', 27);
      await closed();
    } finally {
      stylesheetGate = null;
      releaseStyle();
    }
    await until('cancelled provisional frame is gone', () => shell(`!(${rendition}) && (${passive})${vis}`));
    assert(await passiveAppendix());
    await click('Comments');
    await notes(savedDesktop);
    await focusReference();
    await key(' ', 32, 'Space');
    await exactReveal();
    const scrollAfterReveal = await frameScroll();
    await key('Enter', 13);
    await until('first Enter after reveal paints an active choice', inFrame('/v/',
      `getComputedStyle(document.querySelector('${reference}')).outlineStyle === 'solid'`));
    await sleep(200);
    assert(await shell(noPopover), 'showing a reference must not arm it for editing');
    assert.deepEqual(await frameScroll(), scrollAfterReveal, 'reveal dismissal/focus must not undo the scroll');
    assert.deepEqual(await readNotebook(), beforeReveal, 'reveal must not revise or reattach saved comments');
    await click('Comments');
    await notes(savedDesktop);
    await click('Resume draft');
    await anchored('Deployment chart');
    assert.equal(await shell(`document.querySelector(${JSON.stringify(editor)}).value`), keptDraft);
    await click('Cancel');
    await key('Escape', 27);
    await closed();
    await leaveMode();
    assert(await passiveAppendix(), 'returning to Read keeps the previous passive navigation');
    await enterMode();
    assert(await referenceOffscreen(), 'a new frame must not replay the previous reveal');
    assert(await inFrame('/v/', 'CSS.highlights.size === 0')());
    console.log('desktop: literal multiline reviewer quote; Escape cancels provisional Read reveal; exact keyboard range reveal preserves focus, saved marks, draft, storage, and passive navigation');
  } else if (currentPhone) {
    assert(await referenceOffscreen());
    await click('Comments');
    await notes(savedDesktop);
    await assertReviewerQuote();
    await fits(320, [popover]);
    const beforeReveal = await readNotebook();
    await seedClipboard();
    await clickControl(anchorButton(3), 'Show reference for #3 by touch');
    await exactReveal();
    assert.deepEqual(await readNotebook(), beforeReveal);
    assert.equal(await paste(), clipboardSentinel, 'revealing a reference does not touch the clipboard');
    console.log('current-phone: trusted 320px touch reveals exact range from Comment mode with no edit or clipboard mutation');
  } else if (phone) {
    // The fixture republishes unique opening and chart targets and repeats
    // the entire range context under different headings. Only #1 and #2 move.
    await until('phone rendition is the new edition', inFrame('/v/',
      `location.pathname === '/v/${bearer}/2/pages/review.html' &&
        document.querySelector('#later + p')?.textContent === 'The updated acceptance criteria belong here.'`));
    // Pan is neither a choice nor a pick, even in Comment mode.
    const start = await targetPoint('opening');
    const before = await inFrame('/v/', `(() => {
      window.__demiItPanEnded = false;
      document.addEventListener('scrollend', () => { window.__demiItPanEnded = true; }, {once:true});
      return {y:scrollY};
    })()`)();
    await call('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [start] });
    for (const dy of [18, 37, 56, 76]) {
      await call('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: start.x, y: start.y - dy }] });
    }
    await call('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
    await until('rendition touch pan finished, including fling', inFrame('/v/', `window.__demiItPanEnded && scrollY > ${before.y}`));
    assert(await shell(noPopover), 'touch pan must not open a dialog');
    const carried = await marksWhen('pan preserves the carried marks without choosing a target', m =>
      isStored(m.opening) && isStored(m.chart) && m.heading === noMark);
    await click('Comments');
    await notes(savedDesktop);
    assert.equal(await shell(`[...document.querySelectorAll('#demi-notebook .notebook-list li')]
      .filter(e => e.innerText.includes('From an earlier version')).length`), 1);
    for (const number of [1, 2]) assert(await shell(`Boolean(${anchorButton(number)})`));
    assert(!await shell(`Boolean(${anchorButton(3)})`), 'duplicated full context has no verified destination');
    const mixed = await copyAll();
    hasNote(mixed, selected, edit);
    hasNote(mixed, 'Deployment chart', figureComment);
    hasNote(mixed, exactQuote, rangeComment);
    assert.equal(mixed.split(' · From an earlier version\n').length, 2);
    await key('Escape', 27);
    await closed();
    await leaveMode();
    await enterMode();
    const cancelled = await targetPoint('opening');
    await call('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [cancelled] });
    await call('Input.dispatchTouchEvent', { type: 'touchCancel', touchPoints: [] });
    await firstChoice('opening');
    await pick('opening');
    // Opening on pointerup can send the same tap's compatibility click to
    // the newly shown backdrop, dismissing the editor before the owner types.
    await anchored('A plain sample sentence for selecting words.');
    await fits(360, [popover]);
    await replaceField(editor, tapComment);
    await click('Save');
    await closed();
    const touchSaved = await marksWhen('saving by touch preserves both current marks', m =>
      m.opening === carried.opening && m.chart === carried.chart);
    await leaveMode();
    await click('Comments');
    await click('Reattach #3…');
    await closed();
    await until('reattach enters Comment mode again', () => shell(`(${rendition})${vis}`));
    await firstChoice('chart');
    await pick('chart');
    await waitText('Saved target');
    await waitText('New target');
    assert.deepEqual(await shell(`Array.from(document.querySelectorAll('#demi-notebook blockquote'), e => e.textContent)`),
      [exactQuote, 'Deployment chart']);
    await click('Reattach #3');
    await waitText('Comment reattached.');
    const current = [...savedDesktop, tapComment];
    await notes(current);
    const reattached = await copyAll();
    hasNote(reattached, selected, edit);
    hasNote(reattached, 'Deployment chart', figureComment);
    hasNote(reattached, 'Deployment chart', rangeComment);
    hasNote(reattached, 'A plain sample sentence for selecting words.', tapComment);
    assert(!reattached.includes(`\nQuote:\n${exactQuote}\n`));
    assert(!reattached.includes('From an earlier version'), 'reattaching #3 leaves no stale notes');
    await key('Escape', 27);
    await closed();
    await firstChoice('opening', touchSaved.opening);
    const newMark = await marksWhen('choosing another target reveals the stored mark for the reattached figure', m =>
      isStored(m.chart));
    await firstChoice('chart', newMark.chart);
    await pick('chart');
    await anchored('Deployment chart');
    await replaceField(editor, duplicateComment);
    await click('Save');
    await closed();
    await click('Comments');
    await notes([...current, duplicateComment]);
    await clickEdit(5);
    await click('Delete');
    await waitText('Delete comment #5?');
    await click('Yes');
    await notes(current);
    await marksWhen('deleting one of two current comments at the same target keeps its mark', m =>
      m.chart === newMark.chart && m.opening === touchSaved.opening);
    await clickEdit(4);
    await click('Delete');
    await waitText('Delete comment #4?');
    await click('Cancel');
    await anchored('A plain sample sentence for selecting words.');
    assert(await active(editor), 'canceling delete restores focus to the editor');
    await click('Delete');
    await click('Yes');
    await notes(savedDesktop);
    await marksWhen('deleting the new opening note preserves the carried opening mark', m =>
      m.opening === touchSaved.opening && m.chart === newMark.chart);
    await reload();
    await enterMode();
    await marksWhen('reload restores the surviving marks', m =>
      m.opening === touchSaved.opening && m.chart === newMark.chart);
    await click('Comments');
    await notes(savedDesktop);
    await click('Clear comments');
    await waitText('Are you sure?');
    assert(await shell(`(() => {
      const cancel = ${control('Cancel')}, yes = ${control('Yes')};
      const a = cancel.getBoundingClientRect(), b = yes.getBoundingClientRect();
      return document.querySelector('#demi-notebook-heading').textContent === 'Are you sure?' &&
        document.activeElement === cancel && a.top === b.top && a.right <= b.left &&
        Math.abs(b.right - yes.parentElement.getBoundingClientRect().right) <= 1 &&
        yes.classList.contains('notebook-primary') && getComputedStyle(yes).backgroundColor !== getComputedStyle(cancel).backgroundColor;
    })()`), 'clear defaults to Cancel and places the filled Yes action at the right edge');
    await click('Cancel');
    await notes(savedDesktop);
    assert.equal((await readMarks()).chart, newMark.chart, 'canceling clear preserves the current mark');
    await click('Clear comments');
    await click('Yes');
    await waitText('No comments yet.');
    assert.equal(await shell(`Boolean(${control('Copy all')})`), false);
    await marksWhen('clear sends an empty saved set without a mode switch', m =>
      m.opening === noMark && m.chart === noMark);
    await reload();
    await enterMode();
    await click('Comments');
    await waitText('No comments yet.');
    assert.deepEqual(await readMarks(), { opening: noMark, chart: noMark, heading: noMark });
    console.log('phone: two exact notes carry forward; the duplicated reference stays manual; touch pan, reattach, save, delete, clear and copy remain intact');

    await key('Escape', 27);
    await closed();
    await firstChoice('opening');
    // Keep the normal touch journey above. Here, hide just the confirming tap's
    // compatibility click from the frame controller. Window capture precedes
    // document capture without touching the real down/up or any shell events.
    assert(await inFrame('/v/', `(() => {
      const target = document.querySelector('#opening');
      const probe = window.__demiItFrameTapProbe = new AbortController();
      const capture = {capture:true, passive:true, signal:probe.signal};
      window.addEventListener('pointerup', event => {
        if (event.isTrusted && event.isPrimary && event.pointerType === 'touch' && target.contains(event.target)) {
          probe.released = true;
        }
      }, capture);
      window.addEventListener('click', event => {
        // Only this tap is dispatched while the probe is installed. Its
        // compatibility click need not carry pointer metadata.
        if (probe.released && event.isTrusted && event.detail > 0) event.stopImmediatePropagation();
      }, capture);
      return true;
    })()`)());
    const quote = 'A plain sample sentence for selecting words.';
    try {
      await pick('opening');
      await until('trusted touch release on the opening paragraph', inFrame('/v/', 'window.__demiItFrameTapProbe?.released'));
      await anchored(quote);
    } finally {
      await inFrame('/v/', `(window.__demiItFrameTapProbe?.abort(), delete window.__demiItFrameTapProbe)`)();
    }
    await until('the touch-confirmed editor has focus', () => active(editor));
    const touchDraft = 'Keep this draft after tapping outside.';
    // Type immediately: a helper that taps the field to recover focus would
    // hide a compatibility mousedown stealing focus after the editor opened.
    await call('Input.insertText', {text: touchDraft});
    assert.equal(await shell(`document.querySelector(${JSON.stringify(editor)}).value`), touchDraft);
    await clickControl(`document.querySelector('.notebook-backdrop')`, 'outside the touch-confirmed editor');
    await closed();
    assert(await shell(`(${mode}).checked`), 'tap-away must leave Comment mode enabled');
    await until('tap-away restores focus to the rendition', () => active('iframe[sandbox="allow-scripts"]'));
    await click('Comments');
    await click('Resume draft');
    await anchored(quote);
    assert.equal(await shell(`document.querySelector(${JSON.stringify(editor)}).value`), touchDraft);
    await click('Cancel');
    await closed();
    console.log('phone: release without a frame click opens the editor; a later tap-away preserves the draft and restores focus');
  } else {
    await firstChoice('chart');
    await pick('chart');
    await anchored('Deployment chart');
    await replaceField(editor, figureComment);
    await click('Save');
    await closed();
    await click('Comments');
    await notes([figureComment]);
    hasNote(await copyAll(), 'Deployment chart', figureComment);
    await key('Escape', 27);
    await closed();
    // A whole pick here resolves to the figure. A native selection in the
    // indexed caption paragraph must round-trip to the exact text instead.
    const caption = 'figcaption p', word = 'Deployment', note = 'Clarify this caption word.';
    await dragWord(caption, 0, word.length, word);
    await anchored(word);
    await replaceField(editor, note);
    await click('Save');
    await closed();
    await leaveMode(); // A fresh rendition cannot reuse the original DOM selection.
    await click('Comments');
    await notes([figureComment, note]);
    await clickControl(anchorButton(2), 'saved selection in the figure caption');
    await closed();
    await until('exact saved caption run is highlighted and focused instead of the whole figure', inFrame('/v/', `(() => {
      const p = document.querySelector('${caption}');
      const [range] = CSS.highlights.get('demi-reference') ?? [];
      return document.hasFocus() && document.activeElement === p && getSelection().isCollapsed &&
        range?.startContainer === p.firstChild && range.endContainer === p.firstChild &&
        range.startOffset === 0 && range.endOffset === ${word.length} && range.toString() === '${word}';
    })()`));
    console.log('native: secure-origin copy and save; captured caption selection reveals its exact word in a fresh rendition');
  }
  assert.deepEqual(requestProblems, []);
}

async function listen(server, port = 0) {
  server.listen(port, '127.0.0.1');
  await once(server, 'listening');
  return server.address().port;
}

async function main() {
  const adapter = secure ? null : httpServer(originAdapter);
  if (adapter) read.host = `${hostname}:${await listen(adapter, Number(adapterPort))}`;
  // Fail closed for every origin except the exact loopback viewer/adapter.
  // Remove Chromium's implicit loopback proxy bypass for all other ports.
  const proxy = tcpServer(socket => socket.destroy());
  const proxyPort = await listen(proxy);
  const child = spawn(chrome, [
    '--headless', '--ozone-platform=headless', '--remote-debugging-pipe',
    `--user-data-dir=${join(directory, secure ? 'native-profile' : 'insecure-profile')}`,
    '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
    '--disable-component-update', '--disable-sync', '--disable-domain-reliability',
    '--disable-search-engine-choice-screen', '--disable-gpu', '--disable-breakpad',
    `--host-resolver-rules=${secure ? '' : `MAP ${hostname} 127.0.0.1, `}MAP * ~NOTFOUND, EXCLUDE 127.0.0.1`,
    `--proxy-server=http://127.0.0.1:${proxyPort}`,
    `--proxy-bypass-list=<-loopback>;${read.origin}`,
    'about:blank',
  ], { stdio: ['ignore', 'ignore', 'pipe', 'pipe', 'pipe'] });
  let errorLog = '';
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', data => { errorLog = (errorLog + data).slice(-4000); });
  const exit = new Promise(resolve => child.once('close', resolve));
  const timeout = setTimeout(() => {
    console.error(`Browser deadline exceeded: ${checkpoint}\n${errorLog}`);
    child.kill('SIGKILL');
    process.exit(1);
  }, 65_000);
  const cdp = connect(child);
  try {
    await exercise(cdp);
  } catch (error) {
    console.error(`Chromium at ${checkpoint}: ${errorLog}`);
    throw error;
  } finally {
    void cdp.send('Browser.close').catch(() => {});
    const kill = setTimeout(() => child.kill('SIGKILL'), 2_500);
    await exit;
    clearTimeout(kill);
    clearTimeout(timeout);
    proxy.close();
    adapter?.closeAllConnections();
    adapter?.close();
  }
}

main().catch(error => { console.error(error); process.exitCode = 1; });
