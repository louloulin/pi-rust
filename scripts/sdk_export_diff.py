#!/usr/bin/env python3
"""Diff the TS runtime exports of the SDK packages against what pi-rust provides.

Usage: scripts/sdk_export_diff.py [--pi target/debug/pi] [--ts-root ..]

Parses the runtime (non-type) exports of
  packages/coding-agent/src/index.ts  -> @earendil-works/pi-coding-agent
  packages/agent/src/index.ts         -> @earendil-works/pi-agent-core (star re-exports of agent-loop, agent, proxy, stream-fn)
then loads a probe extension in `pi --mode rpc` and reads the live module
namespace plus `globalThis.__pi_sdk_manifest()` (implemented / declared gaps).

Exit status 1 when a TS export is neither implemented nor a declared gap.
Declared gaps are printed with their reason: those are the "unavoidable" ones.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import tempfile

PROBE = r"""
import * as ca from "@earendil-works/pi-coding-agent";
import * as core from "@earendil-works/pi-agent-core";
import * as ai from "@earendil-works/pi-ai";
import fs from "node:fs";
export default function () {
  const manifest = JSON.parse(globalThis.__pi_sdk_manifest());
  const keys = (m) => Object.keys(m).filter((k) => k !== "default");
  fs.writeFileSync(process.env.PROBE_OUT, JSON.stringify({
    live: { "pi-coding-agent": keys(ca), "pi-agent-core": keys(core), "pi-ai": keys(ai) },
    manifest: {
      "pi-coding-agent": manifest["@earendil-works/pi-coding-agent"],
      "pi-agent-core": manifest["@earendil-works/pi-agent-core"],
      "pi-ai": manifest["@earendil-works/pi-ai"],
    },
  }));
}
"""


def strip_comments(src):
    return re.sub(r"//[^\n]*", "", src)


def runtime_names_from_index(src):
    src = strip_comments(src)
    names = set()
    for m in re.finditer(r"export\s+(type\s+)?\{(.*?)\}\s*from", src, re.S):
        if m.group(1):
            continue
        for part in m.group(2).split(","):
            p = part.strip()
            if not p or p.startswith("type "):
                continue
            if " as " in p:
                p = p.split(" as ")[1].strip()
            names.add(p)
    return names


def runtime_names_from_module(src):
    names = set()
    for m in re.finditer(r"^export\s+(?:async\s+)?(?:function\*?|const|let|class)\s+([A-Za-z0-9_$]+)", src, re.M):
        names.add(m.group(1))
    return names


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    ap = argparse.ArgumentParser()
    ap.add_argument("--pi", default=os.path.join(here, "..", "target", "debug", "pi"))
    ap.add_argument("--ts-root", default=os.path.join(here, "..", ".."))
    args = ap.parse_args()
    ts = os.path.abspath(args.ts_root)

    expected = {}
    with open(os.path.join(ts, "packages/coding-agent/src/index.ts")) as f:
        expected["pi-coding-agent"] = runtime_names_from_index(f.read())
    agent = set()
    base = os.path.join(ts, "packages/agent/src")
    with open(os.path.join(base, "index.ts")) as f:
        index_src = strip_comments(f.read())
    for m in re.finditer(r'export\s+\*\s+from\s+"\./([^"]+)\.ts"', index_src):
        with open(os.path.join(base, m.group(1) + ".ts")) as f:
            agent |= runtime_names_from_module(f.read())
    for m in re.finditer(r'export\s+\{\s*([A-Za-z0-9_$, ]+)\}\s+from\s+"\./stream-fn.ts"', index_src):
        agent |= {n.strip() for n in m.group(1).split(",") if n.strip()}
    expected["pi-agent-core"] = agent

    tmp = tempfile.mkdtemp(prefix="sdk_export_diff_")
    probe = os.path.join(tmp, "probe.mjs")
    out = os.path.join(tmp, "out.json")
    with open(probe, "w") as f:
        f.write(PROBE)
    env = dict(os.environ)
    env.update(HOME=tmp, PI_CODING_AGENT_DIR=os.path.join(tmp, "agent"), ANTHROPIC_API_KEY="x", PROBE_OUT=out)
    os.makedirs(env["PI_CODING_AGENT_DIR"], exist_ok=True)
    try:
        subprocess.run(
            [args.pi, "--mode", "rpc", "--no-session", "-e", probe],
            input='{"id":"1","type":"get_commands"}\n',
            text=True,
            env=env,
            capture_output=True,
            timeout=60,
        )
        with open(out) as f:
            data = json.load(f)
    finally:
        for name in os.listdir(tmp):
            p = os.path.join(tmp, name)
            if os.path.isfile(p):
                os.remove(p)

    bad = False
    for pkg, names in expected.items():
        live = set(data["live"][pkg])
        manifest = data["manifest"][pkg]
        reasons = manifest.get("reasons", {})
        missing = sorted(names - live)
        undeclared = [n for n in missing if n not in reasons]
        print(f"{pkg}: {len(names)} TS runtime exports, {len(names) - len(missing)} implemented, "
              f"{len(missing) - len(undeclared)} declared gaps, {len(undeclared)} missing")
        for n in missing:
            if n in reasons:
                print(f"  gap  {n}: {reasons[n]}")
        for n in undeclared:
            print(f"  MISSING {n}")
        bad = bad or bool(undeclared)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
