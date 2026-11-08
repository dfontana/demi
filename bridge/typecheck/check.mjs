// Read installed tools/declarations only. Never installs or fetches packages.
import { createRequire } from "node:module";
import { mkdtemp, writeFile, rm } from "node:fs/promises";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { spawnSync } from "node:child_process";

const require = process.env.DEMI_TS_NODE_MODULES
  ? createRequire(join(resolve(process.env.DEMI_TS_NODE_MODULES), "package.json"))
  : createRequire(import.meta.url);
// Pi is ESM-only: require.resolve(package) need not expose a require entry.
// Read its declared types instead, without importing or running host code.
function installedTypes(name) {
  for (const base of require.resolve.paths(name) ?? []) {
    const manifest = join(base, name, "package.json");
    if (!existsSync(manifest)) continue;
    const pkg = JSON.parse(readFileSync(manifest, "utf8"));
    const types = pkg.types ?? pkg.exports?.["."]?.types;
    if (!types) throw new Error(`${name} does not declare types`);
    return resolve(dirname(manifest), types);
  }
  throw new Error(`missing installed ${name}`);
}

let tsc, pi, typebox, nodeTypes;
try {
  tsc = require.resolve("typescript/lib/tsc.js");
  pi = installedTypes("@earendil-works/pi-coding-agent");
  typebox = installedTypes("typebox");
  nodeTypes = dirname(dirname(installedTypes("@types/node")));
} catch (error) {
  console.error("Strict tsc needs existing TypeScript 5.4+, Pi, TypeBox and @types/node. Set DEMI_TS_NODE_MODULES to an existing node_modules directory; no packages are installed.", error.message);
  process.exit(1);
}
const temporary = await mkdtemp(join(process.env.DEMI_CACHE_DIR ?? tmpdir(), "bridge-typecheck-"));
try {
  const config = join(temporary, "tsconfig.json");
  await writeFile(config, JSON.stringify({
    extends: fileURLToPath(new URL("tsconfig.json", import.meta.url)),
    compilerOptions: {
      typeRoots: [nodeTypes],
      paths: { "@earendil-works/pi-coding-agent": [pi], typebox: [typebox] },
    },
  }));
  const result = spawnSync(process.execPath, [tsc, "--project", config], { stdio: "inherit" });
  if (result.error) throw result.error;
  process.exitCode = result.status ?? 1;
} finally {
  await rm(temporary, { recursive: true, force: true });
}
