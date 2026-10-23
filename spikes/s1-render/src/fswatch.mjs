// Preload: log every fs write/mkdir/open-for-write and every read outside node_modules, to detect side effects.
import fs from "node:fs";
import fsp from "node:fs/promises";
import { syncBuiltinESMExports } from "node:module";
globalThis.__fsLog = [];
const log = (op, p) => { const s = String(p); if (!s.includes("node_modules")) globalThis.__fsLog.push(`${op} ${s}`); };
const wrap = (obj, name, op) => { const orig = obj[name]; if (typeof orig !== "function") return;
  obj[name] = function (p, ...rest) { log(op, p); return orig.call(this, p, ...rest); }; };
for (const n of ["writeFileSync","appendFileSync","mkdirSync","rmSync","renameSync","unlinkSync","writeFile","appendFile","mkdir","rm","rename","unlink","createWriteStream"]) wrap(fs, n, "WRITE:" + n);
for (const n of ["readFileSync","readFile","existsSync","statSync","readdirSync","openSync","access","accessSync","watch"]) wrap(fs, n, "read:" + n);
for (const n of ["writeFile","appendFile","mkdir","rm","rename","unlink"]) wrap(fsp, n, "WRITE:p." + n);
for (const n of ["readFile","access","stat","readdir","open"]) wrap(fsp, n, "read:p." + n);
syncBuiltinESMExports();
