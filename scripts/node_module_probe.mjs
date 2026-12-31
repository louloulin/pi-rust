// Print the export names real Node exposes for every `node:*` specifier.
//
// Paired with `scripts/node_module_coverage.py`, which diffs this against
// `docs/VIRTUAL_MODULE_MANIFEST.txt`. The filename convention carries the
// Node version, as `node_globals_v24.json` does: the export surface moves
// between majors, so a baseline is only meaningful when the Node that
// produced it is named.
//
// Usage:
//   node scripts/node_module_probe.mjs > scripts/node_module_baseline_v24.json
//
// Read the specifier list from the manifest rather than hard-coding it here,
// so bridging a new module automatically brings it under measurement.
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repo = join(dirname(fileURLToPath(import.meta.url)), "..");
const manifest = readFileSync(
  join(repo, "crates/pi-extensions/docs/VIRTUAL_MODULE_MANIFEST.txt"),
  "utf8",
);

const specifiers = manifest
  .split("\n")
  .map((line) => line.split(" | ")[0].trim())
  .filter((spec) => spec.startsWith("node:"));

const exports = {};

for (const specifier of specifiers) {
  try {
    const namespace = await import(specifier);
    exports[specifier] = Object.keys(namespace).sort();
  } catch (err) {
    // A specifier this Node build cannot import is reported as an error
    // string rather than an empty list: "Node does not have it" and "Node
    // has it but we do not" are different findings and must not collapse.
    exports[specifier] = { error: err.code || err.name };
  }
}

console.log(
  JSON.stringify({ node: process.version, exports }, null, 2) + "\n",
);
