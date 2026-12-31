//! `pi.registerMessageRenderer` / `pi.registerEntryRenderer` /
//! `pi.registerShortcut` — the three `pi` methods that had no Rust-side
//! registration path at all.
//!
//! Every test here loads a real extension through the real `load()` and
//! then reads the answer back through the host method a driver would call
//! (`render_custom` / `invoke_shortcut`) or through the side-effect log the
//! extension's own handler wrote. Nothing asserts a shim-internal value:
//! a renderer that stores its function in a map and is never called looks
//! identical to one that works, and only the call proves the wiring.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pi_extensions::{
    CustomRender, CustomRenderKind, ExtensionEntry, HostOptions, JsComponent, JsExtensionHost,
    ToolRender, ToolRenderShell, ToolRenderSlot, UiCustomOptions, UiRegionHost, UiWidgetPlacement,
};
use serde_json::json;

/// A single-threaded tokio runtime, matching the one the QuickJS driver
/// spawns into.
fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

// ---------------------------------------------------------------------------
// Region host stub
// ---------------------------------------------------------------------------

/// Records the `registerShortcut` calls that reach the host and, when
/// told to, rejects them the way a real reserved-chord collision would.
///
/// Every other region op is accepted and dropped: these tests are about
/// the registration path, and a stub that only implements the one method
/// under test is easier to read than one that asserts on a dozen
/// unrelated surfaces.
struct ShortcutRegionHost {
    /// `(chord, token, description)` for every accepted registration,
    /// in order.
    registered: Mutex<Vec<(String, String, Option<String>)>>,
    /// When set, every registration is refused with this message.
    reject_with: Option<String>,
}

impl ShortcutRegionHost {
    fn accepting() -> Arc<Self> {
        Arc::new(Self {
            registered: Mutex::new(Vec::new()),
            reject_with: None,
        })
    }

    fn rejecting(reason: &str) -> Arc<Self> {
        Arc::new(Self {
            registered: Mutex::new(Vec::new()),
            reject_with: Some(reason.to_string()),
        })
    }

    /// The one registration this host accepted, or a panic naming the
    /// count — a test that reads it always expects exactly one.
    fn only(&self) -> (String, String, Option<String>) {
        let all = self.registered.lock().expect("registry lock").clone();
        assert_eq!(all.len(), 1, "expected exactly one shortcut, got {all:?}");
        all.into_iter().next().expect("just asserted the length")
    }
}

#[async_trait::async_trait]
impl UiRegionHost for ShortcutRegionHost {
    // Synchronous by design: the shim turns a rejection into a `TypeError`
    // at registration time, so the answer has to be available before
    // `registerShortcut` returns.
    fn register_shortcut(
        &self,
        chord: String,
        token: String,
        description: Option<String>,
        _extension_path: Option<String>,
    ) -> Result<u64, String> {
        if let Some(reason) = &self.reject_with {
            return Err(reason.clone());
        }
        let mut guard = self.registered.lock().expect("registry lock");
        let id = guard.len() as u64 + 1;
        guard.push((chord, token, description));
        Ok(id)
    }

    async fn set_widget(
        &self,
        _key: String,
        _placement: UiWidgetPlacement,
        _component: Option<JsComponent>,
    ) {
    }
    async fn set_header(&self, _component: Option<JsComponent>) {}
    async fn set_footer(&self, _component: Option<JsComponent>) {}
    async fn set_editor_component(&self, _component: Option<JsComponent>) {}
    async fn set_status(&self, _key: String, _text: Option<String>) {}
    async fn set_title(&self, _title: String) {}
    async fn open_custom(&self, _session: u64, _component: JsComponent, _options: UiCustomOptions) {
    }
    async fn close_custom(&self, _session: u64, _result: Option<String>) {}
    async fn set_custom_visible(&self, _session: u64, _visible: bool) {}
    async fn set_theme(&self, _name: String) -> Result<(), String> {
        Ok(())
    }
    async fn set_editor_text(&self, _text: String) {}
}

async fn host_with_region(region: Arc<ShortcutRegionHost>) -> JsExtensionHost {
    JsExtensionHost::with_options(
        HostOptions::default()
            .with_tool_context(pi_extensions::ToolContext {
                mode: "interactive".into(),
                has_ui: true,
                cwd: "/tmp/pi-ws".into(),
                project_trusted: true,
            })
            .with_ui_region_host(region),
    )
    .await
    .expect("host boots")
}

const RENDERER_EXTENSION: &str = r#"
    module.exports = function (pi) {
        pi.registerMessageRenderer("ticker", function (message, options, theme) {
            return {
                render: function (width) {
                    return [
                        theme.bold("TICK " + message.symbol + " " + message.n),
                        "width=" + width,
                    ];
                },
            };
        });
        pi.registerEntryRenderer("note", function (entry, options, theme) {
            return { render: function () { return ["NOTE " + entry.data.body]; } };
        });
    };
"#;

// ---------------------------------------------------------------------------
// Custom renderers
// ---------------------------------------------------------------------------

#[test]
fn a_message_renderer_draws_the_component_the_extension_registered() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(entry("renderer"), RENDERER_EXTENSION)
            .await
            .expect("load should succeed");

        let rendered = host
            .render_custom(
                CustomRenderKind::Message,
                "ticker",
                &json!({ "symbol": "ACME", "n": 3 }),
                &json!({ "expanded": false }),
                42,
            )
            .await;
        let CustomRender::Rendered(output) = rendered else {
            panic!("expected a rendered component, got {rendered:?}");
        };
        assert_eq!(
            output.lines,
            vec!["TICK ACME 3".to_string(), "width=42".into()]
        );
    });
}

#[test]
fn an_entry_renderer_receives_the_appended_payload() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(entry("renderer"), RENDERER_EXTENSION)
            .await
            .expect("load should succeed");

        // The shape `pi.appendEntry("note", {body})` produces: the
        // renderer is handed the whole CustomEntry, not the bare data.
        let rendered = host
            .render_custom(
                CustomRenderKind::Entry,
                "note",
                &json!({ "customType": "note", "data": { "body": "hello" } }),
                &json!({ "expanded": false }),
                80,
            )
            .await;
        let CustomRender::Rendered(output) = rendered else {
            panic!("expected a rendered component, got {rendered:?}");
        };
        assert_eq!(output.lines, vec!["NOTE hello".to_string()]);
    });
}

#[test]
fn a_type_nothing_claimed_reports_not_registered_rather_than_rendering() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(entry("renderer"), RENDERER_EXTENSION)
            .await
            .expect("load should succeed");

        for kind in [CustomRenderKind::Message, CustomRenderKind::Entry] {
            let outcome = host
                .render_custom(kind, "unclaimed", &json!({}), &json!({}), 80)
                .await;
            assert_eq!(
                outcome,
                CustomRender::NotRegistered,
                "{kind:?} must report NotRegistered so the driver can fall back to its own text",
            );
        }
    });
}

#[test]
fn the_two_renderer_registries_do_not_leak_into_each_other() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(entry("renderer"), RENDERER_EXTENSION)
            .await
            .expect("load should succeed");

        // `ticker` is a message renderer; asking the entry side for it must
        // miss. One shared map would render it and this would be green.
        assert_eq!(
            host.render_custom(
                CustomRenderKind::Entry,
                "ticker",
                &json!({}),
                &json!({}),
                80
            )
            .await,
            CustomRender::NotRegistered,
            "an entry lookup must not reach the message registry",
        );
        assert_eq!(
            host.render_custom(
                CustomRenderKind::Message,
                "note",
                &json!({}),
                &json!({}),
                80
            )
            .await,
            CustomRender::NotRegistered,
            "a message lookup must not reach the entry registry",
        );
    });
}

#[test]
fn a_renderer_that_throws_reports_its_own_message() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("boom"),
            r#"module.exports = function (pi) {
                pi.registerMessageRenderer("boom", function () {
                    throw new Error("renderer exploded");
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let outcome = host
            .render_custom(
                CustomRenderKind::Message,
                "boom",
                &json!({}),
                &json!({}),
                80,
            )
            .await;
        let CustomRender::Failed(reason) = outcome else {
            panic!("a throwing renderer must be reported, got {outcome:?}");
        };
        assert!(
            reason.contains("renderer exploded"),
            "the reason must name what the renderer said, got {reason:?}",
        );
    });
}

#[test]
fn a_renderer_that_returns_no_component_is_reported() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("nope"),
            r#"module.exports = function (pi) {
                // Upstream's type is `Component | undefined`; a renderer
                // that returns a string is a type error, and it must say so
                // rather than draw an empty row.
                pi.registerEntryRenderer("nope", function () { return "just a string"; });
            };"#,
        )
        .await
        .expect("load should succeed");

        let outcome = host
            .render_custom(CustomRenderKind::Entry, "nope", &json!({}), &json!({}), 80)
            .await;
        let CustomRender::Failed(reason) = outcome else {
            panic!("a renderer with no component must be reported, got {outcome:?}");
        };
        assert!(
            reason.contains("render(width)"),
            "the reason must name the missing contract, got {reason:?}",
        );
    });
}

#[test]
fn a_rendered_component_is_disposed_so_the_shim_registry_does_not_grow() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("dispose"),
            r#"module.exports = function (pi) {
                pi.registerMessageRenderer("temp", function () {
                    return {
                        render: function () { return ["TEMP"]; },
                        dispose: function () { pi.appendEntry("disposed", {}); },
                    };
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let rendered = host
            .render_custom(
                CustomRenderKind::Message,
                "temp",
                &json!({}),
                &json!({}),
                80,
            )
            .await;
        assert!(
            matches!(rendered, CustomRender::Rendered(_)),
            "{rendered:?}"
        );

        // A transcript row is drawn once, so the component has no second
        // use — the `dispose` call is observable here, and its absence is
        // a registry entry leaked per rendered message.
        let log = host.log();
        assert!(
            log.entries.iter().any(|e| e.custom_type == "disposed"),
            "the component must be disposed after one render; entries were {:?}",
            log.entries
                .iter()
                .map(|e| &e.custom_type)
                .collect::<Vec<_>>(),
        );
    });
}

// ---------------------------------------------------------------------------
// Shortcuts
// ---------------------------------------------------------------------------

#[test]
fn a_registered_shortcut_runs_the_handler_the_extension_bound_to_it() {
    rt().block_on(async {
        let region = ShortcutRegionHost::accepting();
        let host = host_with_region(region.clone()).await;
        host.load(
            entry("shortcut"),
            r#"module.exports = function (pi) {
                pi.registerShortcut("ctrl+shift+u", {
                    description: "Do the thing",
                    handler: async function (ctx) {
                        pi.appendEntry("shortcut-ran", { cwd: ctx.cwd });
                        return "done";
                    },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let (chord, token, description) = region.only();
        assert_eq!(chord, "ctrl+shift+u", "the host stored the chord the extension asked for");
        assert_eq!(token, "shortcut#ctrl+shift+u", "the token is what the shim mints");
        assert_eq!(
            description.as_deref(),
            Some("Do the thing"),
            "the description is what `/hotkeys` prints; dropping it here loses the only \
             human-readable label the author wrote"
        );

        let result = host
            .invoke_shortcut(&token, &json!({ "_ctx_mode": "interactive", "_ctx_hasUI": true, "_ctx_cwd": "/tmp/pi-ws" }))
            .await;
        assert_eq!(result.expect("the handler should succeed"), json!("done"));

        // The handler's own side effect, read back from the real log — the
        // return value alone would pass even if the handler had done
        // nothing.
        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "shortcut-ran")
            .expect("the handler wrote an entry");
        assert_eq!(entry.data["cwd"], "/tmp/pi-ws", "the handler built its ctx from the envelope");
    });
}

#[test]
fn a_shortcut_handler_sees_the_same_trust_answer_an_event_handler_does() {
    rt().block_on(async {
        let region = ShortcutRegionHost::accepting();
        let host = JsExtensionHost::with_options(
            HostOptions::default()
                .with_tool_context(pi_extensions::ToolContext {
                    mode: "interactive".into(),
                    has_ui: true,
                    cwd: "/tmp/pi-ws".into(),
                    project_trusted: false,
                })
                .with_ui_region_host(region.clone()),
        )
        .await
        .expect("host boots");
        host.load(
            entry("shortcut-trust"),
            r#"module.exports = function (pi) {
                pi.registerShortcut("ctrl+shift+u", {
                    handler: async function (ctx) {
                        pi.appendEntry("saw-trust", { trusted: ctx.isProjectTrusted() });
                    },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let (_, token, description) = region.only();
        assert_eq!(
            description, None,
            "an extension that wrote no description must stay `None`, not become an \
             empty label `/hotkeys` would render as a blank column"
        );
        // The envelope deliberately omits `_ctx_projectTrusted`: the host
        // owns that answer, and a caller that could set it would be a way
        // to make an untrusted workspace look trusted.
        host.invoke_shortcut(
            &token,
            &json!({ "_ctx_mode": "interactive", "_ctx_cwd": "/tmp/pi-ws" }),
        )
        .await
        .expect("the handler should succeed");

        let log = host.log();
        let entry = log
            .entries
            .iter()
            .find(|e| e.custom_type == "saw-trust")
            .expect("the handler wrote an entry");
        assert_eq!(
            entry.data["trusted"], false,
            "the host's own trust answer must reach the handler",
        );
    });
}

#[test]
fn a_handler_that_throws_is_reported_rather_than_propagated() {
    rt().block_on(async {
        let region = ShortcutRegionHost::accepting();
        let host = host_with_region(region.clone()).await;
        host.load(
            entry("shortcut-boom"),
            r#"module.exports = function (pi) {
                pi.registerShortcut("ctrl+shift+u", {
                    handler: async function () { throw new Error("handler exploded"); },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let (_, token, _) = region.only();
        let error = host
            .invoke_shortcut(&token, &json!({ "_ctx_mode": "interactive" }))
            .await
            .expect_err("a throwing handler must not be reported as success");
        assert!(
            error.contains("handler exploded"),
            "the reason must name what the handler said, got {error:?}",
        );
    });
}

#[test]
fn a_rejected_registration_fails_the_load_with_the_hosts_reason() {
    rt().block_on(async {
        let region = ShortcutRegionHost::rejecting(
            "extension shortcut `ctrl+p` collides with reserved keybinding `app.model.cycleForward`",
        );
        let host = host_with_region(region).await;
        let error = host
            .load(
                entry("shortcut-conflict"),
                r#"module.exports = function (pi) {
                    pi.registerShortcut("ctrl+p", { handler: async function () {} });
                };"#,
            )
            .await
            .expect_err("a refused chord must fail the load, not be swallowed");

        let text = error.to_string();
        assert!(
            text.contains("app.model.cycleForward"),
            "the extension must learn which binding it collided with, got {text}",
        );
    });
}

#[test]
fn a_headless_host_accepts_the_chord_and_records_that_it_can_never_fire() {
    rt().block_on(async {
        // The bare host: no region adapter is attached, so nothing can
        // deliver a key. Upstream still loads the extension here
        // (`loader.ts:310-318` is a plain map write guarded only by
        // `assertActive()`) and the chord simply never arrives, because
        // the interactive key loop is the only reader of that map. What
        // this test pins is not "the load survives" but the two
        // consequences that make surviving *honest*: the registration is
        // recorded so an operator can see it, and the handler stays
        // reachable through the token.
        let host = JsExtensionHost::new().await.expect("host boots");
        host.load(
            entry("shortcut-nohost"),
            r#"module.exports = function (pi) {
                pi.registerShortcut("ctrl+shift+u", { handler: async function (ctx) {
                    pi.appendEntry("headless-shortcut-ran", { cwd: ctx.cwd });
                    return "done";
                } });
                // Written after the registration: upstream reaches it, so
                // if the host ever goes back to throwing, the whole load
                // dies and this entry never lands.
                pi.appendEntry("headless-load-completed", {});
            };"#,
        )
        .await
        .expect("a host with no keybinding surface must not fail the load");

        let log = host.log();
        assert!(
            log.entries
                .iter()
                .any(|e| e.custom_type == "headless-load-completed"),
            "the factory ran to completion past the registration; entries were {:?}",
            log.entries
                .iter()
                .map(|e| &e.custom_type)
                .collect::<Vec<_>>(),
        );

        // The registration is reported, not silently dropped. Without
        // this the extension believes it owns a key nobody will send, and
        // nothing in the session says otherwise.
        let recorded = host.undeliverable_shortcuts();
        assert_eq!(
            recorded,
            vec![("ctrl+shift+u".to_string(), "shortcut-nohost".to_string())],
            "the chord and its owner must both be readable by the application layer",
        );

        // Accepted-and-real, not accepted-and-dropped: the token reaches
        // the handler without any region host being involved, because
        // `invoke_shortcut` needs nothing but the token the shim minted.
        // A host that answered `ok` and discarded the registration would
        // fail exactly here.
        let result = host
            .invoke_shortcut(
                "shortcut#ctrl+shift+u",
                &json!({ "_ctx_mode": "print", "_ctx_hasUI": false, "_ctx_cwd": "/tmp/pi-ws" }),
            )
            .await;
        assert_eq!(result.expect("the handler should run"), json!("done"));
        let log = host.log();
        assert!(
            log.entries
                .iter()
                .any(|e| e.custom_type == "headless-shortcut-ran"),
            "the handler's own side effect, not just the return value",
        );
    });
}

#[test]
fn a_host_with_a_keybinding_surface_records_no_undeliverable_shortcut() {
    rt().block_on(async {
        // The reverse of the test above, and the reason it is not
        // vacuous: a ledger that grows unconditionally would satisfy
        // "the chord is recorded" while saying nothing about which host
        // produced it. Here the chord went to the interactive key loop,
        // which is the only thing that can deliver it — so there is
        // nothing to report.
        let region = ShortcutRegionHost::accepting();
        let host = host_with_region(region.clone()).await;
        host.load(
            entry("shortcut-interactive"),
            r#"module.exports = function (pi) {
                pi.registerShortcut("ctrl+shift+u", { handler: async function () {} });
            };"#,
        )
        .await
        .expect("load should succeed");

        assert_eq!(
            region.only().0,
            "ctrl+shift+u",
            "the chord reached the key loop"
        );
        assert!(
            host.undeliverable_shortcuts().is_empty(),
            "an interactive host delivers its chords, so the ledger must stay empty; got {:?}",
            host.undeliverable_shortcuts(),
        );
    });
}

// ---------------------------------------------------------------------------
// Tool renderers (`ToolDefinition.renderCall` / `renderResult`)
// ---------------------------------------------------------------------------

/// A tool with both halves, written the way the installed corpus writes them:
/// a closure that derives new state on the call and reads it back on the
/// result, through `context.state` and `context.lastComponent`.
const TOOL_RENDERER_EXTENSION: &str = r#"
    module.exports = function (pi) {
        pi.registerTool({
            name: "widget",
            label: "Widget",
            description: "renders itself",
            parameters: { type: "object", properties: { target: { type: "string" } } },
            execute: async () => ({ content: [{ type: "text", text: "done" }] }),
            renderCall: function (args, theme, context) {
                // `context.state` is shared between the two renders for one
                // call id; a renderer that writes it here reads it below.
                context.state.seenTarget = args.target;
                return {
                    render: function (width) {
                        return [theme.bold("CALL " + args.target), "shell=" + context.cwd];
                    },
                };
            },
            renderResult: function (result, options, theme, context) {
                return {
                    render: function () {
                        return [
                            "RESULT " + result.content[0].text,
                            "target=" + context.state.seenTarget,
                            "expanded=" + options.expanded,
                            "partial=" + options.isPartial,
                        ];
                    },
                };
            },
        });
    };
"#;

#[test]
fn a_tool_renderer_supplies_the_component_the_call_and_result_slots_paint() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(entry("tool-renderer"), TOOL_RENDERER_EXTENSION)
            .await
            .expect("load should succeed");

        // The tool itself must still be advertised with its schema — keeping
        // the renderer closures must not have cost the registration.
        assert!(
            host.registered_tools()
                .iter()
                .any(|tool| tool.name == "widget"),
            "the tool registration must survive the renderer fields"
        );

        let context = json!({
            "toolCallId": "call-7",
            "args": { "target": "alpha" },
            "cwd": "/tmp/pi-ws",
            "executionStarted": true,
            "argsComplete": true,
            "expanded": false,
            "isPartial": false,
            "showImages": false,
            "isError": false,
        });
        let ToolRender::Rendered {
            component: call_component,
            shell,
        } = host
            .render_tool(
                "widget",
                ToolRenderSlot::Call,
                &json!({ "target": "alpha" }),
                &context,
            )
            .await
        else {
            panic!("the call slot must render a component");
        };
        assert_eq!(
            shell,
            ToolRenderShell::Default,
            "a tool that never declared renderShell keeps the default shell"
        );
        let call = call_component.render(60).await;
        assert_eq!(
            call.lines,
            vec!["CALL alpha".to_string(), "shell=/tmp/pi-ws".into()]
        );

        // The result slot is a *different* function and must see the state
        // the call slot wrote, or a renderer that memoises silently loses it.
        let ToolRender::Rendered {
            component: result_component,
            ..
        } = host
            .render_tool(
                "widget",
                ToolRenderSlot::Result,
                &json!({
                    "result": { "content": [{ "type": "text", "text": "done" }], "isError": false },
                    "options": { "expanded": true, "isPartial": false },
                }),
                &context,
            )
            .await
        else {
            panic!("the result slot must render a component");
        };
        let result = result_component.render(60).await;
        assert_eq!(
            result.lines,
            vec![
                "RESULT done".to_string(),
                "target=alpha".into(),
                "expanded=true".into(),
                "partial=false".into(),
            ]
        );

        // Retiring the call drops the shim's per-row state; a second result
        // render after that starts from a fresh `state`.
        host.release_tool_render("widget", "call-7").await;
        let ToolRender::Rendered {
            component: fresh, ..
        } = host
            .render_tool(
                "widget",
                ToolRenderSlot::Result,
                &json!({
                    "result": { "content": [{ "type": "text", "text": "again" }], "isError": false },
                }),
                &context,
            )
            .await
        else {
            panic!("the result slot must still render after a release");
        };
        let fresh = fresh.render(60).await;
        assert!(
            fresh.lines.iter().any(|line| line == "target=undefined"),
            "released row state must not leak into the next call: {:?}",
            fresh.lines
        );
    });
}

#[test]
fn a_self_rendered_shell_travels_with_the_renderer_answer() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("self-shell-tool"),
            r#"module.exports = function (pi) {
                pi.registerTool({
                    name: "framed",
                    label: "Framed",
                    description: "owns its shell",
                    parameters: { type: "object", properties: {} },
                    renderShell: "self",
                    execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
                    renderCall: function () { return { render: () => ["|framed|"] }; },
                    renderResult: function () { return { render: () => ["|done|"] }; },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let context = json!({ "toolCallId": "call-self" });
        for slot in [ToolRenderSlot::Call, ToolRenderSlot::Result] {
            let payload = match slot {
                ToolRenderSlot::Call => json!({}),
                ToolRenderSlot::Result => json!({
                    "result": { "content": [{ "type": "text", "text": "ok" }], "isError": false },
                }),
            };
            let outcome = host.render_tool("framed", slot, &payload, &context).await;
            let ToolRender::Rendered { component, shell } = outcome else {
                panic!("{slot:?} must render a component, got {outcome:?}");
            };
            assert_eq!(
                shell,
                ToolRenderShell::SelfRender,
                "{slot:?} must report the declaration's self shell: {shell:?}"
            );
            // Both slots restate the same declaration, which is what lets the
            // driver fall back to the call-slot shell when the result slot has
            // no renderer.
            component.dispose().await;
        }
    });
}

#[test]
fn a_self_shell_is_reported_even_when_a_slot_has_no_renderer() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("result-only-self-shell"),
            r#"module.exports = function (pi) {
                pi.registerTool({
                    name: "result_only",
                    label: "Result only",
                    description: "declares self shell and only a result renderer",
                    parameters: { type: "object", properties: {} },
                    renderShell: "self",
                    execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
                    renderResult: function () { return { render: () => ["|done|"] }; },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let context = json!({ "toolCallId": "call-only-result" });
        // The call slot has no renderer of its own, but the declaration still
        // owns the shell: the host must not draw its own frame while the call
        // is in flight.
        let outcome = host
            .render_tool("result_only", ToolRenderSlot::Call, &json!({}), &context)
            .await;
        assert_eq!(
            ToolRender::NotRegistered {
                shell: ToolRenderShell::SelfRender,
            },
            outcome
        );
    });
}

#[test]
fn a_tool_without_renderers_reports_not_registered() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("plain-tool"),
            r#"module.exports = function (pi) {
                pi.registerTool({
                    name: "plain",
                    label: "Plain",
                    description: "no renderer",
                    parameters: { type: "object", properties: {} },
                    execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        for slot in [ToolRenderSlot::Call, ToolRenderSlot::Result] {
            let outcome = host
                .render_tool("plain", slot, &json!({}), &json!({ "toolCallId": "c1" }))
                .await;
            assert_eq!(
                ToolRender::NotRegistered {
                    shell: ToolRenderShell::Default,
                },
                outcome,
                "{slot:?} must report NotRegistered so the driver keeps its own rendering",
            );
        }
        // An unknown tool name is the same answer, not an error: a stale call
        // id from a session that has since reloaded must not fail the frame.
        let unknown = host
            .render_tool(
                "never-registered",
                ToolRenderSlot::Call,
                &json!({}),
                &json!({}),
            )
            .await;
        assert_eq!(
            ToolRender::NotRegistered {
                shell: ToolRenderShell::Default,
            },
            unknown
        );
    });
}

#[test]
fn a_throwing_tool_renderer_is_reported_and_does_not_propagate() {
    rt().block_on(async {
        let host = host_with_region(ShortcutRegionHost::accepting()).await;
        host.load(
            entry("broken-tool"),
            r#"module.exports = function (pi) {
                pi.registerTool({
                    name: "broken",
                    label: "Broken",
                    description: "throws while rendering",
                    parameters: { type: "object", properties: {} },
                    execute: async () => ({ content: [{ type: "text", text: "ok" }] }),
                    renderCall: function () { throw new Error("boom"); },
                });
            };"#,
        )
        .await
        .expect("load should succeed");

        let outcome = host
            .render_tool(
                "broken",
                ToolRenderSlot::Call,
                &json!({}),
                &json!({ "toolCallId": "c1" }),
            )
            .await;
        let ToolRender::Failed(reason) = outcome else {
            panic!("a throwing renderer must be Reported, got {outcome:?}");
        };
        assert!(
            reason.contains("boom"),
            "the extension's own message must survive: {reason}"
        );
    });
}
