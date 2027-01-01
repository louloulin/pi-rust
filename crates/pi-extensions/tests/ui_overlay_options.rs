//! `ctx.ui.custom` overlay options, the `OverlayHandle` focus surface, the
//! host-driven component hooks, async autocomplete and the extra
//! `@earendil-works/pi-tui` exports.
//!
//! Every test loads a real JS fixture through `load()` + `session_start` and
//! reads the answer from what the host adapter received or from a status line
//! the fixture wrote, so a shim that dropped a field would fail here.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pi_extensions::{
    ExtensionEntry, HostOptions, JsComponent, JsExtensionHost, UiCustomMargin, UiCustomOptions,
    UiCustomPosition, UiInteractive, UiOverlayState, UiRegionHost, UiWidgetPlacement,
};
use pi_protocol::ExtensionEvent;

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build tokio runtime")
}

fn entry(id: &str) -> ExtensionEntry {
    ExtensionEntry {
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.mjs")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

#[derive(Default)]
struct Recorder {
    opened: Mutex<Vec<(u64, JsComponent, UiCustomOptions)>>,
    focused: Mutex<Vec<u64>>,
    unfocused: Mutex<Vec<u64>>,
    visible: Mutex<Vec<(u64, bool)>>,
    closed: Mutex<Vec<(u64, Option<String>)>>,
    statuses: Mutex<Vec<(String, Option<String>)>>,
    header: Mutex<Option<JsComponent>>,
    overlays: Mutex<Vec<UiOverlayState>>,
}

impl Recorder {
    fn status(&self, key: &str) -> Option<String> {
        self.statuses
            .lock()
            .expect("lock")
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .and_then(|(_, text)| text.clone())
    }
}

#[async_trait::async_trait]
impl UiRegionHost for Recorder {
    async fn set_widget(
        &self,
        _key: String,
        _placement: UiWidgetPlacement,
        _component: Option<JsComponent>,
    ) {
    }
    async fn set_header(&self, component: Option<JsComponent>) {
        *self.header.lock().expect("lock") = component;
    }
    async fn set_footer(&self, _component: Option<JsComponent>) {}
    async fn set_editor_component(&self, _component: Option<JsComponent>) {}
    async fn set_status(&self, key: String, text: Option<String>) {
        self.statuses.lock().expect("lock").push((key, text));
    }
    async fn set_title(&self, _title: String) {}
    async fn set_theme(&self, _name: String) -> Result<(), String> {
        Ok(())
    }
    async fn open_custom(&self, session: u64, component: JsComponent, options: UiCustomOptions) {
        self.opened
            .lock()
            .expect("lock")
            .push((session, component, options));
    }
    async fn close_custom(&self, session: u64, result: Option<String>) {
        self.closed.lock().expect("lock").push((session, result));
    }
    async fn set_custom_visible(&self, session: u64, visible: bool) {
        self.visible.lock().expect("lock").push((session, visible));
    }
    async fn focus_custom(&self, session: u64) {
        self.focused.lock().expect("lock").push(session);
    }
    async fn unfocus_custom(&self, session: u64) {
        self.unfocused.lock().expect("lock").push(session);
    }
    async fn set_editor_text(&self, _text: String) {}
    fn interactive(&self) -> Option<UiInteractive> {
        Some(UiInteractive {
            overlays: self.overlays.lock().expect("lock").clone(),
            ..UiInteractive::default()
        })
    }
}

async fn run(source: &str) -> (JsExtensionHost, Arc<Recorder>) {
    let region = Arc::new(Recorder::default());
    let host = JsExtensionHost::with_options(
        HostOptions::default()
            .with_tool_context(pi_extensions::ToolContext {
                mode: "interactive".into(),
                has_ui: true,
                cwd: "/tmp/pi-ws".into(),
                project_trusted: true,
            })
            .with_ui_region_host(region.clone()),
    )
    .await
    .expect("host boots");
    host.load(entry("overlay-fixture"), source)
        .await
        .expect("load should succeed");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("session_start dispatches");
    (host, region)
}

async fn wait_for<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    for _ in 0..400 {
        if let Some(value) = probe() {
            return value;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("condition never became true");
}

fn overlay_fixture(options: &str, extra: &str) -> String {
    format!(
        r#"
        module.exports = function (pi) {{
            pi.on("session_start", async function (_event, ctx) {{
                {extra}
                ctx.ui.custom(
                    function () {{
                        return {{ render: function () {{ return ["overlay"]; }},
                                  handleInput: function () {{ globalThis.__flip = !globalThis.__flip; }} }};
                    }},
                    {{ overlay: true, overlayOptions: {options}, onHandle: function (handle) {{ globalThis.__handle = handle; }} }}
                );
            }});
        }};"#
    )
}

#[test]
fn overlay_row_col_margin_edges_and_non_capturing_reach_the_host() {
    rt().block_on(async {
        let (_host, region) = run(&overlay_fixture(
            r#"{
                anchor: "top-left",
                row: 3,
                col: "25%",
                margin: { top: 1, right: 2, bottom: 3, left: 4 },
                nonCapturing: true,
                minWidth: 12,
                width: "50%",
            }"#,
            "",
        ))
        .await;
        let (_, _, options) =
            wait_for(|| region.opened.lock().expect("lock").first().cloned()).await;
        assert!(options.overlay);
        assert_eq!(options.row, Some(UiCustomPosition::Abs(3)));
        assert_eq!(options.col, Some(UiCustomPosition::Percent(250)));
        assert_eq!(
            options.margin,
            UiCustomMargin {
                top: 1,
                right: 2,
                bottom: 3,
                left: 4
            }
        );
        assert!(options.non_capturing);
        assert_eq!(options.min_width, Some(12));
        // 50% of the shim's default 80-column terminal.
        assert_eq!(options.width, Some(40));
    });
}

#[test]
fn a_numeric_margin_applies_to_every_edge_and_defaults_are_inert() {
    rt().block_on(async {
        let (_host, region) = run(&overlay_fixture("{ margin: 2 }", "")).await;
        let (_, _, options) =
            wait_for(|| region.opened.lock().expect("lock").first().cloned()).await;
        assert_eq!(
            options.margin,
            UiCustomMargin {
                top: 2,
                right: 2,
                bottom: 2,
                left: 2
            }
        );
        assert_eq!(options.row, None);
        assert_eq!(options.col, None);
        assert!(!options.non_capturing);
    });
}

/// `visible(termW, termH)` runs inside every render, so flipping its inputs
/// flips the next frame without reopening the overlay.
#[test]
fn visible_is_evaluated_on_every_render() {
    rt().block_on(async {
        let (_host, region) = run(&overlay_fixture(
            "{ visible: function (w, h) { return globalThis.__flip === true && w > 0 && h > 0; } }",
            "",
        ))
        .await;
        let (_, component, _) =
            wait_for(|| region.opened.lock().expect("lock").first().cloned()).await;
        // `__flip` starts undefined: hidden.
        assert!(component.render(80).await.overlay_hidden);
        // The component's own handleInput flips the flag; the very next
        // render must see it.
        component.handle_input("x").await;
        assert!(!component.render(80).await.overlay_hidden);
        component.handle_input("x").await;
        assert!(component.render(80).await.overlay_hidden);
    });
}

#[test]
fn overlay_handle_focus_unfocus_set_hidden_and_getters_use_the_host() {
    rt().block_on(async {
        let (host, region) = run(&overlay_fixture(
            "{}",
            r#"ctx.ui.setStatus("seed", "ready");"#,
        ))
        .await;
        let (session, _component, _) =
            wait_for(|| region.opened.lock().expect("lock").first().cloned()).await;

        // The host publishes state per frame; the handle reads it.
        *region.overlays.lock().expect("lock") = vec![UiOverlayState {
            session,
            focused: true,
            hidden: false,
            bounds: Some([2, 3, 20, 5]),
        }];
        let probe = r#"
        module.exports = function (pi) {
            pi.on("agent_start", async function (_event, ctx) {
                const h = globalThis.__handle;
                h.focus();
                h.unfocus();
                h.setHidden(true);
                h.setHidden(false);
                ctx.ui.setStatus("focused", String(h.isFocused()));
                const b = h.getBounds();
                ctx.ui.setStatus("bounds", b ? [b.row, b.col, b.width, b.height].join(",") : "none");
            });
        };"#;
        host.load(entry("overlay-probe"), probe).await.expect("probe loads");
        host.emit_event_with(&ExtensionEvent::AgentStart, Some("tui"), true, "/tmp")
            .await
            .expect("agent_start");

        assert_eq!(wait_for(|| region.status("focused")).await, "true");
        assert_eq!(region.status("bounds").as_deref(), Some("2,3,20,5"));
        assert_eq!(region.focused.lock().expect("lock").as_slice(), &[session]);
        assert_eq!(region.unfocused.lock().expect("lock").as_slice(), &[session]);
        assert_eq!(
            region.visible.lock().expect("lock").as_slice(),
            &[(session, false), (session, true)]
        );

        // Unfocused / hidden state published by the host shows through too.
        *region.overlays.lock().expect("lock") = vec![UiOverlayState {
            session,
            focused: false,
            hidden: false,
            bounds: None,
        }];
        host.emit_event_with(&ExtensionEvent::AgentStart, Some("tui"), true, "/tmp")
            .await
            .expect("agent_start again");
        for _ in 0..200 {
            if region.status("focused").as_deref() == Some("false") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        assert_eq!(region.status("focused").as_deref(), Some("false"));
        assert_eq!(region.status("bounds").as_deref(), Some("none"));
    });
}

#[test]
fn wants_key_release_travels_with_the_render() {
    rt().block_on(async {
        let (_host, region) = run(r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (_event, ctx) {
                    ctx.ui.custom(function () {
                        return { wantsKeyRelease: true, render: function () { return ["k"]; },
                                 handleInput: function (data) { globalThis.__last = data; } };
                    }, { overlay: true });
                });
            };"#)
        .await;
        let (_, component, _) =
            wait_for(|| region.opened.lock().expect("lock").first().cloned()).await;
        assert!(component.render(40).await.wants_key_release);
    });
}

#[test]
fn host_driven_hooks_reach_a_custom_header() {
    rt().block_on(async {
        let (_host, region) = run(
            r#"
            module.exports = function (pi) {
                pi.on("session_start", async function (_event, ctx) {
                    ctx.ui.setHeader(function () {
                        const state = { expanded: false, padding: -1 };
                        return {
                            render: function () { return ["h:" + state.expanded + ":" + state.padding]; },
                            setExpanded: function (v) { state.expanded = v; },
                            setPaddingX: function (v) { state.padding = v; },
                        };
                    });
                });
            };"#,
        )
        .await;
        let header = wait_for(|| region.header.lock().expect("lock").clone()).await;
        assert_eq!(header.render(40).await.lines, vec!["h:false:-1"]);
        assert!(header.call_hook("setExpanded", "true").await);
        assert!(header.call_hook("setPaddingX", "3").await);
        assert_eq!(header.render(40).await.lines, vec!["h:true:3"]);
        // Only the three upstream hook names are callable, and a missing hook
        // is reported rather than thrown.
        assert!(!header.call_hook("setAutocompleteMaxVisible", "5").await);
        assert!(!header.call_hook("dispose", "null").await);
    });
}

#[test]
fn extra_pi_tui_exports_link_and_behave() {
    rt().block_on(async {
        let (_host, region) = run(
            r##"
            import {
                CancellableLoader, HStack, VStack, ScrollView, Image, Text, Spacer,
                parseColor, rgbColor, mixColors, styleText, colorToHex, indexedColor,
                oklchColor, okhslColor, foregroundAnsi, getKeybindings, getOsc8LinkAtColumn,
                formatProgramStatus, isViewportTUI, TUI, TuiAltScreen, ProcessTerminal,
                setImageTranscoder,
            } from "@earendil-works/pi-tui";

            export default function (pi) {
                pi.on("session_start", async function (_event, ctx) {
                  const out = {};
                  try {
                    // Colors.
                    out.hex = colorToHex(parseColor("#336699"));
                    out.mixed = colorToHex(mixColors(rgbColor(0, 0, 0), rgbColor(255, 255, 255), 0.5, "srgb"));
                    out.indexed = colorToHex(indexedColor(196));
                    out.fg = JSON.stringify(foregroundAnsi(rgbColor(1, 2, 3), "truecolor"));
                    out.styled = JSON.stringify(styleText("x", { bold: true }, "truecolor"));
                    out.oklch = colorToHex(oklchColor(1, 0.3, 150));
                    out.okhsl = typeof colorToHex(okhslColor(120, 0.5, 0.5));
                    try { parseColor("not-a-color"); out.bad = "no-throw"; } catch (e) { out.bad = "threw"; }
                    // Layout.
                    const h = new HStack([new Text("ab", 0, 0), new Text("cd", 0, 0)], { gap: 1 });
                    out.hstack = JSON.stringify(h.render(20).map((l) => l.trimEnd()));
                    const v = new VStack([new Text("one", 0, 0), new Spacer(1), new Text("two", 0, 0)]);
                    out.vstack = String(v.render(10).length);
                    const sv = new ScrollView(new Text("a\nb\nc", 0, 0), { scrollbar: "hidden" });
                    sv.updateLayout(3, 2, () => {});
                    sv.scrollBy(1);
                    out.scroll = sv.scrollTop + "/" + sv.viewportHeight;
                    // Image fallback.
                    const img = new Image("aGVsbG8=", "image/png", { fallbackColor: (s) => s }, { filename: "a.png" });
                    out.image = img.render(80)[0];
                    setImageTranscoder(undefined);
                    // CancellableLoader.
                    const loader = new CancellableLoader({}, (s) => s, (s) => s, "work");
                    let aborted = 0;
                    loader.onAbort = () => { aborted++; };
                    loader.handleInput("a");
                    out.beforeAbort = String(loader.aborted);
                    loader.handleInput("\u001b");
                    out.afterAbort = loader.aborted + "/" + aborted + "/" + loader.signal.aborted;
                    // Misc.
                    out.kb = typeof getKeybindings().matches;
                    out.osc8 = String(getOsc8LinkAtColumn("\u001b]8;;http://x\u0007link\u001b]8;;\u0007 tail", 1));
                    out.noLink = String(getOsc8LinkAtColumn("\u001b]8;;http://x\u0007link\u001b]8;;\u0007 tail", 6));
                    out.status = JSON.stringify(formatProgramStatus({ state: "working", app: "pi", message: "hi" }));
                    out.viewport = String(isViewportTUI({}));
                    for (const [name, ctor] of [["TUI", TUI], ["Alt", TuiAltScreen], ["Proc", ProcessTerminal]]) {
                        try { new ctor(); out[name] = "constructed"; } catch (e) { out[name] = e.code; }
                    }
                  } catch (e) { out.error = String(e && e.stack || e); }
                    ctx.ui.setStatus("out", JSON.stringify(out));
                });
            }"##,
        )
        .await;
        let raw = wait_for(|| region.status("out")).await;
        let out: serde_json::Value = serde_json::from_str(&raw).expect("fixture output");
        assert_eq!(out["hex"], "#336699", "{out}");
        assert_eq!(out["mixed"], "#808080", "{out}");
        assert_eq!(out["indexed"], "#ff0000", "{out}");
        assert_eq!(out["fg"], "\"\\u001b[38;2;1;2;3m\"", "{out}");
        assert_eq!(out["styled"], "\"\\u001b[1mx\\u001b[22m\"", "{out}");
        assert_eq!(out["oklch"], "#ffffff", "out-of-gamut maps to white: {out}");
        assert_eq!(out["okhsl"], "string", "{out}");
        assert_eq!(out["bad"], "threw", "{out}");
        // Side by side on one row: `ab` left of `cd` (Text pads to its width).
        let hstack = out["hstack"].as_str().expect("hstack");
        let rows: Vec<String> = serde_json::from_str(hstack).expect("rows");
        assert_eq!(rows.len(), 1, "{out}");
        let (ab, cd) = (rows[0].find("ab"), rows[0].find("cd"));
        assert!(ab.is_some() && cd.is_some() && ab < cd, "{out}");
        assert_eq!(out["vstack"], "3", "{out}");
        assert_eq!(out["scroll"], "1/2", "{out}");
        assert_eq!(out["image"], "[Image: a.png [image/png] 800x600]", "{out}");
        assert_eq!(out["beforeAbort"], "false", "{out}");
        assert_eq!(out["afterAbort"], "true/1/true", "{out}");
        assert_eq!(out["kb"], "function", "{out}");
        assert_eq!(out["osc8"], "http://x", "{out}");
        assert_eq!(out["noLink"], "undefined", "{out}");
        assert_eq!(
            out["status"],
            "\"\\u001b]7501;state=working:app=pi:msg=aGk=\\u001b\\\\\"",
            "{out}"
        );
        assert_eq!(out["viewport"], "false", "{out}");
        for name in ["TUI", "Alt", "Proc"] {
            assert_eq!(out[name], "ERR_PI_SDK_HOST_OWNED", "{out}");
        }
    });
}
