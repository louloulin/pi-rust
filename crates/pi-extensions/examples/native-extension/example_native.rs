// Example native extension: the Rust source side of the pair.
//
// A native extension is two files sitting side by side:
//
// - `native.json` — the descriptor the host reads. It declares what
//   the extension exposes (tools, slash commands, event hooks) and is
//   what `NativeRustExtensionRuntimeHandle` registers.
// - `example_native.rs` — this file. The host compiles it into a
//   shared library and calls `pi_native_init`, which returns the same
//   descriptor JSON.
//
// The descriptor is the source of truth for *what* is exposed; this
// file is the source of truth for *what it does*. They are kept in
// agreement by `descriptor_matches_source` in
// `tests/native_runtime_load.rs`, which fails if the two drift apart —
// that failure would otherwise be silent, because a host that only
// reads the JSON cannot see the implementation.
//
// ## Building
//
// ```sh
// rustc --crate-type cdylib -O example_native.rs -o libexample_native.dylib
// ```
//
// The host loads it with `NativeLibrary::open` and drives it through
// the two `extern "C"` symbols at the bottom of this file. Only
// `char *` crosses the boundary, so the extension and the host do not
// have to agree on a Rust type layout.
//
// This file is also `include!`d by `tests/native_runtime_load.rs`, so
// it must stay a valid module: the `unsafe` in the ABI shims is
// confined to the `RawAbi` section and documented there.

/// Name the descriptor must carry. Changing one without the other
/// breaks `descriptor_matches_source`.
pub const EXTENSION_ID: &str = "example-native";

/// Tool registered by this extension. Must match `native.json`.
pub const TOOL_NAME: &str = "echo";

/// Slash command registered by this extension. Must match `native.json`.
pub const COMMAND_NAME: &str = "hello";

/// Events this extension subscribes to. Must match `native.json`.
pub const EVENT_HOOKS: &[&str] = &["session_start", "tool_call"];

/// The descriptor the host receives from `pi_native_init`.
///
/// `include_str!` makes the JSON next to this file the single source
/// of truth, so the library and the file can never disagree about what
/// is exposed. The `include!`d test target has no `include_str!`
/// relative path, so it reads the same file from disk instead.
pub const DESCRIPTOR_JSON: &str = include_str!("native.json");

/// The bytes `pi_native_init` hands back to the host.
///
/// The ABI is a C string, which must be NUL-terminated — `&str` is not.
/// The descriptor itself is also NUL-free (JSON never contains one), so
/// the explicit terminator is what makes the pointer a valid C string.
const DESCRIPTOR_CSTR: &str = concat!(include_str!("native.json"), "\0");

/// Behaviour behind the `echo` tool: return the caller's `text`.
pub fn echo(text: &str) -> String {
    text.to_string()
}

/// Behaviour behind the `/hello` slash command.
pub fn hello() -> &'static str {
    "hello from the example native extension"
}

/// Dispatch one call by name, the way the host drives the library.
///
/// `name` is `"tool:echo"`, `"command:hello"` or `"event:session_start"`;
/// `input_json` is the caller's argument object. Returns the JSON result.
/// Kept as a plain function so `tests/native_runtime_load.rs` can assert
/// the same behaviour the loaded library exposes.
pub fn dispatch(name: &str, input_json: &str) -> String {
    match name {
        "tool:echo" => {
            let text = serde_json::from_str::<serde_json::Value>(input_json)
                .ok()
                .and_then(|v| v.get("text").and_then(|t| t.as_str()).map(str::to_string))
                .unwrap_or_default();
            // A tool result is the upstream `content` envelope.
            serde_json::json!({
                "content": [{ "type": "text", "text": echo(&text) }],
            })
            .to_string()
        }
        "command:hello" => serde_json::json!({
            "content": [{ "type": "text", "text": hello() }],
            "details": null,
        })
        .to_string(),
        "event:session_start" => serde_json::json!({
            "type": "session_start",
            "native": true,
            "extensionId": EXTENSION_ID,
        })
        .to_string(),
        other => serde_json::json!({
            "error": format!("{EXTENSION_ID}: no handler for `{other}`"),
        })
        .to_string(),
    }
}

// ---------------------------------------------------------------------------
// Raw ABI — the two `extern "C"` symbols the host loads.
//
// `unsafe` is limited to this section: reading an incoming `*const c_char`
// and leaking a buffer the caller can read back are both inherently
// unsafe, and there is no safe wrapper for either at the C boundary. The
// rest of the extension is ordinary safe Rust.
// ---------------------------------------------------------------------------

mod raw_abi {
    use super::{dispatch, DESCRIPTOR_CSTR};
    use std::cell::RefCell;
    use std::ffi::{c_char, CStr, CString};

    thread_local! {
        /// Result of the most recent `pi_native_call` on this thread.
        ///
        /// The ABI promises the returned pointer stays valid until the
        /// next call on the same thread, which this buffer implements:
        /// the previous `CString` is dropped exactly when the next one
        /// replaces it.
        static LAST_CALL: RefCell<Option<CString>> = const { RefCell::new(None) };
    }

    /// `const char *pi_native_init(void)` — the extension's descriptor.
    ///
    /// Returns a pointer into a `'static` buffer that carries an explicit
    /// NUL, so it is a valid C string for the lifetime of the library.
    #[no_mangle]
    pub extern "C" fn pi_native_init() -> *const c_char {
        DESCRIPTOR_CSTR.as_ptr().cast::<c_char>()
    }

    /// `const char *pi_native_call(const char *name, const char *input)`.
    ///
    /// Returns the JSON result, or a JSON error object when the inputs
    /// are unusable. Never returns `NULL`: an extension that returns
    /// `NULL` is reported as a callback failure by the host, and a
    /// broken *request* is not a broken extension.
    #[no_mangle]
    pub extern "C" fn pi_native_call(
        name: *const c_char,
        input: *const c_char,
    ) -> *const c_char {
        // SAFETY: the host guarantees both pointers are NUL-terminated
        // strings that stay valid for the duration of this call. A null
        // pointer cannot be turned into a `CStr`, so it is handled first.
        let (name, input) = unsafe {
            let name = if name.is_null() {
                String::new()
            } else {
                CStr::from_ptr(name).to_string_lossy().into_owned()
            };
            let input = if input.is_null() {
                String::new()
            } else {
                CStr::from_ptr(input).to_string_lossy().into_owned()
            };
            (name, input)
        };

        let result = dispatch(&name, &input);
        // `CString::new` only fails on an interior NUL, which
        // `serde_json` never emits; fall back to an error object rather
        // than panicking across the FFI boundary.
        let owned = CString::new(result)
            .unwrap_or_else(|_| CString::new("{\"error\":\"result contained a NUL\"}").unwrap());
        LAST_CALL.with(|slot| {
            let ptr = owned.as_ptr();
            // Keep the buffer alive for the next call, and hand back a
            // pointer to it. Replacing the slot drops the previous
            // result *after* its pointer could still have been read,
            // which is why the ABI documents it as valid only until the
            // next call.
            *slot.borrow_mut() = Some(owned);
            ptr
        })
    }
}

/// Re-export so `include!` consumers and the library share one symbol
/// set (`pi_native_init` / `pi_native_call`).
///
/// `#[used]` keeps the re-export from tripping `unused_imports` when a
/// consumer only cares about one of the two; the symbols themselves are
/// emitted because they are `#[no_mangle]` in `raw_abi`, not because of
/// this re-export.
#[allow(unused_imports)]
pub use raw_abi::{pi_native_call, pi_native_init};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_returns_the_sibling_descriptor() {
        let descriptor: serde_json::Value =
            serde_json::from_str(DESCRIPTOR_JSON).expect("descriptor is JSON");
        assert_eq!(descriptor["id"], EXTENSION_ID);
        assert_eq!(descriptor["tools"][0]["name"], TOOL_NAME);
        assert_eq!(descriptor["slashCommands"][0]["name"], COMMAND_NAME);
    }

    #[test]
    fn dispatch_echoes_the_input_text() {
        let out = dispatch("tool:echo", r#"{"text":"ping"}"#);
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(value["content"][0]["text"], "ping");
    }

    #[test]
    fn dispatch_reports_unknown_names() {
        let out = dispatch("tool:nope", "{}");
        assert!(out.contains("no handler"));
    }
}
