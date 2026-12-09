// This fixed controller runs only in the generated opaque review document.
// It has no note/storage/clipboard APIs and never transmits DOM text or URLs.
(() => {
  "use strict";
  const V = 1;
  const MAX_NODES = 1024;
  const MAX_SEQ = 0xffffffff;
  const MAX_RANGE = 1024;
  const MAX_LINES = 32;
  const MAX_TEXT = 8192;
  const REFERENCE = "demi-reference";
  const STYLE_TIMEOUT = 7000;
  const HOVER_MS = 100;
  const TAP_MS = 450;
  const TAP_DISTANCE = 8;
  const current = document.currentScript;
  const parentWindow = window.parent;
  if (!current || parentWindow === window) return;
  const { page, edition, origin } = current.dataset;
  try {
    if (typeof page !== "string" || !/^N_[A-Za-z0-9_-]{32}:entry$/.test(page)
      || typeof edition !== "string" || !/^[1-9][0-9]{0,18}$/.test(edition)
      || new URL(origin).origin !== origin || !/^https?:\/\//.test(origin)) return;
  } catch {
    return;
  }

  const recipes = new Map([
    ["heading", ["h1", "h2", "h3", "h4", "h5", "h6"]], ["paragraph", ["p"]],
    ["list-item", ["li"]], ["quote", ["blockquote"]], ["code", ["pre"]],
    ["cell", ["th", "td"]], ["section", ["article", "section"]],
    ["figure", ["img", "figure"]], ["line", ["span"]],
  ]);
  const segmenter = typeof Intl.Segmenter === "function"
    ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
  const nodes = new Map();
  const ids = new WeakMap();
  let markSheet;
  let generation;
  let port;
  let received = 0;
  let sent = 0;
  let bindingTimeout;
  let styleTimeout;
  let removeStyleListeners = [];
  let pointer = null;
  let gesture = null;
  let candidate = null;
  let armed = null;
  let chosen = null;
  let chosenThrough = null;
  let saved = new Set();
  let selection = null;
  let selectionSource = null;
  let selectionTimer;
  let hoverTimer;
  let tabStep = 0;
  let enterDown = false;
  let movingFocus = false;
  let keyboardInvoker = null;
  let active = false;
  let stopped = false;

  function hasShape(object, ...keys) {
    return object !== null && typeof object === "object" && !Array.isArray(object)
      && Object.keys(object).length === keys.length && keys.every(key => Object.hasOwn(object, key));
  }

  function manifest() {
    // The only handle is the trusted current script's immediately preceding template.
    const template = current.previousElementSibling;
    if (!template || template.localName !== "template" || !template.hasAttribute("data-demi-manifest")
      || template.content.childNodes.length !== 1 || template.content.firstChild.nodeType !== Node.TEXT_NODE) return false;
    const raw = template.content.firstChild.data;
    if (raw.length > 256 * 1024) return false;
    let records;
    try { records = JSON.parse(raw); } catch { return false; }
    if (!Array.isArray(records) || records.length > MAX_NODES) return false;
    const marked = document.querySelectorAll("[data-demi-node]");
    if (marked.length !== records.length) return false;
    for (const [i, record] of records.entries()) {
      const el = marked[i];
      const id = i + 1;
      if (!record || record.id !== id || el.getAttribute("data-demi-node") !== String(id)
        || el.namespaceURI !== "http://www.w3.org/1999/xhtml" || !document.body.contains(el)
        || el.localName !== record.tag || !recipes.get(record.kind)?.includes(record.tag)
        || typeof record.text !== "string" || record.text.length > MAX_TEXT
        || (el.localName === "span" && el.getAttribute("data-demi-line") !== String(record.line))
        || (closest(el.parentElement)?.id ?? null) !== record.parent) return false;
      const item = { id, el, kind: record.kind, text: record.text, line: record.line };
      nodes.set(id, item);
      ids.set(el, item);
    }
    return true;
  }

  function closest(el) {
    for (let depth = 0; el && depth <= 128; depth++, el = el.parentElement) {
      const item = ids.get(el);
      if (item) return item;
    }
    return null;
  }

  function paintable(el, mode, line = false) {
    for (let depth = 0; el && depth <= 128; depth++, el = el.parentElement) {
      const style = getComputedStyle(el);
      if (style.display === "none" || style.visibility !== "visible" || Number(style.opacity) <= 0.01
        || style.contentVisibility === "hidden" || style.position === "fixed") return false;
      // A CSS mask can erase pixels without removing the browser hit.
      if (style.maskImage && style.maskImage !== "none") return false;
      if (mode === "text") {
        if (style.textTransform !== "none" || style.transform !== "none" || style.filter !== "none"
          || (style.rotate && style.rotate !== "none") || (style.scale && style.scale !== "none")
          || (style.translate && style.translate !== "none")
          || (style.clipPath && style.clipPath !== "none")
          || (style.clip && style.clip !== "auto") || (style.zoom && style.zoom !== "1" && style.zoom !== "normal")
          || (style.textOverflow && style.textOverflow !== "clip")) return false;
        // A plain-text line can have a generated gutter. It's not a text run.
        if (!(line && ids.get(el)?.kind === "line")) {
          for (const pseudo of ["::before", "::after"]) {
            const content = getComputedStyle(el, pseudo).content;
            if (content && content !== "none" && content !== "normal") return false;
          }
        }
      }
    }
    return !el;
  }

  function viewport() {
    const visual = window.visualViewport;
    const left = visual?.offsetLeft ?? 0;
    const top = visual?.offsetTop ?? 0;
    return { left, top, right: left + (visual?.width ?? window.innerWidth),
      bottom: top + (visual?.height ?? window.innerHeight) };
  }

  function inside(box, x, y) {
    return x >= box.left && x < box.right && y >= box.top && y < box.bottom;
  }

  function hitAt(x, y, within) {
    if (!inside(viewport(), x, y)) return null;
    // Take only the top browser hit, never search behind an unrelated cover.
    const top = document.elementFromPoint(x, y);
    if (!top || (within && !within.contains(top)) || !paintable(top)) return null;
    const item = closest(top);
    if (!item) return null;
    // Prefer the whole indexed figure for hits on its image or caption.
    let imageOrCaption = false;
    for (let el = top; el; el = el.parentElement) {
      imageOrCaption ||= el.localName === "img" || el.localName === "figcaption";
      if (imageOrCaption) {
        const figure = ids.get(el);
        if (figure?.kind === "figure") return hitBox(figure, x, y) ? figure : null;
      }
    }
    return hitBox(item, x, y) ? item : null;
  }

  function eligible(item) {
    if (!paintable(item.el)) return false;
    if (item.kind === "figure") {
      const images = item.el.localName === "img" ? [item.el] : item.el.querySelectorAll("img");
      if (images.length > 128) return false;
      for (const image of images) {
        if (!image.complete || !image.naturalWidth || !image.naturalHeight || !paintable(image)
          || !Array.from(image.getClientRects()).some(box => box.width > 0 && box.height > 0)) return false;
      }
    } else if (item.kind === "section") {
      const headings = item.el.querySelectorAll("h1,h2,h3,h4,h5,h6");
      let found = false;
      for (let i = 0; i < Math.min(headings.length, MAX_NODES); i++) {
        const heading = headings[i];
        if (heading.closest("section,article") !== item.el || heading.textContent.trim() !== item.text) continue;
        found = paintable(heading) && Array.from(heading.getClientRects()).some(box => box.width > 0 && box.height > 0);
        break;
      }
      if (!found) return false;
    }
    return true;
  }

  function pointRect(item, x, y) {
    const rects = item.el.getClientRects();
    for (let i = 0; i < Math.min(rects.length, 128); i++) {
      const rect = rects[i];
      if (inside(rect, x, y)) return rect;
    }
    return null;
  }

  function hitBox(item, x, y) {
    return eligible(item) && pointRect(item, x, y) !== null;
  }

  function sample(rect, bounds) {
    const left = Math.max(bounds.left, rect.left);
    const right = Math.min(bounds.right, rect.right);
    const top = Math.max(bounds.top, rect.top);
    const bottom = Math.min(bounds.bottom, rect.bottom);
    return right > left && bottom > top ? document.elementFromPoint((left + right) / 2, (top + bottom) / 2) : null;
  }

  function shown(item) {
    if (!eligible(item)) return false;
    const bounds = viewport();
    const rects = item.el.getClientRects();
    for (let i = 0; i < Math.min(rects.length, 128); i++) {
      const hit = sample(rects[i], bounds);
      if (hit && item.el.contains(hit) && paintable(hit)) return true;
    }
    return false;
  }

  function keyboardHit(item, reveal = false) {
    if (!eligible(item)) return false;
    function witnesses() {
      const bounds = selectionBounds(item.el.parentElement);
      const rects = item.el.getClientRects();
      let hasBox = false;
      let inView = false;
      for (let i = 0; i < Math.min(rects.length, 128); i++) {
        const rect = rects[i];
        if (!(rect.width > 0 && rect.height > 0)) continue;
        hasBox = true;
        const left = Math.max(rect.left, bounds.left);
        const right = Math.min(rect.right, bounds.right);
        const top = Math.max(rect.top, bounds.top);
        const bottom = Math.min(rect.bottom, bounds.bottom);
        if (!(left < right && top < bottom)) continue;
        inView = true;
        // Use the pointer picker, including figure promotion, not just a
        // descendant hit. A nested target is not evidence for its parent.
        for (const fx of [0.5, 0.125, 0.875]) {
          for (const fy of [0.5, 0.125, 0.875]) {
            const x = left + (right - left) * fx;
            const y = top + (bottom - top) * fy;
            if (hitAt(x, y, item.el) === item) return true;
          }
        }
      }
      return inView || !hasBox ? false : null;
    }
    const found = witnesses();
    if (found !== null) return found;
    if (!reveal) return null;
    // Native focus normally reveals an offscreen stop. When skipping a covered
    // stop, reveal the next candidate explicitly but still require a fresh hit.
    item.el.scrollIntoView({ behavior: "instant", block: "center", inline: "nearest" });
    return witnesses() === true;
  }

  function focusIn(event) {
    if (!active || movingFocus || gesture || !event.isTrusted || !event.target.matches?.(":focus-visible")) return;
    const item = ids.get(event.target);
    if (!item || keyboardHit(item, true)) return;
    movingFocus = true;
    function advance(step) {
      for (let id = item.id + step; nodes.has(id); id += step) {
        const next = nodes.get(id);
        if (!keyboardHit(next, true)) continue;
        next.el.focus({ preventScroll: true });
        // A focus style can change the layout, and a box need not be focusable.
        if (document.activeElement === next.el && keyboardHit(next)) return true;
      }
      return false;
    }
    // Within the frame the Tab event supplies the direction. On native entry
    // from the shell there is no such event; try forward, then backward.
    if (!(tabStep ? advance(tabStep) : advance(1) || advance(-1))) document.activeElement?.blur?.();
    movingFocus = false;
  }

  function repaint() {
    // Outlines follow layout without introducing a box, a hit surface, or
    // a DOM attribute change that author selectors could use to change layout.
    // This important layer beats author stylesheets, not inline !important.
    const selector = id => `[data-demi-node="${id}"]`;
    const selected = new Set();
    if (chosen !== null) for (let id = chosen; id <= (chosenThrough ?? chosen); id++) selected.add(id);
    const stored = [...saved].filter(id => !selected.has(id)).map(selector).join(",");
    markSheet.textContent = '@layer{'
      + '[data-demi-node]{outline-offset:0!important}'
      + '[data-demi-node]:focus-visible{outline-offset:3px!important}'
      + ':where([data-demi-node]:focus-visible){outline:2px dotted #c08200!important}'
      + `::highlight(${REFERENCE}){background-color:#ffe48a!important;color:#231a08!important}`
      + (candidate !== null && !selected.has(candidate) && !saved.has(candidate)
        ? `${selector(candidate)}{outline:2px dotted #c08200!important}` : "")
      + (stored ? `${stored}{outline:2px dashed #62676d!important}` : "")
      + (selected.size ? `${[...selected].map(selector).join(",")}{outline:3px solid #c08200!important}` : "")
      + '}';
  }

  function announce(type, payload = {}) {
    if (!active) return;
    if (sent === MAX_SEQ) return stop();
    try {
      port.postMessage({ type, v: V, page, edition, generation, seq: ++sent, ...payload });
    } catch { stop(); }
  }

  function hovering() {
    if (!active) return;
    const next = pointer ? hitAt(pointer.x, pointer.y)?.id ?? null : null;
    if (next !== candidate) {
      candidate = next;
      repaint();
    }
  }

  function selectionBounds(el) {
    const bounds = viewport();
    for (; el; el = el.parentElement) {
      const style = getComputedStyle(el);
      const paint = /(?:^| )(?:paint|strict|content)(?: |$)/.test(style.contain)
        || style.contentVisibility === "auto";
      const clipX = paint || (style.overflowX && style.overflowX !== "visible");
      const clipY = paint || (style.overflowY && style.overflowY !== "visible");
      if (style.display === "inline" || (!clipX && !clipY)) continue;
      const rect = el.getBoundingClientRect();
      // The padding/scroll box excludes borders and scrollbars. Don't use an
      // overflow-clip margin or infer that positioned content escapes a clip.
      const left = rect.left + el.clientLeft;
      const top = rect.top + el.clientTop;
      if (clipX) {
        bounds.left = Math.max(bounds.left, left);
        bounds.right = Math.min(bounds.right, left + el.clientWidth);
      }
      if (clipY) {
        bounds.top = Math.max(bounds.top, top);
        bounds.bottom = Math.min(bounds.bottom, top + el.clientHeight);
      }
    }
    return bounds;
  }

  function rangeBoxWitness(rect, bounds, parent) {
    if (!rect.width || !rect.height || rect.left < bounds.left || rect.right > bounds.right
      || rect.top < bounds.top || rect.bottom > bounds.bottom) return false;
    const dx = Math.min(1, rect.width / 4);
    const dy = Math.min(1, rect.height / 4);
    const xs = [rect.left + dx, (rect.left + rect.right) / 2, rect.right - dx];
    const ys = [rect.top + dy, (rect.top + rect.bottom) / 2, rect.bottom - dy];
    // These hit witnesses rule out some covers. They aren't a claim about
    // every painted glyph or even the contrast of the selected text.
    return xs.every(x => ys.every(y => document.elementFromPoint(x, y) === parent));
  }

  function nativeRun() {
    const native = window.getSelection();
    // Conservative: one canonical text run only. Browsers may select across
    // decorations, hidden runs, or differently ordered inline fragments.
    if (!segmenter || !native || native.isCollapsed || native.rangeCount !== 1
      || native.anchorNode !== native.focusNode || native.anchorNode?.nodeType !== Node.TEXT_NODE) return null;
    const range = native.getRangeAt(0);
    if (range.startContainer !== native.anchorNode || range.endContainer !== native.anchorNode) return null;
    return range;
  }

  function canonicalRun(item, locate) {
    // Match the entire bounded browser tree to the generated text before
    // interpreting any offsets. Neither a text search nor innerText can do this.
    const walk = document.createTreeWalker(item.el, NodeFilter.SHOW_ALL);
    let run = null;
    let consumed = 0;
    let walked = 0;
    for (let node; (node = walk.nextNode());) {
      if (++walked > 4096) return null;
      if (node.nodeType !== Node.TEXT_NODE) continue;
      if (!item.text.startsWith(node.data, consumed)) return null;
      if (locate(node, consumed)) run = { text: node, before: consumed };
      consumed += node.data.length;
    }
    return consumed === item.text.length ? run : null;
  }

  function textTarget(item) {
    return item && item.kind !== "figure" && item.kind !== "section";
  }

  function validOffsets(item, start, end) {
    if (!textTarget(item) || !segmenter || !Number.isInteger(start) || !Number.isInteger(end) || start < 0 || start >= end
      || end > item.text.length || end - start > MAX_RANGE || !item.text.slice(start, end).trim()) return false;
    const parts = segmenter.segment(item.text);
    return parts.containing(start)?.index === start
      && (end === item.text.length || parts.containing(end)?.index === end);
  }

  function textRunOf(item, text) {
    const parent = text.parentElement;
    return closest(parent) === item && paintable(parent, "text", item.kind === "line");
  }

  function witnessedRange(item, range) {
    if (!textRunOf(item, range.startContainer)) return false;
    const parent = range.startContainer.parentElement;
    const rects = range.getClientRects();
    if (!rects.length || rects.length > 64) return false;
    const bounds = selectionBounds(parent);
    for (const rect of rects) if (!rangeBoxWitness(rect, bounds, parent)) return false;
    return true;
  }

  function readSelection(range) {
    if (!range) return null;
    const text = range.startContainer;
    const item = closest(text.parentElement);
    const count = range.endOffset - range.startOffset;
    if (!textTarget(item) || count <= 0 || count > MAX_RANGE || !textRunOf(item, text)) return null;
    const run = canonicalRun(item, node => node === text);
    if (!run) return null;
    const start = run.before + range.startOffset;
    const end = run.before + range.endOffset;
    return validOffsets(item, start, end) && witnessedRange(item, range) ? { node: item.id, start, end } : null;
  }

  function exactRange(item, start, end) {
    const run = canonicalRun(item, (text, before) => start >= before && end <= before + text.data.length);
    if (!run || !textRunOf(item, run.text)) return null;
    const range = document.createRange();
    range.setStart(run.text, start - run.before);
    range.setEnd(run.text, end - run.before);
    return range;
  }

  function scrollRange(range) {
    // A Range has no scrollIntoView. Center its own rect in any scrollport
    // clipping it, inside-out, rather than aiming at a large containing node.
    const shift = (start, end, min, max) => start >= min && end <= max ? 0 : (start + end - min - max) / 2;
    function scroll(container, bounds, x = true, y = true) {
      const rect = range.getBoundingClientRect();
      const left = x ? shift(rect.left, rect.right, bounds.left, bounds.right) : 0;
      const top = y ? shift(rect.top, rect.bottom, bounds.top, bounds.bottom) : 0;
      if (left || top) container.scrollBy({ left, top, behavior: "instant" });
    }
    for (let el = range.startContainer.parentElement; el; el = el.parentElement) {
      if (el === document.scrollingElement) continue;
      const style = getComputedStyle(el);
      const x = el.scrollWidth > el.clientWidth && /^(auto|scroll|hidden|overlay)$/.test(style.overflowX);
      const y = el.scrollHeight > el.clientHeight && /^(auto|scroll|hidden|overlay)$/.test(style.overflowY);
      if (!x && !y) continue;
      const rect = el.getBoundingClientRect();
      const left = rect.left + el.clientLeft;
      const top = rect.top + el.clientTop;
      scroll(el, { left, top, right: left + el.clientWidth, bottom: top + el.clientHeight }, x, y);
    }
    scroll(window, viewport());
  }

  function logicalLines(node, through) {
    if (!Number.isInteger(through) || through < node || through - node >= MAX_LINES) return null;
    let length = through - node;
    const lines = [];
    for (let id = node; id <= through; id++) {
      const item = nodes.get(id);
      if (item?.kind !== "line" || item.line !== id || item.text.includes("\n")) return null;
      length += item.text.length;
      lines.push(item);
    }
    return length <= MAX_TEXT ? lines : null;
  }

  function showReference(item, { start, end }, lines) {
    keyboardInvoker = null;
    trustedMark(null);
    if (!document.hasFocus() || !eligible(item) || lines?.some(line => line.el.textContent !== line.text)) return false;
    let range;
    if (start !== undefined) {
      if (!window.CSS?.highlights || typeof window.Highlight !== "function") return false;
      range = exactRange(item, start, end);
      if (!range) return false;
      scrollRange(range);
    } else {
      item.el.scrollIntoView({ behavior: "instant", block: lines ? "start" : "center", inline: "nearest" });
    }
    const witnessed = () => {
      // A caption's exact text run is a range target even though a whole-node
      // hit there correctly picks its enclosing figure.
      if (range) return witnessedRange(item, range);
      // A long logical span can continue past the viewport; paint all its
      // exact lines, but require hits on the first line and any in view.
      return keyboardHit(item) === true && (!lines || lines.slice(1).every(line => keyboardHit(line) !== false));
    };
    if (!witnessed() || !document.hasFocus()) return false;
    movingFocus = true;
    try {
      item.el.focus({ preventScroll: true });
      if (document.activeElement !== item.el || !document.hasFocus()) return false;
      if (!witnessed()) {
        item.el.blur();
        return false;
      }
    } finally {
      movingFocus = false;
    }
    if (range) window.CSS.highlights.set(REFERENCE, new window.Highlight(range));
    chosen = item.id;
    chosenThrough = lines?.at(-1).id ?? null;
    repaint();
    return true;
  }

  function setSelection(next, source = null, publish = true) {
    selectionSource = source;
    if (selection?.node === next?.node && selection?.start === next?.start && selection?.end === next?.end) return false;
    selection = next;
    if (publish) announce("selection", next ?? { node: null, start: null, end: null });
    return true;
  }

  function snapshot(range, publish = true) {
    const next = readSelection(range);
    const source = next ? { text: range.startContainer, start: range.startOffset, end: range.endOffset } : null;
    return setSelection(next, source, publish);
  }

  function queueSelection() {
    if (!active || !document.hasFocus()) return;
    // The expensive mapping is throttled; revocation is not. In particular an
    // invalid/new range cannot leave a previous token armed until the timer fires.
    if (selectionSource) {
      const range = nativeRun();
      if (!range || range.startContainer !== selectionSource.text || range.startOffset !== selectionSource.start
        || range.endOffset !== selectionSource.end) setSelection(null);
    }
    if (selectionTimer == null) {
      selectionTimer = setTimeout(() => {
        selectionTimer = null;
        if (active && document.hasFocus()) snapshot(nativeRun());
      }, HOVER_MS);
    }
  }

  function onFocus(event) {
    queueSelection();
    const invoker = keyboardInvoker;
    if (!active || !event.isTrusted || !invoker) return;
    // The shell can focus the opaque iframe, but it cannot focus its invoking
    // element. Let native focus land first; only repair a return to the body.
    setTimeout(() => {
      if (!active || keyboardInvoker !== invoker || !document.hasFocus()) return;
      keyboardInvoker = null;
      const { item } = invoker;
      if (document.activeElement !== document.body || !keyboardHit(item)) return;
      movingFocus = true;
      item.el.focus({ preventScroll: true });
      // Unlike a Tab, this return must not find a substitute if :focus changes
      // the layout and the original target no longer has a live witness.
      if (document.activeElement === item.el && !keyboardHit(item)) item.el.blur();
      movingFocus = false;
    }, 0);
  }

  function onBlur() {
    tabStep = 0;
    enterDown = false;
    pointer = null;
    cancelGesture();
    if (!active) return;
    // Browsers may collapse native selection on transfer to shell controls. If
    // there is still a range, check it now (not in a timer after focus transfer).
    // Otherwise retain only a snapshot that has not already been invalidated.
    if (window.getSelection()?.isCollapsed === false) snapshot(nativeRun());
  }

  function choose(item, keyboard = false) {
    if (armed !== item.id) {
      armed = item.id;
      paintChoice(item.id);
      return;
    }
    // One arm licenses one pick. Trusted mark/show and hover/focus never arm.
    armed = null;
    if (keyboard) keyboardInvoker = { item };
    announce("pick", { node: item.id });
  }

  function trustedMark(node) {
    // An explicit shell action supersedes any pending choice, but neither
    // saved marks nor shell actions license a later single tap.
    cancelGesture();
    armed = null;
    paintChoice(node);
  }

  function paintChoice(node) {
    window.CSS?.highlights?.delete(REFERENCE);
    chosen = node;
    chosenThrough = null;
    repaint();
  }

  function modified(event) {
    return event.ctrlKey || event.altKey || event.metaKey || event.shiftKey;
  }

  function pointerDown(event) {
    if (!active || !event.isTrusted) return;
    keyboardInvoker = null;
    tabStep = 0;
    const inProgress = gesture !== null;
    cancelGesture();
    setSelection(null);
    if (inProgress || !event.isPrimary || event.button !== 0 || modified(event)) return;
    const item = hitAt(event.clientX, event.clientY);
    if (!item) return;
    const rect = pointRect(item, event.clientX, event.clientY);
    if (!rect) return;
    const offsets = [];
    for (let el = document.elementFromPoint(event.clientX, event.clientY); el; el = el.parentElement) {
      offsets.push([el, el.scrollLeft, el.scrollTop]);
    }
    gesture = { id: event.pointerId, type: event.pointerType, item, rect, x: event.clientX, y: event.clientY,
      start: performance.now(), view: viewport(), scrollX: window.scrollX, scrollY: window.scrollY, offsets };
  }

  function closeEnough(event, start) {
    return Math.hypot(event.clientX - start.x, event.clientY - start.y) <= TAP_DISTANCE;
  }

  function pointerMove(event) {
    if (!active || !event.isTrusted) return;
    if (event.pointerType === "mouse") pointer = { x: event.clientX, y: event.clientY };
    if (gesture?.id === event.pointerId && !closeEnough(event, gesture)) cancelGesture();
  }

  function exactHit(event, start) {
    const view = viewport();
    if (Object.keys(view).some(key => view[key] !== start.view[key])
      || window.scrollX !== start.scrollX || window.scrollY !== start.scrollY
      || start.offsets.some(([el, x, y]) => el.scrollLeft !== x || el.scrollTop !== y)) return false;
    if (hitAt(event.clientX, event.clientY) !== start.item) return false;
    const rect = pointRect(start.item, event.clientX, event.clientY);
    return rect && ["left", "right", "top", "bottom"].every(side => rect[side] === start.rect[side]);
  }

  function pointerUp(event) {
    if (!active || !event.isTrusted) return;
    const start = gesture;
    cancelGesture();
    if (window.getSelection()?.isCollapsed === false) {
      snapshot(nativeRun());
      return;
    }
    queueSelection();
    if (!start || start.id !== event.pointerId || start.type !== event.pointerType
      || !event.isPrimary || event.button !== 0 || modified(event)
      || performance.now() - start.start > TAP_MS || !closeEnough(event, start) || !exactHit(event, start)) return;
    // The qualified release consumes the gesture. Implicit capture release,
    // leave and any compatibility click after it are not part of activation.
    choose(start.item);
  }

  function keydown(event) {
    if (!active || !event.isTrusted) return;
    if (event.key !== "Enter") keyboardInvoker = null;
    tabStep = 0;
    if (event.key === "Tab" && !event.ctrlKey && !event.altKey && !event.metaKey && !event.isComposing) {
      tabStep = event.shiftKey ? -1 : 1;
      const current = ids.get(document.activeElement);
      if (!current) return;
      const skipped = [];
      for (let id = current.id + tabStep; nodes.has(id); id += tabStep) {
        const next = nodes.get(id);
        // Exclude already unpickable stops from this native Tab. Don't scroll
        // to inspect offscreen stops; native focus will reveal and check them.
        if (keyboardHit(next) !== false) break;
        next.el.setAttribute("tabindex", "-1");
        skipped.push(next);
      }
      if (skipped.length) setTimeout(() => {
        if (active) for (const item of skipped) item.el.setAttribute("tabindex", "0");
      }, 0);
      return;
    }
    if (/^(?:Arrow(?:Left|Right|Up|Down)|Home|End|PageUp|PageDown|Escape)$/.test(event.key)
      || ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a")) setSelection(null);
    if (event.key !== "Enter" || enterDown || event.repeat) return;
    enterDown = true;
    if (gesture || event.isComposing || modified(event) || window.getSelection()?.isCollapsed === false) return;
    const item = ids.get(event.target);
    if (!item || document.activeElement !== item.el || !keyboardHit(item)) return;
    event.preventDefault();
    choose(item, true);
  }

  function cancelGesture() {
    gesture = null;
  }
  function moved() {
    // Scroll, pinch, and reflow never select. Existing outlines follow their boxes.
    cancelGesture();
    setSelection(null);
    queueSelection();
  }

  function finishStyles() {
    clearTimeout(styleTimeout);
    for (const remove of removeStyleListeners) remove();
    removeStyleListeners = [];
  }

  function stop() {
    stopped = true;
    active = false;
    keyboardInvoker = null;
    finishStyles();
    clearTimeout(bindingTimeout);
    clearTimeout(selectionTimer);
    clearInterval(hoverTimer);
    window.removeEventListener("message", onBind);
    if (port) port.close();
    window.CSS?.highlights?.delete(REFERENCE);
    for (const item of nodes.values()) item.el.removeAttribute("tabindex");
    markSheet?.remove();
  }

  function onPort(event) {
    const data = event.data;
    const envelope = ["type", "v", "page", "edition", "generation", "seq"];
    if (!active || event.ports.length || data === null || typeof data !== "object" || data.v !== V
      || data.page !== page || data.edition !== edition || data.generation !== generation
      || data.seq > MAX_SEQ || data.seq !== received + 1) return stop();
    received = data.seq;
    if (data.type === "saved") {
      if (!hasShape(data, ...envelope, "nodes") || !Array.isArray(data.nodes) || data.nodes.length > MAX_NODES
        || Object.keys(data.nodes).length !== data.nodes.length) return stop();
      const next = new Set();
      for (const id of data.nodes) {
        if (!nodes.has(id) || next.has(id)) return stop();
        next.add(id);
      }
      saved = next;
      repaint();
      return;
    }
    if (data.type === "clear" && hasShape(data, ...envelope)) {
      trustedMark(null);
      return;
    }
    if (data.type === "selectionNow" && hasShape(data, ...envelope)) {
      // Explicit shell action: answer now, not from a stale/throttled event.
      // Preserve a validated snapshot across focus transfer only if the browser
      // has dropped its native range; a new or invalid live range revokes it.
      const changed = (document.hasFocus() || window.getSelection()?.isCollapsed === false)
        && snapshot(nativeRun(), false);
      const range = selection ?? { node: null, start: null, end: null };
      announce("selectionResult", { ...range, request: received });
      if (changed) announce("selection", range);
      return;
    }
    const item = nodes.get(data.node);
    if (!item) return stop();
    if (data.type === "mark" && hasShape(data, ...envelope, "node")) {
      trustedMark(shown(item) ? item.id : null);
      return;
    }
    if (data.type !== "show") return stop();
    let lines;
    if (hasShape(data, ...envelope, "node", "start", "end")) {
      if (!validOffsets(item, data.start, data.end)) return stop();
    } else if (hasShape(data, ...envelope, "node", "through")) {
      lines = logicalLines(item.id, data.through);
      if (!lines) return stop();
    } else if (!hasShape(data, ...envelope, "node")) return stop();
    const visible = showReference(item, data, lines);
    announce("shown", { node: item.id, visible, request: received });
  }

  function onBind(event) {
    if (event.source !== parentWindow || event.origin !== origin) return;
    const data = event.data;
    if (!hasShape(data, "type", "v", "generation") || data.type !== "bind" || data.v !== V
      || typeof data.generation !== "string" || !/^[0-9a-f]{32}$/.test(data.generation)
      || event.ports.length !== 1) return stop();
    window.removeEventListener("message", onBind);
    clearTimeout(bindingTimeout);
    generation = data.generation;
    port = event.ports[0];
    port.onmessage = onPort;
    port.onmessageerror = stop;
    port.addEventListener("close", stop, { once: true });
    active = true;
    // Preparation drops author tabindex. Leave normal browser Tab and reverse
    // Tab (including transfer into/out of the frame) in control of focus.
    for (const item of nodes.values()) item.el.setAttribute("tabindex", "0");
    repaint();
    hoverTimer = setInterval(hovering, HOVER_MS);
    announce("bound");
  }

  function unsupported() {
    if (stopped) return;
    stop();
    parentWindow.postMessage({ type: "unsupported", v: V, page, edition }, origin);
  }

  function ready() {
    if (stopped) return;
    finishStyles();
    markSheet = document.createElement("style");
    document.head.append(markSheet);
    if (!markSheet.sheet) return unsupported();
    window.addEventListener("message", onBind);
    bindingTimeout = setTimeout(stop, 10000);
    parentWindow.postMessage({ type: "ready", v: V, page, edition }, origin);
  }

  function start() {
    if (stopped) return;
    try {
      if (document.documentElement.hasAttribute("data-demi-outline-only") || !manifest()) return unsupported();
      const links = document.querySelectorAll('link[rel="stylesheet"]');
      if (!links.length) return ready();
      if (links.length > 128) return unsupported();
      const resources = [];
      for (const link of links) {
        const relative = link.getAttribute("data-demi-style");
        // Preparation writes checked relative stylesheet markers only. The
        // response CSP and router additionally enforce the exact edition prefix.
        if (link.hasAttribute("href") || relative === null || relative.length > 261
          || !/^(?:\.\.\/){0,7}(?:[a-z0-9_-][a-z0-9_.-]{0,63}\/){0,7}[a-z0-9_-][a-z0-9_.-]{0,59}\.css$/i.test(relative)) {
          return unsupported();
        }
        resources.push({ link, relative });
      }
      let remaining = resources.length;
      for (const { link } of resources) {
        const loaded = () => {
          if (stopped) return;
          // A non-null sheet alone does NOT prove a successful resource load.
          if (!link.sheet) return unsupported();
          if (--remaining === 0) ready();
        };
        link.addEventListener("load", loaded, { once: true });
        link.addEventListener("error", unsupported, { once: true });
        removeStyleListeners.push(() => {
          link.removeEventListener("load", loaded);
          link.removeEventListener("error", unsupported);
        });
      }
      styleTimeout = setTimeout(unsupported, STYLE_TIMEOUT);
      for (const { link, relative } of resources) link.setAttribute("href", relative);
    } catch {
      unsupported();
    }
  }

  document.addEventListener("pointerdown", pointerDown, true);
  document.addEventListener("pointermove", pointerMove, true);
  document.addEventListener("pointerup", pointerUp, true);
  document.addEventListener("pointercancel", event => {
    if (event.isTrusted && gesture?.id === event.pointerId) cancelGesture();
  }, true);
  document.addEventListener("lostpointercapture", event => {
    if (event.isTrusted && gesture?.id === event.pointerId) cancelGesture();
  }, true);
  document.documentElement.addEventListener("pointerleave", event => {
    if (!event.isTrusted) return;
    pointer = null;
    cancelGesture();
  });
  document.addEventListener("selectionchange", queueSelection);
  document.addEventListener("focusin", focusIn);
  document.addEventListener("keydown", keydown);
  document.addEventListener("keyup", event => {
    if (!event.isTrusted) return;
    if (event.key === "Tab") tabStep = 0;
    if (event.key === "Enter") enterDown = false;
    queueSelection();
  });
  document.addEventListener("click", event => {
    // The generated rendition already has no authored destinations.
    if (event.target.closest?.("a")) event.preventDefault();
  }, true);
  document.addEventListener("dragstart", event => event.preventDefault(), true);
  window.addEventListener("scroll", moved, true);
  window.addEventListener("resize", moved);
  window.visualViewport?.addEventListener("resize", moved);
  window.visualViewport?.addEventListener("scroll", moved);
  window.addEventListener("focus", onFocus);
  window.addEventListener("blur", onBlur);
  window.addEventListener("pagehide", stop, { once: true });
  window.addEventListener("load", start, { once: true });
})();
