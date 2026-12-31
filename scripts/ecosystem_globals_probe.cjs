// Record the two global populations this project measures against.
//
//   node scripts/ecosystem_globals_probe.cjs > scripts/node_globals_v24.json
//
// Two lists, because one is not enough:
//
// * `node` — `Object.getOwnPropertyNames(globalThis)` in **module scope**.
//   Run this as a file, never with `node -e`: the `-e` evaluation context
//   leaks 46 names module scope does not have (every lazy builtin plus
//   `__dirname`, `require`, `exports`), which would report 46 gaps that do
//   not exist.
// * `ecmascript` — the same call inside a fresh `vm` realm. Those 67
//   names are the language, not the platform, and every engine has them.
//   Subtracting them is what turns "99.3% of globals covered" — a number
//   inflated by `Array`, `JSON` and `parseInt` — into a statement about
//   the compatibility surface. The split is measured, not transcribed
//   from the ECMAScript spec, so it cannot drift.
//
// The filename carries the node version on purpose: `globalThis` is not a
// stable surface, and a baseline recorded on one major is a claim about
// that major only.
const vm = require("node:vm");

console.log(
  JSON.stringify(
    {
      node: Object.getOwnPropertyNames(globalThis).sort(),
      ecmascript: Object.getOwnPropertyNames(vm.runInNewContext("globalThis")).sort(),
    },
    null,
    2,
  ),
);
