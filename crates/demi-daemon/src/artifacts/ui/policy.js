// Pure checks shared by the trusted shell and the separately indexed opaque frame.
const DemiReviewPolicy = (() => {
  "use strict";
  const V = 1;
  const MAX_NODES = 1024;
  const MAX_RANGE = 1024;
  const MAX_LINES = 32;
  const MAX_TEXT = 8192;
  const MAX_SEQ = 0xffffffff;
  const envelope = Object.freeze(["type", "v", "page", "edition", "generation", "seq"]);
  const segmenter = typeof Intl.Segmenter === "function"
    ? new Intl.Segmenter(undefined, { granularity: "grapheme" }) : null;

  const channelPage = page => typeof page === "string" && /^N_[A-Za-z0-9_-]{32}:entry$/.test(page);
  const channelEdition = edition => typeof edition === "string" && /^[1-9][0-9]{0,18}$/.test(edition);

  function hasShape(object, ...keys) {
    return object !== null && typeof object === "object" && !Array.isArray(object)
      && Object.keys(object).length === keys.length && keys.every(key => Object.hasOwn(object, key));
  }

  function validEnvelope({ data, ports }, page, edition, generation, received) {
    return !ports.length && data !== null && typeof data === "object" && data.v === V
      && data.page === page && data.edition === edition && data.generation === generation
      && data.seq === received + 1 && data.seq <= MAX_SEQ;
  }

  const nodeAt = (nodes, id) => Number.isSafeInteger(id) && id >= 1 && id <= nodes.length ? nodes[id - 1] : undefined;
  const textTarget = item => item && item.kind !== "figure" && item.kind !== "section";

  function selectionQuote(item, start, end, maxLength = MAX_RANGE) {
    if (!textTarget(item) || !segmenter || !Number.isInteger(start) || !Number.isInteger(end) || start < 0
      || start >= end || end > item.text.length || end - start > maxLength) return null;
    const quote = item.text.slice(start, end);
    if (!quote.trim()) return null;
    const parts = segmenter.segment(item.text);
    return parts.containing(start)?.index === start
      && (end === item.text.length || parts.containing(end)?.index === end) ? quote : null;
  }

  function logicalLines(nodeAt, from, through) {
    if (!Number.isSafeInteger(from) || !Number.isSafeInteger(through) || from < 1
      || through < from || through - from >= MAX_LINES) return null;
    let length = through - from; // One LF between successive indexed lines.
    const lines = [];
    for (let id = from; id <= through; id++) {
      const item = nodeAt(id);
      if (item?.kind !== "line" || item.line !== id || item.text.includes("\n")) return null;
      length += item.text.length;
      if (length > MAX_TEXT) return null;
      lines.push(item);
    }
    return lines;
  }

  return { V, MAX_NODES, MAX_RANGE, MAX_TEXT, MAX_SEQ, envelope, canSelect: Boolean(segmenter), channelPage,
    channelEdition, hasShape, validEnvelope, nodeAt, textTarget, selectionQuote, logicalLines };
})();
if (typeof require === "function" && typeof module === "object" && module.exports) module.exports = DemiReviewPolicy;
