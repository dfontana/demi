// Dependency-free generator for the bridge's selected Rust schema types.
// Unsupported schema constructs fail loudly instead of silently becoming any.
import { readFileSync, writeFileSync } from 'node:fs';
const schema = JSON.parse(readFileSync(new URL('../schema/demi-protocol.schema.json', import.meta.url)));
const defs = schema.$defs;
const needed = new Set(['SessionTraceRecord', 'AttachBeginParams', 'AttachEndParams', 'AttachResult', 'AttachStatus']);
function ts(s) {
  if (s.$ref) { const name = s.$ref.split('/').at(-1); needed.add(name); return name; }
  if ('const' in s) return JSON.stringify(s.const);
  if (s.enum) return s.enum.map(x => JSON.stringify(x)).join(' | ');
  if (s.anyOf || s.oneOf) return (s.anyOf ?? s.oneOf).map(ts).join(' | ');
  if (Array.isArray(s.type)) return s.type.map(type => ts({...s, type})).join(' | ');
  switch (s.type) {
    case 'null': return 'null';
    case 'boolean': return 'boolean';
    case 'string': return 'string';
    case 'number': case 'integer': return 'number';
    case 'array': return `Array<${ts(s.items)}>`;
    case 'object': {
      if (!s.properties && s.additionalProperties) return `Record<string, ${ts(s.additionalProperties)}>`;
      return `{\n${Object.entries(s.properties ?? {}).map(([k, v]) => `  ${JSON.stringify(k)}${s.required?.includes(k) ? '' : '?'}: ${ts(v)};`).join('\n')}\n}`;
    }
    default: throw new Error(`Unsupported schema: ${JSON.stringify(s)}`);
  }
}
let result = '// Generated from schema/demi-protocol.schema.json by generate.mjs. DO NOT EDIT.\n';
for (const name of needed) result += `export type ${name} = ${ts(defs[name])};\n`;
const dest = new URL('./generated.ts', import.meta.url);
if (process.argv.includes('--check')) {
  if (readFileSync(dest, 'utf8') !== result) throw new Error('bridge/generated.ts is stale');
} else writeFileSync(dest, result);
