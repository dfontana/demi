// Use local pinned dev tools or explicit installed tools; never install packages
// or edit ~/.pi. PI_PACKAGE points to the installed Pi package (types only).
import { mkdtempSync, writeFileSync, rmSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
const root = fileURLToPath(new URL('.', import.meta.url));
const tools = resolve(process.env.BRIDGE_NODE_MODULES ?? join(root, 'node_modules'));
const pi = resolve(process.env.PI_PACKAGE ?? join(tools, '@earendil-works/pi-coding-agent'));
if (!existsSync(join(pi, 'dist/index.d.ts'))) throw new Error('Set PI_PACKAGE to an installed Pi package for host API typechecking');
const temp = mkdtempSync(join(tmpdir(), 'demi-bridge-ts-'));
try {
  const config = join(temp, 'tsconfig.json');
  writeFileSync(config, JSON.stringify({ compilerOptions: {
    noEmit: true, strict: true, target: 'ES2022', module: 'NodeNext', moduleResolution: 'NodeNext',
    allowImportingTsExtensions: true, skipLibCheck: true,
    typeRoots: [join(tools, '@types')], types: ['node'],
    paths: { '@earendil-works/pi-coding-agent': [join(pi, 'dist/index.d.ts')] },
  }, files: [join(root, 'index.ts'), join(root, 'generated.ts')] }));
  const out = spawnSync(process.execPath, [join(tools, 'typescript/bin/tsc'), '-p', config], { stdio: 'inherit' });
  process.exitCode = out.status ?? 1;
} finally { rmSync(temp, { recursive: true, force: true }); }
