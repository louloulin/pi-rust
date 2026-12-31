# grok-mermaid example fixture

Pure-source fixture of [`grok-mermaid@0.2.3`](https://www.npmjs.com/package/grok-mermaid)
embedded verbatim so the pi-rust extension pipeline can load it through
`JsExtensionHost::load_pure`. **No `package.json`, no `npm install`**: the JS
sources are the only artefact.

## Why a fixture, not a dependency

The `package.json` upstream pulls in `tsgo`, `biome`, `bun`, etc. for
maintenance tooling. pi-rust has none of those; the shim pipeline (SWC `strip`
+ `rquickjs`) only needs the plain ESM source. Keeping the source in-tree lets
`MermaidRenderer::render_mermaid` invoke `grok-mermaid.render(src)` through the
same `invoke_pure` channel already proven by
`crates/pi-extensions/tests/invoke_pure.rs::cjs_pure_module_invokes_named_export`
and `esm_pure_module_invokes_named_export`.

## Files

| Path | Purpose |
| --- | --- |
| `src/index.ts` | Public API — `render(src: string) -> MermaidArt \| null` |
| `src/types.ts` | `MermaidArt { plain, styled, width, warnings }`, `Span { text, cls }`, `Cls = 'border' \| 'text' \| 'edge' \| 'edgeLabel' \| 'title' \| 'none'` |
| `src/{canvas,graph,labels,layout,layout-seq,parse,source-box,width,ansi}.ts` | Layout, parsing, ANSI helpers |
| `LICENSE` | Apache-2.0 |
| `CHANGELOG.md` | Upstream history |

## How pi-rust consumes it

```rust
host.load_pure(
    "grok-mermaid",
    include_str!("../../../pi-extensions/examples/grok-mermaid/src/index.ts"),
    "<grok-mermaid>",
).await?;
let art = host.invoke_pure::<pi_tui::markdown::MermaidArt>(
    "grok-mermaid", "render", serde_json::json!(src),
).await?;
```

The `GrokMermaidRenderer` in
`crates/pi-coding-agent/src/markdown_transform/mermaid.rs` adapts the JSON
shape returned by `render` into `pi_tui::markdown::MermaidArt`. When the
fixture is missing or fails to parse, the renderer returns a single-line stub
so the rest of the message renders without errors.

## Versioning

Tracked at the `grok-mermaid@0.2.3` tag. To upgrade, run

```bash
npm pack grok-mermaid@<new> --no-package-lock
tar -xzf grok-mermaid-<new>.tgz -C /tmp/grok
cp /tmp/grok/package/src/*.ts crates/pi-extensions/examples/grok-mermaid/src/
cp /tmp/grok/package/{LICENSE,CHANGELOG.md} crates/pi-extensions/examples/grok-mermaid/
```

then re-run `cargo test -p pi-extensions --test real_grok_mermaid`.