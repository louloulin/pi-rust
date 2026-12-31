//! Audited `dlopen` / `dlsym` wrapper for pi's native Rust extensions.
//!
//! ## Why a separate crate
//!
//! `pi-extensions` is `#![forbid(unsafe_code)]`. Loading a shared
//! library needs `unsafe` twice — `libloading::Library::get` is unsafe
//! because it dereferences a symbol address, and calling the symbol is
//! unsafe because the host cannot check the callee's signature. Rather
//! than punch an `#[allow(unsafe_code)]` hole into the sandbox host,
//! the raw call is confined here (the same split `pi-tui` uses to keep
//! its own `forbid(unsafe_code)` while calling `rustix`).
//!
//! ## ABI
//!
//! A native extension is a `cdylib` exporting two `extern "C"`
//! symbols. Both take and return NUL-terminated UTF-8 JSON strings;
//! nothing but `char *` crosses the boundary, so no Rust type layout
//! (`Vec`, `String`, trait objects, …) has to be stable across the
//! compiler version that built the extension and the one that built
//! the host.
//!
//! ```c
//! // Descriptor: what the extension exposes (tools / commands / hooks).
//! // The pointer must stay valid for the lifetime of the library.
//! const char *pi_native_init(void);
//!
//! // One call by name (a tool, a command, a lifecycle hook).
//! // The returned pointer must stay valid until the next call on the
//! // same thread; the host copies the string before returning.
//! const char *pi_native_call(const char *name, const char *input_json);
//! ```
//!
//! Returning `NULL` from either symbol is a failure and surfaces as
//! [`NativeLoaderError::Callback`].
//!
//! ## Trust
//!
//! [`NativeLibrary::open`] runs the extension's constructor, so it
//! executes foreign code in this process. That is inherent to a native
//! plugin and is the caller's decision: the extension host only reaches
//! here for a file that passed the manifest / drift / trust checks.

use std::ffi::{c_char, CStr, CString};
use std::path::Path;

use libloading::{Library, Symbol};
use thiserror::Error;

/// Failure modes of the native loader.
#[derive(Debug, Error)]
pub enum NativeLoaderError {
    /// `dlopen` failed (missing file, wrong architecture, unresolved
    /// symbol in the extension).
    #[error("failed to load native extension {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: libloading::Error,
    },
    /// The library loaded but does not export the symbol the ABI needs.
    #[error("native extension {path} is missing symbol `{symbol}`: {source}")]
    MissingSymbol {
        path: String,
        symbol: String,
        #[source]
        source: libloading::Error,
    },
    /// A symbol returned `NULL`, or its string was not valid UTF-8.
    #[error("native extension callback `{callback}` failed: {detail}")]
    Callback { callback: String, detail: String },
    /// An argument the host passed contained an interior NUL byte, so
    /// it cannot be expressed as a C string.
    #[error("native extension argument for `{callback}` contains a NUL byte")]
    Argument { callback: String },
}

/// A loaded native extension library.
///
/// `Library` is `Send + Sync`, so a handle can live on the host's
/// shared state; the extension is responsible for its own internal
/// synchronisation across calls.
pub struct NativeLibrary {
    library: Library,
    path: String,
}

impl std::fmt::Debug for NativeLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeLibrary")
            .field("path", &self.path)
            .finish()
    }
}

/// `extern "C" fn() -> *const c_char`.
type InitSymbol = unsafe extern "C" fn() -> *const c_char;
/// `extern "C" fn(*const c_char, *const c_char) -> *const c_char`.
type CallSymbol = unsafe extern "C" fn(*const c_char, *const c_char) -> *const c_char;

/// Descriptor symbol every native extension must export.
pub const INIT_SYMBOL: &str = "pi_native_init";
/// Call symbol every native extension must export.
pub const CALL_SYMBOL: &str = "pi_native_call";

impl NativeLibrary {
    /// `dlopen` `path` and confirm it exports both ABI symbols.
    ///
    /// Runs the library's initialiser (a native extension's static
    /// constructors), so only call this for a path that already passed
    /// the host's trust checks.
    pub fn open(path: &Path) -> Result<Self, NativeLoaderError> {
        let display = path.display().to_string();
        // SAFETY: `dlopen` executes the library's initialisers, which
        // is the documented risk of a native plugin; the caller gates
        // this behind the trust / manifest checks. The handle keeps the
        // library mapped for as long as `NativeLibrary` lives.
        let library = unsafe { Library::new(path) }.map_err(|source| NativeLoaderError::Open {
            path: display.clone(),
            source,
        })?;
        let this = Self {
            library,
            path: display,
        };
        // Fail at load time, not on first use, when the ABI is wrong.
        this.symbol::<InitSymbol>(INIT_SYMBOL)?;
        this.symbol::<CallSymbol>(CALL_SYMBOL)?;
        Ok(this)
    }

    /// The path this library was loaded from.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Borrow one symbol, typed by the caller's `T`.
    ///
    /// The signature is not checked — the ABI is a convention between
    /// the host and the extension — so the caller must name the exact
    /// `extern "C" fn` type it expects.
    fn symbol<T>(&self, name: &str) -> Result<Symbol<'_, T>, NativeLoaderError> {
        // SAFETY: `Symbol::new` dereferences the address `dlsym`
        // returned. The type is the caller's assertion about the
        // symbol's C signature, which is the entire point of the ABI
        // contract documented at the crate root.
        unsafe { self.library.get(name.as_bytes()) }.map_err(|source| {
            NativeLoaderError::MissingSymbol {
                path: self.path.clone(),
                symbol: name.to_string(),
                source,
            }
        })
    }

    /// Call `pi_native_init` and return the descriptor JSON.
    ///
    /// The pointer must stay valid for the lifetime of the library,
    /// which the ABI guarantees (the extension returns a `'static`
    /// string).
    pub fn descriptor_json(&self) -> Result<String, NativeLoaderError> {
        let init = self.symbol::<InitSymbol>(INIT_SYMBOL)?;
        // SAFETY: the symbol was checked to exist; the ABI says it takes
        // no arguments and returns a NUL-terminated static string.
        let raw = unsafe { init() };
        read_c_string(raw, INIT_SYMBOL)
    }

    /// Call `pi_native_call(name, input_json)` and return its JSON
    /// result.
    pub fn call(&self, name: &str, input_json: &str) -> Result<String, NativeLoaderError> {
        let call = self.symbol::<CallSymbol>(CALL_SYMBOL)?;
        let c_name = CString::new(name).map_err(|_| NativeLoaderError::Argument {
            callback: CALL_SYMBOL.to_string(),
        })?;
        let c_input = CString::new(input_json).map_err(|_| NativeLoaderError::Argument {
            callback: CALL_SYMBOL.to_string(),
        })?;
        // SAFETY: both pointers come from `CString`s that outlive the
        // call, and the ABI says the returned pointer is valid until the
        // next call on this thread — `read_c_string` copies before we
        // return.
        let raw = unsafe { call(c_name.as_ptr(), c_input.as_ptr()) };
        read_c_string(raw, CALL_SYMBOL)
    }
}

/// Copy a NUL-terminated string the extension returned.
fn read_c_string(raw: *const c_char, callback: &str) -> Result<String, NativeLoaderError> {
    if raw.is_null() {
        return Err(NativeLoaderError::Callback {
            callback: callback.to_string(),
            detail: "returned a null pointer".to_string(),
        });
    }
    // SAFETY: the ABI promises a NUL-terminated string; the extension
    // owns it and keeps it valid at least until this call returns.
    let borrowed = unsafe { CStr::from_ptr(raw) };
    borrowed
        .to_str()
        .map(str::to_string)
        .map_err(|error| NativeLoaderError::Callback {
            callback: callback.to_string(),
            detail: format!("returned non-UTF-8 bytes: {error}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_an_open_error() {
        let err =
            NativeLibrary::open(Path::new("/nonexistent/libnothing.dylib")).expect_err("must fail");
        assert!(matches!(err, NativeLoaderError::Open { .. }), "got {err:?}");
    }

    #[test]
    fn a_file_that_is_not_a_library_is_rejected() {
        let dir = std::env::temp_dir().join("pi_native_loader_notalib");
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("notalib.dylib");
        std::fs::write(&path, b"this is not a mach-o file").expect("write");
        let err = NativeLibrary::open(&path).expect_err("must fail");
        assert!(matches!(err, NativeLoaderError::Open { .. }), "got {err:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
