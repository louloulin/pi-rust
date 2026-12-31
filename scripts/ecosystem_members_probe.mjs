// Record the member surface of the `node:*` specifiers this host registers.
//
//   node scripts/ecosystem_members_probe.mjs node:fs node:path … \
//     > scripts/node_module_members_v24.json
//
// Why this exists: `extension_ecosystem_coverage.py`'s `node:` specifier
// axis counts the *string* `"node:fs"`, which has been 96.4% for rounds
// while whole member surfaces moved into Rust underneath it. Landing
// `fs.watch` moved nothing on any axis, because nothing in the tool could
// see a member. This file is the node-side half of the axis that can.
//
// The list of specifiers is an argument, not a constant, so the recording
// is a function of the specifiers the repository currently registers
// rather than of a list typed here:
//
//   grep -ho 'specifier: "[^"]*"' crates/pi-extensions/src/runtime/builtins/*.rs \
//     | sed 's/specifier: //' | tr -d '"'
//
// Each entry is the **ESM namespace's** own keys, not `module.exports`'s:
// the question an extension asks is "can I `import { watch } from
// 'node:fs'`", and node builds that surface through cjs-module-lexer, so
// the two differ for some builtins. `default` is dropped for the same
// reason `VirtualModule::exports` drops it: node's own CJS interop adds
// `default` to every builtin, and counting it would report a gap that
// exists in no extension.
//
// The filename carries the node version, as `node_globals_v24.json` does:
// a member list is a claim about one major.
const specifiers = process.argv.slice(2);
if (specifiers.length === 0) {
  console.error("usage: node scripts/ecosystem_members_probe.mjs <specifier>…");
  console.error("see the header for where the specifier list comes from");
  process.exit(2);
}

const out = {};
for (const specifier of specifiers) {
  // A specifier this node build does not publish (or publishes only
  // behind a flag) must not abort the recording of the others: the gap
  // this axis exists to find is precisely "the host registers it, node
  // has a different surface, nobody noticed".
  try {
    const namespace = await import(specifier);
    out[specifier] = Object.keys(namespace)
      .filter((name) => name !== "default")
      .sort();
  } catch (err) {
    // `null` means "this specifier has no node surface at all", which is a
    // fact about the host's registry rather than a recording failure: the
    // host registers virtual modules of its own (`typebox`), and those are
    // not this axis's population. The coverage tool skips them.
    out[specifier] = null;
    if (specifier.startsWith("node:")) {
      console.error(`warning: ${specifier} did not load: ${err.message}`);
    }
  }
}

console.log(JSON.stringify(out, null, 2));
