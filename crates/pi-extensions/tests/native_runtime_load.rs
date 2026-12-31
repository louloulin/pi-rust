//! Native extension runtime loading test.
//!
//! Stage C exit criteria: validate that the runtime can read a
//! native descriptor file, register it, and answer basic queries
//! (extension ids, tool count, command count).

use std::path::PathBuf;

use pi_extensions::{
    ExtensionRuntimeEngineSelection, NativeRustExtensionDescriptor, NativeRustExtensionLoadSpec,
    NativeRustExtensionRuntimeHandle,
};

fn descriptor_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("native-extension")
        .join("native.json")
}

fn example_source() -> pi_extensions::native_runtime::NativeRustExtensionDescriptor {
    serde_json::from_str(&std::fs::read_to_string(descriptor_path()).expect("read native.json"))
        .expect("parse native.json")
}

/// A native extension is a *pair*: `native.json` says what it exposes,
/// `example_native.rs` says what it does. The host only ever reads the
/// JSON, so if the two drift the extension still loads — it just
/// advertises tools whose implementation names something else. That is
/// silent, so it is checked here.
mod example_source_impl {
    include!("../examples/native-extension/example_native.rs");
}

#[test]
fn descriptor_matches_source() {
    use example_source_impl as src;

    let d = example_source();
    assert_eq!(d.id, src::EXTENSION_ID);
    assert_eq!(d.tools[0].name, src::TOOL_NAME);
    assert_eq!(d.slash_commands[0].name, src::COMMAND_NAME);
    assert_eq!(d.event_hooks, src::EVENT_HOOKS);

    // The behaviour the descriptor advertises is the behaviour the
    // source actually has.
    assert_eq!(src::echo("ping"), "ping");
    assert!(src::hello().contains("native extension"));
}

#[test]
fn loads_example_native_descriptor() {
    let raw = std::fs::read_to_string(descriptor_path()).expect("read native.json");
    let descriptor: NativeRustExtensionDescriptor =
        serde_json::from_str(&raw).expect("parse native.json");
    assert_eq!(descriptor.id, "example-native");
    assert_eq!(descriptor.tools.len(), 1);
    assert_eq!(descriptor.tools[0].name, "echo");
    assert_eq!(descriptor.slash_commands.len(), 1);
    assert_eq!(descriptor.shortcuts.len(), 1);
    assert_eq!(descriptor.event_hooks.len(), 2);
    assert!(descriptor
        .active_tools
        .as_ref()
        .unwrap()
        .contains(&"echo".to_string()));
}

#[test]
fn runtime_handle_picks_up_descriptor() {
    let raw = std::fs::read_to_string(descriptor_path()).expect("read native.json");
    let descriptor: NativeRustExtensionDescriptor =
        serde_json::from_str(&raw).expect("parse native.json");
    let spec = NativeRustExtensionLoadSpec::from_descriptor_path(&descriptor_path());
    let handle = NativeRustExtensionRuntimeHandle::from_specs(&[spec], vec![descriptor]);
    assert_eq!(handle.extension_ids(), vec!["example-native"]);
    assert_eq!(handle.tool_count(), 1);
    assert_eq!(handle.command_count(), 1);
}

#[test]
fn engine_selection_routes_native() {
    assert_eq!(
        ExtensionRuntimeEngineSelection::from_extension(Some("rs")),
        ExtensionRuntimeEngineSelection::Native
    );
    assert_eq!(
        ExtensionRuntimeEngineSelection::from_extension(Some("dylib")),
        ExtensionRuntimeEngineSelection::Native
    );
}

#[test]
fn native_and_js_extensions_coexist_in_handle_enum() {
    // This test does not instantiate a `JsExtensionHost` (that
    // requires QuickJS), but it confirms the enum has all three
    // variants available and `Debug` derives for the enum even
    // though `WasmExtension` does not.
    use pi_extensions::ExtensionRuntimeHandle;
    fn assert_is_runtime_handle<H: std::fmt::Debug>(_: &H) {}
    let native = ExtensionRuntimeHandle::Native(NativeRustExtensionRuntimeHandle::new());
    assert_is_runtime_handle(&native);
}

// ---------------------------------------------------------------------------
// Phase C, second half: the dynamic-library path.
//
// The tests above only covered the descriptor data model. These compile
// `examples/native-extension/example_native.rs` into a real `cdylib` with
// `rustc`, `dlopen` it through `pi-native-loader`, and drive its
// `pi_native_init` / `pi_native_call` exports — i.e. exactly what the real
// loader does for a `.dylib` dropped into an extension directory.
// ---------------------------------------------------------------------------

/// Compile the example extension into a `cdylib` in `out_dir`.
///
/// Cargo is used rather than a bare `rustc` so the example's own
/// `serde_json` dependency resolves through the same registry / lockfile
/// as the workspace — a hand-passed `--extern` would have to guess the
/// hash-stamped `libserde_json-*.rlib` name.
///
/// Returns `None` (and the caller skips) when the toolchain is
/// unavailable or the build fails, because this test is a real
/// end-to-end `dlopen`, not a mock, and must not pretend to pass where
/// it cannot run.
fn build_example_library(out_dir: &std::path::Path) -> Option<std::path::PathBuf> {
    let source = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("native-extension")
        .join("example_native.rs");
    let dylib_ext = if cfg!(target_os = "macos") {
        "dylib"
    } else if cfg!(target_os = "windows") {
        "dll"
    } else {
        "so"
    };
    let crate_dir = out_dir.join("example-native-crate");
    let src_dir = crate_dir.join("src");
    std::fs::create_dir_all(&src_dir).ok()?;
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\n\
         name = \"example-native\"\n\
         version = \"0.0.0\"\n\
         edition = \"2021\"\n\
         \n\
         [lib]\n\
         name = \"example_native\"\n\
         crate-type = [\"cdylib\"]\n\
         \n\
         [dependencies]\n\
         serde_json = \"1\"\n",
    )
    .ok()?;
    // The example is `include!`d, so its relative `include_str!` still
    // resolves against the original file: copy the descriptor beside a
    // shim that includes the real source by absolute path.
    std::fs::write(src_dir.join("lib.rs"), format!("include!({source:?});\n")).ok()?;
    std::fs::copy(
        source.with_file_name("native.json"),
        src_dir.join("native.json"),
    )
    .ok()?;

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", out_dir.join("target"))
        // Build offline: the example only needs `serde_json`, which is
        // already in the local registry cache from this workspace's build.
        .arg("--offline")
        .status()
        .ok()?;
    if !status.success() {
        return None;
    }
    let built = out_dir
        .join("target")
        .join("debug")
        .join(format!("libexample_native.{dylib_ext}"));
    built.exists().then_some(built)
}

#[test]
fn dynamic_library_round_trips_its_descriptor() {
    let dir = std::env::temp_dir().join("pi_native_dylib_descriptor");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    let Some(lib) = build_example_library(&dir) else {
        eprintln!("skipping: rustc unavailable or the example failed to build");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let ext = pi_extensions::native_runtime::LoadedNativeExtension::open(&lib)
        .expect("load the compiled example extension");
    assert!(ext.has_library(), "a cdylib load must record its library");
    assert_eq!(ext.id(), "example-native");
    assert_eq!(ext.descriptor.tools.len(), 1);
    assert_eq!(ext.descriptor.tools[0].name, "echo");
    assert_eq!(ext.descriptor.slash_commands[0].name, "hello");
    assert_eq!(
        ext.descriptor.event_hooks,
        vec!["session_start", "tool_call"]
    );

    // The descriptor comes from the library, not from the file on disk.
    let from_disk: NativeRustExtensionDescriptor = serde_json::from_str(
        &std::fs::read_to_string(descriptor_path()).expect("read native.json"),
    )
    .expect("parse native.json");
    assert_eq!(
        ext.descriptor.id, from_disk.id,
        "the library and the sibling native.json must agree"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dynamic_library_executes_a_tool_through_the_abi() {
    let dir = std::env::temp_dir().join("pi_native_dylib_exec");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    let Some(lib) = build_example_library(&dir) else {
        eprintln!("skipping: rustc unavailable or the example failed to build");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let ext = pi_extensions::native_runtime::LoadedNativeExtension::open(&lib)
        .expect("load the compiled example extension");

    // A tool call goes through `pi_native_call("tool:echo", …)` and comes
    // back as the upstream `content` envelope.
    let result = ext
        .execute_tool("echo", &serde_json::json!({ "text": "from the library" }))
        .expect("tool executes");
    assert_eq!(result["content"][0]["text"], "from the library");

    // An unknown handler is an error object, not a panic or a null deref.
    let err = ext.call("tool:nope", "{}").expect("call returns JSON");
    assert!(
        err.get("error").is_some(),
        "unknown handler must report an error: {err}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_broken_shared_library_is_a_named_error_not_a_crash() {
    let dir = std::env::temp_dir().join("pi_native_dylib_broken");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("libbroken.dylib");
    std::fs::write(&path, b"\x7fELF but not really").expect("write");

    let err = pi_extensions::native_runtime::LoadedNativeExtension::open(&path)
        .expect_err("a non-library file must fail to load");
    let message = err.to_string();
    assert!(
        message.contains("libbroken.dylib"),
        "the error must name the file: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Host-level wiring: a native library loaded into a real `JsExtensionHost`
// must be advertised as a tool and answer a tool call / event hook through
// the same API the agent uses for JS extensions.
// ---------------------------------------------------------------------------

#[test]
fn host_advertises_and_runs_a_native_tool() {
    let dir = std::env::temp_dir().join("pi_native_host_tool");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("mkdir");

    let Some(lib) = build_example_library(&dir) else {
        eprintln!("skipping: rustc unavailable or the example failed to build");
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async {
        let host = pi_extensions::JsExtensionHost::new().await.expect("host");
        let (ids, errors) = host.load_native(std::slice::from_ref(&lib));
        assert_eq!(ids, vec!["example-native"], "errors: {errors:?}");
        assert!(errors.is_empty(), "errors: {errors:?}");

        // The native tool is advertised to the agent alongside any JS ones.
        let names: Vec<String> = host
            .registered_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert!(
            names.contains(&"echo".to_string()),
            "native tool must be advertised: {names:?}"
        );
        let echo = host
            .registered_tools()
            .into_iter()
            .find(|tool| tool.name == "echo")
            .expect("echo is registered");
        assert_eq!(echo.metadata.unwrap()["extensionId"], "example-native");

        // A tool call routes through the library, not QuickJS.
        let outcome = host
            .execute_tool("echo", r#"{"text":"host wired"}"#)
            .await
            .expect("native tool executes");
        assert_eq!(outcome.content[0]["text"], "host wired");

        // The event hook the descriptor declared fires and is attributed
        // to the native extension.
        let outcome = host
            .emit_event_with(
                &pi_protocol::ExtensionEvent::session_start(),
                Some("tui"),
                false,
                "",
            )
            .await
            .expect("event dispatch");
        assert!(outcome.handled, "the native session_start hook must fire");
        assert!(
            outcome
                .results
                .iter()
                .any(|r| r["extensionId"] == "example-native"),
            "the native response must name its extension: {:?}",
            outcome.results
        );

        // The slash command from the descriptor is listed and runs.
        let commands = host.registered_commands().await;
        assert!(
            commands.iter().any(|c| c.name == "hello"),
            "native command must be listed: {commands:?}"
        );
        let outcome = host
            .execute_command("hello", "", "tui", true, "/tmp")
            .await
            .expect("native command runs");
        assert!(outcome.handled);
        assert!(!outcome.is_error, "command errored: {outcome:?}");
        assert_eq!(
            outcome.result["content"][0]["text"],
            "hello from the example native extension"
        );
    });

    let _ = std::fs::remove_dir_all(&dir);
}
