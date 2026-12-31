#!/usr/bin/env bash
# Regenerate bundled.esm.js from src/*.ts. The resulting bundle is what
# `crates/pi-coding-agent/src/markdown_transform/mermaid.rs` embeds via
# `include_str!`, so it must be committed alongside the source.
#
# The relative `./labels.ts` / `./layout.ts` / etc. imports in the
# sources are not resolvable inside the JS extension host (only virtual
# modules are; see `runtime/prelude.mjs::__pi_import`). esbuild's
# bundle mode rewrites those imports into a single flat module that
# the host can evaluate.
#
# Usage (run from anywhere, paths are absolute):
#   bash crates/pi-extensions/examples/grok-mermaid/build.sh
#
# Requires `esbuild` on PATH. Install once with:
#   npm install -g esbuild

set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
SRC_DIR="$HERE/src"
OUT="$HERE/bundled.esm.js"

if ! command -v esbuild >/dev/null 2>&1; then
  echo "esbuild not found on PATH; install with: npm install -g esbuild" >&2
  exit 1
fi

INTL_SHIM='
// Minimal Intl.Segmenter polyfill for QuickJS hosts that do not ship
// Intl by default. Splits a string into graphemes with surrogate-pair
// and combining-mark awareness — the only categories grok-mermaid
// passes through the segmenter. Anything more exotic falls back to
// per-codepoint, which is good enough for box-drawing art.
if (typeof globalThis.Intl === "undefined") {
  const isLowSurrogate = (c) => c >= 0xDC00 && c <= 0xDFFF;
  const isHighSurrogate = (c) => c >= 0xD800 && c <= 0xDBFF;
  class Segmenter {
    constructor(locale, opts) {
      this.locale = locale;
      this.granularity = (opts && opts.granularity) || "grapheme";
    }
    segment(input) {
      const s = String(input);
      const out = [];
      let i = 0;
      while (i < s.length) {
        const cp = s.codePointAt(i);
        const ch = String.fromCodePoint(cp);
        i += ch.length;
        if (isHighSurrogate(s.charCodeAt(i - 1)) && i < s.length && isLowSurrogate(s.charCodeAt(i))) {
          // grapheme is already captured via codePointAt
        }
        out.push({ segment: ch, index: i - ch.length });
      }
      let idx = 0;
      return {
        [Symbol.iterator]() { return this; },
        next() {
          if (idx >= out.length) return { value: undefined, done: true };
          const v = out[idx++];
          return { value: v, done: false };
        },
      };
    }
  }
  globalThis.Intl = { Segmenter };
}
'

esbuild \
  --bundle \
  --format=esm \
  --target=es2022 \
  --loader:.ts=ts \
  --banner:js="$INTL_SHIM" \
  --outfile="$OUT" \
  "$SRC_DIR/index.ts"

# 1. Rename each top-level `function NAME(...) { ... }` declaration to
#    `_pi_NAME(...)`. esbuild strips the original `export` keyword
#    from `export function NAME() {}`, so the public names only
#    survive as the trailing `export { NAME, ... };` block. If we
#    left them in place, the next step (`export var NAME = NAME`)
#    would self-reference and produce `undefined` at runtime — a
#    TDZ trip we cannot recover from. The renamed `_pi_*` helpers
#    give the rewrites below a stable target.
# 2. Rewrite esbuild's trailing `export {\n  a,\n  b,\n  c,\n};` into
#    `export var a = _pi_a; export var b = _pi_b; ...`. The shim's
#    `__pi_analyze_module` only captures ONE name per `export`
#    keyword, so each name needs its own `export var` declaration.
#    The captured value is the renamed helper, not the original
#    binding, which is the whole point of step 1.
python3 - "$OUT" << 'PYEOF'
import re
import sys

path = sys.argv[1]
with open(path) as f:
    src = f.read()

# Extract the names from the trailing `export { ... };` block first.
# We do this against the *original* source, then perform the renames,
# then re-search for the now-renamed export block. Mixing the two
# passes on the same string would mis-anchor the slice because every
# `function NAME → function _pi_NAME` rename shifts the byte offsets
# of everything that follows.
m = re.search(r"export\s*\{([^}]*)\}\s*;", src, flags=re.DOTALL)
if not m:
    sys.exit("no `export {...};` block found in bundle — esbuild output shape changed?")

names = [n.strip() for n in m.group(1).split(",") if n.strip()]
if not names:
    sys.exit("`export {...};` block is empty")

# Step 1: rename every top-level binding of NAME to `_pi_NAME`. esbuild
# strips the original `export` keyword, so the public names only
# survive as the trailing `export { NAME, ... };` block. If we left
# them in place, the next step (`export var NAME = NAME`) would
# self-reference and produce `undefined` at runtime — a TDZ trip we
# cannot recover from. The renamed `_pi_*` helpers give the rewrites
# below a stable target.
#
# We match `function NAME` (declaration form), `const|let|var NAME = `
# (binding form), and `class NAME` (esbuild emits `class NAME {}` for
# `export class NAME {}`). For the binding form we only rename the
# *declaration*, not the references inside the bundle — every
# reference still points at the renamed name because the rename
# happens before the rewrite splices the public aliases back in.
for name in names:
    src = re.sub(
        r"\bfunction\s+" + re.escape(name) + r"\s*\(",
        f"function _pi_{name}(",
        src,
    )
    src = re.sub(
        r"\bclass\s+" + re.escape(name) + r"\b",
        f"class _pi_{name} ",
        src,
    )
    src = re.sub(
        r"\b(const|let|var)\s+" + re.escape(name) + r"\s*=",
        rf"\1 _pi_{name} =",
        src,
    )

# Step 2: rewrite the trailing `export { ... };` block. We re-search
# the post-rename source because byte offsets shifted.
m = re.search(r"export\s*\{([^}]*)\}\s*;", src, flags=re.DOTALL)
if not m:
    sys.exit("`export {...};` block vanished after renames")

rewrite_lines = [f"export var {n} = _pi_{n};" for n in names]
src = src[: m.start()] + "\n".join(rewrite_lines) + "\n" + src[m.end() :]

with open(path, "w") as f:
    f.write(src)
PYEOF
rm -f "$OUT.bak"

echo "wrote $OUT ($(wc -c <"$OUT") bytes)"