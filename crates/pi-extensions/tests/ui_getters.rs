//! The `ctx.ui` surface that had no host round trip at all: the five
//! synchronous getters, `pasteToEditor`, and `setToolsExpanded`.
//!
//! These are the methods whose absence was a *type* break rather than a
//! missing feature. Upstream types `getEditorText()` as `string` and
//! `getToolsExpanded()` as `boolean`, so an extension that called them got
//! `undefined` and failed at the first string operation — after its
//! TypeScript had already type-checked.
//!
//! Every test drives the real `load()` and reads the answer back out of the
//! side-effect log the extension's own code wrote. A shim that returned a
//! hard-coded value would pass a test that only checked "did not throw",
//! which is why each one asserts the exact value the host published.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pi_extensions::{
    ExtensionEntry, HostOptions, JsComponent, JsExtensionHost, UiCustomOptions, UiInteractive,
    UiRegionHost, UiThemeEntry, UiWidgetPlacement,
};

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

/// A region host that publishes one [`UiInteractive`] snapshot and records
/// the two mutations the getters' setters queue.
struct InteractiveRegionHost {
    /// What `interactive()` answers. `Mutex` because the extension host
    /// reads it from whichever thread the JS call lands on.
    state: Mutex<Option<UiInteractive>>,
    /// Every `pasteToEditor` text, in order.
    pasted: Mutex<Vec<String>>,
    /// Every `setStatus` key, in order.
    statuses: Mutex<Vec<String>>,
    /// Every `setEditorText` text, in order.
    editor_texts: Mutex<Vec<String>>,
    /// Every `addToHistory` entry a bound editor forwarded, in order.
    history: Mutex<Vec<String>>,
}

impl InteractiveRegionHost {
    fn publishing(state: UiInteractive) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(state)),
            pasted: Mutex::new(Vec::new()),
            statuses: Mutex::new(Vec::new()),
            editor_texts: Mutex::new(Vec::new()),
            history: Mutex::new(Vec::new()),
        })
    }

    /// A host with no published snapshot — the headless / pre-first-frame
    /// case the getters' defaults exist for.
    fn silent() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(None),
            pasted: Mutex::new(Vec::new()),
            statuses: Mutex::new(Vec::new()),
            editor_texts: Mutex::new(Vec::new()),
            history: Mutex::new(Vec::new()),
        })
    }
}

#[async_trait::async_trait]
impl UiRegionHost for InteractiveRegionHost {
    fn interactive(&self) -> Option<UiInteractive> {
        self.state.lock().expect("state lock").clone()
    }

    async fn paste_to_editor(&self, text: String) {
        self.pasted.lock().expect("paste lock").push(text);
    }

    async fn set_status(&self, key: String, _text: Option<String>) {
        self.statuses.lock().expect("status lock").push(key);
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
    async fn set_editor_component(&self, component: Option<JsComponent>) {
        // The TUI host republishes the token from the install; a stub that
        // did not would make `getEditorComponent` untestable, because the
        // getter is defined as "the host still has one".
        let mut guard = self.state.lock().expect("state lock");
        if let Some(state) = guard.as_mut() {
            state.editor_component = component.as_ref().map(|c| c.id().to_string());
        }
    }
    async fn set_title(&self, _title: String) {}
    async fn open_custom(&self, _session: u64, _component: JsComponent, _options: UiCustomOptions) {
    }
    async fn close_custom(&self, _session: u64, _result: Option<String>) {}
    async fn set_custom_visible(&self, _session: u64, _visible: bool) {}
    async fn set_theme(&self, _name: String) -> Result<(), String> {
        Ok(())
    }
    async fn set_editor_text(&self, text: String) {
        self.editor_texts
            .lock()
            .expect("editor text lock")
            .push(text);
    }

    /// The `addToHistory` an SDK `Editor` bound to the host composer forwards.
    async fn editor_history(&self, text: String) {
        self.history.lock().expect("history lock").push(text);
    }
}

async fn host_with(region: Arc<InteractiveRegionHost>) -> JsExtensionHost {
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

/// The value an extension appended under `custom_type`, or a panic naming
/// what *was* there.
fn appended(host: &JsExtensionHost, custom_type: &str) -> serde_json::Value {
    let log = host.log();
    log.entries
        .iter()
        .find(|entry| entry.custom_type == custom_type)
        .unwrap_or_else(|| {
            panic!(
                "no `{custom_type}` entry; the log holds {:?}",
                log.entries
                    .iter()
                    .map(|e| &e.custom_type)
                    .collect::<Vec<_>>()
            )
        })
        .data
        .clone()
}

/// One snapshot, one extension, one `appendEntry` per getter. The
/// extension is written the way an author would write it — calling the
/// methods, not the bridge — so the test exercises the same surface.
const GETTERS_EXTENSION: &str = r#"
    module.exports = function (pi) {
        pi.registerCommand("read", {
            description: "read the ui getters",
            handler: async function (args, ctx) {
                pi.appendEntry("editor-text", {
                    value: ctx.ui.getEditorText(),
                    type: typeof ctx.ui.getEditorText(),
                });
                pi.appendEntry("tools-expanded", {
                    value: ctx.ui.getToolsExpanded(),
                    type: typeof ctx.ui.getToolsExpanded(),
                });
                pi.appendEntry("all-themes", { value: ctx.ui.getAllThemes() });
                pi.appendEntry("theme-dark", {
                    found: ctx.ui.getTheme("dark") !== undefined,
                });
                pi.appendEntry("theme-missing", {
                    found: ctx.ui.getTheme("no-such-theme") !== undefined,
                });
                pi.appendEntry("editor-component", {
                    present: ctx.ui.getEditorComponent() !== undefined,
                });
            },
        });
    };
"#;

/// Let the region worker drain.
///
/// A region mutation is queued on the host's worker task rather than
/// applied inline, so on a current-thread runtime the task only runs when
/// something else yields. The three tests that assert on a queued mutation
/// have to wait for it; the getter tests do not, because the getters read
/// the host's published snapshot and never queue anything.
async fn drain_region_worker() {
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
}

async fn run_getters(region: Arc<InteractiveRegionHost>) -> JsExtensionHost {
    let host = host_with(region).await;
    host.load(entry("getters"), GETTERS_EXTENSION)
        .await
        .expect("load should succeed");
    host.execute_command("read", "", "interactive", true, "/tmp/pi-ws")
        .await
        .expect("command should run");
    host
}

#[test]
fn the_synchronous_getters_answer_from_the_published_snapshot() {
    rt().block_on(async {
        let region = InteractiveRegionHost::publishing(UiInteractive {
            editor_text: "draft in progress".into(),
            tools_expanded: true,
            editor_component: None,
            overlays: Vec::new(),
            themes: vec![
                UiThemeEntry {
                    name: "dark".into(),
                    path: None,
                },
                UiThemeEntry {
                    name: "solarized".into(),
                    path: Some("/tmp/themes/solarized.json".into()),
                },
            ],
        });
        let host = run_getters(region).await;

        let editor_text = appended(&host, "editor-text");
        assert_eq!(editor_text["value"], "draft in progress");
        // The point of the whole slice: upstream types this `string`, so a
        // host that answered `undefined` broke the extension's types.
        assert_eq!(editor_text["type"], "string");

        let expanded = appended(&host, "tools-expanded");
        assert_eq!(expanded["value"], true);
        assert_eq!(expanded["type"], "boolean");

        let themes = appended(&host, "all-themes");
        assert_eq!(themes["value"][0]["name"], "dark");
        // `path` is `undefined` for a built-in, which is upstream's own
        // type — not an empty string, which would be a new value.
        assert_eq!(themes["value"][0]["path"], serde_json::Value::Null);
        assert_eq!(themes["value"][1]["name"], "solarized");
        assert_eq!(themes["value"][1]["path"], "/tmp/themes/solarized.json");

        assert_eq!(appended(&host, "theme-dark")["found"], true);
        assert_eq!(appended(&host, "theme-missing")["found"], false);
        // No editor was installed, so the getter must be `undefined` —
        // returning `null` would be a value an extension could not have
        // told apart from a real factory.
        assert_eq!(appended(&host, "editor-component")["present"], false);
    });
}

#[test]
fn an_unpublished_host_answers_the_documented_defaults() {
    rt().block_on(async {
        // A headless run (`pi -p`, `--rpc`) and an interactive one that has
        // not drawn a frame yet both land here. `""` / `false` /
        // `undefined` / `[]` are the answers that cannot mislead: an empty
        // draft really is empty, and a collapsed transcript really is
        // collapsed.
        let host = run_getters(InteractiveRegionHost::silent()).await;

        assert_eq!(appended(&host, "editor-text")["value"], "");
        assert_eq!(appended(&host, "tools-expanded")["value"], false);
        assert_eq!(
            appended(&host, "all-themes")["value"],
            serde_json::json!([])
        );
        assert_eq!(appended(&host, "theme-dark")["found"], false);
        assert_eq!(appended(&host, "editor-component")["present"], false);
    });
}

#[test]
fn get_editor_component_hands_back_the_factory_the_extension_installed() {
    rt().block_on(async {
        let region = InteractiveRegionHost::publishing(UiInteractive::default());
        let host = host_with(region).await;
        host.load(
            entry("editor-factory"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("install", {
                    description: "install a custom editor",
                    handler: async function (args, ctx) {
                        const factory = function () {
                            return { render: function () { return ["custom"]; } };
                        };
                        ctx.ui.setEditorComponent(factory);
                        pi.appendEntry("identity", {
                            same: ctx.ui.getEditorComponent() === factory,
                            type: typeof ctx.ui.getEditorComponent(),
                        });
                    },
                });
                pi.registerCommand("clear", {
                    description: "clear the custom editor",
                    handler: async function (args, ctx) {
                        ctx.ui.setEditorComponent(undefined);
                        pi.appendEntry("cleared", {
                            present: ctx.ui.getEditorComponent() !== undefined,
                        });
                    },
                });
            };
            "#,
        )
        .await
        .expect("load should succeed");

        host.execute_command("install", "", "interactive", true, "/tmp/pi-ws")
            .await
            .expect("install should run");
        drain_region_worker().await;
        let identity = appended(&host, "identity");
        // The *same function object*, not a re-invocation: upstream's type
        // is `EditorFactory | undefined`, and an extension that compares
        // the returned factory against the one it passed has to get `true`.
        assert_eq!(identity["same"], true);
        assert_eq!(identity["type"], "function");

        host.execute_command("clear", "", "interactive", true, "/tmp/pi-ws")
            .await
            .expect("clear should run");
        assert_eq!(appended(&host, "cleared")["present"], false);
    });
}

#[test]
fn a_host_that_cannot_render_an_editor_records_none() {
    rt().block_on(async {
        // No region surface at all — a headless run, or an embedder that
        // never built a TUI. `setEditorComponent` must not leave a factory
        // behind, because a getter that claims an editor nothing can
        // render is worse than one that says there is none.
        let host = JsExtensionHost::with_options(HostOptions::default().with_tool_context(
            pi_extensions::ToolContext {
                mode: "print".into(),
                has_ui: false,
                cwd: "/tmp/pi-ws".into(),
                project_trusted: true,
            },
        ))
        .await
        .expect("host boots");
        host.load(
            entry("headless-editor"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("go", {
                    description: "install then read back",
                    handler: async function (args, ctx) {
                        ctx.ui.setEditorComponent(function () {
                            return { render: function () { return []; } };
                        });
                        pi.appendEntry("read", {
                            present: ctx.ui.getEditorComponent() !== undefined,
                        });
                    },
                });
            };
            "#,
        )
        .await
        .expect("load should succeed");
        host.execute_command("go", "", "print", false, "/tmp/pi-ws")
            .await
            .expect("command should run");
        assert_eq!(appended(&host, "read")["present"], false);
    });
}

#[test]
fn paste_to_editor_reaches_the_host_as_its_own_op() {
    rt().block_on(async {
        let region = InteractiveRegionHost::publishing(UiInteractive::default());
        let host = host_with(region.clone()).await;
        host.load(
            entry("paste"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("paste", {
                    description: "paste into the draft",
                    handler: async function (args, ctx) {
                        ctx.ui.pasteToEditor("pasted tail");
                        pi.appendEntry("pasted", {});
                    },
                });
            };
            "#,
        )
        .await
        .expect("load should succeed");
        host.execute_command("paste", "", "interactive", true, "/tmp/pi-ws")
            .await
            .expect("command should run");
        drain_region_worker().await;

        assert_eq!(
            *region.pasted.lock().expect("paste lock"),
            vec!["pasted tail".to_string()],
            "pasteToEditor must arrive as a paste, not as a setEditorText",
        );
    });
}

/// An SDK `Editor` / `CustomEditor` installed through
/// `ctx.ui.setEditorComponent` is bound to the host composer rather than
/// mounted: the host keeps its own editor, and the entries the editor
/// buffered with `addToHistory` reach the real recall list. A mount would
/// trade a working input box for a value buffer with no key handling behind
/// it — `Enter` would type nothing and submit nothing, which is exactly the
/// defect this binding closes.
#[test]
fn an_sdk_editor_installed_as_the_editor_component_binds_to_the_composer() {
    rt().block_on(async {
        let region = InteractiveRegionHost::publishing(UiInteractive {
            // A stale token, so "the host kept its own editor" is observable
            // as a transition rather than as an untouched default.
            editor_component: Some("9".to_string()),
            ..UiInteractive::default()
        });
        let host = host_with(region.clone()).await;
        host.load(
            ExtensionEntry {
                source: PathBuf::from("/tmp/pi_extensions_test/bound_editor.mjs"),
                id: "bound-editor".to_string(),
                label: None,
                package_root: None,
            },
            r#"
            import { CustomEditor } from "@earendil-works/pi-coding-agent";

            export default function (pi) {
                pi.registerCommand("install-editor", {
                    description: "install an SDK editor component",
                    handler: async function (args, ctx) {
                        let installed = null;
                        ctx.ui.setEditorComponent(function () {
                            installed = new CustomEditor({}, {}, {});
                            // Oldest first, the order upstream's unshift makes
                            // the newest end at the head.
                            installed.addToHistory("oldest");
                            installed.addToHistory("newest");
                            return installed;
                        });
                        // `setText` on the bound instance is a write to the
                        // live draft, not to a buffer nobody reads.
                        installed.setText("from the extension");
                        pi.appendEntry("editor-installed", {
                            componentKind: typeof ctx.ui.getEditorComponent(),
                        });
                    },
                });
            }
            "#,
        )
        .await
        .expect("load should succeed");
        host.execute_command("install-editor", "", "interactive", true, "/tmp/pi-ws")
            .await
            .expect("command should run");
        drain_region_worker().await;

        assert_eq!(
            region
                .state
                .lock()
                .expect("state lock")
                .as_ref()
                .unwrap()
                .editor_component,
            None,
            "a bound SDK editor must leave the host's own editor in place",
        );
        assert_eq!(
            *region.history.lock().expect("history lock"),
            vec!["oldest".to_string(), "newest".to_string()],
            "addToHistory reaches the host in the order it was called",
        );
        assert_eq!(
            *region.editor_texts.lock().expect("editor text lock"),
            vec!["from the extension".to_string()],
            "setText on a bound editor writes the live draft",
        );
        assert_eq!(
            appended(&host, "editor-installed")["componentKind"],
            "function",
            "getEditorComponent still hands back the factory the extension wrote",
        );
    });
}

#[test]
fn set_tools_expanded_writes_the_reserved_key_the_app_claims() {
    rt().block_on(async {
        let region = InteractiveRegionHost::publishing(UiInteractive::default());
        let host = host_with(region.clone()).await;
        host.load(
            entry("tools"),
            r#"
            module.exports = function (pi) {
                pi.registerCommand("expand", {
                    description: "expand tool blocks",
                    handler: async function (args, ctx) {
                        ctx.ui.setToolsExpanded(true);
                        pi.appendEntry("expanded", {});
                    },
                });
            };
            "#,
        )
        .await
        .expect("load should succeed");
        host.execute_command("expand", "", "interactive", true, "/tmp/pi-ws")
            .await
            .expect("command should run");
        drain_region_worker().await;

        assert_eq!(
            *region.statuses.lock().expect("status lock"),
            vec!["__tools_expanded".to_string()],
            "the App claims `__tools_expanded` and drives the real toggle",
        );
    });
}
