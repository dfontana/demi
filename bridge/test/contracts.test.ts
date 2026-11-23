import assert from "node:assert/strict";
import { test } from "node:test";
import { LfJsonCodec, encodeCall } from "../src/client.ts";
import { method } from "../src/protocol.ts";

test("JSON-RPC uses exact LF framing and decodes split, CRLF, malformed and Unicode records", () => {
  assert.equal(encodeCall(9, method.AGENTS_LIST, {}),
    '{"jsonrpc":"2.0","id":9,"method":"agents.list","params":{}}\n');
  const codec = new LfJsonCodec();
  assert.deepEqual(codec.push('{"id":1,"result":'), []);
  const records = codec.push('true}\r\n{bad}\n{"text":"a\u2028b\u2029c"}\n');
  assert.equal(records.length, 3);
  assert.deepEqual(records[0], { line: '{"id":1,"result":true}', value: { id: 1, result: true } });
  assert.ok(records[1]?.error instanceof Error);
  assert.deepEqual(records[2]?.value, { text: "a\u2028b\u2029c" });
  assert.deepEqual(codec.push("\n"), []);
});
