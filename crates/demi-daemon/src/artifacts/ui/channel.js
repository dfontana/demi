// Trusted review shell: this port can only propose indexed targets or report a show result.
(() => {
  "use strict";
  const { V, MAX_NODES, MAX_SEQ, envelope, channelPage, channelEdition, hasShape,
    validEnvelope, selectionQuote, logicalLines } = DemiReviewPolicy;
  const READY_TIMEOUT = 10000;
  const SHOW_TIMEOUT = 3000;

  // A frame can only explain a refusal, never supply text for the status line.
  // Map lookups use exact keys (no coercion); only bounded counts cross with them.
  const bootstrap = ["type", "v", "page", "edition"];
  const frameErrors = new Map([
    ["BOOT-OUTLINE", "This preview supports outlines only."],
    ["BOOT-ERROR", "Preview setup failed."],
    ["INDEX-TEMPLATE", "The target index is missing or misplaced."],
    ["INDEX-NONTEXT", "The target index contains a non-text node."],
    ["INDEX-SIZE", "The target index is too large."],
    ["INDEX-JSON", "The target index is not valid JSON."],
    ["INDEX-RECORDS", "Invalid target list."],
    ["STYLE-COUNT", "Too many stylesheets."],
    ["STYLE-PATH", "Invalid stylesheet reference."],
    ["STYLE-SHEET", "A loaded stylesheet is unavailable."],
    ["STYLE-ERROR", "A stylesheet failed to load."],
    ["STYLE-TIMEOUT", "Stylesheet loading timed out."],
    ["STYLE-MARK", "Could not apply comment highlights."],
  ]);
  const nodeErrors = new Map([
    ["NODE-ID", "Invalid target number in the index."],
    ["NODE-MARK", "Target number mismatch."],
    ["NODE-PLACE", "Target outside the expected document structure."],
    ["NODE-TAG", "Target tag mismatch."],
    ["NODE-KIND", "Invalid target kind for this tag."],
    ["NODE-TEXT", "Invalid target text in the index."],
    ["NODE-LINE", "Line number mismatch."],
    ["NODE-PARENT", "Target parent mismatch."],
  ]);

  function frameFailure(data) {
    const fields = [...bootstrap, "reason"];
    const { reason, node, actual, expected } = data;
    if (frameErrors.has(reason) && hasShape(data, ...fields)) return `[${reason}] ${frameErrors.get(reason)}`;
    if (nodeErrors.has(reason) && hasShape(data, ...fields, "node")
      && Number.isInteger(node) && node >= 1 && node <= MAX_NODES) return `[${reason} ${node}] ${nodeErrors.get(reason)}`;
    if (reason === "NODE-COUNT" && hasShape(data, ...fields, "actual", "expected")
      && Number.isInteger(actual) && actual >= 0 && actual <= MAX_NODES + 1
      && Number.isInteger(expected) && expected >= 0 && expected <= MAX_NODES && actual !== expected) {
      return `[NODE-COUNT] Found ${actual > MAX_NODES ? `over ${MAX_NODES}` : actual} targets; expected ${expected}.`;
    }
    return null;
  }

  // The trusted shell supplies a lookup into its validated, immutable index.
  function mount({ host, url, page, edition, nodeAt, onState, onPick, onSelection, onShow }) {
    const frame = document.createElement("iframe");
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

    function disconnect(next, diagnostic) {
      if (state === "unavailable" || state === "destroyed") return;
      // The shell cannot infer which element lost focus once the iframe is gone.
      const hadFrameFocus = next === "unavailable" && document.activeElement === frame && document.hasFocus();
      state = next;
      clearTimeout(deadline);
      if (pending) clearTimeout(pending.timeout);
      pending = null;
      window.removeEventListener("message", onBootstrap);
      window.removeEventListener("pagehide", onHide);
      frame.removeEventListener("load", onLoad);
      if (port) port.close();
      frame.remove();
      if (next === "unavailable") {
        onSelection(null);
        onState(next, hadFrameFocus, diagnostic);
      }
    }

    function fail(diagnostic) {
      disconnect("unavailable", diagnostic);
    }

    function onHide() {
      fail("[BOOT-HIDE] The review page was hidden.");
    }

    function onTimeout() {
      if (loaded && announced) return fail("[WAIT-BOUND] Timed out after load and ready; no binding reply.");
      if (loaded) return fail("[WAIT-READY] Timed out after load; no ready message.");
      if (announced) return fail("[WAIT-LOAD] Timed out after ready; no load event.");
      fail("[WAIT-BOTH] Timed out before load or ready.");
    }

    function onPort(event) {
      if (!validEnvelope(event, page, edition, generation, received)) return fail(state === "binding"
        ? "[BIND-ENVELOPE] Invalid binding reply envelope." : "[PORT-ENVELOPE] Invalid channel envelope.");
      const { data } = event;
      received = data.seq;
      const now = performance.now();
      if (now - messageWindow >= 1000) {
        messageWindow = now;
        messageCount = 0;
      }
      if (++messageCount > 96) return fail("[PORT-RATE] Too many channel messages.");
      if (state === "binding") {
        if (!hasShape(data, ...envelope) || data.type !== "bound") return fail("[BIND-REPLY] Unexpected binding reply.");
        clearTimeout(deadline);
        state = "ready";
        return onState(state);
      }
      if (state !== "ready") return;
      switch (data.type) {
        case "pick":
          if (hasShape(data, ...envelope, "node") && nodeAt(data.node)) return onPick(data.node);
          break;
        case "selection":
        case "selectionResult": {
          const reply = data.type === "selectionResult";
          const fields = [...envelope, "node", "start", "end"];
          if (reply) fields.push("request");
          if (!hasShape(data, ...fields) || (reply && (pending?.type !== "selectionNow" || pending.request !== data.request))) break;
          const { node, start, end } = data;
          if (!(node === null && start === null && end === null) && !selectionQuote(nodeAt(node), start, end)) break;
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
      fail("[PORT-MESSAGE] Unexpected channel message.");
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
        port.onmessageerror = () => fail(state === "binding"
          ? "[BIND-DECODE] Unreadable binding reply." : "[PORT-DECODE] Unreadable channel message.");
        port.addEventListener("close", () => fail(state === "binding"
          ? "[BIND-CLOSE] Channel closed during binding." : "[PORT-CLOSE] Comment channel closed."), { once: true });
        state = "binding";
        // The receiver has an opaque origin. The sole wildcard send contains no bearer,
        // metadata (including page), application data, or agent/note authority.
        frame.contentWindow.postMessage({ type: "bind", v: V, generation }, "*", [channel.port2]);
      } catch {
        fail(state === "binding" ? "[BIND-SEND] Could not send the binding request."
          : "[BIND-SETUP] Could not create the comment channel.");
      }
    }

    function onBootstrap(event) {
      if (event.source !== frame.contentWindow) return;
      const data = event.data;
      if (state !== "waiting" || announced) return fail("[BOOT-EXTRA] Unexpected frame message after ready.");
      if (event.origin !== "null") return fail("[BOOT-ORIGIN] Unexpected frame origin.");
      if (event.ports.length) return fail("[BOOT-PORT] Unexpected startup port.");
      const refusal = data?.type === "unsupported" && frameFailure(data);
      if (!refusal && !hasShape(data, ...bootstrap)) return fail("[BOOT-SHAPE] Unexpected startup message format.");
      if (data.v !== V) return fail("[BOOT-VERSION] Startup version mismatch.");
      if (data.page !== page) return fail("[BOOT-PAGE] Startup page mismatch.");
      if (data.edition !== edition) return fail("[BOOT-EDITION] Startup edition mismatch.");
      if (refusal) return fail(refusal);
      if (data.type === "unsupported") return fail("[BOOT-UNSUPPORTED] Preview setup is unsupported.");
      if (data.type !== "ready") return fail("[BOOT-TYPE] Unexpected startup message type.");
      announced = true;
      bind();
    }

    function onLoad() {
      // A WindowProxy is stable across navigations. It does not authenticate a replacement document.
      if (loaded) return fail("[BOOT-RELOAD] The comment frame loaded twice.");
      loaded = true;
      bind();
    }

    function command(type, payload = {}, callback) {
      const needsReply = type === "show" || type === "selectionNow";
      if (state !== "ready" || (needsReply && pending)) return false;
      if (sent === MAX_SEQ) {
        fail("[PORT-LIMIT] Channel message limit reached.");
        return false;
      }
      const seq = ++sent;
      const message = { type, v: V, page, edition, generation, seq, ...payload };
      if (needsReply) pending = { type, request: seq, node: payload.node, callback,
        timeout: setTimeout(() => fail(type === "show" ? "[WAIT-SHOW] Reference display timed out."
          : "[WAIT-SELECTION] Selection check timed out."), SHOW_TIMEOUT) };
      try {
        port.postMessage(message);
        return true;
      } catch {
        fail("[PORT-SEND] Could not send a channel message.");
        return false;
      }
    }

    const handle = Object.freeze({
      show(node, detail) {
        const item = nodeAt(node);
        if (!item) return false;
        if (detail === undefined) return command("show", { node });
        if (hasShape(detail, "start", "end")) {
          const { start, end } = detail;
          return Boolean(selectionQuote(item, start, end)) && command("show", { node, start, end });
        }
        if (hasShape(detail, "through")) {
          const { through } = detail;
          return Boolean(logicalLines(nodeAt, node, through)) && command("show", { node, through });
        }
        return false;
      },
      mark: node => Boolean(nodeAt(node)) && command("mark", { node }),
      saved(ids) {
        if (!Array.isArray(ids) || ids.length > MAX_NODES) return false;
        const unique = new Set();
        for (const id of ids) {
          if (!nodeAt(id)) return false;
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
        || !channelPage(page) || !channelEdition(edition) || typeof nodeAt !== "function") throw new Error();
      frame.title = "Rendered artifact entry";
      frame.setAttribute("sandbox", "allow-scripts");
      frame.setAttribute("allow", "clipboard-read 'none'; clipboard-write 'none'; fullscreen 'none'");
      frame.referrerPolicy = "no-referrer";
      frame.addEventListener("load", onLoad);
      window.addEventListener("message", onBootstrap);
      window.addEventListener("pagehide", onHide, { once: true });
      deadline = setTimeout(onTimeout, READY_TIMEOUT);
      frame.src = destination.href;
      host.append(frame);
    } catch {
      fail("[BOOT-FRAME] Could not open the comment frame.");
    }
    return handle;
  }

  window.DemiReviewChannel = Object.freeze({ mount });
})();
