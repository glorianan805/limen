// Rebuild totals from downloaded raw objects and print SQL for a scratch D1.
// Usage: node scripts/rebuild-from-raw.mjs <directory of raw/*.ndjson files>
import { build } from "esbuild"; // installed with wrangler
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

const root = process.argv[2];
if (!root) {
  console.error("usage: node scripts/rebuild-from-raw.mjs <raw directory>");
  process.exit(2);
}
const bundle = await build({
  entryPoints: [new URL("../src/rebuild.ts", import.meta.url).pathname],
  bundle: true, format: "esm", platform: "neutral", write: false,
});
const { rebuild, rebuildSql } = await import(`data:text/javascript;base64,${Buffer.from(bundle.outputFiles[0].text).toString("base64")}`);
const files = [];
(function walk(dir) {
  for (const name of readdirSync(dir).sort()) {
    const path = join(dir, name);
    if (statSync(path).isDirectory()) walk(path);
    else if (name.endsWith(".ndjson")) files.push(path);
  }
})(root);
const rebuilt = await rebuild(files.map((f) => readFileSync(f, "utf8")));
process.stdout.write(rebuildSql(rebuilt));
console.error(`${files.length} objects, ${rebuilt.stats.size} total rows, ${rebuilt.skipped} lines skipped`);
