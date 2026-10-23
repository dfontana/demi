// Usage: node src/bench-import.mjs <module>  -> prints import ms and RSS MB in a fresh process
const base = process.memoryUsage().rss;
const t = performance.now();
await import(process.argv[2]);
const ms = performance.now() - t;
console.log(JSON.stringify({ mod: process.argv[2], ms: +ms.toFixed(0), rssMB: +(process.memoryUsage().rss / 1048576).toFixed(0), baseRssMB: +(base / 1048576).toFixed(0) }));
