//! `ctx.ui` 组件的 `invalidate()` 透传。
//!
//! 存在的理由是一个具体的失败模式，不是接口完整性。宿主每帧都重新调用
//! `component.render(width)`，所以组件**一定**会被调用——但如果组件自己缓存
//! 了渲染结果（装机语料里的 `pi-background-tasks` fusion selector、
//! `pi-mcp-adapter` compact result 都这么做，上游自己的 `Text` 组件在
//! `packages/tui/src/components/text.ts:39-43` 也这么做），那么不清缓存就等于
//! 拿上一帧的宽度去画。
//!
//! 这个失败**看不见**：组件确实 render 了，确实返回了行，只是那些行是旧的。
//! 没有 `TypeError`、没有空区域、没有日志，只有屏幕上不动的文本。
//!
//! 上游的触发点只有一个：`Tui.invalidate()`（`tui.ts:873-876`）遍历所有挂载的
//! root 和 overlay，其唯一真实调用点是终端 cell 尺寸变化（`tui.ts:1135`）。
//! 所以本文件测的是"失效被调用之后缓存确实被清了"，而不是"每帧都清"——
//! 后者会掩盖住组件自己管理缓存的能力。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pi_extensions::{
    ExtensionEntry, HostOptions, JsComponent, JsExtensionHost, UiCustomOptions, UiRegionHost,
    UiWidgetPlacement,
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
        source: PathBuf::from(format!("/tmp/pi_extensions_test/{id}.js")),
        id: id.to_string(),
        label: None,
        package_root: None,
    }
}

/// Captures the `JsComponent` the extension's `setHeader` produced, so the test
/// can drive it directly the way `RegionPump::refresh` does.
#[derive(Default)]
struct CapturingRegionHost {
    header: Mutex<Option<JsComponent>>,
}

#[async_trait::async_trait]
impl UiRegionHost for CapturingRegionHost {
    // Only the four required methods plus `set_theme` (which returns a
    // `Result` and so cannot take the trait's default body). Everything else
    // on `UiRegionHost` has a default, and a stub that restated them would be
    // asserting on surfaces this file is not about.
    async fn set_widget(
        &self,
        _key: String,
        _placement: UiWidgetPlacement,
        _component: Option<JsComponent>,
    ) {
    }
    async fn set_header(&self, component: Option<JsComponent>) {
        *self.header.lock().expect("header lock") = component;
    }
    async fn set_footer(&self, _component: Option<JsComponent>) {}
    async fn set_editor_component(&self, _component: Option<JsComponent>) {}
    async fn set_status(&self, _key: String, _text: Option<String>) {}
    async fn set_title(&self, _title: String) {}
    async fn set_theme(&self, _name: String) -> Result<(), String> {
        Ok(())
    }
    async fn open_custom(&self, _session: u64, _component: JsComponent, _options: UiCustomOptions) {
    }
    async fn close_custom(&self, _session: u64, _result: Option<String>) {}
    async fn set_custom_visible(&self, _session: u64, _visible: bool) {}
    async fn set_editor_text(&self, _text: String) {}
}

/// Load one extension, fire `session_start` at it, and return the component its
/// `setHeader` produced.
///
/// The event matters: `setHeader` is called from a handler, not from the load
/// pass, so a fixture that only asserted on `load` would never produce a
/// component at all.
async fn header_component(source: &str) -> JsComponent {
    let region = Arc::new(CapturingRegionHost::default());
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
    host.load(entry("invalidate-fixture"), source)
        .await
        .expect("load should succeed");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("session_start dispatches");
    // The shim's `host_ui_region` import is synchronous — it has to hand the
    // `custom` session token straight back — so `setHeader` only *enqueues*.
    // A spawned worker is what calls `UiRegionHost::set_header`, so the event
    // being dispatched does not mean the command has been applied. Polling is
    // the same shape `tests/host.rs:1072` uses, and for the same reason.
    let mut component = None;
    for _ in 0..200 {
        component = region.header.lock().expect("header lock").clone();
        if component.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    // Cloned into a local before the `MutexGuard` is dropped, so nothing in
    // the returned value borrows the region stub. The `JsComponent` is a
    // handle to the QuickJS side rather than to the host, so outliving the
    // stub is fine — and is what production does, where the region host is
    // the App and lives for the whole session.
    component.expect("setHeader ran during session_start")
}

/// Wrap a component body in the `session_start` scaffolding every fixture
/// shares, so each test states only the component it is about.
/// The `ctx.ui.setHeader` argument is a **factory** `(tui, theme) => component`,
/// not a component (`types.ts:…`, and every upstream example's shape), so the
/// wrapper takes the component body and supplies the factory around it. A
/// fixture that passed the component directly would be testing a call shape
/// no extension uses.
fn fixture(component: &str) -> String {
    format!(
        r#"
        module.exports = function (pi) {{
            pi.on("session_start", async function (_event, ctx) {{
                ctx.ui.setHeader(function (_tui, _theme) {{
                    return {component};
                }});
            }});
        }};
        "#
    )
}

#[test]
fn a_component_without_invalidate_reports_rather_than_failing() {
    // Most components have no cached state, so the hook is absent. That is not
    // an error and must not be reported as one: a driver that treated "no
    // hook" as a failure would have to special-case every stateless component.
    rt().block_on(async {
        let component =
            header_component(&fixture(r#"{ render: function () { return ["hi"]; } }"#)).await;
        assert!(!component.invalidate().await);
        assert_eq!(
            component.render(80).await.lines,
            ["hi"],
            "a component with no invalidate still renders"
        );
    });
}

#[test]
fn invalidate_clears_the_cache_so_a_new_width_is_measured() {
    // The shape every caching component in the corpus has: render caches,
    // invalidate drops the cache. Without the invalidate call the second
    // render at a new width answers from the cache and returns the first
    // width's text.
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{
                render: function (width) {
                    if (this.cached) return this.cached;
                    this.cached = ["w=" + String(width)];
                    return this.cached;
                },
                invalidate: function () { this.cached = null; },
            }"#,
        ))
        .await;
        assert_eq!(component.render(40).await.lines, ["w=40"]);
        // Same width, no invalidate: the cache answers, which is the point.
        assert_eq!(component.render(40).await.lines, ["w=40"]);
        assert!(component.invalidate().await);
        assert_eq!(
            component.render(80).await.lines,
            ["w=80"],
            "after invalidate the component re-measures against the new width"
        );
    });
}

#[test]
fn invalidate_recurses_into_children_the_way_upstream_container_does() {
    // `pi-mcp-adapter/mcp-panel.ts` overrides `invalidate` to forward to a
    // child. Upstream's walk reaches each node once from the root
    // (`tui.ts:874-875`), so the child's own hook must not also be invoked
    // separately by the host — that would double-invalidate a counter.
    rt().block_on(async {
        // The child is created in the factory's closure and closed over, not
        // hung off `this`: the component is an object literal, and a `this.child`
        // would be `undefined` because nothing ever assigned it. Upstream's own
        // forwarding components (`pi-mcp-adapter/mcp-panel.ts`) hold the child in
        // a constructor field for exactly this reason.
        let component = header_component(&fixture(
            r#"(function () {
                const child = {
                    cached: null,
                    render: function (width) {
                        if (this.cached) return this.cached;
                        this.cached = ["child"];
                        return this.cached;
                    },
                    invalidate: function () { this.cached = null; },
                };
                return {
                    render: function (width) { return child.render(width); },
                    invalidate: function () { child.invalidate(); },
                };
            })()"#,
        ))
        .await;
        // The child's hook is reached through the parent's, once.
        assert!(component.invalidate().await);
        assert_eq!(component.render(80).await.lines, ["child"]);
    });
}

#[test]
fn a_throwing_invalidate_does_not_take_the_frame_down() {
    // A component whose `invalidate` throws has already lost its cache or its
    // measurement either way, and the host redraws regardless. Propagating
    // would convert a recoverable component bug into a failed frame.
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{
                render: function () { return ["still here"]; },
                invalidate: function () { throw new Error("boom"); },
            }"#,
        ))
        .await;
        assert!(
            component.invalidate().await,
            "the hook existed, so the answer is still yes"
        );
        assert_eq!(
            component.render(80).await.lines,
            ["still here"],
            "the component keeps rendering after a throwing invalidate"
        );
    });
}

#[test]
fn a_disposed_component_answers_invalidate_without_throwing() {
    // The shim removes the component from its registry on dispose, so the
    // lookup misses. That is the normal end of a widget's life, and a driver
    // that invalidated on the way out must not have to guard the call.
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{ render: function () { return ["x"]; }, invalidate: function () {} }"#,
        ))
        .await;
        assert!(component.invalidate().await);
        component.dispose().await;
        assert!(!component.invalidate().await);
        assert!(component.render(80).await.lines.is_empty());
    });
}
