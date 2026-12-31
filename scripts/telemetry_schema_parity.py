#!/usr/bin/env python3
"""Cross-language parity check for the agent telemetry schema.

`packages/agent/src/harness/telemetry.ts` declares the span vocabulary as a
TypeScript literal that `satisfies TelemetrySchemaDefinition`;
`crates/pi-agent-core/src/telemetry.rs` declares the same vocabulary as a
serializable Rust value. The two are independent transcriptions, so nothing
stops them from drifting.

This script extracts the TypeScript literal, serializes the Rust value, and
diffs them field for field — span names, attribute keys, `required` flags,
value vocabularies, cardinalities, parent relationships and `errorWhen`
wording. It exits non-zero on any difference.

    python3 pi-rust/scripts/telemetry_schema_parity.py
    python3 pi-rust/scripts/telemetry_schema_parity.py --verbose

Why the TypeScript is sliced rather than imported: the module's runtime
imports pull in the whole workspace (`./context.ts` -> `@earendil-works/chord`),
which is not installed in every environment that runs this check. The schema
constants are pure data, so evaluating just that region is both sufficient
and dependency-free.
"""

from __future__ import annotations

import argparse
import json
import pathlib
import re
import subprocess
import sys

REPO_ROOT = pathlib.Path(__file__).resolve().parents[2]
TS_SOURCE = REPO_ROOT / "packages/agent/src/harness/telemetry.ts"
RUST_CRATE = REPO_ROOT / "pi-rust"

# Patterns that pick the four pure-data declarations out of the TypeScript
# source, ignoring the type-only and function-only code between them. Each
# pattern is anchored on its literal's actual terminator (`} as const
# satisfies TelemetrySchemaDefinition;` for the schemas, `] as const;` for
# the vocabulary arrays) so an upstream edit that adds a span cannot break
# extraction silently — the terminator is the schema's own boundary.
SCHEMA_PATTERN = re.compile(
    r"export const (?P<name>AI_TELEMETRY_SCHEMA|HARNESS_TELEMETRY_SCHEMA)"
    r" = \{(?P<body>.*?)\} as const satisfies TelemetrySchemaDefinition;",
    re.DOTALL,
)
ARRAY_PATTERN = re.compile(
    r"const (?P<name>HOOK_NAMES|EVENT_TYPES) = \[(?P<body>.*?)\] as const;",
    re.DOTALL,
)
# The harness schema inlines two helper objects (`operationStartAttributes`,
# `operationErrorAttributes`) as `...spread` references. They live in the
# same source file just above the harness schema; their data has to be in
# scope for the harness literal to evaluate.
HELPER_OBJECT_PATTERN = re.compile(
    r"const (?P<name>operationStartAttributes|operationErrorAttributes)"
    r" = \{(?P<body>.*?)\} as const;",
    re.DOTALL,
)


class ParityError(RuntimeError):
    """A parity check could not be carried out (as opposed to failing)."""


def extract_typescript_schema(source: str) -> dict:
    """Evaluate the schema literals in the TypeScript source as plain data."""
    # Extract the four pure-data declarations in one pass, then evaluate
    # them in a single Node script. The harness schema references two
    # helper objects (`operationStartAttributes`, `operationErrorAttributes`)
    # via JS spread, so they must be in scope before the schema itself.
    helpers: dict[str, str] = {
            match.group("name"): match.group("body")
            for match in HELPER_OBJECT_PATTERN.finditer(source)
        }
    schemas: dict[str, str] = {
            match.group("name"): match.group("body")
            for match in SCHEMA_PATTERN.finditer(source)
        }
    arrays: dict[str, str] = {
            match.group("name"): match.group("body")
            for match in ARRAY_PATTERN.finditer(source)
        }

    missing_schemas = {"AI_TELEMETRY_SCHEMA", "HARNESS_TELEMETRY_SCHEMA"} - set(schemas)
    if missing_schemas:
        raise ParityError(
            f"could not extract schemas {sorted(missing_schemas)} from {TS_SOURCE}"
        )

    pieces: list[str] = []
    payload_keys: list[str] = []
    for name, body in helpers.items():
        pieces.append(f"var {name} = {{{body}}};")
        payload_keys.append(name)
    # Declare `HOOK_NAMES` / `EVENT_TYPES` *before* the schemas that
    # reference them as bare identifiers — `var` hoists the binding but
    # leaves its value `undefined` until the assignment, so referencing
    # the array in a schema that is evaluated first would serialize as
    # no `values` field at all (the `undefined` gets dropped by
    # `JSON.stringify`).
    for name, body in arrays.items():
        pieces.append(f"var {name} = [{body}];")
        payload_keys.append(name)
    for name, body in schemas.items():
        pieces.append(f"var {name} = {{{body}}};")
        payload_keys.append(name)
    pieces.append(f"console.log(JSON.stringify({{ {', '.join(payload_keys)} }}));")
    script_text = "\n".join(pieces) + "\n"

    script = pathlib.Path("/tmp/pi_telemetry_schema_probe.mjs")
    script.write_text(script_text)
    result = subprocess.run(
        ["node", str(script)], capture_output=True, text=True, check=False
    )
    if result.returncode != 0:
        raise ParityError(
            f"evaluating the TypeScript schema failed:\n{result.stderr.strip()}"
        )
    return json.loads(result.stdout)


def read_rust_schema() -> dict:
    """Run the Rust dumper and parse its JSON."""
    result = subprocess.run(
        [
            "cargo",
            "run",
            "-q",
            "-p",
            "pi-agent-core",
            "--example",
            "dump_telemetry_schema",
        ],
        cwd=RUST_CRATE,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        raise ParityError(f"`dump_telemetry_schema` failed:\n{result.stderr.strip()}")
    return json.loads(result.stdout)


def normalize(value):
    """Sort mappings so the two encodings compare by content, not order.

    JavaScript object key order follows insertion order, which the Rust
    `IndexMap` mirrors, but the two files are independent transcriptions and
    a reordering in either is not a semantic difference. List order *is*
    significant (vocabularies and declared spans are ordered), so lists are
    left alone.
    """
    if isinstance(value, dict):
        return {key: normalize(value[key]) for key in sorted(value)}
    if isinstance(value, list):
        return [normalize(item) for item in value]
    return value


def diff(expected, actual, path="", out=None):
    """Collect every leaf-level difference between two JSON values."""
    if out is None:
        out = []
    if type(expected) is not type(actual):
        out.append(f"{path or '<root>'}: type {type(expected).__name__} != {type(actual).__name__}")
    elif isinstance(expected, dict):
        for key in sorted(set(expected) | set(actual)):
            if key not in expected:
                out.append(f"{path}.{key}: only in Rust")
            elif key not in actual:
                out.append(f"{path}.{key}: only in TypeScript")
            else:
                diff(expected[key], actual[key], f"{path}.{key}", out)
    elif isinstance(expected, list):
        if len(expected) != len(actual):
            out.append(
                f"{path}: length {len(expected)} (TypeScript) != {len(actual)} (Rust)"
            )
        for index, (left, right) in enumerate(zip(expected, actual)):
            diff(left, right, f"{path}[{index}]", out)
    elif expected != actual:
        out.append(f"{path}: {expected!r} (TypeScript) != {actual!r} (Rust)")
    return out


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--verbose",
        action="store_true",
        help="print the span/attribute inventory even when the check passes",
    )
    args = parser.parse_args()

    try:
        ts = extract_typescript_schema(TS_SOURCE.read_text())
        rust = read_rust_schema()
    except (ParityError, json.JSONDecodeError) as error:
        print(f"telemetry schema parity: {error}", file=sys.stderr)
        return 2

    differences = diff(
        normalize(
            {
                "schemas": [
                    ts["AI_TELEMETRY_SCHEMA"],
                    ts["HARNESS_TELEMETRY_SCHEMA"],
                ],
                "hookNames": ts.get("HOOK_NAMES", []),
                "eventTypes": ts.get("EVENT_TYPES", []),
            }
        ),
        normalize(
            {
                "schemas": rust["schemas"],
                "hookNames": rust.get("hookNames", []),
                "eventTypes": rust.get("eventTypes", []),
            }
        ),
    )

    span_count = sum(len(schema["spans"]) for schema in (ts["AI_TELEMETRY_SCHEMA"], ts["HARNESS_TELEMETRY_SCHEMA"]))
    attribute_count = sum(
        len(definition["startAttributes"]) + len(definition["endAttributes"])
        for schema in (ts["AI_TELEMETRY_SCHEMA"], ts["HARNESS_TELEMETRY_SCHEMA"])
        for definition in schema["spans"].values()
    )

    if differences:
        print(
            f"telemetry schema parity: {len(differences)} difference(s) "
            f"between packages/agent and crates/pi-agent-core",
            file=sys.stderr,
        )
        for line in differences:
            print(f"  {line}", file=sys.stderr)
        return 1

    print(
        f"telemetry schema parity: OK — {span_count} spans, "
        f"{attribute_count} attributes, identical to packages/agent"
    )
    if args.verbose:
        for name, schema in (
            ("AI_TELEMETRY_SCHEMA", ts["AI_TELEMETRY_SCHEMA"]),
            ("HARNESS_TELEMETRY_SCHEMA", ts["HARNESS_TELEMETRY_SCHEMA"]),
        ):
            print(f"  {name}")
            for span_name, definition in schema["spans"].items():
                parents = definition["parents"]
                where = (
                    parents["kind"]
                    if parents["kind"] == "spans"
                    else ", ".join(parents.get("spans", []))
                )
                print(
                    f"    {span_name:<28} parents={where:<20} "
                    f"start={len(definition['startAttributes'])} "
                    f"end={len(definition['endAttributes'])}"
                )
        for name in ("HOOK_NAMES", "EVENT_TYPES"):
            if name in ts:
                print(f"  {name}: {len(ts[name])} entries")
    return 0


if __name__ == "__main__":
    sys.exit(main())
