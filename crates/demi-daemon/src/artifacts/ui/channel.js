// Trusted review shell: this port can only propose indexed targets or report a show result.
(() => {
  "use strict";
  const V = 1;
  const READY_TIMEOUT = 10000;
  const SHOW_TIMEOUT = 3000;
  const MAX_NODES = 1024;
  const MAX_RANGE = 1024;
  const MAX_LINES = 32;
  const MAX_TEXT = 8192;
  const MAX_SEQ = 0xffffffff;

  function hasShape(object, ...keys) {
    return object !== null && typeof object === "object" && !Array.isArray(object)
      && Object.keys(object).length === keys.length && keys.every(key => Object.hasOwn(object, key));
  }

  function mount({ host, url, page, edition, nodes, onState, onPick, onSelection, onShow }) {
    const frame = document.createElement("iframe");
    const index = new Map();
    const segmenter = typeof Intl.Segmenter === "function"
      ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;
    let state = "waiting";
    let loaded = false;
    let announced = false;
    let generation;
    let port;
    let deadline;
    let pending;
    let sent = 0;
    let received = 0;
    let messageWindow = 0;
    let messageCount = 0;

    function disconnect(next) {
      if (state === "unavailable" || state === "destroyed") return;
      // The shell cannot infer which element lost focus once the iframe is gone.
      const hadFrameFocus = next === "unavailable" && document.activeElement === frame && document.hasFocus();
      state = next;
      clearTimeout(deadline);
      if (pending) clearTimeout(pending.timeout);
      pending = null;
      window.removeEventListener("message", onBootstrap);
      window.removeEventListener("pagehide", fail);
      frame.removeEventListener("load", onLoad);
      if (port) port.close();
      frame.remove();
      if (next === "unavailable") {
        onSelection(null);
        onState(next, hadFrameFocus);
      }
    }

    function fail() {
      disconnect("unavailable");
    }

    function bound(data) {
      return data.v === V && data.page === page && data.edition === edition && data.generation === generation;
    }

    function validSelection(node, start, end) {
      const rec = index.get(node);
      if (!rec || rec.kind === "figure" || rec.kind === "section" || !segmenter || !Number.isInteger(start)
        || !Number.isInteger(end) || start < 0 || start >= end || end > rec.text.length
        || end - start > MAX_RANGE || !rec.text.slice(start, end).trim()) return false;
      const parts = segmenter.segment(rec.text);
      return parts.containing(start)?.index === start
        && (end === rec.text.length || parts.containing(end)?.index === end);
    }

    function validLines(node, through) {
      if (!Number.isInteger(through) || through < node || through - node >= MAX_LINES) return false;
      let length = through - node; // Joined canonical lines include one LF per boundary.
      for (let id = node; id <= through; id++) {
        const rec = index.get(id);
        if (rec?.kind !== "line" || rec.line !== id || rec.text.includes("\n")) return false;
        length += rec.text.length;
      }
      return length <= MAX_TEXT;
    }

    function onPort(event) {
      const data = event.data;
      const envelope = ["type", "v", "page", "edition", "generation", "seq"];
      if (event.ports.length || data === null || typeof data !== "object"
        || !bound(data) || data.seq > MAX_SEQ || data.seq !== received + 1) return fail();
      received = data.seq;
      const now = performance.now();
      if (now - messageWindow >= 1000) {
        messageWindow = now;
        messageCount = 0;
      }
      if (++messageCount > 96) return fail();
      if (state === "binding") {
        if (!hasShape(data, ...envelope) || data.type !== "bound") return fail();
        clearTimeout(deadline);
        state = "ready";
        return onState(state);
      }
      if (state !== "ready") return;
      switch (data.type) {
        case "pick":
          if (hasShape(data, ...envelope, "node") && index.has(data.node)) return onPick(data.node);
          break;
        case "selection":
        case "selectionResult": {
          const reply = data.type === "selectionResult";
          const fields = [...envelope, "node", "start", "end"];
          if (reply) fields.push("request");
          if (!hasShape(data, ...fields) || (reply && (pending?.type !== "selectionNow" || pending.request !== data.request))) break;
          const { node, start, end } = data;
          if (!(node === null && start === null && end === null) && !validSelection(node, start, end)) break;
          const range = node === null ? null : { node, start, end };
          if (!reply) return onSelection(range);
          const { callback, timeout } = pending;
          clearTimeout(timeout);
          pending = null;
          return callback(range);
        }
        case "shown":
          if (pending?.type === "show" && hasShape(data, ...envelope, "node", "request", "visible")
            && data.request === pending.request && data.node === pending.node && typeof data.visible === "boolean") {
            clearTimeout(pending.timeout);
            pending = null;
            return onShow({ node: data.node, visible: data.visible });
          }
          break;
      }
      fail();
    }

    function bind() {
      if (!loaded || !announced || state !== "waiting") return;
      try {
        // getRandomValues works on plain HTTP too. Never fall back to a predictable generation.
        generation = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte =>
          byte.toString(16).padStart(2, "0")).join("");
        const channel = new MessageChannel();
        port = channel.port1;
        port.onmessage = onPort;
        port.onmessageerror = fail;
        port.addEventListener("close", fail, { once: true });
        state = "binding";
        // The receiver has an opaque origin. The sole wildcard send contains no bearer,
        // metadata (including page), application data, or agent/note authority.
        frame.contentWindow.postMessage({ type: "bind", v: V, generation }, "*", [channel.port2]);
      } catch {
        fail();
      }
    }

    function onBootstrap(event) {
      if (event.source !== frame.contentWindow) return;
      const data = event.data;
      if (state !== "waiting" || announced || event.origin !== "null" || event.ports.length
        || !hasShape(data, "type", "v", "page", "edition") || data.type !== "ready"
        || data.v !== V || data.page !== page || data.edition !== edition) return fail();
      announced = true;
      bind();
    }

    function onLoad() {
      // A WindowProxy is stable across navigations. It does not authenticate a replacement document.
      if (loaded) return fail();
      loaded = true;
      bind();
    }

    function command(type, payload = {}, callback) {
      const needsReply = type === "show" || type === "selectionNow";
      if (state !== "ready" || (needsReply && pending)) return false;
      if (sent === MAX_SEQ) {
        fail();
        return false;
      }
      const seq = ++sent;
      const message = { type, v: V, page, edition, generation, seq, ...payload };
      if (needsReply) pending = { type, request: seq, node: payload.node, callback, timeout: setTimeout(fail, SHOW_TIMEOUT) };
      try {
        port.postMessage(message);
        return true;
      } catch {
        fail();
        return false;
      }
    }

    const handle = Object.freeze({
      show(node, detail) {
        if (!index.has(node)) return false;
        if (detail === undefined) return command("show", { node });
        if (hasShape(detail, "start", "end")) {
          const { start, end } = detail;
          return validSelection(node, start, end) && command("show", { node, start, end });
        }
        if (hasShape(detail, "through")) {
          const { through } = detail;
          return validLines(node, through) && command("show", { node, through });
        }
        return false;
      },
      mark: node => index.has(node) && command("mark", { node }),
      saved(ids) {
        if (!Array.isArray(ids) || ids.length > MAX_NODES) return false;
        const unique = new Set();
        for (const id of ids) {
          if (!index.has(id)) return false;
          unique.add(id);
        }
        return command("saved", { nodes: [...unique] });
      },
      clear: () => command("clear"),
      captureSelection: callback => typeof callback === "function" && command("selectionNow", undefined, callback),
      destroy() { disconnect("destroyed"); },
    });
    try {
      const destination = new URL(url, window.location.origin);
      if (destination.origin !== window.location.origin || !destination.pathname.startsWith("/v/")
        || destination.search || destination.hash || destination.username || destination.password
        || typeof page !== "string" || !/^N_[A-Za-z0-9_-]{32}:entry$/.test(page)
        || typeof edition !== "string" || !/^[1-9][0-9]{0,18}$/.test(edition)
        || !Array.isArray(nodes) || nodes.length > MAX_NODES) throw new Error();
      for (const [i, rec] of nodes.entries()) {
        if (!rec || rec.id !== i + 1 || typeof rec.text !== "string" || rec.text.length > MAX_TEXT) throw new Error();
        index.set(rec.id, { kind: rec.kind, text: rec.text, line: rec.line });
      }
      frame.title = "Rendered artifact entry";
      frame.setAttribute("sandbox", "allow-scripts");
      frame.setAttribute("allow", "clipboard-read 'none'; clipboard-write 'none'; fullscreen 'none'");
      frame.referrerPolicy = "no-referrer";
      frame.addEventListener("load", onLoad);
      window.addEventListener("message", onBootstrap);
      window.addEventListener("pagehide", fail, { once: true });
      deadline = setTimeout(fail, READY_TIMEOUT);
      frame.src = destination.href;
      host.append(frame);
    } catch {
      fail();
    }
    return handle;
  }

  window.DemiReviewChannel = Object.freeze({ mount });
})();
