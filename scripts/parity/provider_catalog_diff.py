#!/usr/bin/env python3
"""Diff the built-in provider / model catalog of pi-rust against upstream pi.

Why this exists
---------------
Every parity doc in this repo quotes a model-catalog percentage, and none of
them is reproducible: the numbers were typed by hand after reading two files.
On 2026-10-12 the checked-in docs claimed a 72.5% CLI-flag completion while the
CLI actually parsed 44 flags, and the extension-API doc claimed 98.4% while the
live coverage script reported 100.0%. Hand-typed numbers rot silently.

This tool measures one thing only: **is the model you can name in the
TypeScript build also nameable in the Rust build.** It answers that by parsing
both catalogs' real sources, not their docs:

* upstream `packages/ai/src/providers/<name>.ts` declares the provider id, and
  `<name>.models.ts` points at `data/<name>.json`, a nested
  `{api: {modelId: Model}}` map. The catalog is generated; the JSON is the
  ground truth.
* this workspace's `crates/pi-ai/src/providers/registry.rs` declares the same
  thing as a `ProviderSpec` table whose `models:` field is either an inline
  `&[ModelSpec]` slice or the name of a `const NAME: &[ModelSpec]`.

A provider that upstream has and we do not is a hard failure for a user who
types `--provider opencode`: the CLI rejects the name outright.

Usage
-----
    python3 pi-rust/scripts/parity/provider_catalog_diff.py            # summary
    python3 pi-rust/scripts/parity/provider_catalog_diff.py --markdown # report table
    python3 pi-rust/scripts/parity/provider_catalog_diff.py --json     # machine readable

Exit code is 0 when the two catalogs are identical and 1 otherwise, so this
can be wired into a gate later.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path

# Provider modules that are not providers: shared helpers, the aggregator, the
# data-driven type shims, and the sub-directories.
TS_NON_PROVIDER_STEMS = {
    "all",
    "faux",
    "data-json.d",
    "opencode-headers",
    "radius-config",
    "cloudflare-auth",
    "cloudflare-stream",
    "bun-oauth",
    "compat",
    "env-api-keys",
    "models",
}


@dataclass
class ProviderEntry:
    """One provider as declared by either side."""

    provider_id: str
    api: str | None = None
    base_url: str | None = None
    models: list[str] = field(default_factory=list)
    source: str = ""


@dataclass
class Catalog:
    """Whole built-in catalog for one side."""

    providers: dict[str, ProviderEntry] = field(default_factory=dict)
    unparsed_sources: list[str] = field(default_factory=list)


def find_repo_root(start: Path) -> Path:
    """Walk up until the directory that holds both `pi-rust/` and `packages/`."""
    for candidate in [start, *start.parents]:
        if (candidate / "pi-rust" / "Cargo.toml").exists() and (candidate / "packages").is_dir():
            return candidate
    raise SystemExit(f"could not locate the pi repo root from {start}")


def strip_ts_comments(text: str) -> str:
    """Remove `//` line comments and `/* */` blocks so regexes see code only."""
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return re.sub(r"^\s*//.*$", "", text, flags=re.M)


def parse_ts_catalog(repo: Path) -> Catalog:
    """Read every provider module plus its generated JSON catalog."""
    providers_dir = repo / "packages" / "ai" / "src" / "providers"
    data_dir = providers_dir / "data"
    catalog = Catalog()

    # Files that declare a provider but defeat static extraction. They are
    # reported rather than skipped: a silent omission is the exact failure this
    # tool exists to catch.
    dynamic: list[str] = []

    for ts_file in sorted(providers_dir.glob("*.ts")):
        stem = ts_file.name[: -len(".ts")]
        if (
            stem in TS_NON_PROVIDER_STEMS
            or stem.endswith(".models")
            or stem.endswith(".d")
            # Image-generation providers belong to a separate catalog
            # (`builtinImagesProviders`), not the text model catalog.
            or stem.endswith("-images")
        ):
            continue
        source = strip_ts_comments(ts_file.read_text(encoding="utf-8"))
        # The provider id is the `id:` of the `createProvider({...})` argument,
        # not the first `id:` in the file: several providers declare auth
        # option ids (`{ id: "bearer-token", label: ... }`) above the call.
        call = re.search(r"return\s+createProvider\s*(?:<[^>]*>)?\s*\(\s*\{", source)
        if call:
            object_start = call.end() - 1
            object_end = split_top_level_braces(source, object_start)
            provider_body = source[object_start:object_end]
            id_match = re.search(r'\bid:\s*"([a-z0-9][a-z0-9.\-]*)"', provider_body)
            if not id_match:
                dynamic.append(ts_file.name)
                continue
            provider_id = id_match.group(1)
        else:
            # Providers that build a bare object instead of calling the helper
            # (`radius.ts` derives its id from options with a literal default).
            default_match = re.search(
                r'options\.(?:id|name)\s*\?\?\s*"([a-z0-9][a-z0-9.\-]*)"', source
            )
            if default_match:
                provider_id = default_match.group(1)
                provider_body = ""
            else:
                dynamic.append(ts_file.name)
                continue
        base_match = re.search(r'\bbaseUrl:\s*"([^"]*)"', provider_body)
        entry = ProviderEntry(
            provider_id=provider_id,
            base_url=base_match.group(1) if base_match else None,
            source=f"packages/ai/src/providers/{ts_file.name}",
        )

        # Model ids live in the generated JSON for this provider. The stem of
        # the provider module and of the JSON file agree by construction of
        # scripts/generate-models.ts.
        data_file = data_dir / f"{stem}.json"
        if data_file.exists():
            nested = json.loads(data_file.read_text(encoding="utf-8"))
            apis = list(nested.keys())
            if apis:
                entry.api = apis[0] if len(apis) == 1 else "+".join(sorted(apis))
            ids: list[str] = []
            for api_models in nested.values():
                ids.extend(api_models.keys())
            entry.models = sorted(ids)
        else:
            # `all.ts` lists providers whose catalog ships elsewhere (radius).
            provider_models = re.search(r"from \"\./([a-z0-9.\-]+)\.models\.ts\"", source)
            if provider_models:
                alt = data_dir / f"{provider_models.group(1)}.json"
                if alt.exists():
                    nested = json.loads(alt.read_text(encoding="utf-8"))
                    ids = [mid for api_models in nested.values() for mid in api_models]
                    entry.models = sorted(ids)
        catalog.providers[provider_id] = entry

    catalog.unparsed_sources = sorted(dynamic)
    return catalog


def split_top_level_braces(text: str, start: int) -> int:
    """Index just past the `}` that closes the `{` at `start`."""
    depth = 0
    in_string = False
    in_char = False
    escaped = False
    for index in range(start, len(text)):
        char = text[index]
        if escaped:
            escaped = False
            continue
        if char == "\\" and (in_string or in_char):
            escaped = True
            continue
        if in_string:
            if char == '"':
                in_string = False
            continue
        if in_char:
            if char == "'":
                in_char = False
            continue
        if char == '"':
            in_string = True
            continue
        if char == "'":
            in_char = True
            continue
        if char == "{":
            depth += 1
        elif char == "}":
            depth -= 1
            if depth == 0:
                return index + 1
    raise ValueError("unbalanced braces")


def match_delimiter(text: str, start: int, opener: str, closer: str) -> int:
    """Index of the delimiter closing `text[start]` (which must be `opener`)."""
    depth = 0
    in_string = False
    escaped = False
    for index in range(start, len(text)):
        char = text[index]
        if escaped:
            escaped = False
            continue
        if in_string:
            if char == "\\":
                escaped = True
            elif char == '"':
                in_string = False
            continue
        if char == '"':
            in_string = True
            continue
        if char == opener:
            depth += 1
        elif char == closer:
            depth -= 1
            if depth == 0:
                return index
    raise ValueError("unbalanced " + opener)

def rust_model_ids(expr: str, consts: dict[str, list[str]]) -> list[str]:
    """Model ids for a `models:` field — inline slice or a named `const`."""
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", expr.strip()):
        return list(consts.get(expr.strip(), []))
    return re.findall(r'ModelSpec::new\(\s*"([^"]+)"', expr)


def parse_rust_catalog(repo: Path) -> Catalog:
    """Read `BUILTIN_PROVIDERS` plus every `const *_MODELS` it references.

    The model tables no longer live in `registry.rs`: the 2026-10-13 catalog
    wiring moved them to the generated `generated_catalog.rs` (one
    `const <PROVIDER>_MODELS` per upstream provider), and `registry.rs` only
    names them. Both files are read here, generated first so an alias inside
    it resolves against its own tables.
    """
    providers_dir = repo / "pi-rust" / "crates" / "pi-ai" / "src" / "providers"
    registry = providers_dir / "registry.rs"
    generated = providers_dir / "generated_catalog.rs"
    text = registry.read_text(encoding="utf-8")

    # Named model tables. A table is either a literal slice or an alias of an
    # earlier one (`const MINIMAX_CN_MODELS: &[ModelSpec] = MINIMAX_MODELS;`).
    consts: dict[str, list[str]] = {}
    sources = [generated, registry] if generated.exists() else [registry]
    for source in sources:
        for match in re.finditer(
            r"const\s+([A-Z][A-Z0-9_]*)\s*:\s*&\[ModelSpec\]\s*(?:[^=]*)=\s*(.*?);\s*\n",
            source.read_text(encoding="utf-8"),
            flags=re.S,
        ):
            consts[match.group(1)] = rust_model_ids(match.group(2), consts)

    table_match = re.search(
        r"pub const BUILTIN_PROVIDERS\s*:\s*&\[ProviderSpec\]\s*=\s*&\[", text
    )
    if not table_match:
        raise SystemExit("BUILTIN_PROVIDERS not found in registry.rs")
    body_start = table_match.end()
    body_end = match_delimiter(text, body_start - 1, "[", "]")
    body = text[body_start:body_end]

    catalog = Catalog()
    cursor = 0
    while True:
        spec_match = re.search(r"ProviderSpec\s*\{", body[cursor:])
        if not spec_match:
            break
        open_brace = cursor + spec_match.end() - 1
        close_brace = split_top_level_braces(body, open_brace)
        block = body[open_brace + 1 : close_brace - 1]
        cursor = close_brace

        id_match = re.search(r'\bid:\s*"([^"]+)"', block)
        if not id_match:
            continue
        api_match = re.search(r"\bapi:\s*Api::([A-Za-z0-9_]+)", block)
        base_match = re.search(r'\bdefault_base_url:\s*"([^"]*)"', block)
        # The value is one line; match up to the end-of-line comma. An
        # inline `&[ModelSpec::new(...)]` slice has commas of its own, so
        # anchoring on the newline (not the first comma) is what keeps it
        # whole. `oauth:` no longer follows `models:` directly — the
        # generated catalog wires `base_url_by_api` in between.
        models_match = re.search(r"\bmodels:\s*(.*?),\s*\n", block, flags=re.S)
        entry = ProviderEntry(
            provider_id=id_match.group(1),
            api=api_match.group(1) if api_match else None,
            base_url=base_match.group(1) if base_match else None,
            source="pi-rust/crates/pi-ai/src/providers/registry.rs",
        )
        if models_match:
            entry.models = sorted(set(rust_model_ids(models_match.group(1), consts)))
        catalog.providers[entry.provider_id] = entry

    return catalog


def api_family(rust_api: str | None) -> str | None:
    """Map the Rust `Api` variant name onto the TS wire id."""
    if not rust_api:
        return None
    mapping = {
        "OpenAiChatCompletions": "openai-completions",
        "OpenAiResponses": "openai-responses",
        "AzureOpenAiResponses": "azure-openai-responses",
        "AnthropicMessages": "anthropic-messages",
        "GoogleGenerativeAi": "google-generative-ai",
        "BedrockConverse": "bedrock-converse",
        "CohereV2": "cohere-v2",
        "MistralConversations": "mistral-conversations",
        "OpenAiCodexResponses": "openai-codex-responses",
        "GoogleVertex": "google-vertex",
        "Faux": "faux",
    }
    return mapping.get(rust_api, rust_api)


def build_report(ts: Catalog, rust: Catalog) -> dict:
    """Everything both the JSON and Markdown renderers need, computed once."""
    ts_ids = set(ts.providers)
    rust_ids = set(rust.providers)
    shared = sorted(ts_ids & rust_ids)

    per_provider = []
    for provider_id in shared:
        ts_entry = ts.providers[provider_id]
        rust_entry = rust.providers[provider_id]
        ts_models = set(ts_entry.models)
        rust_models = set(rust_entry.models)
        per_provider.append(
            {
                "provider": provider_id,
                "ts_api": ts_entry.api,
                "rust_api": api_family(rust_entry.api) or rust_entry.api,
                "ts_models": len(ts_models),
                "rust_models": len(rust_models),
                "missing_models": sorted(ts_models - rust_models),
                "extra_models": sorted(rust_models - ts_models),
            }
        )

    return {
        "ts_provider_count": len(ts_ids),
        "rust_provider_count": len(rust_ids),
        "ts_model_count": sum(len(p.models) for p in ts.providers.values()),
        "rust_model_count": sum(len(p.models) for p in rust.providers.values()),
        "unparsed_upstream_sources": ts.unparsed_sources,
        "missing_providers": sorted(ts_ids - rust_ids),
        "extra_providers": sorted(rust_ids - ts_ids),
        "providers": per_provider,
    }


def render_markdown(report: dict, ts: Catalog, rust: Catalog) -> str:
    """Human-readable table for `docs/parity/`."""
    lines = [
        "# Built-in provider / model catalog diff",
        "",
        "Generated by `pi-rust/scripts/parity/provider_catalog_diff.py`.",
        "Upstream side: `packages/ai/src/providers/*.ts` + `data/*.json`.",
        "Rust side: `pi-rust/crates/pi-ai/src/providers/registry.rs`.",
        "",
        "## Totals",
        "",
        "| metric | upstream pi | pi-rust |",
        "|---|---|---|",
        f"| providers | {report['ts_provider_count']} | {report['rust_provider_count']} |",
        f"| model entries | {report['ts_model_count']} | {report['rust_model_count']} |",
        f"| provider coverage | — | {report['rust_provider_count'] / report['ts_provider_count'] * 100:.1f}% |",
        f"| model coverage | — | {report['rust_model_count'] / report['ts_model_count'] * 100:.1f}% |",
        "",
    ]

    if report["unparsed_upstream_sources"]:
        lines += [
            "## Upstream provider files this tool could not statically parse",
            "",
            "These are reported instead of skipped. Extend the parser before trusting",
            "the coverage numbers below.",
            "",
        ]
        lines += [f"- `packages/ai/src/providers/{name}`" for name in report["unparsed_upstream_sources"]]
        lines.append("")

    if report["missing_providers"]:
        lines += ["## Providers upstream has and pi-rust does not", ""]
        lines += ["| provider | models | api | upstream source |", "|---|---|---|---|"]
        for provider_id in report["missing_providers"]:
            entry = ts.providers[provider_id]
            lines.append(
                f"| `{provider_id}` | {len(entry.models)} | {entry.api} | `{entry.source}` |"
            )
        lines.append("")

    if report["extra_providers"]:
        lines += ["## Providers pi-rust has and upstream does not", ""]
        for provider_id in report["extra_providers"]:
            entry = rust.providers[provider_id]
            lines.append(f"- `{provider_id}` ({len(entry.models)} models) — `{entry.source}`")
        lines.append("")

    lines += [
        "## Per-provider model coverage (shared providers)",
        "",
        "| provider | upstream api | rust api | upstream models | rust models | missing | extra |",
        "|---|---|---|---|---|---|---|",
    ]
    for row in report["providers"]:
        lines.append(
            "| `{provider}` | {ts_api} | {rust_api} | {ts_models} | {rust_models} | {missing} | {extra} |".format(
                provider=row["provider"],
                ts_api=row["ts_api"],
                rust_api=row["rust_api"],
                ts_models=row["ts_models"],
                rust_models=row["rust_models"],
                missing=len(row["missing_models"]),
                extra=len(row["extra_models"]),
            )
        )
    lines.append("")

    offenders = [row for row in report["providers"] if row["missing_models"]]
    if offenders:
        lines += ["## Missing model ids per provider", ""]
        for row in offenders:
            listed = ", ".join(f"`{mid}`" for mid in row["missing_models"][:25])
            suffix = "" if len(row["missing_models"]) <= 25 else f" … (+{len(row['missing_models']) - 25})"
            lines.append(f"- **{row['provider']}** ({len(row['missing_models'])} missing): {listed}{suffix}")
        lines.append("")

    return "\n".join(lines)


def render_summary(report: dict) -> str:
    """Compact stdout form for interactive use."""
    total_missing_models = sum(len(row["missing_models"]) for row in report["providers"])
    return "\n".join(
        [
            f"providers: upstream {report['ts_provider_count']} vs pi-rust {report['rust_provider_count']}",
            f"models:    upstream {report['ts_model_count']} vs pi-rust {report['rust_model_count']}",
            f"missing providers: {len(report['missing_providers'])} {report['missing_providers']}",
            f"unparsed upstream provider sources: {report['unparsed_upstream_sources']}",
            f"extra providers:   {len(report['extra_providers'])} {report['extra_providers']}",
            f"missing model ids on shared providers: {total_missing_models}",
        ]
    )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", default=None)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--markdown", action="store_true")
    args = parser.parse_args()

    repo = Path(args.repo) if args.repo else find_repo_root(Path(__file__).resolve())
    ts = parse_ts_catalog(repo)
    rust = parse_rust_catalog(repo)
    report = build_report(ts, rust)

    if args.json:
        print(json.dumps(report, indent=2, sort_keys=True))
    elif args.markdown:
        print(render_markdown(report, ts, rust))
    else:
        print(render_summary(report))

    identical = (
        not report["missing_providers"]
        and not report["extra_providers"]
        and not any(row["missing_models"] or row["extra_models"] for row in report["providers"])
    )
    return 0 if identical else 1


if __name__ == "__main__":
    sys.exit(main())
