// Shared deterministic payloads for fake-harness.mjs and test.mjs.
export function bigData() {
  const unit = 'demi-shim-framing-0123456789abcdef';
  return unit.repeat(Math.ceil((2 * 1024 * 1024) / unit.length)).slice(0, 2 * 1024 * 1024);
}
export const SEP_TEXT = 'line separator para'; // raw U+2028/U+2029 survive JSON.stringify
