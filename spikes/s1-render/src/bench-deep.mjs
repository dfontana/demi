// Deep-import only the rendering modules by file path (bypasses the exports map; fragile).
const D = new URL("../node_modules/@earendil-works/pi-coding-agent/dist", import.meta.url).href;
const t = performance.now();
await Promise.all([
  import(D + "/modes/interactive/components/assistant-message.js"),
  import(D + "/modes/interactive/components/tool-execution.js"),
  import(D + "/modes/interactive/components/user-message.js"),
  import(D + "/core/tools/renderers/index.js"),
  import(D + "/modes/interactive/theme/theme.js"),
]);
console.log(JSON.stringify({ deep: true, ms: +(performance.now() - t).toFixed(0), rssMB: +(process.memoryUsage().rss / 1048576).toFixed(0) }));
