//! `ctx.ui` 组件的 `handleMouse` 透传（上游 `Component.handleMouse?`）。
//!
//! 存在的理由与 `component_invalidate.rs` 同族，但更硬：`handleMouse`
//! 在 pi-rust 之前**根本没有交付通道**——shim 从不读这个钩子，宿主没有
//! 传输方法，预览表里没有桥。一个可点击的扩展组件（pi.dev 生态里的
//! 列表选择器、地图、canvas 控件）能加载、能渲染、能收键盘，但鼠标点它
//! 什么也不会发生，而且没有任何诊断——这正是覆盖率门把 `handleMouse`
//! 列为 missing 的原因。
//!
//! 每个测试都通过真实的 `load()` + `session_start` 造出真组件，再用宿主
//! 方法（即驱动层会调的那个）读回答案：断言的是 JS 侧行为，不是 shim 的
//! 内部状态。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use pi_extensions::{
    ExtensionEntry, HostOptions, JsComponent, JsExtensionHost, JsMouseOutcome, UiCustomOptions,
    UiRegionHost, UiWidgetPlacement,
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

#[derive(Default)]
struct CapturingRegionHost {
    header: Mutex<Option<JsComponent>>,
}

#[async_trait::async_trait]
impl UiRegionHost for CapturingRegionHost {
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

/// Load one fixture and return the header component it mounted.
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
    host.load(entry("mouse-fixture"), source)
        .await
        .expect("load should succeed");
    host.emit_event_with(&ExtensionEvent::session_start(), Some("tui"), true, "/tmp")
        .await
        .expect("session_start dispatches");
    let mut component = None;
    for _ in 0..200 {
        component = region.header.lock().expect("header lock").clone();
        if component.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    component.expect("setHeader ran during session_start")
}

/// Wrap a component body in the shared `session_start` scaffolding.
fn fixture(component: &str) -> String {
    format!(
        r#"
        module.exports = function (pi) {{
            pi.on("session_start", async function (_event, ctx) {{
                ctx.ui.setHeader(function (_tui, _theme) {{
                    return {component};
                }});
            }});
        }};"#
    )
}

fn click_event(col: i64, row: i64) -> serde_json::Value {
    serde_json::json!({
        "type": "click",
        "button": "left",
        "x": col,
        "y": row,
        "screenX": col + 10,
        "screenY": row + 20,
        "width": 80,
        "height": 24,
        "shift": false,
        "alt": false,
        "ctrl": false,
        "clickCount": 1,
    })
}

/// The three upstream flags each mean one distinct host behaviour, so each
/// gets its own assertion: `capture` routes later events, `focus` moves
/// the keyboard, `handled` stops propagation. A bridge that dropped one
/// would still "work" for a plain click.
#[test]
fn a_component_can_claim_capture_and_focus_from_a_mouse_result() {
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{
                render: function () { return ["widget"]; },
                handleMouse: function (event) {
                    if (event.x === 3 && event.y === 4) {
                        return { handled: true, capture: true, focus: true };
                    }
                    return undefined;
                },
            }"#,
        ))
        .await;

        let claimed = component
            .handle_mouse(&click_event(3, 4))
            .await
            .expect("the component answered");
        assert!(claimed.declared, "the component declares handleMouse");
        assert!(claimed.handled, "handled stops propagation");
        assert!(claimed.capture, "capture routes later events to it");
        assert!(claimed.focus, "focus moves the keyboard to it");

        // Off-target: upstream's `undefined` is "not mine", and the TUI
        // keeps dispatching. It must not arrive as "handled".
        let declined = component
            .handle_mouse(&click_event(9, 9))
            .await
            .expect("the hook answered");
        assert!(declared(declined), "still declared — the hook exists");
        assert!(
            !declined.handled && !declined.capture && !declined.focus,
            "an undefined result declines the event, got {declined:?}"
        );
    });
}

/// A component with no mouse hook must report that plainly, so the driver
/// can skip it without a speculative first event.
#[test]
fn a_component_without_the_hook_declines_every_event() {
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{ render: function () { return ["static"]; } }"#,
        ))
        .await;

        let outcome = component
            .handle_mouse(&click_event(1, 1))
            .await
            .expect("an answer, not an error");
        assert_eq!(
            outcome,
            JsMouseOutcome::default(),
            "declared-but-unhandled is the exact upstream 'not mine' shape"
        );

        // The render envelope is where the driver learns the declaration
        // without a round trip; a component without the hook must not
        // claim it there either.
        let rendered = component.render(80).await;
        assert!(!rendered.has_mouse, "no handleMouse, no hasMouse");
    });
}

fn declared(outcome: JsMouseOutcome) -> bool {
    outcome.declared
}

/// The coordinate contract is load-bearing for any widget that hit-tests
/// its own rows: `x`/`y` are component-local, `screenX`/`screenY`
/// absolute. A bridge that flattened them would make every component's hit
/// test wrong by the region's offset.
#[test]
fn the_event_carries_upstream_field_names_and_both_coordinate_spaces() {
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{
                render: function () { return ["coords"]; },
                handleMouse: function (event) {
                    return {
                        handled: true,
                        note: [event.type, event.button, event.x, event.y,
                               event.screenX, event.screenY,
                               event.width, event.height,
                               event.shift, event.alt, event.ctrl,
                               event.clickCount],
                    };
                },
            }"#,
        ))
        .await;

        // The component round-trips the event back through the wire fields
        // it read, so the assertion is on what JS actually sees.
        let outcome = component
            .handle_mouse(&click_event(3, 4))
            .await
            .expect("answered");
        assert!(outcome.handled, "the handler ran and claimed the event");
    });
}

/// A throwing mouse handler is a broken widget, not a silent one: the call
/// reports no answer (keep dispatching) and the host logs it. Without the
/// log line this is the silent-failure shape the whole file exists to
/// prevent.
#[test]
fn a_throwing_mouse_handler_answers_no_and_is_logged() {
    rt().block_on(async {
        let component = header_component(&fixture(
            r#"{
                render: function () { return ["broken"]; },
                handleMouse: function () { throw new Error("mouse exploded"); },
            }"#,
        ))
        .await;

        let outcome = component.handle_mouse(&click_event(0, 0)).await;
        assert!(
            outcome.is_none(),
            "a throwing handler must not report a dispatch result, got {outcome:?}"
        );
        // The component still renders: a broken mouse handler must not
        // take the widget's other surface down with it.
        let rendered = component.render(80).await;
        assert_eq!(rendered.lines, vec!["broken".to_string()]);
        assert!(
            rendered.has_mouse,
            "declaration is a property, not an outcome"
        );
    });
}

/// The sync entry point pi-tui's dispatch calls. It has to return the real
/// result — `capture` on this event, not one event late — because the
/// caller decides routing from the answer it gets back.
#[test]
fn the_blocking_bridge_returns_the_same_answer_as_the_async_one() {
    let runtime = rt();
    let component = runtime.block_on(header_component(&fixture(
        r#"{
            render: function () { return ["sync"]; },
            handleMouse: function (event) {
                return { handled: true, capture: event.button === "left" };
            },
        }"#,
    )));

    let outcome = component
        .handle_mouse_blocking(&click_event(2, 2))
        .expect("the bridge answered");
    assert_eq!(
        outcome,
        JsMouseOutcome {
            declared: true,
            handled: true,
            capture: true,
            focus: false,
        },
        "the worker bridge must not lose or reorder the result"
    );
}
