#!/usr/bin/env python3
"""Regenerate the built-in provider/model catalogue from the upstream sources.

Why this exists
---------------
`pi-rust`'s provider table is hand-written Rust (`crates/pi-ai/src/providers/
registry.rs`). Upstream's is generated from `packages/ai/src/providers/
data/*.json`, and the two drifted: the checked-in port lists 349 of the 1513
model ids upstream can name, and five providers are missing entirely, so
`pi --provider opencode` is rejected outright. The `FEATURE_GAP_ANALYSIS.md`
number for this was typed by hand and rotted.

This tool removes the hand from the loop. It reads the same ground truth the
TypeScript build reads, emits a normalized catalogue plus the Rust module text
that module would compile, and refuses to drift: `--check` regenerates both in
memory and byte-compares them against the checked-in artifacts, so a stale
artifact is a build failure rather than a silent lie.

The Rust output is run through `rustfmt` before it is compared or written, so
the artifact it produces is also what `cargo fmt --check` expects.

What it does *not* do
--------------------
It does not edit `registry.rs`. Substituting the generated module for the
hand-written tables is a separate change because six upstream providers are
*multi-api* (one id, several wire families; see `MULTI_API` below) and the
port's `ProviderSpec` carries a single `Api`. That restructure is P1 in
`docs/PARITY_VERIFICATION_2026-10-12.md`, and the generated module is the input
it needs.

Provider ids are transcribed verbatim. Renaming one (the port briefly served
upstream's `openai` Responses catalogue as `openai-responses`, which made
`--provider openai` unusable for interop) breaks every script and config that
names the id, so the generated table has to stay 1:1 with upstream.

Usage
-----
    python3 pi-rust/scripts/parity/generate_model_catalog.py
    python3 pi-rust/scripts/parity/generate_model_catalog.py --data-dir <pi-ai>/dist/providers/data
    python3 pi-rust/scripts/parity/generate_model_catalog.py --check
    python3 pi-rust/scripts/parity/generate_model_catalog.py --json-out ... --rust-out ...

`packages/ai/src/providers/data` is generated (gitignored) upstream. When it
is absent, pass `--data-dir` (or set `PI_AI_DATA_DIR`) to the `data`
directory of an installed `@earendil-works/pi-ai` package
(`dist/providers/data`). Since v1.3.0 each api table is keyed
`<type>:<id>`; only `chat` entries go into the chat catalogue. `classifier`
entries are emitted separately, as `crates/pi-ai/src/classifier/
generated_catalog.rs` (`CLASSIFIER_PROVIDERS`, upstream's `CLASSIFIER_MODELS`);
`image` models are not catalogued.

Each row also carries the request-shaping metadata the adapters read through
`pi_ai::model_meta`: image input, `thinkingLevelMap` and `compat` (as JSON
text, minus `allowedFallbackModels`, which does not shape requests).

Exit code is 0 when the artifacts are written (or, with `--check`, already
current) and 1 when `--check` finds drift.
"""

from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys

# Upstream api id -> Rust `Api` variant. Every family the catalogue uses
# must appear here or `rust_module` emits `None` for the override; the
# generator fails loudly instead of producing uncompilable text.
RUST_API = {
    "openai-completions": "Api::OpenAiChatCompletions",
    "openai-responses": "Api::OpenAiResponses",
    "azure-openai-responses": "Api::AzureOpenAiResponses",
    "anthropic-messages": "Api::AnthropicMessages",
    "google-generative-ai": "Api::GoogleGenerativeAi",
    "google-vertex": "Api::GoogleVertex",
    "bedrock-converse-stream": "Api::BedrockConverse",
    "mistral-conversations": "Api::MistralConversations",
    "openai-codex-responses": "Api::OpenAiCodexResponses",
    "faux": "Api::Faux",
}

# Upstream classifier api id -> Rust `KnownClassifierApi` variant.
RUST_CLASSIFIER_API = {
    "typesafe-system-one": "KnownClassifierApi::TypesafeSystemOne",
    "cloudflare-workers-ai-system-one": "KnownClassifierApi::CloudflareWorkersAiSystemOne",
    "llama-cpp-classify": "KnownClassifierApi::LlamaCppClassify",
    "openai-decisions": "KnownClassifierApi::OpenAiDecisions",
}

# Rows the port ships that the upstream data files no longer carry: mirror
# endpoints (`OPENAI_BASE_URL`-style proxies) and legacy ids that predate the
# current models.dev snapshot. Emitted after the upstream rows in the same
# table, marked in place, so lookups and pricing stay one table per provider.
#   (id, label, context_window, max_output_tokens, api, cost, reasoning)
SUPPLEMENTAL = {
    "deepseek": [
        ("deepseek-chat", "DeepSeek Chat", 128_000, 32_768, "openai-completions", None, None),
        ("deepseek-r1", "DeepSeek R1", 128_000, 65_536, "openai-completions", None, None),
        ("deepseek-v3.2", "DeepSeek V3.2", 128_000, 65_536, "openai-completions", None, None),
        ("deepseek-v4-flash", "DeepSeek V4 Flash", 1_000_000, 384_000, "openai-completions", None, True),
    ],
}

# Upstream provider ids the Rust registry still serves under an older name,
# with the wire family its `ProviderSpec::api` pins. v1.3.0 renamed
# `azure-openai-responses` to the multi-api `azure`; renaming the Rust
# provider id is a registry change, so until then the table keeps the old
# const name and rows whose family differs from the pinned one carry
# `.with_api(...)`.
RUST_PROVIDER_ALIAS = {
    "azure": ("azure-openai-responses", "azure-openai-responses"),
}

REGISTRY = "pi-rust/crates/pi-ai/src/providers/registry.rs"

GENERATOR = "pi-rust/scripts/parity/generate_model_catalog.py"

JSON_HEADER_KEYS = {
    "_generated_by": GENERATOR,
    "_source": "packages/ai/src/providers/data/*.json + packages/ai/src/providers/*.ts",
    "_note": "do not edit by hand; run the generator and re-check",
}

HEADER_RUST = """//! GENERATED FILE - do not edit by hand.
//!
//! Regenerate with `python3 pi-rust/scripts/parity/generate_model_catalog.py`
//! (add `--check` to fail instead of rewriting when the module is stale).
//! Source of truth: `packages/ai/src/providers/data/*.json`, the same files
//! the TypeScript build loads, plus the per-provider metadata in
//! `packages/ai/src/providers/*.ts`.
//!
//! One `const` per upstream provider, consumed by
//! [`crate::providers::registry`]. Every row is a `ModelSpec`; a row whose
//! wire family differs from the provider default carries
//! `.with_api(Api::...)`, which is how the six multi-api providers
//! (cloudflare-ai-gateway, fireworks, github-copilot, opencode, opencode-go,
//! openrouter) route each model to its own family.
//!
//! Provider ids are transcribed 1:1 from upstream, so `--provider openai`
//! names the same Responses catalogue here as it does in TypeScript. The only
//! deliberate departure is `SUPPLEMENTAL` in the generator: a handful of
//! port-only mirror rows appended to `deepseek`.
//!
//! Model count: {model_count} across {provider_count} providers.

use pi_protocol::{{Api, ThinkingLevel}};

use super::registry::{{ModelSpec, Pricing}};

/// `generatedAt` of the upstream model data this module was generated from
/// (Unix ms): upstream's `getBuiltinModelDataGeneratedAt()`.
pub(crate) const GENERATED_AT_MS: i64 = {generated_at_ms};

"""


def screaming(name: str) -> str:
    return re.sub(r"[^A-Za-z0-9]+", "_", name).strip("_").upper()


def rust_string(value: str) -> str:
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def micro_usd(dollars: float) -> int:
    """`$/1M tokens` -> micro-USD/1M tokens, the unit `Pricing::micro_usd` takes."""
    return int(round(float(dollars) * 1_000_000))


# Upstream `ThinkingLevel` spelling -> Rust variant.
RUST_THINKING_LEVEL = {
    "off": "ThinkingLevel::Off",
    "minimal": "ThinkingLevel::Minimal",
    "low": "ThinkingLevel::Low",
    "medium": "ThinkingLevel::Medium",
    "high": "ThinkingLevel::High",
    "xhigh": "ThinkingLevel::Xhigh",
    "max": "ThinkingLevel::Max",
}

# `compat` keys that do not shape a request and only bloat the table.
COMPAT_SKIP = {"allowedFallbackModels"}


def chat_models(models: dict) -> dict:
    """One api table -> `{model_id: model}` for chat models only.

    v1.3.0 keys rows `chat:<id>` / `image:<id>` / `classifier:<id>`; older
    snapshots used the bare id.
    """
    out = {}
    for key, model in models.items():
        kind, sep, model_id = key.partition(":")
        if not sep:
            kind, model_id = model.get("type", "chat"), key
        if kind != "chat":
            continue
        out[model.get("id", model_id)] = model
    return out


def classifier_models(models: dict) -> list[dict]:
    """One api table -> its `classifier` rows (see [`chat_models`])."""
    out = []
    for key, model in models.items():
        kind, sep, _ = key.partition(":")
        if not sep:
            kind = model.get("type", "chat")
        if kind == "classifier":
            out.append(model)
    return out


def load_generated_at_ms(data_dir: pathlib.Path) -> int:
    """`generatedAt` of the upstream data manifest, as Unix ms.

    Upstream's `getBuiltinModelDataGeneratedAt()` parses
    `data/.manifest.json`'s `generatedAt` (written by
    `packages/ai/scripts/generate-models.ts`); a remote catalogue only
    overlays the built-ins when its `Last-Modified` is newer than it.
    """
    path = data_dir / ".manifest.json"
    if not path.is_file():
        raise SystemExit(f"missing upstream data manifest: {path}")
    stamp = json.loads(path.read_text()).get("generatedAt")
    if not isinstance(stamp, str):
        raise SystemExit(f"{path}: generatedAt missing or not a string")
    parsed = datetime.datetime.fromisoformat(stamp.replace("Z", "+00:00"))
    return int(round(parsed.timestamp() * 1000))


def load_classifier_data(data_dir: pathlib.Path) -> dict[str, list[dict]]:
    """`data/*.json` -> `{provider_id: [classifier model, ...]}`, id-sorted."""
    out: dict[str, list[dict]] = {}
    if not data_dir.is_dir():
        return out
    for path in sorted(data_dir.glob("*.json")):
        if path.name.startswith("."):
            continue
        raw = json.loads(path.read_text())
        rows = []
        for api, models in raw.items():
            if isinstance(models, dict):
                rows.extend(classifier_models(models))
        if rows:
            out[path.stem] = sorted(rows, key=lambda row: row["id"])
    return out


def load_model_data(data_dir: pathlib.Path) -> dict[str, dict]:
    """`data/*.json` -> `{provider_id: {api: {model_id: model}}}`."""
    if not data_dir.is_dir():
        raise SystemExit(
            f"missing upstream catalogue: {data_dir} (pass --data-dir or set PI_AI_DATA_DIR)"
        )
    out: dict[str, dict] = {}
    for path in sorted(data_dir.glob("*.json")):
        if path.name.startswith("."):
            continue
        raw = json.loads(path.read_text())
        apis = {
            api: chat_models(models) for api, models in raw.items() if isinstance(models, dict)
        }
        apis = {api: models for api, models in apis.items() if models}
        if apis:
            out[path.stem] = apis
    return out


def load_provider_metadata(repo: pathlib.Path) -> dict[str, dict]:
    """`providers/*.ts` -> per-provider display name / base URL / api-key env.

    Anchored on the `createProvider({...})` / `return {...}` literal rather than
    the whole file: `id:` and `name:` also appear inside login-flow option lists
    (`{ id: "api-key", label: ... }`), and reading those produced providers named
    "api-key" and "bearer-token".
    """
    providers_dir = repo / "packages/ai/src/providers"
    out: dict[str, dict] = {}
    for path in sorted(providers_dir.glob("*.ts")):
        if path.name.endswith(".models.ts") or path.name.startswith("."):
            continue
        text = path.read_text()
        anchor = None
        for marker in ("createProvider({", "return {"):
            index = text.find(marker)
            if index != -1:
                anchor = text[index : index + 2000]
                break
        if anchor is None:
            continue
        id_match = re.search(r'\bid:\s*"([^"]+)"', anchor)
        if not id_match:
            continue
        provider_id = id_match.group(1)
        name_match = re.search(r'\bname:\s*"([^"]+)"', anchor)
        base_match = re.search(r'\bbaseUrl:\s*"([^"]*)"', anchor)
        env_match = re.search(r'envApiKeyAuth\(\s*"[^"]*"\s*,\s*\[([^\]]*)\]', text)
        envs = re.findall(r'"([^"]+)"', env_match.group(1)) if env_match else []
        out[provider_id] = {
            "id": provider_id,
            "display_name": name_match.group(1) if name_match else provider_id,
            "base_url": base_match.group(1) if base_match else None,
            "api_key_env": envs,
            "source": f"packages/ai/src/providers/{path.name}",
        }
    return out


def normalize(repo: pathlib.Path, data_dir: pathlib.Path) -> dict:
    """Build the deterministic normalized catalogue."""
    models_by_provider = load_model_data(data_dir)
    metadata = load_provider_metadata(repo)

    providers = []
    for upstream_id in sorted(models_by_provider):
        apis = models_by_provider[upstream_id]
        provider_id, pinned_api = RUST_PROVIDER_ALIAS.get(upstream_id, (upstream_id, None))
        rows = []
        for api in sorted(apis):
            for model_id in sorted(apis[api]):
                model = apis[api][model_id]
                cost = model.get("cost") or {}
                rows.append(
                    {
                        "id": model_id,
                        "name": model.get("name", model_id),
                        "api": model.get("api", api),
                        "context_window": int(model.get("contextWindow", 0)),
                        "max_output_tokens": int(model.get("maxTokens", 0)),
                        "reasoning": model.get("reasoning"),
                        "cost": {
                            "input": cost.get("input", 0),
                            "output": cost.get("output", 0),
                            "cache_read": cost.get("cacheRead", 0),
                            "cache_write": cost.get("cacheWrite", 0),
                        },
                        "base_url": model.get("baseUrl"),
                        "input_image": (
                            "image" in model["input"] if "input" in model else None
                        ),
                        "thinking_level_map": model.get("thinkingLevelMap"),
                        "compat": {
                            key: value
                            for key, value in sorted((model.get("compat") or {}).items())
                            if key not in COMPAT_SKIP
                        }
                        or None,
                    }
                )
        rows.sort(key=lambda row: (row["id"], row["api"]))
        meta = metadata.get(upstream_id, {})
        base_url = meta.get("base_url")
        if base_url is None:
            base_url = next((row["base_url"] for row in rows if row["base_url"]), None)
        providers.append(
            {
                "id": provider_id,
                "display_name": meta.get("display_name", provider_id),
                "base_url": base_url,
                "api_key_env": meta.get("api_key_env", []),
                "apis": sorted(apis),
                # The family a row inherits when it carries no override has
                # to be the one `ProviderSpec::api` names for this provider,
                # or the row would silently fall back to the wrong adapter.
                # Every multi-api provider's spec is pinned to
                # `openai-completions`, which is also upstream's most common
                # family; the rest are single-family and self-evident.
                "default_api": pinned_api
                or ("openai-completions" if "openai-completions" in apis else sorted(apis)[0]),
                "source": meta.get("source"),
                "models": rows,
            }
        )

    return {
        "provider_count": len(providers),
        "model_count": sum(len(p["models"]) for p in providers),
        "providers": providers,
    }


HEADER_CLASSIFIER_RUST = """//! GENERATED FILE - do not edit by hand.
//!
//! Regenerate with `python3 pi-rust/scripts/parity/generate_model_catalog.py`
//! (add `--check` to fail instead of rewriting when the module is stale).
//! Source of truth: the `classifier:<id>` rows of
//! `packages/ai/src/providers/data/*.json` (upstream's `CLASSIFIER_MODELS`),
//! plus the per-provider metadata in `packages/ai/src/providers/*.ts`.
//!
//! Classifier count: {model_count} across {provider_count} providers.

use pi_protocol::ProviderId as _;

use super::catalog::{{ClassifierModelSpec, ClassifierProviderSpec, ClassifierTierSpec}};
use super::types::KnownClassifierApi;

"""


def rust_float(value) -> str:
    return repr(float(value))


def rust_rates(cost: dict) -> list[str]:
    return [
        rust_float(cost.get(key, 0))
        for key in ("input", "output", "cacheRead", "cacheWrite")
    ]


def classifier_rust_module(classifiers: dict[str, list[dict]], metadata: dict[str, dict]) -> str:
    model_count = sum(len(rows) for rows in classifiers.values())
    out = [
        HEADER_CLASSIFIER_RUST.replace("use pi_protocol::ProviderId as _;\n\n", "").format(
            model_count=model_count, provider_count=len(classifiers)
        )
    ]
    out.append("pub(crate) const CLASSIFIER_PROVIDERS: &[ClassifierProviderSpec] = &[\n")
    for provider_id in sorted(classifiers):
        meta = metadata.get(provider_id, {})
        envs = ", ".join(rust_string(env) for env in meta.get("api_key_env", []))
        out.append(
            "ClassifierProviderSpec {\n"
            f"id: {rust_string(provider_id)},\n"
            f"display_name: {rust_string(meta.get('display_name', provider_id))},\n"
            f"api_key_env: &[{envs}],\n"
            "models: &[\n"
        )
        for row in classifiers[provider_id]:
            variant = RUST_CLASSIFIER_API.get(row["api"])
            if variant is None:
                raise SystemExit(
                    f"unmapped classifier api `{row['api']}` ({provider_id}/{row['id']}); "
                    "add it to RUST_CLASSIFIER_API"
                )
            cost = row.get("cost") or {}
            line = (
                f"ClassifierModelSpec::new({rust_string(row['id'])}, "
                f"{rust_string(row.get('name', row['id']))}, {variant}, "
                f"{rust_string(row['baseUrl'])}, {int(row.get('contextWindow', 0))})"
                f".with_rates({', '.join(rust_rates(cost))})"
            )
            if "image" in row.get("input", []):
                line += ".with_image_input()"
            tiers = sorted(cost.get("tiers") or [], key=lambda tier: tier["inputTokensAbove"])
            if tiers:
                rendered = ", ".join(
                    "ClassifierTierSpec { input_tokens_above: "
                    f"{int(tier['inputTokensAbove'])}, rates: [{', '.join(rust_rates(tier))}] }}"
                    for tier in tiers
                )
                line += f".with_tiers(&[{rendered}])"
            out.append(line + ",\n")
        out.append("],\n},\n")
    out.append("];\n")
    return rustfmt("".join(out))


def registered_tables(repo: pathlib.Path) -> set[str] | None:
    """`*_MODELS` consts `registry.rs` references, or `None` if unreadable."""
    path = repo / REGISTRY
    if not path.exists():
        return None
    return set(re.findall(r"\bmodels:\s*([A-Z0-9_]+_MODELS)\b", path.read_text()))


def rust_module(
    catalog: dict, registered: set[str] | None = None, generated_at_ms: int = 0
) -> str:
    out = [
        HEADER_RUST.format(
            model_count=catalog["model_count"],
            provider_count=catalog["provider_count"],
            generated_at_ms=generated_at_ms,
        )
    ]
    for provider in catalog["providers"]:
        apis = provider["apis"]
        note = ""
        if len(apis) > 1:
            note = (
                f"// MULTI-API: upstream routes `{provider['id']}` across "
                + ", ".join(apis)
                + "; rows carry their own family via `.with_api(...)`.\n"
            )
        out.append(note)
        table = screaming(provider["id"])
        if registered is not None and f"{table}_MODELS" not in registered:
            # Upstream provider the registry does not serve yet.
            out.append("#[allow(dead_code)] // not yet registered in registry.rs\n")
        out.append(f"pub(crate) const {table}_MODELS: &[ModelSpec] = &[\n")
        for row in provider["models"]:
            line = (
                f"    ModelSpec::new({rust_string(row['id'])}, {rust_string(row['name'])})"
                f".with_limits({row['context_window']}, {row['max_output_tokens']})"
            )
            cost = row["cost"]
            # Upstream encodes "pricing varies / unknown" as a negative rate
            # (OpenRouter's auto-routers carry -1_000_000). `Pricing` is u64
            # micro-USD and cannot carry a sentinel, so such a row ships with
            # no rate at all, exactly like a genuinely free model.
            if any(cost.values()) and all(value >= 0 for value in cost.values()):
                line += (
                    ".with_pricing(Pricing::micro_usd("
                    f"{micro_usd(cost['input'])}, {micro_usd(cost['output'])}, "
                    f"{micro_usd(cost['cache_read'])}, {micro_usd(cost['cache_write'])}))"
                )
            if row["reasoning"] is not None:
                line += f".with_reasoning({str(bool(row['reasoning'])).lower()})"
            if row["api"] != provider["default_api"]:
                variant = RUST_API.get(row["api"])
                if variant is None:
                    raise SystemExit(
                        f"unmapped upstream api `{row['api']}` "
                        f"({provider['id']}/{row['id']}); add it to RUST_API"
                    )
                line += f".with_api({variant})"
            if row.get("input_image") is not None:
                line += f".with_input_image({str(bool(row['input_image'])).lower()})"
            if row.get("thinking_level_map"):
                pairs = []
                for level, value in row["thinking_level_map"].items():
                    variant = RUST_THINKING_LEVEL.get(level)
                    if variant is None:
                        raise SystemExit(
                            f"unknown thinking level `{level}` ({provider['id']}/{row['id']})"
                        )
                    mapped = "None" if value is None else f"Some({rust_string(str(value))})"
                    pairs.append(f"({variant}, {mapped})")
                line += f".with_thinking_level_map(&[{', '.join(pairs)}])"
            if row.get("compat"):
                compat = json.dumps(row["compat"], separators=(",", ":"), sort_keys=True)
                line += f".with_compat({rust_string(compat)})"
            out.append(line + ",\n")
        for (
            model_id,
            name,
            context,
            max_out,
            api,
            _cost,
            reasoning,
        ) in SUPPLEMENTAL.get(provider["id"], []):
            line = (
                "    // port-only: absent from the upstream snapshot\n"
                f"    ModelSpec::new({rust_string(model_id)}, {rust_string(name)})"
                f".with_limits({context}, {max_out})"
            )
            if api != provider["default_api"]:
                line += f".with_api({RUST_API[api]})"
            if reasoning is not None:
                line += f".with_reasoning({str(bool(reasoning)).lower()})"
            out.append(line + ",\n")
        out.append("];\n\n")
    text = "".join(out)
    return rustfmt(text)


def rustfmt(text: str) -> str:
    """Run `rustfmt` over the emitted module when it is available.

    The generator writes rows one per line, which rustfmt then breaks across
    several. Without this the two gates disagree with each other: the
    checked-in `generated_catalog.rs` is rustfmt-clean, so `--check` reports
    STALE forever, and regenerating makes `cargo fmt --all -- --check` (the
    first step of `scripts/ci.sh`) fail. Formatting here keeps the generated
    text and the formatted text the same string.

    A missing rustfmt is not fatal: the module is still valid Rust, just
    unformatted, and `--check` stays self-consistent either way.
    """
    if shutil.which("rustfmt") is None:
        return text
    try:
        done = subprocess.run(
            ["rustfmt", "--edition", "2021", "--emit", "stdout"],
            input=text,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        return text
    # rustfmt exits non-zero on already-formatted stdin in some versions and
    # still writes the right text; only accept output that parses as the same
    # module (same const count) so a rustfmt failure cannot corrupt the file.
    if done.returncode != 0 and done.stdout.count("const ") != text.count("const "):
        print(f"rustfmt failed, emitting unformatted text: {done.stderr.strip()}", file=sys.stderr)
        return text
    return done.stdout


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo", default=None, help="repository root (default: auto)")
    parser.add_argument(
        "--data-dir",
        default=os.environ.get("PI_AI_DATA_DIR"),
        help="upstream providers/data directory "
        "(default: $PI_AI_DATA_DIR, else packages/ai/src/providers/data)",
    )
    parser.add_argument(
        "--json-out",
        default="pi-rust/docs/parity/model-catalog.generated.json",
        help="normalized catalogue artifact",
    )
    parser.add_argument(
        "--rust-out",
        default="pi-rust/crates/pi-ai/src/providers/generated_catalog.rs",
        help="compiled-in Rust module for the catalogue",
    )
    parser.add_argument(
        "--classifier-rust-out",
        default="pi-rust/crates/pi-ai/src/classifier/generated_catalog.rs",
        help="compiled-in Rust module for the classifier catalogue",
    )
    parser.add_argument(
        "--check",
        action="store_true",
        help="fail if the checked-in artifacts are stale instead of rewriting them",
    )
    args = parser.parse_args()

    if args.repo:
        repo = pathlib.Path(args.repo).resolve()
    else:
        repo = pathlib.Path(__file__).resolve().parents[3]

    data_dir = (
        pathlib.Path(args.data_dir).resolve()
        if args.data_dir
        else repo / "packages/ai/src/providers/data"
    )
    catalog = normalize(repo, data_dir)
    json_text = (
        json.dumps(
            {**JSON_HEADER_KEYS, "providers": catalog["providers"]},
            indent=2,
            ensure_ascii=False,
        )
        + "\n"
    )
    generated_at_ms = load_generated_at_ms(data_dir)
    rust_text = rust_module(catalog, registered_tables(repo), generated_at_ms)

    classifier_text = classifier_rust_module(
        load_classifier_data(data_dir), load_provider_metadata(repo)
    )

    json_path = repo / args.json_out
    rust_path = repo / args.rust_out
    classifier_path = repo / args.classifier_rust_out

    stale = []
    for path, text in (
        (json_path, json_text),
        (rust_path, rust_text),
        (classifier_path, classifier_text),
    ):
        current = path.read_text() if path.exists() else None
        if current != text:
            stale.append(path)
            if not args.check:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(text)

    print(
        f"catalog: {catalog['provider_count']} providers, "
        f"{catalog['model_count']} models"
    )
    if args.check:
        if stale:
            print("STALE (regenerate with the generator, no --check):", file=sys.stderr)
            for path in stale:
                print(f"  {path}", file=sys.stderr)
            return 1
        print("artifacts are current")
        return 0
    for path in (json_path, rust_path, classifier_path):
        print(f"wrote {path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
